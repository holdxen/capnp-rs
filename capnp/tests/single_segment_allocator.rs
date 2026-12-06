use capnp::message;

#[test]
pub fn single_segment_allocator() {
    let mut buffer = [capnp::word(0, 0, 0, 0, 0, 0, 0, 0); 200];
    {
        let allocator = message::SingleSegmentAllocator::new(buffer.as_flattened_mut());
        let mut msg = message::Builder::new(allocator);
        msg.set_root(&mut ::capnp::message::Budget::default(), "hello world!")
            .unwrap();

        let s: capnp::text::Reader = msg.get_root_as_reader().unwrap();
        assert_eq!("hello world!", s);
    }

    for w in buffer {
        assert_eq!(w, capnp::word(0, 0, 0, 0, 0, 0, 0, 0));
    }
}
