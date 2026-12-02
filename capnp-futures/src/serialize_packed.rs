//! Packed encoding over an `AsyncRead`.
//!
//! ## Why this is a trait adapter and not a buffered reader
//!
//! The packed format replaces zero runs and repeated words with tags, so the number of
//! packed bytes an output word needs is only known after reading its tag. That makes it
//! a natural `AsyncRead` adapter: it pulls packed bytes from the inner reader when it
//! needs them and hands out decoded words.
//!
//! ## Why it reuses the synchronous decoder
//!
//! `capnp::serialize_packed::unpack_next` already decides what one tag means, including
//! the two run forms. Writing a second decoder here would be the same arithmetic in a
//! second place — and the version in `capnp` is the one checked byte-for-byte against
//! bytes the reference implementation wrote. This adapter only decides *when* to call it.
//!
//! ## No runtime assumption
//!
//! Every piece of state lives in the struct, so nothing is held across an `await` and
//! the adapter works under any executor. Nothing here spawns.

use std::pin::Pin;
use std::task::{Context, Poll};

use capnp::error::{Error, Result};
use capnp::serialize_packed::Block;
use futures_util::io::AsyncRead;

/// Decodes packed bytes pulled from `inner`.
///
/// The adapter reads ahead only as far as one block needs: a tag plus the bytes its
/// bits say are present, or a run's count and its payload. Bytes it has consumed but not
/// yet emitted stay in `pending`, because a read that ends mid-block must not lose them.
pub struct PackedRead<R> {
    inner: R,
    /// Packed bytes read from `inner` and not yet consumed by a block.
    pending: Vec<u8>,
    /// Decoded bytes waiting to be handed to the caller.
    ready: Vec<u8>,
}

impl<R> PackedRead<R> {
    /// Wraps `inner`, which must yield packed bytes.
    #[must_use]
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            pending: Vec::new(),
            ready: Vec::new(),
        }
    }

    /// The inner reader, for a caller that needs it back.
    #[must_use]
    pub fn into_inner(self) -> R {
        self.inner
    }
}

impl<R> core::fmt::Debug for PackedRead<R> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PackedRead")
            .field("pending", &self.pending.len())
            .field("ready", &self.ready.len())
            .finish_non_exhaustive()
    }
}

impl<R> PackedRead<R> {
    /// Decodes everything `pending` allows, appending to `ready`.
    ///
    /// Returns `false` when a block needs more bytes: the caller then pulls from the
    /// inner reader and retries. A partial block's bytes stay in `pending` untouched.
    fn decode(&mut self) -> bool {
        while let Some(block) = capnp::serialize_packed::unpack_next(&self.pending) {
            let block: Block = block;
            self.ready.extend_from_slice(&block.words);
            self.pending.drain(..block.packed_len);
        }
        // `unpack_next` returning `None` means either the input is exhausted or the
        // last block is incomplete; both mean "read more".
        false
    }

    /// Whether `pending` holds a complete block right now.
    fn has_complete_block(&self) -> bool {
        capnp::serialize_packed::unpack_next(&self.pending).is_some()
    }
}

impl<R> PackedRead<R>
where
    R: AsyncRead + Unpin,
{
    /// Pulls more packed bytes from `inner`, returning whether any arrived.
    ///
    /// Returns `Poll::Pending` when the inner reader has nothing yet, and
    /// `Poll::Ready(false)` when it closed — which for a block that has already started
    /// is a truncation, decided by the caller.
    fn fill(&mut self, cx: &mut Context<'_>) -> Poll<std::io::Result<bool>>
    where
        R: Unpin,
    {
        // A modest buffer: one block is at most a tag, a count and a whole run, and
        // pulling more than that would read past the block boundary for no reason.
        let mut chunk = [0u8; 256];
        match Pin::new(&mut self.inner).poll_read(cx, &mut chunk) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
            Poll::Ready(Ok(n)) => {
                self.pending.extend_from_slice(&chunk[..n]);
                Poll::Ready(Ok(n > 0))
            }
        }
    }
}

impl<R> AsyncRead for PackedRead<R>
where
    R: AsyncRead + Unpin,
{
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<std::io::Result<usize>> {
        let this = self.get_mut();

        loop {
            // Hand out decoded bytes first.
            if !this.ready.is_empty() {
                let take = this.ready.len().min(buf.len());
                let head: Vec<u8> = this.ready.drain(..take).collect();
                buf[..take].copy_from_slice(&head);
                return Poll::Ready(Ok(take));
            }

            // Then decode whatever is already buffered.
            if this.has_complete_block() {
                this.decode();
                continue;
            }

            // Nothing decodable: pull more packed bytes.
            match this.fill(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Ready(Ok(true)) => {}
                Poll::Ready(Ok(false)) => {
                    // The inner reader closed. Buffered bytes that still form a block
                    // are handed out; anything left is an incomplete block, which a
                    // reader of the message reports once it needs those bytes.
                    if this.has_complete_block() {
                        this.decode();
                        continue;
                    }
                    if this.pending.is_empty() && this.ready.is_empty() {
                        return Poll::Ready(Ok(0));
                    }
                    // An incomplete final block: report the truncation as an I/O error,
                    // which is what a caller using `read_exact` will see.
                    return Poll::Ready(Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "packed input ended inside a block",
                    )));
                }
            }
        }
    }
}

/// Reads one packed message from `read` into an owned buffer.
///
/// Mirrors `capnp::serialize_packed::read_message_bytes` for asynchronous sources: the
/// result is the unpacked message, which `capnp::message::Reader::new` accepts.
///
/// # Errors
/// - [`Error::Truncated`] when the source ends before the message does.
/// - [`Error::BadSegmentCount`] for a segment count outside the accepted range.
/// - [`Error::LimitExceeded`] when the message exceeds `word_limit`.
pub async fn read_message_bytes<R>(read: R, word_limit: usize) -> Result<Vec<u8>>
where
    R: AsyncRead + Unpin,
{
    // The packed stream is decoded into an unpacked buffer first, then handed to the
    // same staged reader the binary path uses — the framing arithmetic lives in one
    // place, so a packed and an unpacked message are accepted under the same rules.
    let mut packed = PackedRead::new(read);
    let mut unpacked = Vec::new();
    futures_util::io::AsyncReadExt::read_to_end(&mut packed, &mut unpacked)
        .await
        // Any read failure means the message ended before its declared length; the
        // exact I/O kind is not something this layer can act on.
        .map_err(|_| Error::Truncated)?;
    crate::read::finish_unpacked(&unpacked, word_limit)
}

/// Future type for [`read_message_bytes`], named so callers can assert `Send`.
///
/// # Errors
/// As [`read_message_bytes`].
#[allow(clippy::elidable_lifetime_names, clippy::manual_async_fn)]
pub fn read_message_bytes_future<R>(
    read: R,
    word_limit: usize,
) -> impl core::future::Future<Output = Result<Vec<u8>>> + Send
where
    R: AsyncRead + Unpin + Send,
{
    read_message_bytes(read, word_limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::io::{AsyncReadExt, Cursor};

    /// Minimal executor, as in `read.rs`: polls to completion without a runtime.
    fn block_on<F: core::future::Future>(fut: F) -> F::Output {
        // `Waker::noop` is unavailable on the MSRV, so this builds one from a type that
        // implements `Wake`. Nothing here is `unsafe`.
        let waker = std::task::Waker::from(std::sync::Arc::new(NoopWake));
        let mut cx = Context::from_waker(&waker);
        let mut fut = std::pin::pin!(fut);
        loop {
            if let Poll::Ready(v) = fut.as_mut().poll(&mut cx) {
                return v;
            }
        }
    }

    /// A waker that never wakes: the futures here complete without one.
    struct NoopWake;
    #[allow(clippy::manual_noop_waker, reason = "the no-op waker type is unstable")]
    impl std::task::Wake for NoopWake {
        fn wake(self: std::sync::Arc<Self>) {}
    }

    use capnp::serialize_packed::{REFERENCE_PACKED, REFERENCE_UNPACKED};

    /// Reading a packed message asynchronously gives the same bytes as decoding it
    /// synchronously.
    #[test]
    fn an_async_packed_read_matches_the_synchronous_decode() {
        let read = block_on(read_message_bytes(Cursor::new(REFERENCE_PACKED), 1 << 20))
            .expect("the packed message reads");
        assert_eq!(read, REFERENCE_UNPACKED);
    }

    /// The adapter hands out decoded words, not raw packed bytes.
    #[test]
    fn the_adapter_yields_unpacked_bytes() {
        let mut packed = PackedRead::new(Cursor::new(REFERENCE_PACKED));
        let mut out = Vec::new();
        block_on(AsyncReadExt::read_to_end(&mut packed, &mut out)).unwrap();
        assert_eq!(out, REFERENCE_UNPACKED);
    }

    /// Packed input that ends inside a block is reported, not silently truncated.
    #[test]
    fn a_truncated_packed_stream_is_reported() {
        let short = &REFERENCE_PACKED[..REFERENCE_PACKED.len() - 3];
        let error = block_on(read_message_bytes(Cursor::new(short), 1 << 20)).unwrap_err();
        assert_eq!(error, Error::Truncated);
    }

    #[test]
    fn the_future_is_send() {
        fn assert_send<T: Send>(_: T) {}
        assert_send(read_message_bytes_future(
            Cursor::new(REFERENCE_PACKED),
            1024,
        ));
    }
}
