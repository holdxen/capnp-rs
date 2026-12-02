# addressbook

A complete serialization round trip: one schema with nested structs, an enum, a list, and
a union; generated readers and builders; and the bytes written and read back.

```sh
cargo run
```

The schema and the program are both the point:

* `addressbook.capnp` uses every shape the generator has to handle — a struct list, a
  nested struct inside another struct, an enum accessed by code, and a union with
  `Void` arms. If any of those were generated wrong, the assertions in `main.rs` would
  fail rather than the output merely looking odd.
* `build.rs` compiles the schema and `main.rs` imports the result with one
  `capnp::generated_code!` call. No offset, pointer slot or field layout is written by
  hand anywhere in the example.

This needs the `capnp` executable at build time. That is why it lives in its own
workspace: `cargo test --workspace` in the parent does not require the compiler to be
installed.
