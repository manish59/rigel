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

/// What a [`Switch`] answers.
#[derive(Clone, Copy)]
enum Mode {
    Key(MasterKey),
    /// Locked / refused / transient.
    Unavailable,
    /// Definitely gone.
    Missing,
}

/// A backend whose key can be swapped (another process rotated it) or made to fail.
struct Switch {
    mode: std::sync::Mutex<Mode>,
    reads: AtomicUsize,
}

impl Switch {
    fn new(key: u8) -> Arc<Self> {
        Arc::new(Self {
            mode: std::sync::Mutex::new(Mode::Key([key; 32])),
            reads: AtomicUsize::new(0),
        })
    }
    fn set(&self, m: Mode) {
        *self.mode.lock().unwrap() = m;
    }
    fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }
}

impl KeyBackend for Arc<Switch> {
    fn load_or_create(&self) -> Result<MasterKey> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        match *self.mode.lock().unwrap() {
            Mode::Key(k) => Ok(k),
            Mode::Unavailable => Err(SecretError::KeyUnavailable("locked".into())),
            Mode::Missing => Err(SecretError::KeyMissing("gone".into())),
        }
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
fn wrong_key_fails_cleanly_never_overwrites_and_reset_sets_the_file_aside() {
    let t = tempfile::tempdir().unwrap();
    let (a, _) = store_with(t.path(), 1);
    a.set(&k("p", None, "x"), "s3cr3t").unwrap();
    let before = std::fs::read(a.path_for("p")).unwrap();
    let (b, _) = store_with(t.path(), 2);
    let err = b.get(&k("p", None, "x")).unwrap_err();
    assert!(matches!(err, SecretError::Undecryptable));
    assert!(err.to_string().contains("can't decrypt the saved secrets"));
    assert!(err.to_string().contains("rigel secrets reset"));
    assert!(!err.to_string().contains("s3cr3t"));
    // A set is refused and the vault is byte-for-byte unchanged (and get keeps the real error).
    assert!(matches!(
        b.set(&k("p", None, "x"), "new"),
        Err(SecretError::Undecryptable)
    ));
    assert!(matches!(
        b.get(&k("p", None, "x")),
        Err(SecretError::Undecryptable)
    ));
    assert_eq!(std::fs::read(a.path_for("p")).unwrap(), before);
    // The explicit reset keeps the old file and unblocks saving.
    let aside = b.reset("p", false).unwrap().unwrap();
    assert!(aside.starts_with("p.vault.unreadable-"));
    assert_eq!(std::fs::read(t.path().join(&aside)).unwrap(), before);
    b.set(&k("p", None, "x"), "new").unwrap();
    assert_eq!(b.get(&k("p", None, "x")).unwrap().as_deref(), Some("new"));
    assert_eq!(b.reset("nothing-here", false).unwrap(), None);
}

#[test]
fn a_key_that_failed_to_load_never_touches_a_vault_and_is_not_asked_again() {
    let t = tempfile::tempdir().unwrap();
    let sw = Switch::new(1);
    let s = VaultStore::new(t.path(), Arc::new(sw.clone()));
    s.set(&k("p", None, "x"), "v").unwrap();
    let before = std::fs::read(s.path_for("p")).unwrap();
    // A fresh process whose keychain is locked.
    let sw2 = Switch::new(1);
    sw2.set(Mode::Unavailable);
    let s2 = VaultStore::new(t.path(), Arc::new(sw2.clone()));
    for _ in 0..5 {
        assert!(matches!(
            s2.get(&k("p", None, "x")),
            Err(SecretError::KeyUnavailable(_))
        ));
        assert!(s2.set(&k("p", None, "x"), "other").is_err());
    }
    assert_eq!(sw2.reads.load(Ordering::SeqCst), 1, "no prompt storm");
    assert_eq!(std::fs::read(s.path_for("p")).unwrap(), before);
    // After the user unlocks and retries, it works again.
    sw2.set(Mode::Key([1; 32]));
    s2.retry_key();
    assert_eq!(s2.get(&k("p", None, "x")).unwrap().as_deref(), Some("v"));
}

#[test]
fn a_key_rotated_by_another_process_is_picked_up_before_giving_up() {
    let t = tempfile::tempdir().unwrap();
    let sw = Switch::new(1);
    let s = VaultStore::new(t.path(), Arc::new(sw.clone()));
    s.set(&k("p", None, "x"), "v").unwrap();
    // Another process re-keyed the vault.
    let other = Switch::new(9);
    let o = VaultStore::new(t.path(), Arc::new(other.clone()));
    std::fs::remove_file(s.path_for("p")).unwrap();
    o.set(&k("p", None, "x"), "rotated").unwrap();
    sw.set(Mode::Key([9; 32]));
    assert_eq!(
        s.get(&k("p", None, "x")).unwrap().as_deref(),
        Some("rotated")
    );
}

#[test]
fn a_newer_format_is_its_own_error_and_is_never_overwritten() {
    let t = tempfile::tempdir().unwrap();
    let (s, _) = store_with(t.path(), 3);
    s.set(&k("p", None, "x"), "v").unwrap();
    let mut b = std::fs::read(s.path_for("p")).unwrap();
    b[MAGIC.len()] = VERSION + 1;
    std::fs::write(s.path_for("p"), &b).unwrap();
    let (fresh, _) = store_with(t.path(), 3);
    assert!(matches!(
        fresh.get(&k("p", None, "x")),
        Err(SecretError::NewerFormat)
    ));
    assert!(matches!(
        fresh.set(&k("p", None, "y"), "z"),
        Err(SecretError::NewerFormat)
    ));
    assert_eq!(std::fs::read(s.path_for("p")).unwrap(), b);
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

fn two_vaults(dir: &Path) {
    let (s, _) = store_with(dir, 1);
    s.set(&k("p", None, "x"), "v").unwrap();
    s.set(&k("github", None, "token"), "t").unwrap();
}

#[test]
fn a_missing_key_is_typed_and_reset_all_sets_every_vault_aside() {
    let t = tempfile::tempdir().unwrap();
    two_vaults(t.path());
    let sw = Switch::new(1);
    sw.set(Mode::Missing);
    let s = VaultStore::new(t.path(), Arc::new(sw.clone()));
    assert!(matches!(
        s.get(&k("p", None, "x")),
        Err(SecretError::KeyMissing(_))
    ));
    assert!(matches!(
        s.set(&k("p", None, "x"), "w"),
        Err(SecretError::KeyMissing(_))
    ));
    // github.vault (not a project) is reset too, and nothing is deleted.
    let mut aside = s.reset_all(false).unwrap().set_aside;
    aside.sort();
    assert_eq!(aside.len(), 2, "{aside:?}");
    assert!(aside[0].starts_with("github.vault.unreadable-"));
    assert!(aside[1].starts_with("p.vault.unreadable-"));
    for n in &aside {
        assert!(t.path().join(n).exists());
    }
    assert!(!vault_exists(t.path()), "a new key may be created now");
    // With a key again, saving works.
    sw.set(Mode::Key([5; 32]));
    s.set(&k("p", None, "x"), "new").unwrap();
    assert_eq!(s.get(&k("p", None, "x")).unwrap().as_deref(), Some("new"));
}

#[test]
fn reset_refuses_a_readable_vault_and_reset_all_skips_it() {
    let t = tempfile::tempdir().unwrap();
    two_vaults(t.path());
    let (s, _) = store_with(t.path(), 1);
    let before = std::fs::read(s.path_for("p")).unwrap();
    let e = s.reset("p", false).unwrap_err();
    assert!(e.to_string().contains("nothing to reset"), "{e}");
    assert!(
        s.reset("p", true).is_err(),
        "force does not override a readable vault"
    );
    assert_eq!(s.reset_all(false).unwrap(), crate::ResetReport::default());
    assert_eq!(std::fs::read(s.path_for("p")).unwrap(), before);
    assert_eq!(s.get(&k("p", None, "x")).unwrap().as_deref(), Some("v"));
}

#[test]
fn reset_refuses_when_the_key_is_merely_unavailable_unless_forced() {
    let t = tempfile::tempdir().unwrap();
    two_vaults(t.path());
    let sw = Switch::new(1);
    sw.set(Mode::Unavailable);
    let s = VaultStore::new(t.path(), Arc::new(sw.clone()));
    let before = std::fs::read(s.path_for("p")).unwrap();
    assert!(matches!(
        s.reset("p", false),
        Err(SecretError::KeyUnavailable(_))
    ));
    assert!(matches!(
        s.reset_all(false),
        Err(SecretError::KeyUnavailable(_))
    ));
    assert_eq!(std::fs::read(s.path_for("p")).unwrap(), before);
    let name = s.reset("p", true).unwrap().unwrap();
    assert!(name.starts_with("p.vault.unreadable-"));
}

#[test]
fn reset_forgets_the_cached_key() {
    let t = tempfile::tempdir().unwrap();
    two_vaults(t.path());
    let sw = Switch::new(2);
    let s = VaultStore::new(t.path(), Arc::new(sw.clone()));
    assert!(matches!(
        s.get(&k("p", None, "x")),
        Err(SecretError::Undecryptable)
    ));
    s.reset("p", false).unwrap();
    // The backend now hands out another key: the old one must not be reused.
    sw.set(Mode::Key([7; 32]));
    s.set(&k("p", None, "x"), "fresh").unwrap();
    let (other, _) = store_with(t.path(), 7);
    assert_eq!(
        other.get(&k("p", None, "x")).unwrap().as_deref(),
        Some("fresh")
    );
}

#[test]
fn an_unopenable_vault_is_not_re_examined_on_every_get() {
    let t = tempfile::tempdir().unwrap();
    two_vaults(t.path());
    let sw = Switch::new(2);
    let s = VaultStore::new(t.path(), Arc::new(sw.clone()));
    for _ in 0..6 {
        assert!(matches!(
            s.get(&k("p", None, "x")),
            Err(SecretError::Undecryptable)
        ));
        assert!(matches!(
            s.set(&k("p", None, "x"), "w"),
            Err(SecretError::Undecryptable)
        ));
    }
    let first = sw.reads();
    assert!(first <= 2, "key load + one re-check only, got {first}");
    // retry asks again.
    s.retry_key();
    assert!(s.get(&k("p", None, "x")).is_err());
    assert!(sw.reads() > first);
}

#[test]
fn reset_all_sets_aside_a_vault_with_a_non_canonical_name_and_agrees_with_vault_exists() {
    let t = tempfile::tempdir().unwrap();
    std::fs::write(t.path().join("p (1).vault"), b"conflict copy").unwrap();
    let (s, _) = store_with(t.path(), 1);
    assert!(vault_exists(t.path()));
    let r = s.reset_all(false).unwrap();
    assert_eq!(r.set_aside.len(), 1, "{r:?}");
    assert!(r.set_aside[0].starts_with("p (1).vault.unreadable-"));
    assert!(!vault_exists(t.path()));
}

#[test]
fn set_aside_never_overwrites_an_earlier_file() {
    let t = tempfile::tempdir().unwrap();
    let mut names = std::collections::HashSet::new();
    for i in 0..3 {
        let f = t.path().join("p.vault");
        std::fs::write(&f, [i]).unwrap();
        assert!(names.insert(set_aside(&f).unwrap()));
    }
    assert_eq!(names.len(), 3);
    for n in names {
        assert!(t.path().join(n).exists());
    }
}

#[test]
fn reset_all_reports_newer_vaults_and_keeps_going() {
    let t = tempfile::tempdir().unwrap();
    two_vaults(t.path());
    let (s, _) = store_with(t.path(), 1);
    let p = s.path_for("p");
    let mut bytes = std::fs::read(&p).unwrap();
    bytes[6] = 99;
    std::fs::write(&p, bytes).unwrap();
    let r = s.reset_all(false).unwrap();
    assert_eq!(r.newer, vec!["p.vault".to_owned()], "{r:?}");
    assert!(p.exists());
}

/// A backend that blocks inside the key call until released (a keychain waiting on a prompt).
struct Stuck {
    entered: std::sync::mpsc::Sender<()>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
}

impl KeyBackend for Stuck {
    fn load_or_create(&self) -> Result<MasterKey> {
        let _ = self.entered.send(());
        let _ = self.release.lock().unwrap().recv();
        Ok([7; 32])
    }
}

#[test]
fn invalidate_and_retry_key_never_wait_for_a_stuck_keychain() {
    use std::sync::mpsc::channel;
    let dir = tempfile::tempdir().unwrap();
    let (entered_tx, entered_rx) = channel();
    let (release_tx, release_rx) = channel();
    // A vault file must exist so the read reaches the key.
    let seed = VaultStore::new(
        dir.path(),
        Arc::new(Fake {
            key: [7; 32],
            reads: Arc::new(AtomicUsize::new(0)),
        }),
    );
    let k = SecretKey::new("proj", None, "a");
    seed.set(&k, "v").unwrap();
    let store = Arc::new(VaultStore::new(
        dir.path(),
        Arc::new(Stuck {
            entered: entered_tx,
            release: std::sync::Mutex::new(release_rx),
        }),
    ));
    let s2 = store.clone();
    let k2 = k.clone();
    let loader = std::thread::spawn(move || s2.get(&k2));
    entered_rx.recv().unwrap();
    // The "UI thread": must return at once while the loader holds the locks.
    let (done_tx, done_rx) = channel();
    let s3 = store.clone();
    std::thread::spawn(move || {
        s3.invalidate("proj");
        s3.retry_key();
        let _ = done_tx.send(());
    });
    done_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("invalidate/retry_key blocked on a stuck keychain");
    release_tx.send(()).unwrap();
    assert_eq!(loader.join().unwrap().unwrap().as_deref(), Some("v"));
}

/// Blocks its first key call until released, then fails as a locked keychain; counts calls.
struct Gate {
    entered: std::sync::mpsc::Sender<()>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    calls: Arc<AtomicUsize>,
}

impl KeyBackend for Gate {
    fn load_or_create(&self) -> Result<MasterKey> {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            let _ = self.entered.send(());
            let _ = self.release.lock().unwrap().recv();
        }
        Err(SecretError::KeyUnavailable("locked".into()))
    }
}

fn seeded(dir: &Path) {
    let seed = VaultStore::new(
        dir,
        Arc::new(Fake {
            key: [7; 32],
            reads: Arc::new(AtomicUsize::new(0)),
        }),
    );
    seed.set(&SecretKey::new("proj", None, "a"), "v").unwrap();
}

#[test]
fn an_invalidate_during_a_stuck_load_still_drops_the_decrypted_map() {
    use std::sync::mpsc::channel;
    let dir = tempfile::tempdir().unwrap();
    seeded(dir.path());
    let (entered_tx, entered_rx) = channel();
    let (release_tx, release_rx) = channel();
    let store = Arc::new(VaultStore::new(
        dir.path(),
        Arc::new(Stuck {
            entered: entered_tx,
            release: std::sync::Mutex::new(release_rx),
        }),
    ));
    let s2 = store.clone();
    let loader = std::thread::spawn(move || s2.get(&SecretKey::new("proj", None, "a")));
    entered_rx.recv().unwrap();
    store.invalidate("proj");
    release_tx.send(()).unwrap();
    // The load still answers its caller...
    assert_eq!(loader.join().unwrap().unwrap().as_deref(), Some("v"));
    // ...but nothing stays in memory, and no later use of the scope was needed.
    assert!(!store.is_cached("proj"));
}

#[test]
fn a_retry_key_during_a_stuck_call_makes_the_next_read_ask_again() {
    use std::sync::mpsc::channel;
    let dir = tempfile::tempdir().unwrap();
    seeded(dir.path());
    let (entered_tx, entered_rx) = channel();
    let (release_tx, release_rx) = channel();
    let calls = Arc::new(AtomicUsize::new(0));
    let store = Arc::new(VaultStore::new(
        dir.path(),
        Arc::new(Gate {
            entered: entered_tx,
            release: std::sync::Mutex::new(release_rx),
            calls: calls.clone(),
        }),
    ));
    let s2 = store.clone();
    let loader = std::thread::spawn(move || s2.get(&SecretKey::new("proj", None, "a")));
    entered_rx.recv().unwrap();
    store.retry_key();
    release_tx.send(()).unwrap();
    assert!(matches!(
        loader.join().unwrap(),
        Err(SecretError::KeyUnavailable(_))
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    // Without the retry the remembered failure would answer; with it the backend is asked.
    assert!(store.get(&SecretKey::new("proj", None, "a")).is_err());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn set_new_is_create_only_and_contains_ignores_case() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = store_with(dir.path(), 1);
    let key = k("p", None, "DB_PASSWORD");
    assert!(!store.contains(&key).unwrap());
    assert!(store.set_new(&key, "one").unwrap());
    assert!(!store.set_new(&k("p", None, "db_password"), "two").unwrap());
    assert!(store.contains(&k("p", None, "db_Password")).unwrap());
    assert_eq!(store.get(&key).unwrap().as_deref(), Some("one"));
}
