//! Shared wire-byte builders for tests.
//!
//! Each test binary gets its own copy of this module via `mod support;`.
//! Bytes are constructed by hand so tests do not depend on the builder API
//! (which does not exist yet in a usable form).

#![allow(dead_code)] // each test binary uses a different subset
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)] // hand-built wire words are small by construction
#![allow(clippy::unnecessary_cast, clippy::redundant_closure)]

/// A word as little-endian bytes at `offset` in `buf`.
fn put_word(buf: &mut [u8], word_index: usize, low: u32, high: u32) {
    let start = word_index * 8;
    buf[start..start + 4].copy_from_slice(&low.to_le_bytes());
    buf[start + 4..start + 8].copy_from_slice(&high.to_le_bytes());
}

/// Builds a single-segment message whose root struct has:
///   * data field 0 = u32 `field`
///   * one text pointer at pointer slot 0 = `text`
#[must_use]
pub fn build_message(field: u32, text: &str) -> Vec<u8> {
    let text_bytes = text.len() + 1; // include NUL terminator
    let text_words = text_bytes.div_ceil(8);
    let seg_words = 3 + text_words;

    let mut bytes = vec![0u8; (1 + seg_words) * 8];
    // Segment table: count-1 = 0, seg0 size in words.
    put_word(&mut bytes, 0, 0, seg_words as u32);
    let seg = 1; // word index of segment 0's first word in the whole message

    // Root struct pointer: kind 0, signed offset 0 => body at seg word 1,
    // data_size = 1 word, pointer_count = 1.
    put_word(&mut bytes, seg, 0, 1 | (1 << 16));
    // Data section at seg word 1: the u32.
    put_word(&mut bytes, seg + 1, field, 0);
    // Text pointer at seg word 2: kind List(1), offset 0, element size Byte(2),
    // count includes the NUL.
    put_word(&mut bytes, seg + 2, 1, 2 | ((text_bytes as u32) << 3));
    // Text body at seg word 3 onward.
    let body = (seg + 3) * 8;
    bytes[body..body + text.len()].copy_from_slice(text.as_bytes());
    bytes
}

/// Builds a `Person`-shaped message: id (u32), name (text), one nested struct
/// in pointer slot 1 to stand in for a `List(Phone)`.
///
/// The nested struct is a struct pointer with `nested_scalar` in data field 0.
#[must_use]
pub fn build_person(id: u32, name: &str, nested_scalar: u32) -> Vec<u8> {
    let name_bytes = name.len() + 1;
    let name_words = name_bytes.div_ceil(8);

    // Segment layout (word indices within segment 0):
    //   0: root struct pointer
    //   1: root data (id)
    //   2: name pointer
    //   3: nested-struct pointer
    //   4..: name body, then nested data
    let name_start = 4;
    let nested_start = name_start + name_words;
    let seg_words = nested_start + 1;

    let mut bytes = vec![0u8; (1 + seg_words) * 8];
    put_word(&mut bytes, 0, 0, seg_words as u32);
    let seg = 1;

    // Root: struct, offset 0, data 1 word, 2 pointers.
    put_word(&mut bytes, seg, 0, 1 | (2 << 16));
    // id
    put_word(&mut bytes, seg + 1, id, 0);
    // name pointer: list of bytes, offset from pointer word 2 to name_start.
    let name_offset = (name_start as i32) - (2 + 1);
    put_word(
        &mut bytes,
        seg + 2,
        ((name_offset << 2) as u32) | 1,
        2 | ((name_bytes as u32) << 3),
    );
    // nested struct pointer: offset from pointer word 3 to nested_start.
    let nested_offset = (nested_start as i32) - (3 + 1);
    put_word(
        &mut bytes,
        seg + 3,
        (nested_offset << 2) as u32,
        1, // 1 data word, 0 pointers
    );

    let name_body = (seg + name_start) * 8;
    bytes[name_body..name_body + name.len()].copy_from_slice(name.as_bytes());
    put_word(&mut bytes, seg + nested_start, nested_scalar, 0);

    bytes
}

/// Wraps a segment body (given as words) into a single-segment message.
#[must_use]
pub fn one_segment(segment_words: &[u64]) -> Vec<u8> {
    let mut bytes = vec![0u8; (1 + segment_words.len()) * 8];
    put_word(&mut bytes, 0, 0, segment_words.len() as u32);
    for (i, w) in segment_words.iter().enumerate() {
        let low = (*w & 0xffff_ffff) as u32;
        let high = (*w >> 32) as u32;
        put_word(&mut bytes, 1 + i, low, high);
    }
    bytes
}

/// Builds a wire pointer word from its two halves.
#[must_use]
pub fn ptr(low: u32, high: u32) -> u64 {
    u64::from(low) | (u64::from(high) << 32)
}

/// A struct pointer, offset `offset` words from just after this pointer word.
///
/// `data_words` and `pointer_count` describe the target struct.
#[must_use]
pub fn struct_ptr(offset: i32, data_words: u32, pointer_count: u32) -> u64 {
    let low = (offset << 2) as u32; // kind 0 = struct is implicit in the low two bits
    let high = data_words | (pointer_count << 16);
    ptr(low, high)
}

/// A list pointer, offset `offset` words from just after this pointer word.
///
/// `size_code` is the 3-bit element-size code, `count` is the element or word count.
#[must_use]
pub fn list_ptr(offset: i32, size_code: u32, count: u32) -> u64 {
    let low = ((offset << 2) as u32) | 1; // kind 1 = list
    ptr(low, size_code | (count << 3))
}

/// A far pointer to `position` in `segment`.
#[must_use]
pub fn far_ptr(segment: u32, position: u32, double_far: bool) -> u64 {
    let low = (position << 3) | (u32::from(double_far) << 2) | 2; // kind 2 = far
    ptr(low, segment)
}
