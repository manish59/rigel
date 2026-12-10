mod common;

use std::fs;
use std::path::Path;

use common::{bump_mtime, generate};
use rigel_model::fs::load_collection;
use rigel_model::{Body, Folder, Item, Request};
use rigel_workspace::*;
use tempfile::tempdir;

fn assert_matches(idx: &WorkspaceIndex, c: &rigel_model::Collection) {
    fn go(i: &IndexFolder, f: &Folder) {
        assert_eq!((&i.name, i.seq, &i.path), (&f.name, f.seq, &f.path));
        assert_eq!(i.items.len(), f.items.len());
        for (a, b) in i.items.iter().zip(&f.items) {
            match (a, b) {
                (IndexItem::Folder(a), Item::Folder(b)) => go(a, b),
                (IndexItem::Request(a), Item::Request(b)) => {
                    assert_eq!(a.path, b.path);
                    assert_eq!(a.name, b.request.name);
                    assert_eq!(a.method, b.request.method);
                    assert_eq!(a.url, b.request.url);
                    assert_eq!(a.seq, b.request.seq);
                }
                _ => panic!("item kind mismatch"),
            }
        }
    }
    assert_eq!(idx.collection_name, c.meta.name);
    go(&idx.root, &c.root);
}

/// Write `rel` under `root`; a `rigel.toml` at the top also makes `root` a project (ADR 0030).
fn write(root: &Path, rel: &str, text: &str) {
    if rel == "rigel.toml" {
        fs::write(root.join("rigel-project.toml"), "name = \"t\"\n").unwrap();
    }
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

fn req(name: &str, seq: u32) -> String {
    format!("name = \"{name}\"\nseq = {seq}\nmethod = \"GET\"\nurl = \"http://x/{name}\"\n")
}

/// A hand-built tree exercising skipped names, ordering ties and nesting.
fn tricky_tree(root: &Path) {
    write(root, "rigel.toml", "name = \"Tricky\"\n");
    write(root, "environments/dev.toml", "name = \"dev\"\n");
    write(root, "target/skip.req.toml", &req("skip", 1));
    write(root, "node_modules/skip.req.toml", &req("skip", 1));
    write(root, ".git/skip.req.toml", &req("skip", 1));
    write(root, ".hidden.req.toml", &req("hidden", 1));
    write(root, "README.md", "hi");
    write(root, "notes.toml", "x = 1");
    write(root, "b.req.toml", &req("Same", 1));
    write(root, "a.req.toml", &req("Same", 1));
    write(root, "z.req.toml", &req("First", 0));
    write(root, "users/folder.toml", "name = \"Zed Users\"\nseq = 1\n");
    write(root, "users/get.req.toml", &req("Get", 2));
    write(root, "users/list.req.toml", &req("List", 1));
    write(root, "users/deep/er/x.req.toml", &req("Deep", 1));
    write(
        root,
        "users/target/ok.req.toml",
        &req("NotSkippedBelowRoot", 1),
    );
    write(root, "plain/a.req.toml", &req("A", 5));
    write(root, "empty/.keep", "");
}

#[test]
fn parallel_loader_matches_sequential_on_tricky_tree() {
    let dir = tempdir().unwrap();
    tricky_tree(dir.path());
    let a = load_collection(dir.path()).unwrap();
    let b = load_collection_parallel(dir.path()).unwrap();
    assert_eq!(a, b);
}

#[test]
fn parallel_loader_matches_sequential_on_generated_tree() {
    let dir = tempdir().unwrap();
    generate(dir.path(), 12, 40);
    assert_eq!(
        load_collection(dir.path()).unwrap(),
        load_collection_parallel(dir.path()).unwrap()
    );
}

#[test]
fn parallel_loader_errors_like_sequential() {
    let dir = tempdir().unwrap();
    assert_eq!(
        load_collection(dir.path()).unwrap_err().to_string(),
        load_collection_parallel(dir.path())
            .unwrap_err()
            .to_string()
    );
    tricky_tree(dir.path());
    write(dir.path(), "plain/bad.req.toml", "this is = = not toml");
    write(dir.path(), "users/bad.req.toml", "name = 5");
    assert_eq!(
        load_collection(dir.path()).unwrap_err().to_string(),
        load_collection_parallel(dir.path())
            .unwrap_err()
            .to_string()
    );
}

#[test]
fn index_round_trip_and_cached() {
    let dir = tempdir().unwrap();
    let cache = tempdir().unwrap();
    tricky_tree(dir.path());
    let (built, f) = WorkspaceIndex::open(dir.path(), cache.path()).unwrap();
    assert_eq!(f, Freshness::Built);
    assert_matches(&built, &load_collection(dir.path()).unwrap());
    let (cached, f) = WorkspaceIndex::open(dir.path(), cache.path()).unwrap();
    assert_eq!(f, Freshness::Cached);
    assert_eq!(built, cached);
    // Nothing was written into the collection.
    assert!(!dir.path().join("index.bin").exists());
    assert_eq!(fs::read_dir(cache.path()).unwrap().count(), 1);
}

#[test]
fn different_roots_do_not_share_cache() {
    let a = tempdir().unwrap();
    let b = tempdir().unwrap();
    let cache = tempdir().unwrap();
    tricky_tree(a.path());
    write(b.path(), "rigel.toml", "name = \"Other\"\n");
    WorkspaceIndex::open(a.path(), cache.path()).unwrap();
    let (idx, f) = WorkspaceIndex::open(b.path(), cache.path()).unwrap();
    assert_eq!(f, Freshness::Built);
    assert_eq!(idx.collection_name, "Other");
}

#[test]
fn revalidate_unchanged_parses_nothing() {
    let dir = tempdir().unwrap();
    let cache = tempdir().unwrap();
    generate(dir.path(), 5, 20);
    let (idx, _) = WorkspaceIndex::open(dir.path(), cache.path()).unwrap();
    let (new, delta) = idx.revalidate(dir.path()).unwrap();
    assert!(delta.is_empty());
    assert_eq!(delta.parsed, 0);
    assert_eq!(new, idx);
}

#[test]
fn revalidate_detects_add_modify_delete_rename() {
    let dir = tempdir().unwrap();
    let cache = tempdir().unwrap();
    generate(dir.path(), 4, 10);
    let (idx, _) = WorkspaceIndex::open(dir.path(), cache.path()).unwrap();
    let root = dir.path();
    let first = idx.requests()[0].path.clone();
    let second = idx.requests()[1].path.clone();
    let third = idx.requests()[2].path.clone();
    let fourth = idx.requests()[3].path.clone();

    // modify (same length, newer mtime)
    let p = root.join(&first);
    let text = fs::read_to_string(&p).unwrap().replacen("GET", "PUT", 1);
    fs::write(&p, text).unwrap();
    bump_mtime(&p, 5);
    // modify (different length, name changes)
    let p = root.join(&second);
    let text = fs::read_to_string(&p).unwrap().replacen(
        "name = \"Request 0001\"",
        "name = \"Renamed Inside\"",
        1,
    );
    fs::write(&p, text).unwrap();
    // delete
    fs::remove_file(root.join(&third)).unwrap();
    // rename file
    let new_name = fourth.replace(".req.toml", "-moved.req.toml");
    fs::rename(root.join(&fourth), root.join(&new_name)).unwrap();
    // add (plus a new folder)
    write(root, "brand/new.req.toml", &req("New", 1));

    let (new, delta) = idx.revalidate(root).unwrap();
    assert_eq!(
        delta.parsed, 4,
        "modified x2 + moved + 2 added - only changed files"
    );
    let mut added: Vec<_> = delta.added.iter().map(|r| r.path.clone()).collect();
    added.sort();
    let mut expect_added = vec![new_name.clone(), "brand/new.req.toml".to_owned()];
    expect_added.sort();
    assert_eq!(added, expect_added);
    let mut changed: Vec<_> = delta.changed.iter().map(|r| r.path.clone()).collect();
    changed.sort();
    let mut expect_changed = vec![first.clone(), second.clone()];
    expect_changed.sort();
    assert_eq!(changed, expect_changed);
    let mut removed = delta.removed.clone();
    removed.sort();
    let mut expect_removed = vec![third, fourth];
    expect_removed.sort();
    assert_eq!(removed, expect_removed);
    assert!(delta.folders_changed);
    assert!(delta.errors.is_empty());

    // The revalidated index equals a fresh build and the real loader.
    let fresh = tempdir().unwrap();
    let (built, _) = WorkspaceIndex::open(root, fresh.path()).unwrap();
    assert_eq!(new, built);
    assert_matches(&new, &load_collection(root).unwrap());
}

#[test]
fn revalidate_picks_up_seq_and_folder_changes() {
    let dir = tempdir().unwrap();
    let cache = tempdir().unwrap();
    tricky_tree(dir.path());
    let (idx, _) = WorkspaceIndex::open(dir.path(), cache.path()).unwrap();
    write(
        dir.path(),
        "users/folder.toml",
        "name = \"Renamed\"\nseq = 9\n",
    );
    write(dir.path(), "rigel.toml", "name = \"Tricky 2\"\n");
    let (new, delta) = idx.revalidate(dir.path()).unwrap();
    assert!(delta.folders_changed);
    assert_eq!(delta.parsed, 0);
    assert_eq!(new.collection_name, "Tricky 2");
    assert_matches(&new, &load_collection(dir.path()).unwrap());
}

#[test]
fn revalidate_broken_file_is_reported_not_fatal() {
    let dir = tempdir().unwrap();
    let cache = tempdir().unwrap();
    tricky_tree(dir.path());
    let (idx, _) = WorkspaceIndex::open(dir.path(), cache.path()).unwrap();
    write(dir.path(), "plain/a.req.toml", "garbage = = =");
    let (new, delta) = idx.revalidate(dir.path()).unwrap();
    assert_eq!(delta.errors.len(), 1);
    assert_eq!(delta.removed, vec!["plain/a.req.toml".to_owned()]);
    assert!(new.requests().iter().all(|r| r.path != "plain/a.req.toml"));
}

#[test]
fn corrupt_caches_fall_back_to_rebuild() {
    let dir = tempdir().unwrap();
    let cache = tempdir().unwrap();
    tricky_tree(dir.path());
    let (good, _) = WorkspaceIndex::open(dir.path(), cache.path()).unwrap();
    let file = fs::read_dir(cache.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let bytes = fs::read(&file).unwrap();

    let mut variants: Vec<Vec<u8>> = vec![
        vec![],
        b"garbage".to_vec(),
        bytes[..bytes.len() / 2].to_vec(),
        bytes[..40].to_vec(),
    ];
    let mut flipped = bytes.clone();
    let last = flipped.len() - 3;
    flipped[last] ^= 0xff;
    variants.push(flipped);
    let mut old_version = bytes.clone();
    old_version[4] = 99;
    variants.push(old_version);

    for v in variants {
        fs::write(&file, &v).unwrap();
        let (idx, f) = WorkspaceIndex::open(dir.path(), cache.path()).unwrap();
        assert_eq!(f, Freshness::Built);
        assert_eq!(idx, good);
        // and the rebuild repaired the cache
        assert_eq!(
            WorkspaceIndex::open(dir.path(), cache.path()).unwrap().1,
            Freshness::Cached
        );
    }
}

#[test]
fn unwritable_cache_dir_still_opens() {
    let dir = tempdir().unwrap();
    tricky_tree(dir.path());
    let blocker = dir.path().join("rigel.toml");
    // cache_dir is a path under a regular file: creating it must fail quietly.
    let (_, f) = WorkspaceIndex::open(dir.path(), &blocker.join("cache")).unwrap();
    assert_eq!(f, Freshness::Built);
}

#[test]
fn default_cache_dir_is_outside_cwd_collection() {
    if let Some(d) = default_cache_dir() {
        assert!(d.is_absolute());
    }
}

#[test]
fn load_request_parses_one_file() {
    let dir = tempdir().unwrap();
    tricky_tree(dir.path());
    let r = load_request(&dir.path().join("users/get.req.toml")).unwrap();
    assert_eq!(r.name, "Get");
    assert!(load_request(&dir.path().join("nope.req.toml")).is_err());
}

#[test]
fn config_dirs_without_requests_are_left_out() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    write(root, "rigel.toml", "name = \"Cfg\"\n");
    write(root, "databases/pg.toml", "url = \"postgres://x\"\n");
    write(root, "kafka/local.toml", "brokers = \"x\"\n");
    write(root, "messaging/redis.toml", "url = \"x\"\n");
    write(root, "fixtures/users/seed.toml", "x = 1\n");
    write(root, "runs/keep.txt", "");
    // A config-named folder that holds requests stays.
    write(root, "mocks/deep/a.req.toml", &req("Mocked", 1));
    // Below the top level the names mean nothing special.
    write(root, "users/databases/b.req.toml", &req("Nested", 1));
    write(root, "users/kafka/note.txt", "x");
    write(root, "plain/c.req.toml", &req("Plain", 1));

    let cache = tempdir().unwrap();
    let (idx, _) = WorkspaceIndex::open(root, cache.path()).unwrap();
    let folders = |f: &IndexFolder| -> Vec<String> {
        f.items
            .iter()
            .filter_map(|i| match i {
                IndexItem::Folder(f) => Some(f.path.clone()),
                IndexItem::Request(_) => None,
            })
            .collect()
    };
    assert_eq!(folders(&idx.root), ["mocks", "plain", "users"]);
    let Some(IndexItem::Folder(users)) = idx
        .root
        .items
        .iter()
        .find(|i| matches!(i, IndexItem::Folder(f) if f.path == "users"))
    else {
        panic!("users folder missing");
    };
    assert_eq!(folders(users), ["users/databases", "users/kafka"]);

    // The parallel loader walks the same way, so the index and the loaded
    // collection line up item for item.
    let loaded = load_collection_parallel(root).unwrap();
    assert_matches(&idx, &loaded);
}

// ---------------------------------------------------------------- session

fn sample_session() -> SessionState {
    let mut draft = Request::new("Scratch", "POST", "http://x");
    draft.body = Body::Json {
        text: "{\"a\":1}".into(),
    };
    SessionState {
        collections: vec!["/work/api".into()],
        tabs: vec![
            TabState {
                request_path: Some("users/get.req.toml".into()),
                collection: 0,
                draft: None,
                file_hash: None,
                scroll: (1.5, 20.0),
                response: None,
            },
            TabState {
                request_path: None,
                collection: 0,
                draft: Some(draft),
                file_hash: None,
                scroll: (0.0, 0.0),
                response: None,
            },
        ],
        active: Some(1),
        ..SessionState::default()
    }
}

#[test]
fn session_round_trip() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("sub/session.bin");
    let s = sample_session();
    save_session(&path, &s).unwrap();
    assert_eq!(load_session(&path), s);
}

#[test]
fn session_is_tolerant() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("session.bin");
    assert_eq!(load_session(&path), SessionState::default());
    save_session(&path, &sample_session()).unwrap();
    let bytes = fs::read(&path).unwrap();
    fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
    assert_eq!(load_session(&path), SessionState::default());
    fs::write(&path, b"\xff\xff\xff\xff junk").unwrap();
    assert_eq!(load_session(&path), SessionState::default());
    let mut old = sample_session();
    old.version = 0;
    save_session(&path, &old).unwrap();
    assert_eq!(load_session(&path), SessionState::default());
}

// --------------------------------------------------------- response cache

fn meta(status: u16) -> ResponseMeta {
    ResponseMeta {
        status,
        headers: vec![("content-type".into(), "text/plain".into())],
        elapsed_us: 1234,
        size: 0,
    }
}

fn count(dir: &Path, suffix: &str) -> usize {
    fs::read_dir(dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(suffix))
        .count()
}

#[test]
fn response_cache_mmap_and_meta() {
    let dir = tempdir().unwrap();
    let cache = ResponseCache::new(dir.path(), 1 << 20);
    let body = b"hello world".to_vec();
    let r = cache.put(&meta(200), &body).unwrap();
    let got = cache.get(&r).unwrap();
    assert_eq!(got.body(), &body[..]);
    assert!(got.mmap().is_some());
    assert_eq!(got.meta().status, 200);
    assert_eq!(got.meta().size, body.len() as u64);
    assert_eq!(got.meta().headers[0].0, "content-type");

    let empty = cache.put(&meta(204), b"").unwrap();
    let got = cache.get(&empty).unwrap();
    assert!(got.body().is_empty());
    assert!(got.mmap().is_none());
}

#[test]
fn response_cache_dedupes_bodies() {
    let dir = tempdir().unwrap();
    let cache = ResponseCache::new(dir.path(), 1 << 20);
    let a = cache.put(&meta(200), b"same").unwrap();
    let a2 = cache.put(&meta(200), b"same").unwrap();
    let b = cache.put(&meta(404), b"same").unwrap();
    assert_eq!(a, a2);
    assert_ne!(a, b);
    assert_eq!(count(dir.path(), ".body"), 1);
    assert_eq!(count(dir.path(), ".meta"), 2);
    assert_eq!(cache.get(&b).unwrap().meta().status, 404);
}

#[test]
fn response_cache_evicts_least_recently_used() {
    let dir = tempdir().unwrap();
    let cache = ResponseCache::new(dir.path(), 1000);
    let pause = || std::thread::sleep(std::time::Duration::from_millis(20));
    let a = cache.put(&meta(200), &[b'a'; 400]).unwrap();
    pause();
    let b = cache.put(&meta(200), &[b'b'; 400]).unwrap();
    pause();
    // touch a so b becomes the oldest
    assert!(cache.get(&a).is_some());
    pause();
    let c = cache.put(&meta(200), &[b'c'; 400]).unwrap();
    assert!(cache.get(&b).is_none(), "b was least recently used");
    assert!(cache.get(&a).is_some());
    assert!(cache.get(&c).is_some());
    assert_eq!(count(dir.path(), ".body"), 2);
    assert_eq!(count(dir.path(), ".meta"), 2, "evicted meta removed too");
}

#[test]
fn response_cache_keeps_oversized_new_entry_and_rejects_bad_refs() {
    let dir = tempdir().unwrap();
    let cache = ResponseCache::new(dir.path(), 10);
    let r = cache.put(&meta(200), &[1u8; 100]).unwrap();
    assert_eq!(cache.get(&r).unwrap().body().len(), 100);

    let bad: ResponseRef =
        postcard::from_bytes(&postcard::to_stdvec(&("../../etc/passwd", "x")).unwrap()).unwrap();
    assert!(cache.get(&bad).is_none());
}

#[test]
fn response_cache_detects_corruption() {
    let dir = tempdir().unwrap();
    let cache = ResponseCache::new(dir.path(), 1 << 20);
    let r = cache.put(&meta(200), b"0123456789").unwrap();
    let body = fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .find(|e| e.file_name().to_string_lossy().ends_with(".body"))
        .unwrap()
        .path();
    fs::write(body, b"short").unwrap();
    assert!(cache.get(&r).is_none());
}

// ------------------------------------------------- review regressions

#[cfg(unix)]
#[test]
fn private_permissions_on_unix() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempdir().unwrap();
    let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;

    let sess = dir.path().join("a/b/session.bin");
    save_session(&sess, &sample_session()).unwrap();
    assert_eq!(mode(&sess), 0o600);
    assert_eq!(mode(sess.parent().unwrap()), 0o700);
    assert_eq!(mode(dir.path().join("a").as_path()), 0o700);

    let rc = dir.path().join("resp/cache");
    let cache = ResponseCache::new(&rc, 1 << 20);
    cache.put(&meta(200), b"secret").unwrap();
    assert_eq!(mode(&rc), 0o700);
    for e in fs::read_dir(&rc).unwrap().flatten() {
        assert_eq!(mode(&e.path()), 0o600, "{:?}", e.path());
    }
}

#[cfg(unix)]
#[test]
fn symlinked_dir_loops_terminate_and_match_sequential() {
    use std::os::unix::fs::symlink;
    let dir = tempdir().unwrap();
    let root = dir.path();
    write(root, "rigel.toml", "name = \"Loops\"\n");
    write(root, "x.req.toml", &req("X", 1));
    write(root, "one/a.req.toml", &req("A", 1));
    write(root, "two/b.req.toml", &req("B", 1));
    symlink(".", root.join("a")).unwrap();
    symlink(".", root.join("b")).unwrap();
    symlink("../two", root.join("one/to-two")).unwrap();
    symlink("../one", root.join("two/to-one")).unwrap();
    // A symlinked *file* inside the root is still read.
    symlink("x.req.toml", root.join("link.req.toml")).unwrap();

    let t = std::time::Instant::now();
    let seq = load_collection(root).unwrap();
    let par = load_collection_parallel(root).unwrap();
    let cache = tempdir().unwrap();
    let (idx, _) = WorkspaceIndex::open(root, cache.path()).unwrap();
    assert!(t.elapsed().as_secs() < 5);
    assert_eq!(seq, par);
    assert_eq!(seq.flatten().len(), 4); // x, link, one/a, two/b
    assert_eq!(idx.requests().len(), 4);
}

#[test]
fn stale_tmp_files_are_swept() {
    use std::time::{Duration, SystemTime};
    let dir = tempdir().unwrap();
    let old = dir.path().join(".dead.1.0.tmp");
    let fresh = dir.path().join(".live.1.1.tmp");
    let other = dir.path().join("keep.body");
    for p in [&old, &fresh, &other] {
        fs::write(p, b"x").unwrap();
    }
    let age = |p: &Path| {
        fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(2 * 3600))
            .unwrap()
    };
    age(&old);
    let _ = ResponseCache::new(dir.path(), 1 << 20);
    assert!(!old.exists());
    assert!(fresh.exists());
    assert!(other.exists());

    // Session saves sweep their directory too.
    age(&fresh);
    save_session(&dir.path().join("session.bin"), &sample_session()).unwrap();
    assert!(!fresh.exists());
}

#[test]
fn recently_read_entry_survives_eviction() {
    let dir = tempdir().unwrap();
    let cache = ResponseCache::new(dir.path(), 1000);
    let pause = || std::thread::sleep(std::time::Duration::from_millis(20));
    let a = cache.put(&meta(200), &[b'a'; 400]).unwrap();
    pause();
    let b = cache.put(&meta(200), &[b'b'; 400]).unwrap();
    pause();
    drop(cache.get(&a).unwrap());
    pause();
    cache.put(&meta(200), &[b'c'; 400]).unwrap();
    assert!(cache.get(&a).is_some());
    assert!(cache.get(&b).is_none());
}
