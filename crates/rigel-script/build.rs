//! Freezes the audited pure-Python standard modules (ADR 0046) into the binary.
//!
//! With the `python` feature, this writes `$OUT_DIR/frozen_stdlib.rs`: one `py_compile!` per
//! module listed below, compiled to bytecode at build time from the sources that ship with the
//! `rustpython-pylib` crate. Nothing is read from disk at run time, and only these files are
//! embedded (not the whole standard library).

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(feature = "python")]
    python::freeze();
}

#[cfg(feature = "python")]
mod python {
    use std::fmt::Write as _;
    use std::path::Path;

    /// `(module, file under Lib/, is a package)`. The modules scripts may import, and every
    /// module they import while loading. Keep in step with `src/python/stdlib.rs`.
    const FROZEN: &[(&str, &str, bool)] = &[
        // Shared machinery the allowed modules import.
        ("abc", "abc.py", false),
        ("_py_abc", "_py_abc.py", false),
        ("_collections_abc", "_collections_abc.py", false),
        ("_weakrefset", "_weakrefset.py", false),
        ("types", "types.py", false),
        ("enum", "enum.py", false),
        ("keyword", "keyword.py", false),
        ("reprlib", "reprlib.py", false),
        ("heapq", "heapq.py", false),
        ("bisect", "bisect.py", false),
        ("numbers", "numbers.py", false),
        ("contextvars", "contextvars.py", false),
        ("struct", "struct.py", false),
        ("ipaddress", "ipaddress.py", false),
        ("io", "io.py", false),
        ("_pydecimal", "_pydecimal.py", false),
        // The allowed modules.
        ("re", "re/__init__.py", true),
        ("re._casefix", "re/_casefix.py", false),
        ("re._compiler", "re/_compiler.py", false),
        ("re._constants", "re/_constants.py", false),
        ("re._parser", "re/_parser.py", false),
        ("string", "string/__init__.py", true),
        ("textwrap", "textwrap.py", false),
        ("difflib", "difflib.py", false),
        ("hashlib", "hashlib.py", false),
        ("hmac", "hmac.py", false),
        ("base64", "base64.py", false),
        ("datetime", "datetime.py", false),
        ("statistics", "statistics.py", false),
        ("decimal", "decimal.py", false),
        ("fractions", "fractions.py", false),
        ("functools", "functools.py", false),
        ("collections", "collections/__init__.py", true),
        ("operator", "operator.py", false),
        ("csv", "csv.py", false),
        ("urllib", "urllib/__init__.py", true),
        ("urllib.parse", "urllib/parse.py", false),
    ];

    pub fn freeze() {
        let lib = Path::new(rustpython_pylib::LIB_PATH);
        let mut out = String::from("vec![\n");
        for (name, file, package) in FROZEN {
            let path = lib.join(file);
            assert!(path.is_file(), "missing standard module source {path:?}");
            println!("cargo:rerun-if-changed={}", path.display());
            // `{:?}` gives a valid Rust string literal for the absolute path.
            let _ = writeln!(
                out,
                "    ({name:?}, {package}, ::rustpython_vm::py_compile!(file = {:?}, module_name = {name:?})),",
                path.display().to_string(),
            );
        }
        out.push_str("]\n");
        let dest = Path::new(&std::env::var("OUT_DIR").expect("cargo sets OUT_DIR"))
            .join("frozen_stdlib.rs");
        std::fs::write(&dest, out).expect("write frozen_stdlib.rs");
    }
}
