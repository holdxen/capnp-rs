//! A minimal, read-only model of `schema.capnp`'s `CodeGeneratorRequest`.
//!
//! `capnpc` receives a serialized `CodeGeneratorRequest` from the `capnp` tool. That
//! message is ordinary Cap'n Proto data, so this crate parses it with its own runtime
//! rather than depending on generated bindings — which is also what makes the whole
//! pipeline testable without the C++ binary: a request can be built by hand.
//!
//! Only the parts code generation needs are modelled: node identity, struct layout,
//! field slot offsets and types.

use capnp::error::{Error, Result};
use capnp::message::{Budget, Reader};

/// A budget with no word limit and a nesting limit deep enough for schema graphs.
///
/// Schema structures nest several levels (request -> node list -> node -> field list
/// -> field -> type -> element type -> ...), so the reader's default 64 is not
/// enough headroom for arbitrary schemas.
fn budget() -> Budget {
    Budget::with_nesting(usize::MAX, 1000)
}
use capnp::wire::ElementSize;

/// A parsed `CodeGeneratorRequest`.
///
/// Borrows the message it was parsed from. Callers keep the [`Reader`] and this
/// view side by side:
///
/// ```no_run
/// # fn main() -> capnpc::Result<()> {
/// # let bytes: &[u8] = &[];
/// use capnp::message::Reader;
/// let reader = Reader::new(bytes)?;
/// let request = capnpc::schema::Request::read(&reader)?;
/// # let _ = request;
/// # Ok(())
/// # }
/// ```
///
/// `no_run` rather than `ignore`: the example cannot execute without a real
/// `CodeGeneratorRequest`, but it must still *compile*, or the signature above is
/// free to drift out of date without anyone noticing.
pub struct Request<'m, 'a> {
    /// Retained so the handle below stays valid, and as the entry point for schema
    /// fields this stage does not read yet.
    #[allow(dead_code)]
    msg: &'m Reader<'a>,
    root: capnp::message::StructReader<'m, 'a>,
}

/// Field ordinal slots in `CodeGeneratorRequest`, from `schema.capnp`.
#[allow(dead_code)] // documents the full wire layout; not every slot is read yet
mod request_field {
    pub const NODES: usize = 0;
    pub const REQUESTED_FILES: usize = 1;
    pub const CAPNP_VERSION: usize = 2;
    pub const SOURCE_INFO: usize = 3;
}

/// Data- and pointer-section slots of `Node`.
///
/// These are **section offsets**, not field ordinals. `schema.capnp` gives each field
/// a `offset` in the section it lives in; the ordinals (`@0`, `@13`, ...) are only
/// declaration order. Mixing them up reads the wrong slot.
#[allow(dead_code)] // documents the full wire layout; not every slot is read yet
mod node_field {
    /// Data slot 0 (low half): the node id.
    pub const ID: usize = 0;
    /// Data slot 0 (next 32 bits): `displayNamePrefixLength`.
    pub const DISPLAY_NAME_PREFIX_LENGTH: usize = 2;
    /// Data slot 1 (low half): `scopeId`.
    pub const SCOPE_ID: usize = 3;
    /// Union discriminant of `Node.which`, in data slot 6.
    pub const WHICH: usize = 6;
    /// Data slot 3.
    pub const DATA_WORD_COUNT: usize = 7;
    /// Data slot 6 (low half), as the compiler lays it out for this version.
    pub const POINTER_COUNT: usize = 12;
    /// Data slot 15 (low half): number of union discriminants.
    pub const DISCRIMINANT_COUNT: usize = 15;
    /// Data slot 8 (`u32`): discriminant offset, in `u16` units.
    pub const DISCRIMINANT_OFFSET: usize = 8;
    /// Bit 224 of the data section: `struct.isGroup`.
    pub const IS_GROUP_BIT: usize = 224;

    /// Pointer slot 0: `displayName`.
    pub const DISPLAY_NAME: usize = 0;
    /// Pointer slot 1: `nestedNodes`.
    pub const NESTED_NODES: usize = 1;
    /// Pointer slot 2: `annotations`.
    pub const ANNOTATIONS: usize = 2;
    /// Pointer slot 3: `struct.fields`.
    pub const FIELDS: usize = 3;
    /// Pointer slot 3: `enum.enumerants`. It shares this slot with `struct.fields` and
    /// `interface.methods`: `Node`'s kind-specific groups are a union, so they all live
    /// in the same word.
    pub const ENUMERANTS: usize = 3;
    /// Pointer slot 3: `interface.methods`, sharing the union word above.
    pub const METHODS: usize = 3;
    /// Pointer slot 4: `interface.superclasses`.
    pub const SUPERCLASSES: usize = 4;
    /// Pointer slot 3: `const.type`, sharing the kind-specific union word.
    pub const CONST_TYPE: usize = 3;
    /// Pointer slot 4: `const.value`.
    pub const CONST_VALUE: usize = 4;
    /// Pointer slot 5: `parameters` (generic type parameters).
    pub const PARAMETERS: usize = 5;
}

/// Data- and pointer-section slots of `Node.Parameter`.
mod parameter_field {
    /// Pointer slot 0: the parameter's name.
    pub const NAME: usize = 0;
}

/// Data- and pointer-section slots of `Brand` and its groups.
mod brand_field {
    /// Pointer slot 0: `Brand.scopes`.
    pub const SCOPES: usize = 0;
    /// Data slot 0: `Brand.Scope.scopeId`.
    pub const SCOPE_ID: usize = 0;
    /// Pointer slot 0: `Brand.Scope.bind` (list of Binding).
    pub const BIND: usize = 0;
    /// Pointer slot 0: `Brand.Binding.type`.
    pub const BINDING_TYPE: usize = 0;
}

/// Data- and pointer-section slots of `Field`.
#[allow(dead_code)] // documents the full wire layout; not every slot is read yet
mod field_field {
    /// Data slot 0, read as `u16`: the first 16-bit element of word 0.
    pub const CODE_ORDER: usize = 0;
    /// Data slot 1 read as `u16` with a `0xffff` default mask. Reading it *as u16*
    /// addresses the first 16-bit element of that word, which is what the compiler
    /// emits for this field.
    pub const DISCRIMINANT_VALUE: usize = 1;
    /// Data slot 1 read as `u32`: `slot.offset`.
    ///
    /// `slot` is a group, so its members are addressed relative to `Field` itself;
    /// `offset` shares slot 1 with the `u16` view used by `discriminantValue`.
    pub const OFFSET: usize = 1;

    /// Pointer slot 0: `name`.
    pub const NAME: usize = 0;
    /// Pointer slot 1: `annotations`.
    pub const ANNOTATIONS: usize = 1;
    /// Pointer slot 2: `slot.type`.
    pub const TYPE: usize = 2;
    /// Pointer slot 3: `slot.defaultValue`.
    pub const DEFAULT_VALUE: usize = 3;
    /// Data slot 4, read as `u16`: the `slot`/`group` union discriminant.
    pub const WHICH: usize = 4;
    /// Data slot 2, read as `u64`: `group.typeId`, only meaningful when `WHICH` is 1.
    pub const GROUP_TYPE_ID: usize = 2;
}

/// Data- and pointer-section slots of `Annotation`.
mod annotation_field {
    /// Data slot 0 (full word): the annotation node's id.
    pub const ID: usize = 0;
    /// Pointer slot 0: `value`.
    ///
    /// `Annotation` declares `id @0`, `value @1`, `brand @2`, and pointer slots follow
    /// *declaration* order: `value` takes slot 0 and `brand` slot 1. Reading slot 1
    /// therefore returns the brand — usually null — and every annotation looked like a
    /// zero value.
    pub const VALUE: usize = 0;
    /// Pointer slot 1: `brand`.
    ///
    /// Not read: a brand on an annotation *use* is only meaningful for a schema that
    /// parameterizes the annotated scope, which no schema this generator accepts does.
    #[allow(dead_code)]
    pub const BRAND: usize = 1;
}

/// Data- and pointer-section slots of `Enumerant`.
#[allow(dead_code)] // documents the full wire layout; not every slot is read yet
mod enumerant_field {
    /// Data slot 0: `codeOrder`.
    pub const CODE_ORDER: usize = 0;
    /// Pointer slot 0: `name`.
    pub const NAME: usize = 0;
    /// Pointer slot 1: `annotations`.
    pub const ANNOTATIONS: usize = 1;
}

/// Data- and pointer-section slots of `Method`.
mod method_field {
    /// Data slot 0: `codeOrder`, which is the method's ordinal.
    pub const CODE_ORDER: usize = 0;
    /// Pointer slot 0: `name`.
    pub const NAME: usize = 0;
    /// Pointer slot 1: `paramStructType`. Shares the slot with the other type groups.
    pub const PARAM_STRUCT_TYPE: usize = 1;
    /// Pointer slot 2: `resultStructType`.
    pub const RESULT_STRUCT_TYPE: usize = 2;
}

/// Data- and pointer-section slots of `Node.Superclass`.
mod superclass_field {
    /// Data slot 0: `id` (`Superclass.id`).
    pub const ID: usize = 0;
}

/// Data- and pointer-section slots of `Type`.
#[allow(dead_code)] // documents the full wire layout; not every slot is read yet
mod type_field {
    // Slots below mirror `schema.capnp` even where codegen does not read them yet;
    // they are the reference for the next stage rather than dead weight.
    /// Data slot 0: union discriminant selecting the type.
    pub const WHICH: usize = 0;
    /// Pointer slot 0: `list.elementType`.
    pub const ELEMENT_TYPE: usize = 0;
    /// Data slot 1: `struct.typeId` / `enum.typeId` / `interface.typeId`.
    pub const TYPE_ID: usize = 1;
    /// Pointer slot 0: `struct.brand` / `enum.brand` / `interface.brand`.
    pub const BRAND: usize = 0;
}

/// The kind of a `Node`, from the union discriminant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeKind {
    /// A `.capnp` file.
    File,
    /// A struct declaration.
    Struct,
    /// An enum declaration.
    Enum,
    /// An interface declaration.
    Interface,
    /// A constant.
    Const,
    /// An annotation declaration.
    Annotation,
}

impl NodeKind {
    /// Maps a `Node.which()` discriminant to a kind.
    #[must_use]
    pub fn from_discriminant(value: u16) -> Option<Self> {
        // Ordinals from `schema.capnp`: file @6, struct @7, enum @8,
        // interface @9, const @10, annotation @11. These are union member
        // ordinals, which become discriminant values in declaration order.
        match value {
            0 => Some(Self::File),
            1 => Some(Self::Struct),
            2 => Some(Self::Enum),
            3 => Some(Self::Interface),
            4 => Some(Self::Const),
            5 => Some(Self::Annotation),
            _ => None,
        }
    }
}

/// A `Node` relevant to code generation.
#[derive(Debug, Clone)]
pub struct Node {
    /// The node's unique id.
    pub id: u64,
    /// Fully-qualified name, e.g. `foo.capnp:Person`.
    pub display_name: String,
    /// How much of `display_name` is scope prefix.
    pub display_name_prefix_length: u32,
    /// Parent scope id, or 0 for a file.
    pub scope_id: u64,
    /// What kind of declaration this is.
    pub kind: NodeKind,
    /// Struct data-section size, in words (structs only).
    pub data_word_count: u16,
    /// Struct pointer-section size (structs only).
    pub pointer_count: u16,
    /// Fields of a struct.
    pub fields: Vec<Field>,
    /// Enumerants of an enum, in numeric order.
    pub enumerants: Vec<Enumerant>,
    /// Union discriminant count, for structs with a union (`Node.struct`).
    pub discriminant_count: u16,
    /// Union discriminant offset, in `u16` units, for structs with a union.
    pub discriminant_offset: u32,
    /// Whether this struct is a *group*: a named sub-section that shares its parent's
    /// storage rather than being an independently sized object.
    pub is_group: bool,
    /// Type parameters declared by this node (`Node.parameters`), in declaration order.
    /// Non-empty only for generic declarations such as `struct Box(T)`.
    pub parameters: Vec<String>,
    /// Methods declared by an interface, in declaration order.
    pub methods: Vec<Method>,
    /// Interfaces this interface directly extends (`Node.interface.superclasses`), by id.
    ///
    /// A derived interface's methods are its own plus everything the superclasses carry,
    /// and a call to an inherited method names the **declaring** interface's id. Empty
    /// for non-interfaces and for interfaces with no `extends`.
    pub superclasses: Vec<u64>,
    /// The declaration's constant value, when `kind` is `NodeKind::Const`.
    ///
    /// A constant's type and value come from the `Node.const` group (pointer slots
    /// 3 and 4). The value is reduced to Rust-native scalars plus byte buffers for
    /// text/data; aggregate constants need a payload message and are reported as
    /// `ConstValue::Unsupported` until that path exists.
    pub const_value: Option<(Type, ConstValue)>,
}

/// A constant's value, as far as this generator can express it.
#[derive(Debug, Clone, PartialEq)]
pub enum ConstValue {
    /// A `Void` constant.
    Void,
    /// A `Bool` constant.
    Bool(bool),
    /// A signed integer constant of any width.
    Int(i64),
    /// An unsigned integer constant of any width.
    UInt(u64),
    /// A floating-point constant of either width.
    Float(f64),
    /// An enum constant, as the enumerant ordinal.
    Enum(u16),
    /// A text constant, as UTF-8 bytes.
    Text(Vec<u8>),
    /// A data constant, as raw bytes.
    Data(Vec<u8>),
    /// A struct constant, as a standalone message whose root is the struct.
    Struct(Vec<u8>),
    /// A list constant, as a standalone message whose root is the list.
    List(Vec<u8>),
    /// A value this generator cannot express yet.
    Unsupported,
}

/// A field's declared default, reduced to what XOR encoding needs.
///
/// Cap'n Proto stores `value XOR default`, and the XOR is width-specific: a `UInt16`
/// default of `65000` XORs the low 16 bits only. Carrying the raw bits per width keeps
/// the generator honest without teaching it every default's meaning.
#[derive(Debug, Clone, PartialEq)]
pub enum Default {
    /// The zero value, which needs no masking.
    Zero,
    /// A boolean default.
    Bool(bool),
    /// An 8-bit integer default.
    Int8(i8),
    /// A 16-bit integer default.
    Int16(i16),
    /// A 32-bit integer default.
    Int32(i32),
    /// A 64-bit integer default.
    Int64(i64),
    /// An 8-bit unsigned default.
    UInt8(u8),
    /// A 16-bit unsigned default.
    UInt16(u16),
    /// A 32-bit unsigned default.
    UInt32(u32),
    /// A 64-bit unsigned default.
    UInt64(u64),
    /// A 32-bit float default.
    Float32(f32),
    /// A 64-bit float default.
    Float64(f64),
    /// An enum default, carried as the enumerant's ordinal.
    ///
    /// The wire stores `value XOR default` for every field, so a field defaulting to a
    /// non-zero enumerant has to know its code. Without it a writer that stores the
    /// logical value reads back the *default* instead — the same class of defect as
    /// 11.6.3's `List(Enum)`, one level up.
    Enum(u16),
    /// A text default, carried as UTF-8 bytes.
    ///
    /// Text is compared and stored as bytes rather than as a `String`: a schema may
    /// declare non-UTF-8 text, and re-encoding it would change what the message means.
    Text(Vec<u8>),
    /// A data default, carried as raw bytes.
    Data(Vec<u8>),
    /// A struct, list or `AnyPointer` default: the default object itself, as the
    /// bytes of a single-segment message with its root pointer at word 0.
    ///
    /// The generator embeds these bytes in the output and builds a `static` reader over
    /// them, so the accessor can hand out the object without copying it into the
    /// message being read.
    Object(Vec<u8>),
    /// A default this crate does not encode: an interface. A capability cannot be
    /// written as a schema literal, so this is what a malformed or future schema gets.
    Unsupported,
}

/// One method of an interface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Method {
    /// Method name as written in the schema.
    pub name: String,
    /// Declaration order, which is the method's ordinal on the wire.
    pub ordinal: u16,
    /// The struct a call's params use.
    pub param_struct: u64,
    /// The struct a call's results use.
    pub result_struct: u64,
}

/// An enum member.
#[derive(Debug, Clone)]
pub struct Enumerant {
    /// Member name as written in the schema.
    pub name: String,
    /// Position in the source.
    pub code_order: u16,
}

/// A struct field's slot information.
#[derive(Debug, Clone)]
pub struct Field {
    /// Field name as written in the schema.
    pub name: String,
    /// The field's declared default, as it must be encoded on the wire.
    ///
    /// Cap'n Proto stores `value XOR default`, so the default has to be known to read or
    /// write a field correctly. `Zero` is the common case and costs nothing; every other
    /// value carries its raw bits in the field's own width.
    pub default: Default,
    /// For a group field, the id of the group node; `None` for a normal field.
    ///
    /// A group has no storage of its own: its members are addressed relative to the
    /// *parent* struct's data and pointer sections. The field itself is only a marker
    /// telling the generator that a `pub mod` view belongs here.
    pub group_id: Option<u64>,
    /// Position in the source code.
    pub code_order: u16,
    /// Position in the data section, in units of the field's size.
    pub offset: u32,
    /// The field's type.
    pub ty: Type,
    /// Brand bindings for a generic target type, in the target's parameter order.
    /// Empty when the field's type is not generic.
    pub bindings: Vec<Type>,
    /// Union discriminant value, or `u16::MAX` when not in a union.
    pub discriminant_value: u16,
    /// Annotations applied to this field, in declaration order.
    ///
    /// An annotation is schema-level metadata; the compiler does not interpret it, but
    /// a generated schema table exposes it so a tool can. `fill.capnp` uses these to
    /// bound a numeric range and to name a list of choices.
    pub annotations: Vec<AnnotationValue>,
}

/// One annotation use: the annotation node's id and its value.
///
/// The value reuses [`Default`](enum@Default): a `schema.capnp` `Value` is the same union in both
/// places, so the reader that decodes a field default decodes an annotation too.
#[derive(Debug, Clone, PartialEq)]
pub struct AnnotationValue {
    /// The annotation node's id.
    pub id: u64,
    /// The value written at the use site.
    pub value: Default,
}

/// A reference to a type parameter, identified by its declaring scope and index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeParameter {
    /// ID of the generic node that declares the parameter.
    pub scope_id: u64,
    /// Index within that node's parameter list.
    pub index: u16,
}

/// A type reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Type {
    /// A `Void` field.
    Void,
    /// A `Bool` field (bit-packed).
    Bool,
    /// A signed integer of the given width.
    Int(u32),
    /// An unsigned integer of the given width.
    UInt(u32),
    /// A `Float32`/`Float64`.
    Float(u32),
    /// `Text`.
    Text,
    /// `Data`.
    Data,
    /// A list of `element`.
    List(Box<Type>),
    /// A reference to a struct node.
    Struct(u64),
    /// A reference to an enum node. Enums live in the data section as `u16`, so
    /// reading one is an integer read plus a code lookup, not a pointer follow.
    Enum(u64),
    /// A reference to an interface node. An interface field is a capability pointer:
    /// the wire carries an index into the message's capability table, never the object.
    Interface(u64),
    /// An untyped pointer (`AnyPointer`), whose target shape is decided at read time.
    AnyPointer,
    /// A reference to a type parameter of an enclosing generic declaration,
    /// identified by its index in `Node.parameters`.
    Parameter(TypeParameter),
    /// Something this generator does not handle.
    Unsupported(u16),
}

impl<'m, 'a> Request<'m, 'a> {
    /// Reads a request's root from an already-parsed message.
    ///
    /// # Errors
    /// Propagates traversal errors.
    pub fn read(msg: &'m Reader<'a>) -> Result<Self> {
        let mut budget = budget();
        let root = msg.root(&mut budget)?;
        Ok(Self { msg, root })
    }

    /// Every node in the request.
    ///
    /// # Errors
    /// Propagates traversal errors.
    pub fn nodes(&self) -> Result<Vec<Node>> {
        let mut budget = budget();
        let list = self
            .root
            .get_struct_list(request_field::NODES, &mut budget)?;
        let mut nodes = Vec::with_capacity(list.element_count);
        for i in 0..list.element_count {
            let reader = self.root.get_struct_from_list(list, i, &mut budget)?;
            nodes.push(read_node(reader, &mut budget)?);
        }
        Ok(nodes)
    }

    /// Names of the files the compiler was asked to process.
    ///
    /// # Errors
    /// Propagates traversal errors.
    pub fn requested_files(&self) -> Result<Vec<(u64, String)>> {
        let mut budget = budget();
        let list = self
            .root
            .get_struct_list(request_field::REQUESTED_FILES, &mut budget)?;
        let mut out = Vec::with_capacity(list.element_count);
        for i in 0..list.element_count {
            let file = self.root.get_struct_from_list(list, i, &mut budget)?;
            let id = file.get_u64(0);
            let name = text(&file, 0, &mut budget)?;
            out.push((id, name));
        }
        Ok(out)
    }
}

/// Reads a struct list from pointer slot `slot`, treating a null pointer as empty.
///
/// The schema compiler omits a list entirely when it would be empty: a struct with no
/// fields has a null `fields` slot, and a method with no parameters has a null
/// `paramStructType` reaching an empty struct. Calling `get_struct_list` on a null
/// pointer reports `NotAList`, which would make a perfectly ordinary schema fail to
/// parse — so absence is handled here rather than at each call site.
///
/// # Errors
/// Propagates traversal errors for a pointer that is present but not a struct list.
fn struct_list_or_empty(
    node: &capnp::message::StructReader<'_, '_>,
    slot: usize,
    budget: &mut Budget,
) -> Result<capnp::wire::ListBody> {
    if !node.is_pointer_non_null(slot) {
        // An absent list is empty and has nothing below it: the depth cannot be
        // followed, so no level is consumed.
        return Ok(capnp::wire::ListBody {
            segment_id: 0,
            word_index: 0,
            element_count: 0,
            element_size: capnp::wire::ElementSize::InlineComposite,
            step_bits: 0,
            struct_data_bits: 0,
            struct_pointer_count: 0,
            nesting_limit: 0,
        });
    }
    node.get_struct_list(slot, budget)
}

/// Reads one `Node`.
#[allow(clippy::too_many_lines)] // one linear pass over the node's kind-specific groups
fn read_node(node: capnp::message::StructReader<'_, '_>, budget: &mut Budget) -> Result<Node> {
    let id = node.get_u64(node_field::ID);
    let display_name = text(&node, node_field::DISPLAY_NAME, budget)?;
    let prefix_len = node.get_u32(node_field::DISPLAY_NAME_PREFIX_LENGTH);
    let scope_id = node.get_u64(node_field::SCOPE_ID);

    // The node-kind is a union discriminant over the first data words.
    let which = node.get_u16(node_field::WHICH);
    let kind = NodeKind::from_discriminant(which).unwrap_or(NodeKind::File);

    let data_word_count = node.get_u16(node_field::DATA_WORD_COUNT);
    let pointer_count = node.get_u16(node_field::POINTER_COUNT);

    let fields = if kind == NodeKind::Struct {
        let list = struct_list_or_empty(&node, node_field::FIELDS, budget)?;
        let mut fields = Vec::with_capacity(list.element_count);
        for i in 0..list.element_count {
            let f = node.get_struct_from_list(list, i, budget)?;
            fields.push(read_field(f, budget)?);
        }
        fields
    } else {
        Vec::new()
    };

    let enumerants = if kind == NodeKind::Enum {
        let list = struct_list_or_empty(&node, node_field::ENUMERANTS, budget)?;
        let mut enumerants = Vec::with_capacity(list.element_count);
        for i in 0..list.element_count {
            let e = node.get_struct_from_list(list, i, budget)?;
            enumerants.push(read_enumerant(e, budget)?);
        }
        enumerants
    } else {
        Vec::new()
    };

    let methods = if kind == NodeKind::Interface {
        let list = struct_list_or_empty(&node, node_field::METHODS, budget)?;
        let mut methods = Vec::with_capacity(list.element_count);
        for i in 0..list.element_count {
            let m = node.get_struct_from_list(list, i, budget)?;
            methods.push(Method {
                name: text(&m, method_field::NAME, budget)?,
                ordinal: m.get_u16(method_field::CODE_ORDER),
                param_struct: m.get_u64(method_field::PARAM_STRUCT_TYPE),
                result_struct: m.get_u64(method_field::RESULT_STRUCT_TYPE),
            });
        }
        methods.sort_by_key(|m| m.ordinal);
        methods
    } else {
        Vec::new()
    };

    // Direct superclasses of an interface (`Node.interface.superclasses`, pointer slot 4).
    // Each `Superclass` is `{ id @0 :Id; brand @1 :Brand }`; only the id matters here.
    let superclasses = if kind == NodeKind::Interface {
        let list = struct_list_or_empty(&node, node_field::SUPERCLASSES, budget)?;
        let mut ids = Vec::with_capacity(list.element_count);
        for i in 0..list.element_count {
            let s = node.get_struct_from_list(list, i, budget)?;
            ids.push(s.get_u64(superclass_field::ID));
        }
        ids
    } else {
        Vec::new()
    };

    let discriminant_count = if kind == NodeKind::Struct {
        node.get_u16(node_field::DISCRIMINANT_COUNT)
    } else {
        0
    };
    let discriminant_offset = if kind == NodeKind::Struct {
        node.get_u32(node_field::DISCRIMINANT_OFFSET)
    } else {
        0
    };
    // A group has no storage of its own: its fields are the parent's fields. Treating
    // one as a standalone struct would emit a duplicate type with the parent's layout.
    let is_group = kind == NodeKind::Struct && node.get_bool_field(node_field::IS_GROUP_BIT);

    // A const node's type and value live in pointer slots 3 and 4 of the shared
    // kind-specific union. The value is a `Value` struct whose layout matches a
    // field default, so the same slot offsets apply.
    let const_value = if kind == NodeKind::Const && node.is_pointer_non_null(node_field::CONST_TYPE)
    {
        let ty = read_type_at(&node, node_field::CONST_TYPE, budget)?;
        let value = if node.is_pointer_non_null(node_field::CONST_VALUE) {
            let v = node.get_struct(node_field::CONST_VALUE, budget)?;
            read_const_value(&v, budget)?
        } else {
            ConstValue::Void
        };
        Some((ty, value))
    } else {
        None
    };

    // Generic type parameters (Node.parameters, pointer slot 5).
    let mut parameters = Vec::new();
    if node.is_pointer_non_null(node_field::PARAMETERS) {
        let params = node.get_struct_list(node_field::PARAMETERS, budget)?;
        for i in 0..params.element_count {
            let p = node.get_struct_from_list(params, i, budget)?;
            parameters.push(text(&p, parameter_field::NAME, budget)?);
        }
    }

    Ok(Node {
        id,
        display_name,
        display_name_prefix_length: prefix_len,
        scope_id,
        kind,
        data_word_count,
        pointer_count,
        fields,
        enumerants,
        discriminant_count,
        discriminant_offset,
        is_group,
        parameters,
        methods,
        superclasses,
        const_value,
    })
}

/// Reads one `Field`.
fn read_field(f: capnp::message::StructReader<'_, '_>, budget: &mut Budget) -> Result<Field> {
    let name = text(&f, field_field::NAME, budget)?;
    let code_order = f.get_u16(field_field::CODE_ORDER);
    // The wire value is masked with 0xffff; the accessor applies the mask so a
    // non-union field reports the documented 0xffff rather than garbage high bits.
    let discriminant_value = f.get_u16_masked(field_field::DISCRIMINANT_VALUE, 0xffff);
    let offset = f.get_u32(field_field::OFFSET);

    // `Field`'s `slot`/`group` union decides where the type lives. For a group the
    // type is not a pointer at all: `group.typeId` names the group node, and reading
    // `slot.type` would follow a pointer word that was never written.
    let group_id = if f.get_u16(field_field::WHICH) == 1 {
        Some(f.get_u64(field_field::GROUP_TYPE_ID))
    } else {
        None
    };
    let (ty, bindings) = if group_id.is_some() {
        (Type::Void, Vec::new())
    } else {
        let ty = read_type_at(&f, field_field::TYPE, budget)?;
        let bindings = if f.is_pointer_non_null(field_field::TYPE) {
            let type_struct = f.get_struct(field_field::TYPE, budget)?;
            let scope = match ty {
                Type::Struct(id) | Type::Enum(id) | Type::Interface(id) => id,
                _ => 0,
            };
            read_brand_at(&type_struct, scope, budget)?
        } else {
            Vec::new()
        };
        (ty, bindings)
    };

    let default = read_default(&f, budget)?;
    let annotations = read_annotations(&f, field_field::ANNOTATIONS, budget)?;

    Ok(Field {
        name,
        default,
        group_id,
        code_order,
        offset,
        ty,
        bindings,
        discriminant_value,
        annotations,
    })
}

/// Reads a list of `Annotation`s from pointer slot `slot`.
///
/// The compiler omits the list entirely when a declaration carries none, so an absent
/// pointer is an empty list rather than a malformed message.
///
/// # Errors
/// Propagates traversal errors.
fn read_annotations(
    owner: &capnp::message::StructReader<'_, '_>,
    slot: usize,
    budget: &mut Budget,
) -> Result<Vec<AnnotationValue>> {
    let list = struct_list_or_empty(owner, slot, budget)?;
    let mut out = Vec::with_capacity(list.element_count);
    for i in 0..list.element_count {
        let a = owner.get_struct_from_list(list, i, budget)?;
        // `Annotation` is `{ id @0 :Id; value @1 :Value; brand @2 :Brand }`: the id is
        // data slot 0, `value` pointer slot 0 and `brand` pointer slot 1. Reading the
        // value through the shared `Value` decoder keeps one implementation for
        // defaults and annotations.
        let id = a.get_u64(annotation_field::ID);
        let value = if a.is_pointer_non_null(annotation_field::VALUE) {
            let v = a.get_struct(annotation_field::VALUE, budget)?;
            read_value(&v, budget)?
        } else {
            Default::Zero
        };
        out.push(AnnotationValue { id, value });
    }
    Ok(out)
}

/// Reads one `Enumerant`.
fn read_enumerant(
    e: capnp::message::StructReader<'_, '_>,
    budget: &mut Budget,
) -> Result<Enumerant> {
    let name = text(&e, enumerant_field::NAME, budget)?;
    let code_order = e.get_u16(enumerant_field::CODE_ORDER);
    Ok(Enumerant { name, code_order })
}

/// Reads `slot.defaultValue` as a [`crate::schema::Default`].
///
/// The `Value` union keeps its discriminant in data slot 0 and the value itself in slot
/// 1 (or bit 0 for `bool`). The slot is absent when the default is the zero value, and
/// that absence is the common case.
///
/// # Errors
/// Propagates traversal errors.
fn read_default(
    field: &capnp::message::StructReader<'_, '_>,
    budget: &mut Budget,
) -> Result<Default> {
    if !field.is_pointer_non_null(field_field::DEFAULT_VALUE) {
        return Ok(Default::Zero);
    }
    let value = field.get_struct(field_field::DEFAULT_VALUE, budget)?;
    read_value(&value, budget)
}

/// Decodes a `schema.capnp` `Value`, which is the shape both a field default and an
/// annotation value use.
///
/// # Errors
/// Propagates traversal errors and refuses a default this crate cannot embed.
fn read_value(
    value: &capnp::message::StructReader<'_, '_>,
    budget: &mut Budget,
) -> Result<Default> {
    Ok(match value.get_u16(0) {
        0 => Default::Zero, // void
        // The bool value starts where the other 8-bit defaults do: byte 2. Reading it
        // from bit 0 of the value would read the discriminant's low bit, which is 1 for
        // every bool default — making `false` and `true` indistinguishable, so every
        // plain `Bool` field claimed a default of `true`.
        1 => {
            let byte = value.get_u8(2);
            Default::Bool(byte & 1 != 0)
        }
        // The discriminant occupies the low 16 bits of data slot 0, so an 8-bit default
        // sits in the next byte and a 16-bit one in the next half-word. Reading a
        // 16-bit default from slot 2 instead lands one slot too late and reports zero.
        2 => Default::Int8(i8::from_le_bytes([value.get_u8(2)])),
        3 => Default::Int16(value.get_u16(1).cast_signed()),
        4 => Default::Int32(value.get_u32(1).cast_signed()),
        5 => Default::Int64(value.get_u64(1).cast_signed()),
        6 => Default::UInt8(value.get_u8(2)),
        7 => Default::UInt16(value.get_u16(1)),
        8 => Default::UInt32(value.get_u32(1)),
        9 => Default::UInt64(value.get_u64(1)),
        10 => Default::Float32(value.get_f32(1)),
        11 => Default::Float64(value.get_f64(1)),
        // Text and data defaults live in the `Value` pointer slot and are read like any
        // other text field. A list, struct, enum or interface default needs more than
        // these bytes can express, and writing zero would contradict the schema.
        12 => Default::Text(value.get_text(0, budget)?.to_vec()),
        13 => Default::Data(value.get_data(0, budget)?.to_vec()),
        // A pointer default carries the object itself in pointer slot 0. It is copied
        // into a fresh single-segment message so the generator can embed the bytes: the
        // source is the request, whose lifetime the generated code cannot borrow.
        //
        // A list is copied inside a one-slot root struct (the payload shape
        // `copy_object_as_root` produces), so its wrapper is removed here to make the
        // list itself the root. A struct is already its own root.
        14 => object_default(read_default_object(value, budget, true)?),
        16 => object_default(read_default_object(value, budget, false)?),
        // `anyPointer` has no literal syntax, so a default here cannot be non-null; a
        // null one is handled by the missing-default check below.
        // `Value.enum` is a u16 in the same data slot as every other scalar default;
        // the ordinal is the enumerant's position, which is what the wire carries.
        15 => Default::Enum(value.get_u16(1)),
        _ => Default::Unsupported,
    })
}

/// A non-empty default object, or `Zero` when the object was null.
///
/// An explicitly empty struct or list stores a null pointer, and a null pointer already
/// reads as the empty value — so there is nothing to embed and no difference to model.
fn object_default(bytes: Vec<u8>) -> Default {
    if bytes.is_empty() {
        Default::Zero
    } else {
        Default::Object(bytes)
    }
}

/// Copies a pointer default into a standalone message and returns its segment-0 words.
///
/// A null pointer is an empty result: the field has no object to return, which is the
/// same as no default.
///
/// # Errors
/// Propagates copy and allocation errors, and refuses a default that spans segments —
/// the generated reader addresses one `static` segment only.
fn read_default_object(
    value: &capnp::message::StructReader<'_, '_>,
    budget: &mut Budget,
    unwrap_list: bool,
) -> Result<Vec<u8>> {
    let any = value.any_pointer(0)?;
    let Some((segment_id, word_index)) = any.words() else {
        return Ok(Vec::new());
    };
    let mut builder = capnp::message::Builder::new_default();
    capnp::message::copy::copy_object_as_root(
        &mut builder,
        value.message(),
        segment_id,
        word_index,
        budget,
    )?;
    let bytes = builder.to_bytes()?;
    let count = bytes
        .get(0..4)
        .and_then(|raw| <[u8; 4]>::try_from(raw).ok())
        .ok_or(Error::Truncated)?;
    if u32::from_le_bytes(count) != 0 {
        return Err(Error::BuildFailed(
            "a default value spans more than one segment",
        ));
    }
    // One segment: the table is the single count/size word.
    let mut segment = bytes.get(8..).ok_or(Error::Truncated)?.to_vec();
    if unwrap_list {
        promote_wrapped_list_root(&mut segment)?;
    }
    Ok(segment)
}

/// Turns `struct { list }` into `list` as the message root.
///
/// [`capnp::message::copy::copy_object_as_root`] describes a root list by putting it in
/// the single pointer slot of an otherwise empty root struct — a payload's root is always
/// a struct. A schema default needs the list itself at the root, so the root pointer is
/// rewritten to address the list body that already follows it.
fn promote_wrapped_list_root(segment: &mut [u8]) -> Result<()> {
    let word0 = u64::from_le_bytes(
        segment
            .get(0..8)
            .and_then(|raw| <[u8; 8]>::try_from(raw).ok())
            .ok_or(Error::Truncated)?,
    );
    let word1 = u64::from_le_bytes(
        segment
            .get(8..16)
            .and_then(|raw| <[u8; 8]>::try_from(raw).ok())
            .ok_or(Error::Truncated)?,
    );
    // The wrapper is a struct pointer at offset 0 holding no data words.
    if word0 & 3 != 0 || (word0 >> 32) & 0xffff != 0 {
        return Err(Error::BuildFailed(
            "a list default was not wrapped as expected",
        ));
    }
    if word1 & 3 != 1 {
        return Err(Error::BuildFailed("a list default's object is not a list"));
    }
    // The pointer moves from word 1 to word 0, so its offset grows by one; the target
    // word is unchanged.
    let lower = u32::try_from(word1 & 0xffff_ffff)
        .map_err(|_| Error::BuildFailed("a list default's pointer word is malformed"))?;
    let offset = i32::from_le_bytes(lower.to_le_bytes()) >> 2;
    let offset = offset
        .checked_add(1)
        .ok_or(Error::BuildFailed("a list default's offset overflows"))?;
    let lower = (offset << 2).cast_unsigned() | 1;
    let upper = (word1 >> 32) as u32;
    let root = u64::from(lower) | (u64::from(upper) << 32);
    segment[0..8].copy_from_slice(&root.to_le_bytes());
    Ok(())
}

/// Reads a `Value` union as a constant.
///
/// The `Value` layout is shared with field defaults: the discriminant sits in data
/// slot 0 and scalars in slot 1, while text/data live in pointer slot 0. Constants
/// add list/struct/enum values, which need a payload message to resolve; those are
/// reported as `Unsupported` rather than silently read as zero.
fn read_const_value(
    value: &capnp::message::StructReader<'_, '_>,
    budget: &mut Budget,
) -> Result<ConstValue> {
    Ok(match value.get_u16(0) {
        0 => ConstValue::Void,
        1 => ConstValue::Bool(value.get_u8(2) & 1 != 0),
        2 => ConstValue::Int(i64::from(value.get_u8(2).cast_signed())),
        3 => ConstValue::Int(i64::from(value.get_u16(1).cast_signed())),
        4 => ConstValue::Int(i64::from(value.get_u32(1).cast_signed())),
        5 => ConstValue::Int(value.get_u64(1).cast_signed()),
        6 => ConstValue::UInt(u64::from(value.get_u8(2))),
        7 => ConstValue::UInt(u64::from(value.get_u16(1))),
        8 => ConstValue::UInt(u64::from(value.get_u32(1))),
        9 => ConstValue::UInt(value.get_u64(1)),
        10 => ConstValue::Float(f64::from(value.get_f32(1))),
        11 => ConstValue::Float(value.get_f64(1)),
        12 => ConstValue::Text(value.get_text(0, budget)?.to_vec()),
        13 => ConstValue::Data(value.get_data(0, budget)?.to_vec()),
        14 => {
            // `Value.list` is an `AnyList` in pointer slot 0. Copy the object it
            // names into a fresh message whose root is the list, so the generated
            // code can hand out a `Reader` over just those bytes.
            let Some(coords) = value.get_any_pointer(0)? else {
                return Ok(ConstValue::List(Vec::new()));
            };
            let mut b = capnp::message::Builder::new_default();
            capnp::message::copy::copy_object_as_root(
                &mut b,
                value.message(),
                coords.0,
                coords.1,
                budget,
            )?;
            ConstValue::List(b.to_bytes()?)
        }
        15 => ConstValue::Enum(value.get_u16(1)),
        16 => {
            // `Value.struct` is an `AnyStruct` in pointer slot 0.
            let Some(coords) = value.get_any_pointer(0)? else {
                return Ok(ConstValue::Struct(Vec::new()));
            };
            let mut b = capnp::message::Builder::new_default();
            capnp::message::copy::copy_object_as_root(
                &mut b,
                value.message(),
                coords.0,
                coords.1,
                budget,
            )?;
            ConstValue::Struct(b.to_bytes()?)
        }
        // interface (17) and anyPointer (18) have no copyable message shape.
        _ => ConstValue::Unsupported,
    })
}

/// Reads a `Type` located in pointer slot `field` of `container`.
/// Reads the `Brand` attached to a `Type` (the `struct`/`enum`/`interface`
/// group's `brand` field, which shares pointer slot 0 with `list.elementType`).
/// Returns bindings in the target type's parameter order, using the scope whose
/// id matches `scope_id` when present.
fn read_brand_at(
    ty: &capnp::message::StructReader<'_, '_>,
    scope_id: u64,
    budget: &mut Budget,
) -> Result<Vec<Type>> {
    if !ty.is_pointer_non_null(type_field::BRAND) {
        return Ok(Vec::new());
    }
    // Pointer slot 0 is shared with list.elementType and other union members;
    // a plain type may have unrelated content there. Treat anything that is not
    // a Brand with a struct-list `scopes` field as "no bindings".
    let Ok(brand) = ty.get_struct(type_field::BRAND, budget) else {
        return Ok(Vec::new());
    };
    let Ok(scopes) = brand.get_struct_list(brand_field::SCOPES, budget) else {
        return Ok(Vec::new());
    };
    for i in 0..scopes.element_count {
        let scope = brand.get_struct_from_list(scopes, i, budget)?;
        if scope.get_u64(brand_field::SCOPE_ID) != scope_id {
            continue;
        }
        let Ok(bindings) = scope.get_struct_list(brand_field::BIND, budget) else {
            return Ok(Vec::new());
        };
        let mut out = Vec::with_capacity(bindings.element_count);
        for j in 0..bindings.element_count {
            let binding = scope.get_struct_from_list(bindings, j, budget)?;
            // Brand.Binding's union discriminant is in data slot 0; `type` is 1.
            let b = if binding.get_u16(0) == 1
                && binding.is_pointer_non_null(brand_field::BINDING_TYPE)
            {
                let inner = binding.get_struct(brand_field::BINDING_TYPE, budget)?;
                read_type_struct(&inner, budget)?
            } else {
                Type::Unsupported(0)
            };
            out.push(b);
        }
        return Ok(out);
    }
    Ok(Vec::new())
}

/// Reads a `Type` directly from a `StructReader` that is already the Type struct.
fn read_type_struct(
    ty: &capnp::message::StructReader<'_, '_>,
    budget: &mut Budget,
) -> Result<Type> {
    let which = ty.get_u16(type_field::WHICH);
    Ok(match which {
        0 => Type::Void,
        1 => Type::Bool,
        2 => Type::Int(8),
        3 => Type::Int(16),
        4 => Type::Int(32),
        5 => Type::Int(64),
        6 => Type::UInt(8),
        7 => Type::UInt(16),
        8 => Type::UInt(32),
        9 => Type::UInt(64),
        10 => Type::Float(32),
        11 => Type::Float(64),
        12 => Type::Text,
        13 => Type::Data,
        14 => {
            let element = read_type_at(ty, type_field::ELEMENT_TYPE, budget)?;
            Type::List(Box::new(element))
        }
        15 => Type::Enum(ty.get_u64(type_field::TYPE_ID)),
        16 => Type::Struct(ty.get_u64(type_field::TYPE_ID)),
        17 => Type::Interface(ty.get_u64(type_field::TYPE_ID)),
        18 => {
            let index = ty.get_u16(5);
            let scope = ty.get_u64(2);
            if scope != 0 {
                Type::Parameter(TypeParameter {
                    scope_id: scope,
                    index,
                })
            } else {
                Type::AnyPointer
            }
        }
        _ => Type::Unsupported(which),
    })
}

fn read_type_at(
    container: &capnp::message::StructReader<'_, '_>,
    field: usize,
    budget: &mut Budget,
) -> Result<Type> {
    let ty = container.get_struct(field, budget)?;
    let which = ty.get_u16(type_field::WHICH);
    Ok(match which {
        0 => Type::Void,
        1 => Type::Bool,
        // Signed and unsigned share a width but not a Rust type: reporting a `Int8`
        // as `u8` makes every negative value read as a large positive one.
        2 => Type::Int(8),
        6 => Type::UInt(8),
        3 => Type::Int(16),
        7 => Type::UInt(16),
        4 => Type::Int(32),
        8 => Type::UInt(32),
        5 => Type::Int(64),
        9 => Type::UInt(64),
        10 => Type::Float(32),
        11 => Type::Float(64),
        12 => Type::Text,
        13 => Type::Data,
        14 => {
            // `list`: the element type lives in a pointer slot of the list group.
            let element = read_type_at(&ty, type_field::ELEMENT_TYPE, budget)?;
            Type::List(Box::new(element))
        }
        15 => Type::Enum(ty.get_u64(type_field::TYPE_ID)),
        16 => Type::Struct(ty.get_u64(type_field::TYPE_ID)),
        17 => Type::Interface(ty.get_u64(type_field::TYPE_ID)),
        18 => {
            // `Type.anyPointer.parameter`: scopeId at data slot 2, parameterIndex
            // at data slot 5 (u16). An unconstrained AnyPointer has zero there.
            let index = ty.get_u16(5);
            let scope = ty.get_u64(2);
            if scope != 0 {
                Type::Parameter(TypeParameter {
                    scope_id: scope,
                    index,
                })
            } else {
                Type::AnyPointer
            }
        }
        _ => Type::Unsupported(which),
    })
}

/// Reads a `Text` field as a `String`.
fn text(
    container: &capnp::message::StructReader<'_, '_>,
    field: usize,
    budget: &mut Budget,
) -> Result<String> {
    let bytes = container.get_text(field, budget)?;
    String::from_utf8(bytes.to_vec()).map_err(|_| Error::BuildFailed("text is not UTF-8"))
}

/// Element size the reader expects for a primitive type, for cross-checking.
#[must_use]
pub fn element_size_of(ty: &Type) -> Option<ElementSize> {
    match ty {
        Type::Void => Some(ElementSize::Void),
        Type::Bool => Some(ElementSize::Bit),
        Type::Int(width) | Type::UInt(width) => match width {
            8 => Some(ElementSize::Byte),
            16 => Some(ElementSize::TwoBytes),
            32 => Some(ElementSize::FourBytes),
            64 => Some(ElementSize::EightBytes),
            _ => None,
        },
        Type::Float(width) => match width {
            32 => Some(ElementSize::FourBytes),
            64 => Some(ElementSize::EightBytes),
            _ => None,
        },
        // An enum's wire type is a 16-bit code, so a list of them is a list of 16-bit
        // elements — not pointers. Grouping it with the pointer-element types (as this
        // did) makes `init_list` allocate pointer-sized elements that a 2-byte write
        // cannot address, and makes `EnumList::new` reject the list it just built.
        Type::Enum(_) => Some(ElementSize::TwoBytes),
        Type::Struct(_)
        | Type::Interface(_)
        | Type::AnyPointer
        | Type::List(_)
        | Type::Text
        | Type::Data => Some(ElementSize::Pointer),
        Type::Parameter(_) | Type::Unsupported(_) => None,
    }
}
