# wasm-hello-world example

Passes a Cap'n Proto message to a `no_std` wasm module and reads the answer back.

```sh
cd wasm-app && cargo build --release --target wasm32-unknown-unknown
cd .. && cargo run
```

The host builds a `Foo { numbers :List(Int16) }` message with ten elements, copies the
message's **segment body** into the module's linear memory, and calls `add_numbers`. The
module reads it with `capnp::message::Reader::from_segments` and returns the sum. The host
asserts the returned sum equals the one it wrote.

## What the port changed

Upstream's guest crate needs `#![feature(core_intrinsics, alloc_error_handler)]` and a
hand-written `GlobalAlloc` that fails every allocation, so a nightly-only feature proves
the read path allocates nothing. This port needs none of that:

* the guest crate declares no allocator at all — a `no_std` crate without `extern crate
  alloc` cannot allocate, so "does it allocate" is a link-time question;
* `capnp`'s read path takes `&[u8]`, `&mut Budget` and returns borrows, so it needs no
  `alloc` feature;
* there is no `unsafe` in the example's logic. The one genuinely unsafe operation is
  turning `(ptr, len)` into a slice, and it happens once, in `host_bytes`, with its
  precondition written down.

## Why the segment body, not the serialized frame

`message.to_bytes()` includes the segment table. The guest could parse that with
`Reader::new`, but a multi-segment message makes `Reader::new` allocate a `Vec` — and the
guest has no allocator. `Reader::from_segments` takes segments the caller already
arranged and allocates nothing, which is what lets the module run without a heap.

The host writes at offset 1 rather than 0 so that a null pointer is never a valid message
address.
