//! End-to-end tests through the real `capnp` executable.
//!
//! These are skipped (not failed) when `capnp` is absent, so the suite still runs on
//! machines and CI images without the C++ toolchain.

use std::path::Path;
use std::process::Command;

use capnpc::command::{CompilerCommand, capnp_available};

fn schema_path() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/test.capnp")
}

#[test]
fn capnp_is_detected() {
    // Informational: the other tests in this file skip when it is false.
    println!("capnp available: {}", capnp_available());
}

#[test]
fn compiles_a_schema_and_generates_compilable_code() {
    if !capnp_available() {
        eprintln!("skipping: capnp is not installed");
        return;
    }

    let dir = std::env::temp_dir().join("capnpc_e2e_compile");
    std::fs::create_dir_all(dir.join("src")).unwrap();

    // Step 1: write a schema and compile it with the real tool.
    let schema = dir.join("sample.capnp");
    std::fs::write(
        &schema,
        r"@0xea7e000100000010;

struct Item {
  id @0 :UInt32;
  label @1 :Text;
  price @2 :UInt64;
}

struct Inventory {
  items @0 :List(Item);
  owner @1 :Text;
}
",
    )
    .unwrap();

    let mut cmd = CompilerCommand::new();
    cmd.src_prefix(&dir)
        .file(&schema)
        .output_path(dir.join("src"));
    cmd.run()
        .expect("capnp compiles the schema and codegen succeeds");

    // Step 2: the generated file exists and looks like Rust.
    let generated = dir.join("src/sample_capnp.rs");
    assert!(generated.exists(), "generated module must be written");
    let source = std::fs::read_to_string(&generated).unwrap();
    assert!(source.contains("pub mod item"), "{source}");
    assert!(source.contains("pub mod inventory"), "{source}");
    assert!(source.contains("pub fn get_id(self) -> u32"), "{source}");
    assert!(
        source.contains("pub fn get_label(self, budget: &mut ::capnp::message::Budget)"),
        "pointer getter must take a budget:\n{source}"
    );

    // Step 3: compile the generated module against the runtime.
    let manifest = format!(
        r#"[package]
name = "e2e-compile-test"
version = "0.0.0"
edition = "2021"

[dependencies]
capnp = {{ path = "{}" }}
"#,
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("capnp")
            .display()
    );
    std::fs::write(dir.join("Cargo.toml"), manifest).unwrap();
    std::fs::write(dir.join("src/lib.rs"), &source).unwrap();

    let status = Command::new(env!("CARGO"))
        .args(["build", "--quiet"])
        .current_dir(&dir)
        .status()
        .expect("spawn cargo");
    assert!(
        status.success(),
        "code generated from a real schema must compile; see {}",
        dir.display()
    );
}

#[test]
fn raw_request_matches_the_checked_in_fixture_shape() {
    if !capnp_available() {
        eprintln!("skipping: capnp is not installed");
        return;
    }
    // Compiling the same fixture must produce a request our reader understands, with
    // the same node count as the checked-in copy.
    let mut cmd = CompilerCommand::new();
    cmd.file(schema_path());
    let bytes = cmd.raw_request().expect("capnp emits a request");

    let reader = capnp::message::Reader::new(&bytes).expect("request parses");
    let request = capnpc::schema::Request::read(&reader).expect("request root");
    let nodes = request.nodes().expect("nodes");
    assert_eq!(nodes.len(), 6, "same six nodes as the fixture");
    // `displayName` carries whatever path the compiler was given, so only the file
    // name is stable across invocation styles.
    assert!(
        nodes[0].display_name.ends_with("test.capnp"),
        "got {:?}",
        nodes[0].display_name
    );
}

#[test]
fn missing_files_are_reported_clearly() {
    let mut cmd = CompilerCommand::new();
    assert!(
        cmd.run().is_err(),
        "an empty command must not silently succeed"
    );
}
