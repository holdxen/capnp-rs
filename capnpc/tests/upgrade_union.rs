//! Port of C++ `Encoding.UpgradeUnion`: a message written with an older union
//! schema is read correctly with a newer one that adds a member.
//!
//! No runtime upgrade is needed: the discriminant is a plain u16 in data word 0,
//! so the new schema's `which()` simply reads the value the old writer stored.

use capnp::message::{Budget, Builder, Reader};

#[allow(clippy::all, clippy::pedantic, dead_code, missing_docs)]
mod union_capnp {
    include!("fixtures/union_capnp.rs");
}

use union_capnp::test_old_union_version::TestOldUnionVersionWhich;
use union_capnp::test_new_union_version::TestNewUnionVersionWhich;
use union_capnp::{test_new_union_version, test_old_union_version};

#[test]
fn union_written_with_old_schema_reads_with_new_schema() {
    let mut b = Builder::new_default();
    // The union has a u16 discriminant in data word 0 and a u64 member at data
    // slot 1 (8-byte aligned), so the struct needs two data words.
    let root = b.init_root_struct(2, 0).unwrap();
    let old = test_old_union_version::Builder { builder: root };
    old.set_b(b.arena_mut(), 123).unwrap();
    assert_eq!(old.which(b.arena_mut(), ), Some(TestOldUnionVersionWhich::B));

    let bytes = b.to_bytes().unwrap();
    let r = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(1 << 20);
    let root = r.root(&mut budget).unwrap();
    let new = test_new_union_version::Reader { reader: root };
    assert_eq!(new.which(), Some(TestNewUnionVersionWhich::B));
    assert_eq!(new.get_b(), 123);
}
