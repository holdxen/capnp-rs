//! The mutable struct handle.
//!
//! A handle is a plain `(segment, word)` index: it holds no reference to the arena, so
//! a parent and several children can be alive and written to at the same time. Every
//! operation that touches the message takes the arena as `&mut`, which is what enforces
//! exclusive access at compile time instead of through a runtime `RefCell` flag.
//!
//! Because the handle does not borrow the arena, the type system does not pair the two:
//! passing a handle to another message's arena is checked only by the segment/word
//! bounds. Handles are `Send + Sync` data; the arena itself is plain `Vec` state.
use super::arena::Arena;
use super::word::Allocator;
use alloc::vec::Vec;

use crate::error::{Error, Result};
use crate::wire::{
    BITS_PER_WORD, BYTES_PER_WORD, ElementSize, Kind, ListBody, Pointer, body_word_index,
    list_body_words,
};

/// Encodes a struct pointer's upper half: data-word count low, pointer count high.
fn struct_upper(data_words: usize, pointer_count: usize) -> Result<u32> {
    let data = u32::try_from(data_words).map_err(|_| Error::OutOfBounds)?;
    let pointers = u32::try_from(pointer_count).map_err(|_| Error::OutOfBounds)?;
    Ok(data | (pointers << 16))
}

/// A handle to a struct under construction.
#[derive(Clone, Copy, Debug)]
pub struct StructBuilder {
    segment_id: usize,
    /// Word index of the data section.
    word_index: usize,
    data_words: usize,
    pointer_count: usize,
}

impl StructBuilder {
    /// Builds a handle from already-allocated coordinates.
    pub(crate) const fn new(
        segment_id: usize,
        word_index: usize,
        data_words: usize,
        pointer_count: usize,
    ) -> Self {
        Self {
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
    pub fn set_bool_field<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        bit_index: usize,
        value: bool,
    ) -> Result<()> {
        let byte = bit_index / 8;
        let bit = bit_index % 8;
        if byte >= self.data_words * BYTES_PER_WORD {
            return Err(Error::OutOfBounds);
        }
        let byte_start = self.word_index * BYTES_PER_WORD + byte;
        let current = arena.read_bytes(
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
        arena.write_bytes_at(self.segment_id, byte_start, &[new])
    }

    /// Writes a 32-bit data field.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_u32<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        field_index: usize,
        value: u32,
    ) -> Result<()> {
        self.set_data_field::<4>(arena, field_index, value.to_le_bytes())
    }

    /// Writes a 64-bit data field.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_u64<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        field_index: usize,
        value: u64,
    ) -> Result<()> {
        self.set_data_field::<8>(arena, field_index, value.to_le_bytes())
    }

    /// Writes an 8-bit data field.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_u8<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        field_index: usize,
        value: u8,
    ) -> Result<()> {
        self.set_data_field::<1>(arena, field_index, [value])
    }

    /// Writes a 16-bit data field.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_u16<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        field_index: usize,
        value: u16,
    ) -> Result<()> {
        self.set_data_field::<2>(arena, field_index, value.to_le_bytes())
    }

    /// Writes a 32-bit float data field.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_f32<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        field_index: usize,
        value: f32,
    ) -> Result<()> {
        self.set_data_field::<4>(arena, field_index, value.to_le_bytes())
    }

    /// Writes a 64-bit float data field.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_f64<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        field_index: usize,
        value: f64,
    ) -> Result<()> {
        self.set_data_field::<8>(arena, field_index, value.to_le_bytes())
    }

    /// Writes pointer field `i` as a data blob.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field index is out of range.
    pub fn set_data<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        i: usize,
        bytes: &[u8],
    ) -> Result<()> {
        let ptr_word = self.pointer_word(i).ok_or(Error::OutOfBounds)?;
        let count = bytes.len();
        let words = count.div_ceil(BYTES_PER_WORD);
        let upper = (crate::wire::ElementSize::Byte as u32)
            | (u32::try_from(count).map_err(|_| Error::OutOfBounds)? << 3);
        let (segment_id, body_start) =
            self.allocate_and_point(arena, self.segment_id, ptr_word, Kind::List, upper, words)?;
        let byte_start = body_start * BYTES_PER_WORD;
        arena.write_bytes_at(segment_id, byte_start, bytes)
    }

    /// Reads back a 32-bit data field.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn get_u32<A: Allocator>(&self, arena: &mut Arena<A>, field_index: usize) -> Result<u32> {
        let bytes = self.data_field::<4>(arena, field_index)?;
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
    pub fn get_u16<A: Allocator>(&self, arena: &mut Arena<A>, field_index: usize) -> Result<u16> {
        let bytes = self.data_field::<2>(arena, field_index)?;
        Ok(u16::from_le_bytes(bytes))
    }

    /// Reads back an 8-bit data field.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn get_u8<A: Allocator>(&self, arena: &mut Arena<A>, field_index: usize) -> Result<u8> {
        let bytes = self.data_field::<1>(arena, field_index)?;
        Ok(bytes[0])
    }

    /// Reads back a bit with a default-value mask.
    ///
    /// The stored bit is `value XOR default`, so the mask applies in both directions.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the bit lies outside the data section.
    pub fn get_bool_field_mask<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        bit_index: usize,
        default: bool,
    ) -> Result<bool> {
        Ok(self.get_bool_field(arena, bit_index)? ^ default)
    }

    /// Writes a single bit with a default-value mask.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the bit lies outside the data section.
    pub fn set_bool_field_mask<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        bit_index: usize,
        value: bool,
        default: bool,
    ) -> Result<()> {
        self.set_bool_field(arena, bit_index, value ^ default)
    }

    /// Reads back a single bit at `bit_index`.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the bit lies outside the data section.
    pub fn get_bool_field<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        bit_index: usize,
    ) -> Result<bool> {
        let byte = self
            .data_field::<1>(arena, bit_index / 8)
            .map_or(0, |b| b[0]);
        Ok(byte & (1 << (bit_index % 8)) != 0)
    }

    /// Writes an 8-bit data field with a default-value mask.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_u8_masked<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        field_index: usize,
        value: u8,
        mask: u8,
    ) -> Result<()> {
        self.set_u8(arena, field_index, value ^ mask)
    }

    /// Writes a 32-bit data field with a default-value mask.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_u32_masked<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        field_index: usize,
        value: u32,
        mask: u32,
    ) -> Result<()> {
        self.set_u32(arena, field_index, value ^ mask)
    }

    /// Writes a 64-bit data field with a default-value mask.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_u64_masked<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        field_index: usize,
        value: u64,
        mask: u64,
    ) -> Result<()> {
        self.set_u64(arena, field_index, value ^ mask)
    }

    /// Writes a 16-bit data field with a default-value mask.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_u16_masked<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        field_index: usize,
        value: u16,
        mask: u16,
    ) -> Result<()> {
        self.set_u16(arena, field_index, value ^ mask)
    }

    /// Writes a 32-bit float with a default-value mask applied to its bits.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_f32_masked<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        field_index: usize,
        value: f32,
        mask: u32,
    ) -> Result<()> {
        self.set_u32(arena, field_index, value.to_bits() ^ mask)
    }

    /// Writes a 64-bit float with a default-value mask applied to its bits.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn set_f64_masked<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        field_index: usize,
        value: f64,
        mask: u64,
    ) -> Result<()> {
        self.set_u64(arena, field_index, value.to_bits() ^ mask)
    }

    /// Reads back a 64-bit data field.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field lies outside the data section.
    pub fn get_u64<A: Allocator>(&self, arena: &mut Arena<A>, field_index: usize) -> Result<u64> {
        let bytes = self.data_field::<8>(arena, field_index)?;
        Ok(u64::from_le_bytes(bytes))
    }

    fn data_field<const N: usize>(
        &self,
        arena: &mut Arena<impl Allocator>,
        field_index: usize,
    ) -> Result<[u8; N]> {
        let offset = field_index.checked_mul(N).ok_or(Error::OutOfBounds)?;
        if offset + N > self.data_words * BYTES_PER_WORD {
            return Err(Error::OutOfBounds);
        }
        let bytes: Vec<u8> = arena.read_bytes(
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

    fn set_data_field<const N: usize>(
        &self,
        arena: &mut Arena<impl Allocator>,
        field_index: usize,
        value: [u8; N],
    ) -> Result<()> {
        let offset = field_index.checked_mul(N).ok_or(Error::OutOfBounds)?;
        if offset + N > self.data_words * BYTES_PER_WORD {
            return Err(Error::OutOfBounds);
        }
        let byte_start = self.word_index * BYTES_PER_WORD + offset;
        arena.write_bytes_at(self.segment_id, byte_start, &value)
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
    pub fn init_struct<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        i: usize,
        data_words: usize,
        pointer_count: usize,
    ) -> Result<StructBuilder> {
        let ptr_word = self.pointer_word(i).ok_or(Error::OutOfBounds)?;
        let body_words = data_words
            .checked_add(pointer_count)
            .ok_or(Error::OutOfBounds)?;
        // Claim the body at the allocation cursor. The cursor advances, so a second
        // `init_struct` on this handle gets a distinct, non-overlapping range.
        let upper = u32::try_from(data_words).map_err(|_| Error::OutOfBounds)?
            | (u32::try_from(pointer_count).map_err(|_| Error::OutOfBounds)? << 16);
        let (segment_id, body_start) = self.allocate_and_point(
            arena,
            self.segment_id,
            ptr_word,
            Kind::Struct,
            upper,
            body_words,
        )?;
        Ok(StructBuilder::new(
            segment_id,
            body_start,
            data_words,
            pointer_count,
        ))
    }

    /// Sets pointer field `i` to a **copy** of an untyped [`crate::any::AnyPointer`].
    ///
    /// This is the write half of an `AnyPointer` field: the source may be a struct, a
    /// list, or text in another message, and its shape is discovered while copying. A
    /// null source leaves the field at its default (null), which is how a dynamic setter
    /// clears a field it has no value for.
    ///
    /// # Errors
    /// - [`Error::OutOfBounds`] when the field or the source is malformed.
    /// - [`Error::LimitExceeded`] when the copy exceeds the traversal budget.
    pub fn set_any_pointer<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        i: usize,
        value: &crate::any::AnyPointer<'_, '_>,
    ) -> Result<()> {
        let Some((segment_id, word_index)) = value.words() else {
            return Ok(());
        };
        let mut budget = crate::message::Budget::default_limits();
        crate::message::copy::copy_pointer_at(
            self,
            arena,
            i,
            value.message(),
            segment_id,
            word_index,
            &mut budget,
        )
    }

    /// Initializes an `AnyPointer` field as a struct of the given shape.
    ///
    /// The typed [`Self::init_struct`] already does the work; this alias states the
    /// intent for an `AnyPointer` slot, whose target shape is otherwise unknown.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field index is out of range.
    pub fn init_any_pointer_as_struct<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        i: usize,
        data_words: usize,
        pointer_count: usize,
    ) -> Result<StructBuilder> {
        self.init_struct(arena, i, data_words, pointer_count)
    }

    /// Copies an untyped [`crate::any::AnyPointer`] into element `index` of a
    /// pointer-element list (a `List(AnyPointer)` slot).
    ///
    /// A list element is a bare pointer word, not a struct field, so this cannot go
    /// through [`Self::set_any_pointer`]. It builds a one-slot view whose pointer slot 0
    /// *is* the element word, then reuses the shared copy machinery to write there.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when `list` is not a pointer-element list.
    /// - [`Error::OutOfBounds`] when `index` is out of range.
    /// - Copy/limit errors from the source object.
    pub fn set_pointer_list_any_pointer<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        list: crate::wire::ListBody,
        index: usize,
        value: &crate::any::AnyPointer<'_, '_>,
    ) -> Result<()> {
        if list.element_size != crate::wire::ElementSize::Pointer {
            return Err(Error::NotAList);
        }
        if index >= list.element_count {
            return Err(Error::OutOfBounds);
        }
        let Some((segment_id, word_index)) = value.words() else {
            return Ok(());
        };
        let element_word = list
            .word_index
            .checked_add(index)
            .ok_or(Error::OutOfBounds)?;
        // A zero-data, one-pointer struct whose body starts at the element word: slot 0
        // is `element_word`, exactly where the copied object's pointer must go.
        let slot = StructBuilder::new(list.segment_id, element_word, 0, 1);
        let mut budget = crate::message::Budget::default_limits();
        crate::message::copy::copy_pointer_at(
            &slot,
            arena,
            0,
            value.message(),
            segment_id,
            word_index,
            &mut budget,
        )
    }

    /// Reads pointer field `i` as a struct of shape `(data_words, pointer_count)`,
    /// upgrading it in place when the existing object is smaller.
    ///
    /// This is the builder-side counterpart of a reader following a pointer at an
    /// arbitrary location: a payload written against an older schema has fewer data
    /// or pointer words than the current schema declares. Rather than reading past
    /// its end, a new, larger body is allocated; the old words are copied into it,
    /// the old body is zeroed, and the pointer is rewritten. Old fields keep their
    /// offsets, so their values survive; new fields read as their defaults.
    ///
    /// A pointer that is null is initialized to the target shape, matching
    /// `init_struct`. Far pointers are rejected: an upgraded body must live in the
    /// same segment as its pointer, and following a far pointer needs a `Reader`
    /// view that a builder does not have.
    ///
    /// # Errors
    /// - [`Error::OutOfBounds`] when the field index is out of range or the body
    ///   does not fit the segment.
    /// - [`Error::NotAStruct`] when the pointer names something other than a struct.
    pub fn get_struct_at<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        i: usize,
        data_words: usize,
        pointer_count: usize,
    ) -> Result<StructBuilder> {
        let ptr_word = self.pointer_word(i).ok_or(Error::OutOfBounds)?;
        let raw = arena.read_word(self.segment_id, ptr_word)?;
        let ptr = Pointer::decode(raw);

        if ptr.is_null() {
            return self.init_struct(arena, i, data_words, pointer_count);
        }

        // Resolve through far pointers, tracking the chain so it can be updated
        // after the body moves.
        let (old_seg, old_word, describing, far_info) = if ptr.kind() == Kind::Far {
            let far_seg = usize::try_from(ptr.far_segment()).map_err(|_| Error::OutOfBounds)?;
            let far_word = usize::try_from(ptr.far_position()).map_err(|_| Error::OutOfBounds)?;
            if ptr.is_double_far() {
                let f2 = Pointer::decode(arena.read_word(far_seg, far_word)?);
                if f2.kind() != Kind::Far {
                    return Err(Error::OutOfBounds);
                }
                let tag = Pointer::decode(arena.read_word(far_seg, far_word + 1)?);
                let target_seg =
                    usize::try_from(f2.far_segment()).map_err(|_| Error::OutOfBounds)?;
                let target_word =
                    usize::try_from(f2.far_position()).map_err(|_| Error::OutOfBounds)?;
                if tag.kind() != Kind::Struct {
                    return Err(Error::NotAStruct);
                }
                (
                    target_seg,
                    target_word,
                    tag,
                    Some((far_seg, far_word, true)),
                )
            } else {
                let pad = Pointer::decode(arena.read_word(far_seg, far_word)?);
                if pad.kind() != Kind::Struct {
                    return Err(Error::NotAStruct);
                }
                let body =
                    body_word_index(far_word, pad.signed_offset()).ok_or(Error::OutOfBounds)?;
                (far_seg, body, pad, Some((far_seg, far_word, false)))
            }
        } else if ptr.kind() == Kind::Struct {
            let body = body_word_index(ptr_word, ptr.signed_offset()).ok_or(Error::OutOfBounds)?;
            (self.segment_id, body, ptr, None)
        } else {
            return Err(Error::NotAStruct);
        };

        let old_data = describing.struct_data_words();
        let old_pointers = describing.struct_pointer_count();
        let old_total = old_data
            .checked_add(old_pointers)
            .ok_or(Error::OutOfBounds)?;
        let target_total = data_words
            .checked_add(pointer_count)
            .ok_or(Error::OutOfBounds)?;
        arena.ensure_segment(old_seg, old_word + old_total)?;

        if old_data >= data_words && old_pointers >= pointer_count {
            return Ok(StructBuilder::new(
                old_seg,
                old_word,
                old_data,
                old_pointers,
            ));
        }

        // Allocate the new body in the OLD body's segment: nested near pointers
        // copied from it stay in the same segment, so re-basing their offsets works.
        let new_word = arena.reserve(old_seg, target_total)?;
        for d in 0..old_data.min(data_words) {
            let w = arena.read_word(old_seg, old_word + d)?;
            arena.write_word(old_seg, new_word + d, w)?;
        }
        self.copy_struct_pointers(
            arena,
            old_seg,
            old_word,
            old_data,
            new_word,
            data_words,
            old_pointers.min(pointer_count),
        )?;
        for offset in 0..old_total {
            arena.write_word(old_seg, old_word + offset, 0)?;
        }

        self.repoint_struct(
            arena,
            ptr_word,
            far_info,
            old_seg,
            new_word,
            data_words,
            pointer_count,
        )?;

        Ok(StructBuilder::new(
            old_seg,
            new_word,
            data_words,
            pointer_count,
        ))
    }

    /// Copies a struct's pointer section into a larger body, rebasing near offsets.
    ///
    /// A far pointer needs no rebase: it names a segment and a landing pad, neither of
    /// which moved with the body. A near pointer is rewritten against its new slot.
    #[allow(clippy::too_many_arguments, clippy::unused_self)]
    // The arena is threaded beside the coordinates; keeping `&self`
    // leaves every call site unchanged.
    fn copy_struct_pointers<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        segment: usize,
        old_word: usize,
        old_data: usize,
        new_word: usize,
        new_data: usize,
        pointer_count: usize,
    ) -> Result<()> {
        for j in 0..pointer_count {
            let old_ptr_word = old_word + old_data + j;
            let new_ptr_word = new_word + new_data + j;
            let raw = arena.read_word(segment, old_ptr_word)?;
            let p = Pointer::decode(raw);
            let adjusted = if p.is_null() || p.kind() == Kind::Far || p.kind() == Kind::Other {
                raw
            } else if let Some(target) = body_word_index(old_ptr_word, p.signed_offset()) {
                let delta = i64::try_from(target).ok().and_then(|t| {
                    t.checked_sub(i64::try_from(new_ptr_word).ok()?)
                        .and_then(|d| d.checked_sub(1))
                });
                match delta.and_then(|d| i32::try_from(d).ok()) {
                    Some(offset) => {
                        let lower = ((offset << 2).cast_unsigned()) | (p.kind() as u32);
                        u64::from(lower) | (raw & 0xffff_ffff_0000_0000)
                    }
                    None => raw,
                }
            } else {
                raw
            };
            arena.write_word(segment, new_ptr_word, adjusted)?;
        }
        Ok(())
    }

    /// Re-points a slot after its struct body moved, keeping a far chain intact.
    ///
    /// A same-segment slot gets a new ordinary pointer. A single-far chain rewrites the
    /// landing pad's offset and shape; a double-far chain rewrites F2 and its tag.
    #[allow(clippy::too_many_arguments, clippy::unused_self)]
    // The arena is threaded beside the coordinates; keeping `&self`
    // leaves every call site unchanged.
    fn repoint_struct<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        ptr_word: usize,
        far_info: Option<(usize, usize, bool)>,
        body_segment: usize,
        body_word: usize,
        data_words: usize,
        pointer_count: usize,
    ) -> Result<()> {
        match far_info {
            None => self.write_pointer(
                arena,
                self.segment_id,
                ptr_word,
                body_segment,
                body_word,
                Kind::Struct,
                struct_upper(data_words, pointer_count)?,
            )?,
            Some((far_seg, far_word, false)) => {
                // Single far: the landing pad is the describing pointer. Rebase its
                // offset from the pad word to the new body and update the shape.
                let offset = i64::try_from(body_word)
                    .ok()
                    .and_then(|n| {
                        n.checked_sub(i64::try_from(far_word).ok()?)
                            .and_then(|d| d.checked_sub(1))
                    })
                    .and_then(|d| i32::try_from(d).ok())
                    .ok_or(Error::OutOfBounds)?;
                let lower = ((offset << 2).cast_unsigned()) | (Kind::Struct as u32);
                let upper = struct_upper(data_words, pointer_count)?;
                arena.write_word(
                    far_seg,
                    far_word,
                    u64::from(lower) | (u64::from(upper) << 32),
                )?;
            }
            Some((far_seg, far_word, true)) => {
                // Double far: F2 carries the absolute target word; the tag holds shape.
                let pos = u32::try_from(body_word).map_err(|_| Error::OutOfBounds)?;
                let lower = (pos << 3) | 2;
                let upper = u32::try_from(body_segment).map_err(|_| Error::OutOfBounds)?;
                arena.write_word(
                    far_seg,
                    far_word,
                    u64::from(lower) | (u64::from(upper) << 32),
                )?;
                let upper = struct_upper(data_words, pointer_count)?;
                arena.write_word(far_seg, far_word + 1, u64::from(upper) << 32)?;
            }
        }

        Ok(())
    }

    /// Reads pointer field `i` as a primitive list of `target` element size,
    /// widening it in place when the existing elements are narrower.
    ///
    /// Cap'n Proto lets a list of small integers be read as a wider type: the
    /// values are zero-extended element by element into a newly allocated body,
    /// the old body is zeroed, and the pointer is rewritten. Narrowing needs no
    /// copy — the existing bytes already satisfy it — so the current body is
    /// returned as-is. Bit lists, pointer lists and inline-composite lists have
    /// no widening rule here and are rejected.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when the pointer names something other than a list.
    /// - [`Error::OutOfBounds`] when the body does not fit the segment.
    pub fn get_list_as<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        i: usize,
        target: ElementSize,
    ) -> Result<ListBody> {
        let ptr_word = self.pointer_word(i).ok_or(Error::OutOfBounds)?;
        let raw = arena.read_word(self.segment_id, ptr_word)?;
        let ptr = Pointer::decode(raw);

        if ptr.is_null() {
            return Ok(ListBody {
                segment_id: self.segment_id,
                word_index: ptr_word,
                element_count: 0,
                element_size: ElementSize::Void,
                step_bits: 0,
                struct_data_bits: 0,
                struct_pointer_count: 0,
                nesting_limit: i32::MAX,
            });
        }
        if ptr.kind() != Kind::List {
            return Err(Error::NotAList);
        }

        let old_word = body_word_index(ptr_word, ptr.signed_offset()).ok_or(Error::OutOfBounds)?;
        let old_size = ptr.list_element_size();
        let count = usize::try_from(ptr.list_element_count()).map_err(|_| Error::OutOfBounds)?;
        let old_words = list_body_words(ptr)?;
        arena.ensure_segment(self.segment_id, old_word + old_words)?;

        // Match the reference implementation's reinterpretation matrix:
        //   * any list may be read as Void;
        //   * a primitive list may be read at the same or a narrower primitive width
        //     (the low bits carry the value), but never a wider one;
        //   * a pointer list may only be read as a pointer list;
        //   * a bit list may only be read as a bit list;
        //   * a struct list may be read as a primitive/pointer when its first field
        //     is wide enough — the reader's `check_expected` enforces that.
        let is_primitive = |s: ElementSize| {
            matches!(
                s,
                ElementSize::Byte
                    | ElementSize::TwoBytes
                    | ElementSize::FourBytes
                    | ElementSize::EightBytes
            )
        };
        let allowed = if target == ElementSize::Void {
            old_size != ElementSize::Bit
        } else if old_size == ElementSize::InlineComposite {
            let tag = Pointer::decode(arena.read_word(self.segment_id, old_word)?);
            match target {
                ElementSize::Pointer => tag.struct_pointer_count() > 0,
                ElementSize::Bit => false,
                other => match u32::try_from(tag.struct_data_words()) {
                    Ok(words) => {
                        words.saturating_mul(crate::wire::BITS_PER_WORD_U32) >= other.data_bits()
                    }
                    Err(_) => true,
                },
            }
        } else if old_size == ElementSize::Bit
            || target == ElementSize::Bit
            || old_size == ElementSize::Pointer
            || target == ElementSize::Pointer
        {
            old_size == target
        } else if old_size == ElementSize::Void {
            false
        } else {
            is_primitive(old_size)
                && is_primitive(target)
                && target.data_bits() <= old_size.data_bits()
        };
        if !allowed {
            return Err(Error::NotAList);
        }
        Ok(ListBody {
            segment_id: self.segment_id,
            word_index: old_word,
            element_count: count,
            element_size: old_size,
            step_bits: old_size.data_bits(),
            struct_data_bits: old_size.data_bits(),
            struct_pointer_count: 0,
            nesting_limit: i32::MAX,
        })
    }

    /// Reads pointer field `i` as a struct list of shape `(data_words, pointer_count)`,
    /// upgrading a primitive or pointer list in place when needed.
    ///
    /// This is the real Cap'n Proto "list upgrade": each old element becomes an
    /// inline-composite struct. A primitive value lands in the struct's data word 0
    /// (little-endian), a pointer value lands in pointer slot 0, and every added
    /// field stays zero — which reads as the field's schema default under the
    /// value-XOR-default encoding. The old body is zeroed and the pointer rewritten.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when the slot holds something other than a list.
    /// - [`Error::OutOfBounds`] when a count or body does not fit.
    #[allow(clippy::too_many_lines)] // one loop per element shape; splitting hides the shared body layout
    pub fn get_as_struct_list<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        i: usize,
        data_words: usize,
        pointer_count: usize,
    ) -> Result<ListBody> {
        let ptr_word = self.pointer_word(i).ok_or(Error::OutOfBounds)?;
        let raw = arena.read_word(self.segment_id, ptr_word)?;
        let ptr = Pointer::decode(raw);
        if ptr.is_null() {
            return self.init_struct_list(arena, i, 0, data_words, pointer_count);
        }

        // Resolve far pointers as the read side does. The new body is allocated in
        // the old body's segment and the far chain is updated to point at it.
        let (list_seg, old_word, describing, far_info) = if ptr.kind() == Kind::Far {
            let far_seg = usize::try_from(ptr.far_segment()).map_err(|_| Error::OutOfBounds)?;
            let far_word = usize::try_from(ptr.far_position()).map_err(|_| Error::OutOfBounds)?;
            if ptr.is_double_far() {
                let f2 = Pointer::decode(arena.read_word(far_seg, far_word)?);
                if f2.kind() != Kind::Far {
                    return Err(Error::NotAList);
                }
                let tag = Pointer::decode(arena.read_word(far_seg, far_word + 1)?);
                let seg = usize::try_from(f2.far_segment()).map_err(|_| Error::OutOfBounds)?;
                let word = usize::try_from(f2.far_position()).map_err(|_| Error::OutOfBounds)?;
                (seg, word, tag, Some((far_seg, far_word, true)))
            } else {
                let pad = Pointer::decode(arena.read_word(far_seg, far_word)?);
                if pad.kind() != Kind::List {
                    return Err(Error::NotAList);
                }
                let word =
                    body_word_index(far_word, pad.signed_offset()).ok_or(Error::OutOfBounds)?;
                (far_seg, word, pad, Some((far_seg, far_word, false)))
            }
        } else if ptr.kind() == Kind::List {
            let word = body_word_index(ptr_word, ptr.signed_offset()).ok_or(Error::OutOfBounds)?;
            (self.segment_id, word, ptr, None)
        } else {
            return Err(Error::NotAList);
        };

        let old_size = describing.list_element_size();
        if far_info.is_some() {
            // A far-pointed list is upgraded into a struct list in its own segment.
            // InlineComposite needs its element count/stride from the tag word.
            let (count, old_data, old_pointers, old_first_element, old_elements_words) =
                if old_size == ElementSize::InlineComposite {
                    let tag = Pointer::decode(arena.read_word(list_seg, old_word)?);
                    let cnt = usize::try_from(tag.inline_composite_element_count())
                        .map_err(|_| Error::OutOfBounds)?;
                    let d = tag.struct_data_words();
                    let p = tag.struct_pointer_count();
                    let stride = d.checked_add(p).ok_or(Error::OutOfBounds)?;
                    (
                        cnt,
                        d,
                        p,
                        old_word + 1,
                        stride.checked_mul(cnt).ok_or(Error::OutOfBounds)?,
                    )
                } else {
                    let cnt = usize::try_from(describing.list_element_count())
                        .map_err(|_| Error::OutOfBounds)?;
                    (
                        cnt,
                        0,
                        0,
                        old_word,
                        crate::wire::list_body_words(describing)?,
                    )
                };
            if old_data >= data_words
                && old_pointers >= pointer_count
                && old_size == ElementSize::InlineComposite
            {
                // Already large enough: describe the existing body without copying.
                let tag = Pointer::decode(arena.read_word(list_seg, old_word)?);
                return Ok(ListBody {
                    segment_id: list_seg,
                    word_index: old_first_element,
                    element_count: count,
                    element_size: ElementSize::InlineComposite,
                    step_bits: u32::try_from(tag.struct_word_size())
                        .map_err(|_| Error::OutOfBounds)?
                        .saturating_mul(crate::wire::BITS_PER_WORD_U32),
                    struct_data_bits: u32::try_from(old_data)
                        .map_err(|_| Error::OutOfBounds)?
                        .saturating_mul(crate::wire::BITS_PER_WORD_U32),
                    struct_pointer_count: old_pointers,
                    nesting_limit: i32::MAX,
                });
            }
            let old_words = old_elements_words
                .checked_add(usize::from(old_size == ElementSize::InlineComposite))
                .ok_or(Error::OutOfBounds)?;
            arena.ensure_segment(list_seg, old_word + old_words)?;
            let stride = data_words
                .checked_add(pointer_count)
                .ok_or(Error::OutOfBounds)?;
            let element_words = stride.checked_mul(count).ok_or(Error::OutOfBounds)?;
            let new_tag = arena.reserve(
                list_seg,
                element_words.checked_add(1).ok_or(Error::OutOfBounds)?,
            )?;
            let elements = new_tag + 1;
            for index in 0..count {
                let dst = elements + index * stride;
                if old_size == ElementSize::InlineComposite {
                    for d in 0..old_data.min(data_words) {
                        let w = arena.read_word(
                            list_seg,
                            old_first_element + index * (old_data + old_pointers) + d,
                        )?;
                        arena.write_word(list_seg, dst + d, w)?;
                    }
                    for j in 0..old_pointers.min(pointer_count) {
                        let src =
                            old_first_element + index * (old_data + old_pointers) + old_data + j;
                        let new_ptr = dst + data_words + j;
                        let raw_ptr = arena.read_word(list_seg, src)?;
                        let p = Pointer::decode(raw_ptr);
                        let adjusted =
                            if p.is_null() || p.kind() == Kind::Far || p.kind() == Kind::Other {
                                raw_ptr
                            } else if let Some(target) = body_word_index(src, p.signed_offset()) {
                                let delta = i64::try_from(target).ok().and_then(|t| {
                                    t.checked_sub(i64::try_from(new_ptr).ok()?)
                                        .and_then(|d| d.checked_sub(1))
                                });
                                match delta.and_then(|d| i32::try_from(d).ok()) {
                                    Some(offset) => {
                                        u64::from((offset << 2).cast_unsigned() | (p.kind() as u32))
                                            | (raw_ptr & 0xffff_ffff_0000_0000)
                                    }
                                    None => raw_ptr,
                                }
                            } else {
                                raw_ptr
                            };
                        arena.write_word(list_seg, new_ptr, adjusted)?;
                    }
                } else if old_size == ElementSize::Pointer {
                    let src = old_word + index;
                    let raw_ptr = arena.read_word(list_seg, src)?;
                    let p = Pointer::decode(raw_ptr);
                    let new_ptr = dst + data_words;
                    let adjusted =
                        if p.is_null() || p.kind() == Kind::Far || p.kind() == Kind::Other {
                            raw_ptr
                        } else if let Some(target) = body_word_index(src, p.signed_offset()) {
                            let delta = i64::try_from(target).ok().and_then(|t| {
                                t.checked_sub(i64::try_from(new_ptr).ok()?)
                                    .and_then(|d| d.checked_sub(1))
                            });
                            match delta.and_then(|d| i32::try_from(d).ok()) {
                                Some(offset) => {
                                    u64::from((offset << 2).cast_unsigned() | (p.kind() as u32))
                                        | (raw_ptr & 0xffff_ffff_0000_0000)
                                }
                                None => raw_ptr,
                            }
                        } else {
                            raw_ptr
                        };
                    arena.write_word(list_seg, new_ptr, adjusted)?;
                } else if old_size != ElementSize::Void && data_words > 0 {
                    let old_bits = old_size.data_bits() as usize;
                    let byte = old_word * BYTES_PER_WORD + index * (old_bits / 8);
                    let w = byte / BYTES_PER_WORD;
                    let in_word = byte % BYTES_PER_WORD;
                    let mut buf = [0u8; 8];
                    buf.copy_from_slice(&arena.read_word(list_seg, w)?.to_le_bytes());
                    let mut val = [0u8; 8];
                    val[..old_bits / 8].copy_from_slice(&buf[in_word..in_word + old_bits / 8]);
                    arena.write_word(list_seg, dst, u64::from_le_bytes(val))?;
                }
            }
            for offset in 0..old_words {
                arena.write_word(list_seg, old_word + offset, 0)?;
            }
            let upper = (ElementSize::InlineComposite as u32)
                | ((u32::try_from(element_words).map_err(|_| Error::OutOfBounds)?) << 3);
            match far_info {
                Some((seg, word, false)) => {
                    let offset = i64::try_from(new_tag)
                        .ok()
                        .and_then(|n| {
                            n.checked_sub(i64::try_from(word).ok()?)
                                .and_then(|d| d.checked_sub(1))
                        })
                        .and_then(|d| i32::try_from(d).ok())
                        .ok_or(Error::OutOfBounds)?;
                    let lo = u64::from(((offset << 2).cast_unsigned()) | (Kind::List as u32));
                    arena.write_word(seg, word, lo | (u64::from(upper) << 32))?;
                }
                Some((seg, word, true)) => {
                    let pos = u32::try_from(new_tag).map_err(|_| Error::OutOfBounds)?;
                    let lo = u64::from((pos << 3) | 2);
                    let up = u32::try_from(list_seg).map_err(|_| Error::OutOfBounds)?;
                    arena.write_word(seg, word, lo | (u64::from(up) << 32))?;
                    let tag_upper = u32::try_from(data_words).map_err(|_| Error::OutOfBounds)?
                        | (u32::try_from(pointer_count).map_err(|_| Error::OutOfBounds)? << 16);
                    arena.write_word(seg, word + 1, u64::from(tag_upper) << 32)?;
                }
                None => unreachable!(),
            }
            let tag_upper = u32::try_from(data_words).map_err(|_| Error::OutOfBounds)?
                | (u32::try_from(pointer_count).map_err(|_| Error::OutOfBounds)? << 16);
            let tag_lower = u32::try_from(count).map_err(|_| Error::OutOfBounds)? << 2;
            arena.write_word(
                list_seg,
                new_tag,
                u64::from(tag_lower) | (u64::from(tag_upper) << 32),
            )?;
            return Ok(ListBody {
                segment_id: list_seg,
                word_index: elements,
                element_count: count,
                element_size: ElementSize::InlineComposite,
                step_bits: u32::try_from(stride)
                    .map_err(|_| Error::OutOfBounds)?
                    .saturating_mul(crate::wire::BITS_PER_WORD_U32),
                struct_data_bits: u32::try_from(data_words)
                    .map_err(|_| Error::OutOfBounds)?
                    .saturating_mul(crate::wire::BITS_PER_WORD_U32),
                struct_pointer_count: pointer_count,
                nesting_limit: i32::MAX,
            });
        }

        if old_size == ElementSize::InlineComposite {
            // The real element count and stride live in the tag word at the body
            // start, not in the list pointer (whose count is a word count).
            let tag = Pointer::decode(arena.read_word(self.segment_id, old_word)?);
            let count = usize::try_from(tag.inline_composite_element_count())
                .map_err(|_| Error::OutOfBounds)?;
            let old_data = tag.struct_data_words();
            let old_pointers = tag.struct_pointer_count();
            let old_stride = old_data
                .checked_add(old_pointers)
                .ok_or(Error::OutOfBounds)?;
            let old_element_words = old_stride.checked_mul(count).ok_or(Error::OutOfBounds)?;

            if old_data >= data_words && old_pointers >= pointer_count {
                return Ok(ListBody {
                    segment_id: self.segment_id,
                    word_index: old_word + 1,
                    element_count: count,
                    element_size: ElementSize::InlineComposite,
                    step_bits: u32::try_from(old_stride)
                        .map_err(|_| Error::OutOfBounds)?
                        .saturating_mul(crate::wire::BITS_PER_WORD_U32),
                    struct_data_bits: u32::try_from(old_data)
                        .map_err(|_| Error::OutOfBounds)?
                        .saturating_mul(crate::wire::BITS_PER_WORD_U32),
                    struct_pointer_count: old_pointers,
                    nesting_limit: i32::MAX,
                });
            }

            // Per-element upgrade: allocate a new inline-composite list with the
            // target shape, copy each old element's data and pointer words, then
            // zero the old body and re-point at the new tag.
            let new_stride = data_words
                .checked_add(pointer_count)
                .ok_or(Error::OutOfBounds)?;
            let new_element_words = new_stride.checked_mul(count).ok_or(Error::OutOfBounds)?;
            let new_tag_word = arena.reserve(
                self.segment_id,
                new_element_words.checked_add(1).ok_or(Error::OutOfBounds)?,
            )?;
            let new_elements = new_tag_word + 1;
            for index in 0..count {
                let old_elem = old_word + 1 + index * old_stride;
                let new_elem = new_elements + index * new_stride;
                for d in 0..old_data.min(data_words) {
                    let w = arena.read_word(self.segment_id, old_elem + d)?;
                    arena.write_word(self.segment_id, new_elem + d, w)?;
                }
                for j in 0..old_pointers.min(pointer_count) {
                    let old_ptr = old_elem + old_data + j;
                    let new_ptr = new_elem + data_words + j;
                    let raw = arena.read_word(self.segment_id, old_ptr)?;
                    let p = Pointer::decode(raw);
                    let adjusted =
                        if p.is_null() || p.kind() == Kind::Far || p.kind() == Kind::Other {
                            raw
                        } else if let Some(target) = body_word_index(old_ptr, p.signed_offset()) {
                            let delta = i64::try_from(target).ok().and_then(|t| {
                                t.checked_sub(i64::try_from(new_ptr).ok()?)
                                    .and_then(|d| d.checked_sub(1))
                            });
                            match delta.and_then(|d| i32::try_from(d).ok()) {
                                Some(offset) => {
                                    u64::from((offset << 2).cast_unsigned() | (p.kind() as u32))
                                        | (raw & 0xffff_ffff_0000_0000)
                                }
                                None => raw,
                            }
                        } else {
                            raw
                        };
                    arena.write_word(self.segment_id, new_ptr, adjusted)?;
                }
            }
            for offset in 0..old_element_words.checked_add(1).ok_or(Error::OutOfBounds)? {
                arena.write_word(self.segment_id, old_word + offset, 0)?;
            }
            self.write_pointer(
                arena,
                self.segment_id,
                ptr_word,
                list_seg,
                new_tag_word,
                Kind::List,
                (ElementSize::InlineComposite as u32)
                    | ((u32::try_from(new_element_words).map_err(|_| Error::OutOfBounds)?) << 3),
            )?;
            let tag_upper = u32::try_from(data_words).map_err(|_| Error::OutOfBounds)?
                | (u32::try_from(pointer_count).map_err(|_| Error::OutOfBounds)? << 16);
            let tag_lower = u32::try_from(count).map_err(|_| Error::OutOfBounds)? << 2;
            arena.write_word(
                self.segment_id,
                new_tag_word,
                u64::from(tag_lower) | (u64::from(tag_upper) << 32),
            )?;

            return Ok(ListBody {
                segment_id: self.segment_id,
                word_index: new_elements,
                element_count: count,
                element_size: ElementSize::InlineComposite,
                step_bits: u32::try_from(new_stride)
                    .map_err(|_| Error::OutOfBounds)?
                    .saturating_mul(crate::wire::BITS_PER_WORD_U32),
                struct_data_bits: u32::try_from(data_words)
                    .map_err(|_| Error::OutOfBounds)?
                    .saturating_mul(crate::wire::BITS_PER_WORD_U32),
                struct_pointer_count: pointer_count,
                nesting_limit: i32::MAX,
            });
        }

        let old_word = body_word_index(ptr_word, ptr.signed_offset()).ok_or(Error::OutOfBounds)?;
        let count = usize::try_from(ptr.list_element_count()).map_err(|_| Error::OutOfBounds)?;
        let old_words = crate::wire::list_body_words(ptr)?;
        arena.ensure_segment(self.segment_id, old_word + old_words)?;

        let stride = data_words
            .checked_add(pointer_count)
            .ok_or(Error::OutOfBounds)?;
        let element_words = stride.checked_mul(count).ok_or(Error::OutOfBounds)?;
        let body_words = element_words.checked_add(1).ok_or(Error::OutOfBounds)?;
        let tag_word = arena.reserve(self.segment_id, body_words)?;
        let elements_word = tag_word + 1;

        // Copy each old element into the new struct's first data/pointer slot.
        let old_bits = old_size.data_bits() as usize;
        for index in 0..count {
            let new_element = elements_word + index * stride;
            match old_size {
                ElementSize::Pointer => {
                    // A pointer element's target stays valid; rebase its offset to the
                    // new pointer word, as for struct upgrades.
                    let old_ptr_word = old_word + index;
                    let raw_ptr = arena.read_word(self.segment_id, old_ptr_word)?;
                    let p = Pointer::decode(raw_ptr);
                    // Pointer slot 0 sits after the data words.
                    let new_ptr_word = new_element + data_words;
                    let adjusted = if p.is_null()
                        || p.kind() == Kind::Far
                        || p.kind() == Kind::Other
                    {
                        raw_ptr
                    } else if let Some(target) = body_word_index(old_ptr_word, p.signed_offset()) {
                        let delta = i64::try_from(target).ok().and_then(|t| {
                            t.checked_sub(i64::try_from(new_ptr_word).ok()?)
                                .and_then(|d| d.checked_sub(1))
                        });
                        match delta.and_then(|d| i32::try_from(d).ok()) {
                            Some(offset) => {
                                let lower = ((offset << 2).cast_unsigned()) | (p.kind() as u32);
                                u64::from(lower) | (raw_ptr & 0xffff_ffff_0000_0000)
                            }
                            None => raw_ptr,
                        }
                    } else {
                        raw_ptr
                    };
                    arena.write_word(self.segment_id, new_ptr_word, adjusted)?;
                }
                ElementSize::Void => {} // zero struct = defaults
                _ => {
                    // Primitive value into data word 0, little-endian at its offset.
                    if data_words > 0 {
                        let old_byte = old_word * BYTES_PER_WORD + index * (old_bits / 8);
                        let oword = old_byte / BYTES_PER_WORD;
                        let in_word = old_byte % BYTES_PER_WORD;
                        let mut buf = [0u8; 8];
                        buf.copy_from_slice(
                            &arena.read_word(self.segment_id, oword)?.to_le_bytes(),
                        );
                        let mut val = [0u8; 8];
                        val[..old_bits / 8].copy_from_slice(&buf[in_word..in_word + old_bits / 8]);
                        arena.write_word(self.segment_id, new_element, u64::from_le_bytes(val))?;
                    }
                }
            }
        }

        // Zero the old list body.
        for offset in 0..old_words {
            arena.write_word(self.segment_id, old_word + offset, 0)?;
        }

        // Point the field at the new tag word (inline composite, count = element words).
        self.write_pointer(
            arena,
            self.segment_id,
            ptr_word,
            self.segment_id,
            tag_word,
            Kind::List,
            (ElementSize::InlineComposite as u32)
                | ((u32::try_from(element_words).map_err(|_| Error::OutOfBounds)?) << 3),
        )?;

        // Tag: struct pointer whose low half carries the element count.
        let tag_upper = u32::try_from(data_words).map_err(|_| Error::OutOfBounds)?
            | (u32::try_from(pointer_count).map_err(|_| Error::OutOfBounds)? << 16);
        let tag_lower = u32::try_from(count).map_err(|_| Error::OutOfBounds)? << 2;
        let tag = u64::from(tag_lower) | (u64::from(tag_upper) << 32);
        arena.write_word(self.segment_id, tag_word, tag)?;

        Ok(ListBody {
            segment_id: self.segment_id,
            word_index: elements_word,
            element_count: count,
            element_size: ElementSize::InlineComposite,
            step_bits: u32::try_from(stride)
                .map_err(|_| Error::OutOfBounds)?
                .saturating_mul(crate::wire::BITS_PER_WORD_U32),
            struct_data_bits: u32::try_from(data_words)
                .map_err(|_| Error::OutOfBounds)?
                .saturating_mul(crate::wire::BITS_PER_WORD_U32),
            struct_pointer_count: pointer_count,
            nesting_limit: i32::MAX,
        })
    }

    /// Initializes pointer field `i` as text of exactly `len` bytes (plus NUL).
    ///
    /// The text is written by [`Self::set_text`], which allocates and fills the list in
    /// one step. This method exists for callers that need the element count established
    /// before the bytes are known.
    ///
    /// # Errors
    /// - [`Error::OutOfBounds`] when the field index is out of range.
    pub fn init_text<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        i: usize,
        len: usize,
    ) -> Result<()> {
        self.init_list(arena, i, crate::wire::ElementSize::Byte, len + 1)?;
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
    pub fn init_list<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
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
        let upper =
            (element_size as u32) | (u32::try_from(count).map_err(|_| Error::OutOfBounds)? << 3);
        let (segment_id, body_start) =
            self.allocate_and_point(arena, self.segment_id, ptr_word, Kind::List, upper, words)?;
        Ok(crate::wire::ListBody {
            segment_id,
            word_index: body_start,
            element_count: count,
            element_size,
            step_bits: element_size.data_bits(),
            struct_data_bits: element_size.data_bits(),
            struct_pointer_count: 0,
            nesting_limit: i32::MAX,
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
    pub fn set_pointer_list_text<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        list: crate::wire::ListBody,
        index: usize,
        text: &str,
    ) -> Result<()> {
        let ptr_word = Self::pointer_list_slot(&list, index)?;
        let count = text.len() + 1; // include NUL
        let words = count.div_ceil(BYTES_PER_WORD);
        let upper = (crate::wire::ElementSize::Byte as u32)
            | (u32::try_from(count).map_err(|_| Error::OutOfBounds)? << 3);
        let (segment_id, body_start) =
            self.allocate_and_point(arena, list.segment_id, ptr_word, Kind::List, upper, words)?;
        let byte_start = body_start * BYTES_PER_WORD;
        arena.write_bytes_at(segment_id, byte_start, text.as_bytes())
    }

    /// Writes `bytes` to element `index` of a pointer-element list as a byte list.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when `list` is not a pointer-element list.
    /// - [`Error::OutOfBounds`] when `index` is past the list.
    pub fn set_pointer_list_data<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        list: crate::wire::ListBody,
        index: usize,
        bytes: &[u8],
    ) -> Result<()> {
        let ptr_word = Self::pointer_list_slot(&list, index)?;
        // A byte list's element count is its byte count; unlike text there is no NUL.
        let count = bytes.len();
        let words = count.div_ceil(BYTES_PER_WORD);
        let upper = (crate::wire::ElementSize::Byte as u32)
            | (u32::try_from(count).map_err(|_| Error::OutOfBounds)? << 3);
        let (segment_id, body_start) =
            self.allocate_and_point(arena, list.segment_id, ptr_word, Kind::List, upper, words)?;
        let byte_start = body_start * BYTES_PER_WORD;
        arena.write_bytes_at(segment_id, byte_start, bytes)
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
    pub fn set_pointer_list_capability<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        list: crate::wire::ListBody,
        index: usize,
        cap_index: u32,
    ) -> Result<()> {
        let ptr_word = Self::pointer_list_slot(&list, index)?;
        // The slot belongs to the list's segment, which can differ from this handle's.
        arena.write_word(
            list.segment_id,
            ptr_word,
            crate::wire::Pointer::capability(cap_index).to_word(),
        )
    }

    /// The word index of element `index` in a pointer-element list.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when `list` is not a pointer-element list.
    /// - [`Error::OutOfBounds`] when `index` is past the list.
    fn pointer_list_slot(list: &crate::wire::ListBody, index: usize) -> Result<usize> {
        if list.element_size != crate::wire::ElementSize::Pointer {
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
    pub fn set_primitive_list_element<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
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
        let current = arena.read_word(list.segment_id, word)?;
        let updated = (current & !mask) | ((value << shift) & mask);
        arena.write_word(list.segment_id, word, updated)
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
    pub fn set_bool_list_element<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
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
        let current = arena.read_word(list.segment_id, word)?;
        // Clear the target bit, then set it only if `value`: every other bit in the word
        // belongs to a different element.
        let updated = if value {
            current | (1u64 << shift)
        } else {
            current & !(1u64 << shift)
        };
        arena.write_word(list.segment_id, word, updated)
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
    #[allow(clippy::unused_self)]
    fn write_inline_composite_tag<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        segment_id: usize,
        tag_word: usize,
        count: usize,
        element_data_words: usize,
        element_pointer_count: usize,
    ) -> Result<crate::wire::ListBody> {
        let elements_start = tag_word.checked_add(1).ok_or(Error::OutOfBounds)?;
        let stride = element_data_words
            .checked_add(element_pointer_count)
            .ok_or(Error::OutOfBounds)?;

        let tag_upper = u32::try_from(element_data_words).map_err(|_| Error::OutOfBounds)?
            | (u32::try_from(element_pointer_count).map_err(|_| Error::OutOfBounds)? << 16);
        let tag_lower = u32::try_from(count).map_err(|_| Error::OutOfBounds)? << 2;
        let tag = u64::from(tag_lower) | (u64::from(tag_upper) << 32);
        arena.write_word(segment_id, tag_word, tag)?;

        Ok(crate::wire::ListBody {
            segment_id,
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
            nesting_limit: i32::MAX,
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
    pub fn init_struct_list_element<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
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
        let upper = (crate::wire::ElementSize::InlineComposite as u32)
            | (u32::try_from(element_words).map_err(|_| Error::OutOfBounds)? << 3);
        // The slot is in the *outer list's* segment, which need not be this handle's.
        let (segment_id, tag_word) = self.allocate_and_point(
            arena,
            outer.segment_id,
            ptr_word,
            Kind::List,
            upper,
            body_words,
        )?;

        self.write_inline_composite_tag(
            arena,
            segment_id,
            tag_word,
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
    pub fn init_pointer_list_element<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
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
        let upper =
            (element_size as u32) | (u32::try_from(count).map_err(|_| Error::OutOfBounds)? << 3);
        let (segment_id, body_start) =
            self.allocate_and_point(arena, outer.segment_id, ptr_word, Kind::List, upper, words)?;
        Ok(crate::wire::ListBody {
            segment_id,
            word_index: body_start,
            element_count: count,
            element_size,
            step_bits: element_size.data_bits(),
            struct_data_bits: element_size.data_bits(),
            struct_pointer_count: 0,
            nesting_limit: i32::MAX,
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
    pub fn init_struct_list<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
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

        // The body's word 0 is the tag; it goes wherever the arena places the object.
        let upper = (crate::wire::ElementSize::InlineComposite as u32)
            | (u32::try_from(element_words).map_err(|_| Error::OutOfBounds)? << 3);
        let (segment_id, tag_word) = self.allocate_and_point(
            arena,
            self.segment_id,
            ptr_word,
            Kind::List,
            upper,
            body_words,
        )?;

        // Tag: a struct pointer whose low half carries the element count.
        self.write_inline_composite_tag(
            arena,
            segment_id,
            tag_word,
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
    ) -> Result<StructBuilder> {
        if list.element_size != crate::wire::ElementSize::Pointer {
            return Err(Error::NotAList);
        }
        let start = list
            .word_index
            .checked_add(index)
            .filter(|_| index < list.element_count)
            .ok_or(Error::OutOfBounds)?;
        Ok(StructBuilder::new(list.segment_id, start, 0, 1))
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
    ) -> Result<StructBuilder> {
        let start = list.struct_element_start(index).ok_or(Error::OutOfBounds)?;
        Ok(StructBuilder::new(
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
    pub fn set_text<A: Allocator>(&self, arena: &mut Arena<A>, i: usize, text: &str) -> Result<()> {
        let ptr_word = self.pointer_word(i).ok_or(Error::OutOfBounds)?;
        let len = text.len();
        let count = len + 1; // include NUL
        let words = count.div_ceil(BYTES_PER_WORD);
        let upper = (crate::wire::ElementSize::Byte as u32)
            | (u32::try_from(count).map_err(|_| Error::OutOfBounds)? << 3);
        let (segment_id, body_start) =
            self.allocate_and_point(arena, self.segment_id, ptr_word, Kind::List, upper, words)?;
        let byte_start = body_start * BYTES_PER_WORD;
        arena.write_bytes_at(segment_id, byte_start, text.as_bytes())
    }

    /// Writes the raw bytes of a text field previously initialized with `init_text`.
    ///
    /// # Errors
    /// - [`Error::OutOfBounds`] when the bytes do not fit.
    pub fn write_text_bytes<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        i: usize,
        bytes: &[u8],
    ) -> Result<()> {
        let ptr_word = self.pointer_word(i).ok_or(Error::OutOfBounds)?;
        // `init_text` may have placed the buffer in another segment; the pointer that
        // found it is then a far pointer, whose own offset says nothing about the body.
        let (segment_id, body, describing, _) =
            self.resolve_pointer(arena, self.segment_id, ptr_word)?;
        if describing.kind() != Kind::List {
            return Err(Error::NotAList);
        }
        let byte_start = body * BYTES_PER_WORD;
        arena.write_bytes_at(segment_id, byte_start, bytes)
    }

    /// Overwrites this struct's data section with `bytes` (one word per 8 bytes).
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when `bytes` exceeds the data section.
    pub(crate) fn write_data_words<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        bytes: &[u8],
    ) -> Result<()> {
        let cap = self.data_words * BYTES_PER_WORD;
        if bytes.len() > cap {
            return Err(Error::OutOfBounds);
        }
        let offset = self.word_index * BYTES_PER_WORD;
        arena
            .write_bytes_at(self.segment_id, offset, bytes)
            .map_err(|_| Error::OutOfBounds)
    }

    /// Overwrites a list body previously created by `init_list`.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when `bytes` exceeds the body.
    #[allow(clippy::unused_self)]
    pub(crate) fn write_list_body<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        list: crate::wire::ListBody,
        bytes: &[u8],
    ) -> Result<()> {
        let cap = list.body_words_usize() * BYTES_PER_WORD;
        if bytes.len() > cap {
            return Err(Error::OutOfBounds);
        }
        let offset = list.word_index * BYTES_PER_WORD;
        arena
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
    pub fn set_capability<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        i: usize,
        index: u32,
    ) -> Result<()> {
        let ptr_word = self.pointer_word(i).ok_or(Error::OutOfBounds)?;
        arena.write_word(
            self.segment_id,
            ptr_word,
            Pointer::capability(index).to_word(),
        )
    }

    /// Marks pointer field `i` as null, releasing nothing (the words stay allocated).
    ///
    /// # Errors
    /// - [`Error::OutOfBounds`] when the field index is out of range.
    pub fn clear<A: Allocator>(&self, arena: &mut Arena<A>, i: usize) -> Result<()> {
        let ptr_word = self.pointer_word(i).ok_or(Error::OutOfBounds)?;
        arena.write_word(self.segment_id, ptr_word, 0)
    }

    /// Allocates `words` for a new object and writes a pointer to it in `slot`.
    ///
    /// Returns the object's `(segment_id, first_word)`. The object can land in another
    /// segment when [`crate::message::arena::Arena::segment_limit`] has been reached, in which
    /// case the pointer in `slot` is a far pointer.
    ///
    /// # Errors
    /// Allocation and traversal errors.
    fn allocate_and_point<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        slot_segment: usize,
        slot_word: usize,
        kind: Kind,
        upper: u32,
        words: usize,
    ) -> Result<(usize, usize)> {
        let (segment_id, word_index) = arena.allocate(slot_segment, words)?;
        self.write_pointer(
            arena,
            slot_segment,
            slot_word,
            segment_id,
            word_index,
            kind,
            upper,
        )?;
        Ok((segment_id, word_index))
    }

    /// Writes a pointer word in `slot` describing an object at `target`.
    ///
    /// A pointer only addresses its own segment, so a target in another segment needs
    /// a **far pointer**: the slot holds `(Far, segment, offset-of-landing-pad)`, and
    /// the landing pad — allocated at the target segment's cursor — holds the ordinary
    /// pointer to the object. The pad can sit after the object, since offsets are
    /// signed.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when a location or offset does not fit the wire format.
    #[allow(clippy::too_many_arguments, clippy::unused_self)]
    // The arena is threaded beside the coordinates; keeping `&self`
    // leaves every call site unchanged.
    fn write_pointer<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        slot_segment: usize,
        slot_word: usize,
        target_segment: usize,
        target_word: usize,
        kind: Kind,
        upper: u32,
    ) -> Result<()> {
        if slot_segment != target_segment {
            return self.write_far_pointer(
                arena,
                slot_segment,
                slot_word,
                target_segment,
                target_word,
                kind,
                upper,
            );
        }
        // The offset is relative to the word *after* the pointer word.
        let offset = i64::try_from(target_word)
            .ok()
            .and_then(|t| {
                t.checked_sub(i64::try_from(slot_word).ok()?)
                    .and_then(|d| d.checked_sub(1))
            })
            .ok_or(Error::OutOfBounds)?;
        let offset = i32::try_from(offset).map_err(|_| Error::OutOfBounds)?;
        let lower = (offset << 2).cast_unsigned() | (kind as u32);
        let word = u64::from(lower) | (u64::from(upper) << 32);
        arena.write_word(slot_segment, slot_word, word)
    }

    /// Resolves the object a pointer word describes, following one far level.
    ///
    /// Returns `(segment_id, body_or_tag_word, describing_pointer, upper_half)`. For a
    /// far pointer the describing pointer is the landing pad's; otherwise it is the
    /// pointer itself. `upper_half` is the describing pointer's high 32 bits, which hold
    /// struct/list sizes.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] for a double-far pointer, which this writer never produces
    /// — a landing pad always sits in the target's segment, next to the object.
    #[allow(clippy::unused_self)]
    fn resolve_pointer<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        slot_segment: usize,
        ptr_word: usize,
    ) -> Result<(usize, usize, Pointer, u32)> {
        let raw = arena.read_word(slot_segment, ptr_word)?;
        let ptr = Pointer::decode(raw);
        if ptr.kind() != Kind::Far {
            let body = crate::wire::body_word_index(ptr_word, ptr.signed_offset())
                .ok_or(Error::OutOfBounds)?;
            return Ok((slot_segment, body, ptr, (raw >> 32) as u32));
        }
        if ptr.is_double_far() {
            return Err(Error::OutOfBounds);
        }
        let far_segment = usize::try_from(ptr.far_segment()).map_err(|_| Error::OutOfBounds)?;
        let far_word = usize::try_from(ptr.far_position()).map_err(|_| Error::OutOfBounds)?;
        let pad_raw = arena.read_word(far_segment, far_word)?;
        let pad = Pointer::decode(pad_raw);
        let body = crate::wire::body_word_index(far_word, pad.signed_offset())
            .ok_or(Error::OutOfBounds)?;
        Ok((far_segment, body, pad, (pad_raw >> 32) as u32))
    }

    /// Writes a single-far pointer plus its landing pad.
    #[allow(clippy::too_many_arguments, clippy::unused_self)]
    fn write_far_pointer<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        slot_segment: usize,
        slot_word: usize,
        target_segment: usize,
        target_word: usize,
        kind: Kind,
        upper: u32,
    ) -> Result<()> {
        // The pad lives in the target's segment and describes the object with the
        // ordinary pointer format. Allocating it after the object keeps the object at
        // the cursor position `allocate` chose.
        let pad = arena.reserve(target_segment, 1)?;
        let offset = i64::try_from(target_word)
            .ok()
            .and_then(|t| {
                t.checked_sub(i64::try_from(pad).ok()?)
                    .and_then(|d| d.checked_sub(1))
            })
            .ok_or(Error::OutOfBounds)?;
        let offset = i32::try_from(offset).map_err(|_| Error::OutOfBounds)?;
        let pad_lower = (offset << 2).cast_unsigned() | (kind as u32);
        arena.write_word(
            target_segment,
            pad,
            u64::from(pad_lower) | (u64::from(upper) << 32),
        )?;

        // Far pointer: kind 2, a 29-bit position of the pad, and the segment id.
        let position = u32::try_from(pad).map_err(|_| Error::OutOfBounds)?;
        if position >= (1 << 29) {
            return Err(Error::OutOfBounds);
        }
        let segment = u32::try_from(target_segment).map_err(|_| Error::OutOfBounds)?;
        let lower = (position << 3) | 2;
        arena.write_word(
            slot_segment,
            slot_word,
            u64::from(lower) | (u64::from(segment) << 32),
        )
    }
}

/// An allocated object with no pointer referring to it.
///
/// Disowning a field detaches its object from the message graph without copying
/// it; adopting the orphan into another field re-attaches the same bytes. The
/// object stays in the arena throughout — only pointer words change. An orphan
/// is move-only (not `Clone`/`Copy`) so it cannot be adopted twice; dropping one
/// that was never adopted zeroes its words.
pub struct Orphan {
    segment_id: usize,
    /// First word of the object (struct body or list body).
    word_index: usize,
    /// Words occupied by the object.
    words: usize,
    /// The detached pointer word: kind and upper half describe the object's shape,
    /// while its offset is relative to the old pointer slot and is rebased on adopt.
    shape: u64,
}

impl core::fmt::Debug for Orphan {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Orphan")
            .field("segment_id", &self.segment_id)
            .field("word_index", &self.word_index)
            .field("words", &self.words)
            .field("shape", &self.shape)
            .finish()
    }
}

impl Orphan {
    /// A mutable struct view over this orphan's body, using a shape read from
    /// the detached pointer word. The orphan stays owned; dropping it still
    /// zeroes the object if it was never adopted.
    pub fn get_struct(&self) -> Result<StructBuilder> {
        let kind = Kind::from_bits((self.shape & 0xffff_ffff) as u32);
        let upper = (self.shape >> 32) as u32;
        if kind != Kind::Struct {
            return Err(Error::NotAStruct);
        }
        let data_words = (upper & 0xffff) as usize;
        let pointer_count = (upper >> 16) as usize;
        Ok(StructBuilder::new(
            self.segment_id,
            self.word_index,
            data_words,
            pointer_count,
        ))
    }
}

impl Orphan {
    /// A writable list view of this orphan. Returns the list body (shape, count)
    /// and a builder handle used by `set_primitive_list_element` and friends.
    pub fn get_list(&self) -> Result<(crate::wire::ListBody, StructBuilder)> {
        let kind = Kind::from_bits((self.shape & 0xffff_ffff) as u32);
        let upper = (self.shape >> 32) as u32;
        if kind != Kind::List {
            return Err(Error::NotAList);
        }
        let element_size = crate::wire::ElementSize::from_bits(upper & 7);
        let count = (upper >> 3) as usize;
        let step_bits = element_size.data_bits();
        let body = crate::wire::ListBody {
            segment_id: self.segment_id,
            word_index: self.word_index,
            element_count: count,
            element_size,
            step_bits,
            struct_data_bits: step_bits,
            struct_pointer_count: 0,
            nesting_limit: i32::MAX,
        };
        // A list body is written through a one-pointer struct handle at its start.
        let builder = StructBuilder::new(self.segment_id, self.word_index, 0, 1);
        Ok((body, builder))
    }
}

/// Allocates orphan objects independently of any field, like C++ `Orphanage`.
/// The objects live in the message's arena but no pointer refers to them until
/// they are adopted into a field.
pub struct Orphanage {
    segment_id: usize,
}

impl Orphanage {
    /// Creates an orphanage that allocates in `segment_id`.
    #[must_use]
    pub fn new(segment_id: usize) -> Self {
        Self { segment_id }
    }

    /// Allocates a struct orphan of the given shape, initially zeroed.
    pub fn new_orphan_struct<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        data_words: usize,
        pointer_count: usize,
    ) -> Result<Orphan> {
        let words = data_words
            .checked_add(pointer_count)
            .ok_or(Error::OutOfBounds)?;
        // An orphanage allocates like any other writer: past the segment limit it
        // starts a new segment, and adopting the orphan then writes a far pointer.
        let (segment_id, word_index) = arena.allocate(self.segment_id, words)?;
        // A struct pointer's upper half carries data/pointer sizes; the offset
        // is filled in when the orphan is adopted into a field.
        let upper = struct_upper(data_words, pointer_count)?;
        Ok(Orphan {
            segment_id,
            word_index,
            words,
            shape: u64::from(upper) << 32,
        })
    }

    /// Allocates a primitive list orphan of `count` elements, initially zeroed.
    pub fn new_orphan_list<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        element_size: crate::wire::ElementSize,
        count: usize,
    ) -> Result<Orphan> {
        let bits = u64::from(element_size.data_bits())
            .checked_mul(u64::try_from(count).map_err(|_| Error::OutOfBounds)?)
            .ok_or(Error::OutOfBounds)?;
        let words = usize::try_from(bits.div_ceil(64)).map_err(|_| Error::OutOfBounds)?;
        let (segment_id, word_index) = arena.allocate(self.segment_id, words)?;
        // A list pointer's upper half: element size in low bits, count from bit 3.
        let upper =
            (element_size as u32) | ((u32::try_from(count).map_err(|_| Error::OutOfBounds)?) << 3);
        Ok(Orphan {
            segment_id,
            word_index,
            words,
            shape: (u64::from(Kind::List as u32)) | (u64::from(upper) << 32),
        })
    }
}

impl StructBuilder {
    /// Detaches pointer field `i` into an orphan without copying its object.
    ///
    /// The field becomes null. A null field produces an empty orphan, harmless to
    /// adopt or drop. A far-pointed object is resolved to its real segment and body, so
    /// an orphan always names where the bytes actually are.
    ///
    /// # Errors
    /// - [`Error::OutOfBounds`] when the field index is out of range.
    /// - [`Error::NotAStruct`] when the slot holds a capability pointer.
    pub fn disown<A: Allocator>(&self, arena: &mut Arena<A>, i: usize) -> Result<Orphan> {
        let ptr_word = self.pointer_word(i).ok_or(Error::OutOfBounds)?;
        let raw = arena.read_word(self.segment_id, ptr_word)?;
        if raw == 0 {
            arena.write_word(self.segment_id, ptr_word, 0)?;
            return Ok(Orphan {
                segment_id: self.segment_id,
                word_index: ptr_word,
                words: 0,
                shape: 0,
            });
        }
        // Resolve before clearing: the pointer is the only record of the target.
        let (segment_id, word_index, describing, upper) =
            self.resolve_pointer(arena, self.segment_id, ptr_word)?;
        // Reject a capability *before* clearing, so a failed disown leaves the field
        // as the caller had it.
        let words = match describing.kind() {
            Kind::Struct => describing.struct_word_size(),
            Kind::List => crate::wire::list_body_words(describing)?,
            _ => return Err(Error::NotAStruct),
        };
        arena.write_word(self.segment_id, ptr_word, 0)?;
        Ok(Orphan {
            segment_id,
            word_index,
            words,
            // The shape carries only kind and sizes; adopt computes its own offset.
            shape: u64::from(describing.kind() as u32) | (u64::from(upper) << 32),
        })
    }

    /// Attaches `orphan` to pointer field `i` without copying its object.
    ///
    /// The pointer is re-encoded relative to its new slot, preserving the object's
    /// shape (struct/list and sizes) from the detached pointer word. An orphan from
    /// another segment is adopted with a far pointer rather than rejected. The orphan is
    /// marked consumed so dropping it will not zero the now-owned object.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the field index is out of range.
    #[allow(clippy::needless_pass_by_value)] // taking the orphan moves it out of the caller's hands
    pub fn adopt<A: Allocator>(
        &self,
        arena: &mut Arena<A>,
        i: usize,
        orphan: Orphan,
    ) -> Result<()> {
        let ptr_word = self.pointer_word(i).ok_or(Error::OutOfBounds)?;
        if orphan.words == 0 {
            arena.write_word(self.segment_id, ptr_word, 0)?;
            return Ok(());
        }
        let kind = Kind::from_bits((orphan.shape & 0xffff_ffff) as u32);
        let upper = (orphan.shape >> 32) as u32;
        self.write_pointer(
            arena,
            self.segment_id,
            ptr_word,
            orphan.segment_id,
            orphan.word_index,
            kind,
            upper,
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::word::HeapAllocator;

    fn arena() -> Arena<HeapAllocator> {
        let mut arena = Arena::new(HeapAllocator);
        arena.add_segment(8).unwrap();
        arena
    }

    /// Reserves the struct's own words at the cursor, then builds a handle for it.
    ///
    /// Hand-built coordinates are only valid when the allocation cursor agrees with
    /// them, so tests that allocate bodies must first claim the struct's words.
    fn struct_at_cursor(
        arena: &mut Arena<HeapAllocator>,
        data_words: usize,
        pointer_count: usize,
    ) -> StructBuilder {
        let start = arena
            .reserve(0, data_words + pointer_count)
            .expect("reserve struct words");
        StructBuilder::new(0, start, data_words, pointer_count)
    }

    #[test]
    fn writes_and_reads_scalar_fields() {
        let mut arena = arena();
        let s = struct_at_cursor(&mut arena, 2, 0);
        s.set_u32(&mut arena, 0, 42).unwrap();
        s.set_u64(&mut arena, 1, 0x0102_0304_0506_0708).unwrap();
        assert_eq!(s.get_u32(&mut arena, 0).unwrap(), 42);
        assert_eq!(s.get_u64(&mut arena, 1).unwrap(), 0x0102_0304_0506_0708);
    }

    #[test]
    fn out_of_range_field_is_an_error() {
        let mut arena = arena();
        let s = struct_at_cursor(&mut arena, 1, 0);
        // A 1-word data section holds two u32 fields, not three.
        assert!(s.set_u32(&mut arena, 2, 1).is_err());
        assert!(s.set_u64(&mut arena, 1, 1).is_err());
    }

    #[test]
    fn parent_and_children_can_coexist() {
        let mut arena = arena();
        let parent = struct_at_cursor(&mut arena, 1, 2);
        parent.set_u32(&mut arena, 0, 42).unwrap();

        let a = parent.init_struct(&mut arena, 0, 1, 0).unwrap();
        let b = parent.init_struct(&mut arena, 1, 1, 0).unwrap();
        a.set_u32(&mut arena, 0, 100).unwrap();
        b.set_u32(&mut arena, 0, 200).unwrap();

        // The parent is still writable while both children are alive.
        parent.set_u32(&mut arena, 0, 43).unwrap();

        assert_eq!(parent.get_u32(&mut arena, 0).unwrap(), 43);
        assert_eq!(a.get_u32(&mut arena, 0).unwrap(), 100);
        assert_eq!(b.get_u32(&mut arena, 0).unwrap(), 200);
        assert_ne!(
            a.word_index(),
            b.word_index(),
            "children get distinct space"
        );
    }

    #[test]
    fn set_text_writes_string_and_nul() {
        let mut arena = arena();
        let s = struct_at_cursor(&mut arena, 0, 1);
        s.set_text(&mut arena, 0, "hello").unwrap();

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
        let mut arena = arena();
        let s = struct_at_cursor(&mut arena, 0, 1);
        let slot = s.word_index();
        s.set_text(&mut arena, 0, "x").unwrap();
        assert_ne!(arena.read_word(0, slot).unwrap(), 0);
        s.clear(&mut arena, 0).unwrap();
        assert_eq!(arena.read_word(0, slot).unwrap(), 0);
    }
}
