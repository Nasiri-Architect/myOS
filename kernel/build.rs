// kernel/build.rs
use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=linker.ld");

    // Apply the bare-metal linker script only when targeting the freestanding kernel.
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("none") {
        let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
        let linker_script = manifest_dir.join("linker.ld");
        println!("cargo:rustc-link-arg=-T{}", linker_script.display());
    }
}
