//! `AnyPointer` read/write and the `AnyStruct` / `AnyList` views.
//!
//! A struct field typed `AnyPointer` carries whatever the writer put there. Writing one
//! is a *copy* from another message (the shape is discovered while copying); reading one
//! decides at access time whether it is a struct or a list. The dynamic API exposes the
//! same value as [`capnp::schema::Value::AnyPointer`].

use capnp::any::AnyPointer;
use capnp::message::{Budget, Builder, Reader};
use capnp::schema::{
    DynamicStruct, DynamicStructBuilder, Field, FieldDefault, StructSchema, Type, Value,
};
use capnp::wire::ElementSize;

static HOLDER_FIELDS: &[Field] = &[Field {
    name: "value",
    offset: 0,
    ty: Type::AnyPointer,
    discriminant: None,
    default: FieldDefault::Zero,
    annotations: &[],
}];

static HOLDER: StructSchema = StructSchema {
    name: "Holder",
    data_words: 0,
    pointer_count: 1,
    discriminant_offset: None,
    fields: HOLDER_FIELDS,
};

static ANY_POINTER_TYPE: Type = Type::AnyPointer;

static LIST_HOLDER_FIELDS: &[Field] = &[Field {
    name: "items",
    offset: 0,
    ty: Type::List(&ANY_POINTER_TYPE),
    discriminant: None,
    default: FieldDefault::Zero,
    annotations: &[],
}];

static LIST_HOLDER: StructSchema = StructSchema {
    name: "ListHolder",
    data_words: 0,
    pointer_count: 1,
    discriminant_offset: None,
    fields: LIST_HOLDER_FIELDS,
};

/// A message whose root struct holds one data word.
fn struct_message(value: u32) -> Vec<u8> {
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(1, 0).unwrap();
    root.set_u32(builder.arena_mut(), 0, value).unwrap();
    builder.to_bytes().unwrap()
}

/// Copying a struct object into an `AnyPointer` field preserves its bytes.
#[test]
fn copies_a_struct_object_into_an_any_pointer_field() {
    let source_bytes = struct_message(0xabcd);
    let source = Reader::new(&source_bytes).unwrap();
    let source_pointer: AnyPointer<'_, '_> = source.root_any_pointer();

    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(0, 1).unwrap();
    root.set_any_pointer(builder.arena_mut(), 0, &source_pointer)
        .unwrap();
    let dest_bytes = builder.to_bytes().unwrap();

    let dest = Reader::new(&dest_bytes).unwrap();
    let mut budget = Budget::default_limits();
    let root = dest.root(&mut budget).unwrap();
    let pointer = root.any_pointer(0).unwrap();
    assert!(!pointer.is_null(), "the field was written");
    let copied = pointer.as_struct(&mut budget).unwrap();
    assert_eq!(copied.get_u32(0), 0xabcd);
}

/// A list object copies through an `AnyPointer` and reads back as an `AnyList`.
#[test]
fn copies_a_list_object_into_an_any_pointer_field() {
    // Source: root struct whose pointer slot 0 is a list of structs, each one word.
    let mut src_builder = Builder::new_default();
    let src_root = src_builder.init_root_struct(0, 1).unwrap();
    let list = src_root
        .init_struct_list(src_builder.arena_mut(), 0, 2, 1, 0)
        .unwrap();
    for index in 0..2u32 {
        let element = src_root.get_struct_element(list, index as usize).unwrap();
        element
            .set_u32(src_builder.arena_mut(), 0, index + 7)
            .unwrap();
    }
    let src_bytes = src_builder.to_bytes().unwrap();
    let src_reader = Reader::new(&src_bytes).unwrap();
    let src_root_reader = src_reader.root(&mut Budget::default_limits()).unwrap();
    let source_pointer = src_root_reader.any_pointer(0).unwrap();

    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(0, 1).unwrap();
    root.set_any_pointer(builder.arena_mut(), 0, &source_pointer)
        .unwrap();
    let dest_bytes = builder.to_bytes().unwrap();

    let dest = Reader::new(&dest_bytes).unwrap();
    let mut budget = Budget::default_limits();
    let root = dest.root(&mut budget).unwrap();
    let list = root.any_pointer(0).unwrap().as_list(&mut budget).unwrap();
    assert!(list.is_struct_list(), "elements are structs");
    assert_eq!(list.len(), 2);
    assert_eq!(list.get_struct(0, &mut budget).unwrap().get_u32(0), 7);
    assert_eq!(list.get_struct(1, &mut budget).unwrap().get_u32(0), 8);
}

/// A null `AnyPointer` reads as an empty struct and an empty list.
#[test]
fn a_null_any_pointer_reads_as_default() {
    let mut builder = Builder::new_default();
    let _root = builder.init_root_struct(0, 1).unwrap();
    let bytes = builder.to_bytes().unwrap();
    let reader = Reader::new(&bytes).unwrap();
    let mut budget = Budget::default_limits();
    let root = reader.root(&mut budget).unwrap();
    let pointer = root.any_pointer(0).unwrap();
    assert!(pointer.is_null());
    assert_eq!(pointer.as_struct(&mut budget).unwrap().get_u32(0), 0);
    assert_eq!(pointer.as_list(&mut budget).unwrap().len(), 0);
}

/// The dynamic API exposes an `AnyPointer` field and can write one too.
#[test]
fn dynamic_struct_reads_and_writes_an_any_pointer() {
    let source_bytes = struct_message(0x1234);
    let source = Reader::new(&source_bytes).unwrap();

    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(0, 1).unwrap();
    let holder = DynamicStructBuilder::new(root, &HOLDER);
    holder
        .set(
            builder.arena_mut(),
            "value",
            &Value::AnyPointer(source.root_any_pointer()),
        )
        .unwrap();
    let dest_bytes = builder.to_bytes().unwrap();

    let dest = Reader::new(&dest_bytes).unwrap();
    let mut budget = Budget::default_limits();
    let holder = DynamicStruct::new(dest.root(&mut budget).unwrap(), &HOLDER);
    let value = holder.get("value").unwrap();
    let Value::AnyPointer(pointer) = value else {
        panic!("expected an AnyPointer value");
    };
    let copied = pointer.as_struct(&mut budget).unwrap();
    assert_eq!(copied.get_u32(0), 0x1234);
}

/// A primitive list still reports its element size through `AnyList`.
#[test]
fn any_list_reports_a_primitive_element_size() {
    let mut src_builder = Builder::new_default();
    let src_root = src_builder.init_root_struct(0, 1).unwrap();
    let list = src_root
        .init_list(src_builder.arena_mut(), 0, ElementSize::Byte, 3)
        .unwrap();
    for index in 0..3usize {
        src_root
            .set_primitive_list_element(
                src_builder.arena_mut(),
                list,
                index,
                &[u8::try_from(index).unwrap()],
            )
            .unwrap();
    }
    let src_bytes = src_builder.to_bytes().unwrap();
    let src_reader = Reader::new(&src_bytes).unwrap();
    let mut budget = Budget::default_limits();
    let src_root = src_reader.root(&mut budget).unwrap();
    let any = src_root
        .any_pointer(0)
        .unwrap()
        .as_list(&mut budget)
        .unwrap();
    assert_eq!(any.len(), 3);
    assert_eq!(any.element_size(), ElementSize::Byte);
    assert!(!any.is_struct_list());
    assert_eq!(any.get_data_element(0).unwrap(), (0, 8));
    assert_eq!(any.get_data_element(1).unwrap(), (1, 8));
    assert_eq!(any.get_data_element(2).unwrap(), (2, 8));
}

/// The dynamic API can write a `List(AnyPointer)`: each element is copied in place.
#[test]
fn dynamic_struct_writes_a_list_of_any_pointer() {
    fn object(value: u32) -> Vec<u8> {
        let mut builder = Builder::new_default();
        let root = builder.init_root_struct(1, 0).unwrap();
        root.set_u32(builder.arena_mut(), 0, value).unwrap();
        builder.to_bytes().unwrap()
    }

    let first_bytes = object(11);
    let second_bytes = object(22);
    let first = Reader::new(&first_bytes).unwrap();
    let second = Reader::new(&second_bytes).unwrap();

    // Source: a List(AnyPointer) with two struct elements.
    let mut source_builder = Builder::new_default();
    let source_root = source_builder.init_root_struct(0, 1).unwrap();
    let list = source_root
        .init_list(source_builder.arena_mut(), 0, ElementSize::Pointer, 2)
        .unwrap();
    source_root
        .set_pointer_list_any_pointer(
            source_builder.arena_mut(),
            list,
            0,
            &first.root_any_pointer(),
        )
        .unwrap();
    source_root
        .set_pointer_list_any_pointer(
            source_builder.arena_mut(),
            list,
            1,
            &second.root_any_pointer(),
        )
        .unwrap();
    let source_bytes = source_builder.to_bytes().unwrap();
    let source = Reader::new(&source_bytes).unwrap();
    let source_items = {
        let mut budget = Budget::default_limits();
        let holder = DynamicStruct::new(source.root(&mut budget).unwrap(), &LIST_HOLDER);
        let Value::List(list) = holder.get("items").unwrap() else {
            panic!("expected a list");
        };
        list
    };

    // Copy the whole list into a fresh dynamic message through `set`.
    let mut builder = Builder::new_default();
    let root = builder.init_root_struct(0, 1).unwrap();
    let holder = DynamicStructBuilder::new(root, &LIST_HOLDER);
    holder
        .set(builder.arena_mut(), "items", &Value::List(source_items))
        .unwrap();
    let dest_bytes = builder.to_bytes().unwrap();

    let dest = Reader::new(&dest_bytes).unwrap();
    let mut budget = Budget::default_limits();
    let holder = DynamicStruct::new(dest.root(&mut budget).unwrap(), &LIST_HOLDER);
    let Value::List(items) = holder.get("items").unwrap() else {
        panic!("expected a list");
    };
    assert_eq!(items.len(), 2);
    let Value::AnyPointer(first) = items.get(0, &mut budget).unwrap() else {
        panic!("expected AnyPointer");
    };
    let Value::AnyPointer(second) = items.get(1, &mut budget).unwrap() else {
        panic!("expected AnyPointer");
    };
    assert_eq!(first.as_struct(&mut budget).unwrap().get_u32(0), 11);
    assert_eq!(second.as_struct(&mut budget).unwrap().get_u32(0), 22);
}
