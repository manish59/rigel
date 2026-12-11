//! Embed the Windows application manifest (DPI awareness, long paths,
//! common controls v6), version information and the app icon into `rigel-desktop.exe`.
//! No-op on other targets.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // `<repo>/packaging/windows/rigel-desktop.manifest`, built from components so the path has
    // native separators for link.exe.
    let crate_dir =
        std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let repo = crate_dir
        .parent()
        .and_then(|p| p.parent())
        .unwrap_or(&crate_dir);
    let manifest = repo
        .join("packaging")
        .join("windows")
        .join("rigel-desktop.manifest");
    println!("cargo:rerun-if-changed={}", manifest.display());
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if os == "windows" && env == "msvc" {
        // Same approach as rustup and rustc: the MSVC linker embeds it.
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
            manifest.display()
        );
        // An 8 MiB main-thread stack, as on Linux and macOS (Windows defaults to 1 MiB):
        // the UI thread lays out deep element trees, and the CLI overflowed 1 MiB.
        println!("cargo:rustc-link-arg-bins=/STACK:8388608");
        // Version information: product name and version in Explorer's Details tab. Code
        // signing (SignPath) checks ProductName and ProductVersion on every signed file.
        // ProductVersion and FileVersion come from CARGO_PKG_VERSION.
        let mut res = winresource::WindowsResource::new();
        res.set("ProductName", "Rigel")
            .set("FileDescription", "Rigel")
            .set("CompanyName", "Rigel contributors")
            .set("LegalCopyright", "The Rigel Authors, Apache-2.0")
            .set("InternalName", "rigel-desktop")
            .set("OriginalFilename", "rigel-desktop.exe");
        let icon = repo.join("packaging").join("icons").join("rigel.ico");
        println!("cargo:rerun-if-changed={}", icon.display());
        res.set_icon(&icon.to_string_lossy());
        if let Err(e) = res.compile() {
            panic!("cannot embed the Windows version resource: {e}");
        }
    }
}
