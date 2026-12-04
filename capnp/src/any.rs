//! Untyped `AnyPointer` views.
//!
//! Cap'n Proto messages can carry a pointer whose target type the schema does not name
//! (`AnyPointer`, and the `AnyStruct` / `AnyList` reinterpretations of one). The typed
//! handles cannot express that, because they carry a shape known at compile time; this
//! module adds viewers that decide the shape at read time.
//!
//! Reading never allocates and stays `Send + Sync`: an [`AnyPointer`] is a borrowed
//! message plus a word location, and every follow takes the caller's `&mut Budget` the
//! same way a typed reader does. Writing goes through [`crate::message::StructBuilder`]
//! (`set_any_pointer` / `init_struct` / `init_list`), which is why this module is
//! allocation-free even though the crate as a whole builds messages only with `alloc`.

use crate::error::{Error, Result};
use crate::message::{Budget, Reader, StructReader};
use crate::wire::{self, ElementSize, ListBody, StructList};

/// A borrowed pointer whose target shape is decided at read time.
///
/// A null `AnyPointer` (an absent field, or a slot the writer never set) is a first-class
/// value: it reads as an empty struct / empty list, matching how every other accessor
/// treats a null pointer as the field's default.
#[derive(Clone, Copy, Debug)]
pub struct AnyPointer<'m, 'a> {
    msg: &'m Reader<'a>,
    /// `(segment_id, word_index)` of the pointer word, or `None` for a null pointer.
    location: Option<(usize, usize)>,
}

impl<'m, 'a> AnyPointer<'m, 'a> {
    /// Wraps a pointer location. `None` denotes a null pointer.
    pub(crate) const fn new(msg: &'m Reader<'a>, location: Option<(usize, usize)>) -> Self {
        Self { msg, location }
    }

    /// The pointer's location, or `None` when it is null.
    #[must_use]
    pub const fn words(&self) -> Option<(usize, usize)> {
        self.location
    }

    /// The message the pointer lives in.
    #[must_use]
    pub const fn message(&self) -> &'m Reader<'a> {
        self.msg
    }

    /// Whether the pointer is null (the field was never set).
    #[must_use]
    pub const fn is_null(&self) -> bool {
        self.location.is_none()
    }

    /// Reads the pointer as a struct, whatever the schema called it.
    ///
    /// A null pointer reads as the default empty struct.
    ///
    /// # Errors
    /// - [`Error::NotAStruct`] when the pointer names a list.
    /// - Resolution and limit errors from following the pointer.
    pub fn as_struct(&self, budget: &mut Budget) -> Result<StructReader<'m, 'a>> {
        match self.location {
            Some((segment_id, word_index)) => {
                StructReader::from_pointer(self.msg, budget, segment_id, word_index)
            }
            None => Ok(StructReader::null(self.msg)),
        }
    }

    /// Reads the pointer as a list of unknown element type.
    ///
    /// A null pointer reads as an empty list.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when the pointer names a struct.
    /// - Resolution and limit errors.
    pub fn as_list(&self, budget: &mut Budget) -> Result<AnyList<'m, 'a>> {
        let Some((segment_id, word_index)) = self.location else {
            return Ok(AnyList {
                list: empty_list(),
                msg: self.msg,
            });
        };
        budget.descend()?;
        let list = wire::as_list(self.msg, segment_id, word_index, budget.nesting_limit())?;
        StructReader::charge_for_list(list, budget)?;
        Ok(AnyList {
            list,
            msg: self.msg,
        })
    }
}

/// A list whose element type is decided at read time.
///
/// A struct-element list can hand back an [`StructReader`] per element; a
/// pointer-element list can hand back an [`AnyPointer`] per element. Primitive lists
/// expose their size and element size but have no typed iterator here — a caller that
/// knows the element type should use the typed list accessors instead.
#[derive(Clone, Copy, Debug)]
pub struct AnyList<'m, 'a> {
    list: ListBody,
    msg: &'m Reader<'a>,
}

impl<'m, 'a> AnyList<'m, 'a> {
    /// The resolved list body, for a typed view that needs the raw shape.
    #[must_use]
    pub const fn list_body(&self) -> ListBody {
        self.list
    }

    /// The message the elements live in.
    ///
    /// A typed view built from this list must be given *this* message, not the message
    /// that held the pointer: a default object lives in its own `static` segment.
    #[must_use]
    pub const fn message(&self) -> &'m Reader<'a> {
        self.msg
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

    /// The element size code, as the wire declared it.
    #[must_use]
    pub const fn element_size(&self) -> ElementSize {
        self.list.element_size
    }

    /// Whether the elements are structs (`InlineComposite`).
    #[must_use]
    pub const fn is_struct_list(&self) -> bool {
        matches!(self.list.element_size, ElementSize::InlineComposite)
    }

    /// Whether the elements are pointers, so [`Self::get_pointer`] applies.
    #[must_use]
    pub const fn is_pointer_list(&self) -> bool {
        matches!(self.list.element_size, ElementSize::Pointer)
    }

    /// Reads element `index` as a struct.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when this is not a struct list.
    /// - [`Error::OutOfBounds`] when `index` is out of range.
    /// - Limit errors when the element does not fit the budget.
    pub fn get_struct(&self, index: usize, budget: &mut Budget) -> Result<StructReader<'m, 'a>> {
        StructList::new(self.list, self.msg)?.get(index, budget)
    }

    /// Reads element `index` as an untyped pointer.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when this is not a pointer list.
    /// - [`Error::OutOfBounds`] when `index` is out of range.
    pub fn get_pointer(&self, index: usize) -> Result<AnyPointer<'m, 'a>> {
        if !self.is_pointer_list() {
            return Err(Error::NotAList);
        }
        if index >= self.list.element_count {
            return Err(Error::OutOfBounds);
        }
        let word = self
            .list
            .word_index
            .checked_add(index)
            .ok_or(Error::OutOfBounds)?;
        Ok(AnyPointer::new(
            self.msg,
            Some((self.list.segment_id, word)),
        ))
    }

    /// Reads a primitive element `index` as `(value, width-in-bits)`.
    ///
    /// This is the untyped counterpart of the typed primitive accessors: it returns the
    /// raw little-endian bits of a Void / bit / byte / 2- / 4- / 8-byte element, so a
    /// caller that does not know the element type can still inspect it.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when the elements are structs or pointers.
    /// - [`Error::OutOfBounds`] when `index` is out of range.
    pub fn get_data_element(&self, index: usize) -> Result<(u64, u32)> {
        match self.list.element_size {
            ElementSize::InlineComposite | ElementSize::Pointer => Err(Error::NotAList),
            ElementSize::Void => {
                if index >= self.list.element_count {
                    return Err(Error::OutOfBounds);
                }
                Ok((0, 0))
            }
            ElementSize::Bit => {
                if index >= self.list.element_count {
                    return Err(Error::OutOfBounds);
                }
                let bit = u64::try_from(index)
                    .ok()
                    .and_then(|i| i.checked_mul(u64::from(self.list.step_bits)))
                    .ok_or(Error::OutOfBounds)?;
                let byte_offset = usize::try_from(bit / 8).map_err(|_| Error::OutOfBounds)?;
                let start = self
                    .list
                    .word_index
                    .checked_mul(wire::BYTES_PER_WORD)
                    .and_then(|w| w.checked_add(byte_offset))
                    .ok_or(Error::OutOfBounds)?;
                let byte = *self
                    .msg
                    .segment(self.list.segment_id)?
                    .get(start)
                    .ok_or(Error::OutOfBounds)?;
                Ok((u64::from((byte >> (bit % 8)) & 1), 1))
            }
            _ => {
                let bytes = wire::element_bytes(self.list, index, self.msg)?;
                let mut value = 0u64;
                for (i, byte) in bytes.iter().take(8).enumerate() {
                    value |= u64::from(*byte) << (8 * i);
                }
                let width = u32::try_from(bytes.len()).unwrap_or(8) * 8;
                Ok((value, width))
            }
        }
    }
}

/// The empty list a null pointer describes.
fn empty_list() -> ListBody {
    ListBody {
        segment_id: 0,
        word_index: 0,
        element_count: 0,
        element_size: ElementSize::Void,
        step_bits: 0,
        struct_data_bits: 0,
        struct_pointer_count: 0,
    }
}
