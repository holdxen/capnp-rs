//! Wire-format decoding: pointers, element sizes, and pointer resolution.
//!
//! This module is pure decoding plus bounds checking. It never hands out a pointer;
//! it hands out word **indices** into a borrowed segment, so every later access goes
//! through a checked `slice` lookup.

pub mod element;
pub mod pointer;
pub mod resolve;

pub use element::{BITS_PER_WORD, BYTES_PER_WORD, ElementSize, round_bytes_up_to_words};
pub use pointer::{Kind, Pointer, body_word_index};
pub use resolve::{StructBody, Target, as_struct, follow, list_body_words};
