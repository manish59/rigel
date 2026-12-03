//! `rigel-release-sign`: release-side tool for signed updates (ADR 0017).
//!
//! ```text
//! rigel-release-sign keygen [--out SEED_FILE]
//! rigel-release-sign manifest --version V --channel stable|beta --dist DIR [--url-base URL]
//!                             [--notes FILE] [--min-supported V] [--pub-date RFC3339] --out FILE
//! rigel-release-sign sign FILE            # key from $RIGEL_UPDATE_SIGNING_KEY; writes FILE.sig
//! rigel-release-sign verify FILE --key PUBLIC_KEY_BASE64
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use rigel_update::manifest::{Asset, AssetKind, Channel, Manifest, SCHEMA};
use rigel_update::platform::{Product, target_key_for};
use rigel_update::{Version, download, keys};

const KEY_ENV: &str = "RIGEL_UPDATE_SIGNING_KEY";

fn usage() -> ExitCode {
    eprintln!(
        "usage:\n  rigel-release-sign keygen [--out SEED_FILE]\n  rigel-release-sign manifest --version V --channel stable|beta --dist DIR [--url-base URL] [--notes FILE] [--min-supported V] [--pub-date RFC3339] --out FILE\n  rigel-release-sign sign FILE        (seed from ${KEY_ENV})\n  rigel-release-sign verify FILE --key PUBLIC_KEY"
    );
    ExitCode::from(2)
}

/// `--name value` pairs and positional arguments.
struct Args {
    flags: BTreeMap<String, String>,
    pos: Vec<String>,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut flags = BTreeMap::new();
    let mut pos = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if let Some(name) = a.strip_prefix("--") {
            let v = it.next().ok_or_else(|| format!("--{name} needs a value"))?;
            flags.insert(name.to_owned(), v.clone());
        } else {
            pos.push(a.clone());
        }
    }
    Ok(Args { flags, pos })
}

/// Map a release file name to its manifest key and kind.
fn classify(name: &str, version: &str) -> Option<(String, AssetKind)> {
    let triple = |t: &str| -> Option<(&'static str, &'static str)> {
        Some(match t {
            "aarch64-apple-darwin" => ("macos", "aarch64"),
            "x86_64-apple-darwin" => ("macos", "x86_64"),
            "aarch64-unknown-linux-gnu" => ("linux", "aarch64"),
            "x86_64-unknown-linux-gnu" => ("linux", "x86_64"),
            "x86_64-pc-windows-msvc" => ("windows", "x86_64"),
            _ => return None,
        })
    };
    let (product, rest) = if let Some(r) = name.strip_prefix(&format!("rigel-desktop-{version}-")) {
        (Product::Desktop, r)
    } else if let Some(r) = name.strip_prefix(&format!("rigel-{version}-")) {
        (Product::Cli, r)
    } else {
        return None;
    };
    let (stem, kind) = [
        (".tar.gz", AssetKind::TarGz),
        (".zip", AssetKind::Zip),
        (".dmg", AssetKind::Dmg),
        (".msi", AssetKind::Msi),
        (".AppImage", AssetKind::AppImage),
    ]
    .into_iter()
    .find_map(|(ext, k)| rest.strip_suffix(ext).map(|s| (s, k)))?;
    let key = match (product, kind) {
        (Product::Desktop, AssetKind::AppImage) => {
            let arch = if stem == "aarch64" || stem == "x86_64" {
                stem
            } else {
                return None;
            };
            target_key_for(product, "linux", arch, Some("appimage"))
        }
        (Product::Desktop, AssetKind::Zip) => {
            let (os, arch) = triple(stem)?;
            target_key_for(product, os, arch, Some("zip"))
        }
        (Product::Cli, AssetKind::Dmg | AssetKind::Msi | AssetKind::AppImage) => return None,
        _ => {
            let (os, arch) = triple(stem)?;
            target_key_for(product, os, arch, None)
        }
    };
    Some((key, kind))
}

fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

fn manifest(a: &Args) -> Result<(), String> {
    let get = |k: &str| {
        a.flags
            .get(k)
            .cloned()
            .ok_or_else(|| format!("--{k} is required"))
    };
    let version = get("version")?;
    version.parse::<Version>().map_err(|e| e.to_string())?;
    let channel: Channel = get("channel")?.parse()?;
    let dist = PathBuf::from(get("dist")?);
    let out = PathBuf::from(get("out")?);
    let url_base = a.flags.get("url-base").cloned().unwrap_or_else(|| {
        format!("https://github.com/manish59/rigel/releases/download/v{version}")
    });
    let notes = match a.flags.get("notes") {
        Some(p) => std::fs::read_to_string(p).map_err(|e| format!("{p}: {e}"))?,
        None => String::new(),
    };
    let min_supported = a.flags.get("min-supported").cloned();
    let mut assets = BTreeMap::new();
    let mut names: Vec<_> = std::fs::read_dir(&dist)
        .map_err(|e| format!("{}: {e}", dist.display()))?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    for name in names {
        let Some((key, kind)) = classify(&name, &version) else {
            continue;
        };
        let path = dist.join(&name);
        let size = std::fs::metadata(&path).map_err(|e| e.to_string())?.len();
        let sha256 = download::sha256_file(&path).map_err(|e| e.to_string())?;
        let url = format!("{}/{name}", url_base.trim_end_matches('/'));
        eprintln!("{key:36} {name}");
        assets.insert(
            key,
            Asset {
                url,
                sha256,
                size,
                kind,
            },
        );
    }
    if assets.is_empty() {
        return Err(format!(
            "no release artifacts for {version} in {}",
            dist.display()
        ));
    }
    let m = Manifest {
        schema: SCHEMA,
        channel,
        version,
        pub_date: a.flags.get("pub-date").cloned().unwrap_or_else(now_rfc3339),
        notes,
        min_supported,
        assets,
    };
    m.validate().map_err(|e| e.to_string())?;
    let bytes = m.to_bytes().map_err(|e| e.to_string())?;
    std::fs::write(&out, bytes).map_err(|e| format!("{}: {e}", out.display()))?;
    println!("{}", out.display());
    Ok(())
}

fn sign(a: &Args) -> Result<(), String> {
    let file = a.pos.first().ok_or("sign needs a FILE")?;
    let seed = std::env::var(KEY_ENV).map_err(|_| format!("set {KEY_ENV} to the base64 seed"))?;
    let bytes = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
    let sig = keys::sign(&seed, &bytes).map_err(|e| e.to_string())?;
    let out = format!("{file}.sig");
    std::fs::write(&out, format!("{sig}\n")).map_err(|e| format!("{out}: {e}"))?;
    let public = keys::public_key(&seed).map_err(|e| e.to_string())?;
    eprintln!("signed {file} with public key {public}");
    println!("{out}");
    Ok(())
}

fn verify(a: &Args) -> Result<(), String> {
    let file = a.pos.first().ok_or("verify needs a FILE")?;
    let key = a.flags.get("key").ok_or("--key is required")?;
    let bytes = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
    let sig =
        std::fs::read_to_string(format!("{file}.sig")).map_err(|e| format!("{file}.sig: {e}"))?;
    keys::TrustedKeys::from_base64(&[key])
        .and_then(|k| k.verify(&bytes, &sig))
        .map_err(|e| e.to_string())?;
    Manifest::parse(&bytes).map_err(|e| e.to_string())?;
    println!("OK: {file} is signed by {key}");
    Ok(())
}

fn keygen(a: &Args) -> Result<(), String> {
    let (seed, public) = keys::keygen().map_err(|e| e.to_string())?;
    match a.flags.get("out") {
        Some(p) => {
            write_secret(Path::new(p), &seed)?;
            eprintln!(
                "private seed written to {p} (keep it offline; store it as the {KEY_ENV} secret)"
            );
        }
        None => {
            eprintln!(
                "private seed (store as the {KEY_ENV} Actions secret, then delete this output):"
            );
            println!("{seed}");
        }
    }
    eprintln!("public key (paste into crates/rigel-update/src/keys.rs RELEASE_KEYS):");
    println!("{public}");
    Ok(())
}

fn write_secret(p: &Path, text: &str) -> Result<(), String> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        o.mode(0o600);
    }
    let mut f = o.open(p).map_err(|e| format!("{}: {e}", p.display()))?;
    std::io::Write::write_all(&mut f, format!("{text}\n").as_bytes()).map_err(|e| e.to_string())
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let Some((cmd, rest)) = argv.split_first() else {
        return usage();
    };
    let args = match parse(rest) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}");
            return usage();
        }
    };
    let r = match cmd.as_str() {
        "keygen" => keygen(&args),
        "manifest" => manifest(&args),
        "sign" => sign(&args),
        "verify" => verify(&args),
        _ => return usage(),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_file_names_map_to_keys() {
        let v = "1.2.0";
        let c = |n: &str| classify(n, v).map(|(k, _)| k);
        assert_eq!(
            c("rigel-desktop-1.2.0-aarch64-apple-darwin.dmg").as_deref(),
            Some("desktop-macos-aarch64")
        );
        assert_eq!(
            c("rigel-desktop-1.2.0-x86_64-pc-windows-msvc.msi").as_deref(),
            Some("desktop-windows-x86_64")
        );
        assert_eq!(
            c("rigel-desktop-1.2.0-x86_64-pc-windows-msvc.zip").as_deref(),
            Some("desktop-windows-x86_64-zip")
        );
        assert_eq!(
            c("rigel-desktop-1.2.0-aarch64.AppImage").as_deref(),
            Some("desktop-linux-aarch64-appimage")
        );
        assert_eq!(
            c("rigel-desktop-1.2.0-x86_64-unknown-linux-gnu.tar.gz").as_deref(),
            Some("desktop-linux-x86_64")
        );
        assert_eq!(
            c("rigel-1.2.0-aarch64-apple-darwin.tar.gz").as_deref(),
            Some("cli-macos-aarch64")
        );
        assert_eq!(
            c("rigel-1.2.0-x86_64-pc-windows-msvc.zip").as_deref(),
            Some("cli-windows-x86_64")
        );
        for skip in [
            "rigel_1.2.0_amd64.deb",
            "rigel-1.2.0.x86_64.rpm",
            "SHA256SUMS",
            "rigel-1.1.0-x86_64-apple-darwin.tar.gz",
        ] {
            assert_eq!(c(skip), None, "{skip}");
        }
    }

    #[test]
    fn date_format() {
        let d = now_rfc3339();
        assert_eq!(d.len(), 20);
        assert!(d.ends_with('Z') && d.as_bytes()[10] == b'T');
    }
}
