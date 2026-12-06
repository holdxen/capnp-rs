//! Regression tests for pointers whose object lies before the pointer's own word.
//!
//! A pointer's offset is signed, and writers do use negative offsets: for example the
//! C++ implementation places an empty list right before the pointer that refers to it.
//! A reader that only looks forward from the pointer's word cannot read such messages.

use capnp::{
    Word,
    message::{Reader, ReaderOptions, SegmentArray},
    schema_capnp::node,
};

const STRUCT: u32 = 0;
const LIST: u32 = 1;
const FAR: u32 = 2;
const BYTE: u32 = 2;

fn word(lo: u32, hi: u32) -> Word {
    let mut result = [0u8; 8];
    result[..4].copy_from_slice(&lo.to_le_bytes());
    result[4..].copy_from_slice(&hi.to_le_bytes());
    result
}

/// A struct pointer to the struct that starts `offset_in_words` words after the pointer.
fn struct_pointer(offset_in_words: i32, data_words: u32, pointer_count: u32) -> Word {
    word(
        ((offset_in_words - 1) << 2) as u32 | STRUCT,
        data_words | (pointer_count << 16),
    )
}

/// A pointer to the NUL-terminated text of `byte_length` bytes that starts
/// `offset_in_words` words after the pointer.
fn text_pointer(offset_in_words: i32, byte_length: u32) -> Word {
    word(
        ((offset_in_words - 1) << 2) as u32 | LIST,
        ((byte_length + 1) << 3) | BYTE,
    )
}

/// A far pointer to a one-word landing pad at `position` in `segment`.
fn far_pointer(segment: u32, position: u32) -> Word {
    word((position << 3) | FAR, segment)
}

#[test]
fn empty_text_before_its_pointer() {
    // The word before the pointer starts with a zero byte, which serves as the terminator.
    let segment = [struct_pointer(1, 0, 1), text_pointer(-1, 0)];
    let segments: &[&[u8]] = &[segment.as_flattened()];
    let message = Reader::new(SegmentArray::new(segments), ReaderOptions::new());
    // `Node`'s first pointer field is its display name, a text.
    let root: node::Reader = message.get_root().unwrap();

    assert_eq!(
        root.get_display_name(&mut capnp::message::Budget::unbounded())
            .unwrap(),
        ""
    );
}

#[test]
fn text_before_its_pointer() {
    let segment = [
        struct_pointer(4, 0, 1),
        *b"abcdefgh",
        *b"ijklmnop",
        word(0, 0),
        text_pointer(-3, 16),
    ];

    let segments: &[&[u8]] = &[segment.as_flattened()];
    let message = Reader::new(SegmentArray::new(segments), ReaderOptions::new());
    let root: node::Reader = message.get_root().unwrap();

    assert_eq!(
        root.get_display_name(&mut capnp::message::Budget::unbounded())
            .unwrap(),
        "abcdefghijklmnop"
    );
}

#[test]
fn text_before_its_landing_pad() {
    let segment_0 = [struct_pointer(1, 0, 1), far_pointer(1, 3)];
    let segment_1 = [*b"abcdefgh", *b"ijklmnop", word(0, 0), text_pointer(-3, 16)];
    let segments: &[&[u8]] = &[segment_0.as_flattened(), segment_1.as_flattened()];
    let message = Reader::new(SegmentArray::new(segments), ReaderOptions::new());
    let root: node::Reader = message.get_root().unwrap();

    assert_eq!(
        root.get_display_name(&mut capnp::message::Budget::unbounded())
            .unwrap(),
        "abcdefghijklmnop"
    );
}

#[test]
fn pointer_before_the_start_of_its_segment() {
    // The same empty text as in `empty_text_before_its_pointer`, but stored in the root
    // pointer itself, which has no word before it.
    let segment = [text_pointer(-1, 0), word(0, 0)];
    let segments: &[&[u8]] = &[segment.as_flattened()];
    let message = Reader::new(SegmentArray::new(segments), ReaderOptions::new());

    let result = message.get_root::<capnp::text::Reader<'_>>();
    assert!(result.is_err());
}
