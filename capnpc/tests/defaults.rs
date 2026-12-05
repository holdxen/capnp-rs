//! Pointer defaults through the generator.
//!
//! A field of struct, list or `AnyPointer` type may declare a default object. The
//! generator copies that object out of the code-generator request into a `static`
//! message segment and builds a `const` reader over it, so an absent pointer reads as
//! the declared value without allocating or copying it into the message being read —
//! the same shape C++ uses for `CAPNP_DECLARE_POINTER_CONSTANT`.
//!
//! The generated code is compiled *and run* here: the values only prove the XOR
//! encoding was preserved if the reader actually decodes them.

use std::path::{Path, PathBuf};

use capnp::message::Reader;
use capnpc::schema::Request;

const SCHEMA: &str = include_str!("fixtures/defaults.capnp");

#[test]
fn pointer_defaults_are_generated_and_read_back() {
    if !capnpc::command::capnp_available() {
        eprintln!("skipping: the `capnp` executable is not available");
        return;
    }

    let dir = std::env::temp_dir().join("capnpc_pointer_defaults");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("out")).unwrap();

    let source = generate_source(&dir);
    // The default names carry the field offset, so the table entry and the getter
    // refer to the same object.
    assert!(
        source.contains("::capnp::schema::FieldDefault::Pointer(&DEFAULT_S_0)"),
        "the struct default is a pointer in the schema table:\n{source}"
    );
    assert!(
        source.contains("::capnp::schema::FieldDefault::Pointer(&DEFAULT_L_1)"),
        "the list default is a pointer in the schema table:\n{source}"
    );
    assert!(
        source.contains("Reader::from_segments(&DEFAULT_S_0_SEGMENTS, 0)"),
        "the default message is built by a const reader:\n{source}"
    );

    let generated = dir.join("out").join("defaults_capnp.rs");
    std::fs::write(&generated, &source).unwrap();
    let project = write_project(&dir, &generated);

    let status = std::process::Command::new(env!("CARGO"))
        .args(["run", "--quiet"])
        .env("RUSTFLAGS", "-D warnings")
        .current_dir(&project)
        .status()
        .expect("spawn cargo");
    assert!(
        status.success(),
        "generated pointer-default bindings must compile and read back; see {}",
        project.display()
    );
}

/// Compiles the fixture and generates the bindings.
fn generate_source(dir: &Path) -> String {
    let schema = dir.join("defaults.capnp");
    std::fs::write(&schema, SCHEMA).unwrap();
    let request_bytes = capnpc::command::CompilerCommand::new()
        .file(&schema)
        .raw_request()
        .expect("capnp produces a request");
    let reader = Reader::new(&request_bytes).unwrap();
    let request = Request::read(&reader).unwrap();
    capnpc::codegen::generate(&request).expect("generation succeeds")
}

/// Writes a crate that includes the generated file and exercises it, returning its root.
fn write_project(dir: &Path, generated: &Path) -> PathBuf {
    let project = dir.join("project");
    std::fs::create_dir_all(project.join("src")).unwrap();
    let capnp = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("capnp");
    std::fs::write(
        project.join("Cargo.toml"),
        format!(
            r#"[package]
name = "pointer-defaults-compile-test"
version = "0.0.0"
edition = "2021"

[dependencies]
capnp = {{ path = "{}" }}
"#,
            capnp.display()
        ),
    )
    .unwrap();
    std::fs::write(project.join("src/main.rs"), harness(generated)).unwrap();
    project
}

/// The program that reads every kind of default back.
fn harness(generated: &Path) -> String {
    format!(
        r#"
pub mod defaults_capnp {{ include!({generated:?}); }}

use capnp::message::{{Builder, Budget, Reader}};

fn read_u32(bytes: &[u8]) -> u32 {{
    u32::from_le_bytes(bytes.try_into().unwrap())
}}

fn main() -> capnp::error::Result<()> {{
    // Every pointer field stays null, so each getter must fall back to its default.
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(0, 6)?;
    let _holder = defaults_capnp::holder::Builder {{ builder: root }};
    let bytes = builder.to_bytes()?;

    let reader = Reader::new(&bytes)?;
    let mut budget = Budget::default_limits();
    let holder = defaults_capnp::holder::Reader {{
        reader: reader.root(&mut budget)?,
    }};
    // Nothing was written, so every presence check must stay false: the values below
    // come from the defaults, not from the message.
    assert!(!holder.has_s());
    assert!(!holder.has_l());
    assert!(!holder.has_sl());
    assert!(!holder.has_t());
    assert!(!holder.has_e());
    assert!(!holder.has_el());

    // An explicit `= ()` is a null pointer on the wire, so it must read as the empty
    // struct — whose fields then take *their* defaults, not zero.
    assert_eq!(holder.get_e(&mut budget)?.get_a(), 7, "empty struct default");
    assert_eq!(holder.get_el(&mut budget)?.len(), 0, "empty list default");

    // A struct default is read through the target's own accessors, so the element
    // struct's field default (a = 7) must have been applied when the object was built:
    // a store of the logical 42 would read back as 42 ^ 7.
    let inner = holder.get_s(&mut budget)?;
    assert_eq!(inner.get_a(), 42, "struct default value");
    assert_eq!(inner.get_text(&mut budget)?, b"hi", "struct default text");

    // A primitive list default: elements are not XORed, but the body lives in the
    // static segment.
    let list = holder.get_l(&mut budget)?;
    assert_eq!(list.len(), 3, "primitive list default length");
    for (index, want) in [1u32, 2, 3].iter().enumerate() {{
        assert_eq!(read_u32(list.element_bytes(index)?), *want, "default element {{index}}");
    }}

    // A struct-list default: each element is decoded through the element reader.
    let list = holder.get_sl(&mut budget)?;
    assert_eq!(list.len(), 2, "struct list default length");
    assert_eq!(list.get(0, &mut budget)?.get_a(), 1, "first element");
    assert_eq!(list.get(0, &mut budget)?.get_text(&mut budget)?, b"a");
    assert_eq!(list.get(1, &mut budget)?.get_a(), 2, "second element");

    // Text defaults still ride as literals rather than as an object.
    assert_eq!(holder.get_t(&mut budget)?, b"x");

    // The dynamic layer must agree with the generated accessors: same table, same
    // static reader.
    let dynamic = capnp::schema::DynamicStruct::new(
        reader.root(&mut budget)?,
        &defaults_capnp::holder::HOLDER_SCHEMA,
    );
    let value = dynamic.get("s")?;
    let capnp::schema::Value::Struct(inner) = value else {{
        panic!("s should read as a struct, got {{value:?}}");
    }};
    assert!(matches!(inner.get("a")?, capnp::schema::Value::UInt(42)));
    let value = dynamic.get("l")?;
    let capnp::schema::Value::List(items) = value else {{
        panic!("l should read as a list, got {{value:?}}");
    }};
    assert_eq!(items.len(), 3);
    assert!(matches!(
        items.get(1, &mut budget)?,
        capnp::schema::Value::UInt(2)
    ));

    // A written value still wins over the default.
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(0, 6)?;
    let holder = defaults_capnp::holder::Builder {{ builder: root }};
    let inner = holder.init_s(builder.arena_mut())?;
    inner.set_a(builder.arena_mut(), 5)?;
    let bytes = builder.to_bytes()?;
    let reader = Reader::new(&bytes)?;
    let mut budget = Budget::default_limits();
    let holder = defaults_capnp::holder::Reader {{
        reader: reader.root(&mut budget)?,
    }};
    assert!(holder.has_s());
    assert_eq!(holder.get_s(&mut budget)?.get_a(), 5, "written value wins");
    Ok(())
}}
"#,
        generated = generated.display()
    )
}
