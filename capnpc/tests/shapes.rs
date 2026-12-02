//! Every field shape, written and read back through the generated bindings.
//!
//! ## Why compiling is not enough
//!
//! The generator has tests that assert the generated *source* looks right, and tests that
//! it compiles. Neither catches a setter that writes the value to the wrong slot: the
//! source has the accessor, and the accessor type-checks. The mistake only appears when a
//! value is written and then read back.
//!
//! That is how the union-setter defect was found (PLAN §11.6.1) — not by inspecting
//! generated code, but by using it. This test does the same for the remaining shapes:
//! scalars, non-zero defaults, a group, struct and nested lists, and an interface field.
//!
//! ## How it runs
//!
//! A temporary crate with a `build.rs` that runs `capnpc`, so the bindings come from the
//! real compiler rather than from a hand-built request. The crate's own `#[test]` writes
//! each shape and asserts the read back equals what was written.

use std::path::Path;

const SCHEMA: &str = "tests/fixtures/shapes.capnp";

/// The test crate's `lib.rs`: write every shape, read it back, compare.
const LIB: &str = r#"
#![forbid(unsafe_code)]

capnp::generated_code!(pub mod shapes_capnp);

#[cfg(test)]
mod tests {
    use capnp::message::{Budget, Builder, Reader};

    /// Reads a message back with a budget, which is what every read path needs.
    fn read(bytes: &[u8]) -> (Reader<'_>, Budget) {
        let reader = Reader::new(bytes).expect("the message parses");
        let budget = Budget::new(1 << 20);
        (reader, budget)
    }

    #[test]
    fn scalars_round_trip() {
        let builder = Builder::new_default();
        let root = builder.init_root_struct(4, 6).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };
        shapes.set_u8_field(200).unwrap();
        shapes.set_i32_field(-7).unwrap();
        shapes.set_f64_field(2.5).unwrap();
        shapes.set_bool_field(true).unwrap();
        let bytes = builder.to_bytes().unwrap();

        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };
        assert_eq!(shapes.get_u8_field(), 200, "u8");
        assert_eq!(shapes.get_i32_field(), -7, "i32");
        assert_eq!(shapes.get_f64_field(), 2.5, "f64");
        assert!(shapes.get_bool_field(), "bool");
    }

    /// A non-zero default is stored as `value XOR default`, so writing and reading the
    /// same logical value must be symmetric. An unmasked write inverts it.
    #[test]
    fn non_zero_defaults_round_trip() {
        let builder = Builder::new_default();
        let root = builder.init_root_struct(4, 6).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };
        shapes.set_u16_default(0).unwrap();
        shapes.set_i64_default(0).unwrap();
        shapes.set_f32_default(0.0).unwrap();
        // `true` is the default, so writing it must leave the stored bit clear.
        shapes.set_bool_default_true(true).unwrap();
        shapes.set_text_default("changed").unwrap();
        shapes.set_data_default(&[9, 9]).unwrap();
        let bytes = builder.to_bytes().unwrap();

        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };
        // Writing zero when the default is 1000 must read back as zero, not 1000.
        assert_eq!(shapes.get_u16_default(), 0, "u16 default");
        assert_eq!(shapes.get_i64_default(), 0, "i64 default");
        assert_eq!(shapes.get_f32_default(), 0.0, "f32 default");
        assert!(shapes.get_bool_default_true(), "bool default true");
        assert_eq!(
            shapes.get_text_default(&mut budget).unwrap(),
            b"changed",
            "text default"
        );
        assert_eq!(
            shapes.get_data_default(&mut budget).unwrap(),
            &[9, 9],
            "data default"
        );

        // And an untouched message must report the defaults, not zero.
        let fresh = Builder::new_default();
        let root = fresh.init_root_struct(4, 6).unwrap();
        let empty = super::shapes_capnp::shapes::Builder { builder: root };
        // Leave everything unset.
        let _ = empty;
        let bytes = fresh.to_bytes().unwrap();
        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };
        assert_eq!(shapes.get_u16_default(), 1000, "the default is the default");
        assert_eq!(shapes.get_i64_default(), -2, "the default is the default");
        assert_eq!(shapes.get_f32_default(), 1.5, "the default is the default");
        assert!(
            shapes.get_bool_default_true(),
            "a default of true reads as true when unset"
        );
        assert_eq!(
            shapes.get_text_default(&mut budget).unwrap(),
            b"unset",
            "the text default is the default"
        );
    }

    /// A group shares the parent's storage. A reader that treats it as a separate struct
    /// follows a pointer slot that was never written and reads zeros.
    #[test]
    fn a_group_shares_the_parent_storage() {
        let builder = Builder::new_default();
        let root = builder.init_root_struct(4, 6).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };
        let details = shapes.reborrow_details();
        details.set_count(42).unwrap();
        details.set_label("group").unwrap();
        // The parent's own fields still work after the group wrote through it.
        shapes.set_u8_field(9).unwrap();
        let bytes = builder.to_bytes().unwrap();

        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };
        let details = shapes.get_details();
        assert_eq!(details.get_count(), 42, "group scalar");
        assert_eq!(details.get_label(&mut budget).unwrap(), b"group", "group text");
        assert_eq!(shapes.get_u8_field(), 9, "parent written after the group");
    }

    /// A struct list, with each element's own fields, and a list of lists.
    #[test]
    fn struct_and_nested_lists_round_trip() {
        let builder = Builder::new_default();
        let root = builder.init_root_struct(4, 6).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };

        let children = shapes.init_children(3).unwrap();
        for (index, child) in children.iter().enumerate() {
            child.set_id(u32::try_from(index).expect("small")).unwrap();
            child.set_name(&format!("child{index}")).unwrap();
        }

        // `matrix` is `List(List(UInt32))`: the outer list holds pointer elements, and
        // each slot gets its own inner list of 32-bit elements.
        let outer = shapes.init_matrix(2).unwrap();
        for row_index in 0..2u32 {
            let inner = shapes
                .builder
                .init_pointer_list_element(
                    outer,
                    usize::try_from(row_index).expect("small"),
                    ::capnp::wire::ElementSize::FourBytes,
                    2,
                )
                .unwrap();
            for column in 0..2u32 {
                shapes
                    .builder
                    .set_primitive_list_element(
                        inner,
                        usize::try_from(column).expect("small"),
                        &(row_index * 10 + column).to_le_bytes(),
                    )
                    .unwrap();
            }
        }
        let bytes = builder.to_bytes().unwrap();

        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };

        let children = shapes.get_children(&mut budget).unwrap();
        assert_eq!(children.len(), 3, "three children");
        for index in 0..children.len() {
            let child = children.get(index, &mut budget).unwrap();
            assert_eq!(
                child.get_id(),
                u32::try_from(index).expect("small"),
                "child {index} id"
            );
            assert_eq!(
                child.get_name(&mut budget).unwrap(),
                format!("child{index}").as_bytes(),
                "child {index} name"
            );
        }

        // A `ListList` yields a raw body per element; the primitive list reader takes
        // the body, the index and the message it belongs to.
        let matrix = shapes.get_matrix(&mut budget).unwrap();
        assert_eq!(matrix.len(), 2, "two rows");
        // The list reader borrows the message, so each element read needs it in hand.
        let message = &reader;
        for row_index in 0..matrix.len() {
            let row = matrix.get(row_index, &mut budget).unwrap();
            assert_eq!(row.element_count, 2, "two columns");
            for column in 0..2u32 {
                // `element_bytes` gives the element's bytes; the caller decodes at its
                // own width, which is what makes one primitive cover every type.
                let bytes = ::capnp::wire::list::element_bytes(
                    row,
                    usize::try_from(column).expect("small"),
                    &message,
                )
                .unwrap();
                let value = u32::from_le_bytes(bytes.try_into().expect("4 bytes"));
                assert_eq!(
                    value,
                    u32::try_from(row_index).expect("small") * 10 + column,
                    "cell ({row_index},{column})"
                );
            }
        }
    }

    /// An interface field is a capability table index, not a pointer to follow.
    #[test]
    fn an_interface_field_round_trips_its_index() {
        let builder = Builder::new_default();
        let root = builder.init_root_struct(4, 6).unwrap();
        let shapes = super::shapes_capnp::shapes::Builder { builder: root };
        shapes.set_target(0).unwrap();
        let bytes = builder.to_bytes().unwrap();

        let (reader, mut budget) = read(&bytes);
        let root = reader.root(&mut budget).unwrap();
        let shapes = super::shapes_capnp::shapes::Reader { reader: root };
        assert_eq!(
            shapes.get_target().expect("a capability index"),
            0,
            "the index the sender wrote"
        );
        assert!(shapes.has_target(), "the slot is not null");
    }
}
"#;

#[test]
fn every_field_shape_survives_a_write_and_read_back() {
    if !capnpc::command::capnp_available() {
        eprintln!("skipping: the `capnp` executable is not available");
        return;
    }

    let dir = std::env::temp_dir().join("capnpc_shapes_e2e");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();

    let schema = dir.join("shapes.capnp");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join(SCHEMA);
    assert!(
        source.exists(),
        "the vendored schema is missing at {}",
        source.display()
    );
    std::fs::copy(&source, &schema).expect("the shapes schema is vendored");

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let capnp_path = root.join("capnp").display().to_string();
    let capnpc_path = Path::new(env!("CARGO_MANIFEST_DIR")).display().to_string();
    // The schema declares an interface, so the generated client and server reference
    // `capnp_rpc`. A shape test that avoided it would not be testing interface fields.
    let rpc_path = root.join("capnp-rpc").display().to_string();

    std::fs::write(
        dir.join("Cargo.toml"),
        format!(
            r#"[package]
name = "shapes-e2e"
version = "0.0.0"
edition = "2021"

[workspace]

[dependencies]
capnp = {{ path = "{capnp_path}" }}
capnp-rpc = {{ path = "{rpc_path}" }}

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
        .file("shapes.capnp")
        .run()
        .expect("the shapes schema compiles");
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
        "every shape must survive a write and read back (see {} )",
        dir.display()
    );
}
