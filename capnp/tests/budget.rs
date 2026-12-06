//! The budget is the only thing that limits how much a read may traverse.
//!
//! The tests build messages, so they need the `alloc` feature.

#![cfg(feature = "alloc")]
//!
//! These tests pin down the two halves of that: an exhausted budget stops every
//! getter that follows a pointer, and a budget that is never exhausted lets a read
//! through. They also pin down that message readers and builder handles are
//! `Send + Sync`: with the read limit out of the arena there is no `Cell` left to
//! keep a reader on one thread.

use capnp::message::Budget;
use capnp::schema_capnp::{node, type_};

fn message_with_text() -> Vec<u8> {
    let mut message = capnp::message::Builder::new_default();
    {
        let mut root: node::Builder = message.init_root();
        root.set_id(7);
        root.set_display_name("hello");
        root.init_struct();
    }
    let segments = message.get_segments_for_output();
    assert_eq!(segments.len(), 1);
    segments[0].to_vec()
}

#[test]
fn exhausted_budget_stops_getters() {
    let bytes = message_with_text();
    let segments: &[&[u8]] = &[bytes.as_slice()];
    let reader = capnp::message::Reader::new(
        capnp::message::SegmentArray::new(segments),
        Default::default(),
    );

    // Zero words allowed: even the root pointer cannot be followed.
    let mut budget = Budget::new(Some(0));
    let result = reader.get_root_with_budget::<node::Reader<'_>>(&mut budget);
    assert!(result.is_err());

    // A budget just large enough for the root read succeeds once, and the same
    // budget then refuses the next read that has to traverse the text again.
    let words = {
        let mut probe = Budget::unbounded();
        let root = reader
            .get_root_with_budget::<node::Reader<'_>>(&mut probe)
            .unwrap();
        root.total_size(&mut probe).unwrap().word_count
    };
    // The root read and the text read together charge `words + 1`: the root struct's
    // own pointer word is not part of its `total_size()`.
    let one_read = usize::try_from(words).unwrap() + 1;
    let mut budget = Budget::new(Some(one_read));
    let root = reader
        .get_root_with_budget::<node::Reader<'_>>(&mut budget)
        .unwrap();
    assert_eq!(root.get_id(), 7);
    assert_eq!(root.get_display_name(&mut budget).unwrap(), "hello");

    // Reading the text a second time from the same budget runs out.
    assert!(root.get_display_name(&mut budget).is_err());
}

#[test]
fn unbounded_budget_never_stops_getters() {
    let bytes = message_with_text();
    let segments: &[&[u8]] = &[bytes.as_slice()];
    let reader = capnp::message::Reader::new(
        capnp::message::SegmentArray::new(segments),
        Default::default(),
    );

    let mut budget = Budget::unbounded();
    let root = reader
        .get_root_with_budget::<node::Reader<'_>>(&mut budget)
        .unwrap();
    for _ in 0..100 {
        assert_eq!(
            root.reborrow().get_display_name(&mut budget).unwrap(),
            "hello"
        );
    }
}

#[test]
fn read_message_options_become_the_default_budget() {
    let bytes = message_with_text();
    let mut options = capnp::message::ReaderOptions::new();
    options.traversal_limit_in_words(Some(3));
    let segments: &[&[u8]] = &[bytes.as_slice()];
    let reader = capnp::message::Reader::new(capnp::message::SegmentArray::new(segments), options);

    // `budget()` mirrors the options, so it is as tight as they are: three words
    // cannot even read the root struct.
    let mut budget = reader.budget();
    assert!(
        reader
            .get_root_with_budget::<node::Reader<'_>>(&mut budget)
            .is_err()
    );

    // A budget built from different options is independent of the reader's.
    let mut roomy = Budget::new(Some(1024));
    let root = reader
        .get_root_with_budget::<node::Reader<'_>>(&mut roomy)
        .unwrap();
    assert_eq!(root.get_display_name(&mut roomy).unwrap(), "hello");
}

#[test]
fn nesting_limit_comes_from_the_budget() {
    let bytes = message_with_text();
    let segments: &[&[u8]] = &[bytes.as_slice()];
    let reader = capnp::message::Reader::new(
        capnp::message::SegmentArray::new(segments),
        Default::default(),
    );

    // `display_name` is a text field reached through the root's pointer section, so
    // reading it enters one level. With one level allowed it succeeds.
    let mut budget = Budget::unbounded();
    budget.nesting_limit(1);
    let root = reader
        .get_root_with_budget::<node::Reader<'_>>(&mut budget)
        .unwrap();
    assert_eq!(root.get_display_name(&mut budget).unwrap(), "hello");

    // With no level left, even the root struct is refused: entering it is the first
    // level. This is the assertion that distinguishes "the budget's limit reaches
    // the read path" from "the arena's fixed limit is used": the arena allows 64
    // here, the budget allows 0.
    let mut budget = Budget::unbounded();
    budget.nesting_limit(0);
    assert_eq!(
        reader
            .get_root_with_budget::<node::Reader<'_>>(&mut budget)
            .unwrap_err()
            .kind,
        capnp::ErrorKind::MessageIsTooDeeplyNestedOrContainsCycles
    );
}

#[test]
fn builder_which_reads_only_the_discriminant() {
    // `which()` reads the discriminant word, which is in the same struct as the
    // pointer, so it never charges the budget for it.
    let mut message = capnp::message::Builder::new_default();
    let root: type_::Builder = message.init_root();
    let mut budget = Budget::new(Some(0));
    // An exhausted budget does not stop `which()`: the discriminant lives in the
    // same struct as the pointer, so nothing has to be followed.
    assert!(root.which(&mut budget).is_ok());
}

fn assert_send<T: Send>() {}
fn assert_sync<T: Sync>() {}

/// The general constructor sets both limits: the word limit is charged by
/// `can_read`, and the nesting limit is readable.
#[test]
fn new_with_nesting_sets_both_limits() {
    let mut budget = capnp::message::Budget::new_with_nesting(Some(16), 8);
    assert_eq!(budget.get_nesting_limit(), 8, "the nesting limit is set");
    assert!(budget.can_read(16).is_ok(), "16 words fit");
    assert!(
        budget.can_read(1).is_err(),
        "the budget is spent, so one more word is over the limit"
    );
}

/// `default()` is the general limit: the documented defaults, which mirror
/// `DEFAULT_READER_OPTIONS`.
#[test]
fn default_is_the_documented_limit() {
    let budget = capnp::message::Budget::default();
    assert_eq!(budget.get_nesting_limit(), 64);
}

#[test]
fn readers_are_send_and_sync() {
    assert_send::<capnp::message::Reader<capnp::message::SegmentArray>>();
    assert_sync::<capnp::message::Reader<capnp::message::SegmentArray>>();
}

// Generated reader and builder handles carry a capability table of
// `Box<dyn ClientHook>`, so being `Send + Sync` for them arrives with the
// `Arc`-based RPC rework. Message readers are `Send + Sync` already, because the
// traversal budget is no longer hidden in a `Cell`.
#[test]
fn message_readers_are_send_and_sync_when_segments_are() {
    fn assert_send<T: Send>() {}
    fn assert_sync<T: Sync>() {}
    fn reader<S: capnp::message::ReaderSegments + Send + Sync>() {
        assert_send::<capnp::message::Reader<S>>();
        assert_sync::<capnp::message::Reader<S>>();
    }
    reader::<capnp::message::SegmentArray<'_>>();
    #[cfg(feature = "std")]
    reader::<capnp::serialize::OwnedSegments>();
}

/// Every getter that follows a pointer must charge the budget; with a budget of one
/// word, reading the root succeeds and every subsequent pointer read fails.
#[test]
fn every_pointer_getter_charges() {
    let bytes = message_with_text();
    let segments: &[&[u8]] = &[bytes.as_slice()];
    let reader = capnp::message::Reader::new(
        capnp::message::SegmentArray::new(segments),
        Default::default(),
    );

    // 13 words is exactly what the root read charges: the pointer word and the
    // struct's data and pointer sections. Nothing is left over.
    let mut budget = Budget::new(Some(13));
    let root = reader
        .get_root_with_budget::<node::Reader<'_>>(&mut budget)
        .unwrap();

    // A non-null pointer cannot be followed: the budget is spent.
    assert!(root.get_display_name(&mut budget).is_err(), "text");

    // Null pointers yield the empty value without charging, since there is nothing
    // to follow.
    assert!(
        root.reborrow()
            .get_nested_nodes(&mut budget)
            .unwrap()
            .is_empty(),
        "null struct list"
    );
    assert!(
        root.reborrow()
            .get_annotations(&mut budget)
            .unwrap()
            .is_empty(),
        "null struct list"
    );
    // `which()` hands out a struct handle without reading, so it succeeds. The
    // handle's own pointer fields are null here, so they still cost nothing.
    match root.which(&mut budget) {
        Ok(node::Struct(st)) => {
            assert!(st.get_fields(&mut budget).unwrap().is_empty());
        }
        _ => panic!("expected a struct node"),
    }

    // Re-reading the same non-null text from the spent budget fails again.
    assert!(root.get_display_name(&mut budget).is_err());
}
