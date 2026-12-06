// Copyright (c) 2013-2015 Sandstorm Development Group, Inc. and contributors
// Licensed under the MIT License:
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in
// all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
// THE SOFTWARE.

#![allow(clippy::bool_assert_comparison)]

use crate::private::layout::PointerReader;

fn test_at_alignments(words: &[crate::Word], verify: &dyn Fn(PointerReader)) {
    verify(PointerReader::get_root_unchecked(words.as_flattened()));

    // The same message starting at every byte offset reads the same: a message is bytes.
    #[cfg(feature = "alloc")]
    {
        let mut unaligned_data = alloc::vec::Vec::with_capacity(words.len() * 8 + 8);
        for offset in 0..8 {
            unaligned_data.clear();
            unaligned_data.resize(offset, 0);
            unaligned_data.extend(words.as_flattened());
            verify(PointerReader::get_root_unchecked(&unaligned_data[offset..]));
        }
    }
}

#[test]
fn root_requires_an_allocated_word() {
    use crate::message::SingleSegmentAllocator;
    use crate::private::arena::{BuilderArena, BuilderArenaImpl};

    let mut words = [crate::word(0, 0, 0, 0, 0, 0, 0, 0)];
    let allocator = SingleSegmentAllocator::new(words.as_flattened_mut());
    let mut arena = BuilderArenaImpl::new(allocator);
    arena.allocate_segment(1).unwrap();

    let result =
        PointerReader::get_root_from_arena(&arena, &mut crate::message::Budget::unbounded());
    assert!(
        matches!(result, Err(e) if e.kind == crate::ErrorKind::MessageContainsOutOfBoundsPointer)
    );

    assert_eq!(arena.allocate(0, 1), Some(0));
    assert!(
        PointerReader::get_root_from_arena(&arena, &mut crate::message::Budget::unbounded())
            .unwrap()
            .is_null()
    );
}

#[test]
fn simple_raw_data_struct() {
    let data: &[crate::Word] = &[
        crate::word(0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00),
        crate::word(0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef),
    ];

    test_at_alignments(data, &verify);
    fn verify(reader: PointerReader) {
        let reader = reader
            .get_struct(&mut crate::message::Budget::unbounded(), None)
            .unwrap();

        assert_eq!(0xefcdab8967452301u64, reader.get_data_field::<u64>(0));
        assert_eq!(0, reader.get_data_field::<u64>(1)); // past end of struct --> default value

        assert_eq!(0x67452301u32, reader.get_data_field::<u32>(0));
        assert_eq!(0xefcdab89u32, reader.get_data_field::<u32>(1));
        assert_eq!(0, reader.get_data_field::<u32>(2)); // past end of struct --> default value

        assert_eq!(0x2301u16, reader.get_data_field::<u16>(0));
        assert_eq!(0x6745u16, reader.get_data_field::<u16>(1));
        assert_eq!(0xab89u16, reader.get_data_field::<u16>(2));
        assert_eq!(0xefcdu16, reader.get_data_field::<u16>(3));
        assert_eq!(0u16, reader.get_data_field::<u16>(4)); // past end of struct --> default value
        // TODO the rest of uints.

        // Bits.
        assert_eq!(reader.get_bool_field(0), true);
        assert_eq!(reader.get_bool_field(1), false);
        assert_eq!(reader.get_bool_field(2), false);
        assert_eq!(reader.get_bool_field(3), false);
        assert_eq!(reader.get_bool_field(4), false);
        assert_eq!(reader.get_bool_field(5), false);
        assert_eq!(reader.get_bool_field(6), false);
        assert_eq!(reader.get_bool_field(7), false);

        assert_eq!(reader.get_bool_field(8), true);
        assert_eq!(reader.get_bool_field(9), true);
        assert_eq!(reader.get_bool_field(10), false);
        assert_eq!(reader.get_bool_field(11), false);
        assert_eq!(reader.get_bool_field(12), false);
        assert_eq!(reader.get_bool_field(13), true);
        assert_eq!(reader.get_bool_field(14), false);
        assert_eq!(reader.get_bool_field(15), false);

        assert_eq!(reader.get_bool_field(63), true);
        assert_eq!(reader.get_bool_field(64), false); // past end of struct --> default value
    }
}

#[test]
fn bool_list() {
    // [true, false, true, false,
    //  true, true, true, false,
    //  false, true]

    let data: &[crate::Word] = &[
        crate::word(0x01, 0x00, 0x00, 0x00, 0x51, 0x00, 0x00, 0x00),
        crate::word(0x75, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00),
    ];

    test_at_alignments(data, &verify);
    fn verify(pointer_reader: PointerReader) {
        use crate::private::layout::PrimitiveElement;
        use crate::traits::FromPointerReader;

        let reader = pointer_reader
            .get_list(
                &mut crate::message::Budget::unbounded(),
                crate::private::layout::ElementSize::Bit,
                None,
            )
            .unwrap();

        assert_eq!(reader.len(), 10);
        assert_eq!(bool::get(&reader, 0), true);
        assert_eq!(bool::get(&reader, 1), false);
        assert_eq!(bool::get(&reader, 2), true);
        assert_eq!(bool::get(&reader, 3), false);
        assert_eq!(bool::get(&reader, 4), true);
        assert_eq!(bool::get(&reader, 5), true);
        assert_eq!(bool::get(&reader, 6), true);
        assert_eq!(bool::get(&reader, 7), false);
        assert_eq!(bool::get(&reader, 8), false);
        assert_eq!(bool::get(&reader, 9), true);

        let reader = crate::primitive_list::Reader::<bool>::get_from_pointer(
            &pointer_reader,
            &mut crate::message::Budget::unbounded(),
            None,
        )
        .unwrap();

        assert_eq!(reader.len(), 10);
        assert_eq!(reader.get(0), true);
        assert_eq!(reader.get(1), false);
        assert_eq!(reader.get(2), true);
        assert_eq!(reader.get(3), false);
        assert_eq!(reader.get(4), true);
        assert_eq!(reader.get(5), true);
        assert_eq!(reader.get(6), true);
        assert_eq!(reader.get(7), false);
        assert_eq!(reader.get(8), false);
        assert_eq!(reader.get(9), true);
    }
}

#[test]
fn struct_size() {
    let data: &[crate::Word] = &[
        crate::word(0x00, 0x00, 0x00, 0x00, 0x2, 0x00, 0x01, 0x00),
        crate::word(0x0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00),
        crate::word(0x0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00),
        crate::word(0x0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00),
    ];

    test_at_alignments(data, &verify);
    fn verify(pointer_reader: PointerReader) {
        assert_eq!(
            pointer_reader
                .total_size(&mut crate::message::Budget::unbounded())
                .unwrap()
                .word_count,
            3
        );
    }
}

#[test]
fn struct_list_size() {
    let data: &[crate::Word] = &[
        crate::word(0x01, 0, 0, 0, 0x1f, 0, 0, 0), // inline-composite list. 4 words long.
        crate::word(0x4, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00), // 1 element long
        crate::word(0x0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00),
        crate::word(0x0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00),
        crate::word(0x0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00),
    ];

    // The list pointer claims that the list consumes four words, but the struct
    // tag says there is only one element and it has a size of one word.
    // So there is an inconsistency! total_size() should report the value computed from
    // the struct tag, because that's what is relevant when the data is copied.

    test_at_alignments(data, &verify);
    fn verify(pointer_reader: PointerReader) {
        assert_eq!(
            pointer_reader
                .total_size(&mut crate::message::Budget::unbounded())
                .unwrap()
                .word_count,
            2
        );
    }
}

#[test]
fn empty_struct_list_size() {
    let data: &[crate::Word] = &[
        // Struct, one pointer
        crate::word(0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00),
        // Inline-composite list, zero words long
        crate::word(0x01, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00),
        // Tag
        crate::word(0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00),
    ];

    test_at_alignments(data, &verify);
    fn verify(pointer_reader: PointerReader) {
        assert_eq!(
            2,
            pointer_reader
                .total_size(&mut crate::message::Budget::unbounded())
                .unwrap()
                .word_count
        );
    }
}

// These need `Vec` to hold the reference words, so they compile only with `alloc`.
#[cfg(feature = "alloc")]
mod foreign_layout {
    use super::PointerReader;

    // The tests below read messages whose bytes the C++ implementation produced
    // (`capnp convert json:binary`), so the layouts are not ones this crate chose. A
    // round trip through our own writer cannot catch a shared misconception: if the
    // encoder and decoder agree on a wrong offset, every round trip still passes.
    //
    // The word values are the files' words verbatim; the comments decode each one
    // (kind = low two bits, offset = low >> 2, size/count = high >> 3 for a list).

    /// Turns a sequence of words into the single-segment `Word` array the reader wants.
    fn segment(words: &[u64]) -> alloc::vec::Vec<crate::Word> {
        words
            .iter()
            .map(|word| crate::Word::try_from(word.to_le_bytes()).unwrap())
            .collect()
    }

    /// A `List(List(Struct))` whose rows mix a populated row and an empty one.
    ///
    /// The inner list is inline-composite: the tag word carries the *element* count in
    /// its low half, while the list pointer carries the *word* count (`2` words for the
    /// `17` tag + one element). Swapping those two is invisible in a round trip.
    #[test]
    fn foreign_nested_struct_list_reads_each_row() {
        let words = segment(&[
            0x0001_0000_0000_0000, // root: struct, ptrs 1, at w1
            0x0000_0016_0000_0001, // rows: Pointer list, 2 elements, at w2
            0x0000_0017_0000_0005, // row 0: composite, 2 words, at w4
            0x0000_0007_0000_000d, // row 1: null (an empty row)
            0x0000_0001_0000_0008, // tag: struct data 1, ptrs 0, 2 elements
            0x0000_0000_0000_000a, // element 0: id 10
            0x0000_0000_0000_000b, // element 1: id 11
            0x0001_0000_0000_0000, // one word of tail padding
        ]);
        let root = PointerReader::get_root_unchecked(words.as_flattened());
        let mut budget = crate::message::Budget::unbounded();
        let rows = root
            .get_struct(&mut budget, None)
            .unwrap()
            .get_pointer_field(0)
            .get_list(
                &mut budget,
                crate::private::layout::ElementSize::Pointer,
                None,
            )
            .unwrap();
        assert_eq!(rows.len(), 2);

        let row0 = rows.get_pointer_element(0);
        let items = row0
            .get_list(
                &mut budget,
                crate::private::layout::ElementSize::InlineComposite,
                None,
            )
            .unwrap();
        assert_eq!(items.len(), 2, "the row has two items");
        assert_eq!(items.get_struct_element(0).get_data_field::<u32>(0), 10);
        assert_eq!(items.get_struct_element(1).get_data_field::<u32>(0), 11);

        // A row written as `[]` is not a null pointer: it is a list pointer to a
        // zero-word inline-composite list (word count 0), which reads as empty.
        let row1 = rows.get_pointer_element(1);
        assert!(
            !row1.is_null(),
            "the reference writes an empty list, not null"
        );
        let empty = row1
            .get_list(
                &mut budget,
                crate::private::layout::ElementSize::InlineComposite,
                None,
            )
            .unwrap();
        assert_eq!(empty.len(), 0, "an empty row");
    }

    /// A `List(Bool)` where eight elements share a byte.
    ///
    /// An off-by-one in the stride or the bit order permutes every value instead of
    /// failing outright, so this is the layout most likely to disagree silently.
    #[test]
    fn foreign_bit_list_unpacks_bit_for_bit() {
        let words = segment(&[
            0x0001_0000_0000_0000, // root: struct, ptrs 1, at w1
            0x0000_0049_0000_0001, // flags: Bit list, 9 elements, at w2
            0x0000_0000_0000_0175, // 0x175 = 0b1_0111_0101
        ]);
        let root = PointerReader::get_root_unchecked(words.as_flattened());
        let mut budget = crate::message::Budget::unbounded();
        let flags = root
            .get_struct(&mut budget, None)
            .unwrap()
            .get_pointer_field(0)
            .get_list(&mut budget, crate::private::layout::ElementSize::Bit, None)
            .unwrap();
        assert_eq!(flags.len(), 9);
        let expected = [true, false, true, false, true, true, true, false, true];
        for (index, expected) in expected.into_iter().enumerate() {
            assert_eq!(
                <bool as crate::private::layout::PrimitiveElement>::get(
                    &flags,
                    u32::try_from(index).unwrap()
                ),
                expected,
                "element {index}"
            );
        }
    }

    /// A defaulted enum field: a member defaulting to code 1 stores `0x0001` when written
    /// as code 0.
    ///
    /// A reader that skipped the XOR would report the default and silently discard the
    /// write. Generated code calls `get_data_field_mask`, which is what this exercises.
    #[test]
    fn foreign_defaulted_enum_field_is_xored() {
        let words = segment(&[
            0x0000_0001_0000_0000, // root: struct, data 1, at w1
            0x0000_0000_0000_0001, // kindDefault = 1 (0 XOR 1)
        ]);
        let root = PointerReader::get_root_unchecked(words.as_flattened());
        let mut budget = crate::message::Budget::unbounded();
        let data = root.get_struct(&mut budget, None).unwrap();
        assert_eq!(
            data.get_data_field::<u16>(0),
            1,
            "the raw stored code names the default"
        );
        assert_eq!(
            data.get_data_field_mask::<u16>(0, 1),
            0,
            "XORing the default back gives the code the writer chose"
        );
    }

    /// A group's fields live in its parent's sections; a group adds no wire level.
    ///
    /// `Grouped.reply` is a group holding `message :Text`, and the reference bytes put
    /// the text pointer in `Grouped`'s own (only) pointer slot — there is no nested
    /// struct. A reader that assumed a level per group would follow the text pointer as
    /// a struct and fail. (This is the opposite of what a hand-written layout in
    /// `capnp-rs` assumed, and why the raw bytes are the specification here.)
    #[test]
    fn foreign_group_fields_live_in_the_parent() {
        let words = segment(&[
            0x0001_0000_0000_0000, // root: struct, ptrs 1, at w1
            0x0000_006a_0000_0001, // the group's Text field: Byte list, 13 elements, at w2
            0x5220_2c6f_6c6c_6548, // "Hello, R"
            0x0000_0000_2174_7375, // "ust!\0"
        ]);
        let root = PointerReader::get_root_unchecked(words.as_flattened());
        let mut budget = crate::message::Budget::unbounded();
        let grouped = root.get_struct(&mut budget, None).unwrap();
        assert_eq!(
            grouped.get_data_section_as_blob(),
            b"",
            "the group contributes no data word of its own"
        );
        assert_eq!(
            grouped.get_pointer_section_as_list().len(),
            1,
            "the group's Text field is the parent's pointer"
        );
        assert_eq!(
            grouped
                .get_pointer_field(0)
                .get_text(&mut budget, None)
                .unwrap(),
            "Hello, Rust!"
        );
    }

    /// A null capability table reads as an empty struct list, not an error.
    ///
    /// The reference implementation leaves the slot null whenever nothing needs
    /// describing, so a reader that demands a list rejects valid messages. Reading it as
    /// an empty list is what the RPC layer does with a null `capTable`.
    #[test]
    fn foreign_null_capability_table_is_empty() {
        let words = segment(&[
            0x0002_0000_0000_0000, // root: struct, ptrs 2, at w1
            0x0000_006a_0000_0005, // content: Byte list, 13 elements, at w3
            0x0000_0000_0000_0000, // capTable: null
            0x5220_2c6f_6c6c_6548, // "Hello, R"
            0x0000_0000_2174_7375, // "ust!\0"
        ]);
        let root = PointerReader::get_root_unchecked(words.as_flattened());
        let mut budget = crate::message::Budget::unbounded();
        let payload = root.get_struct(&mut budget, None).unwrap();

        assert_eq!(
            payload
                .get_pointer_field(0)
                .get_text(&mut budget, None)
                .unwrap(),
            "Hello, Rust!",
            "the content is still readable"
        );
        assert!(
            payload.get_pointer_field(1).is_null(),
            "the reference leaves the table null"
        );
        let table = payload
            .get_pointer_field(1)
            .get_list(
                &mut budget,
                crate::private::layout::ElementSize::InlineComposite,
                None,
            )
            .unwrap();
        assert_eq!(table.len(), 0, "no descriptors");
    }

    /// A union whose active member is a list.
    ///
    /// Selecting the member is part of writing it: the discriminant sits in the data
    /// word *and* the list pointer in the pointer section. An initializer that only
    /// allocated the list would leave the discriminant at 0, and the union would read
    /// back as the `none` member with the list present but unreachable.
    #[test]
    fn foreign_union_list_member_carries_its_discriminant() {
        let words = segment(&[
            0x0001_0001_0000_0000, // root: struct, data 1, ptrs 1, at w1
            0x0000_0000_0000_0001, // discriminant = 1 (the counts member)
            0x0000_001c_0000_0001, // counts: FourBytes list, 3 elements, at w3
            0x0000_0008_0000_0007, // elements 0 and 1: 7, 8
            0x0000_0000_0000_0009, // element 2: 9, then padding
        ]);
        let root = PointerReader::get_root_unchecked(words.as_flattened());
        let mut budget = crate::message::Budget::unbounded();
        let data = root.get_struct(&mut budget, None).unwrap();
        assert_eq!(
            data.get_data_field::<u16>(0),
            1,
            "the discriminant names the list member"
        );
        let counts = data
            .get_pointer_field(0)
            .get_list(
                &mut budget,
                crate::private::layout::ElementSize::FourBytes,
                None,
            )
            .unwrap();
        assert_eq!(counts.len(), 3);
        let values =
            [0, 1, 2].map(|i| <u32 as crate::private::layout::PrimitiveElement>::get(&counts, i));
        assert_eq!(values, [7, 8, 9]);
    }
}
