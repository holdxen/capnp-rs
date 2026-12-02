//! Defaulted booleans, which Cap'n Proto stores inverted.
//!
//! A field whose default is `true` is stored as `value XOR default`, so a logical
//! `false` sets its bit. Reading or writing the raw bit instead inverts the value, and
//! the failure is silent: the message is well formed and means the opposite.
//!
//! This is the bug that made `Finish.releaseResultCaps = false` reach a peer as
//! `true`, which released a capability the caller still meant to use.

use capnp::message::{Builder, Budget, Reader};

/// A message whose root declares two bits: one defaulting to false, one to true.
#[test]
fn masked_reads_report_the_logical_value() {
    let builder = Builder::new_default();
    let root = builder.init_root_struct(1, 0).unwrap();

    // Stored bit 0 means logical `false` for a default-`true` field.
    root.set_bool_field(0, false).unwrap();
    // Stored bit 1 means logical `true` for a default-`false` field.
    root.set_bool_field(1, true).unwrap();

    // The raw reads see the stored bits.
    assert!(!root.get_bool_field(0).unwrap());
    assert!(root.get_bool_field(1).unwrap());

    // The masked reads see what a schema-following caller wrote and expects.
    assert!(
        root.get_bool_field_mask(0, true).unwrap(),
        "false XOR default true"
    );
    assert!(!root.get_bool_field_mask(0, false).unwrap());
    assert!(root.get_bool_field_mask(1, false).unwrap());
}

/// The same property must hold after a round trip through serialization.
#[test]
fn masked_reads_survive_serialization() {
    let builder = Builder::new_default();
    let root = builder.init_root_struct(1, 0).unwrap();
    // A default-`true` field written as logical `false` leaves its bit clear.
    root.set_bool_field_mask(0, false, true).unwrap();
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
    let builder = Builder::new_default();
    let root = builder.init_root_struct(1, 0).unwrap();
    root.set_bool_field_mask(0, true, true).unwrap();
    assert!(!root.get_bool_field(0).unwrap(), "true XOR true stores 0");
    assert!(root.get_bool_field_mask(0, true).unwrap());

    root.set_bool_field_mask(0, false, true).unwrap();
    assert!(root.get_bool_field(0).unwrap(), "false XOR true stores 1");
    assert!(!root.get_bool_field_mask(0, true).unwrap());
}
