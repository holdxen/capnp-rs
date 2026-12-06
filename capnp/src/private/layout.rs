// Copyright (c) 2013-2015 Sandstorm Development Group, Inc. and contributors
// Licensed under the MIT License:
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in
// all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
// THE SOFTWARE.

pub(crate) mod canonical;

use core::mem;

use crate::data;
use crate::private::arena::{BuilderArena, NullArena, ReaderArena, SegmentId};
#[cfg(feature = "alloc")]
use crate::private::capability::ClientHook;
use crate::private::mask::Mask;
use crate::private::primitive::Primitive;
use crate::private::units::*;
use crate::private::zero;
use crate::text;
use crate::{Error, ErrorKind, MessageSize, Result};

pub use self::ElementSize::{
    Bit, Byte, EightBytes, FourBytes, InlineComposite, Pointer, TwoBytes, Void,
};

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ElementSize {
    Void = 0,
    Bit = 1,
    Byte = 2,
    TwoBytes = 3,
    FourBytes = 4,
    EightBytes = 5,
    Pointer = 6,
    InlineComposite = 7,
}

impl ElementSize {
    fn from(val: u8) -> Self {
        match val {
            0 => Self::Void,
            1 => Self::Bit,
            2 => Self::Byte,
            3 => Self::TwoBytes,
            4 => Self::FourBytes,
            5 => Self::EightBytes,
            6 => Self::Pointer,
            7 => Self::InlineComposite,
            _ => panic!("illegal element size: {val}"),
        }
    }
}

pub(crate) fn data_bits_per_element(size: ElementSize) -> BitCount32 {
    match size {
        Void => 0,
        Bit => 1,
        Byte => 8,
        TwoBytes => 16,
        FourBytes => 32,
        EightBytes => 64,
        Pointer => 0,
        InlineComposite => 0,
    }
}

pub(crate) fn pointers_per_element(size: ElementSize) -> WirePointerCount32 {
    match size {
        Pointer => 1,
        _ => 0,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct StructSize {
    pub data: WordCount16,
    pub pointers: WirePointerCount16,
}

impl StructSize {
    /// Total words in the data and pointer sections. Each wire pointer occupies one word.
    pub const fn total(&self) -> WordCount32 {
        self.data as u32 + self.pointers as u32
    }
}

#[repr(u8)]
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum WirePointerKind {
    Struct = 0,
    List = 1,
    Far = 2,
    Other = 3,
}

impl WirePointerKind {
    fn from(val: u8) -> Self {
        match val {
            0 => Self::Struct,
            1 => Self::List,
            2 => Self::Far,
            3 => Self::Other,
            _ => panic!("illegal element size: {val}"),
        }
    }
}

/// A wire pointer as a value. On the wire it is eight bytes; this is the same
/// information as two little-endian `u32`s, decoded and ready to inspect.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct WirePointer {
    /// Lower 32 bits of the wire pointer:
    /// - bits 0-1: [`WirePointerKind`] (0=struct, 1=list, 2=far, 3=other).
    /// - bits 2-31:
    ///   - Struct/list: signed offset in words (from after this pointer).
    ///   - Far: bit 2 = double-far flag, bits 3-31 = unsigned word offset in target segment.
    ///   - Other: 0.
    offset_and_kind: u32,

    /// Upper 32 bits of the wire pointer. Interpretation depends on kind:
    /// - Struct: bits 0-15 = data section size (words), bits 16-31 = pointer count.
    /// - List: bits 0-2 = element size, bits 3-31 = element count (word count if composite).
    /// - Far: bits 0-31 = target segment ID.
    /// - Other (capability): bits 0-31 = capability index in the message.
    upper32bits: u32,
}

impl WirePointer {
    /// The null pointer: eight zero bytes.
    const NULL: Self = Self {
        offset_and_kind: 0,
        upper32bits: 0,
    };

    /// Decodes the wire pointer at the start of `bytes`.
    #[inline]
    fn from_bytes(bytes: &[u8]) -> Self {
        Self {
            offset_and_kind: u32::from_le_bytes(bytes[..4].try_into().unwrap()),
            upper32bits: u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
        }
    }

    /// Decodes the wire pointer at the start of `bytes`, or returns the null pointer
    /// if `bytes` does not hold a full word.
    #[inline]
    fn at(bytes: &[u8]) -> Self {
        match bytes.first_chunk::<BYTES_PER_WORD>() {
            Some(word) => Self::from_bytes(word),
            None => Self::NULL,
        }
    }

    /// Encodes this pointer at the start of `bytes`.
    #[inline]
    fn write_to(self, bytes: &mut [u8]) {
        bytes[..4].copy_from_slice(&self.offset_and_kind.to_le_bytes());
        bytes[4..8].copy_from_slice(&self.upper32bits.to_le_bytes());
    }

    #[inline]
    pub(crate) fn kind(&self) -> WirePointerKind {
        WirePointerKind::from((self.offset_and_kind & 3) as u8)
    }

    #[inline]
    pub(crate) fn is_positional(&self) -> bool {
        (self.offset_and_kind & 2) == 0 // match Struct and List but not Far and Other.
    }

    #[inline]
    pub(crate) fn is_capability(&self) -> bool {
        self.offset_and_kind == WirePointerKind::Other as u32
    }

    #[inline]
    fn offset_in_words(&self) -> i32 {
        1 + (self.offset_and_kind.cast_signed() >> 2)
    }

    /// Checks that the elements fit and returns the number of words they occupy.
    fn check_inline_composite_tag(&self, word_count: u32) -> Result<u32> {
        if self.kind() != WirePointerKind::Struct {
            return Err(Error::from_kind(
                ErrorKind::InlineCompositeListsOfNonStructTypeAreNotSupported,
            ));
        }
        let used_words = u64::from(self.inline_composite_list_element_count())
            * u64::from(self.struct_word_size());
        if used_words > u64::from(word_count) {
            return Err(Error::from_kind(
                ErrorKind::InlineCompositeListsElementsOverrunItsWordCount,
            ));
        }
        Ok(u32::try_from(used_words).unwrap())
    }

    #[inline]
    pub(crate) fn inline_composite_list_element_count(&self) -> ElementCount32 {
        self.offset_and_kind >> 2
    }

    #[inline]
    pub(crate) fn far_position_in_segment(&self) -> WordCount32 {
        self.offset_and_kind >> 3
    }

    #[inline]
    pub(crate) fn is_double_far(&self) -> bool {
        ((self.offset_and_kind >> 2) & 1) != 0
    }

    #[inline]
    pub(crate) fn struct_data_size(&self) -> WordCount16 {
        (self.upper32bits & 0xFFFF) as WordCount16
    }

    #[inline]
    pub(crate) fn struct_ptr_count(&self) -> WordCount16 {
        (self.upper32bits >> 16) as WordCount16
    }

    #[inline]
    pub(crate) fn struct_word_size(&self) -> WordCount32 {
        u32::from(self.struct_data_size())
            + u32::from(self.struct_ptr_count()) * u32::try_from(WORDS_PER_POINTER).unwrap()
    }

    #[inline]
    pub(crate) fn list_element_size(&self) -> ElementSize {
        ElementSize::from((self.upper32bits & 7) as u8)
    }

    #[inline]
    pub(crate) fn list_element_count(&self) -> ElementCount32 {
        self.upper32bits >> 3
    }

    #[inline]
    pub(crate) fn list_inline_composite_word_count(&self) -> WordCount32 {
        self.list_element_count()
    }

    #[inline]
    pub(crate) fn far_segment_id(&self) -> SegmentId {
        self.upper32bits as SegmentId
    }

    #[cfg(feature = "alloc")]
    #[inline]
    pub(crate) fn cap_index(&self) -> u32 {
        self.upper32bits
    }

    #[inline]
    pub(crate) fn is_null(&self) -> bool {
        self.offset_and_kind == 0 && self.upper32bits == 0
    }

    /// Makes this a struct or list pointer whose object starts `offset_in_words`
    /// words after the pointer itself.
    #[inline]
    fn set_kind_and_target(&mut self, kind: WirePointerKind, offset_in_words: i32) {
        self.offset_and_kind = (((offset_in_words - 1) << 2) as u32) | (kind as u32);
    }

    /// A new struct or list pointer with no size information, whose object starts
    /// `offset_in_words` words after the pointer itself.
    #[inline]
    fn with_kind_and_target(kind: WirePointerKind, offset_in_words: i32) -> Self {
        let mut pointer = Self::NULL;
        pointer.set_kind_and_target(kind, offset_in_words);
        pointer
    }

    /// A new far pointer to the landing pad at word `pos` of segment `segment_id`.
    #[inline]
    fn far(is_double_far: bool, pos: WordCount32, segment_id: SegmentId) -> Self {
        let mut pointer = Self::NULL;
        pointer.set_far(is_double_far, pos);
        pointer.set_far_segment_id(segment_id);
        pointer
    }

    #[inline]
    fn set_kind_with_zero_offset(&mut self, kind: WirePointerKind) {
        self.offset_and_kind = kind as u32;
    }

    #[inline]
    fn set_kind_and_target_for_empty_struct(&mut self) {
        //# This pointer points at an empty struct. Assuming the
        //# WirePointer itself is in-bounds, we can set the target to
        //# point either at the WirePointer itself or immediately after
        //# it. The latter would cause the WirePointer to be "null"
        //# (since for an empty struct the upper 32 bits are going to
        //# be zero). So we set an offset of -1, as if the struct were
        //# allocated immediately before this pointer, to distinguish
        //# it from null.

        self.offset_and_kind = 0xfffffffc;
    }

    #[inline]
    fn set_kind_and_inline_composite_list_element_count(
        &mut self,
        kind: WirePointerKind,
        element_count: ElementCount32,
    ) {
        self.offset_and_kind = (element_count << 2) | (kind as u32);
    }

    #[inline]
    fn set_far(&mut self, is_double_far: bool, pos: WordCount32) {
        self.offset_and_kind =
            (pos << 3) | (u32::from(is_double_far) << 2) | WirePointerKind::Far as u32;
    }

    #[inline]
    fn set_far_segment_id(&mut self, si: SegmentId) {
        self.upper32bits = si;
    }

    #[inline]
    #[cfg(feature = "alloc")]
    fn set_cap(&mut self, index: u32) {
        self.offset_and_kind = WirePointerKind::Other as u32;
        self.upper32bits = index;
    }

    #[inline]
    fn set_struct_size(&mut self, size: StructSize) {
        self.upper32bits = u32::from(size.data) | (u32::from(size.pointers) << 16);
    }

    #[inline]
    fn set_struct_size_from_pieces(&mut self, ds: WordCount16, rc: WirePointerCount16) {
        self.set_struct_size(StructSize {
            data: ds,
            pointers: rc,
        })
    }

    #[inline]
    fn set_list_size_and_count(&mut self, es: ElementSize, ec: ElementCount32) {
        assert!(ec < (1 << 29), "Lists are limited to 2**29 elements");
        self.upper32bits = (ec << 3) | (es as u32);
    }

    #[inline]
    fn set_list_inline_composite(&mut self, wc: WordCount32) {
        assert!(
            wc < (1 << 29),
            "Inline composite lists are limited to 2**29 words"
        );
        self.upper32bits = (wc << 3) | (InlineComposite as u32);
    }
}

/// The position of a word in a message under construction: a wire pointer, or the
/// first word of an object. Messages are read through slices, so readers have no
/// need of it.
#[derive(Clone, Copy)]
struct Loc {
    segment_id: u32,
    word: u32,
}

/// The allocated words of a segment in a message under construction. Segment ids on
/// this side are handed out by the arena itself, so they are always valid.
#[inline]
fn builder_segment(arena: &dyn BuilderArena, segment_id: u32) -> &[u8] {
    arena.get_segment_unchecked(segment_id)
}

/// The same, for callers that already hold a `&dyn ReaderArena`.
#[inline]
fn reader_segment(arena: &dyn ReaderArena, segment_id: u32) -> &[u8] {
    arena
        .get_segment(segment_id)
        .expect("segment id handed out by the arena")
}

/// Reads the wire pointer at `loc`.
#[inline]
fn read_pointer(arena: &dyn BuilderArena, loc: Loc) -> WirePointer {
    WirePointer::at(
        &reader_segment(arena.as_reader(), loc.segment_id)[loc.word as usize * BYTES_PER_WORD..],
    )
}

/// Writes `pointer` to the wire pointer at `loc`.
#[inline]
fn write_pointer(arena: &mut dyn BuilderArena, loc: Loc, pointer: WirePointer) {
    let segment = arena.get_segment_mut(loc.segment_id);
    pointer.write_to(&mut segment[loc.word as usize * BYTES_PER_WORD..]);
}

/// Reads the wire pointer at `loc`, lets `f` change it, and writes it back.
#[inline]
fn update_pointer(arena: &mut dyn BuilderArena, loc: Loc, f: impl FnOnce(&mut WirePointer)) {
    let mut pointer = read_pointer(arena, loc);
    f(&mut pointer);
    write_pointer(arena, loc, pointer);
}

/// Zeroes `bytes` bytes, starting `offset` bytes after the word at `loc`.
fn zero_bytes(arena: &mut dyn BuilderArena, loc: Loc, offset: usize, bytes: usize) {
    let start = loc.word as usize * BYTES_PER_WORD + offset;
    let segment = arena.get_segment_mut(loc.segment_id);
    segment[start..start + bytes].fill(0);
}

/// Zeroes `words` words starting at `loc`.
#[inline]
fn zero_words(arena: &mut dyn BuilderArena, loc: Loc, words: WordCount32) {
    zero_bytes(arena, loc, 0, words as usize * BYTES_PER_WORD);
}

/// Copies `bytes` bytes from `src` to `dst`. The source starts `src_offset` bytes after
/// the word at `src`; the destination starts at the word at `dst`. The two ranges must
/// not overlap.
fn copy_bytes(arena: &mut dyn BuilderArena, src: Loc, src_offset: usize, dst: Loc, bytes: usize) {
    if bytes == 0 {
        return;
    }
    let src_start = src.word as usize * BYTES_PER_WORD + src_offset;
    let dst_start = dst.word as usize * BYTES_PER_WORD;
    if src.segment_id == dst.segment_id {
        let segment = arena.get_segment_mut(src.segment_id);
        segment.copy_within(src_start..src_start + bytes, dst_start);
    } else {
        // The arena hands out one segment slice at a time, so go through the stack.
        const CHUNK_BYTES: usize = 64 * BYTES_PER_WORD;
        let mut buffer = [0u8; CHUNK_BYTES];
        let mut done = 0;
        while done < bytes {
            let chunk = core::cmp::min(CHUNK_BYTES, bytes - done);
            buffer[..chunk].copy_from_slice(
                &reader_segment(arena.as_reader(), src.segment_id)
                    [src_start + done..src_start + done + chunk],
            );
            arena.get_segment_mut(dst.segment_id)[dst_start + done..dst_start + done + chunk]
                .copy_from_slice(&buffer[..chunk]);
            done += chunk;
        }
    }
}

/// Copies `words` words from `src` to `dst`. The two ranges must not overlap.
#[inline]
fn copy_words(arena: &mut dyn BuilderArena, src: Loc, dst: Loc, words: WordCount32) {
    copy_bytes(arena, src, 0, dst, words as usize * BYTES_PER_WORD);
}

/// The rest of its segment, starting at the word at `loc`.
#[inline]
fn segment_slice(arena: &mut dyn BuilderArena, loc: Loc) -> &mut [u8] {
    &mut arena.get_segment_mut(loc.segment_id)[loc.word as usize * BYTES_PER_WORD..]
}

#[inline]
fn out_of_bounds() -> Error {
    Error::from_kind(ErrorKind::MessageContainsOutOfBoundsPointer)
}

/// Returns the first `words` words of `bytes`, which is the rest of a segment starting
/// at some object, after charging the read limit for them.
#[inline]
fn bounds_check<'a>(
    budget: &mut crate::message::Budget,
    bytes: &'a [u8],
    words: u64,
) -> Result<&'a [u8]> {
    let Some(end) = usize::try_from(words * BYTES_PER_WORD as u64)
        .ok()
        .filter(|&end| end <= bytes.len())
    else {
        return Err(out_of_bounds());
    };
    budget.can_read(end / BYTES_PER_WORD)?;
    Ok(&bytes[..end])
}

/// The object of a struct or list pointer stored at the start of `pointer`, where `pointer`
/// is the rest of its segment from the pointer's word: the object starts `offset_in_words()`
/// words after that word. An object of zero words is allowed to start one word past the end
/// of its segment, so the result may be empty.
#[inline]
fn pointer_target<'a>(
    arena: &'a dyn ReaderArena,
    segment_id: u32,
    pointer: &'a [u8],
    reff: WirePointer,
) -> Result<&'a [u8]> {
    let offset_in_words = reff.offset_in_words();
    if offset_in_words >= 0 {
        // The largest positive offset is 2**29 words, which does not fit in a 32-bit
        // `usize`: multiply with checks.
        return usize::try_from(offset_in_words)
            .ok()
            .and_then(|offset| offset.checked_mul(BYTES_PER_WORD))
            .and_then(|start| pointer.get(start..))
            .ok_or_else(out_of_bounds);
    }
    // The object lies before its pointer, i.e. outside `pointer`. Locate the pointer
    // inside its segment to get at the words before it.
    let segment = arena.get_segment(segment_id)?;
    debug_assert!(pointer.as_ptr() >= segment.as_ptr());
    let pointer_word = (pointer.as_ptr() as usize - segment.as_ptr() as usize) / BYTES_PER_WORD;
    let target = i64::try_from(pointer_word).unwrap() + i64::from(offset_in_words);
    usize::try_from(target)
        .ok()
        .and_then(|word| word.checked_mul(BYTES_PER_WORD))
        .and_then(|start| segment.get(start..))
        .ok_or_else(out_of_bounds)
}

/// The byte offset of the element at `index` in a list whose elements are `step` bits apart.
#[inline]
fn element_offset(index: ElementCount32, step: BitCount32) -> usize {
    usize::try_from((u64::from(index) * u64::from(step)) / BITS_PER_BYTE as u64).unwrap()
}

/// `BITS_PER_BYTE` as a `u64`, for arithmetic on element indices.
const BITS_PER_BYTE_U64: u64 = BITS_PER_BYTE as u64;

static NULL_ARENA: NullArena = NullArena;

#[cfg(feature = "alloc")]
pub type CapTable = alloc::vec::Vec<Option<alloc::boxed::Box<dyn ClientHook>>>;

#[cfg(not(feature = "alloc"))]
pub struct CapTable;

/// The capability table of a reader that has not been imbued with one.
#[cfg(feature = "alloc")]
const EMPTY_CAP_TABLE: &CapTable = &CapTable::new();

#[cfg(not(feature = "alloc"))]
const EMPTY_CAP_TABLE: &CapTable = &CapTable;

#[cfg(feature = "alloc")]
fn extract_cap(cap_table: &CapTable, index: usize) -> Option<alloc::boxed::Box<dyn ClientHook>> {
    cap_table
        .get(index)
        .and_then(Option::as_ref)
        .map(|hook| hook.add_ref())
}

#[cfg(feature = "alloc")]
fn inject_cap(cap_table: Option<&mut CapTable>, cap: alloc::boxed::Box<dyn ClientHook>) -> usize {
    let Some(cap_table) = cap_table else {
        panic!(
            "Called inject_cap() on a null capability table. You need \
             to call imbue_mut() on this message before adding capabilities."
        );
    };
    cap_table.push(Some(cap));
    cap_table.len() - 1
}

mod wire_helpers {
    use crate::data;
    use crate::private::arena::*;
    #[cfg(feature = "alloc")]
    use crate::private::capability::ClientHook;
    use crate::private::layout::CapTable;
    use crate::private::layout::ElementSize::*;
    use crate::private::layout::Loc;
    #[cfg(feature = "alloc")]
    use crate::private::layout::extract_cap;
    #[cfg(feature = "alloc")]
    use crate::private::layout::inject_cap;
    use crate::private::layout::{
        ElementSize, ListBuilder, ListReader, PointerReader, StructBuilder, StructReader,
        StructSize, WirePointer, WirePointerKind,
    };
    use crate::private::layout::{
        bounds_check, builder_segment, copy_bytes, copy_words, data_bits_per_element,
        out_of_bounds, pointer_target, pointers_per_element, read_pointer, segment_slice,
        update_pointer, write_pointer, zero_bytes, zero_words,
    };
    use crate::private::units::*;
    use crate::text;
    use crate::{Error, ErrorKind, MessageSize, Result};

    const BITS_PER_BYTE_U64: u64 = BITS_PER_BYTE as u64;
    const BYTES_PER_WORD_U64: u64 = BYTES_PER_WORD as u64;

    #[inline]
    pub(crate) fn round_bytes_up_to_words(bytes: ByteCount32) -> WordCount32 {
        //# This code assumes 64-bit words.
        (bytes + 7) / u32::try_from(BYTES_PER_WORD).unwrap()
    }

    //# The maximum object size is 4GB - 1 byte. If measured in bits,
    //# this would overflow a 32-bit counter, so we need to accept
    //# BitCount64. However, 32 bits is enough for the returned
    //# ByteCounts and WordCounts.
    #[inline]
    pub(crate) fn round_bits_up_to_words(bits: BitCount64) -> WordCount32 {
        //# This code assumes 64-bit words.
        WordCount32::try_from((bits + 63) / (BITS_PER_WORD as u64)).unwrap()
    }

    #[inline]
    pub(crate) fn round_bits_up_to_bytes(bits: BitCount64) -> ByteCount32 {
        ByteCount32::try_from((bits + 7) / (BITS_PER_BYTE as u64)).unwrap()
    }

    #[inline]
    pub(crate) fn amplified_read(
        budget: &mut crate::message::Budget,
        virtual_amount: u64,
    ) -> Result<()> {
        budget.can_read(usize::try_from(virtual_amount).unwrap())
    }

    /// Allocates `amount` words for the object pointed at by `reff`, zeroing whatever
    /// it pointed at before. Returns the location of the new object and the location
    /// of the wire pointer that carries its type information.
    #[inline]
    pub(crate) fn allocate(
        arena: &mut dyn BuilderArena,
        reff: Loc,
        amount: WordCount32,
        kind: WirePointerKind,
    ) -> (Loc, Loc) {
        if !read_pointer(arena, reff).is_null() {
            zero_object(arena, reff);
        }

        if amount == 0 && kind == WirePointerKind::Struct {
            update_pointer(arena, reff, |p| p.set_kind_and_target_for_empty_struct());
            return (reff, reff);
        }

        match arena.allocate(reff.segment_id, amount) {
            None => {
                //# Need to allocate in a different segment. We'll need to
                //# allocate an extra pointer worth of space to act as
                //# the landing pad for a far pointer.

                let amount_plus_ref = amount + u32::try_from(POINTER_SIZE_IN_WORDS).unwrap();
                let (segment_id, word_idx) = arena.allocate_anywhere(amount_plus_ref);

                //# Set up the original pointer to be a far pointer to
                //# the new segment.
                update_pointer(arena, reff, |p| {
                    p.set_far(false, word_idx);
                    p.set_far_segment_id(segment_id);
                });

                //# Initialize the landing pad to indicate that the
                //# data immediately follows the pad.
                let landing_pad = Loc {
                    segment_id,
                    word: word_idx,
                };
                let target = Loc {
                    segment_id,
                    word: word_idx + 1,
                };
                write_pointer(
                    arena,
                    landing_pad,
                    WirePointer::with_kind_and_target(kind, 1),
                );
                (target, landing_pad)
            }
            Some(idx) => {
                let target = Loc {
                    segment_id: reff.segment_id,
                    word: idx,
                };
                update_pointer(arena, reff, |p| {
                    p.set_kind_and_target(
                        kind,
                        i32::try_from(i64::from(idx) - i64::from(reff.word)).unwrap(),
                    )
                });
                (target, reff)
            }
        }
    }

    /// If the wire pointer at `reff` is a far pointer, follows it. On return, the
    /// second location holds a wire pointer with the type information about the target
    /// object, and the first is the target object itself. The caller must NOT assume
    /// that the target is `offset_in_words()` words after the pointer, as the pointer
    /// may be only a tag.
    ///
    /// If `reff` is not a far pointer, this simply returns `ref_target`. Usually,
    /// `ref_target` is where the pointer at `reff` points, but it may not be in cases
    /// where `reff` is only a tag.
    #[inline]
    pub(crate) fn follow_builder_fars(
        arena: &mut dyn BuilderArena,
        reff: Loc,
        ref_target: Loc,
    ) -> Result<(Loc, Loc)> {
        let pointer = read_pointer(arena, reff);
        if pointer.kind() == WirePointerKind::Far {
            let pad = Loc {
                segment_id: pointer.far_segment_id(),
                word: pointer.far_position_in_segment(),
            };
            if !pointer.is_double_far() {
                let pad_pointer = read_pointer(arena, pad);
                Ok((target_of(pad, pad_pointer), pad))
            } else {
                //# Landing pad is another far pointer. It is followed by a
                //# tag describing the pointed-to object.
                let tag = Loc {
                    segment_id: pad.segment_id,
                    word: pad.word + 1,
                };

                let pad_pointer = read_pointer(arena, pad);
                let target = Loc {
                    segment_id: pad_pointer.far_segment_id(),
                    word: pad_pointer.far_position_in_segment(),
                };
                Ok((target, tag))
            }
        } else {
            Ok((ref_target, reff))
        }
    }

    /// Where the object of the struct or list pointer `pointer` at `loc` starts.
    #[inline]
    fn target_of(loc: Loc, pointer: WirePointer) -> Loc {
        let word = i64::from(loc.word) + i64::from(pointer.offset_in_words());
        Loc {
            segment_id: loc.segment_id,
            word: u32::try_from(word).expect("object of a pointer written by this builder"),
        }
    }

    /// Follows a wire pointer to get a triple containing:
    ///   - the pointed-to object, as the rest of its segment from the object's first word
    ///   - the resolved wire pointer, whose kind is something other than WirePointerKind::Far
    ///   - the segment on which the pointed-to object lives
    ///
    /// The object has not been bounds checked. Like `pointer_target()`, this may return
    /// an empty slice for an object of zero words that starts one word past the end of
    /// its segment.
    #[inline]
    pub(crate) fn follow_fars<'a>(
        arena: &'a dyn ReaderArena,
        budget: &mut crate::message::Budget,
        segment_id: u32,
        pointer: &'a [u8],
    ) -> Result<(&'a [u8], WirePointer, u32)> {
        let reff = WirePointer::at(pointer);
        if reff.kind() != WirePointerKind::Far {
            return Ok((
                pointer_target(arena, segment_id, pointer, reff)?,
                reff,
                segment_id,
            ));
        }

        let far_segment_id = reff.far_segment_id();
        let segment = arena.get_segment(far_segment_id)?;
        // `far_position_in_segment()` is attacker-controlled, so the landing pad is
        // bounds checked before it is read.
        let pad = segment
            .get(
                usize::try_from(u64::from(reff.far_position_in_segment()) * BYTES_PER_WORD_U64)
                    .unwrap_or(usize::MAX)..,
            )
            .ok_or_else(out_of_bounds)?;
        let pad_words: u64 = if reff.is_double_far() { 2 } else { 1 };
        // Check and charge for the pad, but keep the whole rest of the segment: the
        // pad's own pointer is followed from here.
        bounds_check(budget, pad, pad_words)?;

        let pad_pointer = WirePointer::from_bytes(pad);
        if !reff.is_double_far() {
            Ok((
                pointer_target(arena, far_segment_id, pad, pad_pointer)?,
                pad_pointer,
                far_segment_id,
            ))
        } else {
            // Landing pad is another far pointer. It is followed by a tag describing the
            // pointed-to object.

            let tag = WirePointer::from_bytes(&pad[BYTES_PER_WORD..]);
            let double_far_segment_id = pad_pointer.far_segment_id();
            let segment = arena.get_segment(double_far_segment_id)?;
            // The target's position is attacker-controlled too. Callers bounds check
            // the object before they read it, but a zero-length object may legitimately
            // start one word past the end of the segment, so that check accepts an
            // empty slice: reject anything further out here.
            let start = u64::from(pad_pointer.far_position_in_segment()) * BYTES_PER_WORD_U64;
            if start > segment.len() as u64 {
                return Err(out_of_bounds());
            }
            let start = usize::try_from(start).unwrap();
            Ok((&segment[start..], tag, double_far_segment_id))
        }
    }

    /// Zeroes out the pointed-to object. Use when the pointer is about to be
    /// overwritten, making the target object no longer reachable.
    pub(crate) fn zero_object(arena: &mut dyn BuilderArena, reff: Loc) {
        let pointer = read_pointer(arena, reff);
        match pointer.kind() {
            WirePointerKind::Struct | WirePointerKind::List | WirePointerKind::Other => {
                zero_object_helper(arena, target_of(reff, pointer), reff)
            }
            WirePointerKind::Far => {
                let pad = Loc {
                    segment_id: pointer.far_segment_id(),
                    word: pointer.far_position_in_segment(),
                };

                if pointer.is_double_far() {
                    let pad_pointer = read_pointer(arena, pad);
                    let target = Loc {
                        segment_id: pad_pointer.far_segment_id(),
                        word: pad_pointer.far_position_in_segment(),
                    };
                    let tag = Loc {
                        segment_id: pad.segment_id,
                        word: pad.word + 1,
                    };
                    zero_object_helper(arena, target, tag);

                    zero_words(arena, pad, 2);
                } else {
                    zero_object(arena, pad);
                    zero_words(arena, pad, 1);
                }
            }
        }
    }

    /// Zeroes out the object at `ptr`, whose type is described by the wire pointer at `tag`.
    fn zero_object_helper(arena: &mut dyn BuilderArena, ptr: Loc, tag: Loc) {
        let tag_pointer = read_pointer(arena, tag);
        match tag_pointer.kind() {
            WirePointerKind::Other => {
                panic!("Don't know how to handle OTHER")
            }
            WirePointerKind::Struct => {
                let pointer_section = Loc {
                    segment_id: ptr.segment_id,
                    word: ptr.word + u32::from(tag_pointer.struct_data_size()),
                };

                let count = u32::from(tag_pointer.struct_ptr_count());
                for i in 0..count {
                    zero_object(
                        arena,
                        Loc {
                            segment_id: pointer_section.segment_id,
                            word: pointer_section.word + i,
                        },
                    );
                }
                zero_words(arena, ptr, tag_pointer.struct_word_size());
            }
            WirePointerKind::List => match tag_pointer.list_element_size() {
                Void => {}
                Bit | Byte | TwoBytes | FourBytes | EightBytes => {
                    let words = round_bits_up_to_words(
                        u64::from(tag_pointer.list_element_count())
                            * u64::from(data_bits_per_element(tag_pointer.list_element_size())),
                    );
                    zero_words(arena, ptr, words);
                }
                Pointer => {
                    let count = tag_pointer.list_element_count();
                    for i in 0..count {
                        zero_object(
                            arena,
                            Loc {
                                segment_id: ptr.segment_id,
                                word: ptr.word + i,
                            },
                        );
                    }
                    zero_words(arena, ptr, count);
                }
                InlineComposite => {
                    let element_tag = read_pointer(arena, ptr);

                    assert!(
                        element_tag.kind() == WirePointerKind::Struct,
                        "Don't know how to handle non-STRUCT inline composite"
                    );

                    let data_size = u32::from(element_tag.struct_data_size());
                    let pointer_count = element_tag.struct_ptr_count();
                    let mut pos = ptr.word + 1;
                    let count = element_tag.inline_composite_list_element_count();
                    if pointer_count > 0 {
                        for _ in 0..count {
                            pos += data_size;
                            for _ in 0..pointer_count {
                                zero_object(
                                    arena,
                                    Loc {
                                        segment_id: ptr.segment_id,
                                        word: pos,
                                    },
                                );
                                pos += 1;
                            }
                        }
                    }
                    zero_words(arena, ptr, element_tag.struct_word_size() * count + 1);
                }
            },
            WirePointerKind::Far => {
                panic!("Unexpected FAR pointer")
            }
        }
    }

    /// Zero out the pointer itself and, if it is a far pointer, zero the landing pad as
    /// well, but do not zero the object body. Used when upgrading.
    #[inline]
    pub(crate) fn zero_pointer_and_fars(arena: &mut dyn BuilderArena, reff: Loc) {
        let pointer = read_pointer(arena, reff);
        if pointer.kind() == WirePointerKind::Far {
            let pad = Loc {
                segment_id: pointer.far_segment_id(),
                word: pointer.far_position_in_segment(),
            };
            let num_words = if pointer.is_double_far() { 2 } else { 1 };
            zero_words(arena, pad, num_words);
        }
        zero_words(arena, reff, 1);
    }

    pub(crate) fn total_size(
        arena: &dyn ReaderArena,
        budget: &mut crate::message::Budget,
        segment_id: u32,
        reff: &[u8],
        mut nesting_limit: i32,
    ) -> Result<MessageSize> {
        let mut result = MessageSize {
            word_count: 0,
            cap_count: 0,
        };

        if WirePointer::at(reff).is_null() {
            return Ok(result);
        };

        if nesting_limit <= 0 {
            return Err(Error::from_kind(ErrorKind::MessageIsTooDeeplyNested));
        }

        nesting_limit -= 1;

        let (ptr, reff, segment_id) = follow_fars(arena, budget, segment_id, reff)?;

        match reff.kind() {
            WirePointerKind::Struct => {
                bounds_check(budget, ptr, u64::from(reff.struct_word_size()))?;
                result.word_count += u64::from(reff.struct_word_size());

                let pointer_section = &ptr[usize::from(reff.struct_data_size()) * BYTES_PER_WORD..];
                let count: usize = reff.struct_ptr_count() as usize;
                for i in 0..count {
                    result += total_size(
                        arena,
                        budget,
                        segment_id,
                        &pointer_section[i * BYTES_PER_WORD..],
                        nesting_limit,
                    )?;
                }
            }
            WirePointerKind::List => {
                match reff.list_element_size() {
                    Void => {}
                    Bit | Byte | TwoBytes | FourBytes | EightBytes => {
                        let total_words = round_bits_up_to_words(
                            u64::from(reff.list_element_count())
                                * u64::from(data_bits_per_element(reff.list_element_size())),
                        );
                        bounds_check(budget, ptr, u64::from(total_words))?;
                        result.word_count += u64::from(total_words);
                    }
                    Pointer => {
                        let count = reff.list_element_count();
                        bounds_check(budget, ptr, u64::from(count) * WORDS_PER_POINTER as u64)?;
                        result.word_count += u64::from(count) * WORDS_PER_POINTER as u64;

                        for i in 0..count as usize {
                            result += total_size(
                                arena,
                                budget,
                                segment_id,
                                &ptr[i * BYTES_PER_WORD..],
                                nesting_limit,
                            )?;
                        }
                    }
                    InlineComposite => {
                        let word_count = reff.list_inline_composite_word_count();
                        bounds_check(
                            budget,
                            ptr,
                            u64::from(word_count) + POINTER_SIZE_IN_WORDS as u64,
                        )?;

                        let element_tag = WirePointer::at(ptr);
                        let count = element_tag.inline_composite_list_element_count();

                        if element_tag.kind() != WirePointerKind::Struct {
                            return Err(Error::from_kind(
                                ErrorKind::CantHandleNonStructInlineComposite,
                            ));
                        }

                        let actual_size =
                            u64::from(element_tag.struct_word_size()) * u64::from(count);
                        if actual_size > u64::from(word_count) {
                            return Err(Error::from_kind(
                                ErrorKind::InlineCompositeListsElementsOverrunItsWordCount,
                            ));
                        }

                        // Count the actual size rather than the claimed word count because
                        // that's what we end up with if we make a copy.
                        result.word_count += actual_size + POINTER_SIZE_IN_WORDS as u64;

                        let data_size = element_tag.struct_data_size();
                        let pointer_count = element_tag.struct_ptr_count();

                        if pointer_count > 0 {
                            let mut pos = BYTES_PER_WORD;
                            for _ in 0..count {
                                pos += data_size as usize * BYTES_PER_WORD;

                                for _ in 0..pointer_count {
                                    result += total_size(
                                        arena,
                                        budget,
                                        segment_id,
                                        &ptr[pos..],
                                        nesting_limit,
                                    )?;
                                    pos += BYTES_PER_WORD;
                                }
                            }
                        }
                    }
                }
            }
            WirePointerKind::Far => {
                return Err(Error::from_kind(ErrorKind::MalformedDoubleFarPointer));
            }
            WirePointerKind::Other => {
                if reff.is_capability() {
                    result.cap_count += 1;
                } else {
                    return Err(Error::from_kind(ErrorKind::UnknownPointerType));
                }
            }
        }

        Ok(result)
    }

    /// Make the pointer at `dst` point to the same object as the pointer at `src`.
    /// Both must reside in the same message, but can be in different segments.
    ///
    /// Caller MUST zero out the source pointer after calling this, to make sure no
    /// later code mistakenly thinks the source location still owns the object.
    /// `transfer_pointer()` doesn't do this zeroing itself because many callers
    /// transfer several pointers in a loop then zero out the whole section.
    pub(crate) fn transfer_pointer(arena: &mut dyn BuilderArena, dst: Loc, src: Loc) {
        // We expect the caller to ensure the target is already null so won't leak.
        assert!(read_pointer(arena, dst).is_null());

        let src_pointer = read_pointer(arena, src);
        if src_pointer.is_null() {
            write_pointer(arena, dst, WirePointer::NULL);
        } else if src_pointer.is_positional() {
            transfer_pointer_split(arena, dst, src, target_of(src, src_pointer));
        } else {
            // A far pointer or a capability: the same words work at the new location.
            write_pointer(arena, dst, src_pointer);
        }
    }

    /// Like `transfer_pointer()`, but `src` is split into the wire pointer at `src_tag`
    /// and the start of its object at `src_ptr`. Particularly useful for OrphanBuilder.
    pub(crate) fn transfer_pointer_split(
        arena: &mut dyn BuilderArena,
        dst: Loc,
        src_tag: Loc,
        src_ptr: Loc,
    ) {
        let tag = read_pointer(arena, src_tag);

        if dst.segment_id == src_tag.segment_id {
            // Same segment, so create a direct pointer.

            if tag.kind() == WirePointerKind::Struct && tag.struct_word_size() == 0 {
                update_pointer(arena, dst, |p| p.set_kind_and_target_for_empty_struct());
            } else {
                update_pointer(arena, dst, |p| {
                    p.set_kind_and_target(
                        tag.kind(),
                        i32::try_from(i64::from(src_ptr.word) - i64::from(dst.word)).unwrap(),
                    );
                    p.upper32bits = tag.upper32bits;
                });
            }
        } else {
            // Need to create a far pointer. Try to allocate it in the same segment as the source,
            // so that it doesn't need to be a double-far.

            match arena.allocate(src_tag.segment_id, 1) {
                None => {
                    //# Darn, need a double-far.
                    let (far_segment_id, word_idx) = arena.allocate_anywhere(2);
                    let landing_pad = Loc {
                        segment_id: far_segment_id,
                        word: word_idx,
                    };

                    write_pointer(
                        arena,
                        landing_pad,
                        WirePointer::far(false, src_ptr.word, src_tag.segment_id),
                    );
                    let mut landing_pad1 = WirePointer::NULL;
                    landing_pad1.set_kind_with_zero_offset(tag.kind());
                    landing_pad1.upper32bits = tag.upper32bits;
                    write_pointer(
                        arena,
                        Loc {
                            word: word_idx + 1,
                            ..landing_pad
                        },
                        landing_pad1,
                    );

                    write_pointer(arena, dst, WirePointer::far(true, word_idx, far_segment_id));
                }
                Some(landing_pad_word) => {
                    //# Simple landing pad is just a pointer.
                    let landing_pad = Loc {
                        segment_id: src_tag.segment_id,
                        word: landing_pad_word,
                    };
                    let mut pad_pointer = tag;
                    pad_pointer.set_kind_and_target(
                        tag.kind(),
                        i32::try_from(i64::from(src_ptr.word) - i64::from(landing_pad_word))
                            .unwrap(),
                    );
                    write_pointer(arena, landing_pad, pad_pointer);

                    write_pointer(
                        arena,
                        dst,
                        WirePointer::far(false, landing_pad_word, src_tag.segment_id),
                    );
                }
            }
        }
    }

    #[inline]
    pub(crate) fn init_struct_pointer<'a>(
        arena: &'a mut dyn BuilderArena,
        reff: Loc,
        cap_table: Option<&'a mut CapTable>,
        size: StructSize,
    ) -> StructBuilder<'a> {
        let (ptr, reff) = allocate(arena, reff, size.total(), WirePointerKind::Struct);
        update_pointer(arena, reff, |p| p.set_struct_size(size));

        StructBuilder {
            arena,
            cap_table,
            segment_id: ptr.segment_id,
            data: ptr.word,
            pointers: ptr.word + u32::from(size.data),
            data_size: u32::from(size.data) * u32::try_from(BITS_PER_WORD).unwrap(),
            pointer_count: size.pointers,
        }
    }

    #[inline]
    pub(crate) fn get_writable_struct_pointer<'a>(
        arena: &'a mut dyn BuilderArena,
        budget: &mut crate::message::Budget,
        reff: Loc,
        mut cap_table: Option<&'a mut CapTable>,
        size: StructSize,
        default: Option<&'a dyn ReaderArena>,
    ) -> Result<StructBuilder<'a>> {
        if read_pointer(arena, reff).is_null()
            && copy_default(arena, budget, reff, cap_table.as_deref_mut(), default)?
        {
            return Ok(init_struct_pointer(arena, reff, cap_table, size));
        }

        let ref_target = target_of(reff, read_pointer(arena, reff));

        // We must verify that the pointer has the right size and potentially upgrade it if not.

        let (old_ptr, old_ref) = follow_builder_fars(arena, reff, ref_target)?;
        let old_pointer = read_pointer(arena, old_ref);
        if old_pointer.kind() != WirePointerKind::Struct {
            return Err(Error::from_kind(
                ErrorKind::MessageContainsNonStructPointerWhereStructPointerWasExpected,
            ));
        }

        let old_data_size = old_pointer.struct_data_size();
        let old_pointer_count = old_pointer.struct_ptr_count();

        if old_data_size < size.data || old_pointer_count < size.pointers {
            //# The space allocated for this struct is too small.
            //# Unlike with readers, we can't just run with it and do
            //# bounds checks at access time, because how would we
            //# handle writes? Instead, we have to copy the struct to a
            //# new space now.

            let new_data_size = ::core::cmp::max(old_data_size, size.data);
            let new_pointer_count = ::core::cmp::max(old_pointer_count, size.pointers);
            let total_size = u32::from(new_data_size)
                + u32::from(new_pointer_count) * u32::try_from(WORDS_PER_POINTER).unwrap();

            //# Don't let allocate() zero out the object just yet.
            zero_pointer_and_fars(arena, reff);

            let (ptr, reff) = allocate(arena, reff, total_size, WirePointerKind::Struct);
            update_pointer(arena, reff, |p| {
                p.set_struct_size_from_pieces(new_data_size, new_pointer_count)
            });

            // Copy data section.
            copy_words(arena, old_ptr, ptr, u32::from(old_data_size));

            //# Copy pointer section.
            for i in 0..u32::from(old_pointer_count) {
                transfer_pointer(
                    arena,
                    Loc {
                        segment_id: ptr.segment_id,
                        word: ptr.word + u32::from(new_data_size) + i,
                    },
                    Loc {
                        segment_id: old_ptr.segment_id,
                        word: old_ptr.word + u32::from(old_data_size) + i,
                    },
                );
            }

            zero_words(
                arena,
                old_ptr,
                u32::from(old_data_size) + u32::from(old_pointer_count),
            );

            Ok(StructBuilder {
                arena,
                cap_table,
                segment_id: ptr.segment_id,
                data: ptr.word,
                pointers: ptr.word + u32::from(new_data_size),
                data_size: u32::from(new_data_size) * u32::try_from(BITS_PER_WORD).unwrap(),
                pointer_count: new_pointer_count,
            })
        } else {
            Ok(StructBuilder {
                arena,
                cap_table,
                segment_id: old_ptr.segment_id,
                data: old_ptr.word,
                pointers: old_ptr.word + u32::from(old_data_size),
                data_size: u32::from(old_data_size) * u32::try_from(BITS_PER_WORD).unwrap(),
                pointer_count: old_pointer_count,
            })
        }
    }

    #[inline]
    pub(crate) fn init_list_pointer<'a>(
        arena: &'a mut dyn BuilderArena,
        reff: Loc,
        cap_table: Option<&'a mut CapTable>,
        element_count: ElementCount32,
        element_size: ElementSize,
    ) -> ListBuilder<'a> {
        assert!(
            element_size != InlineComposite,
            "Should have called initStructListPointer() instead"
        );

        let data_size = data_bits_per_element(element_size);
        let pointer_count = pointers_per_element(element_size);
        let step = data_size + pointer_count * u32::try_from(BITS_PER_POINTER).unwrap();
        let word_count = round_bits_up_to_words(u64::from(element_count) * u64::from(step));
        let (ptr, reff) = allocate(arena, reff, word_count, WirePointerKind::List);

        update_pointer(arena, reff, |p| {
            p.set_list_size_and_count(element_size, element_count)
        });

        ListBuilder {
            arena,
            cap_table,
            segment_id: ptr.segment_id,
            list: ptr.word,
            step,
            element_count,
            element_size,
            struct_data_size: data_size,
            struct_pointer_count: u16::try_from(pointer_count).unwrap(),
        }
    }

    #[inline]
    pub(crate) fn init_struct_list_pointer<'a>(
        arena: &'a mut dyn BuilderArena,
        reff: Loc,
        cap_table: Option<&'a mut CapTable>,
        element_count: ElementCount32,
        element_size: StructSize,
    ) -> ListBuilder<'a> {
        let words_per_element = element_size.total();

        //# Allocate the list, prefixed by a single WirePointer.
        let word_count_u64 = u64::from(element_count) * u64::from(words_per_element);
        assert!(
            word_count_u64 < (1 << 29),
            "Inline composite lists are limited to 2**29 words"
        );
        let word_count: WordCount32 = WordCount32::try_from(word_count_u64).unwrap();
        let (ptr, reff) = allocate(
            arena,
            reff,
            u32::try_from(POINTER_SIZE_IN_WORDS).unwrap() + word_count,
            WirePointerKind::List,
        );

        //# Initialize the pointer.
        update_pointer(arena, reff, |p| p.set_list_inline_composite(word_count));

        let mut tag = WirePointer::NULL;
        tag.set_kind_and_inline_composite_list_element_count(
            WirePointerKind::Struct,
            element_count,
        );
        tag.set_struct_size(element_size);
        write_pointer(arena, ptr, tag);

        ListBuilder {
            arena,
            cap_table,
            segment_id: ptr.segment_id,
            list: ptr.word + u32::try_from(POINTER_SIZE_IN_WORDS).unwrap(),
            step: words_per_element * u32::try_from(BITS_PER_WORD).unwrap(),
            element_count,
            element_size: ElementSize::InlineComposite,
            struct_data_size: u32::from(element_size.data) * u32::try_from(BITS_PER_WORD).unwrap(),
            struct_pointer_count: element_size.pointers,
        }
    }

    /// Copies the default value into the object pointed at by `reff`, which is known
    /// to be null. Returns `true` if there was no default to copy.
    fn copy_default(
        arena: &mut dyn BuilderArena,
        budget: &mut crate::message::Budget,
        reff: Loc,
        cap_table: Option<&mut CapTable>,
        default_value: Option<&dyn ReaderArena>,
    ) -> Result<bool> {
        let Some(d) = default_value else {
            return Ok(true);
        };
        let default_root = PointerReader::get_root_from_arena(d, budget)?;
        if default_root.is_null() {
            return Ok(true);
        }
        deep_copy_pointee(arena, budget, reff, cap_table, default_root, false)?;
        Ok(false)
    }

    #[inline]
    pub(crate) fn get_writable_list_pointer<'a>(
        arena: &'a mut dyn BuilderArena,
        budget: &mut crate::message::Budget,
        orig_ref: Loc,
        mut cap_table: Option<&'a mut CapTable>,
        element_size: ElementSize,
        default_value: Option<&'a dyn ReaderArena>,
    ) -> Result<ListBuilder<'a>> {
        assert!(
            element_size != InlineComposite,
            "Use get_writable_struct_list_pointer() for struct lists"
        );

        if read_pointer(arena, orig_ref).is_null()
            && copy_default(
                arena,
                budget,
                orig_ref,
                cap_table.as_deref_mut(),
                default_value,
            )?
        {
            return Ok(ListBuilder::new_default(arena));
        }

        // We must verify that the pointer has the right size. Unlike in
        // get_writable_struct_list_pointer(), we never need to "upgrade" the data, because this
        // method is called only for non-struct lists, and there is no allowed upgrade path *to* a
        // non-struct list, only *from* them.

        let orig_ref_target = target_of(orig_ref, read_pointer(arena, orig_ref));
        let (mut ptr, reff) = follow_builder_fars(arena, orig_ref, orig_ref_target)?;

        let reff_pointer = read_pointer(arena, reff);
        if reff_pointer.kind() != WirePointerKind::List {
            return Err(Error::from_kind(ErrorKind::ExistingPointerIsNotAList));
        }

        let old_size = reff_pointer.list_element_size();

        if old_size == InlineComposite {
            // The existing element size is InlineComposite, which means that it is at least two
            // words, which makes it bigger than the expected element size. Since fields can only
            // grow when upgraded, the existing data must have been written with a newer version of
            // the protocol. We therefore never need to upgrade the data in this case, but we do
            // need to validate that it is a valid upgrade from what we expected.

            // Read the tag to get the actual element count.
            let tag = read_pointer(arena, ptr);

            if tag.kind() != WirePointerKind::Struct {
                return Err(Error::from_kind(
                    ErrorKind::InlineCompositeListWithNonStructElementsNotSupported,
                ));
            }

            ptr.word += 1;

            let data_size = tag.struct_data_size();
            let pointer_count = tag.struct_ptr_count();

            match element_size {
                Void => {} // Anything is a valid upgrade from Void.
                Bit => {
                    return Err(Error::from_kind(
                        ErrorKind::FoundStructListWhereBitListWasExpected,
                    ));
                }
                Byte | TwoBytes | FourBytes | EightBytes => {
                    if data_size < 1 {
                        return Err(Error::from_kind(
                            ErrorKind::ExistingListValueIsIncompatibleWithExpectedType,
                        ));
                    }
                }
                Pointer => {
                    if pointer_count < 1 {
                        return Err(Error::from_kind(
                            ErrorKind::ExistingListValueIsIncompatibleWithExpectedType,
                        ));
                    }
                    // Adjust the pointer to point at the reference segment.
                    ptr.word += u32::from(data_size);
                }
                InlineComposite => {
                    unreachable!()
                }
            }
            // OK, looks valid.

            Ok(ListBuilder {
                arena,
                cap_table,
                segment_id: ptr.segment_id,
                list: ptr.word,
                element_count: tag.inline_composite_list_element_count(),
                element_size: ElementSize::InlineComposite,
                step: tag.struct_word_size() * u32::try_from(BITS_PER_WORD).unwrap(),
                struct_data_size: u32::from(data_size) * u32::try_from(BITS_PER_WORD).unwrap(),
                struct_pointer_count: pointer_count,
            })
        } else {
            let data_size = data_bits_per_element(old_size);
            let pointer_count = pointers_per_element(old_size);

            if data_size < data_bits_per_element(element_size)
                || pointer_count < pointers_per_element(element_size)
            {
                return Err(Error::from_kind(
                    ErrorKind::ExistingListValueIsIncompatibleWithExpectedType,
                ));
            }

            let step = data_size + pointer_count * u32::try_from(BITS_PER_POINTER).unwrap();

            Ok(ListBuilder {
                arena,
                cap_table,
                segment_id: ptr.segment_id,
                list: ptr.word,
                step,
                element_count: reff_pointer.list_element_count(),
                element_size: old_size,
                struct_data_size: data_size,
                struct_pointer_count: u16::try_from(pointer_count).unwrap(),
            })
        }
    }

    #[inline]
    pub(crate) fn get_writable_struct_list_pointer<'a>(
        arena: &'a mut dyn BuilderArena,
        budget: &mut crate::message::Budget,
        orig_ref: Loc,
        mut cap_table: Option<&'a mut CapTable>,
        element_size: StructSize,
        default_value: Option<&'a dyn ReaderArena>,
    ) -> Result<ListBuilder<'a>> {
        if read_pointer(arena, orig_ref).is_null()
            && copy_default(
                arena,
                budget,
                orig_ref,
                cap_table.as_deref_mut(),
                default_value,
            )?
        {
            return Ok(ListBuilder::new_default(arena));
        }

        // We must verify that the pointer has the right size and potentially upgrade it if not.

        let orig_ref_target = target_of(orig_ref, read_pointer(arena, orig_ref));
        let (mut old_ptr, old_ref) = follow_builder_fars(arena, orig_ref, orig_ref_target)?;

        let old_pointer = read_pointer(arena, old_ref);
        if old_pointer.kind() != WirePointerKind::List {
            return Err(Error::from_kind(ErrorKind::ExistingPointerIsNotAList));
        }

        let old_size = old_pointer.list_element_size();

        if old_size == InlineComposite {
            // Existing list is InlineComposite, but we need to verify that the sizes match.

            let old_tag = read_pointer(arena, old_ptr);
            old_ptr.word += 1;
            if old_tag.kind() != WirePointerKind::Struct {
                return Err(Error::from_kind(
                    ErrorKind::InlineCompositeListWithNonStructElementsNotSupported,
                ));
            }

            let old_data_size = old_tag.struct_data_size();
            let old_pointer_count = old_tag.struct_ptr_count();
            let old_step = u32::from(old_data_size)
                + u32::from(old_pointer_count) * u32::try_from(WORDS_PER_POINTER).unwrap();
            let element_count = old_tag.inline_composite_list_element_count();

            if old_data_size >= element_size.data && old_pointer_count >= element_size.pointers {
                // Old size is at least as large as we need. Ship it.
                return Ok(ListBuilder {
                    arena,
                    cap_table,
                    segment_id: old_ptr.segment_id,
                    list: old_ptr.word,
                    element_count,
                    element_size: ElementSize::InlineComposite,
                    step: old_step * u32::try_from(BITS_PER_WORD).unwrap(),
                    struct_data_size: u32::from(old_data_size)
                        * u32::try_from(BITS_PER_WORD).unwrap(),
                    struct_pointer_count: old_pointer_count,
                });
            }

            // The structs in this list are smaller than expected, probably written using an older
            // version of the protocol. We need to make a copy and expand them.

            let new_data_size = ::core::cmp::max(old_data_size, element_size.data);
            let new_pointer_count = ::core::cmp::max(old_pointer_count, element_size.pointers);
            let new_step = u32::from(new_data_size)
                + u32::from(new_pointer_count) * u32::try_from(WORDS_PER_POINTER).unwrap();

            let total_size_u64 = u64::from(new_step) * u64::from(element_count);
            if total_size_u64 >= (1 << 29) {
                return Err(Error::from_kind(ErrorKind::MessageTooLarge(
                    usize::try_from(total_size_u64).unwrap_or(usize::MAX),
                )));
            }
            let total_size = u32::try_from(total_size_u64).unwrap();

            // Don't let allocate() zero out the object just yet.
            zero_pointer_and_fars(arena, orig_ref);

            let (mut new_ptr, new_ref) = allocate(
                arena,
                orig_ref,
                total_size + u32::try_from(POINTER_SIZE_IN_WORDS).unwrap(),
                WirePointerKind::List,
            );
            update_pointer(arena, new_ref, |p| p.set_list_inline_composite(total_size));

            let mut new_tag = WirePointer::NULL;
            new_tag.set_kind_and_inline_composite_list_element_count(
                WirePointerKind::Struct,
                element_count,
            );
            new_tag.set_struct_size_from_pieces(new_data_size, new_pointer_count);
            write_pointer(arena, new_ptr, new_tag);
            new_ptr.word += 1;

            let mut src = old_ptr;
            let mut dst = new_ptr;
            for _ in 0..element_count {
                // Copy data section.
                copy_words(arena, src, dst, u32::from(old_data_size));

                // Copy pointer section
                for jj in 0..u32::from(old_pointer_count) {
                    transfer_pointer(
                        arena,
                        Loc {
                            segment_id: dst.segment_id,
                            word: dst.word + u32::from(new_data_size) + jj,
                        },
                        Loc {
                            segment_id: src.segment_id,
                            word: src.word + u32::from(old_data_size) + jj,
                        },
                    );
                }

                dst.word += new_step;
                src.word += old_step;
            }

            // Zero out old location, making sure to include the tag word.
            zero_words(
                arena,
                Loc {
                    segment_id: old_ptr.segment_id,
                    word: old_ptr.word - 1,
                },
                old_step * element_count + u32::try_from(POINTER_SIZE_IN_WORDS).unwrap(),
            );

            Ok(ListBuilder {
                arena,
                cap_table,
                segment_id: new_ptr.segment_id,
                list: new_ptr.word,
                element_count,
                element_size: ElementSize::InlineComposite,
                step: new_step * u32::try_from(BITS_PER_WORD).unwrap(),
                struct_data_size: u32::from(new_data_size) * u32::try_from(BITS_PER_WORD).unwrap(),
                struct_pointer_count: new_pointer_count,
            })
        } else {
            // We're upgrading from a non-struct list.

            let old_data_size = data_bits_per_element(old_size);
            let old_pointer_count = pointers_per_element(old_size);
            let old_step =
                old_data_size + old_pointer_count * u32::try_from(BITS_PER_POINTER).unwrap();
            let element_count = old_pointer.list_element_count();

            if old_size == ElementSize::Void {
                // Nothing to copy, just allocate a new list.
                Ok(init_struct_list_pointer(
                    arena,
                    orig_ref,
                    cap_table,
                    element_count,
                    element_size,
                ))
            } else {
                // Upgrade to an inline composite list.

                if old_size == ElementSize::Bit {
                    return Err(Error::from_kind(
                        ErrorKind::FoundBitListWhereStructListWasExpected,
                    ));
                }

                let mut new_data_size = element_size.data;
                let mut new_pointer_count = element_size.pointers;

                if old_size == ElementSize::Pointer {
                    new_pointer_count = ::core::cmp::max(new_pointer_count, 1);
                } else {
                    // Old list contains data elements, so we need at least one word of data.
                    new_data_size = ::core::cmp::max(new_data_size, 1);
                }

                let new_step = u32::from(new_data_size)
                    + u32::from(new_pointer_count) * u32::try_from(WORDS_PER_POINTER).unwrap();

                let total_words_u64 = u64::from(new_step) * u64::from(element_count);
                if total_words_u64 >= (1 << 29) {
                    return Err(Error::from_kind(ErrorKind::MessageTooLarge(
                        usize::try_from(total_words_u64).unwrap_or(usize::MAX),
                    )));
                }
                let total_words = u32::try_from(total_words_u64).unwrap();

                // Don't let allocate() zero out the object just yet.
                zero_pointer_and_fars(arena, orig_ref);

                let (mut new_ptr, new_ref) = allocate(
                    arena,
                    orig_ref,
                    total_words + u32::try_from(POINTER_SIZE_IN_WORDS).unwrap(),
                    WirePointerKind::List,
                );
                update_pointer(arena, new_ref, |p| p.set_list_inline_composite(total_words));

                let mut tag = WirePointer::NULL;
                tag.set_kind_and_inline_composite_list_element_count(
                    WirePointerKind::Struct,
                    element_count,
                );
                tag.set_struct_size_from_pieces(new_data_size, new_pointer_count);
                write_pointer(arena, new_ptr, tag);
                new_ptr.word += 1;

                if old_size == ElementSize::Pointer {
                    let mut dst = Loc {
                        segment_id: new_ptr.segment_id,
                        word: new_ptr.word + u32::from(new_data_size),
                    };
                    let mut src = old_ptr;
                    for _ in 0..element_count {
                        transfer_pointer(arena, dst, src);
                        dst.word += new_step;
                        src.word += 1;
                    }
                } else {
                    let old_byte_step =
                        usize::try_from(old_data_size / u32::try_from(BITS_PER_BYTE).unwrap())
                            .unwrap();
                    for i in 0..element_count {
                        copy_bytes(
                            arena,
                            old_ptr,
                            i as usize * old_byte_step,
                            Loc {
                                segment_id: new_ptr.segment_id,
                                word: new_ptr.word + i * new_step,
                            },
                            old_byte_step,
                        );
                    }
                }

                // Zero out old location.
                zero_bytes(
                    arena,
                    old_ptr,
                    0,
                    usize::try_from(round_bits_up_to_bytes(
                        u64::from(old_step) * u64::from(element_count),
                    ))
                    .unwrap(),
                );

                Ok(ListBuilder {
                    arena,
                    cap_table,
                    segment_id: new_ptr.segment_id,
                    list: new_ptr.word,
                    element_count,
                    element_size: ElementSize::InlineComposite,
                    step: new_step * u32::try_from(BITS_PER_WORD).unwrap(),
                    struct_data_size: u32::from(new_data_size)
                        * u32::try_from(BITS_PER_WORD).unwrap(),
                    struct_pointer_count: new_pointer_count,
                })
            }
        }
    }

    #[inline]
    pub(crate) fn init_text_pointer<'a>(
        arena: &'a mut dyn BuilderArena,
        reff: Loc,
        size: ByteCount32,
    ) -> text::Builder<'a> {
        assert!(size < (1 << 29), "text size too large");

        //# The byte list must include a NUL terminator.
        let byte_size = size + 1;

        //# Allocate the space.
        let (ptr, reff) = allocate(
            arena,
            reff,
            round_bytes_up_to_words(byte_size),
            WirePointerKind::List,
        );

        //# Initialize the pointer.
        update_pointer(arena, reff, |p| p.set_list_size_and_count(Byte, byte_size));

        text::Builder::new(&mut segment_slice(arena, ptr)[..size as usize])
    }

    #[inline]
    pub(crate) fn get_writable_text_pointer<'a>(
        arena: &'a mut dyn BuilderArena,
        budget: &mut crate::message::Budget,
        reff: Loc,
        default: Option<&'a dyn ReaderArena>,
    ) -> Result<text::Builder<'a>> {
        if read_pointer(arena, reff).is_null() {
            match default {
                None => return Ok(text::Builder::new(&mut [])),
                Some(d) => {
                    let default_root = PointerReader::get_root_from_arena(d, budget)?;
                    deep_copy_pointee(
                        arena,
                        budget,
                        reff,
                        Default::default(),
                        default_root,
                        false,
                    )?;
                }
            }
        }

        let ref_target = target_of(reff, read_pointer(arena, reff));
        let (ptr, reff) = follow_builder_fars(arena, reff, ref_target)?;

        let reff_pointer = read_pointer(arena, reff);
        if reff_pointer.kind() != WirePointerKind::List {
            return Err(Error::from_kind(ErrorKind::ExistingPointerIsNotAList));
        }
        if reff_pointer.list_element_size() != Byte {
            return Err(Error::from_kind(
                ErrorKind::ExistingListPointerIsNotByteSized,
            ));
        }

        let count = reff_pointer.list_element_count();
        let start = ptr.word as usize * BYTES_PER_WORD;
        if count == 0 || builder_segment(arena, ptr.segment_id)[start + (count - 1) as usize] != 0 {
            return Err(Error::from_kind(ErrorKind::TextBlobMissingNULTerminator));
        }

        // Subtract 1 from the size for the NUL terminator.
        Ok(text::Builder::with_pos(
            &mut segment_slice(arena, ptr)[..(count - 1) as usize],
            (count - 1) as usize,
        ))
    }

    #[inline]
    pub(crate) fn init_data_pointer<'a>(
        arena: &'a mut dyn BuilderArena,
        reff: Loc,
        size: ByteCount32,
    ) -> data::Builder<'a> {
        //# Allocate the space.
        let (ptr, reff) = allocate(
            arena,
            reff,
            round_bytes_up_to_words(size),
            WirePointerKind::List,
        );

        //# Initialize the pointer.
        update_pointer(arena, reff, |p| p.set_list_size_and_count(Byte, size));

        &mut segment_slice(arena, ptr)[..size as usize]
    }

    #[inline]
    pub(crate) fn get_writable_data_pointer<'a>(
        arena: &'a mut dyn BuilderArena,
        budget: &mut crate::message::Budget,
        reff: Loc,
        default: Option<&'a dyn ReaderArena>,
    ) -> Result<data::Builder<'a>> {
        if read_pointer(arena, reff).is_null() {
            match default {
                None => return Ok(&mut []),
                Some(d) => {
                    let default_root = PointerReader::get_root_from_arena(d, budget)?;
                    deep_copy_pointee(
                        arena,
                        budget,
                        reff,
                        Default::default(),
                        default_root,
                        false,
                    )?;
                }
            }
        }

        let ref_target = target_of(reff, read_pointer(arena, reff));
        let (ptr, reff) = follow_builder_fars(arena, reff, ref_target)?;

        let reff_pointer = read_pointer(arena, reff);
        if reff_pointer.kind() != WirePointerKind::List {
            return Err(Error::from_kind(ErrorKind::ExistingPointerIsNotAList));
        }
        if reff_pointer.list_element_size() != Byte {
            return Err(Error::from_kind(
                ErrorKind::ExistingListPointerIsNotByteSized,
            ));
        }

        Ok(&mut segment_slice(arena, ptr)[..reff_pointer.list_element_count() as usize])
    }

    pub(crate) fn set_struct_pointer(
        arena: &mut dyn BuilderArena,
        budget: &mut crate::message::Budget,
        reff: Loc,
        mut cap_table: Option<&mut CapTable>,
        value: StructReader,
        canonicalize: bool,
    ) -> Result<()> {
        let mut data_size: ByteCount32 = round_bits_up_to_bytes(u64::from(value.data_size));
        let mut ptr_count = value.pointer_count;

        if canonicalize {
            // StructReaders should not have bitwidths other than 1, but let's be safe
            if !(value.data_size == 1
                || value
                    .data_size
                    .is_multiple_of(u32::try_from(BITS_PER_BYTE).unwrap()))
            {
                return Err(Error::from_kind(
                    ErrorKind::StructReaderHadBitwidthOtherThan1,
                ));
            }

            if value.data_size == 1 {
                if !value.get_bool_field(0) {
                    data_size = 0;
                }
            } else {
                'chop: while data_size != 0 {
                    let end = data_size;
                    let mut window = data_size % u32::try_from(BYTES_PER_WORD).unwrap();
                    if window == 0 {
                        window = u32::try_from(BYTES_PER_WORD).unwrap();
                    }
                    let start = end - window;
                    let last_word = &value.get_data_section_as_blob()[start as usize..end as usize];
                    if last_word == [0; 8] {
                        data_size -= window;
                    } else {
                        break 'chop;
                    }
                }
            }

            while ptr_count != 0 && value.get_pointer_field(ptr_count as usize - 1).is_null() {
                ptr_count -= 1;
            }
        }

        let data_words = round_bytes_up_to_words(data_size);
        let total_size: WordCount32 =
            data_words + u32::from(ptr_count) * u32::try_from(WORDS_PER_POINTER).unwrap();

        let (ptr, reff) = allocate(arena, reff, total_size, WirePointerKind::Struct);
        update_pointer(arena, reff, |p| {
            p.set_struct_size_from_pieces(u16::try_from(data_words).unwrap(), ptr_count)
        });

        if value.data_size == 1 {
            // Data size could be made 0 by truncation
            if data_size != 0 {
                segment_slice(arena, ptr)[0] = u8::from(value.get_bool_field(0));
            }
        } else {
            let bytes = data_size as usize;
            segment_slice(arena, ptr)[..bytes].copy_from_slice(&value.data[..bytes]);
        }

        for i in 0..ptr_count as usize {
            deep_copy_pointee(
                arena,
                budget,
                Loc {
                    segment_id: ptr.segment_id,
                    word: ptr.word + data_words + u32::try_from(i).unwrap(),
                },
                cap_table.as_deref_mut(),
                value.get_pointer_field(i),
                canonicalize,
            )?;
        }

        Ok(())
    }

    #[cfg(feature = "alloc")]
    pub(crate) fn set_capability_pointer(
        arena: &mut dyn BuilderArena,
        reff: Loc,
        cap_table: Option<&mut CapTable>,
        cap: alloc::boxed::Box<dyn ClientHook>,
    ) {
        // TODO if ref is not null, zero object.
        let index = u32::try_from(inject_cap(cap_table, cap)).unwrap();
        update_pointer(arena, reff, |p| p.set_cap(index));
    }

    pub(crate) fn set_list_pointer(
        arena: &mut dyn BuilderArena,
        budget: &mut crate::message::Budget,
        reff: Loc,
        mut cap_table: Option<&mut CapTable>,
        value: ListReader,
        canonicalize: bool,
    ) -> Result<()> {
        let total_size =
            round_bits_up_to_words(u64::from(value.element_count) * u64::from(value.step));

        if value.element_size != ElementSize::InlineComposite {
            //# List of non-structs.
            let (ptr, reff) = allocate(arena, reff, total_size, WirePointerKind::List);

            if value.struct_pointer_count == 1 {
                //# List of pointers.
                update_pointer(arena, reff, |p| {
                    p.set_list_size_and_count(Pointer, value.element_count)
                });
                for i in 0..value.element_count {
                    deep_copy_pointee(
                        arena,
                        budget,
                        Loc {
                            segment_id: ptr.segment_id,
                            word: ptr.word + i,
                        },
                        cap_table.as_deref_mut(),
                        value.get_pointer_element(i),
                        canonicalize,
                    )?;
                }
            } else {
                //# List of data.
                let element_size = match value.step {
                    0 => Void,
                    1 => Bit,
                    8 => Byte,
                    16 => TwoBytes,
                    32 => FourBytes,
                    64 => EightBytes,
                    _ => {
                        panic!("invalid list step size: {}", value.step)
                    }
                };

                update_pointer(arena, reff, |p| {
                    p.set_list_size_and_count(element_size, value.element_count)
                });

                // Be careful to avoid copying any bytes past the end of the list.
                // TODO(perf) Is ptr::copy_nonoverlapping faster if word-aligned?
                // If so, then perhaps we should only drop to the byte-index level
                // in the canonicalize=true case.
                let whole_byte_size = usize::try_from(
                    u64::from(value.element_count) * u64::from(value.step) / BITS_PER_BYTE_U64,
                )
                .unwrap();
                segment_slice(arena, ptr)[..whole_byte_size]
                    .copy_from_slice(&value.list[..whole_byte_size]);

                let leftover_bits = u8::try_from(
                    u64::from(value.element_count) * u64::from(value.step) % BITS_PER_BYTE_U64,
                )
                .unwrap();
                if leftover_bits > 0 {
                    let mask: u8 = (1 << leftover_bits) - 1;

                    segment_slice(arena, ptr)[whole_byte_size] = mask & value.list[whole_byte_size];
                }
            }

            Ok(())
        } else {
            //# List of structs.

            let decl_data_size = value.struct_data_size / u32::try_from(BITS_PER_WORD).unwrap();
            let decl_pointer_count = value.struct_pointer_count;

            let mut data_size = 0;
            let mut ptr_count = 0;
            let mut total_size = total_size;

            if canonicalize {
                for ec in 0..value.element_count {
                    let se = value.get_struct_element(ec);
                    let mut local_data_size = decl_data_size;
                    'data_chop: while local_data_size != 0 {
                        let end = local_data_size * u32::try_from(BYTES_PER_WORD).unwrap();
                        let window = u32::try_from(BYTES_PER_WORD).unwrap();
                        let start = end - window;
                        let last_word =
                            &se.get_data_section_as_blob()[start as usize..end as usize];
                        if last_word != [0; 8] {
                            break 'data_chop;
                        } else {
                            local_data_size -= 1;
                        }
                    }
                    if local_data_size > data_size {
                        data_size = local_data_size;
                    }
                    let mut local_ptr_count = decl_pointer_count;
                    while local_ptr_count != 0
                        && se.get_pointer_field(local_ptr_count as usize - 1).is_null()
                    {
                        local_ptr_count -= 1;
                    }
                    if local_ptr_count > ptr_count {
                        ptr_count = local_ptr_count;
                    }
                }
                total_size = (data_size + u32::from(ptr_count)) * value.element_count;
            } else {
                data_size = decl_data_size;
                ptr_count = decl_pointer_count;
            }

            let (ptr, reff) = allocate(
                arena,
                reff,
                total_size + u32::try_from(POINTER_SIZE_IN_WORDS).unwrap(),
                WirePointerKind::List,
            );
            update_pointer(arena, reff, |p| p.set_list_inline_composite(total_size));

            let mut tag = WirePointer::NULL;
            tag.set_kind_and_inline_composite_list_element_count(
                WirePointerKind::Struct,
                value.element_count,
            );
            tag.set_struct_size_from_pieces(u16::try_from(data_size).unwrap(), ptr_count);
            write_pointer(arena, ptr, tag);

            let mut dst_word = ptr.word + u32::try_from(POINTER_SIZE_IN_WORDS).unwrap();
            let mut src = 0usize; // byte offset into `value.list`
            for _ in 0..value.element_count {
                let bytes = data_size as usize * BYTES_PER_WORD;
                segment_slice(
                    arena,
                    Loc {
                        segment_id: ptr.segment_id,
                        word: dst_word,
                    },
                )[..bytes]
                    .copy_from_slice(&value.list[src..src + bytes]);
                dst_word += data_size;
                src += decl_data_size as usize * BYTES_PER_WORD;

                for _ in 0..ptr_count {
                    let src_pr = PointerReader {
                        arena: value.arena,
                        segment_id: value.segment_id,
                        cap_table: value.cap_table,
                        pointer: &value.list[src..],
                        nesting_limit: value.nesting_limit,
                    };
                    deep_copy_pointee(
                        arena,
                        budget,
                        Loc {
                            segment_id: ptr.segment_id,
                            word: dst_word,
                        },
                        cap_table.as_deref_mut(),
                        src_pr,
                        canonicalize,
                    )?;
                    dst_word += 1;
                    src += BYTES_PER_WORD;
                }

                src += usize::from(decl_pointer_count.checked_sub(ptr_count).unwrap())
                    * BYTES_PER_WORD;
            }
            Ok(())
        }
    }

    pub(crate) fn deep_copy_pointee(
        dst_arena: &mut dyn BuilderArena,
        budget: &mut crate::message::Budget,
        dst: Loc,
        dst_cap_table: Option<&mut CapTable>,
        src: PointerReader,
        canonicalize: bool,
    ) -> Result<()> {
        let src_pointer = WirePointer::at(src.pointer);
        if src_pointer.is_null() {
            write_pointer(dst_arena, dst, WirePointer::NULL);
            return Ok(());
        }

        let (mut ptr, src_pointer, src_segment_id) =
            follow_fars(src.arena, budget, src.segment_id, src.pointer)?;

        match src_pointer.kind() {
            WirePointerKind::Struct => {
                if src.nesting_limit <= 0 {
                    return Err(Error::from_kind(
                        ErrorKind::MessageIsTooDeeplyNestedOrContainsCycles,
                    ));
                }

                let object = bounds_check(budget, ptr, u64::from(src_pointer.struct_word_size()))?;

                set_struct_pointer(
                    dst_arena,
                    budget,
                    dst,
                    dst_cap_table,
                    StructReader {
                        arena: src.arena,
                        segment_id: src_segment_id,
                        cap_table: src.cap_table,
                        data: &object[..src_pointer.struct_data_size() as usize * BYTES_PER_WORD],
                        pointers: &ptr[src_pointer.struct_data_size() as usize * BYTES_PER_WORD..],
                        data_size: u32::from(src_pointer.struct_data_size())
                            * u32::try_from(BITS_PER_WORD).unwrap(),
                        pointer_count: src_pointer.struct_ptr_count(),
                        nesting_limit: src.nesting_limit - 1,
                    },
                    canonicalize,
                )
            }
            WirePointerKind::List => {
                let element_size = src_pointer.list_element_size();
                if src.nesting_limit <= 0 {
                    return Err(Error::from_kind(
                        ErrorKind::MessageIsTooDeeplyNestedOrContainsCycles,
                    ));
                }

                if element_size == InlineComposite {
                    let word_count = src_pointer.list_inline_composite_word_count();

                    // Bounds-check before advancing `ptr` (see note in
                    // `read_list_pointer`): `ptr` may be out-of-bounds or
                    // one-past-the-end.
                    let object = bounds_check(
                        budget,
                        ptr,
                        u64::from(word_count) + POINTER_SIZE_IN_WORDS as u64,
                    )?;

                    let tag = WirePointer::from_bytes(object);
                    // Elements are reached through pointers stored inside them, so the list
                    // has to run to the end of the segment, not just to the end of the list.
                    ptr = &ptr[BYTES_PER_WORD..];

                    if tag.kind() != WirePointerKind::Struct {
                        return Err(Error::from_kind(
                            ErrorKind::InlineCompositeListsOfNonStructTypeAreNotSupported,
                        ));
                    }

                    let element_count = tag.inline_composite_list_element_count();
                    let words_per_element = tag.struct_word_size();

                    if u64::from(words_per_element) * u64::from(element_count)
                        > u64::from(word_count)
                    {
                        return Err(Error::from_kind(
                            ErrorKind::InlineCompositeListsElementsOverrunItsWordCount,
                        ));
                    }

                    if words_per_element == 0 {
                        // Watch out for lists of zero-sized structs, which can claim to be
                        // arbitrarily large without having sent actual data.
                        amplified_read(budget, u64::from(element_count))?;
                    }

                    set_list_pointer(
                        dst_arena,
                        budget,
                        dst,
                        dst_cap_table,
                        ListReader {
                            arena: src.arena,
                            segment_id: src_segment_id,
                            cap_table: src.cap_table,
                            list: ptr,
                            element_count,
                            element_size,
                            step: words_per_element * u32::try_from(BITS_PER_WORD).unwrap(),
                            struct_data_size: u32::from(tag.struct_data_size())
                                * u32::try_from(BITS_PER_WORD).unwrap(),
                            struct_pointer_count: tag.struct_ptr_count(),
                            nesting_limit: src.nesting_limit - 1,
                        },
                        canonicalize,
                    )
                } else {
                    let data_size = data_bits_per_element(element_size);
                    let pointer_count = pointers_per_element(element_size);
                    let step = data_size + pointer_count * u32::try_from(BITS_PER_POINTER).unwrap();
                    let element_count = src_pointer.list_element_count();
                    let word_count =
                        round_bits_up_to_words(u64::from(element_count) * u64::from(step));

                    bounds_check(budget, ptr, u64::from(word_count))?;

                    if element_size == Void {
                        // Watch out for lists of void, which can claim to be arbitrarily large
                        // without having sent actual data.
                        amplified_read(budget, u64::from(element_count))?;
                    }

                    set_list_pointer(
                        dst_arena,
                        budget,
                        dst,
                        dst_cap_table,
                        ListReader {
                            arena: src.arena,
                            segment_id: src_segment_id,
                            cap_table: src.cap_table,
                            list: ptr,
                            element_count,
                            element_size,
                            step,
                            struct_data_size: data_size,
                            struct_pointer_count: u16::try_from(pointer_count).unwrap(),
                            nesting_limit: src.nesting_limit - 1,
                        },
                        canonicalize,
                    )
                }
            }
            WirePointerKind::Far => Err(Error::from_kind(ErrorKind::MalformedDoubleFarPointer)),
            WirePointerKind::Other => {
                if !src_pointer.is_capability() {
                    return Err(Error::from_kind(ErrorKind::UnknownPointerType));
                }
                if canonicalize {
                    return Err(Error::from_kind(
                        ErrorKind::CannotCreateACanonicalMessageWithACapability,
                    ));
                }
                #[cfg(feature = "alloc")]
                match extract_cap(src.cap_table, src_pointer.cap_index() as usize) {
                    Some(cap) => {
                        set_capability_pointer(dst_arena, dst, dst_cap_table, cap);
                        Ok(())
                    }
                    None => Err(Error::from_kind(
                        ErrorKind::MessageContainsInvalidCapabilityPointer,
                    )),
                }
                #[cfg(not(feature = "alloc"))]
                Err(Error::from_kind(ErrorKind::UnknownPointerType))
            }
        }
    }

    /// If the wire pointer at `pointer` is null and there is a default value, switches
    /// to the default's root pointer instead. Returns `None` when the pointer is null
    /// and there is no default: the caller then returns an empty value.
    fn with_default<'a>(
        arena: &'a dyn ReaderArena,
        budget: &mut crate::message::Budget,
        segment_id: u32,
        pointer: &'a [u8],
        default: Option<&'a dyn ReaderArena>,
    ) -> Result<Option<(&'a dyn ReaderArena, u32, &'a [u8])>> {
        if WirePointer::at(pointer).is_null() {
            match default {
                None => return Ok(None),
                Some(d) => {
                    let root = PointerReader::get_root_from_arena(d, budget)?;
                    return Ok(Some((root.arena, root.segment_id, root.pointer)));
                }
            }
        }
        Ok(Some((arena, segment_id, pointer)))
    }

    #[inline]
    pub(crate) fn read_struct_pointer<'a>(
        arena: &'a dyn ReaderArena,
        budget: &mut crate::message::Budget,
        segment_id: u32,
        cap_table: &'a CapTable,
        reff: &'a [u8],
        default: Option<&'a dyn ReaderArena>,
        nesting_limit: i32,
    ) -> Result<StructReader<'a>> {
        let Some((arena, segment_id, reff)) =
            with_default(arena, budget, segment_id, reff, default)?
        else {
            return Ok(StructReader::new_default());
        };

        if WirePointer::at(reff).is_null() {
            // The default value's root pointer is null.
            return Ok(StructReader::new_default());
        }

        if nesting_limit <= 0 {
            return Err(Error::from_kind(
                ErrorKind::MessageIsTooDeeplyNestedOrContainsCycles,
            ));
        }

        let (ptr, reff, segment_id) = follow_fars(arena, budget, segment_id, reff)?;

        let data_size_words = reff.struct_data_size();

        if reff.kind() != WirePointerKind::Struct {
            return Err(Error::from_kind(
                ErrorKind::MessageContainsNonStructPointerWhereStructPointerWasExpected,
            ));
        }

        let data_bytes = data_size_words as usize * BYTES_PER_WORD;
        bounds_check(budget, ptr, u64::from(reff.struct_word_size()))?;

        Ok(StructReader {
            arena,
            segment_id,
            cap_table,
            data: &ptr[..data_bytes],
            pointers: &ptr[data_bytes..],
            data_size: u32::from(data_size_words) * u32::try_from(BITS_PER_WORD).unwrap(),
            pointer_count: reff.struct_ptr_count(),
            nesting_limit: nesting_limit - 1,
        })
    }

    #[inline]
    #[cfg(feature = "alloc")]
    pub(crate) fn read_capability_pointer(
        cap_table: &CapTable,
        reff: &[u8],
    ) -> Result<alloc::boxed::Box<dyn ClientHook>> {
        let reff = WirePointer::at(reff);
        if reff.is_null() {
            Err(Error::from_kind(
                ErrorKind::MessageContainsNullCapabilityPointer,
            ))
        } else if !reff.is_capability() {
            Err(Error::from_kind(
                ErrorKind::MessageContainsNonCapabilityPointerWhereCapabilityPointerWasExpected,
            ))
        } else {
            let n = reff.cap_index() as usize;
            extract_cap(cap_table, n)
                .ok_or_else(|| Error::from_kind(ErrorKind::MessageContainsInvalidCapabilityPointer))
        }
    }

    // The parameters are the four pieces of context a list read needs plus the
    // caller's expectations; splitting them into a struct would only move the
    // arguments to another line.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn read_list_pointer<'a>(
        arena: &'a dyn ReaderArena,
        budget: &mut crate::message::Budget,
        segment_id: u32,
        cap_table: &'a CapTable,
        reff: &'a [u8],
        default_value: Option<&'a dyn ReaderArena>,
        expected_element_size: ElementSize,
        nesting_limit: i32,
    ) -> Result<ListReader<'a>> {
        let Some((arena, segment_id, reff)) =
            with_default(arena, budget, segment_id, reff, default_value)?
        else {
            return Ok(ListReader::new_default());
        };

        if WirePointer::at(reff).is_null() {
            // The default value's root pointer is null.
            return Ok(ListReader::new_default());
        }

        if nesting_limit <= 0 {
            return Err(Error::from_kind(ErrorKind::NestingLimitExceeded));
        }
        let (mut ptr, reff, segment_id) = follow_fars(arena, budget, segment_id, reff)?;

        if reff.kind() != WirePointerKind::List {
            return Err(Error::from_kind(
                ErrorKind::MessageContainsNonListPointerWhereListPointerWasExpected,
            ));
        }

        let element_size = reff.list_element_size();
        match element_size {
            InlineComposite => {
                let word_count = reff.list_inline_composite_word_count();

                // Bounds-check *before* advancing `ptr`. `ptr` comes from
                // `follow_fars()`, which for double-far pointers returns an
                // unchecked (possibly out-of-bounds) pointer; even for ordinary
                // pointers the target may be one-past-the-end of the segment.
                let object = bounds_check(
                    budget,
                    ptr,
                    u64::from(word_count) + POINTER_SIZE_IN_WORDS as u64,
                )?;

                let tag = WirePointer::from_bytes(object);
                // Elements are reached through pointers stored inside them, so the list
                // has to run to the end of the segment, not just to the end of the list.
                ptr = &ptr[BYTES_PER_WORD..];

                tag.check_inline_composite_tag(word_count)?;

                let size = tag.inline_composite_list_element_count();
                let data_size = tag.struct_data_size();
                let ptr_count = tag.struct_ptr_count();
                let words_per_element = tag.struct_word_size();

                if words_per_element == 0 {
                    // Watch out for lists of zero-sized structs, which can claim to be
                    // arbitrarily large without having sent actual data.
                    amplified_read(budget, u64::from(size))?;
                }

                // If a struct list was not expected, then presumably a non-struct list was upgraded
                // to a struct list. We need to manipulate the pointer to point at the first field
                // of the struct. Together with the `step` field, this will allow the struct list to
                // be accessed as if it were a primitive list without branching.

                // Check whether the size is compatible.
                match expected_element_size {
                    Void | InlineComposite => (),
                    Bit => {
                        return Err(Error::from_kind(
                            ErrorKind::FoundStructListWhereBitListWasExpected,
                        ));
                    }
                    Byte | TwoBytes | FourBytes | EightBytes => {
                        if data_size == 0 {
                            return Err(Error::from_kind(
                                ErrorKind::ExpectedAPrimitiveListButGotAListOfPointerOnlyStructs,
                            ));
                        }
                    }
                    Pointer => {
                        if ptr_count == 0 {
                            return Err(Error::from_kind(
                                ErrorKind::ExpectedAPointerListButGotAListOfDataOnlyStructs,
                            ));
                        }
                    }
                }

                Ok(ListReader {
                    arena,
                    segment_id,
                    cap_table,
                    list: ptr,
                    element_count: size,
                    element_size,
                    step: words_per_element * u32::try_from(BITS_PER_WORD).unwrap(),
                    struct_data_size: u32::from(data_size)
                        * (u32::try_from(BITS_PER_WORD).unwrap()),
                    struct_pointer_count: ptr_count,
                    nesting_limit: nesting_limit - 1,
                })
            }
            _ => {
                // This is a primitive or pointer list, but all such lists can also be interpreted
                // as struct lists. We need to compute the data size and pointer count for such
                // structs.
                let data_size = data_bits_per_element(reff.list_element_size());
                let pointer_count = pointers_per_element(reff.list_element_size());
                let element_count = reff.list_element_count();
                let step = data_size + pointer_count * u32::try_from(BITS_PER_POINTER).unwrap();

                let word_count = round_bits_up_to_words(u64::from(element_count) * u64::from(step));
                bounds_check(budget, ptr, u64::from(word_count))?;

                if element_size == Void {
                    // Watch out for lists of void, which can claim to be arbitrarily large
                    // without having sent actual data.
                    amplified_read(budget, u64::from(element_count))?;
                }

                if element_size == ElementSize::Bit && expected_element_size != ElementSize::Bit {
                    return Err(Error::from_kind(
                        ErrorKind::FoundBitListWhereStructListWasExpected,
                    ));
                }

                // Verify that the elements are at least as large as the expected type. Note that if
                // we expected InlineComposite, the expected sizes here will be zero, because bounds
                // checking will be performed at field access time. So this check here is for the
                // case where we expected a list of some primitive or pointer type.

                let expected_data_bits_per_element = data_bits_per_element(expected_element_size);
                let expected_pointers_per_element = pointers_per_element(expected_element_size);

                if expected_data_bits_per_element > data_size
                    || expected_pointers_per_element > pointer_count
                {
                    return Err(Error::from_kind(
                        ErrorKind::MessageContainsListWithIncompatibleElementType,
                    ));
                }

                Ok(ListReader {
                    arena,
                    segment_id,
                    cap_table,
                    list: ptr,
                    element_count,
                    element_size,
                    step,
                    struct_data_size: data_size,
                    struct_pointer_count: u16::try_from(pointer_count).unwrap(),
                    nesting_limit: nesting_limit - 1,
                })
            }
        }
    }

    #[inline]
    pub(crate) fn read_text_pointer<'a>(
        arena: &'a dyn ReaderArena,
        budget: &mut crate::message::Budget,
        segment_id: u32,
        reff: &'a [u8],
        default: Option<&'a dyn ReaderArena>,
    ) -> Result<text::Reader<'a>> {
        let Some((arena, segment_id, reff)) =
            with_default(arena, budget, segment_id, reff, default)?
        else {
            return Ok("".into());
        };

        let (ptr, reff, _segment_id) = follow_fars(arena, budget, segment_id, reff)?;
        let size = reff.list_element_count();

        if reff.kind() != WirePointerKind::List {
            return Err(Error::from_kind(
                ErrorKind::MessageContainsNonListPointerWhereTextWasExpected,
            ));
        }

        if reff.list_element_size() != Byte {
            return Err(Error::from_kind(
                ErrorKind::MessageContainsListPointerOfNonBytesWhereTextWasExpected,
            ));
        }

        let bytes = bounds_check(budget, ptr, u64::from(round_bytes_up_to_words(size)))?;

        if size == 0 {
            return Err(Error::from_kind(
                ErrorKind::MessageContainsTextThatIsNotNULTerminated,
            ));
        }

        if bytes[(size - 1) as usize] != 0u8 {
            return Err(Error::from_kind(
                ErrorKind::MessageContainsTextThatIsNotNULTerminated,
            ));
        }

        Ok(text::Reader(&bytes[..(size - 1) as usize]))
    }

    #[inline]
    pub(crate) fn read_data_pointer<'a>(
        arena: &'a dyn ReaderArena,
        budget: &mut crate::message::Budget,
        segment_id: u32,
        reff: &'a [u8],
        default: Option<&'a dyn ReaderArena>,
    ) -> Result<data::Reader<'a>> {
        let Some((arena, segment_id, reff)) =
            with_default(arena, budget, segment_id, reff, default)?
        else {
            return Ok(&[]);
        };

        let (ptr, reff, _segment_id) = follow_fars(arena, budget, segment_id, reff)?;

        let size: u32 = reff.list_element_count();

        if reff.kind() != WirePointerKind::List {
            return Err(Error::from_kind(
                ErrorKind::MessageContainsNonListPointerWhereDataWasExpected,
            ));
        }

        if reff.list_element_size() != Byte {
            return Err(Error::from_kind(
                ErrorKind::MessageContainsListPointerOfNonBytesWhereDataWasExpected,
            ));
        }

        let bytes = bounds_check(budget, ptr, u64::from(round_bytes_up_to_words(size)))?;

        Ok(&bytes[..size as usize])
    }
}

#[derive(Clone, Copy)]
pub struct PointerReader<'a> {
    arena: &'a dyn ReaderArena,
    cap_table: &'a CapTable,

    /// The rest of the pointer's segment, starting with the wire pointer itself.
    /// Empty when this reader does not point at anything.
    pointer: &'a [u8],

    segment_id: u32,
    nesting_limit: i32,
}

impl<'a> PointerReader<'a> {
    pub(crate) fn new_default<'b>() -> PointerReader<'b> {
        PointerReader {
            arena: &NULL_ARENA,
            segment_id: 0,
            cap_table: EMPTY_CAP_TABLE,
            pointer: &[],
            nesting_limit: 0x7fffffff,
        }
    }

    pub fn reborrow(&self) -> PointerReader<'_> {
        *self
    }

    #[cfg(test)]
    pub(crate) fn get_root_unchecked(location: &'a [u8]) -> PointerReader<'a> {
        PointerReader {
            arena: &NULL_ARENA,
            segment_id: 0,
            cap_table: EMPTY_CAP_TABLE,
            pointer: location,
            nesting_limit: 0x7fffffff,
        }
    }

    pub fn get_root_from_arena(
        arena: &'a dyn ReaderArena,
        budget: &mut crate::message::Budget,
    ) -> Result<Self> {
        let segment = arena.get_segment(0)?;
        // Builder arenas skip interval checks, so check for the root word here.
        bounds_check(budget, segment, POINTER_SIZE_IN_WORDS as u64)?;

        Ok(PointerReader {
            arena,
            segment_id: 0,
            cap_table: EMPTY_CAP_TABLE,
            pointer: segment,
            // The budget is the one source of the nesting limit. `Reader::budget()`
            // mints one from the reader's options, so `get_root()` still obeys
            // `ReaderOptions::nesting_limit`; a caller that shares a budget gets
            // the limit it set on that budget.
            nesting_limit: budget.get_nesting_limit(),
        })
    }

    pub fn imbue(&mut self, cap_table: &'a CapTable) {
        self.cap_table = cap_table;
    }

    #[inline]
    pub fn is_null(&self) -> bool {
        WirePointer::at(self.pointer).is_null()
    }

    pub fn total_size(&self, budget: &mut crate::message::Budget) -> Result<MessageSize> {
        wire_helpers::total_size(
            self.arena,
            budget,
            self.segment_id,
            self.pointer,
            self.nesting_limit,
        )
    }

    pub fn get_struct(
        self,
        budget: &mut crate::message::Budget,
        default: Option<&'a dyn ReaderArena>,
    ) -> Result<StructReader<'a>> {
        wire_helpers::read_struct_pointer(
            self.arena,
            budget,
            self.segment_id,
            self.cap_table,
            self.pointer,
            default,
            self.nesting_limit,
        )
    }

    pub fn get_list(
        self,
        budget: &mut crate::message::Budget,
        expected_element_size: ElementSize,
        default: Option<&'a dyn ReaderArena>,
    ) -> Result<ListReader<'a>> {
        wire_helpers::read_list_pointer(
            self.arena,
            budget,
            self.segment_id,
            self.cap_table,
            self.pointer,
            default,
            expected_element_size,
            self.nesting_limit,
        )
    }

    pub fn get_text(
        self,
        budget: &mut crate::message::Budget,
        default: Option<&'a dyn ReaderArena>,
    ) -> Result<text::Reader<'a>> {
        wire_helpers::read_text_pointer(self.arena, budget, self.segment_id, self.pointer, default)
    }

    pub fn get_data(
        &self,
        budget: &mut crate::message::Budget,
        default: Option<&'a dyn ReaderArena>,
    ) -> Result<data::Reader<'a>> {
        wire_helpers::read_data_pointer(self.arena, budget, self.segment_id, self.pointer, default)
    }

    #[cfg(feature = "alloc")]
    pub fn get_capability(&self) -> Result<alloc::boxed::Box<dyn ClientHook>> {
        wire_helpers::read_capability_pointer(self.cap_table, self.pointer)
    }
}

pub struct PointerBuilder<'a> {
    arena: &'a mut dyn BuilderArena,
    cap_table: Option<&'a mut CapTable>,
    segment_id: u32,

    /// The word at which the wire pointer lives, in segment `segment_id`.
    pointer: u32,
}

impl<'a> PointerBuilder<'a> {
    /// The position of the wire pointer.
    fn loc(&self) -> Loc {
        Loc {
            segment_id: self.segment_id,
            word: self.pointer,
        }
    }

    #[inline]
    pub(crate) fn get_root(arena: &'a mut dyn BuilderArena, segment_id: u32) -> Self {
        PointerBuilder {
            arena,
            cap_table: Default::default(),
            segment_id,
            pointer: 0,
        }
    }

    #[inline]
    pub fn reborrow(&mut self) -> PointerBuilder<'_> {
        PointerBuilder {
            arena: self.arena,
            cap_table: self.cap_table.as_deref_mut(),
            ..*self
        }
    }

    pub fn imbue(&mut self, cap_table: &'a mut CapTable) {
        self.cap_table = Some(cap_table);
    }

    #[inline]
    pub fn is_null(&self) -> bool {
        read_pointer(self.arena, self.loc()).is_null()
    }

    pub fn get_struct(
        self,
        budget: &mut crate::message::Budget,
        size: StructSize,
        default: Option<&'a dyn ReaderArena>,
    ) -> Result<StructBuilder<'a>> {
        let loc = self.loc();
        wire_helpers::get_writable_struct_pointer(
            self.arena,
            budget,
            loc,
            self.cap_table,
            size,
            default,
        )
    }

    pub fn get_list(
        self,
        budget: &mut crate::message::Budget,
        element_size: ElementSize,
        default: Option<&'a dyn ReaderArena>,
    ) -> Result<ListBuilder<'a>> {
        let loc = self.loc();
        wire_helpers::get_writable_list_pointer(
            self.arena,
            budget,
            loc,
            self.cap_table,
            element_size,
            default,
        )
    }

    pub fn get_struct_list(
        self,
        element_size: StructSize,
        budget: &mut crate::message::Budget,
        default: Option<&'a dyn ReaderArena>,
    ) -> Result<ListBuilder<'a>> {
        let loc = self.loc();
        wire_helpers::get_writable_struct_list_pointer(
            self.arena,
            budget,
            loc,
            self.cap_table,
            element_size,
            default,
        )
    }

    pub fn get_text(
        self,
        budget: &mut crate::message::Budget,
        default: Option<&'a dyn ReaderArena>,
    ) -> Result<text::Builder<'a>> {
        let loc = self.loc();
        wire_helpers::get_writable_text_pointer(self.arena, budget, loc, default)
    }

    pub fn get_data(
        self,
        budget: &mut crate::message::Budget,
        default: Option<&'a dyn ReaderArena>,
    ) -> Result<data::Builder<'a>> {
        let loc = self.loc();
        wire_helpers::get_writable_data_pointer(self.arena, budget, loc, default)
    }

    #[cfg(feature = "alloc")]
    pub fn get_capability(&self) -> Result<alloc::boxed::Box<dyn ClientHook>> {
        wire_helpers::read_capability_pointer(
            self.cap_table.as_deref().unwrap_or(EMPTY_CAP_TABLE),
            self.segment(),
        )
    }

    pub fn init_struct(self, size: StructSize) -> StructBuilder<'a> {
        let loc = self.loc();
        wire_helpers::init_struct_pointer(self.arena, loc, self.cap_table, size)
    }

    pub fn init_list(
        self,
        element_size: ElementSize,
        element_count: ElementCount32,
    ) -> ListBuilder<'a> {
        let loc = self.loc();
        wire_helpers::init_list_pointer(
            self.arena,
            loc,
            self.cap_table,
            element_count,
            element_size,
        )
    }

    pub fn init_struct_list(
        self,
        element_count: ElementCount32,
        element_size: StructSize,
    ) -> ListBuilder<'a> {
        let loc = self.loc();
        wire_helpers::init_struct_list_pointer(
            self.arena,
            loc,
            self.cap_table,
            element_count,
            element_size,
        )
    }

    #[inline]
    pub fn init_text(self, size: ByteCount32) -> text::Builder<'a> {
        let loc = self.loc();
        wire_helpers::init_text_pointer(self.arena, loc, size)
    }

    #[inline]
    pub fn init_data(self, size: ByteCount32) -> data::Builder<'a> {
        let loc = self.loc();
        wire_helpers::init_data_pointer(self.arena, loc, size)
    }

    pub fn set_struct(
        &mut self,
        budget: &mut crate::message::Budget,
        value: &StructReader,
        canonicalize: bool,
    ) -> Result<()> {
        let loc = self.loc();
        wire_helpers::set_struct_pointer(
            self.arena,
            budget,
            loc,
            self.cap_table.as_deref_mut(),
            *value,
            canonicalize,
        )
    }

    pub fn set_list(
        &mut self,
        budget: &mut crate::message::Budget,
        value: &ListReader,
        canonicalize: bool,
    ) -> Result<()> {
        let loc = self.loc();
        wire_helpers::set_list_pointer(
            self.arena,
            budget,
            loc,
            self.cap_table.as_deref_mut(),
            *value,
            canonicalize,
        )
    }

    pub fn set_text(&mut self, value: crate::text::Reader<'_>) {
        let bytes = value.as_bytes();
        let len = u32::try_from(bytes.len()).expect("Text len does not fit in u32");
        self.reborrow()
            .init_text(len)
            .as_bytes_mut()
            .copy_from_slice(bytes);
    }

    pub fn set_data(&mut self, value: &[u8]) {
        let len = u32::try_from(value.len()).expect("data too large");
        self.reborrow().init_data(len).copy_from_slice(value);
    }

    #[cfg(feature = "alloc")]
    pub fn set_capability(&mut self, cap: alloc::boxed::Box<dyn ClientHook>) {
        let loc = self.loc();
        wire_helpers::set_capability_pointer(self.arena, loc, self.cap_table.as_deref_mut(), cap);
    }

    pub(crate) fn copy_from(
        &mut self,
        budget: &mut crate::message::Budget,
        other: PointerReader,
        canonicalize: bool,
    ) -> Result<()> {
        let loc = self.loc();
        if other.pointer.is_empty() {
            wire_helpers::zero_object(self.arena, loc);
            write_pointer(self.arena, loc, WirePointer::NULL);
        } else {
            wire_helpers::deep_copy_pointee(
                self.arena,
                budget,
                loc,
                self.cap_table.as_deref_mut(),
                other,
                canonicalize,
            )?;
        }
        Ok(())
    }

    pub fn clear(&mut self) {
        let loc = self.loc();
        wire_helpers::zero_object(self.arena, loc);
        write_pointer(self.arena, loc, WirePointer::NULL);
    }

    /// The wire pointer at this location, as the rest of its segment.
    fn segment(&self) -> &[u8] {
        &reader_segment(self.arena.as_reader(), self.segment_id)
            [self.pointer as usize * BYTES_PER_WORD..]
    }

    pub fn as_reader(&self) -> PointerReader<'_> {
        PointerReader {
            arena: self.arena.as_reader(),
            segment_id: self.segment_id,
            cap_table: self.cap_table.as_deref().unwrap_or(EMPTY_CAP_TABLE),
            pointer: self.segment(),
            nesting_limit: 0x7fffffff,
        }
    }

    pub fn into_reader(self) -> PointerReader<'a> {
        let arena = self.arena.as_reader();
        PointerReader {
            arena,
            segment_id: self.segment_id,
            cap_table: self.cap_table.map_or(EMPTY_CAP_TABLE, |t| t),
            pointer: &reader_segment(arena, self.segment_id)
                [self.pointer as usize * BYTES_PER_WORD..],
            nesting_limit: 0x7fffffff,
        }
    }
}

#[derive(Clone, Copy)]
pub struct StructReader<'a> {
    arena: &'a dyn ReaderArena,
    cap_table: &'a CapTable,

    /// The data section, exactly.
    data: &'a [u8],

    /// The rest of the struct's segment, starting at the pointer section.
    pointers: &'a [u8],

    segment_id: u32,
    data_size: BitCount32,
    pointer_count: WirePointerCount16,
    nesting_limit: i32,
}

impl<'a> StructReader<'a> {
    pub(crate) fn new_default<'b>() -> StructReader<'b> {
        StructReader {
            arena: &NULL_ARENA,
            segment_id: 0,
            cap_table: EMPTY_CAP_TABLE,
            data: &[],
            pointers: &[],
            data_size: 0,
            pointer_count: 0,
            nesting_limit: 0x7fffffff,
        }
    }

    pub fn imbue(&mut self, cap_table: &'a CapTable) {
        self.cap_table = cap_table
    }

    pub(crate) fn get_pointer_section_as_list(&self) -> ListReader<'a> {
        ListReader {
            arena: self.arena,
            segment_id: self.segment_id,
            cap_table: self.cap_table,
            list: self.pointers,
            element_count: u32::from(self.pointer_count),
            element_size: ElementSize::Pointer,
            step: BitCount32::try_from(BITS_PER_WORD).unwrap(),
            struct_data_size: 0,
            struct_pointer_count: 0,
            nesting_limit: self.nesting_limit,
        }
    }

    pub(crate) fn get_data_section_as_blob(&self) -> &'a [u8] {
        self.data
    }

    #[inline]
    pub fn get_data_field<T: Primitive + zero::Zero>(&self, offset: ElementCount) -> T {
        // We need to check the offset because the struct may have
        // been created with an old version of the protocol that did
        // not contain the field.
        if offset
            .checked_add(1)
            .and_then(|o| o.checked_mul(bits_per_element::<T>()))
            .is_some_and(|end_bits| end_bits <= self.data_size as usize)
        {
            T::get(&self.data[offset * core::mem::size_of::<T>()..])
        } else {
            T::zero()
        }
    }

    #[inline]
    pub fn get_bool_field(&self, offset: ElementCount) -> bool {
        let boffset: BitCount32 = BitCount32::try_from(offset).unwrap();
        if boffset < self.data_size {
            (self.data[offset / BITS_PER_BYTE]
                & (1u8 << (boffset % u32::try_from(BITS_PER_BYTE).unwrap()) as usize))
                != 0
        } else {
            false
        }
    }

    #[inline]
    pub fn get_data_field_mask<T: Primitive + zero::Zero + Mask>(
        &self,
        offset: ElementCount,
        mask: <T as Mask>::T,
    ) -> T {
        Mask::mask(self.get_data_field(offset), mask)
    }

    #[inline]
    pub fn get_bool_field_mask(&self, offset: ElementCount, mask: bool) -> bool {
        self.get_bool_field(offset) ^ mask
    }

    #[inline]
    pub fn get_pointer_field(&self, ptr_index: WirePointerCount) -> PointerReader<'a> {
        if ptr_index < self.pointer_count as WirePointerCount {
            PointerReader {
                arena: self.arena,
                segment_id: self.segment_id,
                cap_table: self.cap_table,
                pointer: &self.pointers[ptr_index * BYTES_PER_WORD..],
                nesting_limit: self.nesting_limit,
            }
        } else {
            PointerReader::new_default()
        }
    }

    #[inline]
    pub fn is_pointer_field_null(&self, ptr_index: WirePointerCount) -> bool {
        self.get_pointer_field(ptr_index).is_null()
    }

    pub fn total_size(&self, budget: &mut crate::message::Budget) -> Result<MessageSize> {
        let mut result = MessageSize {
            word_count: u64::from(wire_helpers::round_bits_up_to_words(u64::from(
                self.data_size,
            ))) + u64::from(self.pointer_count) * WORDS_PER_POINTER as u64,
            cap_count: 0,
        };

        for i in 0..self.pointer_count as usize {
            result += self.get_pointer_field(i).total_size(budget)?;
        }

        Ok(result)
    }
}

pub struct StructBuilder<'a> {
    arena: &'a mut dyn BuilderArena,
    cap_table: Option<&'a mut CapTable>,
    segment_id: u32,

    /// The word at which the data section starts, and the word at which the pointer
    /// section starts, in segment `segment_id`.
    data: u32,
    pointers: u32,

    data_size: BitCount32,
    pointer_count: WirePointerCount16,
}

impl<'a> StructBuilder<'a> {
    #[inline]
    pub fn reborrow(&mut self) -> StructBuilder<'_> {
        StructBuilder {
            arena: self.arena,
            cap_table: self.cap_table.as_deref_mut(),
            ..*self
        }
    }

    pub fn as_reader(&self) -> StructReader<'_> {
        let arena = self.arena.as_reader();
        let segment = reader_segment(arena, self.segment_id);
        let data_start = self.data as usize * BYTES_PER_WORD;
        let pointer_start = self.pointers as usize * BYTES_PER_WORD;
        StructReader {
            arena,
            cap_table: self.cap_table.as_deref().unwrap_or(EMPTY_CAP_TABLE),
            data: &segment[data_start..pointer_start],
            pointers: &segment[pointer_start..],
            pointer_count: self.pointer_count,
            segment_id: self.segment_id,
            data_size: self.data_size,
            nesting_limit: 0x7fffffff,
        }
    }

    pub fn into_reader(self) -> StructReader<'a> {
        let arena = self.arena.as_reader();
        let segment = reader_segment(arena, self.segment_id);
        let data_start = self.data as usize * BYTES_PER_WORD;
        let pointer_start = self.pointers as usize * BYTES_PER_WORD;
        StructReader {
            arena,
            cap_table: self.cap_table.map_or(EMPTY_CAP_TABLE, |t| t),
            data: &segment[data_start..pointer_start],
            pointers: &segment[pointer_start..],
            pointer_count: self.pointer_count,
            segment_id: self.segment_id,
            data_size: self.data_size,
            nesting_limit: 0x7fffffff,
        }
    }

    pub fn imbue(&mut self, cap_table: &'a mut CapTable) {
        self.cap_table = Some(cap_table)
    }

    /// The byte offset of the `offset`th `T` in the data section.
    #[inline]
    fn data_offset<T>(&self, offset: ElementCount) -> usize {
        self.data as usize * BYTES_PER_WORD + offset * core::mem::size_of::<T>()
    }

    #[inline]
    pub fn set_data_field<T: Primitive>(&mut self, offset: ElementCount, value: T) {
        let start = self.data_offset::<T>(offset);
        let segment = self.arena.get_segment_mut(self.segment_id);
        T::set(&mut segment[start..], value);
    }

    #[inline]
    pub fn set_data_field_mask<T: Primitive + Mask>(
        &mut self,
        offset: ElementCount,
        value: T,
        mask: <T as Mask>::T,
    ) {
        self.set_data_field(offset, Mask::mask(value, mask));
    }

    #[inline]
    pub fn get_data_field<T: Primitive>(&self, offset: ElementCount) -> T {
        T::get(
            &reader_segment(self.arena.as_reader(), self.segment_id)
                [self.data_offset::<T>(offset)..],
        )
    }

    #[inline]
    pub fn get_data_field_mask<T: Primitive + Mask>(
        &self,
        offset: ElementCount,
        mask: <T as Mask>::T,
    ) -> T {
        Mask::mask(self.get_data_field(offset), mask)
    }

    #[inline]
    pub fn set_bool_field(&mut self, offset: ElementCount, value: bool) {
        //# This branch should be compiled out whenever this is
        //# inlined with a constant offset.
        let boffset: BitCount0 = offset;
        let byte = self.data as usize * BYTES_PER_WORD + boffset / BITS_PER_BYTE;
        let b = &mut self.arena.get_segment_mut(self.segment_id)[byte];
        let bitnum = boffset % BITS_PER_BYTE;
        *b = (*b & !(1 << bitnum)) | (u8::from(value) << bitnum);
    }

    #[inline]
    pub fn set_bool_field_mask(&mut self, offset: ElementCount, value: bool, mask: bool) {
        self.set_bool_field(offset, value ^ mask);
    }

    #[inline]
    pub fn get_bool_field(&self, offset: ElementCount) -> bool {
        let boffset: BitCount0 = offset;
        let b = self.arena.get_segment_unchecked(self.segment_id)
            [self.data as usize * BYTES_PER_WORD + boffset / BITS_PER_BYTE];
        (b & (1 << (boffset % BITS_PER_BYTE))) != 0
    }

    #[inline]
    pub fn get_bool_field_mask(&self, offset: ElementCount, mask: bool) -> bool {
        self.get_bool_field(offset) ^ mask
    }

    #[inline]
    pub fn get_pointer_field(self, ptr_index: WirePointerCount) -> PointerBuilder<'a> {
        PointerBuilder {
            arena: self.arena,
            segment_id: self.segment_id,
            cap_table: self.cap_table,
            pointer: self.pointers + u32::try_from(ptr_index).unwrap(),
        }
    }

    #[inline]
    pub fn is_pointer_field_null(&self, ptr_index: WirePointerCount) -> bool {
        read_pointer(
            self.arena,
            Loc {
                segment_id: self.segment_id,
                word: self.pointers + u32::try_from(ptr_index).unwrap(),
            },
        )
        .is_null()
    }

    pub(crate) fn copy_content_from(
        &mut self,
        budget: &mut crate::message::Budget,
        other: &StructReader,
    ) -> Result<()> {
        use core::cmp::min;
        // Determine the amount of data the builders have in common.
        let shared_data_size = min(self.data_size, other.data_size);
        let shared_pointer_count = min(self.pointer_count, other.pointer_count);

        // The addresses of this struct's sections, to recognize a reader of this same struct.
        let segment = self.arena.get_segment_unchecked(self.segment_id);
        let data_start = self.data as usize * BYTES_PER_WORD;
        let pointer_start = self.pointers as usize * BYTES_PER_WORD;
        let data_as_ptr = segment[data_start..].as_ptr();
        let pointers_as_ptr = segment[pointer_start..].as_ptr();

        if (shared_data_size > 0 && other.data.as_ptr() == data_as_ptr)
            || (shared_pointer_count > 0 && other.pointers.as_ptr() == pointers_as_ptr)
        {
            // At least one of the section pointers is pointing to ourself. Verify that the other is too
            // (but ignore empty sections).
            if !((shared_data_size == 0 || other.data.as_ptr() == data_as_ptr)
                && (shared_pointer_count == 0 || other.pointers.as_ptr() == pointers_as_ptr))
            {
                return Err(Error::from_kind(
                    ErrorKind::OnlyOneOfTheSectionPointersIsPointingToOurself,
                ));
            }

            // So `other` appears to be a reader for this same struct. No copying is needed.
            return Ok(());
        }

        if self.data_size > shared_data_size {
            // Since the target is larger than the source, make sure to zero out the extra bits that the
            // source doesn't have.
            if self.data_size == 1 {
                self.set_bool_field(0, false);
            } else {
                let start =
                    usize::try_from(shared_data_size / u32::try_from(BITS_PER_BYTE).unwrap())
                        .unwrap();
                let len = usize::try_from(
                    (self.data_size - shared_data_size) / u32::try_from(BITS_PER_BYTE).unwrap(),
                )
                .unwrap();
                segment_slice(
                    self.arena,
                    Loc {
                        segment_id: self.segment_id,
                        word: self.data,
                    },
                )[start..start + len]
                    .fill(0);
            }
        }

        // Copy over the shared part.
        if shared_data_size == 1 {
            self.set_bool_field(0, other.get_bool_field(0));
        } else {
            let len =
                usize::try_from(shared_data_size / u32::try_from(BITS_PER_BYTE).unwrap()).unwrap();
            segment_slice(
                self.arena,
                Loc {
                    segment_id: self.segment_id,
                    word: self.data,
                },
            )[..len]
                .copy_from_slice(&other.data[..len]);
        }

        // Zero out all pointers in the target.
        for i in 0..self.pointer_count as u32 {
            wire_helpers::zero_object(
                self.arena,
                Loc {
                    segment_id: self.segment_id,
                    word: self.pointers + i,
                },
            );
        }
        zero_words(
            self.arena,
            Loc {
                segment_id: self.segment_id,
                word: self.pointers,
            },
            u32::from(self.pointer_count),
        );

        for i in 0..shared_pointer_count as usize {
            wire_helpers::deep_copy_pointee(
                self.arena,
                budget,
                Loc {
                    segment_id: self.segment_id,
                    word: self.pointers + u32::try_from(i).unwrap(),
                },
                self.cap_table.as_deref_mut(),
                other.get_pointer_field(i),
                false,
            )?;
        }

        Ok(())
    }
}

#[derive(Clone, Copy)]
pub struct ListReader<'a> {
    arena: &'a dyn ReaderArena,
    cap_table: &'a CapTable,

    /// The rest of the list's segment, starting at the first element.
    list: &'a [u8],

    segment_id: u32,
    element_count: ElementCount32,
    step: BitCount32,
    struct_data_size: BitCount32,
    nesting_limit: i32,
    struct_pointer_count: WirePointerCount16,
    element_size: ElementSize,
}

impl<'a> ListReader<'a> {
    pub(crate) fn new_default<'b>() -> ListReader<'b> {
        ListReader {
            arena: &NULL_ARENA,
            segment_id: 0,
            cap_table: EMPTY_CAP_TABLE,
            list: &[],
            element_count: 0,
            element_size: ElementSize::Void,
            step: 0,
            struct_data_size: 0,
            struct_pointer_count: 0,
            nesting_limit: 0x7fffffff,
        }
    }

    pub fn imbue(&mut self, cap_table: &'a CapTable) {
        self.cap_table = cap_table
    }

    #[inline]
    pub fn len(&self) -> ElementCount32 {
        self.element_count
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn get_step_size_in_bits(&self) -> u32 {
        self.step
    }

    pub(crate) fn get_element_size(&self) -> ElementSize {
        self.element_size
    }

    pub(crate) fn into_raw_bytes(self) -> &'a [u8] {
        let num_bytes = wire_helpers::round_bits_up_to_bytes(
            u64::from(self.step) * u64::from(self.element_count),
        ) as usize;
        &self.list[..num_bytes]
    }

    #[inline]
    pub(crate) fn get_struct_element(&self, index: ElementCount32) -> StructReader<'a> {
        assert!(index < self.element_count);
        let element = &self.list[element_offset(index, self.step)..];
        let data_bytes = (self.struct_data_size as usize) / BITS_PER_BYTE;

        StructReader {
            arena: self.arena,
            segment_id: self.segment_id,
            cap_table: self.cap_table,
            data: &element[..data_bytes],
            pointers: &element[data_bytes..],
            data_size: self.struct_data_size,
            pointer_count: self.struct_pointer_count,
            nesting_limit: self.nesting_limit - 1,
        }
    }

    #[inline]
    pub(crate) fn get_pointer_element(&self, index: ElementCount32) -> PointerReader<'a> {
        assert!(index < self.element_count);
        let offset =
            (self.struct_data_size as usize) / BITS_PER_BYTE + element_offset(index, self.step);
        PointerReader {
            arena: self.arena,
            segment_id: self.segment_id,
            cap_table: self.cap_table,
            pointer: &self.list[offset..],
            nesting_limit: self.nesting_limit,
        }
    }
}

pub struct ListBuilder<'a> {
    arena: &'a mut dyn BuilderArena,
    cap_table: Option<&'a mut CapTable>,
    segment_id: u32,

    /// The word at which the first element starts, in segment `segment_id`.
    list: u32,

    element_count: ElementCount32,
    step: BitCount32,
    struct_data_size: BitCount32,
    struct_pointer_count: WirePointerCount16,
    element_size: ElementSize,
}

impl<'a> ListBuilder<'a> {
    #[inline]
    pub(crate) fn new_default(arena: &'a mut dyn BuilderArena) -> ListBuilder<'a> {
        ListBuilder {
            arena,
            segment_id: 0,
            cap_table: Default::default(),
            list: 0,
            element_count: 0,
            element_size: ElementSize::Void,
            step: 0,
            struct_data_size: 0,
            struct_pointer_count: 0,
        }
    }

    /// The rest of the list's segment, starting at the first element.
    fn segment(&self) -> &[u8] {
        &reader_segment(self.arena.as_reader(), self.segment_id)
            [self.list as usize * BYTES_PER_WORD..]
    }

    pub fn into_reader(self) -> ListReader<'a> {
        let arena = self.arena.as_reader();
        ListReader {
            arena,
            segment_id: self.segment_id,
            cap_table: self.cap_table.map_or(EMPTY_CAP_TABLE, |t| t),
            list: &reader_segment(arena, self.segment_id)[self.list as usize * BYTES_PER_WORD..],
            element_count: self.element_count,
            element_size: self.element_size,
            step: self.step,
            struct_data_size: self.struct_data_size,
            struct_pointer_count: self.struct_pointer_count,
            nesting_limit: 0x7fffffff,
        }
    }

    #[inline]
    pub fn reborrow(&mut self) -> ListBuilder<'_> {
        ListBuilder {
            arena: self.arena,
            cap_table: self.cap_table.as_deref_mut(),
            ..*self
        }
    }

    pub fn imbue(&mut self, cap_table: &'a mut CapTable) {
        self.cap_table = Some(cap_table)
    }

    #[inline]
    pub fn len(&self) -> ElementCount32 {
        self.element_count
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The word at which the element at `index` starts.
    #[inline]
    fn element_word(&self, index: ElementCount32) -> u32 {
        self.list
            + u32::try_from((u64::from(index) * u64::from(self.step)) / BITS_PER_WORD as u64)
                .unwrap()
    }

    #[inline]
    pub(crate) fn get_struct_element(self, index: ElementCount32) -> StructBuilder<'a> {
        assert!(index < self.element_count);
        let data = self.element_word(index);
        StructBuilder {
            arena: self.arena,
            segment_id: self.segment_id,
            cap_table: self.cap_table,
            data,
            pointers: data + self.struct_data_size / u32::try_from(BITS_PER_WORD).unwrap(),
            data_size: self.struct_data_size,
            pointer_count: self.struct_pointer_count,
        }
    }

    pub(crate) fn get_element_size(&self) -> ElementSize {
        self.element_size
    }

    #[inline]
    pub fn get_pointer_element(self, index: ElementCount32) -> PointerBuilder<'a> {
        assert!(index < self.element_count);
        let pointer = self.element_word(index);
        PointerBuilder {
            arena: self.arena,
            segment_id: self.segment_id,
            cap_table: self.cap_table,
            pointer,
        }
    }

    pub(crate) fn as_raw_bytes(&mut self) -> &mut [u8] {
        let num_bytes = wire_helpers::round_bits_up_to_bytes(
            u64::from(self.step) * u64::from(self.element_count),
        ) as usize;
        &mut segment_slice(
            self.arena,
            Loc {
                segment_id: self.segment_id,
                word: self.list,
            },
        )[..num_bytes]
    }
}

/**
  An element that can be stored in a `primitive_list`.
*/
pub trait PrimitiveElement {
    /// Gets the element at position `index`. Panics if the index is out of bounds.
    fn get(list_reader: &ListReader, index: ElementCount32) -> Self;

    /// Gets the element at position `index`. Panics if the index is out of bounds.
    fn get_from_builder(list_builder: &ListBuilder, index: ElementCount32) -> Self;

    /// Sets to element at position `index` to be `value`. Panics if the index is out of bounds.
    fn set(list_builder: &mut ListBuilder, index: ElementCount32, value: Self);

    /// Returns the size of an individual element.
    fn element_size() -> ElementSize;
}

impl<T: Primitive> PrimitiveElement for T {
    #[inline]
    fn get(list_reader: &ListReader, index: ElementCount32) -> Self {
        assert!(index < list_reader.len());
        T::get(&list_reader.list[element_offset(index, list_reader.step)..])
    }

    #[inline]
    fn get_from_builder(list_builder: &ListBuilder, index: ElementCount32) -> Self {
        assert!(index < list_builder.element_count);
        T::get(&list_builder.segment()[element_offset(index, list_builder.step)..])
    }

    #[inline]
    fn set(list_builder: &mut ListBuilder, index: ElementCount32, value: Self) {
        assert!(index < list_builder.element_count);
        let offset =
            list_builder.list as usize * BYTES_PER_WORD + element_offset(index, list_builder.step);
        let segment = list_builder.arena.get_segment_mut(list_builder.segment_id);
        T::set(&mut segment[offset..], value);
    }

    fn element_size() -> ElementSize {
        match mem::size_of::<Self>() {
            0 => Void,
            1 => Byte,
            2 => TwoBytes,
            4 => FourBytes,
            8 => EightBytes,
            _ => unreachable!(),
        }
    }
}

impl PrimitiveElement for bool {
    #[inline]
    fn get(list: &ListReader, index: ElementCount32) -> Self {
        assert!(index < list.len());
        let bindex = u64::from(index) * u64::from(list.step);
        let b = list.list[usize::try_from(bindex / BITS_PER_BYTE_U64).unwrap()];
        (b & (1 << u32::try_from(bindex % BITS_PER_BYTE_U64).unwrap())) != 0
    }
    #[inline]
    fn get_from_builder(list: &ListBuilder, index: ElementCount32) -> Self {
        assert!(index < list.len());
        let bindex = u64::from(index) * u64::from(list.step);
        let b = list.segment()[usize::try_from(bindex / BITS_PER_BYTE_U64).unwrap()];
        (b & (1 << u32::try_from(bindex % BITS_PER_BYTE_U64).unwrap())) != 0
    }
    #[inline]
    fn set(list: &mut ListBuilder, index: ElementCount32, value: Self) {
        assert!(index < list.len());
        let bindex = u64::from(index) * u64::from(list.step);
        let offset = list.list as usize * BYTES_PER_WORD
            + usize::try_from(bindex / BITS_PER_BYTE_U64).unwrap();
        let bitnum = u32::try_from(bindex % BITS_PER_BYTE_U64).unwrap();
        let b = &mut list.arena.get_segment_mut(list.segment_id)[offset];
        *b = (*b & !(1 << bitnum)) | (u8::from(value) << bitnum)
    }
    fn element_size() -> ElementSize {
        Bit
    }
}

impl PrimitiveElement for () {
    #[inline]
    fn get(_list: &ListReader, _index: ElementCount32) {}

    #[inline]
    fn get_from_builder(_list: &ListBuilder, _index: ElementCount32) {}

    #[inline]
    fn set(_list: &mut ListBuilder, _index: ElementCount32, _value: ()) {}

    fn element_size() -> ElementSize {
        Void
    }
}
