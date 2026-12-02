//! Integration tests for the remaining list types (P2 wrap-up): text lists, data
//! lists, any-pointer lists, list lists, and enum lists — all reached through
//! `StructReader` pointer fields.

use capnp::error::Error;
use capnp::message::{Budget, Reader};
use capnp::wire::{DataList, EnumList, ListList, TextList};

mod support;
use support::{list_ptr, one_segment, struct_ptr};

/// Root struct with 5 pointer slots, one for each list type under test.
///
/// Segment layout:
///   0: root struct pointer (0 data words, 5 pointers) -> body at word 1
///   1..5: pointer slots 0..4
///   6: slot 0 -> text list (pointer elements, 2 items)  body at word 6
///   7,8:   text-list element pointers -> byte lists at words 11, 12
///   9: slot 1 -> data list (2 items)                     body at word 9
///  10:     (data-list element pointer) -> byte list at word 13
///  11:     "a\0"
///  12:     "bb\0"
///  13:     data bytes for the single data element
///  14: slot 2 -> any-pointer list (2 items)               body at word 14
///  15,16:  element pointers -> structs at words 19, 20
///  17: slot 3 -> list list (2 items)                       body at word 17
///  18:     inner list pointers -> byte lists at 22, 23
///  19,20:  struct bodies for the any-pointer list
///  21: slot 4 -> enum list (u16, 3 items)                  body at word 21
///  22,23:  inner byte lists for the list list
fn all_lists_message() -> Vec<u8> {
    let mut words = [0u64; 24];

    // Root: 0 data words, 5 pointers. Body starts at word 1, so slots are 1..5.
    words[0] = struct_ptr(0, 0, 5);

    // ---- slot 0 (word 1): text list -> body at word 6, 2 pointer elements
    words[1] = list_ptr(6 - (1 + 1), 6, 2);
    // element 0 (word 6) -> byte list at word 11
    words[6] = list_ptr(11 - (6 + 1), 2, 2);
    // element 1 (word 7) -> byte list at word 12
    words[7] = list_ptr(12 - (7 + 1), 2, 3);
    words[11] = u64::from_le_bytes(*b"a\0\0\0\0\0\0\0");
    words[12] = u64::from_le_bytes(*b"bb\0\0\0\0\0\0");

    // ---- slot 1 (word 2): data list -> body at word 9, 2 pointer elements
    words[2] = list_ptr(9 - (2 + 1), 6, 2);
    // element 0 -> byte blob at word 13
    words[9] = list_ptr(13 - (9 + 1), 2, 3);
    // element 1 is a null pointer: reads as empty data.
    words[10] = 0;
    words[13] = u64::from_le_bytes([1, 2, 3, 0, 0, 0, 0, 0]);

    // ---- slot 2 (word 3): any-pointer list -> body at word 14, 2 pointer elements
    words[3] = list_ptr(14 - (3 + 1), 6, 2);
    // element 0 -> struct at word 19 (1 data word)
    words[14] = struct_ptr(19 - (14 + 1), 1, 0);
    // element 1 -> struct at word 20 (1 data word)
    words[15] = struct_ptr(20 - (15 + 1), 1, 0);
    words[19] = 111;
    words[20] = 222;

    // ---- slot 3 (word 4): list list -> body at word 16, 2 pointer elements
    // Body at word 16 means element slots are words 16 and 17.
    words[4] = list_ptr(16 - (4 + 1), 6, 2);
    // element 0 (word 16) -> byte list at word 22
    words[16] = list_ptr(22 - (16 + 1), 2, 2);
    // element 1 (word 17) -> byte list at word 23
    words[17] = list_ptr(23 - (17 + 1), 2, 2);
    words[22] = u64::from_le_bytes([7, 8, 0, 0, 0, 0, 0, 0]);
    words[23] = u64::from_le_bytes([9, 10, 0, 0, 0, 0, 0, 0]);

    // ---- slot 4 (word 5): enum list (u16, 3 elements) -> body at word 21
    words[5] = list_ptr(21 - (5 + 1), 3, 3);
    words[21] = u64::from_le_bytes([0, 0, 1, 0, 5, 0, 0, 0]); // codes 0, 1, 5

    one_segment(&words)
}

/// A two-variant enum used to exercise the unknown-enumerant path: code 5 has no
/// matching variant, so decoding it must fail with `Err(Some(5))`.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
#[repr(u16)]
enum Colored {
    Red = 0,
    Green = 1,
}

impl TryFrom<u16> for Colored {
    type Error = u16;
    fn try_from(v: u16) -> Result<Self, u16> {
        match v {
            0 => Ok(Self::Red),
            1 => Ok(Self::Green),
            other => Err(other),
        }
    }
}

fn with_root<F>(f: F)
where
    F: FnOnce(&Reader<'_>, &mut Budget, capnp::message::StructReader<'_, '_>),
{
    let bytes = all_lists_message();
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(4096);
    let root = reader.root(&mut budget).unwrap();
    f(&reader, &mut budget, root);
}

#[test]
fn text_list_elements() {
    with_root(|_reader, budget, root| {
        let list: TextList<'_, '_> = root.get_text_list(0, budget).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list.get(0, budget).unwrap(), b"a");
        assert_eq!(list.get(1, budget).unwrap(), b"bb");
    });
}

#[test]
fn data_list_elements() {
    with_root(|_reader, budget, root| {
        let list: DataList<'_, '_> = root.get_data_list(1, budget).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list.get(0, budget).unwrap(), &[1, 2, 3]);
        // A null element reads as an empty blob rather than failing.
        assert_eq!(list.get(1, budget).unwrap(), b"");
    });
}

#[test]
fn any_pointer_list_elements() {
    with_root(|_reader, budget, root| {
        let list = root.get_any_pointer_list(2, budget).unwrap();
        assert_eq!(list.len(), 2);
        assert!(!list.is_null(0));
        let e0 = list.get_struct(0, budget).unwrap();
        let e1 = list.get_struct(1, budget).unwrap();
        assert_eq!(e0.get_u64(0), 111);
        assert_eq!(e1.get_u64(0), 222);
    });
}

#[test]
fn list_list_inner_lists() {
    with_root(|reader, budget, root| {
        let outer: ListList<'_, '_> = root.get_list_list(3, budget).unwrap();
        assert_eq!(outer.len(), 2);

        let inner0 = outer.get(0, budget).unwrap();
        assert_eq!(inner0.element_count, 2);
        let bytes0 = capnp::wire::as_byte_slice(inner0, reader).unwrap();
        assert_eq!(bytes0, &[7, 8]);

        let inner1 = outer.get(1, budget).unwrap();
        let bytes1 = capnp::wire::as_byte_slice(inner1, reader).unwrap();
        assert_eq!(bytes1, &[9, 10]);
    });
}

#[test]
fn enum_list_codes_and_unknown_values() {
    with_root(|_reader, budget, root| {
        let list: EnumList<'_, '_> = root.get_enum_list(4, budget).unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(list.get_u16(0), Some(0));
        assert_eq!(list.get_u16(1), Some(1));
        assert_eq!(list.get_u16(2), Some(5));

        // An unknown code surfaces as Err(Some(code)) when converted through a Rust
        // enum with fewer variants (see `Colored` at module scope).
        let list: EnumList<'_, '_> = root.get_enum_list(4, budget).unwrap();
        assert_eq!(list.get::<Colored>(0), Ok(Colored::Red));
        assert_eq!(list.get::<Colored>(1), Ok(Colored::Green));
        assert_eq!(list.get::<Colored>(2), Err(Some(5)));
    });
}

#[test]
fn wrong_list_type_is_rejected() {
    with_root(|_reader, budget, root| {
        // Slot 4 holds a u16 enum list, which cannot be a text list.
        assert_eq!(root.get_text_list(4, budget).unwrap_err(), Error::NotAList);
    });
}

#[test]
fn out_of_range_element_is_an_error() {
    with_root(|_reader, budget, root| {
        let list: TextList<'_, '_> = root.get_text_list(0, budget).unwrap();
        assert_eq!(list.get(2, budget).unwrap_err(), Error::OutOfBounds);
    });
}

#[test]
fn nesting_limit_applies_to_nested_lists() {
    let bytes = all_lists_message();
    let reader = Reader::new(&bytes).unwrap();
    // Enough for the root only, so any pointer follow must fail.
    let mut budget = Budget::with_nesting(4096, 1);
    let root = reader.root(&mut budget).unwrap();
    assert_eq!(
        root.get_text_list(0, &mut budget).unwrap_err(),
        Error::NestingLimitExceeded
    );
}
