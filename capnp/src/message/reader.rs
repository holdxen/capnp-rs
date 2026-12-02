//! Minimal read side, to be grown out.
//!
//! This is deliberately a skeleton: it parses the segment table and hands out a
//! root handle, but field accessors and list/union support come later.


#[cfg(feature = "alloc")]
use alloc::vec::Vec;

use crate::BYTES_PER_WORD;
use crate::error::{Error, Result};

/// Maximum number of segments accepted in a message. Matches upstream's
/// `serialize::SEGMENTS_COUNT_LIMIT`: 512 or more is rejected, so at most 511
/// segments are allowed.
pub const SEGMENTS_COUNT_LIMIT: usize = 512;

use super::budget::Budget;
use super::struct_reader::StructReader;

/// The segment table a [`Reader`] uses.
///
/// The two shapes exist because the reader must stay heap-free when the caller cannot
/// allocate, while the common case should parse the table itself. Choosing by `cfg`
/// rather than by a type parameter keeps `Reader<'a>` non-generic: a `S` parameter
/// would have to appear on every handle, list view and generated reader, which is the
/// cost that made the earlier attempt expensive.
#[cfg(feature = "alloc")]
type SegmentTable<'a> = alloc::vec::Vec<&'a [u8]>;

/// The segment table a [`Reader`] uses: a caller-provided slice when there is no heap.
#[cfg(not(feature = "alloc"))]
type SegmentTable<'a> = &'a [&'a [u8]];

/// A parsed message: borrowed segment bytes plus the segment table.
///
/// # Thread safety
///
/// No interior mutability, therefore automatically `Send + Sync`.
pub struct Reader<'a> {
    segments: SegmentTable<'a>,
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
    #[cfg(feature = "alloc")]
    pub fn new(bytes: &'a [u8]) -> Result<Self> {
        Self::with_word_limit(bytes, usize::MAX)
    }

    /// Parses the segment table, rejecting a message larger than `word_limit`.
    ///
    /// The limit is a *message size*, not a traversal budget: traversal limits are the
    /// caller's `&mut Budget`, because only the caller knows how much work it wants to
    /// authorize. A size limit exists to refuse a peer's claim before its bytes are
    /// sliced, which is what [`crate::serialize::read_message_from_flat_slice`] takes
    /// its parameter for.
    ///
    /// # Errors
    /// - [`Error::Truncated`] when the input is shorter than the declared table or bodies.
    /// - [`Error::BadSegmentCount`] when the declared segment count is out of range.
    /// - [`Error::LimitExceeded`] when the declared bodies exceed `word_limit`.
    #[cfg(feature = "alloc")]
    pub fn with_word_limit(bytes: &'a [u8], word_limit: usize) -> Result<Self> {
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

        // Reject an over-large claim before slicing the bodies: a peer that declares a
        // huge message should not make the reader touch that many bytes first.
        let declared_words: u64 = sizes
            .iter()
            .try_fold(0u64, |acc, &s| acc.checked_add(u64::try_from(s).ok()?))
            .ok_or(Error::Truncated)?;
        if declared_words > word_limit as u64 {
            return Err(Error::LimitExceeded);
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

    /// A reader over segments the caller already sliced.
    ///
    /// This is the heap-free constructor: parsing a message's segment table normally
    /// builds a `Vec`, which a caller without an allocator cannot do. Such a caller
    /// slices the segments itself — the table encoding is published — and hands them
    /// over.
    #[cfg(not(feature = "alloc"))]
    #[must_use]
    pub fn from_segments(segments: &'a [&'a [u8]], table_bytes: usize) -> Self {
        Self {
            segments,
            table_bytes,
        }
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
    #[cfg(feature = "alloc")]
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
