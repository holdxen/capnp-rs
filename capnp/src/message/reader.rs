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
/// allocate, while the common case should parse the table itself. Choosing a variant
/// rather than a type parameter keeps `Reader<'a>` non-generic: a `S` parameter would
/// have to appear on every handle, list view and generated reader, which is the cost
/// that made the earlier attempt expensive.
///
/// [`Self::Borrowed`] is what makes a *constant* reader possible: a generated pointer
/// default embeds its message as `static` bytes, so its reader has to be built by a
/// `const fn` — and a `Vec` cannot be. Both variants dereference to the same slice, so
/// the rest of this file is written against one shape.
enum SegmentTable<'a> {
    /// A table parsed by [`Reader::new`], owned by this reader.
    #[cfg(feature = "alloc")]
    Owned(alloc::vec::Vec<&'a [u8]>),
    /// A table the caller already sliced, or the single `static` segment of a default.
    Borrowed(&'a [&'a [u8]]),
    /// A one-segment message, held as one slice.
    ///
    /// The overwhelmingly common message needs no table at all; keeping it as a slice
    /// avoids the `Vec` that the general parser would otherwise allocate.
    Single(&'a [u8]),
}

impl<'a> SegmentTable<'a> {
    fn len(&self) -> usize {
        match self {
            #[cfg(feature = "alloc")]
            Self::Owned(segments) => segments.len(),
            Self::Borrowed(segments) => segments.len(),
            Self::Single(_) => 1,
        }
    }

    fn get(&self, index: usize) -> Option<&'a [u8]> {
        match self {
            #[cfg(feature = "alloc")]
            Self::Owned(segments) => segments.get(index).copied(),
            Self::Borrowed(segments) => segments.get(index).copied(),
            Self::Single(segment) => (index == 0).then_some(*segment),
        }
    }

    fn iter(&self) -> impl Iterator<Item = &'a [u8]> + '_ {
        (0..self.len()).filter_map(|index| self.get(index))
    }
}

/// A parsed message: borrowed segment bytes plus the segment table.
///
/// # Thread safety
///
/// No interior mutability, therefore automatically `Send + Sync`.
pub struct Reader<'a> {
    segments: SegmentTable<'a>,
    /// Size of the segment table in bytes, needed to report the message's total size.
    table_bytes: usize,
    /// Where `root()` resolves from: `(segment_id, word_index)` of the root pointer.
    ///
    /// `Some` defaults to `(0, 0)`, the message root. A layered protocol that carries
    /// a payload as a nested object (Cap'n Proto RPC's `Payload.content`) can point
    /// here instead, so the payload's bytes are read in place rather than copied
    /// into a fresh message whose root sits at word 0 — the same shape C++
    /// achieves with `AnyPointer::Reader::getAs<T>()`. `None` means an absent root,
    /// which resolves to the default empty struct.
    root_location: Option<(usize, usize)>,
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

        let segment0_words = u32::from_le_bytes(size_bytes) as usize;

        // Remaining sizes are packed as 4-byte entries right after word 0.
        let extra_count = segment_count - 1;
        let table_bytes = (BYTES_PER_WORD + extra_count * 4).next_multiple_of(BYTES_PER_WORD);
        if bytes.len() < table_bytes {
            return Err(Error::Truncated);
        }

        // The common case: one segment, no table to keep. This path allocates nothing.
        if segment_count == 1 {
            if segment0_words as u64 > word_limit as u64 {
                return Err(Error::LimitExceeded);
            }
            let len = segment0_words
                .checked_mul(BYTES_PER_WORD)
                .ok_or(Error::Truncated)?;
            let end = table_bytes.checked_add(len).ok_or(Error::Truncated)?;
            let body = bytes.get(table_bytes..end).ok_or(Error::Truncated)?;
            return Ok(Self {
                segments: SegmentTable::Single(body),
                table_bytes,
                root_location: Some((0, 0)),
            });
        }

        let mut sizes = Vec::with_capacity(segment_count);
        sizes.push(segment0_words);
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
            segments: SegmentTable::Owned(segments),
            table_bytes,
            root_location: Some((0, 0)),
        })
    }

    /// A reader whose root pointer is the object at `(segment_id, word_index)`.
    ///
    /// Like [`Self::new`], but the root is a nested object rather than word 0 of
    /// segment 0. The bytes are still borrowed: this is the zero-copy counterpart
    /// to copying a nested object into a fresh message to make it the root.
    ///
    /// # Errors
    /// Same as [`Self::new`], plus no extra: the location is only validated when
    /// [`Self::root`] follows it, where out-of-range is reported as
    /// [`Error::OutOfBounds`].
    #[cfg(feature = "alloc")]
    pub fn with_root(bytes: &'a [u8], segment_id: usize, word_index: usize) -> Result<Self> {
        let mut reader = Self::new(bytes)?;
        reader.root_location = Some((segment_id, word_index));
        Ok(reader)
    }

    /// A reader whose root is the default empty struct, for a payload whose
    /// content pointer is absent.
    #[cfg(feature = "alloc")]
    pub fn with_null_root(bytes: &'a [u8]) -> Result<Self> {
        let mut reader = Self::new(bytes)?;
        reader.root_location = None;
        Ok(reader)
    }

    /// A reader over segments the caller already sliced.
    ///
    /// This is the heap-free constructor: parsing a message's segment table normally
    /// builds a `Vec`, which a caller without an allocator cannot do. Such a caller
    /// slices the segments itself — the table encoding is published — and hands them
    /// over.
    ///
    /// It is also the constructor for `static` data: a `const fn` can build it, which
    /// is what a generated pointer default needs (its message is a `static` byte array).
    /// Such a reader is built from the segment bodies alone, with `table_bytes` zero.
    #[must_use]
    pub const fn from_segments(segments: &'a [&'a [u8]], table_bytes: usize) -> Self {
        let segments = if segments.len() == 1 {
            SegmentTable::Single(segments[0])
        } else {
            SegmentTable::Borrowed(segments)
        };
        Self {
            segments,
            table_bytes,
            root_location: Some((0, 0)),
        }
    }

    /// Total bytes the message occupies, including the segment table.
    #[must_use]
    pub fn total_bytes(&self) -> usize {
        self.table_bytes + self.segments.iter().map(<[u8]>::len).sum::<usize>()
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

    /// Resolves the root struct.
    ///
    /// By default the root pointer lives at word 0 of segment 0. A reader built
    /// with [`Self::with_root`] instead resolves the pointer at that location,
    /// which lets a nested payload be read without copying it into a new message.
    ///
    /// # Errors
    /// Propagates out-of-bounds and traversal-limit errors.
    pub fn root(&self, budget: &mut Budget) -> Result<StructReader<'_, 'a>> {
        match self.root_location {
            Some((segment_id, word_index)) => StructReader::from_pointer(
                self,
                budget,
                segment_id,
                word_index,
                budget.nesting_limit(),
            ),
            None => Ok(StructReader::null(self, budget.nesting_limit())),
        }
    }

    /// The root as an untyped [`crate::any::AnyPointer`].
    ///
    /// The counterpart of [`Self::root`] for a schema that names the root `AnyPointer`:
    /// the caller decides at read time whether it is a struct or a list. A message with
    /// no root yields a null pointer.
    #[must_use]
    pub fn root_any_pointer(&self) -> crate::any::AnyPointer<'_, 'a> {
        crate::any::AnyPointer::new(self, self.root_location)
    }

    /// The root as an untyped list.
    ///
    /// Used by a generated accessor whose field declares a pointer default: the default
    /// object's message is `static`, and the accessor needs the same `ListBody` a
    /// written field would have produced, together with the message the body lives in.
    ///
    /// # Errors
    /// [`Error::NotAList`] when the root is a struct, plus resolution and limit errors.
    pub fn root_list(&self, budget: &mut Budget) -> Result<crate::any::AnyList<'_, 'a>> {
        self.root_any_pointer().as_list(budget)
    }
}

#[cfg(test)]
mod tests {
    //! Bounds checks on the raw word accessor, tested here because they are the
    //! *second* line of defense.
    //!
    //! `follow()` validates a pointer's reach with `ensure_words` before any word is
    //! read, so the integration tests in `tests/malicious.rs` never reach `word()` with
    //! an out-of-range index — mutating `word()`'s guards left every one of them green.
    //! That makes these guards redundant for the paths the tests exercise, which is
    //! exactly why they need their own tests: a redundant guard that nobody exercises
    //! is one refactor away from being dropped as dead code.
    use super::*;

    /// A one-segment message of `words` words, every word zero.
    fn message(words: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; 8 * (words + 1)];
        bytes[0..4].copy_from_slice(&0u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&u32::try_from(words).unwrap().to_le_bytes());
        bytes
    }

    #[test]
    fn word_index_at_the_end_is_out_of_bounds() {
        let bytes = message(2);
        let reader = Reader::new(&bytes).unwrap();
        assert_eq!(reader.word(0, 0).unwrap(), 0, "word 0 exists");
        assert_eq!(reader.word(0, 1).unwrap(), 0, "word 1 exists");
        assert_eq!(
            reader.word(0, 2),
            Err(Error::OutOfBounds),
            "word 2 does not"
        );
        assert_eq!(
            reader.word(0, usize::MAX),
            Err(Error::OutOfBounds),
            "a huge index must not wrap"
        );
    }

    #[test]
    fn word_index_multiplication_is_checked() {
        let bytes = message(2);
        let reader = Reader::new(&bytes).unwrap();
        // `index * 8` must not wrap. `MAX / 8 + 1` is the first index that overflows.
        assert_eq!(
            reader.word(0, usize::MAX / 8 + 1),
            Err(Error::OutOfBounds),
            "the byte offset must not overflow"
        );
    }

    /// The exact index that passes the multiply and overflows the addition.
    ///
    /// `MAX / 8 * 8` is `MAX - 7`, a valid byte offset, so `index * 8` succeeds; adding
    /// one word then wraps to a *small* number. Without a checked add, `get(0..8)` would
    /// succeed and `word` would return the message's first word for an index near
    /// `usize::MAX` — a silent misread rather than an error. This case is why the add is
    /// checked even though the multiply already guards the common overflow.
    #[test]
    fn word_index_addition_is_checked() {
        let bytes = message(2);
        let reader = Reader::new(&bytes).unwrap();
        assert_eq!(
            reader.word(0, usize::MAX / 8),
            Err(Error::OutOfBounds),
            "an offset that wraps on the add must be rejected, not wrapped"
        );
    }

    #[test]
    fn segment_lookup_is_checked() {
        let bytes = message(1);
        let reader = Reader::new(&bytes).unwrap();
        assert!(reader.word(0, 0).is_ok());
        assert_eq!(
            reader.word(1, 0),
            Err(Error::BadSegment(1)),
            "a missing segment is named"
        );
        assert_eq!(
            reader.word(usize::MAX, 0),
            Err(Error::BadSegment(u32::MAX)),
            "an unrepresentable id reports the saturation"
        );
    }

    /// A `static` reader is what a generated pointer default is made of: the object's
    /// message is a `const` segment, and the reader built from it must resolve without
    /// allocating. This pins both halves — that a `const fn` constructor composes in a
    /// `static` initializer, and that the root pointer is followed as usual.
    #[test]
    fn a_static_reader_over_a_const_segment_resolves_its_root() {
        // Word 0: struct pointer, offset 0, one data word, no pointers.
        // Word 1: the data word, 42.
        const SEGMENT: [u8; 16] = [
            0, 0, 0, 0, 1, 0, 0, 0, // pointer word: upper half = data_words 1
            42, 0, 0, 0, 0, 0, 0, 0, // the data word
        ];
        const SEGMENTS: [&[u8]; 1] = [&SEGMENT];
        static READER: Reader<'static> = Reader::from_segments(&SEGMENTS, 0);

        let mut budget = Budget::new(usize::MAX);
        let root = READER.root(&mut budget).unwrap();
        assert_eq!(root.get_u64(0), 42);
        assert_eq!(READER.segment_count(), 1);
    }

    #[test]
    fn segment_count_limits_are_enforced() {
        // Zero segments is not a message.
        let mut bytes = vec![0u8; 8];
        bytes[0..4].copy_from_slice(&u32::MAX.to_le_bytes()); // count-1 = 0xffffffff
        bytes[4..8].copy_from_slice(&0u32.to_le_bytes());
        assert!(
            Reader::new(&bytes).is_err(),
            "a zero-segment header is rejected"
        );

        // The declared count is a hint; the real bound comes from the available data.
        let mut bytes = vec![0u8; 16];
        bytes[0..4].copy_from_slice(&2u32.to_le_bytes()); // 3 segments declared
        bytes[4..8].copy_from_slice(&1u32.to_le_bytes());
        assert!(
            Reader::new(&bytes).is_err(),
            "a table longer than the data must be truncated, not trusted"
        );
    }
}
