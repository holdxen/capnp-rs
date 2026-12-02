//! A blocking TCP transport for one RPC connection.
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
//! one blocking read would need a length prefix, which the protocol does not have.
//!
//! ## Why blocking sockets
//!
//! The connection is synchronous — one frame in, the replies out — so a blocking socket
//! is the honest transport for it. An async transport would need the read and write
//! halves driven concurrently, which the connection does not yet do; pretending
//! otherwise with `AsyncRead` would make `handle` the bottleneck instead of the socket.

use std::io::{Read, Write};
use std::net::TcpStream;

use capnp::error::{Error, Result};
use capnp::wire::BYTES_PER_WORD;

use crate::connection::Connection;

/// The largest message this transport will read, in words.
///
/// A hostile peer can otherwise claim a huge message and make the reader allocate it
/// before any content arrives. Sixteen million words is 128 MiB, which is generous for
/// a protocol that carries calls and returns.
pub const WORD_LIMIT: usize = 16 * 1024 * 1024;

/// A blocking RPC connection over a socket.
///
/// Reads frames from `stream` and writes each reply immediately. One thread drives one
/// connection; the socket's own send and receive buffers provide the pipelining that
/// matters, so a reply is not delayed behind a later request.
pub struct TcpTransport {
    connection: Connection,
    stream: TcpStream,
    /// Packed bytes read from the socket but not yet consumed by a frame.
    ///
    /// One `read` can deliver several frames, and a frame boundary falls between
    /// arrivals rather than at the end of a read. Keeping the remainder here is what
    /// stops the second frame in a batch from being discarded with the first.
    pending: Vec<u8>,
}

impl core::fmt::Debug for TcpTransport {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TcpTransport")
            .field("connection", &self.connection)
            .finish_non_exhaustive()
    }
}

impl TcpTransport {
    /// Wraps a socket and the connection that answers on it.
    #[must_use]
    pub fn new(connection: Connection, stream: TcpStream) -> Self {
        Self {
            connection,
            stream,
            pending: Vec::new(),
        }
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
    pub fn read_frame(&mut self) -> Result<Option<Vec<u8>>> {
        // Stage 1: the first word. A clean close before *any* byte means the peer is
        // done; a close with bytes already buffered is a truncated frame, which the
        // caller must hear about rather than having it look like a disconnect.
        if !self.fill(1) {
            if self.pending.is_empty() {
                return Ok(None);
            }
            return Err(Error::Truncated);
        }
        let first = &self.pending[..BYTES_PER_WORD];
        let segment_count =
            u32::from_le_bytes(first[0..4].try_into().expect("4 bytes")).wrapping_add(1) as usize;
        if segment_count >= capnp::message::SEGMENTS_COUNT_LIMIT || segment_count == 0 {
            return Err(Error::BadSegmentCount(segment_count));
        }

        // Stage 2: the rest of the segment table.
        let table_words = 1 + (segment_count - 1).div_ceil(2);
        if !self.fill(table_words) {
            return Err(Error::Truncated);
        }

        // Stage 3: the bodies, whose total the table now tells us.
        let mut total_words = 0u64;
        for i in 0..segment_count {
            let size = if i == 0 {
                // Segment 0's size shares the first word with the count.
                u32::from_le_bytes(self.pending[4..8].try_into().expect("4 bytes"))
            } else {
                let start = BYTES_PER_WORD + (i - 1) * 4;
                u32::from_le_bytes(
                    self.pending[start..start + 4]
                        .try_into()
                        .map_err(|_| Error::Truncated)?,
                )
            };
            total_words = total_words
                .checked_add(u64::from(size))
                .ok_or(Error::Truncated)?;
        }
        let total_bytes = usize::try_from(total_words)
            .map_err(|_| Error::LimitExceeded)?
            .checked_mul(BYTES_PER_WORD)
            .ok_or(Error::LimitExceeded)?;
        let frame_bytes = table_words
            .checked_mul(BYTES_PER_WORD)
            .and_then(|t| t.checked_add(total_bytes))
            .ok_or(Error::LimitExceeded)?;
        if frame_bytes > WORD_LIMIT.saturating_mul(BYTES_PER_WORD) {
            return Err(Error::LimitExceeded);
        }
        if !self.fill(frame_bytes.div_ceil(BYTES_PER_WORD)) {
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
    fn fill(&mut self, words: usize) -> bool {
        let needed = words.saturating_mul(BYTES_PER_WORD);
        while self.pending.len() < needed {
            let mut chunk = [0u8; 4096];
            match self.stream.read(&mut chunk) {
                Ok(0) => return false,
                Ok(n) => self.pending.extend_from_slice(&chunk[..n]),
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                // A read error after the peer closed is an ordinary end: a socket
                // reset is how a peer disappears when it did not read its own
                // replies. Reporting it as a protocol failure would turn a normal
                // disconnect into a broken connection.
                Err(_) => return false,
            }
        }
        true
    }

    /// Writes one message as raw words, matching the protocol's default.
    ///
    /// # Errors
    /// Propagates socket write errors as [`Error::BuildFailed`].
    pub fn write_frame(&mut self, message: &[u8]) -> Result<()> {
        write_to(&mut self.stream, message)
    }

    /// Handles one frame and writes its replies.
    ///
    /// Returns the number of replies written, or `None` when the peer closed the
    /// connection.
    ///
    /// # Errors
    /// - Propagates read and write errors.
    /// - Propagates the connection's own protocol errors, which mean the peer sent
    ///   something incoherent; the caller should close the connection.
    pub fn step(&mut self) -> Result<Option<usize>> {
        let Some(bytes) = self.read_frame()? else {
            return Ok(None);
        };
        let replies = self.connection.handle(&bytes)?;
        for reply in &replies {
            self.write_frame(reply)?;
        }
        // Replies from calls that finished in the background belong to this peer too.
        let late = self.connection.poll_tasks()?;
        for reply in &late {
            self.write_frame(reply)?;
        }
        Ok(Some(replies.len() + late.len()))
    }

    /// Serves the connection until the peer disconnects.
    ///
    /// # Errors
    /// Propagates the first error from [`Self::step`]. A protocol violation ends the
    /// loop: the connection state cannot be trusted after one.
    pub fn run(&mut self) -> Result<()> {
        while self.step()?.is_some() {
            // `step` writes each reply, so there is nothing to accumulate here.
        }
        Ok(())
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
pub fn write_to(stream: &mut TcpStream, message: &[u8]) -> Result<()> {
    stream
        .write_all(message)
        .and_then(|()| stream.flush())
        .map_err(|_| Error::BuildFailed("writing a frame to the socket failed"))
}

/// Miri's isolation mode has no sockets, so the transport's tests are compiled out
/// there. Everything they check is socket behaviour anyway — framing is covered by the
/// pure `read_frame`/`write_frame` logic the tests exercise through a real socket.
#[cfg(all(test, not(miri)))]
mod tests {
    use super::*;
    use std::net::TcpListener;

    /// A message with one data word, for checking that an unpacked frame survives.
    fn sample() -> Vec<u8> {
        let builder = capnp::message::Builder::new_default();
        let root = builder.init_root_struct(1, 0).unwrap();
        root.set_u32(0, 0xabcd).unwrap();
        builder.to_bytes().unwrap()
    }

    /// Packed frames must survive a real loopback socket, both directions.
    #[test]
    fn frames_survive_a_loopback_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let message = sample();

        let writer_message = message.clone();
        let writer = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            write_to(&mut stream, &writer_message).unwrap();
        });

        let (server_side, _) = listener.accept().unwrap();
        let mut transport =
            TcpTransport::new(crate::connection::Connection::new(None), server_side);
        let read = transport.read_frame().unwrap().unwrap();
        assert_eq!(read, message, "the frame round-trips through the socket");
        writer.join().unwrap();
    }

    /// A clean close before any byte is `None`, not an error: the peer finished.
    #[test]
    fn a_clean_close_is_not_an_error() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let client = std::thread::spawn(move || {
            let stream = TcpStream::connect(addr).unwrap();
            drop(stream);
        });
        let (server_side, _) = listener.accept().unwrap();
        let mut transport =
            TcpTransport::new(crate::connection::Connection::new(None), server_side);
        assert_eq!(transport.read_frame().unwrap(), None);
        client.join().unwrap();
    }

    /// Two frames written back to back must both be readable: the reader stops at the
    /// first message's boundary rather than consuming everything available.
    #[test]
    fn two_frames_in_one_write_are_read_singly() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let first = sample();
        let second = sample();

        let (f, s) = (first.clone(), second.clone());
        let writer = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            write_to(&mut stream, &f).unwrap();
            write_to(&mut stream, &s).unwrap();
        });
        let (server_side, _) = listener.accept().unwrap();
        let mut transport =
            TcpTransport::new(crate::connection::Connection::new(None), server_side);
        // Both frames arrive in one write, so the second must survive the first read.
        let a = transport.read_frame().unwrap().unwrap();
        let b = transport.read_frame().unwrap().unwrap();
        assert_eq!(a, first);
        assert_eq!(b, second);
        writer.join().unwrap();
    }

    /// A frame cut off mid-message is a truncation, not a clean end.
    #[test]
    fn a_truncated_frame_is_an_error() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let message = sample();
        let writer = std::thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            // Write a complete segment table but only half the body, then close: the
            // reader knows the frame's size and must report truncation.
            stream.write_all(&message[..BYTES_PER_WORD * 2]).unwrap();
        });
        let (server_side, _) = listener.accept().unwrap();
        let mut transport =
            TcpTransport::new(crate::connection::Connection::new(None), server_side);
        assert!(transport.read_frame().is_err());
        writer.join().unwrap();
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

    /// The bootstrap handshake over a real TCP socket, between two threads.
    ///
    /// Everything before this test drove `Connection::handle` with byte buffers in one
    /// process. This is the first check that a real socket, real framing, and the
    /// protocol's packed encoding all line up: the client sends `Bootstrap` over the
    /// wire, the server answers with a capability, and the client receives it.
    #[test]
    fn bootstrap_over_a_real_socket() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        // The server: one connection, one thread, serving until the client closes.
        let server_thread = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut transport =
                TcpTransport::new(Connection::new(Some(Arc::new(Answerer))), stream);
            transport.run().unwrap();
        });

        // The client: same process, own connection, real socket.
        let stream = std::net::TcpStream::connect(addr).unwrap();
        // A read timeout turns a hang into a failure, which is the difference between
        // a test that reports a framing bug and one that blocks the whole suite.
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut client = TcpTransport::new(Connection::new(None), stream);
        let (question, request) = client.connection().start_bootstrap().unwrap();
        client.write_frame(&request).unwrap();

        // Read the server's Return.
        let reply = client.read_frame().unwrap().expect("the server answered");
        let frame = crate::wire::Frame::parse(Arc::new(reply.clone())).unwrap();
        assert_eq!(
            frame.kind(),
            crate::wire::MessageKind::Return,
            "the server's reply is a Return"
        );
        let reader = frame.reader().unwrap();
        let mut budget = capnp::message::Budget::new(256);
        let root = reader.root(&mut budget).unwrap();
        let msg = crate::wire::rpc_capnp::message::Reader { reader: root };
        let ret = msg.get_return(&mut budget).unwrap();
        assert_eq!(ret.get_answer_id(), question);

        // The client's own connection accepts the return, which frees the question.
        let replies = client.connection().handle(&reply).unwrap();
        assert_eq!(replies.len(), 1, "one finish");
        client.write_frame(&replies[0]).unwrap();

        // The server's loop reads until the peer closes, so the client must be dropped
        // before joining: `run` has no other stopping condition, which is correct for
        // a server and the reason this test cannot just wait.
        drop(client);
        server_thread.join().unwrap();
    }
}
