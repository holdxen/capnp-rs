//! The connection: tables, dispatch, and the frames they produce.
//!
//! ## What this level implements
//!
//! Bootstrap, call, return, and finish, over a byte-shuttle transport. A connection
//! owns its three tables and the bootstrap capability; `handle` takes one inbound
//! frame's bytes and returns the frames to send in reply. Nothing here does I/O, so
//! two connections can be driven against each other in a test.
//!
//! ## Known limit: result *values* are not carried yet
//!
//! A `Return` carries its results inline in the same message as an `AnyPointer`. Our
//! runtime can read and write an `AnyPointer` slot but cannot yet copy an object from
//! one message into another (the "orphan" mechanism upstream uses). Bootstrap does not
//! need it — its result is a bare capability — so bootstrap works end to end while a
//! method that returns a struct reports this limit as an exception. Encoding a wrong
//! or empty result would be worse than refusing: a caller cannot tell a successful
//! empty answer from a lost one.
//!
//! ## Locking
//!
//! Tables use `Mutex` internally (decision D8). This module adds none of its own; the
//! only shared state it holds is the tables and the capability registry, each of which
//! already synchronizes.

use std::sync::Arc;

use capnp::error::{Error, Result};

use crate::loop_::{self, Inbound, Return};
use crate::tables::{AnswerTable, ExportTable, QuestionId, QuestionTable};
use crate::wire::{self, MessageKind};
use crate::{Capability, Registry};

/// A connection to one peer.
///
/// Cheap to clone: every field is a reference-counted handle, so a clone is another
/// view of the same connection rather than a new one.
#[derive(Clone)]
pub struct Connection {
    questions: QuestionTable,
    answers: AnswerTable,
    exports: ExportTable,
    /// The capability a `Bootstrap` returns.
    bootstrap: Option<Arc<dyn Capability>>,
    /// Locally available capabilities, consulted when a `Call` names an export.
    registry: Registry,
}

impl core::fmt::Debug for Connection {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Connection")
            .field("questions", &self.questions.len().unwrap_or(0))
            .field("answers", &self.answers.len().unwrap_or(0))
            .field("exports", &self.exports.len().unwrap_or(0))
            .field("has_bootstrap", &self.bootstrap.is_some())
            // The registry has its own Debug and would just repeat the counts above.
            .finish_non_exhaustive()
    }
}

impl Connection {
    /// A connection that answers `Bootstrap` with `bootstrap`.
    #[must_use]
    pub fn new(bootstrap: Option<Arc<dyn Capability>>) -> Self {
        Self {
            questions: QuestionTable::new(),
            answers: AnswerTable::new(),
            exports: ExportTable::new(),
            bootstrap,
            registry: Registry::new(),
        }
    }

    /// Makes the connection answer `Bootstrap` with `capability`.
    pub fn set_bootstrap(&mut self, capability: Arc<dyn Capability>) {
        self.bootstrap = Some(capability);
    }

    /// Registers a capability that received calls may resolve against.
    ///
    /// # Errors
    /// Propagates the registry's lock error.
    pub fn register(&self, capability: Arc<dyn Capability>) -> Result<()> {
        self.registry.register(capability)
    }

    /// Opens a question and returns the `Bootstrap` frame to send.
    ///
    /// The peer answers with a `Return` carrying the bootstrap capability, so the
    /// question id must stay allocated until that return is applied.
    ///
    /// # Errors
    /// Propagates frame-build errors.
    pub fn start_bootstrap(&self) -> Result<(QuestionId, Arc<Vec<u8>>)> {
        // A bootstrap's return needs no `Finish` from this side unless the result
        // carries capabilities, which it does: the protocol requires one so the
        // callee can drop the export.
        let id = self.questions.allocate(true)?;
        let bytes = wire::encode_kind(MessageKind::Bootstrap, 1)?;
        Ok((id, bytes))
    }

    /// Handles one inbound frame, returning the frames to send in reply.
    ///
    /// # Errors
    /// - Propagates decode errors for a malformed frame.
    /// - [`Error::BuildFailed`] when the frame violates the protocol: a return for an
    ///   unknown question, a call on an open answer id, a release of an unknown
    ///   export, or a dispatch that cannot be answered.
    pub fn handle(&self, bytes: &[u8]) -> Result<Vec<Arc<Vec<u8>>>> {
        let frame = wire::Frame::parse(Arc::new(bytes.to_vec()))?;
        let inbound = loop_::receive(&frame, bytes)?;
        let mut out = Vec::new();
        match inbound {
            Inbound::None => {}
            Inbound::Bootstrap(question_id) => {
                self.answers.open(question_id)?;
                let reply = self.bootstrap_reply(question_id)?;
                self.answers.send_return(question_id)?;
                out.push(reply);
            }
            Inbound::Call(call) => {
                loop_::open_answer(&self.answers, &call)?;
                let reply = self.answer_call(&call)?;
                self.answers.send_return(call.question_id)?;
                out.push(reply);
            }
            Inbound::Return(ret) => {
                loop_::apply_return(&self.questions, &ret)?;
                // The question is finished now: a bootstrap's result is a capability
                // the callee exported, and the protocol expects a `Finish` so it can
                // drop that export.
                out.push(self.finish_reply(&ret)?);
            }
            Inbound::Finish(question_id) => {
                // A finish for an answer this side already dropped is legal: the peer
                // may not have seen `noFinishNeeded`, or the two messages crossed.
                // The table reports an unknown id; the protocol says to ignore it.
                let _ = self.answers.receive_finish(question_id);
            }
            Inbound::Release(release) => {
                // Dropping the last reference releases the capability, which is the
                // point of the message.
                self.exports.release(release.id, release.count)?;
            }
            Inbound::Abort(abort) => {
                return Err(Error::BuildFailed(if abort.remote_fault {
                    "peer aborted (its own fault)"
                } else {
                    "peer aborted"
                }));
            }
            Inbound::SendUnimplemented => {
                out.push(Self::unimplemented_reply(bytes)?);
            }
        }
        Ok(out)
    }

    /// Answers a `Bootstrap` by exporting the bootstrap capability.
    fn bootstrap_reply(&self, question_id: QuestionId) -> Result<Arc<Vec<u8>>> {
        let capability = self.bootstrap.clone().ok_or(Error::BuildFailed(
            "no bootstrap capability is configured",
        ))?;
        // The export must exist before the descriptor naming it is sent, and it must
        // outlive the reply: the peer holds a callable reference from now on.
        let export_id = self.exports.export(capability)?;
        wire::bootstrap_return(question_id, export_id)
    }

    /// Dispatches a call and encodes its return.
    fn answer_call(&self, call: &crate::loop_::Call) -> Result<Arc<Vec<u8>>> {
        // A call's target is either an export of ours or one of the capabilities the
        // connection was given directly.
        let capability = self.resolve_target(call)?;
        let params = crate::Params::new(Arc::new(call.params.bytes.to_vec()))?;
        // `block_on` reports whether the future could be driven at all; the
        // capability's own result is nested inside. Conflating the two would turn a
        // capability error into a transport error and lose the peer's explanation.
        match block_on(capability.as_ref().call(call.method, params)) {
            // The capability's result is a message of its own; the return copies its
            // root object into the reply's content slot.
            Ok(Ok(results)) => Ok(wire::results_return(call.question_id, results.bytes())?),
            Ok(Err(error)) | Err(error) => Ok(wire::exception_return(
                call.question_id,
                &error.to_string(),
            )?),
        }
    }

    /// Finds the capability a call names.
    fn resolve_target(&self, call: &crate::loop_::Call) -> Result<Arc<dyn Capability>> {
        // `importedCap` names one of the exports this side sent. A promised-answer
        // target needs a pipeline table, which does not exist yet: refusing it is
        // honest, while guessing an export would dispatch to the wrong capability.
        match &call.target {
            crate::loop_::Target::ImportedCap(export_id) => self.exports.get(*export_id),
            crate::loop_::Target::PromisedAnswer { .. } => Err(Error::BuildFailed(
                "promise pipelining is not implemented",
            )),
            crate::loop_::Target::Unknown => {
                Err(Error::BuildFailed("call target is not understood"))
            }
        }
    }

    /// Encodes the `Finish` that completes a question.
    fn finish_reply(&self, ret: &Return) -> Result<Arc<Vec<u8>>> {
        let question_id = match ret {
            Return::Results { question_id, .. }
            | Return::Exception { question_id, .. }
            | Return::Canceled { question_id }
            | Return::ResultsSentElsewhere { question_id }
            | Return::TakeFromOtherQuestion { question_id, .. }
            | Return::AwaitFromThirdParty { question_id } => *question_id,
        };
        // The question may have asked for no finish (`onlyPromisePipeline`), or the
        // answer may already be gone; either way the id is free to reuse now.
        let entry = self.questions.finish(question_id)?;
        if !entry.send_finish() {
            return wire::encode_kind(MessageKind::Finish, 0).map(|_| unreachable!());
        }
        wire::finish_frame(question_id)
    }

    /// Echoes an unsupported message back as `unimplemented`.
    fn unimplemented_reply(original: &[u8]) -> Result<Arc<Vec<u8>>> {
        wire::unimplemented_frame(original)
    }
}

/// Drives a future to completion.
///
/// Capabilities are `async` by design so a real deployment can multiplex them, but
/// this connection applies messages synchronously: one frame in, one frame out. A
/// future that actually waits (on I/O, say) would need the transport to interleave,
/// which is the next increment. For now a pending future is reported rather than
/// silently dropped.
fn block_on<F: core::future::Future>(fut: F) -> Result<F::Output> {
    use core::task::{Context, Poll, Waker};
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut fut = std::pin::pin!(fut);
    match fut.as_mut().poll(&mut cx) {
        Poll::Ready(v) => Ok(v),
        Poll::Pending => Err(Error::BuildFailed(
            "a call returned pending; this connection cannot yet interleave",
        )),
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::Results;
    use core::future::Future;
    use core::pin::Pin;

    fn assert_send_sync<T: Send + Sync>() {}

    /// A capability that answers every method with a fixed exception, so a call round
    /// trip is observable without needing result values.
    struct Refuser;

    impl Capability for Refuser {
        fn id(&self) -> u64 {
            1
        }

        fn call(
            &self,
            _method: u16,
            _params: crate::Params,
        ) -> Pin<Box<dyn Future<Output = Result<Results>> + Send + '_>> {
            Box::pin(async { Err(Error::BuildFailed("refused")) })
        }
    }

    #[test]
    fn connection_is_send_and_sync() {
        assert_send_sync::<Connection>();
    }

    /// A bootstrap question is allocated before its frame is sent, so the return has
    /// somewhere to land.
    #[test]
    fn start_bootstrap_allocates_a_question() {
        let connection = Connection::new(Some(Arc::new(Refuser)));
        let (id, bytes) = connection.start_bootstrap().unwrap();
        assert_eq!(id, 0, "lowest free id");
        assert_eq!(
            wire::Frame::parse(bytes).unwrap().kind(),
            MessageKind::Bootstrap
        );
        assert_eq!(connection.questions.len().unwrap(), 1);
    }

    /// The full bootstrap handshake between two connections.
    ///
    /// The responder exports its bootstrap capability and answers with a `Return`
    /// naming that export; the requester records the return and sends a `Finish`.
    #[test]
    fn bootstrap_round_trip_between_two_connections() {
        let server = Connection::new(Some(Arc::new(Refuser)));
        let client = Connection::new(None);

        // Client asks.
        let (question_id, request) = client.start_bootstrap().unwrap();
        // Server answers: this opens an answer and exports the capability.
        let replies = server.handle(&request).unwrap();
        assert_eq!(replies.len(), 1, "one return");
        assert_eq!(server.exports.len().unwrap(), 1, "the capability is exported");

        // Client receives the return.
        let replies = client.handle(&replies[0]).unwrap();
        assert_eq!(replies.len(), 1, "one finish");
        assert_eq!(
            wire::Frame::parse(replies[0].clone()).unwrap().kind(),
            MessageKind::Finish
        );
        assert!(
            client.questions.get(question_id).unwrap().is_none(),
            "the finished question is gone, so its id is reusable"
        );

        // Server receives the finish, which drops its answer and the export.
        assert_eq!(server.handle(&replies[0]).unwrap(), Vec::<Arc<Vec<u8>>>::new());
        assert!(server.answers.is_empty().unwrap(), "answer released");
    }

    /// The bootstrap return names a capability the peer can then call.
    #[test]
    fn bootstrap_return_names_the_export() {
        let server = Connection::new(Some(Arc::new(Refuser)));
        let client = Connection::new(None);
        let (_id, request) = client.start_bootstrap().unwrap();

        let replies = server.handle(&request).unwrap();
        let ret = wire::Frame::parse(replies[0].clone()).unwrap();
        assert_eq!(ret.kind(), MessageKind::Return);

        let reader = ret.reader().unwrap();
        let mut budget = capnp::message::Budget::new(64);
        let root = reader.root(&mut budget).unwrap();
        let msg = wire::rpc_capnp::message::Reader { reader: root };
        let ret = msg.get_return(&mut budget).unwrap();
        assert_eq!(ret.get_answer_id(), 0);

        // The descriptor names export 0, and the export resolves to our capability.
        let payload = ret.get_results(&mut budget).unwrap();
        let table = payload.get_cap_table(&mut budget).unwrap();
        let descriptor = table.get(0, &mut budget).unwrap();
        let export_id = descriptor.get_sender_hosted();
        assert_eq!(export_id, 0);
        assert_eq!(server.exports.get(export_id).unwrap().id(), 1);
    }

    /// A release drops the export, and releasing past the refcount is rejected.
    #[test]
    fn release_drops_the_export() {
        let server = Connection::new(Some(Arc::new(Refuser)));
        let client = Connection::new(None);
        let (_id, request) = client.start_bootstrap().unwrap();
        let replies = server.handle(&request).unwrap();
        let _ = client.handle(&replies[0]).unwrap();

        assert_eq!(server.exports.len().unwrap(), 1);
        let release = wire::release_frame(0, 1).unwrap();
        assert_eq!(server.handle(&release).unwrap(), Vec::<Arc<Vec<u8>>>::new());
        assert!(server.exports.is_empty().unwrap(), "export is gone");
        // Releasing again is a violation, not a silent no-op.
        assert!(server.handle(&release).is_err());
    }

    /// A `Finish` for an unknown answer is ignorable: the peer may not have seen the
    /// return, or the two messages crossed.
    #[test]
    fn finish_for_unknown_answer_is_ignored() {
        let connection = Connection::new(None);
        let finish = wire::finish_frame(42).unwrap();
        assert_eq!(connection.handle(&finish).unwrap(), Vec::<Arc<Vec<u8>>>::new());
    }

    /// A call to an export is dispatched, and a capability that fails produces an
    /// exception return rather than silence.
    #[test]
    fn failing_call_returns_an_exception() {
        let server = Connection::new(Some(Arc::new(Refuser)));
        let client = Connection::new(None);
        let (_id, request) = client.start_bootstrap().unwrap();
        let replies = server.handle(&request).unwrap();
        let _ = client.handle(&replies[0]).unwrap();

        // A call addressed to export 0.
        let call = wire::call_frame(1, 0, 0, 0).unwrap();
        let replies = server.handle(&call).unwrap();
        assert_eq!(replies.len(), 1);

        let frame = wire::Frame::parse(replies[0].clone()).unwrap();
        assert_eq!(frame.kind(), MessageKind::Return);
        let reader = frame.reader().unwrap();
        let mut budget = capnp::message::Budget::new(64);
        let root = reader.root(&mut budget).unwrap();
        let msg = wire::rpc_capnp::message::Reader { reader: root };
        let ret = msg.get_return(&mut budget).unwrap();
        assert_eq!(ret.get_answer_id(), 1);
        assert_eq!(
            ret.which(),
            Some(wire::rpc_capnp::r#return::ReturnWhich::Exception)
        );
        let exception = ret.get_exception(&mut budget).unwrap();
        let reason = exception.get_reason(&mut budget).unwrap();
        assert!(
            reason.ends_with(b"refused"),
            "the capability's own error text reaches the caller: {reason:?}"
        );
    }

    /// A capability whose result is a message with a value in it, so the copy is
    /// observable at the far end rather than merely well formed.
    struct Answerer {
        value: u32,
    }

    impl Capability for Answerer {
        fn id(&self) -> u64 {
            2
        }

        fn call(
            &self,
            method: u16,
            _params: crate::Params,
        ) -> Pin<Box<dyn Future<Output = Result<Results>> + Send + '_>> {
            Box::pin(async move {
                if method != 0 {
                    return Err(Error::BuildFailed("unknown method"));
                }
                // A result message: one data word holding the value.
                let builder = capnp::message::Builder::new_default();
                let root = builder.init_root_struct(1, 0)?;
                root.set_u32(0, self.value)?;
                Results::new(Arc::new(builder.to_bytes()?))
            })
        }
    }

    /// A call's result value must arrive at the caller: the whole point of the
    /// cross-message copy this layer now performs.
    #[test]
    fn call_results_carry_their_values() {
        let server = Connection::new(Some(Arc::new(Answerer { value: 0xfeed })));
        let client = Connection::new(None);

        let (_id, request) = client.start_bootstrap().unwrap();
        let replies = server.handle(&request).unwrap();
        let _ = client.handle(&replies[0]).unwrap();

        let call = wire::call_frame(1, 0, 0, 0).unwrap();
        let replies = server.handle(&call).unwrap();
        assert_eq!(replies.len(), 1);

        // The return must carry the capability's value, not an empty shell.
        let frame = wire::Frame::parse(replies[0].clone()).unwrap();
        assert_eq!(frame.kind(), MessageKind::Return);
        let reader = frame.reader().unwrap();
        let mut budget = capnp::message::Budget::new(256);
        let root = reader.root(&mut budget).unwrap();
        let msg = wire::rpc_capnp::message::Reader { reader: root };
        let ret = msg.get_return(&mut budget).unwrap();
        assert_eq!(
            ret.which(),
            Some(wire::rpc_capnp::r#return::ReturnWhich::Results)
        );
        let payload = ret.get_results(&mut budget).unwrap();
        // `content` is the copied result root; reading it needs its pointer slot.
        let content = payload.reader.get_struct(0, &mut budget).unwrap();
        assert_eq!(
            content.get_u32(0),
            0xfeed,
            "the capability's value survives the copy"
        );
    }

    /// An abort ends the connection with the peer's reason.
    #[test]
    fn abort_is_an_error() {
        let connection = Connection::new(None);
        let abort = wire::abort_frame("peer is going away").unwrap();
        assert!(connection.handle(&abort).is_err());
    }

    /// An unsupported message is echoed, so the peer can unblock its question instead
    /// of waiting forever.
    #[test]
    fn unsupported_message_is_echoed() {
        let connection = Connection::new(None);
        let resolve = wire::encode_kind(MessageKind::Resolve, 1).unwrap();
        let replies = connection.handle(&resolve).unwrap();
        assert_eq!(replies.len(), 1);
        assert_eq!(
            wire::Frame::parse(replies[0].clone()).unwrap().kind(),
            MessageKind::Unimplemented
        );
    }

    /// The tables are untouched when a frame does not parse, so a hostile peer cannot
    /// allocate answers by sending garbage.
    #[test]
    fn malformed_frame_touches_no_table() {
        let connection = Connection::new(Some(Arc::new(Refuser)));
        assert!(connection.handle(&[0u8; 3]).is_err());
        assert!(connection.answers.is_empty().unwrap());
        assert!(connection.exports.is_empty().unwrap());
    }
}
