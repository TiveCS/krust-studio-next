fn main() {
    println!("cargo:rerun-if-changed=packaging/krust.rc");
    println!("cargo:rerun-if-changed=packaging/icons/krust.ico");
    // GPUI loads icon resource 1 from the exe for the window and taskbar.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        embed_resource::compile("packaging/krust.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("the app icon resource compiles");
    }
}
