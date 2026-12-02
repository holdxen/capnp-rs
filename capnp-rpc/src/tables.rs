//! The question and answer tables.
//!
//! ## What these tables are for
//!
//! Every `Call` carries a question id chosen by the caller; every `Return` carries that
//! same id back. The caller keeps a *question table* to match returns to the requests
//! that are waiting for them, and the callee keeps an *answer table* so it can route a
//! later `Finish` to the resources held for that call.
//!
//! ## Id reuse
//!
//! The protocol requires ids to be free for reuse once a question is finished, and it
//! forbids reusing one that is still open. A monotonic counter alone would overflow on a
//! long-lived connection, so the allocator hands out the lowest free id instead. That is
//! also what makes the table's size an accurate measure of in-flight calls.
//!
//! ## Locking
//!
//! These tables use `Mutex` freely (decision D8): an RPC connection is shared between
//! threads, and a question table is exactly the kind of state that must be. None of this
//! reaches `capnp`, where a field read still takes no lock.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use capnp::error::{Error, Result};

/// An id for an outstanding call, as it appears in `rpc.capnp`.
pub type QuestionId = u32;

/// A slot in the question table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QuestionState {
    /// A `Call` has been sent and no `Return` has arrived.
    AwaitingReturn,
    /// A `Return` arrived; a `Finish` still needs to be sent.
    ReturnReceived,
    /// A `Finish` was sent, or will be skipped, so the id may be reused.
    Finished,
}

/// An entry in the question table.
#[derive(Clone, Debug)]
pub struct Question {
    state: QuestionState,
    /// Whether a `Finish` should be sent when this question completes.
    send_finish: bool,
}

impl Question {
    /// The question's current state.
    #[must_use]
    pub fn state(&self) -> &QuestionState {
        &self.state
    }

    /// Whether a `Finish` message should be sent for this question.
    #[must_use]
    pub fn send_finish(&self) -> bool {
        self.send_finish
    }
}

/// A slot in the answer table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnswerState {
    /// The call is running; no `Return` has been sent.
    Pending,
    /// A `Return` was sent; waiting for the peer's `Finish`.
    ReturnSent,
    /// A `Finish` arrived, so the entry may be dropped.
    Finished,
}

/// An entry in the answer table.
#[derive(Clone, Debug)]
pub struct Answer {
    state: AnswerState,
    /// The capability this answer's `Return` handed to the peer, if any.
    ///
    /// A pipelined call names a question and expects its *result* to contain a
    /// capability. Recording the export at return time is what lets a later call
    /// resolve it: the alternative — reading the capability index out of the return
    /// bytes — would yield an index into the **peer's** table, which this side cannot
    /// interpret.
    result_export: Option<ExportId>,
}

impl Answer {
    /// The answer's current state.
    #[must_use]
    pub fn state(&self) -> &AnswerState {
        &self.state
    }

    /// The capability this answer returned, if its result was one.
    #[must_use]
    pub fn result_export(&self) -> Option<ExportId> {
        self.result_export
    }
}

/// Tracks the ids of calls this side has sent.
#[derive(Clone, Debug, Default)]
pub struct QuestionTable {
    inner: Arc<Mutex<BTreeMap<QuestionId, Question>>>,
}

impl QuestionTable {
    /// An empty table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Allocates the lowest free id and marks it as awaiting a return.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the lock is poisoned.
    pub fn allocate(&self, send_finish: bool) -> Result<QuestionId> {
        let mut map = self
            .inner
            .lock()
            .map_err(|_| Error::BuildFailed("question table is poisoned"))?;

        // The lowest id whose slot is free. Finished entries are removed on completion,
        // so any absent id below the maximum is reusable.
        let mut candidate: QuestionId = 0;
        for &id in map.keys() {
            if id == candidate {
                candidate = id
                    .checked_add(1)
                    .ok_or(Error::BuildFailed("no question ids remain"))?;
            } else if id > candidate {
                break;
            }
        }

        map.insert(
            candidate,
            Question {
                state: QuestionState::AwaitingReturn,
                send_finish,
            },
        );
        Ok(candidate)
    }

    /// Records that a `Return` arrived for `id`.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the lock is poisoned.
    /// - [`Error::BuildFailed`] when `id` has no entry, which means the peer sent a
    ///   return for a question this side never asked.
    pub fn receive_return(&self, id: QuestionId) -> Result<()> {
        let mut map = self
            .inner
            .lock()
            .map_err(|_| Error::BuildFailed("question table is poisoned"))?;
        let entry = map
            .get_mut(&id)
            .ok_or(Error::BuildFailed("return for an unknown question id"))?;
        if entry.state != QuestionState::AwaitingReturn {
            return Err(Error::BuildFailed("duplicate return for a question"));
        }
        entry.state = QuestionState::ReturnReceived;
        Ok(())
    }

    /// Marks `id` finished, freeing it for reuse.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the lock is poisoned.
    /// - [`Error::BuildFailed`] when `id` has no entry.
    pub fn finish(&self, id: QuestionId) -> Result<Question> {
        let mut map = self
            .inner
            .lock()
            .map_err(|_| Error::BuildFailed("question table is poisoned"))?;
        let mut entry = map
            .remove(&id)
            .ok_or(Error::BuildFailed("finish for an unknown question id"))?;
        entry.state = QuestionState::Finished;
        Ok(entry)
    }

    /// The entry for `id`, if any.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the lock is poisoned.
    pub fn get(&self, id: QuestionId) -> Result<Option<Question>> {
        let map = self
            .inner
            .lock()
            .map_err(|_| Error::BuildFailed("question table is poisoned"))?;
        Ok(map.get(&id).cloned())
    }

    /// Number of outstanding questions.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the lock is poisoned.
    pub fn len(&self) -> Result<usize> {
        let map = self
            .inner
            .lock()
            .map_err(|_| Error::BuildFailed("question table is poisoned"))?;
        Ok(map.len())
    }

    /// Whether no question is outstanding.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the lock is poisoned.
    pub fn is_empty(&self) -> Result<bool> {
        Ok(self.len()? == 0)
    }
}

/// What a promised answer resolved to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PromiseResult {
    /// The answer returned a capability; this is the export naming it.
    Capability(ExportId),
    /// The answer exists but its result is not a capability.
    NotACapability,
    /// The answer has not returned yet.
    Pending,
    /// No such answer is open.
    UnknownAnswer,
}

/// Resolves promised answers to the capabilities their results carried.
///
/// A pipelined call names a question in this side's *answer* table and asks for a
/// capability inside its eventual result. `Answer` records the capability a return
/// handed over, so resolution is a lookup rather than a walk through message bytes.
///
/// ## Transform support
///
/// The protocol requires level-0 implementations to support `PromisedAnswer` only
/// when the answer is a `Bootstrap`, whose transform is empty because a bootstrap
/// result is a bare capability. That case is what this table resolves. A non-empty
/// transform addresses a capability nested inside a result struct; resolving it needs
/// the result bytes retained past the return plus the peer's capability table,
/// neither of which this level keeps. Such a call is reported as
/// [`PromiseResult::NotACapability`] rather than guessed at.
#[derive(Clone, Debug, Default)]
pub struct PipelineTable {
    /// Answer ids that had a promise taken on them, so `Finish` knows what to clear.
    ///
    /// The resolution itself lives in the answer table; this records only that the
    /// peer asked, which is what makes a leftover record visible if the peer never
    /// finishes.
    promised: Arc<Mutex<std::collections::BTreeSet<QuestionId>>>,
}

impl PipelineTable {
    /// An empty table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records that the peer took a promise on `question_id`'s answer.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the lock is poisoned.
    pub fn note(&self, question_id: QuestionId) -> Result<()> {
        let mut set = self
            .promised
            .lock()
            .map_err(|_| Error::BuildFailed("pipeline table is poisoned"))?;
        set.insert(question_id);
        Ok(())
    }

    /// Resolves a promised answer, given the answer table and the transform.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when a lock is poisoned.
    /// - [`Error::BuildFailed`] when `transform` is non-empty, which is the case this
    ///   level cannot resolve (see the type docs).
    pub fn resolve(
        &self,
        answers: &AnswerTable,
        question_id: QuestionId,
        transform: &[u16],
    ) -> Result<PromiseResult> {
        // A transform with steps addresses a field inside the result struct. That
        // needs the result bytes and the peer's capability table, so it is refused
        // explicitly rather than resolved to the wrong thing.
        if !transform.is_empty() {
            return Err(Error::BuildFailed(
                "promised-answer transforms are not supported yet",
            ));
        }
        match answers.get(question_id)? {
            Some(answer) => Ok(match answer.state() {
                AnswerState::Pending => PromiseResult::Pending,
                // A result that was a capability names its export; one that was a
                // struct has none.
                _ => match answer.result_export() {
                    Some(id) => PromiseResult::Capability(id),
                    None => PromiseResult::NotACapability,
                },
            }),
            None => Ok(PromiseResult::UnknownAnswer),
        }
    }

    /// Forgets promises on `question_id`, returning whether any were recorded.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the lock is poisoned.
    pub fn release(&self, question_id: QuestionId) -> Result<bool> {
        let mut set = self
            .promised
            .lock()
            .map_err(|_| Error::BuildFailed("pipeline table is poisoned"))?;
        Ok(set.remove(&question_id))
    }

    /// Number of answers with promises recorded.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the lock is poisoned.
    pub fn len(&self) -> Result<usize> {
        let set = self
            .promised
            .lock()
            .map_err(|_| Error::BuildFailed("pipeline table is poisoned"))?;
        Ok(set.len())
    }

    /// Whether no promise is recorded.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the lock is poisoned.
    pub fn is_empty(&self) -> Result<bool> {
        Ok(self.len()? == 0)
    }
}

/// Tracks the ids of calls this side has received.
#[derive(Clone, Debug, Default)]
pub struct AnswerTable {
    inner: Arc<Mutex<BTreeMap<QuestionId, Answer>>>,
}

impl AnswerTable {
    /// An empty table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a call that arrived with `id`.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the lock is poisoned.
    /// - [`Error::BuildFailed`] when `id` is already open, which means the peer reused a
    ///   question id without finishing the previous call.
    pub fn open(&self, id: QuestionId) -> Result<()> {
        let mut map = self
            .inner
            .lock()
            .map_err(|_| Error::BuildFailed("answer table is poisoned"))?;
        if map.contains_key(&id) {
            return Err(Error::BuildFailed("question id reused while still open"));
        }
        map.insert(
            id,
            Answer {
                state: AnswerState::Pending,
                result_export: None,
            },
        );
        Ok(())
    }

    /// Records that this side sent a `Return` for `id`.
    ///
    /// `result_export` is the capability the return handed over, when the result was
    /// a capability rather than a struct. Pipelined calls on this answer resolve
    /// through it.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the lock is poisoned.
    /// - [`Error::BuildFailed`] when `id` has no open entry.
    pub fn send_return_with(
        &self,
        id: QuestionId,
        result_export: Option<ExportId>,
    ) -> Result<()> {
        let mut map = self
            .inner
            .lock()
            .map_err(|_| Error::BuildFailed("answer table is poisoned"))?;
        let entry = map
            .get_mut(&id)
            .ok_or(Error::BuildFailed("return for an unknown answer id"))?;
        if entry.state != AnswerState::Pending {
            return Err(Error::BuildFailed("duplicate return for an answer"));
        }
        entry.state = AnswerState::ReturnSent;
        entry.result_export = result_export;
        Ok(())
    }

    /// Records that this side sent a `Return` for `id` with no capability result.
    ///
    /// # Errors
    /// As [`Self::send_return_with`].
    pub fn send_return(&self, id: QuestionId) -> Result<()> {
        self.send_return_with(id, None)
    }

    /// The answer's entry, if any.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the lock is poisoned.
    pub fn get(&self, id: QuestionId) -> Result<Option<Answer>> {
        let map = self
            .inner
            .lock()
            .map_err(|_| Error::BuildFailed("answer table is poisoned"))?;
        Ok(map.get(&id).cloned())
    }

    /// Records that the peer sent a `Finish` for `id`, dropping the entry.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the lock is poisoned.
    /// - [`Error::BuildFailed`] when `id` has no entry.
    pub fn receive_finish(&self, id: QuestionId) -> Result<Answer> {
        let mut map = self
            .inner
            .lock()
            .map_err(|_| Error::BuildFailed("answer table is poisoned"))?;
        let mut entry = map
            .remove(&id)
            .ok_or(Error::BuildFailed("finish for an unknown answer id"))?;
        entry.state = AnswerState::Finished;
        Ok(entry)
    }

    /// Number of open answers.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the lock is poisoned.
    pub fn len(&self) -> Result<usize> {
        let map = self
            .inner
            .lock()
            .map_err(|_| Error::BuildFailed("answer table is poisoned"))?;
        Ok(map.len())
    }

    /// Whether no answer is open.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the lock is poisoned.
    pub fn is_empty(&self) -> Result<bool> {
        Ok(self.len()? == 0)
    }
}

/// An id this side has handed to the peer for one of our own capabilities.
pub type ExportId = u32;

/// One entry in the export table.
#[derive(Clone)]
pub struct Export {
    /// The capability the peer may call.
    capability: Arc<dyn crate::Capability>,
    /// How many references the peer currently holds.
    refcount: u32,
}

impl core::fmt::Debug for Export {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Export")
            .field("capability_id", &self.capability.id())
            .field("refcount", &self.refcount)
            .finish()
    }
}

impl Export {
    /// The capability this export names.
    #[must_use]
    pub fn capability(&self) -> &Arc<dyn crate::Capability> {
        &self.capability
    }

    /// How many references the peer holds.
    #[must_use]
    pub fn refcount(&self) -> u32 {
        self.refcount
    }
}

/// Maps ids the peer uses back to this side's capabilities.
///
/// `CapDescriptor.senderHosted` carries one of these ids. An export exists from the
/// moment a descriptor naming it is sent until the peer releases it: the capability
/// must stay alive across that window even if the local sender drops its handle,
/// because the peer can still call it.
///
/// Refcounts are per-export rather than per-capability: sending the same capability
/// twice creates either one export with count 2 or two exports, and both are
/// protocol-legal. Counting per export keeps release accounting exact either way.
#[derive(Clone, Debug, Default)]
pub struct ExportTable {
    inner: Arc<Mutex<BTreeMap<ExportId, Export>>>,
}

impl ExportTable {
    /// An empty table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Exports `capability`, returning the id to put in a `CapDescriptor`.
    ///
    /// The lowest free id is used, for the same reason the question table does: an
    /// counter would grow without bound on a long-lived connection, and table length
    /// should reflect what is actually live.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the lock is poisoned or every id is taken.
    pub fn export(&self, capability: Arc<dyn crate::Capability>) -> Result<ExportId> {
        let mut map = self
            .inner
            .lock()
            .map_err(|_| Error::BuildFailed("export table is poisoned"))?;
        let mut candidate: ExportId = 0;
        for &id in map.keys() {
            if id == candidate {
                candidate = id
                    .checked_add(1)
                    .ok_or(Error::BuildFailed("no export ids remain"))?;
            } else if id > candidate {
                break;
            }
        }
        map.insert(
            candidate,
            Export {
                capability,
                refcount: 1,
            },
        );
        Ok(candidate)
    }

    /// Looks an export up by id.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the lock is poisoned.
    /// - [`Error::BuildFailed`] when the id is not exported. A peer calling an id
    ///   this side never sent is a protocol violation, not a lookup miss.
    pub fn get(&self, id: ExportId) -> Result<Arc<dyn crate::Capability>> {
        let map = self
            .inner
            .lock()
            .map_err(|_| Error::BuildFailed("export table is poisoned"))?;
        map.get(&id)
            .map(|e| e.capability.clone())
            .ok_or(Error::BuildFailed("call to an unknown export id"))
    }

    /// Drops `count` references, returning the capability if the export is gone.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the lock is poisoned.
    /// - [`Error::BuildFailed`] when `id` is unknown, or `count` exceeds the
    ///   refcount. Over-releasing would free a capability the peer is still using.
    pub fn release(&self, id: ExportId, count: u32) -> Result<Option<Arc<dyn crate::Capability>>> {
        let mut map = self
            .inner
            .lock()
            .map_err(|_| Error::BuildFailed("export table is poisoned"))?;
        let Some(entry) = map.get_mut(&id) else {
            return Err(Error::BuildFailed("release of an unknown export id"));
        };
        if count > entry.refcount {
            return Err(Error::BuildFailed(
                "release would drop an export below zero",
            ));
        }
        entry.refcount -= count;
        if entry.refcount == 0 {
            // The peer is done with it, so the table stops holding the capability
            // alive. Dropping it here may run the capability's destructor, which can
            // happen on any thread that happens to be applying messages.
            return Ok(map.remove(&id).map(|e| e.capability));
        }
        Ok(None)
    }

    /// Number of live exports.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the lock is poisoned.
    pub fn len(&self) -> Result<usize> {
        let map = self
            .inner
            .lock()
            .map_err(|_| Error::BuildFailed("export table is poisoned"))?;
        Ok(map.len())
    }

    /// Whether no export is live.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when the lock is poisoned.
    pub fn is_empty(&self) -> Result<bool> {
        Ok(self.len()? == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn question_ids_start_at_zero_and_increase() {
        let table = QuestionTable::new();
        assert_eq!(table.allocate(true).unwrap(), 0);
        assert_eq!(table.allocate(true).unwrap(), 1);
        assert_eq!(table.allocate(true).unwrap(), 2);
        assert_eq!(table.len().unwrap(), 3);
    }

    /// A finished id must be handed out again rather than growing the counter forever.
    #[test]
    fn finished_ids_are_reused_in_order() {
        let table = QuestionTable::new();
        assert_eq!(table.allocate(true).unwrap(), 0);
        assert_eq!(table.allocate(true).unwrap(), 1);
        assert_eq!(table.allocate(true).unwrap(), 2);

        table.finish(1).unwrap();
        assert_eq!(
            table.allocate(true).unwrap(),
            1,
            "lowest free id comes back"
        );

        table.finish(0).unwrap();
        assert_eq!(table.allocate(true).unwrap(), 0);
    }

    /// A return for a question that was never asked is a protocol violation.
    #[test]
    fn unknown_return_is_rejected() {
        let table = QuestionTable::new();
        assert!(table.receive_return(7).is_err());
    }

    /// Two returns for one call is also a violation.
    #[test]
    fn duplicate_return_is_rejected() {
        let table = QuestionTable::new();
        let id = table.allocate(true).unwrap();
        table.receive_return(id).unwrap();
        assert!(table.receive_return(id).is_err());
    }

    #[test]
    fn question_lifecycle() {
        let table = QuestionTable::new();
        let id = table.allocate(false).unwrap();
        assert_eq!(
            table.get(id).unwrap().unwrap().state(),
            &QuestionState::AwaitingReturn
        );
        assert!(!table.get(id).unwrap().unwrap().send_finish());

        table.receive_return(id).unwrap();
        assert_eq!(
            table.get(id).unwrap().unwrap().state(),
            &QuestionState::ReturnReceived
        );

        let finished = table.finish(id).unwrap();
        assert_eq!(finished.state(), &QuestionState::Finished);
        assert!(table.is_empty().unwrap());
    }

    #[test]
    fn answer_lifecycle() {
        let table = AnswerTable::new();
        table.open(3).unwrap();
        table.send_return(3).unwrap();
        let finished = table.receive_finish(3).unwrap();
        assert_eq!(finished.state(), &AnswerState::Finished);
        assert!(table.is_empty().unwrap());
    }

    /// Reusing an id while its answer is still open would corrupt the peer's table.
    #[test]
    fn reusing_an_open_answer_id_is_rejected() {
        let table = AnswerTable::new();
        table.open(5).unwrap();
        assert!(table.open(5).is_err());
    }

    /// A capability that can be exported without doing anything.
    struct Noop;

    impl crate::Capability for Noop {
        fn id(&self) -> u64 {
            1
        }

        fn call(
            &self,
            _method: u16,
            _params: crate::Params,
        ) -> core::pin::Pin<
            Box<dyn core::future::Future<Output = Result<crate::Results>> + Send + '_>,
        > {
            Box::pin(async { Err(Error::BuildFailed("noop")) })
        }
    }

    #[test]
    fn exports_get_the_lowest_free_id() {
        let table = ExportTable::new();
        let capability: Arc<dyn crate::Capability> = Arc::new(Noop);
        assert_eq!(table.export(capability.clone()).unwrap(), 0);
        assert_eq!(table.export(capability.clone()).unwrap(), 1);
        assert_eq!(table.export(capability).unwrap(), 2);

        // Dropping export 1 frees its id for the next export.
        table.release(1, 1).unwrap();
        assert_eq!(table.export(Arc::new(Noop)).unwrap(), 1);
    }

    #[test]
    fn releasing_more_than_the_refcount_is_rejected() {
        let table = ExportTable::new();
        let id = table.export(Arc::new(Noop)).unwrap();
        assert!(table.release(id, 2).is_err(), "refcount is 1");
        // The failed release must not have changed anything.
        assert_eq!(table.len().unwrap(), 1);
        assert!(table.release(id, 1).unwrap().is_some());
    }

    #[test]
    fn releasing_an_unknown_export_is_rejected() {
        let table = ExportTable::new();
        assert!(table.release(7, 1).is_err());
    }

    /// A call to an id the peer never received is a protocol violation.
    #[test]
    fn unknown_export_lookup_is_rejected() {
        let table = ExportTable::new();
        assert!(table.get(9).is_err());
    }

    /// The export keeps the capability alive even if the local handle is dropped.
    #[test]
    fn export_holds_the_capability() {
        let table = ExportTable::new();
        let capability: Arc<dyn crate::Capability> = Arc::new(Noop);
        let weak = Arc::downgrade(&capability);
        let id = table.export(capability).unwrap();
        // The local strong reference is gone, but the table still holds one.
        assert!(weak.upgrade().is_some());
        assert_eq!(table.get(id).unwrap().id(), 1);
        table.release(id, 1).unwrap();
        // Now nothing holds it.
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn promise_resolution_reads_the_capability_an_answer_returned() {
        let answers = AnswerTable::new();
        let pipeline = PipelineTable::new();
        answers.open(4).unwrap();
        answers.send_return_with(4, Some(2)).unwrap();

        assert_eq!(
            pipeline.resolve(&answers, 4, &[]).unwrap(),
            PromiseResult::Capability(2),
            "an empty transform selects the returned capability"
        );
    }

    /// An answer that returned a struct has no capability at the empty transform.
    #[test]
    fn promise_on_a_struct_answer_is_not_a_capability() {
        let answers = AnswerTable::new();
        let pipeline = PipelineTable::new();
        answers.open(5).unwrap();
        answers.send_return(5).unwrap();
        assert_eq!(
            pipeline.resolve(&answers, 5, &[]).unwrap(),
            PromiseResult::NotACapability
        );
    }

    /// A call may arrive before the return is sent; it is pending, not an error.
    #[test]
    fn promise_on_an_unreturned_answer_is_pending() {
        let answers = AnswerTable::new();
        let pipeline = PipelineTable::new();
        answers.open(6).unwrap();
        assert_eq!(
            pipeline.resolve(&answers, 6, &[]).unwrap(),
            PromiseResult::Pending
        );
    }

    /// A transform with steps is refused: resolving it needs the result bytes and the
    /// peer's capability table, which this level does not keep.
    #[test]
    fn promised_answer_transform_is_refused_not_guessed() {
        let answers = AnswerTable::new();
        let pipeline = PipelineTable::new();
        answers.open(7).unwrap();
        answers.send_return_with(7, Some(1)).unwrap();
        assert!(pipeline.resolve(&answers, 7, &[0]).is_err());
    }

    #[test]
    fn promise_on_an_unknown_answer_is_reported() {
        let answers = AnswerTable::new();
        let pipeline = PipelineTable::new();
        assert_eq!(
            pipeline.resolve(&answers, 9, &[]).unwrap(),
            PromiseResult::UnknownAnswer
        );
    }

    #[test]
    fn pipeline_records_and_releases_notes() {
        let pipeline = PipelineTable::new();
        assert!(pipeline.is_empty().unwrap());
        pipeline.note(3).unwrap();
        assert_eq!(pipeline.len().unwrap(), 1);
        assert!(pipeline.release(3).unwrap(), "a note was recorded");
        assert!(pipeline.is_empty().unwrap());
        assert!(!pipeline.release(3).unwrap(), "no note the second time");
    }

    #[test]
    fn tables_are_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<QuestionTable>();
        assert_send_sync::<AnswerTable>();
        assert_send_sync::<ExportTable>();
        assert_send_sync::<PipelineTable>();
    }
}
