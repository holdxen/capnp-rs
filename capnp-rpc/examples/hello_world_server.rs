//! A `HelloWorld` server, for checking interoperability with the C++ implementation.
//!
//! The protocol part of this example is deliberately the only interesting part: it shows
//! what a capability implementor has to do. Everything else — framing, bootstrap, tables,
//! pipelining — is the library's business.
//!
//! ## Generated bindings
//!
//! `schema/hello_world_capnp.rs` is what `capnp compile -orust:` produced for
//! `schema/hello_world.capnp`, run through this crate's own plugin. Using it here is the
//! point of the example: the `Server` trait, its dispatcher and the parameter readers all
//! come from the compiler, so no method ordinal or pointer slot is a hand-written guess.
//! The hand-written version had the reply's group level wrong, which only appeared
//! against the reference implementation.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use capnp::error::{Error, Result};
use capnp::message::Budget;
use capnp_rpc::connection::Connection;
use capnp_rpc::tcp::TcpTransport;
use capnp_rpc::{Params, Results};

#[allow(clippy::all, clippy::pedantic, dead_code, missing_docs)]
mod hello_world_capnp {
    // The generated module is included rather than compiled separately so the example
    // stays self-contained.
    include!("schema/hello_world_capnp.rs");
}

/// Answers `sayHello` by greeting the caller by name.
///
/// The implementation writes only business logic: the generated dispatcher decides
/// which method the peer called and the generated readers carry the parameter shape.
struct HelloWorld;

impl hello_world_capnp::hello_world::Server for HelloWorld {
    /// Answers `sayHello`.
    ///
    /// The future form is what lets an implementation wait: a method that calls a
    /// capability it was handed has to await the peer's answer, which arrives on another
    /// frame. A synchronous `fn` would have to return before that answer existed.
    fn say_hello(
        self: Arc<Self>,
        params: Params,
    ) -> Pin<Box<dyn Future<Output = Result<Results>> + Send + 'static>> {
        Box::pin(async move {
            // `params`' root is `SayHelloParams`, which is what the generated reader expects.
            let reader = params.reader()?;
            let mut budget = Budget::new(1 << 20);
            let root = reader.root(&mut budget)?;
            let say_hello =
                hello_world_capnp::hello_world::say_hello_params::Reader { reader: root };
            let name = read_name(say_hello, &mut budget)?;

            // `SayHelloResults.reply` is a group, so the results root holds a pointer to
            // `HelloReply`; the generated builder would express the same shape.
            let builder = capnp::message::Builder::new_default();
            let results = builder.init_root_struct(0, 1)?;
            let reply = results.init_struct(0, 0, 1)?;
            reply.set_text(0, &format!("Hello, {name}!"))?;
            Results::new(Arc::new(builder.to_bytes()?))
        })
    }
}

/// Reads `HelloRequest.name` through the generated bindings.
///
/// The generated accessors carry the schema's shape: `get_request` resolves the group's
/// struct level, and `get_name` reads its text. Nothing here has to know that `request`
/// is a group, which is exactly what the generator is for.
fn read_name(
    params: hello_world_capnp::hello_world::say_hello_params::Reader<'_>,
    budget: &mut Budget,
) -> Result<String> {
    if !params.has_request() {
        return Err(Error::BuildFailed("params have no request"));
    }
    let request = params.get_request(budget)?;
    let bytes = request.get_name(budget)?;
    Ok(String::from_utf8_lossy(bytes).into_owned())
}

fn main() -> Result<()> {
    let address = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:7000".to_string());

    let listener = std::net::TcpListener::bind(&address)
        .map_err(|_| Error::BuildFailed("cannot bind the listening address"))?;
    // The chosen port matters when the caller asked for 0.
    let bound = listener
        .local_addr()
        .map_err(|_| Error::BuildFailed("cannot read the bound address"))?;
    println!("listening on {bound}");

    for stream in listener.incoming() {
        let Ok(stream) = stream else {
            continue;
        };
        let hello = Arc::new(hello_world_capnp::hello_world::ServerDispatch::new(
            Arc::new(HelloWorld),
            0x9663_f4dd_604a_fa35,
        ));
        let connection = Connection::new(Some(hello));
        let mut transport = TcpTransport::new(connection, stream);
        // One connection per thread: the blocking transport's natural unit of work.
        std::thread::spawn(move || {
            if let Err(error) = transport.run() {
                eprintln!("connection ended: {error}");
            }
        });
    }
    Ok(())
}
