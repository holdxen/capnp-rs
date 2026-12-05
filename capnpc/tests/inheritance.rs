//! Interface inheritance through the generator.
//!
//! `Directory extends(Node)`: a `Directory` capability must answer `Node`'s methods too,
//! because a call to an inherited method names the **declaring** interface's id. The
//! generated `Server` therefore extends `Node::Server`, and its dispatch accepts `Node`'s
//! interface id and routes to `<S as node::Server>::...`. The generated `Client` exposes
//! the inherited view via `as_node()`.
//!
//! The request comes from the real `capnp` compiler, and the assertions are followed by
//! compiling the generated module together with an implementation that satisfies both
//! `node::Server` and `directory::Server` — structure checks cannot catch a supertrait
//! that does not typecheck.

use std::path::Path;

use capnp::message::Reader;
use capnpc::schema::Request;

const SCHEMA: &str = r"@0xd1a2b3c4d5e6f708;

interface Node {
  isDirectory @0 () -> (result :Bool);
}

interface Directory extends(Node) {
  list @0 () -> (count :UInt32);
}
";

#[test]
fn inheritance_is_generated_and_compiles() {
    if !capnpc::command::capnp_available() {
        eprintln!("skipping: the `capnp` executable is not available");
        return;
    }

    let dir = std::env::temp_dir().join("capnpc_inheritance");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("out")).unwrap();
    let schema = dir.join("inheritance.capnp");
    std::fs::write(&schema, SCHEMA).unwrap();

    let request_bytes = capnpc::command::CompilerCommand::new()
        .file(&schema)
        .raw_request()
        .expect("capnp produces a request");
    let reader = Reader::new(&request_bytes).unwrap();
    let request = Request::read(&reader).unwrap();
    let source = capnpc::codegen::generate(&request).expect("generation succeeds");

    // The derived `Server` trait extends the base one, so an implementation satisfies both.
    assert!(
        source.contains("node::Server +"),
        "Directory::Server must extend Node::Server:\n{source}"
    );
    // Dispatch accepts Node's id and reaches the inherited method through the base trait.
    assert!(
        source.contains("<S as ") && source.contains("::Server>::is_directory("),
        "dispatch must route an inherited method to the declaring interface:\n{source}"
    );
    // The derived client can be viewed through the base interface.
    assert!(
        source.contains("pub fn as_node("),
        "Directory::Client must expose the inherited Node view:\n{source}"
    );

    let generated = dir.join("out").join("inheritance_capnp.rs");
    std::fs::write(&generated, &source).unwrap();

    // Compile the generated code with an implementation of BOTH Server traits. If the
    // supertrait were missing, `impl directory::Server` alone would leave `Node`'s method
    // unimplemented and this would fail; if dispatch were wrong, the `ServerDispatch`
    // monomorphization below would fail to typecheck.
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
name = "inheritance-compile-test"
version = "0.0.0"
edition = "2021"

[dependencies]
capnp = {{ path = "{}" }}
capnp-rpc = {{ path = "{}" }}
"#,
            capnp.display(),
            rpc.display()
        ),
    )
    .unwrap();
    std::fs::write(
        project.join("src/lib.rs"),
        format!(
            r#"
pub mod inheritance_capnp {{ include!({generated:?}); }}

use std::sync::Arc;

struct Dir;

#[capnp_rpc::async_trait]
impl inheritance_capnp::node::Server for Dir {{
    async fn is_directory(
        self: &Arc<Self>,
        _params: capnp_rpc::Params,
    ) -> capnp::error::Result<capnp_rpc::Results> {{
        Err(capnp::error::Error::BuildFailed("isDirectory"))
    }}
}}

#[capnp_rpc::async_trait]
impl inheritance_capnp::directory::Server for Dir {{
    async fn list(
        self: &Arc<Self>,
        _params: capnp_rpc::Params,
    ) -> capnp::error::Result<capnp_rpc::Results> {{
        Err(capnp::error::Error::BuildFailed("list"))
    }}
}}

/// Forces `ServerDispatch<Dir>::call` to monomorphize, exercising the inherited arm.
pub fn dispatchable() -> Arc<dyn capnp_rpc::Capability> {{
    Arc::new(inheritance_capnp::directory::ServerDispatch::new(Arc::new(Dir), 1))
}}
"#,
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
        "generated inheritance bindings must compile warning-free; see {}",
        project.display()
    );
}
