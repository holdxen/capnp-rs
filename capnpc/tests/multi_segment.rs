//! Multi-segment writing checked against the reference implementation.
//!
//! Our own reader exercises the same code paths that wrote the far pointers, so a
//! symmetric bug would survive it. `capnp decode` is an independent decoder: if it can
//! read the message and prints the values we wrote, the far pointers and the segment
//! table are right.

use std::io::Write;
use std::process::{Command, Stdio};

use capnp::message::{Builder, Reader};
use capnp::wire::ElementSize;

const SCHEMA: &str = r"@0xcafe1234dead00bb;

struct Child {
  value @0 :UInt32;
  text @1 :Text;
}

struct Msg {
  text @0 :Text;
  child @1 :Child;
  items @2 :List(Text);
  nums @3 :List(UInt32);
}
";

#[test]
fn capnp_decodes_a_message_written_across_segments() {
    if !capnpc::command::capnp_available() {
        eprintln!("skipping: the `capnp` executable is not available");
        return;
    }

    // Segment 0 holds only the root pointer and its four pointer slots, so the text,
    // the child struct, both lists and every text element have to live in later
    // segments and be reached through far pointers.
    let mut builder = Builder::new_default_with_segment_limit(5);
    let root = builder.init_root_struct(0, 4).unwrap();
    root.set_text(builder.arena_mut(), 0, "hello").unwrap();

    let child = root.init_struct(builder.arena_mut(), 1, 1, 1).unwrap();
    child.set_u32(builder.arena_mut(), 0, 42).unwrap();
    child.set_text(builder.arena_mut(), 0, "nested").unwrap();

    let items = root
        .init_list(builder.arena_mut(), 2, ElementSize::Pointer, 2)
        .unwrap();
    root.set_pointer_list_text(builder.arena_mut(), items, 0, "a")
        .unwrap();
    root.set_pointer_list_text(builder.arena_mut(), items, 1, "b")
        .unwrap();

    let nums = root
        .init_list(builder.arena_mut(), 3, ElementSize::FourBytes, 3)
        .unwrap();
    for index in 0..3u32 {
        root.set_primitive_list_element(
            builder.arena_mut(),
            nums,
            index as usize,
            &(index + 1).to_le_bytes(),
        )
        .unwrap();
    }
    assert!(
        builder.segment_count() >= 3,
        "the message must actually span segments, got {}",
        builder.segment_count()
    );

    let bytes = builder.to_bytes().unwrap();
    // Our reader must agree before the bytes go anywhere else.
    {
        let reader = Reader::new(&bytes).unwrap();
        let mut budget = capnp::message::Budget::default_limits();
        let root = reader.root(&mut budget).unwrap();
        assert_eq!(root.get_text(0, &mut budget).unwrap(), b"hello");
        assert_eq!(root.get_struct(1, &mut budget).unwrap().get_u32(0), 42);
    }

    let dir = std::env::temp_dir().join("capnpc_multi_segment");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let schema = dir.join("multi.capnp");
    std::fs::write(&schema, SCHEMA).unwrap();

    let mut child = Command::new("capnp")
        .args(["decode", schema.to_str().unwrap(), "Msg"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn capnp");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(&bytes)
        .expect("write message");
    let output = child.wait_with_output().expect("wait for capnp");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "capnp rejected the multi-segment message: {stderr}\n{stdout}"
    );

    for expected in [
        "text = \"hello\"",
        "value = 42",
        "text = \"nested\"",
        "items = [\"a\", \"b\"]",
        "nums = [1, 2, 3]",
    ] {
        assert!(
            stdout.contains(expected),
            "`capnp decode` output is missing {expected:?}:\n{stdout}"
        );
    }
}
