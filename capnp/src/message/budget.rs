//! Traversal state: budget and nesting depth.
//!
//! Both limits exist to bound the work a hostile message can force. They travel with
//! the traversal rather than living inside the message, which is what keeps the
//! message and all its handles free of interior mutability (decision D2).

use crate::error::{Error, Result};

/// Default nesting limit, matching upstream's `ReaderOptions::new()`.
pub const DEFAULT_NESTING_LIMIT: i32 = 64;

/// Default traversal limit in words, matching upstream's `ReaderOptions::new()`.
pub const DEFAULT_TRAVERSAL_LIMIT_WORDS: usize = 8 * 1024 * 1024;

/// Per-traversal limits and counters.
///
/// Fields are plain integers: no `Cell`, no atomics. The budget is deliberately
/// outside the shared message so that handles stay `Send + Sync`; see `PLAN.md` §5.2.
pub struct Budget {
    remaining_words: usize,
    nesting_remaining: i32,
}

impl Budget {
    /// A budget with the given word allowance and the default nesting limit.
    #[must_use]
    pub const fn new(words: usize) -> Self {
        Self {
            remaining_words: words,
            nesting_remaining: DEFAULT_NESTING_LIMIT,
        }
    }

    /// A budget with the given word allowance and nesting limit.
    #[must_use]
    pub const fn with_nesting(words: usize, nesting_limit: i32) -> Self {
        Self {
            remaining_words: words,
            nesting_remaining: nesting_limit,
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

    /// Nesting levels still available.
    #[must_use]
    pub const fn nesting_remaining(&self) -> i32 {
        self.nesting_remaining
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

    /// Consumes one nesting level for descending into a pointer.
    ///
    /// # Errors
    /// Returns [`Error::NestingLimitExceeded`] at depth zero.
    pub fn descend(&mut self) -> Result<()> {
        if self.nesting_remaining <= 0 {
            return Err(Error::NestingLimitExceeded);
        }
        self.nesting_remaining -= 1;
        Ok(())
    }

    /// Current nesting level, for passing to list resolution.
    #[must_use]
    pub const fn nesting_limit(&self) -> i32 {
        self.nesting_remaining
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
    fn nesting_descends_and_fails_at_zero() {
        let mut b = Budget::with_nesting(0, 2);
        b.descend().unwrap();
        assert_eq!(b.nesting_limit(), 1);
        b.descend().unwrap();
        assert_eq!(b.nesting_limit(), 0);
        assert_eq!(b.descend().unwrap_err(), Error::NestingLimitExceeded);
    }

    #[test]
    fn defaults_match_upstream() {
        let b = Budget::default_limits();
        assert_eq!(b.remaining(), 8 * 1024 * 1024);
        assert_eq!(b.nesting_limit(), 64);
    }
}
