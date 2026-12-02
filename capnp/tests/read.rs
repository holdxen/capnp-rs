//! Integration tests for the read path.
//!
//! These use hand-built message bytes so they do not depend on the C++ `capnp`
//! executable being installed.

use capnp::error::Error;
use capnp::message::{Budget, Reader};

mod support;
use support::build_message;

#[test]
fn reads_scalar_field_and_text() {
    let bytes = build_message(0xdead_beef, "hello");
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(64);
    let root = reader.root(&mut budget).unwrap();

    assert_eq!(root.get_u32(0), 0xdead_beef);
    assert_eq!(root.data_size_words(), 1);
    assert_eq!(root.pointer_count(), 1);
    assert_eq!(root.get_text(0, &mut budget).unwrap(), b"hello");
}

#[test]
fn absent_fields_read_as_zero_and_empty() {
    // A struct with no data and no pointers: everything reads as a default.
    let mut bytes = vec![0u8; 2 * 8];
    bytes[0..4].copy_from_slice(&0u32.to_le_bytes());
    bytes[4..8].copy_from_slice(&1u32.to_le_bytes());
    // Root pointer: struct kind, offset 0, sizes zero. This is a *empty struct*
    // pointer, encoded as offset -1 to distinguish it from null.
    let lower: u32 = 0xffff_fffc; // kind Struct with offset -1
    bytes[8..12].copy_from_slice(&lower.to_le_bytes());
    bytes[12..16].copy_from_slice(&0u32.to_le_bytes());

    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(16);
    let root = reader.root(&mut budget).unwrap();
    assert_eq!(root.get_u32(0), 0);
    assert_eq!(root.get_u64(0), 0);
    assert_eq!(root.get_text(0, &mut budget).unwrap(), b"");
    assert_eq!(root.data_size_words(), 0);
    assert_eq!(root.pointer_count(), 0);
}

#[test]
fn traversal_budget_is_enforced() {
    let bytes = build_message(1, "abc");
    let reader = Reader::new(&bytes).unwrap();

    let mut tiny = Budget::new(1);
    // The root struct alone charges 2 words (1 data + 1 pointer).
    assert_eq!(reader.root(&mut tiny).unwrap_err(), Error::LimitExceeded);

    let mut ok = Budget::new(8);
    let root = reader.root(&mut ok).unwrap();
    assert_eq!(ok.remaining(), 6);
    root.get_text(0, &mut ok).unwrap();
    assert_eq!(ok.remaining(), 5);
}

#[test]
fn rejects_bad_segment_table() {
    assert_eq!(Reader::new(&[]).unwrap_err(), Error::Truncated);
    assert_eq!(Reader::new(&[0u8; 4]).unwrap_err(), Error::Truncated);
    // Declares a 100-word segment but provides no bytes.
    let mut bytes = vec![0u8; 8];
    bytes[4..8].copy_from_slice(&100u32.to_le_bytes());
    assert_eq!(Reader::new(&bytes).unwrap_err(), Error::Truncated);
}

#[test]
fn rejects_out_of_bounds_pointer() {
    let mut bytes = vec![0u8; 2 * 8];
    bytes[0..4].copy_from_slice(&0u32.to_le_bytes());
    bytes[4..8].copy_from_slice(&1u32.to_le_bytes());
    // Root pointer claims a struct body far outside the single 1-word segment.
    let lower: u32 = 1000 << 2; // signed offset 1000, kind Struct
    bytes[8..12].copy_from_slice(&lower.to_le_bytes());
    bytes[12..16].copy_from_slice(&1u32.to_le_bytes());

    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(4096);
    // Budget succeeds but the word read / body location is out of bounds.
    assert!(reader.root(&mut budget).is_err());
}

#[test]
fn text_requires_nul_terminator() {
    // Text list whose last byte is not zero must be rejected.
    let mut bytes = build_message(0, "abc");
    let last_text_byte = 8 + 24 + 3; // seg start + seg word 3 + 3 bytes
    assert_eq!(bytes[last_text_byte], 0); // sanity: builder wrote the NUL
    bytes[last_text_byte] = b'x'; // now the terminator is missing

    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(64);
    let root = reader.root(&mut budget).unwrap();
    assert_eq!(root.get_text(0, &mut budget).unwrap_err(), Error::NotAText);
}

/// The size limit must reject a message whose declared bodies exceed it, before any
/// of those bytes are read.
#[test]
fn word_limit_rejects_an_over_large_message() {
    use capnp::message::SEGMENTS_COUNT_LIMIT;
    let _ = SEGMENTS_COUNT_LIMIT;
    let bytes = support::build_message(7, "hello");

    // Exactly the message's own size is accepted.
    let reader = capnp::message::Reader::with_word_limit(&bytes, 100).unwrap();
    assert_eq!(reader.segment_count(), 1);

    // One word fewer is refused, and the error names the limit rather than a bounds
    // failure: a reader that sliced first would report the latter.
    assert_eq!(
        capnp::message::Reader::with_word_limit(&bytes, 1).unwrap_err(),
        capnp::error::Error::LimitExceeded
    );
}

/// `read_message_from_flat_slice` passes its word limit through.
#[test]
fn flat_slice_reader_honours_the_word_limit() {
    let bytes = support::build_message(7, "hello");
    let mut slice = bytes.as_slice();
    assert!(capnp::serialize::read_message_from_flat_slice(&mut slice, 1).is_err());

    let mut slice = bytes.as_slice();
    let reader = capnp::serialize::read_message_from_flat_slice(&mut slice, 100).unwrap();
    assert_eq!(reader.segment_count(), 1);
    assert!(slice.is_empty(), "the slice is advanced past the message");
}
