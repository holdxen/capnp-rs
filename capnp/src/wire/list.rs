//! List resolution: turning a list pointer into a list body description.
//!
//! Cap'n Proto lists come in two wire shapes:
//!
//! * **Primitive / pointer lists** — a run of equally-sized elements. `Void`
//!   elements occupy no space at all, and `Bit` elements are bit-packed.
//! * **Inline-composite lists** — the body starts with a *tag* word that is itself
//!   a struct pointer describing the element layout (`data` words and `pointers`),
//!   followed by tightly packed element bodies.
//!
//! Both can describe structs, which is what makes schema evolution work: a primitive
//! list may later be reinterpreted as a list of structs whose first field is that
//! primitive.
//!
//! ## Amplification guard
//!
//! `Void` lists and lists of zero-sized structs can claim billions of elements while
//! occupying no bytes, so ordinary byte bounds checks do not bound the work a
//! traversal performs. Upstream charges the *declared* element count against the
//! read limiter (`amplified_read`). The equivalent here is a
//! [`crate::message::Budget`] charge, applied by the caller.

use super::element::{
    BITS_PER_WORD, BITS_PER_WORD_U32, BITS_PER_WORD_U64, BYTES_PER_WORD, ElementSize,
    round_bits_up_to_words,
};
use super::pointer::{Kind, Pointer};
use super::resolve;
use crate::error::{Error, Result};
use crate::message::Reader;

/// A resolved list body, described in wire terms.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ListBody {
    /// Segment containing the first element.
    pub segment_id: usize,
    /// Word index of the first element. For inline-composite lists this is the word
    /// *after* the tag.
    pub word_index: usize,
    /// Number of elements as declared by the list pointer.
    pub element_count: usize,
    /// Element size code.
    pub element_size: ElementSize,
    /// Bit stride between elements. For inline-composite lists this is the stride
    /// taken from the tag; for primitive lists it is the element width.
    pub step_bits: u32,
    /// Data-section size of each element, in bits (struct view).
    pub struct_data_bits: u32,
    /// Pointer-section size of each element, in pointers (struct view).
    pub struct_pointer_count: usize,
    /// Pointer-follow depth still allowed below this list.
    ///
    /// Carried by the handle, not by the budget: depth is a property of where in the
    /// message a handle points, so two elements of one list each start at the same
    /// depth. A shared counter would instead charge a thousand-element list a thousand
    /// levels. [`Self::null`] passes it through unchanged, which is what makes an
    /// unset field cost no depth at all.
    pub nesting_limit: i32,
}

impl ListBody {
    /// A list with no elements and no depth left below it.
    ///
    /// Used where a null pointer or an absent field is decoded: both are "no list",
    /// which cannot lead anywhere, so the depth below it is irrelevant.
    #[must_use]
    pub const fn null() -> Self {
        Self {
            segment_id: 0,
            word_index: 0,
            element_count: 0,
            element_size: ElementSize::Void,
            step_bits: 0,
            struct_data_bits: 0,
            struct_pointer_count: 0,
            nesting_limit: 0,
        }
    }

    /// Whether the list declares zero elements.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.element_count == 0
    }

    /// Word index of pointer element `index`, for lists whose elements are words.
    ///
    /// A pointer-valued element occupies a whole word, so its location is
    /// `word_index + index * (step / 64)`. Only meaningful for `Pointer` lists and
    /// inline-composite struct lists with pointer slots; the caller is responsible
    /// for having established that the element actually contains a pointer.
    ///
    /// # Errors
    /// Returns `None` when `index` is out of range or the stride is not word-multiple.
    #[must_use]
    pub fn pointer_element_start(self, index: usize) -> Option<usize> {
        self.struct_element_start(index)
    }

    /// Whether this list's elements contain at least one pointer slot.
    #[must_use]
    pub fn has_pointer_elements(self) -> bool {
        matches!(self.element_size, ElementSize::Pointer) || self.struct_pointer_count > 0
    }

    /// Whether elements this list can be viewed as structs of the given shape, and the
    /// starting word of element `index`.
    ///
    /// Returns `None` when `index` is out of range or when the stride is not a
    /// whole number of words, which only happens for `Bit` lists (not struct-addressable).
    #[must_use]
    pub fn struct_element_start(self, index: usize) -> Option<usize> {
        if index >= self.element_count {
            return None;
        }
        // Struct elements are always word-aligned: inline composite strides are
        // whole words, and primitive struts of 1..8 bytes divide their word.
        let bits = u64::try_from(index)
            .ok()?
            .checked_mul(u64::from(self.step_bits))?;
        if bits % BITS_PER_WORD_U64 != 0 {
            return None;
        }
        let words = usize::try_from(bits / BITS_PER_WORD_U64).ok()?;
        self.word_index.checked_add(words)
    }

    /// Whether elements of this list can be read as structs at all.
    #[must_use]
    pub fn is_struct_addressable(self) -> bool {
        let bits = u32::try_from(BITS_PER_WORD).unwrap_or(u32::MAX);
        self.step_bits.is_multiple_of(bits)
    }

    /// Words occupied by the elements themselves (excluding any tag word).
    #[must_use]
    pub fn body_words(self) -> u64 {
        let elements = u64::try_from(self.element_count).unwrap_or(u64::MAX);
        let bits = u64::from(self.step_bits).saturating_mul(elements);
        round_bits_up_to_words(bits)
    }

    /// [`Self::body_words`] as a `usize`, saturating on targets where the value
    /// cannot be represented. Used for budget charges, where saturating towards a
    /// huge number is the safe direction (it will fail the budget check).
    #[must_use]
    pub fn body_words_usize(self) -> usize {
        usize::try_from(self.body_words()).unwrap_or(usize::MAX)
    }

    /// Whether the element count needs amplification charging because elements
    /// occupy no space (or no *inspectable* space).
    #[must_use]
    pub fn needs_amplification_charge(self) -> bool {
        self.step_bits == 0
    }
}

/// Resolves a list pointer located at (`segment_id`, `word_index`).
///
/// # Errors
/// - [`Error::NotAList`] if the pointer does not describe a list.
/// - [`Error::OutOfBounds`] if the body, including the tag, does not fit in its
///   segment, or if the tag claims more element words than the list provides.
/// - [`Error::NestingLimitExceeded`] if `nesting_limit` has been exhausted.
pub fn as_list(
    msg: &Reader<'_>,
    segment_id: usize,
    word_index: usize,
    nesting_limit: i32,
) -> Result<ListBody> {
    if nesting_limit <= 0 {
        return Err(Error::NestingLimitExceeded);
    }

    // A null pointer is "this field was never set", which for a list means an empty
    // one — not a malformed message. The reference implementation writes exactly this,
    // and rejecting it would turn a valid payload into an error. `follow` does not
    // special-case null because it also serves structs, where null means an empty
    // struct body; the list reader has to check first.
    if Pointer::decode(msg.word(segment_id, word_index)?).is_null() {
        return Ok(ListBody {
            segment_id,
            word_index,
            element_count: 0,
            element_size: ElementSize::Void,
            step_bits: 0,
            struct_data_bits: 0,
            struct_pointer_count: 0,
            // A null pointer is an empty list, and nothing below it can be followed:
            // the depth is passed through rather than consumed.
            nesting_limit,
        });
    }

    let target = resolve::follow(msg, segment_id, word_index)?;
    let describing = Pointer::decode(msg.word(target.tag_segment_id, target.tag_word_index)?);
    if describing.kind() != Kind::List {
        return Err(Error::NotAList);
    }

    let element_size = describing.list_element_size();
    let element_count_u64 = describing.list_element_count();
    let element_count = usize::try_from(element_count_u64).map_err(|_| Error::OutOfBounds)?;

    if element_size == ElementSize::InlineComposite {
        // The list pointer's count is a *word* count covering the element bodies; the
        // tag is one extra word at the body start.
        let word_count = element_count;
        let words_total = word_count.checked_add(1).ok_or(Error::OutOfBounds)?;
        ensure_words(msg, target.segment_id, target.word_index, words_total)?;

        let tag = Pointer::decode(msg.word(target.segment_id, target.word_index)?);
        if tag.kind() != Kind::Struct {
            return Err(Error::NotAList);
        }
        let stride_words = tag.struct_word_size();
        let stride_u64 = u64::try_from(stride_words)
            .ok()
            .and_then(|w| w.checked_mul(BITS_PER_WORD_U64))
            .ok_or(Error::OutOfBounds)?;
        let stride = u32::try_from(stride_u64).map_err(|_| Error::OutOfBounds)?;

        // The tag carries the real element count, in the low half's offset field.
        // Using the list pointer's count here would report words as elements and make
        // every struct list look the wrong length.
        let element_count = usize::try_from(tag.inline_composite_element_count())
            .map_err(|_| Error::OutOfBounds)?;

        // Elements times stride must not exceed the declared word count. This is what
        // rejects a 2^29-word claim that no segment could back.
        let used_words = stride_words
            .checked_mul(element_count)
            .ok_or(Error::OutOfBounds)?;
        if used_words > word_count {
            return Err(Error::OutOfBounds);
        }

        Ok(ListBody {
            segment_id: target.segment_id,
            word_index: target.word_index + 1, // past the tag
            element_count,
            element_size,
            step_bits: stride,
            struct_data_bits: u32::try_from(tag.struct_data_words())
                .map_err(|_| Error::OutOfBounds)?
                .saturating_mul(BITS_PER_WORD_U32),
            struct_pointer_count: tag.struct_pointer_count(),
            // The handle has followed the list pointer, so its elements start one
            // level down. Every element of the list shares that same depth.
            nesting_limit: nesting_limit - 1,
        })
    } else {
        let words = resolve::list_body_words(describing)?;
        ensure_words(msg, target.segment_id, target.word_index, words)?;
        let step = element_size.data_bits();
        Ok(ListBody {
            segment_id: target.segment_id,
            word_index: target.word_index,
            element_count,
            element_size,
            step_bits: step,
            // A primitive list viewed as structs puts all its data first, no pointers.
            struct_data_bits: step,
            struct_pointer_count: 0,
            nesting_limit: nesting_limit - 1,
        })
    }
}

fn ensure_words(msg: &Reader<'_>, segment_id: usize, start: usize, words: usize) -> Result<()> {
    let total = msg.segment(segment_id)?.len() / BYTES_PER_WORD;
    let end = start.checked_add(words).ok_or(Error::OutOfBounds)?;
    if end > total {
        return Err(Error::OutOfBounds);
    }
    Ok(())
}

/// Reads element `index` of a byte-sized list as a byte.
///
/// # Errors
/// - [`Error::NotAList`] when the element size is not `Byte`.
/// - [`Error::OutOfBounds`] when the index is out of range or the byte falls outside
///   its segment.
pub fn get_u8(list: ListBody, index: usize, msg: &Reader<'_>) -> Result<u8> {
    if list.element_size != ElementSize::Byte {
        return Err(Error::NotAList);
    }
    if index >= list.element_count {
        return Err(Error::OutOfBounds);
    }
    let start = list
        .word_index
        .checked_mul(BYTES_PER_WORD)
        .ok_or(Error::OutOfBounds)?;
    msg.segment(list.segment_id)?
        .get(start.checked_add(index).ok_or(Error::OutOfBounds)?)
        .copied()
        .ok_or(Error::OutOfBounds)
}

/// Reads element `index` of a primitive list as its little-endian bytes.
///
/// Returning the bytes rather than a typed value lets one helper serve every width:
/// the caller knows its element type and converts, while the addressing rule — element
/// `index` sits at `index * step_bits` from the body start — lives in one place.
///
/// # Errors
/// - [`Error::NotAList`] when the elements are pointers or inline-composite structs,
///   which have no primitive byte representation.
/// - [`Error::OutOfBounds`] when the index is out of range or the element leaves its
///   segment.
pub fn element_bytes<'a>(list: ListBody, index: usize, msg: &Reader<'a>) -> Result<&'a [u8]> {
    if !matches!(
        list.element_size,
        ElementSize::Bit
            | ElementSize::Byte
            | ElementSize::TwoBytes
            | ElementSize::FourBytes
            | ElementSize::EightBytes
            | ElementSize::Void
    ) {
        return Err(Error::NotAList);
    }
    if index >= list.element_count {
        return Err(Error::OutOfBounds);
    }
    let width_bits = u64::from(list.step_bits);
    let offset_bits = width_bits
        .checked_mul(u64::try_from(index).map_err(|_| Error::OutOfBounds)?)
        .ok_or(Error::OutOfBounds)?;
    // A sub-byte element (a `Bit`) has no byte slice; the caller indexes bits itself.
    if width_bits < 8 || offset_bits % 8 != 0 {
        return Err(Error::NotAList);
    }
    let byte_offset = usize::try_from(offset_bits / 8).map_err(|_| Error::OutOfBounds)?;
    let width = usize::try_from(width_bits / 8).map_err(|_| Error::OutOfBounds)?;
    let start = list
        .word_index
        .checked_mul(BYTES_PER_WORD)
        .and_then(|w| w.checked_add(byte_offset))
        .ok_or(Error::OutOfBounds)?;
    let end = start.checked_add(width).ok_or(Error::OutOfBounds)?;
    msg.segment(list.segment_id)?
        .get(start..end)
        .ok_or(Error::OutOfBounds)
}

/// Returns the whole byte tail of a byte-sized list, for text/data access.
///
/// The returned slice borrows the *segment bytes*, not the `Reader`, so it lives as
/// long as the message data itself (upstream's `ListReader::into_raw_bytes` has the
/// same lifetime behaviour).
///
/// # Errors
/// - [`Error::NotAList`] when the element size is not `Byte`.
/// - [`Error::OutOfBounds`] when the bytes fall outside their segment.
pub fn as_byte_slice<'a>(list: ListBody, msg: &Reader<'a>) -> Result<&'a [u8]> {
    if list.element_size != ElementSize::Byte {
        return Err(Error::NotAList);
    }
    let start = list
        .word_index
        .checked_mul(BYTES_PER_WORD)
        .ok_or(Error::OutOfBounds)?;
    let end = start
        .checked_add(list.element_count)
        .ok_or(Error::OutOfBounds)?;
    msg.segment(list.segment_id)?
        .get(start..end)
        .ok_or(Error::OutOfBounds)
}

/// Element size expected by a caller, used to reject incompatible reinterpretation.
///
/// Mirrors upstream's `expected_element_size` matching in `read_list_pointer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expected {
    /// Any element size is acceptable.
    Any,
    /// Exactly this element size is required.
    Exact(ElementSize),
}

/// Checks that a resolved list can be viewed with the expected element size.
///
/// Primitive lists may be *upgraded* to struct lists, so the check is asymmetric:
/// a struct list is accepted when it has enough data/pointer words to hold the
/// expected primitive, while a primitive list cannot satisfy a struct expectation
/// with more fields than it has.
///
/// # Errors
/// Returns [`Error::NotAList`] when the layout is incompatible.
pub fn check_expected(list: ListBody, expected: Expected) -> Result<()> {
    let Expected::Exact(expected_size) = expected else {
        return Ok(());
    };
    if list.element_size == expected_size {
        return Ok(());
    }

    // Inline composite lists are struct lists: a primitive expectation is satisfied
    // when the struct has at least that much data (upstream makes the same allowance).
    if list.element_size == ElementSize::InlineComposite {
        return match expected_size {
            ElementSize::Void => Ok(()),
            ElementSize::Bit => Err(Error::NotAList),
            ElementSize::Pointer => {
                if list.struct_pointer_count == 0 {
                    Err(Error::NotAList)
                } else {
                    Ok(())
                }
            }
            other => {
                if list.struct_data_bits < other.data_bits() {
                    Err(Error::NotAList)
                } else {
                    Ok(())
                }
            }
        };
    }

    // A primitive list satisfies a struct expectation only if it carries enough
    // bits/pointers to hold the requested field.
    if expected_size == ElementSize::InlineComposite {
        return Ok(());
    }

    if expected_size.data_bits() > list.step_bits {
        return Err(Error::NotAList);
    }
    Ok(())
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

    #[test]
    fn primitive_byte_list() {
        // root: list, offset 0, byte elements, 5 elements -> body at word 1
        let bytes = one_segment(&[Pointer::encode(1, 2 | (5 << 3)), 0], 2);
        let msg = Reader::new(&bytes).unwrap();
        let list = as_list(&msg, 0, 0, 64).unwrap();
        assert_eq!(list.element_size, ElementSize::Byte);
        assert_eq!(list.element_count, 5);
        assert_eq!(list.word_index, 1);
        assert_eq!(list.step_bits, 8);
    }

    #[test]
    fn inline_composite_list_uses_tag_stride() {
        // root: inline composite, word count 2 (two 1-word elements) -> body at word 1
        // word 1: tag: 2 elements, data 1 word, 0 pointers
        // word 2-3: element bodies
        let bytes = one_segment(
            &[
                Pointer::encode(1, 7 | (2 << 3)), // inline composite, 2 words
                Pointer::encode(2 << 2, 1),       // tag: 2 elements, data 1 word
                0,
                0,
            ],
            4,
        );
        let msg = Reader::new(&bytes).unwrap();
        let list = as_list(&msg, 0, 0, 64).unwrap();
        assert_eq!(list.element_size, ElementSize::InlineComposite);
        assert_eq!(list.element_count, 2);
        assert_eq!(list.word_index, 2, "elements begin after the tag");
        assert_eq!(list.step_bits, 64, "stride comes from the tag");
        assert_eq!(list.struct_data_bits, 64);
        assert_eq!(list.struct_pointer_count, 0);
    }

    /// The list pointer's count is a *word* count; the tag's count is the *element*
    /// count. When those differ, reading the tag from the wrong field is visible.
    ///
    /// This is the test that would have caught the bug where `as_list` used the
    /// pointer's word count as the element count: with 2 elements of 2 words each the
    /// word count (4) and element count (2) differ, so the two are distinguishable.
    #[test]
    fn element_count_comes_from_tag_not_word_count() {
        // word 0: inline composite list, 4 words of elements (tag at word 1)
        // word 1: tag: 2 elements, 2 data words each => 4 element words total
        // words 2..6: the four element data words
        let mut words = [0u64; 7];
        words[0] = Pointer::encode(1, 7 | (4 << 3));
        words[1] = Pointer::encode(2 << 2, 2);
        words[2] = 11;
        words[3] = 12;
        words[4] = 21;
        words[5] = 22;
        let bytes = one_segment(&words, 7);

        let msg = Reader::new(&bytes).unwrap();
        let list = as_list(&msg, 0, 0, 64).unwrap();
        assert_eq!(
            list.element_count, 2,
            "element count must come from the tag"
        );
        assert_eq!(list.step_bits, 128, "two words per element");
        assert_eq!(list.struct_data_bits, 128);
        assert_eq!(list.word_index, 2, "elements begin after the tag");

        // Element 1 must start two words after element 0.
        assert_eq!(list.struct_element_start(0), Some(2));
        assert_eq!(list.struct_element_start(1), Some(4));
        assert_eq!(list.struct_element_start(2), None);
    }

    #[test]
    fn inline_composite_rejects_stride_overrun() {
        // List claims 1 word of elements, but the tag says 5 elements of 2 words.
        let bytes = one_segment(
            &[
                Pointer::encode(1, 7 | (1 << 3)),
                Pointer::encode(5 << 2, 2), // 5 elements, 2 data words
            ],
            2,
        );
        let msg = Reader::new(&bytes).unwrap();
        assert_eq!(as_list(&msg, 0, 0, 64).unwrap_err(), Error::OutOfBounds);
    }

    #[test]
    fn void_list_is_flagged_for_amplification() {
        // Root: void list. Element size code 0 lives in the low 3 bits, and the
        // element count occupies bits 3..32, so a maximal count is (2^29 - 1).
        let huge_count: u32 = (1 << 29) - 1;
        let upper = huge_count << 3; // size code is 0 (Void) in the low three bits
        let bytes = one_segment(&[Pointer::encode(1, upper), 0], 2);
        let msg = Reader::new(&bytes).unwrap();
        let list = as_list(&msg, 0, 0, 64).unwrap();
        assert_eq!(list.element_size, ElementSize::Void);
        assert_eq!(list.element_count, huge_count as usize);
        assert_eq!(list.step_bits, 0);
        assert!(list.needs_amplification_charge());
    }

    #[test]
    fn nesting_limit_is_enforced() {
        let bytes = one_segment(&[Pointer::encode(1, 2 | (5 << 3)), 0], 2);
        let msg = Reader::new(&bytes).unwrap();
        assert_eq!(
            as_list(&msg, 0, 0, 0).unwrap_err(),
            Error::NestingLimitExceeded
        );
    }

    #[test]
    fn rejects_non_list_pointer() {
        let bytes = one_segment(&[Pointer::encode(0, 1)], 2);
        let msg = Reader::new(&bytes).unwrap();
        assert_eq!(as_list(&msg, 0, 0, 64).unwrap_err(), Error::NotAList);
    }

    #[test]
    fn struct_elements_are_word_addressable() {
        let bytes = one_segment(
            &[
                Pointer::encode(1, 7 | (2 << 3)),
                Pointer::encode(8, 1),
                0,
                0,
            ],
            4,
        );
        let msg = Reader::new(&bytes).unwrap();
        let list = as_list(&msg, 0, 0, 64).unwrap();
        assert_eq!(list.struct_element_start(0), Some(2));
        assert_eq!(list.struct_element_start(1), Some(3));
        assert_eq!(list.struct_element_start(2), None);
        assert!(list.is_struct_addressable());
    }
}
