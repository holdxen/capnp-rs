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
        let reader = Reader::new(&bytes)?;
        let kind = {
            let mut budget = Budget::new(usize::MAX);
            let root = reader.root(&mut budget)?;
            MessageKind::from_discriminant(root.get_u16(0))
        };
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
/// Returns the [`Builder`] so the caller can fill in the variant's payload before
/// serializing. `Message` has one data word (the discriminant) and one pointer per
/// variant that carries a payload, which is why the shape has to be supplied.
///
/// # Errors
/// [`Error::BuildFailed`] when `kind` has no wire representation.
pub fn build(kind: MessageKind, payload_pointer_count: usize) -> Result<capnp::message::Builder> {
    let discriminant = kind
        .to_discriminant()
        .ok_or(Error::BuildFailed("unknown message kind has no encoding"))?;

    let builder = capnp::message::Builder::new_default();
    {
        // `Message` declares one data word and enough pointer slots for its variants.
        let root = builder.init_root_struct(1, payload_pointer_count)?;
        root.set_u16(0, discriminant)?;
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

    #[test]
    fn payload_pointer_is_none_when_null() {
        let bytes = encode_kind(MessageKind::Bootstrap, 1).expect("encode");
        let frame = Frame::parse(bytes).expect("parse");
        // Slot 0 was never initialized, so it stays null.
        assert_eq!(payload_pointer(&frame, 0).unwrap(), None);
    }
}
