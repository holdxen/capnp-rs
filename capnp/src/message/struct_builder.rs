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
use alloc::vec::Vec;

use crate::error::{Error, Result};
use crate::wire::{BITS_PER_WORD, BYTES_PER_WORD, Kind, Pointer};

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

    /// Writes a single bit at `bit_index` within the data section.
    ///
    /// Bits are packed, so this addresses a sub-byte position rather than a whole
    /// field. Only the addressed bit changes; the surrounding bits keep their values.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the bit lies outside the data section.
    pub fn set_bool_field(&self, bit_index: usize, value: bool) -> Result<()> {
        let byte = bit_index / 8;
        let bit = bit_index % 8;
        if byte >= self.data_words * BYTES_PER_WORD {
            return Err(Error::OutOfBounds);
        }
        let byte_start = self.word_index * BYTES_PER_WORD + byte;
        let current = self.arena.read_bytes(
            self.segment_id,
            self.word_index,
            self.data_words * BYTES_PER_WORD,
        )?;
        let old = *current.get(byte).ok_or(Error::OutOfBounds)?;
        let new = if value {
            old | (1 << bit)
        } else {
            old & !(1 << bit)
        };
        self.arena
            .write_bytes_at(self.segment_id, byte_start, &[new])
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

    /// Writes an 8-bit data field.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_u8(&self, field_index: usize, value: u8) -> Result<()> {
        self.set_data_field::<1>(field_index, [value])
    }

    /// Writes a 16-bit data field.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_u16(&self, field_index: usize, value: u16) -> Result<()> {
        self.set_data_field::<2>(field_index, value.to_le_bytes())
    }

    /// Writes a 32-bit float data field.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_f32(&self, field_index: usize, value: f32) -> Result<()> {
        self.set_data_field::<4>(field_index, value.to_le_bytes())
    }

    /// Writes a 64-bit float data field.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_f64(&self, field_index: usize, value: f64) -> Result<()> {
        self.set_data_field::<8>(field_index, value.to_le_bytes())
    }

    /// Writes pointer field `i` as a data blob.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field index is out of range.
    pub fn set_data(&self, i: usize, bytes: &[u8]) -> Result<()> {
        let ptr_word = self.pointer_word(i).ok_or(Error::OutOfBounds)?;
        let count = bytes.len();
        let words = count.div_ceil(BYTES_PER_WORD);
        let body_start = self.arena.reserve(self.segment_id, words)?;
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
            .write_bytes_at(self.segment_id, byte_start, bytes)
    }

    /// Reads back a 32-bit data field.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn get_u32(&self, field_index: usize) -> Result<u32> {
        let bytes = self.data_field::<4>(field_index)?;
        Ok(u32::from_le_bytes(bytes))
    }

    /// Reads back a 16-bit data field.
    ///
    /// A builder can be read: a union's discriminant has to be recoverable after it was
    /// written, and a caller that sets one field may want to check where it left the
    /// others.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn get_u16(&self, field_index: usize) -> Result<u16> {
        let bytes = self.data_field::<2>(field_index)?;
        Ok(u16::from_le_bytes(bytes))
    }

    /// Reads back an 8-bit data field.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn get_u8(&self, field_index: usize) -> Result<u8> {
        let bytes = self.data_field::<1>(field_index)?;
        Ok(bytes[0])
    }

    /// Reads back a bit with a default-value mask.
    ///
    /// The stored bit is `value XOR default`, so the mask applies in both directions.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the bit lies outside the data section.
    pub fn get_bool_field_mask(&self, bit_index: usize, default: bool) -> Result<bool> {
        Ok(self.get_bool_field(bit_index)? ^ default)
    }

    /// Writes a single bit with a default-value mask.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the bit lies outside the data section.
    pub fn set_bool_field_mask(&self, bit_index: usize, value: bool, default: bool) -> Result<()> {
        self.set_bool_field(bit_index, value ^ default)
    }

    /// Reads back a single bit at `bit_index`.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the bit lies outside the data section.
    pub fn get_bool_field(&self, bit_index: usize) -> Result<bool> {
        let byte = self.data_field::<1>(bit_index / 8).map_or(0, |b| b[0]);
        Ok(byte & (1 << (bit_index % 8)) != 0)
    }

    /// Writes an 8-bit data field with a default-value mask.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_u8_masked(&self, field_index: usize, value: u8, mask: u8) -> Result<()> {
        self.set_u8(field_index, value ^ mask)
    }

    /// Writes a 32-bit data field with a default-value mask.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_u32_masked(&self, field_index: usize, value: u32, mask: u32) -> Result<()> {
        self.set_u32(field_index, value ^ mask)
    }

    /// Writes a 64-bit data field with a default-value mask.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_u64_masked(&self, field_index: usize, value: u64, mask: u64) -> Result<()> {
        self.set_u64(field_index, value ^ mask)
    }

    /// Writes a 16-bit data field with a default-value mask.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_u16_masked(&self, field_index: usize, value: u16, mask: u16) -> Result<()> {
        self.set_u16(field_index, value ^ mask)
    }

    /// Writes a 32-bit float with a default-value mask applied to its bits.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_f32_masked(&self, field_index: usize, value: f32, mask: u32) -> Result<()> {
        self.set_u32(field_index, value.to_bits() ^ mask)
    }

    /// Writes a 64-bit float with a default-value mask applied to its bits.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_f64_masked(&self, field_index: usize, value: f64, mask: u64) -> Result<()> {
        self.set_u64(field_index, value.to_bits() ^ mask)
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
        // Claim the body at the allocation cursor. The cursor advances, so a second
        // `init_struct` on this handle gets a distinct, non-overlapping range.
        let body_start = self.arena.reserve(self.segment_id, body_words)?;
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
    /// The text is written by [`Self::set_text`], which allocates and fills the list in
    /// one step. This method exists for callers that need the element count established
    /// before the bytes are known.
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
    /// Inline-composite lists cannot be created through this method because they need
    /// a tag word describing the element layout; use [`Self::init_struct_list`] for
    /// those.
    ///
    /// # Errors
    /// - [`Error::OutOfBounds`] when the field index is out of range.
    /// - [`Error::NotAList`] when `element_size` is inline-composite.
    pub fn init_list(
        &self,
        i: usize,
        element_size: crate::wire::ElementSize,
        count: usize,
    ) -> Result<crate::wire::ListBody> {
        if element_size == crate::wire::ElementSize::InlineComposite {
            return Err(Error::NotAList);
        }
        let ptr_word = self.pointer_word(i).ok_or(Error::OutOfBounds)?;
        let bits = u64::from(element_size.data_bits())
            .checked_mul(u64::try_from(count).unwrap_or(u64::MAX))
            .ok_or(Error::OutOfBounds)?;
        let words = usize::try_from(crate::wire::element::round_bits_up_to_words(bits))
            .map_err(|_| Error::OutOfBounds)?;
        let body_start = self.arena.reserve(self.segment_id, words)?;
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

    /// Writes `text` to element `index` of a pointer-element list.
    ///
    /// ## Why this is separate from `set_primitive_list_element`
    ///
    /// A `List(Text)` element is a pointer, not a value: writing it means allocating a
    /// byte list and pointing at it. That is a different operation from a primitive
    /// element's in-place byte write, and a primitive setter that accepted pointers
    /// would have to know every pointer target's shape.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when `list` is not a pointer-element list.
    /// - [`Error::OutOfBounds`] when `index` is past the list.
    pub fn set_pointer_list_text(
        &self,
        list: crate::wire::ListBody,
        index: usize,
        text: &str,
    ) -> Result<()> {
        let ptr_word = Self::pointer_list_slot(&list, index)?;
        let count = text.len() + 1; // include NUL
        let words = count.div_ceil(BYTES_PER_WORD);
        let body_start = self.arena.reserve(self.segment_id, words)?;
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

    /// Writes `bytes` to element `index` of a pointer-element list as a byte list.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when `list` is not a pointer-element list.
    /// - [`Error::OutOfBounds`] when `index` is past the list.
    pub fn set_pointer_list_data(
        &self,
        list: crate::wire::ListBody,
        index: usize,
        bytes: &[u8],
    ) -> Result<()> {
        let ptr_word = Self::pointer_list_slot(&list, index)?;
        // A byte list's element count is its byte count; unlike text there is no NUL.
        let count = bytes.len();
        let words = count.div_ceil(BYTES_PER_WORD);
        let body_start = self.arena.reserve(self.segment_id, words)?;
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
            .write_bytes_at(self.segment_id, byte_start, bytes)
    }

    /// Writes a capability-table index to element `index` of a pointer-element list.
    ///
    /// A capability element is a pointer word whose low half is the kind bits and whose
    /// high half is the index — no allocation, so this is a plain word write. Index zero
    /// is also the canonical "no capability", matching what [`Self::set_capability`]
    /// writes for a single field.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when `list` is not a pointer-element list.
    /// - [`Error::OutOfBounds`] when `index` is past the list.
    pub fn set_pointer_list_capability(
        &self,
        list: crate::wire::ListBody,
        index: usize,
        cap_index: u32,
    ) -> Result<()> {
        let ptr_word = Self::pointer_list_slot(&list, index)?;
        self.arena.write_word(
            self.segment_id,
            ptr_word,
            crate::wire::Pointer::capability(cap_index).to_word(),
        )
    }

    /// The word index of element `index` in a pointer-element list.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when `list` is not a pointer-element list.
    /// - [`Error::OutOfBounds`] when `index` is past the list.
    fn pointer_list_slot(list: &crate::wire::ListBody, index: usize) -> Result<usize> {        if list.element_size != crate::wire::ElementSize::Pointer {
            return Err(Error::NotAList);
        }
        if index >= list.element_count {
            return Err(Error::OutOfBounds);
        }
        list.word_index.checked_add(index).ok_or(Error::OutOfBounds)
    }

    /// Writes `bytes` to element `index` of a primitive list.
    ///
    /// ## Why a byte slice rather than a typed setter
    ///
    /// A primitive list's elements are `1`, 8, 16, 32 or 64 bits packed into words, so
    /// the write is a read-modify-write of a word at a bit offset. Taking the already
    /// little-endian bytes keeps this independent of the element type: the caller knows
    /// its own width, and one primitive covers all of them instead of five near-copies.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when `list` is an inline-composite or pointer list.
    /// - [`Error::OutOfBounds`] when `index` is past the list, or `bytes` does not fit
    ///   the element.
    pub fn set_primitive_list_element(
        &self,
        list: crate::wire::ListBody,
        index: usize,
        bytes: &[u8],
    ) -> Result<()> {
        use crate::wire::ElementSize;
        if matches!(
            list.element_size,
            ElementSize::InlineComposite | ElementSize::Pointer
        ) {
            return Err(Error::NotAList);
        }
        if index >= list.element_count {
            return Err(Error::OutOfBounds);
        }
        let width = list.element_size.data_bits() as usize;
        if bytes.len() * 8 > width {
            return Err(Error::OutOfBounds);
        }
        let bit_offset = index.checked_mul(width).ok_or(Error::OutOfBounds)?;
        let word = list
            .word_index
            .checked_add(bit_offset / 64)
            .ok_or(Error::OutOfBounds)?;
        let shift = bit_offset % 64;
        // A 64-bit element aligned at bit 0 is the whole word; everything else has to
        // preserve the bytes around it, which is what the mask does.
        let mask = if width == 64 && shift == 0 {
            u64::MAX
        } else {
            // A mask of exactly `bits` low ones, without a wider integer.
            let bits = u32::try_from(bytes.len() * 8).map_err(|_| Error::OutOfBounds)?;
            if bits == 64 {
                u64::MAX
            } else {
                u64::MAX >> (64 - bits)
            }
        };
        let mut value: u64 = 0;
        for (i, byte) in bytes.iter().enumerate() {
            value |= u64::from(*byte) << (i * 8);
        }
        let mask = mask
            .checked_shl(u32::try_from(shift).map_err(|_| Error::OutOfBounds)?)
            .unwrap_or(0);
        let current = self.arena.read_word(self.segment_id, word)?;
        let updated = (current & !mask) | ((value << shift) & mask);
        self.arena.write_word(self.segment_id, word, updated)
    }

    /// Writes `value` to bit element `index` of a boolean list.
    ///
    /// ## Why this cannot be `set_primitive_list_element`
    ///
    /// That setter's mask arithmetic assumes an element is a whole number of bytes: for
    /// a one-bit element it would compute a mask of `u64::MAX >> (64 - 1)` and then shift
    /// it, clearing every bit *except* the target. A bit element needs the opposite —
    /// touch exactly one bit, leave the other seven elements sharing the byte alone.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when `list` is not a bit list.
    /// - [`Error::OutOfBounds`] when `index` is past the list.
    pub fn set_bool_list_element(
        &self,
        list: crate::wire::ListBody,
        index: usize,
        value: bool,
    ) -> Result<()> {
        if list.element_size != crate::wire::ElementSize::Bit {
            return Err(Error::NotAList);
        }
        if index >= list.element_count {
            return Err(Error::OutOfBounds);
        }
        let bit_offset = index
            .checked_mul(usize::try_from(list.step_bits).map_err(|_| Error::OutOfBounds)?)
            .ok_or(Error::OutOfBounds)?;
        let word_offset = bit_offset / BITS_PER_WORD;
        let word = list
            .word_index
            .checked_add(word_offset)
            .ok_or(Error::OutOfBounds)?;
        let shift = u32::try_from(bit_offset % BITS_PER_WORD).map_err(|_| Error::OutOfBounds)?;
        let current = self.arena.read_word(self.segment_id, word)?;
        // Clear the target bit, then set it only if `value`: every other bit in the word
        // belongs to a different element.
        let updated = if value {
            current | (1u64 << shift)
        } else {
            current & !(1u64 << shift)
        };
        self.arena.write_word(self.segment_id, word, updated)
    }

    /// Writes the tag and returns the body for an inline-composite list already
    /// allocated at `ptr_word`.
    ///
    /// ## Why this is one function
    ///
    /// Two callers need exactly this layout: a struct-list field and a struct-list
    /// *element* of a pointer list. Written twice, a wrong tag passes every round-trip
    /// test in both places, because the reader would misinterpret the tag exactly the way
    /// the writer wrote it. Keeping the encoding in one place means one byte-level test
    /// guards both, and a mutation cannot be "fixed" on one side only.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when a count or size does not fit the tag.
    fn write_inline_composite_tag(
        &self,
        ptr_word: usize,
        count: usize,
        element_data_words: usize,
        element_pointer_count: usize,
    ) -> Result<crate::wire::ListBody> {
        let ptr = Pointer::decode(self.arena.read_word(self.segment_id, ptr_word)?);
        if ptr.kind() != Kind::List {
            return Err(Error::NotAList);
        }
        // `body_word_index` resolves the far/short offset the caller just wrote.
        let tag_word = crate::wire::body_word_index(ptr_word, ptr.signed_offset())
            .ok_or(Error::OutOfBounds)?;
        let elements_start = tag_word.checked_add(1).ok_or(Error::OutOfBounds)?;
        let stride = element_data_words
            .checked_add(element_pointer_count)
            .ok_or(Error::OutOfBounds)?;

        let tag_upper = u32::try_from(element_data_words).map_err(|_| Error::OutOfBounds)?
            | (u32::try_from(element_pointer_count).map_err(|_| Error::OutOfBounds)? << 16);
        let tag_lower = u32::try_from(count).map_err(|_| Error::OutOfBounds)? << 2;
        let tag = u64::from(tag_lower) | (u64::from(tag_upper) << 32);
        self.arena.write_word(self.segment_id, tag_word, tag)?;

        Ok(crate::wire::ListBody {
            segment_id: self.segment_id,
            word_index: elements_start,
            element_count: count,
            element_size: crate::wire::ElementSize::InlineComposite,
            step_bits: u32::try_from(stride)
                .map_err(|_| Error::OutOfBounds)?
                .saturating_mul(crate::wire::BITS_PER_WORD_U32),
            struct_data_bits: u32::try_from(element_data_words)
                .map_err(|_| Error::OutOfBounds)?
                .saturating_mul(crate::wire::BITS_PER_WORD_U32),
            struct_pointer_count: element_pointer_count,
        })
    }

    /// Initializes element `index` of a pointer-element list as a struct list.
    ///
    /// ## Why this is a separate method
    ///
    /// `init_pointer_list_element` rejects `ElementSize::InlineComposite`, and rightly
    /// so: an inline-composite body needs a tag word describing the element layout, which
    /// a single element-size argument cannot express. `List(List(Struct))` is nonetheless
    /// a legal schema (the C++ compiler accepts it and emits a nested composite list), so
    /// the outer slot has to be fillable. The two dimensions are parameters here because
    /// the tag has to carry both.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when `outer` is not a pointer-element list.
    /// - [`Error::OutOfBounds`] when `index` is past the outer list, or the body does
    ///   not fit.
    pub fn init_struct_list_element(
        &self,
        outer: crate::wire::ListBody,
        index: usize,
        count: usize,
        element_data_words: usize,
        element_pointer_count: usize,
    ) -> Result<crate::wire::ListBody> {
        if outer.element_size != crate::wire::ElementSize::Pointer {
            return Err(Error::NotAList);
        }
        if index >= outer.element_count {
            return Err(Error::OutOfBounds);
        }
        let ptr_word = outer
            .word_index
            .checked_add(index)
            .ok_or(Error::OutOfBounds)?;

        // The same inline-composite layout `init_struct_list` writes, but targeted at a
        // pointer element instead of a pointer field.
        let stride = element_data_words
            .checked_add(element_pointer_count)
            .ok_or(Error::OutOfBounds)?;
        let element_words = stride.checked_mul(count).ok_or(Error::OutOfBounds)?;
        let body_words = element_words.checked_add(1).ok_or(Error::OutOfBounds)?;
        let tag_word = self.arena.reserve(self.segment_id, body_words)?;

        self.write_pointer(
            ptr_word,
            ptr_word,
            tag_word,
            Kind::List,
            (crate::wire::ElementSize::InlineComposite as u32)
                | (u32::try_from(element_words).map_err(|_| Error::OutOfBounds)? << 3),
        )?;

        self.write_inline_composite_tag(
            ptr_word,
            count,
            element_data_words,
            element_pointer_count,
        )
    }

    /// Initializes element `index` of a pointer-element list as a list of `count`
    /// elements of `element_size`.
    ///
    /// ## Why this is needed
    ///
    /// `List(List(T))` is a list whose elements are lists. `init_list` with
    /// `ElementSize::Pointer` allocates the outer list, but a pointer element holds no
    /// value of its own — something has to fill in each slot, and without this a caller
    /// can allocate the outer list and never write into it.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when `outer` is not a pointer-element list.
    /// - [`Error::OutOfBounds`] when `index` is past the outer list, or the inner body
    ///   does not fit.
    pub fn init_pointer_list_element(
        &self,
        outer: crate::wire::ListBody,
        index: usize,
        element_size: crate::wire::ElementSize,
        count: usize,
    ) -> Result<crate::wire::ListBody> {
        if outer.element_size != crate::wire::ElementSize::Pointer {
            return Err(Error::NotAList);
        }
        if index >= outer.element_count {
            return Err(Error::OutOfBounds);
        }
        if element_size == crate::wire::ElementSize::InlineComposite {
            return Err(Error::NotAList);
        }
        let ptr_word = outer
            .word_index
            .checked_add(index)
            .ok_or(Error::OutOfBounds)?;
        let bits = u64::from(element_size.data_bits())
            .checked_mul(u64::try_from(count).unwrap_or(u64::MAX))
            .ok_or(Error::OutOfBounds)?;
        let words = usize::try_from(crate::wire::element::round_bits_up_to_words(bits))
            .map_err(|_| Error::OutOfBounds)?;
        let body_start = self.arena.reserve(self.segment_id, words)?;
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

    /// Initializes pointer field `i` as a list of `count` structs.
    ///
    /// The wire layout is a tag word followed by tightly packed element bodies. The
    /// list pointer's upper half holds the *word* count of the bodies (excluding the
    /// tag); the tag carries the *element* count in its low half. Getting those two
    /// backwards is the bug class `wire::list` has a dedicated test for.
    ///
    /// # Errors
    /// - [`Error::OutOfBounds`] when the field index is out of range.
    pub fn init_struct_list(
        &self,
        i: usize,
        count: usize,
        element_data_words: usize,
        element_pointer_count: usize,
    ) -> Result<crate::wire::ListBody> {
        let ptr_word = self.pointer_word(i).ok_or(Error::OutOfBounds)?;
        let stride = element_data_words
            .checked_add(element_pointer_count)
            .ok_or(Error::OutOfBounds)?;
        let element_words = stride.checked_mul(count).ok_or(Error::OutOfBounds)?;
        let body_words = element_words.checked_add(1).ok_or(Error::OutOfBounds)?;

        // Body starts at the next free word; word 0 of it is the tag.
        let tag_word = self.arena.reserve(self.segment_id, body_words)?;

        // List pointer: inline composite, word count = element words (tag excluded).
        self.write_pointer(
            ptr_word,
            ptr_word,
            tag_word,
            Kind::List,
            (crate::wire::ElementSize::InlineComposite as u32)
                | (u32::try_from(element_words).map_err(|_| Error::OutOfBounds)? << 3),
        )?;

        // Tag: a struct pointer whose low half carries the element count.
        self.write_inline_composite_tag(
            ptr_word,
            count,
            element_data_words,
            element_pointer_count,
        )
    }

    /// A handle to element `index` of a pointer-element list, as a one-slot struct.
    ///
    /// A pointer list stores one pointer per element, so element `index` occupies
    /// exactly one word starting at `word_index + index`. Viewing it as a struct with
    /// no data words and one pointer slot makes that word writable through the
    /// ordinary `init_*`/`set_*` methods, which is how a list of text or of nested
    /// objects gets built.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when `list` is not a pointer-element list.
    /// - [`Error::OutOfBounds`] when the index is out of range.
    pub fn get_pointer_element(
        &self,
        list: crate::wire::ListBody,
        index: usize,
    ) -> Result<StructBuilder<'a, A>> {
        if list.element_size != crate::wire::ElementSize::Pointer {
            return Err(Error::NotAList);
        }
        let start = list
            .word_index
            .checked_add(index)
            .filter(|_| index < list.element_count)
            .ok_or(Error::OutOfBounds)?;
        Ok(StructBuilder::new(self.arena, list.segment_id, start, 0, 1))
    }

    /// A handle to element `index` of a struct list created by
    /// [`Self::init_struct_list`].
    ///
    /// # Errors
    /// - [`Error::OutOfBounds`] when the index is out of range.
    pub fn get_struct_element(
        &self,
        list: crate::wire::ListBody,
        index: usize,
    ) -> Result<StructBuilder<'a, A>> {
        let start = list.struct_element_start(index).ok_or(Error::OutOfBounds)?;
        Ok(StructBuilder::new(
            self.arena,
            list.segment_id,
            start,
            usize::try_from(list.struct_data_bits / crate::wire::BITS_PER_WORD_U32)
                .map_err(|_| Error::OutOfBounds)?,
            list.struct_pointer_count,
        ))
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
        let body_start = self.arena.reserve(self.segment_id, words)?;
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

    /// Overwrites this struct's data section with `bytes` (one word per 8 bytes).
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when `bytes` exceeds the data section.
    pub(crate) fn write_data_words(&self, bytes: &[u8]) -> Result<()> {
        let cap = self.data_words * BYTES_PER_WORD;
        if bytes.len() > cap {
            return Err(Error::OutOfBounds);
        }
        let offset = self.word_index * BYTES_PER_WORD;
        self.arena
            .write_bytes_at(self.segment_id, offset, bytes)
            .map_err(|_| Error::OutOfBounds)
    }

    /// Overwrites a list body previously created by `init_list`.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when `bytes` exceeds the body.
    pub(crate) fn write_list_body(&self, list: crate::wire::ListBody, bytes: &[u8]) -> Result<()> {
        let cap = list.body_words_usize() * BYTES_PER_WORD;
        if bytes.len() > cap {
            return Err(Error::OutOfBounds);
        }
        let offset = list.word_index * BYTES_PER_WORD;
        self.arena
            .write_bytes_at(list.segment_id, offset, bytes)
            .map_err(|_| Error::OutOfBounds)
    }

    /// Writes pointer field `i` as a capability pointer holding `index`.
    ///
    /// As on the read side, the builder does not own a capability table: it writes
    /// the index the caller has already assigned, and the RPC layer keeps the table
    /// that makes the index meaningful.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field index is out of range.
    pub fn set_capability(&self, i: usize, index: u32) -> Result<()> {
        let ptr_word = self.pointer_word(i).ok_or(Error::OutOfBounds)?;
        self.arena.write_word(
            self.segment_id,
            ptr_word,
            Pointer::capability(index).to_word(),
        )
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

    /// Reserves the struct's own words at the cursor, then builds a handle for it.
    ///
    /// Hand-built coordinates are only valid when the allocation cursor agrees with
    /// them, so tests that allocate bodies must first claim the struct's words.
    fn struct_at_cursor(
        arena: &Arena<HeapAllocator>,
        data_words: usize,
        pointer_count: usize,
    ) -> StructBuilder<'_, HeapAllocator> {
        let start = arena
            .reserve(0, data_words + pointer_count)
            .expect("reserve struct words");
        StructBuilder::new(arena, 0, start, data_words, pointer_count)
    }

    #[test]
    fn writes_and_reads_scalar_fields() {
        let arena = arena();
        let s = struct_at_cursor(&arena, 2, 0);
        s.set_u32(0, 42).unwrap();
        s.set_u64(1, 0x0102_0304_0506_0708).unwrap();
        assert_eq!(s.get_u32(0).unwrap(), 42);
        assert_eq!(s.get_u64(1).unwrap(), 0x0102_0304_0506_0708);
    }

    #[test]
    fn out_of_range_field_is_an_error() {
        let arena = arena();
        let s = struct_at_cursor(&arena, 1, 0);
        // A 1-word data section holds two u32 fields, not three.
        assert!(s.set_u32(2, 1).is_err());
        assert!(s.set_u64(1, 1).is_err());
    }

    #[test]
    fn parent_and_children_can_coexist() {
        let arena = arena();
        let parent = struct_at_cursor(&arena, 1, 2);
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
        let s = struct_at_cursor(&arena, 0, 1);
        s.set_text(0, "hello").unwrap();

        // With 0 data words the single pointer slot is the struct's first word.
        let slot = s.word_index();
        let ptr = Pointer::decode(arena.read_word(0, slot).unwrap());
        assert_eq!(ptr.kind(), Kind::List);
        assert_eq!(ptr.list_element_size(), crate::wire::ElementSize::Byte);
        assert_eq!(ptr.list_element_count(), 6, "5 bytes plus NUL");

        let body = crate::wire::body_word_index(slot, ptr.signed_offset()).unwrap();
        let bytes = arena.read_bytes(0, body, 6).unwrap();
        assert_eq!(bytes, b"hello\0");
    }

    #[test]
    fn clear_makes_pointer_null() {
        let arena = arena();
        let s = struct_at_cursor(&arena, 0, 1);
        let slot = s.word_index();
        s.set_text(0, "x").unwrap();
        assert_ne!(arena.read_word(0, slot).unwrap(), 0);
        s.clear(0).unwrap();
        assert_eq!(arena.read_word(0, slot).unwrap(), 0);
    }
}
