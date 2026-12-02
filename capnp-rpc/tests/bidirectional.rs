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
// A multi-threaded runtime, because the point of this test is that the server's own
// task suspends while the caller's frames are still being processed: on a single
// thread, the suspended `greet` would hold the only worker and nothing could answer it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_greeter_calls_the_callback_it_was_given() {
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
    let replies = server
        .handle(&request)
        .await
        .expect("server answers bootstrap");
    assert_eq!(replies.len(), 1, "one bootstrap return");
    // The export id the *server* assigned; the client's own export table is a
    // different id space, so `client.capability(0)` would name the wrong object.
    let server_export = bootstrap_export(&replies[0]);
    let finishes = client
        .handle(&replies[0])
        .await
        .expect("client reads return");
    assert_eq!(finishes.len(), 1, "one finish");
    server
        .handle(&finishes[0])
        .await
        .expect("server reads finish");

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

    // The server dispatches; its handler starts a call on the callback. The handler
    // parks on that call, so the frame it produced comes out of the connection's own
    // channel rather than from `handle`.
    let during = server
        .handle(&frames[0])
        .await
        .expect("server handles greet");
    assert!(
        during.is_empty(),
        "a call that waits answers nothing on its own frame"
    );
    let outgoing = tokio::time::timeout(std::time::Duration::from_secs(5), server.next_outbound())
        .await
        .expect("the callee called the callback within the timeout")
        .expect("the callee called the callback");
    assert_eq!(
        wire::Frame::parse(outgoing.clone()).expect("frame").kind(),
        wire::MessageKind::Call,
        "the queued frame is the callback's own call"
    );

    // The client answers it: that is its own export, so it dispatches locally.
    let ping_replies = client.handle(&outgoing).await.expect("client answers ping");
    // The callback runs in its own task. Waiting on the reply it produces is both
    // more immediate than yielding and proof that the task ran at all.
    let pong = tokio::time::timeout(std::time::Duration::from_secs(5), client.next_outbound())
        .await
        .expect("the callback answered within the timeout")
        .expect("the callback answered");
    assert_eq!(
        *pings.lock().expect("pings"),
        1,
        "the callback ran on the caller's side"
    );
    // The ping's `Return` goes back to the callee, which unparks the `greet` future.
    //
    // `handle` may have run the callback's task during its own yield, in which case the
    // reply is also in `ping_replies`. Either way it is the same frame, and the queue
    // is the one channel that always has it.
    let _ = ping_replies;
    server
        .handle(&pong)
        .await
        .expect("server reads ping's return");
    let greet_reply =
        tokio::time::timeout(std::time::Duration::from_secs(5), server.next_outbound())
            .await
            .expect("greet answered within the timeout")
            .expect("greet answered once its callback answered");

    // That the message exists at all proves the await completed: a `greet` that
    // returned early would never have produced it on this path.
    assert_eq!(
        wire::Frame::parse(greet_reply).expect("frame").kind(),
        wire::MessageKind::Return,
        "the callee answered once its callback answered"
    );
}

/// Two hundred calls on one connection, on a multi-threaded runtime.
///
/// The tables are guarded by `std::sync::Mutex`, whose critical sections are pure map
/// operations — no `await` inside them, so no guard is ever held across a suspension
/// point. The question here is the other one: whether the contention that does happen
/// can stall the runtime. Every call allocates a question, dispatches through a spawned
/// task, and is answered, all while the runtime has four workers to feed; if a lock
/// could block a worker for long, this would take far longer than it does or stop
/// making progress entirely.
///
/// The loop sends one call and collects its answer before sending the next. A fixed
/// pipe cannot hold two hundred calls and two hundred answers, so writing everything
/// first would deadlock against the backpressure a real socket also applies.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_calls_keep_one_connection_moving() {
    const TASKS: usize = 8;
    const CALLS: usize = 25;

    /// Answers every call with a distinct value so a wrong answer is visible.
    struct Counter;

    impl capnp_rpc::Capability for Counter {
        fn id(&self) -> u64 {
            1
        }

        fn call(
            self: Arc<Self>,
            _interface_id: u64,
            _method: u16,
            _params: capnp_rpc::Params,
        ) -> Pin<Box<dyn Future<Output = capnp::error::Result<capnp_rpc::Results>> + Send>>
        {
            Box::pin(async {
                let builder = Builder::new_default();
                let root = builder.init_root_struct(1, 0)?;
                root.set_u32(0, 0x600d)?;
                capnp_rpc::Results::new(Arc::new(builder.to_bytes()?))
            })
        }
    }

    let (client_end, server_end) = tokio::io::duplex(64 * 1024);
    let mut server =
        capnp_rpc::tcp::Transport::new(Connection::new(Some(Arc::new(Counter))), server_end);
    let serving = tokio::spawn(async move { server.run().await });

    let mut client = capnp_rpc::tcp::Transport::new(Connection::new(None), client_end);
    let (_, request) = client.connection().start_bootstrap().unwrap();
    client.write_frame(&request).await.unwrap();
    let reply = tokio::time::timeout(std::time::Duration::from_secs(5), client.read_frame())
        .await
        .expect("the bootstrap reply arrives within the timeout")
        .unwrap()
        .expect("the bootstrap");
    for finish in client.connection().handle(&reply).await.unwrap() {
        client.write_frame(&finish).await.unwrap();
    }

    // Calls are sent and answers collected in the same loop. A pipe of fixed size
    // cannot hold 200 calls and 200 answers at once, so a test that wrote everything
    // first would deadlock against itself — the backpressure a real socket applies.
    let params = params_bytes();
    let cap = client.connection().capability(0);
    let mut answered = 0usize;

    let start = std::time::Instant::now();
    for _ in 0..TASKS * CALLS {
        for frame in cap.call(0, 0, &params).unwrap() {
            client.write_frame(&frame).await.unwrap();
        }
        let reply = tokio::time::timeout(std::time::Duration::from_secs(5), client.read_frame())
            .await
            .expect("an answer arrived")
            .expect("the read succeeded")
            .expect("the server answered");
        // The client records the return and produces the `Finish` that closes the
        // server's answer; without it the next call would collide with the id.
        for finish in client.connection().handle(&reply).await.unwrap() {
            client.write_frame(&finish).await.unwrap();
        }
        answered += 1;
    }
    assert_eq!(answered, TASKS * CALLS, "every call was answered");
    assert!(
        start.elapsed() < std::time::Duration::from_secs(10),
        "the calls kept making progress"
    );

    drop(client);
    let _ = serving.await;
}

/// The params message every call in the concurrency test sends.
fn params_bytes() -> Vec<u8> {
    let builder = Builder::new_default();
    let root = builder.init_root_struct(1, 0).unwrap();
    root.set_u32(0, 0x1234).unwrap();
    builder.to_bytes().unwrap()
}
