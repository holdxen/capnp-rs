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
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(1, 0).expect("allocate root");
    root.set_u32(builder.arena_mut(), 0, 0x1234)
        .expect("write field");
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
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(1, 0).expect("allocate root");
    root.set_u32(builder.arena_mut(), 0, 7)
        .expect("write field");
    let bytes = builder.to_bytes().expect("serialize");

    let packed = capnp::serialize_packed::write_message_bytes(&bytes);
    let back = capnp::serialize_packed::read_message_bytes(&packed, usize::MAX).expect("unpack");
    assert_eq!(back, bytes);
}

/// Reads a message through the schema-driven path, with no `std`.
///
/// Reflection is the one part of the runtime that builds values rather than borrowing
/// them — `Value`, `DynamicStruct`, `ListValue` — and it formats them for `Debug`. Neither
/// needs the standard library, but nothing proved that before this test: the `no_std`
/// crate only exercised message and packed round trips.
///
/// # Panics
/// Panics when any step fails.
pub fn dynamic_round_trip() {
    use capnp::schema::{self, Field, FieldDefault, StructSchema, Type, Value};

    static FIELDS: &[Field] = &[Field {
        name: "id",
        offset: 0,
        ty: Type::UInt(32),
        discriminant: None,
        default: FieldDefault::Bits(1000),
        annotations: &[],
    }];
    static SCHEMA: StructSchema = StructSchema {
        name: "Sample",
        data_words: 1,
        pointer_count: 0,
        discriminant_offset: None,
        fields: FIELDS,
    };

    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(1, 0).expect("allocate root");
    // Write the default itself, so the mask has to be applied to recover it.
    root.set_u32_masked(builder.arena_mut(), 0, 1000, 1000)
        .expect("write field");
    let bytes = builder.to_bytes().expect("serialize");

    let reader = Reader::new(&bytes).expect("parse");
    let mut budget = Budget::new(64);
    let dynamic = schema::read_root(&reader, &SCHEMA, &mut budget).expect("dynamic read");
    assert!(matches!(dynamic.get("id"), Ok(Value::UInt(1000))));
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
        super::dynamic_round_trip();
    }
}
