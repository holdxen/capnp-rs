//! Fills an address book with random people and prints it.
//!
//! Ported from upstream `example/fill_random_values/fill_addressbook.rs`. The upstream
//! version builds the root through `message.init_root::<...>()` and hands the builder to
//! the filler as a `dynamic_value::Builder`; here the root comes from the generated
//! `new_root`, and the dynamic view is
//! [`capnp::schema::DynamicStructBuilder::new`].

use capnp::message::{Budget, Builder};
use capnp::schema::DynamicStructBuilder;
use fill_random_values::Filler;

capnp::generated_code!(mod addressbook_capnp);

fn main() -> capnp::error::Result<()> {
    let mut message = Builder::new_default();
    let root = addressbook_capnp::address_book::Builder::new_root(&mut message)?;

    // The generated builder holds the same `StructBuilder` the dynamic layer takes, and
    // the schema table is the one the generator emitted — so the filler reads the exact
    // field layout the accessors use.
    let dynamic = DynamicStructBuilder::new(
        root.builder,
        &addressbook_capnp::address_book::ADDRESS_BOOK_SCHEMA,
    );
    let mut filler = Filler::new(rand::rng(), 10);
    // `Builder` dereferences to `Arena`, so the message *is* the arena a write takes.
    // That is the same rule the generated setters follow (`message.arena_mut()`).
    filler.fill(&mut message, dynamic)?;

    // Print it back through the *wire*, not through the builder: a field written to the
    // wrong slot would still look right in a builder-shaped view.
    let bytes = message.to_bytes()?;
    let reader = capnp::message::Reader::new(&bytes)?;
    let mut budget = Budget::new(1 << 20);
    let book = addressbook_capnp::address_book::Reader::read(&reader, &mut budget)?;
    let people = book.get_people(&mut budget)?;
    println!("{} people", people.len());
    for index in 0..people.len() {
        let person = people.get(index, &mut budget)?;
        println!(
            "  {} <{}> ({} phones)",
            String::from_utf8_lossy(person.get_name(&mut budget)?),
            String::from_utf8_lossy(person.get_email(&mut budget)?),
            person.get_phones(&mut budget)?.len()
        );
    }
    Ok(())
}
