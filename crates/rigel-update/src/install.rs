//! How this copy of Rigel was installed, which decides how (or whether) it self-updates.

use std::path::{Path, PathBuf};

use crate::platform::Product;
use crate::version::Version;

/// A package manager that owns the installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageManager {
    /// Homebrew formula or cask.
    Homebrew,
    /// winget.
    Winget,
    /// A `.deb` package.
    Apt,
    /// An `.rpm` package.
    Rpm,
    /// `cargo install`.
    Cargo,
}

impl PackageManager {
    /// Display name.
    pub fn name(self) -> &'static str {
        match self {
            PackageManager::Homebrew => "Homebrew",
            PackageManager::Winget => "winget",
            PackageManager::Apt => "the Debian package",
            PackageManager::Rpm => "the RPM package",
            PackageManager::Cargo => "cargo",
        }
    }
}

/// How this copy was installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallKind {
    /// A macOS app bundle from the dmg.
    MacApp {
        /// The `.app` directory.
        bundle: PathBuf,
    },
    /// Installed by the Windows MSI.
    WindowsMsi {
        /// The running executable.
        exe: PathBuf,
    },
    /// A Linux AppImage.
    AppImage {
        /// The AppImage file (`$APPIMAGE`).
        path: PathBuf,
    },
    /// A binary unpacked from a release tarball or zip.
    Standalone {
        /// The running executable.
        exe: PathBuf,
    },
    /// Owned by a package manager: never self-update.
    Managed(PackageManager),
    /// Built from source (`target/debug`, `target/release`): never self-update.
    Development,
}

impl InstallKind {
    /// True when Rigel may replace its own files.
    pub fn can_self_update(&self) -> bool {
        matches!(
            self,
            InstallKind::MacApp { .. }
                | InstallKind::WindowsMsi { .. }
                | InstallKind::AppImage { .. }
                | InstallKind::Standalone { .. }
        )
    }

    /// Packaging variant in the manifest key: `appimage`, or `zip` for the portable
    /// Windows desktop build.
    pub fn variant(&self, product: Product) -> Option<&'static str> {
        match self {
            InstallKind::AppImage { .. } => Some("appimage"),
            InstallKind::Standalone { .. } if product == Product::Desktop && cfg!(windows) => {
                Some("zip")
            }
            _ => None,
        }
    }

    /// Short label for the settings screen.
    pub fn label(&self) -> String {
        match self {
            InstallKind::MacApp { .. } => "macOS app".into(),
            InstallKind::WindowsMsi { .. } => "Windows installer (MSI)".into(),
            InstallKind::AppImage { .. } => "AppImage".into(),
            InstallKind::Standalone { .. } => "Standalone binary".into(),
            InstallKind::Managed(m) => format!("Installed with {}", m.name()),
            InstallKind::Development => "Development build".into(),
        }
    }
}

/// What detection looks at. Tests fill it by hand.
pub struct Probe<'a> {
    /// The running executable (canonical).
    pub exe: PathBuf,
    /// `$APPIMAGE`, set by the AppImage runtime.
    pub appimage: Option<PathBuf>,
    /// `macos`, `windows` or `linux`.
    pub os: &'a str,
    /// File existence check.
    pub exists: &'a dyn Fn(&Path) -> bool,
}

fn has_component(p: &Path, names: &[&str]) -> bool {
    p.components().any(|c| {
        let s = c.as_os_str().to_string_lossy();
        names.iter().any(|n| s.eq_ignore_ascii_case(n))
    })
}

fn path_lower(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/").to_ascii_lowercase()
}

/// Classify an installation.
pub fn detect(product: Product, probe: &Probe<'_>) -> InstallKind {
    let exe = &probe.exe;
    let low = path_lower(exe);
    if low.contains("/target/debug/") || low.contains("/target/release/") {
        return InstallKind::Development;
    }
    if probe.os == "linux"
        && product == Product::Desktop
        && let Some(a) = &probe.appimage
    {
        return InstallKind::AppImage { path: a.clone() };
    }
    if has_component(exe, &["Cellar", "Caskroom", ".linuxbrew", "linuxbrew"])
        || low.starts_with("/opt/homebrew/")
    {
        return InstallKind::Managed(PackageManager::Homebrew);
    }
    if low.contains("/.cargo/bin/") {
        return InstallKind::Managed(PackageManager::Cargo);
    }
    match probe.os {
        "macos" => {
            // .../Rigel.app/Contents/MacOS/rigel-desktop
            let bundle = exe
                .ancestors()
                .find(|a| a.extension().is_some_and(|e| e.eq_ignore_ascii_case("app")));
            if let Some(bundle) = bundle {
                let cask = [
                    "/opt/homebrew/Caskroom/rigel-desktop",
                    "/usr/local/Caskroom/rigel-desktop",
                ];
                if cask.iter().any(|c| (probe.exists)(Path::new(c))) {
                    return InstallKind::Managed(PackageManager::Homebrew);
                }
                return InstallKind::MacApp {
                    bundle: bundle.to_owned(),
                };
            }
        }
        "windows" => {
            if low.contains("/microsoft/winget/") {
                return InstallKind::Managed(PackageManager::Winget);
            }
            if product == Product::Desktop && low.contains("/program files") {
                return InstallKind::WindowsMsi { exe: exe.clone() };
            }
        }
        _ => {
            if low.starts_with("/usr/bin/") || low.starts_with("/usr/lib/") {
                let pkg = product.binary();
                if (probe.exists)(&Path::new("/var/lib/dpkg/info").join(format!("{pkg}.list"))) {
                    return InstallKind::Managed(PackageManager::Apt);
                }
                return InstallKind::Managed(PackageManager::Rpm);
            }
        }
    }
    InstallKind::Standalone { exe: exe.clone() }
}

/// Classify the running program.
pub fn detect_current(product: Product) -> InstallKind {
    let Ok(exe) = std::env::current_exe() else {
        return InstallKind::Development;
    };
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let appimage = std::env::var_os("APPIMAGE")
        .filter(|a| !a.is_empty())
        .map(PathBuf::from);
    detect(
        product,
        &Probe {
            exe,
            appimage,
            os: crate::platform::os(),
            exists: &|p: &Path| p.exists(),
        },
    )
}

fn deb_arch(arch: &str) -> &'static str {
    if arch == "aarch64" { "arm64" } else { "amd64" }
}

/// The exact command that updates a package-manager install. `latest` fills in the version
/// where the command needs one.
pub fn upgrade_command(
    manager: PackageManager,
    product: Product,
    latest: Option<&Version>,
    arch: &str,
) -> String {
    let v = latest.map_or_else(|| "<version>".to_owned(), |v| v.to_string());
    let pkg = product.binary();
    match (manager, product) {
        (PackageManager::Homebrew, Product::Desktop) => "brew upgrade --cask rigel-desktop".into(),
        (PackageManager::Homebrew, Product::Cli) => "brew upgrade rigel".into(),
        (PackageManager::Winget, Product::Desktop) => "winget upgrade --id Rigel.Rigel".into(),
        (PackageManager::Winget, Product::Cli) => "winget upgrade --id Rigel.RigelCLI".into(),
        (PackageManager::Apt, _) => format!(
            "sudo apt install ./{pkg}_{v}_{}.deb   # from the v{v} release page",
            deb_arch(arch)
        ),
        (PackageManager::Rpm, _) => {
            format!("sudo dnf install ./{pkg}-{v}.{arch}.rpm   # from the v{v} release page")
        }
        (PackageManager::Cargo, _) => format!(
            "cargo install --locked --git https://github.com/manish59/rigel --tag v{v} {}",
            if product == Product::Cli {
                "rigel-cli"
            } else {
                "rigel-desktop"
            }
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(
        product: Product,
        os: &str,
        exe: &str,
        files: &[&str],
        appimage: Option<&str>,
    ) -> InstallKind {
        let files: Vec<PathBuf> = files.iter().map(PathBuf::from).collect();
        let exists = move |p: &Path| files.iter().any(|f| f == p);
        detect(
            product,
            &Probe {
                exe: PathBuf::from(exe),
                appimage: appimage.map(PathBuf::from),
                os,
                exists: &exists,
            },
        )
    }

    #[test]
    fn macos() {
        assert_eq!(
            kind(
                Product::Desktop,
                "macos",
                "/Applications/Rigel.app/Contents/MacOS/rigel-desktop",
                &[],
                None
            ),
            InstallKind::MacApp {
                bundle: "/Applications/Rigel.app".into()
            }
        );
        assert_eq!(
            kind(
                Product::Desktop,
                "macos",
                "/Applications/Rigel.app/Contents/MacOS/rigel-desktop",
                &["/opt/homebrew/Caskroom/rigel-desktop"],
                None
            ),
            InstallKind::Managed(PackageManager::Homebrew)
        );
        assert_eq!(
            kind(
                Product::Cli,
                "macos",
                "/opt/homebrew/Cellar/rigel/0.1.0/bin/rigel",
                &[],
                None
            ),
            InstallKind::Managed(PackageManager::Homebrew)
        );
        assert_eq!(
            kind(
                Product::Cli,
                "macos",
                "/Users/me/.cargo/bin/rigel",
                &[],
                None
            ),
            InstallKind::Managed(PackageManager::Cargo)
        );
        assert_eq!(
            kind(
                Product::Desktop,
                "macos",
                "/Users/me/src/rigel/target/release/rigel-desktop",
                &[],
                None
            ),
            InstallKind::Development
        );
        assert_eq!(
            kind(Product::Cli, "macos", "/usr/local/bin/rigel", &[], None),
            InstallKind::Standalone {
                exe: "/usr/local/bin/rigel".into()
            }
        );
    }

    #[test]
    fn linux() {
        assert_eq!(
            kind(
                Product::Desktop,
                "linux",
                "/tmp/.mount_RigelX/usr/bin/rigel-desktop",
                &[],
                Some("/home/me/Rigel.AppImage")
            ),
            InstallKind::AppImage {
                path: "/home/me/Rigel.AppImage".into()
            }
        );
        assert_eq!(
            kind(
                Product::Desktop,
                "linux",
                "/usr/bin/rigel-desktop",
                &["/var/lib/dpkg/info/rigel-desktop.list"],
                None
            ),
            InstallKind::Managed(PackageManager::Apt)
        );
        assert_eq!(
            kind(Product::Cli, "linux", "/usr/bin/rigel", &[], None),
            InstallKind::Managed(PackageManager::Rpm)
        );
        assert_eq!(
            kind(
                Product::Cli,
                "linux",
                "/home/linuxbrew/.linuxbrew/bin/rigel",
                &[],
                None
            ),
            InstallKind::Managed(PackageManager::Homebrew)
        );
        assert_eq!(
            kind(Product::Cli, "linux", "/home/me/bin/rigel", &[], None),
            InstallKind::Standalone {
                exe: "/home/me/bin/rigel".into()
            }
        );
    }

    #[test]
    fn windows() {
        assert!(matches!(
            kind(
                Product::Desktop,
                "windows",
                r"C:\Program Files\Rigel\rigel-desktop.exe",
                &[],
                None
            ),
            InstallKind::WindowsMsi { .. }
        ));
        assert_eq!(
            kind(
                Product::Cli,
                "windows",
                r"C:\Users\me\AppData\Local\Microsoft\WinGet\Packages\Rigel.RigelCLI\rigel.exe",
                &[],
                None
            ),
            InstallKind::Managed(PackageManager::Winget)
        );
        assert!(matches!(
            kind(Product::Cli, "windows", r"C:\tools\rigel.exe", &[], None),
            InstallKind::Standalone { .. }
        ));
    }

    #[test]
    fn package_manager_messages() {
        let v: Version = "1.3.0".parse().unwrap();
        assert_eq!(
            upgrade_command(
                PackageManager::Homebrew,
                Product::Desktop,
                Some(&v),
                "aarch64"
            ),
            "brew upgrade --cask rigel-desktop"
        );
        assert_eq!(
            upgrade_command(PackageManager::Homebrew, Product::Cli, None, "x86_64"),
            "brew upgrade rigel"
        );
        assert!(
            upgrade_command(PackageManager::Apt, Product::Desktop, Some(&v), "x86_64")
                .starts_with("sudo apt install ./rigel-desktop_1.3.0_amd64.deb")
        );
        assert!(
            upgrade_command(PackageManager::Rpm, Product::Cli, Some(&v), "aarch64")
                .starts_with("sudo dnf install ./rigel-1.3.0.aarch64.rpm")
        );
        assert!(
            upgrade_command(PackageManager::Cargo, Product::Cli, Some(&v), "x86_64")
                .contains("--tag v1.3.0 rigel-cli")
        );
        assert_eq!(
            upgrade_command(PackageManager::Winget, Product::Desktop, None, "x86_64"),
            "winget upgrade --id Rigel.Rigel"
        );
        assert!(!InstallKind::Managed(PackageManager::Cargo).can_self_update());
        assert!(!InstallKind::Development.can_self_update());
    }
}
