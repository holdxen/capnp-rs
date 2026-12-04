//! The inbound message loop.
//!
//! ## Why this is a function, not a task
//!
//! A message loop that owns a socket, a task set and a capability table is hard to
//! test: every state transition needs a connection. So the decision half lives here
//! as a pure function over one frame, and the transport half (the thing that awaits
//! reads and writes) calls it. The result, [`Inbound`], is the complete list of
//! actions the loop must take next.
//!
//! That split is what lets this module be tested with pre-built bytes and no
//! transport at all, and it keeps the transport replaceable — an in-process
//! connection and a socket both just deliver frames.
//!
//! ## Levels
//!
//! The protocol defines levels 0-4. What is handled here is level 1's call/return/
//! finish/bootstrap plus the minimum needed to behave correctly when a peer uses
//! something this implementation does not support: an unknown or unsupported message
//! becomes [`Inbound::SendUnimplemented`], never silence. Silence would leave the
//! peer waiting forever on a question it thinks is open.
//!
//! ## Locking
//!
//! This module holds no locks and takes no table by reference. It reads a frame and
//! reports what should happen; the caller applies that to the question/answer tables
//! under their own locks (decision D8).

use std::sync::Arc;

use capnp::error::Result;
use capnp::message::Budget;

use crate::tables::{AnswerTable, QuestionId, QuestionTable};
use crate::wire::rpc_capnp::disembargo::context::ContextWhich;
use crate::wire::rpc_capnp::message_target::MessageTargetWhich;
use crate::wire::{self, MessageKind};

/// Something the loop must do in response to a frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Inbound {
    /// Nothing to do; the frame was informational or already satisfied.
    None,
    /// A call arrived and must be dispatched to `target` with these arguments.
    Call(Call),
    /// A return arrived for a question this side asked.
    Return(Return),
    /// A finish arrived, releasing the answer `id`.
    Finish(Finish),
    /// A bootstrap request: answer it with the bootstrap capability.
    Bootstrap(QuestionId),
    /// The connection is being torn down.
    Abort(Abort),
    /// The peer sent something unsupported; echo it back as `unimplemented`.
    ///
    /// The frame bytes are the ones to echo: the protocol defines the reply as the
    /// same message wrapped in `Message.unimplemented`.
    SendUnimplemented,
    /// A `Release`: the peer dropped `count` references to export `id`.
    Release(Release),
    /// A `Disembargo` asking this side to echo an embargo back once the pipelined calls
    /// on a promise are finished.
    Disembargo(Disembargo),
    /// A promise the peer resolved to something else.
    Resolve(Resolve),
}

/// What a call is addressed to.
///
/// The protocol has two forms, and they are not interchangeable: an imported
/// capability is one the peer already holds, while a promised answer names a *result
/// that does not exist yet*. Resolving the second needs a pipeline table, so it is
/// carried but not dispatched — collapsing it into "unknown capability" would
/// misreport a valid message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// An export id this side sent (`MessageTarget.importedCap`).
    ImportedCap(u32),
    /// A not-yet-existent result of question `question_id`, with the transform that
    /// selects the capability inside it.
    PromisedAnswer {
        /// The question whose result is being promised.
        question_id: QuestionId,
        /// `PromisedAnswer.transform`: pointer fields to follow inside the result.
        transform: Vec<u16>,
    },
    /// A target whose discriminant this build does not know.
    Unknown,
}

/// A dispatched call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    /// The question id the caller chose; the return must carry it back.
    pub question_id: QuestionId,
    /// What the call is addressed to.
    pub target: Target,
    /// Interface and method the caller asked for.
    pub interface_id: u64,
    /// Method ordinal within the interface.
    pub method: u16,
    /// The params payload, as the borrowed message bytes.
    pub params: ParamsPayload,
    /// Whether the caller wants the results held rather than returned
    /// (`Call.sendResultsTo.yourself`).
    pub results_to_caller: bool,
}

/// A params or results payload with its capability table.
///
/// The bytes are kept whole rather than pre-resolved to a root: the payload's
/// interpretation depends on the method's schema, which only the capability being
/// called knows. `cap_slots` holds every table entry the wire declared, in order and
/// with its direction — the order is what makes the content's indices meaningful.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParamsPayload {
    /// The complete frame these bytes came from. The content root lives inside
    /// it at `root_location`, so readers borrow these bytes in place rather than
    /// copying the content into a standalone message.
    pub bytes: Arc<Vec<u8>>,
    /// Where the content root pointer sits within `bytes`: `(segment_id, word_index)`.
    /// `None` when the content pointer is absent (default empty struct).
    pub root_location: Option<(usize, usize)>,
    /// The payload's capability table, resolved by the caller against its own tables.
    pub cap_slots: Vec<CapSlot>,
}

/// A return for an outstanding question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Return {
    /// The call succeeded. `payload` is absent for a `Bootstrap` whose result is a
    /// bare capability, which carries no struct content.
    Results {
        /// The question being answered.
        question_id: QuestionId,
        /// The results payload.
        payload: ParamsPayload,
        /// Whether the callee asked for the params' capabilities to be released.
        release_param_caps: bool,
    },
    /// The call failed.
    Exception {
        /// The question being answered.
        question_id: QuestionId,
        /// The message the peer supplied.
        reason: String,
        /// Whether the failure is expected to recur (the protocol's `failed` type).
        retryable: bool,
        /// Whether the callee is done with the params' capabilities. `Return`'s
        /// `releaseParamCaps` sits outside the union, so it applies to a failure
        /// exactly as it does to results: a handler can keep a callback and still
        /// throw.
        release_param_caps: bool,
    },
    /// The call was canceled because this side sent a `Finish` first.
    Canceled {
        /// The question being answered.
        question_id: QuestionId,
    },
    /// The results were sent to the caller directly
    /// (`Call.sendResultsTo.yourself` was in effect).
    ResultsSentElsewhere {
        /// The question being answered.
        question_id: QuestionId,
    },
    /// The results live under another question.
    TakeFromOtherQuestion {
        /// The question being answered.
        question_id: QuestionId,
        /// Where the results actually are.
        other: QuestionId,
    },
    /// A third party holds the results (level 3).
    AwaitFromThirdParty {
        /// The question being answered.
        question_id: QuestionId,
    },
}

/// A `Finish`: the peer is done with an answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finish {
    /// The answer being released.
    pub question_id: QuestionId,
    /// Whether the capabilities the result carried should be released too.
    ///
    /// `Finish.releaseResultCaps` defaults **true**. When it is set, the capabilities
    /// the results carried are released, which is how the peer says it will not call
    /// them again. Ignoring it would leak one export per returned capability.
    pub release_result_caps: bool,
}

/// A connection teardown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Abort {
    /// The peer's explanation.
    pub reason: String,
    /// Whether the peer considers the failure its own fault.
    pub remote_fault: bool,
}

/// An embargo to echo back.
///
/// `senderLoopback` means the peer believes a promise resolves back to *its own* vat
/// and is asking this side to say when the pipelined calls on it are done. The reply
/// carries the same `id` as `receiverLoopback`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disembargo {
    /// The question whose promise is embargoed, when the target is a promised answer.
    pub question_id: Option<QuestionId>,
    /// The import this embargo addresses, when the target is an imported capability.
    pub imported_cap: Option<u32>,
    /// The id to echo back.
    pub embargo_id: u32,
}

/// What a promise resolved to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveTarget {
    /// Another export on the peer's side.
    Export(u32),
    /// The promise became an imported capability this side already holds.
    Imported(u32),
    /// The promise became a capability inside an answer this side holds.
    Answer {
        /// The question whose answer's result holds it.
        question_id: u32,
        /// The pointer fields to follow.
        transform: Vec<u16>,
    },
    /// The promise broke, with the peer's reason.
    Broken(String),
}

/// A `Resolve`: a promise now points at `target`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolve {
    /// The promise being resolved.
    pub promise_id: u32,
    /// What it became.
    pub target: ResolveTarget,
}

/// A capability release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// The export being dropped.
    pub id: u32,
    /// How many references to drop.
    pub count: u32,
}

/// Reads and classifies one frame.
///
/// `kind` is the discriminant already read from these bytes by
/// [`MessageKind::from_frame_bytes`]. Taking the kind rather than a [`wire::Frame`]
/// lets the receive path work on borrowed bytes: a `Frame` owns its bytes, so
/// building one here would copy an inbound frame just to read one `u16`.
///
/// # Errors
/// - [`capnp::error::Error::Truncated`] / [`capnp::error::Error::OutOfBounds`]
///   for malformed bytes.
/// - [`capnp::error::Error::BuildFailed`] for a `Call` whose payload is missing, or
///   a `Return` whose union member is absent.
pub fn receive(kind: MessageKind, bytes: &[u8]) -> Result<Inbound> {
    let reader = capnp::message::Reader::new(bytes)?;
    // A hostile message is bounded by the same limits as any other traversal.
    let mut budget = Budget::default_limits();
    let root = reader.root(&mut budget)?;
    let msg = wire::rpc_capnp::message::Reader { reader: root };

    match kind {
        MessageKind::Bootstrap => {
            let bootstrap = msg.get_bootstrap(&mut budget)?;
            Ok(Inbound::Bootstrap(bootstrap.get_question_id()))
        }
        MessageKind::Call => {
            let call = msg.get_call(&mut budget)?;
            read_call(call, bytes, &mut budget)
        }
        MessageKind::Return => {
            let ret = msg.get_return(&mut budget)?;
            read_return(ret, bytes, &mut budget)
        }
        MessageKind::Finish => {
            let finish = msg.get_finish(&mut budget)?;
            Ok(Inbound::Finish(Finish {
                question_id: finish.get_question_id(),
                release_result_caps: finish.get_release_result_caps(),
            }))
        }
        MessageKind::Disembargo => {
            let disembargo = msg.get_disembargo(&mut budget)?;
            let target = if disembargo.has_target() {
                disembargo.get_target(&mut budget)?
            } else {
                return Err(capnp::error::Error::BuildFailed("disembargo has no target"));
            };
            let (question_id, imported_cap) = match target.which() {
                Some(MessageTargetWhich::PromisedAnswer) => {
                    let promised = target.get_promised_answer(&mut budget)?;
                    (Some(promised.get_question_id()), None)
                }
                Some(MessageTargetWhich::ImportedCap) => (None, Some(target.get_imported_cap())),
                None => (None, None),
            };
            let context = disembargo.get_context();
            match context.which() {
                Some(ContextWhich::SenderLoopback) => Ok(Inbound::Disembargo(Disembargo {
                    question_id,
                    imported_cap,
                    embargo_id: context.get_sender_loopback(),
                })),
                // A `receiverLoopback` answers a `senderLoopback` this side sent. This
                // implementation never sends one, so receiving it is a protocol
                // violation rather than something to interpret.
                Some(ContextWhich::ReceiverLoopback) => Err(capnp::error::Error::BuildFailed(
                    "receiverLoopback for an embargo this side never sent",
                )),
                // `accept` is the level-3 form and needs three-party handoff.
                _ => Ok(Inbound::SendUnimplemented),
            }
        }
        MessageKind::Resolve => read_resolve(msg, &mut budget),
        MessageKind::Release => {
            let release = msg.get_release(&mut budget)?;
            Ok(Inbound::Release(Release {
                id: release.get_id(),
                count: release.get_reference_count(),
            }))
        }
        MessageKind::Abort => {
            let abort = msg.get_abort(&mut budget)?;

            Ok(Inbound::Abort(Abort {
                reason: String::from_utf8_lossy(abort.get_reason(&mut budget)?).into_owned(),
                remote_fault: abort.get_obsolete_is_callers_fault(),
            }))
        }
        // Everything else is either unsupported here or not yet implemented. Both
        // answer the same way: echo it back, so the peer can give up on the question
        // instead of blocking. A `Finish` for an unknown answer is the one case the
        // protocol says may be ignored silently, and that is decided by the table.
        MessageKind::Unimplemented
        | MessageKind::Provide
        | MessageKind::Accept
        | MessageKind::Join
        | MessageKind::ThirdPartyAnswer
        | MessageKind::Obsolete(_)
        | MessageKind::Unknown(_) => Ok(Inbound::SendUnimplemented),
    }
}

/// Reads a `Call`, extracting the params payload.
fn read_call(
    call: wire::rpc_capnp::call::Reader<'_>,
    bytes: &[u8],
    budget: &mut Budget,
) -> Result<Inbound> {
    let question_id = call.get_question_id();
    if !call.has_params() {
        return Err(capnp::error::Error::BuildFailed(
            "call has no params payload",
        ));
    }
    let target = if call.has_target() {
        let target = call.get_target(budget)?;
        match target.which() {
            Some(MessageTargetWhich::ImportedCap) => Target::ImportedCap(target.get_imported_cap()),
            Some(MessageTargetWhich::PromisedAnswer) => {
                let promised = target.get_promised_answer(budget)?;
                // `transform` is a list of ops; only `getPointerField` carries a
                // value. Keeping just the field indices is enough to rediscover the
                // capability once pipelining exists.
                //
                // A null `transform` *is* the empty transform, which is the level-0
                // form (the answer's result is the capability). Calling the list
                // getter on it would fail with `NotAList`, turning a valid message
                // into an error, so the absence is handled first.
                let mut transform = Vec::new();
                if promised.has_transform() {
                    let ops = promised.get_transform(budget)?;
                    transform.reserve(ops.len());
                    for i in 0..ops.len() {
                        let op = ops.get(i, budget)?;
                        // `noop` contributes no step, so only `getPointerField`
                        // matters.
                        if let Some(
                            wire::rpc_capnp::promised_answer::op::OpWhich::GetPointerField,
                        ) = op.which()
                        {
                            transform.push(op.get_get_pointer_field());
                        }
                    }
                }
                Target::PromisedAnswer {
                    question_id: promised.get_question_id(),
                    transform,
                }
            }
            None => Target::Unknown,
        }
    } else {
        Target::Unknown
    };
    let payload = call.get_params(budget)?;
    let params = read_payload(payload, bytes, budget)?;
    Ok(Inbound::Call(Call {
        target,
        question_id,
        interface_id: call.get_interface_id(),
        method: call.get_method_id(),
        params,
        // `sendResultsTo.caller` is discriminant 0; anything else means the results
        // are not to be returned to the caller (level 1's `yourself`, or a level 3
        // third party, which this implementation does not support).
        results_to_caller: call.get_send_results_to().which_raw() == 0,
    }))
}

/// Reads a `Resolve`: which promise, and what it became.
///
/// A `cap` is any descriptor, so the three directions a promise can point at arrive
/// through the same union member — another export, a capability this side already
/// holds, or one inside an answer. An `exception` means the promise broke.
fn read_resolve(msg: wire::rpc_capnp::message::Reader<'_>, budget: &mut Budget) -> Result<Inbound> {
    use wire::rpc_capnp::resolve::ResolveWhich;

    let resolve = msg.get_resolve(budget)?;
    let target = match resolve.which() {
        Some(ResolveWhich::Cap) => {
            let descriptor = resolve.get_cap(budget)?;
            match descriptor_slot(&descriptor, budget)? {
                CapSlot::PeerHosted(id) | CapSlot::LocalHosted { id, .. } => {
                    ResolveTarget::Export(id)
                }
                CapSlot::PeerAnswer {
                    question_id,
                    transform,
                } => ResolveTarget::Answer {
                    question_id,
                    transform,
                },
                // A promise resolving to a null descriptor is the peer saying
                // "nothing"; that is a broken promise with no reason given.
                CapSlot::None | CapSlot::Unsupported => {
                    ResolveTarget::Broken(String::from("the promise resolved to no capability"))
                }
            }
        }
        Some(ResolveWhich::Exception) => {
            let exception = resolve.get_exception(budget)?;
            ResolveTarget::Broken(
                String::from_utf8_lossy(exception.get_reason(budget)?).into_owned(),
            )
        }
        None => {
            return Err(capnp::error::Error::BuildFailed(
                "resolve has an unknown union discriminant",
            ));
        }
    };
    Ok(Inbound::Resolve(Resolve {
        promise_id: resolve.get_promise_id(),
        target,
    }))
}

/// Reads a `Return`'s union member.
fn read_return(
    ret: wire::rpc_capnp::r#return::Reader<'_>,
    bytes: &[u8],
    budget: &mut Budget,
) -> Result<Inbound> {
    use wire::rpc_capnp::r#return::ReturnWhich;

    let question_id = ret.get_answer_id();
    let ret = match ret.which() {
        Some(ReturnWhich::Results) => {
            let payload = ret.get_results(budget)?;
            Return::Results {
                question_id,
                payload: read_payload(payload, bytes, budget)?,
                release_param_caps: ret.get_release_param_caps(),
            }
        }
        Some(ReturnWhich::Exception) => {
            let exception = ret.get_exception(budget)?;
            Return::Exception {
                question_id,
                reason: String::from_utf8_lossy(exception.get_reason(budget)?).into_owned(),
                // The protocol's `failed` type is the one that is expected to recur;
                // every other type signals something the caller may retry.
                // `Exception.type` is an enum; `Failed` (code 0) is the one the
                // protocol describes as expected to recur.
                retryable: exception.get_type()
                    != Some(wire::rpc_capnp::exception::r#type::Type::Failed),
                // `releaseParamCaps` is a field of `Return`, not of its union, so a
                // failure carries it too: a handler that stored a param capability
                // before failing still clears the bit.
                release_param_caps: ret.get_release_param_caps(),
            }
        }
        Some(ReturnWhich::Canceled) => Return::Canceled { question_id },
        Some(ReturnWhich::ResultsSentElsewhere) => Return::ResultsSentElsewhere { question_id },
        Some(ReturnWhich::TakeFromOtherQuestion) => Return::TakeFromOtherQuestion {
            question_id,
            other: ret.get_take_from_other_question(),
        },
        Some(ReturnWhich::AwaitFromThirdParty) => Return::AwaitFromThirdParty { question_id },
        None => {
            return Err(capnp::error::Error::BuildFailed(
                "return has an unknown union discriminant",
            ));
        }
    };
    Ok(Inbound::Return(ret))
}

/// A payload capability slot, as the wire described it.
///
/// The direction matters and cannot be flattened into one index: `senderHosted` names
/// an object in the **peer's** export space, while `receiverHosted` names one in **this**
/// side's. Treating them as the same number resolves a returned callback to the wrong
/// object — the sender's export 3 is not the receiver's export 3.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CapSlot {
    /// A descriptor with no capability (`CapDescriptor.none`), which still occupies
    /// its table position.
    None,
    /// An object the peer hosts: an import from this side's point of view.
    PeerHosted(u32),
    /// An object this side hosts, named by an export id this side assigned.
    /// `promised` is set for `senderPromise`, which means a `Resolve` will follow.
    LocalHosted {
        /// The export id, in this side's table.
        id: u32,
        /// Whether the peer called it a promise (`senderPromise`).
        promised: bool,
    },
    /// A capability inside a peer answer's result, addressed by a transform.
    /// Captured unresolved: resolving it needs the peer answer's tables.
    PeerAnswer {
        /// The question whose answer's result holds it.
        question_id: u32,
        /// The pointer fields to follow; empty means the result root.
        transform: Vec<u16>,
    },
    /// A form this level does not implement (`thirdPartyHosted`).
    Unsupported,
}

/// Reads a `Payload`: its content as a standalone message, plus its capability slots.
///
/// The content is copied out into a message of its own rather than handed over as a
/// slice of the frame. A callee parses `params.reader().root()` expecting the method's
/// arguments, so passing the whole frame would give it the `Message` envelope instead —
/// a payload that parses but means something else entirely. The capability slots
/// address the *payload's* table, which is why they are separate from the content.
fn read_payload(
    payload: wire::rpc_capnp::payload::Reader<'_>,
    bytes: &[u8],
    budget: &mut Budget,
) -> Result<ParamsPayload> {
    let mut cap_slots = Vec::new();
    if payload.reader.is_pointer_non_null(1) {
        let table = payload.get_cap_table(budget)?;
        for i in 0..table.len() {
            let descriptor = table.get(i, budget)?;
            cap_slots.push(descriptor_slot(&descriptor, budget)?);
        }
    }

    // `Payload.content` is pointer slot 0 of the payload struct. Record where that
    // pointer lives instead of copying the object it names into a new message: a
    // `Reader::with_root` over the original frame resolves it in place, the same
    // way C++ reads a nested object with `AnyPointer::Reader::getAs<T>()`.
    //
    // An absent content pointer yields a location whose `from_pointer` resolves to
    // the empty struct, matching what a copy into a fresh message used to produce.
    let root_location = if payload.reader.is_pointer_non_null(0) {
        let ptr_word = payload
            .reader
            .word_index()
            .checked_add(payload.reader.data_size_words())
            .ok_or(capnp::error::Error::OutOfBounds)?;
        Some((payload.reader.segment_id(), ptr_word))
    } else {
        None
    };

    Ok(ParamsPayload {
        bytes: Arc::new(bytes.to_vec()),
        root_location,
        cap_slots,
    })
}

/// The slot a `CapDescriptor` occupies, keeping which side hosts it.
///
/// # Errors
/// - Propagates errors resolving a `receiverAnswer` transform.
fn descriptor_slot(
    descriptor: &wire::rpc_capnp::cap_descriptor::Reader<'_>,
    budget: &mut Budget,
) -> Result<CapSlot> {
    use wire::rpc_capnp::cap_descriptor::CapDescriptorWhich;

    Ok(match descriptor.which() {
        // The remote vat hosts it, so the id is an import on this side.
        Some(CapDescriptorWhich::SenderHosted) => {
            CapSlot::PeerHosted(descriptor.get_sender_hosted())
        }
        Some(CapDescriptorWhich::SenderPromise) => {
            CapSlot::PeerHosted(descriptor.get_sender_promise())
        }
        // This vat hosts it, so the id names one of this side's own exports. Calling it
        // back is a local dispatch, not a frame onto the wire.
        Some(CapDescriptorWhich::ReceiverHosted) => CapSlot::LocalHosted {
            id: descriptor.get_receiver_hosted(),
            promised: false,
        },
        // A capability inside an answer this side already holds. The transform is
        // carried unresolved because resolving it needs the answer tables.
        Some(CapDescriptorWhich::ReceiverAnswer) => {
            let promised = descriptor.get_receiver_answer(budget)?;
            let mut transform = Vec::new();
            if promised.has_transform() {
                let ops = promised.get_transform(budget)?;
                transform.reserve(ops.len());
                for i in 0..ops.len() {
                    let op = ops.get(i, budget)?;
                    if let Some(wire::rpc_capnp::promised_answer::op::OpWhich::GetPointerField) =
                        op.which()
                    {
                        transform.push(op.get_get_pointer_field());
                    }
                }
            }
            CapSlot::PeerAnswer {
                question_id: promised.get_question_id(),
                transform,
            }
        }
        // A null descriptor is a *present* table entry with no object; keeping it as
        // its own variant preserves the position every later index depends on.
        Some(CapDescriptorWhich::None) | None => CapSlot::None,
        // Level 3. Reporting it as unsupported keeps the rest of the payload readable.
        Some(CapDescriptorWhich::ThirdPartyHosted) => CapSlot::Unsupported,
    })
}

/// Applies a return to the question table, returning the id it freed.
///
/// Kept separate from [`receive`] so the pure decoding and the stateful application
/// can be tested independently: a malformed frame never touches the table, and a
/// table violation is reported without depending on how the frame was built.
///
/// # Errors
/// - [`capnp::error::Error::BuildFailed`] when the return names a question that is
///   not outstanding, or when the question already received one.
pub fn apply_return(questions: &QuestionTable, ret: &Return) -> Result<QuestionId> {
    let question_id = match ret {
        Return::Results { question_id, .. }
        | Return::Exception { question_id, .. }
        | Return::Canceled { question_id }
        | Return::ResultsSentElsewhere { question_id }
        | Return::TakeFromOtherQuestion { question_id, .. }
        | Return::AwaitFromThirdParty { question_id } => *question_id,
    };
    questions.receive_return(question_id)?;
    Ok(question_id)
}

/// Opens an answer slot for a call, rejecting a reused id.
///
/// # Errors
/// - [`capnp::error::Error::BuildFailed`] when the id is already open. The peer
///   reusing an id before finishing the previous call would corrupt both tables.
pub fn open_answer(answers: &AnswerTable, call: &Call) -> Result<()> {
    // `sendResultsTo.yourself` means the caller is forwarding this call and expects to
    // collect the results with a later `takeFromOtherQuestion`; recording the flag here
    // is what stops the results from being sent back to it.
    answers.open_with(call.question_id, !call.results_to_caller)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn receive_bytes(bytes: &Arc<Vec<u8>>) -> Result<Inbound> {
        let kind = MessageKind::from_frame_bytes(bytes).unwrap();
        receive(kind, bytes)
    }

    fn call_frame(question_id: u32, interface: u64, method: u16) -> Arc<Vec<u8>> {
        wire::call_frame(question_id, 0, interface, method).unwrap()
    }

    fn return_frame(question_id: u32, which: u16) -> Arc<Vec<u8>> {
        let mut builder = capnp::message::Builder::new_default();
        let root = builder.init_root_struct(1, 1).unwrap();
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Return.to_discriminant().unwrap(),
        )
        .unwrap();
        let ret = root.init_struct(builder.arena_mut(), 0, 2, 1).unwrap();
        ret.set_u32(builder.arena_mut(), 0, question_id).unwrap();
        ret.set_bool_field(builder.arena_mut(), 32, true).unwrap();
        ret.set_u16(builder.arena_mut(), 3, which).unwrap();
        if which == 0 || which == 1 {
            ret.init_struct(builder.arena_mut(), 0, 0, 1).unwrap();
        }
        Arc::new(builder.to_bytes().unwrap())
    }

    #[test]
    fn call_is_decoded_with_its_question_and_method() {
        let bytes = call_frame(7, 0x1234, 3);
        let inbound = receive_bytes(&bytes).unwrap();
        let Inbound::Call(call) = inbound else {
            panic!("expected a call, got {inbound:?}");
        };
        assert_eq!(call.question_id, 7);
        assert_eq!(call.interface_id, 0x1234);
        assert_eq!(call.method, 3);
        assert!(call.results_to_caller, "caller is the default target");
    }

    /// A promised-answer target must be decoded faithfully, not collapsed into
    /// "unknown capability": it is a valid message naming a result that does not
    /// exist yet, and misreporting it would hide a case pipelining has to handle.
    #[test]
    fn promised_answer_target_is_carried() {
        let bytes = wire::promised_call_frame(3, 7, 2, 1).unwrap();
        let Inbound::Call(call) = receive_bytes(&bytes).unwrap() else {
            panic!("expected a call");
        };
        assert_eq!(
            call.target,
            Target::PromisedAnswer {
                question_id: 7,
                transform: vec![2],
            }
        );
    }

    /// A call to an export names that export, not a promised answer.
    #[test]
    fn imported_cap_target_is_carried() {
        let bytes = call_frame(1, 0x55, 4);
        let Inbound::Call(call) = receive_bytes(&bytes).unwrap() else {
            panic!("expected a call");
        };
        assert_eq!(call.target, Target::ImportedCap(0));
        assert_eq!(call.method, 4);
        assert_eq!(call.interface_id, 0x55);
    }

    #[test]
    fn finish_carries_its_question_id() {
        let bytes = wire::finish_frame(9).unwrap();
        assert_eq!(
            receive_bytes(&bytes).unwrap(),
            Inbound::Finish(Finish {
                question_id: 9,
                // `releaseResultCaps` defaults true and `finish_frame` writes it.
                release_result_caps: true,
            })
        );
    }

    #[test]
    fn bootstrap_carries_its_question_id() {
        let bytes = Arc::new(wire::encode_kind(MessageKind::Bootstrap, 1).unwrap());
        assert_eq!(receive_bytes(&bytes).unwrap(), Inbound::Bootstrap(0));
    }

    /// The generated `Message` union builders select their member.
    ///
    /// A message written through one of these must be readable back through the same
    /// reader, which only works if the union discriminant was written. The checked-in
    /// `rpc_capnp.rs` was generated before the generator emitted the selection, so every
    /// builder in it wrote a payload with no member selected — the frame decoded as
    /// whatever `Message` defaults to.
    #[test]
    fn generated_union_builders_write_their_discriminant() {
        // `Message.kind` is a group holding the union; `init_bootstrap` selects
        // `bootstrap` (ordinal 8) and returns the body builder.
        let mut builder = capnp::message::Builder::new_default();
        let root = builder.init_root_struct(1, 1).unwrap();
        let msg = wire::rpc_capnp::message::Builder { builder: root };
        msg.init_bootstrap(builder.arena_mut()).unwrap();
        let bytes = builder.to_bytes().unwrap();

        let reader = capnp::message::Reader::new(&bytes).unwrap();
        let mut budget = Budget::new(64);
        let root = reader.root(&mut budget).unwrap();
        let msg = wire::rpc_capnp::message::Reader { reader: root };
        assert_eq!(
            msg.which(),
            Some(wire::rpc_capnp::message::MessageWhich::Bootstrap),
            "the builder must select the member it initialised"
        );
    }

    /// Every return variant must decode to a distinct action: collapsing them would
    /// make a canceled call look successful.
    #[test]
    fn return_variants_are_distinguished() {
        // `Return.results` is discriminant 0.
        let bytes = return_frame(11, 0);
        let Inbound::Return(ret) = receive_bytes(&bytes).unwrap() else {
            panic!("expected a return");
        };
        match ret {
            Return::Results { question_id, .. } => assert_eq!(question_id, 11),
            other => panic!("expected results, got {other:?}"),
        }

        // `canceled` is discriminant 2.
        let bytes = return_frame(12, 2);
        let Inbound::Return(ret) = receive_bytes(&bytes).unwrap() else {
            panic!("expected a return");
        };
        assert_eq!(ret, Return::Canceled { question_id: 12 });
    }

    /// Unsupported message kinds are echoed rather than dropped, so the peer can
    /// unblock the question instead of waiting forever.
    #[test]
    fn unsupported_kinds_are_echoed() {
        // `Resolve` is implemented now, so it is not in this list: a bare envelope with
        // a `cap` union member missing is a *malformed* resolve, not an unsupported one.
        for kind in [MessageKind::Provide, MessageKind::Join] {
            let bytes = Arc::new(wire::encode_kind(kind, 1).unwrap());
            assert_eq!(receive_bytes(&bytes).unwrap(), Inbound::SendUnimplemented);
        }
    }

    #[test]
    fn unknown_discriminant_is_echoed() {
        // 99 is not a message kind this build knows. Patching the root's data word
        // directly is the only way to encode a discriminant the builder refuses.
        let base = wire::encode_kind(MessageKind::Bootstrap, 1).unwrap();
        let mut raw = (*base).clone();
        // Segment table (8 bytes) + root pointer (8 bytes) puts the root data at 16.
        raw[16..18].copy_from_slice(&99u16.to_le_bytes());
        let bytes = Arc::new(raw);
        assert_eq!(receive_bytes(&bytes).unwrap(), Inbound::SendUnimplemented);
    }

    /// A return for a question this side never asked is a protocol violation, not a
    /// silently ignored frame.
    #[test]
    fn return_for_unknown_question_is_rejected_by_the_table() {
        let questions = QuestionTable::new();
        let ret = Return::Canceled { question_id: 5 };
        assert!(apply_return(&questions, &ret).is_err());
    }

    #[test]
    fn return_is_applied_to_an_outstanding_question() {
        let questions = QuestionTable::new();
        let id = questions.allocate(true).unwrap();
        let ret = Return::Canceled { question_id: id };
        assert_eq!(apply_return(&questions, &ret).unwrap(), id);
        assert_eq!(
            questions.get(id).unwrap().unwrap().state(),
            &crate::tables::QuestionState::ReturnReceived
        );
        // A second return for the same question is a duplicate.
        assert!(apply_return(&questions, &ret).is_err());
    }

    #[test]
    fn reusing_an_open_answer_is_rejected() {
        let answers = AnswerTable::new();
        let call = Call {
            question_id: 4,
            target: Target::ImportedCap(0),
            interface_id: 0,
            method: 0,
            params: ParamsPayload {
                bytes: Arc::new(vec![0u8; 16]),
                root_location: None,
                cap_slots: Vec::new(),
            },
            results_to_caller: true,
        };
        assert!(open_answer(&answers, &call).is_ok());
        assert!(open_answer(&answers, &call).is_err());
    }

    /// Abort carries the peer's reason and whether it blames itself.
    #[test]
    fn abort_is_decoded() {
        let bytes = Arc::new(wire::abort_frame("peer exploded").unwrap());
        let Inbound::Abort(abort) = receive_bytes(&bytes).unwrap() else {
            panic!("expected an abort");
        };
        assert_eq!(abort.reason, "peer exploded");
    }

    /// Release names the export and how many references to drop.
    #[test]
    fn release_is_decoded() {
        let bytes = Arc::new(wire::release_frame(6, 2).unwrap());
        assert_eq!(
            receive_bytes(&bytes).unwrap(),
            Inbound::Release(Release { id: 6, count: 2 })
        );
    }

    /// A `senderLoopback` disembargo names the promise it embargoes and the id to echo.
    #[test]
    fn disembargo_is_decoded() {
        let bytes = Arc::new(wire::disembargo_sender_frame(Some(7), None, 42).unwrap());
        let Inbound::Disembargo(disembargo) = receive_bytes(&bytes).unwrap() else {
            panic!("expected a disembargo");
        };
        assert_eq!(
            disembargo,
            Disembargo {
                question_id: Some(7),
                imported_cap: None,
                embargo_id: 42,
            },
            "the promise and the id both survive decoding"
        );
    }

    /// A `receiverLoopback` answers an embargo this side sent. This implementation
    /// never sends one, so receiving it means the peer is answering something that
    /// never happened.
    #[test]
    fn receiver_loopback_without_a_request_is_rejected() {
        let mut builder = capnp::message::Builder::new_default();
        let root = builder.init_root_struct(1, 1).unwrap();
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Disembargo.to_discriminant().unwrap(),
        )
        .unwrap();
        let disembargo = root.init_struct(builder.arena_mut(), 0, 1, 2).unwrap();
        disembargo.set_u16(builder.arena_mut(), 2, 1).unwrap(); // receiverLoopback
        disembargo.set_u32(builder.arena_mut(), 0, 9).unwrap();
        let target = disembargo
            .init_struct(builder.arena_mut(), 0, 1, 1)
            .unwrap();
        target.set_u16(builder.arena_mut(), 2, 0).unwrap();
        target.set_u32(builder.arena_mut(), 0, 0).unwrap();
        let bytes = Arc::new(builder.to_bytes().unwrap());
        assert!(receive_bytes(&bytes).is_err());
    }

    /// A `Disembargo` with no target cannot be acted on: the protocol identifies an
    /// embargo by the pair (target, id).
    #[test]
    fn disembargo_without_a_target_is_rejected() {
        let mut builder = capnp::message::Builder::new_default();
        let root = builder.init_root_struct(1, 1).unwrap();
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Disembargo.to_discriminant().unwrap(),
        )
        .unwrap();
        let disembargo = root.init_struct(builder.arena_mut(), 0, 1, 2).unwrap();
        disembargo.set_u16(builder.arena_mut(), 2, 0).unwrap();
        disembargo.set_u32(builder.arena_mut(), 0, 1).unwrap();
        let bytes = Arc::new(builder.to_bytes().unwrap());
        assert!(receive_bytes(&bytes).is_err());
    }

    /// A call whose params slot is missing is malformed: dispatching it would hand
    /// the callee a payload that does not exist.
    #[test]
    fn call_without_params_is_rejected() {
        let bytes = Arc::new(wire::encode_kind(MessageKind::Call, 1).unwrap());
        assert!(receive_bytes(&bytes).is_err());
    }

    /// Params are delivered as the method's own arguments, not as the frame.
    ///
    /// A callee parses `params.reader().root()` expecting its parameter struct. Passing
    /// the frame would give it the `Message` envelope: a value that parses cleanly and
    /// means something else entirely, which is the kind of mistake that only shows up
    /// when a real client calls.
    #[test]
    fn params_are_delivered_as_the_method_arguments() {
        let bytes = call_frame(1, 0, 0);
        let Inbound::Call(call) = receive_bytes(&bytes).unwrap() else {
            panic!("expected a call");
        };
        // The frame's root is the `Message` envelope: one data word holding the kind.
        let reader = capnp::message::Reader::new(&bytes).unwrap();
        let mut budget = Budget::new(64);
        let frame_root = reader.root(&mut budget).unwrap();
        assert_eq!(
            frame_root.data_size_words(),
            1,
            "the envelope has one data word"
        );

        // The payload keeps the frame bytes in place and records where the content
        // pointer lives, rather than copying the content into a standalone message.
        assert_eq!(
            call.params.bytes.len(),
            bytes.len(),
            "payload bytes are the frame, passed through without a copy"
        );
        let (segment_id, word_index) = call.params.root_location.expect("a call carries content");
        assert_eq!(segment_id, 0, "single-segment frame");
        assert!(
            word_index > 0,
            "content sits inside the Call, not at the root"
        );

        // Reading from the recorded location yields the content, not the envelope:
        // this frame's content is a byte list, which is not a struct, so resolving
        // it as a root struct fails while the envelope's root parses fine.
        let params = capnp::message::Reader::with_root(&bytes, segment_id, word_index).unwrap();
        assert!(
            params.root(&mut Budget::new(64)).is_err(),
            "the recorded root resolves the content (a list), not the envelope"
        );
    }

    /// The loop itself is `Send`: it holds only owned data, so a future driving it
    /// can be spawned.
    #[test]
    fn inbound_is_send() {
        fn assert_send<T: Send>() {}
        assert_send::<Inbound>();
        assert_send::<Call>();
        assert_send::<Return>();
    }
}
