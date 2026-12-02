//! Asynchronous message I/O over a stream.
//!
//! Reading is staged: a message's segment table has variable length, so the reader
//! first learns the segment count, then parses the table, then reads the bodies. All
//! state held across `await` is plain owned data, which is what keeps the returned
//! futures `Send`.

#![forbid(unsafe_code)]

pub mod read;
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
