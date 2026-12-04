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

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use capnp::error::{Error, Result};

use crate::loop_::{self, Inbound, Return};
use crate::tables::{
    AnswerTable, ExportTable, PipelineTable, PromiseResult, QuestionId, QuestionTable,
};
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
    /// Promises the peer has taken on answers, resolved through [`Self::answers`].
    pipeline: PipelineTable,
    /// Calls whose futures are still running.
    tasks: crate::tasks::TaskTable,

    /// The capability a `Bootstrap` returns.
    bootstrap: Option<Arc<dyn Capability>>,
    /// Locally available capabilities, consulted when a `Call` names an export.
    registry: Registry,
    /// Frames produced by [`Cap`]'s `Capability` implementation, waiting for the
    /// transport. A `Capability::call` may run anywhere (a server callback, a timer),
    /// not only while a frame is being handled, so it cannot return frames to a caller
    /// the way [`Cap::call`] does; it queues them here instead.
    outbound: Arc<Mutex<Vec<Arc<Vec<u8>>>>>,
    /// Promises the peer resolved, by promise id.
    ///
    /// A `senderPromise` descriptor names a capability that does not exist yet; the peer
    /// follows up with a `Resolve` naming the object it became. Without this table a
    /// call on a promise would keep addressing an export that was never valid.
    redirects: Arc<Mutex<HashMap<u32, Redirect>>>,
    /// Questions opened by [`Cap`] that are waiting for their `Return`.
    pending: Arc<Mutex<BTreeMap<QuestionId, PendingReply>>>,
    /// Fires whenever a frame becomes available, so a transport can await one instead
    /// of polling. A call that finishes in its own task has no caller to report to, and
    /// the transport has no reason to wake up otherwise.
    wake: Arc<tokio::sync::Notify>,
}

/// A `Cap` call waiting for the peer's answer.
struct PendingReply {
    /// Woken when a `Return` for this question arrives.
    waker: Option<core::task::Waker>,
    /// The answer, once it arrived.
    result: Option<Result<crate::Results>>,
}

/// What a resolved promise points at now.
#[derive(Clone, Debug)]
enum Redirect {
    /// The promise became another export on the peer's side.
    Export(u32),
    /// The promise broke; its exception is kept as text for the next call to report.
    Broken(Arc<String>),
}

/// A capability the peer exported, addressable through one connection.
///
/// ## Why calls return frames
///
/// The connection does no I/O: a transport owns the socket and decides when to read and
/// write. So a call hands back the frames its dispatch produced, and the transport
/// writes them. The alternative — a `Cap` holding the socket — would put I/O policy in
/// the protocol layer and make the in-process tests impossible.
#[derive(Clone)]
pub struct Cap {
    connection: Connection,
    export_id: u32,
}

impl core::fmt::Debug for Cap {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Cap")
            .field("export_id", &self.export_id)
            .finish_non_exhaustive()
    }
}

impl Cap {
    /// The export id this capability currently addresses.
    ///
    /// A promise that has been resolved reports the export it became; one that has not
    /// reports the id the peer gave it, which is what a call must use until the
    /// `Resolve` arrives.
    #[must_use]
    pub fn export_id(&self) -> u32 {
        self.connection.redirect_of(self.export_id).map_or(
            self.export_id,
            |redirect| match redirect {
                Redirect::Export(id) => id,
                // A broken promise has no export; the call path reports the exception
                // before it ever builds a frame.
                Redirect::Broken(_) => self.export_id,
            },
        )
    }

    /// Whether this capability's promise broke, with the peer's reason.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the promise broke, carrying its reason.
    fn check_broken(&self) -> Result<()> {
        match self.connection.redirect_of(self.export_id) {
            Some(Redirect::Broken(reason)) => {
                // The reason is the peer's text, which `Error` cannot carry; printing it
                // keeps the one thing that says what went wrong.
                eprintln!("promise broke: {reason}");
                Err(Error::BuildFailed("the peer's promise broke"))
            }
            _ => Ok(()),
        }
    }

    /// Sends a call, returning the frames the transport must write.
    ///
    /// `params` must be a complete message whose root is the method's parameter struct;
    /// generated code builds it with the schema's own `Builder` types.
    ///
    /// # Errors
    /// Propagates frame-build errors and table violations.
    pub fn call(&self, interface_id: u64, method: u16, params: &[u8]) -> Result<Vec<Arc<Vec<u8>>>> {
        let (_, frames) = self.call_with_question(interface_id, method, params)?;
        Ok(frames)
    }

    /// Sends a call whose params carry capabilities, deriving the table from them.
    ///
    /// This is what generated code calls: the caller has a [`crate::Params`], which
    /// already knows its capability table, so making it also spell out descriptors
    /// states one fact twice — and the two can disagree. [`Self::call_with_caps`]
    /// remains for callers that want to control the descriptors themselves.
    ///
    /// # Errors
    /// Propagates frame-build errors, table violations, and export-table errors.
    pub fn frames_for_params(
        &self,
        interface_id: u64,
        method: u16,
        params: &crate::Params,
    ) -> Result<Vec<Arc<Vec<u8>>>> {
        self.check_broken()?;
        let question = self.connection.questions().allocate(true)?;
        let (descriptors, exports) = self.connection.describe_cap_table(params.cap_table())?;
        // Recorded before the frame exists: if building fails the exports still need
        // releasing, and the allocation already happened.
        self.connection
            .questions()
            .record_param_exports(question, exports)?;
        let target = self.export_id();
        let frame = wire::call_with_cap_table_at(
            question,
            target,
            interface_id,
            method,
            params.bytes(),
            params.root_location(),
            &descriptors,
        )?;
        Ok(vec![frame])
    }

    /// Sends a call and reports the question id it was given.
    ///
    /// The id is what a pipelined call names to address a capability that call will
    /// return; without it a caller can only wait for the result, which is the latency
    /// promise pipelining exists to avoid.
    ///
    /// # Errors
    /// Propagates frame-build errors and table violations.
    pub fn call_with_question(
        &self,
        interface_id: u64,
        method: u16,
        params: &[u8],
    ) -> Result<(u32, Vec<Arc<Vec<u8>>>)> {
        self.call_with_question_and_caps(interface_id, method, params, &[])
    }

    /// Sends a call whose params reference capabilities, without reporting the id.
    ///
    /// The same frame [`Self::call_with_question_and_caps`] builds, for a caller that
    /// does not need the question id.
    ///
    /// # Errors
    /// Propagates frame-build errors and table violations.
    pub fn call_with_caps(
        &self,
        interface_id: u64,
        method: u16,
        params: &[u8],
        cap_table: &[wire::CapDescriptor],
    ) -> Result<Vec<Arc<Vec<u8>>>> {
        let (_, frames) =
            self.call_with_question_and_caps(interface_id, method, params, cap_table)?;
        Ok(frames)
    }

    /// Sends a call whose params reference `cap_table`, reporting the question id.
    ///
    /// A parameter struct may hold capabilities: a callback, a sub-interface. The wire
    /// carries indices into `Payload.capTable`, so each index needs a descriptor here.
    /// The descriptor says which side hosts the entry — see
    /// [`crate::Capability::describe`] for why that is not a detail.
    ///
    /// # Errors
    /// Propagates frame-build errors and table violations.
    pub fn call_with_question_and_caps(
        &self,
        interface_id: u64,
        method: u16,
        params: &[u8],
        cap_table: &[wire::CapDescriptor],
    ) -> Result<(u32, Vec<Arc<Vec<u8>>>)> {
        self.check_broken()?;
        let question = self.connection.questions().allocate(true)?;
        let target = self.export_id();
        let frame =
            wire::call_with_cap_table(question, target, interface_id, method, params, cap_table)?;
        Ok((question, vec![frame]))
    }

    /// Interprets a `Return` addressed to a call this handle sent.
    ///
    /// Returns the results message, whose root is the method's result struct.
    ///
    /// # Errors
    /// - Propagates parse errors.
    /// - [`Error::BuildFailed`] when the peer answered with an exception, a cancellation,
    ///   or a variant this level does not carry.
    pub fn take_return(&self, frame: &[u8]) -> Result<Arc<Vec<u8>>> {
        wire::with_return(frame, |ret, budget| {
            use wire::rpc_capnp::r#return::ReturnWhich;
            match ret.which() {
                Some(ReturnWhich::Results) => {
                    let payload = ret.get_results(budget)?;
                    // The results message is copied out so its root is the result
                    // struct, matching what generated readers expect.
                    let coords = payload
                        .get_content()?
                        .ok_or(Error::BuildFailed("the return carries no results"))?;
                    let mut out_budget = capnp::message::Budget::default_limits();
                    let mut builder = capnp::message::Builder::new_default();
                    // `content` is an `AnyPointer`; copying the object it names into a
                    // fresh message makes it the root.
                    capnp::message::copy::copy_object_as_root(
                        &mut builder,
                        payload.reader.message(),
                        coords.0,
                        coords.1,
                        &mut out_budget,
                    )?;
                    Ok(Arc::new(builder.to_bytes()?))
                }
                Some(ReturnWhich::Exception) => {
                    let exception = ret.get_exception(budget)?;
                    let reason = exception.get_reason(budget)?;
                    eprintln!("remote exception: {}", String::from_utf8_lossy(reason));
                    // `Exception.type` defaults to `failed`, which is the one the
                    // protocol describes as expected to recur; every other type signals
                    // something that may clear on its own.
                    Err(
                        if exception.get_type()
                            == Some(wire::rpc_capnp::exception::r#type::Type::Failed)
                        {
                            Error::RemoteRecurring
                        } else {
                            Error::RemoteTransient
                        },
                    )
                }
                // Both of these say the call finished without results in hand:
                // `resultsSentElsewhere` because the caller asked for them to be held,
                // `canceled` because the caller stopped waiting. An empty message says
                // "finished" without inventing values to read.
                Some(ReturnWhich::ResultsSentElsewhere | ReturnWhich::Canceled) => {
                    let mut builder = capnp::message::Builder::new_default();
                    builder.init_root_struct(0, 0)?;
                    Ok(Arc::new(builder.to_bytes()?))
                }
                _ => Err(Error::BuildFailed("the return variant is not supported")),
            }
        })
    }
}

#[async_trait::async_trait]
impl Capability for Cap {
    fn id(&self) -> u64 {
        u64::from(self.export_id)
    }

    /// A `Cap` *is* an import, so this is the whole point of the trait method.
    fn as_cap(&self) -> Option<Self> {
        Some(self.clone())
    }

    /// A `Cap` is an import, so it describes itself as the peer's own object.
    ///
    /// Returning it to the same peer as `receiverHosted` keeps it one hop away: the
    /// peer recognises its export id and calls its own object. Exporting it as
    /// `senderHosted` instead would make every call travel here and back.
    fn describe(&self) -> Option<wire::CapDescriptor> {
        Some(wire::CapDescriptor::ReceiverHosted(self.export_id))
    }

    /// Calls the peer's export, waiting for its `Return`.
    ///
    /// ## Why this exists
    ///
    /// A capability the peer sends inside a payload — a callback, a sub-interface — is
    /// an *import*: calling it means putting a `Call` on the wire. [`Cap`] is the only
    /// handle that knows how, so this implementation is what makes received
    /// capabilities callable. Without it a server could hold a callback in its params
    /// and have no way to invoke it.
    ///
    /// ## How the frame gets out
    ///
    /// This can run from any task — a server method, a timer, a worker thread — not only
    /// while [`Connection::handle`] is running, so it cannot return frames to a caller
    /// the way [`Cap::call`] does. It queues them in
    /// [`Connection::take_outbound`], which the transport drains each loop.
    ///
    /// ## What carries the params' capabilities
    ///
    /// [`crate::Params`] holds a [`crate::CapTable`], and each slot has to become a
    /// descriptor naming an export this side owns — a stateful step against the
    /// connection's export table. [`Self::call_with_params`] is that step, and this
    /// forwards to it rather than duplicating the logic: a `Params` that carries
    /// capabilities must work here too, because a callee holding a callback will call
    /// it back through exactly this path.
    async fn call(
        self: Arc<Self>,
        interface_id: u64,
        method: u16,
        params: crate::Params,
    ) -> Result<crate::Results> {
        self.call_with_params(interface_id, method, params).await
    }
}

impl Cap {
    /// Sends a call whose params come as a [`crate::Params`], waiting for the `Return`.
    ///
    /// This is the form a caller that already built the payload should reach for: the
    /// capability table is derived from the params, so nothing has to be spelled out
    /// twice. A hand-written `CapDescriptor` list and a `CapTable` describing the same
    /// slots are two statements of one fact, and they can disagree — the wire only
    /// carries the first.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the frame cannot be built, or the peer answers with
    ///   an exception.
    /// - Propagates export-table errors.
    pub async fn call_with_params(
        &self,
        interface_id: u64,
        method: u16,
        params: crate::Params,
    ) -> Result<crate::Results> {
        let (descriptors, exports) = self.connection.describe_cap_table(params.cap_table())?;
        self.call_blocking(interface_id, method, params.bytes(), &descriptors, exports)
            .await
    }

    /// Sends a call and waits for the `Return`, from inside a future.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the frame cannot be built, or the peer answers
    ///   with an exception.
    async fn call_blocking(
        &self,
        interface_id: u64,
        method: u16,
        params: &[u8],
        cap_table: &[wire::CapDescriptor],
        param_exports: Vec<u32>,
    ) -> Result<crate::Results> {
        self.check_broken()?;
        let question = self.connection.questions.allocate(true)?;
        // Recorded before the frame is built, so a build failure cannot orphan the
        // exports `describe_cap_table` already created.
        self.connection
            .questions()
            .record_param_exports(question, param_exports)?;
        let target = self.export_id();
        let frame =
            wire::call_with_cap_table(question, target, interface_id, method, params, cap_table)?;
        // Register before queueing: a peer that answers on another thread would
        // otherwise find no waiter for its return.
        self.connection.wait_for(question)?;
        self.connection.queue_outbound(frame)?;
        WaitForReply {
            connection: self.connection.clone(),
            question,
        }
        .await
    }
}

/// The result of starting a call.
///
/// Only one variant now: a call always runs in its own task, so dispatching it never
/// produces a reply synchronously. The remaining variant is kept because `handle` still
/// has to distinguish "started" from "could not start", and a `bool` would lose which
/// case the `?` already covers.
enum Dispatched {
    /// The call is running; its reply comes from the task, not from the dispatcher.
    Suspended,
}

/// Watches the capabilities a call received in its params to see if the handler kept one.
///
/// ## Why this decides `releaseParamCaps`
///
/// When a callee answers a call, its `Return.releaseParamCaps` tells the caller whether
/// the params' capabilities may be freed. Saying `true` when the handler actually stored
/// one — a server keeping a subscriber callback, the standard bidirectional shape — makes
/// the caller drop the export, and the callee's next call on it fails with "unknown
/// export id" (see §11.6.38 in `PLAN.md`).
///
/// The protocol leaves the decision to the callee, and C++ makes it with reference
/// counts on the capabilities it received. This does the same: a probe holds one `Arc`
/// clone per peer-hosted param slot and records the strong count at that moment. The
/// `Params` handed to the handler contributes one more reference; when the future has
/// completed and its `Params` are gone, the only way a slot's count is still at its
/// baseline is that the handler kept a clone of its own.
///
/// Only `PeerHosted` slots are watched: those are the ones the caller exported and
/// recorded, so they are the only exports a `releaseParamCaps` can free. A `LocalHosted`
/// slot names this side's own export, which the caller never tracks.
struct RetentionProbe {
    /// One `(capability, baseline strong count)` per peer-hosted param slot.
    watched: Vec<(Arc<dyn Capability>, usize)>,
}

impl RetentionProbe {
    /// Records the baseline count of every peer-hosted slot in `resolved`.
    fn new(slots: &[crate::loop_::CapSlot], resolved: &[Option<Arc<dyn Capability>>]) -> Self {
        let mut watched = Vec::new();
        for (slot, capability) in slots.iter().zip(resolved) {
            if let (crate::loop_::CapSlot::PeerHosted(_), Some(capability)) = (slot, capability) {
                let clone = Arc::clone(capability);
                // Measured after the clone, so the probe's own reference is part of the
                // baseline. A held capability then stays at this count once the params
                // are dropped; an unheld one falls one below it.
                let baseline = Arc::strong_count(&clone);
                watched.push((clone, baseline));
            }
        }
        Self { watched }
    }

    /// Whether the handler kept any capability it was given in its params.
    ///
    /// Must be called after the call's future has completed and dropped its `Params`.
    fn any_retained(&self) -> bool {
        self.watched
            .iter()
            .any(|(capability, baseline)| Arc::strong_count(capability) >= *baseline)
    }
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

/// Awaits a [`Cap`] call's answer.
///
/// It holds only the question id and the connection, so it stays small and `Send`. The
/// answer arrives through [`Connection::deliver_reply`], which is called from whichever
/// thread handles the peer's frame — hence the waker indirection rather than a channel.
struct WaitForReply {
    connection: Connection,
    question: QuestionId,
}

impl core::future::Future for WaitForReply {
    type Output = Result<crate::Results>;

    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut core::task::Context<'_>,
    ) -> core::task::Poll<Self::Output> {
        use core::task::Poll;

        // A poisoned lock is a failure this future can report; returning `Pending`
        // forever would hang the caller instead.
        let Ok(mut pending) = self.connection.pending.lock() else {
            return Poll::Ready(Err(Error::BuildFailed("pending replies are poisoned")));
        };
        let Some(entry) = pending.get_mut(&self.question) else {
            return Poll::Ready(Err(Error::BuildFailed(
                "the question was finished before an answer arrived",
            )));
        };
        if let Some(result) = entry.result.take() {
            // The waiter is done, so the slot goes: keeping it would leak one entry per
            // call for the life of the connection.
            pending.remove(&self.question);
            return Poll::Ready(result);
        }
        // Not answered yet. Registering the waker under the same lock that checked the
        // result closes the window in which a return could arrive between the check and
        // the registration.
        entry.waker = Some(cx.waker().clone());
        Poll::Pending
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
            pipeline: PipelineTable::new(),
            tasks: crate::tasks::TaskTable::new(),

            bootstrap,
            registry: Registry::new(),
            outbound: Arc::new(Mutex::new(Vec::new())),
            redirects: Arc::new(Mutex::new(HashMap::new())),
            pending: Arc::new(Mutex::new(BTreeMap::new())),
            wake: Arc::new(tokio::sync::Notify::new()),
        }
    }

    /// Makes the connection answer `Bootstrap` with `capability`.
    pub fn set_bootstrap(&mut self, capability: Arc<dyn Capability>) {
        self.bootstrap = Some(capability);
    }

    /// A handle to a capability the peer exported, for calling through this connection.
    ///
    /// Each generated interface client wraps one of these, so a method call becomes
    /// "build params, send a `Call`, take the first `Return` that arrives". The
    /// connection has to be driven by the caller's transport at the same time, which is
    /// why this returns the frames to send rather than sending them itself.
    #[must_use]
    pub fn capability(&self, export_id: u32) -> Cap {
        Cap {
            connection: self.clone(),
            export_id,
        }
    }

    /// The question table, for a caller that sends its own frames.
    ///
    /// A hand-built `Call` needs a question id allocated before the reply can arrive,
    /// and allocating it is the caller's job when the caller writes the frame.
    #[must_use]
    pub fn questions(&self) -> &QuestionTable {
        &self.questions
    }

    /// Registers a capability that received calls may resolve against.
    ///
    /// # Errors
    /// Propagates the registry's lock error.
    pub fn register(&self, capability: Arc<dyn Capability>) -> Result<()> {
        self.registry.register(capability)
    }

    /// Exports `capability` so it can be sent to the peer, returning its descriptor.
    ///
    /// This is how an application hands the peer something to call: the descriptor goes
    /// into a params or results capability table, and the peer's calls come back here.
    /// Exporting is a stateful step — one entry in the export table per send — which is
    /// why a caller that just wants to build params uses
    /// [`CapTable::from_capabilities`](crate::CapTable::from_capabilities) plus
    /// [`Cap::call_with_params`](Cap::call_with_params) instead of managing ids.
    ///
    /// The export lives until the peer releases it, so passing the same capability
    /// twice yields two exports. Reusing one would confound two reference counts.
    ///
    /// # Errors
    /// Propagates export-table errors.
    pub fn share(&self, capability: Arc<dyn Capability>) -> Result<wire::CapDescriptor> {
        self.describe_one(capability)
    }

    /// The descriptor for one capability, honouring its own self-description.
    ///
    /// A capability that answers [`Capability::describe`] is an import of the peer's own
    /// object, so its descriptor names the peer's id and no export happens. Everything
    /// else is exported and named as this side's.
    fn describe_one(&self, capability: Arc<dyn Capability>) -> Result<wire::CapDescriptor> {
        match capability.describe() {
            Some(wire::CapDescriptor::ReceiverHosted(id)) => {
                Ok(wire::CapDescriptor::ReceiverHosted(id))
            }
            // A capability that claims another form has no export id to back it; the
            // only honest description of an import is `receiverHosted`.
            Some(_) => Err(Error::BuildFailed(
                "a capability may only describe itself as receiverHosted",
            )),
            None => Ok(wire::CapDescriptor::SenderHosted(
                self.exports.export(capability)?,
            )),
        }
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

    /// Handles one inbound frame, returning the frames *this frame* produced.
    ///
    /// ## What the return value does and does not contain
    ///
    /// A `Call` produces nothing here: it is dispatched as a task, and that task's
    /// `Return` reaches the peer through [`Self::next_outbound`] instead. Everything in
    /// this return value is what must be written before the next inbound frame is
    /// processed — a `Return`'s `Finish`, a bootstrap reply, a disembargo echo — so that
    /// a same-process peer sees its answer immediately.
    ///
    /// ## Why this is not `async`
    ///
    /// It contains no `await`: every table operation is a short critical section and
    /// every reply is built synchronously. An `async` signature would make the future
    /// complete on its first poll, so a caller's `.await` buys nothing — and it invites
    /// a reader to assume a suspension point exists. The transport calls it from inside
    /// a `select!` arm, where an immediately-ready future and a synchronous call behave
    /// identically.
    ///
    /// If a future protocol feature needs to wait here (a third-party handshake, say),
    /// the signature and its callers have to change together — which is the honest
    /// signal that the cost is real.
    ///
    /// # Errors
    /// - Propagates decode errors for a malformed frame.
    /// - [`Error::BuildFailed`] when the frame violates the protocol: a return for an
    ///   unknown question, a call on an open answer id, a release of an unknown
    ///   export, or a dispatch that cannot be answered.
    pub fn handle(&self, bytes: &[u8]) -> Result<Vec<Arc<Vec<u8>>>> {
        // Only the discriminant is needed before the body is parsed. Building a
        // `Frame` here would copy the whole inbound message into a new `Arc` just
        // to read one `u16`; `receive` re-parses these same bytes anyway.
        let kind = MessageKind::from_frame_bytes(bytes)?;
        let inbound = loop_::receive(kind, bytes)?;
        let mut out = Vec::new();
        match inbound {
            Inbound::None => {}
            Inbound::Bootstrap(question_id) => {
                self.answers.open(question_id)?;
                let (reply, export) = self.bootstrap_reply(question_id)?;
                // The answer records the capability it handed over, which is what
                // makes a pipelined call on this answer resolvable.
                self.answers.send_return_with(question_id, Some(export))?;
                out.push(reply);
                self.drain_deferred(question_id)?;
            }
            Inbound::Call(call) => {
                // A call addressed to a promised answer that has not returned is
                // queued on that answer rather than refused: the peer is allowed to
                // pipeline immediately, and the whole point is to save a round trip.
                // Deferring must come before `open_answer`, because a queued call's
                // answer slot is opened when it is finally dispatched — opening it
                // twice would report the id as reused.
                if self.defer_if_pending(&call)? {
                    return Ok(out);
                }
                loop_::open_answer(&self.answers, &call)?;
                // The call runs in its own task and answers from there, so this frame
                // produces nothing for the peer directly.
                self.dispatch(&call)?;
            }
            Inbound::Return(ret) => {
                loop_::apply_return(&self.questions, &ret)?;
                // A `Cap` call asks through `questions` too, so its waiter gets the
                // answer here — before the `Finish`, which frees the question id.
                self.deliver_reply(&ret)?;
                // The params' exports are freed before the question goes away: the
                // question is what records which exports they were.
                self.release_param_exports(&ret)?;
                // The question is finished now: a bootstrap's result is a capability
                // the callee exported, and the protocol expects a `Finish` so it can
                // drop that export. A question opened with `onlyPromisePipeline` owes
                // none, which `finish_reply` reports as `None`.
                if let Some(finish) = self.finish_reply(&ret)? {
                    out.push(finish);
                }
                // A `takeFromOtherQuestion` is a forwarding caller collecting results
                // it asked to have held; the answer it names owns them.
                if let Return::TakeFromOtherQuestion { question_id, other } = &ret {
                    if let Some(frame) = self.forward_taken(*question_id, *other)? {
                        out.push(frame);
                    }
                }
            }
            Inbound::Finish(finish) => {
                // A finish for an answer this side already dropped is legal: the peer
                // may not have seen `noFinishNeeded`, or the two messages crossed.
                // The table reports an unknown id; the protocol says to ignore it.
                if let Ok(answer) = self.answers.receive_finish(finish.question_id) {
                    // `releaseResultCaps` is how the peer says it will not call the
                    // result's capabilities again. Skipping it leaks one export per
                    // capability the result carried, for the life of the connection.
                    if finish.release_result_caps {
                        if let Some(result) = answer.result() {
                            for &export in &result.caps {
                                self.exports.release(export, 1)?;
                            }
                        }
                    }
                }
                // The question id is free again, so no new call may name it: the
                // promise record would only hold memory from here on.
                let _ = self.pipeline.release(finish.question_id);
            }
            Inbound::Disembargo(disembargo) => {
                // `senderLoopback` asks this side to echo the embargo once the pipelined
                // calls on the promise are finished.
                //
                // Every call on a promised answer is dispatched before its `Return` is
                // sent, so by the time a `Disembargo` can arrive there is nothing still
                // in flight on it: the echo is the whole response. An implementation
                // that deferred pipelined calls would have to drain them first.
                out.push(wire::disembargo_reply(
                    disembargo.question_id,
                    disembargo.imported_cap,
                    disembargo.embargo_id,
                )?);
            }
            Inbound::Resolve(resolve) => {
                // The peer told this side what a promise became. Recording it is the
                // whole handling: a call on that capability builds its frame when it
                // runs, so it picks the new target up then.
                use crate::loop_::ResolveTarget;
                let target = match resolve.target {
                    ResolveTarget::Export(id) | ResolveTarget::Imported(id) => Redirect::Export(id),
                    // A promise resolving into an answer's result is the pipelining case
                    // this level already handles through the pipeline table; the
                    // redirect preserves the promise so a later call still resolves.
                    ResolveTarget::Answer {
                        question_id,
                        transform,
                    } => {
                        self.pipeline.note(question_id)?;
                        match self
                            .pipeline
                            .resolve(&self.answers, question_id, &transform)?
                        {
                            PromiseResult::Capability(id) => Redirect::Export(id),
                            _ => Redirect::Broken(Arc::new(
                                "the promise's answer holds no capability".to_string(),
                            )),
                        }
                    }
                    ResolveTarget::Broken(reason) => Redirect::Broken(Arc::new(reason)),
                };
                self.record_redirect(resolve.promise_id, target)?;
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
        // A capability that answers without waiting is completed by `dispatch` itself
        // and its reply is already in `out`. Anything a spawned task produced is *not*
        // added here: it belongs to the connection's queue, and a caller that reads both
        // this return value and the queue would see the same frame twice.
        Ok(out)
    }

    /// Answers a `Bootstrap` by exporting the bootstrap capability.
    ///
    /// Returns the reply and the export, which the answer table records so a
    /// pipelined call can resolve to the same capability.
    fn bootstrap_reply(&self, question_id: QuestionId) -> Result<(Arc<Vec<u8>>, u32)> {
        let capability = self
            .bootstrap
            .clone()
            .ok_or(Error::BuildFailed("no bootstrap capability is configured"))?;
        // The export must exist before the descriptor naming it is sent, and it must
        // outlive the reply: the peer holds a callable reference from now on.
        let export_id = self.exports.export(capability)?;
        Ok((wire::bootstrap_return(question_id, export_id)?, export_id))
    }

    /// Queues `call` if its target names an answer that has not returned yet.
    ///
    /// Returns whether the call was deferred, in which case nothing is sent: the
    /// peer's question stays open until the answer it addressed is produced, which is
    /// exactly what pipelining means. A target that is *not* a pending promise
    /// returns `false` and is handled normally.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the answer table's lock is poisoned.
    fn defer_if_pending(&self, call: &crate::loop_::Call) -> Result<bool> {
        let crate::loop_::Target::PromisedAnswer { question_id, .. } = &call.target else {
            return Ok(false);
        };
        // Only a *pending* answer defers. The table is authoritative: checking it
        // here and dispatching on the same value would race with the return.
        let Some(answer) = self.answers.get(*question_id)? else {
            return Ok(false);
        };
        if answer.state() != &crate::tables::AnswerState::Pending {
            return Ok(false);
        }
        self.pipeline.note(*question_id)?;
        self.answers.defer(*question_id, call.clone())?;
        Ok(true)
    }

    /// Dispatches the calls that were waiting on `question_id`.
    ///
    /// Runs after the answer returned, in arrival order, so two calls on the same
    /// reference stay in the order the peer made them.
    ///
    /// # Errors
    /// Propagates dispatch and table errors. A deferred call that fails is reported as
    /// *its* exception return, which is a reply the peer can match to its own question.
    fn drain_deferred(&self, question_id: QuestionId) -> Result<()> {
        let deferred = self.answers.take_deferred(question_id)?;
        for call in deferred {
            // A deferred call never had its answer slot opened: `handle` defers before
            // `open_answer`, and the slot is created here, when the call is finally
            // dispatched. Opening it twice would report the id as reused.
            loop_::open_answer(&self.answers, &call)?;
            // The call runs in its own task, like any other.
            self.dispatch(&call)?;
        }
        Ok(())
    }

    /// Starts a call, parking its future and polling once.
    ///
    /// Every call goes through the task set, including the ones that finish
    /// immediately. Doing that means there is one path, not two: a capability that
    /// answers synchronously simply completes on the first poll, and one that waits is
    /// already in the right place to be resumed. Branching on the first poll instead
    /// would duplicate the reply-encoding logic and, worse, would have to consume the
    /// future to find out whether it was ready.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the target cannot be resolved or the task set is
    ///   poisoned.
    /// - Propagates frame-build errors from the parked call's encoding.
    fn dispatch(&self, call: &crate::loop_::Call) -> Result<Dispatched> {
        let capability = self.resolve_target(call)?;
        // The params' capability table is the half of a call that a message cannot carry:
        // the wire holds indices, and this is what turns each into a callable object. A
        // dispatcher that skipped it would hand the callee params whose indices name
        // nothing — which is exactly what happened before this existed.
        let slots = self.resolve_cap_slots(&call.params.cap_slots)?;
        // Watches whether the handler keeps one of these capabilities past the call, so
        // the reply can tell the caller not to free its export. Built before the slots
        // move into the params, because it needs their reference counts as a baseline.
        let retention = RetentionProbe::new(&call.params.cap_slots, &slots);
        let params = crate::Params::with_root(
            Arc::clone(&call.params.bytes),
            crate::CapTable::from_slots(slots),
            call.params.root_location,
        )?;
        let question = call.question_id;
        let mut future = capability.call(call.interface_id, call.method, params);

        // One poll before spawning. A capability that answers without waiting — an
        // in-process service, the common case — is finished here, on this frame, without
        // handing the work to another task and waiting to be scheduled back. Measured at
        // roughly a tenfold difference in `bench/rpc_bench.rs`; see its `framing` line
        // for the floor this used to sit at.
        //
        // A future that is not ready is spawned exactly as before: the poll is free for
        // it because it had to be polled at least once anyway, and a waker that does
        // nothing costs nothing.
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        if let std::task::Poll::Ready(result) = future.as_mut().poll(&mut cx) {
            // Drop the future before probing: it may still hold the `Params`, and a
            // retained capability is only visible once that reference is gone.
            drop(future);
            let retain_param_caps = retention.any_retained();
            let outcome = self.complete_call(question, result, retain_param_caps);
            if let Err(error) = self.record_outcome(outcome) {
                eprintln!("call {question} could not be answered: {error}");
            }
            return Ok(Dispatched::Suspended);
        }

        // The task owns everything it needs: the question, the capability's future and
        // the connection's tables. Cloning the connection is cheap (every field is a
        // reference-counted handle) and is what lets the task encode its own reply.
        let this = self.clone();
        self.tasks.spawn(question, async move {
            let result = future.await;
            // The future has completed and dropped its `Params`; a capability still
            // held at its baseline was kept by the handler.
            let retain_param_caps = retention.any_retained();
            let outcome = this.complete_call(question, result, retain_param_caps);
            // The task owns its own bookkeeping: nothing polls the table, so it clears
            // itself. Doing it before recording keeps `has_question` honest for a
            // `Finish` that arrives during the encoding.
            let _ = this.tasks.finished(question);
            if let Err(error) = this.record_outcome(outcome) {
                eprintln!("call {question} could not be answered: {error}");
            }
        })?;
        Ok(Dispatched::Suspended)
    }

    /// Records a finished call's answer and queues its reply.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the answer id is no longer open, which means a
    ///   `Finish` arrived first and the peer stopped caring.
    fn record_outcome(&self, outcome: crate::tasks::CallOutcome) -> Result<()> {
        if self.answers.get(outcome.question)?.is_none() {
            return Err(Error::BuildFailed("the answer was finished already"));
        }
        // The result is recorded either way: a `yourself` answer still holds it, and
        // that is exactly what a later `takeFromOtherQuestion` picks up.
        self.answers
            .send_return_full(outcome.question, outcome.export, outcome.retained)?;
        // A capability may have been returned, which could unblock calls the peer
        // deferred on this answer. A call asking for `yourself` still gets its
        // pipelined calls dispatched: they were promised against this answer, and the
        // results are here.
        self.drain_deferred(outcome.question)?;

        let redirects = self
            .answers
            .get(outcome.question)?
            .is_some_and(|answer| answer.redirects_results());
        if redirects {
            // `sendResultsTo.yourself` asked for the results to stay here. The caller
            // will collect them with a `takeFromOtherQuestion`, so the reply is not
            // sent — but a take that arrived first is owed one now.
            for take in self.answers.take_pending_takes(outcome.question)? {
                if let Some(frame) = self.forward_taken(take, outcome.question)? {
                    self.queue_outbound(frame)?;
                }
            }
            return Ok(());
        }
        // One queue for everything the connection wants sent. Keeping replies in a
        // second queue meant `next_outbound` had to drain both and could still miss
        // one; there is no reason for the split — a reply and a callback's call go to
        // the same place.
        self.queue_outbound(outcome.reply)?;
        Ok(())
    }

    /// Encodes a finished call's outcome and records it in the answer table.
    fn complete_call(
        &self,
        question: QuestionId,
        result: Result<crate::Results>,
        retain_param_caps: bool,
    ) -> crate::tasks::CallOutcome {
        match self.encode_outcome(question, result, retain_param_caps) {
            Ok(outcome) => outcome,
            // Encoding cannot leave the peer without a reply, so a failure becomes an
            // exception return rather than silence.
            Err(error) => crate::tasks::CallOutcome {
                question,
                reply: wire::exception_return_with_release(
                    question,
                    &error.to_string(),
                    !retain_param_caps,
                )
                .unwrap_or_else(|_| std::sync::Arc::new(Vec::new())),
                export: None,
                retained: None,
            },
        }
    }

    fn encode_outcome(
        &self,
        question: QuestionId,
        result: Result<crate::Results>,
        retain_param_caps: bool,
    ) -> Result<crate::tasks::CallOutcome> {
        // The callee kept a param capability iff the caller must keep its export. `true`
        // releases; `false` keeps. See `RetentionProbe`.
        let release_param_caps = !retain_param_caps;
        let (reply, export, retained) = match result {
            Ok(results) => match self.encode_results(question, &results, release_param_caps) {
                Ok(parts) => parts,
                // A result the peer could not interpret is reported as a call failure.
                Err(error) => (
                    wire::exception_return_with_release(
                        question,
                        &error.to_string(),
                        release_param_caps,
                    )?,
                    None,
                    None,
                ),
            },
            Err(error) => (
                wire::exception_return_with_release(
                    question,
                    &error.to_string(),
                    release_param_caps,
                )?,
                None,
                None,
            ),
        };
        Ok(crate::tasks::CallOutcome {
            question,
            reply,
            export,
            retained,
        })
    }

    /// The descriptors that send `table`'s entries to the peer.
    ///
    /// A `Capability::describe` answer is used verbatim — an import returned to its own
    /// source must stay one hop away. Everything else is exported here, because the
    /// peer needs an id it can call back on.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the export table's lock is poisoned.
    fn describe_cap_table(
        &self,
        table: &crate::CapTable,
    ) -> Result<(Vec<wire::CapDescriptor>, Vec<u32>)> {
        let mut descriptors = Vec::with_capacity(table.len());
        // The exports this table needed. They are what `releaseParamCaps` frees, so
        // they are reported alongside rather than recomputed later — by then the
        // descriptors have been copied into the frame and are not readable.
        let mut exports = Vec::new();
        for index in 0..table.len() {
            let index = u32::try_from(index).map_err(|_| Error::BuildFailed("index too large"))?;
            let Some(capability) = table.get(index) else {
                // A null descriptor is a legal table entry, so it stays in place.
                descriptors.push(wire::CapDescriptor::None);
                continue;
            };
            // A failure to describe leaves a `none` slot rather than aborting the whole
            // call: the callee sees "no capability" instead of a wrong object.
            match self.describe_one(capability) {
                Ok(wire::CapDescriptor::SenderHosted(id)) => {
                    exports.push(id);
                    descriptors.push(wire::CapDescriptor::SenderHosted(id));
                }
                // A `receiverHosted` name is the *peer's* export, so this side owns
                // nothing to release later.
                Ok(descriptor) => descriptors.push(descriptor),
                Err(_) => descriptors.push(wire::CapDescriptor::None),
            }
        }
        Ok((descriptors, exports))
    }

    /// Advances parked calls and returns the replies that became ready.
    ///
    /// The transport calls this between incoming frames (or whenever its own timer or
    /// I/O says something may have changed). Replies from earlier calls that finished
    /// in the background are delivered here too, so nothing is ever held indefinitely
    /// without a way to ask for it.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when a lock is poisoned, or when a finished call's
    ///   answer id is no longer open.
    pub fn poll_tasks(&self) -> Result<Vec<Arc<Vec<u8>>>> {
        // Calls now run in their own tokio tasks, so there is nothing to advance here.
        // What they produced is already queued; this only empties the queue.
        let queued = self.take_outbound()?;
        if !queued.is_empty() {
            // A waiter that registered before this drain would otherwise sleep on: the
            // notification it wants was for these frames.
            self.wake.notify_waiters();
        }
        Ok(queued)
    }

    /// Takes the frames `Capability::call` queued, without advancing any task.
    ///
    /// A transport calls this every loop: an application's callback may have run in
    /// its own task, so its `Call` is not attached to any inbound frame.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the queue's lock is poisoned.
    pub fn take_outbound(&self) -> Result<Vec<Arc<Vec<u8>>>> {
        let mut queued = self
            .outbound
            .lock()
            .map_err(|_| Error::BuildFailed("outbound queue is poisoned"))?;
        Ok(core::mem::take(&mut *queued))
    }

    /// Awaits the next frame the connection wants sent.
    ///
    /// A transport races this against reading the socket. A call that finished in its
    /// own task, or a capability invoked from a server method, produces its frame
    /// without any inbound frame to attach it to, so there is nothing to return it from.
    ///
    /// Returns `None` when the wake notification is closed, which only happens when the
    /// connection is dropped.
    pub async fn next_outbound(&self) -> Option<Arc<Vec<u8>>> {
        loop {
            // Registering before checking is what makes this race-free: a frame queued
            // between the check and the await would otherwise be waited on forever.
            let notified = self.wake.notified();
            let mut queued = self.poll_tasks().ok()?;
            if !queued.is_empty() {
                // Only the first goes out now. The rest go back to the front of the
                // queue: a drain that produced three frames used to send one and drop
                // two, which is why a burst of answers could stall a connection.
                let first = queued.remove(0);
                if !queued.is_empty() {
                    self.outbound
                        .lock()
                        .map_err(|_| Error::BuildFailed("outbound queue is poisoned"))
                        .ok()?
                        .splice(0..0, queued);
                }
                return Some(first);
            }
            notified.await;
        }
    }

    /// What `promise_id` resolved to, if it has.
    ///
    /// # Errors
    /// A poisoned lock reports no redirect, which makes the call address the original
    /// id — the same behaviour as an unresolved promise, so the failure degrades to what
    /// the peer would have seen anyway.
    fn redirect_of(&self, promise_id: u32) -> Option<Redirect> {
        self.redirects
            .lock()
            .ok()
            .and_then(|table| table.get(&promise_id).cloned())
    }

    /// Records that `promise_id` became `target`.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the redirect table's lock is poisoned.
    fn record_redirect(&self, promise_id: u32, target: Redirect) -> Result<()> {
        self.redirects
            .lock()
            .map_err(|_| Error::BuildFailed("the redirect table is poisoned"))?
            .insert(promise_id, target);
        Ok(())
    }

    /// Registers a waiter for `question`, so a `Return` can reach it.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the pending table's lock is poisoned.
    fn wait_for(&self, question: QuestionId) -> Result<()> {
        let mut pending = self
            .pending
            .lock()
            .map_err(|_| Error::BuildFailed("pending replies are poisoned"))?;
        pending.insert(
            question,
            PendingReply {
                waker: None,
                result: None,
            },
        );
        Ok(())
    }

    /// Queues a frame for the transport.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the queue's lock is poisoned.
    fn queue_outbound(&self, frame: Arc<Vec<u8>>) -> Result<()> {
        self.outbound
            .lock()
            .map_err(|_| Error::BuildFailed("outbound queue is poisoned"))?
            .push(frame);
        // The transport may be waiting on `next_outbound`, which has no other reason
        // to wake: this frame was not produced by an inbound one.
        self.wake.notify_waiters();
        Ok(())
    }

    /// Releases the exports a call's params needed, once the peer says it is done.
    ///
    /// `Call.releaseParamCaps` is the sender's blanket statement that it released every
    /// capability it passed in, and it is the *only* notice this side gets: a level-0
    /// peer never sends individual `Release` messages for them. Skipping this leaves
    /// one export per capability per call in the table for the life of the connection —
    /// the same shape of leak `releaseResultCaps` had, and it compounds because every
    /// call that passes a callback adds to it.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the export table's lock is poisoned.
    fn release_param_exports(&self, ret: &Return) -> Result<()> {
        let question_id = match ret {
            // Both payload-carrying forms are the same rule: the flag says whether the
            // callee let go, and a handler that kept a callback and then failed clears
            // it just like one that returned results.
            Return::Results {
                question_id,
                release_param_caps,
                ..
            }
            | Return::Exception {
                question_id,
                release_param_caps,
                ..
            } => {
                if !*release_param_caps {
                    return Ok(());
                }
                *question_id
            }
            // These carry no `releaseParamCaps` of their own here: `canceled` and
            // `resultsSentElsewhere` complete the question without a payload, and the
            // remaining forms are answered elsewhere with their own lifetime rules.
            Return::Canceled { question_id }
            | Return::ResultsSentElsewhere { question_id }
            | Return::TakeFromOtherQuestion { question_id, .. }
            | Return::AwaitFromThirdParty { question_id } => *question_id,
        };
        let Ok(Some(question)) = self.questions.get(question_id) else {
            // The question was already finished; its exports went with it.
            return Ok(());
        };
        for &export in question.param_exports() {
            self.exports.release(export, 1)?;
        }
        Ok(())
    }

    /// Answers a `takeFromOtherQuestion` by moving another answer's result here.
    ///
    /// The protocol's tail-call form: this side sent a `Call` with
    /// `sendResultsTo.yourself`, so the callee held the results instead of returning
    /// them; that `Return` said `takeFromOtherQuestion` and named the call it wants
    /// them from. Moving the bytes is the whole operation — they were produced here and
    /// never left, which is why this costs no round trip.
    ///
    /// Returns the frame to send, or `None` when the other answer has no result yet.
    /// The caller decides where it goes: a take arriving on its own frame belongs in
    /// that frame's reply, while one recorded earlier is queued for the transport.
    /// The protocol allows that order, though a sender that already saw its own return
    /// leaves nothing to wait for.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the other answer is unknown, which means the peer
    ///   named an answer this side never produced.
    fn forward_taken(
        &self,
        question_id: QuestionId,
        other: QuestionId,
    ) -> Result<Option<Arc<Vec<u8>>>> {
        if !self.answers.note_take(other, question_id)? {
            // The result has not landed. `note_take` recorded the request, so it will
            // be answered when it does; sending nothing now is the whole response.
            return Ok(None);
        }
        let result = self.answers.take_result(other)?;
        Ok(match result {
            Some(result) => {
                // The frame carries the *other* answer's exports as its capability
                // table: those are the objects the result's indices name.
                Some(wire::results_return(
                    question_id,
                    &result.bytes,
                    &result.caps,
                )?)
            }
            None => None,
        })
    }

    /// Records a `Return` for a question a [`Cap`] asked, waking its waiter.
    ///
    /// The payload is resolved into a [`crate::Results`] here rather than at the waiter,
    /// because that needs this connection's export and answer tables.
    ///
    /// # Errors
    /// - Propagates payload decoding errors.
    fn deliver_reply(&self, ret: &Return) -> Result<()> {
        let question_id = match ret {
            Return::Results { question_id, .. }
            | Return::Exception { question_id, .. }
            | Return::Canceled { question_id }
            | Return::ResultsSentElsewhere { question_id }
            | Return::TakeFromOtherQuestion { question_id, .. }
            | Return::AwaitFromThirdParty { question_id } => *question_id,
        };
        let result = match ret {
            Return::Results { payload, .. } => {
                let slots = self.resolve_cap_slots(&payload.cap_slots)?;
                crate::Results::with_root(
                    Arc::clone(&payload.bytes),
                    crate::CapTable::from_slots(slots),
                    payload.root_location,
                )
            }
            Return::Exception {
                reason, retryable, ..
            } => {
                // `Error` is `Copy` and shared with the no-heap build, so the peer's
                // text cannot travel with it; printing it here keeps the one thing that
                // says which call failed. The *kind* does travel: whether the peer
                // expects the failure to recur is the one thing a caller can act on.
                eprintln!("remote exception: {reason}");
                Err(if *retryable {
                    Error::RemoteTransient
                } else {
                    Error::RemoteRecurring
                })
            }
            // `resultsSentElsewhere` is a **success** with no payload: this question
            // was forwarded with `sendResultsTo.yourself`, so the results went to
            // whoever collects them, not here. Reporting it as an error would turn a
            // completed tail call into a failure.
            //
            // `canceled` is also a completion, not a failure: the peer stopped waiting
            // for this call, which is what it asks for by sending `Finish` first. A
            // caller that sees it should treat the call as abandoned, so an empty result
            // is the honest payload — there is nothing to carry and nothing to report.
            Return::ResultsSentElsewhere { .. } | Return::Canceled { .. } => {
                let mut builder = capnp::message::Builder::new_default();
                builder.init_root_struct(0, 0)?;
                crate::Results::new(Arc::new(builder.to_bytes()?))
            }
            // `awaitFromThirdParty` needs a third vat, which this level does not have.
            _ => Err(Error::BuildFailed("the return variant is not supported")),
        };
        let waker = {
            let mut pending = self
                .pending
                .lock()
                .map_err(|_| Error::BuildFailed("pending replies are poisoned"))?;
            let Some(entry) = pending.get_mut(&question_id) else {
                // The caller may have dropped its future; the answer is simply
                // discarded, which is what dropping a call means.
                return Ok(());
            };
            entry.result = Some(result);
            entry.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
        Ok(())
    }

    /// Turns a payload's wire slots into callable objects.
    ///
    /// Each direction resolves against a different table, which is why the slot keeps
    /// it: `senderHosted` is an import (a [`Cap`] on the peer's export), while
    /// `receiverHosted` names one of **this** side's exports and resolves locally. A
    /// `receiverAnswer` is looked up in this side's answer table.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when a slot names an export this side does not hold.
    fn resolve_cap_slots(
        &self,
        slots: &[crate::loop_::CapSlot],
    ) -> Result<Vec<Option<Arc<dyn Capability>>>> {
        use crate::loop_::CapSlot;

        let mut out = Vec::with_capacity(slots.len());
        for slot in slots {
            out.push(match slot {
                // A null descriptor and a form this level does not implement
                // (`thirdPartyHosted`) both mean "no capability in this slot". The
                // entry stays, because every later index depends on its position.
                CapSlot::None | CapSlot::Unsupported => None,
                // The peer hosts it, so calling it means sending a frame: that is
                // exactly what `Cap` is.
                CapSlot::PeerHosted(id) => {
                    Some(Arc::new(self.capability(*id)) as Arc<dyn Capability>)
                }
                // This side hosts it. `receiverHosted` is how the peer hands back a
                // capability it received from us, so the export table is authoritative.
                CapSlot::LocalHosted { id, .. } => Some(self.exports.get(*id)?),
                // A capability inside an answer this side holds: the same resolution a
                // pipelined call uses, including the transform.
                CapSlot::PeerAnswer {
                    question_id,
                    transform,
                } => {
                    self.pipeline.note(*question_id)?;
                    match self
                        .pipeline
                        .resolve(&self.answers, *question_id, transform)?
                    {
                        PromiseResult::Capability(export_id) => Some(self.exports.get(export_id)?),
                        PromiseResult::Retained(result) => {
                            let index = crate::walk::capability_at(&result, transform)?;
                            let slot = usize::try_from(index)
                                .map_err(|_| Error::BuildFailed("capability index too large"))?;
                            let export_id = result.caps.get(slot).copied().ok_or(
                                Error::BuildFailed("result names an undescribed capability"),
                            )?;
                            Some(self.exports.get(export_id)?)
                        }
                        // A promised capability that has not resolved yet cannot be
                        // handed to a callee: it would need a broken-capability
                        // placeholder, and refusing is more honest than a call that
                        // silently goes nowhere.
                        PromiseResult::NoResult | PromiseResult::Pending => {
                            return Err(Error::BuildFailed(
                                "promised capability inside params has not resolved",
                            ));
                        }
                        PromiseResult::UnknownAnswer => {
                            return Err(Error::BuildFailed(
                                "params name an unknown promised answer",
                            ));
                        }
                    }
                }
            });
        }
        Ok(out)
    }

    /// Encodes a successful call's results, exporting the capabilities they name.
    ///
    /// The result's capability table is what makes its pointer indices meaningful.
    /// Each entry is exported so the peer receives a descriptor it can resolve; the
    /// exports are returned in table order, which is the order the payload's
    /// `capTable` describes.
    ///
    /// The root capability, if there is one, is also recorded for the answer table:
    /// that is what a pipelined call on this answer resolves to.
    fn encode_results(
        &self,
        question_id: QuestionId,
        results: &crate::Results,
        release_param_caps: bool,
    ) -> Result<(
        Arc<Vec<u8>>,
        Option<u32>,
        Option<crate::tables::AnswerResult>,
    )> {
        let mut exports = Vec::with_capacity(results.cap_table().len());
        for index in 0..results.cap_table().len() {
            let index = u32::try_from(index).map_err(|_| Error::BuildFailed("index too large"))?;
            let capability = results
                .cap_table()
                .get(index)
                .ok_or(Error::BuildFailed("result capability table has a gap"))?;
            exports.push(self.exports.export(capability)?);
        }
        // The payload's content indices address these slots, so the root capability
        // is the first entry when the root itself is a capability.
        let root_export = Self::root_capability_export(results, &exports)?;
        let reply = wire::results_return_with_release(
            question_id,
            results.bytes(),
            &exports,
            release_param_caps,
        )?;
        // The retained copy is the *content* the peer received, which is the root
        // object of the results message. Keeping the original bytes is what makes a
        // later transform resolvable, and `exports` says which capability each
        // content index became.
        let retained = crate::tables::AnswerResult {
            bytes: results.bytes_arc(),
            caps: exports.clone(),
        };
        Ok((reply, root_export, Some(retained)))
    }

    /// The export naming `results`' root capability, if its root is one.
    ///
    /// The content's root index is 0 by construction in `wire::results_return`, so a
    /// root capability is the table's first entry. A root that is a struct has no
    /// capability at index 0 and yields `None`.
    fn root_capability_export(results: &crate::Results, exports: &[u32]) -> Result<Option<u32>> {
        let reader = results.reader()?;
        let mut budget = capnp::message::Budget::new(usize::MAX);
        let root = reader.root(&mut budget)?;
        if root.pointer_count() == 0 {
            return Ok(None);
        }
        let ptr_word = root
            .word_index()
            .checked_add(root.data_size_words())
            .ok_or(Error::BuildFailed("result root has no pointer section"))?;
        match capnp::wire::capability_index(&reader, root.segment_id(), ptr_word) {
            Ok(Some(index)) => {
                // The root capability is table slot 0 only when the content's index
                // agrees; anything else means the result refers to a capability it
                // did not describe.
                if index == 0 {
                    Ok(exports.first().copied())
                } else {
                    Err(Error::BuildFailed(
                        "result root names a capability its table does not describe",
                    ))
                }
            }
            Ok(None) | Err(_) => Ok(None),
        }
    }

    /// Finds the capability a call names.
    fn resolve_target(&self, call: &crate::loop_::Call) -> Result<Arc<dyn Capability>> {
        match &call.target {
            // `importedCap` names one of the exports this side sent.
            crate::loop_::Target::ImportedCap(export_id) => self.exports.get(*export_id),
            // A promised answer resolves through the capability its question returned.
            crate::loop_::Target::PromisedAnswer {
                question_id,
                transform,
            } => {
                self.pipeline.note(*question_id)?;
                match self
                    .pipeline
                    .resolve(&self.answers, *question_id, transform)?
                {
                    PromiseResult::Capability(export_id) => self.exports.get(export_id),
                    // The result is a struct and the transform selects a capability
                    // inside it. The retained result is walked here, where the export
                    // table is at hand.
                    PromiseResult::Retained(result) => {
                        let index = crate::walk::capability_at(&result, transform)?;
                        let slot = usize::try_from(index)
                            .map_err(|_| Error::BuildFailed("capability index too large"))?;
                        let export_id =
                            result.caps.get(slot).copied().ok_or(Error::BuildFailed(
                                "result names an undescribed capability",
                            ))?;
                        self.exports.get(export_id)
                    }
                    PromiseResult::NoResult => Err(Error::BuildFailed(
                        "promised answer's result has no capability",
                    )),
                    // The call legitimately arrived before the answer exists. Queueing
                    // it needs a task set, so it is reported rather than dropped.
                    PromiseResult::Pending => {
                        Err(Error::BuildFailed("promised answer has not resolved yet"))
                    }
                    PromiseResult::UnknownAnswer => Err(Error::BuildFailed(
                        "promised answer names an unknown question",
                    )),
                }
            }
            crate::loop_::Target::Unknown => {
                Err(Error::BuildFailed("call target is not understood"))
            }
        }
    }

    /// Encodes the `Finish` that completes a question.
    /// Encodes the `Finish` that completes a question, or `None` when none is owed.
    ///
    /// `None` is not a failure: a caller that set `onlyPromisePipeline` told this side
    /// it will not wait for a `Return`, so no `Finish` is expected either. This used to
    /// be an `unreachable!()` inside a `map`, which panicked on exactly that case.
    fn finish_reply(&self, ret: &Return) -> Result<Option<Arc<Vec<u8>>>> {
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
            return Ok(None);
        }
        // `releaseResultCaps` says the **caller** is done with the capabilities the
        // result carried, so the callee may drop its exports.
        //
        // A caller that intends to call a returned capability must keep it, so the
        // flag is cleared. This was impossible to get right until the field's encoding
        // was: `releaseResultCaps` defaults to `true`, and Cap'n Proto stores
        // `value XOR default`, so writing the logical `false` as a zero bit told the
        // peer to release — and the next call was answered with "Message target is not
        // a current export ID". The bit is now masked, so `false` means false.
        Ok(Some(wire::finish_with(question_id, false)?))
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
// Miri cannot build tokio's I/O reactor (`kqueue` on macOS), so tests that need a
// runtime cannot run under it. Everything the RPC layer does with bytes — framing,
// tables, wire construction — lives in tests that need no runtime at all.
#[cfg(all(test, not(miri)))]
mod tests {
    use super::*;
    use crate::Results;
    use capnp::message::Budget;
    use core::future::Future;
    use core::pin::Pin;
    use core::task::{Context, Poll};
    use std::sync::atomic::{AtomicBool, Ordering};

    fn assert_send_sync<T: Send + Sync>() {}

    /// A pipelined call naming an answer this side does not hold is not deferred.
    ///
    /// A peer may address a `PromisedAnswer` whose question the callee never saw: a
    /// level-0 peer forwards whatever it was given, and a stale reference arrives after
    /// the answer is gone. Treating those as "pending" would queue a call that nothing
    /// will ever drain, and looking the answer up unguarded would panic on a message
    /// from the network — the one place a panic must not happen.
    #[tokio::test(flavor = "current_thread")]
    async fn a_pipelined_call_to_an_unknown_answer_is_not_deferred() {
        let connection = Connection::new(None);

        // Question 99 was never opened on this side.
        let bytes = wire::promised_call_frame(2, 99, 0, 0).unwrap();
        let kind = MessageKind::from_frame_bytes(&bytes).unwrap();
        let crate::loop_::Inbound::Call(call) = crate::loop_::receive(kind, &bytes).unwrap()
        else {
            panic!("expected a call");
        };

        // The call must not be deferred, must not panic, and must not create an entry.
        assert!(
            !connection.defer_if_pending(&call).expect("no error"),
            "an unknown answer must not be deferred"
        );
        assert!(
            connection.answers.get(99).unwrap().is_none(),
            "no answer entry may be created for a question this side never opened"
        );
    }

    /// `next_outbound` with a deadline.
    ///
    /// `next_outbound` waits for the connection to produce a frame, and a regression
    /// that stops producing one makes it wait forever — the suite then hangs instead of
    /// failing, and a CI job reports a timeout six hours later with no test name. A
    /// mutation sweep hit exactly that: dropping the answer-slot opening in
    /// `drain_deferred` left this test blocked indefinitely.
    ///
    /// Five seconds is far beyond the microseconds these tests actually take, so a
    /// timeout here means "no frame will ever arrive", not "the machine was busy".
    async fn next_outbound_within(connection: &Connection, what: &str) -> Arc<Vec<u8>> {
        tokio::time::timeout(std::time::Duration::from_secs(5), connection.next_outbound())
            .await
            .unwrap_or_else(|_| panic!("no frame: {what}"))
            .expect(what)
    }



    /// A capability that answers every method with a fixed exception, so a call round
    /// trip is observable without needing result values.
    struct Refuser;

    #[async_trait::async_trait]
    impl Capability for Refuser {
        fn id(&self) -> u64 {
            1
        }

        async fn call(
            self: Arc<Self>,
            _interface_id: u64,
            _method: u16,
            _params: crate::Params,
        ) -> Result<Results> {
            Err(Error::BuildFailed("refused"))
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn connection_is_send_and_sync() {
        assert_send_sync::<Connection>();
    }

    /// A bootstrap question is allocated before its frame is sent, so the return has
    /// somewhere to land.
    #[tokio::test(flavor = "current_thread")]
    async fn start_bootstrap_allocates_a_question() {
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
    #[tokio::test(flavor = "current_thread")]
    async fn bootstrap_round_trip_between_two_connections() {
        let server = Connection::new(Some(Arc::new(Refuser)));
        let client = Connection::new(None);

        // Client asks.
        let (question_id, request) = client.start_bootstrap().unwrap();
        // Server answers: this opens an answer and exports the capability.
        let replies = server.handle(&request).unwrap();
        assert_eq!(replies.len(), 1, "one return");
        assert_eq!(
            server.exports.len().unwrap(),
            1,
            "the capability is exported"
        );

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
        assert_eq!(
            server.handle(&replies[0]).unwrap(),
            Vec::<Arc<Vec<u8>>>::new()
        );
        assert!(server.answers.is_empty().unwrap(), "answer released");
    }

    /// The bootstrap return names a capability the peer can then call.
    #[tokio::test(flavor = "current_thread")]
    async fn bootstrap_return_names_the_export() {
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
    #[tokio::test(flavor = "current_thread")]
    async fn release_drops_the_export() {
        let server = Connection::new(Some(Arc::new(Refuser)));
        let client = Connection::new(None);
        let (_id, request) = client.start_bootstrap().unwrap();
        let replies = server.handle(&request).unwrap();
        let _ = client.handle(&replies[0]).unwrap();

        assert_eq!(server.exports.len().unwrap(), 1);
        let release = wire::release_frame(0, 1).unwrap();
        assert_eq!(
            server.handle(&release).unwrap(),
            Vec::<Arc<Vec<u8>>>::new()
        );
        assert!(server.exports.is_empty().unwrap(), "export is gone");
        // Releasing again is a violation, not a silent no-op.
        assert!(server.handle(&release).is_err());
    }

    /// A `Finish` for an unknown answer is ignorable: the peer may not have seen the
    /// return, or the two messages crossed.
    #[tokio::test(flavor = "current_thread")]
    async fn finish_for_unknown_answer_is_ignored() {
        let connection = Connection::new(None);
        let finish = wire::finish_frame(42).unwrap();
        assert_eq!(
            connection.handle(&finish).unwrap(),
            Vec::<Arc<Vec<u8>>>::new()
        );
    }

    /// A `senderLoopback` disembargo is answered with a `receiverLoopback` carrying the
    /// same target and id.
    ///
    /// The answer frame is the whole response: this side dispatches every call on a
    /// promise before it sends that promise's `Return`, so no pipelined call can still
    /// be in flight when the embargo arrives. The test pins that the reply goes out at
    /// all and that it matches what was asked, since a peer waiting for the echo of a
    /// different (target, id) would wait forever.
    #[tokio::test(flavor = "current_thread")]
    async fn a_disembargo_is_answered_with_a_matching_receiver_loopback() {
        let connection = Connection::new(None);
        let request = wire::disembargo_sender_frame(Some(4), None, 21).unwrap();
        let replies = connection.handle(&request).unwrap();
        assert_eq!(replies.len(), 1, "the echo is the only thing to send");

        let reader = capnp::message::Reader::new(&replies[0]).unwrap();
        let mut budget = Budget::new(64);
        let root = reader.root(&mut budget).unwrap();
        let msg = wire::rpc_capnp::message::Reader { reader: root };
        let disembargo = msg.get_disembargo(&mut budget).unwrap();

        let target = disembargo.get_target(&mut budget).unwrap();
        let promised = target.get_promised_answer(&mut budget).unwrap();
        assert_eq!(promised.get_question_id(), 4, "the same promise");
        let context = disembargo.get_context();
        assert_eq!(
            context.which(),
            Some(wire::rpc_capnp::disembargo::context::ContextWhich::ReceiverLoopback)
        );
        assert_eq!(context.get_receiver_loopback(), 21, "the same id");
    }

    /// A call to an export is dispatched, and a capability that fails produces an
    /// exception return rather than silence.
#[tokio::test(flavor = "multi_thread")]
    async fn failing_call_returns_an_exception() {
        let server = Connection::new(Some(Arc::new(Refuser)));
        let client = Connection::new(None);
        let (_id, request) = client.start_bootstrap().unwrap();
        let replies = server.handle(&request).unwrap();
        let _ = client.handle(&replies[0]).unwrap();

        // A call addressed to export 0.
        let call = wire::call_frame(1, 0, 0, 0).unwrap();
        server.handle(&call).unwrap();
        let replies = [next_outbound_within(&server, "the call was answered").await];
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

    #[async_trait::async_trait]
    impl Capability for Answerer {
        fn id(&self) -> u64 {
            2
        }

        async fn call(
            self: Arc<Self>,
            _interface_id: u64,
            method: u16,
            _params: crate::Params,
        ) -> Result<Results> {
            if method != 0 {
                return Err(Error::BuildFailed("unknown method"));
            }
            // A result message: one data word holding the value.
            let mut builder = capnp::message::Builder::new_default();
            let root = builder.init_root_struct(1, 0)?;
            root.set_u32(builder.arena_mut(), 0, self.value)?;
            Results::new(Arc::new(builder.to_bytes()?))
        }
    }

    /// A call's result value must arrive at the caller: the whole point of the
    /// cross-message copy this layer now performs.
#[tokio::test(flavor = "multi_thread")]
    async fn call_results_carry_their_values() {
        let server = Connection::new(Some(Arc::new(Answerer { value: 0xfeed })));
        let client = Connection::new(None);

        let (_id, request) = client.start_bootstrap().unwrap();
        let replies = server.handle(&request).unwrap();
        let _ = client.handle(&replies[0]).unwrap();

        let call = wire::call_frame(1, 0, 0, 0).unwrap();
        server.handle(&call).unwrap();
        let replies = [next_outbound_within(&server, "the call was answered").await];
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

    /// The point of pipelining: a call addressed to a promised answer reaches the
    /// capability the answer returned.
    ///
    /// The server answers a bootstrap question and exports its capability. The client
    /// then addresses a call to *that answer* — before it has even read the return —
    /// and the call reaches the same capability.
#[tokio::test(flavor = "multi_thread")]
    async fn pipelined_call_reaches_the_bootstrap_capability() {
        let server = Connection::new(Some(Arc::new(Answerer { value: 0xcafe })));
        let client = Connection::new(None);

        // The bootstrap question: the server answers and records the export.
        let (bootstrap_question, request) = client.start_bootstrap().unwrap();
        let _ = server.handle(&request).unwrap();
        assert_eq!(
            server
                .answers
                .get(bootstrap_question)
                .unwrap()
                .unwrap()
                .result_export(),
            Some(0),
            "the answer recorded the capability it returned"
        );

        // A call addressed to the bootstrap answer, empty transform: the level-0 form.
        let call = wire::promised_answer_call_frame(1, bootstrap_question, 0).unwrap();
        server.handle(&call).unwrap();
        let replies = [next_outbound_within(&server, "the call was answered").await];
        assert_eq!(replies.len(), 1);

        let frame = wire::Frame::parse(replies[0].clone()).unwrap();
        let reader = frame.reader().unwrap();
        let mut budget = capnp::message::Budget::new(256);
        let root = reader.root(&mut budget).unwrap();
        let msg = wire::rpc_capnp::message::Reader { reader: root };
        let ret = msg.get_return(&mut budget).unwrap();
        assert_eq!(ret.get_answer_id(), 1);
        assert_eq!(
            ret.which(),
            Some(wire::rpc_capnp::r#return::ReturnWhich::Results),
            "the pipelined call succeeded"
        );
        let payload = ret.get_results(&mut budget).unwrap();
        let content = payload.reader.get_struct(0, &mut budget).unwrap();
        assert_eq!(
            content.get_u32(0),
            0xcafe,
            "the value came from the capability the answer returned"
        );
    }

    /// A pipelined call that arrives before the answer returns is queued, then
    /// dispatched when the answer appears.
    ///
    /// This is the round trip pipelining exists to save: the peer addresses a
    /// capability it has not received, the call waits, and it runs as soon as the
    /// result exists — with no further message from the peer.
    #[tokio::test(flavor = "current_thread")]
    async fn pipelined_call_before_the_return_is_queued_then_dispatched() {
        let server = Connection::new(Some(Arc::new(Answerer { value: 0xabcd })));
        // An answer that is open but has not returned: the window a pipelined call
        // is allowed to arrive in.
        server.answers.open(8).unwrap();

        let call = wire::promised_answer_call_frame(1, 8, 0).unwrap();
        // Nothing is sent: the call waits for the answer.
        assert_eq!(
            server.handle(&call).unwrap(),
            Vec::<Arc<Vec<u8>>>::new()
        );
        assert_eq!(
            server.answers.get(8).unwrap().unwrap().deferred().len(),
            1,
            "the call is queued on the answer"
        );

        // The answer returns, carrying the capability the queued call addressed.
        server.answers.send_return_with(8, Some(0)).unwrap();
        server
            .exports
            .export(Arc::new(Answerer { value: 0xabcd }))
            .unwrap();

        // The queued call runs in its own task; its reply arrives through the queue.
        server.drain_deferred(8).unwrap();
        let reply = next_outbound_within(&server, "the queued call answered").await;
        let frame = wire::Frame::parse(reply).unwrap();
        let reader = frame.reader().unwrap();
        let mut budget = capnp::message::Budget::new(256);
        let root = reader.root(&mut budget).unwrap();
        let msg = wire::rpc_capnp::message::Reader { reader: root };
        let ret = msg.get_return(&mut budget).unwrap();
        assert_eq!(ret.get_answer_id(), 1, "the queued call's question");
        let payload = ret.get_results(&mut budget).unwrap();
        let content = payload.reader.get_struct(0, &mut budget).unwrap();
        assert_eq!(
            content.get_u32(0),
            0xabcd,
            "it reached the right capability"
        );
    }

    /// A pipelined call on a bootstrap answer that has not returned yet is queued,
    /// and the bootstrap answer's own return unblocks it.
    ///
    /// This is the sequence a real pipelining client produces: it sends `Bootstrap`
    /// and, without waiting, a call addressed to the answer.
    #[tokio::test(flavor = "current_thread")]
    async fn pipelined_call_is_unblocked_by_the_bootstrap_return() {
        let server = Connection::new(Some(Arc::new(Answerer { value: 0x5a5a })));
        let client = Connection::new(None);

        // Send the bootstrap request but do not process the return yet.
        let (bootstrap_question, request) = client.start_bootstrap().unwrap();
        let replies = server.handle(&request).unwrap();
        assert_eq!(replies.len(), 1);

        // Separate scenario: a call addressed to a question the server has opened but
        // not answered. `handle` queues it and sends nothing.
        server.answers.open(20).unwrap();
        let call = wire::promised_answer_call_frame(21, 20, 0).unwrap();
        assert_eq!(
            server.handle(&call).unwrap(),
            Vec::<Arc<Vec<u8>>>::new()
        );

        // The answer returns, and the queued call is dispatched.
        server.answers.send_return_with(20, Some(0)).unwrap();
        server
            .exports
            .export(Arc::new(Answerer { value: 0x5a5a }))
            .unwrap();
        server.drain_deferred(20).unwrap();
        let reply = next_outbound_within(&server, "the queued call answered").await;
        let frame = wire::Frame::parse(reply).unwrap();
        let reader = frame.reader().unwrap();
        let mut budget = capnp::message::Budget::new(256);
        let root = reader.root(&mut budget).unwrap();
        let msg = wire::rpc_capnp::message::Reader { reader: root };
        let ret = msg.get_return(&mut budget).unwrap();
        assert_eq!(ret.get_answer_id(), 21);
        let payload = ret.get_results(&mut budget).unwrap();
        let content = payload.reader.get_struct(0, &mut budget).unwrap();
        assert_eq!(content.get_u32(0), 0x5a5a);
        let _ = bootstrap_question;
    }

    /// Calls on one reference must run in the order they were made.
    #[tokio::test(flavor = "current_thread")]
    async fn deferred_calls_run_in_arrival_order() {
        let server = Connection::new(Some(Arc::new(Answerer { value: 1 })));
        server.answers.open(3).unwrap();
        for question in [10, 11] {
            let call = wire::promised_answer_call_frame(question, 3, 0).unwrap();
            assert_eq!(
                server.handle(&call).unwrap(),
                Vec::<Arc<Vec<u8>>>::new()
            );
        }
        let ids = server.answers.get(3).unwrap().unwrap().deferred().len();
        assert_eq!(ids, 2);

        server.answers.send_return_with(3, Some(0)).unwrap();
        server
            .exports
            .export(Arc::new(Answerer { value: 1 }))
            .unwrap();
        server.drain_deferred(3).unwrap();
        // The first reply out belongs to the first call: the two queued calls still run
        // in arrival order, even though each now runs in its own task.
        let reply = next_outbound_within(&server, "the first call answered").await;
        let first = wire::Frame::parse(reply).unwrap();
        let reader = first.reader().unwrap();
        let mut budget = capnp::message::Budget::new(128);
        let root = reader.root(&mut budget).unwrap();
        let msg = wire::rpc_capnp::message::Reader { reader: root };
        let ret = msg.get_return(&mut budget).unwrap();
        assert_eq!(ret.get_answer_id(), 10, "first made, first answered");
    }

    /// A capability whose method returns a struct holding another capability, which is
    /// how an interface hands out a sub-interface with extra data around it.
    struct Nester;

    #[async_trait::async_trait]
    impl Capability for Nester {
        fn id(&self) -> u64 {
            4
        }

        async fn call(
            self: Arc<Self>,
            _interface_id: u64,
            method: u16,
            _params: crate::Params,
        ) -> Result<Results> {
            if method != 0 {
                return Err(Error::BuildFailed("unknown method"));
            }
            // Result: a struct whose pointer slot 0 holds a capability.
            let mut builder = capnp::message::Builder::new_default();
            let root = builder.init_root_struct(1, 1)?;
            root.set_u32(builder.arena_mut(), 0, 0xbeef)?;
            root.set_capability(builder.arena_mut(), 0, 0)?;
            Results::with_cap_table(
                Arc::new(builder.to_bytes()?),
                crate::CapTable::from_capabilities(vec![
                    Arc::new(Answerer { value: 0x1234 }) as Arc<dyn Capability>
                ]),
            )
        }
    }

    /// A pipelined call whose transform selects a capability inside a result struct.
    ///
    /// This is what transforms exist for: the caller addresses a capability nested in
    /// a result it has not received, by naming pointer fields to follow. The result
    /// has to be retained past the return for this to resolve, which is why the answer
    /// table keeps it.
#[tokio::test(flavor = "multi_thread")]
    async fn transform_selects_a_capability_inside_a_result_struct() {
        let server = Connection::new(Some(Arc::new(Nester)));
        let client = Connection::new(None);

        // Obtain the capability that returns a struct.
        let (_bootstrap_question, request) = client.start_bootstrap().unwrap();
        let replies = server.handle(&request).unwrap();
        let _ = client.handle(&replies[0]).unwrap();

        // Call it: the result is a struct whose slot 0 is a capability. The return is
        // *not* fed to the client: the client never asked this question (the frame was
        // built directly), and the server must retain the result regardless -- which
        // is exactly the window a pipelined call arrives in.
        let call = wire::call_frame(1, 0, 0, 0).unwrap();
        server.handle(&call).unwrap();
        // The first call's own reply is queued; taking it now keeps the transform's
        // answer from being confused with it.
        let _first = next_outbound_within(&server, "the first call answered").await;

        // Now address the nested capability directly, by transform.
        let call = wire::promised_call_frame(2, 1, 0, 0).unwrap();
        server.handle(&call).unwrap();
        let replies = [next_outbound_within(&server, "the call was answered").await];
        assert_eq!(replies.len(), 1);

        let frame = wire::Frame::parse(replies[0].clone()).unwrap();
        let reader = frame.reader().unwrap();
        let mut budget = capnp::message::Budget::new(256);
        let root = reader.root(&mut budget).unwrap();
        let msg = wire::rpc_capnp::message::Reader { reader: root };
        let ret = msg.get_return(&mut budget).unwrap();
        assert_eq!(
            ret.which(),
            Some(wire::rpc_capnp::r#return::ReturnWhich::Results),
            "the pipelined call through the transform succeeded"
        );
        let payload = ret.get_results(&mut budget).unwrap();
        let content = payload.reader.get_struct(0, &mut budget).unwrap();
        assert_eq!(content.get_u32(0), 0x1234, "the nested capability answered");
    }

    /// A transform that runs past the result's pointer slots addresses nothing, so the
    /// call is refused rather than dispatched to some other capability.
    #[tokio::test(flavor = "current_thread")]
    async fn transform_past_the_result_is_refused() {
        let server = Connection::new(Some(Arc::new(Nester)));
        server.answers.open(9).unwrap();
        // A result whose root has no capability at slot 0.
        let mut builder = capnp::message::Builder::new_default();
        let root = builder.init_root_struct(0, 1).unwrap();
        root.init_struct(builder.arena_mut(), 0, 1, 0).unwrap();
        server
            .answers
            .send_return_full(
                9,
                None,
                Some(crate::tables::AnswerResult {
                    bytes: Arc::new(builder.to_bytes().unwrap()),
                    caps: Vec::new(),
                }),
            )
            .unwrap();
        let call = wire::promised_call_frame(1, 9, 0, 0).unwrap();
        let error = server.handle(&call).unwrap_err();
        assert!(
            error.to_string().contains("no capability") || error.to_string().contains("capability"),
            "expected a refusal, got {error}"
        );
    }

    /// `Finish.releaseResultCaps` must free the capabilities the result carried.
    ///
    /// This is where an export leak would show up: a server that hand out one
    /// capability per call would accumulate one export per call forever if the finish
    /// were ignored.
    #[tokio::test(flavor = "current_thread")]
    async fn finish_releases_the_capabilities_a_result_carried() {
        let server = Connection::new(Some(Arc::new(Nester)));
        let client = Connection::new(None);
        let (_bootstrap_question, request) = client.start_bootstrap().unwrap();
        let replies = server.handle(&request).unwrap();
        let _ = client.handle(&replies[0]).unwrap();
        // bootstrap export + the one the result carries
        assert_eq!(server.exports.len().unwrap(), 1, "bootstrap only so far");

        let call = wire::call_frame(1, 0, 0, 0).unwrap();
        let _ = server.handle(&call).unwrap();
        assert_eq!(
            server.exports.len().unwrap(),
            2,
            "the result's capability is exported"
        );

        let finish = wire::finish_frame(1).unwrap();
        let _ = server.handle(&finish).unwrap();
        assert_eq!(
            server.exports.len().unwrap(),
            1,
            "the finish released the result's capability"
        );
    }

    /// A `Finish` with `releaseResultCaps` cleared leaves the export alive, because the
    /// peer said it may still call it.
    #[tokio::test(flavor = "current_thread")]
    async fn finish_without_release_keeps_the_capability() {
        let server = Connection::new(Some(Arc::new(Nester)));
        server.answers.open(2).unwrap();
        server
            .answers
            .send_return_full(
                2,
                None,
                Some(crate::tables::AnswerResult {
                    bytes: Arc::new(vec![0u8; 16]),
                    caps: vec![0],
                }),
            )
            .unwrap();
        let finish = wire::finish_with(2, false).unwrap();
        let _ = server.handle(&finish).unwrap();
        assert_eq!(
            server.exports.len().unwrap(),
            0,
            "export 0 was released above"
        );
    }

    /// A `Finish` clears the promise record for that answer.
    #[tokio::test(flavor = "current_thread")]
    async fn finish_releases_the_pipeline_record() {
        let server = Connection::new(Some(Arc::new(Answerer { value: 1 })));
        let client = Connection::new(None);
        let (bootstrap_question, request) = client.start_bootstrap().unwrap();
        let replies = server.handle(&request).unwrap();

        // Take a promise on the answer.
        let call = wire::promised_answer_call_frame(1, bootstrap_question, 0).unwrap();
        let _ = server.handle(&call).unwrap();
        assert_eq!(server.pipeline.len().unwrap(), 1);

        // The client finishes the bootstrap question.
        let _ = client.handle(&replies[0]).unwrap();
        let finish = wire::finish_frame(bootstrap_question).unwrap();
        let _ = server.handle(&finish).unwrap();
        assert!(
            server.pipeline.is_empty().unwrap(),
            "the finish cleared the promise record"
        );
    }

    /// A capability whose result is itself a capability, which is how an interface
    /// hands out a sub-interface.
    struct Parent;

    #[async_trait::async_trait]
    impl Capability for Parent {
        fn id(&self) -> u64 {
            3
        }

        async fn call(
            self: Arc<Self>,
            _interface_id: u64,
            method: u16,
            _params: crate::Params,
        ) -> Result<Results> {
            if method != 0 {
                return Err(Error::BuildFailed("unknown method"));
            }
            // A result whose root is a capability: one pointer slot, no data.
            let mut builder = capnp::message::Builder::new_default();
            let root = builder.init_root_struct(0, 1)?;
            root.set_capability(builder.arena_mut(), 0, 0)?;
            Results::with_cap_table(
                Arc::new(builder.to_bytes()?),
                crate::CapTable::from_capabilities(vec![
                    Arc::new(Answerer { value: 0xd00d }) as Arc<dyn Capability>
                ]),
            )
        }
    }

    /// A method that returns a capability: the caller learns an export it can then
    /// call. This is the case the capability table makes possible -- without it the
    /// result's index would name a slot the peer has no way to resolve.
#[tokio::test(flavor = "multi_thread")]
    async fn capability_result_is_exported_and_callable() {
        let server = Connection::new(Some(Arc::new(Parent)));
        let client = Connection::new(None);

        // Ask the bootstrap capability for its sub-capability.
        let (_bootstrap_question, request) = client.start_bootstrap().unwrap();
        let replies = server.handle(&request).unwrap();
        let _ = client.handle(&replies[0]).unwrap();

        let call = wire::call_frame(1, 0, 0, 0).unwrap();
        server.handle(&call).unwrap();
        let replies = [next_outbound_within(&server, "the call was answered").await];
        assert_eq!(
            server.exports.len().unwrap(),
            2,
            "bootstrap plus the result"
        );

        // The return must describe the capability rather than merely naming an index.
        let frame = wire::Frame::parse(replies[0].clone()).unwrap();
        let reader = frame.reader().unwrap();
        let mut budget = capnp::message::Budget::new(256);
        let root = reader.root(&mut budget).unwrap();
        let msg = wire::rpc_capnp::message::Reader { reader: root };
        let ret = msg.get_return(&mut budget).unwrap();
        assert_eq!(
            ret.which(),
            Some(wire::rpc_capnp::r#return::ReturnWhich::Results),
            "the call succeeded"
        );
        let payload = ret.get_results(&mut budget).unwrap();
        let table = payload.get_cap_table(&mut budget).unwrap();
        assert_eq!(table.len(), 1, "one capability described");
        let descriptor = table.get(0, &mut budget).unwrap();
        let export_id = descriptor.get_sender_hosted();
        assert_eq!(
            server.exports.get(export_id).unwrap().id(),
            2,
            "the export names the returned capability"
        );

        // And the caller can call it.
        let call = wire::call_frame(2, export_id, 0, 0).unwrap();
        server.handle(&call).unwrap();
        let replies = [next_outbound_within(&server, "the call was answered").await];
        let frame = wire::Frame::parse(replies[0].clone()).unwrap();
        let reader = frame.reader().unwrap();
        let mut budget = capnp::message::Budget::new(256);
        let root = reader.root(&mut budget).unwrap();
        let msg = wire::rpc_capnp::message::Reader { reader: root };
        let ret = msg.get_return(&mut budget).unwrap();
        let payload = ret.get_results(&mut budget).unwrap();
        let content = payload.reader.get_struct(0, &mut budget).unwrap();
        assert_eq!(
            content.get_u32(0),
            0xd00d,
            "the returned capability answered with its own value"
        );
    }

    /// A capability whose call genuinely waits, woken by the test.
    ///
    /// This is the shape real I/O takes: the future registers a waker and returns
    /// `Pending`, and something else wakes it later. Under tokio the wake is the
    /// task's own, so the test holds the waker the future handed it.
    struct Slow {
        allowed: Arc<AtomicBool>,
        waker: Arc<Mutex<Option<std::task::Waker>>>,
    }

    /// A future that is ready only after the test allows it.
    ///
    /// It keeps a flag *and* the latest waker, and re-registers the waker on every
    /// poll. That matters because a call is polled once before being spawned: a future
    /// that only remembers the first waker would keep the throwaway one from that
    /// probe and never wake its real task.
    struct WaitOnce {
        allowed: Arc<AtomicBool>,
        waker: Arc<Mutex<Option<std::task::Waker>>>,
    }

    impl Future for WaitOnce {
        type Output = ();

        fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
            // Registering first, then checking, is the same order a real I/O future
            // uses: a wake between the two must not be lost.
            *self.waker.lock().unwrap() = Some(cx.waker().clone());
            if self.allowed.load(Ordering::Acquire) {
                return Poll::Ready(());
            }
            Poll::Pending
        }
    }

    #[async_trait::async_trait]
    impl Capability for Slow {
        fn id(&self) -> u64 {
            5
        }

        async fn call(
            self: Arc<Self>,
            _interface_id: u64,
            _method: u16,
            _params: crate::Params,
        ) -> Result<Results> {
            let allowed = self.allowed.clone();
            let waker = self.waker.clone();
            WaitOnce { allowed, waker }.await;
            let mut builder = capnp::message::Builder::new_default();
            let root = builder.init_root_struct(1, 0)?;
            root.set_u32(builder.arena_mut(), 0, 0x600d)?;
            Results::new(Arc::new(builder.to_bytes()?))
        }
    }

    /// A call that waits is parked, and its reply is delivered when the connection is
    /// polled again.
    ///
    /// This is the case the task set exists for: before it, a capability that returned
    /// `Pending` could not be used at all, because the connection drove every call
    /// exactly once.
    #[tokio::test(flavor = "current_thread")]
    async fn a_waiting_call_is_parked_and_replied_to_later() {
        let allowed = Arc::new(AtomicBool::new(false));
        let waker: Arc<Mutex<Option<std::task::Waker>>> = Arc::new(Mutex::new(None));
        let server = Connection::new(Some(Arc::new(Slow {
            allowed: allowed.clone(),
            waker: waker.clone(),
        })));
        let client = Connection::new(None);

        let (_bootstrap_question, request) = client.start_bootstrap().unwrap();
        let replies = server.handle(&request).unwrap();
        let _ = client.handle(&replies[0]).unwrap();

        // The call cannot answer immediately, so nothing is sent.
        let call = wire::call_frame(1, 0, 0, 0).unwrap();
        assert_eq!(
            server.handle(&call).unwrap(),
            Vec::<Arc<Vec<u8>>>::new(),
            "a waiting call produces no reply yet"
        );
        assert!(!server.tasks.is_empty(), "the call is parked, not lost");

        // The event source completes: waking the task is all an I/O readiness event
        // does, and the runtime schedules it from there.
        allowed.store(true, Ordering::Release);
        let w = waker.lock().unwrap().clone();
        if let Some(w) = w {
            w.wake();
        }

        let reply = next_outbound_within(&server, "the parked call replied once woken").await;
        let frame = wire::Frame::parse(reply).unwrap();
        let reader = frame.reader().unwrap();
        let mut budget = capnp::message::Budget::new(256);
        let root = reader.root(&mut budget).unwrap();
        let msg = wire::rpc_capnp::message::Reader { reader: root };
        let ret = msg.get_return(&mut budget).unwrap();
        assert_eq!(ret.get_answer_id(), 1);
        let payload = ret.get_results(&mut budget).unwrap();
        let content = payload.reader.get_struct(0, &mut budget).unwrap();
        assert_eq!(content.get_u32(0), 0x600d, "the value arrived late");
        assert!(server.tasks.is_empty(), "the task is gone");
    }

    /// An abort ends the connection with the peer's reason.
    #[tokio::test(flavor = "current_thread")]
    async fn abort_is_an_error() {
        let connection = Connection::new(None);
        let abort = wire::abort_frame("peer is going away").unwrap();
        assert!(connection.handle(&abort).is_err());
    }

    /// An unsupported message is echoed, so the peer can unblock its question instead
    /// of waiting forever.
    #[tokio::test(flavor = "current_thread")]
    async fn unsupported_message_is_echoed() {
        let connection = Connection::new(None);
        // `Provide` is still unsupported, so it is the message this test can use to
        // check the echo.
        let provide = wire::encode_kind(MessageKind::Provide, 1).unwrap();
        let replies = connection.handle(&provide).unwrap();
        assert_eq!(replies.len(), 1);
        assert_eq!(
            wire::Frame::parse(replies[0].clone()).unwrap().kind(),
            MessageKind::Unimplemented
        );
    }

    /// The tables are untouched when a frame does not parse, so a hostile peer cannot
    /// allocate answers by sending garbage.
    #[tokio::test(flavor = "current_thread")]
    async fn malformed_frame_touches_no_table() {
        let connection = Connection::new(Some(Arc::new(Refuser)));
        assert!(connection.handle(&[0u8; 3]).is_err());
        assert!(connection.answers.is_empty().unwrap());
        assert!(connection.exports.is_empty().unwrap());
    }

    /// A capability in the *params* reaches the callee as a callable handle.
    ///
    /// This is the half of bidirectional RPC that the params table is for: the caller
    /// puts a capability in its arguments, and the callee must be able to invoke it.
    /// Before this existed `dispatch` rebuilt `Params` from the bytes alone, so the
    /// table arrived empty and every index read as "no capability" — a callback could
    /// be sent but never called.
    ///
    /// The assertion on `describe()` is the direction check: the callee's handle must
    /// be an import naming the *caller's* export, so calling it sends a `Call` back
    /// rather than looking for an object in the callee's own table.
    #[tokio::test(flavor = "current_thread")]
    async fn a_capability_in_the_params_reaches_the_callee() {
        /// Records how the capability described itself.
        ///
        /// It deliberately does **not** keep the `Arc<dyn Capability>`: that handle owns
        /// a `Connection`, and the `Connection` owns the bootstrap capability, so
        /// storing it would close the cycle `connection -> bootstrap -> seen ->
        /// connection` and leak both. The description is all this test needs.
        struct Collector {
            seen: Arc<Mutex<Option<(Option<wire::CapDescriptor>, u64)>>>,
        }

        #[async_trait::async_trait]
        impl Capability for Collector {
            fn id(&self) -> u64 {
                2
            }

            async fn call(
                self: Arc<Self>,
                _interface_id: u64,
                _method: u16,
                params: crate::Params,
            ) -> Result<Results> {
                // The callee's view of the params: index 0 must resolve to a
                // capability, or the params arrived without their table.
                let capability = params
                    .cap_table()
                    .get(0)
                    .ok_or(Error::BuildFailed("the params carried no capability"))?;
                *self.seen.lock().unwrap() = Some((capability.describe(), capability.id()));
                Results::new(Arc::new(Vec::new()))
            }
        }

        let seen = Arc::new(Mutex::new(None));
        let server = Connection::new(Some(Arc::new(Collector { seen: seen.clone() })));
        let client = Connection::new(None);

        // The server has to export its capability before the client may call it; the
        // `importedCap` in the call names a slot in the *server's* export table.
        let (_bootstrap_question, request) = client.start_bootstrap().unwrap();
        let replies = server.handle(&request).unwrap();
        // The client's `Finish` closes the answer on the server, freeing question id 0
        // for the call below. Without this the ids collide, which the answer table
        // reports as a reused id.
        let finishes = client.handle(&replies[0]).unwrap();
        for finish in &finishes {
            server.handle(finish).unwrap();
        }

        // The client implements the callback locally, so it exports it.
        let callback_export = client.exports.export(Arc::new(Refuser)).unwrap();

        // Params whose pointer slot 0 holds capability index 0.
        let mut builder = capnp::message::Builder::new_default();
        let root = builder.init_root_struct(0, 1).unwrap();
        root.set_capability(builder.arena_mut(), 0, 0).unwrap();
        let params_bytes = builder.to_bytes().unwrap();

        // `senderHosted` is the correct descriptor: this side hosts the callable
        // object, and the export id is what the peer will call back on.
        let (_, frames) = client
            .capability(0)
            .call_with_question_and_caps(
                0,
                0,
                &params_bytes,
                &[wire::CapDescriptor::SenderHosted(callback_export)],
            )
            .unwrap();
        assert_eq!(frames.len(), 1, "one call frame");

        server.handle(&frames[0]).unwrap();

        let (description, id) = seen
            .lock()
            .unwrap()
            .expect("the callee received a capability from the params");
        assert_eq!(
            description,
            Some(wire::CapDescriptor::ReceiverHosted(callback_export)),
            "the callee holds an import of the caller's export, so a call on it \
             travels back to the caller"
        );
        assert_eq!(id, u64::from(callback_export));
    }

    /// `Cap` describes itself as the peer's own object, keeping a returned callback
    /// one hop away instead of two.
    #[tokio::test(flavor = "current_thread")]
    async fn an_imported_capability_describes_itself_as_receiver_hosted() {
        let connection = Connection::new(None);
        let cap = connection.capability(7);
        assert_eq!(
            Capability::describe(&cap),
            Some(wire::CapDescriptor::ReceiverHosted(7))
        );
    }

    /// A `Params` whose table has a null slot keeps that slot's position.
    ///
    /// `CapDescriptor.none` is a legal table entry, not an absent one: dropping it
    /// would shift every later index onto the wrong capability.
    #[tokio::test(flavor = "current_thread")]
    async fn a_null_descriptor_keeps_its_position() {
        let connection = Connection::new(None);
        let slots = connection
            .resolve_cap_slots(&[
                crate::loop_::CapSlot::None,
                crate::loop_::CapSlot::PeerHosted(3),
            ])
            .unwrap();
        assert!(slots[0].is_none(), "the null entry stays null");
        assert_eq!(slots[1].as_ref().unwrap().id(), 3, "slot 1 is unchanged");
    }

    /// The retention probe sees a capability the handler kept, and only that.
    ///
    /// This is the sender-side half of `releaseParamCaps`: the connection sets the flag
    /// to `false` exactly when a param capability is still held after the call. The probe
    /// is what makes that decision, so both of its answers are pinned down here.
    #[test]
    fn the_retention_probe_sees_a_kept_param_capability() {
        let slots = vec![crate::loop_::CapSlot::PeerHosted(0)];

        // Not retained: dropping the params' reference is the whole story.
        let resolved: Vec<Option<Arc<dyn Capability>>> = vec![Some(Arc::new(Refuser))];
        let probe = RetentionProbe::new(&slots, &resolved);
        drop(resolved);
        assert!(!probe.any_retained(), "nothing kept the capability");

        // Retained: the handler clones it and holds the clone past the params.
        let resolved: Vec<Option<Arc<dyn Capability>>> = vec![Some(Arc::new(Refuser))];
        let probe = RetentionProbe::new(&slots, &resolved);
        let kept = resolved[0].clone();
        drop(resolved);
        assert!(probe.any_retained(), "the handler kept the capability");
        drop(kept);
        assert!(
            !probe.any_retained(),
            "once the last extra reference goes, the flag flips back"
        );
    }

    /// `releaseParamCaps` frees the exports a call's params needed.
    ///
    /// This is a leak check, not a protocol nicety: a level-0 peer never sends
    /// individual `Release` messages for params, so the blanket flag is the only notice
    /// this side gets. Without acting on it, every call that passes a capability leaves
    /// one export behind, for the life of the connection.
    ///
    /// The setup fills the question table by hand on purpose: the step under test is the
    /// release, and the call plumbing that reaches it is covered elsewhere.
    #[tokio::test(flavor = "current_thread")]
    async fn a_return_releases_the_exports_its_params_needed() {
        let connection = Connection::new(None);

        let export = connection.exports.export(Arc::new(Refuser)).unwrap();
        let question = connection.questions().allocate(true).unwrap();
        connection
            .questions()
            .record_param_exports(question, vec![export])
            .unwrap();
        assert_eq!(connection.exports.len().unwrap(), 1, "one export to free");

        // A return that sets `releaseParamCaps`, which is the schema's default.
        let bytes = wire::encode_return_with_params_released(question, 0x5a5a).unwrap();
        let frame = wire::Frame::parse(bytes.clone()).unwrap();
        let inbound = crate::loop_::receive(frame.kind(), &bytes).unwrap();
        let crate::loop_::Inbound::Return(ret) = inbound else {
            panic!("expected a return");
        };
        connection
            .release_param_exports(&ret)
            .expect("the release succeeds");
        assert!(
            connection.exports.is_empty().unwrap(),
            "the params' export was freed, not left in the table"
        );
    }

    /// A return that clears `releaseParamCaps` must *not* free the params' exports.
    ///
    /// The flag's other side. A caller that means to keep calling one of the
    /// capabilities it passed clears the bit, and a decoder that releases anyway
    /// destroys an export the caller still needs — which surfaces later as "not a
    /// current export ID" on a call that should have worked.
    #[tokio::test(flavor = "current_thread")]
    async fn a_return_without_the_flag_keeps_its_params_exports() {
        let connection = Connection::new(None);

        let export = connection.exports.export(Arc::new(Refuser)).unwrap();
        let question = connection.questions().allocate(true).unwrap();
        connection
            .questions()
            .record_param_exports(question, vec![export])
            .unwrap();

        let bytes = wire::encode_return_with_params_retained(question, 0x5a5a).unwrap();
        let frame = wire::Frame::parse(bytes.clone()).unwrap();
        let crate::loop_::Inbound::Return(ret) = crate::loop_::receive(frame.kind(), &bytes).unwrap()
        else {
            panic!("expected a return");
        };
        connection
            .release_param_exports(&ret)
            .expect("the check succeeds");

        assert_eq!(
            connection.exports.len().unwrap(),
            1,
            "a cleared flag must leave the export in place"
        );
        // The retained export is still resolvable, which is what the caller relies on.
        assert!(connection.exports.get(export).is_ok());
    }

    /// An exception return releases the params' exports just as a results return does.
    ///
    /// The rule is about the sender having let go, not about the outcome: an exception
    /// still carried params, and a level-0 sender sends no individual `Release`. Skipping
    /// the exception arm leaks one export per failed call — the common case on a busy
    /// connection is failures, so this is the arm most likely to matter.
    #[tokio::test(flavor = "current_thread")]
    async fn an_exception_return_releases_its_params_exports() {
        let connection = Connection::new(None);

        let export = connection.exports.export(Arc::new(Refuser)).unwrap();
        let question = connection.questions().allocate(true).unwrap();
        connection
            .questions()
            .record_param_exports(question, vec![export])
            .unwrap();

        // An exception return for this question.
        let bytes = wire::exception_return_typed(question, "boom", false).unwrap();
        let frame = wire::Frame::parse(bytes.clone()).unwrap();
        let crate::loop_::Inbound::Return(ret) = crate::loop_::receive(frame.kind(), &bytes).unwrap()
        else {
            panic!("expected a return");
        };
        connection
            .release_param_exports(&ret)
            .expect("the release succeeds");

        assert!(
            connection.exports.is_empty().unwrap(),
            "an exception return must free the params' exports too"
        );
    }

    /// An exception return that clears `releaseParamCaps` must keep the params' exports.
    ///
    /// A handler can retain a param capability and *then* fail: it stored the callback,
    /// the next call on it failed, and it answers with an exception. `releaseParamCaps`
    /// is a field of `Return`, outside its union, so the spec's rule applies unchanged —
    /// "the receiver should act as if the sender had sent a release message ... for each
    /// `CapDescriptor` in the original Call" holds only when the bit is set. Releasing on
    /// every exception destroys the export the callee still holds, and its next call
    /// comes back as "not a current export ID". The results path already honours the
    /// bit; this pins the same behaviour on the exception path.
    #[tokio::test(flavor = "current_thread")]
    async fn an_exception_return_without_the_flag_keeps_its_params_exports() {
        let connection = Connection::new(None);

        let export = connection.exports.export(Arc::new(Refuser)).unwrap();
        let question = connection.questions().allocate(true).unwrap();
        connection
            .questions()
            .record_param_exports(question, vec![export])
            .unwrap();

        let bytes = wire::exception_return_with_release(question, "boom", false).unwrap();
        let frame = wire::Frame::parse(bytes.clone()).unwrap();
        let crate::loop_::Inbound::Return(ret) = crate::loop_::receive(frame.kind(), &bytes).unwrap()
        else {
            panic!("expected a return");
        };
        connection
            .release_param_exports(&ret)
            .expect("the check succeeds");

        assert_eq!(
            connection.exports.len().unwrap(),
            1,
            "a cleared flag must leave the export in place, even on failure"
        );
        assert!(connection.exports.get(export).is_ok());
    }

    /// A handler that keeps a param capability and *then* fails still sends `false`.
    ///
    /// The two halves of the sender-side decision have to compose: the probe detects
    /// retention, and `encode_outcome`'s error arm must honour it. Testing each
    /// separately would leave the combination open — the results path could pass the
    /// flag through while the exception path ignored it, and both sides would look
    /// correct in isolation. This drives the error arm with a probe that reports retention.
    #[tokio::test(flavor = "current_thread")]
    async fn a_failed_call_that_kept_a_param_capability_sends_the_flag_clear() {
        let connection = Connection::new(None);
        let question = connection.questions().allocate(true).unwrap();

        let outcome = connection.complete_call(
            question,
            Err(Error::BuildFailed("the handler kept the callback, then failed")),
            true,
        );

        let frame = wire::Frame::parse(outcome.reply.clone()).unwrap();
        let crate::loop_::Inbound::Return(ret) =
            crate::loop_::receive(frame.kind(), &outcome.reply).unwrap()
        else {
            panic!("expected a return");
        };
        assert!(
            matches!(
                ret,
                Return::Exception {
                    release_param_caps: false,
                    ..
                }
            ),
            "a failure after retaining a capability must keep the caller's export"
        );
    }

    /// A question opened with `onlyPromisePipeline` owes no `Finish`, and must not be
    /// sent one.
    ///
    /// The caller said it will never use the result, so it also said not to send a
    /// `Finish` — the callee frees the answer on receipt of the return. Emitting one
    /// anyway is a protocol error the peer may reject, and it is the sort of "harmless
    /// extra frame" that only a test looking at the *absence* of output can catch.
    #[tokio::test(flavor = "current_thread")]
    async fn a_pipeline_only_question_gets_no_finish() {
        let connection = Connection::new(None);

        // `false` = onlyPromisePipeline: no finish owed.
        let question = connection.questions().allocate(false).unwrap();
        // The question must be in the return-received state for `finish` to succeed.
        connection.questions().receive_return(question).unwrap();

        let bytes = wire::encode_return_with_params_released(question, 0x1).unwrap();
        let frame = wire::Frame::parse(bytes.clone()).unwrap();
        let crate::loop_::Inbound::Return(ret) = crate::loop_::receive(frame.kind(), &bytes).unwrap()
        else {
            panic!("expected a return");
        };
        assert!(
            connection
                .finish_reply(&ret)
                .expect("the reply is built")
                .is_none(),
            "no Finish frame may be produced for a pipeline-only question"
        );
    }

    /// The same shape with `send_finish` set: a Finish *is* produced.
    #[tokio::test(flavor = "current_thread")]
    async fn a_normal_question_gets_a_finish() {
        let connection = Connection::new(None);
        let question = connection.questions().allocate(true).unwrap();
        connection.questions().receive_return(question).unwrap();

        let bytes = wire::encode_return_with_params_released(question, 0x1).unwrap();
        let frame = wire::Frame::parse(bytes.clone()).unwrap();
        let crate::loop_::Inbound::Return(ret) = crate::loop_::receive(frame.kind(), &bytes).unwrap()
        else {
            panic!("expected a return");
        };
        let finish = connection
            .finish_reply(&ret)
            .expect("the reply is built")
            .expect("a normal question owes a Finish");
        // The frame has to be a `Finish` naming this question — parsing it back is the
        // assertion that the right message was built, not merely that some frame was.
        let parsed = wire::Frame::parse(finish.clone()).expect("the frame parses");
        let crate::loop_::Inbound::Finish(parsed_finish) =
            crate::loop_::receive(parsed.kind(), &finish).expect("a Finish re-parses")
        else {
            panic!("expected a Finish, got a different message kind");
        };
        assert_eq!(parsed_finish.question_id, question);
        // The question was removed from the table when the reply was prepared, so a
        // second finish attempt finds nothing.
        assert!(connection.questions().finish(question).is_err());
    }

    /// A `yourself` call holds its results instead of sending them.
    ///
    /// The caller is forwarding: it will collect the results with a
    /// `takeFromOtherQuestion`. Sending the reply anyway would deliver them twice and
    /// leave the forwarding return with nothing to take, so the frame must not appear.
    #[tokio::test(flavor = "current_thread")]
    async fn a_yourself_call_keeps_its_results() {
        let server = Connection::new(Some(Arc::new(Answerer { value: 0x1234 })));
        // The call names export 0, so the server has to have exported something.
        let request = wire::encode_kind(MessageKind::Bootstrap, 1).unwrap();
        let _ = server.handle(&request).expect("bootstrap");

        let call = wire::call_frame_holding_results(1, 0, 0, 0).unwrap();
        server.handle(&call).expect("the call dispatches");

        // Nothing may come out: the answer exists but the caller asked it to stay.
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(100),
                server.next_outbound()
            )
            .await
            .is_err(),
            "a `yourself` call sends no results"
        );

        let answer = server.answers.get(1).unwrap().unwrap();
        assert!(
            answer.redirects_results(),
            "the answer remembers the request"
        );
        assert!(
            answer.result().is_some(),
            "the result is held here, which is what the forwarder will collect"
        );
    }

    /// A `takeFromOtherQuestion` moves the held result into the forwarded answer.
    #[tokio::test(flavor = "current_thread")]
    async fn a_take_from_other_question_moves_the_held_result() {
        let server = Connection::new(Some(Arc::new(Answerer { value: 0xbeef })));
        let request = wire::encode_kind(MessageKind::Bootstrap, 1).unwrap();
        let _ = server.handle(&request).expect("bootstrap");

        // The forwarded call: question 1, results held here.
        let call = wire::call_frame_holding_results(1, 0, 0, 0).unwrap();
        server
            .handle(&call)
            .expect("the forwarded call dispatches");
        // The forwarding call itself, question 2, which names answer 1.
        let forwarded = wire::take_from_other_question_return(2, 1).unwrap();
        // A `Return` is what the *callee* sends; here this side is the one forwarding,
        // so what it receives is a `Return` for its own question 2 naming answer 1.
        // `handle` has no matching arm for "a return that takes", so the test drives
        // the step directly.
        let frame = wire::Frame::parse(forwarded.clone()).unwrap();
        let inbound = crate::loop_::receive(frame.kind(), &forwarded).unwrap();
        let crate::loop_::Inbound::Return(ret) = inbound else {
            panic!("expected a return");
        };
        let Return::TakeFromOtherQuestion { other, .. } = ret else {
            panic!("expected takeFromOtherQuestion");
        };

        let reply = server
            .forward_taken(2, other)
            .unwrap()
            .expect("the held result was moved");
        let reader = capnp::message::Reader::new(&reply).unwrap();
        let mut budget = Budget::new(256);
        let root = reader.root(&mut budget).unwrap();
        let msg = wire::rpc_capnp::message::Reader { reader: root };
        let ret = msg.get_return(&mut budget).unwrap();
        assert_eq!(ret.get_answer_id(), 2, "the forwarded question is answered");
        let payload = ret.get_results(&mut budget).unwrap();
        let content = payload.reader.get_struct(0, &mut budget).unwrap();
        assert_eq!(
            content.get_u32(0),
            0xbeef,
            "the value the held answer produced arrived through the redirect"
        );
    }

    /// A take that arrives before the result exists is answered when it lands.
    ///
    /// The protocol does not order these: a forwarder may send its
    /// `takeFromOtherQuestion` while the held call is still running. Dropping the take
    /// would leave it waiting for a return this side never sends, so it is recorded and
    /// paid when the result arrives.
    #[tokio::test(flavor = "current_thread")]
    async fn a_take_that_arrives_first_is_answered_later() {
        let allowed = Arc::new(AtomicBool::new(false));
        let waker: Arc<Mutex<Option<std::task::Waker>>> = Arc::new(Mutex::new(None));
        let server = Connection::new(Some(Arc::new(Slow {
            allowed: allowed.clone(),
            waker: waker.clone(),
        })));
        let request = wire::encode_kind(MessageKind::Bootstrap, 1).unwrap();
        let _ = server.handle(&request).expect("bootstrap");

        // The forwarded call parks on the slow capability; no result exists yet.
        let call = wire::call_frame_holding_results(1, 0, 0, 0).unwrap();
        server
            .handle(&call)
            .expect("the forwarded call dispatches");
        assert!(
            server.answers.get(1).unwrap().unwrap().result().is_none(),
            "the result has not landed"
        );

        // The take arrives first.
        let moved = server.forward_taken(2, 1).expect("the take is recorded");
        assert!(
            moved.is_none(),
            "nothing can be sent until the result exists"
        );

        // Let the call finish: the recorded take is paid at that point.
        allowed.store(true, Ordering::Release);
        let w = waker
            .lock()
            .unwrap()
            .clone()
            .expect("the call registered a waker");
        w.wake();
        let reply = tokio::time::timeout(std::time::Duration::from_secs(5), server.next_outbound())
            .await
            .expect("the take was answered once the result landed")
            .expect("the take was answered");

        let reader = capnp::message::Reader::new(&reply).unwrap();
        let mut budget = Budget::new(256);
        let root = reader.root(&mut budget).unwrap();
        let msg = wire::rpc_capnp::message::Reader { reader: root };
        let ret = msg.get_return(&mut budget).unwrap();
        assert_eq!(
            ret.get_answer_id(),
            2,
            "the answer belongs to the question that asked to take"
        );
    }

    /// A promise's calls follow the `Resolve` that named its real target.
    ///
    /// A `senderPromise` descriptor is the peer saying "I do not have this object yet;
    /// I will send a `Resolve` when I do". A caller can pipeline against it immediately,
    /// so calls arrive before the resolve does — those address the promise id. After the
    /// resolve, the same `Cap` has to address the export the peer named instead, or
    /// every later call would still name an id that was never a real export.
#[tokio::test(flavor = "multi_thread")]
    async fn a_resolved_promise_redirects_its_calls() {
        let server = Connection::new(Some(Arc::new(Answerer { value: 0xbeef })));
        let client = Connection::new(None);

        // The server exports its bootstrap capability as export 0. `start_bootstrap`
        // allocates the question the client's own `handle` needs in order to match the
        // return to it.
        let (_question, request) = client.start_bootstrap().unwrap();
        let replies = server.handle(&request).unwrap();
        let finishes = client.handle(&replies[0]).unwrap();
        for finish in &finishes {
            server.handle(finish).unwrap();
        }

        // The client holds a promise that the server will resolve to export 0.
        let promise = client.capability(7);

        // Before the resolve, the call addresses the promise id, which the server does
        // not know — the failure is the honest one a promise would give a level-0 peer.
        let frames = promise.call(0, 0, &params_message()).unwrap();
        assert!(
            server.handle(&frames[0]).is_err(),
            "an unresolved promise names no real export"
        );

        // The `Resolve` names the object it became.
        let resolve = wire::resolve_to_export(7, 0).unwrap();
        client.handle(&resolve).expect("the resolve applies");

        // Now the same `Cap` addresses export 0 and the call succeeds.
        let frames = promise.call(0, 0, &params_message()).unwrap();
        server
            .handle(&frames[0])
            .expect("the call reaches the export");
        let reply = next_outbound_within(&server, "the call was answered").await;
        // The client records the return so its question table closes; without this a
        // later call would be told the answer id is unknown.
        let _ = client
            .handle(&reply)
            .expect("the client reads its return");
        let reader = capnp::message::Reader::new(&reply).unwrap();
        let mut budget = Budget::new(256);
        let root = reader.root(&mut budget).unwrap();
        let msg = wire::rpc_capnp::message::Reader { reader: root };
        let ret = msg.get_return(&mut budget).unwrap();
        let payload = ret.get_results(&mut budget).unwrap();
        let content = payload.reader.get_struct(0, &mut budget).unwrap();
        assert_eq!(content.get_u32(0), 0xbeef, "the resolved target answered");
    }

    /// An empty transform on an answer the connection does not hold also breaks it.
    ///
    /// The answer table is authoritative: a `receiverAnswer` naming a question this side
    /// never opened has nothing to resolve into, and treating it as resolvable would let
    /// a peer name an arbitrary export.
    #[tokio::test(flavor = "current_thread")]
    async fn an_unknown_answer_resolve_breaks_the_promise() {
        let connection = Connection::new(None);
        let promise = connection.capability(9);

        let resolve = wire::resolve_to_promised_answer(9, 77, &[]).unwrap();
        connection
            .handle(&resolve)
            .expect("the resolve applies, as a broken promise");

        let error = promise
            .call(0, 0, &params_message())
            .expect_err("an unknown answer cannot resolve a promise");
        assert!(
            matches!(error, Error::BuildFailed(_)),
            "expected a build failure, got {error:?}"
        );
    }

    /// A capability the peer sent back can be turned into a typed client.
    ///
    /// The slot in a result's capability table is `Arc<dyn Capability>`: it knows how to
    /// call but not which interface it implements. `as_cap` recovers the `Cap`, which is
    /// what generated clients need — without it a caller that received a sub-interface
    /// could only invoke it through an untyped `call`.
    #[tokio::test(flavor = "current_thread")]
    async fn a_returned_capability_becomes_a_typed_client() {
        let server = Connection::new(Some(Arc::new(Answerer { value: 0x1234 })));
        let request = wire::encode_kind(MessageKind::Bootstrap, 1).unwrap();
        let replies = server.handle(&request).expect("bootstrap answered");

        // The bootstrap result's table names export 0, which is a `Cap`.
        let export = crate::wire::with_return(&replies[0], |ret, budget| {
            let payload = ret.get_results(budget)?;
            Ok(payload.get_cap_table(budget)?.get(0, budget)?.get_sender_hosted())
        })
        .unwrap();
        let capability: Arc<dyn Capability> = Arc::new(server.capability(export));

        assert!(
            capability.as_cap().is_some(),
            "an imported capability must recover its `Cap`"
        );
        // A locally-implemented capability has no export to address.
        let local: Arc<dyn Capability> = Arc::new(Answerer { value: 1 });
        assert!(
            local.as_cap().is_none(),
            "a local capability must report that it is not an import"
        );
    }

    /// A promise resolved to an exception refuses calls with that reason.
    ///
    /// The alternative is worse than an error: a call on a broken promise would build a
    /// frame naming an export that does not exist, and the peer would answer with an
    /// unrelated failure — or not answer at all.
    #[tokio::test(flavor = "current_thread")]
    async fn a_broken_promise_refuses_calls() {
        let connection = Connection::new(None);
        let resolve = wire::resolve_to_exception(9, "the object went away").unwrap();
        connection
            .handle(&resolve)
            .expect("the resolve applies");

        let broken = connection.capability(9);
        let error = broken.call(0, 0, &params_message()).unwrap_err();
        assert!(
            error.to_string().contains("promise broke"),
            "the call reports the broken promise, got: {error}"
        );
    }

    /// The params message the resolve tests send: one data word.
    fn params_message() -> Vec<u8> {
        let mut builder = capnp::message::Builder::new_default();
        let root = builder.init_root_struct(1, 0).unwrap();
        root.set_u32(builder.arena_mut(), 0, 0x1234).unwrap();
        builder.to_bytes().unwrap()
    }

    /// A remote exception's kind reaches the caller, not just its text.
    ///
    /// The protocol separates a failure that recurs from one that may clear, and that
    /// is the only distinction a caller can act on. The text cannot travel — `Error` is
    /// `Copy` and shared with the no-heap build — so the kind is what has to survive.
    #[tokio::test(flavor = "current_thread")]
    async fn a_remote_exception_says_whether_it_recurs() {
        for (recurring, expected) in [
            (true, Error::RemoteRecurring),
            (false, Error::RemoteTransient),
        ] {
            let frame = wire::exception_return_typed(1, "boom", recurring).unwrap();
            let connection = Connection::new(None);
            let err = connection.capability(0).take_return(&frame).unwrap_err();
            assert_eq!(err, expected, "recurring={recurring} maps to {expected:?}");
        }
    }

    /// A burst of queued frames is delivered one at a time, not sampled.
    ///
    /// `next_outbound` takes a single frame per call, so its drain has to put the rest
    /// back. It used to take the first and drop the others, which is invisible in tests
    /// that queue one frame at a time and fatal in a burst — a server answering several
    /// pipelined calls at once would send one and silently lose the rest.
    #[tokio::test(flavor = "current_thread")]
    async fn a_burst_of_frames_is_delivered_in_order() {
        let connection = Connection::new(None);
        let mut expected = Vec::new();
        for value in 0..5u32 {
            let frame = wire::results_return(
                1,
                &{
                    let mut builder = capnp::message::Builder::new_default();
                    let root = builder.init_root_struct(1, 0).unwrap();
                    root.set_u32(builder.arena_mut(), 0, value).unwrap();
                    builder.to_bytes().unwrap()
                },
                &[],
            )
            .unwrap();
            connection.queue_outbound(frame.clone()).unwrap();
            expected.push(frame);
        }

        for (index, want) in expected.iter().enumerate() {
            let got = next_outbound_within(&connection, "the frame is still queued").await;
            assert_eq!(&got, want, "frame {index} arrived in order");
        }
    }

    /// A frame queued before anyone waits is still delivered.
    ///
    /// `notify_waiters` only wakes waiters that are already registered, so a notification
    /// that fires before `next_outbound` is polled would be lost if the queue were not
    /// checked first. That ordering is the whole reason `next_outbound` registers the
    /// notification and *then* drains.
    #[tokio::test(flavor = "current_thread")]
    async fn a_frame_queued_before_waiting_is_not_lost() {
        let connection = Connection::new(None);
        let frame = wire::results_return(
            1,
            &{
                let mut builder = capnp::message::Builder::new_default();
                let root = builder.init_root_struct(1, 0).unwrap();
                root.set_u32(builder.arena_mut(), 0, 0x77).unwrap();
                builder.to_bytes().unwrap()
            },
            &[],
        )
        .unwrap();
        // Enqueued with no waiter in sight.
        connection.queue_outbound(frame.clone()).unwrap();

        let got = next_outbound_within(&connection, "the frame was waiting").await;
        assert_eq!(got, frame);
    }
}
