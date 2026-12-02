//! A `HelloWorld` server, for checking interoperability with the C++ implementation.
//!
//! The protocol part of this example is deliberately the only interesting part: it shows
//! what a capability implementor has to do. Everything else — framing, bootstrap, tables,
//! pipelining — is the library's business.
//!
//! ## Why the params are read by hand
//!
//! A generated binding for `hello_world.capnp` would be nicer, but `capnpc`'s CLI is not
//! yet wired up, so this reads the parameter struct directly. The schema is:
//!
//! ```capnp
//! interface HelloWorld {
//!   sayHello @0 (request: HelloRequest) -> (reply: HelloReply);
//!   struct HelloRequest { name @0 :Text; }
//!   struct HelloReply { message @0 :Text; }
//! }
//! ```
//!
//! `sayHello`'s params are a struct whose pointer slot 0 is the `request` group, itself a
//! struct whose pointer slot 0 is `name`. The reply is a struct whose pointer slot 0 is
//! `message` — which is exactly what the C++ client's `getReply().getMessage()` reads, so
//! an answer that arrives intact proves both directions agree on the wire.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use capnp::error::{Error, Result};
use capnp::message::Budget;
use capnp_rpc::connection::Connection;
use capnp_rpc::tcp::TcpTransport;
use capnp_rpc::{Capability, Params, Results};

/// Answers `sayHello` by greeting the caller by name.
struct HelloWorld;

impl Capability for HelloWorld {
    fn id(&self) -> u64 {
        0x9663_f4dd_604a_fa35
    }

    fn call(
        self: Arc<Self>,
        method: u16,
        params: Params,
    ) -> Pin<Box<dyn Future<Output = Result<Results>> + Send + 'static>> {
        Box::pin(async move {
            if method != 0 {
                return Err(Error::BuildFailed("unknown method"));
            }

            // `Params` content is the method's parameter struct, copied out of the frame
            // by the connection.
            let reader = params.reader()?;
            let mut budget = Budget::new(1 << 20);
            let root = reader.root(&mut budget)?;
            let name = read_name(&root, &mut budget)?;

            // `SayHelloResults.reply` is a group, and a group gets its own struct level
            // on the wire: the results root holds a pointer to `HelloReply`, whose own
            // slot 0 is the text. Writing the text directly into the root would make
            // the sender's and the reference implementation's layouts disagree.
            let builder = capnp::message::Builder::new_default();
            let results = builder.init_root_struct(0, 1)?;
            let reply = results.init_struct(0, 0, 1)?;
            let message = format!("Hello, {name}!");
            reply.set_text(0, &message)?;
            Results::new(Arc::new(builder.to_bytes()?))
        })
    }
}

/// Reads `HelloRequest.name` from `sayHello`'s params.
///
/// `request` is a group, so its fields live in a nested struct: params slot 0 is that
/// struct, and its slot 0 is the `name` text.
fn read_name(
    params: &capnp::message::StructReader<'_, '_>,
    budget: &mut Budget,
) -> Result<String> {
    if !params.is_pointer_non_null(0) {
        return Err(Error::BuildFailed("params have no request"));
    }
    let request = params.get_struct(0, budget)?;
    let bytes = request.get_text(0, budget)?;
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
        let connection = Connection::new(Some(Arc::new(HelloWorld)));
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
