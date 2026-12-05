//! The struct handle.
//!
//! A handle is a borrowed message plus a resolved body location: plain data, no
//! interior mutability, therefore `Send + Sync`. The traversal budget is owned by
//! the caller and passed as `&mut` on every pointer-following call (decision D2).

use crate::error::{Error, Result};
use crate::message::{Budget, Reader};
use crate::wire::{self, BYTES_PER_WORD, Kind, Pointer, StructBody};

/// A handle to a struct: a borrowed message plus a resolved body location.
///
/// `Copy` and free of interior mutability, therefore `Send + Sync`.
#[derive(Clone, Copy, Debug)]
pub struct StructReader<'m, 'a> {
    msg: &'m Reader<'a>,
    body: StructBody,
    /// This struct's **data section**, sliced at construction.
    ///
    /// Holding the exact slice rather than the whole segment means a field read is one
    /// bounds check against the section, with no second check against the segment: the
    /// construction-time validation already proved the section lies inside it. It also
    /// removes the segment table lookup and its error branch from every access.
    data: &'a [u8],
    /// Pointer-follow depth still allowed below this struct.
    ///
    /// Carried by the handle rather than a shared counter: depth describes *where in
    /// the message* the handle points, so two pointers of one struct both start at the
    /// same depth and a struct with a hundred text fields costs the same depth as one
    /// with a single field. Upstream reaches the same conclusion with a
    /// `nesting_limit` field on `StructReader`.
    nesting_limit: i32,
}

impl<'m, 'a> StructReader<'m, 'a> {
    /// The default (empty) struct that a null pointer denotes.
    ///
    /// An empty struct has nothing to follow, so it keeps the caller's remaining depth:
    /// an unset field must not consume a level.
    pub(crate) fn null(msg: &'m Reader<'a>, nesting_limit: i32) -> Self {
        Self {
            msg,
            body: StructBody {
                segment_id: 0,
                word_index: 0,
                data_words: 0,
                pointer_count: 0,
            },
            data: &[],
            nesting_limit,
        }
    }

    /// Builds a handle for an already-resolved body.
    ///
    /// Used by canonicalization, which locates bodies while following pointers and
    /// then needs a handle to copy them.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the body does not fit its segment.
    pub(crate) fn from_body(
        msg: &'m Reader<'a>,
        body: StructBody,
        nesting_limit: i32,
    ) -> Result<Self> {
        let segment_words = msg.segment(body.segment_id)?.len() / BYTES_PER_WORD;
        let end = body
            .word_index
            .checked_add(body.data_words + body.pointer_count)
            .ok_or(Error::OutOfBounds)?;
        if end > segment_words {
            return Err(Error::OutOfBounds);
        }
        // The section is sliced once here, so field reads do not have to locate it.
        let segment = msg.segment(body.segment_id)?;
        let data_start = body.word_index * BYTES_PER_WORD;
        let data_len = body.data_words * BYTES_PER_WORD;
        let data = segment
            .get(data_start..data_start + data_len)
            .ok_or(Error::OutOfBounds)?;
        Ok(Self {
            msg,
            body,
            data,
            nesting_limit,
        })
    }

    /// Resolves the struct described by the pointer at (`segment_id`, `word_index`).
    ///
    /// The pointer is followed by this handle, so it is checked against the depth the
    /// caller had left and the child starts one level shallower. Nothing here recurses:
    /// a *cycle* is bounded by the caller's own depth budget, which is why the limit
    /// has to travel with the handle rather than be checked once at the root.
    ///
    /// # Errors
    /// Propagates out-of-bounds, bad-segment and non-struct errors, plus
    /// [`Error::LimitExceeded`] when the body does not fit in the remaining budget and
    /// [`Error::NestingLimitExceeded`] when `self` has no depth left.
    pub(crate) fn from_pointer(
        msg: &'m Reader<'a>,
        budget: &mut Budget,
        segment_id: usize,
        word_index: usize,
        parent_nesting: i32,
    ) -> Result<Self> {
        let ptr = Pointer::decode(msg.word(segment_id, word_index)?);
        if ptr.is_null() {
            return Ok(Self::null(msg, parent_nesting));
        }
        if parent_nesting <= 0 {
            return Err(Error::NestingLimitExceeded);
        }
        let body = wire::as_struct(msg, segment_id, word_index)?;
        budget.charge(body.data_words + body.pointer_count)?;
        // `body.word_index` is the body's first word; every field read adds the data
        // section offset to it. Nothing here may reinterpret it as the pointer's own
        // word, which is what made a C++ reply resolve one word early.
        // The section is sliced once here, so field reads do not have to locate it.
        let segment = msg.segment(body.segment_id)?;
        let data_start = body.word_index * BYTES_PER_WORD;
        let data_len = body.data_words * BYTES_PER_WORD;
        let data = segment
            .get(data_start..data_start + data_len)
            .ok_or(Error::OutOfBounds)?;
        Ok(Self {
            msg,
            body,
            data,
            nesting_limit: parent_nesting - 1,
        })
    }

    /// Reads an 8-bit data field. Absent fields read as zero.
    #[must_use]
    pub fn get_u8(&self, field_index: usize) -> u8 {
        self.data_field::<1>(field_index).map_or(0, |b| b[0])
    }

    /// Reads a single bit at `bit_index` within the data section.
    ///
    /// Bits are packed, so this is the one accessor that addresses a sub-byte
    /// position rather than a whole element.
    #[must_use]
    pub fn get_bool_field(&self, bit_index: usize) -> bool {
        // Bits live in the data section, word-aligned from its start.
        let byte = bit_index / 8;
        let bit = bit_index % 8;
        let chunk = self.data_field::<1>(byte);
        match chunk {
            Some(b) => b[0] & (1 << bit) != 0,
            None => false,
        }
    }

    /// Reads a single bit with a default-value mask.
    ///
    /// Cap'n Proto stores `value XOR default` on the wire, so a field defaulting to
    /// `true` sets its bit when the *logical* value is `false`. Passing the default
    /// recovers the logical value; reading the raw bit instead inverts it, which is
    /// how a `releaseResultCaps = false` once reached a peer as `true`.
    #[must_use]
    pub fn get_bool_field_mask(&self, bit_index: usize, default: bool) -> bool {
        self.get_bool_field(bit_index) ^ default
    }

    /// Reads a 16-bit data field with a default-value masks.
    ///
    /// Cap'n Proto stores `value ^ default` on the wire for fields with a nonzero
    /// default, so reading applies XOR rather than AND. Passing the default as `mask`
    /// recovers the logical value (`0 ^ 0xffff == 0xffff` for the absent case).
    #[must_use]
    pub fn get_u16_masked(&self, field_index: usize, mask: u16) -> u16 {
        self.get_u16(field_index) ^ mask
    }

    /// Reads an 8-bit data field with a default-value mask.
    #[must_use]
    pub fn get_u8_masked(&self, field_index: usize, mask: u8) -> u8 {
        self.get_u8(field_index) ^ mask
    }

    /// Reads a 32-bit data field with a default-value mask.
    #[must_use]
    pub fn get_u32_masked(&self, field_index: usize, mask: u32) -> u32 {
        self.get_u32(field_index) ^ mask
    }

    /// Reads a 64-bit data field with a default-value mask.
    #[must_use]
    pub fn get_u64_masked(&self, field_index: usize, mask: u64) -> u64 {
        self.get_u64(field_index) ^ mask
    }

    /// Reads a 32-bit float data field, with a default-value mask applied to its bits.
    #[must_use]
    pub fn get_f32_masked(&self, field_index: usize, mask: u32) -> f32 {
        f32::from_bits(self.get_u32(field_index) ^ mask)
    }

    /// Reads a 64-bit float data field, with a default-value mask applied to its bits.
    #[must_use]
    pub fn get_f64_masked(&self, field_index: usize, mask: u64) -> f64 {
        f64::from_bits(self.get_u64(field_index) ^ mask)
    }

    /// Reads a 32-bit float data field. Absent fields read as `0.0`.
    #[must_use]
    pub fn get_f32(&self, field_index: usize) -> f32 {
        self.data_field::<4>(field_index)
            .map_or(0.0, f32::from_le_bytes)
    }

    /// Reads a 64-bit float data field. Absent fields read as `0.0`.
    #[must_use]
    pub fn get_f64(&self, field_index: usize) -> f64 {
        self.data_field::<8>(field_index)
            .map_or(0.0, f64::from_le_bytes)
    }

    /// Reads a 16-bit data field. Absent fields read as zero.
    #[must_use]
    pub fn get_u16(&self, field_index: usize) -> u16 {
        self.data_field::<2>(field_index)
            .map_or(0, u16::from_le_bytes)
    }

    /// Reads a 32-bit data field. Absent fields read as zero.
    #[must_use]
    pub fn get_u32(&self, field_index: usize) -> u32 {
        self.data_field::<4>(field_index)
            .map_or(0, u32::from_le_bytes)
    }

    /// Reads a 64-bit data field. Absent fields read as zero.
    #[must_use]
    pub fn get_u64(&self, field_index: usize) -> u64 {
        self.data_field::<8>(field_index)
            .map_or(0, u64::from_le_bytes)
    }

    /// Reads `field_index`-th data element of width `N`, or `None` when the field
    /// lies beyond the struct's data section (schema evolution: absent => default).
    fn data_field<const N: usize>(&self, field_index: usize) -> Option<[u8; N]> {
        // One comparison covers both "inside the data section" and "inside the
        // segment": the handle was validated at construction to fit its segment, so an
        // offset within `data_words` is necessarily within the segment.
        //
        // The subtraction form (`section_bytes - offset`) rather than
        // `offset + N <= section_bytes` is what lets the compiler fold the later
        // slice index into the same comparison instead of repeating it. Saturating
        // multiply keeps a huge `field_index` from wrapping before the check.
        // One bounds check, against the data section alone: `self.data` *is* the
        // section, so an offset inside it cannot leave the segment. `checked_add`
        // rather than `offset + N` because a saturated `field_index` could otherwise
        // overflow in the index expression, which release builds wrap and debug builds
        // panic on — neither of which should depend on the build profile.
        let offset = field_index.saturating_mul(N);
        let end = offset.checked_add(N)?;
        self.data.get(offset..end)?.try_into().ok()
    }

    /// Whether pointer field `i` is present (non-null). Does not follow the pointer,
    /// so it needs no budget; this backs generated `has_foo()` methods.
    #[must_use]
    pub fn is_pointer_non_null(&self, i: usize) -> bool {
        let Some(ptr_word) = self.body.pointer_word(i) else {
            return false;
        };
        match self.msg.word(self.body.segment_id, ptr_word) {
            Ok(raw) => !Pointer::decode(raw).is_null(),
            Err(_) => false,
        }
    }

    /// Follows pointer field `i` as a nested struct.
    ///
    /// # Errors
    /// Propagates resolution errors: a non-struct pointer, an out-of-bounds body, or a
    /// budget that cannot cover the nested body.
    pub fn get_struct(&self, i: usize, budget: &mut Budget) -> Result<Self> {
        let Some(ptr_word) = self.body.pointer_word(i) else {
            return Ok(Self::null(self.msg, self.nesting_limit));
        };
        Self::from_pointer(
            self.msg,
            budget,
            self.body.segment_id,
            ptr_word,
            self.nesting_limit,
        )
    }

    /// Reads pointer field `i` as an untyped pointer slot.
    ///
    /// `AnyPointer` fields carry whatever the writer put there, so the caller decides
    /// how to interpret it. Returns the raw word index so it can be handed to a
    /// `StructReader`, a list accessor, or a text getter on the same message.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the word does not exist.
    pub fn get_any_pointer(&self, i: usize) -> Result<Option<(usize, usize)>> {
        let Some(ptr_word) = self.body.pointer_word(i) else {
            return Ok(None);
        };
        let raw = self.msg.word(self.body.segment_id, ptr_word)?;
        if Pointer::decode(raw).is_null() {
            return Ok(None);
        }
        Ok(Some((self.body.segment_id, ptr_word)))
    }

    /// Reads pointer field `i` as an untyped [`crate::any::AnyPointer`].
    ///
    /// Unlike [`Self::get_any_pointer`], which hands back bare coordinates, the returned
    /// handle carries the message too, so the caller can reinterpret it as a struct or a
    /// list without reaching back for the reader. A null field yields a null pointer.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the word does not exist.
    pub fn any_pointer(&self, i: usize) -> Result<crate::any::AnyPointer<'m, 'a>> {
        Ok(crate::any::AnyPointer::new(
            self.msg,
            self.get_any_pointer(i)?,
        ))
    }

    /// Reads pointer field `i` as a capability pointer, returning its table index.
    ///
    /// A capability is not data: the pointer holds only an index into the message's
    /// capability table, and resolving that index to a callable object is the RPC
    /// layer's job. Stopping at the index keeps this crate independent of how
    /// capabilities are implemented.
    ///
    /// # Errors
    /// - [`Error::NotACapability`] when the pointer is present but not a capability.
    /// - [`Error::OutOfBounds`] when the pointer word does not exist.
    pub fn get_capability(&self, i: usize) -> Result<u32> {
        let Some(ptr_word) = self.body.pointer_word(i) else {
            return Ok(0);
        };
        let ptr = Pointer::decode(self.msg.word(self.body.segment_id, ptr_word)?);
        match ptr.kind() {
            Kind::Other => Ok(ptr.cap_index()),
            // A null pointer is the default value of an absent capability. The
            // canonical "no capability" descriptor is also index 0, so both read
            // as the same thing.
            _ if ptr.is_null() => Ok(0),
            _ => Err(Error::NotACapability),
        }
    }

    /// Resolves an `AnyPointer` slot's coordinates as a struct.
    ///
    /// [`Self::get_any_pointer`] hands back a `(segment, word)` pair precisely so the
    /// caller can choose an interpretation. Resolving it as a struct belongs here rather
    /// than in the caller: the bounds checks and far-pointer handling are the same as for
    /// a typed field, and duplicating them outside this crate would mean duplicating them
    /// outside its guarantees.
    ///
    /// # Errors
    /// - [`Error::NotAStruct`] when the pointer describes something else.
    /// - [`Error::OutOfBounds`] when the pointer leaves its segment.
    /// - [`Error::LimitExceeded`] / [`Error::NestingLimitExceeded`] when limits are hit.
    pub fn resolve_any_pointer_as_struct(
        &self,
        coords: (usize, usize),
        budget: &mut Budget,
    ) -> Result<Self> {
        let (segment_id, word_index) = coords;
        Self::from_pointer(self.msg, budget, segment_id, word_index, self.nesting_limit)
    }

    /// Follows pointer field `i` as text, returning the bytes without the NUL
    /// terminator.
    ///
    /// Text is a list of bytes whose last element is a NUL. Going through
    /// [`wire::as_list`] means far pointers are handled the same way as anywhere else.
    ///
    /// # Errors
    /// - [`Error::NotAText`] when the pointer is not a byte list, or the list is
    ///   empty, or its final byte is not NUL.
    /// - [`Error::OutOfBounds`] when the text body falls outside its segment.
    /// - [`Error::LimitExceeded`] / [`Error::NestingLimitExceeded`] when limits are hit.
    pub fn get_text(&self, i: usize, budget: &mut Budget) -> Result<&'a [u8]> {
        let Some(ptr_word) = self.body.pointer_word(i) else {
            return Ok(&[]);
        };
        if Pointer::decode(self.msg.word(self.body.segment_id, ptr_word)?).is_null() {
            return Ok(&[]);
        }
        let list = wire::as_list(self.msg, self.body.segment_id, ptr_word, self.nesting_limit)?;
        if list.element_size != wire::ElementSize::Byte {
            return Err(Error::NotAText);
        }
        if list.element_count == 0 {
            return Err(Error::NotAText); // text always carries a NUL terminator
        }
        budget.charge(list.body_words_usize())?;

        let all = wire::as_byte_slice(list, self.msg)?;
        match all.split_last() {
            Some((0, text)) => Ok(text),
            _ => Err(Error::NotAText),
        }
    }

    /// Follows pointer field `i` as data (an arbitrary byte blob).
    ///
    /// # Errors
    /// - [`Error::NotAList`] when the pointer is not a byte list.
    /// - [`Error::OutOfBounds`] / limit errors, as for [`Self::get_text`].
    pub fn get_data(&self, i: usize, budget: &mut Budget) -> Result<&'a [u8]> {
        let Some(ptr_word) = self.body.pointer_word(i) else {
            return Ok(&[]);
        };
        if Pointer::decode(self.msg.word(self.body.segment_id, ptr_word)?).is_null() {
            return Ok(&[]);
        }
        let list = wire::as_list(self.msg, self.body.segment_id, ptr_word, self.nesting_limit)?;
        budget.charge(list.body_words_usize())?;
        wire::as_byte_slice(list, self.msg)
    }

    /// Follows pointer field `i` as a primitive list, returning the raw element list.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when the pointer is not a list.
    /// - [`Error::OutOfBounds`] / limit errors during resolution.
    pub fn get_primitive_list(&self, i: usize, budget: &mut Budget) -> Result<wire::ListBody> {
        let Some(ptr_word) = self.body.pointer_word(i) else {
            return Ok(wire::ListBody::null());
        };
        let list = wire::as_list(self.msg, self.body.segment_id, ptr_word, self.nesting_limit)?;
        Self::charge_for_list(list, budget)?;
        Ok(list)
    }

    /// Follows pointer field `i` as a list of text strings.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when the field is not a list of pointers.
    /// - Resolution and limit errors.
    pub fn get_text_list(&self, i: usize, budget: &mut Budget) -> Result<wire::TextList<'m, 'a>> {
        let list = self.get_primitive_list(i, budget)?;
        wire::TextList::new(list, self.msg)
    }

    /// Follows pointer field `i` as a list of data blobs.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when the field is not a list of pointers.
    /// - Resolution and limit errors.
    pub fn get_data_list(&self, i: usize, budget: &mut Budget) -> Result<wire::DataList<'m, 'a>> {
        let list = self.get_primitive_list(i, budget)?;
        wire::DataList::new(list, self.msg)
    }

    /// Follows pointer field `i` as a list of arbitrary pointers.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when the field is not a list of pointers.
    /// - Resolution and limit errors.
    pub fn get_any_pointer_list(
        &self,
        i: usize,
        budget: &mut Budget,
    ) -> Result<wire::AnyPointerList<'m, 'a>> {
        let list = self.get_primitive_list(i, budget)?;
        wire::AnyPointerList::new(list, self.msg)
    }

    /// Follows pointer field `i` as a list of lists.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when the field is not a list of pointers.
    /// - Resolution and limit errors.
    pub fn get_list_list(&self, i: usize, budget: &mut Budget) -> Result<wire::ListList<'m, 'a>> {
        let list = self.get_primitive_list(i, budget)?;
        wire::ListList::new(list, self.msg)
    }

    /// Follows pointer field `i` as a list of enum values.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when elements are narrower than `u16`.
    /// - Resolution and limit errors.
    pub fn get_enum_list(&self, i: usize, budget: &mut Budget) -> Result<wire::EnumList<'m, 'a>> {
        let list = self.get_primitive_list(i, budget)?;
        wire::EnumList::new(list, self.msg)
    }

    /// Follows pointer field `i` as a list of booleans, one bit per element.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when the elements are not bits.
    /// - Resolution and limit errors.
    pub fn get_bool_list(&self, i: usize, budget: &mut Budget) -> Result<wire::BoolList<'m, 'a>> {
        let list = self.get_primitive_list(i, budget)?;
        wire::BoolList::new(list, self.msg)
    }

    /// Follows pointer field `i` as a list of capabilities, yielding table indices.
    ///
    /// The elements are pointer words, and each holds a capability index rather than a
    /// location — the same value [`Self::get_capability`] returns for a single field.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when the elements cannot hold pointers.
    /// - Resolution and limit errors.
    pub fn get_capability_list(
        &self,
        i: usize,
        budget: &mut Budget,
    ) -> Result<wire::CapabilityList<'m, 'a>> {
        let list = self.get_primitive_list(i, budget)?;
        wire::CapabilityList::new(list, self.msg)
    }

    /// Follows pointer field `i` as a struct list.
    ///
    /// Struct lists are inline-composite lists, so the returned [`wire::ListBody`]
    /// carries the element stride from the tag.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when the pointer is not a struct list.
    /// - [`Error::OutOfBounds`] / limit errors during resolution.
    pub fn get_struct_list(&self, i: usize, budget: &mut Budget) -> Result<wire::ListBody> {
        let list = self.get_primitive_list(i, budget)?;
        // An empty list is a valid struct list: a null pointer means "not set", and a
        // `Void`-sized body is what both it and a genuinely empty list produce. Rejecting
        // it would make an unset field unreadable.
        if list.element_size == wire::ElementSize::Void && list.element_count == 0 {
            return Ok(list);
        }
        if list.element_size != wire::ElementSize::InlineComposite {
            return Err(Error::NotAList);
        }
        Ok(list)
    }

    /// Charges the budget for a list body, including amplification for zero-sized
    /// elements (void lists and lists of empty structs).
    pub(crate) fn charge_for_list(list: wire::ListBody, budget: &mut Budget) -> Result<()> {
        if list.needs_amplification_charge() {
            // Elements occupy no bytes, so charge their declared count instead;
            // otherwise a huge claim would cost nothing.
            budget.charge_amplified(u64::try_from(list.element_count).unwrap_or(u64::MAX))?;
        } else {
            budget.charge(list.body_words_usize())?;
        }
        Ok(())
    }

    /// Resolves the struct at element `index` of a struct list.
    ///
    /// # Errors
    /// - [`Error::OutOfBounds`] when the index is out of range.
    /// - [`Error::LimitExceeded`] when the element does not fit in the budget.
    pub fn get_struct_from_list(
        &self,
        list: wire::ListBody,
        index: usize,
        budget: &mut Budget,
    ) -> Result<Self> {
        let Some(start) = list.struct_element_start(index) else {
            return Err(Error::OutOfBounds);
        };
        // Struct data sections are word-aligned on the wire. A tag whose data width
        // is not a whole number of words cannot describe a readable struct element,
        // so reject rather than silently rounding.
        let bits_per_word =
            u32::try_from(wire::BITS_PER_WORD_U64).map_err(|_| Error::OutOfBounds)?;
        if !list.struct_data_bits.is_multiple_of(bits_per_word) {
            return Err(Error::NotAStruct);
        }
        let data_words = usize::try_from(list.struct_data_bits / bits_per_word)
            .map_err(|_| Error::OutOfBounds)?;
        let element = StructBody {
            segment_id: list.segment_id,
            word_index: start,
            data_words,
            pointer_count: list.struct_pointer_count,
        };
        budget.charge(element.data_words + element.pointer_count)?;
        // The list and its elements are *not* guaranteed to share a segment: a far
        // pointer can place the list body in a different one from the struct that
        // holds the pointer. Re-fetch by `list.segment_id` rather than reusing the
        // parent's slice -- reusing it silently reads the wrong segment, which is
        // invisible until two segments happen to hold plausible data at the same word.
        let segment = self.msg.segment(list.segment_id)?;
        let data_start = element.word_index * BYTES_PER_WORD;
        let data_len = element.data_words * BYTES_PER_WORD;
        let data = segment
            .get(data_start..data_start + data_len)
            .ok_or(Error::OutOfBounds)?;
        Ok(Self {
            msg: self.msg,
            body: element,
            data,
            // The element sits at the depth the list body handed down: reading an
            // element is not a further pointer follow, it is a slice of the list.
            nesting_limit: list.nesting_limit,
        })
    }

    /// The message this handle reads from.
    ///
    /// Generated list accessors need it to construct typed list views, which pair the
    /// resolved body with the message.
    #[must_use]
    pub fn message(&self) -> &'m Reader<'a> {
        self.msg
    }

    /// The segment containing this struct's body.
    #[must_use]
    pub fn segment_id(&self) -> usize {
        self.body.segment_id
    }

    /// Word index of the body's first word.
    #[must_use]
    pub fn word_index(&self) -> usize {
        self.body.word_index
    }

    /// Data-section size, in words.
    #[must_use]
    pub fn data_size_words(&self) -> usize {
        self.body.data_words
    }

    /// Number of pointer slots.
    #[must_use]
    pub fn pointer_count(&self) -> usize {
        self.body.pointer_count
    }
}
