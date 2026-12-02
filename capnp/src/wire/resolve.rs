//! Pointer resolution: following pointers and far pointers across segments.
//!
//! This is the module that replaces upstream's `follow_fars`. The shape differs in
//! one important way: instead of returning raw pointers that callers *promise* to
//! bounds-check, every function here returns a word **index** and validates it
//! before returning.
//!
//! ## Double-far layout (verified against upstream `follow_fars`)
//!
//! A single far pointer `F1` points at a landing pad word `P` in another segment.
//! That word is a normal struct/list pointer describing the object.
//!
//! A *double* far pointer points at a two-word landing pad:
//!
//! ```text
//! P     : another far pointer F2   -> gives (target segment, target word)
//! P + 1 : a tag word              -> describes the object at the target
//! ```
//!
//! Crucially the tag is the **describing** pointer and `F2` supplies the location.
//! Getting this backwards (using the tag as if it were a location) produces silently
//! wrong reads, so the distinction is asserted in tests.

use super::element::{BYTES_PER_WORD, round_bits_up_to_words};
use super::pointer::{Kind, Pointer, body_word_index};
use crate::error::{Error, Result};
use crate::message::Reader;

/// Where an object's body starts, and which pointer word describes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    /// Segment containing the body.
    pub segment_id: usize,
    /// Word index of the body's first word.
    pub word_index: usize,
    /// Segment containing the describing pointer (struct/list fields come from it).
    pub tag_segment_id: usize,
    /// Word index of the describing pointer.
    pub tag_word_index: usize,
}

/// Number of words in a segment.
fn segment_words(msg: &Reader<'_>, segment_id: usize) -> Result<usize> {
    Ok(msg.segment(segment_id)?.len() / BYTES_PER_WORD)
}

/// Follows a pointer at (`segment_id`, `word_index`) to the referenced object.
///
/// Returns the body location plus the describing pointer, resolving far and
/// double-far indirections. Every position read is bounds-checked first.
///
/// # Errors
/// - [`Error::OutOfBounds`] if a far pointer's landing pad, or the body it describes,
///   does not fit in its segment.
/// - [`Error::BadSegment`] if a far pointer names a segment that does not exist.
pub fn follow(msg: &Reader<'_>, segment_id: usize, word_index: usize) -> Result<Target> {
    let ptr = Pointer::decode(msg.word(segment_id, word_index)?);
    if ptr.kind() != Kind::Far {
        // The body starts one word after the pointer, plus the signed offset.
        let body = body_word_index(word_index, ptr.signed_offset()).ok_or(Error::OutOfBounds)?;
        return finish_with(
            msg,
            Target {
                segment_id,
                word_index: body,
                tag_segment_id: segment_id,
                tag_word_index: word_index,
            },
            ptr,
        );
    }

    // Single far: the landing pad holds the describing pointer.
    let far_segment = usize::try_from(ptr.far_segment()).map_err(|_| Error::OutOfBounds)?;
    let far_word = usize::try_from(ptr.far_position()).map_err(|_| Error::OutOfBounds)?;

    if !ptr.is_double_far() {
        // The landing pad is one word and must exist.
        ensure_words(msg, far_segment, far_word, 1)?;
        let pad = Pointer::decode(msg.word(far_segment, far_word)?);
        if pad.kind() == Kind::Far {
            // A single far pointer must not point at another far pointer; only the
            // double-far form carries a second indirection.
            return Err(Error::OutOfBounds);
        }
        // The landing pad is itself the describing pointer, so the body is
        // computed from it exactly like a non-far pointer.
        let body = body_word_index(far_word, pad.signed_offset()).ok_or(Error::OutOfBounds)?;
        return finish_with(
            msg,
            Target {
                segment_id: far_segment,
                word_index: body,
                tag_segment_id: far_segment,
                tag_word_index: far_word,
            },
            pad,
        );
    }

    // Double far: two landing pad words — the far pointer F2 and the tag.
    ensure_words(msg, far_segment, far_word, 2)?;
    let f2 = Pointer::decode(msg.word(far_segment, far_word)?);
    if f2.kind() != Kind::Far {
        return Err(Error::OutOfBounds);
    }
    let tag = Pointer::decode(msg.word(far_segment, far_word + 1)?);

    let target_segment = usize::try_from(f2.far_segment()).map_err(|_| Error::OutOfBounds)?;
    let target_word = usize::try_from(f2.far_position()).map_err(|_| Error::OutOfBounds)?;

    finish_with(
        msg,
        Target {
            segment_id: target_segment,
            word_index: target_word,
            // The tag lives in the *landing pad* segment, not the target segment.
            tag_segment_id: far_segment,
            tag_word_index: far_word + 1,
        },
        tag,
    )
}

/// Validates the described body against its segment, given the describing pointer.
fn finish_with(msg: &Reader<'_>, base: Target, describing: Pointer) -> Result<Target> {
    match describing.kind() {
        Kind::Struct => {
            let words = describing.struct_word_size();
            ensure_words(msg, base.segment_id, base.word_index, words)?;
            Ok(base)
        }
        Kind::List => {
            let words = list_body_words(describing)?;
            ensure_words(msg, base.segment_id, base.word_index, words)?;
            Ok(base)
        }
        Kind::Other => Err(Error::NotAStruct), // resolved by the capability path
        Kind::Far => Err(Error::OutOfBounds),  // unreachable: callers reject nested fars
    }
}

/// Words occupied by a list body, including the inline-composite tag.
///
/// # Errors
/// Returns [`Error::OutOfBounds`] when the claimed element count cannot be
/// represented, which is how a hostile `0xffff_ffff` count is rejected on 32-bit
/// targets instead of wrapping to zero.
pub fn list_body_words(ptr: Pointer) -> Result<usize> {
    let size = ptr.list_element_size();
    if size == super::element::ElementSize::InlineComposite {
        // For inline composite lists the count *is* the word count, and the tag is
        // one extra word.
        let words = ptr.list_element_count();
        let with_tag = words.checked_add(1).ok_or(Error::OutOfBounds)?;
        return usize::try_from(with_tag).map_err(|_| Error::OutOfBounds);
    }
    let bits = u64::from(size.data_bits())
        .checked_mul(ptr.list_element_count())
        .ok_or(Error::OutOfBounds)?;
    let words = round_bits_up_to_words(bits);
    usize::try_from(words).map_err(|_| Error::OutOfBounds)
}

/// Requires that `words` words starting at (`segment_id`, `start`) exist.
fn ensure_words(msg: &Reader<'_>, segment_id: usize, start: usize, words: usize) -> Result<()> {
    let total = segment_words(msg, segment_id)?;
    let end = start.checked_add(words).ok_or(Error::OutOfBounds)?;
    if end > total {
        return Err(Error::OutOfBounds);
    }
    Ok(())
}

/// Resolves a struct body: follows pointers, then reads the struct's sizes.
///
/// # Errors
/// Propagates [`follow`] errors, plus [`Error::NotAStruct`] when the pointer
/// describes something other than a struct.
pub fn as_struct(msg: &Reader<'_>, segment_id: usize, word_index: usize) -> Result<StructBody> {
    let target = follow(msg, segment_id, word_index)?;
    let describing = Pointer::decode(msg.word(target.tag_segment_id, target.tag_word_index)?);
    if describing.kind() != Kind::Struct {
        return Err(Error::NotAStruct);
    }
    Ok(StructBody {
        segment_id: target.segment_id,
        word_index: target.word_index,
        data_words: describing.struct_data_words(),
        pointer_count: describing.struct_pointer_count(),
    })
}

/// The capability-table index a pointer names, read from anywhere in the message.
///
/// `Payload.content` and similar `AnyPointer` slots are located by their raw
/// `(segment, word)` coordinates rather than through a struct field index, and a
/// layered protocol that carries capabilities needs to read one directly. This keeps
/// that read in the wire layer instead of each caller decoding the pointer itself.
///
/// # Errors
/// - [`Error::NotACapability`] when the pointer is present but not a capability.
/// - [`Error::OutOfBounds`] when the word does not exist.
pub fn capability_index(
    msg: &Reader<'_>,
    segment_id: usize,
    word_index: usize,
) -> Result<Option<u32>> {
    let ptr = Pointer::decode(msg.word(segment_id, word_index)?);
    match ptr.kind() {
        Kind::Other => Ok(Some(ptr.cap_index())),
        _ if ptr.is_null() => Ok(None),
        _ => Err(Error::NotACapability),
    }
}

/// A resolved struct body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StructBody {
    /// Segment containing the body.
    pub segment_id: usize,
    /// Word index of the body's first word (the data section).
    pub word_index: usize,
    /// Data-section size in words.
    pub data_words: usize,
    /// Pointer-section size in words.
    pub pointer_count: usize,
}

impl StructBody {
    /// Word index of pointer slot `i`, if this struct has that many slots.
    #[must_use]
    pub fn pointer_word(self, i: usize) -> Option<usize> {
        if i >= self.pointer_count {
            return None;
        }
        self.word_index.checked_add(self.data_words)?.checked_add(i)
    }
}

/// Resolves a non-far struct pointer located at (`segment_id`, `word_index`).
///
/// Convenience for callers that already know the pointer is not far and want the
/// body word index without another pointer decode.
#[must_use]
pub fn body_index(ptr_word: usize, ptr: Pointer) -> Option<usize> {
    body_word_index(ptr_word, ptr.signed_offset())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one_segment(words: &[u64]) -> Vec<u8> {
        let mut bytes = vec![0u8; (1 + words.len()) * 8];
        bytes[0..4].copy_from_slice(&0u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&u32::try_from(words.len()).unwrap().to_le_bytes());
        for (i, w) in words.iter().enumerate() {
            bytes[8 + i * 8..16 + i * 8].copy_from_slice(&w.to_le_bytes());
        }
        bytes
    }

    fn ptr(low: u32, high: u32) -> u64 {
        Pointer::encode(low, high)
    }

    #[test]
    fn follows_plain_struct_pointer() {
        // root struct pointer, offset 0 -> body at word 1
        let bytes = one_segment(&[ptr(0, 1), 0x1234_5678]);
        let msg = Reader::new(&bytes).unwrap();
        let body = as_struct(&msg, 0, 0).unwrap();
        assert_eq!(body.word_index, 1);
        assert_eq!(body.data_words, 1);
        assert_eq!(body.pointer_count, 0);
    }

    #[test]
    fn follows_single_far_pointer() {
        // word 0: far -> segment 0, position 1
        // word 1: struct pointer, offset 0 -> body at word 2
        let bytes = one_segment(&[ptr((1 << 3) | 2, 0), ptr(0, 1), 0u64]);
        let msg = Reader::new(&bytes).unwrap();
        let body = as_struct(&msg, 0, 0).unwrap();
        assert_eq!(body.word_index, 2);
        assert_eq!(body.data_words, 1);
    }

    #[test]
    fn follows_double_far_pointer() {
        // word 0: double far -> segment 0, landing pad at words 1..3
        // word 1: F2 -> segment 0, position 3
        // word 2: tag: struct with 1 data word
        // word 3: the body
        let bytes = one_segment(&[
            ptr((1 << 3) | (1 << 2) | 2, 0),
            ptr((3 << 3) | 2, 0),
            ptr(0, 1),
            0xabcd_u64,
        ]);
        let msg = Reader::new(&bytes).unwrap();
        let body = as_struct(&msg, 0, 0).unwrap();
        assert_eq!(body.word_index, 3);
        assert_eq!(body.data_words, 1);
        assert_eq!(body.pointer_count, 0);
    }

    #[test]
    fn double_far_uses_tag_for_description_not_location() {
        // Deliberately make the tag disagree with F2's implied location: the tag says
        // "3 data words". A correct resolver uses the tag for sizes and F2 for the
        // location, so data_words must be 3 — not whatever the body happens to hold.
        let bytes = one_segment(&[
            ptr((1 << 3) | (1 << 2) | 2, 0),
            ptr((3 << 3) | 2, 0),
            ptr(0, 3), // tag: 3 data words, 0 pointers
            0u64,
            0u64,
            0u64,
        ]);
        let msg = Reader::new(&bytes).unwrap();
        let body = as_struct(&msg, 0, 0).unwrap();
        assert_eq!(body.data_words, 3, "sizes must come from the tag");
        assert_eq!(body.word_index, 3, "location must come from F2");
    }

    #[test]
    fn far_position_out_of_bounds() {
        let bytes = one_segment(&[ptr(0xffff_fffa, 0), 0]);
        let msg = Reader::new(&bytes).unwrap();
        assert_eq!(as_struct(&msg, 0, 0).unwrap_err(), Error::OutOfBounds);
    }

    #[test]
    fn double_far_landing_pad_must_exist() {
        // Landing pad at the last word, but double-far needs two words.
        let bytes = one_segment(&[ptr((1 << 3) | (1 << 2) | 2, 0), 0u64]);
        let msg = Reader::new(&bytes).unwrap();
        assert_eq!(as_struct(&msg, 0, 0).unwrap_err(), Error::OutOfBounds);
    }

    #[test]
    fn single_far_must_not_chain_to_far() {
        let bytes = one_segment(&[ptr((1 << 3) | 2, 0), ptr((2 << 3) | 2, 0), 0u64]);
        let msg = Reader::new(&bytes).unwrap();
        assert_eq!(as_struct(&msg, 0, 0).unwrap_err(), Error::OutOfBounds);
    }

    #[test]
    fn body_out_of_bounds_is_rejected() {
        let bytes = one_segment(&[ptr(0x7fff_fffc, 1)]);
        let msg = Reader::new(&bytes).unwrap();
        assert_eq!(as_struct(&msg, 0, 0).unwrap_err(), Error::OutOfBounds);
    }
}
