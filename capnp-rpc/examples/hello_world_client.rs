//! A `HelloWorld` client, for checking interoperability with the C++ implementation.
//!
//! This is the mirror of `hello_world_server`: it sends `sayHello` to a reference
//! implementation and prints the reply. Together the two examples isolate which
//! direction is wrong when implementations disagree — a mismatch in what we *send*
//! looks different from one in what we *read*.
//!
//! ## Why the request is still built by hand
//!
//! The generator emits **readers only** — there are no `Builder` types — so a caller
//! that needs to *construct* a `sayHello` request cannot use generated code yet. The
//! reply is read through the generated bindings, which is why the second half of this
//! example has no hand-written offsets. Adding builder generation is the next step;
//! until then this file shows exactly which half is missing.

use capnp::error::{Error, Result};
use capnp_rpc::connection::Connection;
use capnp_rpc::tcp::TcpTransport;
use capnp_rpc::wire;

/// The generated `HelloWorld` interface id. A `Call` that omits it is answered with
/// "requested interface not implemented" by any implementation that validates it.
const HELLO_WORLD_INTERFACE_ID: u64 = 0x8010_72b8_b640_fa59;

#[allow(clippy::all, dead_code, missing_docs)]
mod hello_world_capnp {
    include!("schema/hello_world_capnp.rs");
}

fn main() -> Result<()> {
    let address = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:7000".to_string());

    let stream = std::net::TcpStream::connect(&address)
        .map_err(|_| Error::BuildFailed("cannot connect to the server"))?;
    let connection = Connection::new(None);
    let mut transport = TcpTransport::new(connection, stream);

    // Ask for the server's bootstrap capability.
    let (_bootstrap_question, request) = transport.connection().start_bootstrap()?;
    transport.write_frame(&request)?;

    let reply = transport.read_frame()?.ok_or(Error::Truncated)?;
    // The connection records the return and produces the `Finish` the server expects.
    for finish in transport.connection().handle(&reply)? {
        transport.write_frame(&finish)?;
    }
    let export_id = bootstrap_export(&reply)?;

    // `sayHello`'s question must be allocated before the reply arrives, or the
    // connection has nowhere to record the return.
    let question = transport.connection().questions().allocate(true)?;
    let call = wire::hello_call_frame(question, export_id, HELLO_WORLD_INTERFACE_ID, "Rust")?;
    transport.write_frame(&call)?;

    let reply = transport.read_frame()?.ok_or(Error::Truncated)?;
    for finish in transport.connection().handle(&reply)? {
        transport.write_frame(&finish)?;
    }


    wire::with_return(&reply, |ret, budget| {
        use wire::rpc_capnp::r#return::ReturnWhich;
        match ret.which() {
            Some(ReturnWhich::Results) => {

                let payload = ret.get_results(budget)?;

                let results = wire::payload_content_struct(&payload, budget)?;

                // `SayHelloResults.reply` is a group, and a group gets its own struct
                // level on the wire: the results body holds a pointer to `HelloReply`,
                // whose slot 0 is the text. The extra level is the step a hand-written
                // accessor gets wrong — a group reads like a field in the schema but
                // behaves like a nested struct in the message.
                let reply = results.get_struct(0, budget)?;
                let message = reply.get_text(0, budget)?;
                println!("{}", String::from_utf8_lossy(message));
                Ok(())
            }
            Some(ReturnWhich::Exception) => {
                let exception = ret.get_exception(budget)?;
                let reason = exception.get_reason(budget)?;
                eprintln!("server exception: {}", String::from_utf8_lossy(reason));
                Err(Error::BuildFailed("the server reported an exception"))
            }
            _ => Err(Error::BuildFailed("unexpected return variant")),
        }
    })
}

/// The export id the bootstrap return named in its capability table.
fn bootstrap_export(reply: &[u8]) -> Result<u32> {
    wire::with_return(reply, |ret, budget| {
        let payload = ret.get_results(budget)?;
        // A null table is legal for "no capabilities", so its absence is checked before
        // reading rather than treated as a malformed message.
        if !payload.has_cap_table() {
            return Err(Error::BuildFailed("the bootstrap return named no capability"));
        }
        let table = payload.get_cap_table(budget)?;
        let descriptor = table.get(0, budget)?;
        Ok(descriptor.get_sender_hosted())
    })
}
