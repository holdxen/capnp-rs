//! Compiles the shared schema for the host side.

fn main() {
    capnpc::CompilerCommand::new()
        .file("wasm-hello-world.capnp")
        .run()
        .expect("the wasm hello world schema compiles");
}
