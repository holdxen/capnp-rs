# addressbook example

A Rust port of the C++ sample, and of upstream `capnproto-rust/example/addressbook`.

```sh
cargo run -- write | cargo run -- read
```

`write` builds a two-person book and emits it **packed** on stdout; `read` decodes stdin
and prints it. The pipe between the two processes is the point: nothing but bytes crosses
it.

## What the port changed

The schema is upstream's, unchanged. The program is not a find-and-replace, because this
runtime's builder and reader shapes differ:

| upstream | here | why |
|---|---|---|
| `message.init_root::<address_book::Builder>()` | `address_book::Builder::new_root(&mut message)` | the root's sizes come from the schema, not from two magic numbers at the call site |
| `people.reborrow().get(0)` | `people[0]` | `init_people` returns a `Vec` of element builders, so indexing is real |
| `alice.set_id(123)` | `alice.set_id(message.arena_mut(), 123)` | every write takes the arena, which is what keeps the writer free of interior mutability and `unsafe` |
| `message_reader.get_root::<…>()?` | `address_book::Reader::read(&reader, &mut budget)?` | the traversal budget belongs to the caller, so a reader can be `Send + Sync` |

## Why a read takes a `&mut Budget`

The budget bounds how much work one traversal may do. It is passed in rather than stored
in the message, which is the single design decision that lets reader handles be `Send +
Sync` without a lock or an atomic. See the crate docs.

## Running requirements

Build-time: the `capnp` executable (`brew install capnp` / `apt-get install capnproto`).
This crate is its own workspace root, so `cargo test --workspace` in the repository does
not require the compiler to be installed.
