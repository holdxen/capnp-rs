//! Malformed-input cases with no upstream equivalent.
//!
//! The rest of upstream's malicious-input suite is ported one test per file in this
//! directory (`check_offset_overflow.rs`, `far_pointer_oob.rs`, `double_far_oob.rs`,
//! ...). The four cases here fill gaps that upstream's own tests do not cover:
//! the segment-count limit, a segment table that promises more data than follows, a
//! text list whose declared length runs past its segment, and a far pointer that
//! lands on the last valid word.
//!
//! The expected behavior was checked against the C++ implementation where it has an
//! opinion (`capnp decode` rejects the first two); the last two are this runtime's
//! own contract, pinned so a rewrite cannot change it silently.

#![cfg(feature = "alloc")]
use capnp::message::{Budget, ReaderOptions, SegmentArray};
use capnp::{ErrorKind, text};

/// The body of a single-segment message from `words` (no segment-table header).
fn segment(words: &[u64]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

/// Reads a message whose segment table claims `segment_count` segments but whose
/// bytes contain only the counts. The declaration must be rejected before any
/// segment is touched.
fn declared_segment_count(segment_count: u32) -> Result<(), ErrorKind> {
    let mut bytes = vec![0u8; 8];
    // The header stores one less than the number of segments.
    bytes[0..4].copy_from_slice(&(segment_count - 1).to_le_bytes());
    bytes[4..8].copy_from_slice(&1u32.to_le_bytes());
    capnp::serialize::read_message(bytes.as_slice(), ReaderOptions::new())
        .map(|_| ())
        .map_err(|e| e.kind)
}

#[test]
fn segment_count_limit_is_512() {
    // 511 segments is under the limit, so the count itself is accepted and the
    // failure is the missing data.
    assert_eq!(
        declared_segment_count(511),
        Err(ErrorKind::FailedToFillTheWholeBuffer),
        "511 is a valid count; only the bytes are missing"
    );
    // 512 is rejected on the count alone, before any data is read.
    assert_eq!(
        declared_segment_count(512),
        Err(ErrorKind::InvalidNumberOfSegments(512))
    );
    // The limit is public and matches.
    assert_eq!(capnp::serialize::SEGMENTS_COUNT_LIMIT, 512);
}

#[test]
fn declaring_more_segments_than_the_data_holds() {
    assert_eq!(
        declared_segment_count(11),
        Err(ErrorKind::FailedToFillTheWholeBuffer),
        "the segment table itself is truncated"
    );
}

#[test]
fn text_length_past_the_end_of_its_segment() {
    // Root: struct with no data words and one pointer; the pointer claims a Byte
    // list of 100 elements in a two-word segment.
    let bytes = segment(&[0x0001_0000_0000_0000, 0x0000_0322_0000_0001]);
    let segments: &[&[u8]] = &[bytes.as_slice()];
    let reader = capnp::message::Reader::new(SegmentArray::new(segments), ReaderOptions::new());
    let mut budget = Budget::new(Some(4096));
    // `Enumerant` is a schema type whose first pointer field is text, so the read
    // goes through the same generated path an application would use.
    let root = reader
        .get_root_with_budget::<capnp::schema_capnp::enumerant::Reader>(&mut budget)
        .unwrap();
    assert_eq!(
        root.get_name(&mut budget)
            .map(text::Reader::as_bytes)
            .map_err(|e| e.kind),
        Err(ErrorKind::MessageContainsOutOfBoundsPointer)
    );
}

/// A far pointer whose landing position is the last valid word resolves through it.
///
/// One-past-the-end would be illegal, but the last word is legal as a pointer. Here
/// that word is zero, so the resolved pointer is null and the target is an empty
/// struct — not an error.
#[test]
fn far_landing_on_the_last_word_is_a_null_pointer() {
    // Two-word segment: root far pointer to position 1, then a zero word.
    // far pointer: (position << 3) | (double_far << 2) | Far(2) = (1 << 3) | 2.
    let bytes = segment(&[0x0000_0000_0000_000a, 0]);
    let segments: &[&[u8]] = &[bytes.as_slice()];
    let reader = capnp::message::Reader::new(SegmentArray::new(segments), ReaderOptions::new());
    let root: capnp::any_pointer::Reader = reader.get_root().unwrap();
    assert!(!root.is_null(), "the far pointer itself is not null");

    // `target_size` is what follows the far pointer. The landing word is zero, so
    // it resolves to an empty object rather than an out-of-bounds target: the last
    // word of a segment is a legal landing position.
    let mut budget = Budget::unbounded();
    let size = root.target_size(&mut budget).expect("a legal landing word");
    assert_eq!(size.word_count, 0, "the landing word is a null pointer");
    assert_eq!(size.cap_count, 0);
}
