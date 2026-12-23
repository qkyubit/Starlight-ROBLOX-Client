//! Exports `drmWaitVBlank` (`src/vblank.rs`), so that WebKitGTK (loaded later) finds ours before libdrm's.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-link-arg-bins=-Wl,--export-dynamic-symbol=drmWaitVBlank");
}
