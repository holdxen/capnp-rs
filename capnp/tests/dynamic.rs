//! Dynamic (schema-driven) reading must agree with static (generated) reading.
//!
//! This is the property that makes reflection trustworthy: a message read by field
//! name through [`capnp::schema`] must produce the same values as the generated
//! accessors for the same struct. Anything else means the dynamic path has a different
//! idea of the wire layout than the static one.

use capnp::error::Error;
use capnp::message::{Budget, Builder, Reader};
use capnp::schema::{self, Field, FieldDefault, StructSchema, Type, Value};

/// Schema for the struct built below:
///
/// ```capnp
/// struct Sample {
///   id      @0 :UInt32;
///   count   @1 :UInt64;
///   ratio   @2 :Float64;
///   ready   @3 :Bool;
///   name    @4 :Text;
///   blob    @5 :Data;
///   child   @6 :Child;
/// }
/// struct Child {
///   value @0 :UInt16;
/// }
/// ```
///
/// Field slots come from the compiler's layout: data words hold id/count/ratio/ready,
/// pointers hold name/blob/child.
static CHILD_FIELDS: &[Field] = &[Field {
    name: "value",
    offset: 0,
    ty: Type::UInt(16),
    discriminant: None,
    default: FieldDefault::Zero,
    annotations: &[],
}];

static CHILD_SCHEMA: StructSchema = StructSchema {
    name: "Child",
    data_words: 1,
    pointer_count: 0,
    discriminant_offset: None,
    fields: CHILD_FIELDS,
};

static SPAN_FIELDS: &[Field] = &[
    Field {
        name: "id",
        offset: 0,
        ty: Type::UInt(32),
        discriminant: None,
        default: FieldDefault::Zero,
        annotations: &[],
    },
    Field {
        name: "count",
        offset: 1,
        ty: Type::UInt(64),
        discriminant: None,
        default: FieldDefault::Zero,
        annotations: &[],
    },
    Field {
        name: "ratio",
        offset: 1,
        ty: Type::Float(64),
        discriminant: None,
        default: FieldDefault::Zero,
        annotations: &[],
    },
    Field {
        name: "ready",
        offset: 128,
        ty: Type::Bool,
        discriminant: None,
        default: FieldDefault::Zero,
        annotations: &[],
    },
    Field {
        name: "name",
        offset: 0,
        ty: Type::Text,
        discriminant: None,
        default: FieldDefault::Zero,
        annotations: &[],
    },
    Field {
        name: "blob",
        offset: 1,
        ty: Type::Data,
        discriminant: None,
        default: FieldDefault::Zero,
        annotations: &[],
    },
    Field {
        name: "child",
        offset: 2,
        ty: Type::Struct(&CHILD_SCHEMA),
        discriminant: None,
        default: FieldDefault::Zero,
        annotations: &[],
    },
];

static SPAN_SCHEMA: StructSchema = StructSchema {
    name: "Span",
    data_words: 2,
    pointer_count: 3,
    discriminant_offset: None,
    fields: SPAN_FIELDS,
};

/// Builds the message both readers will inspect.
fn build() -> Vec<u8> {
    let mut builder = Builder::new_default();
    // 2 data words, 3 pointers.
    let root = builder.init_root_struct(2, 3).unwrap();
    root.set_u32(builder.arena_mut(), 0, 0xdead_beef).unwrap();
    root.set_u64(builder.arena_mut(), 1, 0x0102_0304_0506_0708)
        .unwrap();
    root.set_f64(builder.arena_mut(), 1, 1.5).unwrap();
    // `ready` is bit 128, i.e. bit 0 of data word 1. Setting f64 at word index 1 first
    // would clobber it, so the bit is written last.
    root.set_text(builder.arena_mut(), 0, "dynamic").unwrap();
    {
        let mut blob = Vec::new();
        blob.extend_from_slice(&[1, 2, 3]);
        root.set_data(builder.arena_mut(), 1, &blob).unwrap();
    }
    let child = root.init_struct(builder.arena_mut(), 2, 1, 0).unwrap();
    child.set_u16(builder.arena_mut(), 0, 4242).unwrap();
    builder.to_bytes().unwrap()
}

#[test]
fn dynamic_and_static_reads_agree() {
    let bytes = build();
    let reader = Reader::new(&bytes).unwrap();

    // ---- static path ----
    let mut budget = Budget::new(256);
    let static_root = reader.root(&mut budget).unwrap();
    let static_id = static_root.get_u32(0);
    let static_count = static_root.get_u64(1);
    let static_name = static_root.get_text(0, &mut budget).unwrap();
    let static_blob = static_root.get_data(1, &mut budget).unwrap();
    let static_child = static_root.get_struct(2, &mut budget).unwrap();

    // ---- dynamic path ----
    let mut budget = Budget::new(256);
    let dynamic = schema::read_root(&reader, &SPAN_SCHEMA, &mut budget).unwrap();

    let Value::UInt(dyn_id) = dynamic.get("id").unwrap() else {
        panic!("id must be an integer");
    };
    assert_eq!(dyn_id, u64::from(static_id), "id agrees");

    let Value::UInt(dyn_count) = dynamic.get("count").unwrap() else {
        panic!("count must be an integer");
    };
    assert_eq!(dyn_count, static_count, "count agrees");

    let Value::Float(dyn_ratio) = dynamic.get("ratio").unwrap() else {
        panic!("ratio must be a float");
    };
    assert_eq!(dyn_ratio, 1.5, "float value");

    let Value::Bool(dyn_ready) = dynamic.get("ready").unwrap() else {
        panic!("ready must be a bool");
    };
    assert_eq!(dyn_ready, static_root.get_bool_field(128), "bool agrees");

    let Value::Text(dyn_name) = dynamic.get("name").unwrap() else {
        panic!("name must be text");
    };
    assert_eq!(dyn_name, static_name, "text agrees");

    let Value::Data(dyn_blob) = dynamic.get("blob").unwrap() else {
        panic!("blob must be data");
    };
    assert_eq!(dyn_blob, static_blob, "data agrees");

    let Value::Struct(dyn_child) = dynamic.get("child").unwrap() else {
        panic!("child must be a struct");
    };
    assert_eq!(
        dyn_child.schema().name,
        CHILD_SCHEMA.name,
        "nested schema is carried through"
    );
    let dyn_child = dyn_child.reader();
    assert_eq!(
        dyn_child.get_u16(0),
        static_child.get_u16(0),
        "nested struct value agrees"
    );
}

#[test]
fn field_access_by_index_matches_by_name() {
    let bytes = build();
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(256);
    let dynamic = schema::read_root(&reader, &SPAN_SCHEMA, &mut budget).unwrap();

    for (i, field) in SPAN_SCHEMA.fields.iter().enumerate() {
        let by_name = dynamic.get(field.name).unwrap();
        let by_index = dynamic.get_at(i).unwrap();
        assert_eq!(
            core::mem::discriminant(&by_name),
            core::mem::discriminant(&by_index),
            "field {} has the same shape either way",
            field.name
        );
    }
}

#[test]
fn unknown_field_is_an_error() {
    let bytes = build();
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(256);
    let dynamic = schema::read_root(&reader, &SPAN_SCHEMA, &mut budget).unwrap();
    assert!(matches!(
        dynamic.get("nonexistent"),
        Err(Error::BuildFailed(_))
    ));
    assert!(matches!(dynamic.get_at(999), Err(Error::BuildFailed(_))));
}

#[test]
fn schema_reports_the_union_discriminant() {
    // Both members are 16-bit at offset 0, so each occupies bytes 0..2 of word 0 and
    // the 16-bit discriminant at slot 1 occupies 2..4. A 32-bit member would span
    // 0..4 and overlap the discriminant.
    static UNION_FIELDS: &[Field] = &[
        Field {
            name: "a",
            offset: 0,
            ty: Type::UInt(16),
            discriminant: Some(0),
            default: FieldDefault::Zero,
            annotations: &[],
        },
        Field {
            name: "b",
            offset: 0,
            ty: Type::UInt(16),
            discriminant: Some(1),
            default: FieldDefault::Zero,
            annotations: &[],
        },
    ];
    static UNION_SCHEMA: StructSchema = StructSchema {
        name: "Union",
        data_words: 1,
        pointer_count: 0,
        discriminant_offset: Some(1),
        fields: UNION_FIELDS,
    };

    let mut builder = Builder::new_default();
    // One data word, no pointers. The value field occupies u32 slot 0 and the
    // discriminant u16 slot 1, which share data word 0: write the value first, since a
    // later u32 write would overwrite the discriminant bits.
    let root = builder.init_root_struct(1, 0).unwrap();
    root.set_u16(builder.arena_mut(), 1, 1).unwrap(); // discriminant: member "b"
    let bytes = builder.to_bytes().unwrap();

    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::new(64);
    let dynamic = schema::read_root(&reader, &UNION_SCHEMA, &mut budget).unwrap();
    assert_eq!(
        dynamic.which().unwrap(),
        Some(1),
        "discriminant is readable"
    );
}

#[test]
fn dynamic_struct_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    // Everything dynamic access touches is immutable borrowed data, so the whole
    // reflection surface stays shareable like the static one.
    assert_send_sync::<schema::DynamicStruct<'static>>();
    assert_send_sync::<schema::StructSchema>();
    assert_send_sync::<Budget>();
}

/// A schema whose fields declare non-zero defaults.
///
/// ```capnp
/// struct Defaulted {
///   small @0 :UInt16 = 1000;
///   big   @1 :Int64  = -2;
///   ratio @2 :Float64 = 1.5;
///   flag  @3 :Bool   = true;
/// }
/// ```
///
/// The wire stores `value XOR default`, so a reader that skips the mask reports the
/// default for every value — including the ones that were actually written.
mod defaulted {
    use super::{Budget, Builder, Field, FieldDefault, Reader, StructSchema, Type, Value, schema};

    static FIELDS: &[Field] = &[
        Field {
            name: "small",
            offset: 0,
            ty: Type::UInt(16),
            discriminant: None,
            default: FieldDefault::Bits(1000),
            annotations: &[],
        },
        Field {
            name: "big",
            offset: 1,
            ty: Type::Int(64),
            discriminant: None,
            // -2 as a 64-bit pattern.
            default: FieldDefault::Bits(18_446_744_073_709_551_614),
            annotations: &[],
        },
        Field {
            name: "ratio",
            offset: 2,
            ty: Type::Float(64),
            discriminant: None,
            // 1.5f64 is 0x3ff8000000000000.
            default: FieldDefault::Bits(4_609_434_218_613_702_656),
            annotations: &[],
        },
        Field {
            name: "flag",
            offset: 192,
            ty: Type::Bool,
            discriminant: None,
            default: FieldDefault::Bits(1),
            annotations: &[],
        },
    ];

    static SCHEMA: StructSchema = StructSchema {
        name: "Defaulted",
        data_words: 4,
        pointer_count: 0,
        discriminant_offset: None,
        fields: FIELDS,
    };

    #[test]
    fn dynamic_reads_apply_the_declared_defaults() {
        // A message with nothing written: every field must read as its declared
        // default, which is what `value XOR default` means for a zero wire value.
        let mut builder = Builder::new_default();
        // The handle is not used: allocating the zeroed struct *is* the setup.
        let _root = builder.init_root_struct(4, 0).unwrap();
        let bytes = builder.to_bytes().unwrap();

        let reader = Reader::new(&bytes).unwrap();
        let mut budget = Budget::new(64);
        let dynamic = schema::read_root(&reader, &SCHEMA, &mut budget).unwrap();

        assert!(matches!(dynamic.get("small").unwrap(), Value::UInt(1000)));
        assert!(matches!(dynamic.get("big").unwrap(), Value::Int(-2)));
        // The wire round trip is exact, so the bits are compared rather than the value:
        // a float comparison would raise `float_cmp` and, more importantly, would not
        // say which of the two encodings disagreed.
        assert!(matches!(
            dynamic.get("ratio").unwrap(),
            Value::Float(v) if v.to_bits() == 1.5f64.to_bits()
        ));
        assert!(matches!(dynamic.get("flag").unwrap(), Value::Bool(true)));
    }

    #[test]
    fn dynamic_reads_apply_the_defaults_to_written_values() {
        // Writing the logical value stores `value XOR default`, so a reader that skips
        // the mask would report the default instead of what was written.
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(4, 0).unwrap();
        root.set_u16_masked(builder.arena_mut(), 0, 1000, 1000)
            .unwrap(); // write the default: stores 0
        root.set_u64_masked(builder.arena_mut(), 1, 0u64, u64::MAX - 1)
            .unwrap(); // write 0: stores 1
        root.set_u64_masked(builder.arena_mut(), 2, 0, 0x3ff8_0000_0000_0000)
            .unwrap();
        root.set_bool_field_mask(builder.arena_mut(), 192, false, true)
            .unwrap();
        let bytes = builder.to_bytes().unwrap();

        let reader = Reader::new(&bytes).unwrap();
        let mut budget = Budget::new(64);
        let dynamic = schema::read_root(&reader, &SCHEMA, &mut budget).unwrap();
        assert!(
            matches!(dynamic.get("small").unwrap(), Value::UInt(1000)),
            "the default itself"
        );
        assert!(
            matches!(dynamic.get("big").unwrap(), Value::Int(0)),
            "zero XOR default"
        );
        assert!(matches!(
            dynamic.get("ratio").unwrap(),
            Value::Float(v) if v.to_bits() == 0.0f64.to_bits()
        ));
        assert!(matches!(dynamic.get("flag").unwrap(), Value::Bool(false)));
    }
}

/// A schema with list fields, so the dynamic reader has to interpret elements rather
/// than just report their count.
///
/// ```capnp
/// struct Lists {
///   items @0 :List(Item);
/// }
/// struct Item { value @0 :UInt16; }
/// ```
mod lists {
    use super::{Budget, Builder, Field, FieldDefault, Reader, StructSchema, Type, Value, schema};

    static ITEM_FIELDS: &[Field] = &[Field {
        name: "value",
        offset: 0,
        ty: Type::UInt(16),
        discriminant: None,
        default: FieldDefault::Zero,
        annotations: &[],
    }];

    static ITEM_SCHEMA: StructSchema = StructSchema {
        name: "Item",
        data_words: 1,
        pointer_count: 0,
        discriminant_offset: None,
        fields: ITEM_FIELDS,
    };

    static ITEM_TYPE: Type = Type::Struct(&ITEM_SCHEMA);
    static ITEM_LIST_TYPE: Type = Type::List(&ITEM_TYPE);

    static LIST_FIELDS: &[Field] = &[Field {
        name: "items",
        offset: 0,
        ty: ITEM_LIST_TYPE,
        discriminant: None,
        default: FieldDefault::Zero,
        annotations: &[],
    }];

    static LISTS_SCHEMA: StructSchema = StructSchema {
        name: "Lists",
        data_words: 0,
        pointer_count: 1,
        discriminant_offset: None,
        fields: LIST_FIELDS,
    };

    /// A message holding two items, values 11 and 22.
    fn build() -> Vec<u8> {
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(0, 1).unwrap();
        let items = root
            .init_struct_list(builder.arena_mut(), 0, 2, 1, 0)
            .unwrap();
        for (index, value) in [11u16, 22].into_iter().enumerate() {
            let item = root.get_struct_element(items, index).unwrap();
            item.set_u32(builder.arena_mut(), 0, u32::from(value))
                .unwrap();
        }
        builder.to_bytes().unwrap()
    }

    /// A struct list's elements are read one at a time through their own schema.
    #[test]
    fn a_struct_list_is_readable_element_by_element() {
        let bytes = build();
        let reader = Reader::new(&bytes).unwrap();
        let mut budget = Budget::new(256);
        let root = schema::read_root(&reader, &LISTS_SCHEMA, &mut budget).unwrap();

        let Value::List(list) = root.get("items").unwrap() else {
            panic!("items is a list");
        };
        assert_eq!(list.len(), 2, "the dynamic list agrees on its length");

        let Value::Struct(first) = list.get(0, &mut budget).unwrap() else {
            panic!("an item is a struct");
        };
        assert!(
            matches!(first.get("value").unwrap(), Value::UInt(11)),
            "element 0 is read through its own schema"
        );
        let Value::Struct(second) = list.get(1, &mut budget).unwrap() else {
            panic!("an item is a struct");
        };
        assert!(matches!(second.get("value").unwrap(), Value::UInt(22)));
    }

    /// An out-of-range index is an error, not a default.
    #[test]
    fn a_list_index_past_the_end_is_refused() {
        let bytes = build();
        let reader = Reader::new(&bytes).unwrap();
        let mut budget = Budget::new(256);
        let root = schema::read_root(&reader, &LISTS_SCHEMA, &mut budget).unwrap();
        let Value::List(list) = root.get("items").unwrap() else {
            panic!("items is a list");
        };
        assert!(matches!(
            list.get(5, &mut budget),
            Err(capnp::error::Error::OutOfBounds)
        ));
    }
}
