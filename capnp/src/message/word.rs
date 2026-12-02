//! The 8-byte aligned word, and the safe allocator trait.
//!
//! Upstream's `Allocator` is an `unsafe trait` returning `NonNull<u8>`, with three
//! documented preconditions (zeroed, valid until deallocation, 8-byte aligned).
//! Making those conditions *type-level* instead of *promise-level* is what lets this
//! crate forbid `unsafe` entirely (decision D6).

use alloc::vec;
use alloc::vec::Vec;

/// One Cap'n Proto word: 8 bytes, aligned to 8.
///
/// The alignment is why messages can be built from a `Vec<Word>` and read back
/// without any unaligned-access feature: allocation goes through this type, so the
/// buffer is aligned by construction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(C, align(8))]
pub struct Word {
    bytes: [u8; 8],
}

impl Word {
    /// The all-zero word.
    pub const ZERO: Self = Self { bytes: [0; 8] };

    /// Builds a word from its bytes.
    #[must_use]
    pub const fn new(bytes: [u8; 8]) -> Self {
        Self { bytes }
    }

    /// The word's bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 8] {
        &self.bytes
    }

    /// Mutable access to the word's bytes.
    pub fn as_bytes_mut(&mut self) -> &mut [u8; 8] {
        &mut self.bytes
    }

    /// Copies `bytes` into this word, zero-filling the remainder.
    ///
    /// # Errors
    /// Returns `None` when more than 8 bytes are supplied.
    pub fn write_prefix(&mut self, bytes: &[u8]) -> Option<()> {
        if bytes.len() > 8 {
            return None;
        }
        self.bytes.fill(0);
        self.bytes[..bytes.len()].copy_from_slice(bytes);
        Some(())
    }
}

/// A zeroed segment of message words.
///
/// Owning a `Vec<Word>` means all three of upstream's allocator preconditions hold by
/// construction: `Word` is 8-byte aligned, the buffer starts zeroed, and it lives as
/// long as its owner.
#[derive(Default)]
pub struct Segment {
    words: Vec<Word>,
}

impl core::fmt::Debug for Segment {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Segment")
            .field("len", &self.words.len())
            .finish_non_exhaustive()
    }
}

impl Segment {
    /// A segment of `len` zeroed words.
    #[must_use]
    pub fn zeroed(len: usize) -> Self {
        Self {
            words: vec![Word::ZERO; len],
        }
    }

    /// Number of words.
    #[must_use]
    pub fn len(&self) -> usize {
        self.words.len()
    }

    /// Whether the segment is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    /// Grows the segment to at least `len` words, zero-filling the new space.
    pub fn grow_to(&mut self, len: usize) {
        if self.words.len() < len {
            self.words.resize(len, Word::ZERO);
        }
    }

    /// The segment's words.
    #[must_use]
    pub fn words(&self) -> &[Word] {
        &self.words
    }

    /// Mutable access to the segment's words.
    pub fn words_mut(&mut self) -> &mut [Word] {
        &mut self.words
    }
}

/// Supplies zeroed segments to the message builder.
///
/// Unlike upstream this is a **safe** trait: implementations cannot violate the
/// zero-initialisation or alignment invariants because they can only hand back a
/// [`Segment`], which already has them.
pub trait Allocator {
    /// Returns a zeroed segment of at least `min_words` words.
    ///
    /// # Errors
    /// Returns an error when the requested size cannot be satisfied.
    fn allocate_segment(&mut self, min_words: usize) -> crate::error::Result<Segment>;
}

/// An allocator that hands out exactly one segment of fixed size, then refuses.
///
/// Useful when the caller owns a preallocated buffer (a fixed-size arena, a stack
/// frame, a bump region) and wants the message to place all its objects there.
/// The second call is an error rather than a panic, so the caller decides how to
/// report exhaustion.
#[derive(Debug)]
pub struct SingleSegmentAllocator {
    /// `None` once the buffer has been handed out.
    segment: Option<Segment>,
}

impl SingleSegmentAllocator {
    /// Wraps a pre-sized segment. It must already be zeroed, which [`Segment`]
    /// guarantees by construction.
    #[must_use]
    pub fn new(segment: Segment) -> Self {
        Self {
            segment: Some(segment),
        }
    }

    /// A single-segment allocator with `words` zeroed words.
    #[must_use]
    pub fn with_words(words: usize) -> Self {
        Self::new(Segment::zeroed(words))
    }

    /// Words available in the buffer.
    #[must_use]
    pub fn capacity_words(&self) -> usize {
        self.segment.as_ref().map_or(0, Segment::len)
    }
}

impl Allocator for SingleSegmentAllocator {
    fn allocate_segment(&mut self, min_words: usize) -> crate::error::Result<Segment> {
        let segment = self.segment.take().ok_or(crate::error::Error::BuildFailed(
            "single-segment allocator already exhausted",
        ))?;
        if segment.len() < min_words {
            return Err(crate::error::Error::BuildFailed(
                "single-segment buffer too small",
            ));
        }
        Ok(segment)
    }
}

/// An allocator that serves the first allocation from a scratch buffer, then falls
/// back to the heap once that buffer is used up.
///
/// This mirrors upstream's `ScratchSpaceHeapAllocator`: small messages typically fit
/// entirely in the scratch space and never touch the allocator.
#[derive(Debug, Default)]
pub struct ScratchSpaceAllocator {
    /// `None` once the scratch buffer has been handed out.
    scratch: Option<Segment>,
    heap: HeapAllocator,
}

impl ScratchSpaceAllocator {
    /// Uses `scratch` for the first segment.
    #[must_use]
    pub fn new(scratch: Segment) -> Self {
        Self {
            scratch: Some(scratch),
            heap: HeapAllocator,
        }
    }

    /// A scratch space of `words` zeroed words.
    #[must_use]
    pub fn with_words(words: usize) -> Self {
        Self::new(Segment::zeroed(words))
    }

    /// Whether the scratch buffer is still available.
    #[must_use]
    pub fn has_scratch(&self) -> bool {
        self.scratch.is_some()
    }
}

impl Allocator for ScratchSpaceAllocator {
    fn allocate_segment(&mut self, min_words: usize) -> crate::error::Result<Segment> {
        if let Some(scratch) = self.scratch.take() {
            if scratch.len() >= min_words {
                return Ok(scratch);
            }
            // Too small: keep it available so a later, smaller request could use it,
            // but serve this one from the heap.
            self.scratch = Some(scratch);
        }
        self.heap.allocate_segment(min_words)
    }
}

/// The default allocator: a fresh zeroed heap segment per request.
#[derive(Debug, Default, Clone, Copy)]
pub struct HeapAllocator;

impl Allocator for HeapAllocator {
    fn allocate_segment(&mut self, min_words: usize) -> crate::error::Result<Segment> {
        Ok(Segment::zeroed(min_words.max(1)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_is_eight_byte_aligned() {
        assert_eq!(core::mem::align_of::<Word>(), 8);
        assert_eq!(core::mem::size_of::<Word>(), 8);
    }

    #[test]
    fn words_in_a_vec_are_contiguous_and_aligned() {
        let words = [Word::ZERO; 4];
        // Consecutive words are exactly 8 bytes apart, which is what the wire
        // format's word addressing assumes.
        let base = words.as_ptr() as usize;
        assert!(base.is_multiple_of(8));
        for i in 0..3 {
            let a = &raw const words[i] as usize;
            let b = &raw const words[i + 1] as usize;
            assert_eq!(b - a, 8);
        }
    }

    #[test]
    fn segment_starts_zeroed() {
        let seg = Segment::zeroed(3);
        assert_eq!(seg.len(), 3);
        for word in seg.words() {
            assert_eq!(word.as_bytes(), &[0; 8]);
        }
    }

    #[test]
    fn grow_zero_fills() {
        let mut seg = Segment::zeroed(1);
        seg.words_mut()[0] = Word::new([1, 2, 3, 4, 5, 6, 7, 8]);
        seg.grow_to(3);
        assert_eq!(seg.len(), 3);
        assert_eq!(
            seg.words()[0].as_bytes(),
            &[1, 2, 3, 4, 5, 6, 7, 8],
            "existing content survives growth"
        );
        assert_eq!(seg.words()[2].as_bytes(), &[0; 8], "new words are zeroed");
    }

    #[test]
    fn heap_allocator_always_zeroes() {
        let mut alloc = HeapAllocator;
        let seg = alloc.allocate_segment(2).unwrap();
        assert_eq!(seg.len(), 2);
        assert!(seg.words().iter().all(|w| w.as_bytes() == &[0; 8]));
    }
}
