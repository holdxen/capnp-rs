//! A single lock type for all shared state in this crate.
//!
//! Upstream used `RefCell` for every piece of mutable state, which constrains the
//! whole RPC system to one thread. The fork runs the system on any executor, so the
//! cells become locks. Every site says `Lock<T>` rather than naming `Mutex` directly
//! so that the poisoning policy lives in one place and so that the lock type can be
//! changed without touching every struct.
//!
//! Poisoning: a panic while a lock is held leaves the data in an unknown state for a
//! *shared* invariant, but every lock in this crate protects state whose updates are
//! short and self-contained, and the alternative -- failing the whole connection
//! because one server method panicked -- is worse. A poisoned lock is therefore
//! reclaimed rather than propagated; server method panics are handled where they
//! occur, and a panic inside a critical section aborts the operation that took the
//! lock.

use std::{
    ops::{Deref, DerefMut},
    sync::{Mutex, MutexGuard, PoisonError},
};

/// The lock this crate puts around shared state.
///
/// This is public only because `Disconnector` -- whose module is private but whose
/// type is re-exported -- mentions it in a constructor signature. It is not part of
/// the crate's API: its methods are crate-internal and its shape may change.
pub struct Lock<T> {
    inner: Mutex<T>,
}

impl<T> Lock<T> {
    pub(crate) const fn new(value: T) -> Self {
        Self {
            inner: Mutex::new(value),
        }
    }

    /// Takes the lock, ignoring poisoning.
    ///
    /// Named after `RefCell::borrow` so that the replacement reads like the code it
    /// replaces; unlike `RefCell`, a second call while the first guard lives blocks.
    pub(crate) fn borrow(&self) -> LockGuard<'_, T> {
        self.get()
    }

    /// Takes the lock for writing, ignoring poisoning.
    pub(crate) fn borrow_mut(&self) -> LockGuard<'_, T> {
        self.get()
    }

    /// Takes the lock, ignoring poisoning.
    pub(crate) fn get(&self) -> LockGuard<'_, T> {
        LockGuard {
            guard: self.inner.lock().unwrap_or_else(PoisonError::into_inner),
        }
    }
}

pub(crate) struct LockGuard<'a, T> {
    guard: MutexGuard<'a, T>,
}

impl<T> Deref for LockGuard<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.guard
    }
}

impl<T> DerefMut for LockGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.guard
    }
}
