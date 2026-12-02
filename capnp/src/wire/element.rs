//! Wire-format element sizes and bit widths.
//!
//! List pointers encode an element size in three bits. The mapping to bit widths
//! matters both for bounds checking (how many words a list occupies) and for
//! element access (where element `i` lives inside the list body).

/// Element size codes, as they appear in bits 0..3 of a list pointer's upper half.
///
/// The discriminants are the on-wire values, so `From<u32>` can be a direct match.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ElementSize {
    /// Zero-bit elements; the element count is bounded separately.
    Void = 0,
    /// Bit-packed booleans.
    Bit = 1,
    /// One byte per element.
    Byte = 2,
    /// Two bytes per element.
    TwoBytes = 3,
    /// Four bytes per element.
    FourBytes = 4,
    /// Eight bytes per element (one word).
    EightBytes = 5,
    /// Pointer-sized elements: one word each.
    Pointer = 6,
    /// Inline composite list: the elements are structs, described by a tag word.
    InlineComposite = 7,
}

impl ElementSize {
    /// Decodes the three-bit field. The value is masked by the caller, so every
    /// `u32` in `0..8` maps to a variant.
    #[must_use]
    pub const fn from_bits(bits: u32) -> Self {
        match bits & 7 {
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

    /// Bits occupied by one element.
    ///
    /// Pointer and eight-byte elements are both one word. `InlineComposite` returns
    /// zero here because its stride comes from the tag word, not from the size code.
    #[must_use]
    pub const fn data_bits(self) -> u32 {
        match self {
            // Void occupies no bits; InlineComposite's stride lives in its tag.
            Self::Void | Self::InlineComposite => 0,
            Self::Bit => 1,
            Self::Byte => 8,
            Self::TwoBytes => 16,
            Self::FourBytes => 32,
            // Pointer elements are one word, same width as eight-byte data.
            Self::EightBytes | Self::Pointer => 64,
        }
    }

    /// Whether element `i` is addressable as a whole number of words.
    ///
    /// `Void`, `Bit` and `InlineComposite` are special: the first two are packed
    /// (or absent), and the last uses a stride from the tag.
    #[must_use]
    pub const fn is_byte_aligned(self) -> bool {
        matches!(
            self,
            Self::Byte | Self::TwoBytes | Self::FourBytes | Self::EightBytes | Self::Pointer
        )
    }
}

/// Bits per Cap'n Proto word.
pub const BITS_PER_WORD: usize = 64;

/// Bits per word, widened, for arithmetic that must not overflow `usize`.
pub const BITS_PER_WORD_U64: u64 = 64;

/// Bits per word as `u32`, for bit-width arithmetic on element sizes.
pub const BITS_PER_WORD_U32: u32 = 64;

/// Bytes per Cap'n Proto word.
pub const BYTES_PER_WORD: usize = 8;

/// Words needed to hold `bits` bits, rounding up.
///
/// Uses `checked` arithmetic upstream-equivalently: an attacker-controlled bit count
/// of `u64::MAX` must not wrap to a small word count.
#[must_use]
pub fn round_bits_up_to_words(bits: u64) -> u64 {
    bits.div_ceil(BITS_PER_WORD as u64)
}

/// Words needed to hold `bytes` bytes, rounding up.
#[must_use]
pub fn round_bytes_up_to_words(bytes: usize) -> u64 {
    let bits = u64::try_from(bytes).unwrap_or(u64::MAX).saturating_mul(8);
    round_bits_up_to_words(bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn element_size_roundtrip() {
        for (bits, expected) in [
            (0, ElementSize::Void),
            (1, ElementSize::Bit),
            (2, ElementSize::Byte),
            (3, ElementSize::TwoBytes),
            (4, ElementSize::FourBytes),
            (5, ElementSize::EightBytes),
            (6, ElementSize::Pointer),
            (7, ElementSize::InlineComposite),
        ] {
            assert_eq!(ElementSize::from_bits(bits), expected);
        }
    }

    #[test]
    fn round_bytes_to_words() {
        assert_eq!(round_bytes_up_to_words(0), 0);
        assert_eq!(round_bytes_up_to_words(1), 1);
        assert_eq!(round_bytes_up_to_words(8), 1);
        assert_eq!(round_bytes_up_to_words(9), 2);
        assert_eq!(round_bytes_up_to_words(16), 2);
        // Absurd input must saturate, not wrap.
        assert_eq!(round_bytes_up_to_words(usize::MAX), u64::MAX.div_ceil(64));
    }
}
