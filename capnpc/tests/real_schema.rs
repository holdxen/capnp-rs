//! Tests against a request produced by the real C++ `capnp` compiler.
//!
//! `fixtures/request.bin` is `capnp compile -o- test.capnp` output (capnp 1.5.0),
//! checked in so these tests need no compiler at run time.
//!
//! These are the tests that matter most for the schema reader: hand-built requests
//! can only confirm the generator agrees with *its own* understanding of the wire
//! layout. A real request is ground truth, and it caught three wrong slot numbers
//! that hand-built tests happily passed.

// Loop counters are used as expected discriminants; the sets are tiny by design.
#![allow(clippy::cast_possible_truncation)]

use std::path::Path;

use capnp::message::Reader;
use capnpc::schema::{NodeKind, Request, Type};

const REAL_REQUEST: &[u8] = include_bytes!("fixtures/request.bin");

fn request<'a>(msg: &'a Reader<'a>) -> Request<'a, 'a> {
    Request::read(msg).expect("real request parses")
}

fn nodes() -> Vec<capnpc::schema::Node> {
    let msg = Reader::new(REAL_REQUEST).expect("fixture is a valid message");
    let req = request(&msg);
    req.nodes().expect("nodes")
}

fn find(name: &str) -> capnpc::schema::Node {
    nodes()
        .into_iter()
        .find(|n| n.display_name.ends_with(name))
        .unwrap_or_else(|| panic!("node {name} must be present"))
}

#[test]
fn reads_every_node_from_the_real_request() {
    let nodes = nodes();
    assert_eq!(
        nodes.len(),
        6,
        "file, Person, employment, PhoneNumber, Type, AddressBook"
    );

    assert_eq!(nodes[0].kind, NodeKind::File);
    assert_eq!(nodes[0].display_name, "test.capnp");
}

#[test]
fn reads_struct_sizes() {
    let person = find("Person");
    assert_eq!(person.kind, NodeKind::Struct);
    assert_eq!(person.data_word_count, 1);
    assert_eq!(person.pointer_count, 4);
}

#[test]
fn reads_field_slots_exactly() {
    let person = find("Person");
    // Reference values read from the same request with upstream's generated code.
    let expected: [(&str, u16, u32, Type); 5] = [
        ("id", 0, 0, Type::UInt(32)),
        ("name", 1, 0, Type::Text),
        ("email", 2, 1, Type::Text),
        ("phones", 3, 2, Type::List(Box::new(Type::Struct(0)))), // id compared separately
        ("employment", 4, 0, Type::Void),
    ];
    assert_eq!(person.fields.len(), expected.len());
    for (i, (name, code_order, offset, ty)) in expected.iter().enumerate() {
        let f = &person.fields[i];
        assert_eq!(&f.name, name, "field {i} name");
        assert_eq!(f.code_order, *code_order, "field {i} codeOrder");
        assert_eq!(f.offset, *offset, "field {i} slot.offset");
        match ty {
            // The list element type carries a node id that varies, so compare shape only.
            Type::List(_) => assert!(matches!(f.ty, Type::List(_)), "field {i} is a list"),
            _ => assert_eq!(&f.ty, ty, "field {i} type"),
        }
        // None of these are union members, so the masked default applies.
        assert_eq!(
            f.discriminant_value,
            u16::MAX,
            "field {i} is not a union member"
        );
    }
}

#[test]
fn reads_union_discriminants() {
    let union = find("employment");
    assert_eq!(union.kind, NodeKind::Struct);
    assert_eq!(union.discriminant_count, 4);
    assert_eq!(union.discriminant_offset, 2);

    // The four members carry discriminants 0..=3 in declaration order.
    assert_eq!(union.fields.len(), 4);
    for (i, f) in union.fields.iter().enumerate() {
        assert_eq!(f.discriminant_value, i as u16, "member {i} discriminant");
        assert_eq!(f.code_order, i as u16, "member {i} codeOrder");
    }
}

#[test]
fn reads_enumerants() {
    let ty = find("Type");
    assert_eq!(ty.kind, NodeKind::Enum);
    assert_eq!(ty.enumerants.len(), 3);
    assert_eq!(ty.enumerants[0].name, "mobile");
    assert_eq!(ty.enumerants[1].name, "home");
    assert_eq!(ty.enumerants[2].name, "work");
    for (i, e) in ty.enumerants.iter().enumerate() {
        assert_eq!(e.code_order, i as u16);
    }
}

#[test]
fn reads_requested_files() {
    let msg = Reader::new(REAL_REQUEST).unwrap();
    let req = request(&msg);
    let files = req.requested_files().expect("requested files");
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].1, "test.capnp");
}

#[test]
fn generates_source_for_the_real_schema() {
    let msg = Reader::new(REAL_REQUEST).unwrap();
    let req = request(&msg);
    let source = capnpc::codegen::generate(&req).expect("generation succeeds");

    // Three structs and one enum should be emitted.
    assert!(source.contains("pub mod person"));
    assert!(source.contains("pub mod phone_number"));
    assert!(source.contains("pub mod address_book"));
    assert!(source.contains("pub enum Type") || source.contains("pub enum Type_"));

    // Scalar getters take no budget; pointer getters do.
    assert!(source.contains("pub fn get_id(self) -> u32"));
    assert!(source.contains("pub fn get_name(self, budget: &mut ::capnp::message::Budget)"));
    assert!(source.contains("pub fn get_email(self, budget: &mut ::capnp::message::Budget)"));
}

/// The generated module for a real schema must compile, including its list getters.
#[test]
fn real_schema_generated_code_compiles() {
    let msg = Reader::new(REAL_REQUEST).unwrap();
    let req = request(&msg);
    let source = capnpc::codegen::generate(&req).unwrap();

    // The schema has `List(Person)` and `List(PhoneNumber)`, so struct-list getters
    // must be present and typed.
    assert!(
        source.contains("::capnp::wire::StructList"),
        "struct list getter must be typed:\n{source}"
    );

    let dir = std::env::temp_dir().join("capnpc_realschema_compile");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let manifest = format!(
        r#"[package]
name = "realschema-compile-test"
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

    // `-D warnings` is part of the contract: unused imports, non-snake-case getters
    // and mis-cased type names all used to slip through a plain build.
    let status = std::process::Command::new(env!("CARGO"))
        .args(["build", "--quiet"])
        .env("RUSTFLAGS", "-D warnings")
        .current_dir(&dir)
        .status()
        .expect("spawn cargo");
    assert!(
        status.success(),
        "generated code must compile warning-free; see {}\n{source}",
        dir.display()
    );
}
