//! Writing across several segments.
//!
//! A pointer addresses only its own segment, so an object that does not fit has to be
//! reached through a **far pointer**: the slot holds `(Far, segment, offset)`, and a
//! landing pad in the target segment holds the ordinary pointer. These tests set a small
//! segment limit to force that layout, check the wire words, and read the message back
//! through the ordinary reader.

use capnp::message::{Budget, Builder, Orphanage, Reader};
use capnp::wire::{ElementSize, ListBody};

/// The pointer slot `i` of a struct whose body starts at word 1 with `data_words` words.
fn slot_word(data_words: usize, i: usize) -> usize {
    1 + data_words + i
}

fn read(bytes: &[u8]) -> (Reader<'_>, Budget) {
    let reader = Reader::new(bytes).unwrap();
    let budget = Budget::default_limits();
    (reader, budget)
}

#[test]
fn a_text_field_past_the_segment_limit_becomes_a_far_pointer() {
    // Root: 1 data word + 2 pointers = the root word plus 4 body words, exactly the
    // limit. Any child therefore starts a new segment.
    let mut builder = Builder::new_default_with_segment_limit(4);
    let root = builder.init_root_struct(1, 2).unwrap();
    root.set_u32(builder.arena_mut(), 0, 7).unwrap();
    root.set_text(builder.arena_mut(), 0, "hello").unwrap();

    assert_eq!(
        builder.segment_count(),
        2,
        "the text starts a second segment"
    );
    let slot = builder.arena_mut().read_word(0, slot_word(1, 0)).unwrap();
    assert_eq!(slot & 3, 2, "slot is a far pointer: {slot:#x}");
    assert_eq!(slot >> 32, 1, "the far pointer names segment 1");

    let bytes = builder.to_bytes().unwrap();
    let (reader, mut budget) = read(&bytes);
    assert_eq!(reader.segment_count(), 2);
    let root = reader.root(&mut budget).unwrap();
    assert_eq!(root.get_u32(0), 7, "the data word is unaffected");
    assert_eq!(root.get_text(0, &mut budget).unwrap(), b"hello");
}

#[test]
fn nested_structs_and_pointer_lists_span_segments() {
    let mut builder = Builder::new_default_with_segment_limit(6);
    let root = builder.init_root_struct(0, 3).unwrap();

    // A child struct with one data word and one pointer, itself pointing at text.
    let child = root.init_struct(builder.arena_mut(), 0, 1, 1).unwrap();
    child.set_u32(builder.arena_mut(), 0, 42).unwrap();
    child.set_text(builder.arena_mut(), 0, "nested").unwrap();

    // A pointer list whose elements are text and data, written through the list's own
    // segment rather than through this handle's.
    let list = root
        .init_list(builder.arena_mut(), 1, ElementSize::Pointer, 2)
        .unwrap();
    root.set_pointer_list_text(builder.arena_mut(), list, 0, "a")
        .unwrap();
    root.set_pointer_list_data(builder.arena_mut(), list, 1, b"xyz")
        .unwrap();

    // An inline-composite list of three one-word structs.
    let list = root
        .init_struct_list(builder.arena_mut(), 2, 3, 1, 0)
        .unwrap();
    for index in 0..3u32 {
        let element = root.get_struct_element(list, index as usize).unwrap();
        element.set_u32(builder.arena_mut(), 0, index + 10).unwrap();
    }

    assert!(
        builder.segment_count() >= 3,
        "objects spread over segments, got {}",
        builder.segment_count()
    );

    let bytes = builder.to_bytes().unwrap();
    let (reader, mut budget) = read(&bytes);
    assert_eq!(reader.segment_count(), builder.segment_count());

    let root = reader.root(&mut budget).unwrap();
    let child = root.get_struct(0, &mut budget).unwrap();
    assert_eq!(child.get_u32(0), 42);
    assert_eq!(child.get_text(0, &mut budget).unwrap(), b"nested");

    let list = root.get_any_pointer_list(1, &mut budget).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(
        capnp::wire::TextList::new(list.body(), &reader)
            .unwrap()
            .get(0, &mut budget)
            .unwrap(),
        b"a"
    );
    assert_eq!(
        capnp::wire::DataList::new(list.body(), &reader)
            .unwrap()
            .get(1, &mut budget)
            .unwrap(),
        b"xyz"
    );

    let list: ListBody = root.get_struct_list(2, &mut budget).unwrap();
    let elements = capnp::wire::StructList::new(list, &reader).unwrap();
    for index in 0..3u32 {
        let element = elements.get(index as usize, &mut budget).unwrap();
        assert_eq!(element.get_u32(0), index + 10);
    }
}

#[test]
fn an_orphan_in_another_segment_is_adopted_with_a_far_pointer() {
    // The root fills segment 0 exactly, so the orphanage starts segment 1.
    let mut builder = Builder::new_default_with_segment_limit(2);
    let root = builder.init_root_struct(0, 1).unwrap();

    let orphanage = Orphanage::new(0);
    let orphan = orphanage
        .new_orphan_struct(builder.arena_mut(), 1, 0)
        .unwrap();
    orphan
        .get_struct()
        .unwrap()
        .set_u32(builder.arena_mut(), 0, 99)
        .unwrap();
    root.adopt(builder.arena_mut(), 0, orphan).unwrap();

    assert_eq!(builder.segment_count(), 2, "the orphan lives in segment 1");
    let slot = builder.arena_mut().read_word(0, slot_word(0, 0)).unwrap();
    assert_eq!(slot & 3, 2, "adopting across segments writes a far pointer");

    // Disowning resolves the far pointer to the real body, and adopting it back into
    // another slot keeps it where it is.
    let orphan = root.disown(builder.arena_mut(), 0).unwrap();
    root.adopt(builder.arena_mut(), 0, orphan).unwrap();

    let bytes = builder.to_bytes().unwrap();
    let (reader, mut budget) = read(&bytes);
    let root = reader.root(&mut budget).unwrap();
    assert_eq!(root.get_struct(0, &mut budget).unwrap().get_u32(0), 99);
}

#[test]
fn the_segment_table_matches_the_written_message() {
    let mut builder = Builder::new_default_with_segment_limit(2);
    let root = builder.init_root_struct(0, 4).unwrap();
    for i in 0..4 {
        root.set_text(builder.arena_mut(), i, &format!("field-{i}"))
            .unwrap();
    }
    assert!(builder.segment_count() >= 2);

    let bytes = builder.to_bytes().unwrap();
    let reader = Reader::new(&bytes).unwrap();
    assert_eq!(reader.segment_count(), builder.segment_count());
    assert_eq!(reader.total_bytes(), bytes.len());

    let mut budget = Budget::default_limits();
    let root = reader.root(&mut budget).unwrap();
    for i in 0..4 {
        assert_eq!(
            root.get_text(i, &mut budget).unwrap(),
            format!("field-{i}").as_bytes()
        );
    }
}
#[test]
fn copying_a_whole_object_into_a_limited_builder_uses_far_pointers() {
    // A source message, written with no limit: one text and one nested struct.
    let mut source = Builder::new_default();
    let root = source.init_root_struct(0, 2).unwrap();
    root.set_text(source.arena_mut(), 0, "src").unwrap();
    let child = root.init_struct(source.arena_mut(), 1, 1, 1).unwrap();
    child.set_u32(source.arena_mut(), 0, 5).unwrap();
    child.set_text(source.arena_mut(), 0, "deep").unwrap();
    let bytes = source.to_bytes().unwrap();
    let reader = Reader::new(&bytes).unwrap();
    let any = reader.root_any_pointer();

    // The destination root is at the limit immediately, so the copy and everything in
    // it has to go to later segments.
    let mut target = Builder::new_default_with_segment_limit(2);
    let root = target.init_root_struct(0, 1).unwrap();
    root.set_any_pointer(target.arena_mut(), 0, &any).unwrap();
    assert!(target.segment_count() >= 2, "the copy spans segments");

    let bytes = target.to_bytes().unwrap();
    let (reader, mut budget) = read(&bytes);
    let root = reader.root(&mut budget).unwrap();
    let copy = root.get_struct(0, &mut budget).unwrap();
    assert_eq!(copy.get_text(0, &mut budget).unwrap(), b"src");
    let child = copy.get_struct(1, &mut budget).unwrap();
    assert_eq!(child.get_u32(0), 5);
    assert_eq!(child.get_text(0, &mut budget).unwrap(), b"deep");
}

#[test]
fn upgrading_a_far_pointed_struct_keeps_its_data() {
    // The root fills segment 0, so the child is far-pointed from the start.
    let mut builder = Builder::new_default_with_segment_limit(2);
    let root = builder.init_root_struct(0, 1).unwrap();
    let child = root.init_struct(builder.arena_mut(), 0, 1, 0).unwrap();
    child.set_u32(builder.arena_mut(), 0, 77).unwrap();

    // Grow the child to two data words: the builder resolves the far pointer, copies
    // the old body and rewrites the landing pad.
    let grown = root.get_struct_at(builder.arena_mut(), 0, 2, 0).unwrap();
    assert_eq!(
        grown.get_u32(builder.arena_mut(), 0).unwrap(),
        77,
        "the old word survived the move"
    );
    grown.set_u32(builder.arena_mut(), 1, 88).unwrap();

    let bytes = builder.to_bytes().unwrap();
    let (reader, mut budget) = read(&bytes);
    let root = reader.root(&mut budget).unwrap();
    let child = root.get_struct(0, &mut budget).unwrap();
    assert_eq!(child.get_u32(0), 77);
    assert_eq!(child.get_u32(1), 88);
}
