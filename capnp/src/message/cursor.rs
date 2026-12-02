//! Traversal cursor: a message borrowed together with a mutable budget.
//!
//! The budget is threaded through traversal rather than stored inside the message,
//! which is what keeps [`crate::message::Reader`] `Sync` without atomics.
//!
//! ## Thread-safety note
//!
//! `Cursor` holds `&mut Budget`. References to `&mut T` are `Send`/`Sync` exactly
//! when `T` is, and `Budget` is plain data (`usize`), so `Cursor` itself is both
//! `Send` and `Sync`. That is why handles are free to borrow a `Cursor` without
//! giving up thread safety. The failure mode to avoid is the opposite shape:
//! storing a `Cell` *inside* a shared (`&`) object.

use crate::error::Result;
use crate::message::{Budget, Reader};

/// A message borrowed together with an exclusive traversal budget.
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

    /// Mutable access to the budget, for charging reads.
    pub fn budget_mut(&mut self) -> &mut Budget {
        self.budget
    }

    /// Returns the budget to the caller.
    #[must_use]
    pub fn into_budget(self) -> &'m mut Budget {
        self.budget
    }

    /// Parses the root struct, charging the traversal budget.
    pub fn root(&mut self) -> Result<crate::message::StructReader<'m, 'a>> {
        self.msg.root(self.budget)
    }
}

// These assertions pin down the thread-safety contract for the *cursor itself*.
// They are necessary but NOT sufficient: a handle that stores `&Cursor` and reads
// through `&self` is also `Send + Sync` by these same rules, yet cannot charge the
// budget at all (a `&` reference gives no way to mutate it), so it cannot follow
// any pointer. See PLAN.md section 5.2.1 before changing the shape of any handle.
const _: fn() = || {
    fn assert_send<T: Send>() {}
    fn assert_sync<T: Sync>() {}
    assert_send::<Cursor<'static, 'static>>();
    assert_sync::<Cursor<'static, 'static>>();
    assert_send::<Budget>();
    assert_sync::<Budget>();
};
