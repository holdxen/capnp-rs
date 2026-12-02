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
        )
    }
}
