//! A `HelloWorld` client, for checking interoperability with the C++ implementation.
//!
//! This is the mirror of `hello_world_server`: it sends `sayHello` to a reference
//! implementation and prints the reply. Together the two examples isolate which
//! direction is wrong when implementations disagree — a mismatch in what we *send*
//! looks different from one in what we *read*.
//!
//! ## Everything is generated
//!
//! The client, the request builder and the reply reader all come from
//! `schema/hello_world_capnp.rs`, so no offset, group level or capability id in this file
//! is a hand-written guess. What remains here is transport plumbing: connect, bootstrap,
//! move frames. That division is the point of the generator — the schema owns the wire
//! shape, the library owns the protocol, and the application owns neither.

use capnp::error::{Error, Result};
use capnp::message::Budget;
use capnp_rpc::connection::Connection;
use capnp_rpc::tcp::TcpTransport;
use capnp_rpc::wire;

#[allow(clippy::all, clippy::pedantic, dead_code, missing_docs)]
mod hello_world_capnp {
    include!("schema/hello_world_capnp.rs");
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let address = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:7000".to_string());

    let stream = tokio::net::TcpStream::connect(&address)
        .await
        .map_err(|_| Error::BuildFailed("cannot connect to the server"))?;
    let connection = Connection::new(None);
    let mut transport = TcpTransport::new(connection, stream);

    // Ask for the server's bootstrap capability.
    let (_bootstrap_question, request) = transport.connection().start_bootstrap()?;
    transport.write_frame(&request).await?;

    let reply = transport.read_frame().await?.ok_or(Error::Truncated)?;
    // The connection records the return and produces the `Finish` the server expects.
    for finish in transport.connection().handle(&reply)? {
        transport.write_frame(&finish).await?;
    }
    let export_id = bootstrap_export(&reply)?;

    // Every step from here is generated: `Client::say_hello` builds the `Call` envelope
    // and `take_say_hello` interprets the `Return`.
    let client =
        hello_world_capnp::hello_world::Client::new(transport.connection().capability(export_id));

    // `sayHello`'s params, assembled by the generated builder: `new_root` places the
    // params struct at the message root, `init_request` creates the nested `HelloRequest`
    // and `set_name` writes its text.
    let mut params_builder = capnp::message::MessageBuilder::new_default();
    {
        let say_hello = hello_world_capnp::hello_world::say_hello_params::Builder::new_root(
            &mut params_builder,
        )?;
        let request = say_hello.init_request(&mut params_builder)?;
        request.set_name(&mut params_builder, "Rust")?;
    }
    let params = params_builder.to_bytes()?;

    for frame in client.say_hello(&params)? {
        transport.write_frame(&frame).await?;
    }

    let reply = transport.read_frame().await?.ok_or(Error::Truncated)?;
    for finish in transport.connection().handle(&reply)? {
        transport.write_frame(&finish).await?;
    }

    let results = client.take_say_hello(&reply)?;
    let reader = capnp::message::MessageReader::new(&results)?;
    let mut budget = Budget::new(1 << 20);
    let say_hello =
        hello_world_capnp::hello_world::say_hello_results::Reader::read(&reader, &mut budget)?;
    let show = say_hello.get_reply(&mut budget)?;
    println!(
        "{}",
        String::from_utf8_lossy(show.get_message(&mut budget)?)
    );
    Ok(())
}

/// The export id the bootstrap return named in its capability table.
fn bootstrap_export(reply: &[u8]) -> Result<u32> {
    wire::with_return(reply, |ret, budget| {
        let payload = ret.get_results(budget)?;
        // A null table is legal for "no capabilities", so its absence is checked before
        // reading rather than treated as a malformed message.
        if !payload.has_cap_table() {
            return Err(Error::BuildFailed(
                "the bootstrap return named no capability",
            ));
        }
        let table = payload.get_cap_table(budget)?;
        let descriptor = table.get(0, budget)?;
        Ok(descriptor.get_sender_hosted())
    })
}
