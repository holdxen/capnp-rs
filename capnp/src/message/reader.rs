//! Minimal read side, to be grown out.
//!
//! This is deliberately a skeleton: it parses the segment table and hands out a
//! root handle, but field accessors and list/union support come later.

use alloc::vec::Vec;

use crate::BYTES_PER_WORD;
use crate::error::{Error, Result};

/// Maximum number of segments accepted in a message. Matches upstream's
/// `serialize::SEGMENTS_COUNT_LIMIT`: 512 or more is rejected, so at most 511
/// segments are allowed.
pub const SEGMENTS_COUNT_LIMIT: usize = 512;

use super::budget::Budget;
use super::struct_reader::StructReader;

/// A parsed message: borrowed segment bytes plus the segment table.
///
/// # Thread safety
///
/// No interior mutability, therefore automatically `Send + Sync`.
pub struct Reader<'a> {
    segments: Vec<&'a [u8]>,
    /// Size of the segment table in bytes, needed to report the message's total size.
    table_bytes: usize,
}

impl core::fmt::Debug for Reader<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Reader")
            .field("segment_count", &self.segments.len())
            .field("table_bytes", &self.table_bytes)
            .finish()
    }
}

impl<'a> Reader<'a> {
    /// Parses the segment table of a serialized message.
    ///
    /// # Errors
    /// Returns [`Error::Truncated`] when the input is shorter than the declared
    /// segment table or segment bodies, and [`Error::BadSegmentCount`] when the
    /// declared segment count is out of range.
    pub fn new(bytes: &'a [u8]) -> Result<Self> {
        // Word 0: low 32 bits = segment_count - 1, high 32 bits = segment 0 size in words.
        // Splitting the fixed-size array gives infallible 4-byte chunks.
        let first: [u8; BYTES_PER_WORD] = bytes
            .get(..BYTES_PER_WORD)
            .ok_or(Error::Truncated)?
            .try_into()
            .map_err(|_| Error::Truncated)?;
        let (count_bytes, size_bytes) = first.split_at(4);
        let count_bytes: [u8; 4] = count_bytes.try_into().map_err(|_| Error::Truncated)?;
        let size_bytes: [u8; 4] = size_bytes.try_into().map_err(|_| Error::Truncated)?;

        let segment_count = u32::from_le_bytes(count_bytes).wrapping_add(1) as usize;
        if segment_count >= SEGMENTS_COUNT_LIMIT || segment_count == 0 {
            return Err(Error::BadSegmentCount(segment_count));
        }

        let mut sizes = Vec::with_capacity(segment_count);
        sizes.push(u32::from_le_bytes(size_bytes) as usize);

        // Remaining sizes are packed as 4-byte entries right after word 0.
        let extra_count = segment_count - 1;
        let table_bytes = (BYTES_PER_WORD + extra_count * 4).next_multiple_of(BYTES_PER_WORD);
        if bytes.len() < table_bytes {
            return Err(Error::Truncated);
        }
        for i in 0..extra_count {
            let start = BYTES_PER_WORD + i * 4;
            let raw: [u8; 4] = bytes
                .get(start..start + 4)
                .ok_or(Error::Truncated)?
                .try_into()
                .map_err(|_| Error::Truncated)?;
            sizes.push(u32::from_le_bytes(raw) as usize);
        }

        let mut cursor = table_bytes;
        let mut segments = Vec::with_capacity(segment_count);
        for size_words in sizes {
            let len = size_words
                .checked_mul(BYTES_PER_WORD)
                .ok_or(Error::Truncated)?;
            let end = cursor.checked_add(len).ok_or(Error::Truncated)?;
            segments.push(bytes.get(cursor..end).ok_or(Error::Truncated)?);
            cursor = end;
        }

        Ok(Self {
            segments,
            table_bytes,
        })
    }

    /// Total bytes the message occupies, including the segment table.
    #[must_use]
    pub fn total_bytes(&self) -> usize {
        self.table_bytes + self.segments.iter().map(|s| s.len()).sum::<usize>()
    }

    /// Reads `len` bytes starting at `word_index` of `segment_id`.
    ///
    /// Canonicalization needs the source message's raw words, and going through a
    /// checked accessor keeps bounds checking in one place.
    ///
    /// # Errors
    /// [`Error::BadSegment`] or [`Error::OutOfBounds`].
    pub(crate) fn arena_bytes(
        &self,
        segment_id: usize,
        word_index: usize,
        len: usize,
    ) -> Result<Vec<u8>> {
        let start = word_index
            .checked_mul(BYTES_PER_WORD)
            .ok_or(Error::OutOfBounds)?;
        let end = start.checked_add(len).ok_or(Error::OutOfBounds)?;
        self.segment(segment_id)?
            .get(start..end)
            .map(<[u8]>::to_vec)
            .ok_or(Error::OutOfBounds)
    }

    /// Number of segments in this message.
    #[must_use]
    pub fn segment_count(&self) -> usize {
        self.segments.len()
    }

    /// Checks whether the message is [canonical](https://capnproto.org/encoding.html#canonicalization).
    ///
    /// # Errors
    /// Propagates out-of-bounds and nesting-limit errors from the walk.
    pub fn is_canonical(&self) -> Result<bool> {
        crate::wire::canonical::check(self, crate::message::DEFAULT_NESTING_LIMIT)
    }

    /// The segment with the given id.
    pub(crate) fn segment(&self, id: usize) -> Result<&'a [u8]> {
        self.segments
            .get(id)
            .copied()
            .ok_or_else(|| Error::BadSegment(u32::try_from(id).unwrap_or(u32::MAX)))
    }

    /// Reads word `index` of segment `id` as a little-endian `u64`.
    pub(crate) fn word(&self, id: usize, index: usize) -> Result<u64> {
        let start = index
            .checked_mul(BYTES_PER_WORD)
            .ok_or(Error::OutOfBounds)?;
        let end = start
            .checked_add(BYTES_PER_WORD)
            .ok_or(Error::OutOfBounds)?;
        let raw: [u8; 8] = self
            .segment(id)?
            .get(start..end)
            .ok_or(Error::OutOfBounds)?
            .try_into()
            .map_err(|_| Error::OutOfBounds)?;
        Ok(u64::from_le_bytes(raw))
    }

    /// The root pointer lives at word 0 of segment 0.
    ///
    /// # Errors
    /// Propagates out-of-bounds and traversal-limit errors.
    pub fn root(&self, budget: &mut Budget) -> Result<StructReader<'_, 'a>> {
        StructReader::root(self, budget)
    }
}
