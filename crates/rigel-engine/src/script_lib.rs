//! The collection's script library: `scripts/lib/*.js` (and `*.py`), loaded by
//! `require("./lib/x")` / `import lib.x`. Files resolve inside the library
//! directory only; anything that escapes it (`..`, absolute paths, symlinks out)
//! is refused.

use std::path::{Component, Path};

/// Largest library file a script may load.
const MAX_BYTES: u64 = 1024 * 1024;

/// Source of the library file `rel` (like `lib/x.js`) under `dir`.
pub fn read(dir: &Path, rel: &str) -> Result<String, String> {
    let rel_path = Path::new(rel);
    let ext = rel_path.extension().and_then(|e| e.to_str()).unwrap_or("");
    if !matches!(ext, "js" | "py") {
        return Err(format!("library module `{rel}` must be a .js or .py file"));
    }
    if rel_path
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(format!("library module `{rel}` is outside the library"));
    }
    let root = dir
        .canonicalize()
        .map_err(|_| format!("library module `{rel}` not found (no scripts/ directory)"))?;
    let full = root
        .join(rel_path)
        .canonicalize()
        .map_err(|_| format!("library module `{rel}` not found in scripts/"))?;
    if !full.starts_with(&root) {
        return Err(format!("library module `{rel}` is outside the library"));
    }
    let meta = std::fs::metadata(&full).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return Err(format!(
            "library module `{rel}` is not a readable file under 1 MiB"
        ));
    }
    std::fs::read_to_string(&full).map_err(|e| format!("library module `{rel}`: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_inside_and_refuses_escapes() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = tmp.path().join("scripts/lib");
        std::fs::create_dir_all(&lib).unwrap();
        std::fs::write(lib.join("x.js"), "module.exports = 1;").unwrap();
        std::fs::write(tmp.path().join("secret.js"), "nope").unwrap();
        let dir = tmp.path().join("scripts");
        assert_eq!(read(&dir, "lib/x.js").unwrap(), "module.exports = 1;");
        for bad in [
            "../secret.js",
            "/etc/passwd.js",
            "lib/../../secret.js",
            "lib/x.txt",
        ] {
            assert!(read(&dir, bad).is_err(), "{bad}");
        }
        assert!(read(&dir, "lib/missing.js").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_cannot_leave_the_library() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("scripts");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(tmp.path().join("outside.js"), "x").unwrap();
        std::os::unix::fs::symlink(tmp.path().join("outside.js"), dir.join("link.js")).unwrap();
        assert!(read(&dir, "link.js").is_err());
    }
}
