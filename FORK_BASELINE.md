# Baseline at the fork point

Everything below was measured on the unmodified upstream checkout at `a90767f7`
(`capnp-v0.28.3-2`), so the fork has a "before" to compare against.

- Date: 2026-12-05
- Toolchain: `rustc 1.100.0 (0ef1bc386 2026-11-09)`, `cargo 1.100.0`, stable, aarch64
- Host: macOS (darwin 27.2.0), arm64
- `capnp` schema compiler: 1.5.0 (`/opt/homebrew/bin/capnp`)
- Command: `scripts/check_all.sh <upstream checkout> /tmp/fork-baseline`

## Tests

`cargo test --workspace`, debug and release: **271 passed, 0 failed** each.

| crate | unit | tests dir | doctests |
|---|---|---|---|
| capnp | 53 | 43 | 5 |
| capnpc | 2 | 80 (`capnpc-test`) | 1 |
| capnp-futures | 16 | 6 | 0 |
| capnp-rpc | 22 | 41 (`test.rs` 39, `task_error_handler.rs` 2) | 0 |
| async-byte-channel | 2 | 0 | 0 |

`capnp` alone, by feature set (upstream CI's matrix):

| command | passed | failed |
|---|---|---|
| `cargo test --no-default-features` | 43 | 0 |
| `cargo test --no-default-features --features alloc` | 96 | 0 |
| `cargo test --no-default-features --features std` | 46 | 0 |
| `cargo test --features sync_reader` | 101 | 0 |
| `cargo test --features unaligned` | 101 | 0 |

`./target/debug/addressbook write | ./target/debug/addressbook read`: OK.

## Bootstrap chain

`regenerate-capnp-schema-code.sh` and `regenerate-rpc-schema-code.sh`, run with the
unmodified generator, reproduce the three committed generated files byte for byte,
except two header comment lines (`capnp binary version: 1.1.0` -> `1.5.0`,
`capnpc crate version: 0.28.0-alpha` -> `0.28.3`). The generated code is the same.

## Benchmark

`./target/release/run_all_benchmarks target/release/benchmark`, default iteration
counts, **one run**. Times are wall-clock seconds for the whole case.

| case | mode | compression | scratch | seconds |
|---|---|---|---|---|
| carsales (10000) | object | none | reuse | 0.66 |
| carsales | object | none | no-reuse | 0.13 |
| carsales | bytes | none | reuse | 0.16 |
| carsales | bytes | none | no-reuse | 0.15 |
| carsales | bytes | packed | reuse | 0.22 |
| carsales | bytes | packed | no-reuse | 0.25 |
| carsales | pipe | none | reuse | 0.22 |
| carsales | pipe | none | no-reuse | 0.23 |
| carsales | pipe | packed | reuse | 0.32 |
| carsales | pipe | packed | no-reuse | 0.34 |
| catrank (1000) | object | none | no-reuse | 0.24 |
| catrank | bytes | none | no-reuse | 0.26 |
| catrank | bytes | packed | no-reuse | 0.35 |
| catrank | pipe | none | no-reuse | 0.30 |
| catrank | pipe | packed | no-reuse | 0.38 |
| eval (200000) | object | none | no-reuse | 0.32 |
| eval | bytes | none | no-reuse | 0.36 |
| eval | bytes | packed | no-reuse | 0.54 |
| eval | pipe | none | no-reuse | 1.60 |
| eval | pipe | packed | no-reuse | 1.79 |

These are single short runs and move by tens of percent between runs. They show the
relative weight of the cases, not a number to hold the fork to. Before and after a
phase, the two binaries are run interleaved, several times, and compared on the median.
