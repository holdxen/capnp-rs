# addressbook_send example

Moves a message across a thread boundary, and reads it on the far side.

```sh
cargo run
```

Prints the first person's id, which the child thread read out of the message it was sent.

## What the port changed

Upstream needs a `TypedReader<Builder<HeapAllocator>, Owned>` wrapper because its
`Builder` and generated readers hold raw pointers and a borrowed arena: neither is
`Send`, so a parsed message cannot cross a thread boundary without a `'static` owner type.

Here the problem does not exist, so the example is smaller instead of larger:

* `capnp::message::Reader` borrows immutable bytes and has no interior mutability — the
  traversal budget is the caller's — so it is `Send + Sync` by auto traits, and so is
  every generated reader built from it;
* the writer owns its segments, so any `Vec<u8>` of message bytes can be sent.

The transfer is therefore "send the bytes, parse on arrival". That is one copy, the same
one upstream's owning `TypedReader` pays, with no wrapper type to learn.

## What the assertions check

The id read in the child thread must be `123`. A message that arrived corrupted, or a
reader that resolved the wrong slot, produces a different number rather than an error
the example would have to notice some other way.
