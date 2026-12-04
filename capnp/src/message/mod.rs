//! Message containers.
//!
//! A [`Reader`] borrows immutable segment bytes. It is `Send + Sync` through auto
//! traits because it has no interior mutability: the traversal budget is owned by
//! the caller and passed in as `&mut`, not stored here.

pub use budget::{Budget, DEFAULT_NESTING_LIMIT, DEFAULT_TRAVERSAL_LIMIT_WORDS};
pub use cursor::Cursor;
pub use reader::Reader as MessageReader;
pub use reader::{Reader, SEGMENTS_COUNT_LIMIT};
pub use struct_reader::StructReader;

#[cfg(feature = "alloc")]
pub use builder::Builder;
#[cfg(feature = "alloc")]
pub use builder::Builder as MessageBuilder;
#[cfg(feature = "alloc")]
pub use struct_builder::{Orphan, Orphanage, StructBuilder};
#[cfg(feature = "alloc")]
pub use word::{
    Allocator, HeapAllocator, ScratchSpaceAllocator, Segment, SingleSegmentAllocator, Word,
};

#[cfg(feature = "alloc")]
pub mod arena;
#[cfg(feature = "alloc")]
pub use arena::Arena;
mod budget;
#[cfg(feature = "alloc")]
pub mod builder;
#[cfg(feature = "alloc")]
pub mod canonical;
#[cfg(feature = "alloc")]
pub mod copy;
mod cursor;
mod reader;
#[cfg(feature = "alloc")]
mod struct_builder;
mod struct_reader;
#[cfg(feature = "alloc")]
pub mod word;
