//! Generates the same schema twice: once with the fork's generator, once with
//! upstream's, each targeting its own runtime crate.

use std::{path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=diff.capnp");
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());

    let request = Command::new("capnp")
        .args(["compile", "-o-", "diff.capnp"])
        .output()
        .expect("run capnp compile");
    assert!(
        request.status.success(),
        "capnp compile failed: {}",
        String::from_utf8_lossy(&request.stderr)
    );
    let request_bytes = request.stdout;

    // The fork names the runtime `capnp`, so from this crate's point of view the two
    // crates are `capnp_rs` and `capnp_upstream`. The generators are two different
    // versions of `capnpc`; each gets its own statement.
    let out = out_dir.join("diff_capnp.rs");
    capnpc_rs::codegen::CodeGenerationCommand::new()
        .output_directory(&out_dir)
        .capnp_root("::capnp_rs")
        .default_parent_module(vec!["fork".into()])
        .run(request_bytes.as_slice())
        .expect("fork generator");
    std::fs::rename(&out, out_dir.join("fork_capnp.rs")).expect("rename fork output");

    capnpc_upstream::codegen::CodeGenerationCommand::new()
        .output_directory(&out_dir)
        .capnp_root("::capnp_upstream")
        .default_parent_module(vec!["upstream".into()])
        .run(request_bytes.as_slice())
        .expect("upstream generator");
    std::fs::rename(&out, out_dir.join("upstream_capnp.rs")).expect("rename upstream output");
}
