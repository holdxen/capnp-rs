//! List-type edge cases that upstream's tests do not cover.
//!
//! The happy paths for every list type are exercised by `test_lists`,
//! `test_complex_list` and `test_list_list_set_elem` in the parent module. What is
//! missing upstream is the *failure* side: an enumerant the schema does not define,
//! a list of the wrong element type, an index past the end, and a nesting limit that
//! stops a nested list. Those are the cases a peer can actually send.
//!
//! Ported from `capnp-rs`, whose raw `EnumList` returned `Err(Some(code))` for an
//! unknown enumerant.
//!
//! The messages are built with the writer and carried through `TestAnyPointer`, whose
//! `AnyPointer` field can hold one type and be read back as another, so the wrong-type
//! reads have a genuine message rather than hand-encoded words.

use capnp::message::{Budget, ReaderOptions};
use capnp::serialize;
use capnp::text_list;

use crate::test_capnp::{AnEnum, test_any_pointer, test_complex_list};

/// A serialized `TestAnyPointer` whose `AnyPointer` field holds the given value.
fn message_with_pointer(set: impl FnOnce(capnp::any_pointer::Builder<'_>)) -> Vec<u8> {
    let mut message = capnp::message::Builder::new_default();
    {
        let root = message.init_root::<test_any_pointer::Builder<'_>>();
        set(root.init_any_pointer_field());
    }
    serialize::write_message_to_words(&message)
}

fn reader(bytes: &[u8]) -> capnp::message::Reader<capnp::serialize::OwnedSegments> {
    serialize::read_message(bytes, ReaderOptions::new()).unwrap()
}

/// An enum code with no matching variant must be reported, not fabricated.
///
/// `AnEnum` has variants 0..=3 and the writer can only produce those, so the code 5
/// is written as a raw `UInt16` list through `AnyPointer` and read back as the enum
/// list. `NotInSchema` carries the code the peer sent.
#[test]
fn an_enum_code_without_a_variant_is_reported() {
    // A UInt16 list holding codes 0, 1, 5.
    let bytes = message_with_pointer(|mut any| {
        let mut list: capnp::primitive_list::Builder<'_, u16> = any.reborrow().initn_as(3);
        list.set(0, 0);
        list.set(1, 1);
        list.set(2, 5);
    });
    let reader = reader(&bytes);
    let mut budget = Budget::unbounded();
    let root = reader
        .get_root_with_budget::<test_any_pointer::Reader<'_>>(&mut budget)
        .unwrap();
    let list = root
        .get_any_pointer_field()
        .get_as::<capnp::enum_list::Reader<'_, AnEnum>>(&mut budget)
        .unwrap();
    assert_eq!(list.len(), 3);
    assert_eq!(list.get(0), Ok(AnEnum::Foo));
    assert_eq!(list.get(1), Ok(AnEnum::Bar));
    assert_eq!(
        list.get(2),
        Err(capnp::NotInSchema(5)),
        "an unknown enumerant is an error, not a fabricated variant"
    );
    assert_eq!(list.try_get(2), Some(Err(capnp::NotInSchema(5))));
    assert_eq!(list.try_get(3), None, "past the end");
}

/// A `List(UInt16)` is not a `List(Text)` and must not be read as one.
///
/// The element size differs (TwoBytes vs Byte), which is what the reader checks. A
/// reader that only looked at the element count would hand back a wrong view of the
/// same bytes.
#[test]
fn a_list_of_the_wrong_element_type_is_rejected() {
    let bytes = message_with_pointer(|mut any| {
        let mut list: capnp::primitive_list::Builder<'_, u16> = any.reborrow().initn_as(3);
        list.set(0, 0);
        list.set(1, 1);
        list.set(2, 5);
    });
    let reader = reader(&bytes);
    let mut budget = Budget::unbounded();
    let root = reader
        .get_root_with_budget::<test_any_pointer::Reader<'_>>(&mut budget)
        .unwrap();
    let err = root
        .get_any_pointer_field()
        .get_as::<text_list::Reader<'_>>(&mut budget)
        .unwrap_err();
    assert!(
        matches!(
            err.kind,
            capnp::ErrorKind::MessageContainsListWithIncompatibleElementType
        ),
        "a two-byte list read as text must be rejected, got {err:?}"
    );
}

/// `try_get` reports a missing index as `None` rather than panicking.
///
/// The checked form is what callers should use when the length came from a peer;
/// `get` documents that it panics, and that is asserted in a `#[should_panic]`
/// companion so the contract stays visible.
#[test]
fn an_index_past_the_end() {
    let bytes = message_with_pointer(|mut any| {
        let mut list: capnp::enum_list::Builder<'_, AnEnum> = any.reborrow().initn_as(3);
        list.set(0, AnEnum::Foo);
        list.set(1, AnEnum::Bar);
        list.set(2, AnEnum::Baz);
    });
    let reader = reader(&bytes);
    let mut budget = Budget::unbounded();
    let root = reader
        .get_root_with_budget::<test_any_pointer::Reader<'_>>(&mut budget)
        .unwrap();
    let list = root
        .get_any_pointer_field()
        .get_as::<capnp::enum_list::Reader<'_, AnEnum>>(&mut budget)
        .unwrap();
    assert_eq!(list.try_get(2), Some(Ok(AnEnum::Baz)), "the last element");
    assert_eq!(list.try_get(3), None, "one past the end is None");
    assert_eq!(list.try_get(u32::MAX), None, "far past the end is None");
}

#[test]
#[should_panic(expected = "index < self.len()")]
fn get_panics_past_the_end() {
    let bytes = message_with_pointer(|mut any| {
        let mut list: capnp::enum_list::Builder<'_, AnEnum> = any.reborrow().initn_as(3);
        list.set(0, AnEnum::Foo);
        list.set(1, AnEnum::Bar);
        list.set(2, AnEnum::Baz);
    });
    let reader = reader(&bytes);
    let mut budget = Budget::unbounded();
    let root = reader
        .get_root_with_budget::<test_any_pointer::Reader<'_>>(&mut budget)
        .unwrap();
    let list = root
        .get_any_pointer_field()
        .get_as::<capnp::enum_list::Reader<'_, AnEnum>>(&mut budget)
        .unwrap();
    let _ = list.get(3);
}

/// The nesting limit stops a list reached through another list.
///
/// A budget that allows the root read but not one more level must fail when the
/// reader enters `List(List(Int32))`, rather than reading it with no limit at all.
#[test]
fn nesting_limit_applies_to_a_nested_list() {
    // Build the message with the writer, so the nested list really is nested.
    let mut message = capnp::message::Builder::new_default();
    {
        let mut root = message.init_root::<test_complex_list::Builder<'_>>();
        let mut lists = root.reborrow().init_prim_list_list(1);
        let mut inner = lists.reborrow().init(0, 3);
        inner.set(0, 7);
        inner.set(1, 8);
        inner.set(2, 9);
    }
    let bytes = serialize::write_message_to_words(&message);
    let reader = serialize::read_message(bytes.as_slice(), ReaderOptions::new()).unwrap();

    // Each object entered costs a level: the root struct, the outer list, then the
    // inner list. A limit of 3 is enough.
    let mut roomy = Budget::unbounded();
    roomy.nesting_limit(3);
    let root = reader
        .get_root_with_budget::<test_complex_list::Reader<'_>>(&mut roomy)
        .unwrap();
    let outer = root.get_prim_list_list(&mut roomy).unwrap();
    assert_eq!(outer.get(&mut roomy, 0).unwrap().len(), 3);

    // A limit of 2 leaves one level after the root and the outer list, so entering
    // the inner list fails. The budget's limit has to reach the read path for this
    // to hold; before the fix the arena's own limit was used and 2 also passed.
    let mut shallow = Budget::unbounded();
    shallow.nesting_limit(2);
    let root = reader
        .get_root_with_budget::<test_complex_list::Reader<'_>>(&mut shallow)
        .unwrap();
    let outer = root.get_prim_list_list(&mut shallow).unwrap();
    let err = outer.get(&mut shallow, 0).unwrap_err();
    assert!(
        matches!(err.kind, capnp::ErrorKind::NestingLimitExceeded),
        "expected NestingLimitExceeded, got {err:?}"
    );
}
