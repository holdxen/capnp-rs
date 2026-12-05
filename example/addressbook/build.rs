//! Generates `addressbook_capnp.rs` into `OUT_DIR` before the example compiles.
//!
//! This is the same shape upstream uses and any real project would: one
//! `CompilerCommand` call per schema, and `generated_code!` pulls the result into a
//! module in `main.rs`.

fn main() {
    capnpc::CompilerCommand::new()
        .file("addressbook.capnp")
        .run()
        .expect("the address book schema compiles");
}
