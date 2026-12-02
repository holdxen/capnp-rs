//! The `capnpc-rust` plugin executable, run the way `capnp` runs it.
//!
//! `capnp compile -orust:<dir>` writes a `CodeGeneratorRequest` to the plugin's stdin and
//! expects `<stem>_capnp.rs` written into the directory, with `capnp` invoking the
//! executable from there. Testing through the real compiler is what proves the protocol:
//! the plugin could produce perfect code and still be unusable if it read the wrong
//! stream or wrote to the wrong place.
//!
//! The test skips when `capnp` is not installed, and when the plugin binary has not been
//! built — both are environment facts, not failures.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Directory holding the freshly built plugin binary.
fn plugin_dir() -> Option<PathBuf> {
    // `CARGO_BIN_EXE_<name>` is set for integration tests, which is exactly the built
    // artifact `capnp` needs to find on `PATH`.
    let exe = PathBuf::from(env!("CARGO_BIN_EXE_capnpc-rust"));
    exe.parent().map(Path::to_path_buf)
}

#[test]
fn capnp_compiles_a_schema_through_the_plugin() {
    if !capnpc::command::capnp_available() {
        eprintln!("skipping: the `capnp` executable is not available");
        return;
    }
    let Some(plugin) = plugin_dir() else {
        eprintln!("skipping: the plugin binary has no parent directory");
        return;
    };

    let dir = std::env::temp_dir().join("capnpc_plugin_protocol");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("out")).unwrap();

    // A schema with an interface: its method's params and results nodes are named
    // `say$Params`, which is where an identifier that Rust rejects first appears.
    let schema = dir.join("greeting.capnp");
    std::fs::write(
        &schema,
        r"@0x8123456789abcdef;

interface Greeting {
  struct Request { name @0 :Text; }
  struct Reply { message @0 :Text; }
  greet @0 (request: Request) -> (reply: Reply);
}
",
    )
    .unwrap();

    // The plugin runs with the output directory as its working directory and finds
    // `capnpc-rust` on `PATH`.
    let existing = std::env::var("PATH").unwrap_or_default();
    let path = format!(
        "{}{}{existing}",
        plugin.display(),
        if cfg!(windows) { ';' } else { ':' }
    );
    let status = Command::new("capnp")
        .arg("compile")
        .arg(format!("-orust:{}", dir.join("out").display()))
        .arg(&schema)
        .env("PATH", path)
        .status()
        .expect("spawn capnp");
    assert!(status.success(), "`capnp compile -orust:` must succeed");

    let generated = dir.join("out").join("greeting_capnp.rs");
    let source = std::fs::read_to_string(&generated).expect("the plugin wrote the bindings");

    // A `$` in a method's synthesized node name must not reach an *identifier*. The
    // name itself is data and keeps its original spelling — a schema named
    // `sayHello$Params` is still called that, and rewriting it would misreport the
    // schema.
    let code_without_names = source
        .lines()
        .filter(|line| !line.trim_start().starts_with("name:"))
        .collect::<String>();
    assert!(
        !code_without_names.contains('$'),
        "a `$` must not appear in an identifier, got:\n{source}"
    );
    assert!(
        source.contains("pub static GREET_PARAMS_SCHEMA"),
        "and the identifier derived from it is sanitized"
    );
    assert!(
        source.contains("pub mod greeting"),
        "the interface's request/reply structs are emitted under its module"
    );
    assert!(
        source.contains("pub fn get_request"),
        "the params accessor is generated"
    );

    // An interface must generate a client. Without one a caller hand-builds the `Call`
    // envelope and re-derives the interface id, which is the guesswork the generator
    // exists to remove.
    assert!(
        source.contains("pub struct Client {"),
        "interfaces must generate a client"
    );
    assert!(
        source.contains("Self::TYPE_ID"),
        "the interface id must come from the schema"
    );
    assert!(
        source.contains("pub fn greet("),
        "interface methods must be generated"
    );
    assert!(
        source.contains("pub fn take_greet("),
        "and so must the return interpreter"
    );

    // The server side is generated from the same schema: a trait with one method per
    // method, plus a dispatcher mapping the peer's ordinal to it. Hand-writing that
    // mapping is where an off-by-one ordinal becomes an "unknown method" at runtime.
    assert!(
        source.contains("pub trait Server"),
        "interfaces must generate a server trait"
    );
    assert!(
        source.contains("pub struct ServerDispatch"),
        "and a dispatcher"
    );
    assert!(
        source.contains("<S as Server>::greet"),
        "the dispatcher must map ordinals to trait methods"
    );

    // The generated code must also describe itself, or reflection only works for
    // schemas someone described by hand.
    assert!(
        source.contains("pub static") && source.contains("StructSchema"),
        "a struct schema table is emitted"
    );
    assert!(
        source.contains("::capnp::schema::Field {"),
        "with one entry per field"
    );
}
