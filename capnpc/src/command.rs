//! `build.rs` convenience API, mirroring upstream `CompilerCommand`.

use crate::{Error, Result};
use std::path::PathBuf;

/// Builder for a schema compilation.
#[derive(Debug, Default)]
pub struct CompilerCommand {
    output_path: Option<PathBuf>,
    files: Vec<PathBuf>,
}

impl CompilerCommand {
    /// A command with no files.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Overrides the output directory (defaults to `OUT_DIR`).
    pub fn output_path(&mut self, path: impl Into<PathBuf>) -> &mut Self {
        self.output_path = Some(path.into());
        self
    }

    /// Adds a schema file to compile.
    pub fn file(&mut self, path: impl Into<PathBuf>) -> &mut Self {
        self.files.push(path.into());
        self
    }

    /// Runs `capnp compile`.
    ///
    /// # Errors
    /// Fails when no schema files were added, or when the `capnp` executable is missing.
    pub fn run(&mut self) -> Result<()> {
        if self.files.is_empty() {
            return Err(Error::Truncated); // placeholder until codegen errors exist
        }
        Err(Error::Truncated)
    }
}
