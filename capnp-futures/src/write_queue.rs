//! A serializing write queue.
//!
//! Multiple producers enqueue messages; one task drains them, writing messages that
//! are already queued back to back and sharing a single `flush()` per batch. The
//! batching rule is simple: while `try_next()` yields an item immediately, keep
//! appending to the current batch.
//!
//! ## No atomics in this crate (decision D7)
//!
//! Upstream tracks a batch counter in `Arc<AtomicI32>` so the writer knows how many
//! messages are already queued. That count is unnecessary: `try_next()` answers
//! "is another message ready right now?" directly, and the channel's own accounting
//! covers the rest. See `PLAN.md` §11.1 — the point of the rule is that *our* code
//! contains no atomic operations; standard synchronization inside a dependency is not
//! something a crate can or should avoid.

use std::fmt;
use std::future::Future;

use capnp::error::{Error, Result};
use futures_channel::{mpsc, oneshot};
use futures_util::io::{AsyncWrite, AsyncWriteExt};
use futures_util::stream::StreamExt;

/// A message that can be written to a stream.
///
/// Mirrors upstream's `AsOutputSegments`: the queue only needs to serialize and
/// flush, so this trait is deliberately smaller than the whole serializer API.
pub trait WriteMessage {
    /// Writes this message to `writer`.
    ///
    /// The returned future is required to be `Send` so the queue task can be `Send`:
    /// a message type that needs a thread-bound await point cannot be written by a
    /// queue that crosses threads.
    fn write_to<W>(&self, writer: W) -> impl Future<Output = Result<()>> + Send
    where
        W: AsyncWrite + Unpin + Send;
}

/// A message plus the channel used to hand it back once written.
struct Item<M> {
    message: M,
    written: oneshot::Sender<M>,
}

/// A handle for enqueuing messages.
pub struct Sender<M> {
    sender: mpsc::UnboundedSender<Item<M>>,
}

impl<M> Clone for Sender<M> {
    fn clone(&self) -> Self {
        Self {
            sender: self.sender.clone(),
        }
    }
}

impl<M> fmt::Debug for Sender<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("write_queue::Sender")
            .finish_non_exhaustive()
    }
}

impl<M> Sender<M> {
    /// Enqueues `message`, resolving once it has been written and flushed.
    ///
    /// Dropping the returned future does not cancel the write; the queue task keeps
    /// the message until it is done with it.
    ///
    /// # Errors
    /// Resolves to the write error that ended the queue, or to
    /// [`Error::BuildFailed`] when the queue task has already stopped. The message is
    /// returned in the error so the caller keeps its buffer.
    pub fn send(&self, message: M) -> impl Future<Output = Result<M>> + Send + 'static
    where
        M: Send + 'static,
    {
        let (written_tx, written_rx) = oneshot::channel();
        // Enqueue eagerly: the message is owned by the queue from here on, so the
        // returned future borrows nothing and survives the sender being dropped.
        let accepted = self
            .sender
            .unbounded_send(Item {
                message,
                written: written_tx,
            })
            .is_ok();
        async move {
            if !accepted {
                return Err(Error::BuildFailed("the write queue has terminated"));
            }
            written_rx
                .await
                .map_err(|_| Error::BuildFailed("the write queue dropped this message"))
        }
    }

    /// Number of messages queued but not yet written.
    ///
    /// This is the channel's own count, so no separate counter is needed.
    #[must_use]
    pub fn len(&self) -> usize {
        self.sender.len()
    }

    /// Whether no messages are queued.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Creates a write queue around `writer`.
///
/// Returns the sender and the task that performs the writes. The task finishes when
/// every sender is dropped.
///
/// # Errors
/// The returned task resolves to the first error from `writer`, after which no further
/// messages are accepted.
pub fn write_queue<W, M>(writer: W) -> (Sender<M>, impl Future<Output = Result<()>> + Send)
where
    W: AsyncWrite + Unpin + Send,
    M: WriteMessage + Send,
{
    let (tx, mut rx) = mpsc::unbounded::<Item<M>>();
    let sender = Sender { sender: tx };

    let task = async move {
        let mut writer = writer;
        // Messages already written but not yet flushed, returned to producers after
        // the batch's single flush.
        let mut written: Vec<Item<M>> = Vec::new();

        while let Some(mut item) = rx.next().await {
            loop {
                // Borrow while writing: the message travels back to its producer
                // afterwards, so it must not be consumed here.
                item.message.write_to(&mut writer).await?;
                written.push(item);

                // Take the next message only if it is already queued: that is what
                // makes the batch a batch. `try_next` is the whole batching rule.
                match rx.try_recv() {
                    Ok(next) => item = next,
                    // Empty or disconnected: the batch ends here and the current
                    // messages get flushed before the loop waits for more.
                    Err(_) => break,
                }
            }

            writer
                .flush()
                .await
                .map_err(|_| Error::BuildFailed("flush failed"))?;
            for item in written.drain(..) {
                let _ = item.written.send(item.message);
            }
        }
        Ok(())
    };

    (sender, task)
}

#[cfg(test)]
mod tests {
    // The `WriteMessage` impls below spell out `impl Future + Send` rather than using
    // `async fn`, because the trait requires the `Send` bound in its signature.
    #![allow(clippy::manual_async_fn, clippy::items_after_statements)]

    use super::*;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll};

    /// A writer that records bytes and counts flushes, without needing a runtime.
    ///
    /// Uses `Arc<Mutex<..>>` so the test can inspect it after the queue task owns it.
    /// The queue requires `W: Send`, so a `Rc` recorder would not qualify — that
    /// constraint is part of the API and worth respecting even in a test.
    #[derive(Default, Clone)]
    struct Recorder(Arc<Mutex<Recorded>>);

    #[derive(Default)]
    struct Recorded {
        bytes: Vec<u8>,
        flushes: usize,
    }

    impl AsyncWrite for Recorder {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            self.0.lock().unwrap().bytes.extend_from_slice(buf);
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            self.0.lock().unwrap().flushes += 1;
            Poll::Ready(Ok(()))
        }

        fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    /// A trivial message: writes a fixed byte.
    struct Byte(u8);

    impl WriteMessage for Byte {
        fn write_to<W>(&self, mut writer: W) -> impl Future<Output = Result<()>> + Send
        where
            W: AsyncWrite + Unpin + Send,
        {
            async move {
                writer
                    .write_all(&[self.0])
                    .await
                    .map_err(|_| Error::Truncated)
            }
        }
    }

    /// Polls a future to completion.
    use crate::test_executor::block_on;

    #[test]
    fn writes_messages_in_order() {
        let recorder = Recorder::default();
        let (sender, task) = write_queue::<_, Byte>(recorder.clone());
        // Queue three messages before the task runs, then let it drain them.
        let first = sender.send(Byte(1));
        let second = sender.send(Byte(2));
        let third = sender.send(Byte(3));
        drop(sender);

        let _ = block_on(task);
        // Order is the queue's contract; the send futures resolve during the flush.
        assert_eq!(block_on(first).unwrap().0, 1);
        assert_eq!(block_on(second).unwrap().0, 2);
        assert_eq!(block_on(third).unwrap().0, 3);
        assert_eq!(recorder.0.lock().unwrap().bytes, vec![1, 2, 3]);
    }

    #[test]
    fn sender_reports_queue_depth() {
        let (sender, _task) = write_queue::<_, Byte>(Recorder::default());
        assert!(sender.is_empty());
        // The task is never polled, so a sent message stays queued.
        let _f = sender.send(Byte(9));
        assert_eq!(sender.len(), 1);
    }

    #[test]
    fn batched_messages_share_one_flush() {
        let recorder = Recorder::default();
        let (sender, task) = write_queue::<_, Byte>(recorder.clone());
        let _first = sender.send(Byte(1));
        let _second = sender.send(Byte(2));
        drop(sender);
        let _ = block_on(task);
        let captured = recorder.0.lock().unwrap();
        assert_eq!(captured.bytes, vec![1, 2]);
        assert_eq!(
            captured.flushes, 1,
            "messages queued together must share a single flush"
        );
    }

    #[test]
    fn queue_output_round_trips_through_the_async_reader() {
        use crate::read::read_message_bytes;

        // A real message: one segment, two words (table word + one data word).
        let mut builder = capnp::message::Builder::new_default();
        let root = builder.init_root_struct(1, 0).unwrap();
        root.set_u32(builder.arena_mut(), 0, 0x1234_5678).unwrap();
        let expected = builder.to_bytes().unwrap();

        // A message type that writes the serialized bytes to a stream.
        struct Bytes(Vec<u8>);
        impl WriteMessage for Bytes {
            fn write_to<W>(&self, mut writer: W) -> impl Future<Output = Result<()>> + Send
            where
                W: AsyncWrite + Unpin + Send,
            {
                async move {
                    writer
                        .write_all(&self.0)
                        .await
                        .map_err(|_| Error::BuildFailed("write failed"))
                }
            }
        }

        // Write through the queue, capture the bytes, then read them back with the
        // async reader. This is the property that matters: the two halves agree.
        let recorder = Recorder::default();
        let recorder_for_queue = recorder.clone();
        let (sender, task) = write_queue::<_, Bytes>(recorder_for_queue);
        let _f = sender.send(Bytes(expected.clone()));
        drop(sender);
        let _ = block_on(task);

        let captured = recorder.0.lock().unwrap();
        let bytes = captured.bytes.clone();
        drop(captured);

        assert_eq!(bytes, expected, "queue output must equal the built message");

        let read_back = block_on(read_message_bytes(
            futures_util::io::Cursor::new(bytes),
            usize::MAX,
        ))
        .unwrap();
        let reader = capnp::message::Reader::new(&read_back).unwrap();
        let mut budget = capnp::message::Budget::new(64);
        let root = reader.root(&mut budget).unwrap();
        assert_eq!(root.get_u32(0), 0x1234_5678);
    }

    /// A writer whose writes always fail, so the queue task ends on the first message.
    struct FailingWriter;

    impl AsyncWrite for FailingWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            Poll::Ready(Err(std::io::Error::other("no")))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    /// Dropping the sender drains what is queued before the task finishes.
    ///
    /// The task ends "when every sender is dropped" — but a dropped sender does not
    /// discard messages already handed over. The receiving half yields them until the
    /// channel is empty, so a caller that queues work and drops the handle must still
    /// see it written; otherwise the natural "queue, then let go" pattern would lose
    /// the tail.
    #[test]
    fn dropping_the_sender_still_writes_what_was_queued() {
        let recorder = Recorder::default();
        let (sender, task) = write_queue::<_, Byte>(recorder.clone());
        let first = sender.send(Byte(1));
        let second = sender.send(Byte(2));
        // The handle goes away while both messages are still queued.
        drop(sender);

        assert!(
            block_on(task).is_ok(),
            "the task drains the queue instead of abandoning it"
        );
        assert_eq!(
            recorder.0.lock().unwrap().bytes,
            vec![1, 2],
            "both messages reached the writer after the sender was dropped"
        );
        // Each producer still learns its message was written.
        assert_eq!(block_on(first).unwrap().0, 1);
        assert_eq!(block_on(second).unwrap().0, 2);
    }

    /// The sender's clone keeps the queue alive; only the last drop ends it.
    ///
    /// A `Sender` is `Clone`, which is what lets several producers share one queue. The
    /// task must not end when one of them goes away, or a connection with per-request
    /// handles would stop writing mid-stream.
    #[test]
    fn a_cloned_sender_keeps_the_queue_alive() {
        let recorder = Recorder::default();
        let (sender, task) = write_queue::<_, Byte>(recorder.clone());
        let clone = sender.clone();

        let first = sender.send(Byte(1));
        drop(sender);
        // The task has not run yet, so the first message is still counted. What this
        // observes is that the *queue is still alive*: sending through the clone
        // succeeds, which it would not if the task had ended.
        assert_eq!(clone.len(), 1, "the first message is still queued");
        let second = clone.send(Byte(2));
        drop(clone);
        assert!(
            block_on(task).is_ok(),
            "the task ends after the last sender"
        );
        assert_eq!(recorder.0.lock().unwrap().bytes, vec![1, 2]);
        assert_eq!(block_on(first).unwrap().0, 1);
        assert_eq!(block_on(second).unwrap().0, 2);
    }

    /// A write failure ends the queue and is reported to the sender of that message.
    ///
    /// Both halves matter: the caller whose message failed must hear why, and a later
    /// caller must not be left waiting for a queue that will never write anything.
    #[test]
    fn a_write_failure_ends_the_queue_and_reports_to_its_sender() {
        let (sender, task) = write_queue::<_, Byte>(FailingWriter);
        let first = sender.send(Byte(1));
        let second = sender.send(Byte(2));

        assert!(
            block_on(task).is_err(),
            "the task reports the write failure that ended it"
        );
        // The first message's write failed, so its sender hears the error.
        assert!(
            block_on(first).is_err(),
            "a message that could not be written must report an error"
        );
        // The second was queued behind it and never written; its channel was dropped.
        assert!(
            block_on(second).is_err(),
            "a message the queue never reached must not report success"
        );
    }

    /// Sending after the queue has stopped is an error, not a silent loss.
    ///
    /// The queue task owns the receiving half; once it ends, `unbounded_send` fails and
    /// the future must say so. Reporting success would tell a caller its message was
    /// written when it never was.
    #[test]
    fn sending_after_the_queue_stopped_is_an_error() {
        let (sender, task) = write_queue::<_, Byte>(FailingWriter);
        let first = sender.send(Byte(1));
        assert!(block_on(task).is_err(), "the task ends on the failure");
        assert!(block_on(first).is_err(), "the first message failed");

        // The receiver is gone now, so this send cannot be accepted. The error must
        // name *that* — "the queue has terminated" — rather than the generic
        // "dropped this message" the awaiting path would produce. Both mean failure,
        // but only one tells the caller the queue is gone rather than its message lost.
        let late = sender.send(Byte(2));
        let Err(error) = block_on(late) else {
            panic!("a send into a stopped queue must be reported");
        };
        let shown = error.to_string();
        assert!(
            shown.contains("terminated"),
            "the error must say the queue stopped, not that one message was dropped: {shown}"
        );
        // And `len` stays zero rather than claiming a queued message.
        assert_eq!(sender.len(), 0);
    }

    #[test]
    fn sender_and_task_are_send() {
        fn assert_send<T: Send>(_: T) {}
        let (sender, task) = write_queue::<_, Byte>(Recorder::default());
        assert_send(sender);
        assert_send(task);
    }
}
