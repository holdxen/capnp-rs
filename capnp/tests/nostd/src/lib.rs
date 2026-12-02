//! Exercises the runtime with `no_std + alloc`.
//!
//! This is a separate crate rather than an integration test because a `#![no_std]`
//! crate has different prelude rules: anything that accidentally relies on `std` fails
//! to compile here and cannot hide behind the test harness.
//!
//! Note `extern crate alloc` is absent on purpose: the runtime declares it internally,
//! so this crate only needs `#![no_std]` to prove the boundary is real. If a future
//! change makes the runtime reach for `std`, this crate stops compiling.
#![no_std]

use capnp::message::{Budget, Builder, Reader};

/// Builds a message, serializes it, and reads the field back.
///
/// # Panics
/// Panics when any step fails, which in a test crate means a regression.
pub fn round_trip() {
    let builder = Builder::new_default();
    let root = builder.init_root_struct(1, 0).expect("allocate root");
    root.set_u32(0, 0x1234).expect("write field");
    let bytes = builder.to_bytes().expect("serialize");

    let reader = Reader::new(&bytes).expect("parse");
    let mut budget = Budget::new(64);
    let root = reader.root(&mut budget).expect("resolve root");
    assert_eq!(root.get_u32(0), 0x1234);
}

/// Packs a message and unpacks it again.
///
/// # Panics
/// Panics when the packed round-trip does not reproduce the input.
pub fn packed_round_trip() {
    let builder = Builder::new_default();
    let root = builder.init_root_struct(1, 0).expect("allocate root");
    root.set_u32(0, 7).expect("write field");
    let bytes = builder.to_bytes().expect("serialize");

    let packed = capnp::serialize_packed::write_message_bytes(&bytes);
    let back = capnp::serialize_packed::read_message_bytes(&packed, usize::MAX).expect("unpack");
    assert_eq!(back, bytes);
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
}
