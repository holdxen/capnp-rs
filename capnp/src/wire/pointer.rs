//! Wire pointer decoding.
//!
//! A Cap'n Proto word used as a pointer has two 32-bit halves:
//!
//! ```text
//! low  u32: bits 0-1 = kind | Struct: bits 2-31 signed word offset
//!                              | List:   bits 2-31 signed word offset
//!                              | Far:    bit 2 = double-far, bits 3-31 word position
//!                              | Other:  unused (capability pointer)
//! high u32: Struct: bits 0-15 data word count, bits 16-31 pointer count
//!           List:   bits 0-2 element size, bits 3-31 element count (or word count
//!                   for inline composite)
//!           Far:    target segment id
//!           Other:  capability index
//! ```
//!
//! Everything here is pure decoding of a `u64`; no memory access. Bounds checking
//! belongs to [`super::resolve`].

/// Pointer kind, from bits 0-1 of the low half.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// A struct.
    Struct = 0,
    /// A list.
    List = 1,
    /// A far pointer: the target lives in another segment (or elsewhere in this one).
    Far = 2,
    /// A capability pointer.
    Other = 3,
}

impl Kind {
    /// Decodes the two-bit kind field; the value is masked by the caller.
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        match bits & 3 {
            0 => Self::Struct,
            1 => Self::List,
            2 => Self::Far,
            _ => Self::Other,
        }
    }
}

/// A decoded wire pointer.
///
/// Holds the raw halves rather than pre-split fields so the signed/unsigned
/// interpretation can be chosen per kind (the same bit range means a signed offset
/// for struct/list and an unsigned position for far).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pointer {
    lower: u32,
    upper: u32,
}

impl Pointer {
    /// Decodes a pointer word.
    #[must_use]
    pub const fn from_halves(lower: u32, upper: u32) -> Self {
        Self { lower, upper }
    }

    /// Decodes a raw little-endian pointer word.
    #[must_use]
    pub const fn decode(raw: u64) -> Self {
        // Both conversions are exact by construction: the low half is exactly the
        // first 32 bits and the high half is exactly the last 32 bits.
        #[allow(clippy::cast_possible_truncation)]
        Self {
            lower: raw as u32,
            upper: (raw >> 32) as u32,
        }
    }

    /// Encodes a pointer word. Used by tests and, later, by the writer.
    #[must_use]
    pub const fn encode(lower: u32, upper: u32) -> u64 {
        (lower as u64) | ((upper as u64) << 32)
    }

    /// The pointer's wire word.
    #[must_use]
    pub const fn to_word(self) -> u64 {
        Self::encode(self.lower, self.upper)
    }

    /// The pointer's kind.
    #[must_use]
    pub const fn kind(self) -> Kind {
        Kind::from_bits(self.lower)
    }

    /// True for the all-zero word, which every kind of field reads as a default.
    ///
    /// Note there is a second "empty" encoding for structs (`0xffff_fffc`, offset -1)
    /// which is *not* null; [`Self::is_null`] correctly reports `false` for it.
    #[must_use]
    pub const fn is_null(self) -> bool {
        self.lower == 0 && self.upper == 0
    }

    /// Signed 30-bit word offset from the end of this pointer word to the target.
    ///
    /// Valid for [`Kind::Struct`] and [`Kind::List`].
    #[must_use]
    pub const fn signed_offset(self) -> i32 {
        // Arithmetic shift right sign-extends the 30-bit field into 32 bits.
        self.lower.cast_signed() >> 2
    }

    /// Whether this far pointer needs a double indirection.
    #[must_use]
    pub const fn is_double_far(self) -> bool {
        self.lower & 4 != 0
    }

    /// Word position of the far pointer's target within its segment.
    ///
    /// This is attacker-controlled and must be bounds-checked before use.
    #[must_use]
    pub const fn far_position(self) -> u32 {
        self.lower >> 3
    }
    /// Segment id of the far pointer's target.
    #[must_use]
    pub const fn far_segment(self) -> u32 {
        self.upper
    }

    /// Index into the message's capability table, for [`Kind::Other`].
    ///
    /// A capability pointer carries no location: its high half is an index into the
    /// table that travels with the message, and the low half holds only the kind
    /// bits. This index is what the RPC layer later resolves to a callable object.
    #[must_use]
    pub const fn cap_index(self) -> u32 {
        self.upper
    }

    /// Encodes a capability pointer for `index`.
    ///
    /// The low half is the kind bits alone; a non-null capability has no offset.
    #[must_use]
    pub const fn capability(index: u32) -> Self {
        Self {
            lower: Kind::Other as u32,
            upper: index,
        }
    }

    /// Data-section word count, for [`Kind::Struct`].
    #[must_use]
    pub const fn struct_data_words(self) -> usize {
        (self.upper & 0xffff) as usize
    }

    /// Pointer-section word count, for [`Kind::Struct`].
    #[must_use]
    pub const fn struct_pointer_count(self) -> usize {
        (self.upper >> 16) as usize
    }

    /// Total words of a struct body (data + pointers).
    #[must_use]
    pub const fn struct_word_size(self) -> usize {
        self.struct_data_words() + self.struct_pointer_count()
    }

    /// Element size code, for [`Kind::List`].
    #[must_use]
    pub const fn list_element_size(self) -> super::element::ElementSize {
        super::element::ElementSize::from_bits(self.upper)
    }

    /// Element count for a list, or word count for an inline-composite list.
    #[must_use]
    pub const fn list_element_count(self) -> u64 {
        // `self.upper >> 3` is at most 2^29, so the widening cast is exact.
        (self.upper >> 3) as u64
    }

    /// Element count for an **inline-composite tag** word.
    ///
    /// A tag is encoded as a struct pointer whose element count lives in the low
    /// half's offset field (bits 2..32), *not* in the upper half like a list
    /// pointer's count. Reading it from `list_element_count` silently yields zero,
    /// which makes every struct list look empty.
    #[must_use]
    pub const fn inline_composite_element_count(self) -> u64 {
        (self.lower >> 2) as u64
    }
}

/// Word index of an object body, relative to the pointer word that referenced it.
///
/// `ptr_word` is the *index of the pointer itself*; the body begins one word after it,
/// plus the signed offset. Keeping this in `i64` prevents the 2^29-word offset range
/// from overflowing on 32-bit targets.
///
/// # Errors
/// Returns `None` when the computation overflows `i64` or when the result is negative.
#[must_use]
pub fn body_word_index(ptr_word: usize, signed_offset: i32) -> Option<usize> {
    let base = i64::try_from(ptr_word).ok()?;
    let target = base.checked_add(1)?.checked_add(i64::from(signed_offset))?;
    usize::try_from(target).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::element::ElementSize;

    #[test]
    fn decodes_each_kind() {
        assert_eq!(Pointer::decode(Pointer::encode(0, 0)).kind(), Kind::Struct);
        assert_eq!(Pointer::decode(Pointer::encode(1, 0)).kind(), Kind::List);
        assert_eq!(Pointer::decode(Pointer::encode(2, 0)).kind(), Kind::Far);
        assert_eq!(Pointer::decode(Pointer::encode(3, 0)).kind(), Kind::Other);
    }

    #[test]
    fn null_versus_empty_struct() {
        // All-zero word is null.
        assert!(Pointer::decode(0).is_null());
        // Offset -1 with zero size is the "empty struct" encoding, not null.
        assert!(!Pointer::decode(Pointer::encode(0xffff_fffc, 0)).is_null());
        assert_eq!(
            Pointer::decode(Pointer::encode(0xffff_fffc, 0)).signed_offset(),
            -1
        );
    }

    #[test]
    fn signed_offset_extremes() {
        // Largest positive 30-bit offset.
        let p = Pointer::decode(Pointer::encode(0x7fff_fffc, 0));
        assert_eq!(p.signed_offset(), (1 << 29) - 1);
        // Most negative.
        let p = Pointer::decode(Pointer::encode(0x8000_0000, 0));
        assert_eq!(p.signed_offset(), -(1 << 29));
    }

    #[test]
    fn far_fields() {
        // double_far = 1, position = 5
        let lower = (5 << 3) | (1 << 2) | 2;
        let p = Pointer::decode(Pointer::encode(lower, 7));
        assert_eq!(p.kind(), Kind::Far);
        assert!(p.is_double_far());
        assert_eq!(p.far_position(), 5);
        assert_eq!(p.far_segment(), 7);
    }

    #[test]
    fn struct_sizes() {
        let p = Pointer::decode(Pointer::encode(0, 3 | (2 << 16)));
        assert_eq!(p.struct_data_words(), 3);
        assert_eq!(p.struct_pointer_count(), 2);
        assert_eq!(p.struct_word_size(), 5);
    }

    #[test]
    fn list_fields() {
        let p = Pointer::decode(Pointer::encode(1, 2 | (100 << 3)));
        assert_eq!(p.kind(), Kind::List);
        assert_eq!(p.list_element_size(), ElementSize::Byte);
        assert_eq!(p.list_element_count(), 100);
    }

    #[test]
    fn body_index_arithmetic() {
        assert_eq!(body_word_index(0, 0), Some(1));
        assert_eq!(body_word_index(0, -1), Some(0));
        // Largest positive offset: must not overflow, just be a large index.
        let huge = body_word_index(0, (1 << 29) - 1).unwrap();
        assert_eq!(huge, 1 + (1 << 29) - 1);
        // Negative beyond the start is rejected, not wrapped.
        assert_eq!(body_word_index(0, -2), None);
    }
}
