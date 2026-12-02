//! Traversal budget and the struct handle type.
//!
//! Both are intentionally *plain data*: no `Cell`, no atomics, no locks.

use crate::error::{Error, Result};
use crate::BYTES_PER_WORD;

use super::reader::Reader;

/// Per-traversal read budget.
///
/// The budget is owned by the caller and passed as `&mut` on every traversal.
/// Keeping it out of the message is what lets [`super::Reader`] stay `Sync`
/// without any atomics.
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

    /// Charges `words` against the budget, failing if it would go negative.
    pub fn charge(&mut self, words: usize) -> Result<()> {
        self.remaining = self
            .remaining
            .checked_sub(words)
            .ok_or(Error::LimitExceeded)?;
        Ok(())
    }
}

/// A handle to a struct, expressed entirely as indexes into a borrowed message.
#[derive(Clone, Copy)]
pub struct StructReader<'m, 'a> {
    msg: &'m Reader<'a>,
    segment_id: usize,
    /// Word index of the struct's data section.
    word_index: usize,
    data_size: usize,
    pointer_count: usize,
}

impl core::fmt::Debug for StructReader<'_, '_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("StructReader")
            .field("segment_id", &self.segment_id)
            .field("word_index", &self.word_index)
            .field("data_size", &self.data_size)
            .field("pointer_count", &self.pointer_count)
            .finish()
    }
}

impl<'m, 'a> StructReader<'m, 'a> {
    /// A default (empty) struct, as produced by a null pointer.
    pub(crate) fn null(msg: &'m Reader<'a>) -> Self {
        Self {
            msg,
            segment_id: 0,
            word_index: 0,
            data_size: 0,
            pointer_count: 0,
        }
    }

    /// Resolves the pointer word at (`ptr_segment`, `ptr_word`) into a struct body.
    pub(crate) fn from_pointer(
        msg: &'m Reader<'a>,
        budget: &mut Budget,
        ptr_segment: usize,
        ptr_word: usize,
        raw: u64,
    ) -> Result<Self> {
        let lookup = Pointer::decode(raw);
        if lookup.is_null() {
            return Ok(Self::null(msg));
        }

        let mut land_segment = ptr_segment;
        let mut land_word = ptr_word;
        if lookup.kind == Kind::Far {
            land_segment = lookup.far_segment() as usize;
            land_word = lookup.far_position() as usize;
            if lookup.is_double_far() {
                let landing = Pointer::decode(msg.word(land_segment, land_word)?);
                land_segment = landing.far_segment() as usize;
                land_word = landing.far_position() as usize;
            }
        }

        let target = if lookup.kind == Kind::Far {
            Pointer::decode(msg.word(land_segment, land_word)?)
        } else {
            lookup
        };
        if target.kind != Kind::Struct {
            return Err(Error::NotAStruct);
        }

        // A struct body starts right after the pointer word + the signed word offset.
        let body = compute_body(land_word, target.signed_offset())?;
        let data_size = target.data_size();
        let pointer_count = target.pointer_count();

        // The whole body must lie inside its segment. Without this check a pointer
        // far past the end would silently read as an empty struct, since field reads
        // treat out-of-range as "absent".
        let body_words = data_size
            .checked_add(pointer_count)
            .ok_or(Error::OutOfBounds)?;
        let segment_words = msg.segment(land_segment)?.len() / BYTES_PER_WORD;
        let end = body.checked_add(body_words).ok_or(Error::OutOfBounds)?;
        if end > segment_words {
            return Err(Error::OutOfBounds);
        }

        budget.charge(body_words)?;

        Ok(Self {
            msg,
            segment_id: land_segment,
            word_index: body,
            data_size,
            pointer_count,
        })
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

    /// Reads `field_index`-th data element of width `N`, or `None` if the field
    /// lies outside the struct's data section (schema evolution: absent => default).
    fn data_field<const N: usize>(&self, field_index: usize) -> Option<[u8; N]> {
        let offset = field_index.checked_mul(N)?;
        if offset.checked_add(N)? > self.data_size * BYTES_PER_WORD {
            return None;
        }
        let start = self
            .word_index
            .checked_mul(BYTES_PER_WORD)?
            .checked_add(offset)?;
        self.msg
            .segment(self.segment_id)
            .ok()?
            .get(start..start.checked_add(N)?)?
            .try_into()
            .ok()
    }

    /// Word index of pointer field `i`, if the struct has that many pointer slots.
    fn pointer_word(&self, i: usize) -> Option<usize> {
        if i >= self.pointer_count {
            return None;
        }
        self.word_index.checked_add(self.data_size)?.checked_add(i)
    }

    /// Whether pointer field `i` is present (non-null). Does not follow the pointer,
    /// so it needs no budget — this is what backs generated `has_foo()` methods.
    #[must_use]
    pub fn is_pointer_non_null(&self, i: usize) -> bool {
        let Some(ptr_word) = self.pointer_word(i) else {
            return false;
        };
        match self.msg.word(self.segment_id, ptr_word) {
            Ok(raw) => !Pointer::decode(raw).is_null(),
            Err(_) => false,
        }
    }

    /// Follows pointer field `i` as a nested struct.
    pub fn get_struct(&self, i: usize, budget: &mut Budget) -> Result<Self> {
        let Some(ptr_word) = self.pointer_word(i) else {
            return Ok(Self::null(self.msg));
        };
        Self::from_pointer(
            self.msg,
            budget,
            self.segment_id,
            ptr_word,
            self.msg.word(self.segment_id, ptr_word)?,
        )
    }

    /// Follows pointer field `i` as text, returning the UTF-8 bytes without the NUL terminator.
    pub fn get_text(&self, i: usize, budget: &mut Budget) -> Result<&'a [u8]> {
        let Some(ptr_word) = self.pointer_word(i) else {
            return Ok(&[]);
        };
        let lookup = Pointer::decode(self.msg.word(self.segment_id, ptr_word)?);
        if lookup.is_null() {
            return Ok(&[]);
        }
        if lookup.kind != Kind::List || lookup.element_size() != ElementSize::Byte {
            return Err(Error::NotAText);
        }

        let count = lookup.element_count();
        if count == 0 {
            return Err(Error::NotAText); // text always carries a NUL terminator
        }
        let body = compute_body(ptr_word, lookup.signed_offset())?;
        budget.charge(count.div_ceil(BYTES_PER_WORD))?;

        let start = body.checked_mul(BYTES_PER_WORD).ok_or(Error::OutOfBounds)?;
        let all = self
            .msg
            .segment(self.segment_id)?
            .get(start..start.checked_add(count).ok_or(Error::OutOfBounds)?)
            .ok_or(Error::OutOfBounds)?;
        match all.split_last() {
            Some((0, text)) => Ok(text),
            _ => Err(Error::NotAText),
        }
    }

    /// The segment this struct lives in.
    #[must_use]
    pub fn segment_id(&self) -> usize {
        self.segment_id
    }

    /// Size of the struct's data section, in words.
    #[must_use]
    pub fn data_size_words(&self) -> usize {
        self.data_size
    }

    /// Number of pointer slots in this struct.
    #[must_use]
    pub fn pointer_count(&self) -> usize {
        self.pointer_count
    }
}

/// Wire pointer kinds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {    Struct,
    List,
    Far,
    Other,
}

/// List element sizes, as encoded in a list pointer.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ElementSize {
    Void,
    Bit,
    Byte,
    TwoBytes,
    FourBytes,
    EightBytes,
    Pointer,
    InlineComposite,
}

impl ElementSize {
    fn from_bits(bits: u32) -> Self {
        match bits {
            0 => Self::Void,
            1 => Self::Bit,
            2 => Self::Byte,
            3 => Self::TwoBytes,
            4 => Self::FourBytes,
            5 => Self::EightBytes,
            6 => Self::Pointer,
            _ => Self::InlineComposite,
        }
    }
}

/// A decoded wire pointer.
#[derive(Clone, Copy)]
struct Pointer {
    kind: Kind,
    lower: u32,
    upper: u32,
}

/// Word index of an object body: the pointer word plus one, plus the signed offset.
///
/// Kept in one place so the signed arithmetic cannot accidentally go through a
/// wrapping cast.
fn compute_body(ptr_word: usize, signed_offset: i32) -> Result<usize> {
    let base = i64::try_from(ptr_word).map_err(|_| Error::OutOfBounds)?;
    let target = base
        .checked_add(1)
        .and_then(|b| b.checked_add(i64::from(signed_offset)))
        .ok_or(Error::OutOfBounds)?;
    usize::try_from(target).map_err(|_| Error::OutOfBounds)
}

impl Pointer {
    fn decode(raw: u64) -> Self {
        let lower = u32::try_from(raw & 0xffff_ffff).unwrap();
        let upper = u32::try_from(raw >> 32).unwrap();
        let kind = match lower & 3 {
            0 => Kind::Struct,
            1 => Kind::List,
            2 => Kind::Far,
            _ => Kind::Other,
        };
        Self { kind, lower, upper }
    }

    fn is_null(&self) -> bool {
        self.lower == 0 && self.upper == 0
    }

    /// Signed 30-bit word offset stored in bits 2..32.
    fn signed_offset(&self) -> i32 {
        self.lower.cast_signed() >> 2
    }

    fn is_double_far(&self) -> bool {
        self.lower & 4 != 0
    }

    fn far_position(&self) -> u32 {
        self.lower >> 3
    }

    fn far_segment(&self) -> u32 {
        self.upper
    }

    fn data_size(&self) -> usize {
        (self.upper & 0xffff) as usize
    }

    fn pointer_count(&self) -> usize {
        (self.upper >> 16) as usize
    }

    fn element_size(&self) -> ElementSize {
        ElementSize::from_bits(self.upper & 7)
    }

    fn element_count(&self) -> usize {
        (self.upper >> 3) as usize
    }
}
