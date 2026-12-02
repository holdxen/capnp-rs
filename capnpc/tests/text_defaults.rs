//! Text and data defaults, which are carried as bytes in the `Value` pointer slot.
//!
//! Both are read from `slot.defaultValue`'s pointer 0 rather than from the data
//! section: a text default is a byte list, not an integer. Generating a schema whose
//! defaults include quotes, a backslash and non-UTF-8 bytes is what proves the literal
//! escaping, because each of those breaks a naive string.


use capnp::message::Reader;
use capnpc::schema::{Default, Request};

const SCHEMA: &str = r#"@0x9a1b2c3d4e5f6074;

struct T {
  t @0 :Text = "abc";
  d @1 :Data = 0x"0102ff";
  e @2 :Text = "it's \"quoted\" and a \\ backslash";
}
"#;

/// The declared default of the field named `name` in the first struct.
fn default_of(request: &Request<'_, '_>, name: &str) -> Default {
    let nodes = request.nodes().unwrap();
    let node = nodes
        .iter()
        .find(|n| n.display_name.ends_with(":T"))
        .expect("the struct is present");
    node.fields
        .iter()
        .find(|f| f.name == name)
        .unwrap_or_else(|| panic!("no field {name}"))
        .default
        .clone()
}

#[test]
fn text_and_data_defaults_are_read_as_bytes() {
    if !capnpc::command::capnp_available() {
        eprintln!("skipping: the `capnp` executable is not available");
        return;
    }
    let dir = std::env::temp_dir().join("capnpc_text_defaults");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let schema = dir.join("t.capnp");
    std::fs::write(&schema, SCHEMA).unwrap();

    let request_bytes = capnpc::command::CompilerCommand::new()
        .file(&schema)
        .raw_request()
        .expect("capnp produces a request");
    let reader = Reader::new(&request_bytes).unwrap();
    let request = Request::read(&reader).unwrap();

    assert_eq!(default_of(&request, "t"), Default::Text(b"abc".to_vec()));
    assert_eq!(default_of(&request, "d"), Default::Data(vec![1, 2, 255]));
    assert_eq!(
        default_of(&request, "e"),
        Default::Text(b"it's \"quoted\" and a \\ backslash".to_vec()),
        "quotes and a backslash survive the schema"
    );

    // The generated literal must be a byte string, so non-UTF-8 data cannot corrupt it.
    let source = capnpc::codegen::generate(&request).expect("generation succeeds");
    assert!(
        source.contains(r#"b"\x01\x02\xff""#),
        "non-UTF-8 data is escaped byte by byte:\n{source}"
    );
    assert!(
        !source.contains("Unsupported"),
        "text and data defaults are both representable now"
    );
}

/// A default this generator cannot express is reported as such, not silently zeroed.
///
/// A `List` default needs the element values carried into generated code. Writing an
/// empty list would contradict the schema while looking like a successful generation,
/// so the reader marks it and the emitter refuses.
#[test]
fn a_list_default_is_reported_as_unrepresentable() {
    if !capnpc::command::capnp_available() {
        eprintln!("skipping: the `capnp` executable is not available");
        return;
    }
    let dir = std::env::temp_dir().join("capnpc_list_default");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let schema = dir.join("l.capnp");
    std::fs::write(
        &schema,
        r"@0x9a1b2c3d4e5f6075;

struct L {
  items @0 :List(UInt32) = [1, 2, 3];
}
",
    )
    .unwrap();

    let request_bytes = capnpc::command::CompilerCommand::new()
        .file(&schema)
        .raw_request()
        .expect("capnp produces a request");
    let reader = Reader::new(&request_bytes).unwrap();
    let request = Request::read(&reader).unwrap();
    let nodes = request.nodes().unwrap();
    let node = nodes
        .iter()
        .find(|n| n.display_name.ends_with(":L"))
        .expect("the struct is present");
    let items = node
        .fields
        .iter()
        .find(|f| f.name == "items")
        .expect("the field is present");
    assert_eq!(
        items.default,
        Default::Unsupported,
        "a list default is outside what this generator encodes"
    );
}
