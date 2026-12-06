#![cfg(feature = "alloc")]

use capnp::{message, primitive_list, schema_capnp, struct_list};

#[test]
pub fn primitive_list_as_slice() {
    let mut msg = message::Builder::new_default();

    // A list of `u8` is bytes already, so it can be viewed as a slice.
    {
        let mut u8list = msg.initn_root::<primitive_list::Builder<u8>>(0);
        assert_eq!(u8list.as_slice().unwrap().len(), 0);
        assert_eq!(u8list.into_reader().as_slice().unwrap().len(), 0);
    }

    {
        let mut u8list = msg.initn_root::<primitive_list::Builder<u8>>(3);
        u8list.set(0, 0);
        u8list.set(1, 1);
        u8list.as_slice().unwrap()[2] = 2;
        assert_eq!(u8list.as_slice().unwrap(), &[0, 1, 2]);
        assert_eq!(u8list.into_reader().as_slice().unwrap(), &[0, 1, 2]);
    }

    {
        // Test the case when the list elements are InlineComposite.
        let nodelist = msg.initn_root::<struct_list::Builder<schema_capnp::node::Owned>>(2);
        nodelist.get(0).set_id(0xabcd);
        let mut u8list = msg.get_root::<primitive_list::Builder<u8>>().unwrap();
        assert!(u8list.as_slice().is_none());
        assert_eq!(u8list.get(0), 0xcd);

        let u8list = u8list.into_reader();
        assert!(u8list.as_slice().is_none());
        assert_eq!(u8list.get(0), 0xcd);
    }
}

#[test]
pub fn primitive_list_elementwise() {
    // Lists of every other element type have no `as_slice()`: getting one from bytes
    // that are not that type would take an `unsafe` cast. The elements are still
    // reached one at a time.
    let mut msg = message::Builder::new_default();

    {
        let void_list = msg.initn_root::<primitive_list::Builder<()>>(5);
        assert_eq!(void_list.len(), 5);
        assert_eq!(void_list.into_reader().len(), 5);
    }

    {
        let mut bool_list = msg.initn_root::<primitive_list::Builder<bool>>(8);
        bool_list.set(0, true);
        bool_list.set(7, true);
        let bool_list = bool_list.into_reader();
        assert!(bool_list.get(0));
        assert!(!bool_list.get(1));
        assert!(bool_list.get(7));
    }

    {
        let mut list = msg.initn_root::<primitive_list::Builder<u16>>(4);
        list.set(0, 0xab);
        list.set(1, 0xcd);
        list.set(2, 0xde);
        list.set(3, 0xff);
        let list = list.into_reader();
        assert_eq!(
            (list.get(0), list.get(1), list.get(2), list.get(3)),
            (0xab, 0xcd, 0xde, 0xff)
        );
    }

    {
        let mut list = msg.initn_root::<primitive_list::Builder<u32>>(4);
        list.set(0, 0xab);
        list.set(1, 0xcd);
        list.set(2, 0xde);
        list.set(3, 0xff);
        let list = list.into_reader();
        assert_eq!(
            (list.get(0), list.get(1), list.get(2), list.get(3)),
            (0xab, 0xcd, 0xde, 0xff)
        );
    }

    {
        let mut list = msg.initn_root::<primitive_list::Builder<u64>>(4);
        list.set(0, 0xab);
        list.set(1, 0xcd);
        list.set(2, 0xde);
        list.set(3, 0xff);
        let list = list.into_reader();
        assert_eq!(
            (list.get(0), list.get(1), list.get(2), list.get(3)),
            (0xab, 0xcd, 0xde, 0xff)
        );
    }

    {
        let mut list = msg.initn_root::<primitive_list::Builder<f32>>(5);
        list.set(0, 0.3);
        list.set(1, 0.0);
        list.set(2, f32::NEG_INFINITY);
        list.set(3, -0.0);
        list.set(4, f32::MAX);
        let list = list.into_reader();
        assert_eq!(
            (list.get(0), list.get(1), list.get(2), list.get(4)),
            (0.3, 0.0, f32::NEG_INFINITY, f32::MAX)
        );
        assert_eq!(list.get(3).to_bits(), (-0.0f32).to_bits());
    }

    {
        let mut list = msg.initn_root::<primitive_list::Builder<f64>>(5);
        list.set(0, 0.3);
        list.set(1, 0.0);
        list.set(2, f64::NEG_INFINITY);
        list.set(3, -0.0);
        list.set(4, f64::MAX);
        let list = list.into_reader();
        assert_eq!(
            (list.get(0), list.get(1), list.get(2), list.get(4)),
            (0.3, 0.0, f64::NEG_INFINITY, f64::MAX)
        );
        assert_eq!(list.get(3).to_bits(), (-0.0f64).to_bits());
    }
}
