//! Errors produced when reading a malformed or truncated message.

use core::fmt;

/// Everything that can go wrong while parsing or traversing a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The input ended before a required byte could be read.
    Truncated,
    /// The segment table declared a segment count outside the accepted range.
    BadSegmentCount(usize),
    /// A pointer referenced a segment id that does not exist.
    BadSegment(u32),
    /// A pointer, or a struct body, fell outside its segment.
    OutOfBounds,
    /// A pointer was followed expecting a struct, but had a different kind.
    NotAStruct,
    /// A pointer was followed expecting text, but had a different kind.
    NotAText,
    /// A pointer was followed expecting a list, but had a different kind.
    NotAList,
    /// A pointer was followed expecting a capability, but had a different kind.
    ///
    /// Capabilities are not values: this crate reads and writes only their index
    /// into the peer's capability table. Resolving that index to a callable object
    /// belongs to `capnp-rpc`, so a wrong kind here is a malformed message rather
    /// than something that can be defaulted away.
    NotACapability,
    /// A message containing a capability pointer cannot be canonicalized.
    ///
    /// Canonical form exists so two messages can be compared byte for byte, and a
    /// capability pointer holds only a table index — the same index means different
    /// objects on different connections. There is therefore no message-independent
    /// canonical form for one, and producing bytes that claimed to be canonical
    /// would be a lie. Callers that need to carry capabilities must keep the
    /// original bytes instead.
    CapabilityHasNoCanonicalForm,
    /// The traversal exceeded the configured nesting limit.
    NestingLimitExceeded,
    /// A builder operation could not be completed.
    BuildFailed(&'static str),
    /// The traversal budget was exhausted.
    LimitExceeded,
    /// A remote peer reported a failure it expects to recur.
    ///
    /// The protocol's `Exception.type` separates a method that fails the same way every
    /// time from one that failed because something was transiently wrong. That
    /// distinction is the only thing a caller can act on, and it cannot be carried as
    /// text here: `Error` is `Copy` and shared with the no-heap build. The peer's own
    /// message is printed at the point it arrives.
    RemoteRecurring,
    /// A remote peer reported a failure that may not recur.
    RemoteTransient,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated => f.write_str("message truncated"),
            Self::BadSegmentCount(n) => write!(f, "invalid segment count {n}"),
            Self::BadSegment(id) => write!(f, "invalid segment id {id}"),
            Self::OutOfBounds => f.write_str("pointer out of bounds"),
            Self::NotAStruct => f.write_str("expected a struct pointer"),
            Self::NotAText => f.write_str("expected a text pointer"),
            Self::NotAList => f.write_str("expected a list pointer"),
            Self::NotACapability => f.write_str("expected a capability pointer"),
            Self::CapabilityHasNoCanonicalForm => {
                f.write_str("a message containing a capability has no canonical form")
            }
            Self::NestingLimitExceeded => f.write_str("nesting limit exceeded"),
            Self::BuildFailed(what) => write!(f, "build failed: {what}"),
            Self::RemoteRecurring => f.write_str("the peer reported a recurring failure"),
            Self::RemoteTransient => f.write_str("the peer reported a transient failure"),
            Self::LimitExceeded => f.write_str("traversal limit exceeded"),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for Error {}

/// This crate's result alias.
pub type Result<T, E = Error> = core::result::Result<T, E>;
