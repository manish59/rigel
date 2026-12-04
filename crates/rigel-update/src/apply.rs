//! Stage and install a verified download, per install type (ADR 0018).
//!
//! Staging does the slow and fallible work while the app keeps running (mount the dmg and
//! copy the bundle, unpack the tarball) and leaves the new files next to the old ones.
//! Installing is then a rename or two, so "Restart to update" is quick and a failure
//! leaves the old version in place.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::UpdateError;
use crate::install::InstallKind;
use crate::manifest::AssetKind;
use crate::platform::Product;

/// New files ready to swap in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Staged {
    /// A copied `.app` bundle next to the running one.
    MacBundle {
        /// The staged bundle (`.Rigel.app.new`).
        new_bundle: PathBuf,
        /// The bundle it replaces.
        target: PathBuf,
    },
    /// An MSI to run after the app quits.
    Msi {
        /// The verified installer.
        msi: PathBuf,
    },
    /// A file (AppImage or binary) to rename over the running one.
    Replace {
        /// The staged file, in the target's directory.
        new_file: PathBuf,
        /// The file it replaces.
        target: PathBuf,
    },
    /// Rigel cannot write its own location: the user runs the installer.
    OpenInstaller {
        /// The verified installer.
        file: PathBuf,
        /// Why self-install is not possible.
        reason: String,
    },
}

/// What to start after installing (the caller quits right after).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Relaunch {
    /// Open an app bundle (`open -n`).
    OpenApp(PathBuf),
    /// Open a file with the system handler (an installer).
    OpenFile(PathBuf),
    /// Run this executable.
    Exec(PathBuf),
    /// Run an installer program.
    Installer {
        /// Program.
        program: String,
        /// Arguments.
        args: Vec<String>,
    },
    /// Nothing (the CLI just exits).
    Nothing,
}

fn apply_err(m: impl Into<String>) -> UpdateError {
    UpdateError::Apply(m.into())
}

/// True when a new file can be created in `dir`.
pub fn dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".rigel-write-test-{}", std::process::id()));
    match std::fs::File::create(&probe) {
        Ok(_) => {
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

fn exe_name(product: Product) -> String {
    format!("{}{}", product.binary(), std::env::consts::EXE_SUFFIX)
}

/// Find `name` under `dir` (at most three levels down).
fn find_file(dir: &Path, name: &str, depth: u8) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut subdirs = Vec::new();
    for e in entries.flatten() {
        let p = e.path();
        let ft = e.file_type().ok()?;
        if ft.is_file() && e.file_name().to_string_lossy() == name {
            return Some(p);
        }
        if ft.is_dir() {
            subdirs.push(p);
        }
    }
    if depth == 0 {
        return None;
    }
    subdirs
        .into_iter()
        .find_map(|d| find_file(&d, name, depth - 1))
}

fn run(cmd: &mut Command, what: &str) -> Result<(), UpdateError> {
    let out = cmd
        .output()
        .map_err(|e| apply_err(format!("cannot run {what}: {e}")))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(apply_err(format!(
            "{what} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

/// Unpack a `.tar.gz` or `.zip` with the system `tar` (bsdtar reads zip on Windows and macOS).
pub fn extract(archive: &Path, kind: AssetKind, into: &Path) -> Result<(), UpdateError> {
    std::fs::create_dir_all(into)?;
    let flag = if kind == AssetKind::TarGz {
        "-xzf"
    } else {
        "-xf"
    };
    run(
        Command::new("tar")
            .arg(flag)
            .arg(archive)
            .arg("-C")
            .arg(into),
        "tar",
    )
}

#[cfg(unix)]
fn make_executable(p: &Path) -> Result<(), UpdateError> {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o755))?;
    Ok(())
}

#[cfg(not(unix))]
fn make_executable(_: &Path) -> Result<(), UpdateError> {
    Ok(())
}

fn sibling(target: &Path, suffix: &str) -> Result<PathBuf, UpdateError> {
    let name = target
        .file_name()
        .ok_or_else(|| apply_err("bad install path"))?
        .to_string_lossy();
    Ok(target.with_file_name(format!(".{name}.{suffix}")))
}

/// Copy `src` to a hidden file next to `target`, executable.
fn stage_file(src: &Path, target: &Path) -> Result<Staged, UpdateError> {
    let dir = target
        .parent()
        .ok_or_else(|| apply_err("bad install path"))?;
    if !dir_writable(dir) {
        return Err(apply_err(format!(
            "{} is not writable; reinstall from the release page or run with permission to write there",
            dir.display()
        )));
    }
    let new_file = sibling(target, "new")?;
    let _ = std::fs::remove_file(&new_file);
    std::fs::copy(src, &new_file)?;
    make_executable(&new_file)?;
    Ok(Staged::Replace {
        new_file,
        target: target.to_owned(),
    })
}

/// Mount a dmg read-only and copy its `.app` next to `bundle`.
fn stage_dmg(dmg: &Path, bundle: &Path, work: &Path) -> Result<Staged, UpdateError> {
    let parent = bundle
        .parent()
        .ok_or_else(|| apply_err("bad bundle path"))?;
    if !dir_writable(parent) {
        return Ok(Staged::OpenInstaller {
            file: dmg.to_owned(),
            reason: format!("{} is not writable by this user", parent.display()),
        });
    }
    let mnt = work.join(format!("mnt-{}", std::process::id()));
    std::fs::create_dir_all(&mnt)?;
    run(
        Command::new("/usr/bin/hdiutil")
            .args([
                "attach",
                "-nobrowse",
                "-readonly",
                "-noautoopen",
                "-quiet",
                "-mountpoint",
            ])
            .arg(&mnt)
            .arg(dmg),
        "hdiutil attach",
    )?;
    let result = (|| {
        let app = std::fs::read_dir(&mnt)?
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|e| e == "app"))
            .ok_or_else(|| apply_err("the disk image has no .app"))?;
        let new_bundle = sibling(bundle, "new")?;
        if new_bundle.exists() {
            std::fs::remove_dir_all(&new_bundle)?;
        }
        run(
            Command::new("/usr/bin/ditto").arg(&app).arg(&new_bundle),
            "ditto",
        )?;
        let exe = new_bundle.join("Contents/MacOS");
        if find_file(&exe, &exe_name(Product::Desktop), 0).is_none() {
            let _ = std::fs::remove_dir_all(&new_bundle);
            return Err(apply_err("the new bundle has no rigel-desktop executable"));
        }
        Ok(Staged::MacBundle {
            new_bundle,
            target: bundle.to_owned(),
        })
    })();
    let _ = Command::new("/usr/bin/hdiutil")
        .args(["detach", "-quiet", "-force"])
        .arg(&mnt)
        .output();
    let _ = std::fs::remove_dir(&mnt);
    result
}

/// Prepare a verified download for installing. `work` is a scratch directory.
pub fn stage(
    kind: &InstallKind,
    product: Product,
    downloaded: &Path,
    asset: AssetKind,
    work: &Path,
) -> Result<Staged, UpdateError> {
    match (kind, asset) {
        (InstallKind::MacApp { bundle }, AssetKind::Dmg) => stage_dmg(downloaded, bundle, work),
        (InstallKind::WindowsMsi { .. }, AssetKind::Msi) => Ok(Staged::Msi {
            msi: downloaded.to_owned(),
        }),
        (InstallKind::AppImage { path }, AssetKind::AppImage) => stage_file(downloaded, path),
        (InstallKind::Standalone { exe }, AssetKind::TarGz | AssetKind::Zip) => {
            let out = work.join(format!("unpack-{}", std::process::id()));
            if out.exists() {
                std::fs::remove_dir_all(&out)?;
            }
            extract(downloaded, asset, &out)?;
            let bin = find_file(&out, &exe_name(product), 3)
                .ok_or_else(|| apply_err(format!("the archive has no {}", exe_name(product))));
            let staged = bin.and_then(|b| stage_file(&b, exe));
            let _ = std::fs::remove_dir_all(&out);
            staged
        }
        (InstallKind::Managed(_) | InstallKind::Development, _) => Err(apply_err(
            "this installation is managed elsewhere and does not update itself",
        )),
        (k, a) => Err(apply_err(format!(
            "cannot apply a {a:?} file to a {}",
            k.label()
        ))),
    }
}

/// Swap the staged files in. Returns what to start once the caller has quit.
pub fn install(staged: &Staged) -> Result<Relaunch, UpdateError> {
    match staged {
        Staged::MacBundle { new_bundle, target } => {
            let old = sibling(target, &format!("old-{}", std::process::id()))?;
            std::fs::rename(target, &old)
                .map_err(|e| apply_err(format!("cannot move the old app aside: {e}")))?;
            if let Err(e) = std::fs::rename(new_bundle, target) {
                let _ = std::fs::rename(&old, target);
                return Err(apply_err(format!("cannot move the new app in place: {e}")));
            }
            let _ = std::fs::remove_dir_all(&old);
            Ok(Relaunch::OpenApp(target.clone()))
        }
        Staged::Msi { msi } => Ok(Relaunch::Installer {
            program: "msiexec".into(),
            args: vec![
                "/i".into(),
                msi.to_string_lossy().into_owned(),
                "/passive".into(),
                "/norestart".into(),
            ],
        }),
        Staged::Replace { new_file, target } => {
            replace_file(new_file, target, cfg!(windows))?;
            Ok(Relaunch::Exec(target.clone()))
        }
        Staged::OpenInstaller { file, .. } => Ok(Relaunch::OpenFile(file.clone())),
    }
}

/// Put `new_file` at `target`. With `rename_aside` (Windows, where a running
/// `.exe` cannot be overwritten or deleted but can be renamed) the old file is
/// first renamed to `.<name>.old` (removed by [`cleanup`] on the next start)
/// and put back if the second rename fails. Otherwise one atomic rename.
fn replace_file(new_file: &Path, target: &Path, rename_aside: bool) -> Result<(), UpdateError> {
    if !rename_aside {
        return std::fs::rename(new_file, target)
            .map_err(|e| apply_err(format!("cannot replace {}: {e}", target.display())));
    }
    let old = sibling(target, "old")?;
    let _ = std::fs::remove_file(&old);
    std::fs::rename(target, &old)
        .map_err(|e| apply_err(format!("cannot move the old binary aside: {e}")))?;
    if let Err(e) = std::fs::rename(new_file, target) {
        let _ = std::fs::rename(&old, target);
        return Err(apply_err(format!(
            "cannot move the new binary in place: {e}"
        )));
    }
    Ok(())
}

/// Start what [`install`] returned, detached.
pub fn relaunch(r: &Relaunch) -> Result<(), UpdateError> {
    let spawn = |c: &mut Command| {
        c.spawn()
            .map(|_| ())
            .map_err(|e| apply_err(format!("cannot start: {e}")))
    };
    match r {
        Relaunch::OpenApp(p) => spawn(Command::new("/usr/bin/open").arg("-n").arg(p)),
        Relaunch::OpenFile(p) => {
            if cfg!(target_os = "macos") {
                spawn(Command::new("/usr/bin/open").arg(p))
            } else if cfg!(windows) {
                spawn(Command::new("explorer").arg(p))
            } else {
                spawn(Command::new("xdg-open").arg(p))
            }
        }
        Relaunch::Exec(p) => spawn(&mut Command::new(p)),
        Relaunch::Installer { program, args } => spawn(Command::new(program).args(args)),
        Relaunch::Nothing => Ok(()),
    }
}

/// Remove files an earlier update left behind (`.rigel.exe.old`, stale `.new` files).
pub fn cleanup(kind: &InstallKind) {
    let target = match kind {
        InstallKind::Standalone { exe } | InstallKind::WindowsMsi { exe } => exe,
        InstallKind::AppImage { path } => path,
        InstallKind::MacApp { bundle } => {
            if let Ok(p) = sibling(bundle, "new")
                && p.exists()
            {
                let _ = std::fs::remove_dir_all(p);
            }
            return;
        }
        _ => return,
    };
    for s in ["old", "new"] {
        if let Ok(p) = sibling(target, s) {
            let _ = std::fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Windows path (rename the running exe aside, then rename the new one
    /// in) runs on every OS here; CI on windows-2022 runs it for real too.
    #[test]
    fn rename_aside_replaces_and_cleanup_removes_the_old_binary() {
        let d = tempfile::tempdir().unwrap();
        let target = d.path().join("rigel.exe");
        std::fs::write(&target, "v1").unwrap();
        let new_file = sibling(&target, "new").unwrap();
        std::fs::write(&new_file, "v2").unwrap();
        replace_file(&new_file, &target, true).unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "v2");
        let old = d.path().join(".rigel.exe.old");
        assert_eq!(std::fs::read_to_string(&old).unwrap(), "v1");
        assert!(!new_file.exists());
        cleanup(&InstallKind::Standalone {
            exe: target.clone(),
        });
        assert!(!old.exists());
        assert!(target.exists());
    }

    #[test]
    fn rename_aside_restores_the_old_binary_when_the_new_one_is_missing() {
        let d = tempfile::tempdir().unwrap();
        let target = d.path().join("rigel.exe");
        std::fs::write(&target, "v1").unwrap();
        let err = replace_file(&d.path().join("missing"), &target, true).unwrap_err();
        assert!(err.to_string().contains("new binary"), "{err}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "v1");
    }

    #[test]
    fn msi_hands_off_to_msiexec() {
        let staged = Staged::Msi {
            msi: PathBuf::from(r"C:\Temp\rigel.msi"),
        };
        match install(&staged).unwrap() {
            Relaunch::Installer { program, args } => {
                assert_eq!(program, "msiexec");
                assert_eq!(args[0], "/i");
                assert!(args.contains(&"/passive".to_owned()));
            }
            other => panic!("{other:?}"),
        }
    }
}
