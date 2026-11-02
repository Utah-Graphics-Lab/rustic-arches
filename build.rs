fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");

    // Embed the icon (and version info from Cargo.toml) into the Windows executable.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "Rustic Arches");
        res.set("FileDescription", "Rustic Arches");
        res.compile().expect("failed to embed Windows resources");
    }
}
