#![cfg(feature = "alloc")]

use capnp::message::{AllocationStrategy, HeapAllocator};

#[test]
fn zero_size_alloc() {
    // Configure next_size = 0 via the public builder-style API.
    let mut alloc = HeapAllocator::new()
        .first_segment_words(0)
        .allocation_strategy(AllocationStrategy::FixedSize);

    // Trigger <HeapAllocator as Allocator>::allocate_segment with minimum_size = 0.
    // This makes size = max(0, 0) = 0.
    let segment = capnp::message::Allocator::allocate_segment(&mut alloc, 0);

    assert!(segment.is_empty());
}
