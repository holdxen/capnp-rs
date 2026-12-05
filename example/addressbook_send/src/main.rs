//! Sending a built message across a thread boundary, ported from upstream
//! `capnproto-rust/example/addressbook_send`.
//!
//! ## Why upstream needs a `TypedReader` and this does not
//!
//! Upstream's `Builder` and generated `Reader` handles hold raw pointers and a
//! borrowed arena, so neither can cross a thread boundary. To move a *parsed* message
//! between threads it defines `TypedReader<Builder<HeapAllocator>, Owned>`, a
//! `'static` handle that owns the message bytes and re-derives readers on demand.
//!
//! Here the problem does not exist:
//!
//! * [`capnp::message::Reader`] borrows immutable bytes and holds no interior
//!   mutability — the traversal budget is the caller's — so it is `Send + Sync` by
//!   auto traits, and so is every generated reader built from it;
//! * the writer owns its segments outright, so *any* `Vec<u8>` of message bytes can be
//!   sent and read on the far side.
//!
//! So the transfer is "send the bytes, parse on arrival". That is one copy, which is
//! what upstream's `TypedReader` pays too when it owns its builder — but here there is
//! no wrapper type to learn, and the reader used on the far side is the ordinary one.
//!
//! The assertions that matter are the same as upstream's: the first person's id
//! arrives intact, and the reader used in the child thread is a plain
//! `address_book::Reader`.

capnp::generated_code!(mod addressbook_capnp);

use std::sync::mpsc;
use std::thread;

use addressbook_capnp::{address_book, person};

/// Builds the book and returns its serialized bytes.
///
/// Bytes, not a handle: a handle borrowed from `message` could not outlive it, and the
/// point of the example is what crosses the boundary.
///
/// # Errors
/// Propagates allocation and serialization errors.
fn build_address_book() -> capnp::error::Result<Vec<u8>> {
    let mut message = capnp::message::Builder::new_default();
    let book = address_book::Builder::new_root(&mut message)?;

    let people = book.init_people(message.arena_mut(), 2)?;

    let alice = people[0];
    alice.set_id(message.arena_mut(), 123)?;
    alice.set_name(message.arena_mut(), "Alice")?;
    alice.set_email(message.arena_mut(), "alice@example.com")?;
    let phones = alice.init_phones(message.arena_mut(), 1)?;
    phones[0].set_number(message.arena_mut(), "555-1212")?;
    phones[0].set_type(
        message.arena_mut(),
        person::phone_number::r#type::Type::Mobile,
    )?;
    alice
        .reborrow_employment()
        .set_school(message.arena_mut(), "MIT")?;

    let bob = people[1];
    bob.set_id(message.arena_mut(), 456)?;
    bob.set_name(message.arena_mut(), "Bob")?;
    bob.set_email(message.arena_mut(), "bob@example.com")?;
    bob.reborrow_employment().set_which(
        message.arena_mut(),
        person::employment::EmploymentWhich::Unemployed,
    )?;

    message.to_bytes()
}

/// Reads the first person's id from message bytes.
///
/// # Errors
/// Propagates parse errors and a traversal failure.
fn first_id(bytes: &[u8]) -> capnp::error::Result<u32> {
    let reader = capnp::message::Reader::new(bytes)?;
    let mut budget = capnp::message::Budget::new(1 << 20);
    let book = address_book::Reader::read(&reader, &mut budget)?;
    let people = book.get_people(&mut budget)?;
    let first = people.get(0, &mut budget)?;
    Ok(first.get_id())
}

fn main() -> capnp::error::Result<()> {
    let bytes = build_address_book()?;

    // Two channels: one carries the message, the other the id that was read from it in
    // the child thread. The types are ordinary ones, which is the whole claim — the
    // buffer is `Vec<u8>` and needs no wrapper to be `Send`.
    let (tx_bytes, rx_bytes) = mpsc::channel::<Vec<u8>>();
    let (tx_id, rx_id) = mpsc::channel::<u32>();

    let child = thread::spawn(move || {
        let bytes = rx_bytes.recv().expect("the message arrives");
        // The reader is built *in this thread* from owned bytes, so nothing borrowed
        // crosses the boundary.
        let id = first_id(&bytes).expect("the message parses");
        tx_id.send(id).expect("the id is received");
    });

    tx_bytes.send(bytes).expect("the message is sent");
    let id = rx_id.recv().expect("the id arrives");
    child.join().expect("the reader thread finishes");

    assert_eq!(id, 123, "the first person's id survived the transfer");
    println!("first person's id: {id}");
    Ok(())
}
