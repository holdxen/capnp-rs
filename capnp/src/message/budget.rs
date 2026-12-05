//! Traversal state: the word budget and the nesting limit.
//!
//! Both limits exist to bound the work a hostile message can force. They travel with
//! the traversal rather than living inside the message, which is what keeps the
//! message and all its handles free of interior mutability (decision D2).
//!
//! ## Why the nesting counter is not here
//!
//! The nesting limit bounds *depth*, not the total number of pointers followed. A
//! counter that only ever decrements turns a flat message with a hundred text fields
//! into a nesting failure, which is not what the limit is for: a struct list holds
//! depth-one objects whether it has one element or a thousand. The remaining depth
//! therefore travels in each handle ([`crate::message::StructReader`],
//! [`crate::wire::ListBody`]), and the budget supplies only the limit that a new root
//! starts from.

use crate::error::{Error, Result};

/// Default nesting limit, matching upstream's `ReaderOptions::new()`.
pub const DEFAULT_NESTING_LIMIT: i32 = 64;

/// Default traversal limit in words, matching upstream's `ReaderOptions::new()`.
pub const DEFAULT_TRAVERSAL_LIMIT_WORDS: usize = 8 * 1024 * 1024;

/// Per-traversal limits.
///
/// Fields are plain integers: no `Cell`, no atomics. The budget is deliberately
/// outside the shared message so that handles stay `Send + Sync`; see `PLAN.md` §5.2.
pub struct Budget {
    remaining_words: usize,
    nesting_limit: i32,
}

impl Budget {
    /// A budget with the given word allowance and the default nesting limit.
    #[must_use]
    pub const fn new(words: usize) -> Self {
        Self {
            remaining_words: words,
            nesting_limit: DEFAULT_NESTING_LIMIT,
        }
    }

    /// A budget with the given word allowance and nesting limit.
    #[must_use]
    pub const fn with_nesting(words: usize, nesting_limit: i32) -> Self {
        Self {
            remaining_words: words,
            nesting_limit,
        }
    }

    /// Upstream's default limits.
    #[must_use]
    pub const fn default_limits() -> Self {
        Self::with_nesting(DEFAULT_TRAVERSAL_LIMIT_WORDS, DEFAULT_NESTING_LIMIT)
    }

    /// Words still available in this traversal.
    #[must_use]
    pub const fn remaining(&self) -> usize {
        self.remaining_words
    }

    /// Charges `words` against the budget.
    ///
    /// # Errors
    /// Returns [`Error::LimitExceeded`] if the charge would drive the budget negative.
    pub fn charge(&mut self, words: usize) -> Result<()> {
        self.remaining_words = self
            .remaining_words
            .checked_sub(words)
            .ok_or(Error::LimitExceeded)?;
        Ok(())
    }

    /// Charges `count` against the budget, for work proportional to an element
    /// count rather than to bytes (void lists, zero-sized struct lists).
    ///
    /// This is the analogue of upstream's `amplified_read()`. Without it, a list
    /// claiming 2^29 void elements would cost no budget at all.
    ///
    /// # Errors
    /// Returns [`Error::LimitExceeded`] when the count exceeds the remaining budget.
    ///
    /// ## Why the conversion is fallible
    ///
    /// On a 64-bit target `usize::try_from(u64)` never fails, so `count as usize` would
    /// be indistinguishable here and the mutation sweep reports this line as uncaught.
    /// On a 32-bit target it is the whole point: `as` would truncate a hostile
    /// 2^32-element void list to a small number and charge almost nothing, where
    /// `try_from` refuses it. The project targets both widths (§5.3), so the fallible
    /// form stays even though only one of them can demonstrate it.
    pub fn charge_amplified(&mut self, count: u64) -> Result<()> {
        let count = usize::try_from(count).map_err(|_| Error::LimitExceeded)?;
        self.charge(count)
    }

    /// The deepest pointer chain a traversal may follow.
    ///
    /// The read path is not recursive: following a pointer returns a handle, and only
    /// caller code can descend further. A *recursive* consumer — [`crate::message::copy`],
    /// canonicalization, the RPC transform walk — therefore starts its own depth
    /// counter at this value and refuses to descend past zero. Because this is a
    /// maximum depth, a message with many shallow fields is never penalised for
    /// having many of them; only a genuinely deep chain is refused.
    ///
    /// A global counter that only decrements cannot express that: it turns "followed
    /// 65 pointers anywhere in the message" into a nesting failure, which is why this
    /// is a limit rather than a running total.
    #[must_use]
    pub const fn nesting_limit(&self) -> i32 {
        self.nesting_limit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charging_reduces_remaining() {
        let mut b = Budget::new(10);
        b.charge(3).unwrap();
        assert_eq!(b.remaining(), 7);
    }

    #[test]
    fn over_charging_is_an_error() {
        let mut b = Budget::new(2);
        assert_eq!(b.charge(3).unwrap_err(), Error::LimitExceeded);
        // A failed charge must not modify the budget.
        assert_eq!(b.remaining(), 2);
    }

    #[test]
    fn amplified_charge_uses_element_count() {
        let mut b = Budget::new(100);
        b.charge_amplified(1 << 29).unwrap_err();
        b.charge_amplified(50).unwrap();
        assert_eq!(b.remaining(), 50);
    }

    #[test]
    fn nesting_is_a_limit_not_a_counter() {
        let b = Budget::with_nesting(0, 2);
        assert_eq!(b.nesting_limit(), 2);
        // Reading the limit any number of times must not consume it: the value is a
        // depth bound for each handle chain, not a shared allowance.
        for _ in 0..1_000 {
            assert_eq!(b.nesting_limit(), 2);
        }
    }

    #[test]
    fn defaults_match_upstream() {
        let b = Budget::default_limits();
        assert_eq!(b.remaining(), 8 * 1024 * 1024);
        assert_eq!(b.nesting_limit(), 64);
    }
}
