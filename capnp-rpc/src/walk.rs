//! Walking a retained answer result to the capability a transform selects.
//!
//! ## What the transform is
//!
//! `PromisedAnswer.transform` is a list of `getPointerField` indices. Each names a
//! field in the **pointer section**, not a field ordinal, so following one needs no
//! schema — which is the point: a caller can address a capability inside a result
//! without knowing the result's type.
//!
//! The last step is different from the others: it names the slot that *holds* the
//! capability, so it is read as a capability rather than followed as an object.
//!
//! ## Why the result has to be retained
//!
//! Following a transform needs the result message. It is kept in the answer table
//! until the peer's `Finish`, because a pipelined call may arrive at any point in that
//! window — including after the return was sent, which is when the bits are no longer
//! in hand anywhere else.
//!
//! The walk yields a **content** capability index, which the caller maps through
//! [`crate::tables::AnswerResult::caps`] to the export it sent. Returning an export
//! directly would couple this to the export table, and returning the raw index alone
//! would be useless: an index without the table it addresses names nothing.

use capnp::error::Result;
use capnp::message::Budget;
use capnp::wire;

use crate::tables::AnswerResult;

/// The content capability index a transform selects inside `result`.
///
/// # Errors
/// - [`capnp::error::Error::OutOfBounds`] when the retained result is malformed.
/// - [`capnp::error::Error::LimitExceeded`] when the walk exceeds the budget.
/// - [`capnp::error::Error::NotACapability`] when the path does not end at a
///   capability, which makes the peer's transform invalid rather than merely
///   unhelpful.
pub fn capability_at(result: &AnswerResult, transform: &[u16]) -> Result<u32> {
    let reader = capnp::message::Reader::new(&result.bytes)?;
    let mut budget = Budget::default_limits();

    // An empty transform means the result root itself is the capability. The retained
    // bytes hold the copied content, whose root is a struct the peer received, so a
    // root capability is one level down: the first pointer slot of that struct.
    let mut current = reader.root(&mut budget)?;
    if transform.is_empty() {
        return read_capability(&reader, &current, 0);
    }

    for (position, &field) in transform.iter().enumerate() {
        let field = usize::from(field);
        let is_last = position + 1 == transform.len();
        if is_last {
            return read_capability(&reader, &current, field);
        }
        if !current.is_pointer_non_null(field) {
            // A missing intermediate field means the path does not exist, so there is
            // no capability at its end.
            return Err(capnp::error::Error::NotACapability);
        }
        // The handle carries the remaining depth: following a field's struct
        // consumes one level of the *chain*, and the next iteration continues from
        // the handle it returned. A transform is short by construction (it names
        // fields of one result), so no separate counter is needed here.
        current = current.get_struct(field, &mut budget)?;
    }
    Err(capnp::error::Error::NotACapability)
}

/// Reads pointer slot `field` of `s` as a capability index.
fn read_capability(
    reader: &capnp::message::Reader<'_>,
    s: &capnp::message::StructReader<'_, '_>,
    field: usize,
) -> Result<u32> {
    // The slot must exist: a struct with fewer pointers than the transform names
    // cannot hold the capability, and reading past it would address the next object.
    if field >= s.pointer_count() {
        return Err(capnp::error::Error::NotACapability);
    }
    let ptr_word = s
        .word_index()
        .checked_add(s.data_size_words())
        .and_then(|w| w.checked_add(field))
        .ok_or(capnp::error::Error::OutOfBounds)?;
    match wire::capability_index(reader, s.segment_id(), ptr_word)? {
        Some(index) => Ok(index),
        None => Err(capnp::error::Error::NotACapability),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// Builds a retained result whose root struct holds a capability at `slot`.
    fn result_with_capability(slot: usize, cap_index: u32, exports: Vec<u32>) -> AnswerResult {
        let mut builder = capnp::message::Builder::new_default();
        let root = builder.init_root_struct(1, slot + 1).unwrap();
        root.set_u32(builder.arena_mut(), 0, 0).unwrap();
        root.set_capability(builder.arena_mut(), slot, cap_index)
            .unwrap();
        AnswerResult {
            bytes: Arc::new(builder.to_bytes().unwrap()),
            caps: exports,
        }
    }

    #[test]
    fn empty_transform_reads_the_root_slot() {
        let result = result_with_capability(0, 0, vec![7]);
        assert_eq!(capability_at(&result, &[]).unwrap(), 0);
    }

    #[test]
    fn one_step_transform_reads_the_named_slot() {
        let result = result_with_capability(1, 0, vec![9]);
        assert_eq!(capability_at(&result, &[1]).unwrap(), 0, "slot 1 holds it");
    }

    #[test]
    fn nested_transform_follows_a_struct_then_reads_a_capability() {
        // Root -> pointer slot 0 is a struct -> its slot 0 is the capability.
        let mut builder = capnp::message::Builder::new_default();
        let root = builder.init_root_struct(0, 1).unwrap();
        let inner = root.init_struct(builder.arena_mut(), 0, 1, 1).unwrap();
        inner.set_u32(builder.arena_mut(), 0, 3).unwrap();
        inner.set_capability(builder.arena_mut(), 0, 0).unwrap();
        let result = AnswerResult {
            bytes: Arc::new(builder.to_bytes().unwrap()),
            caps: vec![4],
        };
        assert_eq!(capability_at(&result, &[0, 0]).unwrap(), 0);
    }

    /// A path that ends at a struct is not a capability: the peer's transform is
    /// invalid, and substituting a default would silently call the wrong object.
    #[test]
    fn path_ending_at_a_struct_is_rejected() {
        let mut builder = capnp::message::Builder::new_default();
        let root = builder.init_root_struct(0, 1).unwrap();
        root.init_struct(builder.arena_mut(), 0, 1, 0).unwrap();
        let result = AnswerResult {
            bytes: Arc::new(builder.to_bytes().unwrap()),
            caps: Vec::new(),
        };
        assert_eq!(
            capability_at(&result, &[0]).unwrap_err(),
            capnp::error::Error::NotACapability
        );
    }

    /// A slot the struct does not have cannot hold a capability.
    #[test]
    fn slot_beyond_the_pointer_section_is_rejected() {
        let result = result_with_capability(0, 0, vec![1]);
        assert_eq!(
            capability_at(&result, &[5]).unwrap_err(),
            capnp::error::Error::NotACapability
        );
    }

    /// A missing intermediate field means the path does not exist.
    #[test]
    fn missing_intermediate_field_is_rejected() {
        let result = result_with_capability(0, 0, vec![1]);
        assert_eq!(
            capability_at(&result, &[4, 0]).unwrap_err(),
            capnp::error::Error::NotACapability
        );
    }

    /// The returned index is the *content* index, which the caller maps to an export
    /// through the retained table. Pinned here so the layering stays visible.
    #[test]
    fn the_returned_index_addresses_the_retained_capability_list() {
        let mut builder = capnp::message::Builder::new_default();
        let root = builder.init_root_struct(0, 2).unwrap();
        root.set_capability(builder.arena_mut(), 0, 1).unwrap();
        let result = AnswerResult {
            bytes: Arc::new(builder.to_bytes().unwrap()),
            caps: vec![10, 11],
        };
        let index = capability_at(&result, &[0]).unwrap();
        assert_eq!(index, 1, "content names slot 1");
        assert_eq!(result.caps[index as usize], 11, "which is export 11");
    }
}
