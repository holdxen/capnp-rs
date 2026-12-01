//! Cap'n Proto RPC.
//!
//! Skeleton only. Two things are pinned down here because they are cheap to pin down
//! and expensive to change later.
//!
//! ## Design constraint
//!
//! Capabilities are shared, reference-counted handles, so a *fully* lock-free `Send`
//! RPC layer is not achievable without either single-threaded `Rc<RefCell<_>>`
//! (upstream's choice) or `Arc` plus synchronization. Decide which one this crate
//! takes before implementing the capability table.
//!
//! ## Naming
//!
//! `vtable` already carries a non-`Send` payload in upstream, so this crate keeps
//! capabilities behind an explicit trait object rather than raw pointers, mirroring
//! the safe runtime's index-based handles.

#![forbid(unsafe_code)]

use capnp::error::Result;
use capnp::message::{Budget, Reader};

/// A capability: something that can receive calls.
///
/// Deliberately abstract for now; the concrete transport is not decided. No `Send`
/// bound is added, since that decision belongs to whoever implements the transport.
pub trait Capability {
    /// A stable identifier for this capability within its owning message.
    fn id(&self) -> u64;
}

/// A typeless result payload, as it appears on the wire.
pub struct Payload<'a>(Reader<'a>);

impl<'a> Payload<'a> {
    /// Wraps a freshly parsed message.
    #[must_use]
    pub fn new(reader: Reader<'a>) -> Self {
        Self(reader)
    }

    /// Borrows the underlying message.
    #[must_use]
    pub fn reader(&self) -> &Reader<'a> {
        &self.0
    }

    /// Parses a payload and immediately charges one word against the budget,
    /// so callers cannot bypass traversal accounting on RPC boundaries.
    pub fn read(bytes: &'a [u8], budget: &mut Budget) -> Result<Self> {
        budget.charge(1)?;
        Ok(Self(Reader::new(bytes)?))
    }
}
