//! Git-friendly on-disk format.
//!
//! ```text
//! my-api/
//!   rigel.toml                 collection meta, auth, scripts
//!   users/                     a folder
//!     folder.toml              optional: name, seq, auth, scripts
//!     get-user.req.toml        one file per request
//! ```
//!
//! One small file per request keeps diffs readable and merge conflicts
//! local to the request that changed. Environments live in the project
//! (`<project>/environments/`, see [`crate::project`]).

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    Collection, CollectionMeta, Environment, Folder, FolderMeta, Item, Request, RequestItem,
};

pub const COLLECTION_FILE: &str = "rigel.toml";
pub const FOLDER_FILE: &str = "folder.toml";
pub const ENV_DIR: &str = "environments";
pub const REQUEST_EXT: &str = ".req.toml";

/// Extension of a manual step (`kind = "manual"`, ADR 0041); loads like a `*.req.toml`.
pub const MANUAL_EXT: &str = ".manual.toml";

/// True when a file name is an item file (`*.req.toml` or `*.manual.toml`).
pub fn is_item_file(name: &str) -> bool {
    name.ends_with(REQUEST_EXT) || name.ends_with(MANUAL_EXT)
}

/// Extension of the earlier realtime connection files, still read.
pub const LEGACY_WS_EXT: &str = ".ws.toml";

#[derive(Debug, Error)]
pub enum FsError {
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{path}: invalid TOML: {source}{hint}", hint = escape_hint(source))]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
    #[error("failed to serialize {what}: {source}")]
    Serialize {
        what: String,
        source: toml::ser::Error,
    },
    #[error("{0} is not a Rigel collection (missing {COLLECTION_FILE})")]
    NotACollection(PathBuf),
    #[error(
        "{0} is not in a Rigel project (no {file} in it or above it); run `rigel new project`",
        file = crate::project::PROJECT_FILE
    )]
    NotInProject(PathBuf),
    /// A file's content is not usable (for example a bad `[hosts]` key).
    #[error("{0}")]
    Invalid(String),
}

/// A hint for the most common hand-edit mistake: a Windows path such as
/// `C:\Users\me` inside a double-quoted TOML string, where `\U` is an escape.
fn escape_hint(e: &toml::de::Error) -> &'static str {
    let m = e.message();
    if m.contains("escape") || m.contains("unicode") {
        "\nhint: backslashes in \"double quotes\" start escape codes. For Windows paths use \
         single quotes ('C:\\Users\\me\\app.db'), forward slashes (\"C:/Users/me/app.db\") \
         or double each backslash"
    } else {
        ""
    }
}

fn read(path: &Path) -> Result<String, FsError> {
    read_text(path)
}

/// Read a collection text file, with CRLF line endings turned into LF
/// (a Windows checkout with `core.autocrlf=true` has CRLF; see
/// [`crate::portable::normalize_newlines`]).
pub fn read_text(path: &Path) -> Result<String, FsError> {
    let text = std::fs::read_to_string(path).map_err(|source| FsError::Io {
        path: path.to_owned(),
        source,
    })?;
    Ok(match crate::portable::normalize_newlines(&text) {
        std::borrow::Cow::Borrowed(_) => text,
        std::borrow::Cow::Owned(lf) => lf,
    })
}

fn parse<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<T, FsError> {
    toml::from_str(&read(path)?).map_err(|source| FsError::Parse {
        path: path.to_owned(),
        source,
    })
}

fn to_toml<T: Serialize>(path: &Path, value: &T) -> Result<String, FsError> {
    toml::to_string_pretty(value).map_err(|source| FsError::Serialize {
        what: path.display().to_string(),
        source,
    })
}

fn write<T: Serialize>(path: &Path, value: &T) -> Result<(), FsError> {
    let text = to_toml(path, value)?;
    let text = match literal_scripts(&text, std::fs::read_to_string(path).ok().as_deref()) {
        Cow::Borrowed(_) => text,
        Cow::Owned(t) => t,
    };
    write_text(path, &text)
}

/// Multi-line script `code` values, as `'''` literal blocks wherever a literal string can hold
/// them (backslashes and quotes stay readable, and a hand-written literal block is not
/// churned by a save into `"""`). A value the previous file already held as a basic string
/// keeps that style. The result is checked: if it does not parse to exactly what the
/// serializer wrote, the serializer's text is returned unchanged.
fn literal_scripts<'a>(text: &'a str, previous: Option<&str>) -> Cow<'a, str> {
    let found = basic_code_blocks(text);
    if found.is_empty() {
        return Cow::Borrowed(text);
    }
    let keep: Vec<String> = previous
        .map(|p| basic_code_blocks(p).into_iter().map(|b| b.2).collect())
        .unwrap_or_default();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    let mut changed = false;
    for (start, end, value) in found {
        let literal_ok = !value.contains("'''")
            && !value.ends_with('\'')
            && !value
                .chars()
                .any(|c| (c.is_control() && c != '\n' && c != '\t') || c == '\u{7f}')
            && !keep.contains(&value);
        if literal_ok {
            out.push_str(&text[at..start]);
            out.push_str("code = '''\n");
            out.push_str(&value);
            out.push_str("'''");
            at = end;
            changed = true;
        }
    }
    if !changed {
        return Cow::Borrowed(text);
    }
    out.push_str(&text[at..]);
    match (
        toml::from_str::<toml::Table>(text),
        toml::from_str::<toml::Table>(&out),
    ) {
        (Ok(a), Ok(b)) if a == b => Cow::Owned(out),
        _ => Cow::Borrowed(text),
    }
}

/// `(start, end, decoded value)` of every `code = """…"""` basic string that starts a line
/// outside any other string or comment in `text`.
fn basic_code_blocks(text: &str) -> Vec<(usize, usize, String)> {
    let b = text.as_bytes();
    let mut found = Vec::new();
    let mut i = 0;
    let mut line_start = 0;
    while i < b.len() {
        match b[i] {
            b'\n' => {
                i += 1;
                line_start = i;
            }
            b'#' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'"' if b[i..].starts_with(b"\"\"\"") => {
                let is_code = text.get(line_start..i) == Some("code = ");
                let mut j = i + 3;
                let mut end = None;
                while j < b.len() {
                    match b[j] {
                        b'\\' => j += 2,
                        b'"' => {
                            let n = b[j..].iter().take_while(|c| **c == b'"').count();
                            if n >= 3 {
                                end = Some(j + n.min(5));
                                break;
                            }
                            j += n;
                        }
                        _ => j += 1,
                    }
                }
                let Some(end) = end else { break };
                if is_code
                    && (end == b.len() || b[end] == b'\n')
                    && let Some(src) = text.get(line_start..end)
                    && let Ok(t) = toml::from_str::<toml::Table>(src)
                    && let Some(toml::Value::String(v)) = t.get("code")
                {
                    found.push((line_start, end, v.clone()));
                }
                i = end;
            }
            b'\'' if b[i..].starts_with(b"'''") => {
                let mut j = i + 3;
                while j < b.len() && !b[j..].starts_with(b"'''") {
                    j += 1;
                }
                if j >= b.len() {
                    break;
                }
                while j < b.len() && b[j] == b'\'' {
                    j += 1;
                }
                i = j;
            }
            q @ (b'"' | b'\'') => {
                i += 1;
                while i < b.len() && b[i] != b'\n' && b[i] != q {
                    if q == b'"' && b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    found
}

pub(crate) fn write_text(path: &Path, text: &str) -> Result<(), FsError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|source| FsError::Io {
            path: parent.to_owned(),
            source,
        })?;
    }
    atomic_write(path, text.as_bytes())
}

/// Write `bytes` to `path` atomically: temp file in the same directory,
/// fsync, then rename over the target.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), FsError> {
    use std::io::Write;
    let io = |source| FsError::Io {
        path: path.to_owned(),
        source,
    };
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let result = (|| {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&tmp);
        return Err(io(e));
    }
    Ok(())
}

/// Environment file; `name` defaults to the file stem.
#[derive(Deserialize)]
struct EnvFile {
    name: Option<String>,
    #[serde(default)]
    color: Option<String>,
    #[serde(default)]
    variables: Vec<crate::Variable>,
    #[serde(default)]
    hosts: std::collections::BTreeMap<String, std::net::IpAddr>,
}

/// Load a collection directory.
pub fn load_collection(root: &Path) -> Result<Collection, FsError> {
    let manifest = root.join(COLLECTION_FILE);
    if !manifest.is_file() {
        return Err(FsError::NotACollection(root.to_owned()));
    }
    let meta: CollectionMeta = parse(&manifest)?;
    // The project's environments (ADR 0030).
    let ctx = crate::project::context_for(root)?;
    let environments = load_environments_in(&ctx.env_dir)?;

    let mut root_folder = load_folder(root, root, true)?;
    root_folder.name = meta.name.clone();
    root_folder.auth = meta.auth.clone();
    root_folder.scripts = meta.scripts.clone();

    Ok(Collection {
        meta,
        root: root_folder,
        environments,
    })
}

pub fn load_environment(path: &Path) -> Result<Environment, FsError> {
    let file: EnvFile = parse(path)?;
    crate::hosts::check_table(&file.hosts)
        .map_err(|m| FsError::Invalid(format!("{}: [hosts] {m}", path.display())))?;
    let stem = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.trim_end_matches(".toml").to_owned())
        .unwrap_or_default();
    Ok(Environment {
        name: file.name.unwrap_or(stem),
        color: file.color,
        variables: file.variables,
        hosts: file.hosts,
    })
}

/// Every environment file (`*.toml`) in `dir`, sorted by file name; none when `dir` does
/// not exist. Personal overlays (`.local/`) are not included.
pub fn load_environments_in(dir: &Path) -> Result<Vec<Environment>, FsError> {
    Ok(environment_files(dir)?
        .into_iter()
        .map(|(e, _)| e)
        .collect())
}

/// [`load_environments_in`] with each environment's file path.
pub fn environment_files(dir: &Path) -> Result<Vec<(Environment, PathBuf)>, FsError> {
    if !dir.is_dir() {
        return Ok(vec![]);
    }
    let mut envs = Vec::new();
    for path in sorted_entries(dir)? {
        if path.extension().is_some_and(|e| e == "toml") && path.is_file() {
            envs.push((load_environment(&path)?, path));
        }
    }
    Ok(envs)
}

fn sorted_entries(dir: &Path) -> Result<Vec<PathBuf>, FsError> {
    let rd = std::fs::read_dir(dir).map_err(|source| FsError::Io {
        path: dir.to_owned(),
        source,
    })?;
    let mut paths: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    Ok(paths)
}

fn has_run_configs(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|rd| {
        rd.filter_map(|e| e.ok()).any(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.ends_with(crate::run_config::RUN_EXT) || name == crate::diff_rules::DIFF_RULES_FILE
        })
    })
}

fn rel(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// A request file to read: its path and, for a legacy `*.ws.toml`, its stem.
struct Job {
    path: PathBuf,
    legacy_stem: Option<String>,
}

/// Directory entries sorted by path, with whether each is a directory (the
/// entry itself: symlinks are not followed, like `symlink_metadata`).
fn sorted_typed_entries(dir: &Path) -> Result<Vec<(PathBuf, bool)>, FsError> {
    let rd = std::fs::read_dir(dir).map_err(|source| FsError::Io {
        path: dir.to_owned(),
        source,
    })?;
    let mut v: Vec<(PathBuf, bool)> = rd
        .filter_map(|e| e.ok())
        .map(|e| {
            let path = e.path();
            let is_dir = match e.file_type() {
                Ok(t) => t.is_dir(),
                Err(_) => std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()),
            };
            (path, is_dir)
        })
        .collect();
    v.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(v)
}

/// Walk the folders and build the tree with a placeholder for every request;
/// each placeholder's file is pushed to `jobs` in walk order. Items are not
/// sorted yet (the order depends on the parsed `seq`).
fn plan_folder(
    root: &Path,
    dir: &Path,
    is_root: bool,
    jobs: &mut Vec<Job>,
) -> Result<Folder, FsError> {
    let meta_path = dir.join(FOLDER_FILE);
    let meta: FolderMeta = if !is_root && meta_path.is_file() {
        parse(&meta_path)?
    } else {
        FolderMeta::default()
    };
    let dir_name = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();

    let mut items = Vec::new();
    for (path, is_dir) in sorted_typed_entries(dir)? {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if name.starts_with('.') {
            continue;
        }
        // Symlinked directories are not followed: `a -> .` loops would explode.
        if is_dir {
            if is_root && (name == ENV_DIR || name == "target" || name == "node_modules") {
                continue;
            }
            // `runs/` holds saved run configurations, not requests.
            if is_root && name == crate::run_config::RUNS_DIR && has_run_configs(&path) {
                continue;
            }
            items.push(Item::Folder(plan_folder(root, &path, false, jobs)?));
        } else if is_item_file(&name) || name.ends_with(LEGACY_WS_EXT) {
            let legacy_stem = name.strip_suffix(LEGACY_WS_EXT).map(str::to_owned);
            items.push(Item::Request(RequestItem {
                path: rel(root, &path),
                request: Request::default(),
            }));
            jobs.push(Job { path, legacy_stem });
        }
    }
    Ok(Folder {
        name: meta.name.unwrap_or(dir_name),
        seq: meta.seq,
        path: rel(root, dir),
        auth: meta.auth,
        scripts: crate::Scripts {
            parallel: meta.parallel || meta.scripts.parallel,
            ..meta.scripts
        },
        items,
    })
}

/// Every request placeholder of `f`, in walk order (the order of the jobs).
fn request_slots<'a>(f: &'a mut Folder, out: &mut Vec<&'a mut Request>) {
    for item in &mut f.items {
        match item {
            Item::Folder(sub) => request_slots(sub, out),
            Item::Request(r) => out.push(&mut r.request),
        }
    }
}

fn sort_tree(f: &mut Folder) {
    for item in &mut f.items {
        if let Item::Folder(sub) = item {
            sort_tree(sub);
        }
    }
    f.items.sort_by(|a, b| a.sort_key().cmp(&b.sort_key()));
}

fn parse_request(job: &Job, text: &str) -> Result<Request, FsError> {
    let err = |source| FsError::Parse {
        path: job.path.clone(),
        source,
    };
    Ok(match &job.legacy_stem {
        Some(stem) => toml::from_str::<crate::kinds::LegacyConnection>(text)
            .map_err(err)?
            .into_request(stem),
        None => {
            let mut r: Request = toml::from_str(text).map_err(err)?;
            // A `*.manual.toml` is a manual step even when `kind` is left out.
            if r.kind.is_http()
                && job
                    .path
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().ends_with(MANUAL_EXT))
            {
                r.kind = crate::RequestKind::Manual;
            }
            r
        }
    })
}

/// Read and parse every job, handing each request to `put` in job order.
/// With many jobs the files are read on up to 8 threads (reads dominate
/// opening thousands of requests) and parsed on this thread, so each request
/// is written once, into its final place, and the first error reported is
/// the first in walk order. Stops at the first error.
fn parse_in_order(jobs: &[Job], mut put: impl FnMut(usize, Request)) -> Result<(), FsError> {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(8);
    if threads <= 1 || jobs.len() < 64 {
        for (i, job) in jobs.iter().enumerate() {
            put(i, parse_request(job, &read(&job.path)?)?);
        }
        return Ok(());
    }
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        // Bounded: readers run at most 256 files ahead of the parser. When the
        // parser stops at an error, `rx` is dropped and blocked readers exit.
        let (tx, rx) = std::sync::mpsc::sync_channel::<(usize, Result<String, FsError>)>(256);
        for _ in 0..threads {
            let tx = tx.clone();
            let next = &next;
            s.spawn(move || {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(job) = jobs.get(i) else { break };
                    if tx.send((i, read(&job.path))).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        let mut want = 0;
        let mut step = |want: &mut usize, text: Result<String, FsError>| -> Result<(), FsError> {
            if let Some(job) = jobs.get(*want) {
                put(*want, parse_request(job, &text?)?);
            }
            *want += 1;
            Ok(())
        };
        // Readers finish nearly in order; a text that arrives early waits here.
        let mut early: HashMap<usize, Result<String, FsError>> = HashMap::new();
        for (i, text) in rx {
            if i != want {
                early.insert(i, text);
                continue;
            }
            step(&mut want, text)?;
            while let Some(text) = early.remove(&want) {
                step(&mut want, text)?;
            }
        }
        // Only when a reader panicked: finish the rest here.
        while let Some(job) = jobs.get(want) {
            let text = early.remove(&want).unwrap_or_else(|| read(&job.path));
            step(&mut want, text)?;
        }
        Ok(())
    })
}

/// Load the folder tree under `dir`. Request files are read in parallel; the
/// result, and the first failing request file in walk order, are the same as
/// a sequential walk (a bad `folder.toml` is reported before any request).
fn load_folder(root: &Path, dir: &Path, is_root: bool) -> Result<Folder, FsError> {
    let mut jobs = Vec::new();
    let mut folder = plan_folder(root, dir, is_root, &mut jobs)?;
    let mut slots = Vec::with_capacity(jobs.len());
    request_slots(&mut folder, &mut slots);
    parse_in_order(&jobs, |i, request| {
        if let Some(slot) = slots.get_mut(i) {
            **slot = request;
        }
    })?;
    drop(slots);
    sort_tree(&mut folder);
    Ok(folder)
}

// ---------------------------------------------------------------------------
// Writing
// ---------------------------------------------------------------------------

/// Turn a display name into a safe file name: `Get User #1` → `get-user-1`.
///
/// The result is lower-case ASCII letters, digits and `-`, at most
/// [`portable::MAX_NAME_LEN`](crate::portable::MAX_NAME_LEN) bytes, and never
/// a Windows device name (`CON` → `con_`), so it is valid on every OS.
pub fn slugify(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut dash = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    crate::portable::safe_stem(&out, "untitled")
}

/// Write `rigel.toml`.
pub fn save_collection_meta(root: &Path, meta: &CollectionMeta) -> Result<(), FsError> {
    write(&root.join(COLLECTION_FILE), meta)
}

pub fn save_folder_meta(folder_dir: &Path, meta: &FolderMeta) -> Result<(), FsError> {
    write(&folder_dir.join(FOLDER_FILE), meta)
}

/// Write a request to `path` (a `.req.toml` file).
///
/// A legacy `*.ws.toml` path is migrated: the request is written beside it as
/// `*.req.toml` and the old file is removed.
pub fn save_request(path: &Path, request: &Request) -> Result<(), FsError> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some(stem) = name.strip_suffix(LEGACY_WS_EXT) {
        write(
            &path.with_file_name(format!("{stem}{REQUEST_EXT}")),
            request,
        )?;
        let _ = std::fs::remove_file(path);
        return Ok(());
    }
    write(path, request)
}

/// Convert every legacy `*.ws.toml` under `root` to a `*.req.toml` request.
/// Returns how many files were migrated. Existing `*.req.toml` files win.
pub fn migrate_legacy_realtime(root: &Path) -> Result<usize, FsError> {
    fn walk(dir: &Path, n: &mut usize) -> Result<(), FsError> {
        // Runs before every open: the entry's own type, not an lstat per file.
        for (path, is_dir) in sorted_typed_entries(dir)? {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if name.starts_with('.') || name == "target" || name == "node_modules" {
                continue;
            }
            if is_dir {
                walk(&path, n)?;
            } else if let Some(stem) = name.strip_suffix(LEGACY_WS_EXT) {
                let dest = path.with_file_name(format!("{stem}{REQUEST_EXT}"));
                if dest.exists() {
                    continue;
                }
                let legacy: crate::kinds::LegacyConnection = parse(&path)?;
                write(&dest, &legacy.into_request(stem))?;
                std::fs::remove_file(&path).map_err(|source| FsError::Io {
                    path: path.clone(),
                    source,
                })?;
                *n += 1;
            }
        }
        Ok(())
    }
    let mut n = 0;
    walk(root, &mut n)?;
    Ok(n)
}

/// Write an environment of the collection at `root` to `<project>/environments/<slug>.toml`
/// ([`crate::project::context_for`]). Secret values are blanked so they never land in
/// version control.
pub fn save_environment(root: &Path, env: &Environment) -> Result<PathBuf, FsError> {
    save_environment_in(&crate::project::context_for(root)?.env_dir, env)
}

/// Write an environment to `<dir>/<slug>.toml` (secret values blanked).
pub fn save_environment_in(dir: &Path, env: &Environment) -> Result<PathBuf, FsError> {
    let path = dir.join(format!("{}.toml", slugify(&env.name)));
    save_environment_file(&path, env)?;
    Ok(path)
}

/// Write an environment to the file `path` (secret values blanked).
pub fn save_environment_file(path: &Path, env: &Environment) -> Result<(), FsError> {
    let mut env = env.clone();
    for v in &mut env.variables {
        if v.secret && !crate::is_reference(&v.value) {
            v.value.clear();
        }
    }
    write(path, &env)
}

/// Write a whole in-memory collection (e.g. from an importer) to `root`.
///
/// File and directory names are derived from display names with
/// [`slugify`] (deduplicated with `-2`, `-3`…); `seq` is rewritten from
/// item order, and the `path` fields of the input are ignored.
///
/// Environments are written to the project's `environments/` folder: for a collection below
/// the project root an existing environment of the same name only gains the keys it lacks;
/// a collection at the project root writes them as given. A collection with environments
/// must be inside a project ([`FsError::NotInProject`]); one without may be written anywhere.
pub fn save_collection(root: &Path, collection: &Collection) -> Result<(), FsError> {
    let ctx = if collection.environments.is_empty() {
        None
    } else {
        Some(crate::project::context_for(root)?)
    };
    save_collection_meta(root, &collection.meta)?;
    write_gitattributes(root)?;
    let envs = &collection.environments;
    let Some(ctx) = ctx else {
        return save_items(root, &collection.root.items, true);
    };
    if ctx.shares_environments() {
        let existing = environment_files(&ctx.env_dir)?;
        for env in envs {
            match existing.iter().find(|(e, _)| e.name == env.name) {
                Some((have, path)) => {
                    let mut merged = have.clone();
                    for v in &env.variables {
                        if !merged.variables.iter().any(|x| x.key == v.key) {
                            merged.variables.push(v.clone());
                        }
                    }
                    if merged != *have {
                        save_environment_file(path, &merged)?;
                    }
                }
                None => {
                    save_environment_in(&ctx.env_dir, env)?;
                }
            }
        }
    } else {
        let mut taken = std::collections::HashSet::new();
        for env in envs {
            let stem = unique(&mut taken, slugify(&env.name));
            save_environment_file(&ctx.env_dir.join(format!("{stem}.toml")), env)?;
        }
    }
    save_items(root, &collection.root.items, true)
}

/// Write the recommended [`crate::portable::GITATTRIBUTES`] to
/// `<root>/.gitattributes` unless the file already exists (it is never changed).
pub fn write_gitattributes(root: &Path) -> Result<(), FsError> {
    let path = root.join(".gitattributes");
    if path.exists() {
        return Ok(());
    }
    atomic_write(&path, crate::portable::GITATTRIBUTES.as_bytes())
}

fn unique(taken: &mut std::collections::HashSet<String>, base: String) -> String {
    let mut name = base.clone();
    let mut n = 2;
    while !taken.insert(name.clone()) {
        name = format!("{base}-{n}");
        n += 1;
    }
    name
}

fn save_items(dir: &Path, items: &[Item], is_root: bool) -> Result<(), FsError> {
    let mut taken = std::collections::HashSet::new();
    // Names `load_collection` skips at the root; a folder with one of these
    // names would not survive a round trip.
    if is_root {
        for reserved in [ENV_DIR, "target", "node_modules"] {
            taken.insert(reserved.to_owned());
        }
    }
    for (i, item) in items.iter().enumerate() {
        let seq = i as u32 + 1;
        match item {
            Item::Folder(f) => {
                let sub = dir.join(unique(&mut taken, slugify(&f.name)));
                // `[[fixtures]]` live only in the file: keep the ones already there.
                let fixtures = std::fs::read_to_string(sub.join(FOLDER_FILE))
                    .ok()
                    .and_then(|t| toml::from_str::<FolderMeta>(&t).ok())
                    .map(|m| m.fixtures)
                    .unwrap_or_default();
                save_folder_meta(
                    &sub,
                    &FolderMeta {
                        name: Some(f.name.clone()),
                        seq,
                        auth: f.auth.clone(),
                        scripts: crate::Scripts {
                            parallel: false,
                            ..f.scripts.clone()
                        },
                        parallel: f.scripts.parallel,
                        fixtures,
                    },
                )?;
                save_items(&sub, &f.items, false)?;
            }
            Item::Request(r) => {
                let file = format!(
                    "{}{REQUEST_EXT}",
                    unique(&mut taken, slugify(&r.request.name))
                );
                let mut req = r.request.clone();
                req.seq = seq;
                save_request(&dir.join(file), &req)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{Auth, Body, Script, ScriptLang, Scripts, Variable};

    #[test]
    fn windows_paths_in_double_quotes_get_a_hint() {
        for text in [
            "database = \"C:\\Users\\me\\app.db\"\n",
            "database = \"C:\\data\\app.db\"\n",
        ] {
            let source = toml::from_str::<toml::Value>(text).unwrap_err();
            let e = FsError::Parse {
                path: "db.toml".into(),
                source,
            };
            assert!(e.to_string().contains("single quotes"), "{text}: {e}");
        }
        // Single quotes need no escaping, and other errors get no hint.
        assert!(toml::from_str::<toml::Value>("database = 'C:\\Users\\me\\app.db'\n").is_ok());
        let source = toml::from_str::<toml::Value>("a = = 1").unwrap_err();
        let e = FsError::Parse {
            path: "x.toml".into(),
            source,
        };
        assert!(!e.to_string().contains("hint"));
    }

    #[test]
    fn slugify_names() {
        assert_eq!(slugify("Get User #1"), "get-user-1");
        assert_eq!(slugify("  ??  "), "untitled");
        assert_eq!(slugify("Créer un compte"), "cr-er-un-compte");
        // Valid on Windows too: no device names, bounded length.
        assert_eq!(slugify("CON"), "con_");
        assert_eq!(slugify("Nul"), "nul_");
        assert_eq!(slugify("com1"), "com1_");
        assert_eq!(slugify("console"), "console");
        let long = slugify(&"word ".repeat(40));
        assert!(long.len() <= crate::portable::MAX_NAME_LEN, "{long}");
        assert!(!long.ends_with('-'));
    }

    #[test]
    fn case_only_name_differences_never_overwrite() {
        let dir = project_dir();
        let reqs = ["Users", "users", "USERS"].map(|n| {
            Item::Request(RequestItem {
                path: String::new(),
                request: Request::new(n, "GET", "u"),
            })
        });
        let folders = ["Admin", "admin"].map(|n| {
            Item::Folder(Folder {
                name: n.into(),
                seq: 0,
                path: String::new(),
                auth: Auth::Inherit,
                scripts: Scripts::default(),
                items: vec![],
            })
        });
        let items: Vec<Item> = reqs.into_iter().chain(folders).collect();
        save_collection(dir.path(), &empty_collection(items, vec![])).unwrap();
        let back = load_collection(dir.path()).unwrap();
        assert_eq!(back.root.items.len(), 5);
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(crate::portable::folder_problems(names.iter().map(String::as_str)).is_empty());
        assert!(names.contains(&"users-3.req.toml".to_owned()), "{names:?}");
        assert!(names.contains(&"admin-2".to_owned()), "{names:?}");
    }

    #[test]
    fn save_collection_recommends_lf_line_endings_once() {
        let dir = project_dir();
        save_collection(dir.path(), &empty_collection(vec![], vec![])).unwrap();
        let attrs = dir.path().join(".gitattributes");
        assert!(
            std::fs::read_to_string(&attrs)
                .unwrap()
                .contains("*.toml text eol=lf")
        );
        // An existing file is the user's: never rewritten.
        std::fs::write(&attrs, "custom\n").unwrap();
        save_collection(dir.path(), &empty_collection(vec![], vec![])).unwrap();
        assert_eq!(std::fs::read_to_string(&attrs).unwrap(), "custom\n");
    }

    /// `[[fixtures]]` exist only in folder.toml (not in the in-memory tree): a full save of
    /// the collection keeps them (ADR 0048).
    #[test]
    fn save_collection_keeps_folder_fixtures() {
        let dir = project_dir();
        save_collection(dir.path(), &empty_collection(vec![], vec![])).unwrap();
        let meta = FolderMeta {
            name: Some("Flow".into()),
            fixtures: vec![crate::FixtureSpec {
                kind: "mock".into(),
                source: Some("mocks/api".into()),
                port: Some(4010),
                ..Default::default()
            }],
            ..Default::default()
        };
        save_folder_meta(&dir.path().join("flow"), &meta).unwrap();
        let c = load_collection(dir.path()).unwrap();
        save_collection(dir.path(), &c).unwrap();
        let text = std::fs::read_to_string(dir.path().join("flow").join(FOLDER_FILE)).unwrap();
        let back: FolderMeta = toml::from_str(&text).unwrap();
        assert_eq!(back.fixtures, meta.fixtures, "{text}");
    }

    fn first_request(c: &Collection) -> Request {
        match &c.root.items[0] {
            Item::Request(r) => r.request.clone(),
            Item::Folder(_) => panic!("expected a request"),
        }
    }

    #[test]
    fn crlf_checkouts_load_without_carriage_returns() {
        // What git writes with core.autocrlf=true on Windows.
        let dir = project_dir();
        let root = dir.path();
        let crlf = |s: &str| s.replace('\n', "\r\n");
        std::fs::write(root.join(COLLECTION_FILE), crlf("name = \"C\"\n")).unwrap();
        std::fs::create_dir(root.join(ENV_DIR)).unwrap();
        std::fs::write(
            root.join(ENV_DIR).join("dev.toml"),
            crlf("[[variables]]\nkey = \"base\"\nvalue = \"http://x\"\n"),
        )
        .unwrap();
        let req = r#"name = "Create"
method = "POST"
url = "{{base}}/u"

[body]
type = "json"
text = """
{
  "a": 1
}
"""

[scripts.tests]
lang = "js"
code = '''
pm.test("ok", () => {});
'''
"#;
        std::fs::write(root.join("create.req.toml"), crlf(req)).unwrap();
        let c = load_collection(root).unwrap();
        assert_eq!(c.environments[0].variables[0].value, "http://x");
        let r = first_request(&c);
        match &r.body {
            Body::Json { text } => assert_eq!(text, "{\n  \"a\": 1\n}\n"),
            other => panic!("unexpected body {other:?}"),
        }
        let code = &r.scripts.tests.as_ref().unwrap().code;
        assert!(!code.contains('\r'), "{code:?}");
        // Saving writes LF only, and saving again is byte-identical, so Rigel's
        // writes never flip a file between CRLF and LF.
        let p = root.join("create.req.toml");
        save_request(&p, &r).unwrap();
        let written = std::fs::read_to_string(&p).unwrap();
        assert!(!written.contains('\r'));
        save_request(&p, &first_request(&load_collection(root).unwrap())).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), written);
    }

    fn script_request(pre: &str, tests: &str) -> Request {
        let mut req = Request::new("S", "GET", "u");
        req.scripts.pre_request = Some(Script {
            lang: ScriptLang::default(),
            code: pre.to_owned(),
        });
        req.scripts.tests = Some(Script {
            lang: ScriptLang::default(),
            code: tests.to_owned(),
        });
        req
    }

    #[test]
    fn a_literal_script_without_backslashes_stays_literal() {
        let dir = project_dir();
        let p = dir.path().join("lit.req.toml");
        let src = "name = \"L\"\nseq = 0\nmethod = \"GET\"\nurl = \"u\"\n\n[scripts.tests]\nlang = \"js\"\ncode = '''\npm.test(\"ok\", () => {});\nlet y = 1;\n'''\n";
        std::fs::write(&p, src).unwrap();
        let req: Request = toml::from_str(src).unwrap();
        save_request(&p, &req).unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), src);
        // Saved fresh (no previous file), the script is a literal block too.
        let q = dir.path().join("fresh.req.toml");
        save_request(&q, &req).unwrap();
        assert_eq!(std::fs::read_to_string(&q).unwrap(), src);
    }

    #[test]
    fn script_code_always_round_trips_and_saves_stably() {
        let pieces = [
            "a",
            "\n",
            "\"",
            "\"\"",
            "'",
            "'''",
            "\\",
            "\t",
            "\r",
            "\u{7f}",
            "code = \"\"\"",
            "\"\"\"",
            "",
        ];
        // Every string of up to 3 pieces, plus a deterministic sample of 4 to 6 pieces.
        let mut cases: Vec<String> = vec![String::new()];
        let mut layer: Vec<String> = vec![String::new()];
        for _ in 0..3 {
            let mut next = Vec::new();
            for base in &layer {
                for p in pieces {
                    next.push(format!("{base}{p}"));
                }
            }
            cases.extend(next.iter().cloned());
            layer = next;
        }
        let mut x: u64 = 0x9E37_79B9_7F4A_7C15;
        for n in [4usize, 5, 6] {
            for _ in 0..1500 {
                let mut t = String::new();
                for _ in 0..n {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    t.push_str(pieces[(x % pieces.len() as u64) as usize]);
                }
                cases.push(t);
            }
        }
        let dir = project_dir();
        let p = dir.path().join("prop.req.toml");
        // What `write` produces, without the fsync of a real file for every case.
        let render = |req: &Request, previous: Option<&str>| -> String {
            let text = to_toml(&p, req).unwrap();
            literal_scripts(&text, previous).into_owned()
        };
        for (n, c) in cases.iter().enumerate() {
            let other = &cases[(n * 7 + 3) % cases.len()];
            let req = script_request(c, other);
            let before = render(&script_request(other, c), None);
            for previous in [None, Some(before.as_str())] {
                let first = render(&req, previous);
                let back: Request = toml::from_str(&first)
                    .unwrap_or_else(|e| panic!("{c:?} / {other:?}: {e}\n{first}"));
                assert_eq!(back, req, "{c:?} / {other:?}");
                assert_eq!(render(&back, Some(&first)), first, "{c:?} / {other:?}");
            }
            // The real save path, on a sample.
            if n % 97 == 0 {
                let _ = std::fs::remove_file(&p);
                save_request(&p, &script_request(other, c)).unwrap();
                save_request(&p, &req).unwrap();
                let first = std::fs::read_to_string(&p).unwrap();
                assert_eq!(toml::from_str::<Request>(&first).unwrap(), req, "{c:?}");
                save_request(&p, &req).unwrap();
                assert_eq!(std::fs::read_to_string(&p).unwrap(), first, "{c:?}");
            }
        }
    }

    #[test]
    fn a_code_key_inside_another_string_is_not_rewritten() {
        let dir = project_dir();
        let p = dir.path().join("nest.req.toml");
        let inner = "x = \"\"\"\ncode = \"\"\"\nselect 1\n\"\"\"\n";
        save_request(&p, &script_request(inner, "y = \"z\"")).unwrap();
        let back: Request = toml::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
        assert_eq!(back.scripts.pre_request.unwrap().code, inner);
        assert_eq!(back.scripts.tests.unwrap().code, "y = \"z\"");
    }

    #[test]
    fn a_deliberate_carriage_return_survives_saving_and_crlf_checkout() {
        let dir = project_dir();
        let p = dir.path().join("raw.req.toml");
        let mut req = Request::new("Raw", "POST", "u");
        req.body = Body::Raw {
            text: "line1\r\nline2\r\n".into(),
            content_type: None,
        };
        save_request(&p, &req).unwrap();
        let text = std::fs::read_to_string(&p).unwrap();
        assert!(!text.contains('\r'), "CR must be written escaped: {text:?}");
        // Even a CRLF checkout of that file keeps the escaped CR.
        std::fs::write(&p, text.replace('\n', "\r\n")).unwrap();
        let back: Request = toml::from_str(&read_text(&p).unwrap()).unwrap();
        assert_eq!(back.body, req.body);
    }

    #[test]
    fn round_trip_collection() {
        let dir = project_dir();
        let root = dir.path();
        save_collection_meta(
            root,
            &CollectionMeta {
                network: Default::default(),
                git: Default::default(),
                name: "Demo".into(),
                format: 1,
                description: None,
                auth: Auth::Bearer {
                    token: "{{token}}".into(),
                },
                scripts: Scripts::default(),
            },
        )
        .unwrap();

        let mut b = Request::new("B second", "POST", "{{base}}/b");
        b.seq = 2;
        b.body = Body::Json {
            text: "{\"a\": 1}\n".into(),
        };
        b.scripts.tests = Some(Script {
            lang: ScriptLang::Js,
            code: "pm.test('ok', () => {})\n".into(),
        });
        save_request(&root.join("users/b.req.toml"), &b).unwrap();

        let mut a = Request::new("A first", "GET", "{{base}}/a");
        a.seq = 1;
        save_request(&root.join("users/a.req.toml"), &a).unwrap();
        save_request(
            &root.join("health.req.toml"),
            &Request::new("Health", "GET", "{{base}}/health"),
        )
        .unwrap();
        save_folder_meta(
            &root.join("users"),
            &FolderMeta {
                name: Some("Users".into()),
                seq: 5,
                ..Default::default()
            },
        )
        .unwrap();

        save_environment(
            root,
            &Environment {
                color: Default::default(),
                name: "Dev".into(),
                variables: vec![Variable {
                    description: Default::default(),
                    key: "token".into(),
                    value: "s3cret".into(),
                    secret: true,
                    enabled: true,
                }],
                hosts: Default::default(),
            },
        )
        .unwrap();

        let c = load_collection(root).unwrap();
        let flat = c.flatten();
        let names: Vec<_> = flat.iter().map(|(_, r)| r.request.name.as_str()).collect();
        assert_eq!(names, ["Health", "A first", "B second"]);
        assert_eq!(flat[2].1.path, "users/b.req.toml");
        assert_eq!(flat[2].1.request, b);
        assert_eq!(flat[1].0.last().unwrap().name, "Users");

        // auth inherits from the collection root
        let (anc, item) = &flat[1];
        assert_eq!(
            Collection::effective_auth(anc, &item.request),
            &Auth::Bearer {
                token: "{{token}}".into()
            }
        );

        // secrets are not persisted
        let env = c.environment("dev").unwrap();
        assert_eq!(env.variables[0].value, "");
    }

    #[test]
    fn save_collection_round_trips_order_and_dedupes_names() {
        let dir = project_dir();
        let req = |n: &str| {
            Item::Request(RequestItem {
                path: String::new(),
                request: Request::new(n, "GET", "http://x"),
            })
        };
        let collection = Collection {
            meta: CollectionMeta {
                network: Default::default(),
                git: Default::default(),
                name: "Imported".into(),
                format: 1,
                description: None,
                auth: Auth::None,
                scripts: Scripts::default(),
            },
            root: Folder {
                name: "Imported".into(),
                seq: 0,
                path: String::new(),
                auth: Auth::Inherit,
                scripts: Scripts::default(),
                items: vec![
                    req("Zeta"),
                    Item::Folder(Folder {
                        name: "Users & Admins".into(),
                        seq: 0,
                        path: String::new(),
                        auth: Auth::Inherit,
                        scripts: Scripts::default(),
                        items: vec![req("Get"), req("Get")],
                    }),
                    req("Alpha"),
                ],
            },
            environments: vec![],
        };
        save_collection(dir.path(), &collection).unwrap();
        let loaded = load_collection(dir.path()).unwrap();
        let flat: Vec<_> = loaded
            .flatten()
            .into_iter()
            .map(|(_, r)| r.path.clone())
            .collect();
        assert_eq!(
            flat,
            [
                "zeta.req.toml",
                "users-admins/get.req.toml",
                "users-admins/get-2.req.toml",
                "alpha.req.toml"
            ]
        );
        assert_eq!(loaded.flatten()[1].0[1].name, "Users & Admins");
    }

    /// A temporary folder that is a project (bare `rigel-project.toml`).
    pub(crate) fn project_dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(crate::project::PROJECT_FILE),
            "name = \"T\"\n",
        )
        .unwrap();
        dir
    }

    pub(crate) fn empty_collection(items: Vec<Item>, environments: Vec<Environment>) -> Collection {
        Collection {
            meta: CollectionMeta {
                network: Default::default(),
                git: Default::default(),
                name: "C".into(),
                format: 1,
                description: None,
                auth: Auth::None,
                scripts: Scripts::default(),
            },
            root: Folder {
                name: "C".into(),
                seq: 0,
                path: String::new(),
                auth: Auth::Inherit,
                scripts: Scripts::default(),
                items,
            },
            environments,
        }
    }

    #[test]
    fn reserved_root_folder_names_survive_round_trip() {
        let dir = project_dir();
        let folder = |n: &str| {
            Item::Folder(Folder {
                name: n.into(),
                seq: 0,
                path: String::new(),
                auth: Auth::Inherit,
                scripts: Scripts::default(),
                items: vec![Item::Request(RequestItem {
                    path: String::new(),
                    request: Request::new(format!("in {n}"), "GET", "http://x"),
                })],
            })
        };
        let c = empty_collection(
            vec![
                folder("Target"),
                folder("node_modules"),
                folder("Environments"),
            ],
            vec![],
        );
        save_collection(dir.path(), &c).unwrap();
        let loaded = load_collection(dir.path()).unwrap();
        assert_eq!(loaded.flatten().len(), 3);
    }

    #[test]
    fn colliding_environment_names_are_deduped() {
        let dir = project_dir();
        let env = |n: &str, v: &str| Environment {
            color: Default::default(),
            name: n.into(),
            variables: vec![Variable {
                description: Default::default(),
                key: "k".into(),
                value: v.into(),
                secret: false,
                enabled: true,
            }],
            hosts: Default::default(),
        };
        let c = empty_collection(vec![], vec![env("Prod (EU)", "1"), env("prod-eu", "2")]);
        save_collection(dir.path(), &c).unwrap();
        let loaded = load_collection(dir.path()).unwrap();
        assert_eq!(loaded.environments.len(), 2);
    }

    #[test]
    fn rejects_non_collection() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            load_collection(dir.path()),
            Err(FsError::NotACollection(_))
        ));
    }

    /// Enough files for the parallel reader: order, `seq` sorting and the
    /// first error in walk order must match a sequential load.
    #[test]
    fn many_requests_load_in_order_and_report_the_first_error() {
        let dir = project_dir();
        let root = dir.path();
        std::fs::write(root.join(COLLECTION_FILE), "name = \"big\"\n").unwrap();
        for f in 0..4 {
            let sub = root.join(format!("f{f}"));
            std::fs::create_dir_all(&sub).unwrap();
            for r in 0..50 {
                // Reverse `seq`: the sorted order is the opposite of the file order.
                let body = format!(
                    "name = \"r{f}-{r:02}\"\nseq = {}\nmethod = \"GET\"\nurl = \"http://x/{r}\"\n",
                    100 - r
                );
                std::fs::write(sub.join(format!("r{r:02}.req.toml")), body).unwrap();
            }
        }
        let c = load_collection(root).unwrap();
        let folders: Vec<&Folder> = c
            .root
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Folder(f) => Some(f),
                Item::Request(_) => None,
            })
            .collect();
        assert_eq!(folders.len(), 4);
        for (f, folder) in folders.iter().enumerate() {
            let names: Vec<&str> = folder
                .items
                .iter()
                .filter_map(|i| match i {
                    Item::Request(r) => Some(r.request.name.as_str()),
                    Item::Folder(_) => None,
                })
                .collect();
            let want: Vec<String> = (0..50).rev().map(|r| format!("r{f}-{r:02}")).collect();
            assert_eq!(names, want);
            let Some(Item::Request(first)) = folder.items.first() else {
                panic!("no request");
            };
            assert_eq!(first.path, format!("f{f}/r49.req.toml"));
            assert_eq!(first.request.url, "http://x/49");
        }

        // Two broken files: the one earlier in walk order is reported.
        std::fs::write(root.join("f3/r10.req.toml"), "not = [toml").unwrap();
        std::fs::write(root.join("f1/r40.req.toml"), "not = [toml").unwrap();
        match load_collection(root) {
            Err(FsError::Parse { path, .. }) => assert!(path.ends_with("f1/r40.req.toml")),
            other => panic!("expected a parse error, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod wave7_tests {
    use super::*;
    use crate::fs::tests::project_dir;
    use crate::{
        ClientCert, Example, KeyValue, NetworkSettings, ProxyMode, ProxySettings, RequestSnapshot,
        Variable,
    };

    #[test]
    fn examples_round_trip_in_request_file() {
        let dir = project_dir();
        let path = dir.path().join("a.req.toml");
        let mut r = Request::new("A", "GET", "{{base}}/a");
        r.examples.push(Example {
            name: "ok".into(),
            status: 201,
            headers: vec![KeyValue::new("X-A", "1")],
            body: "{\"a\":1}\nline2".into(),
            content_type: Some("application/json".into()),
            request_snapshot: Some(RequestSnapshot {
                method: "GET".into(),
                url: "http://x/a".into(),
                headers: vec![],
                body: Some("b".into()),
            }),
            match_query: vec![KeyValue::new("q", "1")],
            delay_ms: Some(10),
            body_file: Some("bodies/a.json".into()),
            ..Default::default()
        });
        save_request(&path, &r).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("[[examples]]"));
        let back: Request = toml::from_str(&text).unwrap();
        assert_eq!(back, r);
    }

    #[test]
    fn old_files_without_new_fields_load() {
        let r: Request = toml::from_str("name = \"A\"\nmethod = \"GET\"\nurl = \"u\"\n").unwrap();
        assert!(r.examples.is_empty());
        let m: CollectionMeta = toml::from_str("name = \"C\"\n").unwrap();
        assert!(m.network.is_none());
        let v: Variable = toml::from_str("key = \"k\"\n").unwrap();
        assert!(v.description.is_none());
        // Defaults are not written back.
        let text = toml::to_string_pretty(&Request::new("A", "GET", "u")).unwrap();
        assert!(!text.contains("examples"));
    }

    #[test]
    fn env_color_variable_description_and_network_round_trip() {
        let dir = project_dir();
        let root = dir.path();
        let env = Environment {
            name: "Prod".into(),
            color: Some("#ff0000".into()),
            variables: vec![Variable {
                key: "k".into(),
                value: "v".into(),
                secret: false,
                enabled: true,
                description: Some("the key".into()),
            }],
            hosts: Default::default(),
        };
        let p = save_environment(root, &env).unwrap();
        assert_eq!(load_environment(&p).unwrap(), env);

        let meta = CollectionMeta {
            git: Default::default(),
            name: "C".into(),
            format: 1,
            description: None,
            auth: crate::Auth::None,
            scripts: Default::default(),
            network: Some(NetworkSettings {
                proxy: ProxySettings {
                    mode: ProxyMode::Custom,
                    url: "http://p:8080".into(),
                    ..Default::default()
                },
                ..Default::default()
            }),
        };
        save_collection_meta(root, &meta).unwrap();
        let back: CollectionMeta = parse(&root.join(COLLECTION_FILE)).unwrap();
        assert_eq!(back, meta);
    }

    #[test]
    fn every_kind_round_trips() {
        use crate::*;
        let dir = project_dir();
        let mut items = vec![];
        for kind in [
            RequestKind::Websocket,
            RequestKind::Socketio,
            RequestKind::Sse,
            RequestKind::GraphqlWs,
            RequestKind::Grpc,
            RequestKind::Kafka,
            RequestKind::Message,
            RequestKind::Db,
            RequestKind::Mail,
            RequestKind::Graphql,
        ] {
            let mut r = Request::of_kind(format!("item {}", kind.as_str()), kind);
            if let Some(w) = &mut r.websocket {
                w.url = "wss://{{host}}/ws".into();
                w.headers = vec![KeyValue::new("X-A", "1")];
                w.messages = vec![SavedMessage {
                    name: "hi".into(),
                    format: MessageFormat::Json,
                    body: "{\"a\":1}".into(),
                    event: None,
                }];
                w.collect_secs = Some(3);
            }
            if let Some(g) = &mut r.grpc {
                g.target = "localhost:50051".into();
                g.service = "pkg.Svc".into();
                g.method = "Get".into();
                g.reflection = true;
                g.metadata = vec![KeyValue::new("authorization", "Bearer x")];
                g.message = "{\"id\":1}".into();
            }
            if let Some(k) = &mut r.kafka {
                k.topic = "orders".into();
                k.consume = Some(ConsumeSpec {
                    from: "earliest".into(),
                    filter: Some(MessageMatch {
                        key: Some("k".into()),
                        ..Default::default()
                    }),
                    limit: 2,
                    timeout_ms: 500,
                    ..Default::default()
                });
            }
            if let Some(m) = &mut r.message {
                m.source = "kafka:orders".into();
                m.publish = Some(PublishSpec {
                    value: "{}".into(),
                    ..Default::default()
                });
            }
            if let Some(m) = &mut r.mail {
                m.connection = "smtp".into();
                m.from = "Tests <t@{{domain}}>".into();
                m.to = vec!["a@{{domain}}".into(), "b@{{domain}}".into()];
                m.subject = "Hi {{name}}".into();
                m.body = "<p>hello</p>".into();
                m.html = true;
                m.headers = vec![KeyValue::new("Reply-To", "r@{{domain}}")];
                m.attachments = vec!["fixtures/a.pdf".into()];
            }
            if let Some(d) = &mut r.db {
                d.connection = "main".into();
                d.sql = "select 1".into();
                d.params = vec!["{{id}}".into()];
            }
            items.push(Item::Request(RequestItem {
                path: String::new(),
                request: r,
            }));
        }
        let c = super::tests::empty_collection(items.clone(), vec![]);
        save_collection(dir.path(), &c).unwrap();
        let back = load_collection(dir.path()).unwrap();
        let flat = back.flatten();
        assert_eq!(flat.len(), 10);
        for (orig, (_, got)) in items.iter().zip(flat.iter()) {
            let Item::Request(o) = orig else { panic!() };
            let mut want = o.request.clone();
            want.seq = got.request.seq;
            assert_eq!(want, got.request, "{}", o.request.name);
        }
        let text = std::fs::read_to_string(dir.path().join("item-grpc.req.toml")).unwrap();
        assert!(
            text.contains("kind = \"grpc\"") && text.contains("[grpc]"),
            "{text}"
        );
        let text = std::fs::read_to_string(dir.path().join("item-graphql-ws.req.toml")).unwrap();
        assert!(text.contains("kind = \"graphql-ws\""), "{text}");
    }

    #[test]
    fn http_files_have_no_kind_and_old_files_load_as_http() {
        let text = toml::to_string_pretty(&Request::new("A", "GET", "u")).unwrap();
        assert!(!text.contains("kind"), "{text}");
        let r: Request = toml::from_str("name = \"A\"\nmethod = \"GET\"\nurl = \"u\"\n").unwrap();
        assert_eq!(r.kind, crate::RequestKind::Http);
        assert!(r.websocket.is_none());
        // A realtime request needs no method or top-level URL.
        let r: Request =
            toml::from_str("name = \"W\"\nkind = \"websocket\"\n[websocket]\nurl = \"ws://x\"\n")
                .unwrap();
        assert_eq!(r.target(), "ws://x");
    }

    #[test]
    fn legacy_ws_files_load_save_and_migrate() {
        let dir = project_dir();
        std::fs::write(dir.path().join("rigel.toml"), "name = \"C\"\n").unwrap();
        std::fs::create_dir(dir.path().join("realtime")).unwrap();
        let legacy = dir.path().join("realtime/chat.ws.toml");
        std::fs::write(
            &legacy,
            "name = \"Chat\"\nkind = \"socket_io\"\nurl = \"{{h}}/chat\"\nnamespace = \"/c\"\n\n[[messages]]\nname = \"hello\"\nformat = \"json\"\nbody = \"[1]\"\nevent = \"say\"\n",
        )
        .unwrap();
        let c = load_collection(dir.path()).unwrap();
        let flat = c.flatten();
        assert_eq!(flat.len(), 1);
        let req = &flat[0].1.request;
        assert_eq!(req.kind, crate::RequestKind::Socketio);
        assert_eq!(req.name, "Chat");
        let w = req.websocket.as_ref().unwrap();
        assert_eq!(w.namespace.as_deref(), Some("/c"));
        assert_eq!(w.messages[0].event.as_deref(), Some("say"));
        // Saving to the legacy path migrates it.
        save_request(&legacy, req).unwrap();
        assert!(!legacy.exists());
        let c = load_collection(dir.path()).unwrap();
        assert_eq!(c.flatten()[0].1.path, "realtime/chat.req.toml");
        assert_eq!(&c.flatten()[0].1.request.websocket, &Some(w.clone()));
        // Bulk migration.
        std::fs::write(
            dir.path().join("realtime/other.ws.toml"),
            "name = \"O\"\nurl = \"ws://o\"\n",
        )
        .unwrap();
        assert_eq!(migrate_legacy_realtime(dir.path()).unwrap(), 1);
        assert!(dir.path().join("realtime/other.req.toml").exists());
        assert_eq!(migrate_legacy_realtime(dir.path()).unwrap(), 0);
    }

    #[test]
    fn atomic_write_replaces_and_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sub/f.txt");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        atomic_write(&p, b"one").unwrap();
        atomic_write(&p, b"two").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "two");
        let n = std::fs::read_dir(p.parent().unwrap()).unwrap().count();
        assert_eq!(n, 1);
    }

    #[test]
    fn debug_redacts_secrets() {
        let p = ProxySettings {
            password: Some("hunter2".into()),
            ..Default::default()
        };
        assert!(!format!("{p:?}").contains("hunter2"));
        let c = ClientCert {
            host: "*".into(),
            cert_path: "c.p12".into(),
            key_path: None,
            passphrase: Some("s3cret".into()),
        };
        let d = format!("{c:?}");
        assert!(!d.contains("s3cret") && d.contains("redacted"));
    }
}
