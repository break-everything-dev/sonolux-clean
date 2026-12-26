//! On Windows: the icon, the version details and the manifest of the program.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../../data/windows");
    #[cfg(windows)]
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let mut resources = winresource::WindowsResource::new();
        resources
            .set_icon("../../data/windows/sonolux.ico")
            .set_manifest_file("../../data/windows/app.manifest")
            .set("ProductName", "Sonolux")
            .set("LegalCopyright", "MIT licence");
        if let Err(e) = resources.compile() {
            println!("cargo:warning=no icon and version details: {e}");
        }
    }
}
