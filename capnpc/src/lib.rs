//! # Cap'n Proto code generator
//!
//! The `capnp` executable emits a serialized `CodeGeneratorRequest`; this crate parses
//! it with the `capnp` runtime ([`schema`]) and emits Rust source ([`codegen`]).
//!
//! Because a request is ordinary Cap'n Proto data, the generation step can be
//! exercised without the C++ binary by feeding it a hand-built request — which is
//! what the tests do.

#![forbid(unsafe_code)]

pub mod codegen;
pub mod command;
pub mod schema;

/// Errors surfaced by the code generator.
pub use capnp::error::Error;
pub use capnp::error::Result;

/// The compiler driver, re-exported at the crate root.
///
/// A `build.rs` calls `capnpc::CompilerCommand::new()`, which is where upstream users
/// expect to find it. Leaving it only at `capnpc::command::CompilerCommand` means every
/// migration needs a path edit that has nothing to do with the rewrite.
pub use command::CompilerCommand;
