# capnp

Runtime library for Cap'n Proto messages, written in 100% safe Rust with no locks
and no atomics.

The traversal budget is owned by the caller (`&mut Budget`), so `message::Reader`
and its struct handles are `Send + Sync` through auto traits.

```rust
use capnp::message::Budget;

let bytes: &[u8] = /* a serialized message */ ;
let reader = capnp::message::Reader::new(bytes)?;
let mut budget = Budget::new(1024);
let root = reader.root(&mut budget)?;
let id = root.get_u32(0);
# Ok::<(), capnp::error::Error>(())
```
