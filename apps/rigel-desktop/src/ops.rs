//! Sidebar edits, all written through `rigel_model::fs` (and plain renames).
//!
//! Paths are collection-relative, `/`-separated, as in the workspace index.

use std::path::{Path, PathBuf};

use rigel_model::fs::{self, REQUEST_EXT};
use rigel_model::{FolderMeta, Request};

/// Result alias; errors are user-presentable strings.
pub type Res<T> = Result<T, String>;

fn join(root: &Path, rel: &str) -> PathBuf {
    rel.split('/')
        .filter(|s| !s.is_empty())
        .fold(root.to_owned(), |p, s| p.join(s))
}

fn guard(rel: &str) -> Res<()> {
    // `C:` style segments are drive-relative paths on Windows.
    if rel
        .split('/')
        .any(|s| s == ".." || s.contains('\\') || (cfg!(windows) && s.contains(':')))
    {
        return Err(format!("invalid path: {rel}"));
    }
    Ok(())
}

/// Check a display name typed into the inline field: not empty, no characters
/// that file systems reject, and not already used by a `sibling`.
pub fn validate_name(name: &str, siblings: &[&str]) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("The name cannot be empty".into());
    }
    if let Some(c) = name.chars().find(|c| {
        c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
    }) {
        return Err(format!("The name cannot contain {c:?}"));
    }
    if siblings.iter().any(|s| s.eq_ignore_ascii_case(name)) {
        return Err(format!("\"{name}\" already exists here"));
    }
    Ok(())
}

fn parent_of(rel: &str) -> &str {
    rel.rsplit_once('/').map(|(p, _)| p).unwrap_or("")
}

fn child(parent: &str, name: &str) -> String {
    if parent.is_empty() {
        name.to_owned()
    } else {
        format!("{parent}/{name}")
    }
}

/// A free file name `<slug>.req.toml` (or `<slug>-2...`) inside `dir`.
/// Case-insensitive: `Users.req.toml` (say, committed from Linux) blocks
/// `users.req.toml`, which would be the same file on Windows and macOS.
fn free_file(dir: &Path, slug: &str) -> String {
    rigel_model::portable::free_name_in_dir(dir, slug, REQUEST_EXT)
}

/// A free folder name `<slug>` (or `<slug>-2...`) inside `dir`, ignoring case.
fn free_dir(dir: &Path, slug: &str) -> String {
    rigel_model::portable::free_name_in_dir(dir, slug, "")
}

/// Create a request in `folder` (collection-relative, `""` for the root) with `url`.
/// Returns the new request's relative path.
pub fn new_request(root: &Path, folder: &str, name: &str, seq: u32, url: &str) -> Res<String> {
    guard(folder)?;
    let dir = join(root, folder);
    let file = free_file(&dir, &fs::slugify(name));
    let mut req = Request::new(name, "GET", url);
    req.seq = seq;
    fs::save_request(&dir.join(&file), &req).map_err(|e| e.to_string())?;
    Ok(child(folder, &file))
}

/// The next position in `folder` of the collection at `root`: one more than the largest `seq`
/// of its items and subfolders on disk, so a new item runs last.
pub fn next_seq_on_disk(root: &Path, folder: &str) -> u32 {
    let dir = root.join(folder);
    let mut max = 0u32;
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let p = e.path();
        let file = if p.is_dir() {
            p.join(fs::FOLDER_FILE)
        } else if p
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(fs::is_item_file)
        {
            p
        } else {
            continue;
        };
        if let Some(n) = std::fs::read_to_string(&file)
            .ok()
            .and_then(|t| t.parse::<toml::Table>().ok())
            .and_then(|t| t.get("seq").and_then(toml::Value::as_integer))
            .and_then(|n| u32::try_from(n).ok())
        {
            max = max.max(n);
        }
    }
    max.saturating_add(1)
}

/// Create a manual step (`<slug>.manual.toml`) in `folder`. Returns its relative path.
pub fn new_manual(root: &Path, folder: &str, name: &str, seq: u32) -> Res<String> {
    guard(folder)?;
    let dir = join(root, folder);
    let slug = fs::slugify(name);
    let file = rigel_model::portable::free_name_in_dir(&dir, &slug, fs::MANUAL_EXT);
    let mut req = Request::of_kind(name, rigel_model::RequestKind::Manual);
    req.seq = seq;
    fs::save_request(&dir.join(&file), &req).map_err(|e| e.to_string())?;
    Ok(child(folder, &file))
}

/// Create a folder (with a `folder.toml`). Returns its relative path.
pub fn new_folder(root: &Path, parent: &str, name: &str, seq: u32) -> Res<String> {
    guard(parent)?;
    let dir = join(root, parent);
    let slug = free_dir(&dir, &fs::slugify(name));
    let path = dir.join(&slug);
    std::fs::create_dir_all(&path).map_err(|e| e.to_string())?;
    let meta = FolderMeta {
        name: Some(name.to_owned()),
        seq,
        ..FolderMeta::default()
    };
    fs::save_folder_meta(&path, &meta).map_err(|e| e.to_string())?;
    Ok(child(parent, &slug))
}

/// [`free_name_in_dir`](rigel_model::portable::free_name_in_dir) that ignores
/// the entry `except` (the item being renamed must not collide with itself).
fn free_name_except(dir: &Path, stem: &str, ext: &str, except: &str) -> String {
    let names: Vec<String> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| !n.eq_ignore_ascii_case(except))
                .collect()
        })
        .unwrap_or_default();
    rigel_model::portable::free_name(names.iter().map(String::as_str), stem, ext)
}

/// Move the entry `current` of the folder `parent` to the free name for
/// `stem` + `ext`. A name that differs only in case (or not at all) stays:
/// same slug, no disk rename. Returns the entry's relative path.
fn rename_to_slug(root: &Path, parent: &str, current: &str, stem: &str, ext: &str) -> Res<String> {
    let dir = join(root, parent);
    let wanted = free_name_except(&dir, stem, ext, current);
    if wanted.eq_ignore_ascii_case(current) {
        return Ok(child(parent, current));
    }
    rename_no_replace(&dir.join(current), &dir.join(&wanted)).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            format!("{wanted} already exists")
        } else {
            e.to_string()
        }
    })?;
    Ok(child(parent, &wanted))
}

/// Rename a request: its display name, then its file to the new name's slug
/// (`<slug>.req.toml`, `<slug>-2.req.toml` on a clash). Returns the new
/// relative path; the caller updates open tabs and calls
/// [`retarget_references`].
pub fn rename_request(root: &Path, rel: &str, name: &str) -> Res<String> {
    guard(rel)?;
    let p = join(root, rel);
    let mut req = rigel_workspace::load_request(&p).map_err(|e| e.to_string())?;
    req.name = name.to_owned();
    fs::save_request(&p, &req).map_err(|e| e.to_string())?;
    let file = rel.rsplit('/').next().unwrap_or(rel);
    // A legacy `*.ws.toml` was just saved as `*.req.toml` beside it.
    let current = match file.strip_suffix(fs::LEGACY_WS_EXT) {
        Some(stem) => format!("{stem}{REQUEST_EXT}"),
        None => file.to_owned(),
    };
    // A manual step keeps its `.manual.toml` name.
    let ext = if current.ends_with(fs::MANUAL_EXT) {
        fs::MANUAL_EXT
    } else {
        REQUEST_EXT
    };
    rename_to_slug(root, parent_of(rel), &current, &fs::slugify(name), ext)
}

/// Read `folder.toml`: a missing file is the default, anything else (I/O or
/// parse failure) is an error so the file is never overwritten blindly.
fn read_folder_meta(dir: &Path) -> Res<FolderMeta> {
    let path = dir.join(fs::FOLDER_FILE);
    match std::fs::read_to_string(&path) {
        Ok(t) => toml::from_str(&t).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(FolderMeta::default()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// Rename a folder: its display name in `folder.toml`, then its directory to
/// the new name's slug (`-2`... on a clash). Returns the new relative path;
/// everything under it moves along (see [`retarget_references`]).
pub fn rename_folder(root: &Path, rel: &str, name: &str) -> Res<String> {
    guard(rel)?;
    if rel.is_empty() {
        return Err("the folder root cannot be renamed here".into());
    }
    let dir = join(root, rel);
    let mut meta = read_folder_meta(&dir)?;
    meta.name = Some(name.to_owned());
    fs::save_folder_meta(&dir, &meta).map_err(|e| e.to_string())?;
    let current = rel.rsplit('/').next().unwrap_or(rel);
    rename_to_slug(root, parent_of(rel), current, &fs::slugify(name), "")
}

/// Point every saved reference to `from` at `to` after a rename or move (a
/// folder takes everything under it along): load profiles (`target`, `setup`,
/// `data_file`) under `load/` and run configurations (`selection`,
/// `data_file`, `before_all`, `after_all`) under `runs/`. A file is rewritten
/// in place, and only when it changes. Returns how many were rewritten; files
/// that cannot be written are reported once the others are done.
pub fn retarget_references(root: &Path, from: &str, to: &str) -> Res<usize> {
    if from == to {
        return Ok(0);
    }
    let fix = |s: &mut String| match crate::model::remap_path(s, from, to) {
        Some(n) => {
            *s = n;
            true
        }
        None => false,
    };
    let fix_opt = |s: &mut Option<String>| s.as_mut().is_some_and(fix);
    let mut changed = 0;
    let mut errors = Vec::new();
    let mut write = |path: &Path, text: Result<String, toml::ser::Error>| {
        let res = text
            .map_err(|e| e.to_string())
            .and_then(|t| fs::atomic_write(path, t.as_bytes()).map_err(|e| e.to_string()));
        match res {
            Ok(()) => changed += 1,
            Err(e) => errors.push(format!("{}: {e}", path.display())),
        }
    };
    for (path, mut p) in rigel_model::load::list_profiles(root) {
        // `|`, not `||`: every field is updated.
        if fix(&mut p.target.path) | fix(&mut p.setup) | fix_opt(&mut p.data_file) {
            write(&path, toml::to_string_pretty(&p));
        }
    }
    for (path, mut c) in rigel_model::run_config::list_run_configs(root) {
        let mut hit = false;
        for s in &mut c.selection {
            hit |= fix(s);
        }
        if hit | fix_opt(&mut c.data_file) | fix_opt(&mut c.before_all) | fix_opt(&mut c.after_all)
        {
            write(&path, toml::to_string_pretty(&c));
        }
    }
    if errors.is_empty() {
        Ok(changed)
    } else {
        Err(format!(
            "Could not update the references to {to}: {}",
            errors.join("; ")
        ))
    }
}

/// Duplicate a request next to the original. Returns the new path.
pub fn duplicate_request(root: &Path, rel: &str) -> Res<String> {
    guard(rel)?;
    let src = join(root, rel);
    let mut req = rigel_workspace::load_request(&src).map_err(|e| e.to_string())?;
    req.name = format!("{} copy", req.name);
    req.seq = req.seq.saturating_add(1);
    let parent = parent_of(rel);
    let dir = join(root, parent);
    let ext = if rel.ends_with(fs::MANUAL_EXT) {
        fs::MANUAL_EXT
    } else {
        REQUEST_EXT
    };
    let file = rigel_model::portable::free_name_in_dir(&dir, &fs::slugify(&req.name), ext);
    fs::save_request(&dir.join(&file), &req).map_err(|e| e.to_string())?;
    Ok(child(parent, &file))
}

/// Delete a request file or a whole folder.
pub fn delete(root: &Path, rel: &str) -> Res<()> {
    guard(rel)?;
    if rel.is_empty() {
        return Err("refusing to delete the folder root".into());
    }
    let p = join(root, rel);
    if p.is_dir() {
        std::fs::remove_dir_all(&p).map_err(|e| e.to_string())
    } else {
        std::fs::remove_file(&p).map_err(|e| e.to_string())
    }
}

/// One sibling in a folder: its relative path and whether it is a folder.
pub type Sibling = (String, bool);

/// Rewrite `seq` of every sibling so they sort in the given order.
pub fn reorder(root: &Path, ordered: &[Sibling]) -> Res<()> {
    for (i, (rel, is_folder)) in ordered.iter().enumerate() {
        guard(rel)?;
        let seq = i as u32 + 1;
        let p = join(root, rel);
        if *is_folder {
            let mut meta = read_folder_meta(&p)?;
            if meta.seq != seq || !p.join(fs::FOLDER_FILE).exists() {
                meta.seq = seq;
                fs::save_folder_meta(&p, &meta).map_err(|e| e.to_string())?;
            }
        } else {
            let mut req = rigel_workspace::load_request(&p).map_err(|e| e.to_string())?;
            if req.seq != seq {
                req.seq = seq;
                fs::save_request(&p, &req).map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

/// Sibling order after dropping a row onto the request `target` in the same list.
/// `dragged` is the row's path before the drop and `moved` its path now (they
/// differ when it came from another folder). The row takes the target's place:
/// after the target when it moves down within the list, before it otherwise
/// (placing "before" on a downward drag left the row where it was).
pub fn drop_order(
    siblings: Vec<Sibling>,
    dragged: &str,
    moved: &str,
    is_folder: bool,
    target: &str,
) -> Vec<Sibling> {
    let is_row = |p: &str| p == dragged || p == moved;
    let from = siblings.iter().position(|(p, _)| is_row(p));
    let to = siblings.iter().position(|(p, _)| p == target);
    let mut order: Vec<Sibling> = siblings.into_iter().filter(|(p, _)| !is_row(p)).collect();
    let at = match order.iter().position(|(p, _)| p == target) {
        Some(i) if matches!((from, to), (Some(f), Some(t)) if f < t) => i + 1,
        Some(i) => i,
        None => order.len(),
    };
    order.insert(at, (moved.to_owned(), is_folder));
    order
}

/// Set `req.seq` to the one in its file at `rel`, if the file exists. The
/// sidebar owns the order: an open tab holds the `seq` it was opened with, and
/// saving it must not undo a reorder made since.
pub fn keep_disk_seq(root: &Path, rel: &str, req: &mut Request) {
    if guard(rel).is_err() {
        return;
    }
    if let Ok(disk) = rigel_workspace::load_request(&join(root, rel)) {
        req.seq = disk.seq;
    }
}

/// Rename without replacing an existing destination. Files use hard-link +
/// unlink (atomic, fails with `AlreadyExists`); directories fall back to
/// check-then-rename (POSIX rename only replaces empty directories).
fn rename_no_replace(src: &Path, dest: &Path) -> std::io::Result<()> {
    if src.is_dir() {
        if dest.exists() {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        return std::fs::rename(src, dest);
    }
    std::fs::hard_link(src, dest)?;
    std::fs::remove_file(src)
}

/// Move a request or folder into another folder. Returns the new path.
pub fn move_into(root: &Path, rel: &str, folder: &str) -> Res<String> {
    guard(rel)?;
    guard(folder)?;
    if folder == rel || folder.starts_with(&format!("{rel}/")) {
        return Err("cannot move a folder into itself".into());
    }
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let dest_dir = join(root, folder);
    let dest = dest_dir.join(name);
    let src = join(root, rel);
    if dest.exists() {
        return Err(format!("{name} already exists in the target folder"));
    }
    rename_no_replace(&src, &dest).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            format!("{name} already exists in the target folder")
        } else {
            e.to_string()
        }
    })?;
    Ok(child(folder, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collection() -> tempfile::TempDir {
        let d = crate::test_project::bare();
        let c = rigel_import::empty_collection("T");
        fs::save_collection(d.path(), &c).unwrap();
        d
    }

    #[test]
    fn names_are_validated() {
        assert!(validate_name("Billing", &["Users"]).is_ok());
        assert!(validate_name("  ", &[]).is_err());
        assert!(validate_name("a/b", &[]).is_err());
        assert!(validate_name("a:b", &[]).is_err());
        assert!(validate_name("users", &["Users"]).is_err());
    }

    #[test]
    fn new_names_avoid_case_clashes_and_device_names() {
        let d = collection();
        let root = d.path();
        // A file committed from Linux with a capital letter.
        std::fs::write(root.join("Users.req.toml"), "name = \"Users\"\n").unwrap();
        std::fs::create_dir(root.join("Admin")).unwrap();
        assert_eq!(
            new_request(root, "", "users", 1, "").unwrap(),
            "users-2.req.toml"
        );
        assert_eq!(new_folder(root, "", "admin", 1).unwrap(), "admin-2");
        assert_eq!(
            new_request(root, "", "CON", 1, "").unwrap(),
            "con_.req.toml"
        );
        assert_eq!(new_folder(root, "", "aux", 1).unwrap(), "aux_");
    }

    #[test]
    fn create_rename_duplicate_delete() {
        let d = collection();
        let root = d.path();
        let f = new_folder(root, "", "Users", 1).unwrap();
        assert_eq!(f, "users");
        let r = new_request(root, &f, "Get user", 1, "").unwrap();
        assert_eq!(r, "users/get-user.req.toml");
        let r2 = new_request(root, &f, "Get user", 2, "").unwrap();
        assert_eq!(r2, "users/get-user-2.req.toml");

        let r = rename_request(root, &r, "Fetch user").unwrap();
        assert_eq!(r, "users/fetch-user.req.toml");
        let loaded = rigel_workspace::load_request(&root.join(&r)).unwrap();
        assert_eq!(loaded.name, "Fetch user");

        let f = rename_folder(root, &f, "People").unwrap();
        assert_eq!(f, "people");
        let r = "people/fetch-user.req.toml".to_owned();
        let col = fs::load_collection(root).unwrap();
        assert!(
            col.flatten()
                .iter()
                .any(|(a, _)| a.iter().any(|x| x.name == "People"))
        );

        let dup = duplicate_request(root, &r).unwrap();
        assert!(root.join(&dup).exists());
        delete(root, &dup).unwrap();
        assert!(!root.join(&dup).exists());
        delete(root, &f).unwrap();
        assert!(!root.join("people").exists());
        assert!(delete(root, "").is_err());
        assert!(delete(root, "../x").is_err());
    }

    #[test]
    fn reorder_and_move() {
        let d = collection();
        let root = d.path();
        let a = new_request(root, "", "A", 1, "").unwrap();
        let b = new_request(root, "", "B", 2, "").unwrap();
        let c = new_request(root, "", "C", 3, "").unwrap();
        reorder(
            root,
            &[(c.clone(), false), (a.clone(), false), (b.clone(), false)],
        )
        .unwrap();
        let col = fs::load_collection(root).unwrap();
        let names: Vec<_> = col
            .flatten()
            .iter()
            .map(|(_, r)| r.request.name.clone())
            .collect();
        assert_eq!(names, ["C", "A", "B"]);

        let f = new_folder(root, "", "F", 9).unwrap();
        let moved = move_into(root, &a, &f).unwrap();
        assert_eq!(moved, "f/a.req.toml");
        assert!(move_into(root, &f, &f).is_err());
    }

    fn index_siblings(idx: &rigel_workspace::WorkspaceIndex) -> Vec<Sibling> {
        idx.root
            .items
            .iter()
            .map(|i| match i {
                rigel_workspace::IndexItem::Folder(f) => (f.path.clone(), true),
                rigel_workspace::IndexItem::Request(r) => (r.path.clone(), false),
            })
            .collect()
    }

    fn index_names(idx: &rigel_workspace::WorkspaceIndex) -> Vec<String> {
        idx.root
            .items
            .iter()
            .map(|i| match i {
                rigel_workspace::IndexItem::Folder(f) => f.name.clone(),
                rigel_workspace::IndexItem::Request(r) => r.name.clone(),
            })
            .collect()
    }

    #[test]
    fn drop_takes_the_targets_place() {
        let sib =
            |v: &[&str]| -> Vec<Sibling> { v.iter().map(|p| ((*p).to_owned(), false)).collect() };
        let paths = |v: Vec<Sibling>| -> Vec<String> { v.into_iter().map(|(p, _)| p).collect() };
        // Down by one: A onto B gives B, A, C (it used to stay A, B, C).
        assert_eq!(
            paths(drop_order(sib(&["a", "b", "c"]), "a", "a", false, "b")),
            ["b", "a", "c"]
        );
        // Down to the end.
        assert_eq!(
            paths(drop_order(sib(&["a", "b", "c"]), "a", "a", false, "c")),
            ["b", "c", "a"]
        );
        // Up: before the target.
        assert_eq!(
            paths(drop_order(sib(&["a", "b", "c"]), "c", "c", false, "a")),
            ["c", "a", "b"]
        );
        // From another folder (already moved in): before the target.
        assert_eq!(
            paths(drop_order(sib(&["a", "b", "x"]), "f/x", "x", false, "b")),
            ["a", "x", "b"]
        );
    }

    /// BUG-004: a reorder in an ADR 0030 project (`<project>/collections/<name>`)
    /// is kept on disk, in the sidebar index (even when the rewrite keeps each
    /// file's length and lands in the same timestamp tick) and in runner order.
    #[test]
    fn reorder_sticks_on_disk_in_the_index_and_in_the_runner() {
        let project = crate::test_project::project();
        let root = project.path().join("collections").join("api");
        std::fs::create_dir_all(&root).unwrap();
        fs::save_collection(&root, &rigel_import::empty_collection("Api")).unwrap();
        let a = new_request(&root, "", "A", 1, "").unwrap();
        let b = new_request(&root, "", "B", 2, "").unwrap();
        let c = new_request(&root, "", "C", 3, "").unwrap();
        let f = new_folder(&root, "", "F", 4).unwrap();
        let cache = tempfile::tempdir().unwrap();
        let (mut idx, _) = rigel_workspace::WorkspaceIndex::open(&root, cache.path()).unwrap();
        assert_eq!(index_names(&idx), ["A", "B", "C", "F"]);

        // Drag A down onto B, then the folder F up onto A.
        let order = drop_order(index_siblings(&idx), &a, &a, false, &b);
        reorder(&root, &order).unwrap();
        let paths: Vec<&str> = order.iter().map(|(p, _)| p.as_str()).collect();
        idx.invalidate(&paths);
        let (new, delta) = idx.revalidate(&root).unwrap();
        assert!(!delta.is_empty());
        idx = new;
        assert_eq!(index_names(&idx), ["B", "A", "C", "F"]);

        let order = drop_order(index_siblings(&idx), &f, &f, true, &a);
        reorder(&root, &order).unwrap();
        let paths: Vec<&str> = order.iter().map(|(p, _)| p.as_str()).collect();
        idx.invalidate(&paths);
        idx = idx.revalidate(&root).unwrap().0;
        assert_eq!(index_names(&idx), ["B", "F", "A", "C"]);

        // On disk: each file holds its new `seq`, the folder's in folder.toml.
        let seq = |rel: &str| rigel_workspace::load_request(&root.join(rel)).unwrap().seq;
        assert_eq!((seq(&b), seq(&a), seq(&c)), (1, 3, 4));
        assert_eq!(read_folder_meta(&root.join(&f)).unwrap().seq, 2);

        // A fresh open (no cache) and the runner's collection see the same order.
        let fresh = tempfile::tempdir().unwrap();
        let (reopened, _) = rigel_workspace::WorkspaceIndex::open(&root, fresh.path()).unwrap();
        assert_eq!(index_names(&reopened), ["B", "F", "A", "C"]);
        let col = fs::load_collection(&root).unwrap();
        let top: Vec<String> = col
            .root
            .items
            .iter()
            .map(|i| match i {
                rigel_model::Item::Folder(f) => f.name.clone(),
                rigel_model::Item::Request(r) => r.request.name.clone(),
            })
            .collect();
        assert_eq!(top, ["B", "F", "A", "C"]);
        let run: Vec<String> = col
            .flatten()
            .iter()
            .map(|(_, r)| r.request.name.clone())
            .collect();
        assert_eq!(run, ["B", "A", "C"]);

        // Saving a tab opened before the reorder keeps the new `seq`.
        let mut stale = rigel_workspace::load_request(&root.join(&a)).unwrap();
        stale.seq = 1;
        keep_disk_seq(&root, &a, &mut stale);
        assert_eq!(stale.seq, 3);
    }

    #[test]
    fn malformed_folder_toml_is_not_clobbered() {
        let d = collection();
        let root = d.path();
        let f = new_folder(root, "", "F", 1).unwrap();
        let toml = root.join(&f).join(fs::FOLDER_FILE);
        std::fs::write(&toml, "name = [unterminated\nauth = ").unwrap();
        let before = std::fs::read(&toml).unwrap();
        assert!(rename_folder(root, &f, "G").is_err());
        assert!(reorder(root, &[(f.clone(), true)]).is_err());
        assert_eq!(std::fs::read(&toml).unwrap(), before);
    }

    /// BUG-010: a rename gives the file the new name's slug; clashes get `-2`, a
    /// same-slug or case-only rename keeps the file, and no old file is left.
    #[test]
    fn rename_moves_the_file_to_the_new_slug() {
        let d = collection();
        let root = d.path();
        let a = new_request(root, "", "Login", 1, "").unwrap();
        let b = new_request(root, "", "Logout", 2, "").unwrap();
        // Same slug, other case: the file stays.
        assert_eq!(rename_request(root, &a, "LOGIN").unwrap(), a);
        let a = rename_request(root, &a, "Sign in").unwrap();
        assert_eq!(a, "sign-in.req.toml");
        assert!(!root.join("login.req.toml").exists());
        // Taken by another request: the next free name.
        let b = rename_request(root, &b, "Sign in").unwrap();
        assert_eq!(b, "sign-in-2.req.toml");
        assert!(!root.join("logout.req.toml").exists());
        assert_eq!(
            rigel_workspace::load_request(&root.join(&b)).unwrap().name,
            "Sign in"
        );
        // A legacy `*.ws.toml` becomes `<slug>.req.toml`.
        std::fs::write(
            root.join("old.ws.toml"),
            "name = \"Old\"\nmethod = \"GET\"\nurl = \"ws://h/\"\n",
        )
        .unwrap();
        assert_eq!(
            rename_request(root, "old.ws.toml", "Feed").unwrap(),
            "feed.req.toml"
        );
        assert!(!root.join("old.ws.toml").exists());
        assert!(!root.join("old.req.toml").exists());
        // Folders: everything inside moves along.
        let f = new_folder(root, "", "Users", 3).unwrap();
        let r = new_request(root, &f, "Get", 1, "").unwrap();
        new_folder(root, "", "People", 4).unwrap();
        let f2 = rename_folder(root, &f, "People").unwrap();
        assert_eq!(f2, "people-2");
        assert!(!root.join("users").exists());
        assert!(root.join(f2.clone() + "/get.req.toml").exists());
        assert_eq!(
            crate::model::remap_path(&r, &f, &f2).unwrap(),
            "people-2/get.req.toml"
        );
        assert!(rename_folder(root, "", "X").is_err());
    }

    /// BUG-010: after renaming a request and a folder, a load profile and a run
    /// configuration that pointed at them are rewritten and still resolve.
    #[test]
    fn rename_keeps_load_profiles_and_run_targets_resolving() {
        let d = collection();
        let root = d.path();
        let f = new_folder(root, "", "Auth", 1).unwrap();
        let login = new_request(root, &f, "Login", 1, "http://h/login").unwrap();
        let other = new_request(root, "", "Health", 2, "http://h/health").unwrap();
        std::fs::write(root.join(&f).join("users.csv"), "id\n1\n").unwrap();

        let mut lp = rigel_model::load::LoadProfile::named("Soak");
        lp.target.path = f.clone();
        lp.setup = login.clone();
        lp.data_file = Some(format!("{f}/users.csv"));
        rigel_model::load::save_profile(root, &lp).unwrap();
        let mut by_path = rigel_model::load::LoadProfile::named("Health");
        by_path.target.path = other.clone();
        rigel_model::load::save_profile(root, &by_path).unwrap();
        let mut rc = rigel_model::run_config::RunConfig::named("Smoke");
        rc.selection = vec![login.clone(), other.clone(), "Auth".into()];
        rigel_model::run_config::save_run_config(root, &rc).unwrap();

        // Rename the request, then its folder: references follow both.
        let login2 = rename_request(root, &login, "Sign in").unwrap();
        assert_eq!(retarget_references(root, &login, &login2).unwrap(), 2);
        let f2 = rename_folder(root, &f, "Identity").unwrap();
        assert_eq!(retarget_references(root, &f, &f2).unwrap(), 2);
        let login3 = crate::model::remap_path(&login2, &f, &f2).unwrap();
        assert_eq!(login3, "identity/sign-in.req.toml");
        assert!(root.join(&login3).exists());
        // Unrelated profiles are not rewritten.
        assert_eq!(retarget_references(root, "nope", "nope-2").unwrap(), 0);

        let profiles = rigel_model::load::list_profiles(root);
        let soak = &profiles.iter().find(|(_, p)| p.name == "Soak").unwrap().1;
        assert_eq!(soak.target.path, "identity");
        assert_eq!(soak.setup, login3);
        assert_eq!(soak.data_file.as_deref(), Some("identity/users.csv"));
        let health = &profiles.iter().find(|(_, p)| p.name == "Health").unwrap().1;
        assert_eq!(health.target.path, other);
        let runs = rigel_model::run_config::list_run_configs(root);
        assert_eq!(runs[0].1.selection, [login3.clone(), other, "Auth".into()]);

        // They resolve against the collection as the load runner and runner match them.
        let col = fs::load_collection(root).unwrap();
        let flat = col.flatten();
        let hits = |sel: &str| -> Vec<String> {
            flat.iter()
                .filter(|(anc, it)| rigel_engine::load::matches_target(sel, anc, it))
                .map(|(_, it)| it.path.clone())
                .collect()
        };
        assert_eq!(hits(&soak.target.path), std::slice::from_ref(&login3));
        assert_eq!(hits(&soak.setup), std::slice::from_ref(&login3));
        assert_eq!(hits(&runs[0].1.selection[0]), [login3]);
        assert!(root.join(soak.data_file.as_deref().unwrap()).exists());
    }
}
