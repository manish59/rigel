//! Plugin store: install, list, remove, and the user's capability grants.
//!
//! Layout under the store root (the app data dir by default):
//!
//! ```text
//! plugins/
//!   grants.toml            # what the user allowed (never inside a collection)
//!   <id>/rigel-plugin.toml
//!   <id>/plugin.wasm
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::error::PluginError;
use crate::manifest::{Capabilities, FsAccess, MANIFEST_FILE, Manifest};

/// File name of the component inside an installed plugin directory.
pub const WASM_FILE: &str = "plugin.wasm";
const GRANTS_FILE: &str = "grants.toml";
/// Refuse components larger than this (compile time and memory).
const MAX_WASM_BYTES: usize = 64 * 1024 * 1024;

/// Hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// An installed plugin and its consent state.
#[derive(Debug, Clone)]
pub struct InstalledPlugin {
    /// The parsed manifest.
    pub manifest: Manifest,
    /// Install directory.
    pub dir: PathBuf,
    /// What the user has granted (already limited to what is requested now).
    pub granted: Capabilities,
    /// Requested capabilities that are not granted.
    pub missing: Capabilities,
}

/// Result of an install.
#[derive(Debug, Clone)]
pub struct InstallOutcome {
    /// Plugin id.
    pub id: String,
    /// Installed version.
    pub version: String,
    /// An older version was replaced.
    pub updated: bool,
    /// Requested capabilities not covered by existing grants (needs consent).
    pub needs_consent: Capabilities,
}

/// The on-disk plugin store.
#[derive(Debug, Clone)]
pub struct PluginStore {
    root: PathBuf,
}

impl PluginStore {
    /// A store rooted at `root` (created on first write).
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The default store under the app data dir (`RIGEL_PLUGIN_DIR` overrides).
    pub fn default_store() -> Self {
        if let Some(d) = std::env::var_os("RIGEL_PLUGIN_DIR") {
            return Self::at(d);
        }
        let base = directories::ProjectDirs::from("dev", "rigel", "rigel").map_or_else(
            || std::env::temp_dir().join("rigel"),
            |d| d.data_local_dir().to_owned(),
        );
        Self::at(base.join("plugins"))
    }

    /// Store root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn plugin_dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    /// Install from a directory (with `rigel-plugin.toml` and the wasm), a `.toml`
    /// manifest, or a `.wasm` file with a sibling `<stem>.toml` / `rigel-plugin.toml`.
    pub fn install_path(
        &self,
        path: &Path,
        expected_sha256: Option<&str>,
    ) -> Result<InstallOutcome, PluginError> {
        let (manifest_path, wasm_path) = if path.is_dir() {
            let m = path.join(MANIFEST_FILE);
            let w = ["plugin.wasm"]
                .iter()
                .map(|n| path.join(n))
                .find(|p| p.exists())
                .or_else(|| first_wasm(path))
                .ok_or_else(|| {
                    PluginError::Manifest(format!("no .wasm file in {}", path.display()))
                })?;
            (m, w)
        } else if path.extension().is_some_and(|e| e == "wasm") {
            let stem = path.with_extension("toml");
            let m = if stem.exists() {
                stem
            } else {
                path.with_file_name(MANIFEST_FILE)
            };
            (m, path.to_owned())
        } else {
            let w = path.with_extension("wasm");
            let w = if w.exists() {
                w
            } else {
                path.with_file_name(WASM_FILE)
            };
            (path.to_owned(), w)
        };
        let manifest = std::fs::read_to_string(&manifest_path)
            .map_err(|e| PluginError::Manifest(format!("{}: {e}", manifest_path.display())))?;
        let wasm = std::fs::read(&wasm_path)
            .map_err(|e| PluginError::Io(format!("{}: {e}", wasm_path.display())))?;
        self.install_bytes(&manifest, &wasm, expected_sha256)
    }

    /// Download `<url>` (the `.wasm`) and its manifest at `<url minus .wasm>.toml`, then
    /// install. `sha256` is mandatory and must match the wasm.
    pub async fn install_url(
        &self,
        url: &str,
        sha256: Option<&str>,
    ) -> Result<InstallOutcome, PluginError> {
        let sha256 = sha256.ok_or(PluginError::MissingSha256)?;
        let parsed = url::Url::parse(url).map_err(|e| PluginError::Download(e.to_string()))?;
        if !matches!(parsed.scheme(), "https" | "http") {
            return Err(PluginError::Download(format!(
                "unsupported scheme `{}`",
                parsed.scheme()
            )));
        }
        let mut manifest_url = parsed.clone();
        let path = parsed.path().strip_suffix(".wasm").ok_or_else(|| {
            PluginError::Download(
                "the URL must end in .wasm (manifest is fetched from the same path with .toml)"
                    .into(),
            )
        })?;
        manifest_url.set_path(&format!("{path}.toml"));
        let wasm = download(&parsed, MAX_WASM_BYTES).await?;
        // Verify before even parsing anything else the server sent.
        check_sha(&wasm, sha256)?;
        let manifest = download(&manifest_url, 256 * 1024).await?;
        let manifest = String::from_utf8(manifest)
            .map_err(|_| PluginError::Manifest("manifest is not UTF-8".into()))?;
        self.install_bytes(&manifest, &wasm, Some(sha256))
    }

    /// Install from in-memory manifest text and wasm bytes.
    pub fn install_bytes(
        &self,
        manifest_text: &str,
        wasm: &[u8],
        expected_sha256: Option<&str>,
    ) -> Result<InstallOutcome, PluginError> {
        let manifest = Manifest::parse(manifest_text)?;
        if wasm.len() > MAX_WASM_BYTES {
            return Err(PluginError::Manifest("wasm file is too large".into()));
        }
        if let Some(exp) = expected_sha256 {
            check_sha(wasm, exp)?;
        }
        check_sha(wasm, &manifest.sha256)?;
        // Reject anything that is not a loadable component of the declared kind.
        crate::loaded::LoadedPlugin::compile_check(&manifest, wasm)?;

        let existed = self.plugin_dir(&manifest.id).exists();
        std::fs::create_dir_all(&self.root)?;
        let staging = self.root.join(format!(".staging-{}", manifest.id));
        let _ = std::fs::remove_dir_all(&staging);
        std::fs::create_dir_all(&staging)?;
        std::fs::write(staging.join(MANIFEST_FILE), manifest_text)?;
        std::fs::write(staging.join(WASM_FILE), wasm)?;
        let dir = self.plugin_dir(&manifest.id);
        if existed {
            std::fs::remove_dir_all(&dir)?;
        }
        std::fs::rename(&staging, &dir)?;

        // Re-consent: keep only grants still requested; anything new stays ungranted.
        let mut grants = self.read_grants()?;
        let old = grants.remove(&manifest.id).unwrap_or_default();
        let kept = manifest.capabilities.clamp_grant(&old);
        let needs_consent = manifest.capabilities.missing_from(&kept);
        if !kept.is_empty() {
            grants.insert(manifest.id.clone(), kept);
        }
        self.write_grants(&grants)?;
        Ok(InstallOutcome {
            id: manifest.id,
            version: manifest.version,
            updated: existed,
            needs_consent,
        })
    }

    /// All installed plugins, sorted by id. Unreadable ones are skipped with a message.
    pub fn list(&self) -> Result<(Vec<InstalledPlugin>, Vec<String>), PluginError> {
        let mut out = vec![];
        let mut problems = vec![];
        let Ok(rd) = std::fs::read_dir(&self.root) else {
            return Ok((out, problems));
        };
        let grants = self.read_grants()?;
        for entry in rd.flatten() {
            let dir = entry.path();
            if !dir.is_dir() || entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            match std::fs::read_to_string(dir.join(MANIFEST_FILE))
                .map_err(|e| e.to_string())
                .and_then(|t| Manifest::parse(&t).map_err(|e| e.to_string()))
            {
                Ok(manifest) => out.push(self.describe(manifest, dir, &grants)),
                Err(e) => problems.push(format!("{}: {e}", dir.display())),
            }
        }
        out.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
        Ok((out, problems))
    }

    fn describe(
        &self,
        manifest: Manifest,
        dir: PathBuf,
        grants: &BTreeMap<String, Capabilities>,
    ) -> InstalledPlugin {
        let granted = grants
            .get(&manifest.id)
            .map(|g| manifest.capabilities.clamp_grant(g))
            .unwrap_or_default();
        let missing = manifest.capabilities.missing_from(&granted);
        InstalledPlugin {
            manifest,
            dir,
            granted,
            missing,
        }
    }

    /// One installed plugin.
    pub fn get(&self, id: &str) -> Result<InstalledPlugin, PluginError> {
        let dir = self.plugin_dir(id);
        let text = std::fs::read_to_string(dir.join(MANIFEST_FILE))
            .map_err(|_| PluginError::NotFound(id.into()))?;
        let manifest = Manifest::parse(&text)?;
        Ok(self.describe(manifest, dir, &self.read_grants()?))
    }

    /// The wasm bytes of an installed plugin, re-verified against the manifest hash.
    pub fn read_wasm(&self, plugin: &InstalledPlugin) -> Result<Vec<u8>, PluginError> {
        let wasm = std::fs::read(plugin.dir.join(WASM_FILE))?;
        check_sha(&wasm, &plugin.manifest.sha256)?;
        Ok(wasm)
    }

    /// Uninstall a plugin and drop its grants.
    pub fn remove(&self, id: &str) -> Result<(), PluginError> {
        let dir = self.plugin_dir(id);
        if !dir.join(MANIFEST_FILE).exists() {
            return Err(PluginError::NotFound(id.into()));
        }
        std::fs::remove_dir_all(dir)?;
        let mut grants = self.read_grants()?;
        if grants.remove(id).is_some() {
            self.write_grants(&grants)?;
        }
        Ok(())
    }

    /// Grant capabilities. Everything must have been requested by the manifest.
    pub fn grant(&self, id: &str, add: &Capabilities) -> Result<Capabilities, PluginError> {
        let plugin = self.get(id)?;
        let req = &plugin.manifest.capabilities;
        let unrequested = add.missing_from(req);
        // `missing_from` treats a directory-less request as missing, so check fs separately.
        if !unrequested.network.is_empty()
            || !unrequested.env.is_empty()
            || !unrequested.secrets.is_empty()
            || unrequested.time
            || unrequested.random
            || (add.filesystem.is_some() && req.filesystem.is_none())
        {
            return Err(PluginError::Denied(format!(
                "plugin `{id}` did not request: {}",
                Capabilities {
                    filesystem: if req.filesystem.is_none() {
                        add.filesystem.clone()
                    } else {
                        None
                    },
                    ..unrequested
                }
                .describe()
                .join(", ")
            )));
        }
        if let Some(fs) = &add.filesystem {
            if fs.dir.is_none() {
                return Err(PluginError::Denied(
                    "a filesystem grant needs a directory".into(),
                ));
            }
            if fs.write && req.filesystem.as_ref().is_some_and(|r| !r.write) {
                return Err(PluginError::Denied(
                    "plugin requested read-only filesystem access".into(),
                ));
            }
        }
        let mut grants = self.read_grants()?;
        let cur = grants.entry(id.to_owned()).or_default();
        merge_into(cur, add);
        let result = cur.clone();
        self.write_grants(&grants)?;
        Ok(result)
    }

    /// Revoke capabilities (`None` revokes everything).
    pub fn revoke(&self, id: &str, what: Option<&Capabilities>) -> Result<(), PluginError> {
        self.get(id)?;
        let mut grants = self.read_grants()?;
        match what {
            None => {
                grants.remove(id);
            }
            Some(w) => {
                if let Some(cur) = grants.get_mut(id) {
                    cur.network.retain(|x| !w.network.contains(x));
                    cur.env.retain(|x| !w.env.contains(x));
                    cur.secrets.retain(|x| !w.secrets.contains(x));
                    cur.time &= !w.time;
                    cur.random &= !w.random;
                    if w.filesystem.is_some() {
                        cur.filesystem = None;
                    }
                }
            }
        }
        self.write_grants(&grants)
    }

    fn read_grants(&self) -> Result<BTreeMap<String, Capabilities>, PluginError> {
        match std::fs::read_to_string(self.root.join(GRANTS_FILE)) {
            Ok(t) => {
                toml::from_str(&t).map_err(|e| PluginError::Manifest(format!("{GRANTS_FILE}: {e}")))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(e.into()),
        }
    }

    fn write_grants(&self, grants: &BTreeMap<String, Capabilities>) -> Result<(), PluginError> {
        std::fs::create_dir_all(&self.root)?;
        let text = toml::to_string_pretty(grants).map_err(|e| PluginError::Io(e.to_string()))?;
        let tmp = self.root.join(".grants.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(tmp, self.root.join(GRANTS_FILE))?;
        Ok(())
    }
}

fn merge_into(cur: &mut Capabilities, add: &Capabilities) {
    for (dst, src) in [
        (&mut cur.network, &add.network),
        (&mut cur.env, &add.env),
        (&mut cur.secrets, &add.secrets),
    ] {
        for x in src {
            if !dst.contains(x) {
                dst.push(x.clone());
            }
        }
    }
    cur.time |= add.time;
    cur.random |= add.random;
    if let Some(fs) = &add.filesystem {
        cur.filesystem = Some(FsAccess {
            dir: fs.dir.clone(),
            write: fs.write,
        });
    }
}

fn check_sha(bytes: &[u8], expected: &str) -> Result<(), PluginError> {
    let actual = sha256_hex(bytes);
    if actual.eq_ignore_ascii_case(expected.trim()) {
        Ok(())
    } else {
        Err(PluginError::Sha256Mismatch {
            expected: expected.trim().to_ascii_lowercase(),
            actual,
        })
    }
}

fn first_wasm(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "wasm"))
}

async fn download(url: &url::Url, max: usize) -> Result<Vec<u8>, PluginError> {
    let err = |e: reqwest::Error| PluginError::Download(e.to_string());
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .map_err(err)?;
    let mut resp = client.get(url.clone()).send().await.map_err(err)?;
    if !resp.status().is_success() {
        return Err(PluginError::Download(format!(
            "{url}: HTTP {}",
            resp.status()
        )));
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(err)? {
        if out.len() + chunk.len() > max {
            return Err(PluginError::Download(format!(
                "{url}: larger than {max} bytes"
            )));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}
