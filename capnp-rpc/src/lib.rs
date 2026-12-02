//! Cap'n Proto RPC — capability abstraction and a local (in-process) transport.
//!
//! ## Where the locks live (decision D8)
//!
//! Capabilities are shared, reference-counted handles. That is a semantic requirement,
//! not an implementation detail, so this crate uses `Arc` and synchronization freely.
//! What it must not do is push any of that into `capnp`: reading or writing a field
//! there never takes a lock, holds no atomics and contains no `unsafe`. The boundary is
//! enforced by the workspace's `unsafe_code = "forbid"` plus the CI contract job.
//!
//! ## Scope
//!
//! This is the level-1 shape without the wire protocol: capabilities can be registered
//! and called in-process, which fixes the types the transport layer will need. The
//! message-level protocol (bootstrap, call/return tables, flow control) is not here.

#![forbid(unsafe_code)]

pub mod connection;
pub mod loop_;
pub mod tables;
pub mod wire;

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use capnp::error::{Error, Result};
use capnp::message::Reader;

/// A capability: something that can receive method calls.
///
/// Implementors decide their own method dispatch; the RPC layer only guarantees that a
/// call reaches them with a params payload and gets a results payload back.
pub trait Capability: Send + Sync {
    /// Provides a stable identifier for this capability within its owning message.
    fn id(&self) -> u64;

    /// Invokes `method` with `params`, producing a results payload.
    ///
    /// Returning a boxed future keeps the trait object-safe. The future is required to
    /// be `Send` so a call can be driven by a thread-per-task or work-stealing executor.
    fn call(
        &self,
        method: u16,
        params: Params,
    ) -> Pin<Box<dyn Future<Output = Result<Results>> + Send + '_>>;
}

/// A parameters payload: bytes owned by the RPC layer, parsed on demand.
///
/// It deliberately stores **only** the bytes. A `Reader` borrows its buffer, so keeping
/// both in one struct would need a self-referential borrow, which safe Rust cannot
/// express. Re-parsing on each access is cheap here — the segment table walk is a few
/// word reads — and it keeps the whole crate free of `unsafe`.
pub struct Params {
    bytes: Arc<Vec<u8>>,
}

impl core::fmt::Debug for Params {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Params")
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

impl Params {
    /// Wraps bytes that are known to contain one message.
    ///
    /// # Errors
    /// [`Error::Truncated`] when the bytes are not a parseable message.
    pub fn new(bytes: Arc<Vec<u8>>) -> Result<Self> {
        // Validate eagerly so a malformed payload is rejected at the boundary rather
        // than halfway through a call.
        Reader::new(&bytes)?;
        Ok(Self { bytes })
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
        Reader::new(&self.bytes)
    }
}

/// A results payload, mirroring [`Params`].
pub struct Results {
    bytes: Arc<Vec<u8>>,
}

impl core::fmt::Debug for Results {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Results")
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

impl Results {
    /// Wraps bytes that are known to contain one message.
    ///
    /// # Errors
    /// [`Error::Truncated`] when the bytes are not a parseable message.
    pub fn new(bytes: Arc<Vec<u8>>) -> Result<Self> {
        Reader::new(&bytes)?;
        Ok(Self { bytes })
    }

    /// The raw bytes.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// A reader over this payload.
    ///
    /// # Errors
    /// Propagates parse errors.
    pub fn reader(&self) -> Result<Reader<'_>> {
        Reader::new(&self.bytes)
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
    pub async fn call(&self, id: u64, method: u16, params: Params) -> Result<Results> {
        let capability = self.get(id)?;
        capability.call(method, params).await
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

    /// Calls `method` with `params`.
    ///
    /// # Errors
    /// Propagates lookup and capability errors.
    pub async fn call(&self, method: u16, params: Params) -> Result<Results> {
        self.registry.call(self.id, method, params).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A capability that returns its params unchanged, so a round trip is observable.
    struct Echo {
        id: u64,
    }

    impl Capability for Echo {
        fn id(&self) -> u64 {
            self.id
        }

        fn call(
            &self,
            method: u16,
            _params: Params,
        ) -> Pin<Box<dyn Future<Output = Result<Results>> + Send + '_>> {
            Box::pin(async move {
                if method != 0 {
                    return Err(Error::BuildFailed("unknown method"));
                }
                Err(Error::BuildFailed("echo has no payload to return"))
            })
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
        let err = block_on(bad.call(0, params));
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

        impl Capability for Counter {
            fn id(&self) -> u64 {
                9
            }

            fn call(
                &self,
                method: u16,
                _params: Params,
            ) -> Pin<Box<dyn Future<Output = Result<Results>> + Send + '_>> {
                Box::pin(async move {
                    *self.calls.lock().unwrap() += 1;
                    if method != 0 {
                        return Err(Error::BuildFailed("unknown method"));
                    }
                    Results::new(Arc::new(valid_payload()))
                })
            }
        }

        let registry = Registry::new();
        let counter = Arc::new(Counter {
            calls: Mutex::new(0),
        });
        registry.register(counter.clone()).unwrap();

        let client = Client::new(9, registry.clone());
        let params = Params::new(Arc::new(valid_payload())).unwrap();
        let results = block_on(client.call(0, params)).expect("call succeeds");

        assert_eq!(*counter.calls.lock().unwrap(), 1, "capability was invoked");
        // The returned payload parses and exposes its root.
        let reader = results.reader().unwrap();
        let mut budget = capnp::message::Budget::new(64);
        let root = reader.root(&mut budget).unwrap();
        assert_eq!(root.data_size_words(), 1);
    }

    /// A minimal single-segment message: one data word holding a u32.
    fn valid_payload() -> Vec<u8> {
        let builder = capnp::message::Builder::new_default();
        let root = builder.init_root_struct(1, 0).unwrap();
        root.set_u32(0, 0xabcd).unwrap();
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
    }
}
