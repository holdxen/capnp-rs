//! Pins the code shape that `capnpc` must emit under decision D2.
//!
//! This file is a **specification**, not a test of generated code: it hand-writes
//! exactly what the generator is expected to produce for a small schema, so that
//!
//!  * the P5 code generator has a concrete target to match, and
//!  * any change to the D2 shape breaks a test instead of silently changing the API.
//!
//! The schema modelled here:
//!
//! ```capnp
//! struct Phone {
//!   number @0 :Text;
//!   kind   @1 :UInt16;
//! }
//!
//! struct Person {
//!   id     @0 :UInt32;
//!   name   @1 :Text;
//!   phones @2 :List(Phone);
//! }
//! ```

use capnp::error::Result;

mod support;
use capnp::message::{Budget, StructReader};

// ---------------------------------------------------------------------------
// What capnpc should generate
// ---------------------------------------------------------------------------

/// Generated reader for `Phone`.
///
/// Rules being pinned down:
///  * **scalar** getters take only `&self` (no budget) — they are bounds-checked
///    reads and do not follow pointers, so no traversal accounting is needed;
///  * **pointer** getters take `&mut Budget` explicitly;
///  * the handle itself is a plain `(StructReader)` wrapper with **no** cursor and
///    **no** interior mutability, so it stays `Send + Sync`;
///  * `get_X` consumes `self` (matching upstream's ergonomics) while `has_X` takes
///    `&self`.
#[derive(Clone, Copy)]
pub struct PhoneReader<'a> {
    reader: StructReader<'a, 'a>,
}

impl<'a> PhoneReader<'a> {
    /// `kind @1 :UInt16` — data field 1 (offset 1 in 2-byte units).
    #[must_use]
    pub fn get_kind(self) -> u16 {
        self.reader.get_u16(1)
    }

    /// `number @0 :Text` — pointer field 0, needs the budget.
    pub fn get_number(self, budget: &mut Budget) -> Result<&'a [u8]> {
        self.reader.get_text(0, budget)
    }

    /// `has_number` — does not follow the pointer, so no budget.
    #[must_use]
    pub fn has_number(&self) -> bool {
        self.reader.is_pointer_non_null(0)
    }
}

/// Generated reader for `Person`.
#[derive(Clone, Copy)]
pub struct PersonReader<'a> {
    reader: StructReader<'a, 'a>,
}

impl<'a> PersonReader<'a> {
    /// `id @0 :UInt32` — scalar, no budget.
    #[must_use]
    pub fn get_id(self) -> u32 {
        self.reader.get_u32(0)
    }

    /// `name @1 :Text` — pointer, takes budget.
    pub fn get_name(self, budget: &mut Budget) -> Result<&'a [u8]> {
        self.reader.get_text(0, budget)
    }

    /// `has_name` — does not follow the pointer, so no budget.
    #[must_use]
    pub fn has_name(&self) -> bool {
        self.reader.is_pointer_non_null(0)
    }

    /// `phones @2 :List(Phone)` — pointer, takes budget.
    pub fn get_phones(self, budget: &mut Budget) -> Result<PhoneListReader<'a>> {
        let inner = self.reader.get_struct(1, budget)?;
        Ok(PhoneListReader { reader: inner })
    }

    /// `has_phones` — does not follow the pointer, so no budget.
    #[must_use]
    pub fn has_phones(&self) -> bool {
        self.reader.is_pointer_non_null(1)
    }
}

/// Stand-in for the generated list reader; the real one will be produced in P2.
#[derive(Clone, Copy)]
pub struct PhoneListReader<'a> {
    reader: StructReader<'a, 'a>,
}

impl PhoneListReader<'_> {
    /// Placeholder so the shape is visible; real list indexing arrives in P2.
    #[must_use]
    pub fn len(&self) -> u32 {
        self.reader.get_u32(0)
    }

    /// Pairs with `len` so the emptiness question is answerable without indexing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

// ---------------------------------------------------------------------------
// Properties the generated shape must keep
// ---------------------------------------------------------------------------

#[test]
fn generated_handles_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PhoneReader<'static>>();
    assert_send_sync::<PersonReader<'static>>();
    assert_send_sync::<PhoneListReader<'static>>();
    assert_send_sync::<Budget>();
}

/// Parent and child handles must coexist: taking `name` must not invalidate the
/// `PersonReader` you got from the root.
#[test]
fn scalars_and_pointers_mix_without_locking_the_parent() {
    let bytes = support::build_person(7, "Ada", 3);
    let reader = capnp::message::Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(64);

    let root = reader.root(&mut budget).unwrap();
    let person = PersonReader { reader: root };

    // Scalar read: no budget, parent untouched.
    assert_eq!(person.get_id(), 7);

    // Pointer read: consumes a copy of the handle, parent still usable afterwards.
    assert_eq!(person.get_name(&mut budget).unwrap(), b"Ada");
    assert_eq!(person.get_id(), 7);
    assert!(person.has_name());
}

/// The budget is genuinely decremented by pointer-following getters.
#[test]
fn pointer_getters_charge_the_budget() {
    let bytes = support::build_person(7, "Ada", 3);
    let reader = capnp::message::Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(64);

    let person = PersonReader {
        reader: reader.root(&mut budget).unwrap(),
    };

    let before = budget.remaining();
    person.get_name(&mut budget).unwrap();
    let after = budget.remaining();
    assert!(after < before, "text read must charge the budget");

    // And a scalar read must not charge it.
    let before_scalar = budget.remaining();
    let _ = person.get_id();
    assert_eq!(budget.remaining(), before_scalar);
}

/// Exhausting the budget surfaces an error rather than panicking.
///
/// The budget must be large enough to resolve the root struct itself (1 data word
/// + 2 pointer words), then too small for the text body that follows.
#[test]
fn exhausted_budget_is_an_error() {
    let bytes = support::build_person(7, "Ada", 3);
    let reader = capnp::message::Reader::new(&bytes).unwrap();
    // Root costs 3 words; "Ada" needs 1 more. Give exactly 3.
    let mut budget = Budget::new(3);
    let person = PersonReader {
        reader: reader.root(&mut budget).unwrap(),
    };
    assert_eq!(budget.remaining(), 0);
    assert!(person.get_name(&mut budget).is_err());
}
