fn main() {
    #[cfg(target_os = "windows")]
    {
        if std::env::var_os("CARGO_FEATURE_REQUIRE_ADMIN").is_some() {
            let mut res = winresource::WindowsResource::new();
            res.set_manifest_file("app.manifest");
            if let Err(err) = res.compile() {
                panic!("Failed to embed Windows manifest: {err}");
            }
        }
    }
}
