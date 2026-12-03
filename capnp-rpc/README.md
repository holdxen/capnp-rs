# capnp-rpc

Cap'n Proto RPC, level 1. Skeleton only.

Read the crate-level docs before implementing: a fully lock-free `Send` RPC layer
is impossible with shared reference-counted capabilities, so the transport must
choose between `Rc<RefCell<_>>` (single-threaded, upstream's choice) and
`Arc` + synchronization. This crate chose the second: `Arc` plus `std::sync::Mutex`,
with guards never held across an `.await`. The locks stay here and do not reach
`capnp`, where a field read takes none.
