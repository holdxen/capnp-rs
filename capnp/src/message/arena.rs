//! The mutable message arena.
//!
//! Holds the message's segments and hands out word-addressed writes. Builder handles are
//! plain `(segment, word)` indexes with **no reference to the arena**: every write takes
//! the arena as `&mut`, so the borrow checker — rather than a runtime flag — enforces
//! exclusive access. Several handles can still coexist because handles own nothing.
//!
//! ## Thread-safety
//!
//! | type | `Send` | `Sync` |
//! |---|---|---|
//! | [`Arena`] | yes | yes |
//! | owning [`super::builder::Builder`] | yes | yes |
//! | handles ([`super::StructBuilder`]) | yes | yes |
//!
//! A handle is `(usize, usize)`-shaped data, and the arena is plain `Vec` state, so both
//! are `Send + Sync`. Sharing still requires a lock: `Arena`'s mutating methods need
//! `&mut self`, so two threads cannot write through the same `&Arena`. The important
//! change from the earlier `RefCell` design is that this is a **compile-time** property
//! with no runtime borrow flag, no possibility of a borrow panic, and no lock of our own.
//!
//! ## Handle/arena pairing
//!
//! Because a handle does not borrow the arena, the type system cannot stop a caller from
//! passing a handle to a different message's arena. Every access validates the segment
//! and word range, so a mismatch is an error rather than corruption, but it is not
//! statically rejected.
//!
//! ## Borrow discipline
//!
//! Callers pass their bytes in rather than receiving a mutable view
//! ([`Arena::write_bytes`] and friends). A `&mut [u8]` view would borrow the arena for as
//! long as it lived, which would stop a second handle from writing in the meantime.

use alloc::vec::Vec;

use super::word::{Allocator, Segment, Word};
use crate::error::{Error, Result};
use crate::wire::BYTES_PER_WORD;

/// Owns the message's segments and hands out word-addressed writes.
pub struct Arena<A: Allocator = super::word::HeapAllocator> {
    segments: Vec<Segment>,
    allocator: A,
    /// High-water mark of allocated words per segment.
    ///
    /// Separate from `Segment::len` so that pre-sizing a segment does not make the
    /// allocator skip the words it just reserved: the first object goes at word 1
    /// (after the root pointer), not at the segment's capacity.
    used: Vec<usize>,
    /// Words a segment may reach before [`Arena::allocate`] starts a new one.
    ///
    /// `usize::MAX` means "never start a new segment": every object goes into the
    /// segment its pointer lives in, which is the single-segment message this crate
    /// wrote before far pointers existed. A smaller value makes the writer span
    /// segments the way a real allocator does, which is also how a caller limits the
    /// size of any one segment.
    segment_limit: usize,
}

impl<A: Allocator> core::fmt::Debug for Arena<A> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Arena")
            .field("segment_count", &self.segment_count())
            .finish_non_exhaustive()
    }
}

impl<A: Allocator> Arena<A> {
    /// A message with no segments yet, whose segments grow without limit.
    pub fn new(allocator: A) -> Self {
        Self {
            segments: Vec::new(),
            allocator,
            used: Vec::new(),
            segment_limit: usize::MAX,
        }
    }

    /// A message whose segments never grow past `segment_limit` words.
    ///
    /// A limit of zero is treated as one word, since a segment cannot be empty once it
    /// holds an object.
    pub fn with_segment_limit(allocator: A, segment_limit: usize) -> Self {
        let mut arena = Self::new(allocator);
        arena.segment_limit = segment_limit.max(1);
        arena
    }

    /// The per-segment word limit this arena writes under.
    #[must_use]
    pub fn segment_limit(&self) -> usize {
        self.segment_limit
    }

    /// Allocates `words` for a new object, preferring `preferred`'s segment.
    ///
    /// The returned pair is the object's `(segment_id, first_word)`. When the preferred
    /// segment cannot hold it without passing [`Self::segment_limit`], a new segment is
    /// appended and the object starts at its word 0. A pointer written to this location
    /// from `preferred` therefore has to be a far pointer; that is the caller's job
    /// ([`super::StructBuilder`] centralizes it).
    ///
    /// # Errors
    /// [`Error::BadSegment`] when `preferred` does not exist, or the allocator's error.
    pub fn allocate(&mut self, preferred: usize, words: usize) -> Result<(usize, usize)> {
        let used = self.next_free_word(preferred)?;
        let end = used.checked_add(words).ok_or(Error::OutOfBounds)?;
        if end <= self.segment_limit {
            return Ok((preferred, self.reserve(preferred, words)?));
        }
        // The new segment must be able to hold the object; `max(1)` keeps an empty
        // object's segment non-empty so its word 0 addresses something.
        let id = self.add_segment(words.max(1))?;
        // The object starts at word 0, so the cursor must move past it before any other
        // allocation in that segment — a landing pad, for instance.
        self.reserve_until(id, words)?;
        Ok((id, 0))
    }

    /// Number of segments allocated so far.
    #[must_use]
    pub fn segment_count(&self) -> usize {
        self.segments.len()
    }

    /// Words in segment `id`, or `None` when the segment does not exist.
    #[must_use]
    pub fn segment_len(&self, id: usize) -> Option<usize> {
        self.segments.get(id).map(Segment::len)
    }

    /// Ensures segment `id` exists with at least `words` words.
    ///
    /// # Errors
    /// [`Error::BadSegment`] when a gap would be created (segments are contiguous),
    /// or the allocator's own error.
    pub fn ensure_segment(&mut self, id: usize, words: usize) -> Result<()> {
        let existing = self.segments.get(id).map(Segment::len);
        if let Some(len) = existing {
            if len >= words {
                return Ok(());
            }
            self.segments[id].grow_to(words);
            return Ok(());
        }
        // Segments must be created in order: a message's segment table is dense.
        if id != self.segment_count() {
            return Err(Error::BadSegment(u32::try_from(id).unwrap_or(u32::MAX)));
        }
        let mut seg = self.allocator.allocate_segment(words)?;
        seg.grow_to(words);
        let initial_used = 0;
        self.segments.push(seg);
        self.used.push(initial_used);
        Ok(())
    }

    /// Appends a new segment of at least `words` words, returning its id.
    ///
    /// # Errors
    /// Propagates the allocator's error.
    pub fn add_segment(&mut self, words: usize) -> Result<usize> {
        let id = self.segment_count();
        let mut seg = self.allocator.allocate_segment(words)?;
        seg.grow_to(words);
        self.segments.push(seg);
        self.used.push(0);
        Ok(id)
    }

    /// Reads a 64-bit word.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the word does not exist.
    pub fn read_word(&self, segment_id: usize, word_index: usize) -> Result<u64> {
        let segment = self
            .segments
            .get(segment_id)
            .ok_or_else(|| Error::BadSegment(u32::try_from(segment_id).unwrap_or(u32::MAX)))?;
        let word = segment.words().get(word_index).ok_or(Error::OutOfBounds)?;
        let bytes: [u8; 8] = *word.as_bytes();
        Ok(u64::from_le_bytes(bytes))
    }

    /// Writes a 64-bit word.
    ///
    /// # Errors
    /// [`Error::BadSegment`] when the segment is missing.
    pub fn write_word(&mut self, segment_id: usize, word_index: usize, value: u64) -> Result<()> {
        let segment = self
            .segments
            .get_mut(segment_id)
            .ok_or_else(|| Error::BadSegment(u32::try_from(segment_id).unwrap_or(u32::MAX)))?;
        segment.grow_to(word_index.checked_add(1).ok_or(Error::OutOfBounds)?);
        segment.words_mut()[word_index] = Word::new(value.to_le_bytes());
        Ok(())
    }

    /// Writes `bytes` at the start of `word_index`, zero-filling the rest of the word.
    ///
    /// # Errors
    /// [`Error::BadSegment`], or [`Error::OutOfBounds`] when the bytes do not fit in
    /// one word.
    pub fn write_bytes_in_word(
        &mut self,
        segment_id: usize,
        word_index: usize,
        bytes: &[u8],
    ) -> Result<()> {
        if bytes.len() > BYTES_PER_WORD {
            return Err(Error::OutOfBounds);
        }
        let segment = self
            .segments
            .get_mut(segment_id)
            .ok_or_else(|| Error::BadSegment(u32::try_from(segment_id).unwrap_or(u32::MAX)))?;
        segment.grow_to(word_index.checked_add(1).ok_or(Error::OutOfBounds)?);
        let word = &mut segment.words_mut()[word_index];
        let dst = word.as_bytes_mut();
        dst.fill(0);
        dst[..bytes.len()].copy_from_slice(bytes);
        Ok(())
    }

    /// Writes `bytes` starting at `word_index`, spanning as many words as needed.
    ///
    /// Bytes are laid out little-endian, word by word, matching the wire format. This
    /// is the safe replacement for handing out a `&mut [u8]` view: the caller passes
    /// the bytes and the arena does the placement, so no borrow outlives the call.
    ///
    /// # Errors
    /// [`Error::BadSegment`], or [`Error::OutOfBounds`] when the span exceeds the
    /// segment.
    pub fn write_bytes(
        &mut self,
        segment_id: usize,
        word_index: usize,
        bytes: &[u8],
    ) -> Result<()> {
        let needed_words = bytes.len().div_ceil(BYTES_PER_WORD);
        let end = word_index
            .checked_add(needed_words)
            .ok_or(Error::OutOfBounds)?;
        let segment = self
            .segments
            .get_mut(segment_id)
            .ok_or_else(|| Error::BadSegment(u32::try_from(segment_id).unwrap_or(u32::MAX)))?;
        if end > segment.len() {
            return Err(Error::OutOfBounds);
        }
        for (i, chunk) in bytes.chunks(BYTES_PER_WORD).enumerate() {
            let word = &mut segment.words_mut()[word_index + i];
            word.write_prefix(chunk).ok_or(Error::OutOfBounds)?;
        }
        Ok(())
    }

    /// Reads `len` bytes starting at `word_index`.
    ///
    /// # Errors
    /// [`Error::BadSegment`], or [`Error::OutOfBounds`] when the span exceeds the
    /// segment.
    pub fn read_bytes(&self, segment_id: usize, word_index: usize, len: usize) -> Result<Vec<u8>> {
        let needed_words = len.div_ceil(BYTES_PER_WORD);
        let end = word_index
            .checked_add(needed_words)
            .ok_or(Error::OutOfBounds)?;
        let segment = self
            .segments
            .get(segment_id)
            .ok_or_else(|| Error::BadSegment(u32::try_from(segment_id).unwrap_or(u32::MAX)))?;
        if end > segment.len() {
            return Err(Error::OutOfBounds);
        }
        let mut out = Vec::with_capacity(needed_words * BYTES_PER_WORD);
        for i in 0..needed_words {
            out.extend_from_slice(segment.words()[word_index + i].as_bytes());
        }
        out.truncate(len);
        Ok(out)
    }

    /// Next word that has never been handed out in `segment_id`.
    ///
    /// This is the arena's allocation cursor. Objects are placed here and the cursor
    /// advances, so allocation stays dense (which matters for canonical form and for
    /// not wasting the space reserved by `ensure_segment`).
    ///
    /// # Errors
    /// [`Error::BadSegment`] when the segment does not exist.
    pub fn next_free_word(&self, segment_id: usize) -> Result<usize> {
        self.used
            .get(segment_id)
            .copied()
            .ok_or_else(|| Error::BadSegment(u32::try_from(segment_id).unwrap_or(u32::MAX)))
    }

    /// Allocates `words` words at the cursor, returning the first word index.
    ///
    /// The cursor advances past the reservation, so consecutive allocations are dense
    /// and never overlap — which is what makes multiple live handles safe.
    ///
    /// # Errors
    /// [`Error::BadSegment`] or the allocator's error.
    pub fn reserve(&mut self, segment_id: usize, words: usize) -> Result<usize> {
        let start = self.next_free_word(segment_id)?;
        let end = start.checked_add(words).ok_or(Error::OutOfBounds)?;
        self.reserve_until(segment_id, end)?;
        Ok(start)
    }

    /// Advances the allocation cursor to `word`, allocating segment space as needed.
    ///
    /// # Errors
    /// [`Error::BadSegment`] or the allocator's error.
    pub fn reserve_until(&mut self, segment_id: usize, word: usize) -> Result<()> {
        self.ensure_segment(segment_id, word)?;
        let slot = self
            .used
            .get_mut(segment_id)
            .ok_or_else(|| Error::BadSegment(u32::try_from(segment_id).unwrap_or(u32::MAX)))?;
        if *slot < word {
            *slot = word;
        }
        Ok(())
    }

    /// Writes `bytes` at an explicit byte offset.
    ///
    /// # Errors
    /// [`Error::BadSegment`], or [`Error::OutOfBounds`] when the span exceeds the
    /// segment.
    pub fn write_bytes_at(
        &mut self,
        segment_id: usize,
        byte_offset: usize,
        bytes: &[u8],
    ) -> Result<()> {
        if !byte_offset.is_multiple_of(BYTES_PER_WORD) && bytes.len() > BYTES_PER_WORD {
            return Err(Error::OutOfBounds);
        }
        let segment = self
            .segments
            .get_mut(segment_id)
            .ok_or_else(|| Error::BadSegment(u32::try_from(segment_id).unwrap_or(u32::MAX)))?;
        // Byte offsets resolve to (word, offset-in-word); a write may straddle words.
        let mut written = 0;
        let mut offset = byte_offset;
        while written < bytes.len() {
            let word_index = offset / BYTES_PER_WORD;
            let in_word = offset % BYTES_PER_WORD;
            if word_index >= segment.len() {
                return Err(Error::OutOfBounds);
            }
            let take = (BYTES_PER_WORD - in_word).min(bytes.len() - written);
            let word = &mut segment.words_mut()[word_index];
            word.as_bytes_mut()[in_word..in_word + take]
                .copy_from_slice(&bytes[written..written + take]);
            written += take;
            offset += take;
        }
        Ok(())
    }

    /// The segments, for serialization.
    #[must_use]
    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    /// Words actually placed in segment `id` (the allocation high-water mark).
    ///
    /// Serialization uses this rather than the segment's capacity, so a message
    /// carrying reserved-but-unused tail words can still be emitted tightly. That is
    /// what lets canonicalization produce byte-minimal output.
    #[must_use]
    pub fn used_words(&self, id: usize) -> usize {
        self.used.get(id).copied().unwrap_or(0)
    }

    /// Returns the allocator, after moving all segments out.
    #[must_use]
    pub fn into_parts(self) -> (Vec<Segment>, A) {
        (self.segments, self.allocator)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::word::HeapAllocator;

    #[test]
    fn allocates_segments_in_order() {
        let mut arena = Arena::new(HeapAllocator);
        assert_eq!(arena.segment_count(), 0);
        let id0 = arena.add_segment(4).unwrap();
        let id1 = arena.add_segment(2).unwrap();
        assert_eq!((id0, id1), (0, 1));
        assert_eq!(arena.segment_len(0), Some(4));
        assert_eq!(arena.segment_len(1), Some(2));
    }

    #[test]
    fn out_of_order_segment_is_rejected() {
        let mut arena = Arena::new(HeapAllocator);
        arena.add_segment(1).unwrap();
        // Segment 5 cannot be created while only segment 0 exists.
        assert!(arena.ensure_segment(5, 1).is_err());
    }

    #[test]
    fn word_roundtrip() {
        let mut arena = Arena::new(HeapAllocator);
        arena.add_segment(2).unwrap();
        arena.write_word(0, 1, 0x0102_0304_0506_0708).unwrap();
        assert_eq!(arena.read_word(0, 1).unwrap(), 0x0102_0304_0506_0708);
    }

    #[test]
    fn missing_segment_is_an_error() {
        let mut arena = Arena::new(HeapAllocator);
        assert!(arena.read_word(3, 0).is_err());
        assert!(arena.write_word(3, 0, 1).is_err());
    }

    #[test]
    fn byte_writes_span_words() {
        let mut arena = Arena::new(HeapAllocator);
        arena.add_segment(2).unwrap();
        // 10 bytes occupy two words; the tail of each word is zero-filled.
        arena.write_bytes(0, 0, b"0123456789").unwrap();
        assert_eq!(arena.read_bytes(0, 0, 10).unwrap(), b"0123456789");
        assert_eq!(
            arena.read_word(0, 0).unwrap(),
            u64::from_le_bytes(*b"01234567")
        );
        // Bytes 8 and 9 ("8" and "9") land in word 1; the rest of that word is zero.
        assert_eq!(
            arena.read_word(0, 1).unwrap(),
            u64::from_le_bytes(*b"89\0\0\0\0\0\0")
        );
    }

    #[test]
    fn byte_write_requires_room() {
        let mut arena = Arena::new(HeapAllocator);
        arena.add_segment(1).unwrap();
        assert!(arena.write_bytes(0, 0, b"012345678").is_err());
        assert!(arena.read_bytes(0, 0, 9).is_err());
    }
}
