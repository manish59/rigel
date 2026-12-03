//! Which product and platform this build is, as manifest target keys name them.

use std::fmt;

/// The program being updated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Product {
    /// The desktop app (`rigel-desktop`).
    Desktop,
    /// The command-line tool (`rigel`).
    Cli,
}

impl Product {
    /// Key prefix in the manifest (`desktop`, `cli`).
    pub fn key(self) -> &'static str {
        match self {
            Product::Desktop => "desktop",
            Product::Cli => "cli",
        }
    }

    /// Executable file name without extension.
    pub fn binary(self) -> &'static str {
        match self {
            Product::Desktop => "rigel-desktop",
            Product::Cli => "rigel",
        }
    }
}

impl fmt::Display for Product {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.binary())
    }
}

/// Operating system name used in target keys.
pub fn os() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(windows) {
        "windows"
    } else {
        "linux"
    }
}

/// CPU architecture used in target keys.
pub fn arch() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "x86_64"
    }
}

/// Manifest key for `product` on `os`/`arch` with an optional packaging variant
/// (`appimage`, `zip`), e.g. `desktop-linux-x86_64-appimage`.
pub fn target_key_for(product: Product, os: &str, arch: &str, variant: Option<&str>) -> String {
    let mut k = format!("{}-{os}-{arch}", product.key());
    if let Some(v) = variant {
        k.push('-');
        k.push_str(v);
    }
    k
}

/// Manifest key for this build.
pub fn target_key(product: Product, variant: Option<&str>) -> String {
    target_key_for(product, os(), arch(), variant)
}

/// The only identifying header sent: product, version, OS and architecture. No IDs.
pub fn user_agent(product: Product, version: &str) -> String {
    format!("{}/{version} ({}; {})", product.binary(), os(), arch())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_agent() {
        assert_eq!(
            target_key_for(Product::Desktop, "linux", "x86_64", Some("appimage")),
            "desktop-linux-x86_64-appimage"
        );
        assert_eq!(
            target_key_for(Product::Cli, "macos", "aarch64", None),
            "cli-macos-aarch64"
        );
        let ua = user_agent(Product::Cli, "1.2.3");
        assert!(ua.starts_with("rigel/1.2.3 ("), "{ua}");
        assert!(!ua.contains("uuid") && ua.len() < 64);
    }
}
