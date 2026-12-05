//! The addressbook example, ported from upstream `capnproto-rust/example/addressbook`.
//!
//! ## What changed from upstream
//!
//! Upstream's `addressbook.rs` calls `message.init_root::<address_book::Builder>()`,
//! `people.reborrow().get(0)` and reads nothing back. Neither the root constructor nor
//! the list accessors kept their upstream shape here, so the port is not a
//! find-and-replace:
//!
//! * the root is [`address_book::Builder::new_root`], whose sizes come from the schema
//!   rather than from two hand-written magic numbers;
//! * every write takes the arena explicitly (`builder.arena_mut()`), which is what
//!   makes the writer `unsafe`-free: no `&mut` view is handed out of a message;
//! * a list is initialized once and its element builders are returned as a `Vec`, so
//!   `get(0)` on a builder is a real `Vec` index rather than a reborrow dance;
//! * every read takes the caller's `&mut Budget`.
//!
//! `cargo run write | cargo run read` is the upstream invocation, and it still works:
//! packed bytes go to stdout and come back on stdin.

capnp::generated_code!(mod addressbook_capnp);

use addressbook_capnp::{address_book, person};

/// Writes a book with two people to stdout, packed.
///
/// # Errors
/// Propagates allocation, write and serialization errors.
fn write_address_book() -> capnp::error::Result<()> {
    let mut message = capnp::message::Builder::new_default();
    let book = address_book::Builder::new_root(&mut message)?;

    let people = book.init_people(message.arena_mut(), 2)?;

    // Alice: two fields, one phone, and the `school` union arm.
    let alice = people[0];
    alice.set_id(message.arena_mut(), 123)?;
    alice.set_name(message.arena_mut(), "Alice")?;
    alice.set_email(message.arena_mut(), "alice@example.com")?;

    let alice_phones = alice.init_phones(message.arena_mut(), 1)?;
    alice_phones[0].set_number(message.arena_mut(), "555-1212")?;
    alice_phones[0].set_type(
        message.arena_mut(),
        person::phone_number::r#type::Type::Mobile,
    )?;
    alice
        .reborrow_employment()
        .set_school(message.arena_mut(), "MIT")?;

    // Bob: two phones, and the `unemployed` arm — a `Void` member, so selecting it *is*
    // the write and there is no value to set.
    let bob = people[1];
    bob.set_id(message.arena_mut(), 456)?;
    bob.set_name(message.arena_mut(), "Bob")?;
    bob.set_email(message.arena_mut(), "bob@example.com")?;

    let bob_phones = bob.init_phones(message.arena_mut(), 2)?;
    bob_phones[0].set_number(message.arena_mut(), "555-4567")?;
    bob_phones[0].set_type(
        message.arena_mut(),
        person::phone_number::r#type::Type::Home,
    )?;
    bob_phones[1].set_number(message.arena_mut(), "555-7654")?;
    bob_phones[1].set_type(
        message.arena_mut(),
        person::phone_number::r#type::Type::Work,
    )?;
    bob.reborrow_employment().set_which(
        message.arena_mut(),
        person::employment::EmploymentWhich::Unemployed,
    )?;

    let bytes = message.to_bytes()?;
    let packed = capnp::serialize_packed::write_message_bytes(&bytes);
    // `capnp::error::Error` has no `Io` variant (it is `Copy` and shared with the
    // heap-free build), so I/O failures are reported as a build failure here.
    std::io::Write::write_all(&mut std::io::stdout(), &packed)
        .map_err(|_| capnp::error::Error::BuildFailed("cannot write to stdout"))?;
    Ok(())
}

/// Reads a packed book from stdin and prints it.
///
/// # Errors
/// Propagates read, unpack and parse errors.
fn print_address_book() -> capnp::error::Result<()> {
    let mut input = Vec::new();
    std::io::Read::read_to_end(&mut std::io::stdin(), &mut input)
        .map_err(|_| capnp::error::Error::BuildFailed("cannot read from stdin"))?;
    // One call for the whole stream: the packed reader decodes a complete message into
    // an owned buffer and trims it to the segment table's declared size.
    let unpacked = capnp::serialize_packed::read_message_bytes(&input, usize::MAX)?;
    let reader = capnp::message::Reader::new(&unpacked)?;
    let mut budget = capnp::message::Budget::new(1 << 20);
    let book = address_book::Reader::read(&reader, &mut budget)?;

    let people = book.get_people(&mut budget)?;
    for index in 0..people.len() {
        let person = people.get(index, &mut budget)?;
        println!(
            "{}: {}",
            String::from_utf8_lossy(person.get_name(&mut budget)?),
            String::from_utf8_lossy(person.get_email(&mut budget)?)
        );

        let phones = person.get_phones(&mut budget)?;
        for phone_index in 0..phones.len() {
            let phone = phones.get(phone_index, &mut budget)?;
            // An unknown code is reported as `None` rather than panicking, so an
            // application decides what a value from a newer writer means.
            let type_name = match phone.get_type() {
                Some(person::phone_number::r#type::Type::Mobile) => "mobile",
                Some(person::phone_number::r#type::Type::Home) => "home",
                Some(person::phone_number::r#type::Type::Work) => "work",
                None => "UNKNOWN",
            };
            println!(
                "  {type_name} phone: {}",
                String::from_utf8_lossy(phone.get_number(&mut budget)?)
            );
        }

        use person::employment::EmploymentWhich;
        match person.get_employment().which() {
            Some(EmploymentWhich::Unemployed) => println!("  unemployed"),
            Some(EmploymentWhich::Employer) => println!(
                "  employer: {}",
                String::from_utf8_lossy(person.get_employment().get_employer(&mut budget)?)
            ),
            Some(EmploymentWhich::School) => println!(
                "  student at: {}",
                String::from_utf8_lossy(person.get_employment().get_school(&mut budget)?)
            ),
            Some(EmploymentWhich::SelfEmployed) => println!("  self-employed"),
            None => {}
        }
    }
    Ok(())
}

fn main() -> capnp::error::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("write") => write_address_book(),
        Some("read") => print_address_book(),
        _ => {
            println!(
                "usage: {} [write | read]",
                args.first().map_or("addressbook", String::as_str)
            );
            Ok(())
        }
    }
}
