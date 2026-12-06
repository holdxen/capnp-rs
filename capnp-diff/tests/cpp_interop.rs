//! The C++ implementation must accept what the fork writes.
//!
//! `capnp decode` is the C++ text-conversion tool; if it can parse the message and
//! print the fields, the wire format is right.

use capnp_diff::fill;
use std::process::Command;

fn decode_output(bytes: &[u8]) -> std::process::Output {
    let schema = concat!(env!("CARGO_MANIFEST_DIR"), "/diff.capnp");
    Command::new("capnp")
        .args(["decode", schema, "Everything"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            child.stdin.take().unwrap().write_all(bytes)?;
            child.wait_with_output()
        })
        .expect("run capnp decode")
}

/// A message whose first segment is too small for the content, so the builder has to
/// spill into more segments: the C++ reader must follow the far pointers the fork writes.
#[test]
fn cpp_decodes_multi_segment_fork_output() {
    for (seed, sample) in fill::samples(10, 2) {
        let mut message = capnp_rs::message::Builder::new(
            capnp_rs::message::HeapAllocator::new().first_segment_words(1),
        );
        capnp_diff::fill::fill_fork(message.init_root(), &sample);
        let segments = message.get_segments_for_output();
        assert!(
            segments.len() > 1,
            "seed {seed}: expected a multi-segment message, got {} segment(s)",
            segments.len()
        );
        let bytes = capnp_rs::serialize::write_message_to_words(&message);
        let output = decode_output(&bytes);
        assert!(
            output.status.success(),
            "seed {seed}: capnp decode failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("int32Field"),
            "seed {seed}: no fields decoded"
        );
    }
}

#[test]
fn cpp_decodes_fork_output() {
    for (seed, sample) in fill::samples(10, 1) {
        let bytes = fill::fork_bytes(&sample);
        let output = decode_output(&bytes);
        assert!(
            output.status.success(),
            "seed {seed}: capnp decode failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            text.contains("int32Field"),
            "seed {seed}: no fields decoded"
        );
    }
}

/// `capnp convert binary:canonical` produces the C++ implementation's canonical
/// form, which the fork's `canonicalize` must match byte for byte.
#[test]
fn cpp_and_fork_agree_on_canonical_bytes() {
    let schema = concat!(env!("CARGO_MANIFEST_DIR"), "/diff.capnp");
    for (seed, sample) in fill::samples(10, 1) {
        let bytes = fill::fork_bytes(&sample);

        let output = Command::new("capnp")
            .args(["convert", "binary:canonical", schema, "Everything"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut child| {
                use std::io::Write;
                child.stdin.take().unwrap().write_all(&bytes)?;
                child.wait_with_output()
            })
            .expect("run capnp convert");
        assert!(
            output.status.success(),
            "seed {seed}: capnp convert failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        // `canonical` is a bare single-segment message with no segment table.
        let message =
            capnp_rs::serialize::read_message(bytes.as_slice(), Default::default()).unwrap();
        let canonical = message.canonicalize().unwrap();
        assert_eq!(
            canonical.as_flattened(),
            output.stdout.as_slice(),
            "seed {seed}: canonical forms differ"
        );
    }
}
