//! Embed the Windows application manifest (long paths, asInvoker) into
//! `rigel.exe`, with version information. No-op on other targets.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // `<repo>/packaging/windows/rigel-cli.manifest`, built from components so the path has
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
        .join("rigel-cli.manifest");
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
        // An 8 MiB main-thread stack, as on Linux and macOS (Windows defaults to 1 MiB).
        // `#[tokio::main]` runs the whole command dispatch on the main thread, and that
        // future overflowed 1 MiB: `rigel --version` crashed on Windows.
        println!("cargo:rustc-link-arg-bins=/STACK:8388608");
        // Version information: product name and version in Explorer's Details tab. Code
        // signing (SignPath) checks ProductName and ProductVersion on every signed file.
        // ProductVersion and FileVersion come from CARGO_PKG_VERSION.
        let mut res = winresource::WindowsResource::new();
        res.set("ProductName", "Rigel")
            .set("FileDescription", "Rigel command-line runner")
            .set("CompanyName", "Rigel contributors")
            .set("LegalCopyright", "The Rigel Authors, Apache-2.0")
            .set("InternalName", "rigel")
            .set("OriginalFilename", "rigel.exe");
        if let Err(e) = res.compile() {
            panic!("cannot embed the Windows version resource: {e}");
        }
    }
}
