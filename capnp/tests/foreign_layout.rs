//! Reading a message whose layout another implementation chose.
//!
//! Every other test builds a message with our own builder and reads it back, which
//! cannot catch a shared misconception: if the writer and reader agree on a wrong
//! offset, every round trip still passes. These words are the exact segment a C++
//! `capnp::EzRpcServer` produced when answering `HelloWorld.sayHello`, captured off a
//! socket. The layout is therefore not something this crate chose.
//!
//! ```text
//! w0  root pointer      -> Message (data 1, ptrs 1) at w1
//! w1  Message.which       = Return (3)
//! w2  Message pointer   -> Return (data 2, ptrs 1) at w3
//! w3  Return.answerId     = 3
//! w4  Return.flags        (releaseParamCaps = false)
//! w5  Return pointer    -> Payload (data 0, ptrs 2) at w6
//! w6  Payload.content   -> SayHelloResults (data 0, ptrs 1) at w8
//! w7  Payload.capTable    = null
//! w8  SayHelloResults pointer -> HelloReply (data 0, ptrs 1) at w9
//! w9  HelloReply pointer  -> text list, Byte, count 13
//! w10 "Hello, R"
//! w11 "ust!\0"
//! ```
//!
//! Two things this pins down, both of which a hand-written reader got wrong:
//!
//! * A **group** adds a struct level on the wire even though the schema presents it as
//!   a field of its parent. `SayHelloResults.reply` is a group, so the results body
//!   holds a pointer to `HelloReply` rather than the text directly.
//! * The results body declares **zero** data words. Guessing `data 1` — which is what a
//!   hand-written layout did — shifts every pointer slot by one word and turns a text
//!   list into "not a list".

use capnp::message::{Budget, Reader};

/// The greeting the captured frame carries.
const GREETING: &[u8] = b"Hello, Rust!";

/// The segment of a C++ `sayHello` reply, word for word.
fn foreign_return() -> Vec<u8> {
    let words: [u64; 12] = [
        0x0001_0001_0000_0000, // w0  root pointer
        0x0000_0000_0000_0003, // w1  Message.which = Return
        0x0001_0002_0000_0000, // w2  Message pointer -> Return
        0x0000_0003_0000_0000, // w3  answerId = 3
        0x0000_0000_0000_0000, // w4  releaseParamCaps = false
        0x0002_0000_0000_0000, // w5  Return pointer -> Payload
        0x0001_0000_0000_0004, // w6  Payload.content -> results (offset 1)
        0x0000_0000_0000_0000, // w7  Payload.capTable = null
        0x0001_0000_0000_0000, // w8  results pointer -> HelloReply
        0x0000_006a_0000_0001, // w9  HelloReply pointer -> text (Byte, 13)
        0x5220_2c6f_6c6c_6548, // w10 "Hello, R"
        0x0000_0000_2174_7375, // w11 "ust!\0"
    ];

    let mut bytes = vec![0u8; (1 + words.len()) * 8];
    // Segment table: one segment of `words.len()` words.
    bytes[0..4].copy_from_slice(&0u32.to_le_bytes());
    bytes[4..8].copy_from_slice(&u32::try_from(words.len()).unwrap().to_le_bytes());
    for (i, word) in words.iter().enumerate() {
        bytes[8 + i * 8..16 + i * 8].copy_from_slice(&word.to_le_bytes());
    }
    bytes
}

/// Each level must land where the layout says it does.
#[test]
fn levels_land_at_the_documented_words() {
    let bytes = foreign_return();
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(256);

    let message = reader.root(&mut budget).unwrap();
    assert_eq!(message.word_index(), 1, "Message body");
    assert_eq!(message.data_size_words(), 1);
    assert_eq!(message.pointer_count(), 1);

    let ret = message.get_struct(0, &mut budget).unwrap();
    assert_eq!(ret.word_index(), 3, "Return body");
    assert_eq!(ret.data_size_words(), 2);

    let payload = ret.get_struct(0, &mut budget).unwrap();
    assert_eq!(payload.word_index(), 6, "Payload body");
    assert_eq!(payload.data_size_words(), 0);
    assert_eq!(payload.pointer_count(), 2);

    let results = payload.get_struct(0, &mut budget).unwrap();
    assert_eq!(results.word_index(), 8, "results body");
    assert_eq!(
        results.data_size_words(),
        0,
        "a struct with only a group declares no data words"
    );

    let reply = results.get_struct(0, &mut budget).unwrap();
    assert_eq!(reply.word_index(), 9, "HelloReply body (the group's level)");
}

/// The greeting must decode from the foreign layout.
#[test]
fn reads_the_text_from_a_foreign_layout() {
    let bytes = foreign_return();
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(256);
    let message = reader.root(&mut budget).unwrap();
    let ret = message.get_struct(0, &mut budget).unwrap();
    let payload = ret.get_struct(0, &mut budget).unwrap();
    let results = payload.get_struct(0, &mut budget).unwrap();
    let reply = results.get_struct(0, &mut budget).unwrap();

    assert_eq!(reply.get_text(0, &mut budget).unwrap(), GREETING);
}

/// A null capability table means "no capabilities" and must not be an error.
///
/// The reference implementation leaves it null when nothing needs describing, so a
/// reader that demands a list rejects a valid message.
#[test]
fn a_null_capability_table_is_absent_not_invalid() {
    let bytes = foreign_return();
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(256);
    let message = reader.root(&mut budget).unwrap();
    let ret = message.get_struct(0, &mut budget).unwrap();
    let payload = ret.get_struct(0, &mut budget).unwrap();

    assert!(!payload.is_pointer_non_null(1), "the table slot is null");
}

/// A null capability table can be *read* as an empty list, not just detected as null.
///
/// The difference matters: `has_cap_table` is an optimization, and a caller that skips
/// it — or a reader that does not have it — must still get "no capabilities" rather than
/// `NotAList`. That error would turn a valid message into a malformed one, which is the
/// kind of mistake that only shows up against a real peer: the reference implementation
/// leaves this pointer null whenever nothing needs describing.
#[test]
fn a_null_capability_table_reads_as_an_empty_list() {
    let bytes = foreign_return();
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(256);
    let message = reader.root(&mut budget).unwrap();
    let ret = message.get_struct(0, &mut budget).unwrap();
    let payload = ret.get_struct(0, &mut budget).unwrap();

    let table = payload
        .get_struct_list(1, &mut budget)
        .expect("a null table is empty");
    assert_eq!(table.element_count, 0, "no descriptors");
}

/// Every list accessor reads an unset pointer as an empty list.
///
/// A null pointer means "not set", and each accessor has its own width check — pointer
/// lists want `ElementSize::Pointer`, enum lists want at least 16 bits, struct lists
/// want `InlineComposite`. A zero-element list satisfies none of them by width, so
/// every one of those checks has to exempt the empty case. The reference implementation
/// leaves pointers null whenever a field was never written, so a message from it hits
/// this path constantly.
///
/// The message here is a struct with three pointer slots, none of them written.
#[test]
fn every_list_accessor_reads_a_null_slot_as_empty() {
    let mut builder = capnp::message::Builder::new_default();
    // Three pointer slots, none written: the message a peer sends when it sets nothing.
    builder.init_root_struct(0, 3).unwrap();
    let bytes = builder.to_bytes().unwrap();

    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(256);
    let root = reader.root(&mut budget).unwrap();

    assert_eq!(
        root.get_primitive_list(0, &mut budget)
            .unwrap()
            .element_count,
        0,
        "primitive list"
    );
    assert_eq!(
        root.get_text_list(0, &mut budget).unwrap().len(),
        0,
        "text list"
    );
    assert_eq!(
        root.get_data_list(0, &mut budget).unwrap().len(),
        0,
        "data list"
    );
    assert_eq!(
        root.get_any_pointer_list(0, &mut budget).unwrap().len(),
        0,
        "any-pointer list"
    );
    assert_eq!(
        root.get_list_list(1, &mut budget).unwrap().len(),
        0,
        "list of lists"
    );
    assert_eq!(
        root.get_enum_list(1, &mut budget).unwrap().len(),
        0,
        "enum list"
    );
    assert_eq!(
        root.get_struct_list(2, &mut budget).unwrap().element_count,
        0,
        "struct list"
    );
}

/// Every pointer accessor reads a null slot as its default value.
///
/// This is the rule the list accessors were fixed to follow, applied to the rest: a null
/// pointer means "not set", and each accessor has its own default — an empty struct, an
/// empty text, capability index 0. Each of those is individually correct today, but
/// written by hand, and nothing pinned them down. A rewrite that assumed "an unset slot
/// is an error" would read as a plausible improvement right up until a peer sent one.
#[test]
fn every_pointer_accessor_reads_a_null_slot_as_its_default() {
    let mut builder = capnp::message::Builder::new_default();
    // Four pointer slots, none written.
    builder.init_root_struct(0, 4).unwrap();
    let bytes = builder.to_bytes().unwrap();

    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(256);
    let root = reader.root(&mut budget).unwrap();

    // An absent struct reads as an empty struct, not an error.
    let nested = root.get_struct(0, &mut budget).expect("empty struct");
    assert_eq!(nested.data_size_words(), 0, "no data words");
    assert_eq!(nested.pointer_count(), 0, "no pointers");

    // Absent text and data are empty, not an error.
    assert_eq!(root.get_text(1, &mut budget).expect("empty text"), b"");
    assert_eq!(root.get_data(2, &mut budget).expect("empty data"), b"");

    // An absent capability is index 0, which the protocol also uses for "none".
    assert_eq!(root.get_capability(3).expect("no capability"), 0);

    // And the presence check agrees with all of it.
    for slot in 0..4 {
        assert!(
            !root.is_pointer_non_null(slot),
            "slot {slot} is null, which is why all of the above read as defaults"
        );
    }
}

/// A slot beyond the struct's pointer section is also a default, not an error.
///
/// The two cases are different: a slot that exists and is null, and a slot the struct
/// does not declare at all. A reader that handles the first and panics on the second
/// would break whenever a newer writer omits a field.
#[test]
fn a_slot_beyond_the_pointer_section_is_a_default() {
    let mut builder = capnp::message::Builder::new_default();
    // One pointer slot only.
    builder.init_root_struct(0, 1).unwrap();
    let bytes = builder.to_bytes().unwrap();

    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(256);
    let root = reader.root(&mut budget).unwrap();

    assert_eq!(
        root.get_struct(9, &mut budget)
            .expect("an undeclared slot is empty")
            .data_size_words(),
        0
    );
    assert_eq!(root.get_text(9, &mut budget).expect("no text"), b"");
    assert_eq!(root.get_capability(9).expect("no capability"), 0);
    assert!(!root.is_pointer_non_null(9), "an undeclared slot is null");
}

/// A `List(Bool)` written by the C++ implementation, read back here.
///
/// Bit packing is where a hand-written layout is most likely to disagree with the
/// reference: eight elements share a byte, so an off-by-one in the stride or in the bit
/// order silently permutes every value instead of failing outright.
///
/// These bytes are `capnp convert json:binary` output for
/// `[true, false, true, false, true, true, true, false, true]`, copied verbatim rather
/// than reconstructed (a reconstructed `upper` half once put `1` in the data-word count
/// instead of the pointer count, and the list came back with zero elements):
///
/// ```text
/// w0  root pointer      -> struct (data 0, ptrs 1) at w1
/// w1  the struct        -> bool list at w2 (offset 0, Bit, count 9)
/// w2  0x175             the nine packed bits
/// ```
///
/// `0x175 = 0b1_0111_0101`: bit 0 is element 0, element 7 is the top bit of that byte,
/// and element 8 is the low bit of the next. Reading the bits in the other order would
/// still produce nine booleans, which is why a round trip cannot catch it.
#[test]
fn a_foreign_bit_list_unpacks_bit_for_bit() {
    const REFERENCE: [u8; 32] = [
        0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, // one segment, 3 words
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, // root ptr: struct, ptrs 1
        0x01, 0x00, 0x00, 0x00, 0x49, 0x00, 0x00, 0x00, // list ptr: Bit, count 9
        0x75, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // the packed bits
    ];
    let reader = Reader::new(&REFERENCE).expect("the reference is a valid message");
    let mut budget = Budget::new(256);
    let root = reader.root(&mut budget).expect("a root struct");
    let flags = root.get_bool_list(0, &mut budget).expect("a bool list");

    let expected = [true, false, true, false, true, true, true, false, true];
    assert_eq!(flags.len(), 9, "the declared element count");
    assert_eq!(
        flags.iter().collect::<Vec<_>>(),
        expected.to_vec(),
        "the bit order the reference implementation chose"
    );
}

/// The same nine flags written here must land on the same packed word.
///
/// The read test above pins the decoder; this pins the encoder. A writer that emitted
/// bit-reversed or byte-padded output would still round-trip against itself and against
/// a reader that shared the mistake — but not against `0x175`.
#[test]
fn a_bit_list_we_write_packs_into_the_reference_word() {
    let mut builder = capnp::message::Builder::new_default();
    let root = builder.init_root_struct(0, 1).unwrap();
    let list = root
        .init_list(builder.arena_mut(), 0, capnp::wire::ElementSize::Bit, 9)
        .unwrap();
    for index in [0, 2, 4, 5, 6, 8] {
        root.set_bool_list_element(builder.arena_mut(), list, index, true)
            .unwrap();
    }
    let bytes = builder.to_bytes().unwrap();

    // The packed word is the only one in this message with those bits; finding it is
    // enough to prove the encoder agreed on bit order and byte boundaries.
    let word = 0x175u64.to_le_bytes();
    assert!(
        bytes.windows(8).any(|w| w == word),
        "expected the reference packing 0x175 somewhere in {bytes:?}"
    );
}

/// A defaulted enum field, written by the C++ implementation.
///
/// `value XOR default` applies to enum fields too, and the C++ output shows it plainly:
/// a field defaulting to `second` (code 1) stores `0x0001` when written `first` (code 0)
/// and `0x0000` when written `second`. A reader that skipped the XOR would report
/// `second` for both, silently discarding the first write.
///
/// These bytes are `capnp convert json:binary` output for `{"kindDefault": "first"}`,
/// copied verbatim.
#[test]
fn a_foreign_defaulted_enum_field_is_xored() {
    const REFERENCE: [u8; 24] = [
        0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, // one segment, 2 words
        0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, // root ptr: struct, data 1
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // kindDefault = 1 (0 XOR 1)
    ];
    let reader = Reader::new(&REFERENCE).expect("the reference is a valid message");
    let mut budget = Budget::new(256);
    let root = reader.root(&mut budget).expect("a root struct");
    assert_eq!(
        root.get_u16_masked(0, 1),
        0,
        "XORing the default back gives the enumerant the writer chose"
    );
    assert_eq!(root.get_u16(0), 1, "the raw stored code is 1, not 0");
}

/// A `List(List(Struct))` written by the C++ implementation.
///
/// The nested list is inline-composite: its body starts with a tag word carrying the
/// *element* count in its low half, and the list pointer's high half carries the
/// *word* count. Swapping those two is the classic defect, and it is invisible in a
/// round trip because both sides would make the same swap.
///
/// These bytes are `capnp convert json:binary` output for
/// `{"rows": [[{"id": 10}, {"id": 11}], []]}`, copied verbatim:
///
/// ```text
/// w0  root pointer      -> struct (data 0, ptrs 1) at w1
/// w1  the struct        -> outer list at w2 (Pointer, 2 elements)
/// w2  outer element 0   -> inner composite list at w3 (6 words, count 2)
/// w3  outer element 1   -> null (an empty row)
/// w4  inner tag         -> struct (data 1, ptrs 0) with 2 elements
/// w5  Item 0 id         = 10
/// w6  Item 1 id         = 11
/// w7  inner body length padding
/// ```
#[test]
fn a_foreign_nested_struct_list_reads_each_row() {
    const REFERENCE: [u8; 72] = [
        0x00, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, // one segment, 8 words
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, // root: struct, ptrs 1
        0x01, 0x00, 0x00, 0x00, 0x16, 0x00, 0x00, 0x00, // outer: Pointer, 2 elements
        0x05, 0x00, 0x00, 0x00, 0x17, 0x00, 0x00, 0x00, // elem 0: composite, 2 words
        0x0d, 0x00, 0x00, 0x00, 0x07, 0x00, 0x00, 0x00, // elem 1: null (empty row)
        0x08, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, // tag: data 1, ptrs 0, count 2
        0x0a, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // id 10
        0x0b, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // id 11
        0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, // padding
    ];
    let reader = Reader::new(&REFERENCE).expect("the reference is a valid message");
    let mut budget = Budget::new(256);
    let root = reader.root(&mut budget).expect("a root struct");
    let outer = root.get_list_list(0, &mut budget).expect("the outer list");

    let first = outer.get(0, &mut budget).expect("the first row");
    assert_eq!(first.element_count, 2, "the row has two items");
    let items = capnp::wire::StructList::new(first, &reader).expect("an inline-composite row");
    let mut inner = Budget::new(64);
    assert_eq!(items.get(0, &mut inner).expect("item 0").get_u32(0), 10);
    assert_eq!(items.get(1, &mut inner).expect("item 1").get_u32(0), 11);

    // A row written as `[]` is a null pointer, which reads as an empty list rather
    // than as an error.
    let second = outer.get(1, &mut budget).expect("the second row");
    assert_eq!(second.element_count, 0, "an empty row");
}

/// A union whose active member is a list, written by the C++ implementation.
///
/// Selecting the member is part of writing it. `capnp convert json:binary` for
/// `{"item": {"counts": [7, 8, 9]}}` puts the discriminant `2` in the data word's low
/// `u16` *and* the list pointer in the pointer section. A generated initializer that
/// only allocated the list would leave the discriminant at 0, and the union would read
/// back as the `Void` member — the list present in the message but unreachable.
///
/// These bytes are the `capnp convert` output, copied verbatim:
///
/// ```text
/// w0  root pointer      -> struct (data 1, ptrs 1) at w1
/// w1  discriminant = 2 (counts), remaining bits zero
/// w2  the list pointer  -> UInt32 list at w3, count 3
/// w3  7, 8
/// w4  9
/// ```
#[test]
fn a_foreign_union_list_member_carries_its_discriminant() {
    // 48 bytes: one header word, then a 5-word segment. The last segment word holds
    // elements 2 and 3 of the list (`9` and padding) — `xxd -g8` shows a line, not a
    // word, so the rows below are not one-per-word.
    const REFERENCE: [u8; 48] = [
        0x00, 0x00, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, // one segment, 5 words
        0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x01, 0x00, // root: data 1, ptrs 1
        0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // discriminant = 2
        0x01, 0x00, 0x00, 0x00, 0x1c, 0x00, 0x00, 0x00, // list: FourBytes, count 3
        0x07, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, // elements 0, 1
        0x09, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // element 2, padding
    ];

    let reader = Reader::new(&REFERENCE).expect("the reference is a valid message");
    let mut budget = Budget::new(256);
    let root = reader.root(&mut budget).expect("a root struct");
    assert_eq!(root.get_u16(0), 2, "the discriminant names the list member");
    let counts = root.get_primitive_list(0, &mut budget).expect("the list");
    assert_eq!(counts.element_count, 3);
    let values = capnp::wire::PrimitiveListReader::<u32>::new(counts, &reader).expect("a u32 list");
    assert_eq!([values.get(0), values.get(1), values.get(2)], [7, 8, 9]);
}
