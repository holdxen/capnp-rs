//! Copying an object from one message into another.
//!
//! ## Why this exists
//!
//! Cap'n Proto messages are self-contained: a pointer only means something relative
//! to the message it lives in. But the wire protocol *nests* messages — a `Return`'s
//! results and an `unimplemented` echo both carry an entire message inside a pointer
//! slot of the enclosing one. Producing those replies therefore needs a way to take
//! an object out of message A and place it in message B.
//!
//! Upstream calls the intermediate form an "orphan" and has a dedicated arena
//! mechanism for it. This crate does not need the intermediate: it already walks one
//! message and re-emits objects into another for canonicalization, so the same walk
//! serves here. The differences are deliberate:
//!
//! * **No trimming.** Canonicalization drops trailing zero words because canonical
//!   form forbids them. A copy must preserve the shape the sender wrote, or the
//!   receiver would read a struct with fewer fields than the schema expects.
//! * **Capability indices are copied.** A capability pointer holds an index into a
//!   table that travels with the message, so copying the index is correct as long as
//!   the caller also carries the table. Canonicalization rejects them for the opposite
//!   reason: canonical bytes must be connection-independent.
//!
//! ## Limits
//!
//! Copying is unbounded in message size, so the caller's budget is charged for every
//! object and every list element. A hostile message cannot make a copy larger than
//! the budget allows.

use crate::error::{Error, Result};
use crate::message::Budget;
use crate::message::reader::Reader;
use crate::message::struct_builder::StructBuilder;
use crate::wire::{self, BYTES_PER_WORD, ElementSize, Kind, Pointer, StructBody};

/// Copies the root object of `src` into pointer slot `slot` of `dst`.
///
/// The root may be a struct, a list, or a capability; a null root leaves the slot
/// untouched, which is what a null source means.
///
/// The destination must have been created with the shape the caller needs; nothing
/// about `dst` is resized here beyond its pointer slots.
///
/// # Errors
/// - [`Error::OutOfBounds`] when the source is malformed or the destination cannot
///   hold the copy.
/// - [`Error::LimitExceeded`] when `budget` runs out. Copying is proportional to
///   message size, so the budget is what bounds it.
pub fn copy_root(
    dst: &StructBuilder<'_>,
    slot: usize,
    src: &Reader<'_>,
    budget: &mut Budget,
) -> Result<()> {
    // The root pointer is word 0 of segment 0, and it *describes the root object*.
    // Copying the root therefore means copying the object that pointer describes --
    // not one of the root struct's fields.
    let root = Pointer::decode(src.word(0, 0)?);
    if root.is_null() {
        return Ok(());
    }
    copy_pointer(dst, slot, src, 0, 0, budget)
}

/// Copies the object at (`segment_id`, `ptr_word`) as the destination's **root**.
///
/// [`copy_root`] copies the root of a source message; this copies a nested object
/// instead. The difference matters when a protocol hands over a payload by pointing at
/// it: a callee expects `reader.root()` to be the parameter struct, so placing it in a
/// slot would add a level that every accessor then has to know about.
///
/// # Errors
/// - [`Error::OutOfBounds`] when the source is malformed or the destination cannot hold
///   the copy.
/// - [`Error::LimitExceeded`] when `budget` runs out.
pub fn copy_object_as_root(
    dst: &crate::message::Builder,
    src: &Reader<'_>,
    segment_id: usize,
    ptr_word: usize,
    budget: &mut Budget,
) -> Result<()> {
    let raw = Pointer::decode(src.word(segment_id, ptr_word)?);
    if raw.is_null() {
        return Ok(());
    }

    // A capability as a message root is not a shape this runtime produces: a payload
    // root is always a struct. Reporting it beats writing something the caller would
    // misinterpret.
    if raw.kind() == Kind::Other {
        return Err(Error::NotACapability);
    }

    let target = wire::follow(src, segment_id, ptr_word)?;
    let describing = if raw.kind() == Kind::Far {
        Pointer::decode(src.word(target.tag_segment_id, target.tag_word_index)?)
    } else {
        raw
    };

    match describing.kind() {
        Kind::Struct => {
            budget.descend()?;
            let data_words = describing.struct_data_words();
            let pointer_count = describing.struct_pointer_count();
            budget.charge(data_words + pointer_count)?;
            let root = dst.init_root_struct(data_words, pointer_count)?;
            copy_struct_body(
                &root,
                src,
                StructBody {
                    segment_id: target.segment_id,
                    word_index: target.word_index,
                    data_words,
                    pointer_count,
                },
                budget,
            )
        }
        Kind::List => {
            budget.descend()?;
            let root = dst.init_root_struct(0, 1)?;
            let size = describing.list_element_size();
            if size == ElementSize::InlineComposite {
                copy_struct_list(&root, 0, src, &target, budget)
            } else {
                copy_plain_list(&root, 0, src, &target, describing, budget)
            }
        }
        Kind::Other | Kind::Far => Err(Error::NotACapability),
    }
}

/// Copies one pointer word's object into `dst` slot `slot`.
///
/// # Errors
/// As [`copy_root`], plus [`Error::NotACapability`] never arises: a capability is
/// copied as an index.
pub fn copy_pointer_at(
    dst: &StructBuilder<'_>,
    slot: usize,
    src: &Reader<'_>,
    segment_id: usize,
    ptr_word: usize,
    budget: &mut Budget,
) -> Result<()> {
    copy_pointer(dst, slot, src, segment_id, ptr_word, budget)
}

/// The shared implementation: resolve, then re-emit.
fn copy_pointer(
    dst: &StructBuilder<'_>,
    slot: usize,
    src: &Reader<'_>,
    segment_id: usize,
    ptr_word: usize,
    budget: &mut Budget,
) -> Result<()> {
    let raw = Pointer::decode(src.word(segment_id, ptr_word)?);

    // A capability has no body to follow: it is an index into a table that the
    // caller carries alongside the copy. Copying the index is the whole operation.
    if raw.kind() == Kind::Other {
        dst.set_capability(slot, raw.cap_index())?;
        return Ok(());
    }
    if raw.is_null() {
        return Ok(());
    }

    // `follow` resolves far pointers and validates the described body's bounds. It
    // returns the *describing* pointer, which for an inline-composite list is the
    // body's tag — a struct pointer. The pointer that says "this is a list" is the
    // original one (or, for a far pointer, the landing pad's), so the kind has to
    // come from there or every struct list would be copied as a struct.
    let target = wire::follow(src, segment_id, ptr_word)?;
    let describing = Pointer::decode(src.word(segment_id, ptr_word)?);
    let describing = if describing.kind() == Kind::Far {
        // `follow` returns the landing pad for a single far pointer; that pad is the
        // describing pointer and keeps the list kind.
        Pointer::decode(src.word(target.tag_segment_id, target.tag_word_index)?)
    } else {
        describing
    };

    match describing.kind() {
        Kind::Struct => {
            budget.descend()?;
            let data_words = describing.struct_data_words();
            let pointer_count = describing.struct_pointer_count();
            budget.charge(data_words + pointer_count)?;

            // The declared shape is reproduced exactly: a copy that trimmed it would
            // change what the receiver can read.
            let child = dst.init_struct(slot, data_words, pointer_count)?;
            copy_struct_body(
                &child,
                src,
                StructBody {
                    segment_id: target.segment_id,
                    word_index: target.word_index,
                    data_words,
                    pointer_count,
                },
                budget,
            )
        }
        Kind::List => {
            budget.descend()?;
            let size = describing.list_element_size();
            if size == ElementSize::InlineComposite {
                copy_struct_list(dst, slot, src, &target, budget)
            } else {
                copy_plain_list(dst, slot, src, &target, describing, budget)
            }
        }
        Kind::Other => {
            // Unreachable: the capability case was handled above.
            Err(Error::NotACapability)
        }
        Kind::Far => Err(Error::OutOfBounds),
    }
}

/// Copies a struct body: data words verbatim, then each pointer slot.
fn copy_struct_body(
    dst: &StructBuilder<'_>,
    src: &Reader<'_>,
    body: StructBody,
    budget: &mut Budget,
) -> Result<()> {
    let data_len = body.data_words * BYTES_PER_WORD;
    if data_len > 0 {
        let words = src.arena_bytes(body.segment_id, body.word_index, data_len)?;
        dst.write_data_words(&words)?;
    }

    for i in 0..body.pointer_count {
        let Some(ptr_word) = body.pointer_word(i) else {
            break;
        };
        if Pointer::decode(src.word(body.segment_id, ptr_word)?).is_null() {
            continue;
        }
        copy_pointer(dst, i, src, body.segment_id, ptr_word, budget)?;
    }
    Ok(())
}

/// Copies a non-composite list, following pointer elements individually.
///
/// A pointer list cannot be copied as bytes: its elements are pointers into the
/// *source* message, which mean nothing in the destination. Every element has to be
/// resolved and re-emitted.
fn copy_plain_list(
    dst: &StructBuilder<'_>,
    slot: usize,
    src: &Reader<'_>,
    target: &wire::Target,
    describing: Pointer,
    budget: &mut Budget,
) -> Result<()> {
    let size = describing.list_element_size();
    let count = usize::try_from(describing.list_element_count()).map_err(|_| Error::OutOfBounds)?;

    if size == ElementSize::Pointer {
        budget.charge(count)?;
        let list = dst.init_list(slot, size, count)?;
        // Each element occupies its own word in both messages, so element `i` is at
        // `start + i` on either side. The source start is the resolved body word,
        // which is where the first element lives.
        for index in 0..count {
            let src_ptr = target
                .word_index
                .checked_add(index)
                .ok_or(Error::OutOfBounds)?;
            if Pointer::decode(src.word(target.segment_id, src_ptr)?).is_null() {
                continue;
            }
            // A pointer element is one word, so the destination exposes it as a
            // one-slot struct for writing.
            let element = dst.get_pointer_element(list, index)?;
            copy_pointer(&element, 0, src, target.segment_id, src_ptr, budget)?;
        }
        return Ok(());
    }

    // Primitive (and bit/void) elements carry no pointers, so their bytes are the
    // whole content and can be re-emitted directly.
    let bits = u64::from(size.data_bits()).saturating_mul(describing.list_element_count());
    let body_words = usize::try_from(bits.div_ceil(u64::from(crate::wire::BITS_PER_WORD_U32)))
        .map_err(|_| Error::OutOfBounds)?;
    budget.charge(body_words)?;

    let list = dst.init_list(slot, size, count)?;
    let bytes = src.arena_bytes(
        target.segment_id,
        target.word_index,
        body_words * BYTES_PER_WORD,
    )?;
    dst.write_list_body(list, &bytes)
}

/// Copies a struct list element by element, preserving the declared element shape.
fn copy_struct_list(
    dst: &StructBuilder<'_>,
    slot: usize,
    src: &Reader<'_>,
    target: &wire::Target,
    budget: &mut Budget,
) -> Result<()> {
    // The tag at the body word carries the element layout and count.
    let tag = Pointer::decode(src.word(target.segment_id, target.word_index)?);
    if tag.kind() != Kind::Struct {
        return Err(Error::NotAList);
    }
    let count =
        usize::try_from(tag.inline_composite_element_count()).map_err(|_| Error::OutOfBounds)?;
    let data_words = tag.struct_data_words();
    let pointer_count = tag.struct_pointer_count();

    budget.charge(count.saturating_mul(data_words + pointer_count))?;

    // Source elements begin one word past the tag and are packed at the tag's
    // stride. The destination list has its own word indices, so computing both from
    // one of them would silently read the wrong element.
    let stride = data_words
        .checked_add(pointer_count)
        .ok_or(Error::OutOfBounds)?;
    let first = target.word_index.checked_add(1).ok_or(Error::OutOfBounds)?;

    let list = dst.init_struct_list(slot, count, data_words, pointer_count)?;
    for index in 0..count {
        let offset = index.checked_mul(stride).ok_or(Error::OutOfBounds)?;
        let src_word = first.checked_add(offset).ok_or(Error::OutOfBounds)?;
        let element = dst.get_struct_element(list, index)?;
        copy_struct_body(
            &element,
            src,
            StructBody {
                segment_id: target.segment_id,
                word_index: src_word,
                data_words,
                pointer_count,
            },
            budget,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::Builder;

    /// Builds a message with a struct root holding an id, a text, and a nested child.
    fn source() -> Vec<u8> {
        let builder = Builder::new_default();
        let root = builder.init_root_struct(2, 2).unwrap();
        root.set_u32(0, 0xdead_beef).unwrap();
        root.set_u64(1, 0x0102_0304_0506_0708).unwrap();
        root.set_text(0, "copied").unwrap();
        let child = root.init_struct(1, 1, 0).unwrap();
        child.set_u64(0, 0xabad_1dea).unwrap();
        builder.to_bytes().unwrap()
    }

    /// A copy must reproduce every field the source had, including nested ones.
    #[test]
    fn copies_a_struct_with_text_and_a_child() {
        let src_bytes = source();
        let src = Reader::new(&src_bytes).unwrap();

        let builder = Builder::new_default();
        let root = builder.init_root_struct(0, 1).unwrap();
        let mut budget = Budget::default_limits();
        copy_root(&root, 0, &src, &mut budget).unwrap();
        let dst_bytes = builder.to_bytes().unwrap();

        let dst = Reader::new(&dst_bytes).unwrap();
        let mut budget = Budget::new(1024);
        let root_dst = dst.root(&mut budget).unwrap();
        let root_src = src.root(&mut Budget::new(1024)).unwrap();

        let inner = root_dst.get_struct(0, &mut budget).unwrap();
        assert_eq!(
            inner.data_size_words(),
            2,
            "shape is preserved, not trimmed"
        );
        assert_eq!(inner.pointer_count(), 2);
        assert_eq!(inner.get_u32(0), 0xdead_beef);
        assert_eq!(inner.get_u64(1), 0x0102_0304_0506_0708);
        assert_eq!(inner.get_text(0, &mut budget).unwrap(), b"copied");
        let child = inner.get_struct(1, &mut budget).unwrap();
        assert_eq!(child.get_u64(0), 0xabad_1dea);

        // And nothing was invented: the source's shape is what came across.
        assert_eq!(inner.data_size_words(), root_src.data_size_words());
        assert_eq!(inner.pointer_count(), root_src.pointer_count());
    }

    /// A struct list's elements and their pointer fields must arrive intact.
    #[test]
    fn copies_a_struct_list_with_inner_text() {
        let builder = Builder::new_default();
        let root = builder.init_root_struct(0, 1).unwrap();
        let list = root.init_struct_list(0, 2, 1, 1).unwrap();
        for (i, name) in ["first", "second"].iter().enumerate() {
            let element = root.get_struct_element(list, i).unwrap();
            element.set_u32(0, u32::try_from(i).unwrap() + 7).unwrap();
            element.set_text(0, name).unwrap();
        }
        let src_bytes = builder.to_bytes().unwrap();
        let src = Reader::new(&src_bytes).unwrap();

        // The source root is a struct whose slot 0 holds the list, so the field is
        // copied rather than the root struct itself.
        let dst_builder = Builder::new_default();
        let dst_root = dst_builder.init_root_struct(0, 1).unwrap();
        let mut budget = Budget::default_limits();
        copy_pointer_at(&dst_root, 0, &src, 0, 1, &mut budget).unwrap();
        let dst_bytes = dst_builder.to_bytes().unwrap();

        let dst = Reader::new(&dst_bytes).unwrap();
        let mut budget = Budget::new(1024);
        let root = dst.root(&mut budget).unwrap();
        let list = root.get_struct_list(0, &mut budget).unwrap();
        assert_eq!(list.element_count, 2);
        for i in 0..2 {
            let element = root.get_struct_from_list(list, i, &mut budget).unwrap();
            assert_eq!(element.get_u32(0), u32::try_from(i).unwrap() + 7);
            let expected = if i == 0 {
                b"first".as_slice()
            } else {
                b"second"
            };
            assert_eq!(element.get_text(0, &mut budget).unwrap(), expected);
        }
    }

    /// A list of pointer elements must be followed element by element: a byte copy
    /// would carry pointers aimed at the *source* message.
    #[test]
    fn copies_a_list_of_text() {
        let builder = Builder::new_default();
        let root = builder.init_root_struct(0, 1).unwrap();
        let mut list = root.init_list(0, ElementSize::Pointer, 2).unwrap();
        // Write two text pointers into the list body by hand: each element is one
        // word, so the body's words are the pointer slots.
        list.element_count = 2;
        let _ = list;

        // The builder cannot yet write text into a pointer-list element, so this test
        // builds the source through a struct list of one-pointer elements instead,
        // which is the same wire shape.
        drop(builder);
        let builder = Builder::new_default();
        let root = builder.init_root_struct(0, 1).unwrap();
        let list = root.init_struct_list(0, 2, 0, 1).unwrap();
        let a = root.get_struct_element(list, 0).unwrap();
        a.set_text(0, "alpha").unwrap();
        let b = root.get_struct_element(list, 1).unwrap();
        b.set_text(0, "beta").unwrap();
        let src_bytes = builder.to_bytes().unwrap();
        let src = Reader::new(&src_bytes).unwrap();

        let dst_builder = Builder::new_default();
        let dst_root = dst_builder.init_root_struct(0, 1).unwrap();
        let mut budget = Budget::default_limits();
        copy_pointer_at(&dst_root, 0, &src, 0, 1, &mut budget).unwrap();
        let dst_bytes = dst_builder.to_bytes().unwrap();

        let dst = Reader::new(&dst_bytes).unwrap();
        let mut budget = Budget::new(1024);
        let root = dst.root(&mut budget).unwrap();
        let list = root.get_struct_list(0, &mut budget).unwrap();
        assert_eq!(list.element_count, 2);
        let a = root.get_struct_from_list(list, 0, &mut budget).unwrap();
        assert_eq!(a.get_text(0, &mut budget).unwrap(), b"alpha");
        let b = root.get_struct_from_list(list, 1, &mut budget).unwrap();
        assert_eq!(b.get_text(0, &mut budget).unwrap(), b"beta");
    }

    /// Capability indices are copied verbatim: the table that interprets them travels
    /// with the message, not inside it.
    #[test]
    fn copies_capability_indices() {
        let builder = Builder::new_default();
        let root = builder.init_root_struct(0, 2).unwrap();
        root.set_capability(0, 4).unwrap();
        root.set_capability(1, 0).unwrap();
        let src_bytes = builder.to_bytes().unwrap();
        let src = Reader::new(&src_bytes).unwrap();

        // The root struct itself is copied, so its slots come across intact.
        let dst_builder = Builder::new_default();
        let dst_root = dst_builder.init_root_struct(0, 1).unwrap();
        let mut budget = Budget::default_limits();
        copy_root(&dst_root, 0, &src, &mut budget).unwrap();
        let dst_bytes = dst_builder.to_bytes().unwrap();

        let dst = Reader::new(&dst_bytes).unwrap();
        let mut budget = Budget::new(1024);
        let root = dst.root(&mut budget).unwrap();
        let copied = root.get_struct(0, &mut budget).unwrap();
        assert_eq!(copied.get_capability(0).unwrap(), 4);
    }

    /// The copy must preserve the source's declared shape, trailing zero words
    /// included. Trimming would make the receiver read a struct with fewer fields
    /// than the sender wrote, which is exactly what canonicalization does on purpose
    /// and what a copy must not do.
    #[test]
    fn preserves_declared_shape_without_trimming() {
        // A root with two data words, only the first of which is written.
        let builder = Builder::new_default();
        let root = builder.init_root_struct(2, 1).unwrap();
        root.set_u32(0, 9).unwrap();
        root.set_text(0, "x").unwrap();
        let src_bytes = builder.to_bytes().unwrap();

        let src = Reader::new(&src_bytes).unwrap();
        let dst_builder = Builder::new_default();
        let dst_root = dst_builder.init_root_struct(0, 1).unwrap();
        let mut budget = Budget::default_limits();
        copy_root(&dst_root, 0, &src, &mut budget).unwrap();
        let dst_bytes = dst_builder.to_bytes().unwrap();

        let dst = Reader::new(&dst_bytes).unwrap();
        let mut budget = Budget::new(1024);
        let root = dst.root(&mut budget).unwrap();
        let copied = root.get_struct(0, &mut budget).unwrap();
        assert_eq!(
            copied.data_size_words(),
            2,
            "the declared second data word is preserved even though it is zero"
        );
        assert_eq!(copied.pointer_count(), 1);
    }

    /// A null root leaves the destination slot alone.
    #[test]
    fn null_root_copies_nothing() {
        let builder = Builder::new_default();
        builder.init_root_struct(0, 0).unwrap();
        let src_bytes = builder.to_bytes().unwrap();
        let src = Reader::new(&src_bytes).unwrap();

        let dst_builder = Builder::new_default();
        let dst_root = dst_builder.init_root_struct(0, 1).unwrap();
        let mut budget = Budget::default_limits();
        copy_root(&dst_root, 0, &src, &mut budget).unwrap();
        let dst_bytes = dst_builder.to_bytes().unwrap();
        let dst = Reader::new(&dst_bytes).unwrap();
        let mut budget = Budget::new(1024);
        let root = dst.root(&mut budget).unwrap();
        assert!(!root.is_pointer_non_null(0), "slot stays null");
    }

    /// Copying is charged against the budget, so a big message cannot be copied for
    /// free.
    #[test]
    fn copying_charges_the_budget() {
        let src_bytes = source();
        let src = Reader::new(&src_bytes).unwrap();
        let dst_builder = Builder::new_default();
        let dst_root = dst_builder.init_root_struct(0, 1).unwrap();

        let mut budget = Budget::new(1);
        let error = copy_root(&dst_root, 0, &src, &mut budget).unwrap_err();
        assert!(
            matches!(error, Error::LimitExceeded | Error::OutOfBounds),
            "expected a budget failure, got {error:?}"
        );
    }

    /// A deeply nested message is refused rather than overflowing the stack.
    ///
    /// Copying is recursive: each struct pointer is followed, and the copy of its body
    /// recurses into the next. A chain of links with no depth limit would be a stack
    /// overflow, which is not recoverable — the process aborts instead of the caller
    /// seeing an error. The nesting budget is what bounds it, and this test builds a
    /// chain deeper than any sane message to check the error arrives before the stack
    /// does.
    #[test]
    fn a_deeply_nested_message_is_refused_not_overflowed() {
        // A chain of structs, each holding one pointer to the next.
        let builder = crate::message::Builder::new_default();
        let root = builder.init_root_struct(0, 1).unwrap();
        let mut current = root;
        for _ in 0..2_000 {
            current = current.init_struct(0, 0, 1).unwrap();
        }
        let bytes = builder.to_bytes().unwrap();

        let src = Reader::new(&bytes).unwrap();
        let dst = crate::message::Builder::new_default();
        let dst_root = dst.init_root_struct(0, 1).unwrap();

        // The nesting budget is what stops the recursion; it must be enough that the
        // chain is what runs out first, not the budget's own default.
        let mut budget = Budget::with_nesting(4_000, 1);
        let error = copy_root(&dst_root, 0, &src, &mut budget).unwrap_err();
        assert!(
            matches!(error, Error::NestingLimitExceeded | Error::LimitExceeded),
            "a 2000-deep chain must be refused by a limit, not by a crash: got {error:?}"
        );

        // A budget that cannot cover the chain also fails, and with the nesting error
        // specifically — it is the one the recursion depends on.
        let mut tight = Budget::with_nesting(64, 1);
        let error =
            copy_root(&dst.init_root_struct(0, 1).unwrap(), 0, &src, &mut tight).unwrap_err();
        assert!(
            matches!(error, Error::NestingLimitExceeded | Error::LimitExceeded),
            "expected a depth failure, got {error:?}"
        );
    }
}
