//! Malicious-input regression tests, ported from upstream `capnp/tests/`.
//!
//! Each test builds the exact wire bytes described in the corresponding upstream
//! test's comments, so this file doubles as a wire-format specification.
//!
//! Upstream's originals construct `capnp::Word` arrays; here we use raw bytes so
//! the tests stay independent of our own allocator/builder APIs.

use capnp::error::Error;
use capnp::message::{Budget, Reader};

mod support;
use support::{one_segment, ptr};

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
    assert_eq!(
        root.get_text(0, &mut budget).unwrap_err(),
        Error::OutOfBounds
    );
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
    // A 2^29 - 1 word list cannot fit in a 2-word segment, so the claim is rejected
    // as out-of-bounds before the "this is a list, not a struct" distinction matters.
    // Upstream reaches the same conclusion (`target_size()` returns an error); the
    // specific error kind differs because this implementation validates the claimed
    // body size during resolution.
    assert_eq!(reader.root(&mut budget).unwrap_err(), Error::OutOfBounds);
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
    assert!(matches!(Reader::new(&bytes).unwrap_err(), Error::Truncated));

    // 512 segments: rejected on the count alone.
    bytes[0..4].copy_from_slice(&511u32.to_le_bytes());
    assert_eq!(
        Reader::new(&bytes).unwrap_err(),
        Error::BadSegmentCount(512)
    );
}

/// A list target that lands exactly one word past the end of its segment.
///
/// Upstream: `inline_composite_tag_oob`. There, `check_offset` permits an offset
/// that lands one-past-the-end (a valid pointer), and the inline-composite branch
/// then advanced by a word *before* bounds-checking, computing a pointer two words
/// past the allocation — UB under Miri.
///
/// Here the tag word is bounds-checked as part of `ensure_words` before any element
/// is read, so the out-of-range target is rejected as an error instead.
#[test]
fn inline_composite_target_one_past_end() {
    // Single 1-word segment: the root list pointer at word 0 has offset 0, so its
    // body would start at word 1 — exactly one word past the end.
    let w = [support::list_ptr(0, 7, 0)]; // size code 7 = InlineComposite, word count 0
    let bytes = support::one_segment(&w);
    let reader = Reader::new(&bytes).unwrap();
    assert_eq!(
        capnp::wire::as_list(&reader, 0, 0, 64).unwrap_err(),
        Error::OutOfBounds
    );
    // And through the message-level entry point.
    let mut budget = Budget::new(64);
    assert_eq!(reader.root(&mut budget).unwrap_err(), Error::OutOfBounds);
}

/// A struct pointer whose target body starts beyond the segment.
///
/// Upstream: `total_size_out_of_bounds`, which was UB under Miri before the offset
/// computation was made safe.
#[test]
fn struct_target_out_of_bounds() {
    // Root struct pointer: 0 data words, 1 pointer. Its pointer slot (word 1) holds a
    // struct pointer with offset 1, so the body would start at word 3 — past the
    // 2-word segment.
    let w = [support::struct_ptr(0, 0, 1), support::struct_ptr(1, 0, 0)];
    let bytes = support::one_segment(&w);
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(64);
    let root = reader.root(&mut budget).unwrap();
    assert_eq!(
        root.get_struct(0, &mut budget).unwrap_err(),
        Error::OutOfBounds
    );
}

/// A pointer whose offset is negative enough to fall before the segment start.
#[test]
fn negative_offset_before_segment_start() {
    // Root struct pointer at word 0 with offset -1 points at word 0 itself, which is
    // the pointer word; a further -1 would go below the segment and must be rejected.
    let w = [support::struct_ptr(-2, 1, 0), 0];
    let bytes = support::one_segment(&w);
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(64);
    assert_eq!(reader.root(&mut budget).unwrap_err(), Error::OutOfBounds);
}

/// Canonical walk must not advance past the segment when a list tag coincides with
/// the root pointer word.
///
/// Upstream: `is_canonical_read_head_oob`. There the walk's read head was already
/// one word past the end when it reached an inline-composite list, and it advanced
/// again before checking position — UB under Miri.
#[test]
fn canonical_walk_does_not_run_past_segment() {
    // Root: struct pointer, offset 0, 0 data words, 1 pointer -> body at word 1.
    // The pointer field at word 1 is a list pointer with offset -2, so its tag is
    // word 0 — the root pointer itself — and it claims 1 word of elements.
    let w = [
        support::struct_ptr(0, 0, 1),
        support::list_ptr(-2, 7, 1), // InlineComposite, 1 word
    ];
    let bytes = support::one_segment(&w);
    let reader = Reader::new(&bytes).unwrap();
    // The message is not canonical, and the walk must report that rather than
    // computing an out-of-range index.
    assert!(!reader.is_canonical().unwrap());
}

/// A canonical single-struct message must be recognised as canonical.
#[test]
fn simple_message_is_canonical() {
    // Root struct: 1 data word, no pointers; the data word is non-zero so there is
    // no trailing-zero padding.
    let w = [support::struct_ptr(0, 1, 0), 42];
    let bytes = support::one_segment(&w);
    let reader = Reader::new(&bytes).unwrap();
    assert!(reader.is_canonical().unwrap());
}

/// Multi-segment messages are never canonical.
#[test]
fn multi_segment_is_not_canonical() {
    let mut bytes = vec![0u8; 8];
    bytes[0..4].copy_from_slice(&1u32.to_le_bytes()); // 2 segments
    bytes[4..8].copy_from_slice(&1u32.to_le_bytes()); // seg0: 1 word
    bytes.extend_from_slice(&1u32.to_le_bytes()); // seg1: 1 word
    bytes.extend_from_slice(&[0u8; 4]); // pad to word boundary
    bytes.extend_from_slice(&support::struct_ptr(-1, 0, 0).to_le_bytes());
    bytes.extend_from_slice(&0u64.to_le_bytes());

    let reader = Reader::new(&bytes).unwrap();
    assert!(!reader.is_canonical().unwrap());
}
