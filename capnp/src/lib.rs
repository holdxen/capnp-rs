//! # Cap'n Proto runtime — 100% safe Rust
//!
//! Design contract for this crate (enforced by the workspace lints):
//!
//! * `unsafe_code = "forbid"` — no raw pointers, no transmutes, no pointer arithmetic.
//! * No locks (`Mutex`, `RwLock`) anywhere.
//! * No atomics anywhere. Sharing a message across threads is achieved by making
//!   the message type immutable-by-construction and `Send + Sync` via auto traits.
//! * All message locations are *indexes* (`(segment_id, word_index)`), never addresses.

#![forbid(unsafe_code)]
#![cfg_attr(not(feature = "std"), no_std)]

// The runtime can work without the standard library as long as a heap is available:
// segments, decoded messages and generated buffers all live in `Vec`s.
#[cfg(feature = "alloc")]
extern crate alloc;

/// Number of bytes in one Cap'n Proto word.
pub const BYTES_PER_WORD: usize = 8;

/// Number of bits in one Cap'n Proto word.
pub const BITS_PER_WORD: usize = 64;

pub mod error;
pub mod message;
pub mod schema;
pub mod wire;

#[cfg(feature = "std")]
pub mod serialize;

#[cfg(feature = "alloc")]
pub mod serialize_packed;
