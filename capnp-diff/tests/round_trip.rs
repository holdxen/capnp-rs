//! Differential tests: identical writes must produce identical bytes, and each
//! implementation must read what the other wrote.

use capnp_diff::fill;

fn everything_round_trips(depth: u32) {
    for (seed, sample) in fill::samples(200, depth) {
        let fork = fill::fork_bytes(&sample);
        let upstream = fill::upstream_bytes(&sample);
        assert_eq!(fork, upstream, "seed {seed}: serialized bytes differ");

        // Both implementations read the shared bytes back into the same values.
        let fork_message =
            capnp_rs::serialize::read_message(fork.as_slice(), Default::default()).unwrap();
        let read_by_fork = fill::read_fork(fork_message.get_root().unwrap());

        let upstream_message =
            capnp_upstream::serialize::read_message(upstream.as_slice(), Default::default())
                .unwrap();
        let read_by_upstream = fill::read_upstream(upstream_message.get_root().unwrap());

        // `void_list_len` and lists are compared through the samples; the `group` fields
        // live in the same struct, so they come along.
        assert_eq!(
            read_by_fork, sample,
            "seed {seed}: fork did not read its own bytes"
        );
        assert_eq!(
            read_by_upstream, sample,
            "seed {seed}: upstream did not read the shared bytes"
        );

        // And canonical forms agree, including the multiple-segment layouts the
        // samples produce.
        let fork_canonical = fork_message.canonicalize().unwrap();
        let upstream_canonical = upstream_message.canonicalize().unwrap();
        assert_eq!(
            fork_canonical.as_flattened(),
            capnp_upstream::Word::words_to_bytes(&upstream_canonical),
            "seed {seed}: canonical forms differ"
        );
    }
}

#[test]
fn everything_round_trips_flat() {
    everything_round_trips(0);
}

#[test]
fn everything_round_trips_nested() {
    everything_round_trips(2);
}

#[test]
fn reading_canonical_form_of_each_other() {
    for (seed, sample) in fill::samples(50, 1) {
        let fork = fill::fork_bytes(&sample);
        let upstream = fill::upstream_bytes(&sample);

        // Canonicalize with one implementation, then read with the other.
        let fork_message =
            capnp_rs::serialize::read_message(fork.as_slice(), Default::default()).unwrap();
        let canonical = fork_message.canonicalize().unwrap();
        let canonical_segments: &[&[u8]] = &[canonical.as_flattened()];
        let upstream_message = capnp_upstream::message::Reader::new(
            capnp_upstream::message::SegmentArray::new(canonical_segments),
            Default::default(),
        );
        assert_eq!(
            fill::read_upstream(upstream_message.get_root().unwrap()),
            sample,
            "seed {seed}: upstream could not read the fork's canonical form"
        );

        let upstream_message =
            capnp_upstream::serialize::read_message(upstream.as_slice(), Default::default())
                .unwrap();
        let canonical = upstream_message.canonicalize().unwrap();
        let canonical_bytes = capnp_upstream::Word::words_to_bytes(&canonical);
        let fork_segments: &[&[u8]] = &[canonical_bytes];
        let fork_message = capnp_rs::message::Reader::new(
            capnp_rs::message::SegmentArray::new(fork_segments),
            Default::default(),
        );
        assert_eq!(
            fill::read_fork(fork_message.get_root().unwrap()),
            sample,
            "seed {seed}: the fork could not read upstream's canonical form"
        );
    }
}
