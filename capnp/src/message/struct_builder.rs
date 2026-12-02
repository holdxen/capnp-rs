//! The mutable struct handle and the message builder.
//!
//! Handles are `(arena, segment, word)` indexes and are `Copy`, so a parent and
//! several children can be alive and written to at the same time. That is the whole
//! reason for the `RefCell`-arena design (decision D5).
//!
//! Unlike the read side, builder handles are neither `Send` nor `Sync`: they borrow
//! an `Arena`, and `&Arena: Send` would require `Arena: Sync`, which a `RefCell`
//! never is. Writing needs exclusive access, so this is inherent rather than a
//! oversight. See `PLAN.md` §8.2.

use super::arena::Arena;
use super::word::Allocator;
use crate::error::{Error, Result};
use crate::wire::{BYTES_PER_WORD, Kind, Pointer};

/// A handle to a struct under construction.
#[derive(Clone, Copy, Debug)]
pub struct StructBuilder<'a, A: Allocator = super::word::HeapAllocator> {
    arena: &'a Arena<A>,
    segment_id: usize,
    /// Word index of the data section.
    word_index: usize,
    data_words: usize,
    pointer_count: usize,
}

impl<'a, A: Allocator> StructBuilder<'a, A> {
    /// Builds a handle from already-allocated coordinates.
    pub(crate) fn new(
        arena: &'a Arena<A>,
        segment_id: usize,
        word_index: usize,
        data_words: usize,
        pointer_count: usize,
    ) -> Self {
        Self {
            arena,
            segment_id,
            word_index,
            data_words,
            pointer_count,
        }
    }

    /// The segment containing this struct.
    #[must_use]
    pub fn segment_id(&self) -> usize {
        self.segment_id
    }

    /// Word index of the data section.
    #[must_use]
    pub fn word_index(&self) -> usize {
        self.word_index
    }

    /// Data section size in words.
    #[must_use]
    pub fn data_size_words(&self) -> usize {
        self.data_words
    }

    /// Number of pointer slots.
    #[must_use]
    pub fn pointer_count(&self) -> usize {
        self.pointer_count
    }

    /// Writes a 32-bit data field.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_u32(&self, field_index: usize, value: u32) -> Result<()> {
        self.set_data_field::<4>(field_index, value.to_le_bytes())
    }

    /// Writes a 64-bit data field.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_u64(&self, field_index: usize, value: u64) -> Result<()> {
        self.set_data_field::<8>(field_index, value.to_le_bytes())
    }

    /// Writes a 16-bit data field.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_u16(&self, field_index: usize, value: u16) -> Result<()> {
        self.set_data_field::<2>(field_index, value.to_le_bytes())
    }

    /// Reads back a 32-bit data field.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn get_u32(&self, field_index: usize) -> Result<u32> {
        let bytes = self.data_field::<4>(field_index)?;
        Ok(u32::from_le_bytes(bytes))
    }

    /// Reads back a 64-bit data field.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn get_u64(&self, field_index: usize) -> Result<u64> {
        let bytes = self.data_field::<8>(field_index)?;
        Ok(u64::from_le_bytes(bytes))
    }

    fn data_field<const N: usize>(&self, field_index: usize) -> Result<[u8; N]> {
        let offset = field_index.checked_mul(N).ok_or(Error::OutOfBounds)?;
        if offset + N > self.data_words * BYTES_PER_WORD {
            return Err(Error::OutOfBounds);
        }
        let bytes: Vec<u8> = self.arena.read_bytes(
            self.segment_id,
            self.word_index,
            self.data_words * BYTES_PER_WORD,
        )?;
        bytes
            .get(offset..offset + N)
            .ok_or(Error::OutOfBounds)?
            .try_into()
            .map_err(|_| Error::OutOfBounds)
    }

    fn set_data_field<const N: usize>(&self, field_index: usize, value: [u8; N]) -> Result<()> {
        let offset = field_index.checked_mul(N).ok_or(Error::OutOfBounds)?;
        if offset + N > self.data_words * BYTES_PER_WORD {
            return Err(Error::OutOfBounds);
        }
        let byte_start = self.word_index * BYTES_PER_WORD + offset;
        self.arena
            .write_bytes_at(self.segment_id, byte_start, &value)
    }

    /// Word index of pointer slot `i`, if this struct has one.
    pub(crate) fn pointer_word(&self, i: usize) -> Option<usize> {
        if i >= self.pointer_count {
            return None;
        }
        self.word_index.checked_add(self.data_words)?.checked_add(i)
    }

    /// Initializes pointer field `i` as a struct of the given shape, returning a handle.
    ///
    /// # Errors
    /// - [`Error::OutOfBounds`] when the field index is out of range.
    pub fn init_struct(
        &self,
        i: usize,
        data_words: usize,
        pointer_count: usize,
    ) -> Result<StructBuilder<'a, A>> {
        let ptr_word = self.pointer_word(i).ok_or(Error::OutOfBounds)?;
        let body_words = data_words
            .checked_add(pointer_count)
            .ok_or(Error::OutOfBounds)?;
        // Allocate the body right after the highest word in use.
        let body_start = self.arena.next_free_word(self.segment_id)?;
        self.arena
            .ensure_segment(self.segment_id, body_start + body_words)?;
        let upper = u32::try_from(data_words).map_err(|_| Error::OutOfBounds)?
            | (u32::try_from(pointer_count).map_err(|_| Error::OutOfBounds)? << 16);
        self.write_pointer(ptr_word, ptr_word, body_start, Kind::Struct, upper)?;
        Ok(StructBuilder::new(
            self.arena,
            self.segment_id,
            body_start,
            data_words,
            pointer_count,
        ))
    }

    /// Initializes pointer field `i` as text of exactly `len` bytes (plus NUL).
    ///
    /// The string content is written through [`Self::text_bytes_mut`]; a leading write
    /// helper is provided by [`Self::set_text`] for the common case.
    ///
    /// # Errors
    /// - [`Error::OutOfBounds`] when the field index is out of range.
    pub fn init_text(&self, i: usize, len: usize) -> Result<()> {
        self.init_list(i, crate::wire::ElementSize::Byte, len + 1)?;
        // The NUL terminator is the last element; the buffer starts zeroed, so setting
        // the length is enough as long as callers write only the first `len` bytes.
        Ok(())
    }

    /// Initializes pointer field `i` as a list of `count` elements of `element_size`.
    ///
    /// # Errors
    /// - [`Error::OutOfBounds`] when the field index is out of range.
    pub fn init_list(
        &self,
        i: usize,
        element_size: crate::wire::ElementSize,
        count: usize,
    ) -> Result<crate::wire::ListBody> {
        let ptr_word = self.pointer_word(i).ok_or(Error::OutOfBounds)?;
        let bits = u64::from(element_size.data_bits())
            .checked_mul(u64::try_from(count).unwrap_or(u64::MAX))
            .ok_or(Error::OutOfBounds)?;
        let words = usize::try_from(crate::wire::element::round_bits_up_to_words(bits))
            .map_err(|_| Error::OutOfBounds)?;
        let body_start = self.arena.next_free_word(self.segment_id)?;
        self.arena
            .ensure_segment(self.segment_id, body_start + words)?;
        self.write_pointer(
            ptr_word,
            ptr_word,
            body_start,
            Kind::List,
            (element_size as u32) | (u32::try_from(count).map_err(|_| Error::OutOfBounds)? << 3),
        )?;
        Ok(crate::wire::ListBody {
            segment_id: self.segment_id,
            word_index: body_start,
            element_count: count,
            element_size,
            step_bits: element_size.data_bits(),
            struct_data_bits: element_size.data_bits(),
            struct_pointer_count: 0,
        })
    }

    /// Writes text into pointer field `i` in one call.
    ///
    /// # Errors
    /// - [`Error::OutOfBounds`] when the field index is out of range.
    pub fn set_text(&self, i: usize, text: &str) -> Result<()> {
        let ptr_word = self.pointer_word(i).ok_or(Error::OutOfBounds)?;
        let len = text.len();
        let count = len + 1; // include NUL
        let words = count.div_ceil(BYTES_PER_WORD);
        let body_start = self.arena.next_free_word(self.segment_id)?;
        self.arena
            .ensure_segment(self.segment_id, body_start + words)?;
        self.write_pointer(
            ptr_word,
            ptr_word,
            body_start,
            Kind::List,
            (crate::wire::ElementSize::Byte as u32)
                | (u32::try_from(count).map_err(|_| Error::OutOfBounds)? << 3),
        )?;
        let byte_start = body_start * BYTES_PER_WORD;
        self.arena
            .write_bytes_at(self.segment_id, byte_start, text.as_bytes())
    }

    /// Writes the raw bytes of a text field previously initialized with `init_text`.
    ///
    /// # Errors
    /// - [`Error::OutOfBounds`] when the bytes do not fit.
    pub fn write_text_bytes(&self, i: usize, bytes: &[u8]) -> Result<()> {
        let ptr_word = self.pointer_word(i).ok_or(Error::OutOfBounds)?;
        let ptr = Pointer::decode(self.arena.read_word(self.segment_id, ptr_word)?);
        if ptr.kind() != Kind::List {
            return Err(Error::NotAList);
        }
        let body = crate::wire::body_word_index(ptr_word, ptr.signed_offset())
            .ok_or(Error::OutOfBounds)?;
        let byte_start = body * BYTES_PER_WORD;
        self.arena
            .write_bytes_at(self.segment_id, byte_start, bytes)
    }

    /// Marks pointer field `i` as null, releasing nothing (the words stay allocated).
    ///
    /// # Errors
    /// - [`Error::OutOfBounds`] when the field index is out of range.
    pub fn clear(&self, i: usize) -> Result<()> {
        let ptr_word = self.pointer_word(i).ok_or(Error::OutOfBounds)?;
        self.arena.write_word(self.segment_id, ptr_word, 0)
    }

    /// Writes a pointer word describing an object at `target_word`.
    fn write_pointer(
        &self,
        ptr_word: usize,
        _from: usize,
        target_word: usize,
        kind: Kind,
        upper: u32,
    ) -> Result<()> {
        // The offset is relative to the word *after* the pointer word.
        let offset = i64::try_from(target_word)
            .ok()
            .and_then(|t| {
                t.checked_sub(i64::try_from(ptr_word).ok()?)
                    .and_then(|d| d.checked_sub(1))
            })
            .ok_or(Error::OutOfBounds)?;
        let offset = i32::try_from(offset).map_err(|_| Error::OutOfBounds)?;
        let lower = (offset << 2).cast_unsigned() | (kind as u32);
        let word = u64::from(lower) | (u64::from(upper) << 32);
        self.arena.write_word(self.segment_id, ptr_word, word)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::word::HeapAllocator;

    fn arena() -> Arena<HeapAllocator> {
        let arena = Arena::new(HeapAllocator);
        arena.add_segment(8).unwrap();
        arena
    }

    #[test]
    fn writes_and_reads_scalar_fields() {
        let arena = arena();
        let s = StructBuilder::new(&arena, 0, 0, 2, 0);
        s.set_u32(0, 42).unwrap();
        s.set_u64(1, 0x0102_0304_0506_0708).unwrap();
        assert_eq!(s.get_u32(0).unwrap(), 42);
        assert_eq!(s.get_u64(1).unwrap(), 0x0102_0304_0506_0708);
    }

    #[test]
    fn out_of_range_field_is_an_error() {
        let arena = arena();
        let s = StructBuilder::new(&arena, 0, 0, 1, 0);
        // A 1-word data section holds two u32 fields, not three.
        assert!(s.set_u32(2, 1).is_err());
        assert!(s.set_u64(1, 1).is_err());
    }

    #[test]
    fn parent_and_children_can_coexist() {
        let arena = arena();
        let parent = StructBuilder::new(&arena, 0, 0, 1, 2);
        parent.set_u32(0, 42).unwrap();

        let a = parent.init_struct(0, 1, 0).unwrap();
        let b = parent.init_struct(1, 1, 0).unwrap();
        a.set_u32(0, 100).unwrap();
        b.set_u32(0, 200).unwrap();

        // The parent is still writable while both children are alive.
        parent.set_u32(0, 43).unwrap();

        assert_eq!(parent.get_u32(0).unwrap(), 43);
        assert_eq!(a.get_u32(0).unwrap(), 100);
        assert_eq!(b.get_u32(0).unwrap(), 200);
        assert_ne!(
            a.word_index(),
            b.word_index(),
            "children get distinct space"
        );
    }

    #[test]
    fn set_text_writes_string_and_nul() {
        let arena = arena();
        let s = StructBuilder::new(&arena, 0, 0, 0, 1);
        s.set_text(0, "hello").unwrap();

        // With 0 data words the single pointer slot is word 0.
        let ptr = Pointer::decode(arena.read_word(0, 0).unwrap());
        assert_eq!(ptr.kind(), Kind::List);
        assert_eq!(ptr.list_element_size(), crate::wire::ElementSize::Byte);
        assert_eq!(ptr.list_element_count(), 6, "5 bytes plus NUL");

        let body = crate::wire::body_word_index(0, ptr.signed_offset()).unwrap();
        let bytes = arena.read_bytes(0, body, 6).unwrap();
        assert_eq!(bytes, b"hello\0");
    }

    #[test]
    fn clear_makes_pointer_null() {
        let arena = arena();
        let s = StructBuilder::new(&arena, 0, 0, 0, 1);
        s.set_text(0, "x").unwrap();
        assert_ne!(arena.read_word(0, 0).unwrap(), 0);
        s.clear(0).unwrap();
        assert_eq!(arena.read_word(0, 0).unwrap(), 0);
    }
}
