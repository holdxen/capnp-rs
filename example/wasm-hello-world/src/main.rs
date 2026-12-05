//! Runs a `no_std` wasm module that reads a Cap'n Proto message from linear memory.
//!
//! Ported from upstream `example/wasm-hello-world/src/main.rs`. The protocol between the
//! two sides is:
//!
//! 1. the host writes the message's **segment body** into the wasm module's linear
//!    memory at a byte offset;
//! 2. it calls `add_numbers(ptr, len)`;
//! 3. the module reads the message with `capnp::message::Reader::from_segments` and
//!    returns the sum of `Foo.numbers`.
//!
//! ## Why the segment body, not the serialized frame
//!
//! `message.to_bytes()` includes the segment table. The guest side could parse it with
//! `Reader::new`, but the guest has no heap, and `Reader::new` allocates a `Vec` when a
//! message has more than one segment. `Reader::from_segments` takes segments the caller
//! already arranged and allocates nothing — which is what lets the module run without an
//! allocator at all.
//!
//! ## Why offset 1
//!
//! Writing at linear-memory address 0 is legal in wasm, but a zero address is also what
//! a null pointer looks like. Starting at 1 keeps "the message starts at address 0" out
//! of the range of things this example has to reason about.

use std::error::Error;

use capnp::message::{Budget, Builder};
use wasmer::{Store, Value};

capnp::generated_code!(mod wasm_hello_world_capnp);

/// The module built from `wasm-app/`, embedded so the example is a single executable.
///
/// Building it is a prerequisite:
///
/// ```text
/// cd wasm-app && cargo build --release --target wasm32-unknown-unknown
/// ```
static WASM: &[u8] =
    include_bytes!("../wasm-app/target/wasm32-unknown-unknown/release/wasm_app.wasm");

/// Where the message is written inside the module's memory.
///
/// See the module docs: not zero, so a null pointer is never a valid message address.
const START_BYTE: usize = 1;

fn main() -> Result<(), Box<dyn Error>> {
    let mut store = Store::default();
    let module = wasmer::Module::new(&store, WASM)?;
    let instance = wasmer::Instance::new(&mut store, &module, &wasmer::imports! {})?;

    // Build the message: ten `Int16` values 0..10, whose sum the module must return.
    let mut message = Builder::new_default();
    let mut expected_total: i32 = 0;
    {
        let root = wasm_hello_world_capnp::foo::Builder::new_root(&mut message)?;
        // `init_numbers` hands back the primitive list's body; the element writer takes
        // the already-little-endian bytes, which is the same rule every primitive list
        // write follows.
        let list = root.init_numbers(message.arena_mut(), 10)?;
        for index in 0..10 {
            let value = i16::try_from(index)?;
            root.builder.set_primitive_list_element(
                message.arena_mut(),
                list,
                index,
                &value.to_le_bytes(),
            )?;
            expected_total += i32::from(value);
        }
    }

    // The number of *used* words, so the copy below does not carry the arena's unused
    // capacity into the module.
    let words = message.size_in_words();
    let bytes = message.to_bytes()?;
    // `size_in_words` counts the table, and a one-segment message's table is one word.
    let table_words = 1;
    let body = bytes
        .get(table_words * capnp::BYTES_PER_WORD..)
        .ok_or("the message has no body")?;
    debug_assert_eq!(body.len(), (words - table_words) * capnp::BYTES_PER_WORD);

    // Copy the body into the module's memory and call it.
    let memory = instance.exports.get_memory("memory")?;
    let needed = START_BYTE + body.len();
    let available = memory.view(&store).size().bytes().0;
    if available < needed {
        return Err(format!("the module's memory holds {available} bytes, need {needed}").into());
    }
    memory.view(&store).write(START_BYTE as u64, body)?;

    let add_numbers = instance.exports.get_function("add_numbers")?;
    let results = add_numbers.call(
        &mut store,
        &[
            Value::I32(i32::try_from(START_BYTE)?),
            Value::I32(i32::try_from(body.len())?),
        ],
    )?;

    let actual_total = match results.as_ref() {
        [Value::I32(value)] => *value,
        other => return Err(format!("add_numbers returned {other:?}").into()),
    };
    assert_eq!(
        actual_total, expected_total,
        "the module sums the message it was given"
    );
    println!("success! the module returned {actual_total}");
    Ok(())
}

/// Keeps the generated reader type reachable, so a change that stops emitting it fails
/// this example rather than a test elsewhere.
#[allow(dead_code)]
fn read_back(bytes: &[u8]) -> capnp::error::Result<i32> {
    let reader = capnp::message::Reader::new(bytes)?;
    let mut budget = Budget::new(1 << 20);
    let root = wasm_hello_world_capnp::foo::Reader::read(&reader, &mut budget)?;
    // The generated getter returns the untyped `PrimitiveList`; the schema says
    // `Int16`, so each element's two bytes are decoded at that width.
    let list = root.get_numbers(&mut budget)?;
    let mut total = 0;
    for index in 0..list.len() {
        let bytes = list.element_bytes(index)?;
        let raw: [u8; 2] = bytes
            .try_into()
            .map_err(|_| capnp::error::Error::NotAList)?;
        total += i32::from(i16::from_le_bytes(raw));
    }
    Ok(total)
}
