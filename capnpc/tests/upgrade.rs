//! Builder-side schema evolution, ported from C++ `Encoding.UpgradeStructInBuilder`.
//!
//! A payload written against an older schema has fewer data/pointer words than the
//! current schema declares. Reading it as the new type must upgrade in place: old
//! fields keep their values, new fields read as defaults, and the old body is zeroed.
//!
//! The generated Builder exposes setters but not field getters, so the test reads
//! values back through a serialized message using the generated Reader — the same
//! bytes the wire carries, which is what the upgrade must get right.

use capnp::message::{Budget, Builder, Reader};

#[allow(clippy::all, clippy::pedantic, dead_code, missing_docs)]
mod upgrade_capnp {
    include!("fixtures/upgrade_capnp.rs");
}

use upgrade_capnp::{test_any_pointer, test_new_version, test_old_version};

#[test]
fn old_struct_upgrades_to_new_version_in_place() {
    let mut b = Builder::new_default();
    let root = b.init_root_struct(0, 1).unwrap();
    let any = test_any_pointer::Builder { builder: root };

    // Write the old version: 1 data word (old1), 2 pointers (old2, old3).
    let old = any.init_any_as_struct(b.arena_mut(), 1, 2).unwrap();
    let old = test_old_version::Builder { builder: old };
    old.set_old1(b.arena_mut(), 123).unwrap();
    old.set_old2(b.arena_mut(), "foo").unwrap();
    let sub = old.init_old3(b.arena_mut()).unwrap();
    sub.set_old1(b.arena_mut(), 456).unwrap();
    sub.set_old2(b.arena_mut(), "bar").unwrap();

    // Read as the new version: 2 data words, 3 pointers — triggers reallocation.
    let new = any.get_any_as_struct(b.arena_mut(), 2, 3).unwrap();
    let new = test_new_version::Builder { builder: new };

    let bytes = b.to_bytes().unwrap();
    let r = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(1 << 20);
    let root = r.root(&mut budget).unwrap();
    let any = test_any_pointer::Reader { reader: root };
    let coords = any.get_any().unwrap().expect("the pointer is present");
    let r2 = Reader::with_root(&bytes, coords.0, coords.1).unwrap();
    let nv = test_new_version::Reader {
        reader: r2.root(&mut budget).unwrap(),
    };
    assert_eq!(nv.get_old1(), 123, "old data field survives the upgrade");
    assert_eq!(
        nv.get_new1(),
        987,
        "new data field reads its schema default"
    );
    assert_eq!(
        std::str::from_utf8(nv.get_old2(&mut budget).unwrap()).unwrap(),
        "foo"
    );
    assert_eq!(
        std::str::from_utf8(nv.get_new2(&mut budget).unwrap()).unwrap(),
        "baz"
    );

    // The nested old3 struct was written with the old shape; reading it through the
    // new schema yields the old values and schema defaults for the added fields.
    let sub = nv.get_old3(&mut budget).unwrap();
    assert_eq!(sub.get_old1(), 456);
    assert_eq!(sub.get_new1(), 987);
    assert_eq!(
        std::str::from_utf8(sub.get_old2(&mut budget).unwrap()).unwrap(),
        "bar"
    );
    assert_eq!(
        std::str::from_utf8(sub.get_new2(&mut budget).unwrap()).unwrap(),
        "baz"
    );

    // Write new fields through the upgraded builder; the values must land in the
    // reallocated body and remain visible to new readers.
    new.set_old1(b.arena_mut(), 234).unwrap();
    new.set_new1(b.arena_mut(), 321).unwrap();
    new.set_new2(b.arena_mut(), "quux").unwrap();
    let bytes = b.to_bytes().unwrap();
    let r = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(1 << 20);
    let root = r.root(&mut budget).unwrap();
    let any = test_any_pointer::Reader { reader: root };
    let coords = any.get_any().unwrap().expect("the pointer is present");
    let r2 = Reader::with_root(&bytes, coords.0, coords.1).unwrap();
    let nv = test_new_version::Reader {
        reader: r2.root(&mut budget).unwrap(),
    };
    assert_eq!(nv.get_old1(), 234);
    assert_eq!(nv.get_new1(), 321);
    assert_eq!(
        std::str::from_utf8(nv.get_old2(&mut budget).unwrap()).unwrap(),
        "foo"
    );
    assert_eq!(
        std::str::from_utf8(nv.get_new2(&mut budget).unwrap()).unwrap(),
        "quux"
    );
}

#[test]
fn nested_struct_builder_upgrades_when_read() {
    let mut b = Builder::new_default();
    let root = b.init_root_struct(0, 1).unwrap();
    let any = test_any_pointer::Builder { builder: root };

    // Old version with an old-shaped nested struct.
    let old = any.init_any_as_struct(b.arena_mut(), 1, 2).unwrap();
    let old = test_old_version::Builder { builder: old };
    old.set_old1(b.arena_mut(), 100).unwrap();
    old.set_old2(b.arena_mut(), "outer").unwrap();
    let sub = old.init_old3(b.arena_mut()).unwrap();
    sub.set_old1(b.arena_mut(), 456).unwrap();
    sub.set_old2(b.arena_mut(), "inner").unwrap();

    // Read as new version, then get the nested field as a mutable Builder. Its
    // getter must upgrade the nested body so new fields can be written.
    let new = any.get_any_as_struct(b.arena_mut(), 2, 3).unwrap();
    let new = test_new_version::Builder { builder: new };
    let sub = new.get_old3(b.arena_mut()).unwrap();
    sub.set_new1(b.arena_mut(), 654).unwrap();
    sub.set_new2(b.arena_mut(), "grault").unwrap();

    // Verify through a serialized read.
    let bytes = b.to_bytes().unwrap();
    let r = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(1 << 20);
    let root = r.root(&mut budget).unwrap();
    let any = test_any_pointer::Reader { reader: root };
    let coords = any.get_any().unwrap().expect("pointer");
    let r2 = Reader::with_root(&bytes, coords.0, coords.1).unwrap();
    let nv = test_new_version::Reader {
        reader: r2.root(&mut budget).unwrap(),
    };
    let sub = nv.get_old3(&mut budget).unwrap();
    assert_eq!(sub.get_old1(), 456);
    assert_eq!(sub.get_new1(), 654);
    assert_eq!(
        std::str::from_utf8(sub.get_old2(&mut budget).unwrap()).unwrap(),
        "inner"
    );
    assert_eq!(
        std::str::from_utf8(sub.get_new2(&mut budget).unwrap()).unwrap(),
        "grault"
    );
}

#[test]
fn widening_a_primitive_list_is_rejected() {
    use capnp::wire::ElementSize;
    // Cap'n Proto rejects widening a primitive list (uint8 -> uint16 etc.) as a
    // non-fatal error — see C++ `EXPECT_NONFATAL_FAILURE(getAs<List<uint16>>())`
    // in `UpgradeListInBuilder`. Narrowing is handled on the read side.
    let mut b = Builder::new_default();
    let root = b.init_root_struct(0, 1).unwrap();
    let any = test_any_pointer::Builder { builder: root };
    any.init_any_as_list(b.arena_mut(), ElementSize::Byte, 2)
        .unwrap();
    assert!(
        any.get_any_as_list(b.arena_mut(), ElementSize::TwoBytes)
            .is_err()
    );
    assert!(
        any.get_any_as_list(b.arena_mut(), ElementSize::FourBytes)
            .is_err()
    );
    // Same width and Void are accepted.
    assert!(
        any.get_any_as_list(b.arena_mut(), ElementSize::Byte)
            .is_ok()
    );
    assert!(
        any.get_any_as_list(b.arena_mut(), ElementSize::Void)
            .is_ok()
    );
}

#[test]
fn primitive_list_upgrades_to_struct_list() {
    use capnp::wire::{ElementSize, StructList};

    let mut b = Builder::new_default();
    let root = b.init_root_struct(0, 1).unwrap();
    let any = test_any_pointer::Builder { builder: root };

    // A Byte list [0x12, 0x34, 0x56, 0x78] upgraded to TestNewVersion structs
    // (2 data words, 3 pointers): each value becomes old1, new fields are defaults.
    let list = any
        .init_any_as_list(b.arena_mut(), ElementSize::Byte, 4)
        .unwrap();
    for (i, v) in [0x12u8, 0x34, 0x56, 0x78].iter().enumerate() {
        any.builder
            .set_primitive_list_element(b.arena_mut(), list, i, &[*v])
            .unwrap();
    }
    any.get_any_as_struct_list(b.arena_mut(), 2, 3).unwrap();

    let bytes = b.to_bytes().unwrap();
    let r = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(1 << 20);
    let root = r.root(&mut budget).unwrap();
    let body = root.get_struct_list(0, &mut budget).unwrap();
    let structs = StructList::new(body, &r).unwrap();
    assert_eq!(structs.len(), 4);
    for (i, expected) in [0x12i64, 0x34, 0x56, 0x78].iter().enumerate() {
        let nv = test_new_version::Reader {
            reader: structs.get(i, &mut budget).unwrap(),
        };
        assert_eq!(nv.get_old1(), *expected);
        assert_eq!(nv.get_new1(), 987);
        assert_eq!(
            std::str::from_utf8(nv.get_old2(&mut budget).unwrap()).unwrap(),
            ""
        );
        assert_eq!(
            std::str::from_utf8(nv.get_new2(&mut budget).unwrap()).unwrap(),
            "baz"
        );
    }
}

#[test]
fn pointer_list_upgrades_to_struct_list() {
    use capnp::wire::{ElementSize, StructList};

    let mut b = Builder::new_default();
    let root = b.init_root_struct(0, 1).unwrap();
    let any = test_any_pointer::Builder { builder: root };

    // A Text list upgraded to TestNewVersion structs: each text becomes old2,
    // while the new numeric fields read as their defaults.
    let list = any
        .init_any_as_list(b.arena_mut(), ElementSize::Pointer, 3)
        .unwrap();
    for (i, text) in ["foo", "bar", "baz"].iter().enumerate() {
        let elem = any.builder.get_pointer_element(list, i).unwrap();
        elem.set_text(b.arena_mut(), 0, text).unwrap();
    }
    any.get_any_as_struct_list(b.arena_mut(), 2, 3).unwrap();

    let bytes = b.to_bytes().unwrap();
    let r = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(1 << 20);
    let root = r.root(&mut budget).unwrap();
    let body = root.get_struct_list(0, &mut budget).unwrap();
    let structs = StructList::new(body, &r).unwrap();
    assert_eq!(structs.len(), 3);
    for (i, expected) in ["foo", "bar", "baz"].iter().enumerate() {
        let nv = test_new_version::Reader {
            reader: structs.get(i, &mut budget).unwrap(),
        };
        assert_eq!(nv.get_old1(), 0);
        assert_eq!(nv.get_new1(), 987);
        assert_eq!(
            std::str::from_utf8(nv.get_old2(&mut budget).unwrap()).unwrap(),
            *expected
        );
    }
}

#[test]
fn list_reinterpretation_matrix_matches_cpp() {
    use capnp::wire::ElementSize;

    // For each source element size, assert which target sizes the reference
    // implementation accepts (C++ `UpgradeListInBuilder`'s OK/NONFATAL cases).
    let cases: &[(ElementSize, &[(ElementSize, bool)])] = &[
        (
            ElementSize::Void,
            &[
                (ElementSize::Void, true),
                (ElementSize::Bit, false),
                (ElementSize::Byte, false),
                (ElementSize::TwoBytes, false),
                (ElementSize::FourBytes, false),
                (ElementSize::EightBytes, false),
                (ElementSize::Pointer, false),
            ],
        ),
        (
            ElementSize::Bit,
            &[
                (ElementSize::Bit, true),
                (ElementSize::Void, false),
                (ElementSize::Byte, false),
                (ElementSize::TwoBytes, false),
                (ElementSize::Pointer, false),
            ],
        ),
        (
            ElementSize::Byte,
            &[
                (ElementSize::Void, true),
                (ElementSize::Byte, true),
                (ElementSize::Bit, false),
                (ElementSize::TwoBytes, false),
                (ElementSize::Pointer, false),
            ],
        ),
        (
            ElementSize::TwoBytes,
            &[
                (ElementSize::Void, true),
                (ElementSize::Byte, true),
                (ElementSize::TwoBytes, true),
                (ElementSize::Bit, false),
                (ElementSize::FourBytes, false),
                (ElementSize::Pointer, false),
            ],
        ),
        (
            ElementSize::FourBytes,
            &[
                (ElementSize::Void, true),
                (ElementSize::Byte, true),
                (ElementSize::TwoBytes, true),
                (ElementSize::FourBytes, true),
                (ElementSize::Bit, false),
                (ElementSize::EightBytes, false),
            ],
        ),
        (
            ElementSize::EightBytes,
            &[
                (ElementSize::Void, true),
                (ElementSize::Byte, true),
                (ElementSize::TwoBytes, true),
                (ElementSize::FourBytes, true),
                (ElementSize::EightBytes, true),
                (ElementSize::Bit, false),
                (ElementSize::Pointer, false),
            ],
        ),
        (
            ElementSize::Pointer,
            &[
                (ElementSize::Void, true),
                (ElementSize::Pointer, true),
                (ElementSize::Bit, false),
                (ElementSize::Byte, false),
                (ElementSize::TwoBytes, false),
                (ElementSize::EightBytes, false),
            ],
        ),
    ];

    for &(source, targets) in cases {
        for &(target, expected_ok) in targets {
            let mut b = Builder::new_default();
            let root = b.init_root_struct(0, 1).unwrap();
            let any = test_any_pointer::Builder { builder: root };
            any.init_any_as_list(b.arena_mut(), source, 2).unwrap();
            let got = any.get_any_as_list(b.arena_mut(), target).is_ok();
            assert_eq!(got, expected_ok, "source {source:?} -> target {target:?}");
        }
    }
}

#[test]
fn struct_list_elements_upgrade_when_read_at_a_larger_shape() {
    use capnp::wire::StructList;

    let mut b = Builder::new_default();
    let root = b.init_root_struct(0, 1).unwrap();
    let any = test_any_pointer::Builder { builder: root };

    // A struct list with the OLD element shape: 1 data word + 2 pointers.
    let old_body = any
        .builder
        .init_struct_list(b.arena_mut(), 0, 2, 1, 2)
        .unwrap();
    for i in 0..2 {
        let elem = any.builder.get_struct_element(old_body, i).unwrap();
        elem.set_u64(b.arena_mut(), 0, 100 + i as u64).unwrap();
    }

    // Read it at the NEW shape (2 data words, 3 pointers) — elements upgrade.
    let new_body = any.get_any_as_struct_list(b.arena_mut(), 2, 3).unwrap();
    assert_eq!(new_body.struct_data_bits, 128, "two data words per element");
    assert_eq!(new_body.struct_pointer_count, 3);
    for i in 0..2 {
        let elem = any.builder.get_struct_element(new_body, i).unwrap();
        assert_eq!(
            elem.get_u64(b.arena_mut(), 0).unwrap(),
            100 + i as u64,
            "old field survives"
        );
        elem.set_u64_masked(b.arena_mut(), 1, 500 + i as u64, 987)
            .unwrap(); // new field has default 987
    }

    let bytes = b.to_bytes().unwrap();
    let r = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(1 << 20);
    let root = r.root(&mut budget).unwrap();
    let body = root.get_struct_list(0, &mut budget).unwrap();
    let structs = StructList::new(body, &r).unwrap();
    for i in 0..2 {
        let nv = test_new_version::Reader {
            reader: structs.get(i, &mut budget).unwrap(),
        };
        assert_eq!(nv.get_old1(), 100 + i64::try_from(i).unwrap());
        assert_eq!(nv.get_new1(), 500 + i64::try_from(i).unwrap());
    }
}
