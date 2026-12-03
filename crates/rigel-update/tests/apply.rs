//! Staging and installing: the standalone binary swap (tarball), the AppImage swap, and on
//! macOS the dmg-to-bundle swap. Uses the system `tar` and `hdiutil`; no network.

use std::path::Path;

use rigel_update::apply::{Relaunch, Staged, install, stage};
use rigel_update::{AssetKind, InstallKind, PackageManager, Product};

fn tarball(dir: &Path, bin: &str, content: &[u8]) -> std::path::PathBuf {
    let stage = dir.join("src/rigel-9.9.9-x");
    std::fs::create_dir_all(&stage).unwrap();
    std::fs::write(stage.join(bin), content).unwrap();
    std::fs::write(stage.join("README.md"), "readme").unwrap();
    let out = dir.join("rigel.tar.gz");
    let ok = std::process::Command::new("tar")
        .arg("-czf")
        .arg(&out)
        .arg("-C")
        .arg(dir.join("src"))
        .arg("rigel-9.9.9-x")
        .status()
        .unwrap()
        .success();
    assert!(ok);
    out
}

#[test]
fn standalone_binary_is_replaced_atomically() {
    let dir = tempfile::tempdir().unwrap();
    let bin = format!("rigel{}", std::env::consts::EXE_SUFFIX);
    let install_dir = dir.path().join("bin");
    std::fs::create_dir_all(&install_dir).unwrap();
    let exe = install_dir.join(&bin);
    std::fs::write(&exe, b"old").unwrap();
    let archive = tarball(dir.path(), &bin, b"new binary");
    let kind = InstallKind::Standalone { exe: exe.clone() };
    let work = dir.path().join("work");
    let staged = stage(&kind, Product::Cli, &archive, AssetKind::TarGz, &work).unwrap();
    // Staging leaves the running binary alone.
    assert_eq!(std::fs::read(&exe).unwrap(), b"old");
    assert!(matches!(staged, Staged::Replace { .. }));
    let r = install(&staged).unwrap();
    assert_eq!(r, Relaunch::Exec(exe.clone()));
    assert_eq!(std::fs::read(&exe).unwrap(), b"new binary");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&exe).unwrap().permissions().mode() & 0o777,
            0o755
        );
    }
    rigel_update::apply::cleanup(&kind);
}

#[test]
fn archive_without_the_binary_fails_and_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("rigel");
    std::fs::write(&exe, b"old").unwrap();
    let archive = tarball(dir.path(), "something-else", b"x");
    let kind = InstallKind::Standalone { exe: exe.clone() };
    assert!(
        stage(
            &kind,
            Product::Cli,
            &archive,
            AssetKind::TarGz,
            &dir.path().join("w")
        )
        .is_err()
    );
    assert_eq!(std::fs::read(&exe).unwrap(), b"old");
}

#[test]
fn appimage_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("Rigel.AppImage");
    std::fs::write(&target, b"old").unwrap();
    let new = dir.path().join("download.AppImage");
    std::fs::write(&new, b"new").unwrap();
    let kind = InstallKind::AppImage {
        path: target.clone(),
    };
    let staged = stage(
        &kind,
        Product::Desktop,
        &new,
        AssetKind::AppImage,
        dir.path(),
    )
    .unwrap();
    install(&staged).unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"new");
}

#[test]
fn package_manager_installs_never_self_update() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("x");
    std::fs::write(&f, b"x").unwrap();
    for kind in [
        InstallKind::Managed(PackageManager::Homebrew),
        InstallKind::Development,
    ] {
        assert!(stage(&kind, Product::Desktop, &f, AssetKind::Dmg, dir.path()).is_err());
    }
    // A mismatched asset kind is refused too.
    let kind = InstallKind::AppImage { path: f.clone() };
    assert!(stage(&kind, Product::Desktop, &f, AssetKind::Msi, dir.path()).is_err());
}

#[cfg(target_os = "macos")]
#[test]
fn macos_dmg_replaces_the_bundle() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // The installed app.
    let apps = root.join("Applications");
    let bundle = apps.join("Rigel.app");
    std::fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
    std::fs::write(bundle.join("Contents/MacOS/rigel-desktop"), b"old").unwrap();
    // A dmg holding the new app.
    let src = root.join("dmgsrc");
    std::fs::create_dir_all(src.join("Rigel.app/Contents/MacOS")).unwrap();
    std::fs::write(src.join("Rigel.app/Contents/MacOS/rigel-desktop"), b"new").unwrap();
    let dmg = root.join("rigel.dmg");
    let ok = std::process::Command::new("/usr/bin/hdiutil")
        .args([
            "create",
            "-quiet",
            "-fs",
            "HFS+",
            "-volname",
            "Rigel",
            "-srcfolder",
        ])
        .arg(&src)
        .arg(&dmg)
        .status()
        .unwrap()
        .success();
    assert!(ok, "hdiutil create");
    let kind = InstallKind::MacApp {
        bundle: bundle.clone(),
    };
    let staged = stage(
        &kind,
        Product::Desktop,
        &dmg,
        AssetKind::Dmg,
        &root.join("work"),
    )
    .unwrap();
    assert!(matches!(staged, Staged::MacBundle { .. }));
    assert_eq!(
        std::fs::read(bundle.join("Contents/MacOS/rigel-desktop")).unwrap(),
        b"old"
    );
    assert_eq!(install(&staged).unwrap(), Relaunch::OpenApp(bundle.clone()));
    assert_eq!(
        std::fs::read(bundle.join("Contents/MacOS/rigel-desktop")).unwrap(),
        b"new"
    );
    // No leftovers next to the bundle.
    let names: Vec<_> = std::fs::read_dir(&apps)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");
}
