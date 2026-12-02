//! Asynchronous message I/O over a stream.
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

#[cfg(test)]
mod tests {
    use super::read_message;

    #[test]
    fn read_future_is_send() {
        fn assert_send<T: Send>(_: T) {}
        let bytes: &'static [u8] = &[];
        assert_send(read_message(bytes));
    }
}
