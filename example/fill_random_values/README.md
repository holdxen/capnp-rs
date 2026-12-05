# fill_random_values example

Fills any Cap'n Proto message with random data, driven by the schema's reflection tables
and its **annotations**.

```sh
cargo run --bin fill_addressbook     # random people, printed
cargo run --bin fill_shapes > /tmp/shapes.svg   # random drawing
```

`fill_shapes` writes SVG to stdout, so redirect it to a file and open it. The schema is
recursive (`Canvas` contains `Subcanvas`es, which contain a `Canvas`), so the filler's
recursion limit is what makes the output finite.

## Why annotations are the interesting part

A schema can bound what a field may hold:

```capnp
phones @3 :List(PhoneNumber) $Fill.lengthRange((min = 0, max = 3));
number @0 :Text $Fill.phoneNumber;
employer @5 :Text $Fill.SelectFrom(List(Text)).choices(Corpora.corporations);
```

None of those is a type. A code generator cannot act on them, because they are
*schema-level metadata*: only a tool that holds the schema at run time can. That is what
this example is — a reflection-driven generator — and it is why the crate needs
`Field::annotations` and `Type::Enum` rather than only typed accessors.

The filler consults annotations before types:

* `lengthRange` sets a list's element count;
* a `SelectFrom` list makes a text field take one of the listed values;
* `phoneNumber` (a `Void` annotation, so identified by id alone) formats a phone number.

## What the port changed

| upstream | here |
|---|---|
| `capnp::dynamic_struct::Builder` | `capnp::schema::DynamicStructBuilder` |
| `capnp::dynamic_list::Builder` | `DynamicListBuilder` in `src/lib.rs`, over `ListBody` |
| `TypeVariant::Enum(e)` | `Type::Enum(&EnumSchema)` |
| `field.get_annotations()` | `field.annotations` |
| `builder.set(field, x.into())` | `builder.set_field(arena, field, &value)` |
| `dynamic_value::Downcast` | the typed `Value` variants |

The algorithm is upstream's: all non-union fields, then one random union arm; structs and
lists recurse until the limit.

## What is deliberately not random

`AnyPointer` fields stay null — their target shape is decided at read time, so there is
nothing for a schema-driven filler to generate. Interface fields stay null too: a
capability cannot be invented from a schema, only carried.
