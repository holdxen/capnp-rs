//! `capnpc-rust`: the `capnp` compiler plugin.
//!
//! ## The plugin protocol
//!
//! `capnp compile -orust:<dir>` runs this executable as a plugin. The compiler writes a
//! serialized `CodeGeneratorRequest` to **stdin**, sets the working directory to `<dir>`,
//! and expects the plugin to write its output files there. Nothing is exchanged on
//! stdout, which is the part of the contract that is easy to get wrong: printing
//! anything there makes `capnp` report a malformed reply instead of a code error.
//!
//! ## Why one file per schema
//!
//! `Request.requestedFiles` names each schema the user asked for. Generating one
//! `<stem>_capnp.rs` per file mirrors upstream and lets a `build.rs` pull in exactly
//! the modules it needs, rather than one bucket holding every schema in the request's
//! import closure.

use std::io::Read;
use std::path::Path;

use capnp::message::Reader;

fn main() {
    if let Err(error) = run() {
        // A plugin's failure reaches the user as `capnp`'s exit status, so the cause
        // has to be printed here or it is lost.
        eprintln!("capnpc-rust: {error}");
        std::process::exit(1);
    }
}

fn run() -> capnpc::Result<()> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .read_to_end(&mut bytes)
        .map_err(|_| capnp::error::Error::BuildFailed("cannot read the request from stdin"))?;

    let reader = Reader::new(&bytes)
        .map_err(|_| capnp::error::Error::BuildFailed("stdin did not contain a message"))?;
    let request = capnpc::schema::Request::read(&reader)
        .map_err(|_| capnp::error::Error::BuildFailed("cannot parse the code generator request"))?;

    // Generation runs once over the whole request: a schema's output may reference types
    // from a file it imports, so the node table must cover the closure.
    let source = capnpc::codegen::generate(&request)?;

    let mut written = 0;
    for (_id, name) in request.requested_files()? {
        let stem = Path::new(&name)
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or(capnp::error::Error::BuildFailed(
                "a requested file has no name",
            ))?;
        let out = format!("{}_capnp.rs", capnpc::command::module_stem(stem));
        std::fs::write(&out, &source)
            .map_err(|_| capnp::error::Error::BuildFailed("cannot write the generated file"))?;
        written += 1;
    }

    if written == 0 {
        // The compiler always names at least one file; zero means the request shape
        // changed. Writing nothing would look like success.
        return Err(capnp::error::Error::BuildFailed(
            "the request named no files to generate",
        ));
    }
    Ok(())
}
