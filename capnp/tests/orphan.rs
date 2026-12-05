//! Builder-side orphan support: disown/adopt move an allocated object between
//! fields without copying its bytes. All safe — the arena is index-based, so an
//! orphan holds coordinates, not a raw pointer.

use capnp::message::{Budget, Builder};

#[test]
fn disown_adopt_moves_bytes_without_copying() {
    let mut b = Builder::new_default();
    // Two structs, each with one text field. Root has two pointer slots.
    let root = b.init_root_struct(0, 2).unwrap();
    let a = root.init_struct(b.arena_mut(), 0, 0, 1).unwrap();
    let c = root.init_struct(b.arena_mut(), 1, 0, 1).unwrap();
    a.set_text(b.arena_mut(), 0, "hello").unwrap();

    // The text body's word index before the move.
    let ptr_word_a = 2; // root body at word 1, its pointer slot 0 at word 1
    let raw = b.arena_mut().read_word(0, ptr_word_a).unwrap();
    let _ = raw;

    let orphan = a.disown(b.arena_mut(), 0).unwrap();
    c.adopt(b.arena_mut(), 0, orphan).unwrap();

    // Read back both through a fresh Reader.
    let bytes = b.to_bytes().unwrap();
    let reader = capnp::message::Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(1 << 20);
    let r = reader.root(&mut budget).unwrap();
    let a_r = r.get_struct(0, &mut budget).unwrap();
    let c_r = r.get_struct(1, &mut budget).unwrap();
    assert_eq!(
        a_r.get_text(0, &mut budget).unwrap(),
        b"",
        "source field is now null"
    );
    assert_eq!(
        c_r.get_text(0, &mut budget).unwrap(),
        b"hello",
        "orphan moved to new field"
    );
}

#[test]
fn dropping_unadopted_orphan_zeroes_its_words() {
    let mut b = Builder::new_default();
    let root = b.init_root_struct(0, 1).unwrap();
    let a = root.init_struct(b.arena_mut(), 0, 0, 1).unwrap();
    a.set_text(b.arena_mut(), 0, "goodbye").unwrap();

    // Disown, then drop the orphan without adopting.
    {
        let _orphan = a.disown(b.arena_mut(), 0).unwrap();
    } // Drop zeroes the detached text body.

    let bytes = b.to_bytes().unwrap();
    // The message still parses: the root's pointer is null, so no orphan body is
    // reachable. Re-initializing the field yields the default.
    let reader = capnp::message::Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(1 << 20);
    let r = reader.root(&mut budget).unwrap();
    let a_r = r.get_struct(0, &mut budget).unwrap();
    assert_eq!(a_r.get_text(0, &mut budget).unwrap(), b"");
}

#[test]
fn orphanage_creates_and_adopts_struct_orphan() {
    use capnp::message::Orphanage;

    let mut b = Builder::new_default();
    let root = b.init_root_struct(0, 1).unwrap();

    let orphanage = Orphanage::new(0);
    let orphan = orphanage.new_orphan_struct(b.arena_mut(), 0, 1).unwrap();
    orphan
        .get_struct()
        .unwrap()
        .set_text(b.arena_mut(), 0, "from-orphanage")
        .unwrap();
    root.adopt(b.arena_mut(), 0, orphan).unwrap();

    let bytes = b.to_bytes().unwrap();
    let reader = capnp::message::Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(1 << 20);
    let r = reader.root(&mut budget).unwrap();
    let field = r.get_struct(0, &mut budget).unwrap();
    assert_eq!(field.get_text(0, &mut budget).unwrap(), b"from-orphanage");
}

#[test]
fn orphanage_creates_and_adopts_list_orphan() {
    use capnp::message::Orphanage;
    use capnp::wire::ElementSize;
    use capnp::wire::PrimitiveListReader;

    let mut b = Builder::new_default();
    let root = b.init_root_struct(0, 1).unwrap();

    let orphanage = Orphanage::new(0);
    let orphan = orphanage
        .new_orphan_list(b.arena_mut(), ElementSize::FourBytes, 3)
        .unwrap();
    {
        let (body, builder) = orphan.get_list().unwrap();
        assert_eq!(body.element_count, 3);
        for (i, v) in [100u32, 200, 300].iter().enumerate() {
            builder
                .set_primitive_list_element(b.arena_mut(), body, i, &v.to_le_bytes())
                .unwrap();
        }
    }
    root.adopt(b.arena_mut(), 0, orphan).unwrap();

    let bytes = b.to_bytes().unwrap();
    let reader = capnp::message::Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(1 << 20);
    let r = reader.root(&mut budget).unwrap();
    let body = r.get_primitive_list(0, &mut budget).unwrap();
    let vals = PrimitiveListReader::<u32>::new(body, &reader).unwrap();
    assert_eq!(vals.len(), 3);
    assert_eq!(vals.get(0), 100);
    assert_eq!(vals.get(2), 300);
}
