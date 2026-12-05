//! Typed list views built on a resolved [`ListBody`].
//!
//! Each type here is a thin, validated wrapper: construction checks the wire layout
//! once, and element access is bounds-checked on every read. The underlying
//! [`ListBody`] resolution (including far pointers and amplification guards) lives
//! in [`super::list`], so these types add no new parsing rules.

use super::element::{BITS_PER_WORD, ElementSize};
use super::list::ListBody;
use crate::error::{Error, Result};
use crate::message::{Budget, Reader, StructReader};
use crate::wire::{Kind, Pointer};

/// Whether `list` can be read as a list of pointers.
///
/// `ElementSize::Pointer` is the normal case. An empty list also qualifies: a null
/// pointer means "not set" and reads as zero elements, and a genuinely empty list has
/// the same shape — neither can address an element, so neither needs a stride.
fn is_pointer_list(list: &ListBody) -> bool {
    if list.element_count == 0 {
        return true;
    }
    list.element_size == ElementSize::Pointer || list.struct_pointer_count > 0
}

/// A list of text strings.
///
/// Elements are pointer words, each referring to a byte list.
#[derive(Clone, Copy, Debug)]
pub struct TextList<'l, 'a> {
    list: ListBody,
    msg: &'l Reader<'a>,
}

impl<'l, 'a> TextList<'l, 'a> {
    /// Validates that `list` is a list of pointers.
    ///
    /// # Errors
    /// Returns [`Error::NotAList`] when the element layout cannot hold pointers.
    pub fn new(list: ListBody, msg: &'l Reader<'a>) -> Result<Self> {
        if !is_pointer_list(&list) {
            return Err(Error::NotAList);
        }
        Ok(Self { list, msg })
    }

    /// Number of elements.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.list.element_count
    }

    /// Whether the list is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.list.element_count == 0
    }

    /// Element `index` as text bytes, without the NUL terminator.
    ///
    /// # Errors
    /// - [`Error::OutOfBounds`] when the index is out of range.
    /// - [`Error::NotAText`] when the element is not NUL-terminated text.
    pub fn get(&self, index: usize, budget: &mut Budget) -> Result<&'a [u8]> {
        let ptr_word = self
            .list
            .pointer_element_start(index)
            .ok_or(Error::OutOfBounds)?;
        // A null element is an empty string, matching upstream's text-list handling.
        if Pointer::decode(self.msg.word(self.list.segment_id, ptr_word)?).is_null() {
            return Ok(&[]);
        }
        let nested = super::as_list(
            self.msg,
            self.list.segment_id,
            ptr_word,
            self.list.nesting_limit,
        )?;
        if nested.element_size != ElementSize::Byte || nested.element_count == 0 {
            return Err(Error::NotAText);
        }
        budget.charge(nested.body_words_usize())?;
        let bytes = super::as_byte_slice(nested, self.msg)?;
        match bytes.split_last() {
            Some((0, text)) => Ok(text),
            _ => Err(Error::NotAText),
        }
    }
}

/// A list of data blobs.
#[derive(Clone, Copy, Debug)]
pub struct DataList<'l, 'a> {
    list: ListBody,
    msg: &'l Reader<'a>,
}

impl<'l, 'a> DataList<'l, 'a> {
    /// Validates that `list` is a list of pointers.
    ///
    /// # Errors
    /// Returns [`Error::NotAList`] when the element layout cannot hold pointers.
    pub fn new(list: ListBody, msg: &'l Reader<'a>) -> Result<Self> {
        if !is_pointer_list(&list) {
            return Err(Error::NotAList);
        }
        Ok(Self { list, msg })
    }

    /// Number of elements.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.list.element_count
    }

    /// Whether the list is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.list.element_count == 0
    }

    /// Element `index` as a byte blob (no NUL requirement).
    ///
    /// A null element reads as an empty blob, matching the read-side convention that
    /// absent data reads as a default.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when out of range, or a resolution error.
    pub fn get(&self, index: usize, budget: &mut Budget) -> Result<&'a [u8]> {
        let ptr_word = self
            .list
            .pointer_element_start(index)
            .ok_or(Error::OutOfBounds)?;
        if Pointer::decode(self.msg.word(self.list.segment_id, ptr_word)?).is_null() {
            return Ok(&[]);
        }
        let nested = super::as_list(
            self.msg,
            self.list.segment_id,
            ptr_word,
            self.list.nesting_limit,
        )?;
        budget.charge(nested.body_words_usize())?;
        super::as_byte_slice(nested, self.msg)
    }
}

/// A list of arbitrary pointers, read as a nested struct-producing pointer slot.
///
/// Rather than interpret the pointer, this exposes the element so callers can read
/// it as whatever type they expect (the `any_pointer` role).
#[derive(Clone, Copy, Debug)]
pub struct AnyPointerList<'l, 'a> {
    list: ListBody,
    msg: &'l Reader<'a>,
}

impl<'l, 'a> AnyPointerList<'l, 'a> {
    /// Validates that `list` is a list of pointers.
    ///
    /// # Errors
    /// Returns [`Error::NotAList`] when the element layout cannot hold pointers.
    pub fn new(list: ListBody, msg: &'l Reader<'a>) -> Result<Self> {
        if !is_pointer_list(&list) {
            return Err(Error::NotAList);
        }
        Ok(Self { list, msg })
    }

    /// The resolved body, for a caller that knows the element type and wants the
    /// typed view for it.
    #[must_use]
    pub const fn body(&self) -> ListBody {
        self.list
    }

    /// Number of elements.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.list.element_count
    }

    /// Whether the list is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.list.element_count == 0
    }

    /// Resolves element `index` as a struct, whatever it actually points at.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when out of range, or a resolution error.
    pub fn get_struct(&self, index: usize, budget: &mut Budget) -> Result<StructReader<'l, 'a>> {
        let ptr_word = self
            .list
            .pointer_element_start(index)
            .ok_or(Error::OutOfBounds)?;
        StructReader::from_pointer(
            self.msg,
            budget,
            self.list.segment_id,
            ptr_word,
            self.list.nesting_limit,
        )
    }

    /// Whether element `index` is a null pointer.
    #[must_use]
    pub fn is_null(&self, index: usize) -> bool {
        let Some(ptr_word) = self.list.pointer_element_start(index) else {
            return true;
        };
        self.msg
            .word(self.list.segment_id, ptr_word)
            .is_ok_and(|raw| Pointer::decode(raw).is_null())
    }
}

/// A list of lists: each element is a pointer to another list.
#[derive(Clone, Copy, Debug)]
pub struct ListList<'l, 'a> {
    list: ListBody,
    msg: &'l Reader<'a>,
}

impl<'l, 'a> ListList<'l, 'a> {
    /// Validates that `list` is a list of pointers.
    ///
    /// # Errors
    /// Returns [`Error::NotAList`] when the element layout cannot hold pointers.
    pub fn new(list: ListBody, msg: &'l Reader<'a>) -> Result<Self> {
        if !is_pointer_list(&list) {
            return Err(Error::NotAList);
        }
        Ok(Self { list, msg })
    }

    /// Number of inner lists.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.list.element_count
    }

    /// Whether the list is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.list.element_count == 0
    }

    /// Resolves inner list `index`.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when out of range, or a resolution error.
    pub fn get(&self, index: usize, budget: &mut Budget) -> Result<ListBody> {
        let ptr_word = self
            .list
            .pointer_element_start(index)
            .ok_or(Error::OutOfBounds)?;
        let inner = super::as_list(
            self.msg,
            self.list.segment_id,
            ptr_word,
            self.list.nesting_limit,
        )?;
        if inner.needs_amplification_charge() {
            budget.charge_amplified(u64::try_from(inner.element_count).unwrap_or(u64::MAX))?;
        } else {
            budget.charge(inner.body_words_usize())?;
        }
        Ok(inner)
    }
}

/// A list of enum values, stored as `u16` codes.
///
/// Unlike other list types this has no generic value type: the caller supplies the
/// decoding, mirroring upstream's `Result<T, NotInSchema>` for unknown codes.
#[derive(Clone, Copy, Debug)]
pub struct EnumList<'l, 'a> {
    list: ListBody,
    msg: &'l Reader<'a>,
}

impl<'l, 'a> EnumList<'l, 'a> {
    /// Validates that `list` carries 16-bit elements.
    ///
    /// # Errors
    /// Returns [`Error::NotAList`] when the element width cannot hold a `u16`.
    pub fn new(list: ListBody, msg: &'l Reader<'a>) -> Result<Self> {
        // An empty list needs no element width, so it is valid at any stride — including
        // the zero stride a null pointer produces.
        if list.element_count == 0 {
            return Ok(Self { list, msg });
        }
        let available = if list.element_size == ElementSize::InlineComposite {
            list.struct_data_bits
        } else {
            list.step_bits
        };
        if available < 16 {
            return Err(Error::NotAList);
        }
        Ok(Self { list, msg })
    }

    /// Number of elements.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.list.element_count
    }

    /// Whether the list is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.list.element_count == 0
    }

    /// Raw `u16` code at `index`, or `None` when out of range.
    #[must_use]
    pub fn get_u16(&self, index: usize) -> Option<u16> {
        if index >= self.list.element_count {
            return None;
        }
        let byte_offset = index.checked_mul(2)?;
        let start = self
            .list
            .word_index
            .checked_mul(super::BYTES_PER_WORD)?
            .checked_add(byte_offset)?;
        let chunk: [u8; 2] = self
            .msg
            .segment(self.list.segment_id)
            .ok()?
            .get(start..start.checked_add(2)?)?
            .try_into()
            .ok()?;
        Some(u16::from_le_bytes(chunk))
    }

    /// Decodes element `index` with the caller's `TryFrom<u16>` conversion.
    ///
    /// # Errors
    /// Returns `Err(None)` when the index is out of range and `Err(Some(code))` when
    /// the code is not a known enumerant — the analogue of upstream's
    /// `NotInSchema`.
    pub fn get<T>(&self, index: usize) -> core::result::Result<T, Option<u16>>
    where
        T: TryFrom<u16>,
    {
        let code = self.get_u16(index).ok_or(None)?;
        T::try_from(code).map_err(|_| Some(code))
    }

    /// Iterates over raw codes.
    pub fn iter_u16(&self) -> impl Iterator<Item = u16> + '_ {
        (0..self.len()).filter_map(|i| self.get_u16(i))
    }
}

/// A list of capabilities, addressed by their message-table indices.
///
/// ## Why indices and not handles
///
/// A capability pointer holds no object: it holds an index into the table that travels
/// with the message, and the RPC layer is what turns that index into something callable.
/// Handing back the index keeps this crate free of any notion of a capability transport,
/// exactly as [`StructReader::get_capability`] does for a single field — and it means
/// reading this list needs no lock, no `Arc`, and no `unsafe`.
///
/// ## A null element
///
/// The wire allows an element to be a null pointer, and that is the canonical encoding
/// of "capability zero". `get` reports it as `0`, matching the single-field accessor;
/// `try_get` reports it as `None` for a caller that would rather separate a written
/// null from a written index.
#[derive(Clone, Copy, Debug)]
pub struct CapabilityList<'l, 'a> {
    list: ListBody,
    msg: &'l Reader<'a>,
}

impl<'l, 'a> CapabilityList<'l, 'a> {
    /// Validates that `list` is a list of pointers.
    ///
    /// # Errors
    /// Returns [`Error::NotAList`] when the element layout cannot hold pointers.
    pub fn new(list: ListBody, msg: &'l Reader<'a>) -> Result<Self> {
        if !is_pointer_list(&list) {
            return Err(Error::NotAList);
        }
        Ok(Self { list, msg })
    }

    /// Number of elements.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.list.element_count
    }

    /// Whether the list is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.list.element_count == 0
    }

    /// Table index of element `index`; a null element reads as index `0`.
    ///
    /// # Errors
    /// - [`Error::OutOfBounds`] when the index is out of range.
    /// - [`Error::NotACapability`] when the element is a pointer to something else.
    pub fn get(&self, index: usize) -> Result<u32> {
        let ptr_word = self
            .list
            .pointer_element_start(index)
            .ok_or(Error::OutOfBounds)?;
        Ok(self.lookup(ptr_word)?.unwrap_or(0))
    }

    /// Table index of element `index`, or `None` when out of range or null.
    ///
    /// # Errors
    /// [`Error::NotACapability`] when the element is a pointer to something else.
    pub fn try_get(&self, index: usize) -> Result<Option<u32>> {
        let Some(ptr_word) = self.list.pointer_element_start(index) else {
            return Ok(None);
        };
        self.lookup(ptr_word)
    }

    fn lookup(&self, ptr_word: usize) -> Result<Option<u32>> {
        let ptr = Pointer::decode(self.msg.word(self.list.segment_id, ptr_word)?);
        match ptr.kind() {
            Kind::Other => Ok(Some(ptr.cap_index())),
            _ if ptr.is_null() => Ok(None),
            _ => Err(Error::NotACapability),
        }
    }

    /// Iterates over the table indices, reporting a non-capability element as an error.
    pub fn iter(&self) -> impl Iterator<Item = Result<u32>> + '_ {
        (0..self.len()).map(move |i| self.get(i))
    }
}

/// A list of booleans, packed one bit per element.
///
/// ## The one list whose elements share storage
///
/// Every other element size is at least a byte, so an element occupies its own bytes
/// and the addressing rule is a whole-number offset. A bit list packs eight elements
/// into each byte: element `index` sits at *bit* `index * step_bits` from the body
/// start. This type exists so that rule lives in one place instead of in each caller.
///
/// ## Why `step_bits` and not just the index
///
/// Reading a struct list as booleans is legal (schema evolution: the struct's first
/// field is a `Bool`), and there the stride is the *struct's* width in bits, not one.
/// Using the index directly would read the wrong bit of the wrong word for such a list.
/// The same rule serves both cases.
#[derive(Clone, Copy, Debug)]
pub struct BoolList<'l, 'a> {
    list: ListBody,
    msg: &'l Reader<'a>,
}

impl<'l, 'a> BoolList<'l, 'a> {
    /// Validates that `list` can be read as bits.
    ///
    /// A dedicated `Bit` list is the normal case, but reading a *struct* list as booleans
    /// is legal schema evolution (the struct's first field is a `Bool`), and there the
    /// stride is the struct's width. The check is therefore that the elements are not
    /// pointers and that a stride exists — not that the element size is exactly `Bit`.
    ///
    /// # Errors
    /// Returns [`Error::NotAList`] when the elements are pointers or the stride is zero,
    /// in which case every element would address the same bit.
    pub fn new(list: ListBody, msg: &'l Reader<'a>) -> Result<Self> {
        // An empty list needs no element width: a null pointer and a genuinely empty
        // list both produce zero elements, and neither can address a bit.
        if list.element_count == 0 {
            return Ok(Self { list, msg });
        }
        if list.element_size == ElementSize::Pointer || list.step_bits == 0 {
            return Err(Error::NotAList);
        }
        Ok(Self { list, msg })
    }

    /// Number of elements.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.list.element_count
    }

    /// Whether the list is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.list.element_count == 0
    }

    /// Element `index`, or `false` when it is out of range.
    ///
    /// An out-of-range read returns the default rather than failing, matching the
    /// read-side convention everywhere else in this crate.
    #[must_use]
    pub fn get(&self, index: usize) -> bool {
        self.try_get(index).ok().flatten().unwrap_or(false)
    }

    /// Element `index`, or `None` when out of range.
    ///
    /// # Errors
    /// Because bits cannot be addressed outside the message, a corrupt stride reports
    /// [`Error::OutOfBounds`] rather than a silently wrong bit.
    pub fn try_get(&self, index: usize) -> Result<Option<bool>> {
        let Some(bit) = self.bit_offset(index) else {
            return Ok(None);
        };
        let word_offset = bit / BITS_PER_WORD;
        let word_index = self
            .list
            .word_index
            .checked_add(word_offset)
            .ok_or(Error::OutOfBounds)?;
        let shift = u32::try_from(bit % BITS_PER_WORD).map_err(|_| Error::OutOfBounds)?;
        let word = self.msg.word(self.list.segment_id, word_index)?;
        Ok(Some(word & (1u64 << shift) != 0))
    }

    /// Bit position of element `index` within the body, or `None` when out of range.
    fn bit_offset(&self, index: usize) -> Option<usize> {
        if index >= self.list.element_count {
            return None;
        }
        index.checked_mul(usize::try_from(self.list.step_bits).ok()?)
    }

    /// Iterates over the elements.
    pub fn iter(&self) -> impl Iterator<Item = bool> + '_ {
        (0..self.len()).map(move |i| self.get(i))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one_segment(words: &[u64], seg_words: u32) -> Vec<u8> {
        let mut bytes = vec![0u8; (1 + seg_words as usize) * 8];
        bytes[0..4].copy_from_slice(&0u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&seg_words.to_le_bytes());
        for (i, w) in words.iter().enumerate() {
            let start = 8 + i * 8;
            bytes[start..start + 8].copy_from_slice(&w.to_le_bytes());
        }
        bytes
    }

    fn body(element_size: ElementSize, count: usize, word: usize) -> ListBody {
        let step = if element_size == ElementSize::InlineComposite {
            64
        } else {
            element_size.data_bits()
        };
        ListBody {
            segment_id: 0,
            word_index: word,
            element_count: count,
            element_size,
            step_bits: step,
            struct_data_bits: step,
            struct_pointer_count: 0,
            nesting_limit: i32::MAX,
        }
    }

    #[test]
    fn text_list_reads_each_string() {
        // word 0: text-list pointer (Pointer elements, 2 of them) -> body at word 2
        // word 2: element 0's pointer -> byte list at word 4 ("a\0")
        // word 3: element 1's pointer -> byte list at word 5 ("bb\0")
        let mut words = [0u64; 6];
        words[0] = super::Pointer::encode(1 << 2 | 1, 6 | (2 << 3));
        words[2] = super::Pointer::encode(1 << 2 | 1, 2 | (2 << 3)); // 2 bytes
        words[3] = super::Pointer::encode(1 << 2 | 1, 2 | (3 << 3)); // 3 bytes
        words[4] = u64::from_le_bytes(*b"a\0\0\0\0\0\0\0");
        words[5] = u64::from_le_bytes(*b"bb\0\0\0\0\0\0");
        let bytes = one_segment(&words, 6);

        let msg = Reader::new(&bytes).unwrap();
        let list = TextList::new(body(ElementSize::Pointer, 2, 2), &msg).unwrap();
        let mut budget = Budget::new(64);
        assert_eq!(list.get(0, &mut budget).unwrap(), b"a");
        assert_eq!(list.get(1, &mut budget).unwrap(), b"bb");
    }

    #[test]
    fn enum_list_reads_u16_codes() {
        /// A three-variant enum, as generated code would define it.
        #[derive(Debug, PartialEq, Eq)]
        #[repr(u16)]
        enum Color {
            Red = 0,
            Green = 1,
        }

        impl TryFrom<u16> for Color {
            type Error = u16;
            fn try_from(v: u16) -> core::result::Result<Self, u16> {
                match v {
                    0 => Ok(Self::Red),
                    1 => Ok(Self::Green),
                    _ => Err(v),
                }
            }
        }

        // word 0: u16 list, 3 elements -> body at word 2
        let mut words = [0u64; 3];
        words[0] = super::Pointer::encode(1 << 2 | 1, 3 | (3 << 3));
        words[2] = u64::from_le_bytes([0, 0, 1, 0, 2, 0, 0, 0]); // codes 0, 1, 2
        let bytes = one_segment(&words, 3);

        let msg = Reader::new(&bytes).unwrap();
        let list = EnumList::new(body(ElementSize::TwoBytes, 3, 2), &msg).unwrap();

        assert_eq!(list.get_u16(0), Some(0));
        assert_eq!(list.get_u16(3), None);

        assert_eq!(list.get::<Color>(0), Ok(Color::Red));
        assert_eq!(list.get::<Color>(1), Ok(Color::Green));
        // 2 is not a known enumerant for this Rust enum: surfaced as Err(Some(2)),
        // mirroring upstream's NotInSchema.
        assert_eq!(list.get::<Color>(2), Err(Some(2)));
        // Out of range has no code to report.
        assert_eq!(list.get::<Color>(3), Err(None));
    }

    #[test]
    fn enum_list_rejects_too_narrow_elements() {
        let bytes = one_segment(&[0u64; 2], 2);
        let msg = Reader::new(&bytes).unwrap();
        let narrow = ListBody {
            segment_id: 0,
            word_index: 1,
            element_count: 1,
            element_size: ElementSize::Byte,
            step_bits: 8,
            struct_data_bits: 8,
            struct_pointer_count: 0,
            nesting_limit: i32::MAX,
        };
        assert_eq!(EnumList::new(narrow, &msg).err(), Some(Error::NotAList));
    }

    #[test]
    fn list_types_reject_non_pointer_lists() {
        let bytes = one_segment(&[0u64; 2], 2);
        let msg = Reader::new(&bytes).unwrap();
        let bytes_list = body(ElementSize::Byte, 1, 1);
        assert_eq!(TextList::new(bytes_list, &msg).err(), Some(Error::NotAList));
        assert_eq!(DataList::new(bytes_list, &msg).err(), Some(Error::NotAList));
        assert_eq!(
            AnyPointerList::new(bytes_list, &msg).err(),
            Some(Error::NotAList)
        );
        assert_eq!(ListList::new(bytes_list, &msg).err(), Some(Error::NotAList));
        assert_eq!(
            CapabilityList::new(bytes_list, &msg).err(),
            Some(Error::NotAList)
        );
    }

    #[test]
    fn capability_list_reads_table_indices() {
        // word 0: the list pointer itself; words 1-3: the three elements. A capability
        // element is a plain index word, so nothing else has to be allocated.
        let mut words = [0u64; 4];
        words[0] = super::Pointer::encode(1 << 2 | 1, 3 | (3 << 3));
        words[1] = super::Pointer::capability(5).to_word();
        words[2] = super::Pointer::capability(9).to_word();
        // words[3] stays zero: the canonical "no capability".
        let bytes = one_segment(&words, 4);

        let msg = Reader::new(&bytes).unwrap();
        let list = CapabilityList::new(body(ElementSize::Pointer, 3, 1), &msg).unwrap();
        assert_eq!(list.get(0).unwrap(), 5);
        assert_eq!(list.get(1).unwrap(), 9);
        assert_eq!(list.get(2).unwrap(), 0, "a null element reads as index 0");
        assert_eq!(list.try_get(2).unwrap(), None, "and is absent when asked");
        assert_eq!(list.len(), 3);
        assert_eq!(list.get(3), Err(Error::OutOfBounds));
        assert_eq!(list.try_get(3).unwrap(), None);
    }

    #[test]
    fn bool_list_reads_packed_bits() {
        // word 1: 0x175 = elements T,F,T,F,T,T,T,F; word 2 holds element 8.
        let mut words = [0u64; 3];
        words[0] = super::Pointer::encode(1 << 2 | 1, 9 | (1 << 3));
        words[1] = 0x175;
        words[2] = 1;
        let bytes = one_segment(&words, 3);

        let msg = Reader::new(&bytes).unwrap();
        let list = BoolList::new(body(ElementSize::Bit, 9, 1), &msg).unwrap();
        let expected = [true, false, true, false, true, true, true, false, true];
        assert_eq!(list.len(), 9);
        assert_eq!(list.iter().collect::<Vec<_>>(), expected.to_vec());
        // Out of range reads as the default rather than failing.
        assert!(!list.get(9));
        assert_eq!(list.try_get(9).unwrap(), None);
    }

    #[test]
    fn bool_list_honours_a_wider_stride() {
        // Reading a struct list as booleans: element 0 is bit 0 of word 1, element 1 is
        // bit 0 of word 2. The word below sets *two* bits precisely so the two
        // implementations disagree: ignoring `step_bits` and using the index directly
        // would give [true, true] instead of [true, false]. A first version of this
        // test used `words[1] = 1`, where both readings coincidentally agreed and the
        // mutation went unnoticed.
        let mut words = [0u64; 3];
        words[0] = super::Pointer::encode(1 << 2 | 1, 2 | (4 << 3));
        words[1] = 0b11;
        words[2] = 0;
        let bytes = one_segment(&words, 3);

        let msg = Reader::new(&bytes).unwrap();
        let mut wide = body(ElementSize::InlineComposite, 2, 1);
        wide.step_bits = 64;
        let list = BoolList::new(wide, &msg).unwrap();
        assert_eq!(list.iter().collect::<Vec<_>>(), vec![true, false]);
    }

    #[test]
    fn bool_list_rejects_pointer_elements() {
        let bytes = one_segment(&[0u64; 2], 2);
        let msg = Reader::new(&bytes).unwrap();
        // Pointer elements have no bit to read: their stride is a whole word, so a
        // "yes" here would decode a pointer word's low bit as a boolean.
        assert_eq!(
            BoolList::new(body(ElementSize::Pointer, 1, 1), &msg).err(),
            Some(Error::NotAList)
        );
        // A zero stride would make every element address the same bit.
        let flat = body(ElementSize::Void, 1, 1);
        assert_eq!(BoolList::new(flat, &msg).err(), Some(Error::NotAList));
        // An empty list is valid at any width: nothing is addressable.
        assert!(BoolList::new(body(ElementSize::Byte, 0, 1), &msg).is_ok());
    }

    #[test]
    fn capability_list_reports_a_non_capability_element() {
        // A one-element list whose only slot holds a struct pointer, not an index.
        let mut words = [0u64; 3];
        words[0] = super::Pointer::encode(1 << 2 | 1, 1 | (1 << 3));
        // kind = Struct, offset = 0, one data word, no pointers: a non-null struct
        // pointer. Reading it as an index would silently return 0.
        words[1] = super::Pointer::encode(0, 1);
        let bytes = one_segment(&words, 3);

        let msg = Reader::new(&bytes).unwrap();
        let list = CapabilityList::new(body(ElementSize::Pointer, 1, 1), &msg).unwrap();
        assert_eq!(list.get(0), Err(Error::NotACapability));
        assert_eq!(list.try_get(0), Err(Error::NotACapability));
    }
}
