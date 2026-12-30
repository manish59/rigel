//! Fake update states for screenshot runs (`--demo` with `RIGEL_DEMO_UPDATE=<state>`).
//! Nothing here touches the network or the disk.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use rigel_update::apply::Staged;
use rigel_update::download::{Progress, Stage};
use rigel_update::install::InstallKind;
use rigel_update::policy::{self, Managed, ManagedUpdates};
use rigel_update::{Asset, AssetKind, Channel, PackageManager, Release, Version};

use crate::updater::{Phase, Retry, Updater};

const NOTES: &str = "## Highlights\n\n- **Load testing:** ramp profiles and arrival-rate mode, with live p95 and error charts.\n- **Mock servers** can serve an OpenAPI spec directly, with examples and validation.\n- Request history now keeps the last 500 sends per collection.\n\n## Fixes\n\n- OAuth 2.0 token refresh no longer races when two requests start together.\n- The response viewer keeps its scroll position when switching tabs.\n\n## Security\n\n- Updates are verified with an Ed25519 release signature before anything is installed.";

fn release(current: &Version) -> Release {
    let v = Version::new(current.major, current.minor + 1, 0);
    Release {
        version: v,
        channel: Channel::Stable,
        pub_date: "2026-12-02T16:00:00Z".into(),
        notes: NOTES.into(),
        asset: Asset {
            url: "https://github.com/manish59/rigel/releases/download/v0.2.0/rigel-desktop-0.2.0-aarch64-apple-darwin.dmg".into(),
            sha256: "4f1c2a9be0d6ad5c8b37e6e7c5d2b7f60d1e9f3a2b8c4d5e6f708192a3b4c5d6".into(),
            size: 38_412_288,
            kind: AssetKind::Dmg,
        },
        target: "desktop-macos-aarch64".into(),
        required: false,
        downgrade: false,
    }
}

/// Put `u` into the named state.
pub fn apply(u: &mut Updater, state: &str) {
    u.demo = true;
    u.install = InstallKind::MacApp {
        bundle: PathBuf::from("/Applications/Rigel.app"),
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    u.user.last_checked = Some(now - 4 * 60);
    let r = Box::new(release(&u.current));
    u.phase = match state {
        "checking" => Phase::Checking,
        "available" => Phase::Available(r),
        "downloading" => {
            let p = Arc::new(Progress::default());
            p.total.store(r.asset.size, Ordering::Relaxed);
            p.done.store(r.asset.size * 42 / 100, Ordering::Relaxed);
            Phase::Downloading {
                release: r,
                progress: p,
            }
        }
        "verifying" | "preparing" => {
            let p = Arc::new(Progress::default());
            p.total.store(r.asset.size, Ordering::Relaxed);
            p.done.store(r.asset.size, Ordering::Relaxed);
            p.set_stage(if state == "verifying" {
                Stage::Verifying
            } else {
                Stage::Preparing
            });
            Phase::Downloading {
                release: r,
                progress: p,
            }
        }
        "ready" => Phase::Ready {
            release: r,
            staged: Staged::MacBundle {
                new_bundle: PathBuf::from("/Applications/.Rigel.app.new"),
                target: PathBuf::from("/Applications/Rigel.app"),
            },
        },
        "error" => Phase::Error {
            title: "Couldn't check for updates".into(),
            message: "The update manifest is not signed by a Rigel release key.".into(),
            details: "Manifest: https://github.com/manish59/rigel/releases/latest/download/latest-stable.json\nChannel: stable\nThis build: 0.1.0 (desktop-macos-aarch64)\nInstall: macOS app\nError: the update manifest is not signed by a Rigel release key\n\nNothing was installed. Rigel installs only files listed in a manifest signed by the Rigel release key, and only when their size and SHA-256 match.".into(),
            retry: Retry::Check,
            release: None,
        },
        "managed" => {
            u.managed = Managed {
                updates: ManagedUpdates {
                    enabled: Some(true),
                    channel: Some(Channel::Stable),
                    pin_version: Some(u.current.to_string()),
                    base_url: Some("https://artifacts.acme.internal/rigel".into()),
                    auto_download: Some(false),
                },
                sources: vec!["/Library/Managed Preferences/dev.rigel.Rigel.plist".into()],
                error: None,
            };
            Phase::UpToDate {
                latest: Some(u.current.to_string()),
                note: Some(format!("Pinned to {} by your organization.", u.current)),
            }
        }
        "disabled" => {
            u.managed = Managed {
                updates: ManagedUpdates {
                    enabled: Some(false),
                    ..Default::default()
                },
                sources: vec!["/Library/Application Support/Rigel/policy.toml".into()],
                error: None,
            };
            Phase::Idle
        }
        "package" => {
            u.install = InstallKind::Managed(PackageManager::Homebrew);
            Phase::Available(r)
        }
        _ => Phase::UpToDate {
            latest: Some(u.current.to_string()),
            note: None,
        },
    };
    u.eff = policy::effective(&u.user, &u.managed);
}
