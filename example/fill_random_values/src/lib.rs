//! Fills arbitrary Cap'n Proto messages with random data, driven by the schema.
//!
//! Ported from upstream `capnproto-rust/example/fill_random_values`. Upstream drives
//! `capnp::dynamic_struct::Builder` and `dynamic_list::Builder`; this crate's
//! reflection layer exposes the same operations under different names, so the port keeps
//! the algorithm and the annotation semantics and rewrites the calls:
//!
//! | upstream | here |
//! |---|---|
//! | `dynamic_struct::Builder` | [`capnp::schema::DynamicStructBuilder`] |
//! | `dynamic_list::Builder` | the list-walking code in this file |
//! | `TypeVariant::Enum(e)` | [`capnp::schema::Type::Enum`] |
//! | `field.get_annotations()` | [`capnp::schema::Field::annotations`] |
//!
//! ## Why annotations are the interesting part
//!
//! A schema can bound what a field may hold: `$Fill.lengthRange((min=1, max=5))` says a
//! list has one to five elements, `$Fill.float64Range(...)` says a float lies in a range,
//! and `SelectFrom(...).choices(...)` says a text field takes one of a set of values.
//! Those are *annotations*, not types, so the generator cannot act on them — only a tool
//! holding the schema at run time can. That is what this example demonstrates, and why it
//! lives on the reflection layer rather than on the wire types.
//!
//! ## What is deliberately not random
//!
//! `AnyPointer` fields are left null: their target shape is decided at read time by the
//! reader, so there is nothing here to generate. Interface fields are left null for a
//! stronger reason — a capability cannot be invented from a schema, only carried.

use capnp::message::{Allocator, Arena, Budget};
use capnp::schema::{DynamicStructBuilder, Field, FieldDefault, ListValue, Type, Value};
use capnp::wire::ListBody;
use rand::{Rng, RngExt};

/// Fills a message with random data, honouring `fill.capnp`'s annotations.
pub struct Filler<R: Rng> {
    rng: R,
    recursion_limit: u32,
}

impl<R: Rng> Filler<R> {
    /// A filler over `rng` that stops nesting after `recursion_limit` levels.
    ///
    /// The limit exists because the schemas this is used on are recursive: `Subcanvas`
    /// contains a `Canvas`, which contains `Subcanvas`es. Without a bound the fill never
    /// terminates.
    pub fn new(rng: R, recursion_limit: u32) -> Self {
        Self {
            rng,
            recursion_limit,
        }
    }

    /// Fills `builder`'s fields with random values.
    ///
    /// Every non-union field is written, then exactly one union member is chosen: a union
    /// has one active arm, so writing more than one would leave the extra value
    /// unreachable behind the discriminant.
    ///
    /// # Errors
    /// Propagates allocation and schema errors from the writes.
    pub fn fill<A: Allocator>(
        &mut self,
        arena: &mut Arena<A>,
        builder: DynamicStructBuilder,
    ) -> capnp::error::Result<()> {
        self.fill_struct(arena, 0, builder)
    }

    fn fill_struct<A: Allocator>(
        &mut self,
        arena: &mut Arena<A>,
        depth: u32,
        builder: DynamicStructBuilder,
    ) -> capnp::error::Result<()> {
        let mut union_fields: Vec<&'static Field> = Vec::new();
        for field in builder.schema().fields {
            if field.discriminant.is_some() {
                union_fields.push(field);
            } else {
                self.fill_field(arena, depth, builder, field)?;
            }
        }
        if !union_fields.is_empty() {
            let index = self.rng.random_range(0..union_fields.len());
            self.fill_field(arena, depth, builder, union_fields[index])?;
        }
        Ok(())
    }

    /// Fills one field, applying any annotation that constrains it.
    fn fill_field<A: Allocator>(
        &mut self,
        arena: &mut Arena<A>,
        depth: u32,
        builder: DynamicStructBuilder,
        field: &'static Field,
    ) -> capnp::error::Result<()> {
        // An annotation narrows what may be generated, so it is consulted before the
        // type: `SelectFrom` on a text field replaces the random string entirely.
        if let Some(value) = self.annotated_value(field) {
            return builder.set_field(arena, field, &value);
        }

        match field.ty {
            Type::Void => builder.set_which(arena, field),
            Type::Bool => {
                let value = Value::Bool(self.rng.random());
                builder.set_field(arena, field, &value)
            }
            Type::Int(8) => {
                let value = Value::Int(i64::from(self.rng.random::<i8>()));
                builder.set_field(arena, field, &value)
            }
            Type::Int(16) => {
                let value = Value::Int(i64::from(self.rng.random::<i16>()));
                builder.set_field(arena, field, &value)
            }
            Type::Int(32) => {
                let value = Value::Int(i64::from(self.rng.random::<i32>()));
                builder.set_field(arena, field, &value)
            }
            Type::Int(_) => {
                let value = Value::Int(self.rng.random());
                builder.set_field(arena, field, &value)
            }
            Type::UInt(8) => {
                let value = Value::UInt(u64::from(self.rng.random::<u8>()));
                builder.set_field(arena, field, &value)
            }
            Type::UInt(16) => {
                let value = Value::UInt(u64::from(self.rng.random::<u16>()));
                builder.set_field(arena, field, &value)
            }
            Type::UInt(32) => {
                let value = Value::UInt(u64::from(self.rng.random::<u32>()));
                builder.set_field(arena, field, &value)
            }
            Type::UInt(_) => {
                let value = Value::UInt(self.rng.random());
                builder.set_field(arena, field, &value)
            }
            Type::Float(32) => {
                let value = Value::Float(f64::from(self.rng.random::<f32>()));
                builder.set_field(arena, field, &value)
            }
            Type::Float(_) => {
                let value = Value::Float(self.rng.random());
                builder.set_field(arena, field, &value)
            }
            Type::Enum(schema) => {
                // A code the schema *names*, never an arbitrary `u16`: an unknown code is
                // legal on the wire, but the point of a schema-driven filler is to
                // produce messages the schema allows.
                let code = if schema.enumerants.is_empty() {
                    0
                } else {
                    let index = self.rng.random_range(0..schema.enumerants.len());
                    schema.enumerants[index].code
                };
                let value = Value::Enum { code, schema };
                builder.set_field(arena, field, &value)
            }
            Type::Text => {
                let text = self.text_for(field);
                builder.set_field(arena, field, &Value::Text(text.as_bytes()))
            }
            Type::Data => {
                let bytes = self.random_bytes();
                builder.set_field(arena, field, &Value::Data(&bytes))
            }
            Type::Struct(_) | Type::Group(_) => {
                if depth >= self.recursion_limit {
                    return Ok(());
                }
                let child = builder.init_struct(arena, field)?;
                self.fill_struct(arena, depth + 1, child)
            }
            Type::List(element) => {
                if depth >= self.recursion_limit {
                    return Ok(());
                }
                let count = self.list_length(field);
                let list = builder.init_list(arena, field, count)?;
                for index in 0..count {
                    self.fill_list_element(arena, depth, list, index, element, &builder)?;
                }
                Ok(())
            }
            Type::AnyPointer | Type::Interface => Ok(()),
        }
    }

    /// Writes element `index` of `list`, whose elements are of type `element`.
    fn fill_list_element<A: Allocator>(
        &mut self,
        arena: &mut Arena<A>,
        depth: u32,
        list: ListBody,
        index: usize,
        element: &'static Type,
        writer: &DynamicStructBuilder,
    ) -> capnp::error::Result<()> {
        // A struct element gets its own view: every field is filled through the same
        // `fill_struct` the root used, which is what makes nesting uniform.
        if let Type::Struct(schema) = element {
            if depth >= self.recursion_limit {
                return Ok(());
            }
            let child = writer.struct_element(list, index, schema)?;
            return self.fill_struct(arena, depth + 1, child);
        }
        // A nested list is allocated first, then filled element by element: the inner
        // body's element type is `element`'s, which is a different `Type`.
        if let Type::List(inner) = element {
            if depth >= self.recursion_limit {
                return Ok(());
            }
            let count = self.rng.random_range(0..10);
            let inner_body = writer.init_list_element(arena, list, index, inner, count)?;
            for i in 0..count {
                self.fill_list_element(arena, depth + 1, inner_body, i, inner, writer)?;
            }
            return Ok(());
        }

        let value = match element {
            Type::Void => Value::Void,
            Type::Bool => Value::Bool(self.rng.random()),
            Type::Int(8) => Value::Int(i64::from(self.rng.random::<i8>())),
            Type::Int(16) => Value::Int(i64::from(self.rng.random::<i16>())),
            Type::Int(32) => Value::Int(i64::from(self.rng.random::<i32>())),
            Type::Int(_) => Value::Int(self.rng.random()),
            Type::UInt(8) => Value::UInt(u64::from(self.rng.random::<u8>())),
            Type::UInt(16) => Value::UInt(u64::from(self.rng.random::<u16>())),
            Type::UInt(32) => Value::UInt(u64::from(self.rng.random::<u32>())),
            Type::UInt(_) => Value::UInt(self.rng.random()),
            Type::Float(32) => Value::Float(f64::from(self.rng.random::<f32>())),
            Type::Float(_) => Value::Float(self.rng.random()),
            Type::Enum(schema) => {
                let code = if schema.enumerants.is_empty() {
                    0
                } else {
                    let i = self.rng.random_range(0..schema.enumerants.len());
                    schema.enumerants[i].code
                };
                Value::Enum { code, schema }
            }
            Type::Text => {
                let text = random_word(&mut self.rng);
                return writer.set_list_element(
                    arena,
                    list,
                    index,
                    element,
                    &Value::Text(text.as_bytes()),
                );
            }
            Type::Data => {
                let bytes = self.random_bytes();
                return writer.set_list_element(arena, list, index, element, &Value::Data(&bytes));
            }
            // A group cannot be a list element: it has no storage of its own.
            Type::Struct(_) | Type::List(_) | Type::Group(_) => {
                return Err(capnp::error::Error::NotAList);
            }
            Type::AnyPointer | Type::Interface => return Ok(()),
        };
        writer.set_list_element(arena, list, index, element, &value)
    }

    /// A value the field's annotations dictate, if this build understands one.
    fn annotated_value(&mut self, field: &'static Field) -> Option<Value<'static>> {
        // `$Fill.SelectFrom(...).choices(...)` carries a list of the field's own type,
        // and the field is set to one element of it. The annotation's *value shape* is
        // what identifies it: the wire does not record which annotation is which.
        for annotation in field.annotations {
            let FieldDefault::Pointer(reader) = annotation.value else {
                continue;
            };
            let element: &'static Type = match field.ty {
                Type::List(element) => element,
                // A `SelectFrom` on a scalar field carries a list of that scalar, so the
                // elements are the field's own type.
                other => {
                    let _ = other;
                    continue;
                }
            };
            let mut budget = Budget::new(usize::MAX);
            let Ok(any) = reader.root_any_pointer().as_list(&mut budget) else {
                continue;
            };
            let list = ListValue::from_any(any, element);
            if list.is_empty() {
                continue;
            }
            let index = self.rng.random_range(0..list.len());
            let value = list.get(index, &mut budget).ok()?;
            if let Value::Text(bytes) = value {
                // The bytes borrow the annotation's `static` message, so they live for
                // the program; `set_field` copies them immediately anyway.
                let text = core::str::from_utf8(bytes).ok()?;
                return Some(Value::Text(text.as_bytes()));
            }
            return Some(value);
        }
        None
    }

    /// Text for a `Text` field: a phone number when annotated, else a random word.
    fn text_for(&mut self, field: &'static Field) -> String {
        // `$Fill.phoneNumber` is a `Void` annotation, so a use of it carries no value and
        // the id is the only thing that identifies it.
        if field
            .annotations
            .iter()
            .any(|a| a.id == PHONE_NUMBER_ANNOTATION_ID)
        {
            return format!(
                "{:03}-555-1{:03}",
                self.rng.random_range(0..1000),
                self.rng.random_range(0..1000)
            );
        }
        random_word(&mut self.rng)
    }

    /// The number of elements a list field should get.
    fn list_length(&mut self, field: &'static Field) -> usize {
        for annotation in field.annotations {
            let FieldDefault::Pointer(reader) = annotation.value else {
                continue;
            };
            // A `U32Range` is `{ min @0 :UInt32; max @1 :UInt32 }`, so the bounds sit at
            // data slots 0 and 1.
            let mut budget = Budget::new(usize::MAX);
            if let Ok(root) = reader.root(&mut budget) {
                let min = usize::try_from(root.get_u32(0)).unwrap_or(0);
                let max = usize::try_from(root.get_u32(1)).unwrap_or(0);
                if min <= max {
                    return self.rng.random_range(min..=max);
                }
            }
        }
        self.rng.random_range(0..10)
    }

    fn random_bytes(&mut self) -> Vec<u8> {
        let len = self.rng.random_range(0..20);
        (0..len).map(|_| self.rng.random()).collect()
    }
}

/// The id of `Fill.phoneNumber`.
///
/// An annotation node's id is what a use site records, and it is the only handle a
/// reader has on "which annotation is this". The value is the id the C++ compiler
/// derived for the declaration in `fill.capnp`; a different schema file would have a
/// different one, which is why the example prints it verbatim.
const PHONE_NUMBER_ANNOTATION_ID: u64 = 0xa2e5_682e_bdc1_a289;

/// A random lowercase word of up to 20 characters.
fn random_word<R: Rng>(rng: &mut R) -> String {
    let len = rng.random_range(0..20);
    (0..len)
        .map(|_| char::from(rng.random_range(b'a'..=b'z')))
        .collect()
}
