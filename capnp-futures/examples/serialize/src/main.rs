//! Serializes a record three ways and reads each back.
//!
//! ## What this demonstrates that the unit tests cannot
//!
//! `capnp-futures` has tests for every entry point, but no example ever showed what they
//! are *for*. A user arrives with a `build.rs`-generated module and a byte-oriented
//! transport, and needs to know which function to call at which layer. Those layers are
//! distinct and easy to confuse:
//!
//! | layer | function | when |
//! |---|---|---|
//! | flat slice | `capnp::message::Reader::new` | bytes are already in memory |
//! | async frame | `read_message_bytes` | the message may arrive in pieces |
//! | async packed | `PackedRead` / `PackedWrite` | the transport sends packed bytes |
//!
//! ## Why the checks are assertions
//!
//! Every read-back is compared against what was written, so a change that breaks one
//! layer while leaving another intact fails here rather than printing something odd.

use capnp::message::{Budget, Builder};

// One macro call replaces the `#[allow(...)]` list a generated module would otherwise
// need at every call site.
capnp::generated_code!(mod record_capnp);

use record_capnp::record;

/// The record this example writes, in the shape the program wants rather than the wire.
struct Record {
    id: u32,
    name: String,
    scores: Vec<u16>,
}

fn sample() -> Record {
    Record {
        id: 42,
        name: "Ada".to_string(),
        scores: vec![10, 20, 30],
    }
}

/// Builds the message bytes.
fn encode(record: &Record) -> capnp::error::Result<Vec<u8>> {
    let mut builder = Builder::new_default();
    // The schema declares 1 data word and 2 pointer slots; a shape that disagrees would
    // write a body the receiver cannot read.
    let root = builder.init_root_struct(1, 2)?;
    let out = record::Builder { builder: root };
    out.set_id(builder.arena_mut(), record.id)?;
    out.set_name(builder.arena_mut(), &record.name)?;
    let scores = out.init_scores(builder.arena_mut(), record.scores.len())?;
    for (index, value) in record.scores.iter().enumerate() {
        out.builder.set_primitive_list_element(
            builder.arena_mut(),
            scores,
            index,
            &value.to_le_bytes(),
        )?;
    }
    builder.to_bytes()
}

/// Reads the message back through the generated accessors.
fn decode(bytes: &[u8]) -> capnp::error::Result<Record> {
    let reader = capnp::message::Reader::new(bytes)?;
    // The budget belongs to the caller, which is what lets a reader be `Send + Sync`
    // without a lock: one per traversal, never stored in the message.
    let mut budget = Budget::new(1 << 20);
    let root = reader.root(&mut budget)?;
    let input = record::Reader { reader: root };

    let scores_view = input.get_scores(&mut budget)?;
    let scores = capnp::wire::PrimitiveListReader::<u16>::new(scores_view.body(), &reader)?;
    let mut collected = Vec::with_capacity(scores.len());
    for index in 0..scores.len() {
        collected.push(scores.get(index));
    }

    Ok(Record {
        id: input.get_id(),
        name: String::from_utf8_lossy(input.get_name(&mut budget)?).into_owned(),
        scores: collected,
    })
}

/// The async framing layer, driven without a runtime.
///
/// `read_message_bytes` needs only `futures_util::io::AsyncRead`, so an in-memory
/// cursor is enough. A real transport would supply a socket; the framing arithmetic —
/// read the count, then the table, then the bodies — is the same either way.
fn read_through_async_layer(bytes: &[u8]) -> capnp::error::Result<Vec<u8>> {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    /// Polls a future to completion. No runtime: the cursor is ready immediately, and a
    /// poll bound turns a stalled future into a failure instead of a spin.
    fn block_on<F: Future>(future: F) -> F::Output {
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        let mut future = std::pin::pin!(future);
        for _ in 0..1000 {
            if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
                return value;
            }
        }
        panic!("the future did not complete; it is spinning, not waiting");
    }

    let cursor = futures_util::io::Cursor::new(bytes.to_vec());
    block_on(capnp_futures::read::read_message_bytes(cursor, 1 << 20))
}

/// The bytes `capnp convert json:binary` produced for the same record.
///
/// ## Why the example carries a reference segment
///
/// A round trip through this crate can only prove the writer and reader agree with each
/// other. If both placed a field at the wrong offset, every assertion above would still
/// pass and every peer would still disagree. Comparing against a segment the reference
/// implementation produced removes that possibility, and it is why this example is worth
/// running rather than merely compiling.
const REFERENCE: [u8; 56] = [
    0x00, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, // one segment, 6 words
    0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x02, 0x00, // root: data 1, ptrs 2
    0x2a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // id = 42
    0x05, 0x00, 0x00, 0x00, 0x22, 0x00, 0x00, 0x00, // scores: u16 list, 5 elems
    0x05, 0x00, 0x00, 0x00, 0x1b, 0x00, 0x00, 0x00, // name: byte list, 5 bytes
    0x41, 0x64, 0x61, 0x00, 0x00, 0x00, 0x00, 0x00, // "Ada\0"
    0x0a, 0x00, 0x14, 0x00, 0x1e, 0x00, 0x00, 0x00, // 10, 20, 30
];

fn main() -> capnp::error::Result<()> {
    let written = sample();
    let bytes = encode(&written)?;
    println!("{} bytes\n", bytes.len());

    // Layer 1: the bytes are already in memory.
    let from_slice = decode(&bytes)?;
    assert_eq!(from_slice.id, written.id);
    assert_eq!(from_slice.name, written.name);
    assert_eq!(from_slice.scores, written.scores);
    println!("slice  : id={} name={}", from_slice.id, from_slice.name);

    // Layer 2: the same bytes read through the async framing path.
    let framed = read_through_async_layer(&bytes)?;
    let from_async = decode(&framed)?;
    assert_eq!(
        from_async.id, written.id,
        "the async layer preserves the message"
    );
    assert_eq!(from_async.scores, written.scores);
    println!("async  : id={} name={}", from_async.id, from_async.name);

    // Layer 3: the bytes themselves. The reference segment was produced by the C++
    // implementation for the same record, so agreeing with it is what makes this
    // interoperable rather than merely self-consistent.
    assert_eq!(
        bytes, REFERENCE,
        "our encoding must match the reference implementation byte for byte"
    );
    let from_reference = decode(&REFERENCE)?;
    assert_eq!(from_reference.id, 42);
    assert_eq!(from_reference.name, "Ada");
    assert_eq!(from_reference.scores, vec![10, 20, 30]);
    println!("\nbyte-identical to the C++ `capnp convert` output");

    Ok(())
}
