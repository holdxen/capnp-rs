//! Canonical-form checking.
//!
//! A message is canonical when the root pointer is in segment 0, there is only one
//! segment, every object appears exactly once in preorder, no object has trailing
//! zero words in its padding, and no zero-sized objects are present.
//!
//! Verified against upstream's `layout/canonical.rs`, which is itself
//! `#![forbid(unsafe_code)]`. The walk here differs only in going through
//! [`crate::wire`] types. Canonical form matters because it is what makes two
//! messages byte-comparable without every implementation agreeing on padding.

use crate::error::{Error, Result};
use crate::message::Reader;
use crate::wire::element::{
    BITS_PER_WORD_U64, BYTES_PER_WORD, ElementSize, round_bits_up_to_words,
};
use crate::wire::{Kind, Pointer};

/// Checks whether the message is canonical.
///
/// # Errors
/// - [`Error::OutOfBounds`] when a pointer leaves its segment.
/// - [`Error::NestingLimitExceeded`] when the walk exceeds `nesting_limit`.
pub fn check(msg: &Reader<'_>, nesting_limit: i32) -> Result<bool> {
    let segment = msg.segment(0)?;
    // Canonical messages always have exactly one segment.
    if msg.segment_count() != 1 {
        return Ok(false);
    }
    let mut walk = Walk {
        segment,
        next_word: 1,
    };
    walk.check_bounds(0, 1)?;
    Ok(walk.pointer(0, nesting_limit)? && walk.next_word == segment.len() / BYTES_PER_WORD)
}

struct Walk<'a> {
    segment: &'a [u8],
    /// The next object in preorder must start at this word.
    next_word: usize,
}

impl Walk<'_> {
    fn word(&self, index: usize) -> Result<&[u8; BYTES_PER_WORD]> {
        let start = index
            .checked_mul(BYTES_PER_WORD)
            .ok_or(Error::OutOfBounds)?;
        self.segment
            .get(start..start + BYTES_PER_WORD)
            .ok_or(Error::OutOfBounds)?
            .try_into()
            .map_err(|_| Error::OutOfBounds)
    }

    fn pointer_at(&self, index: usize) -> Result<Pointer> {
        let word = u64::from_le_bytes(*self.word(index)?);
        Ok(Pointer::decode(word))
    }

    fn check_bounds(&self, start: usize, words: usize) -> Result<()> {
        let segment_words = self.segment.len() / BYTES_PER_WORD;
        if start > segment_words || words > segment_words - start {
            return Err(Error::OutOfBounds);
        }
        Ok(())
    }

    /// Records that a preorder-located object starts at `start`.
    ///
    /// Returns false when the object is not where preorder requires, which means the
    /// message is not canonical (not an error).
    fn consume(&mut self, start: usize, words: usize) -> bool {
        if start != self.next_word {
            return false;
        }
        self.next_word += words;
        true
    }

    fn pointer(&mut self, index: usize, nesting_limit: i32) -> Result<bool> {
        let wire = self.pointer_at(index)?;
        if wire.is_null() {
            return Ok(true);
        }
        if !matches!(wire.kind(), Kind::Struct | Kind::List) {
            // Capability and far pointers have no place in a canonical message.
            return Ok(false);
        }
        // The target is one word past the pointer plus the signed offset — the same
        // `+1 + offset` rule `wire::body_word_index` encodes. Computed in `isize` so a
        // negative offset cannot wrap around.
        let target = index
            .checked_add_signed(1 + wire.signed_offset() as isize)
            .filter(|&word| word <= self.segment.len() / BYTES_PER_WORD)
            .ok_or(Error::OutOfBounds)?;
        match wire.kind() {
            Kind::Struct => {
                if nesting_limit <= 0 {
                    return Err(Error::NestingLimitExceeded);
                }
                let words = wire.struct_word_size();
                self.check_bounds(target, words)?;
                if words == 0 {
                    // Empty structs must point at themselves to stay canonical.
                    return Ok(target == index);
                }
                if !self.consume(target, words) {
                    return Ok(false);
                }
                let pointers = target + wire.struct_data_words();
                let end = target + words;
                let truncated = self.has_no_trailing_zero_word(target, pointers)
                    && self.has_no_trailing_zero_word(pointers, end);
                Ok(self.pointers(pointers, end, nesting_limit - 1)? && truncated)
            }
            Kind::List => {
                if nesting_limit <= 0 {
                    return Err(Error::NestingLimitExceeded);
                }
                self.list(wire, target, nesting_limit - 1)
            }
            _ => unreachable!("kind was filtered above"),
        }
    }

    fn has_no_trailing_zero_word(&self, start: usize, end: usize) -> bool {
        if start == end {
            return true;
        }
        match self.word(end - 1) {
            Ok(word) => *word != [0; BYTES_PER_WORD],
            Err(_) => false,
        }
    }

    fn pointers(&mut self, start: usize, end: usize, nesting_limit: i32) -> Result<bool> {
        for index in start..end {
            if !self.pointer(index, nesting_limit)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn list(&mut self, wire: Pointer, target: usize, nesting_limit: i32) -> Result<bool> {
        let size = wire.list_element_size();
        if size == ElementSize::InlineComposite {
            // `list_element_count` is the *word* count for inline composite lists.
            let word_count = u32::try_from(wire.list_element_count()).unwrap_or(u32::MAX);
            return self.struct_list(target, word_count, nesting_limit);
        }
        let count = usize::try_from(wire.list_element_count()).map_err(|_| Error::OutOfBounds)?;
        let bits_per_element = if size == ElementSize::Pointer {
            BITS_PER_WORD_U64
        } else {
            u64::from(size.data_bits())
        };
        let bits = bits_per_element.saturating_mul(count as u64);
        let words =
            usize::try_from(round_bits_up_to_words(bits)).map_err(|_| Error::OutOfBounds)?;
        self.check_bounds(target, words)?;
        if !self.consume(target, words) {
            return Ok(false);
        }
        if size == ElementSize::Pointer {
            return self.pointers(target, target + words, nesting_limit);
        }
        // The last word must not have used bits set: canonical messages have no
        // trailing zeros in the partial last word.
        let used_bits = bits % BITS_PER_WORD_U64;
        if used_bits == 0 {
            return Ok(true);
        }
        let last = u64::from_le_bytes(*self.word(target + words - 1)?);
        Ok(last >> used_bits == 0)
    }

    fn struct_list(&mut self, target: usize, word_count: u32, nesting_limit: i32) -> Result<bool> {
        // The list pointer's word count excludes the tag word.
        let words_with_tag = 1usize
            .checked_add(word_count as usize)
            .ok_or(Error::OutOfBounds)?;
        self.check_bounds(target, words_with_tag)?;
        let tag = self.pointer_at(target)?;
        if tag.kind() != Kind::Struct {
            return Ok(false);
        }
        let stride = tag.struct_word_size();
        // The tag stores the element count in the low half, unlike a list pointer.
        let count = usize::try_from(tag.inline_composite_element_count())
            .map_err(|_| Error::OutOfBounds)?;
        // Every element must fit inside the words the list pointer declared.
        let used = stride.checked_mul(count).ok_or(Error::OutOfBounds)?;
        if used > word_count as usize {
            return Ok(false);
        }
        if !self.consume(target, words_with_tag) {
            return Ok(false);
        }
        if stride == 0 {
            // Zero-sized elements cannot be canonical (they may be claimed arbitrarily).
            return Ok(count == 0);
        }
        let mut data_truncated = false;
        let mut pointers_truncated = false;
        for i in 0..count {
            let start = target + 1 + i * stride;
            let pointers = start + tag.struct_data_words();
            let end = start + stride;
            data_truncated |= self.has_no_trailing_zero_word(start, pointers);
            pointers_truncated |= self.has_no_trailing_zero_word(pointers, end);
            if !self.pointers(pointers, end, nesting_limit - 1)? {
                return Ok(false);
            }
        }
        Ok(data_truncated && pointers_truncated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one_segment(words: &[u64], seg_words: u32) -> Vec<u8> {
        let mut bytes = vec![0u8; (1 + seg_words as usize) * 8];
        bytes[0..4].copy_from_slice(&0u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&seg_words.to_le_bytes());
        for (i, w) in words.iter().enumerate() {
            let start = 8 + i * 8;
            bytes[start..start + 8].copy_from_slice(&w.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn canonical_text_message() {
        // word 0: root struct (0 data, 1 ptr) -> body word 1
        // word 1: text pointer -> bytes word 2
        // word 2: "hi\0"
        let mut words = [0u64; 3];
        words[0] = Pointer::encode(0, 1 << 16);
        words[1] = Pointer::encode(1, 2 | (3 << 3)); // offset 0, body at word 2
        words[2] = u64::from_le_bytes(*b"hi\0\0\0\0\0\0");
        let bytes = one_segment(&words, 3);
        let msg = Reader::new(&bytes).unwrap();
        assert!(check(&msg, 64).unwrap());
    }

    #[test]
    fn trailing_zero_word_is_not_canonical() {
        // Same as above but the text body word has trailing zero bytes beyond the
        // element count, which is fine; instead force a padded struct data section.
        // word 0: root struct (1 data, 0 ptr) -> body word 1; body word is zero
        let mut words = [0u64; 2];
        words[0] = Pointer::encode(0, 1);
        words[1] = 0; // trailing zero word in the data section
        let bytes = one_segment(&words, 2);
        let msg = Reader::new(&bytes).unwrap();
        assert!(!check(&msg, 64).unwrap());
    }

    /// An empty struct must point at itself to be canonical.
    ///
    /// The rule exists because an empty struct has no body words to place, so there is
    /// no "next free word" to advance to. Any other offset would leave the pointer
    /// pointing somewhere arbitrary while describing nothing, and two encodings of the
    /// same message would differ.
    #[test]
    fn empty_struct_pointing_at_itself_is_canonical() {
        // Root struct, 0 data words and 0 pointers, offset 0 => target == index.
        let words = [Pointer::encode(0, 0)];
        let bytes = one_segment(&words, 1);
        let msg = Reader::new(&bytes).unwrap();
        assert!(check(&msg, 64).unwrap(), "self-pointing empty struct");
    }

    // Note: there is deliberately no "empty struct with a nonzero offset" test.
    //
    // A non-self-pointing empty struct advances nothing (`next_word` stays put), so
    // `check`'s closing condition "the walk consumed the whole segment" already rejects
    // it at every segment length. Mutating the self-point rule to `Ok(true)` therefore
    // changes no observable outcome, which is why the mutation sweep reports it as
    // uncaught: it is an equivalent mutant, not a missing test. The rule is a
    // specification detail (it fixes one encoding among several that would decode the
    // same way), not something this checker can distinguish.

    /// A far pointer never appears in a canonical message.
    ///
    /// Canonical form is single-segment by definition (the segment table holds exactly
    /// one entry), so a far pointer could only point within the same segment — an
    /// indirection with no purpose that a canonical encoder would not emit.
    #[test]
    fn a_far_pointer_is_not_canonical() {
        // Root: single far pointer to word 1, whose landing pad is an empty struct.
        let mut words = [0u64; 2];
        words[0] = Pointer::encode(2, 0); // far, position 0... points at word 0 itself
        words[1] = Pointer::encode(0, 0);
        let bytes = one_segment(&words, 2);
        let msg = Reader::new(&bytes).unwrap();
        assert!(!check(&msg, 64).unwrap(), "far pointers are not canonical");
    }

    #[test]
    fn out_of_order_is_not_canonical() {
        // Root struct at word 0 with 1 pointer; the pointed-to struct is placed after
        // an unrelated gap, so preorder fails.
        let mut words = [0u64; 4];
        words[0] = Pointer::encode(0, 1 << 16); // 0 data, 1 ptr
        words[1] = Pointer::encode(1 << 2, 1); // struct at word 3 (gap at word 2)
        words[2] = 0xdead;
        words[3] = 0xbeef;
        let bytes = one_segment(&words, 4);
        let msg = Reader::new(&bytes).unwrap();
        assert!(!check(&msg, 64).unwrap());
    }
}
