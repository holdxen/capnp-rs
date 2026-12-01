//! Integration tests for the read path.
//!
//! These use hand-built message bytes so they do not depend on the C++ `capnp`
//! executable being installed.

use capnp::error::Error;
use capnp::message::{Budget, Reader};

/// Builds a single-segment message whose root is a struct with one u32 data field
/// and one text pointer.
fn build_message(field: u32, text: &str) -> Vec<u8> {
    // Layout:
    //   word 0: segment table (count-1=0, seg0 size=words)
    //   seg word 0: root struct pointer -> body at seg word 1
    //   seg word 1: data section (1 word) = field
    //   seg word 2: text list pointer -> text bytes at seg word 3
    //   seg word 3..: text bytes + NUL, padded to word boundaries
    let text_bytes = text.len() + 1; // include the NUL terminator
    let text_words = text_bytes.div_ceil(8);
    let seg_words = 3 + text_words;

    let mut bytes = vec![0u8; (1 + seg_words) * 8];
    bytes[0..4].copy_from_slice(&0u32.to_le_bytes());
    bytes[4..8].copy_from_slice(&(seg_words as u32).to_le_bytes());

    let seg = 8; // offset of segment 0 in `bytes`
                 // Root struct pointer: kind=Struct(0), signed offset 0 => body at seg word 1,
                 // data size 1 word, 1 pointer.
    let lower: u32 = 0; // kind 0, offset 0
    bytes[seg..seg + 4].copy_from_slice(&lower.to_le_bytes());
    let upper: u32 = 1 | (1 << 16); // data_size=1, pointer_count=1
    bytes[seg + 4..seg + 8].copy_from_slice(&upper.to_le_bytes());

    // Data section: the u32 field at seg word 1.
    let data = seg + 8;
    bytes[data..data + 4].copy_from_slice(&field.to_le_bytes());

    // Text pointer at seg word 2: kind=List(1), signed offset 0 => bytes at seg word 3,
    // element size Byte(2), element count includes the NUL.
    let text_ptr = seg + 16;
    let lower: u32 = 1; // kind List, offset 0
    bytes[text_ptr..text_ptr + 4].copy_from_slice(&lower.to_le_bytes());
    let upper: u32 = (2 << 0) | ((text_bytes as u32) << 3); // Byte, count
    bytes[text_ptr + 4..text_ptr + 8].copy_from_slice(&upper.to_le_bytes());

    // Text bytes at seg word 3.
    let body = seg + 24;
    bytes[body..body + text.len()].copy_from_slice(text.as_bytes());
    // The byte right after the text stays zero: that is the NUL terminator.

    bytes
}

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
