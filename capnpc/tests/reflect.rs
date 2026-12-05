//! The reflection layer, driven through bindings the real compiler produced.
//!
//! ## What this test is for
//!
//! Three things exist only in the generated schema table, so no hand-written table can
//! prove them:
//!
//! * `Type::Enum` — before it existed, an enum field reported `UInt(16)`, and a dynamic
//!   caller could not tell a known enumerant from an unknown code;
//! * `Field::annotations` — an annotation is not part of the wire type, so a table
//!   without it makes every annotation invisible to a tool;
//! * dynamic `init` — writing a struct field means allocating it, which `set` alone
//!   cannot do.
//!
//! Each case here fails if its table entry is dropped, rather than merely printing
//! something strange: that is the difference between testing the generator and testing
//! the program's mood.

use std::path::Path;

const SCHEMA: &str = "tests/fixtures/reflect.capnp";

/// The generated bindings plus assertions over their schema tables.
const LIB: &str = r#"
#![forbid(unsafe_code)]

capnp::generated_code!(pub mod reflect_capnp);

#[cfg(test)]
mod tests {
    use capnp::message::{Budget, Builder, Reader};
    use capnp::schema::{DynamicStructBuilder, FieldDefault, Type, Value};

    use super::reflect_capnp::container::kind::Kind;
    use super::reflect_capnp::{container, item};

    fn container_to_bytes(builder: &Builder) -> Vec<u8> {
        builder.to_bytes().expect("the message serializes")
    }

    /// An enum field's schema names its enumerants, so a dynamic reader can tell a
    /// known code from one a newer writer added.
    #[test]
    fn an_enum_field_reports_its_enumerants() {
        let schema = &container::CONTAINER_SCHEMA;
        let field = schema.field("kind").expect("the enum field is described");
        let Type::Enum(enum_schema) = field.ty else {
            panic!("an enum field must report Type::Enum, got {:?}", field.ty);
        };
        assert_eq!(enum_schema.name, "Kind");
        let names: Vec<&str> = enum_schema.enumerants.iter().map(|e| e.name).collect();
        assert_eq!(names, ["alpha", "beta", "gamma"]);
        let codes: Vec<u16> = enum_schema.enumerants.iter().map(|e| e.code).collect();
        assert_eq!(codes, [0, 1, 2]);
        assert_eq!(enum_schema.name_of(1), Some("beta"));
        assert_eq!(enum_schema.name_of(99), None, "an unknown code has no name");
    }

    /// A list of enums describes its element type the same way a single field does.
    #[test]
    fn an_enum_list_element_reports_its_enumerants() {
        let schema = &container::CONTAINER_SCHEMA;
        let field = schema.field("kindList").expect("the enum list is described");
        let Type::List(element) = field.ty else {
            panic!("kindList must be a list");
        };
        let Type::Enum(enum_schema) = element else {
            panic!("its element must be Type::Enum, got {element:?}");
        };
        assert_eq!(enum_schema.enumerants.len(), 3);
    }

    /// A dynamic read of an enum field yields the code *and* the schema.
    #[test]
    fn a_dynamic_enum_read_carries_the_code_and_the_schema() {
        let mut builder = Builder::new_default();
        let root = container::Builder::new_root(&mut builder).unwrap();
        root.set_kind(builder.arena_mut(), Kind::Gamma).unwrap();
        let bytes = container_to_bytes(&builder);

        let reader = Reader::new(&bytes).unwrap();
        let mut budget = Budget::new(1 << 20);
        let root = reader.root(&mut budget).unwrap();
        let dynamic = capnp::schema::DynamicStruct::new(root, &container::CONTAINER_SCHEMA);
        match dynamic.get("kind").unwrap() {
            Value::Enum { code, schema } => {
                assert_eq!(code, 2, "gamma is 2");
                assert_eq!(schema.name_of(code), Some("gamma"));
            }
            other => panic!("a dynamic enum read must be Value::Enum, got {other:?}"),
        }
    }

    /// A dynamic write of an enum stores the code the generated setter would store.
    #[test]
    fn a_dynamic_enum_write_matches_the_generated_setter() {
        let mut generated = Builder::new_default();
        let root = container::Builder::new_root(&mut generated).unwrap();
        root.set_kind(generated.arena_mut(), Kind::Beta).unwrap();
        let expected = container_to_bytes(&generated);

        let mut dynamic_message = Builder::new_default();
        let dynamic_root = container::Builder::new_root(&mut dynamic_message).unwrap();
        let schema = &container::CONTAINER_SCHEMA;
        let field = schema.field("kind").unwrap();
        let view = DynamicStructBuilder::new(dynamic_root.builder, schema);
        let Type::Enum(enum_schema) = field.ty else { panic!("kind is an enum") };
        let value = Value::Enum { code: 1, schema: enum_schema };
        view.set_field(dynamic_message.arena_mut(), field, &value).unwrap();
        let actual = container_to_bytes(&dynamic_message);

        assert_eq!(
            actual, expected,
            "a dynamic enum write must produce the same bytes as the accessor"
        );
    }

    /// An annotation on a field reaches the schema table, with its *value* intact.
    ///
    /// `lengthRange` is a struct-valued annotation, so the value arrives as a reader over
    /// an embedded message; reading `min` and `max` from it is what makes it usable.
    #[test]
    fn a_struct_valued_annotation_reaches_the_table() {
        let schema = &container::CONTAINER_SCHEMA;
        let field = schema.field("items").expect("the annotated field is described");
        assert_eq!(
            field.annotations.len(),
            1,
            "the length range is the field's only annotation"
        );
        let annotation = &field.annotations[0];
        let FieldDefault::Pointer(reader) = annotation.value else {
            panic!("a struct-valued annotation must embed its object");
        };
        let mut budget = Budget::new(1 << 20);
        let root = reader.root(&mut budget).unwrap();
        assert_eq!(root.get_u32(0), 1, "min");
        assert_eq!(root.get_u32(1), 3, "max");
    }

    /// A `Void` annotation carries no value, and the id is what identifies it.
    #[test]
    fn a_void_annotation_is_identified_by_its_id() {
        let schema = &container::CONTAINER_SCHEMA;
        let field = schema.field("label").expect("label is described");
        assert_eq!(field.annotations.len(), 1);
        assert!(
            matches!(field.annotations[0].value, FieldDefault::Zero),
            "a Void annotation has no value"
        );
        assert_ne!(field.annotations[0].id, 0, "its id is the whole message");
    }

    /// A field with no annotations reports an empty list rather than a missing one.
    #[test]
    fn an_unannotated_field_has_no_annotations() {
        let schema = &container::CONTAINER_SCHEMA;
        assert!(schema.field("tags").unwrap().annotations.is_empty());
    }

    /// Dynamic `init` allocates a nested struct, which `set` alone cannot do.
    ///
    /// The child is filled field by field through the same builder the root used, and
    /// the result is read back through the generated accessors: the point is that the
    /// two agree, not that the dynamic view is self-consistent.
    #[test]
    fn dynamic_init_builds_a_nested_struct() {
        let mut message = Builder::new_default();
        let root = container::Builder::new_root(&mut message).unwrap();
        let schema = &container::CONTAINER_SCHEMA;
        let view = DynamicStructBuilder::new(root.builder, schema);

        let child_field = schema.field("child").expect("child is described");
        let child = view.init_struct(message.arena_mut(), child_field).unwrap();
        let text_field = child.schema().field("label").unwrap();
        child
            .set_field(message.arena_mut(), text_field, &Value::Text(b"nested"))
            .unwrap();
        let kind_field = child.schema().field("kind").unwrap();
        let Type::Enum(enum_schema) = kind_field.ty else { panic!("kind is an enum") };
        child
            .set_field(
                message.arena_mut(),
                kind_field,
                &Value::Enum { code: 2, schema: enum_schema },
            )
            .unwrap();

        let bytes = container_to_bytes(&message);
        let reader = Reader::new(&bytes).unwrap();
        let mut budget = Budget::new(1 << 20);
        let root = reader.root(&mut budget).unwrap();
        let container = container::Reader { reader: root };
        assert!(container.has_child());
        let child = container.get_child(&mut budget).unwrap();
        assert_eq!(child.get_label(&mut budget).unwrap(), b"nested");
        assert_eq!(child.get_kind(), Some(Kind::Gamma));
    }

    /// Dynamic `init_list` allocates a struct list whose elements are then filled, and a
    /// dynamic list write of an enum stores the code.
    #[test]
    fn dynamic_init_fills_a_struct_list() {
        let mut message = Builder::new_default();
        let root = container::Builder::new_root(&mut message).unwrap();
        let schema = &container::CONTAINER_SCHEMA;
        let view = DynamicStructBuilder::new(root.builder, schema);

        let items_field = schema.field("items").unwrap();
        let list = view.init_list(message.arena_mut(), items_field, 2).unwrap();
        for (index, name) in [&b"first"[..], b"second"].into_iter().enumerate() {
            let element = view
                .struct_element(list, index, &item::ITEM_SCHEMA)
                .unwrap();
            let id_field = item::ITEM_SCHEMA.field("id").unwrap();
            element
                .set_field(
                    message.arena_mut(),
                    id_field,
                    &Value::UInt(u64::try_from(index).unwrap() + 10),
                )
                .unwrap();
            let name_field = item::ITEM_SCHEMA.field("name").unwrap();
            element
                .set_field(message.arena_mut(), name_field, &Value::Text(name))
                .unwrap();
        }

        let bytes = container_to_bytes(&message);
        let reader = Reader::new(&bytes).unwrap();
        let mut budget = Budget::new(1 << 20);
        let root = reader.root(&mut budget).unwrap();
        let container = container::Reader { reader: root };
        let items = container.get_items(&mut budget).unwrap();
        assert_eq!(items.len(), 2);
        let first = items.get(0, &mut budget).unwrap();
        assert_eq!(first.get_id(), 10);
        assert_eq!(first.get_name(&mut budget).unwrap(), b"first");
        let second = items.get(1, &mut budget).unwrap();
        assert_eq!(second.get_id(), 11);
        assert_eq!(second.get_name(&mut budget).unwrap(), b"second");
    }
}
"#;

/// Builds a crate from `reflect.capnp`, runs its tests, and reports the directory on
/// failure.
#[test]
fn reflection_tables_describe_what_the_schema_declares() {
    let dir = std::env::temp_dir().join("capnpc_reflect_e2e");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::create_dir_all(dir.join("tests")).unwrap();

    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join(SCHEMA);
    assert!(source.exists(), "the vendored schema is missing");
    std::fs::copy(&source, dir.join("reflect.capnp")).expect("the schema is vendored");

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let capnp_path = root.join("capnp").display().to_string();
    let capnpc_path = Path::new(env!("CARGO_MANIFEST_DIR")).display().to_string();

    std::fs::write(
        dir.join("Cargo.toml"),
        format!(
            r#"[package]
name = "reflect-e2e"
version = "0.0.0"
edition = "2021"

[workspace]

[dependencies]
capnp = {{ path = "{capnp_path}" }}

[build-dependencies]
capnpc = {{ path = "{capnpc_path}" }}
"#
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("build.rs"),
        r#"fn main() {
    capnpc::CompilerCommand::new()
        .file("reflect.capnp")
        .run()
        .expect("the reflect schema compiles");
}
"#,
    )
    .unwrap();
    std::fs::write(dir.join("src/lib.rs"), LIB).unwrap();

    let status = std::process::Command::new(env!("CARGO"))
        .args(["test", "--quiet"])
        .current_dir(&dir)
        .status()
        .expect("spawn cargo");
    assert!(
        status.success(),
        "the reflection tables must describe the schema (see {})",
        dir.display()
    );
}
