fn main() {
    capnpc::CompilerCommand::new()
        .file("record.capnp")
        .run()
        .expect("the schema compiles");
}
