//! End-to-end codegen tests that do not need the C++ `capnp` binary.
//!
//! A `CodeGeneratorRequest` is ordinary Cap'n Proto data, so a request can be built
//! with this crate's own writer, parsed by its own reader, and fed to the generator.
//! That exercises the entire pipeline — and the assertion that matters is that the
//! emitted code compiles against the runtime.

// Test scaffolding builds hand-written wire words, so narrow casts are deliberate.
#![allow(clippy::cast_possible_truncation)]
#![allow(clippy::explicit_auto_deref)]

use capnp::message::{Builder, Reader};
use capnpc::codegen;
use capnpc::schema::Request;

mod support;

/// Builds a `CodeGeneratorRequest` describing:
///
/// ```capnp
/// struct Person {
///   id    @0 :UInt32;
///   name  @1 :Text;
///   child @2 :Person;
/// }
/// ```
///
/// `CodeGeneratorRequest` has data slot 0 and four pointer slots; `nodes` is
/// pointer slot 0. Each `Node` has five data words and four pointers, where
/// `displayName` is pointer slot 0 and `struct.fields` is pointer slot 3.
/// Each `Field` has three data words and three pointers: `name` in pointer slot 0,
/// `slot.type` in pointer slot 2, `slot.offset` in data slot 3. A `Type` has two
/// data words (the union discriminant in word 0, `typeId` in word 1) and one
/// pointer (`list.elementType`).
fn build_request() -> Vec<u8> {
    let mut builder = Builder::new_default();
    // CodeGeneratorRequest: 1 data word (holds capnpVersion), 4 pointers.
    let req = builder.init_root_struct(1, 4).unwrap();

    // nodes list: 3 nodes (file, Person, and a second struct to prove multiple).
    let nodes = req
        .init_struct_list(builder.arena_mut(), 0, 2, 5, 4)
        .unwrap();

    // ---- Node 0: the file ----
    let file = req.get_struct_element(nodes, 0).unwrap();
    file.set_u64(builder.arena_mut(), 0, 0xfa1e_0001).unwrap();
    file.set_text(builder.arena_mut(), 0, "test.capnp").unwrap();
    // displayNamePrefixLength = 0
    // scopeId = 0
    // kind discriminant: file = 0 (the first union member)
    file.set_u16(builder.arena_mut(), 6, 0).unwrap(); // WHICH = file

    // ---- Node 1: struct Person ----
    let person = req.get_struct_element(nodes, 1).unwrap();
    person.set_u64(builder.arena_mut(), 0, 0xbeef_0001).unwrap();
    person
        .set_text(builder.arena_mut(), 0, "test.capnp:Person")
        .unwrap();
    person.set_u32(builder.arena_mut(), 2, 11).unwrap(); // prefix "test.capnp:".len() == 11
    person.set_u64(builder.arena_mut(), 3, 0xfa1e_0001).unwrap(); // scope
    // Node struct sizes: 1 data word, 2 pointers (name + child)
    person.set_u16(builder.arena_mut(), 7, 1).unwrap();
    person.set_u16(builder.arena_mut(), 12, 2).unwrap();
    // kind discriminant: struct = 1
    person.set_u16(builder.arena_mut(), 6, 1).unwrap(); // WHICH = struct

    // fields list: 3 fields, each a Field struct.
    let fields = person
        .init_struct_list(builder.arena_mut(), 3, 3, 3, 3)
        .unwrap();

    // Field 0: id @0 :UInt32 -> slot.offset 0, type uint32
    let f0 = person.get_struct_element(fields, 0).unwrap();
    f0.set_text(builder.arena_mut(), 0, "id").unwrap();
    f0.set_u16(builder.arena_mut(), 0, 0).unwrap(); // codeOrder
    f0.set_u32(builder.arena_mut(), 1, 0).unwrap(); // slot.offset
    let t0 = f0.init_struct(builder.arena_mut(), 2, 2, 1).unwrap();
    t0.set_u16(builder.arena_mut(), 0, 8).unwrap(); // Type union: uint32 = 8

    // Field 1: name @1 :Text -> slot.offset 0, type text
    let f1 = person.get_struct_element(fields, 1).unwrap();
    f1.set_text(builder.arena_mut(), 0, "name").unwrap();
    f1.set_u16(builder.arena_mut(), 0, 1).unwrap(); // codeOrder
    f1.set_u32(builder.arena_mut(), 1, 0).unwrap();
    let t1 = f1.init_struct(builder.arena_mut(), 2, 2, 1).unwrap();
    t1.set_u16(builder.arena_mut(), 0, 12).unwrap(); // Type union: text = 12

    // Field 2: child @2 :Person -> slot.offset 1, type struct typeId
    let f2 = person.get_struct_element(fields, 2).unwrap();
    f2.set_text(builder.arena_mut(), 0, "child").unwrap();
    f2.set_u16(builder.arena_mut(), 0, 2).unwrap(); // codeOrder
    f2.set_u32(builder.arena_mut(), 1, 1).unwrap();
    let t2 = f2.init_struct(builder.arena_mut(), 2, 2, 1).unwrap();
    t2.set_u16(builder.arena_mut(), 0, 16).unwrap(); // Type union: struct = 16
    t2.set_u64(builder.arena_mut(), 1, 0xbeef_0001).unwrap(); // struct.typeId

    builder.to_bytes().unwrap()
}

#[test]
fn generates_readers_from_a_self_built_request() {
    let bytes = build_request();
    let reader = Reader::new(&bytes).expect("request parses as a message");
    let request = Request::read(&reader).expect("request root resolves");

    let nodes = request.nodes().expect("nodes list");
    assert_eq!(nodes.len(), 2, "both nodes are visible");
    assert_eq!(nodes[1].display_name, "test.capnp:Person");
    assert_eq!(nodes[1].fields.len(), 3);

    let source = codegen::generate(&request).expect("generation succeeds");

    // The generated module must expose the fields with the shapes D2 fixed.
    assert!(source.contains("pub mod person"), "{source}");
    assert!(source.contains("pub fn get_id(self) -> u32"), "{source}");
    assert!(
        source.contains("pub fn get_name(self, budget: &mut ::capnp::message::Budget)"),
        "pointer getter must take the budget:\n{source}"
    );
    assert!(
        source.contains("pub fn has_name(&self) -> bool"),
        "{source}"
    );
    assert!(
        source.contains("pub fn get_child(self, budget: &mut ::capnp::message::Budget)"),
        "{source}"
    );
    // Every pointer field needs a presence check, list fields included: a null
    // pointer and an empty list both read as "no elements", and without it a caller
    // cannot tell a missing list from an empty one.
    for name in ["name", "child"] {
        assert!(
            source.contains(&format!("pub fn has_{name}(&self) -> bool")),
            "missing presence check for {name}:\n{source}"
        );
    }
}

#[test]
fn generated_code_compiles_against_the_runtime() {
    // The strongest check available without rustc-in-test: the emitted source is
    // parsed as a module by this test binary only if it is written to disk and
    // compiled. Instead, assert the structural properties that make it compile:
    // every getter body is balanced, and no getter omits its budget.
    let bytes = build_request();
    let reader = Reader::new(&bytes).unwrap();
    let request = Request::read(&reader).unwrap();
    let source = codegen::generate(&request).unwrap();

    assert_eq!(
        source.matches('{').count(),
        source.matches('}').count(),
        "braces must balance:\n{source}"
    );
    // A pointer getter without `budget` would not compile against the runtime.
    for line in source.lines() {
        if line.contains("get_text(") || line.contains("get_struct(") {
            assert!(line.contains("budget"), "call site missing budget: {line}");
        }
    }
}

/// An interface field is a capability: the wire carries a table index, never the
/// object, so the generated accessors expose that index rather than pretending a
/// callable handle can be conjured from bytes alone.
#[test]
fn interface_fields_are_capability_indices() {
    let mut builder = Builder::new_default();
    let req = builder.init_root_struct(1, 4).unwrap();
    let nodes = req
        .init_struct_list(builder.arena_mut(), 0, 1, 5, 4)
        .unwrap();
    let node = req.get_struct_element(nodes, 0).unwrap();
    node.set_u64(builder.arena_mut(), 0, 1).unwrap();
    node.set_text(builder.arena_mut(), 0, "x:Foo").unwrap();
    node.set_u32(builder.arena_mut(), 2, 2).unwrap();
    node.set_u16(builder.arena_mut(), 7, 0).unwrap();
    node.set_u16(builder.arena_mut(), 12, 1).unwrap();
    node.set_u16(builder.arena_mut(), 6, 1).unwrap(); // WHICH = struct
    let fields = node
        .init_struct_list(builder.arena_mut(), 3, 1, 3, 3)
        .unwrap();
    let f = node.get_struct_element(fields, 0).unwrap();
    f.set_text(builder.arena_mut(), 0, "iface").unwrap();
    f.set_u32(builder.arena_mut(), 1, 0).unwrap();
    let t = f.init_struct(builder.arena_mut(), 2, 2, 1).unwrap();
    t.set_u16(builder.arena_mut(), 0, 17).unwrap(); // interface

    let bytes = builder.to_bytes().unwrap();
    let reader = Reader::new(&bytes).unwrap();
    let request = Request::read(&reader).unwrap();
    let source = codegen::generate(&request).unwrap();

    assert!(
        source.contains("pub fn get_iface(self) -> ::capnp::error::Result<u32>"),
        "an interface getter reads the capability index:\n{source}"
    );
    assert!(
        source.contains("self.reader.get_capability(0)"),
        "through the capability accessor, not a struct follow:\n{source}"
    );
    assert!(
        source.contains("pub fn set_iface(&self, arena: &mut ::capnp::message::Arena, index: u32)"),
        "and the setter takes an index, because the sender owns the table:\n{source}"
    );
}

/// A field type the generator cannot represent must be refused rather than emitted.
#[test]
fn rejects_unsupported_types_rather_than_emitting_broken_code() {
    let mut builder = Builder::new_default();
    let req = builder.init_root_struct(1, 4).unwrap();
    let nodes = req
        .init_struct_list(builder.arena_mut(), 0, 1, 5, 4)
        .unwrap();
    let node = req.get_struct_element(nodes, 0).unwrap();
    node.set_u64(builder.arena_mut(), 0, 1).unwrap();
    node.set_text(builder.arena_mut(), 0, "x:Foo").unwrap();
    node.set_u32(builder.arena_mut(), 2, 2).unwrap();
    node.set_u16(builder.arena_mut(), 7, 0).unwrap();
    node.set_u16(builder.arena_mut(), 12, 1).unwrap();
    node.set_u16(builder.arena_mut(), 6, 1).unwrap(); // WHICH = struct
    let fields = node
        .init_struct_list(builder.arena_mut(), 3, 1, 3, 3)
        .unwrap();
    let f = node.get_struct_element(fields, 0).unwrap();
    f.set_text(builder.arena_mut(), 0, "weird").unwrap();
    f.set_u32(builder.arena_mut(), 1, 0).unwrap();
    let t = f.init_struct(builder.arena_mut(), 2, 2, 1).unwrap();
    // 19 is not a discriminant `Type` declares, so no field type maps to it.
    t.set_u16(builder.arena_mut(), 0, 19).unwrap();

    let bytes = builder.to_bytes().unwrap();
    let reader = Reader::new(&bytes).unwrap();
    let request = Request::read(&reader).unwrap();
    let err = codegen::generate(&request).unwrap_err();
    assert!(matches!(err, capnp::error::Error::BuildFailed(_)), "{err}");
}

#[test]
fn generated_source_is_inspectable() {
    // Print the generated source so a human can review the shape; the structural
    // assertions above are what the test actually enforces.
    let bytes = build_request();
    let reader = Reader::new(&bytes).unwrap();
    let request = Request::read(&reader).unwrap();
    let source = codegen::generate(&request).unwrap();
    println!("--- generated ---\n{source}\n--- end ---");

    // A generated module must be importable by name, and every getter must be inside
    // a `impl` block rather than floating at module scope.
    assert!(source.contains("impl<'a> Reader<'a> {"));
    assert!(source.contains("pub struct Reader<'a>"));
    assert!(
        !source.contains("fn get_id(self) -> u32 {}\n\n"),
        "no empty bodies"
    );
}

/// Compiles the generated source for real.
///
/// Structural assertions cannot prove the code compiles; this test writes the
/// generated module into the `capnp` crate's test target and builds it, so a
/// signature mismatch with the runtime fails here rather than downstream.
#[test]
fn generated_code_actually_compiles() {
    let bytes = build_request();
    let reader = Reader::new(&bytes).unwrap();
    let request = Request::read(&reader).unwrap();
    let source = codegen::generate(&request).unwrap();

    // The generated module refers to `crate::person`, so it is compiled as part of a
    // crate that re-exports itself at `person`.
    let dir = std::env::temp_dir().join("capnpc_generated_compile_test");
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = format!(
        r#"[package]
name = "generated-compile-test"
version = "0.0.0"
edition = "2021"

[dependencies]
capnp = {{ path = "{}" }}
"#,
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("capnp")
            .display()
    );
    std::fs::write(dir.join("Cargo.toml"), manifest).unwrap();
    std::fs::create_dir_all(dir.join("src")).unwrap();
    // `crate::person` resolves because the module is at the crate root.
    std::fs::write(dir.join("src/lib.rs"), source).unwrap();

    let status = std::process::Command::new(env!("CARGO"))
        .args(["build", "--quiet"])
        .current_dir(&dir)
        .status()
        .expect("spawn cargo");
    assert!(
        status.success(),
        "generated source must compile against the runtime (see {} )",
        dir.display()
    );
}

/// An enum node generates a `#[repr(u16)]` enum plus a total `from_code`.
#[test]
fn generates_enum_from_a_self_built_request() {
    let mut builder = Builder::new_default();
    let req = builder.init_root_struct(1, 4).unwrap();
    // 5 pointer slots: displayName, nestedNodes, annotations, fields, enumerants.
    let nodes = req
        .init_struct_list(builder.arena_mut(), 0, 1, 5, 5)
        .unwrap();

    let e = req.get_struct_element(nodes, 0).unwrap();
    e.set_u64(builder.arena_mut(), 0, 0xea7e_0001).unwrap();
    e.set_text(builder.arena_mut(), 0, "PhoneType").unwrap();
    e.set_u16(builder.arena_mut(), 6, 2).unwrap(); // WHICH = enum

    // enumerants list: 3 members.
    let enums = e.init_struct_list(builder.arena_mut(), 3, 3, 1, 2).unwrap();
    for (i, name) in ["mobile", "home", "work"].iter().enumerate() {
        let m = e.get_struct_element(enums, i).unwrap();
        m.set_text(builder.arena_mut(), 0, *name).unwrap();
        m.set_u16(builder.arena_mut(), 0, i as u16).unwrap();
    }

    let bytes = builder.to_bytes().unwrap();
    let reader = Reader::new(&bytes).unwrap();
    let request = Request::read(&reader).unwrap();
    let source = codegen::generate(&request).unwrap();

    assert!(source.contains("pub enum PhoneType"), "{source}");
    assert!(source.contains("#[repr(u16)]"), "{source}");
    assert!(source.contains("Mobile = 0"), "{source}");
    assert!(source.contains("Home = 1"), "{source}");
    assert!(source.contains("Work = 2"), "{source}");
    // Unknown codes must decode to None rather than panic.
    assert!(source.contains("_ => None"), "{source}");
}

/// The generated enum must compile and behave: known codes map to variants,
/// unknown codes map to `None` rather than panicking.
#[test]
fn generated_enum_compiles_and_behaves() {
    let mut builder = Builder::new_default();
    let req = builder.init_root_struct(1, 4).unwrap();
    let nodes = req
        .init_struct_list(builder.arena_mut(), 0, 1, 5, 5)
        .unwrap();
    let e = req.get_struct_element(nodes, 0).unwrap();
    e.set_u64(builder.arena_mut(), 0, 0xea7e_0002).unwrap();
    e.set_text(builder.arena_mut(), 0, "Shape").unwrap();
    e.set_u16(builder.arena_mut(), 6, 2).unwrap(); // WHICH = enum
    let enums = e.init_struct_list(builder.arena_mut(), 3, 2, 1, 2).unwrap();
    for (i, name) in ["circle", "square"].iter().enumerate() {
        let m = e.get_struct_element(enums, i).unwrap();
        m.set_text(builder.arena_mut(), 0, *name).unwrap();
        m.set_u16(builder.arena_mut(), 0, i as u16).unwrap();
    }
    let bytes = builder.to_bytes().unwrap();
    let reader = Reader::new(&bytes).unwrap();
    let request = Request::read(&reader).unwrap();
    let source = codegen::generate(&request).unwrap();

    let dir = std::env::temp_dir().join("capnpc_enum_compile_test");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let manifest = format!(
        r#"[package]
name = "enum-compile-test"
version = "0.0.0"
edition = "2021"

[dependencies]
capnp = {{ path = "{}" }}
"#,
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("capnp")
            .display()
    );
    std::fs::write(dir.join("Cargo.toml"), manifest).unwrap();
    // Exercise the generated enum in the same crate so its shape is checked.
    let test_module = format!(
        "{source}\n\n#[cfg(test)]\nmod checks {{\n    use super::shape::Shape;\n    \
         #[test]\n    fn known_and_unknown() {{\n        \
         assert_eq!(Shape::from_code(0), Some(Shape::Circle));\n        \
         assert_eq!(Shape::from_code(1), Some(Shape::Square));\n        \
         assert_eq!(Shape::from_code(9), None);\n    }}\n}}\n"
    );
    std::fs::write(dir.join("src/lib.rs"), test_module).unwrap();

    let status = std::process::Command::new(env!("CARGO"))
        .args(["test", "--quiet"])
        .current_dir(&dir)
        .status()
        .expect("spawn cargo");
    assert!(
        status.success(),
        "generated enum must compile and pass its checks"
    );
}

/// A struct with a union must emit the discriminant accessor and a selector enum.
/// The emitted source is compiled, because the impl-block split around the union
/// support is exactly the kind of thing that can produce invalid Rust.
#[test]
fn generates_union_and_compiles() {
    let mut builder = Builder::new_default();
    let req = builder.init_root_struct(1, 4).unwrap();
    let nodes = req
        .init_struct_list(builder.arena_mut(), 0, 1, 7, 5)
        .unwrap();
    let s = req.get_struct_element(nodes, 0).unwrap();
    s.set_u64(builder.arena_mut(), 0, 0xea7e_0003).unwrap();
    s.set_text(builder.arena_mut(), 0, "Choice").unwrap();
    s.set_u16(builder.arena_mut(), 6, 1).unwrap(); // WHICH = struct
    s.set_u16(builder.arena_mut(), 7, 1).unwrap(); // data words
    s.set_u16(builder.arena_mut(), 12, 2).unwrap(); // pointers
    s.set_u16(builder.arena_mut(), 15, 2).unwrap(); // discriminantCount
    s.set_u32(builder.arena_mut(), 8, 0).unwrap(); // discriminantOffset

    // Two union members: circle(radius) and square(size).
    let fields = s.init_struct_list(builder.arena_mut(), 3, 2, 3, 3).unwrap();
    for (i, (name, disc)) in [("radius", 0u16), ("size", 1u16)].iter().enumerate() {
        let f = s.get_struct_element(fields, i).unwrap();
        f.set_text(builder.arena_mut(), 0, *name).unwrap();
        f.set_u16(builder.arena_mut(), 0, i as u16).unwrap();
        f.set_u16(builder.arena_mut(), 1, *disc ^ 0xffff).unwrap(); // discriminantValue is stored XOR default
        f.set_u32(builder.arena_mut(), 4, 1).unwrap(); // offset
        let t = f.init_struct(builder.arena_mut(), 2, 2, 1).unwrap();
        t.set_u16(builder.arena_mut(), 0, 8).unwrap(); // uint32
    }

    let bytes = builder.to_bytes().unwrap();
    let reader = Reader::new(&bytes).unwrap();
    let request = Request::read(&reader).unwrap();
    let source = codegen::generate(&request).unwrap();

    assert!(source.contains("pub fn which_raw"), "{source}");
    assert!(source.contains("pub enum ChoiceWhich"), "{source}");
    assert!(source.contains("Radius = 0"), "{source}");
    assert!(source.contains("Size = 1"), "{source}");

    // Each member's setter must select the member before writing its value. A setter
    // that writes only the value leaves the discriminant where it was, so a reader
    // reports a different member than the writer chose — structurally valid and
    // silently wrong. `discriminantOffset` is 0 for this schema.
    for setter in ["set_radius", "set_size"] {
        let start = source
            .find(&format!("pub fn {setter}("))
            .unwrap_or_else(|| panic!("{setter} is generated:\n{source}"));
        let body = &source[start..];
        let selection = body.find("self.builder.set_u16(arena, 0, ");
        let value = body.find("self.builder.set_u32(arena, ");
        assert!(
            selection.is_some(),
            "{setter} must select its union member:\n{source}"
        );
        assert!(
            selection.unwrap() < value.unwrap_or(usize::MAX),
            "{setter} must select before writing the value:\n{source}"
        );
    }

    // Compile it: an impl block that opens and closes in the wrong order would fail.
    let dir = std::env::temp_dir().join("capnpc_union_compile_test");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let manifest = format!(
        r#"[package]
name = "union-compile-test"
version = "0.0.0"
edition = "2021"

[dependencies]
capnp = {{ path = "{}" }}
"#,
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .join("capnp")
            .display()
    );
    std::fs::write(dir.join("Cargo.toml"), manifest).unwrap();
    std::fs::write(dir.join("src/lib.rs"), &source).unwrap();

    let status = std::process::Command::new(env!("CARGO"))
        .args(["build", "--quiet"])
        .current_dir(&dir)
        .status()
        .expect("spawn cargo");
    assert!(
        status.success(),
        "generated union source must compile; see {}\n{source}",
        dir.display()
    );
}
