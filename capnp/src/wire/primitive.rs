//! Primitive element types and their wire widths.
//!
//! Decision D4 (`PLAN.md` §6.2) shapes the API here:
//!
//! * `u8`/`i8` lists keep a **zero-copy** `&[u8]` view, because the wire representation
//!   of a byte is a byte — no reinterpretation is needed.
//! * Wider primitives are decoded element-by-element with `from_le_bytes`. A
//!   `&[u8] -> &[u16]` cast would have to assert 2-byte alignment of the segment,
//!   which safe Rust cannot express; decoding avoids both the assertion and the
//!   alignment requirement (upstream's `unaligned` feature makes the same trade).

use super::element::ElementSize;

/// A primitive type that can appear in a Cap'n Proto primitive list.
pub trait Primitive: Copy {
    /// Wire element size for this type.
    const ELEMENT_SIZE: ElementSize;

    /// Decodes one element from its little-endian byte representation.
    ///
    /// # Errors
    /// Returns `None` when `bytes` is shorter than the element's wire width.
    fn decode_le(bytes: &[u8]) -> Option<Self>;
}

macro_rules! primitive_impl {
    ($ty:ty, $size:expr, $width:expr) => {
        impl Primitive for $ty {
            const ELEMENT_SIZE: ElementSize = $size;

            fn decode_le(bytes: &[u8]) -> Option<Self> {
                let chunk: [u8; $width] = bytes.get(..$width)?.try_into().ok()?;
                Some(<$ty>::from_le_bytes(chunk))
            }
        }
    };
}

primitive_impl!(u8, ElementSize::Byte, 1);
primitive_impl!(i8, ElementSize::Byte, 1);
primitive_impl!(u16, ElementSize::TwoBytes, 2);
primitive_impl!(i16, ElementSize::TwoBytes, 2);
primitive_impl!(u32, ElementSize::FourBytes, 4);
primitive_impl!(i32, ElementSize::FourBytes, 4);
primitive_impl!(u64, ElementSize::EightBytes, 8);
primitive_impl!(i64, ElementSize::EightBytes, 8);

/// Bit width of the element type, in bits.
#[must_use]
pub const fn width_bits<T: Primitive>() -> u32 {
    T::ELEMENT_SIZE.data_bits()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn element_sizes_match_widths() {
        assert_eq!(u8::ELEMENT_SIZE, ElementSize::Byte);
        assert_eq!(i8::ELEMENT_SIZE, ElementSize::Byte);
        assert_eq!(u16::ELEMENT_SIZE, ElementSize::TwoBytes);
        assert_eq!(u32::ELEMENT_SIZE, ElementSize::FourBytes);
        assert_eq!(u64::ELEMENT_SIZE, ElementSize::EightBytes);
    }

    #[test]
    fn little_endian_decoding() {
        assert_eq!(u16::decode_le(&[0x34, 0x12]), Some(0x1234));
        assert_eq!(u32::decode_le(&[0x78, 0x56, 0x34, 0x12]), Some(0x1234_5678));
        assert_eq!(u8::decode_le(&[0xff]), Some(0xff));
        // Too short is rejected rather than reading past the end.
        assert_eq!(u32::decode_le(&[1, 2, 3]), None);
    }

    #[test]
    fn signed_decoding_wraps_to_negative() {
        assert_eq!(i16::decode_le(&[0xff, 0xff]), Some(-1));
        assert_eq!(i32::decode_le(&[0, 0, 0, 0x80]), Some(i32::MIN));
    }
}
