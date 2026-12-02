//! The generator against upstream's `calculator.capnp`.
//!
//! This schema is the hardest realistic input: three nested interfaces (`Calculator`,
//! `Value`, `Function`), an enum, unions with groups (`Expression.call`,
//! `sendResultsTo`-style nesting), a `List(Expression)`, and **interface-typed fields**
//! (`previousResult @1 :Value`, `function @3 :Function`). Those interface fields are
//! what a purely data-oriented generator has no answer for, so they are the reason this
//! test exists.
//!
//! The real compiler must be installed: the request comes from `capnp compile -o-`,
//! because a hand-built fixture would not prove the generator reads the compiler's
//! actual output for this schema.

use std::path::Path;

use capnp::message::Reader;
use capnpc::schema::Request;

/// The schema, vendored beside the RPC examples so the test needs no compiler input path.
const SCHEMA: &str = "../capnp-rpc/examples/schema/calculator.capnp";

#[test]
fn generates_and_compiles_for_the_calculator_schema() {
    if !capnpc::command::capnp_available() {
        eprintln!("skipping: the `capnp` executable is not available");
        return;
    }
    let dir = std::env::temp_dir().join("capnpc_calculator");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("out")).unwrap();
    let schema = dir.join("calculator.capnp");
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join(SCHEMA), &schema)
        .expect("the calculator schema is vendored");

    let request_bytes = capnpc::command::CompilerCommand::new()
        .file(&schema)
        .raw_request()
        .expect("capnp produces a request");
    let reader = Reader::new(&request_bytes).unwrap();
    let request = Request::read(&reader).unwrap();
    let source = capnpc::codegen::generate(&request).expect("generation succeeds");

    // Three interfaces, each with a client and a server trait.
    assert_eq!(
        source.matches("pub struct Client {").count(),
        3,
        "Calculator, Value and Function each get a client"
    );
    assert_eq!(
        source.matches("pub trait Server").count(),
        3,
        "and each gets a server trait"
    );

    // `Value` is reachable as a field type, so its accessor must be a capability index
    // rather than a struct follow: `previousResult @1 :Value` is an interface field.
    assert!(
        source.contains("get_previous_result") || source.contains("get_previousResult"),
        "an interface-typed field must have an accessor"
    );
    assert!(
        source.contains("get_capability") || source.contains("set_capability"),
        "interface fields are capability indices"
    );

    // A `List(Expression)` is a plain primitive list of pointer elements, so the
    // accessor must not try to construct a typed view that has no lifetime parameters.
    assert!(
        !source.contains("wire::ListBody<'a"),
        "a raw list body takes no lifetimes"
    );

    std::fs::write(dir.join("out").join("calculator_capnp.rs"), &source).unwrap();

    // The only proof that matters: it compiles. Structural assertions cannot catch a
    // signature that does not typecheck, and this schema has the shapes most likely to
    // produce one — nested builders, capability setters and primitive lists.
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
name = "calculator-compile-test"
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
            "pub mod calculator_capnp {{ include!({:?}); }}",
            dir.join("out").join("calculator_capnp.rs").display()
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
        "generated code for calculator.capnp must compile warning-free; see {}",
        project.display()
    );
}
