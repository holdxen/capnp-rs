//! Generated `disown_<field>` / `adopt_<field>` move an object between fields
//! without copying its bytes (C++ `Orphan` / `adopt` / `disown`).

use capnp::message::{Budget, Builder, Reader};

#[allow(clippy::all, clippy::pedantic, dead_code, missing_docs)]
mod orphan_capnp {
    include!("fixtures/orphan_capnp.rs");
}

#[test]
fn generated_disown_adopt_moves_text_between_fields() {
    let mut b = Builder::new_default();
    let root = b.init_root_struct(0, 2).unwrap();
    let pair = orphan_capnp::pair::Builder { builder: root };
    pair.set_a(b.arena_mut(), "moved").unwrap();

    let orphan = pair.disown_a(b.arena_mut()).unwrap();
    pair.adopt_b(b.arena_mut(), orphan).unwrap();

    let bytes = b.to_bytes().unwrap();
    let r = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(1 << 20);
    let root = r.root(&mut budget).unwrap();
    let p = orphan_capnp::pair::Reader { reader: root };
    assert_eq!(p.get_a(&mut budget).unwrap(), b"");
    assert_eq!(p.get_b(&mut budget).unwrap(), b"moved");
}

// struct / text / list fields moved between two Holder structs via orphans.
#[allow(clippy::all, clippy::pedantic, dead_code, missing_docs)]
mod orphan_full_capnp {
    include!("fixtures/orphan_full_capnp.rs");
}

#[test]
fn generated_disown_adopt_moves_struct_text_and_list() {
    use capnp::wire::PrimitiveListReader;

    let mut b = Builder::new_default();
    let root = b.init_root_struct(0, 2).unwrap();
    let r = orphan_full_capnp::root::Builder { builder: root };
    let h = r.init_a(b.arena_mut()).unwrap();

    h.init_struct_field(b.arena_mut())
        .unwrap()
        .set_name(b.arena_mut(), "struct-moved")
        .unwrap();
    h.set_text_field(b.arena_mut(), "text-moved").unwrap();
    let list = h.init_list_field(b.arena_mut(), 3).unwrap();
    for (i, v) in [10u32, 20, 30].iter().enumerate() {
        h.builder
            .set_primitive_list_element(b.arena_mut(), list, i, &v.to_le_bytes())
            .unwrap();
    }

    let h2 = r.init_b(b.arena_mut()).unwrap();
    let moved = h.disown_struct_field(b.arena_mut()).unwrap();
    h2.adopt_struct_field(b.arena_mut(), moved).unwrap();
    let moved = h.disown_text_field(b.arena_mut()).unwrap();
    h2.adopt_text_field(b.arena_mut(), moved).unwrap();
    let moved = h.disown_list_field(b.arena_mut()).unwrap();
    h2.adopt_list_field(b.arena_mut(), moved).unwrap();

    let bytes = b.to_bytes().unwrap();
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(1 << 20);
    let root = reader.root(&mut budget).unwrap();
    let rr = orphan_full_capnp::root::Reader { reader: root };
    let a = rr.get_a(&mut budget).unwrap();
    let bb = rr.get_b(&mut budget).unwrap();

    assert_eq!(a.get_text_field(&mut budget).unwrap(), b"");
    assert_eq!(a.get_list_field(&mut budget).unwrap().element_count, 0);
    let item = bb.get_struct_field(&mut budget).unwrap();
    assert_eq!(
        std::str::from_utf8(item.get_name(&mut budget).unwrap()).unwrap(),
        "struct-moved"
    );
    assert_eq!(bb.get_text_field(&mut budget).unwrap(), b"text-moved");
    let list = bb.get_list_field(&mut budget).unwrap();
    assert_eq!(list.element_count, 3);
    let vals = PrimitiveListReader::<u32>::new(list, &reader).unwrap();
    assert_eq!(vals.get(0), 10);
    assert_eq!(vals.get(2), 30);
}
