//! Message containers.
//!
//! A [`Reader`] borrows immutable segment bytes. It is `Send + Sync` through auto
//! traits because it has no interior mutability: the traversal budget is owned by
//! the caller and passed in as `&mut`, not stored here.

pub use budget::{Budget, DEFAULT_NESTING_LIMIT, DEFAULT_TRAVERSAL_LIMIT_WORDS};
pub use builder::Builder;
pub use cursor::Cursor;
pub use reader::{Reader, SEGMENTS_COUNT_LIMIT};
pub use struct_builder::StructBuilder;
pub use struct_reader::StructReader;
pub use word::{
    Allocator, HeapAllocator, ScratchSpaceAllocator, Segment, SingleSegmentAllocator, Word,
};

pub mod arena;
mod budget;
pub mod builder;
pub mod canonical;
pub mod copy;
mod cursor;
mod reader;
mod struct_builder;
mod struct_reader;
pub mod word;
