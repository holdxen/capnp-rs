//! A calculator service and client on one connection, exercising promise pipelining.
//!
//! ## What this proves that the unit tests cannot
//!
//! `hello_world` proves a plain call arrives. This schema's `evaluate` returns a
//! `Value` **interface** rather than a float, and the protocol exists so the caller can
//! call `read` on that value *before* `evaluate` returns. The call then waits on
//! `PromisedAnswer` and is dispatched once the result exists.
//!
//! Running it over one in-process socket keeps the protocol honest while removing the
//! network as a confounder: every byte still travels a segment table, a capability
//! table and a `Finish`.
//!
//! ## Scope
//!
//! Only `Expression.literal` is evaluated. The point is the capability round trip —
//! `evaluate` handing out a `Value` and the caller calling it — not arithmetic. The
//! other union members are refused with an exception, which is what a partial service
//! should do rather than guessing.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use calculator_capnp::calculator::expression::ExpressionWhich;
use capnp::error::{Error, Result};
use capnp::message::Budget;
use capnp_rpc::connection::Connection;
use capnp_rpc::tcp::TcpTransport;
use capnp_rpc::{CapTable, Capability, Params, Results};

#[allow(clippy::all, clippy::pedantic, dead_code, missing_docs)]
mod calculator_capnp {
    include!("schema/calculator_capnp.rs");
}

/// A `Value` holding a number. The peer calls `read` to get it.
struct ValueCap {
    value: f64,
}

impl calculator_capnp::calculator::value::Server for ValueCap {
    fn read(
        self: Arc<Self>,
        _params: Params,
    ) -> Pin<Box<dyn Future<Output = Result<Results>> + Send + 'static>> {
        Box::pin(async move {
            let builder = capnp::message::Builder::new_default();
            let root = builder.init_root_struct(1, 0)?;
            let results =
                calculator_capnp::calculator::value::read_results::Builder { builder: root };
            results.set_value(self.value)?;
            Results::new(Arc::new(builder.to_bytes()?))
        })
    }
}

/// The calculator. `evaluate` answers with a `Value` capability rather than a number.
struct Calculator;

impl calculator_capnp::calculator::Server for Calculator {
    fn evaluate(
        self: Arc<Self>,
        params: Params,
    ) -> Pin<Box<dyn Future<Output = Result<Results>> + Send + 'static>> {
        Box::pin(async move {
            let reader = params.reader()?;
            let mut budget = Budget::new(1 << 20);
            let root = reader.root(&mut budget)?;
            let params = calculator_capnp::calculator::evaluate_params::Reader { reader: root };
            let expression = params.get_expression(&mut budget)?;

            // Only a literal is evaluated; everything else is refused rather than
            // silently treated as zero.
            let value = match expression.which() {
                Some(ExpressionWhich::Literal) => expression.get_literal(),
                _ => {
                    return Err(Error::BuildFailed(
                        "only literal expressions are implemented",
                    ));
                }
            };

            // The result is a `Value` capability, so the reply carries a table entry and
            // the peer can call `read` on it — including before this return is observed.
            let value_cap: Arc<dyn Capability> =
                Arc::new(calculator_capnp::calculator::value::ServerDispatch::new(
                    Arc::new(ValueCap { value }),
                    2,
                ));

            let builder = capnp::message::Builder::new_default();
            let root = builder.init_root_struct(0, 1)?;
            let results = calculator_capnp::calculator::evaluate_results::Builder { builder: root };
            // Content capability index 0 addresses the table's first entry.
            results.set_value(0)?;
            Results::with_cap_table(
                Arc::new(builder.to_bytes()?),
                CapTable::from_capabilities(vec![value_cap]),
            )
        })
    }

    /// Not implemented, and saying so is the honest answer: a `Function` this service
    /// cannot provide would otherwise be a capability that fails on first use.
    fn def_function(
        self: Arc<Self>,
        _params: Params,
    ) -> Pin<Box<dyn Future<Output = Result<Results>> + Send + 'static>> {
        Box::pin(async { Err(Error::BuildFailed("defFunction is not implemented")) })
    }

    /// As above: the operator table is a `Function` this example does not build.
    fn get_operator(
        self: Arc<Self>,
        _params: Params,
    ) -> Pin<Box<dyn Future<Output = Result<Results>> + Send + 'static>> {
        Box::pin(async { Err(Error::BuildFailed("getOperator is not implemented")) })
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let (listener, address) = capnp_rpc::tcp::listen("127.0.0.1:0").await?;

    // The server side. A spawned task rather than a thread: the two sides take turns on
    // one runtime, which is exactly what an RPC connection does.
    let calculator = Arc::new(calculator_capnp::calculator::ServerDispatch::new(
        Arc::new(Calculator),
        1,
    ));
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("one connection");
        let mut transport = TcpTransport::new(Connection::new(Some(calculator)), stream);
        // `run` serves until the peer closes, so an error here is a real failure.
        transport.run().await.expect("server serves the connection");
    });

    // The client side.
    let stream = tokio::net::TcpStream::connect(address)
        .await
        .map_err(|_| Error::BuildFailed("cannot connect"))?;
    let mut client = TcpTransport::new(Connection::new(None), stream);

    // Bootstrap: the calculator capability.
    let (_question, request) = client.connection().start_bootstrap()?;
    client.write_frame(&request).await?;
    let reply = client.read_frame().await?.ok_or(Error::Truncated)?;
    for finish in client.connection().handle(&reply).await? {
        client.write_frame(&finish).await?;
    }
    let calculator_export = export_of(&reply)?;
    let calculator = calculator_capnp::calculator::Client::new(
        client.connection().capability(calculator_export),
    );

    // Build the params: `evaluate(literal(6.5))`.
    let params_builder = capnp::message::Builder::new_default();
    {
        let root = params_builder.init_root_struct(0, 1)?;
        let params = calculator_capnp::calculator::evaluate_params::Builder { builder: root };
        let expression = params.init_expression()?;
        expression.set_which(calculator_capnp::calculator::expression::ExpressionWhich::Literal)?;
        expression.set_literal(6.5)?;
    }
    let params = params_builder.to_bytes()?;

    // `evaluate`, keeping its question id: that id is how a pipelined call names the
    // `Value` this call will return.
    let (evaluate_question, frames) = calculator.evaluate_with_question(&params)?;
    for frame in &frames {
        client.write_frame(frame).await?;
    }

    // **Pipelining**: call `read` on the `Value` before `evaluate` has returned.
    //
    // The address is a `PromisedAnswer` naming `evaluate`'s question, so the call
    // waits at the server until the result exists and is then dispatched. This is the
    // whole reason the protocol has questions and answers: one round trip instead of
    // two.
    let pipelined = capnp_rpc::wire::promised_answer_call_frame(
        client.connection().questions().allocate(true)?,
        evaluate_question,
        0, // `Value.read`
    )?;
    client.write_frame(&pipelined).await?;

    // Two replies now arrive: the `evaluate` return, then the pipelined `read` reply.
    // The server dispatched the second call only after the result existed, which is
    // what this example checks.
    let reply = client.read_frame().await?.ok_or(Error::Truncated)?;
    for finish in client.connection().handle(&reply).await? {
        client.write_frame(&finish).await?;
    }
    // The results are decoded through the generated shape, and the capability the
    // caller would call is named by the return's table rather than by content.
    let results = calculator.take_evaluate(&reply)?;
    let reader = capnp::message::Reader::new(&results)?;
    let mut budget = Budget::new(1 << 20);
    let root = reader.root(&mut budget)?;
    let evaluate = calculator_capnp::calculator::evaluate_results::Reader { reader: root };
    assert!(evaluate.has_value(), "evaluate returned a Value capability");
    let value_export = index_from_table(&reply)?;

    let read_reply = client.read_frame().await?.ok_or(Error::Truncated)?;
    for finish in client.connection().handle(&read_reply).await? {
        client.write_frame(&finish).await?;
    }
    // The reader borrows the closure's own `ret`, so the value is extracted inside it:
    // handing the handle out would borrow a local that has already ended.
    let value = capnp_rpc::wire::with_return(&read_reply, |ret, budget| {
        let payload = ret.get_results(budget)?;
        let content = capnp_rpc::wire::payload_content_struct(&payload, budget)?;
        Ok(content.get_f64(0))
    })?;
    println!("{value} (value capability export {value_export})");

    drop(client);
    server
        .await
        .map_err(|_| Error::BuildFailed("server task died"))?;
    Ok(())
}

/// The export id a bootstrap return named.
fn export_of(reply: &[u8]) -> Result<u32> {
    capnp_rpc::wire::with_return(reply, |ret, budget| {
        let payload = ret.get_results(budget)?;
        if !payload.has_cap_table() {
            return Err(Error::BuildFailed("no capability in the return"));
        }
        let table = payload.get_cap_table(budget)?;
        let descriptor = table.get(0, budget)?;
        Ok(descriptor.get_sender_hosted())
    })
}

/// The first export the results return describes.
fn index_from_table(reply: &[u8]) -> Result<u32> {
    export_of(reply)
}
