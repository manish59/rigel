//! Embed the Windows application manifest (long paths, asInvoker) into
//! `rigel.exe`. No-op on other targets.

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
    }
}
