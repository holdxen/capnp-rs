//! Streaming reads from an async source.
//!
//! A message's segment table has a variable length: it starts with one word holding
//! the segment count, and the remaining per-segment sizes follow as packed 4-byte
//! entries. So the read has to happen in stages — enough to learn the count, then
//! enough to parse the table, then the bodies.
//!
//! Everything here holds only `Vec<Word>` and plain integers across `await`, which
//! is what makes the returned futures `Send`.

use std::future::Future;

use capnp::error::{Error, Result};
use capnp::message::Reader;
use capnp::wire::BYTES_PER_WORD;
use futures_util::io::{AsyncRead, AsyncReadExt};

/// Maximum segments accepted, matching `capnp::message::SEGMENTS_COUNT_LIMIT`.
const SEGMENT_LIMIT: usize = 512;

/// Reads one message into an owned buffer, leaving parsing to the caller.
///
/// This is the form that keeps ownership clean: the caller receives the bytes and
/// can parse them with [`Reader::new`] directly, so no lifetimes are smuggled.
///
/// # Errors
/// - [`Error::Truncated`] when the source ends before the message does.
/// - [`Error::BadSegmentCount`] for a segment count outside the accepted range.
///
/// # Panics
/// Panics only if the segment table's `u32` halves ever fail to convert to a fixed
/// 4-byte array, which cannot happen for a slice obtained from a word-aligned read.
pub async fn read_message_bytes<R>(mut read: R, word_limit: usize) -> Result<Vec<u8>>
where
    R: AsyncRead + Unpin,
{
    // Stage 1: the first word tells us the segment count and segment 0's size.
    let first = read_word(&mut read).await?;
    let segment_count =
        u32::from_le_bytes(first[0..4].try_into().unwrap()).wrapping_add(1) as usize;
    if segment_count >= SEGMENT_LIMIT || segment_count == 0 {
        return Err(Error::BadSegmentCount(segment_count));
    }

    // Stage 2: the remaining sizes occupy ceil((count - 1) / 2) words.
    let extra_words = (segment_count - 1).div_ceil(2);
    let mut table_tail = vec![0u8; extra_words * BYTES_PER_WORD];
    read.read_exact(&mut table_tail).await.map_err(truncation)?;

    // Total body words, checking against the caller's limit as we go so a hostile
    // segment table cannot make us allocate first and reject later.
    // Segment 0's size shares the first word with the count, so the running total
    // starts there and the loop adds the rest.
    let mut total_words = u64::from(u32::from_le_bytes(first[4..8].try_into().unwrap()));
    for i in 0..segment_count - 1 {
        let start = i * 4;
        let raw = table_tail
            .get(start..start + 4)
            .ok_or(Error::Truncated)?
            .try_into()
            .map_err(|_| Error::Truncated)?;
        let size = u32::from_le_bytes(raw) as usize;
        total_words = total_words
            .checked_add(u64::try_from(size).unwrap_or(u64::MAX))
            .ok_or(Error::Truncated)?;
    }
    if usize::try_from(total_words).unwrap_or(usize::MAX) > word_limit {
        return Err(Error::LimitExceeded);
    }

    // Stage 3: the bodies.
    let body_words = usize::try_from(total_words).map_err(|_| Error::LimitExceeded)?;
    let mut bodies = vec![0u8; body_words * BYTES_PER_WORD];
    read.read_exact(&mut bodies).await.map_err(truncation)?;

    // Reassemble a flat buffer exactly as the synchronous reader expects it.
    let mut all = Vec::with_capacity(BYTES_PER_WORD + table_tail.len() + bodies.len());
    all.extend_from_slice(&first);
    all.extend_from_slice(&table_tail);
    all.extend_from_slice(&bodies);
    Ok(all)
}

/// Reads one 8-byte word.
async fn read_word<R>(read: &mut R) -> Result<[u8; BYTES_PER_WORD]>
where
    R: AsyncRead + Unpin,
{
    let mut word = [0u8; BYTES_PER_WORD];
    read.read_exact(&mut word).await.map_err(truncation)?;
    Ok(word)
}

/// Maps an I/O error during a fixed-size read to a protocol error.
///
/// `read_exact` reports a short read as `UnexpectedEof`, which for a message means the
/// stream ended mid-message.
fn truncation(_: std::io::Error) -> Error {
    Error::Truncated
}

/// Reads one message from a borrowed slice, returning a reader borrowed from it.
///
/// The async analogue of `capnp::serialize::read_message_from_flat_slice`, for callers
/// that already hold the bytes and want no copy.
///
/// # Errors
/// Propagates errors from [`read_message_bytes`] and from parsing.
pub fn read_message_from_slice(bytes: &[u8]) -> Result<Reader<'_>> {
    Reader::new(bytes)
}

/// Future type for [`read_message_bytes`], named so callers can assert `Send`.
///
/// # Errors
/// Resolves to [`Error::Truncated`] when the source ends before the message does, or
/// [`Error::LimitExceeded`] when it exceeds `word_limit`.
#[allow(clippy::elidable_lifetime_names, clippy::manual_async_fn)]
pub fn read_message_bytes_future<R>(
    read: R,
    word_limit: usize,
) -> impl Future<Output = Result<Vec<u8>>> + Send
where
    R: AsyncRead + Unpin + Send,
{
    read_message_bytes(read, word_limit)
}

/// A parsed message plus the buffer it borrows.
///
/// Bundling the two makes the common "read then read fields" flow a single value
/// instead of two that must be kept in sync by the caller.
pub struct OwnedMessage {
    bytes: Vec<u8>,
}

impl OwnedMessage {
    /// Wraps bytes that are known to contain one message.
    #[must_use]
    pub fn new(bytes: Vec<u8>) -> Self {
        Self { bytes }
    }

    /// The reader for this buffer.
    ///
    /// Returns the `Reader` itself rather than a root handle: a handle would borrow a
    /// reader local to this call. Callers resolve the root from the returned reader.
    ///
    /// # Errors
    /// Propagates parse errors.
    pub fn reader(&self) -> Result<Reader<'_>> {
        Reader::new(&self.bytes)
    }

    /// The raw bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A single-segment message: table word + one data word.
    fn sample_bytes() -> Vec<u8> {
        let mut bytes = vec![0u8; 2 * BYTES_PER_WORD];
        bytes[0..4].copy_from_slice(&0u32.to_le_bytes()); // one segment
        bytes[4..8].copy_from_slice(&1u32.to_le_bytes()); // one word
        bytes[8..16].copy_from_slice(&0u64.to_le_bytes());
        bytes
    }

    /// Minimal executor: polls a future to completion without pinning a runtime.
    fn block_on<F: Future>(fut: F) -> F::Output {
        use std::task::{Context, Poll, Waker};
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        let mut fut = std::pin::pin!(fut);
        loop {
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(v) => return v,
                Poll::Pending => {}
            }
        }
    }

    #[test]
    fn reads_a_message_from_an_in_memory_source() {
        let bytes = sample_bytes();
        let read = futures_util::io::Cursor::new(bytes.clone());
        let out = block_on(read_message_bytes(read, 1024)).unwrap();
        assert_eq!(out.len(), bytes.len());
    }

    #[test]
    fn rejects_too_many_segments() {
        let mut bytes = vec![0u8; BYTES_PER_WORD];
        bytes[0..4].copy_from_slice(&600u32.to_le_bytes());
        let read = futures_util::io::Cursor::new(bytes);
        let err = block_on(read_message_bytes(read, 1024)).unwrap_err();
        assert!(matches!(err, Error::BadSegmentCount(_)), "{err:?}");
    }

    #[test]
    fn rejects_a_body_larger_than_the_limit() {
        let mut bytes = vec![0u8; BYTES_PER_WORD];
        bytes[0..4].copy_from_slice(&0u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&1000u32.to_le_bytes());
        let read = futures_util::io::Cursor::new(bytes);
        let err = block_on(read_message_bytes(read, 10)).unwrap_err();
        assert_eq!(err, Error::LimitExceeded);
    }

    #[test]
    fn truncated_stream_is_an_error() {
        // Table says two words, but only the table is present.
        let mut bytes = vec![0u8; BYTES_PER_WORD];
        bytes[0..4].copy_from_slice(&0u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&2u32.to_le_bytes());
        let read = futures_util::io::Cursor::new(bytes);
        let err = block_on(read_message_bytes(read, 1024)).unwrap_err();
        assert_eq!(err, Error::Truncated);
    }

    #[test]
    fn multi_segment_table_is_read() {
        // Two segments: the table is a single word (segment 0's size sits in the high
        // half of that word, and the remaining sizes follow as packed 4-byte entries).
        // With two segments there is exactly one extra 4-byte entry, which rounds up to
        // a whole word.
        // Layout: word 0 is the count plus segment 0's size; the single extra 4-byte
        // entry (segment 1's size) rounds up to a whole second table word; then one
        // body word per segment.
        let mut bytes = vec![0u8; 4 * BYTES_PER_WORD];
        bytes[0..4].copy_from_slice(&1u32.to_le_bytes()); // 2 segments
        bytes[4..8].copy_from_slice(&1u32.to_le_bytes()); // seg 0: 1 word
        bytes[8..12].copy_from_slice(&1u32.to_le_bytes()); // seg 1 size
        let read = futures_util::io::Cursor::new(bytes);
        let out = block_on(read_message_bytes(read, 1024)).unwrap();
        assert_eq!(out.len(), 4 * BYTES_PER_WORD);
        let reader = Reader::new(&out).unwrap();
        assert_eq!(reader.segment_count(), 2);
    }

    #[test]
    fn read_future_is_send() {
        fn assert_send<T: Send>(_: T) {}
        let read = futures_util::io::Cursor::new(sample_bytes());
        assert_send(read_message_bytes_future(read, 1024));
    }

    /// Two messages written back to back are read one at a time.
    ///
    /// This is the property that makes the crate usable on a stream: `read_exact`
    /// consumes only the bytes a message needs, so the second message is still there
    /// for the next call. It is also the difference from `capnp-rpc`'s transport, which
    /// reads several frames per `read` and keeps the remainder itself — the arithmetic
    /// is the same, the buffering policy is not.
    #[test]
    fn two_messages_are_read_one_at_a_time() {
        let mut both = sample_bytes();
        both.extend_from_slice(&sample_bytes());

        // One source, read twice: the second read must see the second message rather
        // than an empty stream.
        let mut cursor = futures_util::io::Cursor::new(both);
        let first = block_on(read_message_bytes(&mut cursor, 1024)).expect("first");
        let second = block_on(read_message_bytes(&mut cursor, 1024)).expect("second");
        assert_eq!(
            first,
            sample_bytes(),
            "the first read stopped at the boundary"
        );
        assert_eq!(second, sample_bytes(), "the second message was still there");
    }

    /// A stream that ends between messages reports truncation, not an empty message.
    #[test]
    fn a_stream_that_ends_mid_message_is_truncated() {
        let mut partial = sample_bytes();
        partial.truncate(BYTES_PER_WORD);
        let result = block_on(read_message_bytes(
            futures_util::io::Cursor::new(partial),
            1024,
        ));
        assert_eq!(result.unwrap_err(), Error::Truncated);
    }
}
