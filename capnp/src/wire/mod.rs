//! Wire-format decoding: pointers, element sizes, and pointer resolution.
//!
//! This module is pure decoding plus bounds checking. It never hands out a pointer;
//! it hands out word **indices** into a borrowed segment, so every later access goes
//! through a checked `slice` lookup.

pub mod canonical;
pub mod element;
pub mod list;
pub mod list_types;
pub mod pointer;
pub mod primitive;
pub mod primitive_list;
pub mod resolve;
pub mod struct_list;

pub use element::{
    BITS_PER_WORD, BITS_PER_WORD_U32, BITS_PER_WORD_U64, BYTES_PER_WORD, ElementSize,
    round_bytes_up_to_words,
};
pub use list::{Expected, ListBody, as_byte_slice, as_list, check_expected, element_bytes};
pub use list_types::{
    AnyPointerList, BoolList, CapabilityList, DataList, EnumList, ListList, TextList,
};
pub use pointer::{Kind, Pointer, body_word_index};
pub use primitive::Primitive;
pub use primitive_list::{PrimitiveList, Reader as PrimitiveListReader};
pub use resolve::{StructBody, Target, as_struct, capability_index, follow, list_body_words};
pub use struct_list::StructList;
