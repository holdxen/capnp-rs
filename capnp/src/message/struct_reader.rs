//! Per-traversal budget and the struct handle.
//!
//! Both are plain data: no `Cell`, no atomics, no locks. The budget is owned by the
//! caller and passed as `&mut` on every pointer-following call (decision D2).

use crate::error::{Error, Result};
use crate::message::Reader;
use crate::wire::{self, BYTES_PER_WORD, Pointer, StructBody};

/// Per-traversal read budget.
///
/// The budget lives outside the message on purpose. Keeping it here would require
/// interior mutability (`Cell`) and make every handle `!Sync`, which is exactly the
/// limitation this crate exists to remove. See `PLAN.md` §5.2.
pub struct Budget {
    remaining: usize,
}

impl Budget {
    /// Starts a traversal with the given word budget.
    #[must_use]
    pub const fn new(words: usize) -> Self {
        Self { remaining: words }
    }

    /// Words still available in this traversal.
    #[must_use]
    pub const fn remaining(&self) -> usize {
        self.remaining
    }

    /// Charges `words` against the budget.
    ///
    /// # Errors
    /// Returns [`Error::LimitExceeded`] if the charge would drive the budget negative.
    pub fn charge(&mut self, words: usize) -> Result<()> {
        self.remaining = self
            .remaining
            .checked_sub(words)
            .ok_or(Error::LimitExceeded)?;
        Ok(())
    }
}

/// A handle to a struct: a borrowed message plus a resolved body location.
///
/// `Copy` and free of interior mutability, therefore `Send + Sync`.
#[derive(Clone, Copy, Debug)]
pub struct StructReader<'m, 'a> {
    msg: &'m Reader<'a>,
    body: StructBody,
}

impl<'m, 'a> StructReader<'m, 'a> {
    /// The default (empty) struct that a null pointer denotes.
    pub(crate) fn null(msg: &'m Reader<'a>) -> Self {
        Self {
            msg,
            body: StructBody {
                segment_id: 0,
                word_index: 0,
                data_words: 0,
                pointer_count: 0,
            },
        }
    }

    /// Resolves the root pointer of the message.
    pub(crate) fn root(msg: &'m Reader<'a>, budget: &mut Budget) -> Result<Self> {
        Self::from_pointer(msg, budget, 0, 0)
    }

    /// Resolves the struct described by the pointer at (`segment_id`, `word_index`).
    ///
    /// # Errors
    /// Propagates out-of-bounds, bad-segment and non-struct errors, plus
    /// [`Error::LimitExceeded`] when the body does not fit in the remaining budget.
    pub(crate) fn from_pointer(
        msg: &'m Reader<'a>,
        budget: &mut Budget,
        segment_id: usize,
        word_index: usize,
    ) -> Result<Self> {
        let ptr = Pointer::decode(msg.word(segment_id, word_index)?);
        if ptr.is_null() {
            return Ok(Self::null(msg));
        }
        let body = wire::as_struct(msg, segment_id, word_index)?;
        budget.charge(body.data_words + body.pointer_count)?;
        Ok(Self { msg, body })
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
        let offset = field_index.checked_mul(N)?;
        if offset.checked_add(N)? > self.body.data_words * BYTES_PER_WORD {
            return None;
        }
        let start = self
            .body
            .word_index
            .checked_mul(BYTES_PER_WORD)?
            .checked_add(offset)?;
        self.msg
            .segment(self.body.segment_id)
            .ok()?
            .get(start..start.checked_add(N)?)?
            .try_into()
            .ok()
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
    /// Propagates errors from [`Self::from_pointer`].
    pub fn get_struct(&self, i: usize, budget: &mut Budget) -> Result<Self> {
        let Some(ptr_word) = self.body.pointer_word(i) else {
            return Ok(Self::null(self.msg));
        };
        Self::from_pointer(self.msg, budget, self.body.segment_id, ptr_word)
    }

    /// Follows pointer field `i` as text, returning the bytes without the NUL
    /// terminator.
    ///
    /// # Errors
    /// - [`Error::NotAText`] when the pointer is not a byte list, or the list is
    ///   empty, or its final byte is not NUL.
    /// - [`Error::OutOfBounds`] when the text body falls outside its segment.
    /// - [`Error::LimitExceeded`] when the body does not fit in the budget.
    pub fn get_text(&self, i: usize, budget: &mut Budget) -> Result<&'a [u8]> {
        let Some(ptr_word) = self.body.pointer_word(i) else {
            return Ok(&[]);
        };
        let ptr = Pointer::decode(self.msg.word(self.body.segment_id, ptr_word)?);
        if ptr.is_null() {
            return Ok(&[]);
        }
        // Text must arrive as a direct byte list; a far pointer here would need the
        // full resolution path *and* the landing pad's describing pointer.
        if ptr.kind() != wire::Kind::List || ptr.list_element_size() != wire::ElementSize::Byte {
            return Err(Error::NotAText);
        }

        let count = usize::try_from(ptr.list_element_count()).map_err(|_| Error::OutOfBounds)?;
        if count == 0 {
            return Err(Error::NotAText); // text always carries a NUL terminator
        }
        let body =
            wire::body_word_index(ptr_word, ptr.signed_offset()).ok_or(Error::OutOfBounds)?;
        let words = usize::try_from(wire::round_bytes_up_to_words(count))
            .map_err(|_| Error::OutOfBounds)?;
        budget.charge(words)?;

        let start = body.checked_mul(BYTES_PER_WORD).ok_or(Error::OutOfBounds)?;
        let all = self
            .msg
            .segment(self.body.segment_id)?
            .get(start..start.checked_add(count).ok_or(Error::OutOfBounds)?)
            .ok_or(Error::OutOfBounds)?;
        match all.split_last() {
            Some((0, text)) => Ok(text),
            _ => Err(Error::NotAText),
        }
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
