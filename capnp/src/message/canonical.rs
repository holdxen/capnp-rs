//! Canonicalization: rebuilding a message with dense, minimal layout.
//!
//! Canonical form requires a single segment, preorder placement, no trailing zero
//! words, and no zero-sized objects. A builder generally fails the last two (the
//! arena reserves capacity up front), so canonicalization is a separate pass.
//!
//! The pass here is **structural**: walk the source message, decide which objects
//! exist, and re-emit them in preorder. The destination builder places objects
//! densely, so canonical layout follows from the walk order rather than from any
//! per-type deep-copy logic.
//!
//! ## Scope
//!
//! Structs, text, data, and struct/primitive lists are supported. A message
//! containing a capability pointer is rejected rather than copied: canonical form
//! is a message-independent byte image, while a capability is a table index whose
//! meaning is per-connection (upstream reaches the same conclusion with
//! `CannotCreateACanonicalMessageWithACapability`).

use alloc::vec::Vec;

use crate::error::{Error, Result};
use crate::message::Allocator;
use crate::message::arena::Arena;
use crate::message::builder::Builder;
use crate::message::reader::Reader;
use crate::message::struct_builder::StructBuilder;
use crate::message::struct_reader::StructReader;
use crate::wire::{BYTES_PER_WORD, ElementSize, Kind, Pointer, StructBody};

/// Rebuilds `reader` into a canonical message, returning its flat bytes.
///
/// # Errors
/// - [`Error::OutOfBounds`] when the source message is malformed.
/// - [`Error::NotAStruct`] when the root is not a struct pointer.
/// - [`Error::CapabilityHasNoCanonicalForm`] when the message contains a
///   capability pointer.
/// - [`Error::BuildFailed`] when the destination cannot place an object.
pub fn canonicalize(reader: &Reader<'_>) -> Result<Vec<u8>> {
    let root = Pointer::decode(reader.word(0, 0)?);

    // A null root canonicalizes to a one-word segment holding a null pointer.
    if root.is_null() {
        let mut builder = Builder::new_default();
        builder.init_root_struct(0, 0)?;
        return builder.to_bytes();
    }
    if root.kind() != Kind::Struct {
        return Err(Error::NotAStruct);
    }

    let mut budget = crate::message::Budget::with_nesting(usize::MAX, 64);
    let src = reader.root(&mut budget)?;
    // Canonical form forbids trailing zero words in either section, so the copy is
    // sized to what is *actually used*, not to what the source declared.
    let (data_words, pointer_count) = trimmed_shape(reader, &src)?;
    let mut builder = Builder::new_default();
    let dst = builder.init_root_struct(data_words, pointer_count)?;
    copy_struct(
        reader,
        src,
        dst,
        builder.arena_mut(),
        data_words,
        pointer_count,
    )?;
    builder.to_bytes()
}

/// The smallest data/pointer sizes that preserve every non-zero field of `src`.
///
/// A canonical struct may not end in a zero word in either section, so declared
/// capacity that was never written must be dropped.
fn trimmed_shape(reader: &Reader<'_>, src: &StructReader<'_, '_>) -> Result<(usize, usize)> {
    // Last data word that is non-zero.
    let mut data_words = 0;
    for i in 0..src.data_size_words() {
        let word = reader.word(src.segment_id(), src.word_index() + i)?;
        if word != 0 {
            data_words = i + 1;
        }
    }
    // Last pointer slot that is non-null.
    let mut pointer_count = 0;
    for i in 0..src.pointer_count() {
        let Some(ptr_word) = pointer_word_of(src, i) else {
            break;
        };
        if !Pointer::decode(reader.word(src.segment_id(), ptr_word)?).is_null() {
            pointer_count = i + 1;
        }
    }
    Ok((data_words, pointer_count))
}

/// Copies a struct's data section verbatim, then rebuilds each pointer field.
fn copy_struct<A: Allocator>(
    reader: &Reader<'_>,
    src: StructReader<'_, '_>,
    dst: StructBuilder,
    arena: &mut Arena<A>,
    data_words: usize,
    pointer_count: usize,
) -> Result<()> {
    // The data section is a straight word copy, trimmed to `data_words`.
    let data_len = data_words * BYTES_PER_WORD;
    if data_len > 0 {
        let words = reader.arena_bytes(src.segment_id(), src.word_index(), data_len)?;
        dst.write_data_words(arena, &words)?;
    }

    for i in 0..pointer_count {
        let Some(ptr_word) = pointer_word_of(&src, i) else {
            continue;
        };
        let ptr = Pointer::decode(reader.word(src.segment_id(), ptr_word)?);
        if ptr.is_null() {
            continue; // null pointers stay null
        }
        copy_pointer(reader, src.segment_id(), ptr_word, dst, arena, i)?;
    }
    Ok(())
}

/// Rebuilds one pointer field.
fn copy_pointer<A: Allocator>(
    reader: &Reader<'_>,
    segment_id: usize,
    ptr_word: usize,
    dst: StructBuilder,
    arena: &mut Arena<A>,
    field: usize,
) -> Result<()> {
    // A capability pointer must be rejected *before* `follow`: that function
    // resolves object locations and correctly refuses the non-positional kinds.
    // Canonical form is a message-independent byte image, and a capability is a
    // table index whose meaning is per-connection, so such a message has none.
    let raw = Pointer::decode(reader.word(segment_id, ptr_word)?);
    if raw.kind() == Kind::Other {
        return Err(Error::CapabilityHasNoCanonicalForm);
    }

    // Resolve any far indirection: `follow` yields the body location and the word
    // holding the describing pointer.
    let target = crate::wire::follow(reader, segment_id, ptr_word)?;
    let describing = Pointer::decode(reader.word(target.tag_segment_id, target.tag_word_index)?);

    match describing.kind() {
        Kind::Struct => {
            // Body location, then the describing pointer's sizes.
            let body = StructBody {
                segment_id: target.segment_id,
                word_index: target.word_index,
                data_words: describing.struct_data_words(),
                pointer_count: describing.struct_pointer_count(),
            };
            let src = StructReader::from_body(reader, body, i32::MAX)?;
            let (data_words, pointer_count) = trimmed_shape(reader, &src)?;
            let dst_child = dst.init_struct(arena, field, data_words, pointer_count)?;
            copy_struct(reader, src, dst_child, arena, data_words, pointer_count)?;
        }
        Kind::List => {
            let size = describing.list_element_size();
            if size == ElementSize::InlineComposite {
                copy_struct_list(reader, &target, describing, dst, arena, field)?;
            } else {
                copy_plain_list(reader, &target, describing, dst, arena, field)?;
            }
        }
        Kind::Other => {
            // Unreachable: capability pointers are rejected above, before `follow`.
            // Spelled out rather than wildcarded so a future pointer kind cannot
            // silently fall through.
            return Err(Error::CapabilityHasNoCanonicalForm);
        }
        Kind::Far => return Err(Error::OutOfBounds),
    }
    Ok(())
}

/// Copies a non-composite list by re-emitting its body bytes.
fn copy_plain_list<A: Allocator>(
    reader: &Reader<'_>,
    target: &crate::wire::Target,
    describing: Pointer,
    dst: StructBuilder,
    arena: &mut Arena<A>,
    field: usize,
) -> Result<()> {
    let size = describing.list_element_size();
    let count = usize::try_from(describing.list_element_count()).map_err(|_| Error::OutOfBounds)?;
    let bits = u64::from(size.data_bits()).saturating_mul(describing.list_element_count());
    let body_words = usize::try_from(bits.div_ceil(u64::from(crate::wire::BITS_PER_WORD_U32)))
        .map_err(|_| Error::OutOfBounds)?;

    let list = dst.init_list(arena, field, size, count)?;
    let bytes = reader.arena_bytes(
        target.segment_id,
        target.word_index,
        body_words * BYTES_PER_WORD,
    )?;
    dst.write_list_body(arena, list, &bytes)?;
    Ok(())
}

/// Copies a struct list element by element.
fn copy_struct_list<A: Allocator>(
    reader: &Reader<'_>,
    target: &crate::wire::Target,
    _describing: Pointer,
    dst: StructBuilder,
    arena: &mut Arena<A>,
    field: usize,
) -> Result<()> {
    // The tag sits at the body word and carries the element count in its low half.
    let tag = Pointer::decode(reader.word(target.segment_id, target.word_index)?);
    if tag.kind() != Kind::Struct {
        return Err(Error::NotAList);
    }
    let count =
        usize::try_from(tag.inline_composite_element_count()).map_err(|_| Error::OutOfBounds)?;
    // Element shape must also be trimmed: a canonical struct list element may not
    // end in a zero word. All elements share one shape, so use the first's trim.
    let declared_data_words = tag.struct_data_words();
    let declared_pointer_count = tag.struct_pointer_count();
    let (data_words, pointer_count) = if count == 0 {
        (0, 0)
    } else {
        let first_word = target.word_index.checked_add(1).ok_or(Error::OutOfBounds)?;
        let first = StructReader::from_body(
            reader,
            StructBody {
                segment_id: target.segment_id,
                word_index: first_word,
                data_words: declared_data_words,
                pointer_count: declared_pointer_count,
            },
            i32::MAX,
        )?;
        trimmed_shape(reader, &first)?
    };

    let list = dst.init_struct_list(arena, field, count, data_words, pointer_count)?;
    for index in 0..count {
        let element_word = list.struct_element_start(index).ok_or(Error::OutOfBounds)?;
        let src = StructReader::from_body(
            reader,
            StructBody {
                segment_id: target.segment_id,
                word_index: element_word,
                data_words,
                pointer_count,
            },
            i32::MAX,
        )?;
        let dst_element = dst.get_struct_element(list, index)?;
        let (dw, pc) = trimmed_shape(reader, &src)?;
        copy_struct(reader, src, dst_element, arena, dw, pc)?;
    }
    Ok(())
}

/// Word index of pointer field `i`, if the struct has that slot.
fn pointer_word_of(src: &StructReader<'_, '_>, i: usize) -> Option<usize> {
    if i >= src.pointer_count() {
        return None;
    }
    src.word_index()
        .checked_add(src.data_size_words())?
        .checked_add(i)
}
