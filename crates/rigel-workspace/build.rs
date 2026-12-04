//! Embeds the starter templates (`templates/<id>/**` at the repository root) into the
//! crate: writes `$OUT_DIR/templates.rs`, a table of `(id, [(path, include_str!(..))])`
//! that `scaffold::templates` reads. Standard library only; no new dependencies.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn main() {
    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("manifest dir"));
    let root = manifest.join("../../templates");
    let root = root.canonicalize().unwrap_or(root);
    println!("cargo:rerun-if-changed={}", root.display());
    println!("cargo:rerun-if-changed=build.rs");

    let mut out = String::from(
        "/// Embedded starter templates: `(id, [(relative path, contents)])`, sorted.\n\
         pub(crate) static FILES: &[(&str, &[(&str, &str)])] = &[\n",
    );
    for dir in sorted(&root) {
        if !dir.is_dir() || hidden(&dir) {
            continue;
        }
        let id = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let mut files = Vec::new();
        walk(&dir, &dir, &mut files);
        writeln!(out, "    ({id:?}, &[").ok();
        for (rel, abs) in files {
            println!("cargo:rerun-if-changed={}", abs.display());
            writeln!(
                out,
                "        ({rel:?}, include_str!({:?})),",
                abs.display().to_string()
            )
            .ok();
        }
        writeln!(out, "    ]),").ok();
    }
    out.push_str("];\n");
    let dest = PathBuf::from(std::env::var_os("OUT_DIR").expect("out dir")).join("templates.rs");
    std::fs::write(dest, out).expect("write templates.rs");
}

/// Dot entries (`.rigel/` run state, `.DS_Store`) and build output are never embedded.
fn hidden(p: &Path) -> bool {
    p.file_name()
        .and_then(|n| n.to_str())
        .is_none_or(|n| n.starts_with('.') || n == "target")
}

fn sorted(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    v.sort();
    v
}

fn walk(base: &Path, dir: &Path, files: &mut Vec<(String, PathBuf)>) {
    for p in sorted(dir) {
        if hidden(&p) {
            continue;
        }
        if p.is_dir() {
            walk(base, &p, files);
        } else if let Ok(rel) = p.strip_prefix(base) {
            let rel: Vec<String> = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect();
            files.push((rel.join("/"), p));
        }
    }
}
