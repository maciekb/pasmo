fn main() {
    // Unbundled development builds also need Bluetooth privacy declarations.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let plist = manifest.join("../../packaging/Info.plist");
        println!("cargo::rerun-if-changed={}", plist.display());
        println!(
            "cargo::rustc-link-arg-bin=pasmo=-Wl,-sectcreate,__TEXT,__info_plist,{}",
            plist.display()
        );
    }
}
