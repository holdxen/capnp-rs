//! RPC round-trip benchmark.
//!
//! ## What is measured
//!
//! A complete call over a real loopback socket: the client sends a `Call`, the server
//! dispatches it, produces a `Return`, and the client reads it back. That is the number
//! a caller actually feels, and it includes everything the read-path benchmark in
//! `main.rs` deliberately excludes — framing, the connection's tables, tokio's scheduler,
//! and two socket hops.
//!
//! ## Why it exists
//!
//! The RPC layer moved onto tokio to fix a deadlock, not for speed: a server awaiting a
//! callback had to write its callback's `Call` while still reading. Whether that cost
//! anything was never measured. This bench is the measurement, and it separates the
//! parts so a regression can be attributed:
//!
//! * `encode` — building the params message, no I/O.
//! * `roundtrip` — the whole call over a socket.
//! * `local` — the same call with both connections in one process, no socket, which is
//!   the cost of the protocol layer alone.
//!
//! `local` is the interesting one: whatever it shows is what the state machine costs,
//! and the difference from `roundtrip` is the transport.

use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

use capnp_rpc::connection::Connection;
use capnp_rpc::{Capability, Params, Results};
use capnp_rs::message::Builder;

/// Iterations per case.
///
/// Lower than the read-path bench because each iteration does real scheduling work; a
/// thousand round trips is already well past timer noise.
const ITERS: usize = 1_000;

/// How many times each case runs, reporting the best.
///
/// A round trip crosses tokio's scheduler twice, so a single run measures whatever else
/// the machine was doing. The minimum over several runs is the closest thing to the
/// case's own cost, and it is the number to compare across changes.
const RUNS: usize = 5;

/// A capability that answers immediately with a fixed value.
///
/// The result bytes are built once and cloned per call. Building them inside `call`
/// would put a message allocation in every iteration, and the measurement would report
/// the callee's cost rather than the protocol's.
struct Echo {
    /// The encoded result, shared by every call.
    result: Arc<Vec<u8>>,
}

impl Echo {
    /// Builds the shared result.
    fn new() -> Self {
        let builder = Builder::new_default();
        let root = builder.init_root_struct(1, 0).unwrap();
        root.set_u32(0, 0xabcd).unwrap();
        Self {
            result: Arc::new(builder.to_bytes().unwrap()),
        }
    }
}

impl Capability for Echo {
    fn id(&self) -> u64 {
        1
    }

    fn call(
        self: Arc<Self>,
        _interface_id: u64,
        _method: u16,
        _params: Params,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = capnp_rs::error::Result<Results>> + Send + 'static>,
    > {
        Box::pin(async move { Results::new(self.result.clone()) })
    }
}

/// The params message every case sends: one data word, nothing else.
fn params_bytes() -> Vec<u8> {
    let builder = Builder::new_default();
    let root = builder.init_root_struct(1, 0).unwrap();
    root.set_u32(0, 0x1234).unwrap();
    builder.to_bytes().unwrap()
}

/// How long building the params message takes. The floor for every other case.
fn bench_encode(iters: usize) -> Duration {
    let start = Instant::now();
    for _ in 0..iters {
        black_box(params_bytes());
    }
    start.elapsed()
}

/// A full call with both connections in one process, driven by the transport loop.
/// Returns the best of several runs.
///
/// The transport is generic, so the same code that serves a socket serves a pipe: this
/// measures the protocol layer with no operating system involved, and the only thing it
/// leaves out is the socket itself.
async fn bench_local(iters: usize) -> Duration {
    let (client_end, server_end) = tokio::io::duplex(64 * 1024);
    let mut server =
        capnp_rpc::tcp::Transport::new(Connection::new(Some(Arc::new(Echo::new()))), server_end);
    // `run` drives reads and writes together, which is what makes a call and its answer
    // possible on one connection without a manual frame shuttle.
    let serving = tokio::spawn(async move { server.run().await });

    let mut client = capnp_rpc::tcp::Transport::new(Connection::new(None), client_end);
    let (_, request) = client.connection().start_bootstrap().unwrap();
    client.write_frame(&request).await.unwrap();
    let reply = client.read_frame().await.unwrap().expect("the bootstrap");
    for finish in client.connection().handle(&reply).await.unwrap() {
        client.write_frame(&finish).await.unwrap();
    }

    let params = params_bytes();
    let cap = client.connection().capability(0);

    let start = Instant::now();
    for _ in 0..iters {
        for frame in cap.call(0, 0, black_box(&params)).unwrap() {
            client.write_frame(&frame).await.unwrap();
        }
        let reply = client.read_frame().await.unwrap().expect("the answer");
        for finish in client.connection().handle(&reply).await.unwrap() {
            client.write_frame(&finish).await.unwrap();
        }
    }
    let wire_only = start.elapsed();
    drop(client);
    let _ = serving.await;
    wire_only
}

/// Writing and reading one frame, with no connection state involved.
///
/// This is the transport's own cost: the staged read, the `pending` remainder, and one
/// write. Whatever `local` exceeds it by is the connection's tables, tokio's task
/// machinery, and the answer coming back.
async fn bench_framing(iters: usize) -> Duration {
    let (left_end, right_end) = tokio::io::duplex(64 * 1024);
    let mut left = capnp_rpc::tcp::Transport::new(Connection::new(None), left_end);
    let mut right = capnp_rpc::tcp::Transport::new(Connection::new(None), right_end);
    let message = params_bytes();

    let start = Instant::now();
    for _ in 0..iters {
        left.write_frame(black_box(&message)).await.unwrap();
        let read = right.read_frame().await.unwrap().expect("a frame");
        black_box(read);
    }
    start.elapsed()
}

/// The same call over a real loopback socket, with the transport driving both ends.
async fn bench_roundtrip(iters: usize) -> Duration {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind a loopback port");
    let address = listener.local_addr().expect("read the bound address");

    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept one connection");
        let mut transport =
            capnp_rpc::tcp::Transport::new(Connection::new(Some(Arc::new(Echo::new()))), stream);
        transport
            .run()
            .await
            .expect("serve until the client closes");
    });

    let stream = tokio::net::TcpStream::connect(address)
        .await
        .expect("connect to the local server");
    let mut client = capnp_rpc::tcp::Transport::new(Connection::new(None), stream);

    let (_, request) = client.connection().start_bootstrap().unwrap();
    client.write_frame(&request).await.unwrap();
    let reply = client.read_frame().await.unwrap().expect("the bootstrap");
    let finishes = client.connection().handle(&reply).await.unwrap();
    for finish in &finishes {
        client.write_frame(finish).await.unwrap();
    }

    let params = params_bytes();
    let cap = client.connection().capability(0);

    let start = Instant::now();
    for _ in 0..iters {
        for frame in cap.call(0, 0, black_box(&params)).unwrap() {
            client.write_frame(&frame).await.unwrap();
        }
        let reply = client.read_frame().await.unwrap().expect("the answer");
        for finish in client.connection().handle(&reply).await.unwrap() {
            client.write_frame(&finish).await.unwrap();
        }
    }
    let wire_only = start.elapsed();
    drop(client);
    server.await.expect("the server task did not panic");
    wire_only
}

/// Nanoseconds per iteration, as a float so a sub-microsecond case still reads.
fn elapsed_per(total: Duration, iters: usize) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let nanos = total.as_nanos() as f64;
    #[allow(clippy::cast_precision_loss)]
    let count = iters as f64;
    nanos / count
}

#[tokio::main]
async fn main() {
    println!("RPC round trip, {ITERS} iterations per case:\n");

    let mut encode = Duration::MAX;
    for _ in 0..RUNS {
        encode = encode.min(bench_encode(ITERS));
    }
    println!(
        "  encode     {:>10.1} ns/call  (params message only)",
        elapsed_per(encode, ITERS)
    );

    let mut local = Duration::MAX;
    let mut roundtrip = Duration::MAX;
    for _ in 0..RUNS {
        local = local.min(bench_local(ITERS).await);
        roundtrip = roundtrip.min(bench_roundtrip(ITERS).await);
    }
    println!("  local      {:>10.1} ns/call", elapsed_per(local, ITERS));
    // The framing cost alone: write a frame and read it back with no connection work,
    // so the difference to `local` is the protocol layer and the scheduler.
    let mut framing = Duration::MAX;
    for _ in 0..RUNS {
        framing = framing.min(bench_framing(ITERS).await);
    }
    println!(
        "  framing    {:>10.1} ns/call  (write + read, no connection)",
        elapsed_per(framing, ITERS)
    );
    println!(
        "  roundtrip  {:>10.1} ns/call",
        elapsed_per(roundtrip, ITERS)
    );

    println!();
    println!("Reading the numbers:");
    println!("  `framing` is two await points and no connection state, so it is the floor.");
    println!("  `local` is that plus the connection: tables, encode, spawn, answer, wake.");
    println!("  `roundtrip` is `local` plus two socket hops.");
    println!("A gap between `framing` and `local` far larger than the message work means");
    println!("the cost is scheduling, not bytes — the protocol layer spends its time");
    println!("handing a call to a tokio task and waiting for the reply to wake it.");
}
