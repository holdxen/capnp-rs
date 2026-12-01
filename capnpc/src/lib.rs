//! # Cap'n Proto code generator (skeleton)
//!
//! Invokes the C++ `capnp` executable to obtain a `CodeGeneratorRequest`, then emits
//! Rust source. The codegen pipeline itself is not implemented yet; this crate only
//! defines the entry points and the error type so `build.rs` wiring can be written.

#![forbid(unsafe_code)]

pub mod command;

/// Errors surfaced by the code generator.
pub use capnp::error::Error;
pub use capnp::error::Result;
