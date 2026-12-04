//! The message builder and its serialized output.
//!
//! The builder owns the arena, so it is `Send + Sync` plain data. Handles returned by it
//! are plain indexes and do not borrow it; each write takes the arena back as `&mut`.
//! See [`super::StructBuilder`] for the handle/arena pairing rule.

use super::arena::Arena;
use super::struct_builder::StructBuilder;
use super::word::{Allocator, HeapAllocator, Segment};
use alloc::vec;
use alloc::vec::Vec;

use crate::error::{Error, Result};
use crate::wire::{BYTES_PER_WORD, Kind};

/// A message under construction.
#[derive(Debug)]
pub struct Builder<A: Allocator = HeapAllocator> {
    arena: Arena<A>,
}

/// A message can be used wherever `&mut Arena` is expected, so a setter reads
/// `root.set_u32(&mut message, 0, 1)` instead of `root.set_u32(message.arena_mut(), 0, 1)`.
impl<A: Allocator> core::ops::Deref for Builder<A> {
    type Target = Arena<A>;

    fn deref(&self) -> &Self::Target {
        &self.arena
    }
}

impl<A: Allocator> core::ops::DerefMut for Builder<A> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.arena
    }
}

impl<A: Allocator> Builder<A> {
    /// A message whose first segment is allocated on demand.
    pub fn new(allocator: A) -> Self {
        Self {
            arena: Arena::new(allocator),
        }
    }

    /// A message whose segments never exceed `segment_limit` words.
    ///
    /// Objects that no longer fit go into a new segment, and the pointer that refers to
    /// them becomes a far pointer. That is the only way a caller can make the writer
    /// span segments; with the default (no limit) every object stays in its pointer's
    /// segment.
    pub fn with_segment_limit(allocator: A, segment_limit: usize) -> Self {
        Self {
            arena: Arena::with_segment_limit(allocator, segment_limit),
        }
    }

    /// The per-segment word limit this message writes under.
    #[must_use]
    pub fn segment_limit(&self) -> usize {
        self.arena.segment_limit()
    }

    /// The arena, for handle construction.
    pub fn arena(&self) -> &Arena<A> {
        &self.arena
    }

    /// Number of segments.
    #[must_use]
    pub fn segment_count(&self) -> usize {
        self.arena.segment_count()
    }

    /// The arena, for writes through a handle.
    pub fn arena_mut(&mut self) -> &mut Arena<A> {
        &mut self.arena
    }

    /// Allocates the root pointer word if the message is still empty, then returns a
    /// handle to the root struct.
    ///
    /// # Errors
    /// Propagates allocation errors.
    pub fn init_root_struct(
        &mut self,
        data_words: usize,
        pointer_count: usize,
    ) -> Result<StructBuilder> {
        // Segment 0 must exist and start with the root pointer word.
        if self.arena.segment_count() == 0 {
            self.arena.add_segment(1)?;
        }
        let body_words = data_words
            .checked_add(pointer_count)
            .ok_or(Error::OutOfBounds)?;
        let body_start = 1; // word 0 is the root pointer
        // Move the allocation cursor past the root pointer *and* its body, so nested
        // objects allocated later cannot overwrite the root.
        self.arena.reserve_until(0, body_start + body_words)?;

        // Root pointer: struct at word 1.
        let upper = u32::try_from(data_words).map_err(|_| Error::OutOfBounds)?
            | (u32::try_from(pointer_count).map_err(|_| Error::OutOfBounds)? << 16);
        // Signed offset is relative to the word after the pointer: 1 - (0 + 1) = 0.
        let offset = i32::try_from(body_start).map_err(|_| Error::OutOfBounds)? - 1;
        let lower = (offset << 2).cast_unsigned() | (Kind::Struct as u32);
        let word = u64::from(lower) | (u64::from(upper) << 32);
        self.arena.write_word(0, 0, word)?;

        Ok(StructBuilder::new(0, body_start, data_words, pointer_count))
    }

    /// The message as a flat byte buffer, including the segment table.
    ///
    /// # Errors
    /// When the message has no segments there is nothing to serialize.
    pub fn to_flat_bytes(&self) -> Result<Vec<u8>> {
        if self.arena.segment_count() == 0 {
            return Err(Error::BuildFailed("message has no segments"));
        }
        let segments = self.arena.segments();
        let seg_count = segments.len();

        // Table: 4-byte count-1, then one 4-byte word count per segment. The whole
        // table is padded to a word boundary.
        let table_words = (1 + seg_count).div_ceil(2).max(1);
        let mut out = Vec::new();
        let mut table = vec![0u8; table_words * BYTES_PER_WORD];

        let count_bytes = u32::try_from(seg_count - 1)
            .map_err(|_| Error::BuildFailed("too many segments"))?
            .to_le_bytes();
        table[..4].copy_from_slice(&count_bytes);
        // Segment 0's size goes in bytes 4..8; the rest follow as packed 4-byte entries.
        let mut entry = 4;
        for id in 0..seg_count {
            // Emit only the words actually used: capacity beyond the cursor is
            // reserved scratch space, not message content.
            let used = self.arena.used_words(id);
            let bytes = u32::try_from(used)
                .map_err(|_| Error::BuildFailed("segment too large"))?
                .to_le_bytes();
            if entry + 4 > table.len() {
                return Err(Error::BuildFailed("segment table overflow"));
            }
            table[entry..entry + 4].copy_from_slice(&bytes);
            entry += 4;
        }
        out.extend_from_slice(&table);

        // Segment bodies.
        for (id, segment) in segments.iter().enumerate() {
            let used = self.arena.used_words(id);
            for word in segment.words().iter().take(used) {
                out.extend_from_slice(word.as_bytes());
            }
        }
        Ok(out)
    }

    /// Serialized size in words, including the segment table.
    #[must_use]
    pub fn size_in_words(&self) -> usize {
        let seg_count = self.arena.segment_count();
        let body: usize = (0..seg_count).map(|id| self.arena.used_words(id)).sum();
        let table = (1 + seg_count).div_ceil(2).max(1);
        body + table
    }

    /// Returns the segments and allocator, consuming the builder.
    #[must_use]
    pub fn into_parts(self) -> (Vec<Segment>, A) {
        self.arena.into_parts()
    }

    /// The message's bytes, as a flat buffer including the segment table.
    ///
    /// # Errors
    /// When the message has no segments.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        self.to_flat_bytes()
    }
}

impl Builder<HeapAllocator> {
    /// A message using the heap allocator.
    #[must_use]
    pub fn new_default() -> Self {
        Self::new(HeapAllocator)
    }

    /// A heap-allocated message whose segments never exceed `segment_limit` words.
    #[must_use]
    pub fn new_default_with_segment_limit(segment_limit: usize) -> Self {
        Self::with_segment_limit(HeapAllocator, segment_limit)
    }

    /// Fills a fresh message with `f`, then serializes it.
    ///
    /// This is the whole "create a message and get its bytes" flow in one call: the
    /// closure receives the message, writes through it, and the bytes come back. The
    /// arena is threaded automatically because `Builder` dereferences to `Arena`:
    ///
    /// ```
    /// let bytes = capnp::message::MessageBuilder::build(|message| {
    ///     let root = message.init_root_struct(1, 1)?;
    ///     root.set_u32(message, 0, 0xabcd)?;
    ///     root.set_text(message, 0, "hello")?;
    ///     Ok(())
    /// })?;
    /// # Ok::<(), capnp::error::Error>(())
    /// ```
    ///
    /// # Errors
    /// Propagates the closure's error, or a serialization error when the closure left
    /// no segments.
    pub fn build<F>(f: F) -> Result<Vec<u8>>
    where
        F: FnOnce(&mut Self) -> Result<()>,
    {
        let mut message = Self::new_default();
        f(&mut message)?;
        message.to_bytes()
    }
}
