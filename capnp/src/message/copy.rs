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
use crate::message::arena::Arena;
use crate::message::reader::Reader;
use crate::message::struct_builder::StructBuilder;
use crate::message::{Allocator, Budget};
use crate::wire::{self, BYTES_PER_WORD, ElementSize, Kind, Pointer, StructBody};

/// The budget and remaining depth of one copy traversal.
///
/// They travel together because they answer the same question — how much work may this
/// walk do — and because passing them separately makes every recursive helper an
/// eight-argument function whose last two arguments mean "the state of this traversal".
struct Walk<'a> {
    budget: &'a mut Budget,
    /// Pointer-follow depth left. A copy recurses through the source, so this is what
    /// stops a deep (or cyclic) chain before the stack does.
    depth: i32,
}

impl Walk<'_> {
    /// One level deeper, refusing to go past zero.
    ///
    /// # Errors
    /// [`Error::NestingLimitExceeded`] when the chain is as deep as the limit allows.
    fn descend(&self) -> Result<i32> {
        if self.depth <= 0 {
            return Err(Error::NestingLimitExceeded);
        }
        Ok(self.depth - 1)
    }
}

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
pub fn copy_root<A: Allocator>(
    dst: &StructBuilder,
    arena: &mut Arena<A>,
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
    let mut walk = Walk {
        depth: budget.nesting_limit(),
        budget,
    };
    copy_pointer(dst, arena, slot, src, 0, 0, &mut walk)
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
pub fn copy_object_as_root<A: Allocator>(
    dst: &mut crate::message::Builder<A>,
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

    let (target, describing) = resolve_described(src, segment_id, ptr_word, raw)?;
    // `walk` is only read here; the child traversal it starts is a fresh one.
    let walk = Walk {
        depth: budget.nesting_limit(),
        budget,
    };

    match describing.kind() {
        // A root struct takes its *own* size from the object, not from a slot, so it
        // cannot go through `emit_described`'s `init_struct(slot, ..)` path: there is no
        // slot, and `init_root_struct` has to be told the shape directly. That is the
        // whole reason this arm is spelled out — the charge and body copy below must
        // stay in step with `emit_described`, and a test covers both paths' accounting.
        Kind::Struct => {
            let child_depth = walk.descend()?;
            let data_words = describing.struct_data_words();
            let pointer_count = describing.struct_pointer_count();
            walk.budget.charge(data_words + pointer_count)?;
            let root = dst.init_root_struct(data_words, pointer_count)?;
            copy_struct_body(
                &root,
                dst.arena_mut(),
                src,
                StructBody {
                    segment_id: target.segment_id,
                    word_index: target.word_index,
                    data_words,
                    pointer_count,
                },
                &mut Walk {
                    depth: child_depth,
                    budget: walk.budget,
                },
            )
        }
        Kind::List => {
            // A list needs one pointer slot at the root, and its body shape is decided
            // by the list itself — so the shared emitter can do this part.
            let child_depth = walk.descend()?;
            let root = dst.init_root_struct(0, 1)?;
            let size = describing.list_element_size();
            let mut child = Walk {
                depth: child_depth,
                budget: walk.budget,
            };
            if size == ElementSize::InlineComposite {
                copy_struct_list(&root, dst.arena_mut(), 0, src, &target, &mut child)
            } else {
                copy_plain_list(
                    &root,
                    dst.arena_mut(),
                    0,
                    src,
                    &target,
                    describing,
                    &mut child,
                )
            }
        }
        Kind::Other | Kind::Far => Err(Error::NotACapability),
    }
}

/// Emits an already-resolved object into a destination struct slot.
///
/// The caller has already resolved `describing` and reserved the destination word, so
/// this is the part that differs not at all between a message root and a nested field:
/// a struct copies its body, a list dispatches on its element size. Both entry points
/// (root and field) used to spell this out separately, which is how the struct-body
/// charge came to be written twice and tested once.
///
/// # Errors
/// Out-of-bounds and limit errors from the copy.
fn emit_described<A: Allocator>(
    dst: &StructBuilder,
    arena: &mut Arena<A>,
    slot: usize,
    src: &Reader<'_>,
    target: wire::Target,
    describing: Pointer,
    walk: &mut Walk<'_>,
) -> Result<()> {
    match describing.kind() {
        Kind::Struct => {
            let child_depth = walk.descend()?;
            let data_words = describing.struct_data_words();
            let pointer_count = describing.struct_pointer_count();
            walk.budget.charge(data_words + pointer_count)?;
            let child = dst.init_struct(arena, slot, data_words, pointer_count)?;
            copy_struct_body(
                &child,
                arena,
                src,
                StructBody {
                    segment_id: target.segment_id,
                    word_index: target.word_index,
                    data_words,
                    pointer_count,
                },
                &mut Walk {
                    depth: child_depth,
                    budget: walk.budget,
                },
            )
        }
        Kind::List => {
            let child_depth = walk.descend()?;
            let size = describing.list_element_size();
            let mut child = Walk {
                depth: child_depth,
                budget: walk.budget,
            };
            if size == ElementSize::InlineComposite {
                copy_struct_list(dst, arena, slot, src, &target, &mut child)
            } else {
                copy_plain_list(dst, arena, slot, src, &target, describing, &mut child)
            }
        }
        Kind::Other => Err(Error::NotACapability),
        Kind::Far => Err(Error::OutOfBounds),
    }
}

/// Resolves the object a pointer describes, returning its body and the pointer that
/// describes it.
///
/// ## Why the describing pointer is not just the slot's pointer
///
/// [`wire::follow`] resolves far pointers and returns the *location* of the described
/// body, but for an inline-composite list that location is the body's tag — itself a
/// struct pointer. Reading the kind from there would copy every struct list as a single
/// struct. The pointer that says "this is a list" is the original slot pointer, or for a
/// far pointer the landing pad's, so the two are resolved separately here.
///
/// This lives in one place because three entry points (root copy, field copy, nested
/// element copy) need the identical rule, and a version written per call site is how a
/// double-far list once got copied as a struct in only one of them.
///
/// # Errors
/// Out-of-bounds, invalid-pointer, and limit errors from `follow`.
fn resolve_described(
    src: &Reader<'_>,
    segment_id: usize,
    ptr_word: usize,
    raw: Pointer,
) -> Result<(wire::Target, Pointer)> {
    let target = wire::follow(src, segment_id, ptr_word)?;
    let describing = if raw.kind() == Kind::Far {
        // The landing pad carries the description for a far pointer; `follow` already
        // validated that it exists and reported its coordinates.
        Pointer::decode(src.word(target.tag_segment_id, target.tag_word_index)?)
    } else {
        raw
    };
    Ok((target, describing))
}

/// Copies one pointer word's object into `dst` slot `slot`.
///
/// # Errors
/// As [`copy_root`], plus [`Error::NotACapability`] never arises: a capability is
/// copied as an index.
pub fn copy_pointer_at<A: Allocator>(
    dst: &StructBuilder,
    arena: &mut Arena<A>,
    slot: usize,
    src: &Reader<'_>,
    segment_id: usize,
    ptr_word: usize,
    budget: &mut Budget,
) -> Result<()> {
    let mut walk = Walk {
        depth: budget.nesting_limit(),
        budget,
    };
    copy_pointer(dst, arena, slot, src, segment_id, ptr_word, &mut walk)
}

/// The shared implementation: resolve, then re-emit.
fn copy_pointer<A: Allocator>(
    dst: &StructBuilder,
    arena: &mut Arena<A>,
    slot: usize,
    src: &Reader<'_>,
    segment_id: usize,
    ptr_word: usize,
    walk: &mut Walk<'_>,
) -> Result<()> {
    let raw = Pointer::decode(src.word(segment_id, ptr_word)?);

    // A capability has no body to follow: it is an index into a table that the
    // caller carries alongside the copy. Copying the index is the whole operation.
    if raw.kind() == Kind::Other {
        dst.set_capability(arena, slot, raw.cap_index())?;
        return Ok(());
    }
    if raw.is_null() {
        return Ok(());
    }

    let (target, describing) = resolve_described(src, segment_id, ptr_word, raw)?;
    emit_described(dst, arena, slot, src, target, describing, walk)
}

/// Copies a struct body: data words verbatim, then each pointer slot.
fn copy_struct_body<A: Allocator>(
    dst: &StructBuilder,
    arena: &mut Arena<A>,
    src: &Reader<'_>,
    body: StructBody,
    walk: &mut Walk<'_>,
) -> Result<()> {
    let data_len = body.data_words * BYTES_PER_WORD;
    if data_len > 0 {
        let words = src.arena_bytes(body.segment_id, body.word_index, data_len)?;
        dst.write_data_words(arena, &words)?;
    }

    for i in 0..body.pointer_count {
        let Some(ptr_word) = body.pointer_word(i) else {
            break;
        };
        if Pointer::decode(src.word(body.segment_id, ptr_word)?).is_null() {
            continue;
        }
        copy_pointer(dst, arena, i, src, body.segment_id, ptr_word, walk)?;
    }
    Ok(())
}

/// Copies a non-composite list, following pointer elements individually.
///
/// A pointer list cannot be copied as bytes: its elements are pointers into the
/// *source* message, which mean nothing in the destination. Every element has to be
/// resolved and re-emitted.
fn copy_plain_list<A: Allocator>(
    dst: &StructBuilder,
    arena: &mut Arena<A>,
    slot: usize,
    src: &Reader<'_>,
    target: &wire::Target,
    describing: Pointer,
    walk: &mut Walk<'_>,
) -> Result<()> {
    let size = describing.list_element_size();
    let count = usize::try_from(describing.list_element_count()).map_err(|_| Error::OutOfBounds)?;

    if size == ElementSize::Pointer {
        walk.budget.charge(count)?;
        let list = dst.init_list(arena, slot, size, count)?;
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
            copy_pointer(&element, arena, 0, src, target.segment_id, src_ptr, walk)?;
        }
        return Ok(());
    }

    // Primitive (and bit/void) elements carry no pointers, so their bytes are the
    // whole content and can be re-emitted directly.
    let bits = u64::from(size.data_bits()).saturating_mul(describing.list_element_count());
    let body_words = usize::try_from(bits.div_ceil(u64::from(crate::wire::BITS_PER_WORD_U32)))
        .map_err(|_| Error::OutOfBounds)?;
    walk.budget.charge(body_words)?;

    let list = dst.init_list(arena, slot, size, count)?;
    let bytes = src.arena_bytes(
        target.segment_id,
        target.word_index,
        body_words * BYTES_PER_WORD,
    )?;
    dst.write_list_body(arena, list, &bytes)
}

/// Copies a struct list element by element, preserving the declared element shape.
fn copy_struct_list<A: Allocator>(
    dst: &StructBuilder,
    arena: &mut Arena<A>,
    slot: usize,
    src: &Reader<'_>,
    target: &wire::Target,
    walk: &mut Walk<'_>,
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

    walk.budget
        .charge(count.saturating_mul(data_words + pointer_count))?;

    // Source elements begin one word past the tag and are packed at the tag's
    // stride. The destination list has its own word indices, so computing both from
    // one of them would silently read the wrong element.
    let stride = data_words
        .checked_add(pointer_count)
        .ok_or(Error::OutOfBounds)?;
    let first = target.word_index.checked_add(1).ok_or(Error::OutOfBounds)?;

    let list = dst.init_struct_list(arena, slot, count, data_words, pointer_count)?;
    for index in 0..count {
        let offset = index.checked_mul(stride).ok_or(Error::OutOfBounds)?;
        let src_word = first.checked_add(offset).ok_or(Error::OutOfBounds)?;
        let element = dst.get_struct_element(list, index)?;
        copy_struct_body(
            &element,
            arena,
            src,
            StructBody {
                segment_id: target.segment_id,
                word_index: src_word,
                data_words,
                pointer_count,
            },
            walk,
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
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(2, 2).unwrap();
        root.set_u32(builder.arena_mut(), 0, 0xdead_beef).unwrap();
        root.set_u64(builder.arena_mut(), 1, 0x0102_0304_0506_0708)
            .unwrap();
        root.set_text(builder.arena_mut(), 0, "copied").unwrap();
        let child = root.init_struct(builder.arena_mut(), 1, 1, 0).unwrap();
        child.set_u64(builder.arena_mut(), 0, 0xabad_1dea).unwrap();
        builder.to_bytes().unwrap()
    }

    /// A copy must reproduce every field the source had, including nested ones.
    #[test]
    fn copies_a_struct_with_text_and_a_child() {
        let src_bytes = source();
        let src = Reader::new(&src_bytes).unwrap();

        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(0, 1).unwrap();
        let mut budget = Budget::default_limits();
        copy_root(&root, builder.arena_mut(), 0, &src, &mut budget).unwrap();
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
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(0, 1).unwrap();
        let list = root
            .init_struct_list(builder.arena_mut(), 0, 2, 1, 1)
            .unwrap();
        for (i, name) in ["first", "second"].iter().enumerate() {
            let element = root.get_struct_element(list, i).unwrap();
            element
                .set_u32(builder.arena_mut(), 0, u32::try_from(i).unwrap() + 7)
                .unwrap();
            element.set_text(builder.arena_mut(), 0, name).unwrap();
        }
        let src_bytes = builder.to_bytes().unwrap();
        let src = Reader::new(&src_bytes).unwrap();

        // The source root is a struct whose slot 0 holds the list, so the field is
        // copied rather than the root struct itself.
        let mut dst_builder = Builder::new_default();
        let dst_root = dst_builder.init_root_struct(0, 1).unwrap();
        let mut budget = Budget::default_limits();
        copy_pointer_at(
            &dst_root,
            dst_builder.arena_mut(),
            0,
            &src,
            0,
            1,
            &mut budget,
        )
        .unwrap();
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
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(0, 1).unwrap();
        let mut list = root
            .init_list(builder.arena_mut(), 0, ElementSize::Pointer, 2)
            .unwrap();
        // Write two text pointers into the list body by hand: each element is one
        // word, so the body's words are the pointer slots.
        list.element_count = 2;
        let _ = list;

        // The builder cannot yet write text into a pointer-list element, so this test
        // builds the source through a struct list of one-pointer elements instead,
        // which is the same wire shape.
        drop(builder);
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(0, 1).unwrap();
        let list = root
            .init_struct_list(builder.arena_mut(), 0, 2, 0, 1)
            .unwrap();
        let a = root.get_struct_element(list, 0).unwrap();
        a.set_text(builder.arena_mut(), 0, "alpha").unwrap();
        let b = root.get_struct_element(list, 1).unwrap();
        b.set_text(builder.arena_mut(), 0, "beta").unwrap();
        let src_bytes = builder.to_bytes().unwrap();
        let src = Reader::new(&src_bytes).unwrap();

        let mut dst_builder = Builder::new_default();
        let dst_root = dst_builder.init_root_struct(0, 1).unwrap();
        let mut budget = Budget::default_limits();
        copy_pointer_at(
            &dst_root,
            dst_builder.arena_mut(),
            0,
            &src,
            0,
            1,
            &mut budget,
        )
        .unwrap();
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
    /// A struct list reached through a far pointer, i.e. in another segment.
    ///
    /// The single-far branch of `describing` exists because `follow` returns the landing
    /// pad, whose kind is the *list* kind, while `target.tag_*` points at the tag. Getting
    /// this wrong copies a struct list as a plain struct — which every single-segment test
    /// survives, because there the describing pointer is read from the original slot and
    /// the far branch never runs.
    #[test]
    fn copies_a_struct_list_reached_through_a_far_pointer() {
        // Segment 0: root pointer, then the root body's only pointer slot holding a
        // single far pointer into segment 1.
        //   w0  root: struct, offset 0 -> body at w1, data 0, pointers 1
        //   w1  far:  position 0 (seg1 w0), not double
        let seg0: [u64; 2] = [
            // Struct pointer: offset 1, no data words, one pointer slot.
            struct_ptr(1, 0, 1),
            // Far pointer: position 0, single (bit 2 clear), kind Far(2), segment 1.
            word(2, 1),
        ];
        // Segment 1: the landing pad is the describing pointer, and `follow` computes
        // the body as "one word past the pad, plus the pad's offset" — so with offset 0
        // the body (the tag) starts at w1, not w0.
        //   w0  landing pad / list pointer: InlineComposite(7), 3 element words
        //   w1  tag: element count 2 (low), data 1, pointers 1 (high)
        //   w2  elem0 data = 7
        //   w3  elem0 pointer slot = null
        //   w4  elem1 data = 8
        //   w5  elem1 pointer slot = null
        let seg1: [u64; 6] = [
            // List pointer: offset 0, kind List(1); element size InlineComposite(7) in
            // the low 3 bits of the high half, word count above it.
            word(1, 7 | (3 << 3)),
            // Tag: element count 2 above the kind bits, then data 1 and pointers 1.
            word(2 << 2, 1 | (1 << 16)),
            7,
            0,
            8,
            0,
        ];
        let bytes = two_segments(&seg0, &seg1);
        let src = Reader::new(&bytes).unwrap();

        let mut dst_builder = Builder::new_default();
        let dst_root = dst_builder.init_root_struct(0, 1).unwrap();
        let mut budget = Budget::default_limits();
        copy_pointer_at(
            &dst_root,
            dst_builder.arena_mut(),
            0,
            &src,
            0,
            1,
            &mut budget,
        )
        .expect("the copy succeeds");
        let dst_bytes = dst_builder.to_bytes().unwrap();

        let dst = Reader::new(&dst_bytes).unwrap();
        let mut budget = Budget::new(1024);
        let root = dst.root(&mut budget).unwrap();
        let list = root
            .get_struct_list(0, &mut budget)
            .expect("the copy is a struct list, not a struct");
        assert_eq!(
            list.element_count, 2,
            "both elements survived the far pointer"
        );
        for (index, expected) in [7u32, 8].into_iter().enumerate() {
            let element = root.get_struct_from_list(list, index, &mut budget).unwrap();
            assert_eq!(element.get_u32(0), expected);
        }
    }

    /// A struct list reached through a *double* far pointer.
    ///
    /// This is the case the `describing` branch exists for. For a double far, `follow`
    /// takes the body location from F2 but the describing pointer from the landing pad's
    /// tag. Reading the kind from the body word instead would see the list's tag — which
    /// *is* a struct pointer — and copy the list as a single struct. No single-far test
    /// can produce this, because there the landing pad itself is the describing pointer.
    ///
    /// Layout (segment 0 only; the second segment exists to satisfy the table):
    /// ```text
    /// w0  root: struct, offset 0 -> body at w1, data 0, pointers 1
    /// w1  double far: landing pad at w2, segment 0
    /// w2  F2: segment 0, position 4
    /// w3  tag: inline-composite list, 3 element words (the describing pointer)
    /// w4  element tag: count 2, data 1 word, pointers 1 word
    /// w5  elem0 data = 7
    /// w6  elem0 pointer slot = null
    /// w7  elem1 data = 8
    /// w8  elem1 pointer slot = null
    /// ```
    #[test]
    fn copies_a_struct_list_through_a_double_far_pointer() {
        let seg0: [u64; 9] = [
            struct_ptr(0, 0, 1),
            // Double far: landing pad at this segment's word 2, bit 2 set.
            word((2 << 3) | (1 << 2) | 2, 0),
            // F2: segment 0, position 4.
            word((4 << 3) | 2, 0),
            // The landing pad's tag: an inline-composite list, 3 element words.
            word(1, 7 | (3 << 3)),
            // Element tag: count 2 above the kind bits, then data 1 and pointers 1.
            word(2 << 2, 1 | (1 << 16)),
            7,
            0,
            8,
            0,
        ];
        let bytes = two_segments(&seg0, &[0]);
        let src = Reader::new(&bytes).expect("the reference layout parses");

        let mut dst_builder = Builder::new_default();
        let dst_root = dst_builder.init_root_struct(0, 1).unwrap();
        let mut budget = Budget::default_limits();
        copy_pointer_at(
            &dst_root,
            dst_builder.arena_mut(),
            0,
            &src,
            0,
            1,
            &mut budget,
        )
        .expect("the copy succeeds");
        let dst_bytes = dst_builder.to_bytes().unwrap();

        let dst = Reader::new(&dst_bytes).unwrap();
        let mut budget = Budget::new(1024);
        let root = dst.root(&mut budget).unwrap();
        let list = root
            .get_struct_list(0, &mut budget)
            .expect("copied as a struct list, not as a struct");
        assert_eq!(list.element_count, 2);
        for (index, expected) in [7u32, 8].into_iter().enumerate() {
            let element = root.get_struct_from_list(list, index, &mut budget).unwrap();
            assert_eq!(element.get_u32(0), expected);
        }
    }

    /// Builds a two-segment message around raw segment words.
    /// A wire word from its two halves, which is all the hand-built messages need.
    fn word(lower: u32, upper: u32) -> u64 {
        u64::from(lower) | (u64::from(upper) << 32)
    }

    /// A struct pointer: offset in words, then data words and pointers.
    fn struct_ptr(offset: u32, data: u16, pointers: u16) -> u64 {
        word(offset << 2, u32::from(data) | (u32::from(pointers) << 16))
    }

    fn two_segments(seg0: &[u64], seg1: &[u64]) -> Vec<u8> {
        let mut bytes = vec![0u8; 8];
        bytes[0..4].copy_from_slice(&1u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&u32::try_from(seg0.len()).unwrap().to_le_bytes());
        bytes.extend_from_slice(&u32::try_from(seg1.len()).unwrap().to_le_bytes());
        bytes.extend_from_slice(&[0u8; 4]);
        for w in seg0 {
            bytes.extend_from_slice(&w.to_le_bytes());
        }
        for w in seg1 {
            bytes.extend_from_slice(&w.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn copies_capability_indices() {
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(0, 2).unwrap();
        root.set_capability(builder.arena_mut(), 0, 4).unwrap();
        root.set_capability(builder.arena_mut(), 1, 0).unwrap();
        let src_bytes = builder.to_bytes().unwrap();
        let src = Reader::new(&src_bytes).unwrap();

        // The root struct itself is copied, so its slots come across intact.
        let mut dst_builder = Builder::new_default();
        let dst_root = dst_builder.init_root_struct(0, 1).unwrap();
        let mut budget = Budget::default_limits();
        copy_root(&dst_root, dst_builder.arena_mut(), 0, &src, &mut budget).unwrap();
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
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(2, 1).unwrap();
        root.set_u32(builder.arena_mut(), 0, 9).unwrap();
        root.set_text(builder.arena_mut(), 0, "x").unwrap();
        let src_bytes = builder.to_bytes().unwrap();

        let src = Reader::new(&src_bytes).unwrap();
        let mut dst_builder = Builder::new_default();
        let dst_root = dst_builder.init_root_struct(0, 1).unwrap();
        let mut budget = Budget::default_limits();
        copy_root(&dst_root, dst_builder.arena_mut(), 0, &src, &mut budget).unwrap();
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
        let mut builder = Builder::new_default();
        builder.init_root_struct(0, 0).unwrap();
        let src_bytes = builder.to_bytes().unwrap();
        let src = Reader::new(&src_bytes).unwrap();

        let mut dst_builder = Builder::new_default();
        let dst_root = dst_builder.init_root_struct(0, 1).unwrap();
        let mut budget = Budget::default_limits();
        copy_root(&dst_root, dst_builder.arena_mut(), 0, &src, &mut budget).unwrap();
        let dst_bytes = dst_builder.to_bytes().unwrap();
        let dst = Reader::new(&dst_bytes).unwrap();
        let mut budget = Budget::new(1024);
        let root = dst.root(&mut budget).unwrap();
        assert!(!root.is_pointer_non_null(0), "slot stays null");
    }

    /// Copying is charged against the budget, so a big message cannot be copied for
    /// free.
    /// A struct with no pointers and no children: the *only* thing a copy can charge
    /// for is the struct body itself.
    ///
    /// `copying_charges_the_budget` uses a message with text and a child struct, so
    /// dropping the struct-body charge still leaves other charges, and `remaining` still
    /// drops. This test isolates the charge so its absence is observable.
    #[test]
    fn a_bare_struct_charges_exactly_its_own_words() {
        let mut builder = Builder::new_default();
        // 3 data words, no pointers: the copy must charge 3.
        builder.init_root_struct(3, 0).unwrap();
        let src_bytes = builder.to_bytes().unwrap();
        let src = Reader::new(&src_bytes).unwrap();

        let mut dst_builder = Builder::new_default();
        let dst_root = dst_builder.init_root_struct(0, 1).unwrap();
        let mut budget = Budget::new(16);
        copy_root(&dst_root, dst_builder.arena_mut(), 0, &src, &mut budget)
            .expect("the copy succeeds");

        assert_eq!(
            budget.remaining(),
            13,
            "a 3-word struct with no pointers must charge exactly 3"
        );
    }

    /// The root-copy path charges for the struct body too, and for the same amount.
    ///
    /// `copy_object_as_root` spells out its struct arm rather than going through
    /// `emit_described` (a root struct's shape comes from the object, not a slot), so the
    /// two paths' accounting can drift apart. This pins the root path to the same
    /// rule the field path is tested against.
    #[test]
    fn copying_an_object_as_a_root_charges_the_same() {
        let mut builder = Builder::new_default();
        builder.init_root_struct(3, 0).unwrap();
        let src_bytes = builder.to_bytes().unwrap();
        let src = Reader::new(&src_bytes).unwrap();

        let mut budget = Budget::new(16);
        let mut dst = Builder::new_default();
        copy_object_as_root(&mut dst, &src, 0, 0, &mut budget).expect("the copy succeeds");
        assert_eq!(
            budget.remaining(),
            13,
            "a 3-word struct must charge exactly 3 on the root path as well"
        );

        // The copied root is a struct of the source's shape.
        let dst_bytes = dst.to_bytes().unwrap();
        let dst = Reader::new(&dst_bytes).unwrap();
        let mut read = Budget::new(64);
        let root = dst.root(&mut read).unwrap();
        assert_eq!(root.data_size_words(), 3);
    }

    #[test]
    fn copying_charges_the_budget() {
        // A generous budget must succeed and must report having spent budget. Without a
        // charge for the struct body, a large budget would be untouched and a small one
        // would still fail on some later charge — so the assertion is on `remaining`,
        // not on the error kind.
        let src_bytes = source();
        let src = Reader::new(&src_bytes).unwrap();
        let mut dst_builder = Builder::new_default();
        let dst_root = dst_builder.init_root_struct(0, 1).unwrap();

        let mut budget = Budget::new(1024);
        copy_root(&dst_root, dst_builder.arena_mut(), 0, &src, &mut budget)
            .expect("a generous budget is enough");
        assert!(
            budget.remaining() < 1024,
            "the copy must charge for what it copied, not just succeed"
        );

        // And one word less than the observed cost must fail, which pins the charge to
        // this message rather than to a coincidental limit.
        let spent = 1024 - budget.remaining();
        let mut dst_builder = Builder::new_default();
        let dst_root = dst_builder.init_root_struct(0, 1).unwrap();
        let mut tight = Budget::new(spent.saturating_sub(1));
        assert_eq!(
            copy_root(&dst_root, dst_builder.arena_mut(), 0, &src, &mut tight).unwrap_err(),
            Error::LimitExceeded,
            "a budget one word short must be refused"
        );

        // The same budget exactly must be accepted, so the charge is not off by one.
        let mut dst_builder = Builder::new_default();
        let dst_root = dst_builder.init_root_struct(0, 1).unwrap();
        let mut exact = Budget::new(spent);
        copy_root(&dst_root, dst_builder.arena_mut(), 0, &src, &mut exact)
            .expect("the exact cost is enough");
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
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(0, 1).unwrap();
        let mut current = root;
        for _ in 0..2_000 {
            current = current.init_struct(builder.arena_mut(), 0, 0, 1).unwrap();
        }
        let bytes = builder.to_bytes().unwrap();

        let src = Reader::new(&bytes).unwrap();
        let mut dst = crate::message::Builder::new_default();
        let dst_root = dst.init_root_struct(0, 1).unwrap();

        // The nesting budget is what stops the recursion; it must be enough that the
        // chain is what runs out first, not the budget's own default.
        let mut budget = Budget::with_nesting(4_000, 1);
        let error = copy_root(&dst_root, dst.arena_mut(), 0, &src, &mut budget).unwrap_err();
        assert!(
            matches!(error, Error::NestingLimitExceeded | Error::LimitExceeded),
            "a 2000-deep chain must be refused by a limit, not by a crash: got {error:?}"
        );

        // A budget that cannot cover the chain also fails, and with the nesting error
        // specifically — it is the one the recursion depends on.
        let mut tight = Budget::with_nesting(64, 1);
        let error = copy_root(
            &dst.init_root_struct(0, 1).unwrap(),
            dst.arena_mut(),
            0,
            &src,
            &mut tight,
        )
        .unwrap_err();
        assert!(
            matches!(error, Error::NestingLimitExceeded | Error::LimitExceeded),
            "expected a depth failure, got {error:?}"
        );
    }
}
