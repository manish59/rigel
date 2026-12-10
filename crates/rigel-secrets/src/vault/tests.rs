use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

/// A key backend that counts how often it is asked.
struct Fake {
    key: MasterKey,
    reads: Arc<AtomicUsize>,
}

impl KeyBackend for Fake {
    fn load_or_create(&self) -> Result<MasterKey> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(self.key)
    }
}

fn store_with(dir: &Path, key: u8) -> (VaultStore, Arc<AtomicUsize>) {
    let reads = Arc::new(AtomicUsize::new(0));
    let b = Fake {
        key: [key; 32],
        reads: reads.clone(),
    };
    (VaultStore::new(dir, Arc::new(b)), reads)
}

fn k(scope: &str, env: Option<&str>, name: &str) -> SecretKey {
    SecretKey::new(scope, env, name)
}

#[test]
fn round_trip_across_a_fresh_store_and_the_file_is_not_plaintext() {
    let t = tempfile::tempdir().unwrap();
    let (s, _) = store_with(t.path(), 7);
    s.set(&k("p1", Some("dev"), "TOKEN"), "hunter2-secret")
        .unwrap();
    s.set(&k("p1", None, "DB"), "pw").unwrap();
    let (s2, _) = store_with(t.path(), 7);
    assert_eq!(
        s2.get(&k("p1", Some("dev"), "TOKEN")).unwrap().as_deref(),
        Some("hunter2-secret")
    );
    assert_eq!(s2.get(&k("p1", None, "DB")).unwrap().as_deref(), Some("pw"));
    assert_eq!(s2.get(&k("p1", Some("prod"), "TOKEN")).unwrap(), None);
    let raw = std::fs::read(s.path_for("p1")).unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains("hunter2"));
    s2.delete(&k("p1", None, "DB")).unwrap();
    s2.delete(&k("p1", None, "DB")).unwrap();
    // The other store sees the delete (the file changed under its cache).
    assert_eq!(s.get(&k("p1", None, "DB")).unwrap(), None);
    s.invalidate("p1");
    assert_eq!(s.get(&k("p1", None, "DB")).unwrap(), None);
}

#[cfg(unix)]
#[test]
fn vault_file_is_private() {
    use std::os::unix::fs::PermissionsExt;
    let t = tempfile::tempdir().unwrap();
    let (s, _) = store_with(t.path(), 1);
    s.set(&k("p", None, "a"), "b").unwrap();
    let mode = std::fs::metadata(s.path_for("p"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn wrong_key_fails_cleanly_and_can_be_overwritten() {
    let t = tempfile::tempdir().unwrap();
    let (a, _) = store_with(t.path(), 1);
    a.set(&k("p", None, "x"), "old").unwrap();
    let (b, _) = store_with(t.path(), 2);
    let err = b.get(&k("p", None, "x")).unwrap_err();
    assert!(matches!(err, SecretError::Undecryptable));
    assert!(err.to_string().contains("can't decrypt the saved secrets"));
    assert!(!err.to_string().contains("old"));
    // Never stuck: the next set starts a fresh vault.
    b.set(&k("p", None, "x"), "new").unwrap();
    assert_eq!(b.get(&k("p", None, "x")).unwrap().as_deref(), Some("new"));
}

#[test]
fn tampering_is_detected_without_panicking() {
    let t = tempfile::tempdir().unwrap();
    let (s, _) = store_with(t.path(), 3);
    s.set(&k("p", None, "x"), "v").unwrap();
    let path = s.path_for("p");
    let orig = std::fs::read(&path).unwrap();
    for i in 0..orig.len() {
        let mut b = orig.clone();
        b[i] ^= 0x01;
        std::fs::write(&path, &b).unwrap();
        let (fresh, _) = store_with(t.path(), 3);
        assert!(
            matches!(
                fresh.get(&k("p", None, "x")),
                Err(SecretError::Undecryptable)
            ),
            "byte {i}"
        );
    }
    for len in [0, 3, 10, orig.len() - 1] {
        std::fs::write(&path, &orig[..len]).unwrap();
        let (fresh, _) = store_with(t.path(), 3);
        assert!(fresh.get(&k("p", None, "x")).is_err());
    }
}

#[test]
fn a_vault_copied_to_another_project_does_not_open() {
    let t = tempfile::tempdir().unwrap();
    let (s, _) = store_with(t.path(), 4);
    s.set(&k("one", None, "x"), "v").unwrap();
    std::fs::copy(s.path_for("one"), s.path_for("two")).unwrap();
    assert!(matches!(
        s.get(&k("two", None, "x")),
        Err(SecretError::Undecryptable)
    ));
}

#[test]
fn concurrent_sets_from_separate_stores_lose_nothing() {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().to_path_buf();
    let mut handles = Vec::new();
    for worker in 0..4 {
        let dir = dir.clone();
        handles.push(std::thread::spawn(move || {
            // A separate store per thread simulates a separate process (own cache).
            let (s, _) = store_with(&dir, 9);
            for i in 0..10 {
                s.set(&k("p", None, &format!("w{worker}-{i}")), "v")
                    .unwrap();
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let (s, _) = store_with(&dir, 9);
    for worker in 0..4 {
        for i in 0..10 {
            assert!(
                s.get(&k("p", None, &format!("w{worker}-{i}")))
                    .unwrap()
                    .is_some(),
                "w{worker}-{i} lost"
            );
        }
    }
}

#[test]
fn a_write_by_another_process_is_seen_by_a_cached_reader() {
    let t = tempfile::tempdir().unwrap();
    let (a, _) = store_with(t.path(), 5);
    let (b, _) = store_with(t.path(), 5);
    a.set(&k("p", None, "x"), "1").unwrap();
    assert_eq!(b.get(&k("p", None, "x")).unwrap().as_deref(), Some("1"));
    a.set(&k("p", None, "x"), "2").unwrap();
    assert_eq!(b.get(&k("p", None, "x")).unwrap().as_deref(), Some("2"));
}

#[test]
fn the_master_key_is_read_once_per_store_across_projects() {
    let t = tempfile::tempdir().unwrap();
    let (s, reads) = store_with(t.path(), 6);
    for p in 0..5 {
        let scope = format!("proj{p}");
        for i in 0..5 {
            s.set(&k(&scope, None, &format!("n{i}")), "v").unwrap();
            assert!(s.get(&k(&scope, None, &format!("n{i}"))).unwrap().is_some());
        }
    }
    s.invalidate("proj0");
    assert!(s.get(&k("proj0", None, "n0")).unwrap().is_some());
    assert_eq!(reads.load(Ordering::SeqCst), 1);
}

#[test]
fn a_failed_write_leaves_the_old_vault_intact_and_no_temp_file() {
    let t = tempfile::tempdir().unwrap();
    let (s, _) = store_with(t.path(), 8);
    s.set(&k("p", None, "x"), "old").unwrap();
    let before = std::fs::read(s.path_for("p")).unwrap();
    s.fail_write.store(true, Ordering::SeqCst);
    assert!(s.set(&k("p", None, "x"), "new").is_err());
    assert_eq!(std::fs::read(s.path_for("p")).unwrap(), before);
    let stray = std::fs::read_dir(t.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .count();
    assert_eq!(stray, 0);
    s.fail_write.store(false, Ordering::SeqCst);
    let (s2, _) = store_with(t.path(), 8);
    assert_eq!(s2.get(&k("p", None, "x")).unwrap().as_deref(), Some("old"));
}

#[test]
fn keys_with_separators_cannot_collide() {
    let t = tempfile::tempdir().unwrap();
    let (s, _) = store_with(t.path(), 1);
    let keys = [
        k("p", Some("a|b"), "c"),
        k("p", Some("a"), "b|c"),
        k("p", None, "a|b|c"),
        k("p", Some("-"), "x"),
        k("p", None, "x"),
        k("p", Some("a#b"), "c"),
        k("p", Some("a"), "b#c"),
        k("p", Some("a%7Cb"), "c"),
    ];
    for (i, key) in keys.iter().enumerate() {
        s.set(key, &i.to_string()).unwrap();
    }
    for (i, key) in keys.iter().enumerate() {
        assert_eq!(s.get(key).unwrap(), Some(i.to_string()), "{key:?}");
    }
}

#[test]
fn odd_scope_names_get_safe_distinct_files() {
    let t = tempfile::tempdir().unwrap();
    let (s, _) = store_with(t.path(), 1);
    let a = s.path_for("../evil");
    let b = s.path_for("");
    assert_eq!(a.parent(), Some(t.path()));
    assert_eq!(b.parent(), Some(t.path()));
    assert_ne!(a, b);
    assert_ne!(s.path_for("a/b"), s.path_for("a%2Fb"));
}

#[test]
fn debug_output_never_shows_values() {
    let t = tempfile::tempdir().unwrap();
    let (s, _) = store_with(t.path(), 1);
    s.set(&k("p", None, "x"), "topsecretvalue").unwrap();
    assert!(!format!("{s:?}").contains("topsecretvalue"));
}
