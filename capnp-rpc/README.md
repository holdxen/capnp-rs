# capnp-rpc

Cap'n Proto RPC, level 1. Skeleton only.

Read the crate-level docs before implementing: a fully lock-free `Send` RPC layer
is impossible with shared reference-counted capabilities, so the transport must
choose between `Rc<RefCell<_>>` (single-threaded, upstream's choice) and
`Arc` + synchronization.
