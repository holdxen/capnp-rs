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
/// ```ignore
/// let reader = Reader::new(bytes)?;
/// let request = Request::read(&reader)?;
/// ```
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
    /// Methods declared by an interface, in declaration order.
    pub methods: Vec<Method>,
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
    /// The field's declared default, for the one kind this generator needs to encode.
    ///
    /// Cap'n Proto stores `value XOR default` on the wire, so a field defaulting to
    /// `true` sets its bit when the value is `false`. Only a `Bool` default matters
    /// here: every other nonzero default is a value this crate does not yet read from
    /// the schema, and treating them as zero would be a silent misreading rather than
    /// an honest gap.
    pub bool_default: bool,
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
    /// Union discriminant value, or `u16::MAX` when not in a union.
    pub discriminant_value: u16,
}

/// A type reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Type {
    /// A `Void` field.
    Void,
    /// A `Bool` field (bit-packed).
    Bool,
    /// A signed or unsigned integer of the given width.
    Int(u32),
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
        return Ok(capnp::wire::ListBody {
            segment_id: 0,
            word_index: 0,
            element_count: 0,
            element_size: capnp::wire::ElementSize::InlineComposite,
            step_bits: 0,
            struct_data_bits: 0,
            struct_pointer_count: 0,
        });
    }
    node.get_struct_list(slot, budget)
}

/// Reads one `Node`.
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

    // Present only for structs that declare a union.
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
        methods,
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
    let ty = if group_id.is_some() {
        // The members of the group carry the real types; the marker field itself has
        // no value of its own.
        Type::Void
    } else {
        read_type_at(&f, field_field::TYPE, budget)?
    };

    // `slot.defaultValue` is a `Value` union; its discriminant 1 is `bool`. A field
    // whose default is the zero value leaves the slot empty, so absence means `false`.
    let bool_default = if f.is_pointer_non_null(field_field::DEFAULT_VALUE) {
        let value = f.get_struct(field_field::DEFAULT_VALUE, budget)?;
        if value.get_u16(0) == 1 {
            value.get_bool_field(0)
        } else {
            false
        }
    } else {
        false
    };

    Ok(Field {
        name,
        bool_default,
        group_id,
        code_order,
        offset,
        ty,
        discriminant_value,
    })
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

/// Reads a `Type` located in pointer slot `field` of `container`.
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
        2 | 6 => Type::Int(8),
        3 | 7 => Type::Int(16),
        4 | 8 => Type::Int(32),
        5 | 9 => Type::Int(64),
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
        Type::Int(width) => match width {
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
        Type::Struct(_) | Type::Enum(_) | Type::Interface(_) | Type::List(_) | Type::Text
        | Type::Data => Some(ElementSize::Pointer),
        Type::Unsupported(_) => None,
    }
}
