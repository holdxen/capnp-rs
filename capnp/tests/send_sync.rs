//! Readers are `Send + Sync`, and one message can be read from many threads.
//!
//! This is the property the whole fork exists for: with the traversal budget passed
//! as `&mut Budget` instead of held in a `Cell`, a reader handle holds no
//! single-threaded state. Upstream never asserts `Send` or `Sync` for any reader type,
//! so nothing there would catch a `Rc` or `Cell` creeping back in at the type level.
//!
//! Ported from `capnp-rs`'s `send_sync.rs`. Its `Cursor`/`Handle` cases are omitted:
//! those are capnp-rs-only types, not part of this API.

#![cfg(feature = "alloc")]

use capnp::message::{Budget, Reader, ReaderOptions, SegmentArray};
use capnp::schema_capnp::node;

fn assert_send<T: Send>() {}
fn assert_sync<T: Sync>() {}

/// Builds a single segment holding a `Node` with an id and a display name.
fn message_with_text() -> Vec<u8> {
    let mut message = capnp::message::Builder::new_default();
    {
        let mut root: node::Builder = message.init_root();
        root.set_id(7);
        root.set_display_name("shared");
    }
    let segments = message.get_segments_for_output();
    assert_eq!(segments.len(), 1);
    segments[0].to_vec()
}

#[test]
fn reader_types_are_send_and_sync() {
    assert_send::<Reader<SegmentArray<'_>>>();
    assert_sync::<Reader<SegmentArray<'_>>>();
    assert_send::<node::Reader<'_>>();
    assert_sync::<node::Reader<'_>>();
    // A budget is a plain `Option<usize>` and an `i32`, so it is `Send + Sync` by
    // auto traits. It is still not shared concurrently in practice: every read takes
    // `&mut Budget`.
    assert_send::<Budget>();
    assert_sync::<Budget>();
}

/// One parsed message, borrowed by every thread; each thread reads through its own
/// budget. Nothing is shared mutably, so no lock is involved.
#[test]
fn one_message_is_read_from_many_threads() {
    let bytes = message_with_text();
    let segments: &[&[u8]] = &[bytes.as_slice()];
    let reader = Reader::new(SegmentArray::new(segments), ReaderOptions::new());

    std::thread::scope(|scope| {
        for _ in 0..8 {
            let reader = &reader;
            scope.spawn(move || {
                // A fresh budget per thread: two threads cannot share one anyway,
                // because using a budget takes `&mut`.
                let mut budget = Budget::new(Some(256));
                let root = reader
                    .get_root_with_budget::<node::Reader<'_>>(&mut budget)
                    .unwrap();
                assert_eq!(root.get_id(), 7);
                assert_eq!(root.get_display_name(&mut budget).unwrap(), "shared");
            });
        }
    });
}

/// The message outlives every handle taken from it, and handles are `Copy`.
#[test]
fn a_handle_is_copy_and_borrows_only_the_message() {
    let bytes = message_with_text();
    let segments: &[&[u8]] = &[bytes.as_slice()];
    let reader = Reader::new(SegmentArray::new(segments), ReaderOptions::new());
    let mut budget = Budget::new(Some(256));
    let root = reader
        .get_root_with_budget::<node::Reader<'_>>(&mut budget)
        .unwrap();
    let copy = root;
    // Both handles remain usable; neither consumed the other, and they see the same
    // message. The point is that a handle carries no per-read state of its own.
    assert_eq!(copy.get_id(), 7);
    assert_eq!(root.get_id(), 7);
    let mut budget = Budget::new(Some(256));
    assert_eq!(copy.get_display_name(&mut budget).unwrap(), "shared");
    assert_eq!(root.get_display_name(&mut budget).unwrap(), "shared");
}
