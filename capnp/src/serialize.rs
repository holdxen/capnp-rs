//! Reading and writing messages as byte streams.
//!
//! Stub: only the flat-slice reader exists for now. Writers, packed encoding,
//! and async variants live in `capnp-futures`.

use crate::error::{Error, Result};
use crate::message::Reader;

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
