//! Typed access to primitive lists (decision D4).
//!
//! Two access styles, chosen by element width:
//!
//! * `u8`/`i8` — [`Reader::as_bytes`] lends a zero-copy `&[u8]` straight out of the
//!   segment. No alignment question arises because the wire element *is* a byte.
//! * everything wider — [`Reader::get`] / [`Reader::iter`] decode element by element
//!   with `from_le_bytes`. A pointer cast `&[u8] -> &[u16]` would require asserting
//!   alignment, which safe Rust cannot express, so the reinterpretation is dropped in
//!   exchange for `unsafe`-free code that also works on unaligned buffers.

use super::element::{BYTES_PER_WORD, ElementSize};
use super::list::ListBody;
use super::primitive::Primitive;
use crate::error::{Error, Result};
use crate::message::Reader as MessageReader;

/// A primitive list whose elements are read as raw bytes.
///
/// This is the untyped counterpart of [`Reader`]: the caller decodes each element at the
/// width the schema declared, which is what lets one type cover integers, floats and
/// `Void`. It carries the message the body lies in, so a list that came from a generated
/// *default* can be read without knowing which message it belongs to.
#[derive(Clone, Copy, Debug)]
pub struct PrimitiveList<'a> {
    body: ListBody,
    msg: &'a MessageReader<'a>,
}

impl<'a> PrimitiveList<'a> {
    /// Wraps a resolved body and the message it lives in.
    #[must_use]
    pub const fn new(body: ListBody, msg: &'a MessageReader<'a>) -> Self {
        Self { body, msg }
    }

    /// The resolved body, for a caller that needs the wire shape.
    #[must_use]
    pub const fn body(&self) -> ListBody {
        self.body
    }

    /// The message the elements live in.
    #[must_use]
    pub const fn message(&self) -> &'a MessageReader<'a> {
        self.msg
    }

    /// Number of elements.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.body.element_count
    }

    /// Whether the list is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.body.element_count == 0
    }

    /// The element size code, as the wire declared it.
    #[must_use]
    pub const fn element_size(&self) -> ElementSize {
        self.body.element_size
    }

    /// Raw little-endian bytes of element `index`.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the index is out of range or the body was malformed.
    pub fn element_bytes(&self, index: usize) -> Result<&'a [u8]> {
        super::list::element_bytes(self.body, index, self.msg)
    }
}

/// A validated view of a primitive list.
#[derive(Clone, Copy, Debug)]
pub struct Reader<'l, 'a, T: Primitive> {
    list: ListBody,
    msg: &'l MessageReader<'a>,
    marker: core::marker::PhantomData<T>,
}

impl<'l, 'a, T: Primitive> Reader<'l, 'a, T> {
    /// Validates that `list` really holds elements of type `T`.
    ///
    /// Struct lists may be reinterpreted as primitive lists when their first field
    /// matches, which is Cap'n Proto's schema-evolution rule.
    ///
    /// # Errors
    /// Returns [`Error::NotAList`] when the element layout is incompatible.
    pub fn new(list: ListBody, msg: &'l MessageReader<'a>) -> Result<Self> {
        superset_check(list, T::ELEMENT_SIZE)?;
        Ok(Self {
            list,
            msg,
            marker: core::marker::PhantomData,
        })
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

    /// Decodes element `index`.
    ///
    /// Returns zero for out-of-range indices, matching the read-side convention that
    /// absent data reads as a default rather than failing.
    #[must_use]
    pub fn get(&self, index: usize) -> T
    where
        T: Default,
    {
        self.try_get(index).unwrap_or_default()
    }

    /// Decodes element `index`, or `None` when out of range.
    #[must_use]
    pub fn try_get(&self, index: usize) -> Option<T> {
        self.raw_element(index)
            .and_then(|bytes| T::decode_le(bytes))
    }

    /// Raw little-endian bytes of element `index`.
    fn raw_element(&self, index: usize) -> Option<&'l [u8]> {
        // The index must lie inside the declared element count. Without this check,
        // words following the list body would decode as if they were elements.
        if index >= self.list.element_count {
            return None;
        }
        let width = usize::try_from(T::ELEMENT_SIZE.data_bits() / 8).ok()?;
        let byte_offset = index.checked_mul(width)?;
        let start = self
            .list
            .word_index
            .checked_mul(BYTES_PER_WORD)?
            .checked_add(byte_offset)?;
        self.msg
            .segment(self.list.segment_id)
            .ok()?
            .get(start..start.checked_add(width)?)
    }

    /// Iterates over elements, decoding each.
    pub fn iter(&self) -> impl Iterator<Item = T> + '_
    where
        T: Default,
    {
        (0..self.len()).map(move |i| self.get(i))
    }
}

impl<'a> Reader<'_, 'a, u8> {
    /// Zero-copy view of a byte list.
    ///
    /// This is the one case where the wire representation and the Rust type coincide,
    /// so no alignment assertion or per-element decode is needed.
    ///
    /// # Errors
    /// Returns [`Error::OutOfBounds`] when the bytes fall outside their segment.
    pub fn as_bytes(&self) -> Result<&'a [u8]> {
        super::list::as_byte_slice(self.list, self.msg)
    }
}

impl<'a> Reader<'_, 'a, i8> {
    /// Zero-copy view of a signed byte list, as raw bytes.
    ///
    /// # Errors
    /// Returns [`Error::OutOfBounds`] when the bytes fall outside their segment.
    pub fn as_bytes(&self) -> Result<&'a [u8]> {
        super::list::as_byte_slice(self.list, self.msg)
    }
}

/// Verifies that `actual` can be read as elements of size `expected`.
///
/// A list always satisfies a `Void` expectation and never satisfies a `Bit`
/// expectation unless it *is* a bit list. Wider primitive layouts may satisfy
/// smaller expectations (reading the low bytes of a struct element).
fn superset_check(actual: ListBody, expected: ElementSize) -> Result<()> {
    use ElementSize::{Bit, InlineComposite, Pointer, Void};
    if expected == Void {
        return Ok(());
    }
    if actual.element_size == expected {
        return Ok(());
    }
    match expected {
        // Neither arm below can be reached today: every `Primitive` implementation
        // declares one of Byte / TwoBytes / FourBytes / EightBytes, so `expected` is
        // never Bit or Pointer. They are kept because `superset_check` is reached from
        // the public `Reader::new`, and adding `bool: Primitive` (the obvious next one)
        // would make the Bit arm live. A mutation sweep reports both as uncaught for
        // exactly this reason — they are unreachable, not untested.
        //
        // Bits are packed differently from anything else; no reinterpretation.
        Bit => Err(Error::NotAList),
        Pointer => {
            if actual.element_size == InlineComposite && actual.struct_pointer_count > 0 {
                Ok(())
            } else {
                Err(Error::NotAList)
            }
        }
        _ => {
            let available = if actual.element_size == InlineComposite {
                actual.struct_data_bits
            } else {
                actual.step_bits
            };
            if available >= expected.data_bits() {
                Ok(())
            } else {
                Err(Error::NotAList)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{ElementSize, ListBody, Pointer};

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

    /// Builds a byte list of three elements: 1, 2, 3.
    fn byte_list_message() -> Vec<u8> {
        // Pointer at word 0, offset 1 => body at word 2.
        let ptr = Pointer::encode(1 << 2 | 1, 2 | (3 << 3)); // Byte, 3 elements
        one_segment(
            &[ptr, 0u64, u64::from_le_bytes([1, 2, 3, 0, 0, 0, 0, 0])],
            3,
        )
    }

    #[test]
    fn byte_list_is_zero_copy() {
        let bytes = byte_list_message();
        let msg = crate::message::Reader::new(&bytes).unwrap();
        let list = ListBody {
            segment_id: 0,
            word_index: 2,
            element_count: 3,
            element_size: ElementSize::Byte,
            step_bits: 8,
            struct_data_bits: 8,
            struct_pointer_count: 0,
            nesting_limit: i32::MAX,
        };
        let r: Reader<'_, '_, u8> = Reader::new(list, &msg).unwrap();
        assert_eq!(r.len(), 3);
        assert_eq!(r.get(0), 1);
        assert_eq!(r.get(1), 2);
        assert_eq!(r.get(2), 3);
        let raw = r.as_bytes().unwrap();
        assert_eq!(raw, &[1, 2, 3]);
    }

    #[test]
    fn u16_list_decodes_elementwise() {
        // Two u16 elements: 0x1234, 0x5678. Pointer at word 0, offset 1 => body word 2.
        let ptr = Pointer::encode(1 << 2 | 1, 3 | (2 << 3)); // TwoBytes, 2 elements
        let bytes = one_segment(&[ptr, 0u64, 0x5678_1234u64], 3);
        let msg = crate::message::Reader::new(&bytes).unwrap();
        let list = ListBody {
            segment_id: 0,
            word_index: 2,
            element_count: 2,
            element_size: ElementSize::TwoBytes,
            step_bits: 16,
            struct_data_bits: 16,
            struct_pointer_count: 0,
            nesting_limit: i32::MAX,
        };
        let r: Reader<'_, '_, u16> = Reader::new(list, &msg).unwrap();
        assert_eq!(r.try_get(0), Some(0x1234));
        assert_eq!(r.try_get(1), Some(0x5678));
        assert_eq!(r.try_get(2), None);
    }

    #[test]
    fn out_of_range_reads_as_default() {
        let bytes = byte_list_message();
        let msg = crate::message::Reader::new(&bytes).unwrap();
        let list = ListBody {
            segment_id: 0,
            word_index: 2,
            element_count: 3,
            element_size: ElementSize::Byte,
            step_bits: 8,
            struct_data_bits: 8,
            struct_pointer_count: 0,
            nesting_limit: i32::MAX,
        };
        let r: Reader<'_, '_, u8> = Reader::new(list, &msg).unwrap();
        assert_eq!(r.get(99), 0);
    }

    #[test]
    fn mismatched_width_is_rejected() {
        // A two-byte list cannot be read as u32 elements.
        let bytes = byte_list_message();
        let msg = crate::message::Reader::new(&bytes).unwrap();
        let list = ListBody {
            segment_id: 0,
            word_index: 2,
            element_count: 3,
            element_size: ElementSize::Byte,
            step_bits: 8,
            struct_data_bits: 8,
            struct_pointer_count: 0,
            nesting_limit: i32::MAX,
        };
        let r: Result<Reader<'_, '_, u32>> = Reader::new(list, &msg);
        assert_eq!(r.err(), Some(Error::NotAList));
    }

    #[test]
    fn a_bit_list_does_not_satisfy_a_byte_expectation() {
        // Note: this exercises the width comparison, not `superset_check`'s `Bit` arm —
        // no `Primitive` type declares `ElementSize::Bit`, so that arm cannot be reached.
        // The name says what it observes instead of implying coverage it does not have.
        let bytes = byte_list_message();
        let msg = crate::message::Reader::new(&bytes).unwrap();
        let list = ListBody {
            segment_id: 0,
            word_index: 2,
            element_count: 3,
            element_size: ElementSize::Bit,
            step_bits: 1,
            struct_data_bits: 1,
            struct_pointer_count: 0,
            nesting_limit: i32::MAX,
        };
        let r: Result<Reader<'_, '_, u8>> = Reader::new(list, &msg);
        assert_eq!(r.err(), Some(Error::NotAList));
    }
}
