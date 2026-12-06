//! The read path with no heap.
//!
//! This crate depends on `capnp` with neither `std` nor `alloc`, so if any part of the
//! read path reached for a `Vec` this would not compile. That is the whole test: a
//! caller whose only resource is a byte slice has to be able to parse and read a
//! message.
//!
//! It is a separate crate with its own `[workspace]` in `Cargo.toml`, because Cargo
//! unifies features across a workspace: as a member of the parent workspace, `std`
//! would be enabled by another member and the heap-free path would stop being compiled
//! at all. CI builds it with `--manifest-path`.
//!
//! Ported from `capnp-rs`, which used its own `Reader::from_segments` entry point.

#![no_std]
#![forbid(unsafe_code)]

use capnp::serialize;
use capnp::schema_capnp::enumerant;

/// A single-segment message shaped like `Enumerant`: one data word (holding the
/// `u16` codeOrder) and one text pointer (holding the name).
///
/// The bytes are written out by hand because the builder needs a heap. Segment 0 is
/// five words after the table: the root pointer, one data word, one text pointer, then
/// the text and its padding (nine bytes, so it spans two words).
#[rustfmt::skip]
static MESSAGE: [u8; 56] = [
    // Segment table: one segment of five words.
    0x00, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00,
    // Root pointer: struct at word 1, one data word and one pointer.
    0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00,
    // Data word: the code.
    0x2a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    // Text pointer: byte list of nine elements ("no alloc\0").
    0x01, 0x00, 0x00, 0x00, 0x4a, 0x00, 0x00, 0x00,
    // "no alloc" and its NUL: nine bytes, so one more word of padding follows.
    0x6e, 0x6f, 0x20, 0x61, 0x6c, 0x6c, 0x6f, 0x63,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

/// Reads the hand-written message through the no-alloc entry point, returning the code
/// and the length of the name.
///
/// # Panics
/// Panics only if the hand-written message above is malformed, which would be a bug in
/// this test rather than in the library.
#[must_use]
pub fn read_without_a_heap() -> (u16, usize) {
    let mut slice = MESSAGE.as_slice();
    let reader = serialize::read_message_from_flat_slice_no_alloc(&mut slice, Default::default())
        .expect("the message parses");
    let mut budget = capnp::message::Budget::new(Some(64));
    let root = reader
        .get_root_with_budget::<enumerant::Reader<'_>>(&mut budget)
        .expect("the root resolves");
    let name_len = root
        .get_name(&mut budget)
        .expect("the name resolves")
        .len();
    (root.get_code_order(), name_len)
}

#[cfg(test)]
mod tests {
    use super::read_without_a_heap;

    #[test]
    fn fields_are_readable_without_alloc() {
        let (code, name_len) = read_without_a_heap();
        assert_eq!(code, 42);
        assert_eq!(name_len, b"no alloc".len());
    }
}
