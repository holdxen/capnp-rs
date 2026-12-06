# capnp-rs test migration list (Phase 4-1)

capnp-rs has 15 test files / 126 tests. This file records which are upstream-absent,
which are upstream-covered, and which cannot be ported because they depend on API the
fork deliberately does not have. It is a working note, not a published document.

| capnp-rs file | Verdict | Reason |
|---|---|---|
| `send_sync.rs` | **ported 3 of 6 to `capnp/tests/send_sync.rs`** | Cross-thread reading is the fork's core promise; upstream asserts no `Send`/`Sync` anywhere. The `Cursor`/`Handle` tests are of capnp-rs-only types, not the fork. |
| `foreign_layout.rs` | **ported to `capnp/src/private/layout_test.rs`** | Read at the raw `PointerReader` layer, where upstream also keeps layout tests (`layout_test.rs`); the bytes were regenerated with `capnp convert json:binary` rather than copied. Two inherited claims turned out to be false against the reference bytes: a group adds **no** wire level (its fields sit in the parent's sections), and an empty row is a **zero-word list pointer**, not null. Both tests now pin what the bytes show. |
| `malicious.rs` | **ported the 4 gaps to `capnp/tests/malformed_input.rs`** | The other 11 cases are already separate upstream/fork files (`check_offset_overflow.rs`, `far_pointer_oob.rs`, ...). Gaps: segment-count limit 512, segments exceeding data, text length OOB, far landing exactly at segment end. |
| `multi_segment.rs` | **ported the wire assertions to `capnpc/test/multi_segment.rs`** | Upstream uses `first_segment_words` in upgrade tests but never asserts the slot is a far pointer or reads back a forced multi-segment write. Orphan cases are not portable (see below). |
| `list_types.rs` | **ported the 4 gaps to `capnpc/test/list_edge_cases.rs`** | text/data/any-pointer/list-list round trips are upstream-covered by `test_lists`/`test_complex_list`. Gaps: unknown enumerant, wrong list type, out-of-range element, nesting limit on nested lists. |
| `lists.rs` | **skip** | Upstream-covered; its budget/nesting assertions are covered better by `capnp/tests/budget.rs`. |
| `bool_defaults.rs` | **skip** | Upstream's `test_defaults` exercises the masked encoding for every width through generated setters. |
| `any_pointer.rs`, `dynamic.rs`, `read.rs`, `roundtrip.rs` | **skip** | Upstream-covered (dynamic.rs, test_any_pointer, serialize unit tests, capnpc tests). |
| `orphan.rs` + 1 test in `multi_segment.rs` | **cannot port** | Upstream has no `OrphanBuilder`/`Orphanage` API at all (one stale comment in `layout.rs`). Porting would mean inventing API upstream lacks, which is the opposite of the fork's goal. |
| `codegen_shape.rs` | **cannot port** | It is a spec for capnp-rs's own design (raw `StructReader` handles). The fork's generated shape is upstream's, pinned by every generated-code test compiling and by `FORK.md`'s deviation table. |
| `support.rs` | **not ported** | The ports above either use the writer or carry reference words inline in the test that needs them, so there is no shared module to copy. |
| `no_alloc/` | **ported to `capnp/tests/no_alloc/`** | A `#![no_std]` consumer crate with neither `std` nor `alloc`: proves the read path needs no heap. It keeps its own `[workspace]` in `Cargo.toml`, because as a workspace member Cargo's feature unification would enable `std` through another member and the test would stop testing anything. |
| `nostd/` | **ported to `capnp/tests/nostd/`** | A `#![no_std + alloc]` consumer crate: message round trip, packed round trip, and a dynamic (schema-driven) read. It is a workspace member (its dependency is `alloc`-only, so no `std` can leak in), which is why the plain `cargo test` covers it. |
