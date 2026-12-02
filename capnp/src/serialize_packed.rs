//! The packed stream encoding.
//!
//! Packed encoding trades CPU for size: words that are mostly zero compress well. Each
//! group of 8 bytes is preceded by a tag byte whose bits say which of those bytes are
//! present; absent bytes are zero on decode. A tag of `0x00` introduces a run of
//! all-zero words, and `0xff` a run of uncompressed words.
//!
//! Everything here operates on `&[u8]` slices and owned buffers, so it is safe by
//! construction. The decode tables are `const`-built the same way upstream builds
//! them, which keeps the algorithm identical while the memory model differs.
//!
//! Reference: <https://capnproto.org/encoding.html#packing>

use alloc::vec;
use alloc::vec::Vec;

use crate::error::{Error, Result};

use crate::wire::BYTES_PER_WORD;

/// Bytes in a packed tag.
const TAG_BYTES: usize = 1;

/// A tag of zero introduces an all-zero word run.
const TAG_ZERO_RUN: u8 = 0x00;

/// A tag of all ones introduces an uncompressed word run.
const TAG_UNCOMPRESSED_RUN: u8 = 0xff;

/// How one half of an 8-bit tag expands four output bytes.
#[derive(Clone, Copy)]
struct UnpackHalf {
    /// Left-shifts (in bits) that move each output byte pair into position.
    shifts: [u8; 2],
    /// Packed input bytes this half consumes.
    packed_len: u8,
    /// Byte mask with `0xff` at each present output byte.
    present_bytes: u32,
}

impl UnpackHalf {
    /// Expands `packed` into four output bytes, per the tag this half describes.
    #[inline]
    fn unpack(self, packed: u64) -> u64 {
        let low_pair = (packed << self.shifts[0]) & 0x0000_ffff;
        let high_pair = (packed << self.shifts[1]) & 0xffff_0000;
        (low_pair | high_pair) & u64::from(self.present_bytes)
    }
}

/// Expansion table for the 16 possible 4-bit tags.
///
/// Each 8-bit tag splits into two halves that both index this table.
static UNPACK_HALVES: [UnpackHalf; 16] = {
    let mut halves = [UnpackHalf {
        shifts: [0; 2],
        packed_len: 0,
        present_bytes: 0,
    }; 16];
    let mut tag = 0;
    while tag < halves.len() {
        let entry = &mut halves[tag];
        let mut out_idx = 0u8;
        while out_idx < 4 {
            if tag & (1 << out_idx) != 0 {
                // This byte is present. Its position in the packed input is
                // `entry.packed_len`; shifting left by the byte-distance puts it at
                // `out_idx`.
                entry.shifts[(out_idx / 2) as usize] = 8 * (out_idx - entry.packed_len);
                entry.present_bytes |= 0xff << (out_idx * 8);
                entry.packed_len += 1;
            }
            out_idx += 1;
        }
        tag += 1;
    }
    halves
};

/// Packed payload byte count for every 8-bit tag (`tag.count_ones()`).
static PACKED_LENGTHS: [u8; 256] = {
    let mut lengths = [0; 256];
    let mut tag = 0;
    while tag < lengths.len() {
        lengths[tag] = tag.count_ones().to_le_bytes()[0];
        tag += 1;
    }
    lengths
};

/// Expands one tag block: 8 output bytes from at most 8 packed bytes.
///
/// `input` must hold the tag followed by its payload. Returns the 8 unpacked bytes and
/// how many input bytes were consumed (tag included).
fn unpack_block(tag: u8, input: &[u8]) -> Option<([u8; BYTES_PER_WORD], usize)> {
    let payload_len = usize::from(PACKED_LENGTHS[usize::from(tag)]);
    let payload = input.get(TAG_BYTES..TAG_BYTES + payload_len)?;

    // Read up to 8 payload bytes as one little-endian word; missing bytes stay zero.
    let mut packed_bytes = [0u8; 8];
    packed_bytes[..payload_len].copy_from_slice(payload);
    let packed = u64::from_le_bytes(packed_bytes);

    let low = &UNPACK_HALVES[usize::from(tag & 0x0f)];
    let high = &UNPACK_HALVES[usize::from(tag >> 4)];
    let lower = low.unpack(packed);
    // The upper half's payload starts right after the lower half's, so the word is
    // shifted by however many bytes the lower half consumed -- not by a fixed 32 bits.
    // A tag like 0x10 has an empty lower half, so its single payload byte must be read
    // from byte 0, which a fixed shift would miss entirely.
    let upper = high.unpack(packed >> (8 * low.packed_len));
    let block = lower | (upper << 32);
    Some((block.to_le_bytes(), TAG_BYTES + payload_len))
}

/// Packs one 8-byte word into (tag, payload).
///
/// The tag says which bytes of the word are nonzero; the payload holds them in order.
fn pack_word(word: [u8; BYTES_PER_WORD]) -> (u8, [u8; BYTES_PER_WORD]) {
    let mut tag = 0u8;
    let mut payload = [0u8; BYTES_PER_WORD];
    let mut len = 0usize;
    for (i, byte) in word.iter().enumerate() {
        if *byte != 0 {
            tag |= 1 << i;
            payload[len] = *byte;
            len += 1;
        }
    }
    (tag, payload)
}

/// Reads a packed message into an owned buffer.
///
/// The whole stream is decoded first, then the segment table is read from the result.
/// Decoding incrementally and stopping at the table's declared size sounds tidier but
/// couples two concerns and is easy to get wrong; unpacking is cheap, and a decoded
/// message is validated anyway once the [`crate::message::Reader`] parses it.
///
/// # Errors
/// - [`Error::Truncated`] when the packed stream ends mid-block.
/// - [`Error::LimitExceeded`] when the decoded message exceeds `word_limit`.
pub fn read_message_bytes(input: &[u8], word_limit: usize) -> Result<Vec<u8>> {
    let mut out: Vec<u8> = Vec::with_capacity(input.len() * 8);
    let mut cursor = 0usize;

    while cursor < input.len() {
        let tag = input[cursor];
        cursor += 1;

        match tag {
            TAG_ZERO_RUN => {
                // A zero run is just a tag and a count of *additional* words.
                let extra = *input.get(cursor).ok_or(Error::Truncated)? as usize;
                cursor += 1;
                let bytes = (extra + 1) * BYTES_PER_WORD;
                if out.len() + bytes > word_limit.saturating_mul(BYTES_PER_WORD) {
                    return Err(Error::LimitExceeded);
                }
                out.resize(out.len() + bytes, 0);
            }
            TAG_UNCOMPRESSED_RUN => {
                // An uncompressed run carries its first word inline, then the count of
                // additional words that follow. Reading the count first would consume
                // the first payload byte as a length.
                let first = input
                    .get(cursor..cursor + BYTES_PER_WORD)
                    .ok_or(Error::Truncated)?;
                cursor += BYTES_PER_WORD;
                let extra = *input.get(cursor).ok_or(Error::Truncated)? as usize;
                cursor += 1;
                let bytes = (extra + 1) * BYTES_PER_WORD;
                if out.len() + bytes > word_limit.saturating_mul(BYTES_PER_WORD) {
                    return Err(Error::LimitExceeded);
                }
                out.extend_from_slice(first);
                if extra > 0 {
                    let end = cursor
                        .checked_add(extra * BYTES_PER_WORD)
                        .ok_or(Error::Truncated)?;
                    let rest = input.get(cursor..end).ok_or(Error::Truncated)?;
                    out.extend_from_slice(rest);
                    cursor = end;
                }
            }
            _ => {
                let (block, consumed) =
                    unpack_block(tag, &input[cursor - 1..]).ok_or(Error::Truncated)?;
                if out.len() + BYTES_PER_WORD > word_limit.saturating_mul(BYTES_PER_WORD) {
                    return Err(Error::LimitExceeded);
                }
                out.extend_from_slice(&block);
                cursor += consumed - 1;
            }
        }
    }

    // The stream may over-decode past the message (a writer emits whole words), so the
    // decoded buffer is trimmed to the size the segment table declares.
    match total_from_table(&out) {
        Some(total_bytes) => {
            if out.len() < total_bytes {
                return Err(Error::Truncated);
            }
            out.truncate(total_bytes);
        }
        None => return Err(Error::Truncated),
    }
    Ok(out)
}

/// Total serialized size in **bytes** (segment table included), or `None` while the
/// table is still incomplete.
///
/// The segment table precedes the bodies, so its own bytes must be added to the segment
/// sizes; returning only the body total would trim the message short by one or more
/// words.
fn total_from_table(decoded: &[u8]) -> Option<usize> {
    let first: [u8; BYTES_PER_WORD] = decoded.get(0..BYTES_PER_WORD)?.try_into().ok()?;
    let segment_count =
        u32::from_le_bytes(first[0..4].try_into().unwrap()).wrapping_add(1) as usize;
    if segment_count == 0 || segment_count >= 512 {
        return None;
    }
    let table_bytes = (BYTES_PER_WORD + (segment_count - 1) * 4).next_multiple_of(BYTES_PER_WORD);
    if decoded.len() < table_bytes {
        return None;
    }

    let mut body_words = u64::from(u32::from_le_bytes(first[4..8].try_into().unwrap()));
    for i in 0..segment_count - 1 {
        let start = BYTES_PER_WORD + i * 4;
        let raw = decoded.get(start..start + 4)?;
        body_words = body_words.checked_add(u64::from(u32::from_le_bytes(raw.try_into().ok()?)))?;
    }

    let body_bytes = usize::try_from(body_words)
        .ok()?
        .checked_mul(BYTES_PER_WORD)?;
    table_bytes.checked_add(body_bytes)
}

/// One packed block, decoded.
///
/// Streaming reads need to decode as bytes arrive rather than re-unpacking the whole
/// buffer on every chunk, which is quadratic. This is the incremental unit: a caller
/// feeds packed bytes, gets decoded words back, and asks the message's own segment
/// table whether it now has the whole message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// Decoded bytes: one word for a tagged block, a whole run for a run tag.
    pub words: Vec<u8>,
    /// How many packed bytes this block consumed from its input.
    pub packed_len: usize,
}

/// Decodes one packed block starting at `input[0]`.
///
/// Returns `None` when the input does not yet hold a complete block; the caller should
/// read more and retry from the same position. The block is never split across calls,
/// so a caller that keeps its input buffer can make progress exactly once per arrival.
#[must_use]
pub fn unpack_next(input: &[u8]) -> Option<Block> {
    let tag = *input.first()?;
    match tag {
        TAG_ZERO_RUN => {
            // Tag followed by the count of additional zero words.
            let extra = *input.get(1)? as usize;
            Some(Block {
                words: vec![0u8; (extra + 1) * BYTES_PER_WORD],
                packed_len: 2,
            })
        }
        TAG_UNCOMPRESSED_RUN => {
            // Tag, one inline word, then the count of additional words that follow.
            let first = input.get(1..1 + BYTES_PER_WORD)?;
            let extra = *input.get(1 + BYTES_PER_WORD)? as usize;
            let body_end = 1 + BYTES_PER_WORD + 1 + extra * BYTES_PER_WORD;
            let body = input.get(1 + BYTES_PER_WORD + 1..body_end)?;
            let mut words = Vec::with_capacity((extra + 1) * BYTES_PER_WORD);
            words.extend_from_slice(first);
            words.extend_from_slice(body);
            Some(Block {
                words,
                packed_len: body_end,
            })
        }
        _ => {
            let (block, consumed) = unpack_block(tag, input)?;
            Some(Block {
                words: block.to_vec(),
                packed_len: consumed,
            })
        }
    }
}

/// The byte length of the message whose segment table starts `decoded`.
///
/// Public so a streaming reader can decide when it has enough bytes, without
/// re-parsing the whole message on every chunk.
#[must_use]
pub fn message_size_from_table(decoded: &[u8]) -> Option<usize> {
    total_from_table(decoded)
}

/// Packs a serialized message.
///
/// The segment table and each segment body are packed **separately**, mirroring how the
/// writer emits them: a zero/full-word run may not span a segment boundary, and upstream
/// rejects such a stream with `PackedInputDidNotEndCleanlyOnASegmentBoundary`.
///
/// Both directions interoperate with upstream: streams packed here are readable by
/// upstream's reader, and streams packed by upstream are readable here. That was not
/// true until the run layout was corrected — a `0xff` run carries its first word
/// inline before the count, while a `0x00` run carries only the count.
///
/// Packs one word into a self-contained block, appending to `out`.
///
/// A streaming writer needs this rather than [`write_message_bytes`]: words arrive one
/// at a time, and a whole-buffer packer would have to hold the entire message.
///
/// ## Why not just `pack_word`
/// `pack_word` maps an all-nonzero word to tag `0xff`, but `0xff` in a stream means
/// "an uncompressed run starts here" and must be followed by the run's count. Emitting
/// the bare tag would make a reader look for a count that is not there. So an
/// all-nonzero word is emitted as a one-word run — the tag, the word, and a zero count —
/// which is what `write_message_bytes` does for the same case.
pub fn pack_one_word(word: [u8; BYTES_PER_WORD], out: &mut Vec<u8>) {
    if word.iter().all(|b| *b != 0) {
        // `0xff` introduces a run: first word inline, then the count of additional words.
        out.push(TAG_UNCOMPRESSED_RUN);
        out.extend_from_slice(&word);
        out.push(0);
        return;
    }
    let (tag, payload) = pack_word(word);
    if tag == TAG_ZERO_RUN {
        out.push(TAG_ZERO_RUN);
        out.push(0);
        return;
    }
    let len = usize::from(PACKED_LENGTHS[usize::from(tag)]);
    out.push(tag);
    out.extend_from_slice(&payload[..len]);
}

/// Packs a serialized message into the packed stream format.
///
/// The segment table and each segment body are packed **separately**, mirroring how the
/// writer emits them: a zero/full-word run may not span a segment boundary, and upstream
/// rejects such a stream with `PackedInputDidNotEndCleanlyOnASegmentBoundary`.
///
/// Both directions interoperate with upstream: streams packed here are readable by
/// upstream's reader, and streams packed by upstream are readable here. That was not
/// true until the run layout was corrected — a `0xff` run carries its first word inline
/// before the count, while a `0x00` run carries only the count.
#[must_use]
pub fn write_message_bytes(unpacked: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(unpacked.len());
    // Not a message this function can parse: pack the bytes as a single word run so the
    // output stays decodable by a lenient reader.
    let Some(table_bytes) = table_size(unpacked) else {
        return pack_words(unpacked);
    };

    // The table, then each segment body, packed independently.
    out.extend(pack_words(&unpacked[..table_bytes]));

    let mut cursor = table_bytes;
    let segment_sizes = segment_sizes(unpacked);
    for words in segment_sizes {
        let bytes = words * BYTES_PER_WORD;
        let end = cursor + bytes;
        if end > unpacked.len() {
            break;
        }
        out.extend(pack_words(&unpacked[cursor..end]));
        cursor = end;
    }
    out
}

/// Packs a word-aligned byte run.
///
/// The input must be a whole number of words; a trailing partial word would make the
/// block structure ambiguous.
fn pack_words(unpacked: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(unpacked.len());
    let mut i = 0usize;

    while i + BYTES_PER_WORD <= unpacked.len() {
        let word: [u8; BYTES_PER_WORD] = unpacked[i..i + BYTES_PER_WORD]
            .try_into()
            .expect("slice of the requested length");

        if word == [0u8; BYTES_PER_WORD] {
            let mut count = 1usize;
            while count < 256 && i + (count + 1) * BYTES_PER_WORD <= unpacked.len() {
                let next = &unpacked[i + count * BYTES_PER_WORD..i + (count + 1) * BYTES_PER_WORD];
                if next != [0u8; BYTES_PER_WORD] {
                    break;
                }
                count += 1;
            }
            out.push(TAG_ZERO_RUN);
            out.push(u8::try_from(count - 1).expect("count <= 256"));
            i += count * BYTES_PER_WORD;
            continue;
        }

        if word.iter().all(|b| *b != 0) {
            // `0xff` runs carry their first word inline, *then* the count of additional
            // words. A zero run has no such inline word.
            let mut extra = 0usize;
            let mut end = i + BYTES_PER_WORD;
            while extra < 255 && end + BYTES_PER_WORD <= unpacked.len() {
                let next = &unpacked[end..end + BYTES_PER_WORD];
                if next.contains(&0) {
                    break;
                }
                extra += 1;
                end += BYTES_PER_WORD;
            }
            out.push(TAG_UNCOMPRESSED_RUN);
            out.extend_from_slice(&unpacked[i..i + BYTES_PER_WORD]);
            out.push(u8::try_from(extra).expect("extra <= 255"));
            if extra > 0 {
                out.extend_from_slice(&unpacked[i + BYTES_PER_WORD..end]);
            }
            i = end;
            continue;
        }

        let (tag, payload) = pack_word(word);
        let payload_len = usize::from(PACKED_LENGTHS[usize::from(tag)]);
        out.push(tag);
        out.extend_from_slice(&payload[..payload_len]);
        i += BYTES_PER_WORD;
    }

    out
}

/// Byte size of the segment table.
fn table_size(unpacked: &[u8]) -> Option<usize> {
    let first: [u8; BYTES_PER_WORD] = unpacked.get(0..BYTES_PER_WORD)?.try_into().ok()?;
    let segment_count =
        u32::from_le_bytes(first[0..4].try_into().unwrap()).wrapping_add(1) as usize;
    if segment_count == 0 || segment_count >= 512 {
        return None;
    }
    Some((BYTES_PER_WORD + (segment_count - 1) * 4).next_multiple_of(BYTES_PER_WORD))
}

/// Word count of each segment, as declared by the table.
fn segment_sizes(unpacked: &[u8]) -> Vec<usize> {
    let Some(first) = unpacked.get(0..BYTES_PER_WORD) else {
        return Vec::new();
    };
    let segment_count =
        u32::from_le_bytes(first[0..4].try_into().unwrap()).wrapping_add(1) as usize;
    let mut sizes = Vec::with_capacity(segment_count);
    sizes.push(u32::from_le_bytes(first[4..8].try_into().unwrap()) as usize);
    for i in 0..segment_count.saturating_sub(1) {
        let start = BYTES_PER_WORD + i * 4;
        let Some(raw) = unpacked.get(start..start + 4) else {
            break;
        };
        sizes.push(u32::from_le_bytes(raw.try_into().unwrap()) as usize);
    }
    sizes
}

/// A packed message written by the C++ implementation, for cross-checks.
///
/// These 27 bytes are `capnp convert binary:packed` output for
/// `Value { id = 7, count = 12345, name = "packed-test" }`. Tests in this crate and in
/// `capnp-futures` use them as the fixed point: a decoder that agrees with its own
/// encoder can still be wrong, and bytes from another implementation are what settles it.
///
/// The unpacked form is [`REFERENCE_UNPACKED`], which is `capnp convert packed:binary`
/// output for the same input.
pub const REFERENCE_PACKED: [u8; 27] = [
    0x10, 0x06, 0x50, 0x02, 0x01, 0x01, 0x07, 0x03, 0x39, 0x30, 0x11, 0x01, 0x62, 0xff, 0x70, 0x61,
    0x63, 0x6b, 0x65, 0x64, 0x2d, 0x74, 0x00, 0x07, 0x65, 0x73, 0x74,
];

/// The unpacked form of [`REFERENCE_PACKED`], as the C++ implementation decodes it.
///
/// 56 bytes: a one-segment table declaring six words, then the `Value` body. Having both
/// forms in one place is the point — a test that checks either direction can use them
/// without restating the bytes.
pub const REFERENCE_UNPACKED: [u8; 56] = [
    0x00, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01, 0x00,
    0x07, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x39, 0x30, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x62, 0x00, 0x00, 0x00, 0x70, 0x61, 0x63, 0x6b, 0x65, 0x64, 0x2d, 0x74,
    0x65, 0x73, 0x74, 0x00, 0x00, 0x00, 0x00, 0x00,
];

/// Packs an unpacked message into the packed stream format.
///
/// # Errors-free
/// This cannot fail: a byte run that is not a parseable message is packed as a single
/// word run, which a lenient reader still decodes.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpack_table_is_consistent() {
        // Tag 0 must produce eight zero bytes and consume only itself.
        let (block, consumed) = unpack_block(0x00, &[0x00]).unwrap();
        assert_eq!(block, [0u8; 8]);
        assert_eq!(consumed, 1);

        // Tag 0xff must reproduce the eight payload bytes verbatim.
        let payload = [11u8, 22, 33, 44, 55, 66, 77, 88];
        let tagged: Vec<u8> = core::iter::once(0xff).chain(payload).collect();
        let (block, consumed) = unpack_block(0xff, &tagged).unwrap();
        assert_eq!(block, payload);
        assert_eq!(consumed, 9);
    }

    /// A valid single-segment message of `body_words` words: table word plus zeros.
    fn message(body_words: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; (1 + body_words) * BYTES_PER_WORD];
        bytes[4..8].copy_from_slice(&u32::try_from(body_words).unwrap().to_le_bytes());
        bytes
    }

    #[test]
    fn pack_then_unpack_is_identity() {
        let mut unpacked = message(4);
        // Give the body words distinct, partly-zero content so every tag path runs.
        unpacked[8..16].copy_from_slice(&[0; 8]);
        unpacked[16..24].copy_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0]);
        unpacked[24..32].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        unpacked[32..40].copy_from_slice(&[0, 0, 0, 0, 0, 0, 0, 9]);

        let packed = write_message_bytes(&unpacked);
        let back = read_message_bytes(&packed, usize::MAX).unwrap();
        assert_eq!(back, unpacked, "packed round-trip preserves bytes");
    }

    #[test]
    fn zero_words_compress() {
        // 100 zero body words: a single zero-run covers all 101 words.
        let unpacked = message(100);
        let packed = write_message_bytes(&unpacked);
        // The table word is nonzero, so it packs to a tag plus one byte; the 100 zero
        // body words then collapse to a single tag and run length.
        assert!(
            packed.len() <= 6,
            "100 zero words should compress to a few bytes, got {}: {packed:?}",
            packed.len()
        );
        let back = read_message_bytes(&packed, usize::MAX).unwrap();
        assert_eq!(back, unpacked);
    }

    #[test]
    fn full_words_use_uncompressed_run() {
        // Four body words with no zero bytes. The table word itself is left untouched:
        // overwriting it would corrupt the segment count.
        let mut unpacked = message(4);
        for i in 1..=4 {
            unpacked[i * BYTES_PER_WORD..(i + 1) * BYTES_PER_WORD].copy_from_slice(&[0xaa; 8]);
        }
        let packed = write_message_bytes(&unpacked);
        // The four identical words are emitted as one uncompressed run.
        // An uncompressed run is tag, the inline first word, then the count of
        // additional words (three more here).
        assert!(
            packed
                .windows(10)
                .any(|w| w[0] == TAG_UNCOMPRESSED_RUN && w[1..9] == [0xaa; 8] && w[9] == 3),
            "expected a four-word uncompressed run: {packed:?}"
        );
        let back = read_message_bytes(&packed, usize::MAX).unwrap();
        assert_eq!(back, unpacked);
    }

    #[test]
    fn truncated_input_is_an_error() {
        assert_eq!(
            read_message_bytes(&[], usize::MAX).unwrap_err(),
            Error::Truncated
        );
        // A tag claiming eight bytes with only two present.
        let err = read_message_bytes(&[0xff, 1, 2], usize::MAX).unwrap_err();
        assert_eq!(err, Error::Truncated);
    }
}
