//! The generator against `rpc.capnp`, Cap'n Proto's RPC protocol schema.
//!
//! This is the schema the RPC layer is built on, and it is the hardest input tried so
//! far: 26 nodes with deeply nested unions and groups (`Call.sendResultsTo`,
//! `Return.which`, `Message.which`), inside a schema that also pulls in `schema.capnp`
//! through its imports.
//!
//! `fixtures/rpc_req.bin` is `capnp compile -o-` output for
//! `capnp-rpc/schema/rpc.capnp`, checked in so this test needs no compiler at run time.

use std::path::Path;

use capnp::message::Reader;
use capnpc::schema::{NodeKind, Request};

const RPC_REQUEST: &[u8] = include_bytes!("fixtures/rpc_req.bin");

#[test]
fn reads_the_rpc_schema() {
    let msg = Reader::new(RPC_REQUEST).expect("fixture is a valid message");
    let req = Request::read(&msg).expect("request parses");
    let nodes = req.nodes().expect("nodes");

    assert_eq!(nodes.len(), 26, "every declaration is visible");

    let structs = nodes.iter().filter(|n| n.kind == NodeKind::Struct).count();
    let enums = nodes.iter().filter(|n| n.kind == NodeKind::Enum).count();
    assert_eq!(structs, 22, "22 structs, including groups");
    assert_eq!(enums, 1, "one enum");
}

/// The RPC protocol's own structs must be present and recognisable.
#[test]
fn reads_protocol_structs() {
    let msg = Reader::new(RPC_REQUEST).unwrap();
    let req = Request::read(&msg).unwrap();
    let nodes = req.nodes().unwrap();

    for name in ["Call", "Return", "Finish", "Message", "Bootstrap"] {
        let found = nodes
            .iter()
            .any(|n| n.display_name.ends_with(name) && n.kind == NodeKind::Struct);
        assert!(found, "protocol struct {name} is present");
    }

    // `Call` has several fields but no union of its own; its `sendResultsTo` is a
    // nested group. Verified against upstream's bindings, which also report
    // discriminantCount 0 for Call.
    let call = nodes
        .iter()
        .find(|n| n.display_name.ends_with(":Call"))
        .expect("Call exists");
    assert!(call.fields.len() >= 5, "Call has several fields");
    assert_eq!(call.discriminant_count, 0, "Call itself has no union");

    // `Return` is where the protocol's main union lives: six variants.
    let ret = nodes
        .iter()
        .find(|n| n.display_name.ends_with(":Return"))
        .expect("Return exists");
    assert_eq!(ret.discriminant_count, 6, "Return has six union variants");
    assert_eq!(ret.discriminant_offset, 3, "Return's discriminant slot");
}

#[test]
fn generated_code_compiles_for_the_rpc_schema() {
    let msg = Reader::new(RPC_REQUEST).unwrap();
    let req = Request::read(&msg).unwrap();
    let source = capnpc::codegen::generate(&req).expect("generation succeeds");

    assert!(
        source.contains("pub mod call {"),
        "Call becomes a module: {}",
        source.len()
    );
    assert!(
        source.contains("pub mod message {"),
        "Message becomes a module"
    );
    assert!(
        source.contains("pub mod bootstrap {"),
        "Bootstrap becomes a module"
    );

    // A union member getter must exist, so dispatch code can query it.
    assert!(
        source.contains("pub fn which_raw") || source.contains("pub fn which("),
        "a union selector is generated"
    );

    // A list field needs a presence check. `PromisedAnswer.transform` is a list whose
    // null form is meaningful (it is the empty transform), so dispatch code has to be
    // able to tell "absent" from "empty" -- and it cannot without this.
    assert!(
        source.contains("pub fn has_transform(&self) -> bool"),
        "list fields must expose a presence check"
    );

    // An enum field is read from the data section, not followed as a pointer:
    // `Exception.type` is a u16 code. Reading it as a struct would walk a slot the
    // writer never wrote.
    assert!(
        source.contains("pub fn get_type(self) -> Option<self::r#type::Type>")
            || source.contains("pub fn get_type(self) -> Option<"),
        "an enum field gets a code-decoding getter"
    );

    let dir = std::env::temp_dir().join("capnpc_rpcschema_compile");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let manifest = format!(
        r#"[package]
name = "rpcschema-compile-test"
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

    let status = std::process::Command::new(env!("CARGO"))
        .args(["build", "--quiet"])
        .env("RUSTFLAGS", "-D warnings")
        .current_dir(&dir)
        .status()
        .expect("spawn cargo");
    assert!(
        status.success(),
        "generated code for rpc.capnp must compile warning-free; see {}",
        dir.display()
    );
}
