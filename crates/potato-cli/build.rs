//! Adds the manifest that gives the app the dialogs of current Windows versions.

fn main() {
    println!("cargo:rerun-if-changed=potato.manifest");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let folder = std::env::var("CARGO_MANIFEST_DIR").unwrap();
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{folder}\\potato.manifest");
    }
}
