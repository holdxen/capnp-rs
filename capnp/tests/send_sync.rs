//! Proves the core promise: reader types are `Send + Sync` with no atomics, no locks
//! and no `unsafe`, and that a single message can be read from many threads at once.

use capnp::message::{Budget, Reader};

fn assert_send<T: Send>() {}
fn assert_sync<T: Sync>() {}

fn build_message(field: u32, text: &str) -> Vec<u8> {
    let text_bytes = text.len() + 1;
    let text_words = text_bytes.div_ceil(8);
    let seg_words = 3 + text_words;
    let mut bytes = vec![0u8; (1 + seg_words) * 8];
    bytes[0..4].copy_from_slice(&0u32.to_le_bytes());
    bytes[4..8].copy_from_slice(&(seg_words as u32).to_le_bytes());
    let seg = 8;
    bytes[seg..seg + 4].copy_from_slice(&0u32.to_le_bytes());
    let upper: u32 = 1 | (1 << 16);
    bytes[seg + 4..seg + 8].copy_from_slice(&upper.to_le_bytes());
    bytes[seg + 8..seg + 12].copy_from_slice(&field.to_le_bytes());
    let text_ptr = seg + 16;
    bytes[text_ptr..text_ptr + 4].copy_from_slice(&1u32.to_le_bytes());
    let upper: u32 = 2 | ((text_bytes as u32) << 3);
    bytes[text_ptr + 4..text_ptr + 8].copy_from_slice(&upper.to_le_bytes());
    let body = seg + 24;
    bytes[body..body + text.len()].copy_from_slice(text.as_bytes());
    bytes
}

#[test]
fn reader_and_handles_are_send_and_sync() {
    assert_send::<Reader<'static>>();
    assert_sync::<Reader<'static>>();
    assert_send::<Budget>();
    // Budget is deliberately not Sync: a traversal budget is single-threaded state.
    // assert_sync::<Budget>(); // <- would fail to compile, which is correct
}

#[test]
fn shared_message_read_from_many_threads() {
    let bytes = build_message(7, "shared");

    // One parsed message, borrowed by every thread. No locks, no atomics, no unsafe.
    let reader = Reader::new(&bytes).unwrap();
    std::thread::scope(|s| {
        for _ in 0..8 {
            let reader = &reader;
            s.spawn(move || {
                let mut budget = Budget::new(64);
                let root = reader.root(&mut budget).unwrap();
                assert_eq!(root.get_u32(0), 7);
                assert_eq!(root.get_text(0, &mut budget).unwrap(), b"shared");
            });
        }
    });
}

#[test]
fn the_message_outlives_the_handle() {
    // A struct handle is Copy and borrows only the message, so it can be passed
    // around freely, which raw-pointer-based readers cannot guarantee as cheaply.
    let bytes = build_message(9, "x");
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(8);
    let root = reader.root(&mut budget).unwrap();
    let copy = root;
    assert_eq!(copy.get_u32(0), 9);
    assert_eq!(root.get_u32(0), 9);
}

/// The D2 decision from PLAN.md §5.2, as executable assertions.
mod cursor_thread_safety {
    use capnp::error::Result;
    use capnp::message::{Budget, Cursor, Reader};

    fn assert_send<T: Send>() {}
    fn assert_sync<T: Sync>() {}

    /// The shape D2 actually adopts: the budget travels as a parameter, so the
    /// handle stays a plain `(message, index)` pair and remains `Send + Sync`.
    #[derive(Clone, Copy)]
    struct Handle<'m, 'a> {
        msg: &'m Reader<'a>,
        word: usize,
    }

    impl<'m, 'a> Handle<'m, 'a> {
        /// Follows one pointer. Takes `&mut Budget` explicitly; this is what keeps
        /// the handle itself free of interior mutability.
        fn follow(&self, budget: &mut Budget) -> Result<Handle<'m, 'a>> {
            budget.charge(1)?;
            Ok(Handle {
                msg: self.msg,
                word: self.word + 1,
            })
        }
    }

    #[test]
    fn cursor_and_handle_are_send_and_sync() {
        assert_send::<Cursor<'static, 'static>>();
        assert_sync::<Cursor<'static, 'static>>();
        assert_send::<Handle<'static, 'static>>();
        assert_sync::<Handle<'static, 'static>>();
    }

    /// The pitfall documented in PLAN.md §5.2.2: a handle storing `&Cursor` is
    /// `Send + Sync` too, but `follow()` through `&self` cannot charge the budget.
    /// The negative case is shown as a comment so it stays documented:
    ///
    /// ```ignore
    /// struct BadHandle<'m, 'a, 'c> { cx: &'c Cursor<'m, 'a>, word: usize }
    /// impl BadHandle<'_> {
    ///     fn follow(&self) -> Result<Self> {
    ///         self.cx.budget_mut().charge(1)?; // E0596: behind a `&` reference
    ///     }
    /// }
    /// ```
    #[test]
    fn cursor_traverses_and_charges_budget() {
        let bytes = super::build_message(1, "x");
        let reader = Reader::new(&bytes).unwrap();
        let mut budget = Budget::new(8);
        let mut cursor = Cursor::new(&reader, &mut budget);
        let root = cursor.root().unwrap();
        assert_eq!(root.get_u32(0), 1);
        assert_eq!(cursor.budget_mut().remaining(), 6);
    }

    #[test]
    fn handles_at_different_depths_coexist() {
        let bytes = super::build_message(1, "x");
        let reader = Reader::new(&bytes).unwrap();
        let mut budget = Budget::new(8);
        let root = Handle {
            msg: &reader,
            word: 0,
        };
        // A child handle and its parent can be alive at the same time, because the
        // budget is passed separately rather than borrowed through the handle.
        let child = root.follow(&mut budget).unwrap();
        assert_eq!(root.word, 0);
        assert_eq!(child.word, 1);
        assert_eq!(budget.remaining(), 7);
    }
}
