/// A value of fixed size as it is stored in a message: little-endian bytes at some
/// position in a segment.
pub trait Primitive {
    /// Reads the value from the first `size_of::<Self>()` bytes of `raw`.
    fn get(raw: &[u8]) -> Self;

    /// Writes the value to the first `size_of::<Self>()` bytes of `raw`.
    fn set(raw: &mut [u8], value: Self);
}

macro_rules! primitive_impl(
    ($typ:ty, $n:expr_2021) => (
        impl Primitive for $typ {
            #[inline]
            fn get(raw: &[u8]) -> Self {
                <$typ>::from_le_bytes(raw[..$n].try_into().unwrap())
            }

            #[inline]
            fn set(raw: &mut [u8], value: Self) {
                raw[..$n].copy_from_slice(&value.to_le_bytes());
            }
        }
    );
);

primitive_impl!(u8, 1);
primitive_impl!(i8, 1);
primitive_impl!(u16, 2);
primitive_impl!(i16, 2);
primitive_impl!(u32, 4);
primitive_impl!(i32, 4);
primitive_impl!(u64, 8);
primitive_impl!(i64, 8);

impl Primitive for f32 {
    #[inline]
    fn get(raw: &[u8]) -> Self {
        Self::from_bits(u32::from_le_bytes(raw[..4].try_into().unwrap()))
    }

    #[inline]
    fn set(raw: &mut [u8], value: Self) {
        raw[..4].copy_from_slice(&value.to_bits().to_le_bytes());
    }
}

impl Primitive for f64 {
    #[inline]
    fn get(raw: &[u8]) -> Self {
        Self::from_bits(u64::from_le_bytes(raw[..8].try_into().unwrap()))
    }

    #[inline]
    fn set(raw: &mut [u8], value: Self) {
        raw[..8].copy_from_slice(&value.to_bits().to_le_bytes());
    }
}
