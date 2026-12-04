//! Round-trip tests: build a message with the write side, then read it back with the
//! read side. This is the property that matters most — the two halves were developed
//! independently, and only a real round-trip proves they agree on the wire format.

use capnp::error::Error;
use capnp::message::{Budget, Builder, Reader};
use capnp::wire::Pointer;

mod support;

/// Builds a message with the builder API:
///
/// ```text
/// struct Root {
///   id      @0 :UInt32
///   count   @1 :UInt64
///   name    @2 :Text
///   child   @3 :Child      (struct: 1 data word)
/// }
/// ```
fn build_sample() -> Vec<u8> {
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(2, 3).unwrap();

    root.set_u32(builder.arena_mut(), 0, 0xdead_beef).unwrap();
    root.set_u64(builder.arena_mut(), 1, 0x0102_0304_0506_0708)
        .unwrap();
    root.set_text(builder.arena_mut(), 0, "Alice").unwrap();

    let child = root.init_struct(builder.arena_mut(), 1, 1, 0).unwrap();
    child.set_u64(builder.arena_mut(), 0, 0xabad_1dea).unwrap();

    builder.to_bytes().unwrap()
}

#[test]
fn write_then_read_scalars_and_text() {
    let bytes = build_sample();
    let reader = Reader::new(&bytes).expect("segment table parses");
    let mut budget = Budget::new(1024);
    let root = reader.root(&mut budget).expect("root resolves");

    assert_eq!(root.data_size_words(), 2);
    assert_eq!(root.pointer_count(), 3);
    assert_eq!(root.get_u32(0), 0xdead_beef);
    assert_eq!(root.get_u64(1), 0x0102_0304_0506_0708);
    assert_eq!(root.get_text(0, &mut budget).unwrap(), b"Alice");
}

#[test]
fn write_then_read_nested_struct() {
    let bytes = build_sample();
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(1024);
    let root = reader.root(&mut budget).unwrap();

    let child = root.get_struct(1, &mut budget).unwrap();
    assert_eq!(child.data_size_words(), 1);
    assert_eq!(child.get_u64(0), 0xabad_1dea);
}

#[test]
fn serialized_message_is_canonical_shaped() {
    let bytes = build_sample();
    let reader = Reader::new(&bytes).unwrap();
    // A freshly built message uses a single segment.
    assert_eq!(reader.segment_count(), 1);
    // It is NOT canonical: the arena grows segments in chunks, so the tail of the
    // segment holds zero words that canonical form forbids. That is expected — a
    // builder produces a valid message, not a minimal one. Canonicalization is a
    // separate operation (upstream's `set_root_canonical`), not yet implemented here.
    assert!(!reader.is_canonical().unwrap());
}

#[test]
fn written_bytes_match_the_documented_wire_layout() {
    // A minimal message: root struct with one u32 field, no pointers.
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(1, 0).unwrap();
    root.set_u32(builder.arena_mut(), 0, 7).unwrap();
    let bytes = builder.to_bytes().unwrap();

    // Segment table: 1 word (count-1 = 0, seg size = 2 words).
    assert_eq!(bytes.len(), 3 * 8, "table word + 2 segment words");
    assert_eq!(&bytes[0..4], &0u32.to_le_bytes());
    assert_eq!(&bytes[4..8], &2u32.to_le_bytes());

    // Word 1 (first segment word): root struct pointer, offset 0, 1 data word.
    let root_ptr = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
    let p = Pointer::decode(root_ptr);
    assert_eq!(p.kind(), capnp::wire::Kind::Struct);
    assert_eq!(p.struct_data_words(), 1);
    assert_eq!(p.struct_pointer_count(), 0);

    // Word 2: the data word, holding 7 in its low 32 bits.
    let data = u64::from_le_bytes(bytes[16..24].try_into().unwrap());
    assert_eq!(data & 0xffff_ffff, 7);
}

#[test]
fn read_back_agrees_with_a_handbuilt_message() {
    // Build the same logical message by hand and with the builder, then compare.
    // Hand-built: root struct (1 data word), data = 7.
    let hand: Vec<u8> = {
        let words = [support::struct_ptr(0, 1, 0), 7];
        support::one_segment(&words)
    };

    let built = {
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(1, 0).unwrap();
        root.set_u32(builder.arena_mut(), 0, 7).unwrap();
        builder.to_bytes().unwrap()
    };

    let reader_a = Reader::new(&hand).unwrap();
    let reader_b = Reader::new(&built).unwrap();
    let mut ba = Budget::new(16);
    let mut bb = Budget::new(16);
    let ra = reader_a.root(&mut ba).unwrap();
    let rb = reader_b.root(&mut bb).unwrap();
    assert_eq!(ra.get_u32(0), rb.get_u32(0));
    assert_eq!(ra.data_size_words(), rb.data_size_words());
}

#[test]
fn builder_owns_arena_and_is_send() {
    fn assert_send<T: Send>() {}
    // The owning builder is Send: it is plain `Vec` state with no interior mutability.
    assert_send::<Builder>();
    // It is deliberately NOT Sync, and handles are neither: writing needs
    // exclusive access. See PLAN.md section 8.2.
}

#[test]
fn empty_message_fails_to_serialize() {
    let builder = Builder::new_default();
    assert_eq!(
        builder.to_bytes().unwrap_err(),
        Error::BuildFailed("message has no segments")
    );
}

#[test]
fn out_of_range_field_write_is_rejected() {
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(1, 0).unwrap();
    // A 1-word data section holds two u32 fields.
    assert!(root.set_u32(builder.arena_mut(), 2, 1).is_err());
}

#[test]
fn uninitialized_pointer_reads_as_null() {
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(0, 2).unwrap();
    // Slot 0 written, slot 1 left untouched.
    root.set_text(builder.arena_mut(), 0, "hi").unwrap();
    let bytes = builder.to_bytes().unwrap();

    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(64);
    let r = reader.root(&mut budget).unwrap();
    assert_eq!(r.get_text(0, &mut budget).unwrap(), b"hi");
    assert!(!r.is_pointer_non_null(1), "untouched slot stays null");
}

#[test]
fn struct_list_roundtrip() {
    // Root: 0 data words, 1 pointer. The pointer holds a 3-element struct list where
    // each element has 1 data word.
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(0, 1).unwrap();
    let list = root
        .init_struct_list(builder.arena_mut(), 0, 3, 1, 0)
        .unwrap();
    assert_eq!(list.element_count, 3);
    assert_eq!(list.struct_data_bits, 64);

    for (i, expected) in [11u64, 22, 33].into_iter().enumerate() {
        let element = root.get_struct_element(list, i).unwrap();
        element.set_u64(builder.arena_mut(), 0, expected).unwrap();
    }

    let bytes = builder.to_bytes().unwrap();
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(256);
    let r = reader.root(&mut budget).unwrap();

    let read_back = r.get_struct_list(0, &mut budget).unwrap();
    assert_eq!(
        read_back.element_count, 3,
        "element count must survive the tag round trip"
    );
    assert_eq!(read_back.struct_data_bits, 64);

    for (i, expected) in [11u64, 22, 33].into_iter().enumerate() {
        let element = r.get_struct_from_list(read_back, i, &mut budget).unwrap();
        assert_eq!(element.get_u64(0), expected);
    }
}

#[test]
fn struct_list_elements_have_distinct_storage() {
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(0, 1).unwrap();
    let list = root
        .init_struct_list(builder.arena_mut(), 0, 2, 2, 0)
        .unwrap();

    let a = root.get_struct_element(list, 0).unwrap();
    let b = root.get_struct_element(list, 1).unwrap();
    assert_ne!(a.word_index(), b.word_index());
    assert_eq!(
        b.word_index() - a.word_index(),
        2,
        "stride is two words for two-word elements"
    );

    a.set_u64(builder.arena_mut(), 0, 1).unwrap();
    b.set_u64(builder.arena_mut(), 0, 2).unwrap();
    // Writing one element must not disturb the other.
    a.set_u64(builder.arena_mut(), 1, 10).unwrap();
    assert_eq!(a.get_u64(builder.arena_mut(), 0).unwrap(), 1);
    assert_eq!(a.get_u64(builder.arena_mut(), 1).unwrap(), 10);
    assert_eq!(b.get_u64(builder.arena_mut(), 0).unwrap(), 2);
    assert_eq!(
        b.get_u64(builder.arena_mut(), 1).unwrap(),
        0,
        "second element's word 1 untouched"
    );
}

#[test]
fn primitive_list_roundtrip() {
    use capnp::wire::{ElementSize, PrimitiveListReader};

    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(0, 1).unwrap();
    let list = root
        .init_list(builder.arena_mut(), 0, ElementSize::TwoBytes, 3)
        .unwrap();
    assert_eq!(list.element_count, 3);

    // Write three u16 codes through the arena-backed list body.
    let element_bytes = [1u8, 0, 2, 0, 3, 0];
    builder
        .arena_mut()
        .write_bytes_at(0, list.word_index * 8, &element_bytes)
        .unwrap();

    let bytes = builder.to_bytes().unwrap();
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(64);
    let r = reader.root(&mut budget).unwrap();
    let read_back = r.get_primitive_list(0, &mut budget).unwrap();
    assert_eq!(read_back.element_count, 3);

    let typed: PrimitiveListReader<'_, '_, u16> =
        PrimitiveListReader::new(read_back, &reader).unwrap();
    assert_eq!(typed.get(0), 1);
    assert_eq!(typed.get(1), 2);
    assert_eq!(typed.get(2), 3);
}

#[test]
fn canonicalize_produces_a_smaller_canonical_message() {
    use capnp::message::canonical::canonicalize;

    let built = build_sample();
    let reader = Reader::new(&built).unwrap();
    assert!(
        !reader.is_canonical().unwrap(),
        "a freshly built message has reserved-but-unused tail words"
    );

    let canonical = canonicalize(&reader).unwrap();
    let canonical_reader = Reader::new(&canonical).unwrap();
    assert!(
        canonical_reader.is_canonical().unwrap(),
        "the rebuilt message must be canonical"
    );

    // The canonical form is never larger, and here strictly smaller because the
    // original carried unused capacity.
    assert!(canonical.len() <= built.len());

    // Every field survives the rebuild.
    let mut budget = Budget::new(256);
    let r = canonical_reader.root(&mut budget).unwrap();
    let original = Reader::new(&built).unwrap();
    let mut original_budget = Budget::new(256);
    let o = original.root(&mut original_budget).unwrap();

    assert_eq!(o.get_u32(0), r.get_u32(0));
    assert_eq!(o.get_u64(1), r.get_u64(1));
    assert_eq!(
        o.get_text(0, &mut original_budget).unwrap(),
        r.get_text(0, &mut budget).unwrap()
    );

    let o_child = o.get_struct(1, &mut original_budget).unwrap();
    let r_child = r.get_struct(1, &mut budget).unwrap();
    assert_eq!(o_child.get_u64(0), r_child.get_u64(0));
}

#[test]
fn canonicalize_is_idempotent() {
    use capnp::message::canonical::canonicalize;

    let built = build_sample();
    let reader = Reader::new(&built).unwrap();
    let once = canonicalize(&reader).unwrap();
    let reader_once = Reader::new(&once).unwrap();
    let twice = canonicalize(&reader_once).unwrap();
    // Rebuilding a canonical message must reproduce it byte for byte.
    assert_eq!(once, twice);
}

#[test]
fn canonicalize_null_root() {
    use capnp::message::canonical::canonicalize;

    let mut builder = Builder::new_default();
    builder.init_root_struct(0, 0).unwrap();
    let bytes = builder.to_bytes().unwrap();

    let reader = Reader::new(&bytes).unwrap();
    let canonical = canonicalize(&reader).unwrap();
    let canonical_reader = Reader::new(&canonical).unwrap();
    assert!(canonical_reader.is_canonical().unwrap());
}

#[test]
fn single_segment_allocator_serves_one_segment_then_fails() {
    use capnp::message::{ScratchSpaceAllocator, SingleSegmentAllocator};

    let allocator = SingleSegmentAllocator::with_words(16);
    let mut builder = Builder::new(allocator);
    builder.init_root_struct(1, 0).unwrap();
    let bytes = builder.to_bytes().unwrap();
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(16);
    let r = reader.root(&mut budget).unwrap();
    assert_eq!(r.data_size_words(), 1);

    // A scratch allocator with a big enough buffer behaves the same for one segment.
    let mut builder = Builder::new(ScratchSpaceAllocator::with_words(16));
    builder.init_root_struct(1, 0).unwrap();
    let bytes = builder.to_bytes().unwrap();
    assert_eq!(Reader::new(&bytes).unwrap().segment_count(), 1);
}

/// Uncompressed runs carry their first word inline, before their count.
///
/// This is the layout that made upstream reject our streams with
/// `PackedInputDidNotEndCleanlyOnASegmentBoundary` until it was corrected: reading the
/// count first consumes the first payload byte as a length. The expected bytes here are
/// spelled out explicitly so a regression is visible, not merely "different from before".
#[test]
fn packed_uncompressed_run_layout_is_canonical() {
    use capnp::serialize_packed;

    // Two words: a table word with a nonzero size, then one body word of all 0xaa.
    let mut unpacked = vec![0u8; 2 * 8];
    unpacked[4..8].copy_from_slice(&1u32.to_le_bytes()); // seg 0: one word
    unpacked[8..16].copy_from_slice(&[0xaa; 8]);

    let packed = serialize_packed::write_message_bytes(&unpacked);
    // [table: tag 0x10 + byte 1] [body: tag 0xff + 8 inline bytes + count 0]
    assert_eq!(packed[0], 0x10, "table packs to a partial-word tag");
    assert_eq!(packed[1], 1, "the only nonzero table byte is the size");
    assert_eq!(packed[2], 0xff, "a full word starts an uncompressed run");
    assert_eq!(
        &packed[3..11],
        &[0xaa; 8],
        "its word is inline, before the count"
    );
    assert_eq!(packed[11], 0, "no additional words follow");

    let back = serialize_packed::read_message_bytes(&packed, usize::MAX).unwrap();
    assert_eq!(back, unpacked);
}

/// A zero run has no inline word: tag then count only.
#[test]
fn packed_zero_run_layout_is_canonical() {
    use capnp::serialize_packed;

    // Table word plus four zero body words.
    let mut unpacked = vec![0u8; 5 * 8];
    unpacked[4..8].copy_from_slice(&4u32.to_le_bytes());

    let packed = serialize_packed::write_message_bytes(&unpacked);
    // The zero body words collapse to one tag and one count (4 words -> extra = 3).
    assert!(
        packed.windows(2).any(|w| w[0] == 0x00 && w[1] == 3),
        "expected a four-word zero run: {packed:?}"
    );

    let back = serialize_packed::read_message_bytes(&packed, usize::MAX).unwrap();
    assert_eq!(back, unpacked);
}

/// A capability pointer round-trips as a table index, and canonicalization refuses
/// it rather than producing bytes that merely look canonical.
///
/// The runtime knows nothing about capability tables: a pointer holds only an index.
/// Canonical form, by contrast, is a message-independent byte image, and the same
/// index names different objects on different connections -- so there is no canonical
/// form to produce. This test pins both halves of that contract, since the RPC layer
/// relies on the read path and must never attempt to canonicalize a capability.
#[test]
fn capability_pointer_roundtrips_and_is_not_canonicalizable() {
    use capnp::message::canonical::canonicalize;

    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(0, 2).unwrap();
    root.set_capability(builder.arena_mut(), 0, 5).unwrap();
    root.set_capability(builder.arena_mut(), 1, 0).unwrap();
    let bytes = builder.to_bytes().unwrap();

    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(64);
    let root = reader.root(&mut budget).unwrap();
    assert_eq!(root.get_capability(0).unwrap(), 5);
    assert_eq!(root.get_capability(1).unwrap(), 0, "index 0 is preserved");

    assert_eq!(
        canonicalize(&reader).unwrap_err(),
        Error::CapabilityHasNoCanonicalForm,
        "a capability index has no connection-independent byte image"
    );
}

/// A pointer slot holding a struct where a capability is expected is malformed, not
/// silently read as index 0: the RPC layer must be able to tell the difference.
#[test]
fn non_capability_pointer_is_rejected() {
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(0, 1).unwrap();
    root.init_struct(builder.arena_mut(), 0, 1, 0).unwrap();
    let bytes = builder.to_bytes().unwrap();

    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(64);
    let root = reader.root(&mut budget).unwrap();
    assert_eq!(root.get_capability(0).unwrap_err(), Error::NotACapability);
}

/// An absent pointer slot reads as capability index 0 rather than an error.
#[test]
fn absent_capability_reads_as_index_zero() {
    let mut builder = Builder::new_default();
    builder.init_root_struct(0, 0).unwrap();
    let bytes = builder.to_bytes().unwrap();

    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(64);
    let root = reader.root(&mut budget).unwrap();
    assert_eq!(root.get_capability(3).unwrap(), 0, "no slot at all");
}

/// Packed bytes produced by the C++ implementation, unpacked back to the same message.
///
/// A round trip through this crate's own writer and reader cannot catch a shared
/// misconception: if the encoder and decoder agree on a wrong tag layout, every test
/// still passes. These bytes came from `capnp convert binary:packed`, so the layout is
/// not one this crate chose.
///
/// The message is a `Value { id @0 :UInt32; count @1 :UInt64; name @2 :Text }` with
/// `id = 7`, `count = 12345`, `name = "packed-test"`. The packed form has two things
/// worth checking: a zero-run tag that spans the segment table, and a partial-word tag
/// for the text's trailing bytes.
#[test]
fn unpacks_bytes_written_by_the_cpp_implementation() {
    use capnp::serialize_packed;

    let unpacked =
        serialize_packed::read_message_bytes(&serialize_packed::REFERENCE_PACKED, 1 << 20)
            .expect("the foreign packed bytes unpack");
    assert_eq!(
        unpacked,
        serialize_packed::REFERENCE_UNPACKED,
        "unpacking must reproduce the message byte for byte"
    );

    // And packing it again must produce the reference implementation's bytes. A
    // different-but-equivalent packing would unpack the same, so this is the check that
    // the encoder agrees on tag choice rather than merely being readable.
    assert_eq!(
        serialize_packed::write_message_bytes(&serialize_packed::REFERENCE_UNPACKED),
        serialize_packed::REFERENCE_PACKED,
        "packing must choose the same tags the reference implementation does"
    );
}

/// The tag word of an inline-composite list, asserted bit by bit.
///
/// Every other struct-list test writes and reads through the same code, so a tag whose
/// two halves are swapped passes all of them: the reader would misinterpret it exactly
/// the way the writer wrote it. Only comparing the bits against the specification (and
/// against a reference implementation) catches the swap.
///
/// The specification: the tag is a struct pointer whose low half carries the *element*
/// count and whose high half carries the data-word and pointer counts. The list pointer
/// above it carries the *word* count, excluding the tag.
#[test]
fn an_inline_composite_tag_encodes_count_low_and_sizes_high() {
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(0, 1).unwrap();
    // 3 elements, each 1 data word and 1 pointer word: 6 element words + 1 tag word.
    root.init_struct_list(builder.arena_mut(), 0, 3, 1, 1)
        .unwrap();
    let bytes = builder.to_bytes().unwrap();

    // One segment word is the root pointer; the tag is the fourth word of the message
    // (segment header excluded).
    let tag_word_index = 3;
    let mut word = [0u8; 8];
    word.copy_from_slice(&bytes[tag_word_index * 8..tag_word_index * 8 + 8]);
    let tag = u64::from_le_bytes(word);

    // Low 32 bits: a struct pointer with offset 0 and element count 3.
    let lower = u32::try_from(tag & 0xffff_ffff).unwrap();
    assert_eq!(lower & 0x3, 0b0, "kind is Struct");
    assert_eq!(
        lower >> 2,
        3,
        "the high bits of the low half hold the ELEMENT count"
    );
    // High 32 bits: data words low, pointer words high.
    let upper = u32::try_from(tag >> 32).unwrap();
    assert_eq!(upper & 0xffff, 1, "data words per element");
    assert_eq!(upper >> 16, 1, "pointer words per element");
}

/// The same tag, reached through `init_struct_list_element` rather than a struct field.
///
/// Two entry points write an inline-composite tag, so a defect in the shared encoding
/// has to be caught by *both* paths' tests. The end-to-end test for nested lists is a
/// write-then-read of the same code, which cannot see a swapped tag; this one asserts
/// the bits.
#[test]
fn a_nested_list_tag_encodes_count_low_and_sizes_high() {
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(0, 1).unwrap();
    let outer = root
        .init_list(builder.arena_mut(), 0, capnp::wire::ElementSize::Pointer, 1)
        .unwrap();
    // One element, each 2 data words and 1 pointer word: 3 element words + 1 tag word.
    root.init_struct_list_element(builder.arena_mut(), outer, 0, 1, 2, 1)
        .unwrap();
    let bytes = builder.to_bytes().unwrap();

    // Word layout: header is w0, root pointer w1, the outer list body w2, then the tag.
    let tag_word_index = 4;
    let mut word = [0u8; 8];
    word.copy_from_slice(&bytes[tag_word_index * 8..tag_word_index * 8 + 8]);
    let tag = u64::from_le_bytes(word);

    let lower = u32::try_from(tag & 0xffff_ffff).unwrap();
    assert_eq!(lower & 0x3, 0b0, "kind is Struct");
    assert_eq!(
        lower >> 2,
        1,
        "the low half's high bits hold the ELEMENT count, not the data-word count"
    );
    let upper = u32::try_from(tag >> 32).unwrap();
    assert_eq!(upper & 0xffff, 2, "data words per element");
    assert_eq!(upper >> 16, 1, "pointer words per element");
}

#[test]
fn the_build_helper_writes_and_serializes_in_one_call() {
    let bytes = capnp::message::MessageBuilder::build(|message| {
        let root = message.init_root_struct(1, 1)?;
        root.set_u32(message, 0, 0xabcd)?;
        root.set_text(message, 0, "hello")?;
        Ok(())
    })
    .unwrap();

    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(1024);
    let root = reader.root(&mut budget).unwrap();
    assert_eq!(root.get_u32(0), 0xabcd);
    assert_eq!(root.get_text(0, &mut budget).unwrap(), b"hello");
}
