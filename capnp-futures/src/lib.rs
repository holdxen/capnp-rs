//! Asynchronous message I/O over a stream.
//!
//! ## Where to start
//!
//! Reading a message from a source that is not already in memory, without a runtime:
//!
//! ```
//! use std::future::Future;
//! use std::task::{Context, Poll, Waker};
//!
//! // Any executor will do; this one polls in place, which is enough for a cursor.
//! fn block_on<F: Future>(future: F) -> F::Output {
//!     let waker = Waker::noop();
//!     let mut cx = Context::from_waker(waker);
//!     let mut future = std::pin::pin!(future);
//!     // Bounded: a future that never completes would otherwise spin here forever with
//!     // no output, which is what the crate's own test executor guards against.
//!     for _ in 0..1000 {
//!         if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
//!             return value;
//!         }
//!     }
//!     panic!("the future did not complete");
//! }
//!
//! // One segment of one word: the smallest well-formed message.
//! let mut bytes = vec![0u8; 2 * capnp::BYTES_PER_WORD];
//! bytes[4..8].copy_from_slice(&1u32.to_le_bytes());
//! let source = futures_util::io::Cursor::new(bytes);
//! let owned = block_on(capnp_futures::read::read_message_bytes(source, 1024))?;
//! assert_eq!(owned.len(), 2 * capnp::BYTES_PER_WORD);
//! # Ok::<(), capnp::error::Error>(())
//! ```
//!
//! For packed bytes, put [`serialize_packed::PackedRead`] around the source instead; it
//! is itself an `AsyncRead`, so the call above is unchanged.
//!
//! ## The staging rule
//!
//! Reading is staged: a message's segment table has variable length, so the reader
//! first learns the segment count, then parses the table, then reads the bodies. All
//! state held across `await` is plain owned data, which is what keeps the returned
//! futures `Send`.
//!
//! ## What this is for, and what it is not
//!
//! These are `AsyncRead`/`AsyncWrite` primitives with **no runtime assumption**: they
//! work under any executor, and none of them spawns or needs a reactor. That is why
//! this crate exists next to `capnp-rpc` rather than being replaced by it — an
//! embedded or `no_std`-ion deployment has no tokio.
//!
//! What they do *not* do is manage a connection. `read_message_bytes` reads exactly one
//! message from the front of a stream, which is the right shape for "one message
//! arrives, read it". A protocol connection needs more than that:
//!
//! * several frames may arrive in one read, and the excess must be kept for the next
//!   frame — `capnp-rpc`'s transport holds that remainder in `pending`;
//! * reading and writing have to make progress at the same time, or a call whose answer
//!   it is waiting for can never be sent.
//!
//! So the layering is: framing arithmetic here, connection policy in `capnp-rpc`. A
//! caller that just needs to move messages over a stream uses these; a caller that
//! needs capabilities and calls uses the transport.

#![forbid(unsafe_code)]

pub mod read;
pub mod serialize_packed;
pub mod write_queue;

use std::future::Future;

/// Reads one message from an in-memory buffer.
///
/// The async analogue of `capnp::serialize::read_message_from_flat_slice`. It is
/// deliberately trivial for now: it exists so the future type, and its `Send`-ness,
/// can be asserted from day one rather than discovered late.
///
/// Returned as `impl Future + Send` rather than `async fn` so the `Send` guarantee is
/// part of the public signature instead of an inferred, silently-changeable property.
///
/// # Errors
/// The future resolves to whatever [`capnp::message::Reader::new`] returns:
/// [`capnp::error::Error::Truncated`] or [`capnp::error::Error::BadSegmentCount`].
#[allow(clippy::elidable_lifetime_names, clippy::manual_async_fn)]
pub fn read_message<'a>(
    bytes: &'a [u8],
) -> impl Future<Output = capnp::error::Result<capnp::message::Reader<'a>>> + Send + 'a {
    async move { capnp::message::Reader::new(bytes) }
}

/// A test executor that polls a future to completion, with a bounded number of polls.
///
/// ## Why the bound exists
///
/// The futures in this crate's tests complete without a waker — every source is an
/// in-memory cursor that is ready immediately. A plain `loop { poll }` works today and
/// would spin *forever* if a regression made one of them return `Pending`: no output, no
/// failure, a test binary burning a core until CI's timeout. A poll counter turns that
/// silent hang into a panic naming the future.
///
/// Three test modules had their own copy of this loop, which is why the guard went into
/// one place.
#[cfg(test)]
mod test_executor {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};

    /// Polls `fut` to completion, panicking if it takes more than `limit` polls.
    ///
    /// `limit` is generous: these futures are ready on the first or second poll, and the
    /// bound is only there to stop an infinite spin.
    pub fn block_on<F: Future>(fut: F) -> F::Output {
        block_on_bounded(fut, 1000)
    }

    pub fn block_on_bounded<F: Future>(fut: F, limit: usize) -> F::Output {
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        let mut fut = std::pin::pin!(fut);
        for _ in 0..limit {
            if let Poll::Ready(value) = fut.as_mut().poll(&mut cx) {
                return value;
            }
        }
        panic!("future did not complete in {limit} polls; it is spinning, not waiting");
    }
}

#[cfg(test)]
mod tests {
    use super::read_message;

    /// The executor's poll bound turns a never-completing future into a failure.
    ///
    /// Without it this test would spin on a core with no output — worse than a hang,
    /// because it does not even block on anything the harness can interrupt.
    #[test]
    fn the_executor_refuses_to_spin_forever() {
        use core::future::Future;
        use core::pin::Pin;
        use core::task::{Context, Poll};

        /// A future that is never ready.
        struct Never;
        impl Future for Never {
            type Output = ();
            fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
                Poll::Pending
            }
        }

        let result = std::panic::catch_unwind(|| crate::test_executor::block_on(Never));
        assert!(result.is_err(), "a future that never completes must panic");
    }

    #[test]
    fn read_future_is_send() {
        fn assert_send<T: Send>(_: T) {}
        let bytes: &'static [u8] = &[];
        assert_send(read_message(bytes));
    }
}
