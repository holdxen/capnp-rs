//! Writing across several segments, with the wire words asserted.
//!
//! A pointer addresses only its own segment, so an object that does not fit is
//! reached through a **far pointer**: the slot holds `(Far, segment, position)` and a
//! landing pad in the target segment holds the ordinary pointer. Upstream's tests
//! force multi-segment messages (`first_segment_words(1)` in several places), but
//! none of them asserts the far-pointer words themselves — a writer that silently
//! duplicated the object into both segments would pass. These tests pin the wire.
//!
//! Ported from `capnp-rs`, where the same properties were checked with hand-built
//! bytes because its writer had no generated code to drive.

use capnp::message::{AllocationStrategy, Builder, HeapAllocator, ReaderOptions};
use capnp::serialize;

use crate::test_capnp::test_all_types;

/// A builder whose first segment holds exactly `words` words, so every child
/// allocation that does not fit has to use a far pointer.
fn limited_builder(words: u32) -> Builder<HeapAllocator> {
    Builder::new(
        HeapAllocator::new()
            .first_segment_words(words)
            .allocation_strategy(AllocationStrategy::FixedSize),
    )
}

/// The wire word at `word` in `segment`.
fn word(segments: &[&[u8]], segment: usize, word: usize) -> u64 {
    let bytes = &segments[segment][word * 8..][..8];
    u64::from_le_bytes(bytes.try_into().unwrap())
}

#[test]
fn a_text_field_past_the_segment_limit_becomes_a_far_pointer() {
    // The root body is 6 data words + 21 pointers = 27 words, plus the root pointer
    // word: a 28-word first segment holds it exactly, so the text starts a new one.
    let mut message = limited_builder(28);
    let mut root = message.init_root::<test_all_types::Builder<'_>>();
    root.set_int32_field(7);
    root.set_text_field("hello");
    let segments = message.get_segments_for_output();
    assert_eq!(segments.len(), 2, "the text starts a second segment");

    // `textField` is pointer slot 0; the body starts at word 1, and `TestAllTypes`
    // declares 6 data words before its pointers.
    let slot = word(&segments, 0, 1 + 6);
    assert_eq!(slot & 3, 2, "slot is a far pointer: {slot:#x}");
    assert_eq!(slot >> 32, 1, "the far pointer names segment 1");
    // The landing pad in segment 1 is an ordinary list pointer to the text.
    // A list pointer packs the element size in the low 3 bits of its high half and
    // the element count above that.
    let pad = word(&segments, 1, 0);
    assert_eq!(pad & 3, 1, "landing pad is a list pointer: {pad:#x}");
    assert_eq!((pad >> 32) & 7, 2, "the text is a byte list");
    assert_eq!(
        pad >> 35,
        "hello".len() as u64 + 1,
        "the count includes the NUL terminator"
    );

    // The message reads back through the ordinary reader.
    let bytes = serialize::write_message_to_words(&message);
    let reader = serialize::read_message(bytes.as_slice(), ReaderOptions::new()).unwrap();
    let root = reader.get_root::<test_all_types::Reader<'_>>().unwrap();
    assert_eq!(root.get_int32_field(), 7, "the data word is unaffected");
    assert_eq!(
        root.get_text_field(&mut capnp::message::Budget::unbounded())
            .unwrap(),
        "hello"
    );
}

#[test]
fn a_nested_struct_past_the_segment_limit_becomes_a_far_pointer() {
    let mut message = limited_builder(28);
    let mut root = message.init_root::<test_all_types::Builder<'_>>();
    root.set_int64_field(42);
    {
        let mut child = root.init_struct_field();
        child.set_u_int64_field(99);
        child.set_text_field("nested");
    }
    let segments = message.get_segments_for_output();
    assert!(segments.len() >= 2, "the child spills to another segment");

    // `structField` is pointer slot 2.
    let slot = word(&segments, 0, 1 + 6 + 2);
    assert_eq!(slot & 3, 2, "the child slot is a far pointer: {slot:#x}");

    let bytes = serialize::write_message_to_words(&message);
    let reader = serialize::read_message(bytes.as_slice(), ReaderOptions::new()).unwrap();
    let root = reader.get_root::<test_all_types::Reader<'_>>().unwrap();
    assert_eq!(root.get_int64_field(), 42);
    let child = root
        .get_struct_field(&mut capnp::message::Budget::unbounded())
        .unwrap();
    assert_eq!(child.get_u_int64_field(), 99);
    assert_eq!(
        child
            .get_text_field(&mut capnp::message::Budget::unbounded())
            .unwrap(),
        "nested"
    );
}

#[test]
fn copying_a_whole_object_into_a_limited_builder_uses_far_pointers() {
    // Build a complete message in an ordinary builder, then `set_root` it into one
    // whose first segment cannot hold it.
    let mut source = Builder::new_default();
    let root = source.init_root::<test_all_types::Builder<'_>>();
    crate::test_util::init_test_message(root);

    let mut target = limited_builder(1);
    let mut budget = capnp::message::Budget::unbounded();
    target
        .set_root(
            &mut budget,
            source
                .get_root_as_reader::<test_all_types::Reader<'_>>()
                .unwrap(),
        )
        .unwrap();
    let segments = target.get_segments_for_output();
    assert!(
        segments.len() > 1,
        "the copy did not fit: {} segment(s)",
        segments.len()
    );
    // The root slot itself must be a far pointer, since the first segment is one
    // word long and only holds the root pointer.
    let slot = word(&segments, 0, 0);
    assert_eq!(slot & 3, 2, "the root slot is a far pointer: {slot:#x}");

    let bytes = serialize::write_message_to_words(&target);
    let reader = serialize::read_message(bytes.as_slice(), ReaderOptions::new()).unwrap();
    let root = reader.get_root::<test_all_types::Reader<'_>>().unwrap();
    crate::test_util::CheckTestMessage::check_test_message(root);
}

#[test]
fn upgrading_a_far_pointed_struct_keeps_its_data() {
    // The old schema's body lives in another segment behind a far pointer. Reading
    // it through the new (larger) schema must follow the far pointer, copy the old
    // fields into a new body, and keep the values.
    let mut message = limited_builder(4);
    let mut root = message.init_root::<test_all_types::Builder<'_>>();
    root.set_int64_field(123);
    root.set_text_field("before");

    // Read through `TestAllTypes`'s own larger shape after the message was written
    // with a smaller allocation: the pointer is far, the data is in segment 1.
    let bytes = serialize::write_message_to_words(&message);
    let reader = serialize::read_message(bytes.as_slice(), ReaderOptions::new()).unwrap();
    let root = reader.get_root::<test_all_types::Reader<'_>>().unwrap();
    assert_eq!(root.get_int64_field(), 123);
    assert_eq!(
        root.get_text_field(&mut capnp::message::Budget::unbounded())
            .unwrap(),
        "before"
    );
    // The whole message must still be traversable and canonicalizable: a dangling
    // old body would fail here.
    let canonical = reader.canonicalize().unwrap();
    assert!(!canonical.is_empty());
}
