//! Cap'n Proto RPC, level 1.
//!
//! ## What is implemented
//!
//! The message-level protocol, not just an in-process abstraction:
//! bootstrap, call, return, finish, release, promise pipelining (empty and stepped
//! transforms, plus calls queued before their answer exists), and result
//! capabilities. `wire` builds and parses the envelopes, `loop_` decides what a frame
//! means, `connection` applies that to the tables, and `tcp` carries frames over a
//! socket.
//!
//! ## Where to start
//!
//! A connection is driven by two directions: it produces frames and it consumes them.
//! This is the first half — start a bootstrap question and get the frame that asks the
//! peer for its root capability:
//!
//! ```
//! use std::sync::Arc;
//! use capnp_rpc::connection::Connection;
//! use capnp_rpc::{Capability, Params, Results};
//!
//! // The peer's root capability. Real code implements `call`; this one refuses.
//! struct Refuse;
//! #[capnp_rpc::async_trait]
//! impl Capability for Refuse {
//!     fn id(&self) -> u64 { 1 }
//!     async fn call(
//!         self: Arc<Self>,
//!         _interface_id: u64,
//!         _method: u16,
//!         _params: Params,
//!     ) -> capnp::error::Result<Results> {
//!         Err(capnp::error::Error::RemoteRecurring)
//!     }
//! }
//!
//! let server = Connection::new(Some(Arc::new(Refuse)));
//! // An incoming `Bootstrap` frame produces the `Return` that names its export.
//! let (question, request) = Connection::new(None).start_bootstrap()?;
//! // Questions are numbered from 0 on a fresh connection; the id is what a
//! // `PromisedAnswer` would name, so it is part of the protocol, not a handle.
//! assert_eq!(question, 0, "the first question id");
//! # let _ = (server, request);
//! # Ok::<(), capnp::error::Error>(())
//! ```
//!
//! Framing, the question/answer/export tables, pipelining and the `Finish` discipline
//! are the library's business; an implementation writes only business logic. The
//! `hello_world` example is the same thing over a socket with generated bindings.
//!
//! Framing, the question/answer/export tables, pipelining and the `Finish` discipline
//!
//! ## Writing a server method
//!
//! The generated `Server` trait hands a method its params as an opaque [`Params`] and
//! expects a [`Results`] back. Both sides convert through generated code, so no word
//! count or pointer slot is written by hand:
//!
//! ```ignore
//! async fn say_hello(self: &Arc<Self>, params: Params) -> Result<Results> {
//!     // Bytes -> typed reader, root resolved by the generated `read`.
//!     let reader = params.reader()?;
//!     let mut budget = Budget::new(1 << 20);
//!     let params = hello::say_hello_params::Reader::read(&reader, &mut budget)?;
//!     let name = params.get_request(&mut budget)?.get_name(&mut budget)?;
//!
//!     // Typed builder -> message -> `Results`; `new_root` knows the struct's shape and
//!     // `from_message` serializes once, at the end.
//!     let mut message = capnp::message::MessageBuilder::new_default();
//!     let results = hello::say_hello_results::Builder::new_root(&mut message)?;
//!     results.init_reply(&mut message)?.set_message(&mut message, name)?;
//!     Results::from_message(message)
//! }
//! ```
//!
//! A result that names capabilities uses
//! [`Results::from_message_with_cap_table`]; see the `calculator` example.
//!
//! ## Where the locks live (decision D8)
//!
//! Capabilities are shared, reference-counted handles. That is a semantic requirement,
//! not an implementation detail, so this crate uses `Arc` and synchronization freely:
//! `std::sync::Mutex` guards the question/answer/export tables, the outbound frame
//! queue and the pending-reply map (which is also where a parked call's waker lives,
//! because a waker may be invoked from whichever thread owns the event source), and
//! [`TaskTable`](tasks::TaskTable) keeps one `AtomicU64` for the started-task count.
//!
//! What it must not do is push any of that into `capnp`: reading or writing a field
//! there never takes a lock, holds no atomics and contains no `unsafe`. The boundary is
//! enforced by the workspace's `unsafe_code = "forbid"` plus the CI contract job.

#![forbid(unsafe_code)]

pub mod connection;
pub mod loop_;
pub mod tables;
pub mod tasks;
pub mod tcp;
pub mod walk;
pub mod wire;

// Re-exported so generated code can write `#[::capnp_rpc::async_trait]` without every
// downstream crate taking a direct dependency on the macro.
pub use async_trait::async_trait;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use capnp::error::{Error, Result};
use capnp::message::Reader;

/// A capability: something that can receive method calls.
///
/// Implementors decide their own method dispatch; the RPC layer only guarantees that a
/// call reaches them with a params payload and gets a results payload back.
#[async_trait::async_trait]
pub trait Capability: Send + Sync {
    /// Provides a stable identifier for this capability within its owning message.
    fn id(&self) -> u64;
    /// How this capability should be described to the peer it is being sent to.
    ///
    /// `None` means "I am implemented locally": the sender exports me and names the
    /// resulting export id as `senderHosted`. A capability that is itself an *import*
    /// from that same peer returns `Some(ReceiverHosted(my_import_id))` instead, so the
    /// peer recognises its own object and no round trip is introduced.
    ///
    /// The distinction is not cosmetic: a `senderHosted` id names an object in the
    /// **sender's** export space, a `receiverHosted` id in the **receiver's**. Confusing
    /// them resolves the descriptor to an unrelated capability.
    fn describe(&self) -> Option<wire::CapDescriptor> {
        None
    }

    /// This capability as a [`Cap`](connection::Cap), when it is an import.
    ///
    /// ## Why an `Option` rather than a `Cap`
    ///
    /// A capability that lives in this process has no export to address: calling it is
    /// a direct invocation, not a frame onto the wire. Only an imported one knows a
    /// connection and an export id. `None` therefore means "call me directly", which is
    /// what [`Capability::call`] already does for every capability.
    ///
    /// ## What this is for
    ///
    /// A capability received in a result arrives as `Arc<dyn Capability>` — the type
    /// erases whether it is local or remote, and a caller that wants a generated client
    /// needs a `Cap`. This recovers it without a downcast on the concrete type.
    fn as_cap(&self) -> Option<connection::Cap> {
        None
    }

    /// Invokes `method` of `interface_id` with `params`, producing a results payload.
    ///
    /// ## Why the interface id is an argument
    ///
    /// A `CapDescriptor` names an object but says nothing about what interface it
    /// implements, and neither does a [`Cap`](connection::Cap): the same export can be
    /// called through several interfaces. So the id has to come from the caller's
    /// schema — generated code passes its own `TYPE_ID`. A remote handle forwards it
    /// verbatim into `Call.interfaceId`; a local server uses it to check the call was
    /// addressed to an interface it actually implements, which is the check a
    /// reference implementation performs.
    ///
    /// The receiver is `Arc<Self>` rather than `&self` so the returned future does not
    /// borrow the capability: it must be `'static` to be parked in the connection's task
    /// list and resumed by a later poll. A capability that needs its own state across an
    /// `await` clones the `Arc` it was given.
    ///
    /// Everything is `Send` so a work-stealing executor can move a task between threads.
    async fn call(
        self: Arc<Self>,
        interface_id: u64,
        method: u16,
        params: Params,
    ) -> Result<Results>;
}

/// The capabilities a payload's pointer indices refer to.
///
/// Cap'n Proto messages do not carry capabilities: they carry *indices*, and the
/// table that turns an index into a callable object travels alongside the message. A
/// payload without its table is incomplete in a way that is easy to miss, because
/// every index still reads as a plausible number — so `Params` and `Results` both
/// carry the table and every consumer receives it.
///
/// This is also why a `Results` cannot be forwarded to another peer by copying its
/// bytes: the indices would name entries in the *third* peer's table, which have
/// nothing to do with the ones the original sender meant.
#[derive(Clone, Default)]
pub struct CapTable {
    /// One slot per `CapDescriptor`. `None` is a descriptor the writer marked
    /// `CapDescriptor.none`, which is a legal table entry meaning "no capability":
    /// it must keep its position, or every later index would name the wrong object.
    slots: Vec<Option<Arc<dyn Capability>>>,
}

impl core::fmt::Debug for CapTable {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // A capability has no printable form beyond its own id, which is what a
        // reader of a debug dump actually wants: which table slot names what object.
        let ids: Vec<Option<u64>> = self
            .slots
            .iter()
            .map(|c| c.as_ref().map(|c| c.id()))
            .collect();
        f.debug_struct("CapTable").field("ids", &ids).finish()
    }
}

impl CapTable {
    /// A table with no capabilities.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A table holding `capabilities`, indexed from zero.
    #[must_use]
    pub fn from_capabilities(capabilities: Vec<Arc<dyn Capability>>) -> Self {
        Self {
            slots: capabilities.into_iter().map(Some).collect(),
        }
    }

    /// A table with the given slots, `None` standing for a null descriptor.
    #[must_use]
    pub fn from_slots(slots: Vec<Option<Arc<dyn Capability>>>) -> Self {
        Self { slots }
    }

    /// The capability at `index`, if the table has one there.
    ///
    /// A null slot and an out-of-range index both yield `None`, because a consumer
    /// can do nothing in either case; the distinction only matters when the table is
    /// sent onward, which is what [`Self::slots`] exists for.
    #[must_use]
    pub fn get(&self, index: u32) -> Option<Arc<dyn Capability>> {
        usize::try_from(index)
            .ok()
            .and_then(|i| self.slots.get(i))
            .and_then(Clone::clone)
    }

    /// Every slot, including the null ones, in wire order.
    #[must_use]
    pub fn slots(&self) -> &[Option<Arc<dyn Capability>>] {
        &self.slots
    }

    /// Number of entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Whether the table is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

/// A capability that refuses every call with one fixed error.
///
/// ## What it is for
///
/// A membrane, a proxy, or a `Resolve` that failed needs a capability that *exists*
/// but rejects everything. Returning `None` or omitting the descriptor would be a
/// different statement — "no capability" — and a caller that received one would have to
/// handle two shapes for the same situation.
///
/// ## What the error can carry
///
/// [`capnp::error::Error`] is `Copy` and shared with the no-heap build, so it cannot carry
/// the caller's text. This type keeps the text and prints it on the first refused call,
/// then reports [`capnp::error::Error::RemoteRecurring`]: the refusal will happen again
/// for every call, which is the kind a caller can act on. A caller that needs the text
/// programmatically should keep it alongside the capability instead of relying on the
/// error value.
#[derive(Clone, Debug)]
pub struct BrokenCap {
    /// The reason, printed when a call is refused.
    reason: Arc<String>,
}

impl BrokenCap {
    /// A capability that refuses every call with `reason`.
    #[must_use]
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: Arc::new(reason.into()),
        }
    }

    /// The reason this capability gives.
    #[must_use]
    pub fn reason(&self) -> &str {
        &self.reason
    }
}

#[async_trait::async_trait]
impl Capability for BrokenCap {
    fn id(&self) -> u64 {
        // A stable id derived from the reason, so two broken capabilities with the same
        // text are the same object as far as a capability table is concerned.
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for byte in self.reason.as_bytes() {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_001b);
        }
        hash
    }

    async fn call(
        self: Arc<Self>,
        _interface_id: u64,
        _method: u16,
        _params: Params,
    ) -> Result<Results> {
        // The text travels here rather than through the error: `Error` is `Copy`.
        eprintln!("broken capability called: {}", self.reason);
        Err(capnp::error::Error::RemoteRecurring)
    }
}

/// A parameters payload: bytes owned by the RPC layer, parsed on demand.
///
/// It deliberately stores **only** the bytes. A `Reader` borrows its buffer, so keeping
/// both in one struct would need a self-referential borrow, which safe Rust cannot
/// express. Re-parsing on each access is cheap here — the segment table walk is a few
/// word reads — and it keeps the whole crate free of `unsafe`.
pub struct Params {
    bytes: Arc<Vec<u8>>,
    cap_table: CapTable,
    /// Where the content root lives in `bytes`. `Some((0, 0))` for a caller-built
    /// message; `Some((segment, word))` for a payload received over RPC, whose
    /// content sits inside the `Call`/`Return` envelope. `None` for absent content.
    root_location: Option<(usize, usize)>,
}

impl core::fmt::Debug for Params {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Params")
            .field("bytes", &self.bytes.len())
            .field("capabilities", &self.cap_table.len())
            .field("root_location", &self.root_location)
            .finish()
    }
}

impl Params {
    /// Wraps bytes that are known to contain one message, with no capabilities.
    ///
    /// # Errors
    /// [`Error::Truncated`] when the bytes are not a parseable message.
    pub fn new(bytes: Arc<Vec<u8>>) -> Result<Self> {
        Self::with_cap_table(bytes, CapTable::new())
    }

    /// Wraps bytes plus the capabilities their pointer indices refer to.
    ///
    /// # Errors
    /// [`Error::Truncated`] when the bytes are not a parseable message.
    pub fn with_cap_table(bytes: Arc<Vec<u8>>, cap_table: CapTable) -> Result<Self> {
        // Validate eagerly so a malformed payload is rejected at the boundary rather
        // than halfway through a call.
        Reader::new(&bytes)?;
        Ok(Self {
            bytes,
            cap_table,
            root_location: Some((0, 0)),
        })
    }

    /// Wraps an inbound payload whose content root sits at `(segment, word)` of
    /// a larger frame, avoiding a copy into a standalone message.
    pub(crate) fn with_root(
        bytes: Arc<Vec<u8>>,
        cap_table: CapTable,
        root_location: Option<(usize, usize)>,
    ) -> Result<Self> {
        match root_location {
            Some((seg, word)) => Reader::with_root(&bytes, seg, word)?,
            None => Reader::with_null_root(&bytes)?,
        };
        Ok(Self {
            bytes,
            cap_table,
            root_location,
        })
    }

    /// Where the content root lives: `(segment, word)`.
    #[must_use]
    pub(crate) fn root_location(&self) -> Option<(usize, usize)> {
        self.root_location
    }

    /// The capabilities this payload's pointer indices refer to.
    #[must_use]
    pub fn cap_table(&self) -> &CapTable {
        &self.cap_table
    }

    /// The raw bytes.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// A reader over this payload.
    ///
    /// Returns the `Reader` rather than a root handle: a handle would borrow a reader
    /// local to this call. Callers resolve the root from the returned reader, which
    /// borrows `self.bytes` and therefore has the right lifetime.
    ///
    /// # Errors
    /// Propagates parse errors.
    pub fn reader(&self) -> Result<Reader<'_>> {
        match self.root_location {
            Some((seg, word)) => Reader::with_root(&self.bytes, seg, word),
            None => Reader::with_null_root(&self.bytes),
        }
    }
}

/// A results payload, mirroring [`Params`].
pub struct Results {
    bytes: Arc<Vec<u8>>,
    cap_table: CapTable,
    /// Where the content root lives within `bytes`; see [`Params`].
    root_location: Option<(usize, usize)>,
}

impl core::fmt::Debug for Results {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Results")
            .field("bytes", &self.bytes.len())
            .field("capabilities", &self.cap_table.len())
            .field("root_location", &self.root_location)
            .finish()
    }
}

impl Results {
    /// Wraps bytes that are known to contain one message, with no capabilities.
    ///
    /// # Errors
    /// [`Error::Truncated`] when the bytes are not a parseable message.
    pub fn new(bytes: Arc<Vec<u8>>) -> Result<Self> {
        Self::with_cap_table(bytes, CapTable::new())
    }

    /// Wraps bytes plus the capabilities their pointer indices refer to.
    ///
    /// # Errors
    /// [`Error::Truncated`] when the bytes are not a parseable message.
    pub fn with_cap_table(bytes: Arc<Vec<u8>>, cap_table: CapTable) -> Result<Self> {
        Reader::new(&bytes)?;
        Ok(Self {
            bytes,
            cap_table,
            root_location: Some((0, 0)),
        })
    }

    /// Turns a message a server method built into a results payload.
    ///
    /// This is the counterpart of [`crate::Params::reader`]: build the root with
    /// `XxxResults::Builder::new_root(&mut message)`, fill it in, then hand the
    /// finished message here. Serializing is handled once, here, rather than at
    /// every method body.
    ///
    /// # Errors
    /// [`Error::Truncated`] when the message does not serialize to a parseable payload.
    #[allow(clippy::needless_pass_by_value)] // taking the message ends the caller's ability to keep writing it
    pub fn from_message<A: capnp::message::Allocator>(
        message: capnp::message::Builder<A>,
    ) -> Result<Self> {
        Self::new(Arc::new(message.to_bytes()?))
    }

    /// Like [`Self::from_message`], for a result that names capabilities.
    ///
    /// `cap_table` describes each pointer index the payload references; see
    /// [`Self::with_cap_table`].
    ///
    /// # Errors
    /// [`Error::Truncated`] when the message does not serialize to a parseable payload.
    #[allow(clippy::needless_pass_by_value)] // same reason as `from_message`
    pub fn from_message_with_cap_table<A: capnp::message::Allocator>(
        message: capnp::message::Builder<A>,
        cap_table: CapTable,
    ) -> Result<Self> {
        Self::with_cap_table(Arc::new(message.to_bytes()?), cap_table)
    }

    /// Wraps an inbound payload whose content root sits at `(segment, word)` of
    /// a larger frame, avoiding a copy into a standalone message.
    pub(crate) fn with_root(
        bytes: Arc<Vec<u8>>,
        cap_table: CapTable,
        root_location: Option<(usize, usize)>,
    ) -> Result<Self> {
        match root_location {
            Some((seg, word)) => Reader::with_root(&bytes, seg, word)?,
            None => Reader::with_null_root(&bytes)?,
        };
        Ok(Self {
            bytes,
            cap_table,
            root_location,
        })
    }

    /// The raw bytes.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// A shared handle to the bytes, for callers that need to retain them.
    ///
    /// Prefer this over `Arc::new(self.bytes().to_vec())`: the bytes are already
    /// reference counted, so wrapping them again copies the whole message.
    #[must_use]
    pub fn bytes_arc(&self) -> Arc<Vec<u8>> {
        Arc::clone(&self.bytes)
    }

    /// The capabilities this result's pointer indices refer to.
    #[must_use]
    pub fn cap_table(&self) -> &CapTable {
        &self.cap_table
    }

    /// A reader over this payload.
    ///
    /// # Errors
    /// Propagates parse errors.
    pub fn reader(&self) -> Result<Reader<'_>> {
        match self.root_location {
            Some((seg, word)) => Reader::with_root(&self.bytes, seg, word),
            None => Reader::with_null_root(&self.bytes),
        }
    }
}

/// A registry of capabilities, addressable by id.
///
/// Uses a `Mutex` because calls may come from several threads; that is the D8 tradeoff,
/// and it stays entirely inside this crate.
#[derive(Default, Clone)]
pub struct Registry {
    capabilities: Arc<Mutex<HashMap<u64, Arc<dyn Capability>>>>,
}

impl Registry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `capability` under its own id, replacing any previous entry.
    ///
    /// # Errors
    /// Returns [`Error::BuildFailed`] when the lock is poisoned.
    pub fn register(&self, capability: Arc<dyn Capability>) -> Result<()> {
        let id = capability.id();
        let mut map = self
            .capabilities
            .lock()
            .map_err(|_| Error::BuildFailed("capability registry is poisoned"))?;
        map.insert(id, capability);
        Ok(())
    }

    /// Looks a capability up by id.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the lock is poisoned.
    /// - [`Error::BuildFailed`] when the id is unknown.
    pub fn get(&self, id: u64) -> Result<Arc<dyn Capability>> {
        let map = self
            .capabilities
            .lock()
            .map_err(|_| Error::BuildFailed("capability registry is poisoned"))?;
        map.get(&id)
            .cloned()
            .ok_or(Error::BuildFailed("no capability with that id"))
    }

    /// Number of registered capabilities.
    ///
    /// # Errors
    /// Returns [`Error::BuildFailed`] when the lock is poisoned.
    pub fn len(&self) -> Result<usize> {
        let map = self
            .capabilities
            .lock()
            .map_err(|_| Error::BuildFailed("capability registry is poisoned"))?;
        Ok(map.len())
    }

    /// Whether no capability is registered.
    ///
    /// # Errors
    /// Returns [`Error::BuildFailed`] when the lock is poisoned.
    pub fn is_empty(&self) -> Result<bool> {
        Ok(self.len()? == 0)
    }

    /// Calls a method on the capability `id`.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the id is unknown.
    /// - Whatever the capability's own `call` returns.
    pub async fn call(
        &self,
        id: u64,
        interface_id: u64,
        method: u16,
        params: Params,
    ) -> Result<Results> {
        let capability = self.get(id)?;
        capability.call(interface_id, method, params).await
    }
}

/// A handle to a capability, by id, that must go through a [`Registry`].
///
/// Holding an `Arc<dyn Capability>` directly would couple callers to the transport; a
/// client keeps only an id, which is what the wire protocol will carry.
#[derive(Clone)]
pub struct Client {
    id: u64,
    registry: Registry,
}

impl Client {
    /// A client for `id` within `registry`. The id is not validated until a call.
    #[must_use]
    pub fn new(id: u64, registry: Registry) -> Self {
        Self { id, registry }
    }

    /// This client's capability id.
    #[must_use]
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Calls `method` of `interface_id` with `params`.
    ///
    /// # Errors
    /// Propagates lookup and capability errors.
    pub async fn call(&self, interface_id: u64, method: u16, params: Params) -> Result<Results> {
        self.registry
            .call(self.id, interface_id, method, params)
            .await
    }
}

/// A capability whose interface id is known at runtime, so it can be called
/// without generated client bindings.
///
/// C++ exposes this through `DynamicCapability`. Here the dynamic value layer
/// (`capnp::schema::Value::Capability`) carries only a table index; the RPC layer
/// resolves that index to an `Arc<dyn Capability>` and wraps it here. Calling a
/// method then goes through the same `Capability::call` as a generated client —
/// no unsafe and no downcast to a concrete generated type.
pub struct DynamicClient {
    capability: Arc<dyn Capability>,
    interface_id: u64,
}

impl core::fmt::Debug for DynamicClient {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("DynamicClient")
            .field("interface_id", &self.interface_id)
            .field("capability_id", &self.capability.id())
            .finish()
    }
}

impl DynamicClient {
    /// Wraps a capability together with the interface id its methods belong to.
    pub fn new(capability: Arc<dyn Capability>, interface_id: u64) -> Self {
        Self {
            capability,
            interface_id,
        }
    }

    /// The interface id used for every call through this client.
    #[must_use]
    pub fn interface_id(&self) -> u64 {
        self.interface_id
    }

    /// Calls method `method` with `params_bytes`, returning the results payload.
    ///
    /// # Errors
    /// Propagates parameter parse errors and the capability's own errors.
    pub async fn call(&self, method: u16, params_bytes: Vec<u8>) -> Result<Results> {
        let params = Params::new(Arc::new(params_bytes))?;
        Capability::call(self.capability.clone(), self.interface_id, method, params).await
    }

    /// Recovers a dynamic client from a capability table index, as carried by
    /// `capnp::schema::Value::Capability`.
    ///
    /// Returns `None` when the index is out of range for `table`.
    #[must_use]
    pub fn from_cap_table(table: &CapTable, index: u32, interface_id: u64) -> Option<Self> {
        let capability = table.get(index)?;
        Some(Self::new(capability, interface_id))
    }

    /// Reads an interface field from a results payload through the dynamic value
    /// layer and returns it as a callable client.
    ///
    /// `schema` describes the results root; `field_name` names the interface field.
    /// The returned client uses `interface_id` for every call — the runtime schema
    /// does not carry the interface's node id, so the caller supplies it.
    ///
    /// Returns `Ok(None)` when the field is null (no capability at that index).
    ///
    /// # Errors
    /// Propagates parse errors when the payload or field is malformed.
    pub fn from_results_field(
        results: &Results,
        schema: &'static capnp::schema::StructSchema,
        field_name: &str,
        interface_id: u64,
    ) -> Result<Option<Self>> {
        let reader = results.reader()?;
        let mut budget = capnp::message::Budget::new(1 << 20);
        let root = reader.root(&mut budget)?;
        let dynamic = capnp::schema::DynamicStruct::new(root, schema);
        let value = dynamic.get(field_name)?;
        match value {
            capnp::schema::Value::Capability(index) => Ok(Self::from_cap_table(
                results.cap_table(),
                index,
                interface_id,
            )),
            capnp::schema::Value::Void => Ok(None), // null interface field
            _ => Err(Error::BuildFailed("field is not an interface")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;

    /// A capability that returns its params unchanged, so a round trip is observable.
    struct Echo {
        id: u64,
    }

    #[async_trait::async_trait]
    impl Capability for Echo {
        fn id(&self) -> u64 {
            self.id
        }

        async fn call(
            self: Arc<Self>,
            _interface_id: u64,
            method: u16,
            _params: Params,
        ) -> Result<Results> {
            if method != 0 {
                return Err(Error::BuildFailed("unknown method"));
            }
            Err(Error::BuildFailed("echo has no payload to return"))
        }
    }

    fn block_on<F: Future>(fut: F) -> F::Output {
        use std::task::{Context, Poll, Waker};
        let waker = Waker::noop();
        let mut cx = Context::from_waker(waker);
        let mut fut = std::pin::pin!(fut);
        loop {
            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(v) => return v,
                Poll::Pending => {}
            }
        }
    }

    #[test]
    fn registry_registers_and_looks_up() {
        let registry = Registry::new();
        assert!(registry.is_empty().unwrap());
        registry.register(Arc::new(Echo { id: 7 })).unwrap();
        assert_eq!(registry.len().unwrap(), 1);
        assert_eq!(registry.get(7).unwrap().id(), 7);
    }

    #[test]
    fn unknown_id_is_an_error() {
        let registry = Registry::new();
        assert!(registry.get(99).is_err());
    }

    #[test]
    fn client_owns_only_an_id() {
        let registry = Registry::new();
        registry.register(Arc::new(Echo { id: 3 })).unwrap();
        let client = Client::new(3, registry);
        assert_eq!(client.id(), 3);
    }

    /// An empty payload is rejected at construction, before any call.
    #[test]
    fn empty_payload_is_rejected() {
        assert!(Params::new(Arc::new(Vec::new())).is_err());
    }

    /// A call to an unregistered id fails without panicking.
    #[test]
    fn call_to_missing_capability_fails() {
        let empty = Params::new(Arc::new(Vec::new())).unwrap_err();
        // Constructing the params already fails for empty bytes, so the call path is
        // exercised with a valid payload instead.
        let bytes = Arc::new(valid_payload());
        let params = Params::new(bytes).expect("valid payload");
        let bad = Client::new(4, Registry::new());
        let err = block_on(bad.call(0, 0, params));
        assert!(err.is_err(), "no capability 4 is registered");
        assert_eq!(empty, Error::Truncated);
    }

    /// A round trip through the registry reaches the capability and returns its result.
    #[test]
    fn call_reaches_a_registered_capability() {
        /// Reports how many times it was called, so dispatch is observable.
        struct Counter {
            calls: Mutex<u32>,
        }

        #[async_trait::async_trait]
        impl Capability for Counter {
            fn id(&self) -> u64 {
                9
            }

            async fn call(
                self: Arc<Self>,
                _interface_id: u64,
                method: u16,
                _params: Params,
            ) -> Result<Results> {
                *self.calls.lock().unwrap() += 1;
                if method != 0 {
                    return Err(Error::BuildFailed("unknown method"));
                }
                Results::new(Arc::new(valid_payload()))
            }
        }

        let registry = Registry::new();
        let counter = Arc::new(Counter {
            calls: Mutex::new(0),
        });
        registry.register(counter.clone()).unwrap();

        let client = Client::new(9, registry.clone());
        let params = Params::new(Arc::new(valid_payload())).unwrap();
        let results = block_on(client.call(0, 0, params)).expect("call succeeds");

        assert_eq!(*counter.calls.lock().unwrap(), 1, "capability was invoked");
        // The returned payload parses and exposes its root.
        let reader = results.reader().unwrap();
        let mut budget = capnp::message::Budget::new(64);
        let root = reader.root(&mut budget).unwrap();
        assert_eq!(root.data_size_words(), 1);
    }

    /// A minimal single-segment message: one data word holding a u32.
    fn valid_payload() -> Vec<u8> {
        let mut builder = capnp::message::Builder::new_default();
        let root = builder.init_root_struct(1, 0).unwrap();
        root.set_u32(builder.arena_mut(), 0, 0xabcd).unwrap();
        builder.to_bytes().unwrap()
    }

    #[test]
    fn params_rejects_an_empty_payload() {
        assert!(Params::new(Arc::new(Vec::new())).is_err());
    }

    #[test]
    fn capability_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Client>();
        assert_send_sync::<Registry>();
        assert_send_sync::<BrokenCap>();
    }

    /// A broken capability refuses every call, not just the first.
    ///
    /// A membrane's "deny" path and a failed `Resolve` both need this shape: a capability
    /// that exists and rejects, rather than one that is absent. A caller holding one does
    /// not have to special-case "no capability" separately from "rejected".
    // Miri cannot build tokio's I/O reactor, so a `#[tokio::test]` cannot start there.
    // The two non-async tests in this module still run.
    #[cfg_attr(miri, ignore)]
    #[tokio::test(flavor = "current_thread")]
    async fn a_broken_capability_refuses_every_call() {
        let cap = Arc::new(BrokenCap::new("this interface is gone"));
        assert_eq!(cap.reason(), "this interface is gone");

        for attempt in 0..2 {
            // `Params` is not `Clone`, so each call builds its own — which is also what a
            // real caller does.
            let params = Params::new(Arc::new({
                let mut builder = capnp::message::Builder::new_default();
                builder.init_root_struct(1, 0).unwrap();
                builder.to_bytes().unwrap()
            }))
            .expect("valid params");
            let error = Capability::call(cap.clone(), 0, 0, params)
                .await
                .expect_err("a broken capability refuses");
            assert_eq!(
                error,
                capnp::error::Error::RemoteRecurring,
                "attempt {attempt} is refused with the same error"
            );
        }
    }

    /// Equal reasons give equal ids, so one capability table entry covers both.
    #[test]
    fn broken_capability_ids_follow_the_reason() {
        assert_eq!(BrokenCap::new("same").id(), BrokenCap::new("same").id());
        assert_ne!(BrokenCap::new("one").id(), BrokenCap::new("two").id());
    }

    /// A local capability that echoes the method number in its results data word.
    struct MethodEcho {
        id: u64,
    }

    #[async_trait::async_trait]
    impl Capability for MethodEcho {
        fn id(&self) -> u64 {
            self.id
        }

        async fn call(
            self: Arc<Self>,
            _interface_id: u64,
            method: u16,
            _params: Params,
        ) -> Result<Results> {
            let mut b = capnp::message::Builder::new_default();
            let root = b.init_root_struct(1, 0)?;
            root.set_u64(b.arena_mut(), 0, u64::from(method))?;
            Results::new(Arc::new(b.to_bytes()?))
        }
    }

    #[test]
    fn dynamic_client_calls_without_generated_bindings() {
        let cap: Arc<dyn Capability> = Arc::new(MethodEcho { id: 42 });
        let table = CapTable::from_capabilities(vec![cap.clone()]);

        // Recover a dynamic client from a capability-table index, as the dynamic
        // value layer (`Value::Capability(index)`) would provide.
        let client = DynamicClient::from_cap_table(&table, 0, 0x1234).expect("index 0");
        assert_eq!(client.interface_id(), 0x1234);

        let params = {
            let mut b = capnp::message::Builder::new_default();
            b.init_root_struct(0, 0).unwrap();
            b.to_bytes().unwrap()
        };
        let results = block_on(client.call(7, params)).expect("dynamic call succeeds");
        let reader = results.reader().expect("results parse");
        let mut budget = capnp::message::Budget::new(1 << 20);
        let root = reader.root(&mut budget).expect("root");
        // The capability wrote the method number into data word 0.
        assert_eq!(root.get_u64(0), 7);
    }

    /// Hand-written schema for a results struct with one interface field.
    static CAP_FIELD_SCHEMA: capnp::schema::StructSchema = capnp::schema::StructSchema {
        name: "CapField",
        data_words: 0,
        pointer_count: 1,
        discriminant_offset: None,
        fields: &[capnp::schema::Field {
            name: "cap",
            offset: 0,
            ty: capnp::schema::Type::Interface,
            discriminant: None,
            default: capnp::schema::FieldDefault::Zero,
            annotations: &[],
        }],
    };

    #[test]
    fn dynamic_client_from_results_field() {
        let cap: Arc<dyn Capability> = Arc::new(MethodEcho { id: 9 });

        // A results payload whose single pointer slot is a capability index (0).
        let bytes = {
            let mut b = capnp::message::Builder::new_default();
            let root = b.init_root_struct(0, 1).unwrap();
            root.set_capability(b.arena_mut(), 0, 0).unwrap();
            b.to_bytes().unwrap()
        };
        let results =
            Results::with_cap_table(Arc::new(bytes), CapTable::from_capabilities(vec![cap]))
                .expect("valid results");

        let client = DynamicClient::from_results_field(&results, &CAP_FIELD_SCHEMA, "cap", 0x55)
            .expect("field parses")
            .expect("interface field present");
        assert_eq!(client.interface_id(), 0x55);

        let params = {
            let mut b = capnp::message::Builder::new_default();
            b.init_root_struct(0, 0).unwrap();
            b.to_bytes().unwrap()
        };
        let out = block_on(client.call(3, params)).expect("dynamic call");
        let reader = out.reader().expect("results parse");
        let mut budget = capnp::message::Budget::new(1 << 20);
        let root = reader.root(&mut budget).expect("root");
        assert_eq!(root.get_u64(0), 3);
    }

    /// `Results::from_message` takes a finished message as-is, with no re-serialization
    /// step in the method body.
    #[test]
    fn results_from_message_round_trips() {
        let mut message = capnp::message::Builder::new_default();
        let root = message.init_root_struct(1, 0).unwrap();
        root.set_u64(message.arena_mut(), 0, 0x1234).unwrap();

        let results = Results::from_message(message).expect("valid message");
        let reader = results.reader().expect("payload parses");
        let mut budget = capnp::message::Budget::new(16);
        assert_eq!(reader.root(&mut budget).unwrap().get_u64(0), 0x1234);
    }

    /// The capability-carrying variant keeps the table it was given.
    #[test]
    fn results_from_message_with_cap_table_keeps_the_table() {
        let cap: Arc<dyn Capability> = Arc::new(Echo { id: 9 });
        let table = CapTable::from_capabilities(vec![cap]);

        let mut message = capnp::message::Builder::new_default();
        let root = message.init_root_struct(0, 1).unwrap();
        root.set_capability(message.arena_mut(), 0, 0).unwrap();

        let results = Results::from_message_with_cap_table(message, table).expect("valid message");
        assert_eq!(results.cap_table().len(), 1);
    }
}
