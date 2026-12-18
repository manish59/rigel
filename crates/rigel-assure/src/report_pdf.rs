//! PDF evidence reports rendered in-process with Typst (ADR 0045).
//!
//! [`render`] compiles a template (the built-in one, or a project's `reports/*.typ`) against an
//! evidence folder and returns the PDF bytes; [`crate::protocol::add_report`] writes them into
//! the folder through the history mechanism. Nothing here writes a file.
//!
//! The Typst world is a sandbox: the template reads `evidence.json`, the captures and
//! screenshots it lists, and files in the template's own folder (no symlinks, no hidden
//! files); nothing else on disk, no network, no Typst packages (vendor one next to the template
//! and import it by relative path), only the bundled fonts (Libertinus Serif, SIL OFL 1.1).
//! The output depends only on the template, the evidence and the Rigel version: the document
//! date and `datetime.today()` are the run's end time.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::protocol::{EVIDENCE_FILE, Evidence};

/// The built-in template (what `report.html` shows).
pub const DEFAULT_TEMPLATE: &str = include_str!("report_default.typ");
/// The complete example template of the validation guide and `docs/validation.md`.
pub const EXAMPLE_TEMPLATE: &str = include_str!("report_example.typ");
/// How the built-in template is named in the log and the PDF.
pub const DEFAULT_TEMPLATE_NAME: &str = "builtin:default";
/// Largest template or template-folder file read, in bytes.
pub const TEMPLATE_FILE_CAP: u64 = 20 * 1024 * 1024;

/// Longest a render may take. Typst stops endless loops and deep recursion itself; this bounds
/// everything else. A render past it is reported as an error and its thread is left to finish.
pub const RENDER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// A rendered report.
#[derive(Debug, Clone)]
pub struct Rendered {
    /// The PDF.
    pub pdf: Vec<u8>,
    /// `builtin:default`, or the template's path as recorded (from `reports/` on when it is in
    /// such a folder, else its file name).
    pub template: String,
    /// SHA-256 of the template source.
    pub template_sha256: String,
    /// Other files of the template's folder the template read: `(path, sha256)`, sorted.
    pub assets: Vec<(String, String)>,
    /// Typst warnings, one line each.
    pub warnings: Vec<String>,
}

/// How a template is named in the log: from a `reports` folder on, else its file name.
pub fn template_label(path: &Path) -> String {
    let parts: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    match parts.iter().rposition(|p| p == "reports") {
        Some(i) if i + 1 < parts.len() => parts[i..].join("/"),
        _ => parts.last().cloned().unwrap_or_default(),
    }
}

/// Read a template file: a regular `.typ` file (not a symlink) of at most
/// [`TEMPLATE_FILE_CAP`] bytes, UTF-8.
pub fn read_template(path: &Path) -> Result<String, String> {
    if path.extension().and_then(|e| e.to_str()) != Some("typ") {
        return Err(format!("{}: a template is a .typ file", path.display()));
    }
    let m = std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !m.file_type().is_file() {
        return Err(format!("{}: not a regular file", path.display()));
    }
    if m.len() > TEMPLATE_FILE_CAP {
        return Err(format!("{}: too large for a template", path.display()));
    }
    let b = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    String::from_utf8(b).map_err(|_| format!("{}: not UTF-8", path.display()))
}

fn hex(b: &[u8]) -> String {
    use std::fmt::Write as _;
    b.iter().fold(String::new(), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

/// Render the report of the evidence folder `dir` with `template` (`None`: the built-in one).
/// `pdfa` asks for PDF/A-2b. Typst errors come back with the file and line. Blocking and
/// CPU-heavy: call it from `spawn_blocking` in async code.
pub fn render(dir: &Path, template: Option<&Path>, pdfa: bool) -> Result<Rendered, String> {
    let ev_path = dir.join(EVIDENCE_FILE);
    let json = std::fs::read(&ev_path).map_err(|e| format!("{}: {e}", ev_path.display()))?;
    let ev: Evidence =
        serde_json::from_slice(&json).map_err(|e| format!("{EVIDENCE_FILE}: {e}"))?;
    let (source, label, folder) = match template {
        None => (
            DEFAULT_TEMPLATE.to_owned(),
            DEFAULT_TEMPLATE_NAME.to_owned(),
            None,
        ),
        Some(p) => {
            let src = read_template(p)?;
            let folder = p
                .parent()
                .map(|d| {
                    if d.as_os_str().is_empty() {
                        Path::new(".")
                    } else {
                        d
                    }
                })
                .map(Path::to_path_buf);
            (src, template_label(p), folder)
        }
    };
    let template_sha256 = hex(&Sha256::digest(source.as_bytes()));
    let job = Job {
        dir: dir.to_path_buf(),
        evidence_json: json,
        ev,
        source,
        main_name: template
            .and_then(|p| p.file_name())
            .map_or("report.typ".to_owned(), |n| {
                n.to_string_lossy().into_owned()
            }),
        label,
        folder,
        pdfa,
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("rigel-report".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            let _ = tx.send(imp::render(&job));
        })
        .map_err(|e| format!("could not start the report renderer: {e}"))?;
    rx.recv_timeout(RENDER_TIMEOUT)
        .map_err(|_| {
            format!(
                "the report did not finish within {} seconds: simplify the template",
                RENDER_TIMEOUT.as_secs()
            )
        })?
        .map(|(pdf, assets, warnings)| Rendered {
            pdf,
            template: template.map_or(DEFAULT_TEMPLATE_NAME.to_owned(), template_label),
            template_sha256,
            assets,
            warnings,
        })
}

/// One render: the evidence, the template and where its other files may come from.
#[cfg_attr(not(feature = "pdf"), allow(dead_code))]
struct Job {
    dir: PathBuf,
    evidence_json: Vec<u8>,
    ev: Evidence,
    source: String,
    main_name: String,
    label: String,
    folder: Option<PathBuf>,
    pdfa: bool,
}

/// PDF, template-folder files read, warnings.
type Output = (Vec<u8>, Vec<(String, String)>, Vec<String>);

#[cfg(not(feature = "pdf"))]
mod imp {
    use super::*;

    pub(super) fn render(_: &Job) -> Result<Output, String> {
        Err("this Rigel was built without PDF reports (cargo feature `pdf`)".to_owned())
    }
}

#[cfg(feature = "pdf")]
mod imp {
    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::{LazyLock, Mutex};

    use typst::diag::{FileError, FileResult, PackageError, Severity, SourceDiagnostic};
    use typst::foundations::{Bytes, Datetime, Dict, Duration, Smart, Str, Value};
    use typst::syntax::{FileId, RootedPath, Source, VirtualPath, VirtualRoot};
    use typst::text::{Font, FontBook};
    use typst::utils::LazyHash;
    use typst::{Library, LibraryExt, World, WorldExt};
    use typst_layout::PagedDocument;
    use typst_pdf::{PdfOptions, PdfStandard, PdfStandards, Timestamp};

    use super::*;

    /// The bundled fonts (Libertinus Serif, SIL Open Font License 1.1, `fonts/`).
    static FONT_FILES: [&[u8]; 3] = [
        include_bytes!("../fonts/LibertinusSerif-Regular.otf"),
        include_bytes!("../fonts/LibertinusSerif-Bold.otf"),
        include_bytes!("../fonts/LibertinusSerif-Italic.otf"),
    ];

    static FONTS: LazyLock<(LazyHash<FontBook>, Vec<Font>)> = LazyLock::new(|| {
        let fonts: Vec<Font> = FONT_FILES
            .iter()
            .flat_map(|b| Font::iter(Bytes::new(*b)))
            .collect();
        (LazyHash::new(FontBook::from_fonts(&fonts)), fonts)
    });

    /// The sandboxed world of one render.
    struct Sandbox<'a> {
        job: &'a Job,
        library: LazyHash<Library>,
        main: FileId,
        /// Evidence files the template may read (besides `evidence.json`).
        evidence_files: BTreeSet<String>,
        /// The run's end time.
        ended: Option<Datetime>,
        /// Template-folder files read: path -> sha256.
        read: Mutex<BTreeMap<String, String>>,
    }

    fn id(path: &str) -> Option<FileId> {
        VirtualPath::new(path)
            .ok()
            .map(|v| RootedPath::new(VirtualRoot::Project, v).intern())
    }

    /// `2026-12-10T12:34:56Z` -> datetime.
    fn parse_utc(s: &str) -> Option<Datetime> {
        let n = |r: std::ops::Range<usize>| s.get(r).and_then(|x| x.parse::<i32>().ok());
        Datetime::from_ymd_hms(
            n(0..4)?,
            u8::try_from(n(5..7)?).ok()?,
            u8::try_from(n(8..10)?).ok()?,
            u8::try_from(n(11..13)?).ok()?,
            u8::try_from(n(14..16)?).ok()?,
            u8::try_from(n(17..19)?).ok()?,
        )
    }

    /// `base/rel` when no component is a symlink, hidden or `..`, and it is a regular file of
    /// at most [`TEMPLATE_FILE_CAP`] bytes.
    fn plain_file(base: &Path, rel: &str) -> FileResult<PathBuf> {
        let mut cur = base.to_path_buf();
        for part in rel.split('/') {
            if part.is_empty() || part == "." || part == ".." || part.starts_with('.') {
                return Err(FileError::AccessDenied);
            }
            cur.push(part);
            match std::fs::symlink_metadata(&cur) {
                Ok(m) if m.file_type().is_symlink() => return Err(FileError::AccessDenied),
                Ok(_) => {}
                Err(e) => return Err(FileError::from_io(e, &cur)),
            }
        }
        let m = std::fs::metadata(&cur).map_err(|e| FileError::from_io(e, &cur))?;
        if m.is_dir() {
            return Err(FileError::IsDirectory);
        }
        if !m.is_file() || m.len() > TEMPLATE_FILE_CAP {
            return Err(FileError::AccessDenied);
        }
        Ok(cur)
    }

    impl Sandbox<'_> {
        fn bytes(&self, fid: FileId) -> FileResult<Bytes> {
            if let VirtualRoot::Package(spec) = fid.root() {
                return Err(FileError::Package(PackageError::Other(Some(
                    typst::ecow::eco_format!(
                        "Typst packages ({spec}) are not available in Rigel reports: copy the \
                         package next to the template and import it by relative path"
                    ),
                ))));
            }
            if fid == self.main {
                return Ok(Bytes::from_string(self.job.source.clone()));
            }
            let rel = fid.vpath().get_without_slash();
            if rel == EVIDENCE_FILE {
                return Ok(Bytes::new(self.job.evidence_json.clone()));
            }
            if self.evidence_files.contains(rel) {
                let p = plain_file(&self.job.dir, rel)?;
                return std::fs::read(&p)
                    .map(Bytes::new)
                    .map_err(|e| FileError::from_io(e, &p));
            }
            let Some(folder) = &self.job.folder else {
                return Err(FileError::AccessDenied);
            };
            let p = plain_file(folder, rel)?;
            let b = std::fs::read(&p).map_err(|e| FileError::from_io(e, &p))?;
            if let Ok(mut r) = self.read.lock() {
                r.insert(rel.to_owned(), hex(&Sha256::digest(&b)));
            }
            Ok(Bytes::new(b))
        }
    }

    impl World for Sandbox<'_> {
        fn library(&self) -> &LazyHash<Library> {
            &self.library
        }
        fn book(&self) -> &LazyHash<FontBook> {
            &FONTS.0
        }
        fn main(&self) -> FileId {
            self.main
        }
        fn source(&self, fid: FileId) -> FileResult<Source> {
            let b = self.bytes(fid)?;
            let text = std::str::from_utf8(&b).map_err(|_| FileError::InvalidUtf8)?;
            Ok(Source::new(fid, text.to_owned()))
        }
        fn file(&self, fid: FileId) -> FileResult<Bytes> {
            self.bytes(fid)
        }
        fn font(&self, index: usize) -> Option<Font> {
            FONTS.1.get(index).cloned()
        }
        fn today(&self, offset: Option<Duration>) -> Option<Datetime> {
            let _ = offset;
            self.ended
                .and_then(|d| Datetime::from_ymd(d.year()?, d.month()?, d.day()?))
        }
    }

    /// `file:line:column: message` for a diagnostic.
    fn describe(w: &Sandbox<'_>, d: &SourceDiagnostic) -> String {
        let kind = match d.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        let at = d.span.id().map(|fid| {
            let name = if fid == w.main {
                w.job.label.clone()
            } else {
                fid.vpath().get_without_slash().to_owned()
            };
            let pos = w
                .range(d.span)
                .and_then(|r| {
                    let s = w.source(fid).ok()?;
                    s.lines().byte_to_line_column(r.start)
                })
                .map_or(String::new(), |(l, c)| format!(":{}:{}", l + 1, c + 1));
            format!("{name}{pos}: ")
        });
        let mut out = format!("{}{kind}: {}", at.unwrap_or_default(), d.message);
        // Typst's command-line hints (`--root`, ...) do not apply to Rigel.
        for h in d.hints.iter().filter(|h| !h.v.contains("--")) {
            out.push_str(&format!(" (hint: {})", h.v));
        }
        out
    }

    pub(super) fn render(job: &Job) -> Result<Output, String> {
        let ev = &job.ev;
        let sha = hex(&Sha256::digest(&job.evidence_json));
        let (frozen, freeze_line) = ev.freeze_line();
        let mut inputs = Dict::new();
        for (k, v) in [
            ("evidence-sha256", sha.clone()),
            ("verdict", ev.verdict().to_owned()),
            ("verdict-text", ev.verdict_text()),
            ("freeze-line", freeze_line),
            ("frozen", frozen.to_string()),
            ("scope", ev.scope_text()),
            ("rigel-version", env!("CARGO_PKG_VERSION").to_owned()),
            ("template", job.label.clone()),
        ] {
            inputs.insert(Str::from(k), Value::Str(Str::from(v)));
        }
        let evidence_files = ev
            .steps
            .iter()
            .flat_map(|s| {
                s.captures
                    .iter()
                    .chain(s.manual.as_ref().and_then(|m| m.screenshot.as_ref()))
            })
            .cloned()
            .collect();
        let main = id(&format!("/{}", job.main_name))
            .ok_or_else(|| format!("{}: not a usable template name", job.main_name))?;
        let world = Sandbox {
            job,
            library: LazyHash::new(Library::builder().with_inputs(inputs).build()),
            main,
            evidence_files,
            ended: parse_utc(&ev.ended),
            read: Mutex::new(BTreeMap::new()),
        };
        let compiled = typst::compile::<PagedDocument>(&world);
        let warnings: Vec<String> = compiled
            .warnings
            .iter()
            .map(|d| describe(&world, d))
            .collect();
        let doc = compiled.output.map_err(|errs| {
            errs.iter()
                .map(|d| describe(&world, d))
                .collect::<Vec<_>>()
                .join("\n")
        })?;
        let standards = if job.pdfa {
            PdfStandards::new(&[PdfStandard::A_2b]).map_err(|e| e.message().to_string())?
        } else {
            PdfStandards::default()
        };
        let options = PdfOptions {
            ident: Smart::Custom(format!("rigel-evidence-{sha}")),
            creator: Smart::Custom(Some(format!("Rigel {} (Typst)", env!("CARGO_PKG_VERSION")))),
            timestamp: world.ended.map(Timestamp::new_utc),
            standards,
            ..PdfOptions::default()
        };
        let pdf = typst_pdf::pdf(&doc, &options).map_err(|errs| {
            errs.iter()
                .map(|d| describe(&world, d))
                .collect::<Vec<_>>()
                .join("\n")
        })?;
        let assets = world
            .read
            .lock()
            .map(|r| r.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        drop(world);
        // Typst memoizes across compilations; a long-running server must not keep it all.
        typst::comemo::evict(0);
        Ok((pdf, assets, warnings))
    }
}

#[cfg(test)]
mod tests {
    use super::template_label;
    use std::path::Path;

    #[test]
    fn labels() {
        assert_eq!(
            template_label(Path::new("/p/proj/reports/gxp.typ")),
            "reports/gxp.typ"
        );
        assert_eq!(
            template_label(Path::new("reports/sub/a.typ")),
            "reports/sub/a.typ"
        );
        assert_eq!(template_label(Path::new("/tmp/x.typ")), "x.typ");
    }
}
