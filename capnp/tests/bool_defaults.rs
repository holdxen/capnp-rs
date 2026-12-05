//! Defaulted booleans, which Cap'n Proto stores inverted.
//!
//! A field whose default is `true` is stored as `value XOR default`, so a logical
//! `false` sets its bit. Reading or writing the raw bit instead inverts the value, and
//! the failure is silent: the message is well formed and means the opposite.
//!
//! This is the bug that made `Finish.releaseResultCaps = false` reach a peer as
//! `true`, which released a capability the caller still meant to use.

use capnp::message::{Budget, Builder, Reader};

/// A message whose root declares two bits: one defaulting to false, one to true.
#[test]
fn masked_reads_report_the_logical_value() {
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(1, 0).unwrap();

    // Stored bit 0 means logical `false` for a default-`true` field.
    root.set_bool_field(builder.arena_mut(), 0, false).unwrap();
    // Stored bit 1 means logical `true` for a default-`false` field.
    root.set_bool_field(builder.arena_mut(), 1, true).unwrap();

    // The raw reads see the stored bits.
    assert!(!root.get_bool_field(builder.arena_mut(), 0).unwrap());
    assert!(root.get_bool_field(builder.arena_mut(), 1).unwrap());

    // The masked reads see what a schema-following caller wrote and expects.
    assert!(
        root.get_bool_field_mask(builder.arena_mut(), 0, true)
            .unwrap(),
        "false XOR default true"
    );
    assert!(
        !root
            .get_bool_field_mask(builder.arena_mut(), 0, false)
            .unwrap()
    );
    assert!(
        root.get_bool_field_mask(builder.arena_mut(), 1, false)
            .unwrap()
    );
}

/// The same property must hold after a round trip through serialization.
#[test]
fn masked_reads_survive_serialization() {
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(1, 0).unwrap();
    // A default-`true` field written as logical `false` leaves its bit clear.
    root.set_bool_field_mask(builder.arena_mut(), 0, false, true)
        .unwrap();
    let bytes = builder.to_bytes().unwrap();

    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(64);
    let root = reader.root(&mut budget).unwrap();
    assert!(
        !root.get_bool_field_mask(0, true),
        "the logical value survives the round trip"
    );
    // And a reader that ignores the default would see the opposite, which is the trap.
    assert!(root.get_bool_field(0));
}

/// Writing through the mask must be the inverse of reading through it.
#[test]
fn mask_applies_in_both_directions() {
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(1, 0).unwrap();
    root.set_bool_field_mask(builder.arena_mut(), 0, true, true)
        .unwrap();
    assert!(
        !root.get_bool_field(builder.arena_mut(), 0).unwrap(),
        "true XOR true stores 0"
    );
    assert!(
        root.get_bool_field_mask(builder.arena_mut(), 0, true)
            .unwrap()
    );

    root.set_bool_field_mask(builder.arena_mut(), 0, false, true)
        .unwrap();
    assert!(
        root.get_bool_field(builder.arena_mut(), 0).unwrap(),
        "false XOR true stores 1"
    );
    assert!(
        !root
            .get_bool_field_mask(builder.arena_mut(), 0, true)
            .unwrap()
    );
}

/// A nonzero default must XOR out of the stored bits for every width.
///
/// The `Value` union in `schema.capnp` places an 8-bit default in the byte after the
/// discriminant, a 16-bit one in the half-word after it, and wider ones in slot 1 — an
/// offset guess that was wrong for 16-bit fields until a schema with defaults was
/// generated and inspected.
#[test]
fn integer_defaults_round_trip_through_the_mask() {
    let mut builder = Builder::new_default();
    // Four words: a u64 at slot 3 occupies bytes 24..32.
    let root = builder.init_root_struct(4, 0).unwrap();

    // Write the logical values that a schema with these defaults would carry.
    root.set_u8_masked(builder.arena_mut(), 0, 0, 251).unwrap(); // Int8 = -5 stored as 0
    root.set_u16_masked(builder.arena_mut(), 1, 0, 300).unwrap(); // Int16 = 300 stored as 0
    root.set_u32_masked(builder.arena_mut(), 2, 0, 4_294_897_296)
        .unwrap(); // Int32 = -70000
    root.set_u64_masked(builder.arena_mut(), 3, 0, u64::MAX)
        .unwrap(); // UInt64 = max

    let bytes = builder.to_bytes().unwrap();
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(64);
    let root = reader.root(&mut budget).unwrap();

    // A logical zero against a nonzero default stores the default's own bits, which is
    // exactly the `value XOR default` encoding.
    assert_eq!(root.get_u8(0), 251, "zero XOR (-5 as u8)");
    assert_eq!(root.get_u16(1), 300, "zero XOR 300");
    assert_eq!(root.get_u32(2), 4_294_897_296, "zero XOR (-70000 as u32)");

    // Through the mask the logical values come back.
    assert_eq!(root.get_u8_masked(0, 251), 0);
    assert_eq!(root.get_u16_masked(1, 300), 0);
    assert_eq!(root.get_u32_masked(2, 4_294_897_296), 0);
    assert_eq!(root.get_u64_masked(3, u64::MAX), 0);
}

/// Writing a value equal to the default leaves the wire at zero, which is what makes
/// defaulted fields cost nothing.
#[test]
fn a_value_equal_to_its_default_stores_as_zero() {
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(1, 0).unwrap();
    root.set_u16_masked(builder.arena_mut(), 0, 300, 300)
        .unwrap();
    let bytes = builder.to_bytes().unwrap();
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(32);
    let root = reader.root(&mut budget).unwrap();
    assert_eq!(
        root.get_u16(0),
        0,
        "the wire carries the XOR, which is zero"
    );
    assert_eq!(root.get_u16_masked(0, 300), 300);
}
