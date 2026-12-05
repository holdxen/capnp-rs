//! Runtime schema descriptions for dynamic access.
//!
//! A generated accessor knows its field offsets because they are baked into its code.
//! Dynamic access needs the same information as *data*, so a message can be read by
//! field name. This module supplies that description for callers that resolve a field
//! by name rather than by a generated accessor.
//!
//! The descriptions are plain `&'static` tables rather than anything registry-like:
//! there is no global state, no `TypeId` lookup and no initialisation order to get
//! wrong. A generated module can hand out a `&'static StructSchema` and a caller can
//! hold as many as it likes.

use crate::error::{Error, Result};
use crate::message::{Budget, Reader, StructReader};
use crate::wire::ElementSize;

/// What a field's value looks like on the wire.
#[derive(Clone, Copy, Debug)]
pub enum Type {
    /// No value.
    Void,
    /// One bit.
    Bool,
    /// An unsigned integer of the given width in bits.
    UInt(u8),
    /// A signed integer of the given width in bits.
    Int(u8),
    /// A 32- or 64-bit float.
    Float(u8),
    /// `Text`: a NUL-terminated byte list.
    Text,
    /// `Data`: an arbitrary byte list.
    Data,
    /// A list whose elements are described by the payload.
    List(&'static Type),
    /// A nested struct with the given schema.
    Struct(&'static StructSchema),
    /// An interface: a capability table index in a pointer slot.
    ///
    /// The index is what the wire carries; resolving it to something callable is the RPC
    /// layer's business, the same division [`StructReader::get_capability`] makes for a
    /// single field. Without this variant a generated schema table had to report
    /// `Void`, which made a dynamic read of an interface field indistinguishable from an
    /// absent one.
    Interface,
    /// An enumeration: a `u16` code in the data section plus the set of known codes.
    ///
    /// The wire carries only the code, so a reader facing one from a newer writer sees a
    /// value the schema does not name. Reporting the schema (rather than a bare
    /// `UInt(16)`) is what lets a dynamic caller pick a legal enumerant and tell an
    /// unknown code apart from a known one.
    Enum(&'static EnumSchema),
    /// An untyped pointer: the target is a struct or list decided at read time.
    AnyPointer,
    /// A **group**: a named view of the parent's storage, not a pointer.
    ///
    /// A group's fields use the *parent's* data and pointer sections with offsets the
    /// compiler already expressed against the parent, so reading one must not follow a
    /// pointer. Modelling it as `Struct` would read whatever word the parent's slot
    /// happened to hold.
    Group(&'static StructSchema),
}

impl PartialEq for Type {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            // Struct and list types compare by identity of their schema pointer: two
            // distinct schemas describing the same shape are still distinct types here.
            (Self::Struct(a), Self::Struct(b)) | (Self::Group(a), Self::Group(b)) => {
                core::ptr::eq(*a, *b)
            }
            // Two enums are the same type only when the schema is the same object: two
            // distinct schemas with identical enumerants are still distinct names.
            (Self::Enum(a), Self::Enum(b)) => core::ptr::eq(*a, *b),
            (Self::List(a), Self::List(b)) => a == b,
            // Payload-free variants: equal exactly when the variants match.
            (Self::Void, Self::Void)
            | (Self::Bool, Self::Bool)
            | (Self::Text, Self::Text)
            | (Self::Data, Self::Data)
            | (Self::AnyPointer, Self::AnyPointer) => true,
            (Self::UInt(a), Self::UInt(b))
            | (Self::Int(a), Self::Int(b))
            | (Self::Float(a), Self::Float(b)) => *a == *b,
            _ => false,
        }
    }
}

impl Eq for Type {}

impl Type {
    /// The wire element size this type occupies inside the data section, or `None` for
    /// pointer-valued types.
    #[must_use]
    pub fn data_bits(&self) -> Option<u32> {
        match self {
            Self::Void => Some(0),
            Self::Bool => Some(1),
            // Integer and float widths are both stored directly in bits. An enum is a
            // `u16` code, so it occupies the same 16 bits a `UInt16` would.
            Self::UInt(w) | Self::Int(w) | Self::Float(w) => Some(u32::from(*w)),
            Self::Enum(_) => Some(16),
            Self::Text
            | Self::Data
            | Self::Interface
            | Self::AnyPointer
            | Self::List(_)
            | Self::Struct(_)
            | Self::Group(_) => None,
        }
    }

    /// Whether this type lives in the pointer section.
    #[must_use]
    pub fn is_pointer(&self) -> bool {
        self.data_bits().is_none()
    }

    /// Element size a list of these values would use.
    #[must_use]
    pub fn element_size(&self) -> ElementSize {
        match self {
            Self::Void => ElementSize::Void,
            Self::Bool => ElementSize::Bit,
            Self::UInt(w) | Self::Int(w) => match *w {
                8 => ElementSize::Byte,
                16 => ElementSize::TwoBytes,
                32 => ElementSize::FourBytes,
                _ => ElementSize::EightBytes,
            },
            Self::Float(w) => match *w {
                32 => ElementSize::FourBytes,
                _ => ElementSize::EightBytes,
            },
            // An enum is a `u16` code, so a list of one is a two-byte list.
            Self::Enum(_) => ElementSize::TwoBytes,
            Self::Text
            | Self::Data
            | Self::Interface
            | Self::AnyPointer
            | Self::List(_)
            | Self::Struct(_)
            | Self::Group(_) => ElementSize::Pointer,
        }
    }
}

/// A data field's declared default, in the form `value XOR default` needs.
///
/// ## Why the bits, not a typed value
///
/// Cap'n Proto stores every data field as `value XOR default`, so a reader that wants the
/// logical value has to know the default's bit pattern in the field's own width. A typed
/// representation would have to carry every width anyway, and the accessors it feeds
/// (`get_u16_masked`, `set_u16_masked`, ...) take the mask as an integer. The bits are
/// therefore kept as a `u64` and narrowed at the call site.
///
/// A data field's default travels as bits, so it needs no message. A pointer field's
/// default *is* an object in another message: text and data literals ride as bytes, and
/// a struct or list default rides as a reader over the object's `static` segment (see
/// [`Self::Pointer`]).
#[derive(Clone, Copy, Debug)]
pub enum FieldDefault {
    /// No declared default, or a default whose bits are all zero: no mask is needed.
    Zero,
    /// A non-zero default, already narrowed to the field's width.
    Bits(u64),
    /// A text or data default, as the bytes the schema declared.
    ///
    /// The bytes are embedded directly, which is what the generated accessors do with a
    /// byte literal.
    Bytes(&'static [u8]),
    /// A struct, list or `AnyPointer` default: the object, read from the message the
    /// generator emitted as `static` bytes.
    ///
    /// The reader owns nothing; it borrows one `static` segment, so the same value can
    /// be handed out by a generated accessor and by a dynamic read without allocating.
    Pointer(&'static Reader<'static>),
}

/// Equality for the defaults a test or a caller can compare. A pointer default is
/// compared by identity: the reader it names is a `static`, so two equal defaults are
/// the same object, and structural comparison would have to walk the message.
impl PartialEq for FieldDefault {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Zero, Self::Zero) => true,
            (Self::Bits(left), Self::Bits(right)) => left == right,
            (Self::Bytes(left), Self::Bytes(right)) => left == right,
            (Self::Pointer(left), Self::Pointer(right)) => core::ptr::eq(*left, *right),
            _ => false,
        }
    }
}

impl Eq for FieldDefault {}

impl FieldDefault {
    /// The bits, or `0` when there is no data default.
    ///
    /// Lets a caller read a field without branching: XOR with zero is the identity.
    /// A `Bytes` default is not a data default, so it contributes no mask.
    #[must_use]
    pub const fn bits(self) -> u64 {
        match self {
            Self::Zero | Self::Bytes(_) | Self::Pointer(_) => 0,
            Self::Bits(bits) => bits,
        }
    }

    /// Whether the default contributes no mask.
    #[must_use]
    pub const fn is_zero(self) -> bool {
        matches!(self, Self::Zero | Self::Bytes(_) | Self::Pointer(_))
    }

    /// The default text or data bytes, for a pointer field that declares one.
    #[must_use]
    pub const fn bytes(self) -> Option<&'static [u8]> {
        match self {
            Self::Bytes(bytes) => Some(bytes),
            _ => None,
        }
    }

    /// The default object's reader, for a pointer field that declares one.
    #[must_use]
    pub const fn pointer(self) -> Option<&'static Reader<'static>> {
        match self {
            Self::Pointer(reader) => Some(reader),
            _ => None,
        }
    }
}

/// An enum's shape: the codes it names.
///
/// The wire stores only the code, so this is what turns a code into a name and back.
/// An unknown code is not an error at the wire level (a newer writer may have added
/// enumerants), so a lookup returns `None` rather than failing.
#[derive(Debug)]
pub struct EnumSchema {
    /// Name as written in the schema, for error messages.
    pub name: &'static str,
    /// The enumerants, in declaration order.
    pub enumerants: &'static [Enumerant],
}

impl EnumSchema {
    /// The name of the enumerant with this code, or `None` when the code is not named.
    #[must_use]
    pub fn name_of(&self, code: u16) -> Option<&'static str> {
        self.enumerants
            .iter()
            .find(|e| e.code == code)
            .map(|e| e.name)
    }

    /// Whether the schema names this code.
    #[must_use]
    pub fn is_known(&self, code: u16) -> bool {
        self.enumerants.iter().any(|e| e.code == code)
    }
}

/// One named enumerant: a code and the name the schema gave it.
#[derive(Debug)]
pub struct Enumerant {
    /// The name as written in the schema.
    pub name: &'static str,
    /// The code the wire carries.
    pub code: u16,
}

/// One field of a struct.
#[derive(Debug)]
pub struct Field {
    /// Name as written in the schema.
    pub name: &'static str,
    /// Position within the section this field lives in, in units of `ty`'s size.
    pub offset: u32,
    /// The field's type.
    pub ty: Type,
    /// Union discriminant value, or `None` when the field is not in a union.
    pub discriminant: Option<u16>,
    /// The field's declared default, for the `value XOR default` rule.
    ///
    /// A dynamic reader needs this to produce the logical value; a generated accessor
    /// has the mask baked into its body and does not read this field.
    pub default: FieldDefault,
    /// Annotations applied to this field, in declaration order.
    ///
    /// An annotation is schema-level metadata: the compiler does not interpret it, but a
    /// tool can. `fill.capnp` in the examples uses one to bound a numeric range and
    /// another to name a list of choices, and both are read here rather than being
    /// compiled into the accessors.
    pub annotations: &'static [Annotation],
}

/// One annotation applied to a declaration.
///
/// The value is an ordinary Cap'n Proto object, so it is carried the same way a field
/// default is: scalars as bits or bytes, and structs/lists as a reader over a `static`
/// message the generator embedded. A caller that knows the annotation's schema reads
/// the value through it.
#[derive(Debug)]
pub struct Annotation {
    /// The annotation node's id, which is what identifies the annotation.
    pub id: u64,
    /// The annotation's value.
    pub value: FieldDefault,
}

/// A struct's shape: its size and its fields.
#[derive(Debug)]
pub struct StructSchema {
    /// Name as written in the schema, for error messages.
    pub name: &'static str,
    /// Data-section size, in words.
    pub data_words: usize,
    /// Pointer-section size.
    pub pointer_count: usize,
    /// Union discriminant offset, in `u16` units, when the struct has a union.
    pub discriminant_offset: Option<u32>,
    /// The struct's fields, in declaration order.
    pub fields: &'static [Field],
}

impl StructSchema {
    /// Looks a field up by name.
    #[must_use]
    pub fn field(&self, name: &str) -> Option<&'static Field> {
        self.fields.iter().find(|f| f.name == name)
    }

    /// A field by declaration index.
    #[must_use]
    pub fn field_at(&self, index: usize) -> Option<&'static Field> {
        self.fields.get(index)
    }

    /// The union discriminant value, when this struct has a union.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the discriminant slot is outside the data section.
    pub fn which(&self, reader: &StructReader<'_, '_>) -> Result<Option<u16>> {
        let Some(offset) = self.discriminant_offset else {
            return Ok(None);
        };
        Ok(Some(reader.get_u16(offset as usize)))
    }
}

/// A dynamically-read value.
#[derive(Clone, Debug)]
pub enum Value<'a> {
    /// A `Void` field.
    Void,
    /// A boolean.
    Bool(bool),
    /// An unsigned integer.
    UInt(u64),
    /// A signed integer.
    Int(i64),
    /// A float.
    Float(f64),
    /// Text, as raw bytes without the NUL terminator.
    Text(&'a [u8]),
    /// A data blob.
    Data(&'a [u8]),
    /// A nested struct, read dynamically.
    Struct(DynamicStruct<'a>),
    /// An enumeration value: the `u16` code the wire carries, plus the schema that
    /// says which codes it names.
    ///
    /// Carrying the schema (not just the number) is what separates "this is a known
    /// enumerant" from "this code came from a newer writer": a caller that only has a
    /// number cannot tell those apart, and an unknown code written back would fail a
    /// peer that validates.
    Enum {
        /// The code the wire carries.
        code: u16,
        /// The schema naming the legal codes.
        schema: &'static EnumSchema,
    },
    /// A capability table index.
    ///
    /// The wire carries an index, not an object; resolving it belongs to the RPC layer,
    /// the same as [`StructReader::get_capability`].
    Capability(u32),
    /// An untyped pointer, viewable as a struct or list on demand.
    AnyPointer(crate::any::AnyPointer<'a, 'a>),
    /// A list, left as the resolved shape rather than decoded element by element.
    List(ListValue<'a>),
}

/// A list seen through the dynamic API.
///
/// Holds the resolved body and the message, so elements are read on demand rather than
/// decoded up front: a list the caller only measures costs nothing more than the
/// pointer follow that produced it.
#[derive(Clone, Copy)]
pub struct ListValue<'a> {
    list: crate::wire::ListBody,
    msg: &'a Reader<'a>,
    /// The element type the schema declared, which decides how bytes are interpreted.
    element: &'static Type,
}

impl<'a> ListValue<'a> {
    /// A typed view of a list an `AnyList` resolved, for a caller that knows the
    /// element type from its schema.
    ///
    /// An annotation's value arrives as an untyped `AnyList` — the wire does not carry
    /// the schema — so a tool that looks one up by id needs this to read the elements
    /// with the type the annotation declares.
    #[must_use]
    pub fn from_any(list: crate::any::AnyList<'a, 'a>, element: &'static Type) -> Self {
        Self {
            list: list.list_body(),
            msg: list.message(),
            element,
        }
    }

    /// Number of elements.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.list.element_count
    }

    /// Whether the list is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.list.element_count == 0
    }

    /// The element size code, as the wire declared it.
    #[must_use]
    pub const fn element_size(&self) -> ElementSize {
        self.list.element_size
    }

    /// Reads element `index`.
    ///
    /// # Errors
    /// - [`Error::OutOfBounds`] when the index is out of range.
    /// - [`Error::NotAList`] when the element layout does not match the declared type,
    ///   which a schema-evolution mismatch can cause.
    pub fn get(&self, index: usize, budget: &mut Budget) -> Result<Value<'a>> {
        read_element(self.list, self.element, index, self.msg, budget)
    }
}

/// Without `alloc` there is no heap to format text into, so the handle reports what it
/// is rather than its contents.
#[cfg(not(feature = "alloc"))]
impl core::fmt::Debug for ListValue<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "List[{}]", self.len())
    }
}

/// Without `alloc` there is no heap to format text into, so the handle reports what it
/// is rather than its contents.
#[cfg(not(feature = "alloc"))]
impl core::fmt::Debug for DynamicStruct<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.schema.name)
    }
}

/// Prints the elements, not the wire shape.
///
/// Elements are read with an unlimited budget: `fmt` cannot take one, and the caller
/// already chose how much to trust the message by constructing the reader.
#[cfg(feature = "alloc")]
impl core::fmt::Debug for ListValue<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let mut seq = f.debug_list();
        for index in 0..self.len() {
            let mut budget = Budget::new(usize::MAX);
            match self.get(index, &mut budget) {
                Ok(value) => {
                    seq.entry(&Printable(value));
                }
                Err(error) => {
                    seq.entry(&format_args!("<{error}>"));
                }
            }
        }
        seq.finish()
    }
}

/// Reads one element of `list` as the declared `element` type.
#[allow(clippy::too_many_lines)] // one arm per element type, kept together for parity
fn read_element<'a>(
    list: crate::wire::ListBody,
    element: &'static Type,
    index: usize,
    msg: &'a Reader<'a>,
    budget: &mut Budget,
) -> Result<Value<'a>> {
    match element {
        Type::AnyPointer => {
            if index >= list.element_count {
                return Err(Error::OutOfBounds);
            }
            let word = list
                .word_index
                .checked_add(index)
                .ok_or(Error::OutOfBounds)?;
            Ok(Value::AnyPointer(crate::any::AnyPointer::new(
                msg,
                Some((list.segment_id, word)),
            )))
        }
        Type::Void => Ok(Value::Void),
        Type::Interface => {
            if index >= list.element_count {
                return Err(Error::OutOfBounds);
            }
            let word = list
                .word_index
                .checked_add(index)
                .ok_or(Error::OutOfBounds)?;
            Ok(Value::Capability(
                crate::wire::capability_index(msg, list.segment_id, word)?.unwrap_or(0),
            ))
        }
        Type::Bool => {
            // Bits are packed, so a boolean element is addressed by bit index rather
            // than by the byte slice `element_bytes` returns.
            if index >= list.element_count {
                return Err(Error::OutOfBounds);
            }
            let bit = u64::try_from(index)
                .ok()
                .and_then(|i| i.checked_mul(u64::from(list.step_bits)))
                .ok_or(Error::OutOfBounds)?;
            let byte_offset = usize::try_from(bit / 8).map_err(|_| Error::OutOfBounds)?;
            let start = list
                .word_index
                .checked_mul(crate::wire::BYTES_PER_WORD)
                .and_then(|w| w.checked_add(byte_offset))
                .ok_or(Error::OutOfBounds)?;
            let byte = *msg
                .segment(list.segment_id)?
                .get(start)
                .ok_or(Error::OutOfBounds)?;
            Ok(Value::Bool(byte & (1 << (bit % 8)) != 0))
        }
        Type::UInt(w) | Type::Int(w) => {
            let bytes = crate::wire::element_bytes(list, index, msg)?;
            Ok(match (element, *w) {
                (Type::UInt(8), 8) => Value::UInt(u64::from(bytes[0])),
                (Type::UInt(16), 16) => Value::UInt(u64::from(u16::from_le_bytes(
                    bytes.try_into().map_err(|_| Error::NotAList)?,
                ))),
                (Type::UInt(32), 32) => Value::UInt(u64::from(u32::from_le_bytes(
                    bytes.try_into().map_err(|_| Error::NotAList)?,
                ))),
                (Type::UInt(_), _) => Value::UInt(u64::from_le_bytes(
                    bytes.try_into().map_err(|_| Error::NotAList)?,
                )),
                (Type::Int(8), 8) => Value::Int(i64::from(bytes[0].cast_signed())),
                (Type::Int(16), 16) => Value::Int(i64::from(i16::from_le_bytes(
                    bytes.try_into().map_err(|_| Error::NotAList)?,
                ))),
                (Type::Int(32), 32) => Value::Int(i64::from(i32::from_le_bytes(
                    bytes.try_into().map_err(|_| Error::NotAList)?,
                ))),
                (Type::Int(_), _) => Value::Int(i64::from_le_bytes(
                    bytes.try_into().map_err(|_| Error::NotAList)?,
                )),
                // A width the schema declared but this match does not handle: refuse
                // rather than interpret the bytes with the wrong width.
                _ => return Err(Error::NotAList),
            })
        }
        Type::Enum(schema) => {
            // An enum list is a two-byte list, so the element is read like a `u16`. A
            // list of enums has no per-element default: the wire stores the code as-is.
            let bytes = crate::wire::element_bytes(list, index, msg)?;
            Ok(Value::Enum {
                code: u16::from_le_bytes(bytes.try_into().map_err(|_| Error::NotAList)?),
                schema,
            })
        }
        Type::Float(w) => {
            let bytes = crate::wire::element_bytes(list, index, msg)?;
            Ok(Value::Float(if *w == 32 {
                f64::from(f32::from_le_bytes(
                    bytes.try_into().map_err(|_| Error::NotAList)?,
                ))
            } else {
                f64::from_le_bytes(bytes.try_into().map_err(|_| Error::NotAList)?)
            }))
        }
        Type::Text => {
            let text = crate::wire::TextList::new(list, msg)?.get(index, budget)?;
            Ok(Value::Text(text))
        }
        Type::Data => {
            let data = crate::wire::DataList::new(list, msg)?.get(index, budget)?;
            Ok(Value::Data(data))
        }
        Type::Struct(schema) => {
            let inner = crate::wire::StructList::new(list, msg)?.get(index, budget)?;
            Ok(Value::Struct(DynamicStruct::new(inner, schema)))
        }
        Type::Group(schema) => {
            // A group cannot be a list element: it has no independent storage. Reading
            // one as a struct element would misinterpret the body.
            let _ = (schema, index, budget);
            Err(Error::NotAStruct)
        }
        Type::List(inner) => {
            let nested = crate::wire::ListList::new(list, msg)?.get(index, budget)?;
            Ok(Value::List(ListValue {
                list: nested,
                msg,
                element: inner,
            }))
        }
    }
}

/// A dynamically-typed view of a struct.
#[derive(Clone, Copy)]
pub struct DynamicStruct<'a> {
    reader: StructReader<'a, 'a>,
    schema: &'static StructSchema,
}

#[cfg(feature = "alloc")]
/// Prints the struct as the fields it holds, not the words it occupies.
///
/// A derived `Debug` would show segment ids and word indexes, which say nothing about
/// the message's content — the one thing a caller looking at a dynamic value wants.
/// Fields whose read fails print the error rather than being skipped: a value that
/// could not be produced is information, and `fmt` has no way to report it otherwise.
#[cfg(feature = "alloc")]
impl core::fmt::Debug for DynamicStruct<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let mut map = f.debug_map();
        for field in self.schema.fields {
            // A union's inactive members have no value; printing them would show
            // whatever the selected member holds.
            if field.discriminant.is_some() && self.which().ok() != Some(field.discriminant) {
                continue;
            }
            match self.get_field(field) {
                Ok(value) => {
                    map.entry(&FieldName(field.name), &Printable(value));
                }
                Err(error) => {
                    map.entry(&FieldName(field.name), &format_args!("<{error}>"));
                }
            }
        }
        map.finish()
    }
}

/// A newtype whose `Debug` is the same as its inner [`Value`]'s.
///
/// Only exists for the `alloc`-gated `Debug` impls below.
///
/// `Value` derives `Debug`, which prints the *shape* (`UInt(64)`). Inside a struct's
/// map the value is already labelled by its field name, so the variant name is noise:
/// `UInt(7)` reads as `7`.
#[cfg(feature = "alloc")]
struct Printable<'a>(Value<'a>);

/// A field name printed without the quotes `debug_map` would add.
///
/// A map key is normally a string, so `Debug` for `str` quotes it. Field names are
/// identifiers, not data: `"u8Field": 42` reads as a dict with a string key, which is
/// not what a Cap'n Proto struct is.
#[cfg(feature = "alloc")]
struct FieldName<'a>(&'a str);

#[cfg(feature = "alloc")]
impl core::fmt::Debug for FieldName<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.0)
    }
}

#[cfg(feature = "alloc")]
impl core::fmt::Debug for Printable<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match &self.0 {
            Value::Void => f.write_str("void"),
            Value::Bool(b) => write!(f, "{b}"),
            Value::UInt(v) => write!(f, "{v}"),
            Value::Int(v) => write!(f, "{v}"),
            Value::Float(v) => write!(f, "{v}"),
            Value::Text(bytes) => {
                write!(f, "{:?}", alloc::string::String::from_utf8_lossy(bytes))
            }
            Value::Data(bytes) => write!(f, "{bytes:?}"),
            Value::Capability(index) => write!(f, "capability({index})"),
            Value::AnyPointer(pointer) => {
                write!(f, "anyPointer(null={})", pointer.is_null())
            }
            Value::Struct(s) => write!(f, "{s:?}"),
            Value::List(l) => write!(f, "{l:?}"),
            // A known enumerant prints by name and an unknown one by code: the code is
            // the only thing there is to say, and hiding it would make a newer writer's
            // value look absent.
            Value::Enum { code, schema } => match schema.name_of(*code) {
                Some(name) => f.write_str(name),
                None => write!(f, "{code}"),
            },
        }
    }
}

impl<'a> DynamicStruct<'a> {
    /// Wraps a struct handle with a schema.
    #[must_use]
    pub fn new(reader: StructReader<'a, 'a>, schema: &'static StructSchema) -> Self {
        Self { reader, schema }
    }

    /// The schema backing this view.
    #[must_use]
    pub fn schema(&self) -> &'static StructSchema {
        self.schema
    }

    /// The underlying handle.
    #[must_use]
    pub fn reader(&self) -> StructReader<'a, 'a> {
        self.reader
    }

    /// The active union member's discriminant, if this struct has a union.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the discriminant slot is outside the data section.
    pub fn which(&self) -> Result<Option<u16>> {
        self.schema.which(&self.reader)
    }

    /// Reads a field by name.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the name is not in the schema.
    /// - [`Error::OutOfBounds`] when the field's slot is outside its section.
    pub fn get(&self, name: &str) -> Result<Value<'a>> {
        let field = self
            .schema
            .field(name)
            .ok_or(Error::BuildFailed("no such field in the schema"))?;
        self.get_field(field)
    }

    /// Reads a field by declaration index.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the index is out of range.
    /// - [`Error::OutOfBounds`] when the field's slot is outside its section.
    pub fn get_at(&self, index: usize) -> Result<Value<'a>> {
        let field = self
            .schema
            .field_at(index)
            .ok_or(Error::BuildFailed("field index out of range"))?;
        self.get_field(field)
    }

    /// Reads the field described by `field`.
    ///
    /// A field belonging to a union that is not active still reads (its slot exists in
    /// the message).
    ///
    /// ## A union member must be active
    ///
    /// Union members share storage, so reading an inactive member returns whatever the
    /// active one holds — a plausible number with nothing to compare against. The
    /// discriminant is therefore checked here rather than left to the caller: reporting
    /// a value that belongs to a different member is the failure mode a dynamic reader
    /// cannot make visible afterwards.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when `field` is a union member that is not selected.
    /// - [`Error::OutOfBounds`] when a data slot or pointer slot is missing.
    #[allow(clippy::too_many_lines)] // one arm per field type; splitting hides the parallel structure
    pub fn get_field(&self, field: &'static Field) -> Result<Value<'a>> {
        if let Some(expected) = field.discriminant {
            let actual = self.which()?;
            if actual != Some(expected) {
                return Err(Error::BuildFailed(
                    "field is not the active member of its union",
                ));
            }
        }
        let offset = usize::try_from(field.offset).map_err(|_| Error::OutOfBounds)?;
        // `value XOR default` applies to every data field, so the mask travels with the
        // read rather than with the type. A field with no default has a zero mask, and
        // XOR with zero is the identity — so one accessor per width serves both cases.
        let bits = field.default;
        match field.ty {
            Type::Void => Ok(Value::Void),
            Type::Interface => Ok(Value::Capability(self.reader.get_capability(offset)?)),
            Type::AnyPointer => {
                if !self.reader.is_pointer_non_null(offset) {
                    if let Some(default) = bits.pointer() {
                        return Ok(Value::AnyPointer(default.root_any_pointer()));
                    }
                }
                Ok(Value::AnyPointer(self.reader.any_pointer(offset)?))
            }
            Type::Bool => {
                let default = matches!(bits, FieldDefault::Bits(b) if b != 0);
                Ok(Value::Bool(
                    self.reader.get_bool_field_mask(offset, default),
                ))
            }
            Type::UInt(8) => Ok(Value::UInt(u64::from(
                self.reader
                    .get_u8_masked(offset, u8::try_from(bits.bits()).unwrap_or(u8::MAX)),
            ))),
            Type::UInt(16) => Ok(Value::UInt(u64::from(
                self.reader
                    .get_u16_masked(offset, u16::try_from(bits.bits()).unwrap_or(u16::MAX)),
            ))),
            Type::UInt(32) => Ok(Value::UInt(u64::from(
                self.reader
                    .get_u32_masked(offset, u32::try_from(bits.bits()).unwrap_or(u32::MAX)),
            ))),
            Type::UInt(_) => Ok(Value::UInt(self.reader.get_u64_masked(offset, bits.bits()))),
            // An enum is a `u16` code in the data section, read through the same
            // default mask a `UInt16` field uses: a schema may declare a non-zero
            // enumerant as the default, and the wire then stores `code XOR default`.
            Type::Enum(schema) => Ok(Value::Enum {
                code: self
                    .reader
                    .get_u16_masked(offset, u16::try_from(bits.bits()).unwrap_or(u16::MAX)),
                schema,
            }),
            // A signed field is stored as the unsigned bit pattern of its width, so the
            // mask applies at that width and the conversion happens afterwards.
            Type::Int(8) => Ok(Value::Int(i64::from(
                self.reader
                    .get_u8_masked(offset, u8::try_from(bits.bits()).unwrap_or(u8::MAX))
                    .cast_signed(),
            ))),
            Type::Int(16) => Ok(Value::Int(i64::from(
                self.reader
                    .get_u16_masked(offset, u16::try_from(bits.bits()).unwrap_or(u16::MAX))
                    .cast_signed(),
            ))),
            Type::Int(32) => Ok(Value::Int(i64::from(
                self.reader
                    .get_u32_masked(offset, u32::try_from(bits.bits()).unwrap_or(u32::MAX))
                    .cast_signed(),
            ))),
            Type::Int(_) => Ok(Value::Int(
                self.reader
                    .get_u64_masked(offset, bits.bits())
                    .cast_signed(),
            )),
            Type::Float(32) => Ok(Value::Float(f64::from(
                self.reader
                    .get_f32_masked(offset, u32::try_from(bits.bits()).unwrap_or(u32::MAX)),
            ))),
            Type::Float(_) => Ok(Value::Float(
                self.reader.get_f64_masked(offset, bits.bits()),
            )),
            Type::Text => {
                // An absent pointer means the declared default, not an empty string —
                // the same rule the generated accessor follows.
                if !self.reader.is_pointer_non_null(offset) {
                    if let Some(bytes) = bits.bytes() {
                        return Ok(Value::Text(bytes));
                    }
                }
                // `get_text` needs a budget, and dynamic reads have none of their own,
                // so an unlimited one is used: the caller already chose how much to trust
                // the message by constructing the reader.
                let mut budget = Budget::new(usize::MAX);
                Ok(Value::Text(self.reader.get_text(offset, &mut budget)?))
            }
            Type::Data => {
                if !self.reader.is_pointer_non_null(offset) {
                    if let Some(bytes) = bits.bytes() {
                        return Ok(Value::Data(bytes));
                    }
                }
                let mut budget = Budget::new(usize::MAX);
                Ok(Value::Data(self.reader.get_data(offset, &mut budget)?))
            }
            Type::Struct(schema) => {
                // An absent pointer is the declared default: read the object out of its
                // `static` message instead of reporting an empty struct.
                if !self.reader.is_pointer_non_null(offset) {
                    if let Some(default) = bits.pointer() {
                        let mut budget = Budget::new(usize::MAX);
                        let inner = default.root(&mut budget)?;
                        return Ok(Value::Struct(DynamicStruct::new(inner, schema)));
                    }
                }
                let mut budget = Budget::new(usize::MAX);
                let inner = self.reader.get_struct(offset, &mut budget)?;
                Ok(Value::Struct(DynamicStruct::new(inner, schema)))
            }
            Type::Group(schema) => {
                // A group shares this struct's storage: the same handle, a different
                // schema, and no pointer is followed.
                Ok(Value::Struct(DynamicStruct::new(self.reader, schema)))
            }
            Type::List(element) => {
                let mut budget = Budget::new(usize::MAX);
                // A default list lives in its own message, so both the body and the
                // message handed to `ListValue` come from the default.
                if !self.reader.is_pointer_non_null(offset) {
                    if let Some(default) = bits.pointer() {
                        let list = default.root_list(&mut budget)?;
                        return Ok(Value::List(ListValue {
                            list: list.list_body(),
                            msg: list.message(),
                            element,
                        }));
                    }
                }
                let list = self.reader.get_primitive_list(offset, &mut budget)?;
                Ok(Value::List(ListValue {
                    list,
                    msg: self.reader.message(),
                    element,
                }))
            }
        }
    }
}

/// A struct being written through its schema.
///
/// The mirror of [`DynamicStruct`]: a generated accessor knows its field offsets because
/// they are compiled in, and this applies the same offsets from data instead. Both
/// follow the `value XOR default` rule and both select a union member before writing it.
///
/// Gated on `alloc` like every other builder: writing a struct needs an
/// `Allocator`, and the no-allocator build has no `Arena` to write into.
#[cfg(feature = "alloc")]
#[derive(Clone, Copy)]
pub struct DynamicStructBuilder {
    builder: crate::message::StructBuilder,
    schema: &'static StructSchema,
}

#[cfg(feature = "alloc")]
impl core::fmt::Debug for DynamicStructBuilder {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("DynamicStructBuilder")
            .field("schema", &self.schema.name)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "alloc")]
impl DynamicStructBuilder {
    /// Wraps a struct handle with a schema.
    #[must_use]
    pub fn new(builder: crate::message::StructBuilder, schema: &'static StructSchema) -> Self {
        Self { builder, schema }
    }

    /// The schema backing this view.
    #[must_use]
    pub fn schema(&self) -> &'static StructSchema {
        self.schema
    }

    /// The underlying handle, for reads through the generated-style accessors.
    #[must_use]
    pub fn builder(&self) -> crate::message::StructBuilder {
        self.builder
    }

    /// Which union member is selected, if this struct has a union.
    ///
    /// # Errors
    /// [`Error::OutOfBounds`] when the discriminant slot is outside the data section.
    pub fn which<A: crate::message::Allocator>(
        &self,
        arena: &mut crate::message::arena::Arena<A>,
    ) -> Result<Option<u16>> {
        let Some(offset) = self.schema.discriminant_offset else {
            return Ok(None);
        };
        Ok(Some(self.builder.get_u16(arena, offset as usize)?))
    }

    /// Writes `value` to the field called `name`.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the name is not in the schema, or when `value`'s
    ///   variant does not match the field's type.
    /// - [`Error::OutOfBounds`] when the field's slot is outside its section.
    pub fn set<A: crate::message::Allocator>(
        &self,
        arena: &mut crate::message::arena::Arena<A>,
        name: &str,
        value: &Value<'_>,
    ) -> Result<()> {
        let field = self
            .schema
            .field(name)
            .ok_or(Error::BuildFailed("no such field in the schema"))?;
        self.set_field(arena, field, value)
    }

    /// Writes `value` to `field`.
    ///
    /// ## Union members are selected first
    ///
    /// A union member's write has to set the discriminant before the value, or the reader
    /// sees a different member than the one written. The check happens here rather than
    /// in the caller because this is where the schema and the handle meet.
    ///
    /// # Errors
    /// [`Error::BuildFailed`] when `value`'s variant does not match the field's type.
    #[allow(clippy::too_many_lines)] // one arm per field type, like `get_field`
    pub fn set_field<A: crate::message::Allocator>(
        &self,
        arena: &mut crate::message::arena::Arena<A>,
        field: &'static Field,
        value: &Value<'_>,
    ) -> Result<()> {
        if let Some(discriminant) = field.discriminant {
            let offset = self.schema.discriminant_offset.ok_or(Error::BuildFailed(
                "schema has a union field but no discriminant",
            ))?;
            self.builder.set_u16(arena, offset as usize, discriminant)?;
        }

        let offset = usize::try_from(field.offset).map_err(|_| Error::OutOfBounds)?;
        let bits = field.default;
        match (&field.ty, value) {
            (Type::Void, Value::Void) => Ok(()),
            // A bool's default is a bit, so the mask is `true` when the default bit is set.
            (Type::Bool, Value::Bool(v)) => {
                let default = matches!(bits, FieldDefault::Bits(b) if b != 0);
                self.builder.set_bool_field_mask(arena, offset, *v, default)
            }
            (Type::UInt(8), Value::UInt(v)) => self.builder.set_u8_masked(
                arena,
                offset,
                u8::try_from(*v).map_err(|_| Error::BuildFailed("value does not fit UInt8"))?,
                u8::try_from(bits.bits()).unwrap_or(u8::MAX),
            ),
            (Type::UInt(16), Value::UInt(v)) => self.builder.set_u16_masked(
                arena,
                offset,
                u16::try_from(*v).map_err(|_| Error::BuildFailed("value does not fit UInt16"))?,
                u16::try_from(bits.bits()).unwrap_or(u16::MAX),
            ),
            (Type::UInt(32), Value::UInt(v)) => self.builder.set_u32_masked(
                arena,
                offset,
                u32::try_from(*v).map_err(|_| Error::BuildFailed("value does not fit UInt32"))?,
                u32::try_from(bits.bits()).unwrap_or(u32::MAX),
            ),
            (Type::UInt(_), Value::UInt(v)) => {
                self.builder.set_u64_masked(arena, offset, *v, bits.bits())
            }
            // An enum is a `u16` code: the write is an integer write with the field's
            // default mask, exactly like `UInt16`. A code the schema does not name is
            // written as given — the sender may know an enumerant this build does not,
            // and refusing it would make schema evolution one-way.
            (Type::Enum(_), Value::Enum { code, .. }) => self.builder.set_u16_masked(
                arena,
                offset,
                *code,
                u16::try_from(bits.bits()).unwrap_or(u16::MAX),
            ),
            // A bare `UInt` is accepted too: a caller that only has the code (from a
            // message read by an older build, say) should not have to look up a schema.
            (Type::Enum(_), Value::UInt(v)) => self.builder.set_u16_masked(
                arena,
                offset,
                u16::try_from(*v)
                    .map_err(|_| Error::BuildFailed("enum code does not fit UInt16"))?,
                u16::try_from(bits.bits()).unwrap_or(u16::MAX),
            ),
            // A signed field stores its unsigned bit pattern, so the mask applies at that
            // width and the conversion happens on the way in.
            // A signed value's wire form is its two's-complement bit pattern at the
            // field's own width, so the narrowing happens before the mask. Each width
            // needs its own arm: a `u64` write into a 32-bit slot would land past the
            // field and clobber its neighbour.
            (Type::Int(8), Value::Int(v)) => {
                let narrowed =
                    i8::try_from(*v).map_err(|_| Error::BuildFailed("value does not fit Int8"))?;
                self.builder.set_u8_masked(
                    arena,
                    offset,
                    narrowed.cast_unsigned(),
                    u8::try_from(bits.bits()).unwrap_or(u8::MAX),
                )
            }
            (Type::Int(16), Value::Int(v)) => {
                let narrowed = i16::try_from(*v)
                    .map_err(|_| Error::BuildFailed("value does not fit Int16"))?;
                self.builder.set_u16_masked(
                    arena,
                    offset,
                    narrowed.cast_unsigned(),
                    u16::try_from(bits.bits()).unwrap_or(u16::MAX),
                )
            }
            (Type::Int(32), Value::Int(v)) => {
                let narrowed = i32::try_from(*v)
                    .map_err(|_| Error::BuildFailed("value does not fit Int32"))?;
                self.builder.set_u32_masked(
                    arena,
                    offset,
                    narrowed.cast_unsigned(),
                    u32::try_from(bits.bits()).unwrap_or(u32::MAX),
                )
            }
            (Type::Int(_), Value::Int(v)) => {
                self.builder
                    .set_u64_masked(arena, offset, (*v).cast_unsigned(), bits.bits())
            }
            (Type::Float(32), Value::Float(v)) => {
                // A 32-bit field takes the value narrowed; the loss is the caller's
                // choice, the same as passing an `f64` to a generated `set_f32`.
                #[allow(clippy::cast_possible_truncation)]
                let narrowed = *v as f32;
                self.builder.set_f32_masked(
                    arena,
                    offset,
                    narrowed,
                    u32::try_from(bits.bits()).unwrap_or(u32::MAX),
                )
            }
            (Type::Float(_), Value::Float(v)) => {
                self.builder.set_f64_masked(arena, offset, *v, bits.bits())
            }
            (Type::Text, Value::Text(bytes)) => {
                // Written as an empty string when the bytes are empty: a null pointer
                // would read back as the *default*, which is a different value.
                self.builder.set_text(
                    arena,
                    offset,
                    core::str::from_utf8(bytes)
                        .map_err(|_| Error::BuildFailed("text is not UTF-8"))?,
                )
            }
            (Type::Data, Value::Data(bytes)) => self.builder.set_data(arena, offset, bytes),
            (Type::Struct(_) | Type::Group(_), Value::Struct(inner)) => {
                write_struct_into(&self.builder, arena, offset, inner, field.ty)
            }
            (Type::Interface, Value::Capability(index)) => {
                self.builder.set_capability(arena, offset, *index)
            }
            (Type::AnyPointer, Value::AnyPointer(source)) => {
                self.builder.set_any_pointer(arena, offset, source)
            }
            // A list needs its element count before the elements, and the source may be
            // any length, so it is a copy rather than a reference.
            (Type::List(element), Value::List(source)) => {
                copy_list_into(&self.builder, arena, offset, element, source)
            }
            _ => Err(Error::BuildFailed("value does not match the field's type")),
        }
    }

    /// Selects a union member without writing a value.
    ///
    /// A `Void` arm has no storage of its own: selecting it *is* the write. Without
    /// this a dynamic caller could only express the arms that carry data.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the field is not a union member.
    /// - [`Error::OutOfBounds`] when the discriminant slot is outside the data section.
    pub fn set_which<A: crate::message::Allocator>(
        &self,
        arena: &mut crate::message::arena::Arena<A>,
        field: &'static Field,
    ) -> Result<()> {
        let Some(discriminant) = field.discriminant else {
            return Err(Error::BuildFailed("field is not a union member"));
        };
        let offset = self
            .schema
            .discriminant_offset
            .ok_or(Error::BuildFailed("schema has no discriminant"))?;
        self.builder.set_u16(arena, offset as usize, discriminant)
    }

    /// Allocates field `field` as a nested struct and returns a view of it.
    ///
    /// ## Why dynamic writing needs `init`
    ///
    /// [`Self::set`] writes a *value*, which for a struct means copying a complete one
    /// from somewhere else. A caller that fills fields incrementally — a random data
    /// generator, a schema-driven editor — has no complete value to hand over, so it
    /// needs the allocation and the handle separately.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the field is not a struct or group.
    /// - [`Error::OutOfBounds`] when the slot is outside its section.
    pub fn init_struct<A: crate::message::Allocator>(
        &self,
        arena: &mut crate::message::arena::Arena<A>,
        field: &'static Field,
    ) -> Result<Self> {
        let (schema, offset) = match field.ty {
            // A group has no storage of its own: the parent handle *is* the group's
            // storage, viewed through the group's schema.
            Type::Group(schema) => {
                return Ok(Self::new(self.builder, schema));
            }
            Type::Struct(schema) => (schema, Self::field_offset(field)?),
            _ => return Err(Error::NotAStruct),
        };
        self.select_if_union(arena, field)?;
        let child =
            self.builder
                .init_struct(arena, offset, schema.data_words, schema.pointer_count)?;
        Ok(Self::new(child, schema))
    }

    /// Allocates field `field` as a list and returns the raw body to fill.
    ///
    /// The element type decides the allocation: a struct list needs its element shape,
    /// a primitive list its width, and a pointer list one word per element.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the field is not a list.
    /// - [`Error::OutOfBounds`] when the slot is outside its section.
    pub fn init_list<A: crate::message::Allocator>(
        &self,
        arena: &mut crate::message::arena::Arena<A>,
        field: &'static Field,
        count: usize,
    ) -> Result<crate::wire::ListBody> {
        let Type::List(element) = field.ty else {
            return Err(Error::NotAList);
        };
        let offset = Self::field_offset(field)?;
        self.select_if_union(arena, field)?;
        if let Type::Struct(schema) = element {
            return self.builder.init_struct_list(
                arena,
                offset,
                count,
                schema.data_words,
                schema.pointer_count,
            );
        }
        self.builder
            .init_list(arena, offset, element.element_size(), count)
    }

    /// Writes text into `field` and returns nothing: text is a whole value, so there is
    /// no separate initialization step. Present for symmetry with
    /// [`Self::init_struct`] and [`Self::init_list`].
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when the field is not `Text`.
    /// - [`Error::OutOfBounds`] when the slot is outside its section.
    pub fn init_text<A: crate::message::Allocator>(
        &self,
        arena: &mut crate::message::arena::Arena<A>,
        field: &'static Field,
        text: &str,
    ) -> Result<()> {
        if !matches!(field.ty, Type::Text) {
            return Err(Error::NotAText);
        }
        let offset = Self::field_offset(field)?;
        self.select_if_union(arena, field)?;
        self.builder.set_text(arena, offset, text)
    }

    /// Writes one element of a list that `init_list` or [`Self::init_list_element`]
    /// allocated.
    ///
    /// The destination body carries the element type, so this is the write counterpart
    /// of [`ListValue::get`]: the same `Type` decides how the element is encoded.
    ///
    /// # Errors
    /// - [`Error::BuildFailed`] when `value`'s variant does not match the element type.
    /// - [`Error::OutOfBounds`] when `index` is past the list.
    pub fn set_list_element<A: crate::message::Allocator>(
        &self,
        arena: &mut crate::message::arena::Arena<A>,
        list: crate::wire::ListBody,
        index: usize,
        element: &'static Type,
        value: &Value<'_>,
    ) -> Result<()> {
        match (element, value) {
            (Type::Void, Value::Void) => Ok(()),
            (Type::Bool, Value::Bool(v)) => {
                self.builder.set_bool_list_element(arena, list, index, *v)
            }
            (Type::UInt(8), Value::UInt(v)) => {
                let bytes = u8::try_from(*v)
                    .map_err(|_| Error::BuildFailed("value does not fit UInt8"))?
                    .to_le_bytes();
                self.builder
                    .set_primitive_list_element(arena, list, index, &bytes)
            }
            (Type::UInt(16), Value::UInt(v)) => {
                let bytes = u16::try_from(*v)
                    .map_err(|_| Error::BuildFailed("value does not fit UInt16"))?
                    .to_le_bytes();
                self.builder
                    .set_primitive_list_element(arena, list, index, &bytes)
            }
            (Type::UInt(32), Value::UInt(v)) => {
                let bytes = u32::try_from(*v)
                    .map_err(|_| Error::BuildFailed("value does not fit UInt32"))?
                    .to_le_bytes();
                self.builder
                    .set_primitive_list_element(arena, list, index, &bytes)
            }
            (Type::UInt(_), Value::UInt(v)) => {
                self.builder
                    .set_primitive_list_element(arena, list, index, &v.to_le_bytes())
            }
            (Type::Int(8), Value::Int(v)) => {
                let narrowed =
                    i8::try_from(*v).map_err(|_| Error::BuildFailed("value does not fit Int8"))?;
                self.builder
                    .set_primitive_list_element(arena, list, index, &narrowed.to_le_bytes())
            }
            (Type::Int(16), Value::Int(v)) => {
                let narrowed = i16::try_from(*v)
                    .map_err(|_| Error::BuildFailed("value does not fit Int16"))?;
                self.builder
                    .set_primitive_list_element(arena, list, index, &narrowed.to_le_bytes())
            }
            (Type::Int(32), Value::Int(v)) => {
                let narrowed = i32::try_from(*v)
                    .map_err(|_| Error::BuildFailed("value does not fit Int32"))?;
                self.builder
                    .set_primitive_list_element(arena, list, index, &narrowed.to_le_bytes())
            }
            (Type::Int(_), Value::Int(v)) => {
                self.builder
                    .set_primitive_list_element(arena, list, index, &v.to_le_bytes())
            }
            (Type::Float(32), Value::Float(v)) => {
                // A 32-bit element takes the value narrowed, the same as a `set_f32`.
                #[allow(clippy::cast_possible_truncation)]
                let narrowed = *v as f32;
                self.builder
                    .set_primitive_list_element(arena, list, index, &narrowed.to_le_bytes())
            }
            (Type::Float(_), Value::Float(v)) => {
                self.builder
                    .set_primitive_list_element(arena, list, index, &v.to_le_bytes())
            }
            // An enum element is a `u16` code on the wire.
            (Type::Enum(_), Value::Enum { code, .. }) => {
                self.builder
                    .set_primitive_list_element(arena, list, index, &code.to_le_bytes())
            }
            (Type::Enum(_), Value::UInt(v)) => {
                let code = u16::try_from(*v)
                    .map_err(|_| Error::BuildFailed("enum code does not fit UInt16"))?;
                self.builder
                    .set_primitive_list_element(arena, list, index, &code.to_le_bytes())
            }
            (Type::Text, Value::Text(bytes)) => self.builder.set_pointer_list_text(
                arena,
                list,
                index,
                core::str::from_utf8(bytes).map_err(|_| Error::BuildFailed("text is not UTF-8"))?,
            ),
            (Type::Data, Value::Data(bytes)) => self
                .builder
                .set_pointer_list_data(arena, list, index, bytes),
            _ => Err(Error::BuildFailed(
                "value does not match the element's type",
            )),
        }
    }

    /// Allocates element `index` of a pointer list as a nested list of `count` elements
    /// and returns its body.
    ///
    /// # Errors
    /// - [`Error::NotAList`] when this is not a pointer list.
    /// - [`Error::OutOfBounds`] when `index` is past the list.
    pub fn init_list_element<A: crate::message::Allocator>(
        &self,
        arena: &mut crate::message::arena::Arena<A>,
        list: crate::wire::ListBody,
        index: usize,
        element: &'static Type,
        count: usize,
    ) -> Result<crate::wire::ListBody> {
        match element {
            // A struct element needs the tag's element shape, which is why this is a
            // separate call from the primitive case.
            Type::Struct(schema) => self.builder.init_struct_list_element(
                arena,
                list,
                index,
                count,
                schema.data_words,
                schema.pointer_count,
            ),
            other => self.builder.init_pointer_list_element(
                arena,
                list,
                index,
                other.element_size(),
                count,
            ),
        }
    }

    /// A dynamic view of element `index` of a struct list.
    ///
    /// # Errors
    /// - [`Error::NotAStruct`] when `list`'s elements are not structs.
    /// - [`Error::OutOfBounds`] when `index` is past the list.
    pub fn struct_element(
        &self,
        list: crate::wire::ListBody,
        index: usize,
        schema: &'static StructSchema,
    ) -> Result<Self> {
        let child = self.builder.get_struct_element(list, index)?;
        Ok(Self::new(child, schema))
    }

    /// The data/pointer slot index a field addresses.
    fn field_offset(field: &'static Field) -> Result<usize> {
        usize::try_from(field.offset).map_err(|_| Error::OutOfBounds)
    }

    /// Selects `field`'s union member, when it is one, before writing it.
    fn select_if_union<A: crate::message::Allocator>(
        &self,
        arena: &mut crate::message::arena::Arena<A>,
        field: &'static Field,
    ) -> Result<()> {
        if field.discriminant.is_some() {
            self.set_which(arena, field)?;
        }
        Ok(())
    }
}

/// Copies a dynamic struct into a freshly initialized field.
///
/// A struct field is inline storage, not a pointer, so "setting" one means allocating it
/// at the field's shape and writing every field — there is no way to point at another
/// message's struct.
#[cfg(feature = "alloc")]
fn write_struct_into<A: crate::message::Allocator>(
    parent: &crate::message::StructBuilder,
    arena: &mut crate::message::arena::Arena<A>,
    offset: usize,
    source: &DynamicStruct<'_>,
    ty: Type,
) -> Result<()> {
    // A group shares the parent's storage rather than owning an inline body, so it is
    // written field by field through the same handle.
    let target_schema = match ty {
        Type::Group(schema) => {
            let view = DynamicStructBuilder::new(*parent, schema);
            for field in schema.fields {
                if field.discriminant.is_some() && source.which().ok() != Some(field.discriminant) {
                    continue;
                }
                view.set_field(arena, field, &source.get_field(field)?)?;
            }
            return Ok(());
        }
        Type::Struct(schema) => schema,
        _ => return Err(Error::NotAStruct),
    };
    let data_words = target_schema.data_words;
    let pointer_count = target_schema.pointer_count;
    let child = parent.init_struct(arena, offset, data_words, pointer_count)?;
    copy_struct_body_fields(&child, arena, source, target_schema)
}

/// Writes every field of `source` into `child`, which must have `schema`'s shape.
#[cfg(feature = "alloc")]
fn copy_struct_body_fields<A: crate::message::Allocator>(
    child: &crate::message::StructBuilder,
    arena: &mut crate::message::arena::Arena<A>,
    source: &DynamicStruct<'_>,
    schema: &'static StructSchema,
) -> Result<()> {
    let target = DynamicStructBuilder::new(*child, schema);
    for field in schema.fields {
        if field.discriminant.is_some() && source.which().ok() != Some(field.discriminant) {
            continue;
        }
        let value = source.get_field(field)?;
        target.set_field(arena, field, &value)?;
    }
    Ok(())
}

/// Copies a dynamic list into a freshly allocated field.
///
/// The destination is allocated at the source's length and element size, then each
/// element is written. A list cannot be shared between messages: its elements are
/// pointers into the source, which mean nothing in the destination.
#[cfg(feature = "alloc")]
fn copy_list_into<A: crate::message::Allocator>(
    parent: &crate::message::StructBuilder,
    arena: &mut crate::message::arena::Arena<A>,
    offset: usize,
    element: &'static Type,
    source: &ListValue<'_>,
) -> Result<()> {
    let count = source.len();
    match element {
        // A pointer-element list has one slot per element, and each is filled afterwards.
        Type::Struct(schema) => {
            let list = parent.init_struct_list(
                arena,
                offset,
                count,
                schema.data_words,
                schema.pointer_count,
            )?;
            let target_schema = schema;
            for index in 0..count {
                let value = source.get(index, &mut Budget::new(usize::MAX))?;
                let Value::Struct(inner) = value else {
                    return Err(Error::NotAStruct);
                };
                let child = parent.get_struct_element(list, index)?;
                copy_struct_body_fields(&child, arena, &inner, target_schema)?;
            }
            Ok(())
        }
        Type::Text => {
            let list = parent.init_list(arena, offset, crate::wire::ElementSize::Pointer, count)?;
            for index in 0..count {
                let value = source.get(index, &mut Budget::new(usize::MAX))?;
                let Value::Text(bytes) = value else {
                    return Err(Error::NotAText);
                };
                parent.set_pointer_list_text(
                    arena,
                    list,
                    index,
                    core::str::from_utf8(bytes)
                        .map_err(|_| Error::BuildFailed("text is not UTF-8"))?,
                )?;
            }
            Ok(())
        }
        Type::Data => {
            let list = parent.init_list(arena, offset, crate::wire::ElementSize::Pointer, count)?;
            for index in 0..count {
                let value = source.get(index, &mut Budget::new(usize::MAX))?;
                let Value::Data(bytes) = value else {
                    return Err(Error::NotAList);
                };
                parent.set_pointer_list_data(arena, list, index, bytes)?;
            }
            Ok(())
        }
        Type::Interface => {
            let list = parent.init_list(arena, offset, crate::wire::ElementSize::Pointer, count)?;
            for index in 0..count {
                let value = source.get(index, &mut Budget::new(usize::MAX))?;
                let Value::Capability(index_value) = value else {
                    return Err(Error::NotACapability);
                };
                parent.set_pointer_list_capability(arena, list, index, index_value)?;
            }
            Ok(())
        }
        Type::AnyPointer => {
            let list = parent.init_list(arena, offset, crate::wire::ElementSize::Pointer, count)?;
            for index in 0..count {
                let value = source.get(index, &mut Budget::new(usize::MAX))?;
                let Value::AnyPointer(pointer) = value else {
                    return Err(Error::NotAList);
                };
                parent.set_pointer_list_any_pointer(arena, list, index, &pointer)?;
            }
            Ok(())
        }
        // A primitive element has a wire width the setter can write directly.
        _ => {
            let size = element.element_size();
            let list = parent.init_list(arena, offset, size, count)?;
            for index in 0..count {
                let value = source.get(index, &mut Budget::new(usize::MAX))?;
                let bytes = primitive_bytes(&value)?;
                parent.set_primitive_list_element(arena, list, index, &bytes)?;
            }
            Ok(())
        }
    }
}

/// A scalar [`Value`] as the little-endian bytes a primitive element writer takes.
#[cfg(feature = "alloc")]
fn primitive_bytes(value: &Value<'_>) -> Result<[u8; 8]> {
    let mut out = [0u8; 8];
    let width = match value {
        Value::Bool(v) => {
            out[0] = u8::from(*v);
            1
        }
        Value::UInt(v) => {
            out[..8].copy_from_slice(&v.to_le_bytes());
            8
        }
        Value::Int(v) => {
            out[..8].copy_from_slice(&v.to_le_bytes());
            8
        }
        Value::Float(v) => {
            out[..8].copy_from_slice(&v.to_le_bytes());
            8
        }
        _ => return Err(Error::NotAList),
    };
    out[..width].try_into().map_err(|_| Error::OutOfBounds)
}

/// Reads the root of `reader` through `schema`.
///
/// # Errors
/// Propagates traversal errors from [`Reader::root`].
pub fn read_root<'a>(
    reader: &'a Reader<'a>,
    schema: &'static StructSchema,
    budget: &mut Budget,
) -> Result<DynamicStruct<'a>> {
    let root = reader.root(budget)?;
    Ok(DynamicStruct::new(root, schema))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_lookup_by_name_and_index() {
        static TEXT: Type = Type::Text;
        static FIELDS: &[Field] = &[
            Field {
                name: "id",
                offset: 0,
                ty: Type::UInt(32),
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
                name: "items",
                offset: 1,
                ty: Type::List(&TEXT),
                discriminant: None,
                default: FieldDefault::Zero,
                annotations: &[],
            },
        ];
        static SCHEMA: StructSchema = StructSchema {
            name: "Test",
            data_words: 1,
            pointer_count: 3,
            discriminant_offset: None,
            fields: FIELDS,
        };

        assert_eq!(SCHEMA.field("id").map(|f| f.name), Some("id"));
        assert_eq!(SCHEMA.field("nope").map(|f| f.name), None);
        assert_eq!(SCHEMA.field_at(2).map(|f| f.name), Some("items"));
        assert_eq!(SCHEMA.field_at(3).map(|f| f.name), None);
    }

    #[test]
    fn type_widths_and_sections() {
        assert_eq!(Type::UInt(16).data_bits(), Some(16));
        assert_eq!(Type::Bool.data_bits(), Some(1));
        assert!(Type::Text.is_pointer());
        assert!(!Type::UInt(32).is_pointer());
        assert_eq!(Type::UInt(16).element_size(), ElementSize::TwoBytes);
        assert_eq!(Type::Text.element_size(), ElementSize::Pointer);
    }
}
