//! A schema whose method takes a capability, through the generator.
//!
//! ## Why this schema
//!
//! `Greeter.greet` takes a `Callback` argument. A parameter holding an interface is the
//! bidirectional case — the caller hands the callee a callable object — and it needs an
//! entry point that takes a capability table, because only the caller knows which side
//! hosts each entry. The generator has to emit that method *only* where the schema
//! allows it: unconditionally would give every other method an argument it cannot use.
//!
//! `fixtures/callback_req.bin` is `capnp compile -o-` output for
//! `fixtures/callback.capnp`, checked in so this test needs no compiler at run time.
//! The behavioural half of this — that the frame actually carries the descriptor — lives
//! in `capnp-rpc/tests/callbacks.rs`, because a generator crate depending on the RPC
//! crate would be a cycle.

use capnp::message::Reader;
use capnpc::schema::{NodeKind, Request};

const CALLBACK_REQUEST: &[u8] = include_bytes!("fixtures/callback_req.bin");

/// The schema parses and declares the two interfaces the test expects.
#[test]
fn the_fixture_declares_both_interfaces() {
    let msg = Reader::new(CALLBACK_REQUEST).expect("fixture parses");
    let req = Request::read(&msg).expect("request reads");
    let nodes = req.nodes().expect("nodes");

    let interfaces = nodes
        .iter()
        .filter(|n| n.kind == NodeKind::Interface)
        .count();
    assert_eq!(interfaces, 2, "Callback and Greeter");
}

/// A params struct holding an interface gets a table-taking entry point.
///
/// The assertion is on both sides: `greet_with_caps` must exist, and `ping_with_caps`
/// must not. A generator that emitted both would be adding an unusable argument to a
/// method whose params hold nothing.
#[test]
fn only_a_params_capability_gets_a_table_argument() {
    let msg = Reader::new(CALLBACK_REQUEST).unwrap();
    let req = Request::read(&msg).unwrap();
    let source = capnpc::codegen::generate(&req).expect("generates");

    assert!(
        source.contains("pub fn greet_with_caps("),
        "params holding a callback need a table argument:\n{source}"
    );
    assert!(
        source.contains("params: &::capnp_rpc::Params,"),
        "the argument carries the capability table with the payload:\n{source}"
    );
    assert!(
        source.contains("self.cap.frames_for_params(Self::TYPE_ID, 0, params)"),
        "the call derives descriptors from the params rather than taking them twice:\n{source}"
    );
    assert!(
        !source.contains("pub fn ping_with_caps("),
        "ping has no capability to describe:\n{source}"
    );
}

/// The generated bindings compile against the runtime.
///
/// A table-taking method is new code in the generator's output, and a shape that only
/// looks right can still fail to type-check: the descriptor type has to be reachable
/// from the generated module, which is exactly where a wrong path would show up.
#[test]
fn the_generated_callback_module_compiles() {
    let msg = Reader::new(CALLBACK_REQUEST).unwrap();
    let req = Request::read(&msg).unwrap();
    let source = capnpc::codegen::generate(&req).unwrap();

    let dir = std::env::temp_dir().join("capnpc_callback_compile_test");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    // The temp crate gets its own `[workspace]` so cargo does not try to attach it to
    // the capnp-rs workspace, whose member list it is not in.
    let manifest = format!(
        r#"[package]
name = "generated-callback-test"
version = "0.0.0"
edition = "2021"

[workspace]

[dependencies]
capnp = {{ path = "{}" }}
capnp-rpc = {{ path = "{}" }}
"#,
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("capnp")
            .display(),
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("capnp-rpc")
            .display()
    );
    std::fs::write(dir.join("Cargo.toml"), manifest).unwrap();
    std::fs::write(dir.join("src/lib.rs"), source).unwrap();

    let status = std::process::Command::new(env!("CARGO"))
        .args(["build", "--quiet"])
        .current_dir(&dir)
        .status()
        .expect("spawn cargo");
    assert!(
        status.success(),
        "generated callback bindings must compile (see {} )",
        dir.display()
    );
}
