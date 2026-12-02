//! The read path with no heap.
//!
//! This crate depends on `capnp` with neither `std` nor `alloc`, so if any part of the
//! read path reached for a `Vec` this would not compile. That is the whole test: the
//! reader has to be usable by a caller whose only resource is a byte slice.

#![no_std]
#![forbid(unsafe_code)]

use capnp::message::Reader;

/// A message with one segment: a struct holding a u32 and a text field.
///
/// The bytes are written out by hand because the builder needs a heap. Segment 0 is
/// five words: the root pointer, one data word, one text pointer, then the text body.
#[rustfmt::skip]
static MESSAGE_SEGMENT: [u8; 40] = [
    // Root pointer: struct at word 1, one data word and one pointer.
    0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00,
    // Data word: the u32 field.
    0xef, 0xbe, 0xad, 0xde, 0x00, 0x00, 0x00, 0x00,
    // Text pointer: byte list of nine elements ("no alloc\0").
    0x01, 0x00, 0x00, 0x00, 0x4a, 0x00, 0x00, 0x00,
    // "no alloc" and its NUL, filling one word.
    0x6e, 0x6f, 0x20, 0x61, 0x6c, 0x6c, 0x6f, 0x63,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

/// The segment slice this test hands to the reader, plus the table it skipped.
static SEGMENT: [&[u8]; 1] = [&MESSAGE_SEGMENT];

/// Reads a field through a heap-free reader.
///
/// # Panics
/// Panics only if the hand-written message above is malformed, which would be a bug in
/// this test rather than in the library.
#[must_use]
pub fn read_without_a_heap() -> (u32, usize) {
    // The table occupies one word; the reader is told so rather than parsing it.
    let reader = Reader::from_segments(&SEGMENT, 8);
    let mut budget = capnp::message::Budget::new(64);
    let root = reader.root(&mut budget).expect("the root resolves");
    let value = root.get_u32(0);
    let text = root.get_text(0, &mut budget).expect("the text resolves");
    (value, text.len())
}

#[cfg(test)]
mod tests {
    use super::read_without_a_heap;

    #[test]
    fn fields_are_readable_without_alloc() {
        let (value, text_len) = read_without_a_heap();
        assert_eq!(value, 0xdead_beef);
        assert_eq!(text_len, b"no alloc".len());
    }
}
