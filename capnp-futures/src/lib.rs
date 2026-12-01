//! Asynchronous message I/O.
//!
//! Skeleton: no streaming futures are implemented yet. The one real piece here is the
//! shape of the async message constructor: because messages are immutable and `Sync`,
//! a read future can hold `&[u8]` across `await` points and still be `Send`.
//!
//! The design intent is to never hold a non-`Send` guard across `.await`, which the
//! safe, immutable message model makes easy — unlike upstream, which has to reason
//! about `Cell`-based traversal state.

#![forbid(unsafe_code)]

use std::future::Future;

/// Reads one message from an in-memory buffer.
///
/// The async analogue of `capnp::serialize::read_message_from_flat_slice`. It is
/// deliberately trivial for now: it exists so the future type, and its `Send`-ness,
/// can be asserted from day one rather than discovered late.
///
/// Returned as `impl Future + Send` rather than `async fn` so the `Send` guarantee is
/// part of the public signature instead of an inferred, silently-changeable property.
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
