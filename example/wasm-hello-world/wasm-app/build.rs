//! Compiles the shared schema for the wasm side.
//!
//! `src_prefix("../")` makes the generated module path relative to the schema's own
//! directory, so the output names the same `wasm_hello_world_capnp` module the host
//! side does — two separate compilations of one schema must agree on the name.

fn main() {
    capnpc::CompilerCommand::new()
        .file("../wasm-hello-world.capnp")
        .src_prefix("../")
        .run()
        .expect("the wasm hello world schema compiles");
}
