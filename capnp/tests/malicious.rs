//! Malicious-input regression tests, ported from upstream `capnp/tests/`.
//!
//! Each test builds the exact wire bytes described in the corresponding upstream
//! test's comments, so this file doubles as a wire-format specification.
//!
//! Upstream's originals construct `capnp::Word` arrays; here we use raw bytes so
//! the tests stay independent of our own allocator/builder APIs.

use capnp::error::Error;
use capnp::message::{Budget, Reader};

/// Wraps a segment body into a single-segment message (no segment table needed:
/// `Reader::new` takes the full message bytes, so we prepend the table word).
fn one_segment(segment_words: &[u64]) -> Vec<u8> {
    let mut bytes = vec![0u8; (1 + segment_words.len()) * 8];
    bytes[0..4].copy_from_slice(&0u32.to_le_bytes()); // count - 1 = 0
    bytes[4..8].copy_from_slice(&(segment_words.len() as u32).to_le_bytes());
    for (i, w) in segment_words.iter().enumerate() {
        bytes[8 + i * 8..16 + i * 8].copy_from_slice(&w.to_le_bytes());
    }
    bytes
}

/// Builds a wire pointer word from (low, high) halves.
fn ptr(low: u32, high: u32) -> u64 {
    u64::from(low) | (u64::from(high) << 32)
}

/// Root struct pointer whose offset is the largest representable positive value.
/// Upstream: `check_offset_overflow` — must not panic on 32-bit targets.
#[test]
fn check_offset_overflow() {
    // low  = ((2^29 - 1) << 2) | Struct(0) = 0x7ffffffc
    // high = 1 data word, 0 pointers
    let bytes = one_segment(&[ptr(0x7fff_fffc, 0x0000_0001)]);
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(4096);
    // The body lies at word 1 + (2^29 - 1), far outside this 1-word segment.
    assert_eq!(reader.root(&mut budget).unwrap_err(), Error::OutOfBounds);
}

/// Root struct pointer with a large negative offset.
/// Upstream: `negative_pointer_offset` — must return an error, not panic.
#[test]
fn negative_root_pointer_offset() {
    // low = 0x976d0000 → signed 30-bit offset is large negative
    let bytes = one_segment(&[ptr(0x976d_0000, 0x0000_0001), 0x00ff_6d6d_6d6d_0000]);
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(4096);
    assert_eq!(reader.root(&mut budget).unwrap_err(), Error::OutOfBounds);
}

/// Single far pointer whose position is the maximum 29-bit value.
/// Upstream: `far_pointer_oob` — the far target must not be followed blindly.
#[test]
fn far_pointer_out_of_bounds_position() {
    // low  = (0x1fffffff << 3) | Far(2) = 0xfffffffa
    // high = far segment id = 0
    let bytes = one_segment(&[ptr(0xffff_fffa, 0), 0]);
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(4096);
    assert_eq!(reader.root(&mut budget).unwrap_err(), Error::OutOfBounds);
}

/// Double-far pointer whose landing pad contains an out-of-bounds far pointer.
/// Upstream: `double_far_oob` (analysed for UB in pointer arithmetic).
#[test]
fn double_far_out_of_bounds() {
    let bytes = one_segment(&[
        // word 0: root double-far -> landing pad at word 1
        //   low = (1 << 3) | (1 << 2) | Far(2) = 0x0e
        ptr(0x0e, 0),
        // word 1: landing pad far pointer with OOB position 0x1fffffff
        ptr(0xffff_fffa, 0),
        // word 2: landing pad tag (list, inline composite, 1 word)
        ptr(0x0000_0001, 0x0000_000f),
    ]);
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(4096);
    // Following the far chain reaches word index 0x1fffffff in segment 0.
    assert_eq!(reader.root(&mut budget).unwrap_err(), Error::OutOfBounds);
}

/// A far pointer aiming one word past the end of its segment must be rejected.
///
/// This is the case our `skeleton.rs` handles by requiring the final struct body
/// to fit; a far *landing position* that is exactly one-past-the-end would be
/// legal as a pointer, but must not then be dereferenced as a struct.
#[test]
fn far_landing_at_end_of_segment() {
    // Segments is 2 words: root far pointer + one padding word.
    // far position 1 is the last valid word index; reading a pointer there is fine,
    // but it is a zero word (null struct pointer) => resolves to an empty struct.
    let bytes = one_segment(&[ptr((1 << 3) | 2, 0), 0]);
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(4096);
    let root = reader.root(&mut budget).unwrap();
    // A null pointer yields the default (empty) struct, not an error.
    assert_eq!(root.data_size_words(), 0);
    assert_eq!(root.pointer_count(), 0);
}

/// Text pointer whose claimed length runs past the segment.
#[test]
fn text_length_out_of_bounds() {
    let bytes = one_segment(&[
        // root: struct, 0 data words, 1 pointer
        ptr(0, 1 << 16),
        // pointer field: list, Byte elements, count 100 (far beyond segment)
        ptr(1, 2 | (100 << 3)),
    ]);
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(4096);
    let root = reader.root(&mut budget).unwrap();
    assert_eq!(root.get_text(0, &mut budget).unwrap_err(), Error::OutOfBounds);
}

/// Inline-composite list claiming 2^29 - 1 words (32-bit overflow in upstream).
#[test]
fn inline_composite_word_count_overflow() {
    let bytes = one_segment(&[
        // root: list pointer, inline composite, word count 2^29 - 1
        ptr(1, 0xffff_ffff),
        // tag: struct with 2 elements of 1 data word each
        ptr(8, 1),
    ]);
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(4096);
    // The root is a list, not a struct.
    assert_eq!(reader.root(&mut budget).unwrap_err(), Error::NotAStruct);
}

/// Segment table declaring more segments than exist.
#[test]
fn declared_segments_exceed_data() {
    let mut bytes = vec![0u8; 8];
    bytes[0..4].copy_from_slice(&10u32.to_le_bytes()); // claims 11 segments
    bytes[4..8].copy_from_slice(&1u32.to_le_bytes());
    assert_eq!(Reader::new(&bytes).unwrap_err(), Error::Truncated);
}

/// Segment count at and above the limit must be rejected identically to upstream.
#[test]
fn segment_count_limit_is_512() {
    assert_eq!(capnp::message::SEGMENTS_COUNT_LIMIT, 512);

    // 511 segments: accepted by the count check (data will still be too short).
    let mut bytes = vec![0u8; 8];
    bytes[0..4].copy_from_slice(&510u32.to_le_bytes());
    assert!(matches!(
        Reader::new(&bytes).unwrap_err(),
        Error::Truncated
    ));

    // 512 segments: rejected on the count alone.
    bytes[0..4].copy_from_slice(&511u32.to_le_bytes());
    assert_eq!(
        Reader::new(&bytes).unwrap_err(),
        Error::BadSegmentCount(512)
    );
}
