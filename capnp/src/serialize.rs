//! Reading and writing messages as byte streams.
//!
//! The length arithmetic for a streamed message lives here, because two streaming
//! readers need it — the async one in `capnp-futures` and the RPC transport — and a
//! second hand-written copy of it is how the two drift apart.

use crate::error::{Error, Result};
use crate::message::Reader;
use crate::wire::BYTES_PER_WORD;

/// Parses a message from a flat slice, without copying.
///
/// The slice may extend past the end of the message; on success it is advanced to
/// the first byte after the message.
///
/// # Errors
/// - [`Error::Truncated`] when the slice is shorter than the declared table or bodies.
/// - [`Error::BadSegmentCount`] when the declared segment count is out of range.
/// - [`Error::LimitExceeded`] when the message's bodies exceed `budget_words`.
pub fn read_message_from_flat_slice<'a>(
    slice: &mut &'a [u8],
    budget_words: usize,
) -> Result<Reader<'a>> {
    let reader = Reader::with_word_limit(slice, budget_words)?;
    // Recompute the consumed length so the caller can keep parsing subsequent messages.
    let consumed = reader.total_bytes();
    let rest = slice.get(consumed..).ok_or(Error::Truncated)?;
    *slice = rest;
    Ok(reader)
}

/// The total byte length of the message whose segment table starts with `first`.
///
/// A message's length is not stored anywhere: the first word carries the segment count
/// and segment 0's size, and the remaining sizes follow as packed 4-byte entries. A
/// staged reader learns the count from the first word, reads the rest of the table, and
/// only then can compute how many body bytes to expect — which is why this takes the
/// table beyond the first word as a separate slice.
///
/// `table_tail` must hold `ceil((segment_count - 1) / 2)` words; a shorter slice means
/// the caller mis-staged the read and is reported as truncation.
///
/// # Errors
/// - [`Error::BadSegmentCount`] when the count is zero or beyond
///   [`crate::message::SEGMENTS_COUNT_LIMIT`].
/// - [`Error::Truncated`] when `table_tail` is too short for the declared count, or when
///   the total overflows.
/// - [`Error::LimitExceeded`] when the bodies exceed `word_limit`.
///
/// # Panics
/// Cannot panic in practice: the `try_into` calls convert fixed-width slices of an
/// array whose length is `BYTES_PER_WORD`.
pub fn frame_length(
    first: &[u8; BYTES_PER_WORD],
    table_tail: &[u8],
    word_limit: usize,
) -> Result<usize> {
    let segment_count = segment_count(first)?;

    // Segment 0's size shares the first word with the count, so the running total
    // starts there and the loop adds the rest.
    let mut total_words = u64::from(u32::from_le_bytes(first[4..8].try_into().expect("4 bytes")));
    for i in 0..segment_count - 1 {
        let start = i * 4;
        let raw = table_tail
            .get(start..start + 4)
            .ok_or(Error::Truncated)?
            .try_into()
            .map_err(|_| Error::Truncated)?;
        total_words = total_words
            .checked_add(u64::from(u32::from_le_bytes(raw)))
            .ok_or(Error::Truncated)?;
    }

    // The limit is checked on the *bodies*, which is what a hostile segment table can
    // inflate; the table itself is bounded by the segment count.
    let body_words = usize::try_from(total_words).map_err(|_| Error::LimitExceeded)?;
    if body_words > word_limit {
        return Err(Error::LimitExceeded);
    }
    let table_words = 1 + (segment_count - 1).div_ceil(2);
    table_words
        .checked_mul(BYTES_PER_WORD)
        .and_then(|t| t.checked_add(body_words.checked_mul(BYTES_PER_WORD)?))
        .ok_or(Error::LimitExceeded)
}

/// The segment count a message's first word declares.
///
/// # Errors
/// [`Error::BadSegmentCount`] when the count is zero or beyond
/// [`crate::message::SEGMENTS_COUNT_LIMIT`]. A staged reader calls this *before*
/// allocating anything: a hostile first word must not decide how much memory to take.
///
/// # Panics
/// Cannot panic in practice: `first` is a fixed-length array, so its 4-byte halves
/// always convert.
pub fn segment_count(first: &[u8; BYTES_PER_WORD]) -> Result<usize> {
    let count =
        u32::from_le_bytes(first[0..4].try_into().expect("4 bytes")).wrapping_add(1) as usize;
    if count == 0 || count >= crate::message::SEGMENTS_COUNT_LIMIT {
        return Err(Error::BadSegmentCount(count));
    }
    Ok(count)
}

/// The number of table words after the first, for a validated segment count.
///
/// A staged reader needs this before it can read the rest of the table.
#[must_use]
pub fn table_tail_words(count: usize) -> usize {
    count.saturating_sub(1).div_ceil(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The length the arithmetic computes is the length the parser consumes.
    ///
    /// The two must agree or a streaming reader would read a different number of bytes
    /// than `Reader` expects — the failure would be a truncated or over-long buffer,
    /// not a rejected message, so it would look like a bug in the caller.
    #[test]
    fn computed_length_matches_what_the_reader_consumes() {
        for segments in [1usize, 2, 3, 5] {
            let builder = crate::message::Builder::new_default();
            // One segment is what the builder produces; the others are assembled below.
            let root = builder.init_root_struct(1, 1).unwrap();
            root.set_u32(0, 0x1234).unwrap();
            root.init_struct(0, 1, 1).unwrap();
            let bytes = builder.to_bytes().unwrap();

            if segments == 1 {
                let reader = Reader::new(&bytes).unwrap();
                let first: [u8; BYTES_PER_WORD] = bytes[..BYTES_PER_WORD].try_into().unwrap();
                assert_eq!(
                    frame_length(&first, &[], usize::MAX).unwrap(),
                    reader.total_bytes(),
                    "one segment"
                );
                continue;
            }

            // Multi-segment messages are hand-built: a table of `segments` sizes
            // followed by the bodies.
            let mut message = vec![0u8; (1 + (segments - 1).div_ceil(2)) * BYTES_PER_WORD];
            message[0..4].copy_from_slice(&u32::try_from(segments - 1).unwrap().to_le_bytes());
            message[4..8].copy_from_slice(&1u32.to_le_bytes());
            for i in 1..segments {
                let at = BYTES_PER_WORD + (i - 1) * 4;
                message[at..at + 4].copy_from_slice(&1u32.to_le_bytes());
            }
            // One body word per segment.
            message.extend(std::iter::repeat_n(0u8, segments * BYTES_PER_WORD));

            let first: [u8; BYTES_PER_WORD] = message[..BYTES_PER_WORD].try_into().unwrap();
            let table_bytes = (1 + (segments - 1).div_ceil(2)) * BYTES_PER_WORD;
            let length =
                frame_length(&first, &message[BYTES_PER_WORD..table_bytes], usize::MAX).unwrap();
            assert_eq!(length, message.len(), "{segments} segments");
            let reader = Reader::new(&message).unwrap();
            assert_eq!(length, reader.total_bytes(), "{segments} segments parsed");
        }
    }

    /// A segment count beyond the limit is rejected before any sizing.
    #[test]
    fn an_out_of_range_segment_count_is_rejected() {
        let mut first = [0u8; BYTES_PER_WORD];
        // 600 declared segments is one past the limit of 512.
        first[0..4].copy_from_slice(&599u32.to_le_bytes());
        assert!(matches!(
            segment_count(&first),
            Err(Error::BadSegmentCount(_))
        ));

        // Zero segments is impossible: the field stores count-1, so 0xffff_ffff means
        // 2^32 segments, which is also out of range.
        let mut wrap = [0u8; BYTES_PER_WORD];
        wrap[0..4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(
            segment_count(&wrap),
            Err(Error::BadSegmentCount(_))
        ));
    }

    /// A segment table that declares more words than the caller allows is refused.
    #[test]
    fn a_body_over_the_word_limit_is_refused() {
        let mut first = [0u8; BYTES_PER_WORD];
        first[0..4].copy_from_slice(&0u32.to_le_bytes()); // one segment
        first[4..8].copy_from_slice(&100u32.to_le_bytes()); // 100 body words
        assert!(matches!(
            frame_length(&first, &[], 99),
            Err(Error::LimitExceeded)
        ));
        assert!(frame_length(&first, &[], 100).is_ok());
    }
}
