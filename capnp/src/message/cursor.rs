//! Traversal cursor: a message borrowed together with an exclusive budget.
//!
//! ## The D2 decision this implements
//!
//! The traversal budget is passed **explicitly** on every pointer-following call.
//! It is never stored inside the message, and never behind a `&`-shared object.
//! See `PLAN.md` §5.2.1 for the four shapes that were measured; the other three
//! are either unusable or cost `Sync`.
//!
//! [`Cursor`] is a convenience pairing of the message and the budget for the code
//! that drives a traversal. It is *not* the budget's home: the budget still travels
//! as a parameter inside [`Cursor`]'s methods, and handles never store a cursor.
//!
//! ## Thread-safety
//!
//! `Cursor` holds `&mut Budget`. `&mut T` is `Send`/`Sync` exactly when `T` is,
//! and `Budget` is plain data, so `Cursor` is both `Send` and `Sync`. Handles remain
//! plain `(message, index)` pairs, so they are `Send + Sync` as well.
//!
//! The design to avoid — documented so nobody "simplifies" back into it — is putting
//! the budget behind a `&` (via `Cell`). That recovers a parameter-free signature
//! but makes every handle `!Sync`, which is upstream's situation and the thing this
//! crate exists to fix.

use crate::error::Result;
use crate::message::{Budget, Reader, StructReader};

/// A message borrowed together with an exclusive budget, for one traversal.
pub struct Cursor<'m, 'a> {
    msg: &'m Reader<'a>,
    budget: &'m mut Budget,
}

impl<'m, 'a> Cursor<'m, 'a> {
    /// Pairs a message with a budget for one traversal.
    pub fn new(msg: &'m Reader<'a>, budget: &'m mut Budget) -> Self {
        Self { msg, budget }
    }

    /// The message being traversed.
    #[must_use]
    pub fn message(&self) -> &'m Reader<'a> {
        self.msg
    }

    /// Mutable access to the budget, for charging reads at call sites that cannot
    /// take a `Cursor` (for example, driving the low-level `wire` helpers directly).
    pub fn budget_mut(&mut self) -> &mut Budget {
        self.budget
    }

    /// Returns the budget to the caller.
    #[must_use]
    pub fn into_budget(self) -> &'m mut Budget {
        self.budget
    }

    /// Parses the root struct, charging the traversal budget.
    ///
    /// # Errors
    /// Propagates resolution errors from the underlying reader: a root that is not a
    /// struct pointer, an out-of-bounds body, or a budget that cannot cover it.
    pub fn root(&mut self) -> Result<StructReader<'m, 'a>> {
        self.msg.root(self.budget)
    }
}

// Necessary but NOT sufficient on its own: see `tests/send_sync.rs`,
// `handles_at_different_depths_coexist`, which also pins the functional property
// (a handle can charge the budget while a parent handle stays alive).
const _: fn() = || {
    fn assert_send<T: Send>() {}
    fn assert_sync<T: Sync>() {}
    assert_send::<Cursor<'static, 'static>>();
    assert_sync::<Cursor<'static, 'static>>();
    assert_send::<Budget>();
    assert_sync::<Budget>();
};
