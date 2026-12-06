//! Differential tests over arbitrary bytes: both implementations must agree on
//! whether a message parses, and on what it contains when it does.

use capnp_diff::fork::diff_capnp as fork;
use capnp_diff::upstream::diff_capnp as upstream;

struct Random {
    state: u64,
}

impl Random {
    fn next(&mut self) -> u64 {
        self.state = self
            .state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.state ^ (self.state >> 29)
    }

    fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next() as u8).collect()
    }

    /// A plausible segment table followed by random segment contents, so that the
    /// readers get past the table and into the pointer-decoding code.
    fn message(&mut self) -> Vec<u8> {
        let segment_count = 1 + (self.next() % 3) as usize;
        let mut bytes = Vec::new();
        // The count field holds one less than the number of segments.
        bytes.extend_from_slice(&((segment_count - 1) as u32).to_le_bytes());
        let mut lengths = Vec::new();
        for _ in 0..segment_count {
            let words = (self.next() % 32) as u32;
            lengths.push(words);
            bytes.extend_from_slice(&words.to_le_bytes());
        }
        if segment_count % 2 == 1 {
            bytes.extend_from_slice(&0u32.to_le_bytes());
        }
        for words in lengths {
            bytes.extend_from_slice(&self.bytes(words as usize * 8));
        }
        bytes
    }
}

#[test]
fn arbitrary_messages_parse_the_same() {
    let mut random = Random { state: 0x1234_5678 };
    for case in 0..500 {
        let bytes = random.message();
        let fork_result = capnp_rs::serialize::read_message(bytes.as_slice(), Default::default());
        let upstream_result =
            capnp_upstream::serialize::read_message(bytes.as_slice(), Default::default());
        assert_eq!(
            fork_result.is_ok(),
            upstream_result.is_ok(),
            "case {case}: parse results differ ({} vs {})",
            fork_result.is_ok(),
            upstream_result.is_ok()
        );
        let (Ok(fork_message), Ok(upstream_message)) = (fork_result, upstream_result) else {
            continue;
        };

        let fork_size = fork_message.get_root::<fork::everything::Reader>();
        let upstream_size = upstream_message.get_root::<upstream::everything::Reader>();
        assert_eq!(
            fork_size.is_ok(),
            upstream_size.is_ok(),
            "case {case}: root reads differ"
        );

        let fork_canonical = fork_message.canonicalize();
        let upstream_canonical = upstream_message.canonicalize();
        assert_eq!(
            fork_canonical.is_ok(),
            upstream_canonical.is_ok(),
            "case {case}: canonicalization results differ"
        );
        if let (Ok(fork_canonical), Ok(upstream_canonical)) = (fork_canonical, upstream_canonical) {
            assert_eq!(
                fork_canonical.as_flattened(),
                capnp_upstream::Word::words_to_bytes(&upstream_canonical),
                "case {case}: canonical forms differ"
            );
        }
    }
}
