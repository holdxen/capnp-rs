# Fork notes

This repository is a fork of [capnproto-rust](https://github.com/capnproto/capnproto-rust)
with one goal: **the same API, implemented without `unsafe`.**

- Fork point: upstream `a90767f7` (`capnp-v0.28.3-2`). Branch `main` is the fork's line;
  `master` is never written to. Remote `upstream` is GitHub, remote `reference` is a
  pristine checkout of the fork point.
- Crate names and versions are upstream's (`capnp` 0.28.3, `capnpc` 0.28.3,
  `capnp-futures` 0.28.0, `capnp-rpc` 0.28.1).
- The plan, with the reasoning behind every decision, is `FORK_PLAN.md` (kept alongside
  the source repository, not in this tree). This file records what the fork *is*:
  the contract it keeps, the ways it differs from upstream, and how that is checked.

## How the fork is checked

`scripts/check_all.sh [SRC_DIR] [OUT_DIR]` runs upstream CI's commands in one go:
debug and release builds and tests for the whole workspace, the `capnp` feature
combinations, the addressbook example, and the benchmark. Each step writes
`OUT_DIR/<step>.log`; `OUT_DIR/summary.txt` has one line per step.
Baseline numbers for the fork point are in `FORK_BASELINE.md`.

## Phase 1: no `unsafe` (in progress)

Segments are bytes. Readers hold `&[u8]`, builders reach memory through `&mut [u8]`.
Nothing in the crate casts, transmutes, or does pointer arithmetic.

### Internal representation

| piece | upstream | this fork |
|---|---|---|
| `ReaderArena::get_segment` | `(*const u8, u32)` | `Result<&[u8]>` |
| `ReaderArena::contains_interval` | bounds check + read limit, raw pointer interval | gone; bounds are slice accesses, the read limit is charged by `can_read()` |
| `PointerReader` | `*const WirePointer` | `&'a [u8]`: the segment from the pointer's word to its end (empty = null handle) |
| `StructReader` | `data: *const u8`, `pointers: *const WirePointer` | `data`, `pointers`: segment suffixes starting at each section |
| `ListReader` | `ptr: *const u8` | `list`: segment suffix starting at the first element |
| `PointerBuilder` | `*mut WirePointer` | `word: u32`, the pointer's word index in `segment_id` |
| `StructBuilder` | two raw pointers | `data`, `pointers`: word indices |
| `ListBuilder` | `ptr: *mut u8` | `list: u32`, word index of the first element |
| `WirePointer` | `#[repr(C)]` in place | a `Copy` value of two `u32`, decoded from and encoded to 8 bytes |
| builders' `&self` writers (`set_data_field`, `set_bool_field`, `as_raw_bytes`) | interior mutability through raw pointers | `&mut self` |
| `ReadLimiter` | `Cell<usize>`, or atomics under `sync_reader` | `Cell<usize>` (phase 1); becomes `&mut Budget` in phase 2 |

A builder handle owns `&'a mut dyn BuilderArena`, exactly as upstream, and fetches a
segment slice with `get_segment_mut(segment_id)` each time it touches memory. Handles
are consumed when they hand out another handle or a slice, so a slice returned for `'a`
never coexists with a usable arena reference.

### Deviations from upstream in phase 1

| id | upstream | fork | why |
|---|---|---|---|
| B1 | `unsafe trait Allocator`: `allocate_segment` returns `(NonNull<u8>, u32)`, `deallocate_segment` takes the pointer back | safe trait: `allocate_segment(min) -> &mut [u8]`, `segment(id) -> &[u8]`, `segment_mut(id) -> &mut [u8]`, `deallocate_segment(id, words_used)` | no raw pointers in a public trait |
| B2 | `ScratchSpaceHeapAllocator<'a>` and `SingleSegmentAllocator<'a>` hold `&'a mut [u8]` | unchanged | the allocator *is* the segment store, so nothing self-referential is needed. (The plan expected these to change; they do not.) |
| B3 | `primitive_list::Reader/Builder<T>::as_slice` for every element type that is byte-compatible | only for `u8`; other types get an elementwise API, and `i8` loses the method too | with `Word` as bytes there is no safe way to view arbitrary elements without alignment guarantees; generated code never calls it for other types |
| B4 | `Word::words_to_bytes`, `words_to_bytes_mut` | removed; `Word` is `[u8; 8]`, use `as_flattened()` / `as_flattened_mut()` | those functions are `unsafe` views |
| A5 | features `sync_reader`, `unaligned` | removed | segments are bytes: no alignment requirement, and the read limit leaves the arena in phase 2 |
| C2 | generated constants are `[capnp::Word; N]` | `[u8; N]` | see B4 |
| C1 | generated union `init_*` take `self` | `mut self` when the initter writes the discriminant (or zeroes group fields) | those writes go through `self.builder`, which now needs `&mut` |
| C2b | generated default-pointer arguments are `Option<&'a [capnp::Word]>`; the bytes are inlined at the use site | default bytes are a `[u8; N]` constant plus a `GeneratedCodeArena` next to it; the argument is `Option<capnp::private::arena::ReaderArenaRef<'a>>` | see B4 and "pointer defaults" above |
| — | pointer defaults are passed as `Option<&'a [Word]>` | `Option<&'a dyn ReaderArena>` | a default has to be readable without `unsafe`; generated code emits an arena next to the bytes, as it already did for schema nodes |

### Other public API changes forced by the design

| upstream | fork | why |
|---|---|---|
| `pub fn as_slice` on `primitive_list` for all byte-compatible `T` | present only on `Reader/Builder<'_, u8>` (B3) | see B3 |
| `capnp::Word` has `words_to_bytes`/`words_to_bytes_mut`, and `impl Word { .. }` | `pub type Word = [u8; 8]`; use `as_flattened()`/`as_flattened_mut()` (B4) | B4 |
| `CompilerCommand::run` may panic on a misaligned buffer | never checks alignment | the runtime has no alignment requirement (A5) |
| `no_alloc_buffer_segments` rejects misaligned buffers | accepts them | A5 |
| `ErrorKind::MessageNotAlignedBy8BytesBoundary`, `ErrorKind::UnalignedSegment` | removed | A5 |

`ReaderArenaRef<'a>` is an alias for `&'a dyn ReaderArena`; generated code uses the alias
because `dyn` is not a keyword in edition 2015, and the generator must serve all editions.

### What phase 1 is verified by

All of these are in `scripts/check_all.sh` or run alongside it; the differential
tests live in `capnp-diff/`.

| | |
|---|---|
| upstream's tests | `cargo test --workspace` in debug and release: 73 test binaries, 0 failures. The fork adds `capnp/tests/pointer_to_earlier_words.rs` (4 tests) and `capnp-diff/` (6 tests). |
| byte-for-byte agreement | `capnp-diff`: the same logical message written through both runtimes produces identical bytes; each runtime reads the other's bytes and the other's canonical form; canonical forms agree. 200 seeded messages per shape, flat and nested. |
| agreement on garbage | `capnp-diff/tests/malformed.rs`: 500 random segment tables plus random segment contents must parse (or fail) identically in both runtimes, and canonicalize identically when they parse. |
| external reader | `capnp-diff/tests/cpp_interop.rs`: `capnp decode` reads single- and multi-segment fork output; `capnp convert binary:canonical` produces exactly the fork's `canonicalize()` bytes. |
| C++ ↔ Rust RPC | `capnp-rpc/examples/calculator/test_client_and_server.bash`: all 5 cases PASS. |
| no UB | miri, four combinations (default, no default features, and each for `i686-unknown-linux-gnu`), all pass. The 32-bit run caught a real bug: a large pointer offset overflowed a 32-bit `usize`; the fix multiplies with `checked_mul`. |
| MSRV | `cargo +1.87.0 test -p capnp -p capnpc -p capnp-futures -p capnp-rpc` passes. |
| style | `cargo fmt --all --check` clean; `cargo clippy --workspace --all-targets` has no errors and only the three warnings upstream has in test code. |

### Performance (phase 0 baseline vs phase 1)

Interleaved runs of `run_all_benchmarks` on the same machine, best of 3, ratio is
fork / upstream. Read paths are within the plan's 10% target; write-heavy paths are
not, which the plan anticipated as a number to record, not a gate.

| case | ratio |
|---|---|
| catrank (parse-heavy) | 104–109% |
| carsales (build-heavy) | 135–200% |
| eval | 107–140% |

The write cost is dynamic dispatch: every scalar read or write on a builder goes
through `&mut dyn BuilderArena` (the fork cheapened this from two dispatches to one;
`BuilderArena::get_segment` is now on the trait rather than reached through
`as_reader()`), and `Primitive::set` goes through `to_le_bytes` + `copy_from_slice`
instead of a typed store. Removing that would mean reintroducing `unsafe` or making
the arenas generic over a concrete allocator; both are out of scope for phase 1.
Phase 2 replaces the per-read `Cell` with `&mut Budget`, which does not change this
picture.

State at the end of phase 1: `cargo test --workspace` passes in debug and release
(73 test binaries; the fork adds four regression tests for pointers to earlier words
and the six differential tests), the `capnp` feature combinations pass,
`cargo fmt --all --check` and `cargo clippy --workspace --all-targets` are clean apart
from three pre-existing warnings in test code that upstream has too, and all four
crates carry `#![forbid(unsafe_code)]`.

## Phase 2: no `Cell`, an explicit `&mut Budget`

`Cell` had one source left after phase 1: the read limiter. The runtime no longer
keeps a traversal counter anywhere. Calls that follow a pointer take a
`message::Budget`, which is a plain struct (`Option<usize>` plus a nesting limit), so
two threads cannot read through one budget and nothing needs interior mutability.
The limiter module is deleted.

### API

| upstream | fork |
|---|---|
| `Reader::get_root()` | `get_root()` (fresh budget from the reader's options), `get_root_with_budget(&mut Budget)` |
| `Builder::get_root_as_reader()` | same pair, `get_root_as_reader_with_budget` |
| `get_name()` on a pointer field | `get_name(&mut budget)` |
| building a budget | `Budget::default()` is the recommended limit (8 MiB words, nesting depth 64); `new_with_nesting(words, nesting)` when you need different numbers, `new(words)` when only the word limit differs, `unbounded()` for no limit |
| `set_people(value)` copying a struct/list | `set_people(&mut budget, value)` (plan A2) |
| `Builder::set_root(value)` | `set_root(&mut budget, value)`, because a copy reads |
| `Builder::set_root_canonical(value)` | `set_root_canonical(&mut budget, value)` |
| `message::Reader::canonicalize()` | unchanged; it mints its own budget |
| text and data setters | unchanged; they copy bytes, not pointers |
| data-field getters, `has_*`, group getters, `which()` | unchanged; nothing is followed |
| plain `AnyPointer` getters | unchanged; they wrap the pointer word |
| generic (`AnyPointer(T)`) getters | `get_any(&mut budget)`; they read the pointee |
| interfaces | `get_iface()` unchanged; a capability pointer is read in place |

Generated code carries the budget on the same rule: reader getters of text, data,
list and struct fields, generic any-pointer getters, `which()` (when any member reads),
`total_size`, `FromPointerReader`/`FromPointerBuilder`, and copy-type `SetterInput`
implementations. Builder getters of pointer fields take it too, because they may have
to copy a default in; builders of plain `AnyPointer` and of interfaces do not.

Trusted static data reads with an internal unbounded budget and keeps its signature:
generated constants (`constant::Reader::get`), `Introspect` and schema readers
(`schema.rs`), the generator's own reads of the `CodeGeneratorRequest`, `Debug`
implementations, and any-pointer `get_pipelined_cap`. These are compiler output or
already-parsed frames, not attacker-controlled bytes.

### What phase 2 is verified by

| | |
|---|---|
| upstream's tests | `cargo test --workspace`: 74 test binaries, 0 failures at the time (the fork adds `capnp/tests/budget.rs`, 8 tests). The count is 76 binaries after phase 4's added test files; see that phase's table. |
| budget actually limits | `capnp/tests/budget.rs`: an exhausted budget stops every pointer getter, null pointers and data fields still work, and `budget()` mirrors the reader's options. |
| the budget's nesting limit reaches the read path | Found late, during phase 4: `PointerReader::get_root_from_arena` was taking `arena.nesting_limit()` (the reader's options, fixed at 64) instead of `budget.get_nesting_limit()`, so `Budget::nesting_limit` was dead state and the phase-2 test named `nesting_limit_comes_from_the_budget` passed only because it asserted nothing that could fail. The root read now takes the budget's value; `get_root()` is unchanged because `Reader::budget()` mints one from the options. `budget.rs` now asserts that a budget limit of 0 refuses the root read while the options allow 64. |
| no interior mutability | `scripts/safety_contract.sh` (also CI's `safety-contract` job) fails on `Cell`, `RefCell`, `Mutex`, `RwLock` and `Atomic*` in `capnp/src`, and on `Rc` outside `capability.rs`. |
| indifferent wire format | `capnp-diff` unchanged and passing: bytes are the same as phase 1. |
| no UB | miri, four combinations, all pass. |
| MSRV | `cargo +1.87.0 test` for the four main crates passes. |
| C++ interop | `calculator/test_client_and_server.bash` passes, `capnp decode` covered by `capnp-diff`. |

### Performance

Much the same as phase 1: catrank (parse-heavy) 105–110% of upstream, carsales
(build-heavy) 137–197%, eval 110–137%. The budget replaced a `Cell` read-modify-write
with a `&mut` update, which is cheaper, but the dominant cost is still the dynamic
dispatch described under phase 1.

## Phase 3: `capnp-rpc` on `Arc` and locks

`capnp-rpc` used `Rc` and `RefCell` throughout, which pinned a connection to the thread
that created it. Every `Rc` is now an `Arc`, every `RefCell` and `Cell` is a lock
(`capnp-rpc/src/lock.rs`, `Mutex` inside a small wrapper), and the hooks and generated
servers require `Send`/`Sync` where they are shared.

### API

| upstream | fork |
|---|---|
| `capnp::capability::Rc<T>` is `alloc::rc::Rc<T>` | `alloc::sync::Arc<T>`, same name so generated code does not change |
| `ClientHook`, `PipelineHook`, `RequestHook`, `ResponseHook`, `ParamsHook`, `ResultsHook` | `+ Send + Sync` (or `+ Send` where a hook is consumed) |
| `Server` (generated) | requires `Send + Sync`; `from_server` takes `Arc<S>` |
| generated `Server` methods | return `impl Future + Send` |
| generic interface parameters `T` | `Owned + 'static + Send + Sync` |
| `Connection`, `IncomingMessage`, `OutgoingMessage`, `VatNetwork`, `FlowController` | `+ Send` (incoming messages and flow controllers also `Sync`) |
| `Allocator` (capnp) | `+ Send + Sync`: a builder may move between threads |
| `ReaderArena` (capnp) | `+ Sync`: a reader handle holds `&dyn ReaderArena` and must be `Send` |
| `message::Reader<S>` | requires `S: Sync` for the methods that hand out handles |
| `Promise::from_future` | requires `Send`, so a promise can cross threads |
| `TaskSetHandle::add`, `queued::Client::drive`, the four closure-taking entry points | take `Send` bounds |
| `Disconnector::new` | `pub(crate)`; `lock::Lock` and `rpc` are `#[doc(hidden)] pub` so the re-exported `Disconnector` type checks out |

### Deadlocks found and fixed

`RefCell` panics on a second borrow in the same thread, and upstream never hits that
because everything runs on one task. A `Mutex` blocks instead, so the two re-entrant
paths that exist became hard deadlocks; both were found by the new threading tests:

| site | what happened | fix |
|---|---|---|
| `PipelineClient`'s `write_target`/`write_descriptor` | took the pipeline client's lock and then wrote a target, which re-entered the same client | clone the `question_ref` and `ops` under the lock, release it, then write |
| `PromiseClient`'s `write_target`/`write_descriptor` | held the promise client's lock across a recursive `write_target` on the wrapped capability | take a reference to the wrapped capability, release the lock, then recurse |
| `PipelineClient::get_pipelined_cap_move` | matched on the state while holding the guard, and the matching arm built a client that re-borrowed the state | snapshot the branch's data, then build outside the lock |
| `resolve_exported_promise` | held `exports`/`exports_by_cap` guards across the recursive `await` | do the table bookkeeping in a block, then await outside it |

`Client::get_ptr` no longer takes a lock at all: it reports the `Arc` allocation, and the
`Drop` implementations that remove themselves from the downcast map use the same value.

### Locks and ordering

There is one lock type, `lock::Lock<T>`; poisoning is reclaimed rather than propagated
(see the module comment). It takes `Mutex` for everything, including reads: upstream's
shared `RefCell` borrows were rare, and the audit found no place where two reads of the
same cell overlap in time, which is the only case a `RwLock` would help with.

Lock ordering is now checked by the compiler rather than by hand: every RPC future is
required to be `Send`, and a `MutexGuard` is not `Send`, so a guard cannot be held across
an `.await`. Clippy's `await_holding_lock` (denied in CI) is the second line of defense.
The remaining nested-lock cases are all synchronous and were verified by the tests below;
they follow upstream's order.

### What phase 3 is verified by

| | |
|---|---|
| upstream's tests | all 63 RPC tests (39 in `test.rs`, 3 reconnect, 2 disconnector, 2 task-error-handler, plus unit tests) pass unchanged on the same `LocalPool` |
| thread safety of handles | `capnp-rpc/test/threading.rs`: the vats on separate threads; one capability handle cloned onto 4 threads making 32 concurrent calls; promises dropped in flight; a server error surfaced as an error |
| deadline on every threaded test | 30 s, so a deadlock fails the test instead of hanging the suite |
| `Send + Sync` | static assertions in `threading.rs` and `capnp/tests/budget.rs`; the generated clients get them from `Arc` and the `Send`/`Sync` hook bounds |
| no interior mutability | `scripts/safety_contract.sh` and CI fail on `Cell`, `RefCell`, `std::rc` and `Rc::` in both `capnp/src` and `capnp-rpc/src` |
| wire format unchanged | `capnp-diff` still passes, so the byte-level comparison against upstream is unaffected |
| C++ interop | `calculator/test_client_and_server.bash` passes |
| MSRV | 1.87 tests pass |
| no warnings | `cargo fmt --all --check` clean, clippy only has the two pre-existing test warnings |

### Performance

Within noise of phase 2: catrank 98–115%, carsales 137–191%, eval 104–138% of upstream.
The locks cost a little on the RPC paths, but the RPC round-trip numbers are dominated
by the same dynamic dispatch described under phase 1.

`RpcSystem<VatId>` is `Send` and can be spawned onto any executor. Protocol tasks still
run on whatever single task drives the system, exactly as upstream: parallel server
methods on a thread pool remain out of scope (see the plan, §11).

Phase 4 is wrap-up. Its notes follow.

## Phase 4: the tests from `capnp-rs`

`capnp-rs` had 126 tests in 15 files plus two standalone `#![no_std]` consumer crates
(`no_alloc`, `nostd`) that upstream does not have. The rule for this phase was that a
test moves only if it checks a property upstream lacks *and* can be written against
upstream's API; the inventory and the verdict for every file are in
`scripts/migration_list.md`. Two kinds cannot move at all, and are dropped:

* **Orphans.** Upstream has no `OrphanBuilder`/`Orphanage` at all — one stale comment
  in `layout.rs`, no API. Porting the orphan tests would mean inventing API upstream
  does not have, which is the opposite of what this fork is for.
* **`codegen_shape.rs`.** It pins `capnp-rs`'s own design (raw `StructReader` handles).
  The fork's generated shape is upstream's, which every generated-code test compiling
  already checks.

What did move:

| file | where | what it adds |
|---|---|---|
| `foreign_layout.rs` | `capnp/src/private/layout_test.rs` | C++-written wire layouts read at the raw `PointerReader` layer, where upstream also keeps layout tests. The reference bytes were regenerated with `capnp convert json:binary` rather than copied, and two claims inherited from `capnp-rs` turned out false against them: a group adds **no** wire level, and an empty row is a **zero-word list pointer**, not null. |
| `malicious.rs` (4 gaps) | `capnp/tests/malformed_input.rs` | the 512-segment limit, a segment table promising more data than follows, text whose length runs past its segment, and a far pointer landing on the last valid word (legal, resolves to an empty object). |
| `multi_segment.rs` | `capnpc/test/multi_segment.rs` | far-pointer writes with the slot word asserted (`kind == Far`, segment id, landing pad, element count), a whole-message copy into a one-word first segment, and cross-segment upgrade. Upstream forces multi-segment messages but never checks the pointers. |
| `list_types.rs` (4 gaps) | `capnpc/test/list_edge_cases.rs` | unknown enumerant reported as `NotInSchema(code)`, a two-byte list refused as text, `try_get` vs panicking `get` past the end, and the nesting limit stopping a nested list. |
| `no_alloc/` | `capnp/tests/no_alloc/` | A `#![no_std]` consumer with neither `std` nor `alloc`: the read path has to work for a caller whose only resource is a byte slice. It keeps its own `[workspace]` in `Cargo.toml` — as a workspace member, Cargo's feature unification would enable `std` through another member and the heap-free path would stop being compiled at all. |
| `nostd/` | `capnp/tests/nostd/` | A `#![no_std + alloc]` consumer: message round trip, packed round trip, and a dynamic (schema-driven) read. It is a workspace member because its dependency is `alloc`-only, so no `std` can leak in. |
| `send_sync.rs` | `capnp/tests/send_sync.rs` | `Send + Sync` for message and generated struct readers, and one message read from eight threads through eight separate budgets. (`Budget` is itself `Send + Sync` by auto traits — it is a plain `Option<usize>` and `i32` — but every read takes `&mut Budget`, so two threads cannot share one.) Upstream asserts none of this. |

### A real defect found while porting

The `list_edge_cases` nesting test failed at first for a reason that was not the test's:
`PointerReader::get_root_from_arena` took the nesting limit from the **arena**
(`ReaderOptions`, fixed at 64) instead of from the budget. `Budget::nesting_limit` was
therefore dead state on every `get_root_with_budget` path from phase 2 until this
phase, and `capnp/tests/budget.rs`'s `nesting_limit_comes_from_the_budget` — written in
phase 2 — passed only because it asserted nothing that could fail. The root read now
takes `budget.get_nesting_limit()`; `get_root()` is unchanged because `Reader::budget()`
mints a budget from the options. The budget test now asserts that a limit of 0 refuses
the root read while the options allow 64. `FORK.md`'s phase 2 table has the corrected
line.

### What phase 4 is verified by

| | |
|---|---|
| upstream's tests | `cargo test --workspace`: 319 tests in 78 binaries, 0 failures (294 before this phase; the new code adds 6 foreign-layout unit tests, 4 malformed-input, 3 send/sync, 4 multi-segment, 5 list edge cases and 3 `no_std + alloc` tests = 25), plus 1 more in the standalone `no_alloc` crate |
| the whole check suite | `scripts/check_all.sh` run against the fork itself: 12 of 12 steps pass, including all three `--no-default-features` combinations, the standalone `no_alloc` crate, and the release build and tests |
| no `unsafe`, no locks | `scripts/safety_contract.sh` still passes; the new code is ordinary safe Rust |
| no UB | miri on `capnp`, `capnpc-test` and `capnp-nostd-test` (where the new tests live): default features, `--no-default-features`, and `--target i686-unknown-linux-gnu`, all pass |
| wire format unchanged | `capnp-diff` still passes: the nesting fix reads the same bytes, it only decides on which limit to enforce |
| C++ interop | `calculator/test_client_and_server.bash`: 5 of 5 PASS |
| MSRV | `cargo +1.87.0 test` for the four main crates passes |
| no new warnings | `cargo fmt --all --check` clean; clippy has only upstream's pre-existing test warnings |

### Migrating code from upstream 0.28.3

This is the checklist from the plan (§2), with the shape each change takes in real
code. Everything else — the wire format, the generated module names, the RPC
protocol — is unchanged, so a port is mechanical rather than a redesign.

**Readers (A1).** Every getter that follows a pointer takes a budget; data-field
getters, `has_*`, group getters and plain `AnyPointer` getters do not.

```rust
// upstream
let name = root.get_name()?;
let people = root.get_people()?;

// fork
// One budget, shared by every read below. `Budget::default()` is the limit we
// recommend: 8 MiB of words and a nesting depth of 64. Use `new_with_nesting`
// when you need different numbers, and `unbounded()` only when you have no
// reason to limit at all.
let mut budget = message::Budget::default();
let name = root.get_name(&mut budget)?;
let people = root.get_people(&mut budget)?;
```

`Reader::get_root()` and `Builder::get_root_as_reader()` keep their signatures: they
mint a budget from the reader's options. Use `get_root_with_budget` / 
`get_root_as_reader_with_budget` when several reads should count against one limit.

**Copying setters (A2).** A setter that traverses the source message is a read, so it
takes the budget first. Text and data setters are unchanged — they copy bytes, not
pointers.

```rust
// upstream
root.set_people(people_reader)?;

// fork
root.set_people(&mut budget, people_reader)?;
```

**Pointer-element lists (A4).** `Text` and `Data` lists have to index rather than
iterate, because `Iterator::next(&mut self)` cannot receive a budget. Struct,
primitive, enum and bool lists keep `iter()`.

```rust
// upstream
for name in names.iter() { /* ... */ }

// fork
for i in 0..names.len() {
    let name = names.get(i, &mut budget)?;
    /* ... */
}
```

**Features (A5).** `sync_reader` and `unaligned` are gone. `sync_reader` was replaced
by the explicit budget; segments are plain byte slices, so there is no alignment
requirement to opt out of. Remove both from any `Cargo.toml`.

**Allocators (B1, B2).** `Allocator::allocate_segment` returns an owned,
already-zeroed `&mut [u8]` instead of a `(NonNull<u8>, u32)`. The two allocators
that borrow the caller's memory (`ScratchSpaceHeapAllocator`,
`SingleSegmentAllocator`) keep their `&'a mut [u8]` constructor signatures — what
changes is that `unsafe impl Allocator` becomes `impl Allocator`, and the
8-byte-alignment panic is gone (segments are plain byte slices now).

**Views removed (B3, B4).** `primitive_list::Reader::<u8/i8>::as_slice()` remains (a
`&[u8]` is already bytes). The wider `as_slice()` and the free functions
`Word::words_to_bytes` / `words_to_bytes_mut` are gone: turning `[Word]` into bytes
needed an alignment assertion, which safe Rust cannot make. Use
`slice.as_flattened()` / `as_flattened_mut()` instead.

**Generated code (C1–C3).** The generated modules keep their names and field layout;
only the signatures above change. Constants are byte arrays rather than `[Word; N]`,
and a generated `Server` is `Send + Sync` with `Arc<Self>` and `+ Send` futures, so
an RPC server can be shared across threads. Code that wrote
`static X: [capnp::Word; N]` by hand has to switch to bytes.

### What is not done

The `capnp-rs` repository has an archive notice at the top of its `README.md`. The
GitHub-side archive, and the push of either repository, have not been done: nothing in
either repository has been committed or pushed in this work.

