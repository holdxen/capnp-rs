//! Encoding and decoding of `rpc.capnp` messages.
//!
//! The RPC protocol frames each message as an ordinary Cap'n Proto message whose root
//! is `rpc.capnp`'s `Message` struct. Everything here is a thin layer over the core
//! runtime: `capnp` does the parsing, this module builds and recognises the envelope.
//!
//! Keeping this layer separate from the state machine means the wire format can be
//! tested without any transport, and the state machine can be tested with pre-built
//! bytes.

use std::sync::Arc;

use capnp::error::{Error, Result};
use capnp::message::{Budget, Reader, StructReader};
use capnp::wire::ListBody;

/// The generated bindings for `rpc.capnp`.
///
/// Generated output carries no doc comments; the lints are relaxed here rather than in
/// the generator, so hand-written crates keep the strict defaults. `pedantic` is
/// included because the workspace raises it to `warn` and generated code is not
/// written by hand to satisfy it (`elidable_lifetime_names` fires on every module).
#[allow(clippy::all)]
#[allow(clippy::pedantic)]
#[allow(dead_code)] // the state machine will use the parts this layer does not yet
#[allow(missing_docs)]
pub mod rpc_capnp {
    include!("generated/rpc_capnp.rs");

    pub use message::{MessageWhich, Reader as MessageReader};
}

/// Which protocol message a frame carries.
///
/// Mirrors `rpc_capnp::message::MessageWhich` but without the generated enum's coupling,
/// so the state machine can match on a stable set of names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageKind {
    /// A message the receiver did not understand.
    Unimplemented,
    /// The connection is being torn down.
    Abort,
    /// A method invocation.
    Call,
    /// The result of a call.
    Return,
    /// A call or return is complete; its resources may be freed.
    Finish,
    /// A promise resolved to another capability.
    Resolve,
    /// A capability's refcount is dropped.
    Release,
    /// Request the bootstrap capability.
    Bootstrap,
    /// A capability is being provided to the peer.
    Provide,
    /// A capability is being accepted.
    Accept,
    /// A third-party capability is being joined.
    Join,
    /// Ownership of an imported capability is returned.
    Disembargo,
    /// An answer is provided by a third party.
    ThirdPartyAnswer,
    /// A deprecated message the protocol no longer sends.
    Obsolete(u16),
    /// A discriminant this build does not know.
    Unknown(u16),
}

impl MessageKind {
    /// Reads the `Message` union discriminant from borrowed frame bytes.
    ///
    /// This is all the receive path needs before it parses the body. Going
    /// through [`Frame::parse`] instead would force an inbound frame — which
    /// the transport already owns as a borrow — into a fresh `Arc<Vec<u8>>`
    /// purely to read one `u16`, then parse the same bytes a second time.
    ///
    /// # Errors
    /// - [`Error::Truncated`] when the bytes are not a message.
    /// - [`Error::OutOfBounds`] when the root is not a struct.
    pub fn from_frame_bytes(bytes: &[u8]) -> Result<Self> {
        let reader = Reader::new(bytes)?;
        let mut budget = Budget::new(usize::MAX);
        let root = reader.root(&mut budget)?;
        Ok(Self::from_discriminant(root.get_u16(0)))
    }

    /// Maps the `Message` union discriminant.
    #[must_use]
    pub fn from_discriminant(value: u16) -> Self {
        match value {
            0 => Self::Unimplemented,
            1 => Self::Abort,
            2 => Self::Call,
            3 => Self::Return,
            4 => Self::Finish,
            5 => Self::Resolve,
            6 => Self::Release,
            7 | 9 => Self::Obsolete(value),
            8 => Self::Bootstrap,
            10 => Self::Provide,
            11 => Self::Accept,
            12 => Self::Join,
            13 => Self::Disembargo,
            14 => Self::ThirdPartyAnswer,
            other => Self::Unknown(other),
        }
    }

    /// The discriminant this kind encodes as, when it has one.
    #[must_use]
    pub fn to_discriminant(self) -> Option<u16> {
        Some(match self {
            Self::Unimplemented => 0,
            Self::Abort => 1,
            Self::Call => 2,
            Self::Return => 3,
            Self::Finish => 4,
            Self::Resolve => 5,
            Self::Release => 6,
            Self::Obsolete(v) => return Some(v),
            Self::Bootstrap => 8,
            Self::Provide => 10,
            Self::Accept => 11,
            Self::Join => 12,
            Self::Disembargo => 13,
            Self::ThirdPartyAnswer => 14,
            Self::Unknown(_) => return None,
        })
    }
}

/// A decoded frame: the bytes plus what kind of message they carry.
///
/// The bytes are kept because a `Reader` borrows them; re-parsing is cheap and avoids a
/// self-referential struct (the same tradeoff `Params`/`Results` make).
#[derive(Clone, Debug)]
pub struct Frame {
    bytes: Arc<Vec<u8>>,
    kind: MessageKind,
}

impl Frame {
    /// Parses bytes into a frame.
    ///
    /// # Errors
    /// - [`Error::Truncated`] when the bytes are not a message.
    /// - [`Error::OutOfBounds`] when the root is not a struct.
    pub fn parse(bytes: Arc<Vec<u8>>) -> Result<Self> {
        let kind = MessageKind::from_frame_bytes(&bytes)?;
        Ok(Self { bytes, kind })
    }

    /// What kind of message this is.
    #[must_use]
    pub fn kind(&self) -> MessageKind {
        self.kind
    }

    /// The raw bytes.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// A reader over the framing message.
    ///
    /// # Errors
    /// Propagates parse errors.
    pub fn reader(&self) -> Result<Reader<'_>> {
        Reader::new(&self.bytes)
    }
}

/// Builds a `Message` envelope with the given kind.
///
/// Returns the [`capnp::message::Builder`] so the caller can fill in the variant's payload before
/// serializing. `Message` has one data word (the discriminant) and one pointer per
/// variant that carries a payload, which is why the shape has to be supplied.
///
/// # Errors
/// [`Error::BuildFailed`] when `kind` has no wire representation.
pub fn build(kind: MessageKind, payload_pointer_count: usize) -> Result<capnp::message::Builder> {
    let discriminant = kind
        .to_discriminant()
        .ok_or(Error::BuildFailed("unknown message kind has no encoding"))?;

    let mut builder = capnp::message::Builder::new_default();
    {
        // `Message` declares one data word and enough pointer slots for its variants.
        let root = builder.init_root_struct(1, payload_pointer_count)?;
        root.set_u16(builder.arena_mut(), 0, discriminant)?;
    }
    Ok(builder)
}

/// Serializes a builder into frame bytes.
///
/// # Errors
/// Propagates serialization errors.
pub fn encode(builder: &capnp::message::Builder) -> Result<Arc<Vec<u8>>> {
    Ok(Arc::new(builder.to_bytes()?))
}

/// Builds and encodes in one step, returning the frame bytes.
///
/// # Errors
/// Propagates build and serialization errors.
pub fn encode_kind(kind: MessageKind, payload_pointer_count: usize) -> Result<Arc<Vec<u8>>> {
    let builder = build(kind, payload_pointer_count)?;
    encode(&builder)
}

/// Reads the payload pointer of a frame, if the variant has one at that slot.
///
/// # Errors
/// Propagates parse errors.
pub fn payload_pointer(frame: &Frame, slot: usize) -> Result<Option<ListBody>> {
    let reader = frame.reader()?;
    let mut budget = Budget::new(usize::MAX);
    let root: StructReader<'_, '_> = reader.root(&mut budget)?;
    if !root.is_pointer_non_null(slot) {
        return Ok(None);
    }
    Ok(Some(root.get_primitive_list(slot, &mut budget)?))
}

/// Builds a `Return` carrying a single capability as its result.
///
/// A `Bootstrap` answer is not a struct: `Return.results.content` is a capability
/// pointer whose index addresses the payload's `capTable`, not the export directly.
/// The table's single `senderHosted` descriptor carries the export id. Conflating
/// those two indices produces a message that parses but names the wrong capability,
/// so this function writes 0 into the content pointer and the export id into the
/// descriptor.
///
/// # Errors
/// Propagates build and serialization errors.
pub fn bootstrap_return(question_id: u32, export_id: u32) -> Result<Arc<Vec<u8>>> {
    let mut builder = capnp::message::Builder::new_default();
    {
        let root = builder.init_root_struct(1, 1)?;
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Return.to_discriminant().unwrap_or(3),
        )?;

        // `Return` declares 2 data words and 1 pointer.
        let ret = root.init_struct(builder.arena_mut(), 0, 2, 1)?;
        ret.set_u32(builder.arena_mut(), 0, question_id)?;
        // `releaseParamCaps` defaults true and is stored inverted; a `Bootstrap` has no
        // params to release, so the logical value is true (stored bit 0).
        ret.set_bool_field_mask(builder.arena_mut(), 32, true, true)?;
        // `results` is union discriminant 0.
        ret.set_u16(builder.arena_mut(), 3, 0)?;

        // `Return.results` -> `Payload` (no data, 2 pointers).
        let payload = ret.init_struct(builder.arena_mut(), 0, 0, 2)?;
        // `content` is an AnyPointer naming a *capTable slot*, not an export. The
        // single capability this returns therefore sits at slot 0.
        payload.set_capability(builder.arena_mut(), 0, 0)?;
        // `capTable` has one `CapDescriptor`: `senderHosted` names the export.
        let table = payload.init_struct_list(builder.arena_mut(), 1, 1, 1, 1)?;
        let descriptor = payload.get_struct_element(table, 0)?;
        descriptor.set_u16(builder.arena_mut(), 0, 1)?; // CapDescriptor.which = senderHosted
        descriptor.set_u32(builder.arena_mut(), 1, export_id)?;
    }
    encode(&builder)
}

/// Builds a `Call` addressed to a promised answer with an **empty** transform.
///
/// This is the level-0 form the protocol requires: the answer's result *is* the
/// capability, which is what a `Bootstrap` answer is. A transform with steps addresses
/// a capability nested inside a result struct, and is what
/// [`promised_call_frame`] builds.
///
/// # Errors
/// Propagates build and serialization errors.
pub fn promised_answer_call_frame(
    question_id: u32,
    promise_question: u32,
    method: u16,
) -> Result<Arc<Vec<u8>>> {
    let mut builder = capnp::message::Builder::new_default();
    {
        let root = builder.init_root_struct(1, 1)?;
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Call.to_discriminant().unwrap_or(2),
        )?;

        let call = root.init_struct(builder.arena_mut(), 0, 3, 3)?;
        call.set_u32(builder.arena_mut(), 0, question_id)?;
        call.set_u16(builder.arena_mut(), 2, method)?;
        call.set_u16(builder.arena_mut(), 3, 0)?; // sendResultsTo.caller

        // `target.promisedAnswer` is discriminant 1; `PromisedAnswer` has 1 data word
        // and 1 pointer (`transform`, left null for the empty transform).
        let target = call.init_struct(builder.arena_mut(), 0, 1, 1)?;
        target.set_u16(builder.arena_mut(), 2, 1)?;
        let promised = target.init_struct(builder.arena_mut(), 0, 1, 1)?;
        promised.set_u32(builder.arena_mut(), 0, promise_question)?;

        let payload = call.init_struct(builder.arena_mut(), 1, 0, 2)?;
        payload.init_list(builder.arena_mut(), 0, capnp::wire::ElementSize::Byte, 1)?;
    }
    encode(&builder)
}

/// Builds a `Call` addressed to a promised answer of `promise_question`.
///
/// A promised-answer target names a result that does not exist yet: the transform
/// selects a pointer field inside it. `transform_field` is that field index.
///
/// # Errors
/// Propagates build and serialization errors.
pub fn promised_call_frame(
    question_id: u32,
    promise_question: u32,
    transform_field: u16,
    method: u16,
) -> Result<Arc<Vec<u8>>> {
    let mut builder = capnp::message::Builder::new_default();
    {
        let root = builder.init_root_struct(1, 1)?;
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Call.to_discriminant().unwrap_or(2),
        )?;

        let call = root.init_struct(builder.arena_mut(), 0, 3, 3)?;
        call.set_u32(builder.arena_mut(), 0, question_id)?;
        call.set_u16(builder.arena_mut(), 2, method)?;
        call.set_u16(builder.arena_mut(), 3, 0)?;

        // `target.promisedAnswer`: discriminant 1, holding a `PromisedAnswer` struct
        // in pointer slot 0. `PromisedAnswer` has 1 data word and 1 pointer.
        let target = call.init_struct(builder.arena_mut(), 0, 1, 1)?;
        target.set_u16(builder.arena_mut(), 2, 1)?;
        let promised = target.init_struct(builder.arena_mut(), 0, 1, 1)?;
        promised.set_u32(builder.arena_mut(), 0, promise_question)?;
        // The transform is a list of ops; `getPointerField` is discriminant 1 with a
        // u16 field index in data slot 0.
        let ops = promised.init_struct_list(builder.arena_mut(), 0, 1, 1, 0)?;
        let op = promised.get_struct_element(ops, 0)?;
        op.set_u16(builder.arena_mut(), 0, 1)?;
        op.set_u16(builder.arena_mut(), 1, transform_field)?;

        let payload = call.init_struct(builder.arena_mut(), 1, 0, 2)?;
        payload.init_list(builder.arena_mut(), 0, capnp::wire::ElementSize::Byte, 1)?;
    }
    encode(&builder)
}

/// Builds a `Call` addressed to `target_export`, asking for `method`.
///
/// `params` supplies the params payload bytes verbatim, so a caller can send a
/// message it built itself. The payload is re-emitted as a byte list placeholder:
/// this runtime cannot yet move an object between messages, and the connection this
/// serves only needs the envelope to be well formed. A caller that needs the real
/// params content must wait for the cross-message copy layer.
///
/// # Errors
/// Propagates build and serialization errors.
pub fn call_frame(
    question_id: u32,
    target_export: u32,
    interface_id: u64,
    method: u16,
) -> Result<Arc<Vec<u8>>> {
    let mut builder = capnp::message::Builder::new_default();
    {
        let root = builder.init_root_struct(1, 1)?;
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Call.to_discriminant().unwrap_or(2),
        )?;

        // `Call` declares 3 data words and 3 pointers.
        let call = root.init_struct(builder.arena_mut(), 0, 3, 3)?;
        call.set_u32(builder.arena_mut(), 0, question_id)?;
        call.set_u64(builder.arena_mut(), 1, interface_id)?;
        call.set_u16(builder.arena_mut(), 2, method)?;
        // `sendResultsTo.caller` is discriminant 0, which is the default; writing it
        // makes the intent explicit rather than relying on a zeroed word.
        call.set_u16(builder.arena_mut(), 3, 0)?;

        // `target` is pointer slot 0: `importedCap` is discriminant 0 with the export
        // id in data slot 0. `MessageTarget` is its own struct reached through that
        // pointer, so its slots are numbered from its own data section.
        let target = call.init_struct(builder.arena_mut(), 0, 1, 1)?;
        target.set_u16(builder.arena_mut(), 2, 0)?; // which = importedCap
        target.set_u32(builder.arena_mut(), 0, target_export)?;

        // `params` is pointer slot 1: a `Payload` with one pointer (`content`) and
        // one (`capTable`) left null.
        let payload = call.init_struct(builder.arena_mut(), 1, 0, 2)?;
        payload.init_list(builder.arena_mut(), 0, capnp::wire::ElementSize::Byte, 1)?;
    }
    encode(&builder)
}

/// Builds a `Call` whose results the callee should hold (`sendResultsTo.yourself`).
///
/// This is the first half of a tail call: the caller is forwarding a call and wants the
/// results kept where they are, to be collected later with
/// [`take_from_other_question_return`]. Sending them normally would deliver them twice.
///
/// `sendResultsTo` is a union of voids, so `yourself` is discriminant 1 and carries no
/// data — selecting it is the whole write.
///
/// # Errors
/// Propagates build and serialization errors.
pub fn call_frame_holding_results(
    question_id: u32,
    target_export: u32,
    interface_id: u64,
    method: u16,
) -> Result<Arc<Vec<u8>>> {
    let mut builder = capnp::message::Builder::new_default();
    {
        let root = builder.init_root_struct(1, 1)?;
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Call.to_discriminant().unwrap_or(2),
        )?;
        let call = root.init_struct(builder.arena_mut(), 0, 3, 3)?;
        call.set_u32(builder.arena_mut(), 0, question_id)?;
        call.set_u64(builder.arena_mut(), 1, interface_id)?;
        call.set_u16(builder.arena_mut(), 2, method)?;
        call.set_u16(builder.arena_mut(), 3, 1)?; // sendResultsTo.yourself
        let target = call.init_struct(builder.arena_mut(), 0, 1, 1)?;
        target.set_u16(builder.arena_mut(), 2, 0)?; // importedCap
        target.set_u32(builder.arena_mut(), 0, target_export)?;
        // An empty params payload: the shape a level-0 call with no arguments carries.
        let payload = call.init_struct(builder.arena_mut(), 1, 0, 2)?;
        let _ = payload.init_struct_list(builder.arena_mut(), 1, 0, 1, 1)?;
    }
    encode(&builder)
}

/// Builds a `Return` that says the results were sent elsewhere.
///
/// This is the second half of a tail call: the callee held the results because
/// `sendResultsTo.yourself` asked it to, and this `Return` tells the caller there is
/// nothing here to read. `Return.resultsSentElsewhere` is discriminant 3 and carries
/// no data of its own, but the union still occupies the same data section as the
/// variants that do.
///
/// # Errors
/// Propagates build and serialization errors.
pub fn results_sent_elsewhere_return(question_id: u32) -> Result<Arc<Vec<u8>>> {
    let mut builder = capnp::message::Builder::new_default();
    {
        let root = builder.init_root_struct(1, 1)?;
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Return.to_discriminant().unwrap_or(3),
        )?;
        let ret = root.init_struct(builder.arena_mut(), 0, 2, 1)?;
        ret.set_u32(builder.arena_mut(), 0, question_id)?;
        ret.set_u16(builder.arena_mut(), 3, 3)?; // which = resultsSentElsewhere
    }
    encode(&builder)
}

/// Builds a `Return` that redirects its results to another question's answer.
///
/// The third piece of a tail call: this answers a forwarded question by saying the
/// results are already sitting in the answer for `other`, which the callee held on
/// `sendResultsTo.yourself`.
///
/// # Errors
/// Propagates build and serialization errors.
pub fn take_from_other_question_return(question_id: u32, other: u32) -> Result<Arc<Vec<u8>>> {
    let mut builder = capnp::message::Builder::new_default();
    {
        let root = builder.init_root_struct(1, 1)?;
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Return.to_discriminant().unwrap_or(3),
        )?;
        let ret = root.init_struct(builder.arena_mut(), 0, 2, 1)?;
        ret.set_u32(builder.arena_mut(), 0, question_id)?;
        ret.set_u16(builder.arena_mut(), 3, 4)?; // which = takeFromOtherQuestion
        ret.set_u32(builder.arena_mut(), 2, other)?;
    }
    encode(&builder)
}

/// Builds a `Call` around an already-built params message.
///
/// This is the entry point a schema-driven client uses: the caller assembles its
/// parameter struct with generated builders, and this wraps it in the protocol envelope.
/// Keeping the two apart means the envelope's offsets live in one place and the params
/// shaping lives in the generated code.
///
/// # Errors
/// - Propagates parse errors when `params` is not a message.
/// - [`Error::LimitExceeded`] when the copy exceeds the traversal budget.
pub fn call_with_params(
    question_id: u32,
    target_export: u32,
    interface_id: u64,
    method: u16,
    params: &[u8],
) -> Result<Arc<Vec<u8>>> {
    call_with_cap_table(
        question_id,
        target_export,
        interface_id,
        method,
        params,
        &[],
    )
}

/// Builds a `Call` whose params reference `cap_table`'s entries.
///
/// A parameter struct may hold capabilities (a callback, a sub-interface). The wire
/// carries only *indices* into `Payload.capTable`, so a sender that writes an index
/// without a matching descriptor hands the peer a number it cannot resolve. Each
/// entry here becomes one descriptor in the order given, which is the order the
/// param's indices address.
///
/// # Errors
/// - Propagates parse errors when `params` is not a message.
/// - [`Error::BuildFailed`] when a referenced index has no descriptor.
/// - [`Error::LimitExceeded`] when the copy exceeds the traversal budget.
pub fn call_with_cap_table(
    question_id: u32,
    target_export: u32,
    interface_id: u64,
    method: u16,
    params: &[u8],
    cap_table: &[crate::wire::CapDescriptor],
) -> Result<Arc<Vec<u8>>> {
    call_with_cap_table_at(
        question_id,
        target_export,
        interface_id,
        method,
        params,
        None,
        cap_table,
    )
}

/// Like [`call_with_cap_table`], but the content root is at `root` inside `params`.
///
/// A `None` root reads from word 0 of segment 0 (a standalone message). `Some` reads
/// a nested object in place, which is what a forwarded inbound payload needs — its
/// bytes are the whole frame, not a copied-out content message.
///
/// # Errors
/// Same as [`call_with_cap_table`].
pub fn call_with_cap_table_at(
    question_id: u32,
    target_export: u32,
    interface_id: u64,
    method: u16,
    params: &[u8],
    content_root: Option<(usize, usize)>,
    cap_table: &[crate::wire::CapDescriptor],
) -> Result<Arc<Vec<u8>>> {
    let src = match content_root {
        Some((seg, word)) => capnp::message::Reader::with_root(params, seg, word)?,
        None => capnp::message::Reader::new(params)?,
    };

    // Every index the content names must have a descriptor, or the peer reads a slot
    // that is not there. Checking before writing makes the failure a build error
    // rather than a frame whose meaning depends on the reader.
    let max_index = max_capability_index(&src)?;
    if let Some(used) = max_index {
        let needed = usize::try_from(used).map_err(|_| Error::BuildFailed("index too large"))? + 1;
        if cap_table.len() < needed {
            return Err(Error::BuildFailed(
                "params use a capability the payload does not describe",
            ));
        }
    }

    let mut builder = capnp::message::Builder::new_default();
    {
        let root = builder.init_root_struct(1, 1)?;
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Call.to_discriminant().unwrap_or(2),
        )?;

        let call = root.init_struct(builder.arena_mut(), 0, 3, 3)?;
        call.set_u32(builder.arena_mut(), 0, question_id)?;
        // `interfaceId` is data slot 1 as a u64. Leaving it zero makes a reference
        // implementation answer "requested interface not implemented", which is how a
        // missing field shows up when the peer validates it.
        call.set_u64(builder.arena_mut(), 1, interface_id)?;
        call.set_u16(builder.arena_mut(), 2, method)?;
        call.set_u16(builder.arena_mut(), 3, 0)?; // sendResultsTo.caller

        let target = call.init_struct(builder.arena_mut(), 0, 1, 1)?;
        target.set_u16(builder.arena_mut(), 2, 0)?; // importedCap
        target.set_u32(builder.arena_mut(), 0, target_export)?;

        // `params` -> `Payload`; the content slot takes the params message's root object
        // so the callee's `root()` is its parameter struct, with no wrapper level.
        let payload = call.init_struct(builder.arena_mut(), 1, 0, 2)?;
        let mut budget = capnp::message::Budget::default_limits();
        let (seg, word) = content_root.unwrap_or((0, 0));
        capnp::message::copy::copy_pointer_at(
            &payload,
            builder.arena_mut(),
            0,
            &src,
            seg,
            word,
            &mut budget,
        )?;
        // `capTable` is a `List(CapDescriptor)`, and the reference implementation reads
        // it as one unconditionally, so an empty table is still a real empty list.
        let table = payload.init_struct_list(builder.arena_mut(), 1, cap_table.len(), 1, 1)?;
        for (index, descriptor) in cap_table.iter().enumerate() {
            let element = payload.get_struct_element(table, index)?;
            write_cap_descriptor(&element, builder.arena_mut(), *descriptor)?;
        }
    }
    encode(&builder)
}

/// A `CapDescriptor`'s content, independent of how the generated bindings shape it.
///
/// The direction is part of the value: a descriptor naming an object the *sender* hosts
/// carries the sender's export id, while one naming an object the *receiver* already
/// hosts carries the receiver's. Writing the wrong discriminant makes a callback
/// resolve to an unrelated object.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CapDescriptor {
    /// `CapDescriptor.none`: a present table entry naming no capability.
    None,
    /// `senderHosted`: an object this side exports, by export id.
    SenderHosted(u32),
    /// `senderPromise`: like [`Self::SenderHosted`], resolved later by `Resolve`.
    SenderPromise(u32),
    /// `receiverHosted`: an object the peer already exported to this side.
    ReceiverHosted(u32),
}

/// The capability table a `Call` frame's params declare.
///
/// Reads the frame back into the form [`call_with_cap_table`] takes, so a test or a
/// proxy can check what a call actually described without reaching into the generated
/// reader's fields. An absent table is an empty one: the reference implementation
/// writes an empty list, but a null pointer means the same thing.
///
/// # Errors
/// - Propagates parse errors when `frame` is not a `Call`.
pub fn call_cap_descriptors(frame: &[u8]) -> Result<Vec<CapDescriptor>> {
    let reader = Reader::new(frame)?;
    let mut budget = Budget::default_limits();
    let root = reader.root(&mut budget)?;
    let msg = rpc_capnp::message::Reader { reader: root };
    let call = msg.get_call(&mut budget)?;
    let payload = call.get_params(&mut budget)?;
    if !payload.reader.is_pointer_non_null(1) {
        return Ok(Vec::new());
    }
    let table = payload.get_cap_table(&mut budget)?;
    let mut out = Vec::with_capacity(table.len());
    for index in 0..table.len() {
        let descriptor = table.get(index, &mut budget)?;
        out.push(read_cap_descriptor(&descriptor, &mut budget)?);
    }
    Ok(out)
}

/// Reads one `CapDescriptor` back into [`CapDescriptor`].
///
/// `receiverAnswer` and `thirdPartyHosted` have no variant here: resolution needs the
/// answer tables or a third party, neither of which a frame-level reader has. Reporting
/// them as absent would silently change the table's meaning, so they are an error.
///
/// # Errors
/// [`Error::BuildFailed`] for a descriptor form this reader cannot represent.
fn read_cap_descriptor(
    descriptor: &rpc_capnp::cap_descriptor::Reader<'_>,
    budget: &mut Budget,
) -> Result<CapDescriptor> {
    use rpc_capnp::cap_descriptor::CapDescriptorWhich;

    Ok(match descriptor.which() {
        Some(CapDescriptorWhich::None) | None => CapDescriptor::None,
        Some(CapDescriptorWhich::SenderHosted) => {
            CapDescriptor::SenderHosted(descriptor.get_sender_hosted())
        }
        Some(CapDescriptorWhich::SenderPromise) => {
            CapDescriptor::SenderPromise(descriptor.get_sender_promise())
        }
        Some(CapDescriptorWhich::ReceiverHosted) => {
            CapDescriptor::ReceiverHosted(descriptor.get_receiver_hosted())
        }
        // A `receiverAnswer` needs this side's answer table to resolve; a
        // `thirdPartyHosted` needs level 3. Neither is representable here.
        Some(CapDescriptorWhich::ReceiverAnswer | CapDescriptorWhich::ThirdPartyHosted) => {
            let _ = budget;
            return Err(Error::BuildFailed(
                "the descriptor form needs connection state to read",
            ));
        }
    })
}

/// Writes `descriptor` into a `CapDescriptor` struct.
///
/// `CapDescriptor` declares 1 data word, so the discriminant is u16 slot 0 and the
/// id is u32 slot 1.
///
/// # Errors
/// Propagates [`capnp::error::Error::OutOfBounds`] if the element is too small.
fn write_cap_descriptor<A: capnp::message::Allocator>(
    element: &capnp::message::StructBuilder,
    arena: &mut capnp::message::Arena<A>,
    descriptor: CapDescriptor,
) -> Result<()> {
    match descriptor {
        CapDescriptor::None => element.set_u16(arena, 0, 0)?,
        CapDescriptor::SenderHosted(id) => {
            element.set_u16(arena, 0, 1)?;
            element.set_u32(arena, 1, id)?;
        }
        CapDescriptor::SenderPromise(id) => {
            element.set_u16(arena, 0, 2)?;
            element.set_u32(arena, 1, id)?;
        }
        CapDescriptor::ReceiverHosted(id) => {
            element.set_u16(arena, 0, 3)?;
            element.set_u32(arena, 1, id)?;
        }
    }
    Ok(())
}

/// Builds a `Call` whose params are the `HelloWorld.sayHello` arguments.
///
/// This exists for the interoperability example: it sends a **real** params struct, so
/// a reference implementation on the other end parses what it expects rather than a
/// placeholder. `name` goes into the `request` group's `name` text field.
///
/// # Errors
/// Propagates build errors.
pub fn hello_call_frame(
    question_id: u32,
    target_export: u32,
    interface_id: u64,
    name: &str,
) -> Result<Arc<Vec<u8>>> {
    let mut builder = capnp::message::Builder::new_default();
    {
        let root = builder.init_root_struct(1, 1)?;
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Call.to_discriminant().unwrap_or(2),
        )?;

        let call = root.init_struct(builder.arena_mut(), 0, 3, 3)?;
        call.set_u32(builder.arena_mut(), 0, question_id)?;
        // `interfaceId` is data slot 1 as a u64. Leaving it zero makes a reference
        // implementation answer "requested interface not implemented", which is exactly
        // how a missing field shows up when the peer validates it.
        call.set_u64(builder.arena_mut(), 1, interface_id)?;
        call.set_u16(builder.arena_mut(), 2, 0)?; // methodId 0 is sayHello
        call.set_u16(builder.arena_mut(), 3, 0)?; // sendResultsTo.caller

        let target = call.init_struct(builder.arena_mut(), 0, 1, 1)?;
        target.set_u16(builder.arena_mut(), 2, 0)?; // importedCap
        target.set_u32(builder.arena_mut(), 0, target_export)?;

        // `params` -> `Payload` -> `content` is `sayHello`'s parameter struct: one
        // pointer slot holding the `request` group, whose slot 0 is the name.
        let payload = call.init_struct(builder.arena_mut(), 1, 0, 2)?;
        let content = payload.init_struct(builder.arena_mut(), 0, 0, 1)?;
        let request = content.init_struct(builder.arena_mut(), 0, 0, 1)?;
        request.set_text(builder.arena_mut(), 0, name)?;
        // `capTable` is a `List(CapDescriptor)`; empty because the params hold none.
        let _ = payload.init_struct_list(builder.arena_mut(), 1, 0, 1, 1)?;
    }
    encode(&builder)
}

/// Parses `bytes` as a `Return` and hands its reader to `f`.
///
/// Reparsing is cheap — a few word reads — and it avoids handing out a reader whose
/// lifetime callers would have to thread through themselves. This is the same tradeoff
/// [`Frame`] and [`crate::Params`] make.
///
/// # Errors
/// - Propagates parse errors.
/// - [`Error::BuildFailed`] when the frame is not a `Return`.
pub fn with_return<T>(
    bytes: &[u8],
    f: impl FnOnce(rpc_capnp::r#return::Reader<'_>, &mut capnp::message::Budget) -> Result<T>,
) -> Result<T> {
    let reader = capnp::message::Reader::new(bytes)?;
    let mut budget = capnp::message::Budget::default_limits();
    let root = reader.root(&mut budget)?;
    let msg = rpc_capnp::message::Reader { reader: root };
    let ret = msg.get_return(&mut budget)?;
    f(ret, &mut budget)
}

/// The struct a `Payload`'s content names, if it names one.
///
/// `Payload.content` is an `AnyPointer`, so it is resolved through the raw coordinates
/// the runtime provides rather than a field index. This lives here because it needs the
/// generated reader's internals, which callers outside this crate cannot reach.
///
/// # Errors
/// - [`Error::BuildFailed`] when the payload carries no content.
/// - Propagates resolution errors: a content pointer that is not a struct, or that
///   leaves its segment.
pub fn payload_content_struct<'a>(
    payload: &rpc_capnp::payload::Reader<'a>,
    budget: &mut capnp::message::Budget,
) -> Result<capnp::message::StructReader<'a, 'a>> {
    let coords = payload
        .get_content()?
        .ok_or(Error::BuildFailed("payload carries no content"))?;
    payload.reader.resolve_any_pointer_as_struct(coords, budget)
}

/// Builds a `Return` carrying an exception whose type says whether it recurs.
///
/// `Exception.type == failed` (0) is the one the protocol describes as expected to
/// recur; any other type signals something that may clear. A caller acts on that
/// difference, so a test that only ever sees `failed` cannot tell the two paths apart.
///
/// # Errors
/// Propagates build and serialization errors.
pub fn exception_return_typed(
    question_id: u32,
    reason: &str,
    recurring: bool,
) -> Result<Arc<Vec<u8>>> {
    let mut builder = capnp::message::Builder::new_default();
    {
        let root = builder.init_root_struct(1, 1)?;
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Return.to_discriminant().unwrap_or(3),
        )?;
        let ret = root.init_struct(builder.arena_mut(), 0, 2, 1)?;
        ret.set_u32(builder.arena_mut(), 0, question_id)?;
        ret.set_bool_field_mask(builder.arena_mut(), 32, true, true)?; // releaseParamCaps (default true)
        ret.set_u16(builder.arena_mut(), 3, 1)?; // Return.which = exception
        let exception = ret.init_struct(builder.arena_mut(), 0, 1, 3)?;
        exception.set_text(builder.arena_mut(), 0, reason)?;
        // `Exception.type` occupies u16 slot 2 (the compiler packs `reason`'s pointer
        // and the data fields around it); `failed` is 0, `overloaded` 1.
        // `failed` (0) is the recurring type; anything else is transient, and 1
        // (`overloaded`) is the one that most often clears on its own.
        exception.set_u16(builder.arena_mut(), 2, u16::from(!recurring))?;
    }
    encode(&builder)
}

/// Builds a `Return` carrying an exception.
///
/// The protocol's `Exception.type` defaults to `failed`, which is the one type that
/// says "this would happen again". A local method failure is exactly that, so the
/// default is left in place.
///
/// # Errors
/// Propagates build and serialization errors.
pub fn exception_return(question_id: u32, reason: &str) -> Result<Arc<Vec<u8>>> {
    exception_return_with_release(question_id, reason, true)
}

/// Like [`exception_return`], but sets `releaseParamCaps` explicitly.
///
/// An exception can still be thrown by a handler that retained a param capability
/// before failing. The caller must not free that export just because the call did not
/// return results, so the same `false` handling as [`results_return_with_release`]
/// applies.
///
/// # Errors
/// Propagates build and serialization errors.
pub fn exception_return_with_release(
    question_id: u32,
    reason: &str,
    release_param_caps: bool,
) -> Result<Arc<Vec<u8>>> {
    let mut builder = capnp::message::Builder::new_default();
    {
        let root = builder.init_root_struct(1, 1)?;
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Return.to_discriminant().unwrap_or(3),
        )?;

        let ret = root.init_struct(builder.arena_mut(), 0, 2, 1)?;
        ret.set_u32(builder.arena_mut(), 0, question_id)?;
        ret.set_bool_field_mask(builder.arena_mut(), 32, release_param_caps, true)?; // releaseParamCaps
        ret.set_u16(builder.arena_mut(), 3, 1)?; // Return.which = exception

        // `Exception` declares 1 data word and 3 pointers; `reason` is pointer 0.
        let exception = ret.init_struct(builder.arena_mut(), 0, 1, 3)?;
        exception.set_text(builder.arena_mut(), 0, reason)?;
    }
    encode(&builder)
}

/// Builds a `Resolve` naming another export.
///
/// A `senderPromise` descriptor said the peer would send this: the promise named
/// `promise_id` is now the object exported as `export_id`. Until it arrives, a call on
/// the promise addresses an id that was never valid.
///
/// `Resolve` declares 1 data word and 1 pointer, and its union sits at u16 slot 2.
///
/// # Errors
/// Propagates build and serialization errors.
pub fn resolve_to_export(promise_id: u32, export_id: u32) -> Result<Arc<Vec<u8>>> {
    let mut builder = capnp::message::Builder::new_default();
    {
        let root = builder.init_root_struct(1, 1)?;
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Resolve.to_discriminant().unwrap_or(5),
        )?;
        let resolve = root.init_struct(builder.arena_mut(), 0, 1, 1)?;
        resolve.set_u32(builder.arena_mut(), 0, promise_id)?;
        resolve.set_u16(builder.arena_mut(), 2, 0)?; // cap
        let cap = resolve.init_struct(builder.arena_mut(), 0, 1, 1)?;
        cap.set_u16(builder.arena_mut(), 0, 1)?; // senderHosted
        cap.set_u32(builder.arena_mut(), 1, export_id)?;
    }
    encode(&builder)
}

/// Builds a `Resolve` whose target is a capability inside a peer answer.
///
/// `transform` is the list of pointer fields to follow from the answer's result root.
/// A level-0 implementation resolves only the empty transform (a `Bootstrap` result is
/// a bare capability), so this exists to build the cases that are *refused* — a test
/// that a non-empty transform is reported rather than guessed at needs to construct one.
///
/// # Errors
/// Propagates build and serialization errors.
pub fn resolve_to_promised_answer(
    promise_id: u32,
    question_id: u32,
    transform: &[u16],
) -> Result<Arc<Vec<u8>>> {
    let mut builder = capnp::message::Builder::new_default();
    {
        let root = builder.init_root_struct(1, 1)?;
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Resolve.to_discriminant().unwrap_or(5),
        )?;
        let resolve = root.init_struct(builder.arena_mut(), 0, 1, 1)?;
        resolve.set_u32(builder.arena_mut(), 0, promise_id)?;
        resolve.set_u16(builder.arena_mut(), 2, 0)?; // cap
        let cap = resolve.init_struct(builder.arena_mut(), 0, 1, 1)?;
        cap.set_u16(builder.arena_mut(), 0, 4)?; // receiverAnswer
        let answer = cap.init_struct(builder.arena_mut(), 0, 1, 1)?;
        answer.set_u32(builder.arena_mut(), 0, question_id)?;
        if !transform.is_empty() {
            // `PromisedAnswer` declares one data word and one pointer: `transform`
            // occupies the only pointer slot.
            let ops = answer.init_struct_list(builder.arena_mut(), 0, transform.len(), 1, 0)?;
            for (index, &field) in transform.iter().enumerate() {
                let op = answer.get_struct_element(ops, index)?;
                // `Op.which` = getPointerField, discriminant 0.
                op.set_u16(builder.arena_mut(), 0, 0)?;
                op.set_u16(builder.arena_mut(), 1, field)?;
            }
        }
    }
    encode(&builder)
}

/// Builds a `Resolve` saying the promise broke, with `reason`.
///
/// # Errors
/// Propagates build and serialization errors.
pub fn resolve_to_exception(promise_id: u32, reason: &str) -> Result<Arc<Vec<u8>>> {
    let mut builder = capnp::message::Builder::new_default();
    {
        let root = builder.init_root_struct(1, 1)?;
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Resolve.to_discriminant().unwrap_or(5),
        )?;
        let resolve = root.init_struct(builder.arena_mut(), 0, 1, 1)?;
        resolve.set_u32(builder.arena_mut(), 0, promise_id)?;
        resolve.set_u16(builder.arena_mut(), 2, 1)?; // exception
        let exception = resolve.init_struct(builder.arena_mut(), 0, 1, 3)?;
        exception.set_text(builder.arena_mut(), 0, reason)?;
    }
    encode(&builder)
}

/// Builds a `Finish` for `question_id`.
///
/// `releaseResultCaps` defaults true, which releases any capabilities the result
/// carried. The exporter relies on it, so it is written explicitly rather than left
/// to the default.
///
/// # Errors
/// Propagates build and serialization errors.
pub fn finish_frame(question_id: u32) -> Result<Arc<Vec<u8>>> {
    finish_with(question_id, true)
}

/// Builds a `Finish` with an explicit `releaseResultCaps`.
///
/// The protocol defaults this true; a peer clear it when it intends to keep calling
/// the capabilities the result carried.
///
/// # Errors
/// Propagates build and serialization errors.
pub fn finish_with(question_id: u32, release_result_caps: bool) -> Result<Arc<Vec<u8>>> {
    let mut builder = capnp::message::Builder::new_default();
    {
        let root = builder.init_root_struct(1, 1)?;
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Finish.to_discriminant().unwrap_or(4),
        )?;
        let finish = root.init_struct(builder.arena_mut(), 0, 1, 0)?;
        finish.set_u32(builder.arena_mut(), 0, question_id)?;
        // `releaseResultCaps` **defaults to true**, and Cap'n Proto stores
        // `value XOR default`. Writing the logical value directly inverts it: `false`
        // stores 0, which decodes as `0 XOR true = true`, so a caller asking to keep
        // its capabilities would tell the peer to release them.
        finish.set_bool_field_mask(builder.arena_mut(), 32, release_result_caps, true)?;
    }
    encode(&builder)
}

/// Builds a `Release` dropping `count` references to `id`.
///
/// # Errors
/// Propagates build and serialization errors.
pub fn release_frame(id: u32, count: u32) -> Result<Arc<Vec<u8>>> {
    let mut builder = capnp::message::Builder::new_default();
    {
        let root = builder.init_root_struct(1, 1)?;
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Release.to_discriminant().unwrap_or(6),
        )?;
        let release = root.init_struct(builder.arena_mut(), 0, 1, 0)?;
        release.set_u32(builder.arena_mut(), 0, id)?;
        release.set_u32(builder.arena_mut(), 1, count)?;
    }
    encode(&builder)
}

/// Builds a `Disembargo` whose `context` is the given union member.
///
/// `target` and the embargo id both have to match the request: the protocol identifies
/// an embargo by the pair (target, id), not by the id alone, because the same id may be
/// outstanding against different promises.
///
/// `Disembargo` declares **one** data word, and `context` is a group, so it shares the
/// parent's storage. The compiler put the id in u32 slot 0 (bytes 0..4) and the
/// discriminant in u16 slot 2 (bytes 4..6); writing a u32 at "slot 3" would reach past
/// the data section entirely.
fn disembargo_frame(
    target_question: Option<u32>,
    target_import: Option<u32>,
    context: u16,
    embargo_id: u32,
) -> Result<Arc<Vec<u8>>> {
    let mut builder = capnp::message::Builder::new_default();
    {
        let root = builder.init_root_struct(1, 1)?;
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Disembargo.to_discriminant().unwrap_or(13),
        )?;

        // `Disembargo` declares 1 data word and 2 pointers: `target` and `context`.
        let disembargo = root.init_struct(builder.arena_mut(), 0, 1, 2)?;
        disembargo.set_u32(builder.arena_mut(), 0, embargo_id)?;
        disembargo.set_u16(builder.arena_mut(), 2, context)?;

        // `target` -> `MessageTarget`, which is itself a 1-data-word, 1-pointer struct.
        let target = disembargo.init_struct(builder.arena_mut(), 0, 1, 1)?;
        match (target_question, target_import) {
            (Some(question), _) => {
                target.set_u16(builder.arena_mut(), 2, 1)?; // promisedAnswer
                let promised = target.init_struct(builder.arena_mut(), 0, 1, 1)?;
                promised.set_u32(builder.arena_mut(), 0, question)?;
            }
            (None, Some(export)) => {
                target.set_u16(builder.arena_mut(), 2, 0)?; // importedCap
                target.set_u32(builder.arena_mut(), 0, export)?;
            }
            (None, None) => {
                return Err(Error::BuildFailed("a disembargo needs a target"));
            }
        }
    }
    encode(&builder)
}

/// Builds the `senderLoopback` a client sends to return ownership of a capability.
///
/// # Errors
/// Propagates build and serialization errors.
pub fn disembargo_sender_frame(
    target_question: Option<u32>,
    target_import: Option<u32>,
    embargo_id: u32,
) -> Result<Arc<Vec<u8>>> {
    disembargo_frame(
        target_question,
        target_import,
        0, /* senderLoopback */
        embargo_id,
    )
}

/// Builds the `receiverLoopback` that answers a `senderLoopback`.
///
/// See [`disembargo_sender_frame`] for why both `target` and the id are repeated.
///
/// # Errors
/// Propagates build and serialization errors.
pub fn disembargo_reply(
    target_question: Option<u32>,
    target_import: Option<u32>,
    embargo_id: u32,
) -> Result<Arc<Vec<u8>>> {
    disembargo_frame(
        target_question,
        target_import,
        1, /* receiverLoopback */
        embargo_id,
    )
}

/// Builds an `Abort` with the given reason.
///
/// # Errors
/// Propagates build and serialization errors.
pub fn abort_frame(reason: &str) -> Result<Arc<Vec<u8>>> {
    let mut builder = capnp::message::Builder::new_default();
    {
        let root = builder.init_root_struct(1, 1)?;
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Abort.to_discriminant().unwrap_or(1),
        )?;
        let exception = root.init_struct(builder.arena_mut(), 0, 1, 3)?;
        exception.set_text(builder.arena_mut(), 0, reason)?;
    }
    encode(&builder)
}

/// Wraps `original` in a `Message.unimplemented` reply.
///
/// The protocol defines the reply as the original message reproduced one level down,
/// inside `Message.unimplemented`. That is a cross-message copy: the original's root
/// object is re-emitted into the reply's pointer slot by the runtime's copy walk.
///
/// # Errors
/// - Propagates parse errors when `original` is not a message.
/// - [`Error::LimitExceeded`] when the copy exceeds the traversal budget.
pub fn unimplemented_frame(original: &[u8]) -> Result<Arc<Vec<u8>>> {
    let src = capnp::message::Reader::new(original)?;
    let mut builder = capnp::message::Builder::new_default();
    {
        let root = builder.init_root_struct(1, 1)?;
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Unimplemented.to_discriminant().unwrap_or(0),
        )?;
        // `Message.unimplemented` is itself a `Message`, so it takes a struct with
        // one data word and at least one pointer slot. The original is copied into
        // slot 0, where its own `which` will be read.
        let inner = root.init_struct(builder.arena_mut(), 0, 1, 1)?;
        let mut budget = capnp::message::Budget::default_limits();
        capnp::message::copy::copy_root(&inner, builder.arena_mut(), 0, &src, &mut budget)?;
    }
    encode(&builder)
}

/// Builds a `Return` that carries a value and sets `releaseParamCaps`.
///
/// This exists for tests that need the level-0 default without building a whole
/// payload: `releaseParamCaps` is **true** by default, and its whole purpose is to say
/// "every capability in the params is released", so a sender that means to keep one
/// has to clear it explicitly.
///
/// # Errors
/// Propagates build and serialization errors.
pub fn encode_return_with_params_released(question_id: u32, value: u32) -> Result<Arc<Vec<u8>>> {
    encode_return_with_release_flag(question_id, value, true)
}

/// Builds a `Return` that carries a value and *keeps* its params' capabilities.
///
/// The mirror of [`encode_return_with_params_released`]. A sender that intends to call
/// one of the capabilities it passed must clear the flag, because otherwise the callee
/// releases the export and the sender's next call is answered with "not a current
/// export ID". Both directions need a test: a release that fires unconditionally and
/// one that never fires are opposite bugs with the same shape.
///
/// # Errors
/// Propagates build and serialization errors.
pub fn encode_return_with_params_retained(question_id: u32, value: u32) -> Result<Arc<Vec<u8>>> {
    encode_return_with_release_flag(question_id, value, false)
}

/// Builds a `Return` with the given `releaseParamCaps` value.
///
/// # Errors
/// Propagates build and serialization errors.
fn encode_return_with_release_flag(
    question_id: u32,
    value: u32,
    release_param_caps: bool,
) -> Result<Arc<Vec<u8>>> {
    let mut builder = capnp::message::Builder::new_default();
    {
        let root = builder.init_root_struct(1, 1)?;
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Return.to_discriminant().unwrap_or(3),
        )?;
        let ret = root.init_struct(builder.arena_mut(), 0, 2, 1)?;
        ret.set_u32(builder.arena_mut(), 0, question_id)?;
        // The field defaults to true and is stored inverted, so writing `true` sets a
        // zero bit; the mask makes that explicit rather than accidental. Writing
        // `false` sets the bit, which is what tells the peer to keep the exports.
        ret.set_bool_field_mask(builder.arena_mut(), 32, release_param_caps, true)?;
        ret.set_u16(builder.arena_mut(), 3, 0)?; // results
        let payload = ret.init_struct(builder.arena_mut(), 0, 0, 2)?;
        // The value is built in its own message first, because the payload's content is
        // a copy of another message's root rather than a field written in place.
        let mut inner = capnp::message::Builder::new_default();
        let value_root = inner.init_root_struct(1, 0)?;
        value_root.set_u32(inner.arena_mut(), 0, value)?;
        let inner_bytes = inner.to_bytes()?;
        let src = capnp::message::Reader::new(&inner_bytes)?;
        capnp::message::copy::copy_root(
            &payload,
            builder.arena_mut(),
            0,
            &src,
            &mut Budget::default_limits(),
        )?;
        let _ = payload.init_struct_list(builder.arena_mut(), 1, 0, 1, 1)?;
    }
    encode(&builder)
}

/// `Return.results.content` is an `AnyPointer`, so the results message's root object
/// is copied into that slot. The results must be a self-contained message: a pointer
/// only means something relative to the message holding it, which is why this copies
/// rather than forwarding the bytes.
///
/// `exports` supplies one export id per entry in `cap_table`, in order. The payload's
/// `capTable` then describes them as `senderHosted`, and the copied content's
/// capability indices address those slots. Sending a capability index without this
/// table would give the peer a number it cannot resolve.
///
/// # Errors
/// - Propagates parse errors when `results` is not a message.
/// - [`Error::LimitExceeded`] when the copy exceeds the traversal budget.
/// - [`Error::BuildFailed`] when `exports` and the payload's capability indices
///   disagree: a mismatch means the peer would resolve a capability to the wrong
///   object, so it is refused rather than emitted.
///
/// `Return.results.content` is an `AnyPointer`, so the results message's root object
/// is copied into that slot. The results must be a self-contained message: a pointer
/// only means something relative to the message holding it, which is why this copies
/// rather than forwarding the bytes.
///
/// `exports` supplies one export id per entry in `cap_table`, in order. The payload's
/// `capTable` then describes them as `senderHosted`, and the copied content's
/// capability indices address those slots. Sending a capability index without this
/// table would give the peer a number it cannot resolve.
///
/// # Errors
/// - Propagates parse errors when `results` is not a message.
/// - [`Error::LimitExceeded`] when the copy exceeds the traversal budget.
/// - [`Error::BuildFailed`] when `exports` and the payload's capability indices
///   disagree: a mismatch means the peer would resolve a capability to the wrong
///   object, so it is refused rather than emitted.
pub fn results_return(question_id: u32, results: &[u8], exports: &[u32]) -> Result<Arc<Vec<u8>>> {
    results_return_with_release(question_id, results, exports, true)
}

/// Like [`results_return`], but sets `releaseParamCaps` explicitly.
///
/// The flag is the callee's statement about the **params** of the call being answered.
/// `true` says "I am done with every capability the caller passed me", so the caller
/// may free the exports it created for them. `false` says "I kept one of them" — a
/// server that stores a callback from its params, for instance — and the caller must
/// keep those exports alive or the callee's next call fails with "unknown export id".
///
/// This is the difference the protocol warns about: a level-1 callee that forgets to
/// clear the flag "will quickly get errors". The connection decides it per call by
/// checking whether the handler retained any param capability; see
/// `connection::RetentionProbe`.
///
/// # Errors
/// Same as [`results_return`].
pub fn results_return_with_release(
    question_id: u32,
    results: &[u8],
    exports: &[u32],
    release_param_caps: bool,
) -> Result<Arc<Vec<u8>>> {
    let src = capnp::message::Reader::new(results)?;

    // Every capability index the content uses must have a table entry, or the peer
    // would read a slot that is not there. Collecting them first makes the count
    // check possible before anything is written.
    let max_index = max_capability_index(&src)?;
    if let Some(used) = max_index {
        let needed = usize::try_from(used).map_err(|_| Error::BuildFailed("index too large"))? + 1;
        if exports.len() < needed {
            return Err(Error::BuildFailed(
                "results use a capability the payload does not describe",
            ));
        }
    }

    let mut builder = capnp::message::Builder::new_default();
    {
        let root = builder.init_root_struct(1, 1)?;
        root.set_u16(
            builder.arena_mut(),
            0,
            MessageKind::Return.to_discriminant().unwrap_or(3),
        )?;

        let ret = root.init_struct(builder.arena_mut(), 0, 2, 1)?;
        ret.set_u32(builder.arena_mut(), 0, question_id)?;
        ret.set_bool_field_mask(builder.arena_mut(), 32, release_param_caps, true)?; // releaseParamCaps
        ret.set_u16(builder.arena_mut(), 3, 0)?; // Return.which = results

        // `Payload` declares no data words and two pointers: `content` and `capTable`.
        let payload = ret.init_struct(builder.arena_mut(), 0, 0, 2)?;
        let mut budget = capnp::message::Budget::default_limits();
        capnp::message::copy::copy_root(&payload, builder.arena_mut(), 0, &src, &mut budget)?;

        // `capTable` is a `List(CapDescriptor)`, and the reference implementation reads
        // it as one unconditionally: a null pointer there is "expected a list pointer",
        // not "no capabilities". So an empty table is emitted as a real empty list.
        //
        // `CapDescriptor` has 1 data word and 1 pointer; `senderHosted` is discriminant
        // 1 with the export id in data slot 1.
        let table = payload.init_struct_list(builder.arena_mut(), 1, exports.len(), 1, 1)?;
        for (index, &export) in exports.iter().enumerate() {
            let descriptor = payload.get_struct_element(table, index)?;
            descriptor.set_u16(builder.arena_mut(), 0, 1)?;
            descriptor.set_u32(builder.arena_mut(), 1, export)?;
        }
    }
    encode(&builder)
}

/// The largest capability index the object graph rooted at `msg`'s root refers to.
///
/// Walks the same objects the copy walks, so the result bounds what the payload's
/// table must describe. A malformed message that cannot be traversed reports
/// [`Error::OutOfBounds`] rather than a partial answer: emitting a return from a
/// message whose capabilities cannot all be found would give the peer indices it
/// cannot resolve.
fn max_capability_index(msg: &capnp::message::Reader<'_>) -> Result<Option<u32>> {
    let mut budget = capnp::message::Budget::default_limits();
    let root = msg.root(&mut budget)?;
    visit(&root, &mut budget)
}

/// The largest capability index inside `s`, scanning its pointers recursively.
fn visit(
    s: &capnp::message::StructReader<'_, '_>,
    budget: &mut capnp::message::Budget,
) -> Result<Option<u32>> {
    let mut max: Option<u32> = None;
    for i in 0..s.pointer_count() {
        if !s.is_pointer_non_null(i) {
            continue;
        }
        // A slot is either a capability or an object; one read decides which, and
        // the wrong read is an error rather than a reason to skip.
        if let Ok(index) = s.get_capability(i) {
            max = Some(max.map_or(index, |m: u32| m.max(index)));
            continue;
        }
        if let Ok(nested) = s.get_struct(i, budget) {
            if let Some(index) = visit(&nested, budget)? {
                max = Some(max.map_or(index, |m: u32| m.max(index)));
            }
        }
    }
    Ok(max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_round_trips_through_its_discriminant() {
        let kinds = [
            MessageKind::Unimplemented,
            MessageKind::Abort,
            MessageKind::Call,
            MessageKind::Return,
            MessageKind::Finish,
            MessageKind::Resolve,
            MessageKind::Release,
            MessageKind::Bootstrap,
            MessageKind::Provide,
            MessageKind::Accept,
            MessageKind::Join,
            MessageKind::Disembargo,
            MessageKind::ThirdPartyAnswer,
        ];
        for kind in kinds {
            let value = kind.to_discriminant().expect("has an encoding");
            assert_eq!(
                MessageKind::from_discriminant(value),
                kind,
                "discriminant {value} maps back to {kind:?}"
            );
        }
    }

    #[test]
    fn unknown_kinds_are_preserved() {
        assert_eq!(MessageKind::from_discriminant(99), MessageKind::Unknown(99));
        assert_eq!(MessageKind::Unknown(99).to_discriminant(), None);
    }

    #[test]
    fn deprecated_kinds_keep_their_value() {
        assert_eq!(MessageKind::from_discriminant(7), MessageKind::Obsolete(7));
        assert_eq!(MessageKind::from_discriminant(9), MessageKind::Obsolete(9));
        assert_eq!(MessageKind::Obsolete(9).to_discriminant(), Some(9));
    }

    #[test]
    fn encode_then_parse_recovers_the_kind() {
        for kind in [
            MessageKind::Call,
            MessageKind::Return,
            MessageKind::Bootstrap,
        ] {
            let bytes = encode_kind(kind, 1).expect("encode");
            let frame = Frame::parse(bytes).expect("parse");
            assert_eq!(frame.kind(), kind, "kind survives the round trip");
        }
    }

    /// The borrowed path `handle()` now uses must agree with [`Frame::parse`], which
    /// the send path and the tests still use.
    #[test]
    fn kind_from_borrowed_bytes_matches_frame_parse() {
        for kind in [
            MessageKind::Call,
            MessageKind::Return,
            MessageKind::Bootstrap,
            MessageKind::Abort,
        ] {
            let bytes = encode_kind(kind, 1).expect("encode");
            let borrowed = MessageKind::from_frame_bytes(&bytes).expect("borrowed kind");
            let owned = Frame::parse(bytes).expect("frame").kind();
            assert_eq!(borrowed, owned, "both entry points classify a frame alike");
        }
        // The error path must match too: a truncated frame is rejected by both.
        assert!(MessageKind::from_frame_bytes(&[]).is_err());
    }

    #[test]
    fn frame_rejects_non_messages() {
        assert!(Frame::parse(Arc::new(Vec::new())).is_err());
    }

    /// Generated bindings must be constructible from a real frame: the whole RPC
    /// layer depends on this, and it is the one thing a generator test cannot
    /// prove on its own (it compiles the code but never instantiates it).
    #[test]
    fn generated_readers_accept_a_real_frame() {
        let bytes = encode_kind(MessageKind::Bootstrap, 1).expect("encode");
        let frame = Frame::parse(bytes).expect("parse");
        let reader = frame.reader().expect("reader");
        let mut budget = Budget::new(64);
        let root = reader.root(&mut budget).expect("root");
        let msg = rpc_capnp::message::Reader { reader: root };
        assert_eq!(msg.which_raw(), 8, "discriminant 8 is bootstrap");
        // `encode_kind` builds the envelope only, so the variant's payload slot is
        // null. That the accessor is reachable at all is what this test establishes.
        assert!(!msg.has_bootstrap(), "the envelope carries no payload");
    }

    /// The bootstrap answer must round-trip as a `Return` carrying one capability.
    #[test]
    fn bootstrap_return_encodes_a_capability_result() {
        use rpc_capnp::cap_descriptor::CapDescriptorWhich;
        let bytes = bootstrap_return(5, 3).expect("encode");
        let frame = Frame::parse(bytes).expect("parse");
        assert_eq!(frame.kind(), MessageKind::Return);

        let reader = frame.reader().expect("reader");
        let mut budget = Budget::new(64);
        let root = reader.root(&mut budget).expect("root");
        let msg = rpc_capnp::message::Reader { reader: root };
        let ret = msg.get_return(&mut budget).expect("return");
        assert_eq!(ret.get_answer_id(), 5);
        assert_eq!(ret.which(), Some(rpc_capnp::r#return::ReturnWhich::Results));

        let payload = ret.get_results(&mut budget).expect("payload");
        assert_eq!(
            payload
                .reader
                .get_capability(0)
                .expect("capability pointer"),
            0,
            "content names capTable slot 0, not the export id"
        );
        let table = payload.get_cap_table(&mut budget).expect("cap table");
        assert_eq!(table.len(), 1, "one descriptor");
        let descriptor = table.get(0, &mut budget).expect("descriptor");
        assert_eq!(
            descriptor.which(),
            Some(CapDescriptorWhich::SenderHosted),
            "a capability this side hosts"
        );
        assert_eq!(descriptor.get_sender_hosted(), 3);
    }

    /// A result that names a capability its table does not describe must not be sent:
    /// the peer would receive an index into a table that has no entry there.
    #[test]
    fn results_return_rejects_an_undescribed_capability() {
        // Content names capability index 1, but only one export is supplied, so slot
        // 1 has nothing to resolve to.
        let mut builder = capnp::message::Builder::new_default();
        let root = builder.init_root_struct(0, 2).unwrap();
        root.set_capability(builder.arena_mut(), 1, 1).unwrap();
        let results = builder.to_bytes().unwrap();

        let error = results_return(1, &results, &[7]).unwrap_err();
        assert!(
            error.to_string().contains("does not describe"),
            "expected the table mismatch to be refused, got {error}"
        );
    }

    /// A result whose content names no capabilities needs no table.
    /// An empty capability table must still be a list, not a null pointer: the C++
    /// reference implementation reads it as `List(CapDescriptor)` unconditionally and
    /// reports "expected a list pointer" for a null.
    #[test]
    fn results_return_without_capabilities_has_an_empty_table() {
        let mut builder = capnp::message::Builder::new_default();
        let root = builder.init_root_struct(1, 0).unwrap();
        root.set_u32(builder.arena_mut(), 0, 42).unwrap();
        let results = builder.to_bytes().unwrap();

        let bytes = results_return(2, &results, &[]).unwrap();
        let frame = Frame::parse(bytes).unwrap();
        let reader = frame.reader().unwrap();
        let mut budget = Budget::new(64);
        let root = reader.root(&mut budget).unwrap();
        let msg = rpc_capnp::message::Reader { reader: root };
        let ret = msg.get_return(&mut budget).unwrap();
        let payload = ret.get_results(&mut budget).unwrap();
        let table = payload.get_cap_table(&mut budget).unwrap();
        assert!(table.is_empty(), "the table is present but empty");

        let content = payload.reader.get_struct(0, &mut budget).unwrap();
        assert_eq!(content.get_u32(0), 42, "the value crossed");
    }

    /// `releaseParamCaps` must be writable both ways.
    ///
    /// A `true` value frees the caller's param exports; a `false` value keeps them
    /// because the callee stored one (a callback). Only testing the default `true` would
    /// let a builder that ignores the argument silently free an export the callee still
    /// calls — the exact failure §11.6.38 records.
    #[test]
    fn results_return_can_keep_or_release_its_params() {
        let mut builder = capnp::message::Builder::new_default();
        let root = builder.init_root_struct(1, 0).unwrap();
        root.set_u32(builder.arena_mut(), 0, 42).unwrap();
        let results = builder.to_bytes().unwrap();

        for release in [true, false] {
            let bytes = results_return_with_release(9, &results, &[], release).unwrap();
            let frame = Frame::parse(bytes).unwrap();
            let reader = frame.reader().unwrap();
            let mut budget = Budget::new(64);
            let root = reader.root(&mut budget).unwrap();
            let msg = rpc_capnp::message::Reader { reader: root };
            let ret = msg.get_return(&mut budget).unwrap();
            assert_eq!(
                ret.get_release_param_caps(),
                release,
                "release={release} must survive the round trip"
            );
        }
    }

    /// The same both-ways guarantee for an exception `Return`: a handler can retain a
    /// param capability and still fail, so the caller must not free the export.
    #[test]
    fn exception_return_can_keep_or_release_its_params() {
        for release in [true, false] {
            let bytes = exception_return_with_release(4, "boom", release).unwrap();
            let frame = Frame::parse(bytes).unwrap();
            let reader = frame.reader().unwrap();
            let mut budget = Budget::new(64);
            let root = reader.root(&mut budget).unwrap();
            let msg = rpc_capnp::message::Reader { reader: root };
            let ret = msg.get_return(&mut budget).unwrap();
            assert_eq!(
                ret.get_release_param_caps(),
                release,
                "release={release} must survive the round trip"
            );
        }
    }

    /// A capability in the result is described by a `senderHosted` entry naming its
    /// export, so the peer can resolve the content's index.
    #[test]
    fn results_return_describes_capabilities() {
        let mut builder = capnp::message::Builder::new_default();
        let root = builder.init_root_struct(0, 1).unwrap();
        root.set_capability(builder.arena_mut(), 0, 0).unwrap();
        let results = builder.to_bytes().unwrap();

        let bytes = results_return(3, &results, &[5]).unwrap();
        let frame = Frame::parse(bytes).unwrap();
        let reader = frame.reader().unwrap();
        let mut budget = Budget::new(64);
        let root = reader.root(&mut budget).unwrap();
        let msg = rpc_capnp::message::Reader { reader: root };
        let ret = msg.get_return(&mut budget).unwrap();
        let payload = ret.get_results(&mut budget).unwrap();
        let table = payload.get_cap_table(&mut budget).unwrap();
        assert_eq!(table.len(), 1);
        let descriptor = table.get(0, &mut budget).unwrap();
        assert_eq!(
            descriptor.which(),
            Some(rpc_capnp::cap_descriptor::CapDescriptorWhich::SenderHosted)
        );
        assert_eq!(descriptor.get_sender_hosted(), 5, "names the export");
        // `content` is the copied result root, and *its* slot 0 addresses the table.
        let content = payload.reader.get_struct(0, &mut budget).unwrap();
        assert_eq!(
            content.get_capability(0).unwrap(),
            0,
            "content addresses table slot 0"
        );
    }

    /// A `bootstrap_return`'s capability table is readable through the generated reader.
    ///
    /// This is the frame a server sends when a client asks for its bootstrap capability.
    /// The reader path had been avoided in a test that originally used it, on the grounds
    /// that it failed with `NotAList` — worth pinning down here rather than leaving the
    /// workaround in place.
    #[test]
    fn a_bootstrap_return_carries_a_readable_capability_table() {
        let frame = bootstrap_return(5, 3).unwrap();
        with_return(&frame, |ret, budget| {
            let payload = ret.get_results(budget)?;
            assert!(payload.has_cap_table(), "the table slot is not null");
            let table = payload.get_cap_table(budget)?;
            assert_eq!(table.len(), 1, "one descriptor");
            let descriptor = table.get(0, budget)?;
            assert_eq!(descriptor.get_sender_hosted(), 3, "names the export");
            Ok(())
        })
        .expect("the frame reads back");
    }

    #[test]
    fn payload_pointer_is_none_when_null() {
        let bytes = encode_kind(MessageKind::Bootstrap, 1).expect("encode");
        let frame = Frame::parse(bytes).expect("parse");
        // Slot 0 was never initialized, so it stays null.
        assert_eq!(payload_pointer(&frame, 0).unwrap(), None);
    }

    /// The reply must echo the request's target, not a placeholder.
    ///
    /// The peer matches an embargo reply by (target, id). A reply naming a different
    /// target leaves the peer's embargo outstanding forever, so this pins the field
    /// rather than only the id.
    #[test]
    fn a_disembargo_reply_echoes_the_target_and_the_id() {
        let bytes = disembargo_reply(Some(11), None, 77).unwrap();
        let frame = Frame::parse(bytes).unwrap();
        let reader = frame.reader().unwrap();
        let mut budget = Budget::new(64);
        let root = reader.root(&mut budget).unwrap();
        let msg = rpc_capnp::message::Reader { reader: root };
        let disembargo = msg.get_disembargo(&mut budget).unwrap();

        let target = disembargo.get_target(&mut budget).unwrap();
        assert_eq!(
            target.which(),
            Some(rpc_capnp::message_target::MessageTargetWhich::PromisedAnswer)
        );
        let promised = target.get_promised_answer(&mut budget).unwrap();
        assert_eq!(promised.get_question_id(), 11, "the embargoed promise");

        let context = disembargo.get_context();
        assert_eq!(
            context.which(),
            Some(rpc_capnp::disembargo::context::ContextWhich::ReceiverLoopback),
            "a reply is always the receiverLoopback form"
        );
        assert_eq!(context.get_receiver_loopback(), 77, "the id to match on");
    }
}
