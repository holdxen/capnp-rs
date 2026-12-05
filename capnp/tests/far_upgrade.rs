//! Builder-side schema evolution through a far pointer (C++
//! `UpgradeStructInBuilderMultiSegment` / `FarPointers`).
//!
//! The old struct body lives in another segment, reached by a far pointer.
//! Upgrading must follow it, copy the fields into a new larger body in the
//! pointer's segment, and replace the far pointer with a direct one.

use capnp::message::{Builder, Reader};

/// Encodes a pointer word from its two halves.
fn ptr(lower: u32, upper: u32) -> u64 {
    u64::from(lower) | (u64::from(upper) << 32)
}

#[test]
fn struct_upgrade_follows_far_pointer() {
    let mut b = Builder::new_default();
    // Root struct: 0 data words, 1 pointer slot. Root pointer at word 0, body
    // at word 1, pointer slot 0 at word 1.
    let root = b.init_root_struct(0, 1).unwrap();

    // A second segment holds the old struct body behind a far pointer.
    let seg1 = b.arena_mut().add_segment(4).unwrap();
    assert_eq!(seg1, 1);

    // Far pointer at root's pointer slot 0 (word 1): far to segment 1, position 0.
    b.arena_mut().write_word(0, 1, ptr(2, 1)).unwrap();

    // Landing pad at segment 1 word 0: a struct pointer, offset 0 (body at
    // word 1), shape 1 data word + 2 pointers (the old version).
    b.arena_mut()
        .write_word(seg1, 0, ptr(0, 1 | (2 << 16)))
        .unwrap();
    b.arena_mut().reserve_until(seg1, 1).unwrap();
    // Old body at segment 1 word 1: old1 = 123 (data word 0); two null pointers.
    b.arena_mut().write_word(seg1, 1, 123).unwrap();
    b.arena_mut().write_word(seg1, 2, 0).unwrap();
    b.arena_mut().write_word(seg1, 3, 0).unwrap();
    b.arena_mut().reserve_until(seg1, 4).unwrap();

    // Upgrade to 2 data words + 3 pointers.
    let new = root.get_struct_at(b.arena_mut(), 0, 2, 3).unwrap();
    assert_eq!(new.segment_id(), 1); // new body lives beside the old one
    assert_eq!(
        new.get_u64(b.arena_mut(), 0).unwrap(),
        123,
        "old field survives the far-pointer upgrade"
    );
    assert_eq!(
        new.get_u64(b.arena_mut(), 1).unwrap(),
        0,
        "new field is zero (schema default)"
    );

    // The old body in segment 1 must be zeroed.
    assert_eq!(b.arena_mut().read_word(seg1, 1).unwrap(), 0);

    // The message serializes and reads back through the new shape.
    let bytes = b.to_bytes().unwrap();
    let r = Reader::new(&bytes).unwrap();
    let mut budget = capnp::message::Budget::new(1 << 20);
    let root = r.root(&mut budget).unwrap();
    let any = root.get_struct(0, &mut budget).unwrap();
    assert_eq!(any.get_u64(0), 123);
}

#[test]
fn struct_upgrade_follows_double_far_pointer() {
    let mut b = Builder::new_default();
    let root = b.init_root_struct(0, 1).unwrap();

    // Segment 1: landing pad (F2 far pointer + tag).
    let seg1 = b.arena_mut().add_segment(2).unwrap();
    // Segment 2: the old struct body.
    let seg2 = b.arena_mut().add_segment(3).unwrap();

    // Root's any pointer: far to segment 1 position 0, double-far.
    b.arena_mut()
        .write_word(0, 1, ptr((1 << 2) | 2, 1))
        .unwrap();
    // F2: far to segment 2 position 0.
    b.arena_mut().write_word(seg1, 0, ptr(2, 2)).unwrap();
    // Tag at segment 1 word 1: struct shape 1 data + 2 pointers (old version).
    b.arena_mut()
        .write_word(seg1, 1, ptr(0, 1 | (2 << 16)))
        .unwrap();
    b.arena_mut().reserve_until(seg1, 2).unwrap();
    // Old body at segment 2: old1 = 456.
    b.arena_mut().write_word(seg2, 0, 456).unwrap();
    b.arena_mut().write_word(seg2, 1, 0).unwrap();
    b.arena_mut().write_word(seg2, 2, 0).unwrap();
    b.arena_mut().reserve_until(seg2, 3).unwrap();

    let new = root.get_struct_at(b.arena_mut(), 0, 2, 3).unwrap();
    assert_eq!(
        new.get_u64(b.arena_mut(), 0).unwrap(),
        456,
        "old field survives double-far upgrade"
    );
    assert_eq!(
        b.arena_mut().read_word(seg2, 0).unwrap(),
        0,
        "old body zeroed"
    );

    let bytes = b.to_bytes().unwrap();
    let r = Reader::new(&bytes).unwrap();
    let mut budget = capnp::message::Budget::new(1 << 20);
    let root = r.root(&mut budget).unwrap();
    let any = root.get_struct(0, &mut budget).unwrap();
    assert_eq!(any.get_u64(0), 456);
}

#[test]
fn struct_upgrade_preserves_near_pointer_in_cross_segment_body() {
    let mut b = Builder::new_default();
    let root = b.init_root_struct(0, 1).unwrap();

    // Segment 1: landing pad + old struct body (1 data word + 1 pointer) +
    // text bytes. The pointer in the old body is a NEAR pointer into segment 1.
    let seg1 = b.arena_mut().add_segment(6).unwrap();
    b.arena_mut().write_word(0, 1, ptr(2, 1)).unwrap(); // far -> seg1 pos 0
    // Landing pad at seg1 word 0: struct pointer, offset 0, shape (1 data, 1 ptr).
    b.arena_mut()
        .write_word(seg1, 0, ptr(0, 1 | (1 << 16)))
        .unwrap();
    b.arena_mut().reserve_until(seg1, 1).unwrap();
    // Old body at seg1 word 1: old1 = 789 (data), pointer at word 2 -> text at word 4.
    b.arena_mut().write_word(seg1, 1, 789).unwrap();
    // Near pointer at seg1 word 2: offset = target(4) - ptr(2) - 1 = 1, kind 1 (list).
    // Text "hi" = 3 bytes (including NUL) packed into one word, element size Byte.
    b.arena_mut()
        .write_word(seg1, 2, ptr((1 << 2) | 1, 2 | (3 << 3)))
        .unwrap();
    b.arena_mut().write_word(seg1, 3, 0).unwrap();
    b.arena_mut()
        .write_word(seg1, 4, u64::from_le_bytes([b'h', b'i', 0, 0, 0, 0, 0, 0]))
        .unwrap();
    b.arena_mut().write_word(seg1, 5, 0).unwrap();
    b.arena_mut().reserve_until(seg1, 6).unwrap();

    // Upgrade to (2 data, 2 pointers).
    let new = root.get_struct_at(b.arena_mut(), 0, 2, 2).unwrap();
    assert_eq!(new.get_u64(b.arena_mut(), 0).unwrap(), 789);

    // Read back through serialization — the text pointer must still reach "hi" in seg1.
    let bytes = b.to_bytes().unwrap();
    let r = Reader::new(&bytes).unwrap();
    let mut budget = capnp::message::Budget::new(1 << 20);
    let root = r.root(&mut budget).unwrap();
    let any = root.get_struct(0, &mut budget).unwrap();
    assert_eq!(any.get_text(0, &mut budget).unwrap(), b"hi");
}

#[test]
fn struct_list_upgrade_follows_far_pointer() {
    let mut b = Builder::new_default();
    let root = b.init_root_struct(0, 1).unwrap();

    // Segment 1: landing pad (list pointer) + a Byte list [0x11, 0x22].
    let seg1 = b.arena_mut().add_segment(3).unwrap();
    b.arena_mut().write_word(0, 1, ptr(2, 1)).unwrap(); // far -> seg1 pos 0
    // Landing pad at seg1 word 0: list pointer, offset 0, size Byte, count 2.
    b.arena_mut()
        .write_word(seg1, 0, ptr(1, 2 | (2 << 3)))
        .unwrap(); // list pointer: kind=1, Byte, count=2
    b.arena_mut()
        .write_word(seg1, 1, u64::from_le_bytes([0x11, 0x22, 0, 0, 0, 0, 0, 0]))
        .unwrap();
    b.arena_mut().write_word(seg1, 2, 0).unwrap();
    b.arena_mut().reserve_until(seg1, 1).unwrap();
    b.arena_mut().reserve_until(seg1, 3).unwrap();

    // Upgrade the far-pointed Byte list to a struct list (2 data, 1 ptr).
    let list = root.get_as_struct_list(b.arena_mut(), 0, 2, 1).unwrap();
    assert_eq!(list.element_count, 2);
    assert_eq!(list.struct_data_bits, 128);
}

#[test]
fn struct_list_upgrade_follows_double_far_pointer() {
    let mut b = Builder::new_default();
    let root = b.init_root_struct(0, 1).unwrap();

    let seg1 = b.arena_mut().add_segment(2).unwrap();
    let seg2 = b.arena_mut().add_segment(2).unwrap();
    // Root any pointer: far double -> seg1 pos 0.
    b.arena_mut()
        .write_word(0, 1, ptr((1 << 2) | 2, 1))
        .unwrap();
    // F2 at seg1 word 0: far -> seg2 pos 0 (single far).
    b.arena_mut().write_word(seg1, 0, ptr(2, 2)).unwrap();
    // Tag at seg1 word 1: list pointer, Byte, count 2.
    b.arena_mut()
        .write_word(seg1, 1, ptr(1, 2 | (2 << 3)))
        .unwrap();
    b.arena_mut().reserve_until(seg1, 2).unwrap();
    // Byte list body at seg2 word 0: [0x33, 0x44].
    b.arena_mut()
        .write_word(seg2, 0, u64::from_le_bytes([0x33, 0x44, 0, 0, 0, 0, 0, 0]))
        .unwrap();
    b.arena_mut().write_word(seg2, 1, 0).unwrap();
    b.arena_mut().reserve_until(seg2, 2).unwrap();

    let list = root.get_as_struct_list(b.arena_mut(), 0, 2, 1).unwrap();
    assert_eq!(list.element_count, 2);
    assert_eq!(list.struct_data_bits, 128);
}

#[test]
fn struct_list_upgrade_follows_far_pointer_to_inline_composite() {
    let mut b = Builder::new_default();
    let root = b.init_root_struct(0, 1).unwrap();

    // Segment 1: landing pad (list pointer), tag (old shape 1 data + 1 ptr),
    // and two old-shape elements.
    let seg1 = b.arena_mut().add_segment(7).unwrap();
    b.arena_mut().write_word(0, 1, ptr(2, 1)).unwrap(); // far -> seg1 pos 0
    // Landing pad at seg1 word 0: list pointer, InlineComposite, word count = 5
    // (tag word + 2 elements * 2 words).
    b.arena_mut()
        .write_word(seg1, 0, ptr(1, 7 | (5 << 3)))
        .unwrap();
    // Tag at seg1 word 1: struct shape 1 data + 1 pointer, count 2.
    b.arena_mut()
        .write_word(seg1, 1, ptr(2 << 2, 1 | (1 << 16)))
        .unwrap();
    // Elements: word 2 = old1=111, word 3 = null pointer; word 4 = old1=222, word 5 = null.
    b.arena_mut().write_word(seg1, 2, 111).unwrap();
    b.arena_mut().write_word(seg1, 3, 0).unwrap();
    b.arena_mut().write_word(seg1, 4, 222).unwrap();
    b.arena_mut().write_word(seg1, 5, 0).unwrap();
    b.arena_mut().write_word(seg1, 6, 0).unwrap();
    b.arena_mut().reserve_until(seg1, 1).unwrap();
    b.arena_mut().reserve_until(seg1, 7).unwrap();

    // Request a larger element shape (2 data, 3 ptr) through the far pointer.
    let list = root.get_as_struct_list(b.arena_mut(), 0, 2, 3).unwrap();
    assert_eq!(list.element_count, 2);
    assert_eq!(list.struct_data_bits, 128);
    assert_eq!(list.struct_pointer_count, 3);
}
