//! Compiles the four schemas the example uses into `OUT_DIR`.
//!
//! They are passed in one call because `fill.capnp` defines the annotations the other
//! three apply — the generator needs the annotation declarations and their uses in the
//! same request to resolve the ids.

fn main() {
    capnpc::CompilerCommand::new()
        .file("fill.capnp")
        .file("corpora.capnp")
        .file("addressbook.capnp")
        .file("shapes.capnp")
        .run()
        .expect("the fill schemas compile");
}
