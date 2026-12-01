//! Message containers.
//!
//! A [`Reader`] borrows immutable segment bytes. It is `Send + Sync` through auto
//! traits because it has no interior mutability: the traversal budget is owned by
//! the caller and passed in as `&mut`, not stored here.

pub use reader::Reader;
pub use skeleton::{Budget, StructReader};

mod reader;
mod skeleton;
