//! A call whose params carry a capability, at the frame level.
//!
//! The generator's half of this lives in `capnpc/tests/callbacks.rs`: it checks that a
//! params struct holding an interface gets a `_with_caps` entry point and that the
//! generated module compiles. This file checks the *wire*: that the frame the entry
//! point builds names the capability the caller described.
//!
//! The two halves are separate because the details differ. A generated method that
//! accepted a table and dropped it would compile, pass the shape test, and still send
//! the callee an index naming nothing — only reading the frame catches that.

use std::sync::Arc;

use capnp::message::Builder;
use capnp_rpc::connection::Connection;
use capnp_rpc::wire;

/// Params with a text field and a capability, the shape `Greeter.greet` declares.
fn params_with_callback() -> Vec<u8> {
    let builder = Builder::new_default();
    let root = builder.init_root_struct(0, 2).expect("params root");
    root.set_text(0, "Ada").expect("name");
    root.set_capability(1, 0)
        .expect("callback at table index 0");
    builder.to_bytes().expect("serialize params")
}

/// The descriptor the call carries names the caller's export, not a table slot.
///
/// `senderHosted` is the correct form here: the caller implements the callback, so it
/// exports it and names that export. Writing `receiverHosted` instead would tell the
/// callee to look in *its own* export table for an object it never made.
#[tokio::test]
async fn the_call_frame_names_the_params_capability_as_sender_hosted() {
    let params = params_with_callback();
    let frame = wire::call_with_cap_table(
        1, // question
        0, // target export
        0, // interface id
        0, // method
        &params,
        &[wire::CapDescriptor::SenderHosted(4)],
    )
    .expect("build call");

    assert_eq!(
        wire::call_cap_descriptors(&frame).expect("read back"),
        vec![wire::CapDescriptor::SenderHosted(4)],
        "the frame round-trips the descriptor the caller gave"
    );
}

/// Params naming an index the descriptor list does not cover are refused at build time.
///
/// The alternative is a frame whose callee reads a table slot that is not there. That
/// is not a decode failure it could report — the index reads as a plausible number — so
/// the check has to happen on the sending side.
#[tokio::test]
async fn params_referencing_an_undescribed_capability_are_rejected() {
    let builder = Builder::new_default();
    let root = builder.init_root_struct(0, 1).expect("params root");
    root.set_capability(0, 1)
        .expect("index 1 needs a descriptor");
    let params = builder.to_bytes().expect("serialize");

    let error = wire::call_with_cap_table(1, 0, 0, 0, &params, &[]).expect_err("no descriptor");
    assert!(
        error.to_string().contains("does not describe"),
        "the error names the missing descriptor, got: {error}"
    );
}

/// A null descriptor keeps its table position.
///
/// `CapDescriptor.none` is a present entry, not an absent one. Dropping it would shift
/// every later index onto the wrong capability, which is why the slot is carried rather
/// than skipped.
#[tokio::test]
async fn a_null_descriptor_is_written_as_a_present_none_entry() {
    let builder = Builder::new_default();
    let root = builder.init_root_struct(0, 2).expect("params root");
    root.set_capability(0, 0).expect("slot 0");
    root.set_capability(1, 1).expect("slot 1");
    let params = builder.to_bytes().expect("serialize");

    let frame = wire::call_with_cap_table(
        1,
        0,
        0,
        0,
        &params,
        &[
            wire::CapDescriptor::None,
            wire::CapDescriptor::SenderHosted(7),
        ],
    )
    .expect("build call");

    assert_eq!(
        wire::call_cap_descriptors(&frame).expect("read back"),
        vec![
            wire::CapDescriptor::None,
            wire::CapDescriptor::SenderHosted(7)
        ],
        "slot 0 stayed a present `none`, so slot 1 kept its position"
    );
}

/// A capability returned to its own peer describes itself as `receiverHosted`.
///
/// The two id spaces are different: `senderHosted` names an object in the sender's
/// export table, `receiverHosted` in the receiver's. A `Cap` is an import, so returning
/// it to the peer that owns it must use the second form — otherwise the peer receives a
/// descriptor pointing at an unrelated object, and a callback becomes two round trips.
#[tokio::test]
async fn a_returned_import_describes_itself_as_receiver_hosted() {
    let connection = Connection::new(None);
    let cap = connection.capability(9);
    assert_eq!(
        capnp_rpc::Capability::describe(&cap),
        Some(wire::CapDescriptor::ReceiverHosted(9))
    );
}

/// A locally implemented capability has no self-description, so the sender exports it.
///
/// The default `describe` returning `None` is what routes a server's own object through
/// the export table; a capability that answered `Some` here would be claiming an export
/// id it does not have.
#[tokio::test]
async fn a_local_capability_has_no_self_description() {
    /// Answers every method with a fixed exception.
    struct Local;

    impl capnp_rpc::Capability for Local {
        fn id(&self) -> u64 {
            5
        }

        fn call(
            self: Arc<Self>,
            _interface_id: u64,
            _method: u16,
            _params: capnp_rpc::Params,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<Output = capnp::error::Result<capnp_rpc::Results>>
                    + Send
                    + 'static,
            >,
        > {
            Box::pin(async { Err(capnp::error::Error::BuildFailed("not implemented")) })
        }
    }

    assert_eq!(capnp_rpc::Capability::describe(&Local), None);
}

/// A `Capability::call` on an import queues its frame for the transport.
///
/// It cannot return frames to a caller: it runs in whatever task invoked it — a server
/// method, a timer — not only while `Connection::handle` is running. The queue is the
/// only path such a call has to the wire, so a transport that forgot to drain it would
/// leave the callback unanswered.
// `multi_thread` and a deadline for the same reason as the in-crate tests: a regression
// that stops the frame reaching the queue would otherwise block `next_outbound` forever,
// and on a `current_thread` runtime the timeout's timer could not advance either.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_capability_call_queues_its_frame() {
    let connection = Connection::new(None);
    let cap = Arc::new(connection.capability(3));

    // A params message is required, and the call builds one frame for it.
    let builder = Builder::new_default();
    builder.init_root_struct(0, 0).expect("empty params");
    let params = capnp_rpc::Params::new(Arc::new(builder.to_bytes().expect("serialize")))
        .expect("valid params");

    // The call waits forever for a return nobody sends, so it is spawned rather than
    // awaited: what this test observes is that its frame reaches the queue anyway.
    let call = capnp_rpc::Capability::call(cap, 0, 0, params);
    tokio::spawn(async move {
        let _ = call.await;
    });

    let queued = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        connection.next_outbound(),
    )
    .await
    .expect("the call frame reached the queue within the timeout")
    .expect("the call frame reached the queue");
    assert_eq!(
        wire::Frame::parse(queued).expect("frame").kind(),
        wire::MessageKind::Call,
        "the queued frame is a Call"
    );
}
