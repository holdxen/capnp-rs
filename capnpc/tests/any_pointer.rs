//! An `AnyPointer` field through the generator.
//!
//! A struct field declared `AnyPointer` gets a `get_` returning
//! `capnp::any::AnyPointer`, a `set_` that copies another message's object in, and an
//! `init_..._struct` for the common "allocate then fill" case. The generated module is
//! compiled together with a caller that round-trips a struct through the field, which is
//! the only proof that the accessors' lifetimes and the copy path typecheck together.

use std::path::Path;

use capnp::message::Reader;
use capnpc::schema::Request;

const SCHEMA: &str = r"@0xcafe1234dead0001;

struct Holder {
  value @0 :AnyPointer;
}
";

#[test]
// The assertions are the point: each names one accessor the generator must emit, so
// splitting the list across helpers would separate a claim from its message.
#[allow(clippy::too_many_lines)]
fn an_any_pointer_field_is_generated_and_round_trips() {
    if !capnpc::command::capnp_available() {
        eprintln!("skipping: the `capnp` executable is not available");
        return;
    }

    let dir = std::env::temp_dir().join("capnpc_any_pointer");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("out")).unwrap();
    let schema = dir.join("any_pointer.capnp");
    std::fs::write(&schema, SCHEMA).unwrap();

    let request_bytes = capnpc::command::CompilerCommand::new()
        .file(&schema)
        .raw_request()
        .expect("capnp produces a request");
    let reader = Reader::new(&request_bytes).unwrap();
    let request = Request::read(&reader).unwrap();
    let source = capnpc::codegen::generate(&request).expect("generation succeeds");

    assert!(source.contains("pub fn get_value"), "getter:\n{source}");
    assert!(source.contains("pub fn set_value"), "setter:\n{source}");
    assert!(
        source.contains("pub fn init_value_struct"),
        "struct initializer:\n{source}"
    );
    assert!(
        source.contains("pub fn init_value_list"),
        "list initializer:\n{source}"
    );
    assert!(
        source.contains("pub fn init_value_struct_list"),
        "struct-list initializer:\n{source}"
    );

    let generated = dir.join("out").join("any_pointer_capnp.rs");
    std::fs::write(&generated, &source).unwrap();

    let project = dir.join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    let capnp = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("capnp");
    let rpc = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("capnp-rpc");
    std::fs::write(
        project.join("Cargo.toml"),
        format!(
            r#"[package]
name = "any-pointer-compile-test"
version = "0.0.0"
edition = "2021"

[dependencies]
capnp = {{ path = "{}" }}
"#,
            capnp.display()
        ),
    )
    .unwrap();
    let _ = rpc;
    std::fs::write(
        project.join("src/lib.rs"),
        format!(
            r"
pub mod any_pointer_capnp {{ include!({generated:?}); }}

use capnp::message::{{Builder, Budget, Reader}};

/// Writes a struct into an AnyPointer field, then reads it back through the generated
/// accessors. This forces the getter/setter/init signatures to typecheck.
pub fn round_trip() -> capnp::error::Result<u32> {{
    let mut source_builder = Builder::new_default();
    let source_root = source_builder.init_root_struct(1, 0)?;
    source_root.set_u32(source_builder.arena_mut(), 0, 0x99)?;
    let source_bytes = source_builder.to_bytes()?;
    let source = Reader::new(&source_bytes)?;
    let pointer = source.root_any_pointer();

    let mut holder_builder = Builder::new_default();
    let root = holder_builder.init_root_struct(0, 1)?;
    let holder = any_pointer_capnp::holder::Builder {{ builder: root }};
    holder.set_value(holder_builder.arena_mut(), &pointer)?;
    let out = holder_builder.to_bytes()?;

    let reader = Reader::new(&out)?;
    let mut budget = Budget::default_limits();
    let holder = any_pointer_capnp::holder::Reader {{
        reader: reader.root(&mut budget)?,
    }};
    let value = holder.get_value()?;
    Ok(value.as_struct(&mut budget)?.get_u32(0))
}}

/// Exercises the generated list initializers too.
pub fn init_lists() -> capnp::error::Result<()> {{
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(0, 1)?;
    let holder = any_pointer_capnp::holder::Builder {{ builder: root }};
    let _ = holder.init_value_list(builder.arena_mut(), capnp::wire::ElementSize::Byte, 2)?;
    let _ = holder.init_value_struct_list(builder.arena_mut(), 3, 1, 0)?;
    Ok(())
}}
",
            generated = generated.display()
        ),
    )
    .unwrap();

    let status = std::process::Command::new(env!("CARGO"))
        .args(["build", "--quiet"])
        .env("RUSTFLAGS", "-D warnings")
        .current_dir(&project)
        .status()
        .expect("spawn cargo");
    assert!(
        status.success(),
        "generated AnyPointer bindings must compile warning-free; see {}",
        project.display()
    );
}
