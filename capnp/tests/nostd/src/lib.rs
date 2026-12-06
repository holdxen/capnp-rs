//! Exercises the runtime with `no_std + alloc`.
//!
//! This is a separate crate rather than an integration test because a `#![no_std]`
//! crate has different prelude rules: anything that accidentally relies on `std` fails
//! to compile here and cannot hide behind the test harness.
//!
//! Note `extern crate alloc` is absent on purpose: the runtime declares it internally,
//! so this crate only needs `#![no_std]` to prove the boundary is real. If a future
//! change makes the runtime reach for `std`, this crate stops compiling.
//!
//! Ported from `capnp-rs`, rewritten against this fork's API: generated setters take
//! a budget, the reader entry point is `read_message_from_flat_slice`, and the
//! dynamic path goes through a generated schema.

#![no_std]

extern crate alloc;

use capnp::message::{Budget, Builder};
use capnp::schema_capnp::enumerant;
use capnp::serialize;

/// Builds a message, serializes it, and reads the fields back.
///
/// # Panics
/// Panics when any step fails, which in a test crate means a regression.
pub fn round_trip() {
    let mut builder = Builder::new_default();
    let mut root = builder.init_root::<enumerant::Builder<'_>>();
    root.set_code_order(0x1234);
    root.set_name("nostd");

    let bytes = serialize::write_message_to_words(&builder);
    let reader = serialize::read_message_from_flat_slice(&mut bytes.as_slice(), Default::default())
        .expect("the message parses");
    let mut budget = Budget::new(Some(64));
    let root = reader
        .get_root_with_budget::<enumerant::Reader<'_>>(&mut budget)
        .expect("the root resolves");
    assert_eq!(root.get_code_order(), 0x1234);
    assert_eq!(root.get_name(&mut budget).expect("the name"), "nostd");
}

/// Packs a message and unpacks it again.
///
/// # Panics
/// Panics when the packed round-trip does not reproduce the input.
pub fn packed_round_trip() {
    let mut builder = Builder::new_default();
    let mut root = builder.init_root::<enumerant::Builder<'_>>();
    root.set_code_order(7);

    // Pack into a `Vec` through the streaming writer, then unpack it again.
    let mut packed = alloc::vec::Vec::new();
    capnp::serialize_packed::write_message(&mut packed, &builder).expect("pack");
    let reader = capnp::serialize_packed::read_message(&mut packed.as_slice(), Default::default())
        .expect("unpack");
    let mut budget = Budget::new(Some(64));
    let root = reader
        .get_root_with_budget::<enumerant::Reader<'_>>(&mut budget)
        .expect("the root resolves");
    assert_eq!(root.get_code_order(), 7);
}

/// Reads a message through the schema-driven path, with no `std`.
///
/// Reflection is the one part of the runtime that builds values rather than borrowing
/// them, and it formats them for `Debug`. Neither needs the standard library, and this
/// proves it. The generated reader converts into the dynamic one through the
/// `Introspect` implementation that `capnpc` emits.
///
/// # Panics
/// Panics when any step fails.
pub fn dynamic_read() {
    use capnp::dynamic_struct;
    use capnp::dynamic_value;

    let mut builder = Builder::new_default();
    let mut root = builder.init_root::<enumerant::Builder<'_>>();
    root.set_code_order(1000);

    let bytes = serialize::write_message_to_words(&builder);
    let reader = serialize::read_message_from_flat_slice(&mut bytes.as_slice(), Default::default())
        .expect("the message parses");
    let mut budget = Budget::new(Some(64));
    let root = reader
        .get_root_with_budget::<enumerant::Reader<'_>>(&mut budget)
        .expect("the root resolves");

    let dynamic: dynamic_value::Reader<'_> = root.into();
    let structure = dynamic.downcast::<dynamic_struct::Reader<'_>>();
    // `codeOrder` is a UInt16 data field; reading it by name goes through the schema.
    match structure.get_named(&mut budget, "codeOrder") {
        Ok(dynamic_value::Reader::UInt16(value)) => assert_eq!(value, 1000),
        other => panic!("expected a UInt16, got {other:?}"),
    }
}

#[cfg(test)]
mod tests {
    /// The `no_std` build must round-trip a message like the `std` build does.
    #[test]
    fn message_round_trip_works_without_std() {
        super::round_trip();
    }

    /// Packed encoding must also work without `std`.
    #[test]
    fn packed_round_trip_works_without_std() {
        super::packed_round_trip();
    }

    /// Reflection must work without `std` too.
    #[test]
    fn dynamic_read_works_without_std() {
        super::dynamic_read();
    }
}
