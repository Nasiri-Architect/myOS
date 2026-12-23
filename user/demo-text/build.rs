// user/demo-text/build.rs
use std::env;
use std::path::PathBuf;

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let linker = manifest_dir.join("../../userlib/linker.ld");
    let font = manifest_dir.join("../../assets/fonts/Vazirmatn-Regular.ttf");
    println!("cargo:rerun-if-changed={}", linker.display());
    println!("cargo:rerun-if-changed={}", font.display());
    if !font.is_file() {
        panic!(
            "Missing Persian/Latin font asset at {}. Download Vazirmatn-Regular.ttf (OFL-1.1) before building.",
            font.display()
        );
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("none") {
        println!("cargo:rustc-link-arg=-T{}", linker.display());
    }
}
