//! `build.rs` convenience API, mirroring upstream's `CompilerCommand`.
//!
//! Shells out to the C++ `capnp` executable to obtain a serialized
//! `CodeGeneratorRequest`, then runs code generation on it. A `build.rs` calls
//! [`CompilerCommand::run`] and the generated modules are pulled in with
//! `capnp::generated_code!`.

use std::path::{Path, PathBuf};
use std::process::Command;

use capnp::message::Reader;

use crate::Error;

/// Configures and runs schema compilation.
#[derive(Debug, Default)]
pub struct CompilerCommand {
    files: Vec<PathBuf>,
    src_prefixes: Vec<PathBuf>,
    import_paths: Vec<PathBuf>,
    output_path: Option<PathBuf>,
    no_standard_import: bool,
}

impl CompilerCommand {
    /// A command with no files configured.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a prefix stripped from generated module paths (may be called repeatedly).
    pub fn src_prefix(&mut self, prefix: impl Into<PathBuf>) -> &mut Self {
        self.src_prefixes.push(prefix.into());
        self
    }

    /// Adds an import search path.
    pub fn import_path(&mut self, path: impl Into<PathBuf>) -> &mut Self {
        self.import_paths.push(path.into());
        self
    }

    /// Adds a schema file to compile.
    pub fn file(&mut self, path: impl Into<PathBuf>) -> &mut Self {
        self.files.push(path.into());
        self
    }

    /// Overrides the output directory, which defaults to `OUT_DIR`.
    pub fn output_path(&mut self, path: impl Into<PathBuf>) -> &mut Self {
        self.output_path = Some(path.into());
        self
    }

    /// Skips the standard imports (`/usr/include/capnp` and friends).
    pub fn no_standard_import(&mut self) -> &mut Self {
        self.no_standard_import = true;
        self
    }

    /// Returns the serialized `CodeGeneratorRequest` for the configured schemas.
    ///
    /// Separate from [`Self::run`] so callers — and tests — can inspect the compiler's
    /// output without writing files.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when no files were configured.
    /// - [`Error::BuildFailed`] when the `capnp` executable is missing or fails.
    pub fn raw_request(&self) -> Result<Vec<u8>, Error> {
        Self::capnp_output(&self.request_args())
    }

    /// Arguments that make `capnp` emit a `CodeGeneratorRequest` on stdout.
    fn request_args(&self) -> Vec<String> {
        let mut args = vec!["compile".to_string(), "-o-".to_string()];
        if self.no_standard_import {
            args.push("--no-standard-import".to_string());
        }
        for prefix in &self.src_prefixes {
            args.push(format!("--src-prefix={}", prefix.display()));
        }
        for path in &self.import_paths {
            args.push(format!("--import-path={}", path.display()));
        }
        for file in &self.files {
            args.push(file.display().to_string());
        }
        args
    }

    /// Runs `capnp` and returns its standard output.
    fn capnp_output(args: &[String]) -> Result<Vec<u8>, Error> {
        let output = Command::new("capnp").args(args).output().map_err(|e| {
            Error::BuildFailed(match e.kind() {
                std::io::ErrorKind::NotFound => "the `capnp` executable was not found",
                _ => "failed to invoke `capnp`",
            })
        })?;
        if !output.status.success() {
            return Err(Error::BuildFailed("`capnp compile` reported an error"));
        }
        Ok(output.stdout)
    }

    /// Compiles the configured schemas and writes Rust sources to the output directory.
    ///
    /// # Errors
    /// Fails when no files were configured, when `capnp` cannot run, or when a schema
    /// uses a construct the generator does not support yet.
    pub fn run(&mut self) -> Result<(), Error> {
        if self.files.is_empty() {
            return Err(Error::BuildFailed("no schema files were configured"));
        }
        let request_bytes = self.raw_request()?;
        let reader = Reader::new(&request_bytes).map_err(|_| {
            Error::BuildFailed("`capnp` produced bytes that are not a Cap'n Proto message")
        })?;
        let request = crate::schema::Request::read(&reader)
            .map_err(|_| Error::BuildFailed("failed to parse the code generator request"))?;
        let source = crate::codegen::generate(&request)?;

        let output_dir = self
            .output_path
            .clone()
            .or_else(|| std::env::var_os("OUT_DIR").map(PathBuf::from))
            .ok_or(Error::BuildFailed(
                "no output directory: set OUT_DIR or call output_path()",
            ))?;
        std::fs::create_dir_all(&output_dir)
            .map_err(|_| Error::BuildFailed("could not create the output directory"))?;

        // One file per requested schema, named `<stem>_capnp.rs`, so
        // `capnp::generated_code!(mod foo_capnp)` finds it. The stem is normalized to a
        // Rust module name first: `wasm-hello-world.capnp` otherwise yields
        // `wasm-hello-world_capnp.rs`, which no `mod` declaration can name.
        for file in &self.files {
            let stem = file
                .file_stem()
                .and_then(|s| s.to_str())
                .ok_or(Error::BuildFailed("schema path has no file name"))?;
            let out_path = output_dir.join(format!("{}_capnp.rs", module_stem(stem)));
            std::fs::write(&out_path, &source)
                .map_err(|_| Error::BuildFailed("could not write generated source"))?;
            println!("cargo:rerun-if-changed={}", file.display());
        }
        Ok(())
    }
}

/// Reports whether a `capnp` executable is runnable.
///
/// Useful in `build.rs` to produce a clear message instead of a cryptic failure.
#[must_use]
pub fn capnp_available() -> bool {
    Command::new("capnp")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

/// Path of the `capnp` executable that would be invoked.
#[must_use]
pub fn capnp_path() -> Option<PathBuf> {
    let out = Command::new("sh")
        .args(["-c", "command -v capnp"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8(out.stdout).ok()?;
    Some(Path::new(path.trim()).to_path_buf())
}

/// A schema file's stem as a Rust module name: `wasm-hello-world` -> `wasm_hello_world`.
///
/// A `mod` declaration cannot contain `-`, and the generated module is meant to be
/// usable as written (`generated_code!(mod wasm_hello_world_capnp)`). Any other
/// character Rust rejects in an identifier becomes `_`, which is the same rule upstream
/// applies when it derives a module name from a file name.
#[must_use]
pub fn module_stem(stem: &str) -> String {
    stem.chars()
        .map(|ch| match ch {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '_' => ch,
            _ => '_',
        })
        .collect()
}
