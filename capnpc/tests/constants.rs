//! Scalar, text and data constants from a real `capnp` request.
//!
//! C++ exposes these as `TestConstants::INT32_CONST` etc. The generator emits
//! them as Rust `const`/`static` in the parent module, and the values here are the
//! same ones `encoding-test.c++` asserts.

use capnp::message::Reader;
use capnpc::schema::{ConstValue, NodeKind, Request, Type};

const SCHEMA: &str = r#"@0xf1e2d3c4b5a69788;

enum Color { red @0; green @1; blue @2; }

struct Constants {
  const voidConst :Void = void;
  const boolConst :Bool = true;
  const int8Const :Int8 = -123;
  const int16Const :Int16 = -12345;
  const int32Const :Int32 = -12345678;
  const int64Const :Int64 = -123456789012345;
  const uint8Const :UInt8 = 234;
  const uint16Const :UInt16 = 45678;
  const uint32Const :UInt32 = 3456789012;
  const uint64Const :UInt64 = 12345678901234567890;
  const float32Const :Float32 = 1234.5;
  const float64Const :Float64 = -123e45;
  const textConst :Text = "foo";
  const dataConst :Data = "bar";
  const enumConst :Color = blue;
}

const globalInt :UInt32 = 12345;
const globalText :Text = "foobar";
"#;

fn generate() -> (Vec<capnpc::schema::Node>, String) {
    let dir = std::env::temp_dir().join(format!("capnpc_constants_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let schema = dir.join("consts.capnp");
    std::fs::write(&schema, SCHEMA).unwrap();
    let bytes = capnpc::command::CompilerCommand::new()
        .file(&schema)
        .raw_request()
        .expect("capnp compiles schema");
    let msg = Reader::new(&bytes).expect("valid request");
    let req = Request::read(&msg).expect("request parses");
    let nodes = req.nodes().expect("nodes");
    let source = capnpc::codegen::generate(&req).expect("codegen");
    (nodes, source)
}

fn constant(nodes: &[capnpc::schema::Node], suffix: &str) -> (Type, ConstValue) {
    nodes
        .iter()
        .find(|n| n.kind == NodeKind::Const && n.display_name.ends_with(suffix))
        .unwrap_or_else(|| panic!("no constant {suffix}"))
        .const_value
        .clone()
        .expect("const value")
}

#[test]
fn scalar_constants_are_parsed() {
    if !capnpc::command::capnp_available() {
        eprintln!("skipping: capnp unavailable");
        return;
    }
    let (nodes, _) = generate();
    assert_eq!(
        constant(&nodes, "voidConst"),
        (Type::Void, ConstValue::Void)
    );
    assert_eq!(
        constant(&nodes, "boolConst"),
        (Type::Bool, ConstValue::Bool(true))
    );
    assert_eq!(
        constant(&nodes, "int8Const"),
        (Type::Int(8), ConstValue::Int(-123))
    );
    assert_eq!(
        constant(&nodes, "int16Const"),
        (Type::Int(16), ConstValue::Int(-12345))
    );
    assert_eq!(
        constant(&nodes, "int32Const"),
        (Type::Int(32), ConstValue::Int(-12_345_678))
    );
    assert_eq!(constant(&nodes, "int8Const").0, Type::Int(8));
    assert_eq!(
        constant(&nodes, "uint32Const"),
        (Type::UInt(32), ConstValue::UInt(3_456_789_012))
    );
    assert_eq!(
        constant(&nodes, "uint64Const"),
        (Type::UInt(64), ConstValue::UInt(12_345_678_901_234_567_890))
    );
    assert_eq!(
        constant(&nodes, "float32Const").1,
        ConstValue::Float(1234.5)
    );
    assert_eq!(
        constant(&nodes, "textConst"),
        (Type::Text, ConstValue::Text(b"foo".to_vec()))
    );
    assert_eq!(
        constant(&nodes, "dataConst"),
        (Type::Data, ConstValue::Data(b"bar".to_vec()))
    );
    assert_eq!(constant(&nodes, "enumConst").1, ConstValue::Enum(2));
    assert_eq!(
        constant(&nodes, "globalInt"),
        (Type::UInt(32), ConstValue::UInt(12345))
    );
    assert_eq!(
        constant(&nodes, "globalText").1,
        ConstValue::Text(b"foobar".to_vec())
    );
}

#[test]
fn constants_are_emitted_as_rust_items() {
    if !capnpc::command::capnp_available() {
        eprintln!("skipping: capnp unavailable");
        return;
    }
    let (_, source) = generate();
    for expected in [
        "pub const BOOL_CONST: bool = true;",
        "pub const INT32_CONST: i32 = -12345678i32;",
        "pub const UINT64_CONST: u64 = 12345678901234567890u64;",
        "pub const TEXT_CONST: &[u8] = b\"foo\";",
        "pub const ENUM_CONST: u16 = 2;",
        "pub const GLOBAL_INT: u32 = 12345u32;",
    ] {
        assert!(
            source.contains(expected),
            "generated source lacks `{expected}`"
        );
    }
}

const AGG_SCHEMA: &str = r#"@0xa1b2c3d4e5f60719;

struct Point {
  x @0 :Int32;
  y @1 :Int32;
  label @2 :Text;
}

struct Consts {
  const p :Point = (x = 10, y = -20, label = "hi");
  const nums :List(Int32) = [1, 2, 3];
  const texts :List(Text) = ["a", "b"];
}
"#;

fn aggregate_constants() -> (Vec<capnpc::schema::Node>, String) {
    let dir = std::env::temp_dir().join(format!("capnpc_aggconst_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let schema = dir.join("agg.capnp");
    std::fs::write(&schema, AGG_SCHEMA).unwrap();
    let bytes = capnpc::command::CompilerCommand::new()
        .file(&schema)
        .raw_request()
        .expect("capnp compiles schema");
    let msg = Reader::new(&bytes).expect("valid request");
    let req = Request::read(&msg).expect("request parses");
    let nodes = req.nodes().expect("nodes");
    let source = capnpc::codegen::generate(&req).expect("codegen");
    (nodes, source)
}

#[test]
fn struct_and_list_constants_are_parsed_and_emitted() {
    if !capnpc::command::capnp_available() {
        eprintln!("skipping: capnp unavailable");
        return;
    }
    let (nodes, source) = aggregate_constants();
    let p = constant(&nodes, "Consts.p");
    assert!(
        matches!(p.1, ConstValue::Struct(ref b) if !b.is_empty()),
        "struct const has bytes"
    );
    let nums = constant(&nodes, "Consts.nums");
    assert!(
        matches!(nums.1, ConstValue::List(ref b) if !b.is_empty()),
        "list const has bytes"
    );
    let texts = constant(&nodes, "Consts.texts");
    assert!(
        matches!(texts.1, ConstValue::List(ref b) if !b.is_empty()),
        "text list const has bytes"
    );

    for expected in [
        "pub const P_BYTES: &[u8]",
        "pub const NUMS_BYTES: &[u8]",
        "pub const TEXTS_BYTES: &[u8]",
    ] {
        assert!(
            source.contains(expected),
            "generated source lacks `{expected}`"
        );
    }
}

// Full port of C++ `Encoding.Constants` / `GlobalConstants` / `Embeds`: the
// generated code is checked in so the test needs no `capnp` executable.
#[allow(clippy::all, clippy::pedantic, dead_code, missing_docs)]
mod full_constants_capnp {
    include!("fixtures/full_constants_capnp.rs");
}

use capnp::wire::PrimitiveListReader;

fn root_of(bytes: &[u8]) -> (capnp::message::Reader<'_>, capnp::message::Budget) {
    let r = capnp::message::Reader::new(bytes).expect("constant bytes parse");
    (r, capnp::message::Budget::new(1 << 20))
}

#[test]
fn full_constants_match_cpp_encoding_test() {
    use full_constants_capnp::global_int::GLOBAL_INT;
    use full_constants_capnp::global_struct::GLOBAL_STRUCT_BYTES;
    use full_constants_capnp::global_text::GLOBAL_TEXT;
    use full_constants_capnp::test_constants::*;

    // Scalars — the same values encoding-test.c++ asserts.
    let _: () = VOID_CONST;
    const { assert!(BOOL_CONST) };
    assert_eq!(INT8_CONST, -123);
    assert_eq!(INT16_CONST, -12345);
    assert_eq!(INT32_CONST, -12_345_678);
    assert_eq!(INT64_CONST, -123_456_789_012_345);
    assert_eq!(UINT8_CONST, 234);
    assert_eq!(UINT16_CONST, 45_678);
    assert_eq!(UINT32_CONST, 3_456_789_012);
    assert_eq!(UINT64_CONST, 12_345_678_901_234_567_890);
    assert_eq!(FLOAT32_CONST, 1234.5);
    assert_eq!(FLOAT64_CONST, -123e45);
    assert_eq!(TEXT_CONST, b"foo");
    assert_eq!(DATA_CONST, b"bar");
    assert_eq!(
        full_constants_capnp::test_enum::TestEnum::from_code(ENUM_CONST),
        Some(full_constants_capnp::test_enum::TestEnum::Corge)
    );
    assert_eq!(GLOBAL_INT, 12345);
    assert_eq!(GLOBAL_TEXT, b"foobar");
    assert_eq!(
        BLOCK_TEXT,
        b"foo bar baz\n\"qux\" 'grault'\nregular\"quoted\"line"
    );

    // Struct constant: root of its bytes is `Inner`.
    let (r, mut b) = root_of(STRUCT_CONST_BYTES);
    let root = r.root(&mut b).unwrap();
    let p = full_constants_capnp::inner::Reader { reader: root };
    assert_eq!(p.get_field(&mut b).unwrap(), b"nested");

    // Global struct constant.
    let (r, mut b) = root_of(GLOBAL_STRUCT_BYTES);
    let root = r.root(&mut b).unwrap();
    let p = full_constants_capnp::inner::Reader { reader: root };
    assert_eq!(p.get_field(&mut b).unwrap(), b"global");

    // Primitive list constant: copy_object_as_root wraps the list in a root struct.
    let (r, mut b) = root_of(INT32_LIST_CONST_BYTES);
    let root = r.root(&mut b).unwrap();
    let body = root.get_primitive_list(0, &mut b).unwrap();
    let list = PrimitiveListReader::<i32>::new(body, &r).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list.get(0), 111_111_111);
    assert_eq!(list.get(1), -111_111_111);

    // Text list constant.
    let (r, mut b) = root_of(TEXT_LIST_CONST_BYTES);
    let root = r.root(&mut b).unwrap();
    let list = root.get_text_list(0, &mut b).unwrap();
    let mut budget = capnp::message::Budget::new(1 << 20);
    let got: Vec<_> = (0..list.len())
        .map(|i| std::str::from_utf8(list.get(i, &mut budget).unwrap()).unwrap())
        .collect();
    assert_eq!(got, ["plugh", "xyzzy", "thud"]);

    // Struct list constant: inner::Reader over each element.
    let (r, mut b) = root_of(STRUCT_LIST_CONST_BYTES);
    let root = r.root(&mut b).unwrap();
    let body = root.get_struct_list(0, &mut b).unwrap();
    let mut budget = capnp::message::Budget::new(1 << 20);
    let mut got = Vec::new();
    for i in 0..body.element_count {
        let s = full_constants_capnp::inner::Reader {
            reader: root.get_struct_from_list(body, i, &mut budget).unwrap(),
        };
        got.push(
            std::str::from_utf8(s.get_field(&mut budget).unwrap())
                .unwrap()
                .to_string(),
        );
    }
    assert_eq!(got, ["one", "two"]);
}
