//! Message containers.
//!
//! A [`Reader`] borrows immutable segment bytes. It is `Send + Sync` through auto
//! traits because it has no interior mutability: the traversal budget is owned by
//! the caller and passed in as `&mut`, not stored here.

pub use cursor::Cursor;
pub use reader::{Reader, SEGMENTS_COUNT_LIMIT};
pub use struct_reader::{Budget, StructReader};

mod cursor;
mod reader;
mod struct_reader;
