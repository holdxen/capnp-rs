//! Typed struct-list view.
//!
//! A struct list is an inline-composite list: a tag word describes the element
//! layout, then elements are packed at that stride. This wrapper pairs the resolved
//! [`ListBody`] with the message so element access can hand back a [`StructReader`]
//! directly, instead of making every caller re-derive the element shape.

use crate::error::{Error, Result};
use crate::message::{Budget, Reader, StructReader};
use crate::wire::{BITS_PER_WORD_U64, ElementSize, ListBody};

/// A list of structs.
#[derive(Clone, Copy, Debug)]
pub struct StructList<'m, 'a> {
    list: ListBody,
    msg: &'m Reader<'a>,
}

impl<'m, 'a> StructList<'m, 'a> {
    /// Validates that `list` has an inline-composite layout.
    ///
    /// # Errors
    /// Returns [`Error::NotAList`] when the list carries primitive elements.
    pub fn new(list: ListBody, msg: &'m Reader<'a>) -> Result<Self> {
        if list.element_size != ElementSize::InlineComposite {
            return Err(Error::NotAList);
        }
        // A struct element's data section must be a whole number of words; a tag that
        // says otherwise cannot describe a readable element.
        let bits_per_word = u32::try_from(BITS_PER_WORD_U64).map_err(|_| Error::OutOfBounds)?;
        if !list.struct_data_bits.is_multiple_of(bits_per_word) {
            return Err(Error::NotAStruct);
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

    /// Data words per element.
    #[must_use]
    pub fn element_data_words(&self) -> usize {
        usize::try_from(self.list.struct_data_bits / u32::try_from(BITS_PER_WORD_U64).unwrap_or(64))
            .unwrap_or(0)
    }

    /// Pointer slots per element.
    #[must_use]
    pub const fn element_pointer_count(&self) -> usize {
        self.list.struct_pointer_count
    }

    /// Element `index`.
    ///
    /// # Errors
    /// - [`Error::OutOfBounds`] when the index is out of range.
    /// - [`Error::LimitExceeded`] when the element does not fit in the budget.
    pub fn get(&self, index: usize, budget: &mut Budget) -> Result<StructReader<'m, 'a>> {
        let Some(start) = self.list.struct_element_start(index) else {
            return Err(Error::OutOfBounds);
        };
        let data_words = self.element_data_words();
        let pointer_count = self.list.struct_pointer_count;
        budget.charge(data_words + pointer_count)?;
        StructReader::from_body(
            self.msg,
            crate::wire::StructBody {
                segment_id: self.list.segment_id,
                word_index: start,
                data_words,
                pointer_count,
            },
            // An element is not a further pointer follow: the depth is the list's.
            self.list.nesting_limit,
        )
    }
}

#[cfg(test)]
mod tests {
    //! Direct tests for the struct-list view.
    //!
    //! Every other path to this type goes through generated code, which means a change
    //! here is only observed as "the field reads back differently" — and the mutation
    //! sweep showed all four of its behavioral rules were uncaught. These tests name
    //! each rule instead.
    use super::*;
    use crate::message::Reader;
    use crate::wire::BITS_PER_WORD_U32;

    /// A one-segment message of `words` zero words.
    fn message(words: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; 8 * (words + 1)];
        bytes[0..4].copy_from_slice(&0u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&u32::try_from(words).unwrap().to_le_bytes());
        bytes
    }

    fn body(data_bits: u32, pointer_count: usize, count: usize, word: usize) -> ListBody {
        ListBody {
            segment_id: 0,
            word_index: word,
            element_count: count,
            element_size: ElementSize::InlineComposite,
            step_bits: data_bits
                .wrapping_add(u32::try_from(pointer_count).unwrap_or(0) * BITS_PER_WORD_U32),
            struct_data_bits: data_bits,
            struct_pointer_count: pointer_count,
            nesting_limit: i32::MAX,
        }
    }

    #[test]
    fn a_primitive_list_is_rejected() {
        let bytes = message(4);
        let msg = Reader::new(&bytes).unwrap();
        let primitive = ListBody {
            element_size: ElementSize::FourBytes,
            ..body(64, 0, 1, 1)
        };
        assert_eq!(
            StructList::new(primitive, &msg).err(),
            Some(Error::NotAList),
            "reading a u32 list as structs would invent a layout"
        );
    }

    #[test]
    fn a_data_section_that_is_not_whole_words_is_rejected() {
        let bytes = message(4);
        let msg = Reader::new(&bytes).unwrap();
        // 32 bits is four bytes: a struct element must be a whole number of words.
        assert_eq!(
            StructList::new(body(32, 0, 1, 1), &msg).err(),
            Some(Error::NotAStruct)
        );
        assert!(
            StructList::new(body(64, 0, 1, 1), &msg).is_ok(),
            "one word is fine"
        );
    }

    #[test]
    fn element_shapes_are_reported() {
        let bytes = message(6);
        let msg = Reader::new(&bytes).unwrap();
        let list = StructList::new(body(128, 2, 3, 1), &msg).unwrap();
        assert_eq!(list.len(), 3);
        assert!(!list.is_empty());
        assert_eq!(list.element_data_words(), 2, "128 bits is two words");
        assert_eq!(list.element_pointer_count(), 2);
    }

    #[test]
    fn reading_an_element_charges_its_shape() {
        let bytes = message(6);
        let msg = Reader::new(&bytes).unwrap();
        let list = StructList::new(body(128, 2, 3, 1), &msg).unwrap();
        // 2 data words + 2 pointers = 4 words per element.
        let mut budget = Budget::new(16);
        list.get(0, &mut budget).unwrap();
        assert_eq!(budget.remaining(), 12, "one element charged four words");

        let mut budget = Budget::new(4);
        list.get(0, &mut budget).unwrap();
        assert_eq!(budget.remaining(), 0);

        let mut budget = Budget::new(3);
        assert_eq!(
            list.get(0, &mut budget).unwrap_err(),
            Error::LimitExceeded,
            "an element that does not fit must be refused"
        );
    }

    #[test]
    fn reading_past_the_end_is_out_of_bounds() {
        let bytes = message(6);
        let msg = Reader::new(&bytes).unwrap();
        let list = StructList::new(body(64, 0, 2, 1), &msg).unwrap();
        let mut budget = Budget::new(64);
        assert!(list.get(1, &mut budget).is_ok(), "element 1 exists");
        assert_eq!(
            list.get(2, &mut budget).unwrap_err(),
            Error::OutOfBounds,
            "element 2 is past the declared count"
        );
    }
}
