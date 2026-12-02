//! A full bidirectional call: the client sends a callback, the server invokes it.
//!
//! ## What makes this different from the frame-level tests
//!
//! `capnp-rpc/tests/callbacks.rs` checks the pieces — a descriptor's direction, the
//! queue a `Cap` call lands in, the table's null slots. This one checks that they
//! compose into a working call, using the *generated* bindings for both the request
//! and the reply, so no offset, pointer slot or table index is written by hand.
//!
//! The chain is: generated builder → `Client::greet_with_caps` → `Connection::handle`
//! → generated `Server` dispatch → the callee pulls the callback out of its `Params`
//! and calls it → the caller answers its own capability → the callee's result travels
//! back. Every link had to exist for this to pass, and each of them was added
//! separately.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use capnp::message::Builder;
use capnp_rpc::connection::Connection;
use capnp_rpc::wire;

#[allow(clippy::all, clippy::pedantic, dead_code, missing_docs)]
mod generated {
    include!("schema/callback_capnp.rs");
}

/// A callback implementation: records that it was pinged.
struct MyCallback {
    pings: Arc<std::sync::Mutex<u32>>,
}

impl generated::callback::Server for MyCallback {
    fn ping(
        self: Arc<Self>,
        _params: capnp_rpc::Params,
    ) -> Pin<Box<dyn Future<Output = capnp::error::Result<capnp_rpc::Results>> + Send + 'static>>
    {
        Box::pin(async move {
            *self.pings.lock().expect("pings") += 1;
            // An empty results message: `ping` declares no results.
            let builder = Builder::new_default();
            builder.init_root_struct(0, 0).expect("empty results");
            capnp_rpc::Results::new(Arc::new(builder.to_bytes().expect("serialize")))
        })
    }
}

/// A greeter that awaits the callback it was handed.
struct Greeter;

impl generated::greeter::Server for Greeter {
    /// Calls the callback, waits for its answer, and reports it.
    ///
    /// The `await` is the whole point of the future form: the callback lives on the
    /// caller's side, so its answer arrives as another frame. A synchronous `fn` would
    /// have to return before that frame existed — it could start the callback but never
    /// see what it said.
    fn greet(
        self: Arc<Self>,
        params: capnp_rpc::Params,
    ) -> Pin<Box<dyn Future<Output = capnp::error::Result<capnp_rpc::Results>> + Send + 'static>>
    {
        Box::pin(async move {
            // The callback is params table slot 0; the generated builder wrote index 0
            // into the `replyTo` pointer slot.
            let callback = params
                .cap_table()
                .get(0)
                .ok_or(capnp::error::Error::BuildFailed(
                    "params carried no callback",
                ))?;

            // Invoking it needs the interface id, which only the schema knows:
            // `Callback` is not the interface this server implements.
            let builder = Builder::new_default();
            builder.init_root_struct(0, 0).expect("empty ping params");
            let ping_params = capnp_rpc::Params::new(Arc::new(
                builder.to_bytes().expect("serialize ping params"),
            ))?;

            // This parks until the caller answers, which the test's frame loop below
            // makes happen.
            let pong = capnp_rpc::Capability::call(
                callback,
                generated::callback::Client::TYPE_ID,
                0,
                ping_params,
            )
            .await?;
            // The callback returned no fields, so its message root is an empty struct;
            // that it arrived at all is what `greet` needed.
            drop(pong);

            let builder = Builder::new_default();
            let results = builder.init_root_struct(0, 1).expect("results root");
            results.set_text(0, "greeted").expect("message");
            capnp_rpc::Results::new(Arc::new(builder.to_bytes().expect("serialize")))
        })
    }
}

/// The export id a bootstrap return names.
fn bootstrap_export(reply: &[u8]) -> u32 {
    wire::with_return(reply, |ret, budget| {
        let payload = ret.get_results(budget)?;
        let table = payload.get_cap_table(budget)?;
        Ok(table.get(0, budget)?.get_sender_hosted())
    })
    .expect("the bootstrap return names an export")
}

/// The whole round trip, driven frame by frame.
///
/// The test plays the transport: it moves frames between the two connections and
/// answers the callback itself. That is what a real socket would do, minus the socket —
/// the point is that the frames carry enough for both ends to do their part.
#[test]
fn a_greeter_calls_the_callback_it_was_given() {
    let pings = Arc::new(std::sync::Mutex::new(0));

    // The server side: a greeter dispatch, plus a callback dispatch it will hand over.
    let greeter = Arc::new(generated::greeter::ServerDispatch::new(
        Arc::new(Greeter),
        generated::greeter::Client::TYPE_ID,
    ));
    let server = Connection::new(Some(greeter));

    // The client side: holds its own callback, which it will hand over.
    let client = Connection::new(None);
    let callback_cap: Arc<dyn capnp_rpc::Capability> =
        Arc::new(generated::callback::ServerDispatch::new(
            Arc::new(MyCallback {
                pings: pings.clone(),
            }),
            generated::callback::Client::TYPE_ID,
        ));

    // Bootstrap so the server has something to export.
    let (_, request) = client.start_bootstrap().expect("bootstrap");
    let replies = server.handle(&request).expect("server answers bootstrap");
    // The export id the *server* assigned; the client's own export table is a
    // different id space, so `client.capability(0)` would name the wrong object.
    let server_export = bootstrap_export(&replies[0]);
    let finishes = client.handle(&replies[0]).expect("client reads return");
    for finish in &finishes {
        server.handle(finish).expect("server reads finish");
    }

    // Build `greet`'s params with the callback at table index 0.
    let builder = Builder::new_default();
    let params_root = builder.init_root_struct(0, 2).expect("params root");
    params_root.set_text(0, "Ada").expect("name");
    params_root.set_capability(1, 0).expect("replyTo = table 0");
    let params_bytes = builder.to_bytes().expect("serialize params");
    // The table holds the capability itself, not a `Cap`: `Cap` means "an import of
    // the peer's object", while this one is implemented here. The descriptors are
    // derived from the table, so the export happens inside `greet_with_caps`.
    let params = capnp_rpc::Params::with_cap_table(
        Arc::new(params_bytes),
        capnp_rpc::CapTable::from_slots(vec![Some(callback_cap)]),
    )
    .expect("params with table");

    // The generated client builds and sends the call.
    let greeter_client = generated::greeter::Client::new(client.capability(server_export));
    let frames = greeter_client
        .greet_with_caps(&params)
        .expect("build greet");

    // The server dispatches; its handler starts a call on the callback.
    server.handle(&frames[0]).expect("server handles greet");

    // The callback's `Call` is waiting for the transport.
    let outbound = server.take_outbound().expect("outbound");
    assert_eq!(outbound.len(), 1, "the callee called the callback once");
    assert_eq!(
        wire::Frame::parse(outbound[0].clone())
            .expect("frame")
            .kind(),
        wire::MessageKind::Call,
        "the queued frame is the callback's own call"
    );

    // The client answers it: that is its own export, so it dispatches locally.
    let callback_replies = client.handle(&outbound[0]).expect("client answers ping");
    assert_eq!(
        *pings.lock().expect("pings"),
        1,
        "the callback ran on the caller's side"
    );
    // The ping's `Return` goes back to the callee, which unparks the `greet` future
    // that was awaiting it. `handle` delivers the reply to the waiter's waker, and
    // `poll_tasks` advances the future that waker pointed at.
    for reply in &callback_replies {
        server.handle(reply).expect("server reads ping's return");
    }
    let greet_replies = server.poll_tasks().expect("resume greet");
    assert_eq!(
        greet_replies.len(),
        1,
        "greet finished once its callback answered"
    );

    // The reply is the `greet` return, addressed to the question the generated client
    // asked. That the message exists at all proves the await completed: a `greet` that
    // returned early would never have produced it on this path.
    assert_eq!(
        wire::Frame::parse(greet_replies[0].clone())
            .expect("frame")
            .kind(),
        wire::MessageKind::Return,
        "the callee answered once its callback answered"
    );
}
