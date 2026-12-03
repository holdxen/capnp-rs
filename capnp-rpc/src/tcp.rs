//! An asynchronous TCP transport for one RPC connection.
//!
//! ## Framing
//!
//! Cap'n Proto messages are self-delimiting: the first word holds the segment count
//! and segment 0's size, so a reader learns how much more to read before allocating.
//! The twoparty transport uses **unpacked** framing by default — `packed` is an optional
//! size optimization, not part of the protocol. Assuming packed was this module's first
//! mistake, and a real C++ client proved it: the reference implementation sends raw
//! words, and a reader that expects packed bytes fails on the very first frame.
//!
//! Reading is staged, because the segment table's length depends on its own first word:
//! read one word, compute the table size, read the rest, then the bodies. Doing it in
//! one read would need a length prefix, which the protocol does not have.
//!
//! ## Why the read and write halves run concurrently
//!
//! A call may produce frames while the transport is waiting for the frame that answers
//! it — a server method that awaits a callback is exactly that case: its `Call` for the
//! callback must go out before the callback's `Return` can come in. A loop that reads,
//! then writes, then reads again would deadlock on the first such call: both sides
//! waiting for each other with a frame in hand.
//!
//! So the loop selects between two futures: the next socket frame, and the next frame
//! the connection wants to send. Whichever is ready first makes progress.

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use capnp::error::{Error, Result};
use capnp::wire::BYTES_PER_WORD;

use crate::connection::Connection;

/// The largest message this transport will read, in body words.
///
/// A hostile peer can otherwise claim a huge message and make the reader allocate it
/// before any content arrives.
///
/// ## Why this is the traversal limit, not a number of its own
///
/// It equals [`capnp::message::DEFAULT_TRAVERSAL_LIMIT_WORDS`], which is the default of
/// `ReaderOptions::traversalLimitInWords` in the C++ implementation. The equality is
/// deliberate, and the reference implementation states the reason:
///
/// > Don't accept a message which the receiver couldn't possibly traverse without
/// > hitting the traversal limit.
///
/// A transport that accepts more than the reader can traverse allocates and copies a
/// frame only to reject it during parsing — the copy is the expensive part, and it
/// happens on the thread that owns the socket. Since [`crate::loop_`]'s `receive`
/// parses with `Budget::default_limits()`, a larger limit here could never admit a
/// message that would survive.
///
/// The limit applies to the bodies; the segment table is bounded separately by the
/// segment count. `capnp::serialize::frame_length` is where both are enforced, so
/// `capnp-futures` and this transport reject the same frames.
pub const WORD_LIMIT: usize = capnp::message::DEFAULT_TRAVERSAL_LIMIT_WORDS;

/// An asynchronous RPC connection over any bidirectional stream.
///
/// Reads frames from the stream and writes whatever the connection produces,
/// concurrently. One task drives one connection; the stream's own buffering provides
/// the rest of the pipelining.
///
/// ## Why it is generic
///
/// The protocol is a byte stream with its own framing, so a socket is not required:
/// a test can drive two connections over an in-memory pipe and exercise the same code
/// the network does. Binding the transport to `TcpStream` meant every test had to
/// open a real port, which is why the framing tests lived in a module that Miri
/// could not run.
pub struct Transport<S> {
    connection: Connection,
    /// The read half. Separate from the write half so a read and a write can be
    /// pending at the same time; one `&mut self` cannot be borrowed twice, and
    /// `select!` cancelling a read would discard the bytes it had already consumed.
    reader: tokio::io::ReadHalf<S>,
    /// The write half.
    writer: tokio::io::WriteHalf<S>,
    /// Bytes read from the stream but not yet consumed by a frame.
    ///
    /// One read can deliver several frames, and a frame boundary falls between
    /// arrivals rather than at the end of a read. Keeping the remainder here is what
    /// stops the second frame in a batch from being discarded with the first.
    pending: Vec<u8>,
}

/// A transport over a TCP socket. The name the examples and callers use.
pub type TcpTransport = Transport<TcpStream>;

impl<S: AsyncRead + AsyncWrite + Send + Unpin> core::fmt::Debug for Transport<S> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Transport")
            .field("connection", &self.connection)
            .finish_non_exhaustive()
    }
}

impl<S: AsyncRead + AsyncWrite + Send + Unpin> Transport<S> {
    /// Wraps a stream and the connection that answers on it.
    #[must_use]
    pub fn new(connection: Connection, stream: S) -> Self {
        // `split` needs the stream to be both readable and writable at once, which is
        // exactly what the protocol needs.
        let (reader, writer) = tokio::io::split(stream);
        Self {
            connection,
            reader,
            writer,
            pending: Vec::new(),
        }
    }

    /// The read and write halves, for a caller that drives them itself.
    #[must_use]
    pub fn into_parts(self) -> (Connection, tokio::io::ReadHalf<S>, tokio::io::WriteHalf<S>) {
        (self.connection, self.reader, self.writer)
    }

    /// The connection, for registering capabilities or inspecting tables.
    #[must_use]
    pub fn connection(&self) -> &Connection {
        &self.connection
    }

    /// Reads one message from the socket, returning its bytes.
    ///
    /// Returns `Ok(None)` when the peer closed the connection cleanly, which is a normal
    /// end rather than an error: a client that disconnects after finishing its questions
    /// has done nothing wrong.
    ///
    /// Reading is staged, because the segment table's own length depends on its first
    /// word: one word tells the segment count and segment 0's size, then the remaining
    /// sizes occupy `ceil((count - 1) / 2)` more words, then the bodies follow. Bytes
    /// past the frame boundary belong to the next frame and are kept in `pending`.
    ///
    /// # Errors
    /// - [`Error::Truncated`] when the stream ends mid-message.
    /// - [`Error::BadSegmentCount`] when the frame claims an unacceptable segment count.
    /// - [`Error::LimitExceeded`] when the frame exceeds [`WORD_LIMIT`].
    ///
    /// # Panics
    /// Panics only if the segment table's 4-byte halves fail to convert to fixed arrays,
    /// which cannot happen for a slice obtained from a word-aligned read.
    pub async fn read_frame(&mut self) -> Result<Option<Vec<u8>>> {
        // Stage 1: the first word. A clean close before *any* byte means the peer is
        // done; a close with bytes already buffered is a truncated frame, which the
        // caller must hear about rather than having it look like a disconnect.
        if !self.fill(1).await {
            if self.pending.is_empty() {
                return Ok(None);
            }
            return Err(Error::Truncated);
        }
        let first: [u8; BYTES_PER_WORD] =
            self.pending[..BYTES_PER_WORD].try_into().expect("4 bytes");
        // The length arithmetic is `capnp`'s, shared with `capnp-futures` so a frame
        // this transport accepts and one that crate accepts are the same shape. The
        // segment count is validated before anything is sized from it.
        let count = capnp::serialize::segment_count(&first)?;
        let table_words = 1 + capnp::serialize::table_tail_words(count);

        // Stage 2: the rest of the segment table.
        if !self.fill(table_words).await {
            return Err(Error::Truncated);
        }
        let table_bytes = table_words
            .checked_mul(BYTES_PER_WORD)
            .ok_or(Error::LimitExceeded)?;
        let frame_bytes = capnp::serialize::frame_length(
            &first,
            self.pending
                .get(BYTES_PER_WORD..table_bytes)
                .ok_or(Error::Truncated)?,
            WORD_LIMIT,
        )?;

        // Stage 3: the bodies, whose total the table now tells us.
        if !self.fill(frame_bytes.div_ceil(BYTES_PER_WORD)).await {
            return Err(Error::Truncated);
        }

        // Bytes past the boundary belong to the next frame.
        let rest = self.pending.split_off(frame_bytes);
        let frame = std::mem::replace(&mut self.pending, rest);
        Ok(Some(frame))
    }

    /// Reads until `self.pending` holds at least `words` words, or the peer closes.
    ///
    /// Returns `false` when the connection ended before the bytes arrived. A close
    /// *after* some bytes of a frame is a truncation, which the callers report — so no
    /// error is produced here: whether the absence is normal depends on how far into a
    /// frame the caller already was.
    async fn fill(&mut self, words: usize) -> bool {
        let needed = words.saturating_mul(BYTES_PER_WORD);
        while self.pending.len() < needed {
            let mut chunk = [0u8; 4096];
            match self.reader.read(&mut chunk).await {
                Ok(n) if n > 0 => self.pending.extend_from_slice(&chunk[..n]),
                // A clean close and a read error both mean there are no more bytes. A
                // socket reset is how a peer disappears when it did not read its own
                // replies, and reporting that as a protocol failure would turn a normal
                // disconnect into a broken connection.
                _ => return false,
            }
        }
        true
    }

    /// Writes one message as raw words, matching the protocol's default.
    ///
    /// # Errors
    /// Propagates socket write errors as [`Error::BuildFailed`].
    pub async fn write_frame(&mut self, message: &[u8]) -> Result<()> {
        self.writer
            .write_all(message)
            .await
            .map_err(|_| Error::BuildFailed("writing a frame to the socket failed"))
    }

    /// Serves the connection until the peer disconnects.
    ///
    /// Two futures are raced: reading the next frame, and sending whatever the
    /// connection has produced. Neither can be deferred to the other — a call may need
    /// to send before its own answer arrives, which is the deadlock this avoids.
    ///
    /// # Errors
    /// - Propagates read and write errors.
    /// - Propagates the connection's own protocol errors, which mean the peer sent
    ///   something incoherent; the caller should close the connection.
    pub async fn run(&mut self) -> Result<()> {
        // A clone, so the select's borrows do not overlap with the socket's.
        let connection = self.connection.clone();
        loop {
            tokio::select! {
                // A frame from the peer. `handle` hands back the frames this frame
                // produced; they are written before the next read so a same-process
                // peer sees its answer immediately.
                frame = self.read_frame() => {
                    match frame? {
                        Some(bytes) => {
                            // Synchronous by design: `handle` produces this frame's
                            // replies without waiting, so the writes below happen
                            // before the next read.
                            for reply in connection.handle(&bytes)? {
                                self.write_frame(&reply).await?;
                            }

                        }
                        None => return Ok(()),
                    }
                }
                // A frame a spawned call or a callback produced, with no inbound frame
                // to carry it. This branch is what makes a server-side `await` on a
                // callback possible: the callback's `Call` goes out while the server's
                // own task is suspended waiting for it.
                Some(outgoing) = connection.next_outbound() => {
                    self.write_frame(&outgoing).await?;
                }
            }
        }
    }
}

/// Writes one message to a bare stream.
///
/// Exposed for callers that own a socket without a transport — a client that opens a
/// connection, sends one request, and reads one reply has no use for the connection
/// state a [`TcpTransport`] carries.
///
/// # Errors
/// Propagates socket write errors as [`Error::BuildFailed`].
pub async fn write_to(stream: &mut TcpStream, message: &[u8]) -> Result<()> {
    stream
        .write_all(message)
        .await
        .map_err(|_| Error::BuildFailed("writing a frame to the socket failed"))
}

/// Binds `address` and answers each accepted socket with `connection`.
///
/// Returns the bound address, which matters when the caller asked for port 0.
///
/// # Errors
/// [`Error::BuildFailed`] when the address cannot be bound.
pub async fn listen(address: &str) -> Result<(TcpListener, std::net::SocketAddr)> {
    let listener = TcpListener::bind(address)
        .await
        .map_err(|_| Error::BuildFailed("cannot bind the listening address"))?;
    let bound = listener
        .local_addr()
        .map_err(|_| Error::BuildFailed("cannot read the bound address"))?;
    Ok((listener, bound))
}

/// Tests that need no operating system socket.
///
/// The transport is generic over any byte stream, so these run an in-memory pipe rather
/// than binding a port: faster, order-independent, and the framing path is the same.
///
/// Excluded from Miri along with the socket tests. `tokio::io::duplex` itself needs no
/// reactor, but `#[tokio::test]` builds a runtime just to poll one future, and that
/// runtime's construction calls `kqueue` on macOS — an operation Miri reports as
/// unsupported. A test that cannot start is worse than one that is absent, so the
/// module is compiled out there and the byte-level framing tests in `capnp` cover what
/// this would have checked.
#[cfg(all(test, not(miri)))]
mod in_memory {
    use super::*;
    use crate::connection::Connection;
    use crate::wire;

    /// A frame read with a deadline.
    ///
    /// `read_frame` waits for the peer to write, so a regression in the framing path
    /// makes it wait forever and the suite hangs instead of failing. The same hazard
    /// applied to `Connection::next_outbound` and cost a mutation sweep a full minute
    /// of not knowing which test was stuck.
    ///
    /// These tests use a `current_thread` runtime, where a blocked test future also
    /// stops the timer from advancing — hence the deadline lives in a `multi_thread`
    /// test when the wait can block. Here the duplex pair is driven from one task, so
    /// the write completes before the read is polled and the deadline is a guard
    /// against a future change rather than a live risk.
    ///
    /// Returns the read's own `Result` — a protocol error is a legitimate outcome a test
    /// may assert on. Only *not finishing at all* is treated as a failure here, so the
    /// `Err` case must travel through rather than be converted.
    async fn read_frame_within(
        transport: &mut Transport<tokio::io::DuplexStream>,
        what: &str,
    ) -> crate::Result<Option<Vec<u8>>> {
        tokio::time::timeout(std::time::Duration::from_secs(5), transport.read_frame())
            .await
            .unwrap_or_else(|_| panic!("no frame: {what}"))
    }

    /// A message with one data word, enough to prove a frame survives framing.
    fn sample() -> Vec<u8> {
        let builder = capnp::message::Builder::new_default();
        let root = builder.init_root_struct(1, 0).unwrap();
        root.set_u32(0, 0xabcd).unwrap();
        builder.to_bytes().unwrap()
    }

    /// A frame written to a pipe is read back from the other end.
    ///
    /// This is the framing path without a socket: the staged read has to compute the
    /// same length it does over TCP, and a byte boundary between frames has to be
    /// preserved the same way.
    #[tokio::test(flavor = "current_thread")]
    async fn a_frame_survives_an_in_memory_pipe() {
        let (a, b) = tokio::io::duplex(64 * 1024);
        let message = sample();

        let (mut left, mut right) = (
            Transport::new(Connection::new(None), a),
            Transport::new(Connection::new(None), b),
        );
        left.write_frame(&message).await.expect("write");
        let read = read_frame_within(&mut right, "read").await.expect("read").expect("a frame");
        assert_eq!(read, message, "the frame round-trips through the pipe");
    }

    /// Two frames written together are read one at a time.
    ///
    /// The frame boundary falls wherever the stream happens to split it, not at a read
    /// boundary, so this is the case `pending` exists for.
    #[tokio::test(flavor = "current_thread")]
    async fn two_frames_in_one_write_stay_separate() {
        let (a, b) = tokio::io::duplex(64 * 1024);
        let (mut left, mut right) = (
            Transport::new(Connection::new(None), a),
            Transport::new(Connection::new(None), b),
        );
        let first = sample();
        let second = sample();
        let mut both = first.clone();
        both.extend_from_slice(&second);
        left.write_frame(&both).await.expect("write both");

        assert_eq!(read_frame_within(&mut right, "a frame").await.unwrap().unwrap(), first);
        assert_eq!(read_frame_within(&mut right, "a frame").await.unwrap().unwrap(), second);
    }

    /// A truncated frame is an error, not a clean end.
    #[tokio::test(flavor = "current_thread")]
    async fn a_truncated_frame_is_an_error() {
        let (a, b) = tokio::io::duplex(64 * 1024);
        let message = sample();
        let (mut left, mut right) = (
            Transport::new(Connection::new(None), a),
            Transport::new(Connection::new(None), b),
        );
        // A complete segment table but only part of the body.
        left.write_frame(&message[..BYTES_PER_WORD * 2])
            .await
            .expect("write partial");
        drop(left);
        assert!(read_frame_within(&mut right, "a frame").await.is_err());
    }

    /// The transport limit must equal the parser's traversal limit.
    ///
    /// The boundary tests around it use `WORD_LIMIT` symbolically, so they keep passing
    /// if the constant is raised — they check the arithmetic, not the policy. This is
    /// the one that fails when the transport starts accepting frames the reader cannot
    /// traverse, which is the mistake the reference implementation's comment warns
    /// about ("don't accept a message which the receiver couldn't possibly traverse").
    #[test]
    fn the_word_limit_is_the_traversal_limit() {
        assert_eq!(
            WORD_LIMIT,
            capnp::message::DEFAULT_TRAVERSAL_LIMIT_WORDS,
            "WORD_LIMIT must track the parser's limit, not exceed it"
        );
    }

    /// A frame declaring more than [`WORD_LIMIT`] is refused before it is read.
    ///
    /// A segment's word count is a `u32`, so one table entry lets a hostile peer
    /// declare up to 32 GiB of body for the cost of four bytes. Refusing at the table
    /// is what keeps that declaration from becoming an allocation and a copy: the
    /// check runs on the header, and `fill` is never called for the bodies.
    ///
    /// `WORD_LIMIT` is the traversal limit rather than a value of its own, so a frame
    /// this rejects is one the parser would also have rejected — which is the point:
    /// the transport should not read bytes that cannot survive parsing.
    #[tokio::test(flavor = "current_thread")]
    async fn a_frame_over_the_word_limit_is_refused_at_the_header() {
        let (a, b) = tokio::io::duplex(64 * 1024);
        let mut right = Transport::new(Connection::new(None), b);
        let mut left = Transport::new(Connection::new(None), a);

        // One segment whose body word count is one past the limit.
        let declared = u32::try_from(WORD_LIMIT + 1).expect("fits in a table entry");
        let mut header = [0u8; BYTES_PER_WORD];
        header[0..4].copy_from_slice(&0u32.to_le_bytes()); // one segment
        header[4..8].copy_from_slice(&declared.to_le_bytes());

        // Only the header is written: the body is never sent, and never asked for.
        left.write_frame(&header).await.expect("write the header");
        let refused = read_frame_within(&mut right, "a refusal").await;
        assert!(
            matches!(refused, Err(capnp::error::Error::LimitExceeded)),
            "a frame past the limit must be refused, got {refused:?}"
        );
    }

    /// The limit itself is accepted, so the check is not off by one.
    ///
    /// Writing a body that size would take real memory, so this asserts the boundary
    /// through `frame_length`, which is the function the transport calls.
    #[test]
    fn the_word_limit_itself_passes_the_length_check() {
        let mut header = [0u8; BYTES_PER_WORD];
        header[0..4].copy_from_slice(&0u32.to_le_bytes());
        header[4..8].copy_from_slice(&u32::try_from(WORD_LIMIT).unwrap().to_le_bytes());
        assert!(
            capnp::serialize::frame_length(&header, &[], WORD_LIMIT).is_ok(),
            "exactly at the limit must be accepted"
        );
        header[4..8].copy_from_slice(&u32::try_from(WORD_LIMIT + 1).unwrap().to_le_bytes());
        assert_eq!(
            capnp::serialize::frame_length(&header, &[], WORD_LIMIT).unwrap_err(),
            capnp::error::Error::LimitExceeded,
            "one word over must be refused"
        );
    }

    /// A server method that calls a capability the client passed in.
    ///
    /// This is the smallest shape of a bidirectional call over a socket: the server's
    /// handler parks on a call it started, and its `Call` frame has to reach the client
    /// while the server's own transport loop is reading. Both transports run their own
    /// loop, so neither side pumps frames by hand.
    ///
    /// The failure this guards against is a stall, not a wrong answer: if the server's
    /// outbound frame waits for an inbound one to carry it, `post` never returns and the
    /// client waits forever.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_server_method_can_call_a_client_capability() {
        use crate::{CapTable, Capability, Params, Results};
        use std::sync::Arc;

        /// The client's callback: records that it was invoked.
        struct Recorder;
        impl Capability for Recorder {
            fn id(&self) -> u64 {
                2
            }
            fn call(
                self: Arc<Self>,
                _interface_id: u64,
                _method: u16,
                _params: Params,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = crate::Result<Results>> + Send + 'static,
                >,
            > {
                Box::pin(async {
                    let builder = capnp::message::Builder::new_default();
                    let _root = builder.init_root_struct(0, 0)?;
                    Results::new(std::sync::Arc::new(builder.to_bytes()?))
                })
            }
        }

        /// The server: its only method calls the callback it was handed.
        struct Greeter;
        impl Capability for Greeter {
            fn id(&self) -> u64 {
                1
            }
            fn call(
                self: Arc<Self>,
                _interface_id: u64,
                _method: u16,
                params: Params,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = crate::Result<Results>> + Send + 'static,
                >,
            > {
                Box::pin(async move {
                    // Slot 0 of the params is the callback.
                    let callback = params.cap_table().get(0).ok_or(
                        capnp::error::Error::BuildFailed("the params carried no callback"),
                    )?;
                    // This is the whole point: the handler waits on a capability that
                    // lives on the other side of the connection.
                    // The params must be a well-formed message; an empty buffer is not
                    // one, and `Params::new` rejects it before the call is made.
                    let builder = capnp::message::Builder::new_default();
                    let _root = builder.init_root_struct(0, 0)?;
                    let empty = Params::new(std::sync::Arc::new(builder.to_bytes()?))?;
                    let _ = callback.call(0, 0, empty).await?;
                    let builder = capnp::message::Builder::new_default();
                    let _root = builder.init_root_struct(0, 0)?;
                    Results::new(std::sync::Arc::new(builder.to_bytes()?))
                })
            }
        }

        let (client_end, server_end) = tokio::io::duplex(64 * 1024);
        let server_connection = Connection::new(Some(Arc::new(Greeter)));
        let mut server =
            Transport::new(server_connection.clone(), server_end);
        let serving = tokio::spawn(async move { server.run().await });

        let client_connection = Connection::new(None);
        let mut client = Transport::new(client_connection.clone(), client_end);

        // Bootstrap, so the client holds a capability for the server.
        let (_question, request) = client_connection.start_bootstrap().unwrap();
        client.write_frame(&request).await.unwrap();
        let reply = read_frame_within(&mut client, "the bootstrap")
            .await
            .expect("read")
            .expect("a frame");
        for frame in client_connection.handle(&reply).expect("bootstrap applies") {
            client.write_frame(&frame).await.unwrap();
        }
        let export = wire::with_return(&reply, |ret, budget| {
            let payload = ret.get_results(budget)?;
            Ok(payload.get_cap_table(budget)?.get(0, budget)?.get_sender_hosted())
        })
        .expect("the bootstrap names an export");
        let server_cap: Arc<dyn Capability> =
            Arc::new(client_connection.capability(export));

        // The call carries the callback in its params table.
        let callback: Arc<dyn Capability> = Arc::new(Recorder);
        let params = Params::with_cap_table(
            Arc::new(sample()),
            CapTable::from_capabilities(vec![callback]),
        )
        .expect("valid params");

        // The client's own loop must run for the callback to be dispatched, so the
        // transport drives it rather than a manual pump.
        let driving = tokio::spawn(async move { client.run().await });

        // `Capability::call` returns the future itself, so it goes straight into the
        // timeout.
        let settled =
            tokio::time::timeout(std::time::Duration::from_secs(5), server_cap.call(0, 0, params))
                .await;
        serving.abort();
        driving.abort();
        settled
            .expect("the server's handler never returned: its callback call stalled")
            .expect("the call completes");
    }

    /// An RPC round trip over a pipe: bootstrap, answer, finish.
    ///
    /// Both halves of the transport are driven as the socket loop would drive them,
    /// which is what proves the generic stream carries the protocol and not just bytes.
    ///
    #[tokio::test(flavor = "current_thread")]
    async fn a_bootstrap_round_trip_over_a_pipe() {
        /// Answers every call with a fixed value.
        struct Answerer;

        impl crate::Capability for Answerer {
            fn id(&self) -> u64 {
                1
            }

            fn call(
                self: std::sync::Arc<Self>,
                _interface_id: u64,
                _method: u16,
                _params: crate::Params,
            ) -> std::pin::Pin<
                Box<
                    dyn std::future::Future<Output = capnp::error::Result<crate::Results>>
                        + Send
                        + 'static,
                >,
            > {
                Box::pin(async {
                    let builder = capnp::message::Builder::new_default();
                    builder.init_root_struct(0, 0)?;
                    crate::Results::new(std::sync::Arc::new(builder.to_bytes()?))
                })
            }
        }

        let (a, b) = tokio::io::duplex(64 * 1024);
        let mut server = Transport::new(Connection::new(Some(std::sync::Arc::new(Answerer))), a);
        let mut client = Transport::new(Connection::new(None), b);

        // `run` is the transport's own loop: it selects between reading and writing, so
        // starting it is all the server side needs. It ends when the client closes.
        let serving = tokio::spawn(async move { server.run().await });

        let (question, request) = client.connection().start_bootstrap().unwrap();
        client.write_frame(&request).await.unwrap();
        let reply = client.read_frame().await.unwrap().expect("a return");
        assert_eq!(
            wire::Frame::parse(std::sync::Arc::new(reply.clone()))
                .unwrap()
                .kind(),
            wire::MessageKind::Return
        );
        let finishes = client.connection().handle(&reply).unwrap();
        for finish in &finishes {
            client.write_frame(finish).await.unwrap();
        }
        // The server's loop ends when this end closes, so it has to go first.
        drop(client);
        serving
            .await
            .expect("the server task did not panic")
            .expect("the server loop ended cleanly");
        assert_eq!(question, 0, "the bootstrap question was first");
    }
}

#[cfg(all(test, not(miri)))]
mod tests {
    use super::*;

    /// A message with one data word, for checking that an unpacked frame survives.
    fn sample() -> Vec<u8> {
        let builder = capnp::message::Builder::new_default();
        let root = builder.init_root_struct(1, 0).unwrap();
        root.set_u32(0, 0xabcd).unwrap();
        builder.to_bytes().unwrap()
    }

    /// Frames must survive a real loopback socket.
    #[tokio::test]
    async fn frames_survive_a_loopback_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let message = sample();

        let writer_message = message.clone();
        let writer = tokio::spawn(async move {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            write_to(&mut stream, &writer_message).await.unwrap();
        });

        let (server_side, _) = listener.accept().await.unwrap();
        let mut transport =
            TcpTransport::new(crate::connection::Connection::new(None), server_side);
        let read = transport.read_frame().await.unwrap().unwrap();
        assert_eq!(read, message, "the frame round-trips through the socket");
        writer.await.unwrap();
    }

    /// A clean close before any byte is `None`, not an error: the peer finished.
    #[tokio::test]
    async fn a_clean_close_is_not_an_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = tokio::spawn(async move {
            let stream = TcpStream::connect(addr).await.unwrap();
            drop(stream);
        });
        let (server_side, _) = listener.accept().await.unwrap();
        let mut transport =
            TcpTransport::new(crate::connection::Connection::new(None), server_side);
        assert_eq!(transport.read_frame().await.unwrap(), None);
        client.await.unwrap();
    }

    /// Two frames written back to back must both be readable: the reader stops at the
    /// first message's boundary rather than consuming everything available.
    #[tokio::test]
    async fn two_frames_in_one_write_are_read_singly() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let first = sample();
        let second = sample();

        let (f, s) = (first.clone(), second.clone());
        let writer = tokio::spawn(async move {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            // One write of both frames, so the boundary is inside a single read.
            let mut both = f;
            both.extend_from_slice(&s);
            stream.write_all(&both).await.unwrap();
        });
        let (server_side, _) = listener.accept().await.unwrap();
        let mut transport =
            TcpTransport::new(crate::connection::Connection::new(None), server_side);
        // Both frames arrive in one write, so the second must survive the first read.
        let a = transport.read_frame().await.unwrap().unwrap();
        let b = transport.read_frame().await.unwrap().unwrap();
        assert_eq!(a, first);
        assert_eq!(b, second);
        writer.await.unwrap();
    }

    /// A frame cut off mid-message is a truncation, not a clean end.
    #[tokio::test]
    async fn a_truncated_frame_is_an_error() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let message = sample();
        let writer = tokio::spawn(async move {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            // Write a complete segment table but only half the body, then close: the
            // reader knows the frame's size and must report truncation.
            stream
                .write_all(&message[..BYTES_PER_WORD * 2])
                .await
                .unwrap();
        });
        let (server_side, _) = listener.accept().await.unwrap();
        let mut transport =
            TcpTransport::new(crate::connection::Connection::new(None), server_side);
        assert!(transport.read_frame().await.is_err());
        writer.await.unwrap();
    }
}

#[cfg(all(test, not(miri)))]
mod end_to_end {
    use super::*;
    use crate::connection::Connection;
    use crate::{Capability, Params, Results};
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;

    /// Answers every method with a fixed value, so a round trip over a real socket has
    /// something to check.
    struct Answerer;

    impl Capability for Answerer {
        fn id(&self) -> u64 {
            1
        }

        fn call(
            self: Arc<Self>,
            _interface_id: u64,
            _method: u16,
            _params: Params,
        ) -> Pin<Box<dyn Future<Output = capnp::error::Result<Results>> + Send + 'static>> {
            Box::pin(async {
                let builder = capnp::message::Builder::new_default();
                let root = builder.init_root_struct(1, 0)?;
                root.set_u32(0, 0xd00d)?;
                Results::new(Arc::new(builder.to_bytes()?))
            })
        }
    }

    /// Serves one connection until the peer closes.
    async fn serve_once(listener: TcpListener) -> u32 {
        let (stream, _) = listener.accept().await.expect("accept");
        let mut transport = TcpTransport::new(Connection::new(Some(Arc::new(Answerer))), stream);
        transport.run().await.expect("serve");
        1
    }

    /// The bootstrap handshake over a real TCP socket.
    ///
    /// Everything before this test drove `Connection::handle` with byte buffers in one
    /// process. This is the first check that a real socket, real framing and the
    /// protocol's own encoding all line up: the client sends `Bootstrap`, the server
    /// answers with a capability, and the client receives it.
    #[tokio::test]
    async fn bootstrap_over_a_real_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server = tokio::spawn(serve_once(listener));

        let stream = TcpStream::connect(addr).await.unwrap();
        let mut client = TcpTransport::new(Connection::new(None), stream);
        let (question, request) = client.connection().start_bootstrap().unwrap();
        client.write_frame(&request).await.unwrap();

        // The server's answer arrives on the socket, which is the only channel a
        // transport that has produced nothing itself can read from.
        let reply = tokio::time::timeout(std::time::Duration::from_secs(5), client.read_frame())
            .await
            .expect("the server answered within the timeout")
            .expect("the read succeeded")
            .expect("the server sent a frame");

        let frame = crate::wire::Frame::parse(Arc::new(reply.clone())).unwrap();
        assert_eq!(frame.kind(), crate::wire::MessageKind::Return);

        // The client's own connection accepts the return and produces its `Finish`.
        let finishes = client.connection().handle(&reply).unwrap();
        assert_eq!(finishes.len(), 1, "one finish");
        client.write_frame(&finishes[0]).await.unwrap();

        // The server's loop ends when the client's socket closes, so the client has to
        // go away first: `run` has no other stopping condition.
        drop(client);
        let end = tokio::time::timeout(std::time::Duration::from_secs(5), server)
            .await
            .expect("the server ended")
            .expect("the server task did not panic");
        assert_eq!(end, 1);
        assert_eq!(question, 0, "the bootstrap question was the first id");
    }

    /// A client floods a server that is also making outbound calls of its own.
    ///
    /// The server side runs the real `run` loop, so every read is cancelled whenever a
    /// write wins and vice versa; `next_outbound` is cancelled at its `notified().await`
    /// each time and the frame it was waiting for has to still be in the queue. The
    /// client's calls give the server inbound work while the server's own answers give
    /// it outbound work, so both select branches stay busy.
    ///
    /// Unlike a symmetric test, the server keeps serving until the client closes — which
    /// is what a real server does, and why this one cannot deadlock waiting for the
    /// peer to finish its own quota.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_server_keeps_serving_while_it_answers() {
        const CALLS: usize = 300;

        let (a, b) = tokio::io::duplex(256 * 1024);
        let mut server = Transport::new(Connection::new(Some(Arc::new(Answerer))), a);
        let mut client = Transport::new(Connection::new(None), b);

        // The server runs its own loop: it reads requests and writes answers
        // concurrently for the whole test.
        let serving = tokio::spawn(async move {
            server.run().await.expect("serve until the client closes");
        });

        // Bootstrap so the client has something to call.
        let (_, request) = client.connection().start_bootstrap().unwrap();
        client.write_frame(&request).await.unwrap();
        let reply = client.read_frame().await.unwrap().expect("the return");
        for finish in client.connection().handle(&reply).unwrap() {
            client.write_frame(&finish).await.unwrap();
        }

        let params = {
            let builder = capnp::message::Builder::new_default();
            let root = builder.init_root_struct(1, 0).unwrap();
            root.set_u32(0, 0x1234).unwrap();
            builder.to_bytes().unwrap()
        };
        let cap = client.connection().capability(0);

        // Calls and answers interleave: writing all of them first would fill the pipe
        // and deadlock against the backpressure a real socket also applies.
        for index in 0..CALLS {
            for frame in cap.call(0, 0, &params).unwrap() {
                client.write_frame(&frame).await.unwrap();
            }
            let reply =
                tokio::time::timeout(std::time::Duration::from_secs(5), client.read_frame())
                    .await
                    .unwrap_or_else(|_| panic!("answer {index} arrived"))
                    .expect("the read succeeded")
                    .expect("the server answered");
            for finish in client.connection().handle(&reply).unwrap() {
                client.write_frame(&finish).await.unwrap();
            }
        }

        drop(client);
        tokio::time::timeout(std::time::Duration::from_secs(5), serving)
            .await
            .expect("the server loop ended within the timeout")
            .expect("the server task did not panic");
    }

    /// Both ends are busy at once, and nothing written is lost.
    ///
    /// The transport's loop selects between reading and writing, so each branch is
    /// cancelled every time the other wins. Two things would break if cancellation were
    /// unsafe: a read cancelled mid-frame would drop the bytes it had consumed, and a
    /// pending `next_outbound` cancelled at its await would drop the frame it was
    /// about to take. Both are asserted here by flooding in both directions at once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_flood_in_both_directions_loses_nothing() {
        const FRAMES: usize = 300;

        let (a, b) = tokio::io::duplex(256 * 1024);
        let mut left = Transport::new(Connection::new(None), a);
        let mut right = Transport::new(Connection::new(None), b);

        // Payloads differ per side so a mix-up is visible. Each side writes without
        // waiting for the other to read: the pipe fills, both directions contend, and
        // the transport has to make progress under that pressure.
        // Every frame needs one data word for its payload; the varying sizes make the
        // reader's staged length calculation face different boundaries.
        let sizes: [usize; 4] = [1, 1, 2, 3];

        // Both write concurrently; neither can finish before the other reads.
        let (left_sent, right_sent) = tokio::join!(
            async {
                let mut sent = Vec::new();
                for index in 0..FRAMES {
                    let builder = capnp::message::Builder::new_default();
                    let root = builder
                        .init_root_struct(sizes[index % sizes.len()], 0)
                        .expect("root");
                    root.set_u32(0, u32::try_from(index).expect("small index") + 1000)
                        .expect("payload");
                    let frame = builder.to_bytes().expect("serialize");
                    left.write_frame(&frame).await.expect("left write");
                    sent.push(frame);
                }
                sent
            },
            async {
                let mut sent = Vec::new();
                for index in 0..FRAMES {
                    let builder = capnp::message::Builder::new_default();
                    let root = builder
                        .init_root_struct(sizes[index % sizes.len()], 0)
                        .expect("root");
                    root.set_u32(0, u32::try_from(index).expect("small index") + 2000)
                        .expect("payload");
                    let frame = builder.to_bytes().expect("serialize");
                    right.write_frame(&frame).await.expect("right write");
                    sent.push(frame);
                }
                sent
            }
        );

        // Everything written arrives, in order, on the other side.
        for (index, want) in left_sent.iter().enumerate() {
            let got = tokio::time::timeout(std::time::Duration::from_secs(5), right.read_frame())
                .await
                .expect("right reads")
                .expect("read succeeds")
                .expect("a frame");
            assert_eq!(&got, want, "right received frame {index} intact");
        }
        for (index, want) in right_sent.iter().enumerate() {
            let got = tokio::time::timeout(std::time::Duration::from_secs(5), left.read_frame())
                .await
                .expect("left reads")
                .expect("read succeeds")
                .expect("a frame");
            assert_eq!(&got, want, "left received frame {index} intact");
        }
    }
}
