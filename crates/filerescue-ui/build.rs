fn main() {
    println!("cargo:rerun-if-changed=../../public/icon.ico");
    println!("cargo:rerun-if-changed=app.manifest");

    #[cfg(target_os = "windows")]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../public/icon.ico");
        if std::env::var_os("CARGO_FEATURE_REQUIRE_ADMIN").is_some() {
            res.set_manifest_file("app.manifest");
        }
        if let Err(err) = res.compile() {
            panic!("Failed to embed Windows resources: {err}");
        }
    }
}
