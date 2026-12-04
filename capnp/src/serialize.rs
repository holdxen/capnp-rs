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

/// Like [`read_message_from_flat_slice`], but reports an empty slice as "no message".
///
/// ## Why this is separate
///
/// A caller reading a stream of unknown length loops until the messages run out. With
/// [`read_message_from_flat_slice`] alone it cannot tell "the stream ended" from "the
/// stream ended in the middle of a message": both are [`Error::Truncated`]. That
/// difference decides whether an error is reported or the loop simply stops.
///
/// The slice is advanced past the message on success, and left untouched on `Ok(None)`.
///
/// # Errors
/// - [`Error::Truncated`] when the slice holds *some* bytes but not a whole message.
/// - [`Error::BadSegmentCount`] / [`Error::LimitExceeded`] as
///   [`read_message_from_flat_slice`].
pub fn try_read_message_from_flat_slice<'a>(
    slice: &mut &'a [u8],
    budget_words: usize,
) -> Result<Option<Reader<'a>>> {
    if slice.is_empty() {
        return Ok(None);
    }
    read_message_from_flat_slice(slice, budget_words).map(Some)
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
            let mut builder = crate::message::Builder::new_default();
            // One segment is what the builder produces; the others are assembled below.
            let root = builder.init_root_struct(1, 1).unwrap();
            root.set_u32(builder.arena_mut(), 0, 0x1234).unwrap();
            root.init_struct(builder.arena_mut(), 0, 1, 1).unwrap();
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
    /// The number of table words after the first, for each segment count.
    ///
    /// `computed_length_matches_what_the_reader_consumes` computes this value itself
    /// rather than calling this function, so the function had no test — despite three
    /// callers outside this crate (`capnp-futures` and `capnp-rpc` read multi-segment
    /// frames through it). Off by one here would make every async reader take a word
    /// too many or too few from the table.
    #[test]
    fn table_tail_words_covers_the_extra_segments() {
        // The first 4 bytes of the table hold segment 0's size; the rest are the
        // remaining sizes, two per word, rounded up.
        assert_eq!(table_tail_words(1), 0, "a single segment needs no tail");
        assert_eq!(table_tail_words(2), 1, "one extra size, still one word");
        assert_eq!(table_tail_words(3), 1, "two extra sizes share a word");
        assert_eq!(
            table_tail_words(4),
            2,
            "three extra sizes need a second word"
        );
        assert_eq!(table_tail_words(5), 2, "four extra sizes fill two words");
    }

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

    /// Reading a stream of messages stops cleanly at the end, and only at the end.
    ///
    /// The three cases a caller has to distinguish: no bytes left (the stream ended),
    /// enough bytes for a message (read it, continue), and some bytes but not a whole
    /// message (the stream was cut short, which is an error). Folding the first and
    /// third together is what makes a loop either spin forever or hide a truncation.
    #[test]
    fn a_stream_of_messages_ends_cleanly_and_only_at_the_end() {
        let mut builder = crate::message::Builder::new_default();
        let root = builder.init_root_struct(1, 0).unwrap();
        root.set_u32(builder.arena_mut(), 0, 0x1234).unwrap();
        let one = builder.to_bytes().unwrap();

        // Two messages back to back, then nothing.
        let mut two = one.clone();
        two.extend_from_slice(&one);
        let mut slice: &[u8] = &two;

        let first = try_read_message_from_flat_slice(&mut slice, 64)
            .expect("the first message reads")
            .expect("there was a message");
        assert_eq!(first.total_bytes(), one.len());

        let second = try_read_message_from_flat_slice(&mut slice, 64)
            .expect("the second message reads")
            .expect("there was a second message");
        assert_eq!(second.total_bytes(), one.len());

        assert!(
            try_read_message_from_flat_slice(&mut slice, 64)
                .expect("an empty stream is not an error")
                .is_none(),
            "the stream ended after exactly two messages"
        );

        // Truncated: some bytes, but not a whole message. Not `None`.
        let mut short: &[u8] = &two[..one.len() + 8];
        let _ = try_read_message_from_flat_slice(&mut short, 64).expect("the first message");
        assert_eq!(
            try_read_message_from_flat_slice(&mut short, 64).unwrap_err(),
            Error::Truncated,
            "a partial message is an error, not the end of the stream"
        );
    }
}
