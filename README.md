# capnp-rs

A from-scratch rewrite of [capnproto-rust](https://github.com/capnproto/capnproto-rust)
with a stricter safety contract than upstream.

**What it can and cannot do right now:** [`STATUS.md`](STATUS.md) is the one-page answer
— capabilities, deliberate exclusions with the evidence behind each, known limits, and
how to verify every claim. `PLAN.md` holds the design history.

## Why rewrite

Upstream `capnp` is fast and battle-tested, but its read and write paths are built on
raw pointers: `capnp/src/private/layout.rs` alone contains ~122 `unsafe` constructs out
of ~173 in the whole crate, and every reader handle stores `*const u8` / `*const
WirePointer`. That has three consequences this project wants to remove:

1. **Reader handles are neither `Send` nor `Sync`.** `StructReader`, `PointerReader`,
   `any_pointer::Reader`, and all generated `foo::Reader` types contain raw pointers
   plus `&dyn ReaderArena` (whose `Sync`-ness is erased) plus `Box<dyn ClientHook>`
   in the capability table. No feature flag can fix this — only `unsafe impl`s can,
   and upstream does not add them for handles.
2. **`message::Reader` is `!Sync` by default** because the traversal limit is a
   `Cell<usize>`. Upstream's `sync_reader` feature swaps in an `AtomicUsize` to regain
   `Sync`, paying relaxed atomics on every pointer follow.
3. **Sharing a message across threads** therefore either needs atomics
   (`sync_reader`) or is impossible (handles).

   This rewrite has neither problem, so there is **no `sync_reader` feature here**:
   the traversal budget is an explicit `&mut Budget` argument rather than `Cell` state,
   which makes `Sync` structural instead of something a feature has to buy. An earlier
   version of this crate declared an empty feature of that name for symmetry with
   upstream; it was removed because a feature that changes nothing is a claim that
   something was verified when it was not.

This rewrite targets **100% safe Rust**, **no locks or atomics in the message
layer** (`capnp`, `capnpc`, `capnp-futures`), and `Send + Sync` reader types.
`capnp-rpc` is the one deliberate exception: shared capabilities are
reference-counted handles, so it uses `Arc` plus `Mutex`/atomics (decision D8).
`unsafe` is rejected by a workspace lint; locks and atomics are rejected in
`capnp/src` by the CI `safety-contract` job, so the hottest crate cannot regress
silently.

## Design contract

```toml
[workspace.lints.rust]
unsafe_code = "forbid"
```

* No raw pointers, no transmutes, no pointer arithmetic anywhere.
* No `Mutex`/`RwLock` and no atomics in `capnp`, `capnpc`, or `capnp-futures`.
  `capnp-rpc` may use them; see [Where the locks live](#where-the-locks-live).
* Message locations are **indexes** — `(segment_id, word_index)` — never addresses.
* The traversal budget is a plain `usize` **owned by the caller**, passed as
  `&mut Budget`. It is never stored in the message, so `Reader` has zero interior
  mutability and is `Send + Sync` via auto traits.

The last point is the crux for the message layer. Both upstream variants keep the
traversal limit inside the shared object, which forces either `!Sync` or an atomic.
Moving it out is what makes lock-free + atomic-free + `Sync` possible simultaneously
for reads.

### Where the locks live

The no-lock rule is a statement about the hot path, not about every crate:

| crate | locks / atomics | why |
|---|---|---|
| `capnp` | none in our code | reading or writing a field is the hot path |
| `capnpc` | none | build-time tool, no concurrency |
| `capnp-futures` | none in our code | async I/O has no shared state to guard (D7) |
| `capnp-rpc` | **yes** | capabilities are `Arc`-shared handles; `std::sync::Mutex` guards the question/answer/export tables, the outbound queue and the pending-reply map, plus one `AtomicU64` in the task table |

"No in our code" means exactly that: dependencies such as `Arc` and channels
synchronize internally, which no crate can avoid. What the rule forbids is *our*
critical sections in the message layer.

RPC critical sections are pure in-memory map/vector updates and never hold a guard
across an `.await`; that rule is what justifies `std::sync::Mutex` over
`tokio::sync::Mutex` (PLAN.md §11.10.1). The constraint is that none of this
machinery may leak downward into `capnp`, where a field read always takes no lock.

### The cost

`Budget::new(n)` is per-traversal, so `n` threads can each consume a full budget
(total reads scale with thread count). If per-message DoS accounting matters, share one
budget behind a caller-side synchronisation strategy — the library itself will not
impose one.

## Crates

| crate | role | status |
|---|---|---|
| `capnp` | runtime: message parsing, struct/text field reads | skeleton — segment table + scalar reads work |
| `capnpc` | schema codegen from `build.rs` | skeleton — API shape only |
| `capnp-futures` | async message I/O | skeleton |
| `capnp-rpc` | level 1 RPC | skeleton — see note below |

### Known hard constraints (decided up front, not discovered later)

* **Multi-byte primitive lists lose zero-copy `as_slice`.** `&[u8] -> &[T]` requires
  asserting alignment, which safe Rust cannot express. Decode element-wise or expose
  `&[u8]`.
* **Builders need a different arena shape.** Handles are `Copy` indexes over the
  message's segments, and every write takes the arena as `&mut`; the consequence is
  that `&'a mut [u8]` views into a message being written (`text::Builder::as_bytes_mut`)
  cannot be returned from safe code. Bytes are passed in instead
  (`StructBuilder::write_text_bytes`), which keeps the writer `unsafe`-free.
* **The RPC layer cannot be lock-free and `Send`.** Capabilities are shared
  reference-counted handles; upstream uses `Rc<RefCell<_>>` and `spawn_local`,
  accepting `!Send`. The alternative is `Arc` + synchronisation. **Resolved:** this
  rewrite picked `Arc` + `std::sync::Mutex`, keeping `capnp-rpc` thread-safe at the
  cost of locks confined to that crate (D8, and the table above).

## Benchmark found during prototyping

A 200-line `forbid(unsafe_code)` prototype decoding a real message (built by the
upstream `capnp` crate) matched field-for-field, and read three scalar fields at
**1.04x** the cost of upstream's unsafe path over 500k iterations with `black_box`.
Bounds-checked slicing is nearly free; the safety win is not a performance trade.

## Getting started

```sh
cargo check --workspace
cargo test --workspace
```

Code generation still requires the C++ `capnp` executable, because `capnpc` obtains a
`CodeGeneratorRequest` from it:

```sh
brew install capnp          # macOS
apt-get install capnproto   # Debian/Ubuntu
```

## Examples

`example/` mirrors upstream's layout, ported to this runtime's API. Each is its own
workspace root because each runs a `build.rs` that needs the `capnp` compiler — so
`cargo test --workspace` at the top level does not depend on it.

| example | shows | run |
|---|---|---|
| `addressbook` | packed read/write over stdin/stdout, generated types, every schema shape | `cargo run -- write \| cargo run -- read` |
| `addressbook_send` | a message crossing a thread boundary | `cargo run` |
| `fill_random_values` | the reflection layer: random data driven by schema **annotations**, plus `Type::Enum` | `cargo run --bin fill_addressbook` |
| `wasm-hello-world` | a `no_std`, no-allocator wasm module reading a message from linear memory | build `wasm-app`, then `cargo run` |

The ports are not find-and-replace: this runtime's builder hands out `Copy` index handles
that take `&mut Arena` explicitly, readers take the caller's `&mut Budget`, and roots come
from a schema-derived `new_root`. Each example's README names the differences and why.

## License

MIT, matching upstream.
