#! /bin/sh
# The grep-based half of CI's safety-contract job. `unsafe` is already a
# compile-time guarantee (`#![forbid(unsafe_code)]` in all four crates); this
# catches what the compiler cannot, and tightens as the phases land.
#
# Line comments are stripped, so documentation mentions do not count.
set -eu
cd "$(dirname "$0")/.."

fail=0
scan() {
    pattern="$1"
    crate="$2"
    hits=$(grep -rn --include='*.rs' -E "$pattern" "$crate/src" 2>/dev/null |
        grep -vE ':[0-9]+: *//' || true)
    if [ -n "$hits" ]; then
        echo "'$pattern' found in $crate/src"
        echo "$hits"
        fail=1
    fi
}

for pattern in '\bunsafe \{' '\bunsafe fn' '\bAtomic[A-Za-z]'; do
    scan "$pattern" capnp
done

# Phase 2 removed the last `Cell` (the read limiter, now an explicit `&mut Budget`).
# `Rc` in `capability.rs` is the alias generated RPC code names its server handles by;
# phase 3 replaces it with `Arc`.
for pattern in '\bCell<' '\bRefCell' '\bMutex\b' '\bRwLock\b'; do
    scan "$pattern" capnp
done
# Phase 3 finished the `Arc` migration: `capability::Rc` is an alias for `Arc`, and
# no crate keeps an `Rc`, a `RefCell` or a `Cell` any more.
for pattern in '\bCell<' '\bRefCell' 'std::rc' '\bRc::'; do
    scan "$pattern" capnp
    scan "$pattern" capnp-rpc
done

exit $fail
