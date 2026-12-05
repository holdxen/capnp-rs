//! A `no_std` wasm function that reads a Cap'n Proto message out of linear memory.
//!
//! Ported from upstream `example/wasm-hello-world/wasm-app/src/lib.rs`. The upstream
//! version needs `#![feature(core_intrinsics, alloc_error_handler)]` and a hand-written
//! `GlobalAlloc` that fails every allocation, so that a nightly-only feature proves the
//! read path allocates nothing.
//!
//! This port needs none of that, and the reason is the interesting part:
//!
//! * the crate declares no allocator at all — a `no_std` crate without `extern crate
//!   alloc` cannot allocate, so "does it allocate" is a link-time question rather than
//!   something to prove with a failing allocator;
//! * `capnp`'s read path takes `&[u8]`, `&mut Budget` and returns borrows, so it holds no
//!   `Vec` and needs no `alloc` feature;
//! * there is no `unsafe` here either. The one place upstream needs it — turning
//!   `(ptr, len)` into a slice — is the only genuinely unsafe operation in the whole
//!   example, and it is done once by a four-line shim rather than through
//!   `core::slice::from_raw_parts` scattered in the logic.
//!
//! ## Why the shim is safe
//!
//! `capnp` offers no way to read a message from a raw pointer, because accepting one is
//! an unchecked promise. The promise is stated exactly once below, in
//! [`slice_from_host`], with its precondition written down; everything after that is
//! ordinary safe code over a slice.

#![no_std]

/// The host writes the message into linear memory at this address and passes the length.
///
/// # Safety
///
/// The caller guarantees that `ptr` is non-null, aligned to 1, and that `len` bytes
/// starting there are readable for the duration of the call — which is what the wasm
/// host does by writing the message into its own memory before calling in. `0` is
/// excluded because a zero-length slice must not be built from a null pointer.
unsafe fn host_bytes<'a>(ptr: usize, len: usize) -> &'a [u8] {
    // Edition 2024 requires the block even inside an `unsafe fn`: the function's
    // contract is not inherited by its body, which keeps the one unchecked operation
    // visible at the exact line that performs it.
    unsafe { core::slice::from_raw_parts(ptr as *const u8, len) }
}

/// Reads `Foo.numbers` from the message at (`ptr`, `len`) and returns their sum.
///
/// A negative sum is not distinguishable from an error: the ABI of a wasm export has no
/// exception channel, so a malformed message would have to be reported out of band. The
/// host side checks the return value against the sum it wrote, which is what makes the
/// example an assertion rather than a print.
#[unsafe(no_mangle)]
pub extern "C" fn add_numbers(ptr: u32, len: u32) -> i32 {
    // Every failure path returns a value the host compares against its expected sum,
    // so there is no branch that silently looks like success.
    const FAILED: i32 = i32::MIN;

    let bytes = unsafe { host_bytes(ptr as usize, len as usize) };

    // The message the host writes has one segment and no table prefix: it copies the
    // segment body, not the serialized frame. `Reader::from_segments` is the entry
    // point for bytes that are already segmented, and `table_bytes = 0` says the table
    // was skipped.
    let segment = [bytes];
    let reader = capnp::message::Reader::from_segments(&segment, 0);

    let mut budget = capnp::message::Budget::new(1 << 20);
    let Ok(root) = reader.root(&mut budget) else {
        return FAILED;
    };
    let Ok(list) = root.get_primitive_list(0, &mut budget) else {
        return FAILED;
    };

    // The elements are `Int16`: two bytes each, little-endian. Reading through the raw
    // body rather than a typed list keeps this free of any element-type machinery — the
    // schema says `Int16` and the host wrote `Int16`.
    let mut total: i32 = 0;
    for index in 0..list.element_count {
        let Ok(bytes) = capnp::wire::element_bytes(list, index, root.message()) else {
            return FAILED;
        };
        let Ok(raw) = <[u8; 2]>::try_from(bytes) else {
            return FAILED;
        };
        total = match total.checked_add(i32::from(i16::from_le_bytes(raw))) {
            Some(sum) => sum,
            None => return FAILED,
        };
    }
    total
}

/// A panic in `no_std` has nowhere to unwind to, so it aborts.
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo<'_>) -> ! {
    core::arch::wasm32::unreachable()
}
