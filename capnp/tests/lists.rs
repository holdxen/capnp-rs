//! End-to-end tests for the P2 read surface: primitive lists, struct lists,
//! text and data, driven through `StructReader` pointer fields.
//!
//! Pointers are built with the typed helpers in `support` so the kind bits cannot
//! be forgotten (a mistake that silently turns a list into a struct).

// Test fixtures use small hand-built word counts.
#![allow(clippy::cast_possible_truncation)]

use capnp::error::Error;
use capnp::message::{Budget, Reader, StructReader};
use capnp::wire::{ElementSize, PrimitiveListReader};

mod support;
use support::{far_ptr, list_ptr, one_segment, struct_ptr};

/// Root struct with 1 data word and 3 pointer slots:
///   slot 0 -> u16 list
///   slot 1 -> struct list (inline composite, 2 elements of 1 data word)
///   slot 2 -> byte list (data blob)
fn list_message() -> Vec<u8> {
    // Segment words (indices within segment 0):
    //   0: root struct pointer -> body at word 1
    //   1: root data
    //   2: slot 0 (u16 list)   -> body at word 6
    //   3: slot 1 (struct list)-> body at word 8
    //   4: slot 2 (byte list)  -> body at word 12
    //   5: unused
    //   6: u16 elements
    //   7: unused
    //   8: struct-list tag
    //   9: element 0
    //  10: element 1
    //  11: unused
    //  12: data bytes
    let mut words = [0u64; 13];
    let w = &mut words;

    // Root struct: 1 data word, 3 pointers.
    w[0] = struct_ptr(0, 1, 3);

    // Slot 0 sits at word 2, so its body starts at 2 + 1 + 3 = word 6.
    w[2] = list_ptr(3, 3, 2); // TwoBytes, 2 elements
    w[6] = u64::from_le_bytes([0x11, 0x11, 0x22, 0x22, 0x33, 0x33, 0x44, 0x44]);

    // Slot 1 sits at word 3, body starts at 3 + 1 + 4 = word 8.
    w[3] = list_ptr(4, 7, 2); // InlineComposite, 2 words of elements
    w[8] = struct_ptr(2, 1, 0); // tag: 2 elements, 1 data word each
    w[9] = 100;
    w[10] = 200;

    // Slot 2 sits at word 4, body starts at 4 + 1 + 7 = word 12.
    w[4] = list_ptr(7, 2, 4); // Byte, 4 elements
    w[12] = u64::from_le_bytes([1, 2, 3, 4, 0, 0, 0, 0]);

    one_segment(w)
}

#[test]
fn reads_u16_primitive_list() {
    let bytes = list_message();
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(1024);
    let r = reader.root(&mut budget).unwrap();

    let list = r.get_primitive_list(0, &mut budget).unwrap();
    assert_eq!(list.element_size, ElementSize::TwoBytes);
    assert_eq!(list.element_count, 2);

    let typed: PrimitiveListReader<'_, '_, u16> = PrimitiveListReader::new(list, &reader).unwrap();
    assert_eq!(typed.get(0), 0x1111);
    assert_eq!(typed.get(1), 0x2222);
}

#[test]
fn reads_struct_list_elements() {
    let bytes = list_message();
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(1024);
    let r = reader.root(&mut budget).unwrap();

    let list = r.get_struct_list(1, &mut budget).unwrap();
    assert_eq!(list.element_size, ElementSize::InlineComposite);
    assert_eq!(list.element_count, 2);
    assert_eq!(list.struct_data_bits, 64);

    let e0 = r.get_struct_from_list(list, 0, &mut budget).unwrap();
    let e1 = r.get_struct_from_list(list, 1, &mut budget).unwrap();
    assert_eq!(e0.get_u64(0), 100);
    assert_eq!(e1.get_u64(0), 200);

    assert_eq!(
        r.get_struct_from_list(list, 2, &mut budget).unwrap_err(),
        Error::OutOfBounds
    );
}

#[test]
fn reads_data_blob_zero_copy() {
    let bytes = list_message();
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(1024);
    let r = reader.root(&mut budget).unwrap();
    assert_eq!(r.get_data(2, &mut budget).unwrap(), &[1, 2, 3, 4]);
}

#[test]
fn reads_text_through_far_pointer() {
    // Two segments. Segment 0 holds the root struct plus a far pointer in its
    // pointer slot; segment 1 holds the text list.
    //
    // Segment 0: [root struct ptr, root data, slot 0 = far -> seg 1 word 0]
    // Segment 1: [text list ptr, "hello\0"]
    let seg0 = [struct_ptr(0, 1, 1), 0, far_ptr(1, 0, false)];
    let seg1 = [list_ptr(0, 2, 6), u64::from_le_bytes(*b"hello\0\0\0")];

    let mut bytes = vec![0u8; 8];
    bytes[0..4].copy_from_slice(&1u32.to_le_bytes()); // 2 segments
    bytes[4..8].copy_from_slice(&3u32.to_le_bytes()); // segment 0: 3 words
    bytes.extend_from_slice(&2u32.to_le_bytes()); // segment 1: 2 words
    bytes.extend_from_slice(&[0u8; 4]); // pad the length table to a word boundary
    for word in seg0 {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    for word in seg1 {
        bytes.extend_from_slice(&word.to_le_bytes());
    }

    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(256);
    let r = reader.root(&mut budget).unwrap();
    assert_eq!(r.get_text(0, &mut budget).unwrap(), b"hello");
}

#[test]
fn void_list_charges_amplified_budget() {
    // A void list claiming 2^29 - 1 elements occupies no bytes, so a byte-based
    // budget charge would be free. The declared count must be charged instead.
    //
    // Layout: word 0 = root struct pointer (1 data, 1 pointer), word 1 = data,
    // word 2 = pointer slot, word 3 = the (empty) list body.
    let huge: u32 = (1 << 29) - 1;
    let mut words = [0u64; 4];
    let w = &mut words;
    w[0] = struct_ptr(0, 1, 1);
    w[2] = list_ptr(0, 0, huge); // size code 0 = Void

    let bytes = one_segment(w);
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(1024);
    let r = reader.root(&mut budget).unwrap();
    assert_eq!(
        r.get_primitive_list(0, &mut budget).unwrap_err(),
        Error::LimitExceeded
    );
}

#[test]
fn nesting_limit_bounds_pointer_chains() {
    let bytes = list_message();
    let reader = Reader::new(&bytes).unwrap();
    // Only enough nesting for the root itself.
    let mut budget = Budget::with_nesting(1024, 1);
    let r = reader.root(&mut budget).unwrap();
    assert_eq!(
        r.get_primitive_list(0, &mut budget).unwrap_err(),
        Error::NestingLimitExceeded
    );
}

#[test]
fn handles_remain_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<StructReader<'static, 'static>>();
    assert_send_sync::<PrimitiveListReader<'static, 'static, u8>>();
    assert_send_sync::<PrimitiveListReader<'static, 'static, u64>>();
}

/// A struct list whose body lives in a *different segment* from its parent struct.
///
/// This is the shape that made every discriminant in `schema.capnp` read garbage: a
/// far pointer can place a list body in another segment, and a reader that reuses the
/// parent's segment slice then reads the wrong words. The values stay plausible, so
/// only a cross-check against a known answer catches it.
#[test]
fn struct_list_elements_in_another_segment() {
    // Two segments.
    //   Segment 0: [root struct ptr, root data, far pointer -> seg 1]
    //   Segment 1: [struct-list ptr, tag, element 0 data, element 1 data]
    let seg0 = [struct_ptr(0, 1, 1), 0, far_ptr(1, 0, false)];
    let seg1 = [
        list_ptr(0, 7, 2),   // inline composite, 2 words of elements
        struct_ptr(2, 1, 0), // tag: 2 elements, 1 data word each
        111u64,
        222u64,
    ];

    let bytes = two_segments(&seg0, &seg1);
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(256);
    let root = reader.root(&mut budget).unwrap();

    // The parent struct is in segment 0.
    assert_eq!(root.segment_id(), 0);

    let list = root.get_struct_list(0, &mut budget).unwrap();
    assert_eq!(list.segment_id, 1, "the list body is in segment 1");
    assert_eq!(list.element_count, 2);

    let e0 = root.get_struct_from_list(list, 0, &mut budget).unwrap();
    let e1 = root.get_struct_from_list(list, 1, &mut budget).unwrap();
    // Elements must be read from segment 1, not from the parent's segment 0.
    assert_eq!(e0.segment_id(), 1);
    assert_eq!(e0.get_u64(0), 111, "element 0 comes from segment 1");
    assert_eq!(e1.get_u64(0), 222, "element 1 comes from segment 1");
}

/// Wraps two segment bodies into a two-segment message.
fn two_segments(seg0: &[u64], seg1: &[u64]) -> Vec<u8> {
    let mut bytes = vec![0u8; 8];
    bytes[0..4].copy_from_slice(&1u32.to_le_bytes()); // 2 segments
    bytes[4..8].copy_from_slice(&u32::try_from(seg0.len()).unwrap().to_le_bytes());
    bytes.extend_from_slice(&u32::try_from(seg1.len()).unwrap().to_le_bytes());
    bytes.extend_from_slice(&[0u8; 4]); // pad the table to a word boundary
    for w in seg0 {
        bytes.extend_from_slice(&w.to_le_bytes());
    }
    for w in seg1 {
        bytes.extend_from_slice(&w.to_le_bytes());
    }
    bytes
}

/// `element_bytes` is the width-agnostic primitive reader the dynamic path builds on.
///
/// It must address element `index` at `index * step_bits` and return exactly the
/// element's width, for every width the wire declares.
#[test]
fn primitive_element_bytes_cover_each_width() {
    use capnp::wire::{ElementSize, ListBody, element_bytes};

    let bytes = support::build_message(0, "");
    let reader = capnp::message::Reader::new(&bytes).unwrap();

    // A body of eight bytes at word 1 of the message's single segment.
    let body = ListBody {
        segment_id: 0,
        word_index: 1,
        element_count: 4,
        element_size: ElementSize::TwoBytes,
        step_bits: 16,
        struct_data_bits: 16,
        struct_pointer_count: 0,
        nesting_limit: i32::MAX,
    };

    // Element 0 starts at byte 0 of the body, element 2 at byte 4.
    assert_eq!(element_bytes(body, 0, &reader).unwrap().len(), 2);
    let second = element_bytes(body, 2, &reader).unwrap();
    assert_eq!(second.len(), 2);
    // The two elements must not overlap.
    assert_ne!(
        element_bytes(body, 0, &reader).unwrap().as_ptr(),
        second.as_ptr()
    );
    // Out of range is refused, not defaulted.
    assert_eq!(
        element_bytes(body, 4, &reader).unwrap_err(),
        capnp::error::Error::OutOfBounds
    );
}

/// A bit-packed list has no byte-addressable elements, and must say so.
#[test]
fn bit_elements_are_not_byte_addressable() {
    use capnp::wire::{ElementSize, ListBody, element_bytes};
    let bytes = support::build_message(0, "");
    let reader = capnp::message::Reader::new(&bytes).unwrap();
    let body = ListBody {
        segment_id: 0,
        word_index: 1,
        element_count: 8,
        element_size: ElementSize::Bit,
        step_bits: 1,
        struct_data_bits: 1,
        struct_pointer_count: 0,
        nesting_limit: i32::MAX,
    };
    assert_eq!(
        element_bytes(body, 0, &reader).unwrap_err(),
        capnp::error::Error::NotAList,
        "a bit has no byte slice; the caller indexes bits itself"
    );
}

/// A flat message with many pointer fields must not exhaust the nesting allowance.
///
/// The regression this pins: the nesting budget used to be a single counter that only
/// decreased, so following *any* 64 pointers anywhere in a message failed — including
/// siblings, which are all at the same depth. Upstream's limit is a maximum depth, and a
/// test that only reads one nested chain cannot tell the two apart.
///
/// The message is a struct list of 200 elements, each holding a text pointer: 200
/// follows of depth 2. A counter would fail at the 63rd; a depth limit cannot.
#[test]
fn many_sibling_pointers_do_not_exhaust_the_nesting_allowance() {
    use capnp::message::{Builder, Reader};

    let count = 200;
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(0, 1).unwrap();
    let list = root
        .init_struct_list(builder.arena_mut(), 0, count, 0, 1)
        .unwrap();
    for index in 0..count {
        let element = root.get_struct_element(list, index).unwrap();
        element.set_text(builder.arena_mut(), 0, "x").unwrap();
    }
    let bytes = builder.to_bytes().unwrap();

    let reader = Reader::new(&bytes).unwrap();
    // The default limit: 64 levels. Each element is two follows deep (list, then text),
    // so a depth limit is satisfied with room to spare at every index.
    let mut budget = Budget::new(1 << 20);
    let root = reader.root(&mut budget).unwrap();
    let list = root.get_struct_list(0, &mut budget).unwrap();

    let mut read = 0;
    for index in 0..count {
        let element = root.get_struct_from_list(list, index, &mut budget).unwrap();
        let text = element
            .get_text(0, &mut budget)
            .unwrap_or_else(|error| panic!("element {index} must be readable: {error}"));
        assert_eq!(text, b"x");
        read += 1;
    }
    assert_eq!(
        read, count,
        "every element is a sibling, not a deeper level"
    );
}

/// A chain deeper than the limit is still refused, so the limit still bounds recursion.
#[test]
fn a_chain_deeper_than_the_limit_is_refused() {
    use capnp::message::{Builder, Reader};

    // A chain of 200 structs, each holding one pointer to the next.
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(0, 1).unwrap();
    let mut current = root;
    for _ in 0..200 {
        current = current.init_struct(builder.arena_mut(), 0, 0, 1).unwrap();
    }
    let bytes = builder.to_bytes().unwrap();

    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(1 << 20);
    let mut current = reader.root(&mut budget).unwrap();
    let mut depth = 0;
    // Walking the chain by hand: the read path itself is not recursive, so the *caller*
    // carries the depth. Sixteen levels must be refused, since the root already consumed
    // one and every follow consumes another.
    let mut small = Budget::with_nesting(1 << 20, 16);
    let mut handle = reader.root(&mut small).unwrap();
    loop {
        if !handle.is_pointer_non_null(0) {
            break;
        }
        match handle.get_struct(0, &mut small) {
            Ok(next) => {
                handle = next;
                depth += 1;
            }
            Err(error) => {
                assert_eq!(
                    error,
                    Error::NestingLimitExceeded,
                    "a chain deeper than the limit must say so"
                );
                break;
            }
        }
    }
    assert_eq!(depth, 15, "the root plus 15 follows fills a 16-level limit");

    // The same walk with the default limit gets much further, which is what makes the
    // short limit's failure meaningful rather than a coincidence.
    let mut deeper = 0;
    while current.is_pointer_non_null(0) {
        let Ok(next) = current.get_struct(0, &mut budget) else {
            break;
        };
        current = next;
        deeper += 1;
    }
    assert!(deeper > 16, "the default limit allows a deeper chain");
}
