//! Generic structs (`struct Box(T)`) and their monomorphized use sites
//! (`Box(Item)`, `Box(Text)`). The generator emits one concrete module per
//! binding set: `box::box_item::Reader` exposes `get_value() -> item::Reader`,
//! while `box::box_text::Reader` exposes `get_value() -> &[u8]`.

use capnp::message::{Budget, Builder, Reader};

#[allow(clippy::all, clippy::pedantic, dead_code, missing_docs)]
mod generics_capnp {
    include!("fixtures/generics_capnp.rs");
}

#[test]
fn generic_struct_with_struct_and_text_bindings() {
    let mut b = Builder::new_default();
    let root = b.init_root_struct(0, 3).unwrap();
    let use_box = generics_capnp::use_box::Builder { builder: root };

    // Box(Item): the value accessor returns a typed Item builder.
    let item_box = use_box.init_item_box(b.arena_mut()).unwrap();
    item_box
        .init_value(b.arena_mut())
        .unwrap()
        .set_name(b.arena_mut(), "hello")
        .unwrap();

    // Box(Text): the value accessor writes text directly.
    let text_box = use_box.init_text_box(b.arena_mut()).unwrap();
    text_box.set_value(b.arena_mut(), "world").unwrap();

    let bytes = b.to_bytes().unwrap();
    let r = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(1 << 20);
    let root = r.root(&mut budget).unwrap();
    let ub = generics_capnp::use_box::Reader { reader: root };

    let ib = ub.get_item_box(&mut budget).unwrap();
    let item = ib.get_value(&mut budget).unwrap();
    assert_eq!(
        std::str::from_utf8(item.get_name(&mut budget).unwrap()).unwrap(),
        "hello"
    );

    let tb = ub.get_text_box(&mut budget).unwrap();
    assert_eq!(
        std::str::from_utf8(tb.get_value(&mut budget).unwrap()).unwrap(),
        "world"
    );

    // The unbound Box(AnyPointer) use site is present and does not crash.
    let _ = ub.get_any_box(&mut budget).unwrap();
}

// Two-parameter generics with reversed bindings: Pair(Item, Text) and
// Pair(Text, Item) must generate distinct specializations with the field types
// in the right order.
#[allow(clippy::all, clippy::pedantic, dead_code, missing_docs)]
mod pair_capnp {
    include!("fixtures/pair_capnp.rs");
}

#[test]
fn generic_bindings_preserve_parameter_order() {
    let mut b = Builder::new_default();
    let root = b.init_root_struct(0, 2).unwrap();
    let up = pair_capnp::use_pair::Builder { builder: root };

    let pit = up.init_pair_i_t(b.arena_mut()).unwrap();
    pit.init_first(b.arena_mut())
        .unwrap()
        .set_name(b.arena_mut(), "alpha")
        .unwrap();
    pit.set_second(b.arena_mut(), "beta").unwrap();

    let pti = up.init_pair_t_i(b.arena_mut()).unwrap();
    pti.set_first(b.arena_mut(), "gamma").unwrap();
    pti.init_second(b.arena_mut())
        .unwrap()
        .set_name(b.arena_mut(), "delta")
        .unwrap();

    let bytes = b.to_bytes().unwrap();
    let r = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(1 << 20);
    let root = r.root(&mut budget).unwrap();
    let up = pair_capnp::use_pair::Reader { reader: root };

    let pit = up.get_pair_i_t(&mut budget).unwrap();
    let first = pit.get_first(&mut budget).unwrap();
    assert_eq!(
        std::str::from_utf8(first.get_name(&mut budget).unwrap()).unwrap(),
        "alpha"
    );
    assert_eq!(
        std::str::from_utf8(pit.get_second(&mut budget).unwrap()).unwrap(),
        "beta"
    );

    let pti = up.get_pair_t_i(&mut budget).unwrap();
    assert_eq!(
        std::str::from_utf8(pti.get_first(&mut budget).unwrap()).unwrap(),
        "gamma"
    );
    let second = pti.get_second(&mut budget).unwrap();
    assert_eq!(
        std::str::from_utf8(second.get_name(&mut budget).unwrap()).unwrap(),
        "delta"
    );
}
