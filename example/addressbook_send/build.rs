//! Compiles the address book schema into `OUT_DIR`.

fn main() {
    capnpc::CompilerCommand::new()
        .file("addressbook.capnp")
        .run()
        .expect("the address book schema compiles");
}
