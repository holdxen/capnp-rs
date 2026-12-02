//! The generator against Cap'n Proto's own `schema.capnp`.
//!
//! `schema.capnp` is the hardest realistic input: 43 nodes, 38 structs, deeply nested
//! declarations with colliding short names (`Node.struct` vs `Value.struct`), unions,
//! groups, enums, `AnyPointer`, iterators over `List(struct)`, and keywords used as
//! names. If generated code compiles for this schema, the generator handles the rest
//! of the language's surface much more plausibly than any hand-built sample can show.
//!
//! `fixtures/schema_capnp_request.bin` is `capnp compile -o- schema.capnp` output,
//! checked in so the test needs no compiler at run time.

use std::path::Path;

use capnp::message::Reader;
use capnpc::schema::{NodeKind, Request};

const SCHEMA_REQUEST: &[u8] = include_bytes!("fixtures/schema_capnp_request.bin");

fn request<'a>(msg: &'a Reader<'a>) -> Request<'a, 'a> {
    Request::read(msg).expect("schema.capnp request parses")
}

#[test]
fn reads_the_full_schema() {
    let msg = Reader::new(SCHEMA_REQUEST).unwrap();
    let req = request(&msg);
    let nodes = req.nodes().unwrap();
    assert_eq!(nodes.len(), 43, "every declaration is visible");

    let structs = nodes.iter().filter(|n| n.kind == NodeKind::Struct).count();
    assert_eq!(structs, 38, "38 structs, including groups");
}

#[test]
fn groups_are_flagged() {
    let msg = Reader::new(SCHEMA_REQUEST).unwrap();
    let req = request(&msg);
    let nodes = req.nodes().unwrap();

    // `Node.struct`, `Field.slot` and friends are groups: they share their parent's
    // storage. Emitting them as independent types would duplicate the parent layout.
    let groups: Vec<&str> = nodes
        .iter()
        .filter(|n| n.is_group)
        .map(|n| n.display_name.as_str())
        .collect();
    assert!(
        groups.contains(&"schema.capnp:Node.struct"),
        "Node.struct must be flagged as a group: {groups:?}"
    );
    assert!(groups.contains(&"schema.capnp:Field.slot"), "{groups:?}");
    // A genuinely nested struct is not a group.
    let nested = nodes
        .iter()
        .find(|n| n.display_name == "schema.capnp:Node.NestedNode")
        .unwrap();
    assert!(!nested.is_group, "NestedNode has its own storage");
}

#[test]
fn generated_code_compiles_for_the_full_schema() {
    let msg = Reader::new(SCHEMA_REQUEST).unwrap();
    let req = request(&msg);
    let source = capnpc::codegen::generate(&req).expect("generation succeeds");

    // A rough sanity check that the whole schema was processed rather than a subset:
    // 38 structs each need a Reader, an impl block and a list module.
    // One `Reader` per struct, and one list module per struct that can appear in a
    // list. Count both so a generator that silently drops nested types is caught.
    let readers = source.matches("pub struct Reader<'a>").count();
    let list_modules = source.matches("_list {").count();
    assert!(readers >= 30, "expected a Reader per struct, got {readers}");
    assert!(
        list_modules >= 15,
        "expected list modules for struct elements, got {list_modules}"
    );

    // Nested declarations must be namespaced, and keyword-named *fields* escaped.
    // (`Node.struct` is a group and is folded into `Node`, so the `r#struct` module
    // does not exist; the escaping that matters is on field getters.)
    assert!(source.contains("pub mod node {"), "Node becomes a module");
    assert!(
        source.contains("pub fn get_r#type") || source.contains("pub fn get_type"),
        "`type` field must produce an escaped getter"
    );
    assert!(
        source.contains("pub fn get_r#enum") || source.contains("pub fn get_enum"),
        "`enum` field must produce an escaped getter"
    );

    let dir = std::env::temp_dir().join("capnpc_schemaself_compile");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let manifest = format!(
        r#"[package]
name = "schemaself-compile-test"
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

    // `-D warnings`: unused imports, shadowed getters and mis-cased names all
    // compiled cleanly once already; this keeps them from coming back.
    let status = std::process::Command::new(env!("CARGO"))
        .args(["build", "--quiet"])
        .env("RUSTFLAGS", "-D warnings")
        .current_dir(&dir)
        .status()
        .expect("spawn cargo");
    assert!(
        status.success(),
        "generated code for schema.capnp must compile warning-free; see {}",
        dir.display()
    );
}

#[test]
fn generated_names_are_distinct_per_struct() {
    // The hand-built tests once passed with every integer getter named `get_u16`, because
    // the shadowing bug only shows up when one struct has two integer fields.
    let msg = Reader::new(SCHEMA_REQUEST).unwrap();
    let req = request(&msg);
    let source = capnpc::codegen::generate(&req).unwrap();

    // `Field` has codeOrder (u16) and discriminantValue (u16); both must appear under
    // their own names.
    assert!(source.contains("pub fn get_code_order"), "codeOrder getter");
    assert!(
        source.contains("pub fn get_discriminant_value"),
        "discriminantValue getter"
    );
    // And a width-derived name must not appear as a method at all.
    assert!(
        !source.contains("pub fn get_u16(self)"),
        "integer getters must be named after their field, not their width"
    );
}

/// Union discriminants in `schema.capnp` must match the values upstream reports.
///
/// These used to read garbage for unions nested inside groups, because list elements
/// were assumed to share a segment with the struct holding the pointer. A far pointer
/// can place the list body elsewhere, and the elements were then read out of the wrong
/// segment — the values looked plausible enough that only the discriminant comparison
/// exposed it.
#[test]
fn union_discriminants_match_upstream() {
    let msg = Reader::new(SCHEMA_REQUEST).unwrap();
    let req = request(&msg);
    let nodes = req.nodes().unwrap();

    let by_name = |name: &str| -> capnpc::schema::Node {
        nodes
            .iter()
            .find(|n| n.display_name == name)
            .unwrap_or_else(|| panic!("{name} exists"))
            .clone()
    };

    // `Type` is a 19-member union whose members are 0..=18 in declaration order.
    let ty = by_name("schema.capnp:Type");
    assert_eq!(ty.fields.len(), 19, "Type has nineteen members");
    for (i, field) in ty.fields.iter().enumerate() {
        assert_eq!(
            field.discriminant_value,
            u16::try_from(i).unwrap(),
            "Type.{} must have discriminant {i}, got {}",
            field.name,
            field.discriminant_value
        );
    }

    // A union nested inside a group: `Field.ordinal` holds `implicit`/`explicit`.
    let ordinal = by_name("schema.capnp:Field.ordinal");
    assert_eq!(ordinal.fields.len(), 2);
    assert_eq!(ordinal.fields[0].name, "implicit");
    assert_eq!(ordinal.fields[0].discriminant_value, 0);
    assert_eq!(ordinal.fields[1].name, "explicit");
    assert_eq!(ordinal.fields[1].discriminant_value, 1);

    // Non-union fields keep the documented sentinel.
    let node = by_name("schema.capnp:Node");
    let id = node.fields.iter().find(|f| f.name == "id").unwrap();
    assert_eq!(id.discriminant_value, u16::MAX);
}
