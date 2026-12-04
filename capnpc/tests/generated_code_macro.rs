//! The `generated_code!` macro, exercised the way a real project uses it.
//!
//! ## Why this needs a real crate
//!
//! The macro expands to `include!(concat!(env!("OUT_DIR"), "/", file))`, so it cannot be
//! checked from inside a test: `OUT_DIR` is set by Cargo for a crate that has a
//! `build.rs`, and nothing else defines it. A doctest that never runs the expansion
//! would only prove the syntax parses.
//!
//! So this test builds a crate the way a user would: `build.rs` runs `capnpc` against a
//! schema, and `lib.rs` pulls the output in with one macro call. What it proves is the
//! whole path — the compiler writes `OUT_DIR`, the macro finds the file, and the
//! generated code compiles inside a module the macro declared.

use std::path::Path;

/// Whether the `capnp` executable is available.
fn capnp_available() -> bool {
    capnpc::command::capnp_available()
}

#[test]
fn generated_code_macro_imports_the_output() {
    if !capnp_available() {
        eprintln!("skipping: the `capnp` executable is not available");
        return;
    }

    let dir = std::env::temp_dir().join("capnpc_generated_code_macro");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();

    // The schema the build script will compile.
    let schema = dir.join("thing.capnp");
    std::fs::write(
        &schema,
        r"@0xc0ffee1234567890;

struct Thing {
  id @0 :UInt32;
  name @1 :Text;
}
",
    )
    .unwrap();

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let capnp = root.join("capnp").display().to_string();
    let capnpc = Path::new(env!("CARGO_MANIFEST_DIR")).display().to_string();

    std::fs::write(
        dir.join("Cargo.toml"),
        format!(
            r#"[package]
name = "generated-code-macro-test"
version = "0.0.0"
edition = "2021"

[workspace]

[dependencies]
capnp = {{ path = "{capnp}" }}

[build-dependencies]
capnpc = {{ path = "{capnpc}" }}
"#
        ),
    )
    .unwrap();

    // A build script that emits `thing_capnp.rs` into `OUT_DIR`, which is what the
    // macro's `include!` resolves against.
    std::fs::write(
        dir.join("build.rs"),
        r#"fn main() {
    capnpc::CompilerCommand::new()
        .file("thing.capnp")
        .run()
        .expect("the schema compiles");
}
"#,
    )
    .unwrap();

    // The whole point: one macro call, no `#[allow(...)]` list at the call site.
    std::fs::write(
        dir.join("src/lib.rs"),
        r#"#![forbid(unsafe_code)]

capnp::generated_code!(pub mod thing_capnp);

#[cfg(test)]
mod tests {
    #[test]
    fn the_generated_reader_is_usable() {
        let mut builder = capnp::message::Builder::new_default();
        let root = builder.init_root_struct(1, 1).unwrap();
        let thing = super::thing_capnp::thing::Builder { builder: root };
        thing.set_id(builder.arena_mut(), 7).unwrap();
        thing.set_name(builder.arena_mut(), "macro").unwrap();
        let bytes = builder.to_bytes().unwrap();

        let reader = capnp::message::Reader::new(&bytes).unwrap();
        let mut budget = capnp::message::Budget::new(64);
        let root = reader.root(&mut budget).unwrap();
        let thing = super::thing_capnp::thing::Reader { reader: root };
        assert_eq!(thing.get_id(), 7);
        assert_eq!(thing.get_name(&mut budget).unwrap(), b"macro");
    }
}
"#,
    )
    .unwrap();

    // `test` rather than `build`: the generated reader is exercised, not just compiled.
    let status = std::process::Command::new(env!("CARGO"))
        .args(["test", "--quiet"])
        .current_dir(&dir)
        .status()
        .expect("spawn cargo");
    assert!(
        status.success(),
        "the macro must produce a usable module (see {} )",
        dir.display()
    );
}
