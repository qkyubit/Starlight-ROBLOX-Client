//! Exports the GTK clipboard functions `appkit/webpanel.rs` answers itself, so that WebKitGTK (loaded later) finds ours
//! before GTK's.
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-link-arg-bins=-Wl,--export-dynamic-symbol=gtk_clipboard_*");
}
