// Copyright (c) 2013-2017 Sandstorm Development Group, Inc. and contributors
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

use crate::OutputSegments;
use crate::message;
use crate::message::Allocator;
use crate::message::ReaderSegments;

use crate::private::units::*;
use crate::{Error, ErrorKind, Result};

pub type SegmentId = u32;

/// An object that manages the buffers underlying a Cap'n Proto message reader.
///
/// Every segment is a byte slice holding a whole number of words. Code that reads
/// a message gets a segment from here and does all of its bounds checking on the
/// slice it gets back.
/// The default value arena that generated code passes to
/// `FromPointerReader::get_from_pointer` and `FromPointerBuilder::get_from_pointer`.
///
/// This is a type alias rather than the `&'a dyn ReaderArena` it stands for because
/// generated code has to compile under edition 2015 as well, and `dyn` is not a
/// keyword there.
pub type ReaderArenaRef<'a> = &'a dyn ReaderArena;

pub trait ReaderArena: Sync {
    /// Returns the bytes of segment `id`.
    fn get_segment(&self, id: u32) -> Result<&[u8]>;

    fn nesting_limit(&self) -> i32;

    fn size_in_words(&self) -> usize;
}

pub struct ReaderArenaImpl<S> {
    segments: S,
    options: message::ReaderOptions,
}

impl<S> ReaderArenaImpl<S>
where
    S: ReaderSegments,
{
    pub fn new(segments: S, options: message::ReaderOptions) -> Self {
        Self { segments, options }
    }

    pub fn into_segments(self) -> S {
        self.segments
    }

    pub(crate) fn get_segments(&self) -> &S {
        &self.segments
    }

    pub(crate) fn options(&self) -> message::ReaderOptions {
        self.options
    }

    /// Returns the complete words of the segment as a borrowed byte slice.
    pub(crate) fn get_segment_bytes(&self, id: u32) -> Result<&[u8]> {
        let segment = self
            .segments
            .get_segment(id)
            .ok_or_else(|| Error::from_kind(ErrorKind::InvalidSegmentId(id)))?;
        let words = segment.len() / BYTES_PER_WORD;
        Ok(&segment[..words * BYTES_PER_WORD])
    }
}

impl<S> ReaderArena for ReaderArenaImpl<S>
where
    S: ReaderSegments,
    S: Sync,
{
    fn get_segment(&self, id: u32) -> Result<&[u8]> {
        self.get_segment_bytes(id)
    }

    fn nesting_limit(&self) -> i32 {
        self.options.nesting_limit
    }

    fn size_in_words(&self) -> usize {
        let mut result = 0;
        for ii in 0..u32::try_from(self.segments.len()).unwrap() {
            if let Some(seg) = self.segments.get_segment(ii) {
                result += seg.len() / BYTES_PER_WORD;
            }
        }
        result
    }
}

pub trait BuilderArena: ReaderArena + Send {
    fn allocate(&mut self, segment_id: u32, amount: WordCount32) -> Option<u32>;
    fn allocate_anywhere(&mut self, amount: WordCount32) -> (SegmentId, u32);

    /// Returns the words of segment `id` that have been allocated so far.
    ///
    /// This is written on the trait itself rather than going through `as_reader()`
    /// so that a read of the builder's own memory is a single dynamic dispatch.
    fn get_segment(&self, id: u32) -> Result<&[u8]>;
    fn get_segment_unchecked(&self, id: u32) -> &[u8] {
        <Self as ReaderArena>::get_segment(self, id).expect("segment id handed out by the arena")
    }

    /// Returns the whole storage of segment `id`, including words that have not been
    /// allocated yet. New allocations are handed out from the start of that range.
    fn get_segment_mut(&mut self, id: u32) -> &mut [u8];

    fn as_reader(&self) -> &dyn ReaderArena;
}

/// Per-segment bookkeeping. The bytes themselves stay with the `Allocator`.
struct BuilderSegment {
    /// Total number of words the segment could potentially use.
    capacity: u32,

    /// Number of words already used in the segment.
    allocated: u32,
}

#[cfg(feature = "alloc")]
type BuilderSegmentArray = alloc::vec::Vec<BuilderSegment>;

#[cfg(not(feature = "alloc"))]
#[derive(Default)]
struct BuilderSegmentArray {
    // In the no-alloc case, we only allow a single segment.
    segment: Option<BuilderSegment>,
}

#[cfg(not(feature = "alloc"))]
impl BuilderSegmentArray {
    fn iter(&self) -> core::option::Iter<'_, BuilderSegment> {
        self.segment.iter()
    }

    fn len(&self) -> usize {
        match self.segment {
            Some(_) => 1,
            None => 0,
        }
    }

    fn push(&mut self, segment: BuilderSegment) {
        if self.segment.is_some() {
            panic!("multiple segments are not supported in no-alloc mode")
        }
        self.segment = Some(segment);
    }
}

#[cfg(not(feature = "alloc"))]
impl core::ops::Index<usize> for BuilderSegmentArray {
    type Output = BuilderSegment;

    fn index(&self, index: usize) -> &Self::Output {
        assert_eq!(index, 0);
        match &self.segment {
            Some(s) => s,
            None => panic!("no segment"),
        }
    }
}

#[cfg(not(feature = "alloc"))]
impl core::ops::IndexMut<usize> for BuilderSegmentArray {
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        assert_eq!(index, 0);
        match &mut self.segment {
            Some(s) => s,
            None => panic!("no segment"),
        }
    }
}

pub struct BuilderArenaImplInner<A>
where
    A: Allocator,
{
    allocator: Option<A>, // None if has already been deallocated.
    segments: BuilderSegmentArray,
}

pub struct BuilderArenaImpl<A>
where
    A: Allocator,
{
    inner: BuilderArenaImplInner<A>,
}

impl<A> BuilderArenaImpl<A>
where
    A: Allocator,
{
    pub fn new(allocator: A) -> Self {
        Self {
            inner: BuilderArenaImplInner {
                allocator: Some(allocator),
                segments: Default::default(),
            },
        }
    }

    /// Allocates a new segment with capacity for at least `minimum_size` words.
    pub fn allocate_segment(&mut self, minimum_size: WordCount32) -> Result<()> {
        self.inner.allocate_segment(minimum_size)
    }

    pub fn get_segments_for_output(&self) -> OutputSegments<'_> {
        let reff = &self.inner;
        if reff.segments.len() == 1 {
            OutputSegments::SingleSegment([reff.segment_bytes(0)])
        } else {
            #[cfg(feature = "alloc")]
            {
                let mut v = alloc::vec::Vec::with_capacity(reff.segments.len());
                for id in 0..reff.segments.len() {
                    v.push(reff.segment_bytes(id));
                }
                OutputSegments::MultiSegment(v)
            }
            #[cfg(not(feature = "alloc"))]
            {
                panic!("invalid number of segments: {}", reff.segments.len());
            }
        }
    }

    pub fn len(&self) -> usize {
        self.inner.segments.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Retrieves the underlying `Allocator`, deallocating all currently-allocated
    /// segments.
    pub fn into_allocator(mut self) -> A {
        self.inner.deallocate_all();
        self.inner.allocator.take().unwrap()
    }
}

impl<A> BuilderArenaImpl<A>
where
    A: Allocator,
{
    /// Builders read their own memory with an unlimited traversal budget (nothing on
    /// the wire is attacker-controlled at this point) and no nesting limit, exactly
    /// like the reader arena of a builder turned into one.
    pub(crate) fn options(&self) -> message::ReaderOptions {
        message::ReaderOptions {
            traversal_limit_in_words: None,
            nesting_limit: i32::MAX,
        }
    }
}

impl<A> ReaderArena for BuilderArenaImpl<A>
where
    A: Allocator,
    A: Sync,
{
    fn get_segment(&self, id: u32) -> Result<&[u8]> {
        if usize::try_from(id).map_or(true, |id| id >= self.inner.segments.len()) {
            return Err(Error::from_kind(ErrorKind::InvalidSegmentId(id)));
        }
        Ok(self.inner.segment_bytes(usize::try_from(id).unwrap()))
    }

    fn nesting_limit(&self) -> i32 {
        0x7fffffff
    }

    fn size_in_words(&self) -> usize {
        let mut result = 0;
        for seg in self.inner.segments.iter() {
            result += seg.allocated as usize
        }
        result
    }
}

impl<A> BuilderArenaImplInner<A>
where
    A: Allocator,
{
    /// Allocates a new segment with capacity for at least `minimum_size` words.
    fn allocate_segment(&mut self, minimum_size: WordCount32) -> Result<()> {
        let seg = match &mut self.allocator {
            Some(a) => a.allocate_segment(minimum_size),
            None => unreachable!(),
        };
        self.segments.push(BuilderSegment {
            capacity: u32::try_from(seg.len() / BYTES_PER_WORD).unwrap(),
            allocated: 0,
        });
        Ok(())
    }

    fn allocate(&mut self, segment_id: u32, amount: WordCount32) -> Option<u32> {
        let seg = &mut self.segments[segment_id as usize];
        if amount > seg.capacity - seg.allocated {
            None
        } else {
            let result = seg.allocated;
            seg.allocated += amount;
            Some(result)
        }
    }

    fn allocate_anywhere(&mut self, amount: u32) -> (SegmentId, u32) {
        // first try the existing segments, then try allocating a new segment.
        let allocated_len = u32::try_from(self.segments.len()).unwrap();
        for segment_id in 0..allocated_len {
            if let Some(idx) = self.allocate(segment_id, amount) {
                return (segment_id, idx);
            }
        }

        // Need to allocate a new segment.

        self.allocate_segment(amount).expect("allocate new segment");
        (
            allocated_len,
            self.allocate(allocated_len, amount)
                .expect("use freshly-allocated segment"),
        )
    }

    fn deallocate_all(&mut self) {
        if let Some(a) = &mut self.allocator {
            for (id, seg) in self.segments.iter().enumerate() {
                a.deallocate_segment(SegmentId::try_from(id).unwrap(), seg.allocated);
            }
        }
    }

    /// The part of segment `id` that has been allocated so far.
    fn segment_bytes(&self, id: usize) -> &[u8] {
        let seg = &self.segments[id];
        let bytes = self
            .allocator
            .as_ref()
            .unwrap()
            .segment(SegmentId::try_from(id).unwrap());
        &bytes[..seg.allocated as usize * BYTES_PER_WORD]
    }
}

impl<A> BuilderArena for BuilderArenaImpl<A>
where
    A: Allocator,
    A: Send + Sync,
{
    fn allocate(&mut self, segment_id: u32, amount: WordCount32) -> Option<u32> {
        self.inner.allocate(segment_id, amount)
    }

    fn allocate_anywhere(&mut self, amount: WordCount32) -> (SegmentId, u32) {
        self.inner.allocate_anywhere(amount)
    }

    fn get_segment(&self, id: u32) -> Result<&[u8]> {
        if usize::try_from(id).map_or(true, |id| id >= self.inner.segments.len()) {
            return Err(Error::from_kind(ErrorKind::InvalidSegmentId(id)));
        }
        Ok(self.inner.segment_bytes(usize::try_from(id).unwrap()))
    }

    fn get_segment_mut(&mut self, id: u32) -> &mut [u8] {
        assert!((id as usize) < self.inner.segments.len());
        self.inner
            .allocator
            .as_mut()
            .unwrap()
            .segment_mut(id as SegmentId)
    }

    fn as_reader(&self) -> &dyn ReaderArena {
        self
    }
}

impl<A> Drop for BuilderArenaImplInner<A>
where
    A: Allocator,
{
    fn drop(&mut self) {
        self.deallocate_all()
    }
}

pub struct NullArena;

impl ReaderArena for NullArena {
    fn get_segment(&self, _id: u32) -> Result<&[u8]> {
        Err(Error::from_kind(ErrorKind::TriedToReadFromNullArena))
    }

    fn nesting_limit(&self) -> i32 {
        0x7fffffff
    }

    fn size_in_words(&self) -> usize {
        0
    }
}

/// An arena designed for the specific case of reading messages from single-segment
/// byte arrays in generated code, including constants and raw schema nodes. The bytes
/// must hold a whole number of words. Bounds are checked on the slice, so the
/// constructor does not need to be marked `unsafe`. Does *not* enforce a read limit
/// or a nesting limit.
pub struct GeneratedCodeArena {
    bytes: &'static [u8],
}

impl GeneratedCodeArena {
    pub const fn new(bytes: &'static [u8]) -> Self {
        assert!((bytes.len() as u64) < u32::MAX as u64);
        Self { bytes }
    }

    fn words(&self) -> &'static [u8] {
        &self.bytes[..self.bytes.len() / BYTES_PER_WORD * BYTES_PER_WORD]
    }
}

impl ReaderArena for GeneratedCodeArena {
    fn get_segment(&self, id: u32) -> Result<&[u8]> {
        if id == 0 {
            Ok(self.words())
        } else {
            Err(Error::from_kind(ErrorKind::InvalidSegmentId(id)))
        }
    }

    fn nesting_limit(&self) -> i32 {
        0x7fffffff
    }

    fn size_in_words(&self) -> usize {
        self.bytes.len() / BYTES_PER_WORD
    }
}
