//! Builds an address book, serializes it, and reads it back through generated types.
//!
//! ## What this demonstrates
//!
//! Every shape a schema can have and a generator must handle is here: a struct list, a
//! struct nested inside another struct, an enum addressed by its schema name, and a union
//! with `Void` arms. The reads at the end assert each of them, so a generated accessor
//! that lands on the wrong slot fails the run rather than merely printing something odd.
//!
//! ## Why nothing here is hand-written offsets
//!
//! `build.rs` runs the `capnp` compiler and `generated_code!` imports the output, so the
//! layout comes from the schema. That is the division the generator enforces: the schema
//! owns the wire shape, and the program only knows about people, phones and employment.

use capnp::message::{Budget, Builder, Reader};

// One macro call replaces the `#[allow(...)]` list every generated module would
// otherwise need at every call site.
capnp::generated_code!(mod addressbook_capnp);

use addressbook_capnp::{address_book, person};

/// One person, in the shape the program wants rather than the shape the wire has.
struct Person {
    id: u32,
    name: String,
    email: String,
    phones: Vec<(String, PhoneKind)>,
    employment: Employment,
}

/// The enum values this program uses, named locally so the code reads as the application
/// it is; the generated enum is translated at the boundary.
#[derive(Debug, PartialEq, Eq)]
enum PhoneKind {
    Mobile,
    Home,
    Work,
}

#[derive(Debug, PartialEq, Eq)]
enum Employment {
    Employer(String),
    School(String),
    SelfEmployed,
}

fn people() -> Vec<Person> {
    vec![
        Person {
            id: 0,
            name: "Alice".to_string(),
            email: "alice@example.com".to_string(),
            phones: vec![
                ("555-1212".to_string(), PhoneKind::Mobile),
                ("555-3434".to_string(), PhoneKind::Work),
            ],
            employment: Employment::Employer("Acme".to_string()),
        },
        Person {
            id: 1,
            name: "Bob".to_string(),
            email: "bob@example.com".to_string(),
            phones: vec![("555-5656".to_string(), PhoneKind::Home)],
            // A `Void` union arm: selecting it is the whole write.
            employment: Employment::SelfEmployed,
        },
        Person {
            id: 2,
            name: "Carol".to_string(),
            email: "carol@example.com".to_string(),
            phones: Vec::new(),
            employment: Employment::School("State U".to_string()),
        },
    ]
}

fn main() -> capnp::error::Result<()> {
    let people = people();
    let bytes = write_book(&people)?;

    // The bytes are all that crosses a boundary in a real application; the reads below
    // start from them, not from the builder.
    println!("{} bytes\n", bytes.len());
    let read_back = read_book(&bytes)?;

    // Every accessor is checked against what was written. A generated getter that
    // resolved the wrong pointer slot or the wrong group level would fail here.
    assert_eq!(read_back.len(), people.len(), "every person survived");
    for (index, (read, wrote)) in read_back.iter().zip(&people).enumerate() {
        assert_eq!(read.id, wrote.id, "person {index}: id");
        assert_eq!(read.name, wrote.name, "person {index}: name");
        assert_eq!(read.email, wrote.email, "person {index}: email");
        assert_eq!(read.phones, wrote.phones, "person {index}: phones");
        assert_eq!(
            read.employment, wrote.employment,
            "person {index}: employment"
        );
        print_person(read);
    }

    // The bytes are the standard binary format, which is what a cross-language reader
    // relies on. Canonical form is a stronger property (one segment, no padding), used
    // when two messages must be compared byte for byte; `Builder::to_bytes` does not
    // promise it, so it is not asserted here.
    Ok(())
}

/// Serializes the book into the standard message format.
fn write_book(people: &[Person]) -> capnp::error::Result<Vec<u8>> {
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(1, 1)?;
    let book = address_book::Builder { builder: root };

    // A struct list: `init_people` allocates every element and hands back a builder for
    // each, so no index arithmetic happens here.
    let people_builders = book.init_people(builder.arena_mut(), people.len())?;
    for (person_builder, person) in people_builders.iter().zip(people) {
        person_builder.set_id(builder.arena_mut(), person.id)?;
        person_builder.set_name(builder.arena_mut(), &person.name)?;
        person_builder.set_email(builder.arena_mut(), &person.email)?;

        // A nested list inside a list element.
        let phone_builders =
            person_builder.init_phones(builder.arena_mut(), person.phones.len())?;
        for (phone_builder, (number, kind)) in phone_builders.iter().zip(&person.phones) {
            phone_builder.set_number(builder.arena_mut(), number)?;
            phone_builder.set_type(
                builder.arena_mut(),
                match kind {
                    PhoneKind::Mobile => person::phone_number::r#type::Type::Mobile,
                    PhoneKind::Home => person::phone_number::r#type::Type::Home,
                    PhoneKind::Work => person::phone_number::r#type::Type::Work,
                },
            )?;
        }

        // The union: selecting a member is what writes it, and a `Void` member has a
        // setter that takes `()`.
        let employment = person_builder.reborrow_employment();
        match &person.employment {
            Employment::Employer(name) => employment.set_employer(builder.arena_mut(), name)?,
            Employment::School(name) => employment.set_school(builder.arena_mut(), name)?,
            // A `Void` arm has no setter of its own — selecting it *is* the write.
            Employment::SelfEmployed => employment.set_which(
                builder.arena_mut(),
                person::employment::EmploymentWhich::SelfEmployed,
            )?,
        }
    }
    builder.to_bytes()
}

/// Reads the book back through the generated readers.
fn read_book(bytes: &[u8]) -> capnp::error::Result<Vec<Person>> {
    let reader = Reader::new(bytes)?;
    // The budget is the caller's, not the message's: that is what lets a reader be
    // `Send + Sync` without a lock. A per-traversal allowance is all a read needs.
    let mut budget = Budget::new(1 << 20);
    let root = reader.root(&mut budget)?;
    let book = address_book::Reader { reader: root };
    let people = book.get_people(&mut budget)?;

    let mut out = Vec::with_capacity(people.len());
    for index in 0..people.len() {
        let person = people.get(index, &mut budget)?;

        let phones = person.get_phones(&mut budget)?;
        let mut numbers = Vec::with_capacity(phones.len());
        for phone_index in 0..phones.len() {
            let phone = phones.get(phone_index, &mut budget)?;
            let kind = match phone.get_type() {
                Some(person::phone_number::r#type::Type::Mobile) => PhoneKind::Mobile,
                Some(person::phone_number::r#type::Type::Home) => PhoneKind::Home,
                Some(person::phone_number::r#type::Type::Work) => PhoneKind::Work,
                // A code this build does not know: the reader reports it rather than
                // panicking, so an application decides what an unknown value means.
                None => PhoneKind::Mobile,
            };
            numbers.push((
                String::from_utf8_lossy(phone.get_number(&mut budget)?).into_owned(),
                kind,
            ));
        }

        use person::employment::EmploymentWhich;
        let employment = person.get_employment();
        let employment = match employment.which() {
            Some(EmploymentWhich::Employer) => {
                let name = employment.get_employer(&mut budget)?;
                Employment::Employer(String::from_utf8_lossy(name).into_owned())
            }
            Some(EmploymentWhich::School) => {
                let name = employment.get_school(&mut budget)?;
                Employment::School(String::from_utf8_lossy(name).into_owned())
            }
            // `unemployed` and `selfEmployed` are both `Void`; this program treats
            // "no employer" and "explicitly self-employed" the same way.
            Some(EmploymentWhich::SelfEmployed | EmploymentWhich::Unemployed) | None => {
                Employment::SelfEmployed
            }
        };

        out.push(Person {
            id: person.get_id(),
            name: String::from_utf8_lossy(person.get_name(&mut budget)?).into_owned(),
            email: String::from_utf8_lossy(person.get_email(&mut budget)?).into_owned(),
            phones: numbers,
            employment,
        });
    }
    Ok(out)
}

fn print_person(person: &Person) {
    let employment = match &person.employment {
        Employment::Employer(name) => format!("works at {name}"),
        Employment::School(name) => format!("studies at {name}"),
        Employment::SelfEmployed => "self-employed".to_string(),
    };
    println!(
        "  #{} {} <{}> — {} — {} phone(s)",
        person.id,
        person.name,
        person.email,
        employment,
        person.phones.len()
    );
}
