//! Upstream accessors for the same schema, written by hand.
//!
//! Upstream's generator needs its own toolchain to produce this code, so both accessor
//! sets are spelled out here. They read the *same* bytes at the *same* offsets; only
//! the surrounding machinery differs, which is what the benchmark compares.

use capnp_upstream::Result;
use capnp_upstream::private::layout::{PointerReader, StructReader};
use capnp_upstream::traits::FromPointerReader;

/// Reader for `Sample`, shaped like upstream's generated output.
///
/// `Copy` mirrors upstream's generated readers, which are also `Copy`: that is what
/// lets a value be used in a loop without re-resolving it each iteration.
#[derive(Clone, Copy)]
pub struct SampleReader<'a> {
    reader: StructReader<'a>,
}

impl<'a> SampleReader<'a> {
    /// `id @0 :UInt32`
    #[inline]
    pub fn get_id(self) -> u32 {
        self.reader.get_data_field::<u32>(0)
    }

    /// `count @1 :UInt64`
    #[inline]
    pub fn get_count(self) -> u64 {
        self.reader.get_data_field::<u64>(1)
    }

    /// `name @2 :Text`
    #[inline]
    pub fn get_name(self) -> Result<capnp_upstream::text::Reader<'a>> {
        FromPointerReader::get_from_pointer(&self.reader.get_pointer_field(0), None)
    }
}

impl<'a> FromPointerReader<'a> for SampleReader<'a> {
    fn get_from_pointer(
        reader: &PointerReader<'a>,
        default: Option<&'a [capnp_upstream::Word]>,
    ) -> Result<Self> {
        Ok(Self {
            reader: reader.get_struct(default)?,
        })
    }
}

/// Opens a message for the read benchmark.
///
/// # Errors
/// When the bytes are not a valid message.
pub fn open(
    bytes: &[u8],
) -> Result<capnp_upstream::message::Reader<capnp_upstream::serialize::OwnedSegments>> {
    let mut slice = bytes;
    capnp_upstream::serialize::read_message(
        &mut slice,
        capnp_upstream::message::ReaderOptions::new(),
    )
}

/// Reads the root as `Sample`.
///
/// # Errors
/// Propagates upstream's traversal errors.
pub fn root_as_sample(
    msg: &capnp_upstream::message::Reader<capnp_upstream::serialize::OwnedSegments>,
) -> Result<SampleReader<'_>> {
    let root: capnp_upstream::any_pointer::Reader<'_> = msg.get_root()?;
    root.get_as::<SampleReader<'_>>()
}
