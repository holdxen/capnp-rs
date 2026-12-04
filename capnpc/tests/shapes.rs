//! Every field shape, written and read back through the generated bindings.
//!
//! ## Why compiling is not enough
//!
//! The generator has tests that assert the generated *source* looks right, and tests that
//! it compiles. Neither catches a setter that writes the value to the wrong slot: the
//! source has the accessor, and the accessor type-checks. The mistake only appears when a
//! value is written and then read back.
//!
//! That is how the union-setter defect was found (PLAN §11.6.1) — not by inspecting
//! generated code, but by using it. This test does the same for the remaining shapes:
//! scalars, non-zero defaults, a group, struct and nested lists, and an interface field.
//!
//! ## How it runs
//!
//! A temporary crate with a `build.rs` that runs `capnpc`, so the bindings come from the
//! real compiler rather than from a hand-built request. The crate's own `#[test]` writes
//! each shape and asserts the read back equals what was written.

use std::path::Path;

const SCHEMA: &str = "tests/fixtures/shapes.capnp";

/// The test crate's `lib.rs`: write every shape, read it back, compare.
const LIB: &str = r#"
#![forbid(unsafe_code)]

capnp::generated_code!(pub mod shapes_capnp);

#[cfg(test)]
mod tests {
    use capnp::message::{Budget, Builder, Reader};

    /// Reads a message back with a budget, which is what every read path needs.
    fn read(bytes: &[u8]) -> (Reader<'_>, Budget) {
        let reader = Reader::new(bytes).expect("the message parses");
        let budget = Budget::new(1 << 20);
        (reader, budget)
    }

    #[test]
    fn scalars_round_trip() {
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(6, 15).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };
        shapes.set_u8_field(builder.arena_mut(), 200).unwrap();
        shapes.set_i32_field(builder.arena_mut(), -7).unwrap();
        shapes.set_f64_field(builder.arena_mut(), 2.5).unwrap();
        shapes.set_bool_field(builder.arena_mut(), true).unwrap();
        let bytes = builder.to_bytes().unwrap();

        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };
        assert_eq!(shapes.get_u8_field(), 200, "u8");
        assert_eq!(shapes.get_i32_field(), -7, "i32");
        assert_eq!(shapes.get_f64_field(), 2.5, "f64");
        assert!(shapes.get_bool_field(), "bool");
    }

    /// A non-zero default is stored as `value XOR default`, so writing and reading the
    /// same logical value must be symmetric. An unmasked write inverts it.
    #[test]
    fn non_zero_defaults_round_trip() {
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(6, 15).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };
        shapes.set_u16_default(builder.arena_mut(), 0).unwrap();
        shapes.set_i64_default(builder.arena_mut(), 0).unwrap();
        shapes.set_f32_default(builder.arena_mut(), 0.0).unwrap();
        // `true` is the default, so writing it must leave the stored bit clear.
        shapes.set_bool_default_true(builder.arena_mut(), true).unwrap();
        shapes.set_text_default(builder.arena_mut(), "changed").unwrap();
        shapes.set_data_default(builder.arena_mut(), &[9, 9]).unwrap();
        let bytes = builder.to_bytes().unwrap();

        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };
        // Writing zero when the default is 1000 must read back as zero, not 1000.
        assert_eq!(shapes.get_u16_default(), 0, "u16 default");
        assert_eq!(shapes.get_i64_default(), 0, "i64 default");
        assert_eq!(shapes.get_f32_default(), 0.0, "f32 default");
        assert!(shapes.get_bool_default_true(), "bool default true");
        assert_eq!(
            shapes.get_text_default(&mut budget).unwrap(),
            b"changed",
            "text default"
        );
        assert_eq!(
            shapes.get_data_default(&mut budget).unwrap(),
            &[9, 9],
            "data default"
        );

        // And an untouched message must report the defaults, not zero.
        let mut fresh = Builder::new_default();
        let root = fresh.init_root_struct(6, 15).unwrap();
        let empty = super::shapes_capnp::shapes::Builder { builder: root };
        // Leave everything unset.
        let _ = empty;
        let bytes = fresh.to_bytes().unwrap();
        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };
        assert_eq!(shapes.get_u16_default(), 1000, "the default is the default");
        assert_eq!(shapes.get_i64_default(), -2, "the default is the default");
        assert_eq!(shapes.get_f32_default(), 1.5, "the default is the default");
        assert!(
            shapes.get_bool_default_true(),
            "a default of true reads as true when unset"
        );
        assert_eq!(
            shapes.get_text_default(&mut budget).unwrap(),
            b"unset",
            "the text default is the default"
        );
    }

    /// A group shares the parent's storage. A reader that treats it as a separate struct
    /// follows a pointer slot that was never written and reads zeros.
    #[test]
    fn a_group_shares_the_parent_storage() {
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(6, 15).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };
        let details = shapes.reborrow_details();
        details.set_count(builder.arena_mut(), 42).unwrap();
        details.set_label(builder.arena_mut(), "group").unwrap();
        // The parent's own fields still work after the group wrote through it.
        shapes.set_u8_field(builder.arena_mut(), 9).unwrap();
        let bytes = builder.to_bytes().unwrap();

        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };
        let details = shapes.get_details();
        assert_eq!(details.get_count(), 42, "group scalar");
        assert_eq!(details.get_label(&mut budget).unwrap(), b"group", "group text");
        assert_eq!(shapes.get_u8_field(), 9, "parent written after the group");
    }

    /// A struct list, with each element's own fields, and a list of lists.
    #[test]
    fn struct_and_nested_lists_round_trip() {
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(6, 15).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };

        let children = shapes.init_children(builder.arena_mut(), 3).unwrap();
        for (index, child) in children.iter().enumerate() {
            child.set_id(builder.arena_mut(), u32::try_from(index).expect("small")).unwrap();
            child.set_name(builder.arena_mut(), &format!("child{index}")).unwrap();
        }

        // `matrix` is `List(List(UInt32))`: the outer list holds pointer elements, and
        // each slot gets its own inner list of 32-bit elements.
        let outer = shapes.init_matrix(builder.arena_mut(), 2).unwrap();
        for row_index in 0..2u32 {
            let inner = shapes
                .builder
                .init_pointer_list_element(builder.arena_mut(), 
                    outer,
                    usize::try_from(row_index).expect("small"),
                    ::capnp::wire::ElementSize::FourBytes,
                    2,
                )
                .unwrap();
            for column in 0..2u32 {
                shapes
                    .builder
                    .set_primitive_list_element(builder.arena_mut(), 
                        inner,
                        usize::try_from(column).expect("small"),
                        &(row_index * 10 + column).to_le_bytes(),
                    )
                    .unwrap();
            }
        }
        let bytes = builder.to_bytes().unwrap();

        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };

        let children = shapes.get_children(&mut budget).unwrap();
        assert_eq!(children.len(), 3, "three children");
        for index in 0..children.len() {
            let child = children.get(index, &mut budget).unwrap();
            assert_eq!(
                child.get_id(),
                u32::try_from(index).expect("small"),
                "child {index} id"
            );
            assert_eq!(
                child.get_name(&mut budget).unwrap(),
                format!("child{index}").as_bytes(),
                "child {index} name"
            );
        }

        // A `ListList` yields a raw body per element; the primitive list reader takes
        // the body, the index and the message it belongs to.
        let matrix = shapes.get_matrix(&mut budget).unwrap();
        assert_eq!(matrix.len(), 2, "two rows");
        // The list reader borrows the message, so each element read needs it in hand.
        let message = &reader;
        for row_index in 0..matrix.len() {
            let row = matrix.get(row_index, &mut budget).unwrap();
            assert_eq!(row.element_count, 2, "two columns");
            for column in 0..2u32 {
                // `element_bytes` gives the element's bytes; the caller decodes at its
                // own width, which is what makes one primitive cover every type.
                let bytes = ::capnp::wire::list::element_bytes(
                    row,
                    usize::try_from(column).expect("small"),
                    &message,
                )
                .unwrap();
                let value = u32::from_le_bytes(bytes.try_into().expect("4 bytes"));
                assert_eq!(
                    value,
                    u32::try_from(row_index).expect("small") * 10 + column,
                    "cell ({row_index},{column})"
                );
            }
        }
    }

    /// A list of text, a list of data and a list of enums: each has its own reader
    /// type, and each element is a pointer or a widened primitive.
    #[test]
    fn typed_lists_round_trip() {
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(6, 15).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };

        // `List(Text)`: each element is a pointer to a byte list.
        let names = shapes.init_names(builder.arena_mut(), 2).unwrap();
        shapes.builder.set_pointer_list_text(builder.arena_mut(), names, 0, "first").unwrap();
        shapes.builder.set_pointer_list_text(builder.arena_mut(), names, 1, "second").unwrap();

        // `List(Data)`: the same shape, without a NUL terminator.
        let blobs = shapes.init_blobs(builder.arena_mut(), 2).unwrap();
        shapes.builder.set_pointer_list_data(builder.arena_mut(), blobs, 0, &[1, 2, 3]).unwrap();
        shapes.builder.set_pointer_list_data(builder.arena_mut(), blobs, 1, &[4]).unwrap();

        // `List(Enum)`: a widened primitive, so the element write is a value write.
        let kinds = shapes.init_kinds(builder.arena_mut(), 2).unwrap();
        for (index, kind) in [
            super::shapes_capnp::shapes::kind::Kind::First,
            super::shapes_capnp::shapes::kind::Kind::Second,
        ]
        .into_iter()
        .enumerate()
        {
            shapes
                .builder
                .set_primitive_list_element(builder.arena_mut(), 
                    kinds,
                    index,
                    &u16::from(kind as u16).to_le_bytes(),
                )
                .unwrap();
        }

        // `List(UInt32)`: a plain primitive list.
        let counts = shapes.init_counts(builder.arena_mut(), 3).unwrap();
        for (index, value) in [7u32, 8, 9].into_iter().enumerate() {
            shapes
                .builder
                .set_primitive_list_element(builder.arena_mut(), counts, index, &value.to_le_bytes())
                .unwrap();
        }

        let bytes = builder.to_bytes().unwrap();
        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };

        let names = shapes.get_names(&mut budget).unwrap();
        assert_eq!(names.len(), 2, "two names");
        assert_eq!(names.get(0, &mut budget).unwrap(), b"first", "name 0");
        assert_eq!(names.get(1, &mut budget).unwrap(), b"second", "name 1");

        let blobs = shapes.get_blobs(&mut budget).unwrap();
        assert_eq!(blobs.len(), 2, "two blobs");
        assert_eq!(blobs.get(0, &mut budget).unwrap(), &[1, 2, 3], "blob 0");
        assert_eq!(blobs.get(1, &mut budget).unwrap(), &[4], "blob 1");

        let kinds = shapes.get_kinds(&mut budget).unwrap();
        assert_eq!(kinds.len(), 2, "two kinds");
        // `EnumList::get` decodes through the caller's `TryFrom<u16>`, so an unknown code
        // is reported rather than defaulted.
        let first: Result<super::shapes_capnp::shapes::kind::Kind, _> = kinds.get(0);
        assert_eq!(
            first.unwrap(),
            super::shapes_capnp::shapes::kind::Kind::First,
            "kind 0"
        );
        let second: Result<super::shapes_capnp::shapes::kind::Kind, _> = kinds.get(1);
        assert_eq!(
            second.unwrap(),
            super::shapes_capnp::shapes::kind::Kind::Second,
            "kind 1"
        );

        let counts = shapes.get_counts(&mut budget).unwrap();
        assert_eq!(counts.len(), 3, "three counts");
        for (index, want) in [7u32, 8, 9].into_iter().enumerate() {
            let got = counts.element_bytes(index).unwrap();
            assert_eq!(
                u32::from_le_bytes(got.try_into().expect("4 bytes")),
                want,
                "count {index}"
            );
        }
    }

    /// Union members carry non-zero defaults, so a write exercises both the discriminant
    /// and the `value XOR default` mask at once. Getting either wrong reads back as a
    /// different member or a different value.
    #[test]
    fn defaulted_union_members_round_trip() {
        for (which, kind) in [
            (0u16, "plain"),
            (1, "flag"),
            (2, "note"),
            (3, "missing"),
        ] {
            let mut builder = Builder::new_default();
            let root = builder.init_root_struct(6, 15).unwrap();
            let shapes = super::shapes_capnp::shapes::Builder { builder: root };
            let choice = shapes.reborrow_choice();

            match which {
                0 => choice.set_plain(builder.arena_mut(), 0).unwrap(),
                1 => choice.set_flag(builder.arena_mut(), false).unwrap(),
                2 => choice.set_note(builder.arena_mut(), "changed").unwrap(),
                _ => choice.set_which(builder.arena_mut(), 
                    super::shapes_capnp::shapes::choice::ChoiceWhich::Missing,
                )
                .unwrap(),
            }
            let bytes = builder.to_bytes().unwrap();

            let (reader, mut budget) = read(&bytes);
            let root = reader.root(&mut budget).unwrap();
            let shapes = super::shapes_capnp::shapes::Reader { reader: root };
            let choice = shapes.get_choice();
            use super::shapes_capnp::shapes::choice::ChoiceWhich;
            assert_eq!(
                choice.which(),
                Some(match which {
                    0 => ChoiceWhich::Plain,
                    1 => ChoiceWhich::Flag,
                    2 => ChoiceWhich::Note,
                    _ => ChoiceWhich::Missing,
                }),
                "{kind} selects its member"
            );
            match which {
                // 500 is the default, so writing 0 must read back 0 rather than 500.
                0 => assert_eq!(choice.get_plain(), 0, "plain: 0 against a default of 500"),
                // The default is `true`, so writing `false` must read back false.
                1 => assert!(!choice.get_flag(), "flag: false against a default of true"),
                2 => assert_eq!(
                    choice.get_note(&mut budget).unwrap(),
                    b"changed",
                    "note: text against a default"
                ),
                _ => {}
            }
        }
    }

    /// An interface field is a capability table index, not a pointer to follow.
    #[test]
    fn an_interface_field_round_trips_its_index() {
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(6, 15).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };
        shapes.set_target(builder.arena_mut(), 0).unwrap();
        let bytes = builder.to_bytes().unwrap();

        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };
        assert_eq!(
            shapes.get_target().expect("a capability index"),
            0,
            "the index the sender wrote"
        );
        assert!(shapes.has_target(), "the slot is not null");
    }

    /// A list of interfaces: every element is a table index, and a written null reads
    /// back as index zero — the same value the single-field accessor reports.
    #[test]
    fn an_interface_list_round_trips_its_indices() {
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(6, 15).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };
        let list = shapes.init_targets(builder.arena_mut(), 3).unwrap();
        shapes.builder.set_pointer_list_capability(builder.arena_mut(), list, 0, 5).unwrap();
        shapes.builder.set_pointer_list_capability(builder.arena_mut(), list, 1, 7).unwrap();
        // Element 2 is left untouched: a freshly allocated list is all zero words, so it
        // must read as the canonical "no capability".
        let bytes = builder.to_bytes().unwrap();

        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };
        let targets = shapes.get_targets(&mut budget).expect("a capability list");
        assert_eq!(targets.len(), 3, "every element survived");
        assert_eq!(targets.get(0).unwrap(), 5);
        assert_eq!(targets.get(1).unwrap(), 7);
        assert_eq!(targets.get(2).unwrap(), 0, "an unwritten element is index 0");
        assert_eq!(
            targets.try_get(2).unwrap(),
            None,
            "a null element is distinguishable when asked"
        );
        assert!(shapes.has_targets(), "the slot is not null");
        assert_eq!(
            targets.iter().map(|r| r.unwrap()).collect::<Vec<_>>(),
            vec![5, 7, 0],
            "the iterator agrees with the element accessor"
        );
    }

    /// An empty interface list is legal and distinct from an unset one only by
    /// `has_targets`, exactly as for every other list field.
    #[test]
    fn an_empty_interface_list_reads_as_no_elements() {
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(6, 15).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };
        let list = shapes.init_targets(builder.arena_mut(), 0).unwrap();
        assert!(list.is_empty());
        let bytes = builder.to_bytes().unwrap();

        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };
        let targets = shapes.get_targets(&mut budget).expect("a capability list");
        assert!(targets.is_empty());
        assert!(shapes.has_targets(), "an allocated empty list is not null");
    }

    /// A capability list rejected an element that is a pointer, not an index.
    #[test]
    fn a_pointer_in_a_capability_list_is_reported() {
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(6, 15).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };
        let list = shapes.init_targets(builder.arena_mut(), 2).unwrap();
        shapes.builder.set_pointer_list_capability(builder.arena_mut(), list, 0, 3).unwrap();
        // Write a *text* into element 1: same pointer slot, wrong kind, so the reader
        // must report it rather than decode a bogus index.
        shapes.builder.set_pointer_list_text(builder.arena_mut(), list, 1, "not a capability").unwrap();
        let bytes = builder.to_bytes().unwrap();

        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };
        let targets = shapes.get_targets(&mut budget).unwrap();
        assert_eq!(targets.get(0).unwrap(), 3);
        assert!(
            matches!(
                targets.get(1),
                Err(::capnp::error::Error::NotACapability)
            ),
            "a non-capability element must not decode as an index"
        );
    }

    /// A bit list packs eight elements into a byte. Writing one element must leave the
    /// seven that share its byte alone — the reason there is a dedicated setter rather
    /// than the shared primitive one.
    #[test]
    fn a_bit_list_round_trips_and_does_not_disturb_neighbours() {
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(6, 15).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };
        // Nine elements: the ninth lands in the *second* word, so the word arithmetic is
        // exercised as well as the bit arithmetic.
        let list = shapes.init_flags(builder.arena_mut(), 9).unwrap();
        // Set every other element, including both ends of a byte's range.
        for index in [0, 2, 4, 5, 6, 8] {
            shapes.builder.set_bool_list_element(builder.arena_mut(), list, index, true).unwrap();
        }
        let bytes = builder.to_bytes().unwrap();

        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };
        let flags = shapes.get_flags(&mut budget).expect("a bool list");
        assert_eq!(flags.len(), 9);
        let expected = [true, false, true, false, true, true, true, false, true];
        assert_eq!(
            flags.iter().collect::<Vec<_>>(),
            expected.to_vec(),
            "every bit survived, and no neighbour was clobbered"
        );
        // A bit beyond the end reads as the default rather than panicking.
        assert!(!flags.get(9), "an out-of-range bit is false");
    }

    /// An enum field with a non-zero default stores `value XOR default`. Writing the
    /// non-default enumerant is the case that fails without it: the logical code 0
    /// would be stored as 0, and the reader would XOR the default back and report
    /// `second` — so the write would silently be lost.
    #[test]
    fn a_defaulted_enum_round_trips_both_extremes() {
        use super::shapes_capnp::shapes::kind::Kind;

        for written in [Kind::First, Kind::Second, Kind::Third] {
            let mut builder = Builder::new_default();
            let root = builder.init_root_struct(6, 15).unwrap();
            let shapes = super::shapes_capnp::shapes::Builder { builder: root };
            shapes.set_kind_default(builder.arena_mut(), written).unwrap();
            let bytes = builder.to_bytes().unwrap();

            let (reader, mut budget) = read(&bytes);
            let root = reader.root(&mut budget).unwrap();
            let shapes = super::shapes_capnp::shapes::Reader { reader: root };
            assert_eq!(
                shapes.get_kind_default(),
                Some(written),
                "a defaulted enum field must read back what was written, for every member"
            );
        }
    }

    /// The same field, written into a differently shaped struct: the *wire* word has to
    /// carry the XOR, not just our own round trip. `first` (code 0) against a default of
    /// `second` (code 1) must store 1, which is what a peer computing `value XOR default`
    /// expects.
    #[test]
    fn a_defaulted_enum_stores_the_xored_code() {
        use super::shapes_capnp::shapes::kind::Kind;

        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(6, 15).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };
        shapes.set_kind_default(builder.arena_mut(), Kind::First).unwrap();
        let bytes = builder.to_bytes().unwrap();

        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        // Slot 18 in the data section, read raw: no generated accessor, no XOR.
        assert_eq!(
            root.get_u16(18),
            1,
            "value 0 XOR default 1 must be stored as 1"
        );
    }

    /// A union member that is a list. Initializing it must *select* it: allocating the
    /// list without writing the discriminant leaves `which()` reporting the previous
    /// member, so the list is unreachable through the union and the write is lost.
    #[test]
    fn initializing_a_union_list_member_selects_it() {
        use super::shapes_capnp::shapes::list_choice::ListChoiceWhich;

        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(6, 15).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };
        let choice = shapes.reborrow_list_choice();
        assert_eq!(choice.which(builder.arena_mut()), Some(ListChoiceWhich::Nothing), "the zero member");

        // A primitive-element list member.
        let counts = choice.init_list_counts(builder.arena_mut(), 3).unwrap();
        assert_eq!(
            choice.which(builder.arena_mut()),
            Some(ListChoiceWhich::ListCounts),
            "initializing the list must select its member"
        );
        for (index, value) in [7u32, 8, 9].iter().enumerate() {
            choice
                .builder
                .set_primitive_list_element(builder.arena_mut(), counts, index, &value.to_le_bytes())
                .unwrap();
        }

        // Write a different member, then come back: the discriminant must follow.
        choice.init_list_names(builder.arena_mut(), 0).unwrap();
        assert_eq!(choice.which(builder.arena_mut()), Some(ListChoiceWhich::ListNames));

        let bytes = builder.to_bytes().unwrap();
        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };
        let choice = shapes.get_list_choice();
        assert_eq!(
            choice.which(),
            Some(ListChoiceWhich::ListNames),
            "the last member written is the one reported"
        );
        assert_eq!(
            choice.get_list_names(&mut budget).unwrap().len(),
            0,
            "the empty list survived"
        );
    }

    /// The same for a struct-element union member, which already worked: this pins that
    /// the two paths stay consistent rather than only that one of them is right.
    #[test]
    fn a_union_struct_member_and_a_union_list_member_both_select() {
        use super::shapes_capnp::shapes::list_choice::ListChoiceWhich;

        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(6, 15).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };
        let choice = shapes.reborrow_list_choice();

        // Struct member first: `init_list_child` writes the discriminant.
        let child = choice.init_list_child(builder.arena_mut(), ).unwrap();
        child.set_id(builder.arena_mut(), 42).unwrap();
        assert_eq!(choice.which(builder.arena_mut()), Some(ListChoiceWhich::ListChild));

        // Then a list member: it must overwrite the discriminant, and the child body
        // stays in the message harmlessly (a union reuses the slot).
        let counts = choice.init_list_counts(builder.arena_mut(), 2).unwrap();
        assert_eq!(choice.which(builder.arena_mut()), Some(ListChoiceWhich::ListCounts));
        for (index, value) in [1u32, 2].iter().enumerate() {
            choice
                .builder
                .set_primitive_list_element(builder.arena_mut(), counts, index, &value.to_le_bytes())
                .unwrap();
        }

        let bytes = builder.to_bytes().unwrap();
        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };
        let choice = shapes.get_list_choice();
        assert_eq!(choice.which(), Some(ListChoiceWhich::ListCounts));
        let counts = choice.get_list_counts(&mut budget).unwrap();
        assert_eq!(counts.len(), 2);
        let primitive =
            ::capnp::wire::PrimitiveListReader::<u32>::new(counts.body(), &reader).unwrap();
        assert_eq!(primitive.get(0), 1u32);
        assert_eq!(primitive.get(1), 2u32);
    }

    /// A union member that is a *list of structs*: the struct-element branch of the
    /// list initializer emits its own selection, separate from the primitive branch.
    /// Without a test here, dropping one of the two emissions goes unnoticed.
    #[test]
    fn initializing_a_union_struct_list_member_selects_it() {
        use super::shapes_capnp::shapes::list_choice::ListChoiceWhich;

        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(6, 15).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };
        let choice = shapes.reborrow_list_choice();

        let children = choice.init_list_children(builder.arena_mut(), 2).unwrap();
        assert_eq!(
            choice.which(builder.arena_mut()),
            Some(ListChoiceWhich::ListChildren),
            "the struct-list branch must select its member too"
        );
        children[0].set_id(builder.arena_mut(), 100).unwrap();
        children[0].set_name(builder.arena_mut(), "first").unwrap();
        children[1].set_id(builder.arena_mut(), 200).unwrap();

        let bytes = builder.to_bytes().unwrap();
        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };
        let choice = shapes.get_list_choice();
        assert_eq!(choice.which(), Some(ListChoiceWhich::ListChildren));
        let list = choice.get_list_children(&mut budget).unwrap();
        assert_eq!(list.len(), 2);
        // The generated struct-list view hands back the element's own `Reader`.
        let child = list.get(0, &mut budget).unwrap();
        assert_eq!(child.get_id(), 100);
        assert_eq!(child.get_name(&mut budget).unwrap(), b"first");
    }

    /// `List(List(Struct))`: the outer list holds pointer elements, and each has to be
    /// initialized as an inline-composite body. Before `init_struct_list_element` existed
    /// the outer list could be allocated and then never filled, which is the shape of a
    /// silent data loss rather than an error.
    #[test]
    fn a_nested_struct_list_round_trips() {
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(6, 15).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };
        let outer = shapes.init_rows(builder.arena_mut(), 2).unwrap();
        assert_eq!(outer.element_count, 2);

        // Child declares 1 data word and 1 pointer.
        let first = shapes
            .builder
            .init_struct_list_element(builder.arena_mut(), outer, 0, 2, 1, 1)
            .unwrap();
        for index in 0..2 {
            let element = shapes.builder.get_struct_element(first, index).unwrap();
            element.set_u32(builder.arena_mut(), 0, 10 + index as u32).unwrap();
            element.set_text(builder.arena_mut(), 0, &format!("row0-{index}")).unwrap();
        }

        // The second row is empty: a legal nested list with zero elements.
        let second = shapes
            .builder
            .init_struct_list_element(builder.arena_mut(), outer, 1, 0, 1, 1)
            .unwrap();
        assert_eq!(second.element_count, 0);

        let bytes = builder.to_bytes().unwrap();

        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };
        let rows = shapes.get_rows(&mut budget).expect("the outer list");
        assert_eq!(rows.len(), 2);

        let first_row = rows.get(0, &mut budget).expect("the first row");
        assert_eq!(first_row.element_count, 2);
        // Read the first element through the generated struct reader: this checks that
        // the tag's stride and the inner body offset line up.
        let mut inner_budget = ::capnp::message::Budget::new(64);
        let inner = ::capnp::wire::StructList::new(first_row, &reader).expect("an inner list");
        let element = inner.get(0, &mut inner_budget).expect("the first element");
        let child = super::shapes_capnp::shapes::child::Reader { reader: element };
        assert_eq!(child.get_id(), 10);
        assert_eq!(
            child.get_name(&mut inner_budget).expect("a name"),
            b"row0-0"
        );

        let second_row = rows.get(1, &mut budget).expect("the second row");
        assert_eq!(second_row.element_count, 0, "the empty nested list survived");
    }

    /// A dynamic write produces the same bytes the generated setters do.
    ///
    /// That is the property the read side already has and the write side has to match:
    /// a field written by name must land where the schema says, with the same
    /// `value XOR default` encoding and the same union selection. Comparing the bytes
    /// against the generated builder is what makes the claim checkable — comparing the
    /// decoded values would also pass if both were wrong in the same way.
    #[test]
    fn a_dynamic_write_matches_the_generated_setters() {
        use ::capnp::schema::{DynamicStructBuilder, Value};

        // Written through the generated setters, for reference bytes.
        let mut reference = Builder::new_default();
        let root = reference.init_root_struct(6, 15).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };
        shapes.set_u8_field(reference.arena_mut(), 42).unwrap();
        shapes.set_i32_field(reference.arena_mut(), -7).unwrap();
        shapes.set_u16_default(reference.arena_mut(), 1200).unwrap();
        shapes.set_f64_field(reference.arena_mut(), 2.5).unwrap();
        shapes.set_target(reference.arena_mut(), 0).unwrap();
        shapes.set_kind_default(reference.arena_mut(), 
            super::shapes_capnp::shapes::kind::Kind::First,
        ).unwrap();
        let expected = reference.to_bytes().unwrap();

        // The same fields, written by name and index through the schema.
        let mut dynamic_message = Builder::new_default();
        let root = dynamic_message.init_root_struct(6, 15).unwrap();
        let dynamic = DynamicStructBuilder::new(
            root,
            &super::shapes_capnp::shapes::SHAPES_SCHEMA,
        );
        dynamic.set(dynamic_message.arena_mut(), "u8Field", &Value::UInt(42)).unwrap();
        dynamic.set(dynamic_message.arena_mut(), "i32Field", &Value::Int(-7)).unwrap();
        dynamic.set(dynamic_message.arena_mut(), "u16Default", &Value::UInt(1200)).unwrap();
        dynamic.set(dynamic_message.arena_mut(), "f64Field", &Value::Float(2.5)).unwrap();
        dynamic.set(dynamic_message.arena_mut(), "target", &Value::Capability(0)).unwrap();
        // `kindDefault` declares `second`, so writing `first` (code 0) stores 1.
        dynamic.set(dynamic_message.arena_mut(), "kindDefault", &Value::UInt(0)).unwrap();
        let actual = dynamic_message.to_bytes().unwrap();

        assert_eq!(
            actual, expected,
            "the dynamic write must produce the generated write's bytes"
        );
    }

    /// A dynamic write selects the union member it writes.
    ///
    /// Union members share storage, so a write that skipped the discriminant would leave
    /// the previous member selected and the value attributed to it.
    #[test]
    fn a_dynamic_write_selects_its_union_member() {
        use ::capnp::schema::{DynamicStructBuilder, Type, Value};

        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(6, 15).unwrap();
        let shapes =
            DynamicStructBuilder::new(root, &super::shapes_capnp::shapes::SHAPES_SCHEMA);

        // `choice` is a group: its members share the parent's storage, so this wraps the
        // same handle with the group's own schema.
        let choice_schema = match shapes
            .schema()
            .field("choice")
            .expect("the schema declares choice")
            .ty
        {
            Type::Group(schema) => schema,
            other => panic!("choice must be a group, got {other:?}"),
        };
        let choice = DynamicStructBuilder::new(shapes.builder(), choice_schema);
        choice.set(builder.arena_mut(), "flag", &Value::Bool(false)).unwrap();
        assert_eq!(
            choice.which(builder.arena_mut()).unwrap(),
            Some(1),
            "writing the member must select it"
        );

        let bytes = builder.to_bytes().unwrap();
        let (reader, mut budget) = read(&bytes);
        let dynamic = ::capnp::schema::read_root(
            &reader,
            &super::shapes_capnp::shapes::SHAPES_SCHEMA,
            &mut budget,
        )
        .expect("the root reads");
        let Value::Struct(read_back) = dynamic.get("choice").expect("the group reads") else {
            panic!("a group reads as a struct view");
        };
        assert_eq!(read_back.which().unwrap(), Some(1), "flag is member 1");
    }

    /// A dynamic read reaches every element kind the schema can declare.
    ///
    /// The list path dispatches on the element type, so each kind is a separate arm and
    /// only a value written through the generated builder proves the arm works.
    #[test]
    fn a_dynamic_read_reaches_every_list_element_kind() {
        use ::capnp::schema::Value;

        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(6, 15).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };

        // A struct element: reads back as a nested dynamic struct.
        let children = shapes.init_children(builder.arena_mut(), 1).unwrap();
        children[0].set_id(builder.arena_mut(), 7).unwrap();

        // A text element, written through the list setter.
        let names = shapes.init_names(builder.arena_mut(), 1).unwrap();
        shapes
            .builder
            .set_pointer_list_text(builder.arena_mut(), names, 0, "t")
            .unwrap();

        // A bool element: bit-packed, so its own arm.
        let flags = shapes.init_flags(builder.arena_mut(), 2).unwrap();
        shapes.builder.set_bool_list_element(builder.arena_mut(), flags, 0, true).unwrap();

        // A capability element: a table index.
        let targets = shapes.init_targets(builder.arena_mut(), 1).unwrap();
        shapes
            .builder
            .set_pointer_list_capability(builder.arena_mut(), targets, 0, 3)
            .unwrap();

        let bytes = builder.to_bytes().unwrap();
        let (reader, mut budget) = read(&bytes);
        let dynamic = ::capnp::schema::read_root(
            &reader,
            &super::shapes_capnp::shapes::SHAPES_SCHEMA,
            &mut budget,
        )
        .expect("the root reads");

        let Value::List(list) = dynamic.get("children").expect("children") else {
            panic!("a struct list reads as a list");
        };
        assert_eq!(list.len(), 1);
        let Value::Struct(child) = list.get(0, &mut budget).expect("element 0") else {
            panic!("a struct element reads as a struct");
        };
        assert!(matches!(child.get("id"), Ok(Value::UInt(7))));

        let Value::List(names) = dynamic.get("names").expect("names") else {
            panic!("a text list reads as a list");
        };
        assert!(matches!(
            names.get(0, &mut budget).expect("text 0"),
            Value::Text(b"t")
        ));

        let Value::List(flags) = dynamic.get("flags").expect("flags") else {
            panic!("a bool list reads as a list");
        };
        assert!(matches!(
            flags.get(0, &mut budget).expect("bit 0"),
            Value::Bool(true)
        ));

        let Value::List(targets) = dynamic.get("targets").expect("targets") else {
            panic!("a capability list reads as a list");
        };
        // The index written above, not merely "something readable": a schema table that
        // reported an interface as `Void` would also satisfy a looser assertion, which
        // is how this gap survived until the C++ comparison.
        assert!(
            matches!(
                targets.get(0, &mut budget).expect("capability 0"),
                Value::Capability(3)
            ),
            "a capability element reads its table index"
        );

        // A single interface field goes through its own arm.
        assert!(
            matches!(dynamic.get("target"), Ok(Value::Capability(0))),
            "an interface field reads its index, not `Void`"
        );
    }

    /// A dynamically-read struct prints its fields, not its wire words.
    ///
    /// The derived `Debug` would show segment ids and word indexes; what a caller
    /// looking at a message wants is the content. This asserts the shape of the output
    /// rather than its exact text, because the field order and separators are
    /// cosmetic — but a field appearing at all is not.
    #[test]
    fn a_dynamic_read_prints_its_fields() {
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(6, 15).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };
        shapes.set_u8_field(builder.arena_mut(), 42).unwrap();
        shapes.set_i32_field(builder.arena_mut(), 7).unwrap();
        shapes.set_u16_default(builder.arena_mut(), 1200).unwrap();
        shapes.set_target(builder.arena_mut(), 0).unwrap();
        // The union's setters live on the group's own view.
        let choice = shapes.reborrow_choice();
        choice.set_which(builder.arena_mut(), super::shapes_capnp::shapes::choice::ChoiceWhich::Flag).unwrap();
        choice.set_flag(builder.arena_mut(), false).unwrap();
        let bytes = builder.to_bytes().unwrap();

        let (reader, mut budget) = read(&bytes);
        let dynamic = ::capnp::schema::read_root(
            &reader,
            &super::shapes_capnp::shapes::SHAPES_SCHEMA,
            &mut budget,
        )
        .expect("the root reads");

        let printed = format!("{dynamic:?}");
        // A field name has to appear, and the value it holds rather than a variant name.
        assert!(printed.contains("u8Field"), "field names are printed: {printed}");
        assert!(printed.contains("42"), "values are printed: {printed}");
        assert!(
            printed.contains("1200"),
            "the defaulted field reads through its mask: {printed}"
        );
        // The union prints only its selected member: `plain` is not selected.
        assert!(
            !printed.contains("plain"),
            "an inactive union member must not appear: {printed}"
        );
        // A pointer field's declared default is applied, so the dynamic reader agrees
        // with the generated accessor here too: both report "unset" for an unset slot.
        assert!(
            printed.contains("textDefault: \"unset\""),
            "the declared text default must be reported: {printed}"
        );
        // Internals must not leak: no segment ids, no word indexes.
        assert!(
            !printed.contains("word_index") && !printed.contains("segment_id"),
            "the wire layout is not the content: {printed}"
        );
    }

    /// Reading an inactive union member is an error, not the active member's value.
    ///
    /// Union members share storage, so `plain` and `flag` inhabit the same slot: a
    /// dynamic reader that skips the discriminant returns whatever the selected member
    /// holds, and the caller has no way to notice. The check belongs in the reader
    /// because that is the only place the discriminant is in scope.
    ///
    /// The schema is the generated one, so the offsets are the compiler's — a hand-built
    /// table here would test my arithmetic instead.
    #[test]
    fn reading_an_inactive_union_member_is_an_error() {
        use super::shapes_capnp::shapes::choice;
        use ::capnp::schema::Value;

        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(6, 15).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };
        // Select `missing` (a Void member) and write nothing: the storage stays zero,
        // so any member read without the discriminant check would report its default
        // rather than "not selected".
        shapes
            .reborrow_choice()
            .set_which(builder.arena_mut(), choice::ChoiceWhich::Missing)
            .unwrap();
        let bytes = builder.to_bytes().unwrap();

        let (reader, mut budget) = read(&bytes);
        let dynamic =
            ::capnp::schema::read_root(&reader, &super::shapes_capnp::shapes::SHAPES_SCHEMA, &mut budget)
                .expect("the root reads");

        // The group holding the union is itself a field of the struct.
        let Value::Struct(choice) = dynamic.get("choice").expect("the group reads") else {
            panic!("a group reads as a struct view");
        };
        assert_eq!(choice.which().unwrap(), Some(3), "`missing` is the fourth member");

        // An inactive data member must be refused. `plain` is UInt16 with a default of
        // 500; reading it anyway would report 500 and look entirely plausible.
        assert!(
            matches!(choice.get("plain"), Err(::capnp::error::Error::BuildFailed(_))),
            "an inactive member has no value to report"
        );
        // A Void member has no storage at all, so it is readable when selected.
        assert!(matches!(choice.get("missing"), Ok(Value::Void)));
    }

    /// The generated schema table carries each field's default as data.
    ///
    /// A dynamic reader applies the same `value XOR default` rule the generated
    /// accessors bake into their bodies, so it needs the mask at run time. Without it
    /// every defaulted field would read as its default — a silent misread, and the one
    /// failure mode that looks correct until compared against the static read.
    ///
    /// The assertions are on the *bits*, because that is the form `FieldDefault` stores
    /// and the form the accessors take.
    #[test]
    fn the_schema_table_records_each_fields_default() {
        use super::shapes_capnp::shapes::SHAPES_SCHEMA;
        use ::capnp::schema::FieldDefault;

        let bits = |name: &str| {
            SHAPES_SCHEMA
                .field(name)
                .unwrap_or_else(|| panic!("the schema declares {name}"))
                .default
        };

        // Every width, plus the two non-integer kinds that have representable defaults.
        assert_eq!(bits("u16Default"), FieldDefault::Bits(1000));
        // `-2` as a 64-bit pattern.
        assert_eq!(bits("i64Default"), FieldDefault::Bits(18_446_744_073_709_551_614));
        // `1.5f32` is 0x3fc00000.
        assert_eq!(bits("f32Default"), FieldDefault::Bits(1_069_547_520));
        assert_eq!(bits("boolDefaultTrue"), FieldDefault::Bits(1));
        // An enum default is the enumerant's ordinal: `second` is code 1.
        assert_eq!(bits("kindDefault"), FieldDefault::Bits(1));

        // A field with no declared default has none. `boolField` is the case this
        // assertion was missing: the compiler emits a `defaultValue` struct for every
        // bool field, so reading the default's *bit* at the wrong offset made both
        // `boolField` and `boolDefaultTrue` report `Bits(1)` — a plain bool claiming a
        // default of true, which made a written `false` read back as `true`.
        assert_eq!(bits("u8Field"), FieldDefault::Zero);
        assert_eq!(bits("kindPlain"), FieldDefault::Zero);
        assert_eq!(bits("boolField"), FieldDefault::Zero);
        // A text or data default is embedded as its bytes: the table is `'static` data
        // and cannot hold a message, so the literal travels with the field.
        assert_eq!(
            bits("textDefault"),
            FieldDefault::Bytes(b"unset"),
            "the declared text default travels with the field"
        );
        // `dataDefault` declares "\x01\x02".
        assert_eq!(bits("dataDefault"), FieldDefault::Bytes(&[1, 2]));
    }

    /// A plain enum field (no declared default) must NOT be XORed: it stores the code
    /// directly. A generator that applied a mask everywhere would pass the defaulted
    /// test above and fail this one.
    #[test]
    fn a_plain_enum_field_stores_its_code_directly() {
        use super::shapes_capnp::shapes::kind::Kind;

        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(6, 15).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };
        shapes.set_kind_plain(builder.arena_mut(), Kind::Third).unwrap();
        let bytes = builder.to_bytes().unwrap();

        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        assert_eq!(root.get_u16(19), 2, "an unmasked field stores the code");
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };
        assert_eq!(shapes.get_kind_plain(), Some(Kind::Third));
    }

    /// Clearing a bit that was set must work: the setter has to clear as well as set,
    /// and a set-only implementation would leave the element true.
    #[test]
    fn a_bit_list_clears_a_previously_set_element() {
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(6, 15).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };
        let list = shapes.init_flags(builder.arena_mut(), 4).unwrap();
        for index in 0..4 {
            shapes.builder.set_bool_list_element(builder.arena_mut(), list, index, true).unwrap();
        }
        // Element 1 shares a byte with 0 and 2; clearing it must leave those set.
        shapes.builder.set_bool_list_element(builder.arena_mut(), list, 1, false).unwrap();
        let bytes = builder.to_bytes().unwrap();

        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };
        let flags = shapes.get_flags(&mut budget).unwrap();
        assert_eq!(
            flags.iter().collect::<Vec<_>>(),
            vec![true, false, true, true],
            "clearing one bit preserved the others"
        );
    }
}
"#;

#[test]
fn every_field_shape_survives_a_write_and_read_back() {
    if !capnpc::command::capnp_available() {
        eprintln!("skipping: the `capnp` executable is not available");
        return;
    }

    let dir = std::env::temp_dir().join("capnpc_shapes_e2e");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();

    let schema = dir.join("shapes.capnp");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join(SCHEMA);
    assert!(
        source.exists(),
        "the vendored schema is missing at {}",
        source.display()
    );
    std::fs::copy(&source, &schema).expect("the shapes schema is vendored");

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let capnp_path = root.join("capnp").display().to_string();
    let capnpc_path = Path::new(env!("CARGO_MANIFEST_DIR")).display().to_string();
    // The schema declares an interface, so the generated client and server reference
    // `capnp_rpc`. A shape test that avoided it would not be testing interface fields.
    let rpc_path = root.join("capnp-rpc").display().to_string();

    std::fs::write(
        dir.join("Cargo.toml"),
        format!(
            r#"[package]
name = "shapes-e2e"
version = "0.0.0"
edition = "2021"

[workspace]

[dependencies]
capnp = {{ path = "{capnp_path}" }}
capnp-rpc = {{ path = "{rpc_path}" }}

[build-dependencies]
capnpc = {{ path = "{capnpc_path}" }}
"#
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("build.rs"),
        r#"fn main() {
    capnpc::CompilerCommand::new()
        .file("shapes.capnp")
        .run()
        .expect("the shapes schema compiles");
}
"#,
    )
    .unwrap();
    std::fs::write(dir.join("src/lib.rs"), LIB).unwrap();

    let status = std::process::Command::new(env!("CARGO"))
        .args(["test", "--quiet"])
        .current_dir(&dir)
        .status()
        .expect("spawn cargo");
    assert!(
        status.success(),
        "every shape must survive a write and read back (see {} )",
        dir.display()
    );
}
