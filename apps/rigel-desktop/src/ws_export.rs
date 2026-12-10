//! Export a whole workspace or a single request (ADR 0029). Collections, folders and
//! environments use the Export dialog (`panels/export`).
//!
//! - Workspace: a folder with one export per collection in the chosen format, plus
//!   `workspace.postman_dump.json`, a Postman data-dump bundle (every collection as
//!   Collection v2.1 and every environment) that the bulk import reads back.
//! - Request: Rigel `.req.toml`, a one-request Postman v2.1 collection, a cURL command
//!   or an OpenAPI document.
//!
//! Every export is made from a copy with the credentials blanked
//! (`rigel_import::export::sanitize`): usernames, passwords, tokens and keys never
//! leave the app; `{{variable}}` references are kept and a warning says what was blank.

use std::path::{Path, PathBuf};

use gpui::prelude::*;
use gpui::{AnyElement, Context, FontWeight, IntoElement, PathPromptOptions, div};
use gpui_component::layer::deferred;
use rigel_model::{Collection, Environment, Item, Request, RequestItem};

use crate::app::AppView;
use crate::exec::runtime;
use crate::panels::export::logic::{self as xl, Format, Output};
use crate::theme::{font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, icon, kbd};

/// File name of the bundle in a workspace export.
pub const DUMP_FILE: &str = "workspace.postman_dump.json";

/// Formats a workspace export offers (one file or folder per collection).
pub const WORKSPACE_FORMATS: [Format; 7] = [
    Format::Postman,
    Format::Insomnia,
    Format::Bruno,
    Format::Curl,
    Format::OpenApi,
    Format::OpenApiYaml,
    Format::Har,
];

/// Formats of a single request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReqFormat {
    /// Rigel's own `.req.toml`.
    Rigel,
    /// A Postman v2.1 collection holding this one request.
    Postman,
    /// One cURL command.
    Curl,
    /// An OpenAPI 3.1 document (YAML) with this one operation.
    OpenApi,
}

impl ReqFormat {
    /// All, in display order.
    pub const ALL: [ReqFormat; 4] = [
        ReqFormat::Rigel,
        ReqFormat::Postman,
        ReqFormat::Curl,
        ReqFormat::OpenApi,
    ];

    /// Label for the picker.
    pub fn label(self) -> &'static str {
        match self {
            ReqFormat::Rigel => "Rigel request (.req.toml)",
            ReqFormat::Postman => "Postman Collection v2.1",
            ReqFormat::Curl => "cURL command",
            ReqFormat::OpenApi => "OpenAPI 3.1 (YAML)",
        }
    }
}

/// A collection holding only `req`.
fn one_request(req: &Request) -> Collection {
    let mut c = rigel_import::empty_collection(req.name.clone());
    c.root.items = vec![Item::Request(RequestItem {
        path: String::new(),
        request: req.clone(),
    })];
    c
}

/// Serialize request `req` as `f`, credentials blanked.
pub fn export_request(req: &Request, f: ReqFormat) -> Output {
    let slug = rigel_model::fs::slugify(&req.name);
    match f {
        ReqFormat::Rigel => {
            let (clean, warnings) = rigel_import::export::sanitize::request_without_secrets(req);
            Output {
                text: toml::to_string_pretty(&clean).unwrap_or_default(),
                files: vec![],
                warnings,
                file_name: format!("{slug}.req.toml"),
            }
        }
        ReqFormat::Postman => xl::export(&one_request(req), Format::Postman),
        ReqFormat::Curl => xl::export(&one_request(req), Format::Curl),
        ReqFormat::OpenApi => xl::export(&one_request(req), Format::OpenApiYaml),
    }
}

/// The Postman data-dump bundle of `colls` (credentials blanked); environments that
/// are the same in several collections appear once.
pub fn workspace_dump(colls: &[Collection]) -> (String, Vec<String>) {
    let mut warnings = Vec::new();
    let mut collections = Vec::new();
    let mut envs: Vec<Environment> = Vec::new();
    for c in colls {
        let (clean, w) = rigel_import::export::sanitize::collection_without_secrets(c);
        warnings.extend(w.into_iter().map(|w| format!("{}: {w}", c.meta.name)));
        let text = rigel_import::export::postman_with_warnings(&clean).text;
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
            collections.push(v);
        }
        for e in clean.environments {
            if !envs.contains(&e) {
                envs.push(e);
            }
        }
    }
    let environments: Vec<serde_json::Value> = envs
        .iter()
        .filter_map(|e| {
            let t = rigel_import::export::postman_environment_with_warnings(e).text;
            serde_json::from_str(&t).ok()
        })
        .collect();
    let doc = serde_json::json!({
        "version": 1,
        "collections": collections,
        "environments": environments,
        "globals": [],
    });
    (
        serde_json::to_string_pretty(&doc).unwrap_or_default(),
        warnings,
    )
}

/// What a workspace export wrote.
#[derive(Debug, Default)]
pub struct WorkspaceExport {
    /// The export folder.
    pub dir: PathBuf,
    /// Collections exported.
    pub collections: usize,
    /// Warnings (format limits, blanked secrets), per collection.
    pub warnings: Vec<String>,
}

/// Export every collection at `roots` as `format` into the new folder `dir`, plus the
/// bundle. Blocking: run off the UI thread.
pub fn export_workspace(
    roots: &[PathBuf],
    format: Format,
    dir: &Path,
) -> Result<WorkspaceExport, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut colls = Vec::new();
    let mut out = WorkspaceExport {
        dir: dir.to_owned(),
        ..Default::default()
    };
    for root in roots {
        let c = rigel_model::fs::load_collection(root)
            .map_err(|e| format!("{}: {e}", root.display()))?;
        let o = xl::export(&c, format);
        let mut target = dir.join(&o.file_name);
        let mut n = 2;
        while target.exists() {
            target = dir.join(format!("{n}-{}", o.file_name));
            n += 1;
        }
        xl::write_output(&o, &target).map_err(|e| format!("{}: {e}", target.display()))?;
        out.warnings.extend(
            o.warnings
                .into_iter()
                .map(|w| format!("{}: {w}", c.meta.name)),
        );
        out.collections += 1;
        colls.push(c);
    }
    let (dump, w) = workspace_dump(&colls);
    std::fs::write(dir.join(DUMP_FILE), dump).map_err(|e| e.to_string())?;
    out.warnings.extend(w);
    out.warnings.dedup();
    Ok(out)
}

/// What is being exported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExportTarget {
    /// Every collection of the workspace.
    Workspace,
    /// A request of the open collection (collection-relative path).
    Request(String),
}

/// The export dialog for a workspace or a request.
pub struct ExportDialog {
    /// What is exported.
    pub target: ExportTarget,
    /// Index of the chosen format.
    pub choice: usize,
    /// Writing.
    pub busy: bool,
    /// The last error.
    pub error: Option<String>,
}

impl ExportDialog {
    fn labels(&self) -> Vec<&'static str> {
        match self.target {
            ExportTarget::Workspace => WORKSPACE_FORMATS.iter().map(|f| f.label()).collect(),
            ExportTarget::Request(_) => ReqFormat::ALL.iter().map(|f| f.label()).collect(),
        }
    }
}

impl AppView {
    /// Open the export dialog for `target`.
    pub fn open_export_dialog(&mut self, target: ExportTarget, cx: &mut Context<Self>) {
        self.wsh.export = Some(ExportDialog {
            target,
            choice: 0,
            busy: false,
            error: None,
        });
        cx.notify();
    }

    /// Close it (Esc, Cancel). Returns whether it was open.
    pub fn close_export_dialog(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.wsh.export.take().is_some();
        if open {
            cx.notify();
        }
        open
    }

    /// Pick a format (index into the dialog's list).
    pub fn export_choose(&mut self, i: usize, cx: &mut Context<Self>) {
        if let Some(d) = &mut self.wsh.export {
            d.choice = i;
            cx.notify();
        }
    }

    /// "Export…": ask where (OS dialog), then write.
    fn export_pick_dest(&mut self, cx: &mut Context<Self>) {
        let Some(d) = &self.wsh.export else { return };
        let docs = directories::UserDirs::new()
            .and_then(|d| d.document_dir().map(|p| p.to_owned()))
            .unwrap_or_else(std::env::temp_dir);
        match d.target.clone() {
            ExportTarget::Workspace => {
                let rx = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some("Export here".into()),
                });
                cx.spawn(async move |this, cx| {
                    if let Ok(Ok(Some(paths))) = rx.await
                        && let Some(p) = paths.into_iter().next()
                    {
                        this.update(cx, |this, cx| this.export_to(p, cx)).ok();
                    }
                })
                .detach();
            }
            ExportTarget::Request(_) => {
                let name = self.export_request_output().ok().map(|o| o.file_name);
                let rx = cx.prompt_for_new_path(&docs, name.as_deref());
                cx.spawn(async move |this, cx| {
                    if let Ok(Ok(Some(p))) = rx.await {
                        this.update(cx, |this, cx| this.export_to(p, cx)).ok();
                    }
                })
                .detach();
            }
        }
    }

    /// The chosen request export (read from its saved file).
    fn export_request_output(&self) -> Result<Output, String> {
        let Some(ExportDialog {
            target: ExportTarget::Request(path),
            choice,
            ..
        }) = &self.wsh.export
        else {
            return Err("nothing to export".into());
        };
        let root = self.root().ok_or("no project is open")?;
        let req = rigel_workspace::load_request(&root.join(path)).map_err(|e| e.to_string())?;
        let f = ReqFormat::ALL
            .get(*choice)
            .copied()
            .unwrap_or(ReqFormat::Rigel);
        Ok(export_request(&req, f))
    }

    /// Write the export: a workspace into a new folder inside `dest`, a request to
    /// the file `dest`. (What the OS dialog's answer does; QA calls it directly.)
    pub fn export_to(&mut self, dest: PathBuf, cx: &mut Context<Self>) {
        let Some(d) = &mut self.wsh.export else {
            return;
        };
        d.busy = true;
        d.error = None;
        let target = d.target.clone();
        let choice = d.choice;
        let job = match target {
            ExportTarget::Workspace => {
                let roots: Vec<PathBuf> = self
                    .wsh
                    .view
                    .as_ref()
                    .map(|v| v.members.iter().map(|m| m.root.clone()).collect())
                    .unwrap_or_default();
                let name = self
                    .wsh
                    .view
                    .as_ref()
                    .map(|v| v.name())
                    .unwrap_or_else(|| "workspace".into());
                let format = WORKSPACE_FORMATS
                    .get(choice)
                    .copied()
                    .unwrap_or(Format::Postman);
                runtime().spawn_blocking(move || {
                    let dir =
                        rigel_import::postman_bulk::unique_dir(&dest, &format!("{name} export"));
                    export_workspace(&roots, format, &dir).map(|r| {
                        (
                            format!(
                                "Exported {} folders to {} (secrets left blank)",
                                r.collections,
                                r.dir.display()
                            ),
                            r.warnings.len(),
                        )
                    })
                })
            }
            ExportTarget::Request(_) => {
                let out = self.export_request_output();
                runtime().spawn_blocking(move || {
                    let out = out?;
                    xl::write_output(&out, &dest).map_err(|e| e.to_string())?;
                    Ok((
                        format!(
                            "Exported the request to {}{}",
                            dest.display(),
                            if out.warnings.is_empty() {
                                ""
                            } else {
                                " (secrets left blank)"
                            }
                        ),
                        out.warnings.len(),
                    ))
                })
            }
        };
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string()).and_then(|r| r);
            this.update(cx, |this, cx| {
                match res {
                    Ok((msg, _)) => {
                        this.wsh.export = None;
                        this.toast(msg, cx);
                    }
                    Err(e) => {
                        if let Some(d) = &mut this.wsh.export {
                            d.busy = false;
                            d.error = Some(e);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// The dialog, as an overlay (`None` when closed).
    pub fn render_export_dialog(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = pal(cx);
        let d = self.wsh.export.as_ref()?;
        let title = match &d.target {
            ExportTarget::Workspace => format!(
                "Export project {}",
                self.wsh.view.as_ref().map(|v| v.name()).unwrap_or_default()
            ),
            ExportTarget::Request(path) => format!(
                "Export request {}",
                path.rsplit('/')
                    .next()
                    .unwrap_or(path)
                    .trim_end_matches(".req.toml")
            ),
        };
        let note = match &d.target {
            ExportTarget::Workspace => format!(
                "One export per folder ({}) plus {DUMP_FILE}, a Postman data dump that \
                 Import reads back. Passwords, tokens, keys and usernames are left blank; \
                 {{{{variables}}}} are kept.",
                self.wsh.view.as_ref().map_or(0, |v| v.members.len())
            ),
            ExportTarget::Request(_) => "The saved request. Passwords, tokens, keys and \
                usernames are left blank; {{variables}} are kept."
                .to_owned(),
        };
        let choice = d.choice;
        let rows = d.labels().into_iter().enumerate().map(|(i, l)| {
            let on = i == choice;
            crate::qa::idiv(("wx-format", i))
                .flex()
                .items_center()
                .gap(s(8.))
                .h(s(30.))
                .px(s(10.))
                .rounded(s(radius::M))
                .border_1()
                .cursor_pointer()
                .map(|e| {
                    if on {
                        e.border_color(p.c(p.accent))
                            .bg(p.c(p.accent).opacity(0.08))
                    } else {
                        e.border_color(p.c(p.border))
                            .hover(move |h| h.bg(p.c(p.raised)))
                    }
                })
                .text_size(s(font::M))
                .text_color(p.c(p.text))
                .on_click(cx.listener(move |this, _, _, cx| this.export_choose(i, cx)))
                .child(icon(
                    if on { "circle-check" } else { "circle-dot" },
                    13.0,
                    if on { p.c(p.accent) } else { p.c(p.faint) },
                ))
                .child(l)
        });
        let card = crate::qa::idiv("wx-dialog")
            .flex()
            .flex_col()
            .gap(s(10.))
            .w(s(460.))
            .max_w_full()
            .p(s(18.))
            .rounded(s(radius::L))
            .bg(p.c(p.panel))
            .border_1()
            .border_color(p.c(p.border))
            .shadow_lg()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(10.))
                    .child(icon("upload", 18.0, p.c(p.accent)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(s(font::L))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.c(p.text))
                            .child(title),
                    ),
            )
            .child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(note),
            )
            .child(div().flex().flex_col().gap(s(4.)).children(rows))
            .children(d.error.clone().map(|e| {
                crate::qa::idiv("wx-error")
                    .text_size(s(font::S))
                    .text_color(p.c(p.err))
                    .child(e)
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(s(8.))
                    .pt(s(4.))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .gap(s(6.))
                            .text_size(s(font::XS))
                            .text_color(p.c(p.faint))
                            .child(kbd("Esc", p))
                            .child("cancels"),
                    )
                    .child(
                        button(
                            "wx-cancel",
                            "Cancel",
                            None,
                            BtnKind::Secondary,
                            BtnSize::Md,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.close_export_dialog(cx);
                        })),
                    )
                    .child(
                        button(
                            "wx-export",
                            "Export…",
                            Some("upload"),
                            BtnKind::Primary,
                            BtnSize::Md,
                            d.busy,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.export_pick_dest(cx))),
                    ),
            );
        Some(
            deferred(
                crate::qa::idiv("wx-overlay")
                    .absolute()
                    .size_full()
                    .top_0()
                    .left_0()
                    .occlude()
                    .bg(gpui::black().opacity(0.35))
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(s(16.))
                    .child(card),
            )
            .with_priority(56)
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::{Auth, KeyValue, Variable};

    const SEEDS: [&str; 5] = [
        "s3cr3t-pass",
        "alice-the-user",
        "tok-abcdef",
        "cookie-session-9",
        "env-secret-777",
    ];

    fn seeded(name: &str) -> Collection {
        let mut c = rigel_import::empty_collection(name);
        c.meta.auth = Auth::Basic {
            username: "alice-the-user".into(),
            password: "s3cr3t-pass".into(),
        };
        let mut r = Request::new("Get one", "GET", "{{base}}/one?token=tok-abcdef");
        r.auth = Auth::Bearer {
            token: "tok-abcdef".into(),
        };
        r.headers = vec![
            KeyValue::new("Cookie", "cookie-session-9"),
            KeyValue::new("X-Trace", "{{trace}}"),
        ];
        let r2 = Request::new("Create", "POST", "{{base}}/two");
        c.root.items = [r, r2]
            .into_iter()
            .map(|request| {
                Item::Request(RequestItem {
                    path: String::new(),
                    request,
                })
            })
            .collect();
        c.environments.push(Environment {
            name: "Dev".into(),
            color: None,
            variables: vec![
                Variable {
                    key: "password".into(),
                    value: "env-secret-777".into(),
                    ..Default::default()
                },
                Variable {
                    key: "base".into(),
                    value: "https://dev.test".into(),
                    ..Default::default()
                },
            ],
            hosts: Default::default(),
        });
        c
    }

    /// Every file under `dir`, read.
    fn all_text(dir: &Path) -> String {
        let mut out = String::new();
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                out.push_str(&all_text(&p));
            } else {
                out.push_str(&std::fs::read_to_string(&p).unwrap_or_default());
            }
        }
        out
    }

    fn requests(c: &Collection) -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = c
            .flatten()
            .into_iter()
            .map(|(_, r)| (r.request.method.clone(), r.request.name.clone()))
            .collect();
        v.sort();
        v
    }

    fn write_coll(dir: &Path, c: &Collection) -> PathBuf {
        let root = dir.join(rigel_model::fs::slugify(&c.meta.name));
        std::fs::create_dir_all(&root).unwrap();
        // Each collection its own project, holding its environments (ADR 0030).
        rigel_model::project::save_collection_in_project(&root, c).unwrap();
        root
    }

    /// Every workspace format writes one export per collection plus the bundle; none
    /// holds a seeded credential; the bundle imports back (bulk import) to the same
    /// requests and the Postman exports import back one by one.
    #[test]
    fn workspace_export_round_trips_without_secrets() {
        let t = tempfile::tempdir().unwrap();
        let a = seeded("Alpha");
        let b = seeded("Beta");
        let roots = vec![write_coll(t.path(), &a), write_coll(t.path(), &b)];
        // What was saved, as the importer will see it (saving sorts nothing away).
        let saved: Vec<Collection> = roots
            .iter()
            .map(|r| rigel_model::fs::load_collection(r).unwrap())
            .collect();
        for (i, f) in WORKSPACE_FORMATS.iter().enumerate() {
            let dir = t.path().join(format!("out-{i}"));
            let r = export_workspace(&roots, *f, &dir).unwrap();
            assert_eq!(r.collections, 2);
            let text = all_text(&dir);
            for s in SEEDS {
                assert!(!text.contains(s), "{f:?} export holds {s}");
            }
            assert!(text.contains("{{base}}"), "{f:?}: references are kept");
            assert!(dir.join(DUMP_FILE).is_file());
        }
        // The bundle reads back through the bulk import.
        let dump = t.path().join("out-0").join(DUMP_FILE);
        assert!(rigel_import::postman_bulk::is_bulk_path(&dump));
        let plan =
            rigel_import::postman_bulk::plan(rigel_import::postman_bulk::load(&[dump]).unwrap());
        assert_eq!(plan.collections.len(), 2);
        for (got, want) in plan.collections.iter().zip(&saved) {
            assert_eq!(requests(&got.collection), requests(want));
            assert_eq!(got.environments, ["Dev"]);
        }
        // Each Postman export imports back on its own.
        for c in &saved {
            let file = t
                .path()
                .join("out-0")
                .join(xl::file_name(&c.meta.name, Format::Postman));
            let back = rigel_import::import(&std::fs::read_to_string(file).unwrap(), None)
                .unwrap()
                .collection;
            assert_eq!(requests(&back), requests(c));
        }
    }

    /// Each request format: no seeded credential, and it imports back to the request.
    #[test]
    fn request_export_round_trips_without_secrets() {
        let c = seeded("Alpha");
        let req = &c.flatten()[0].1.request;
        for f in ReqFormat::ALL {
            let o = export_request(req, f);
            for s in SEEDS {
                assert!(!o.text.contains(s), "{f:?} holds {s}: {}", o.text);
            }
            let back: Request = match f {
                ReqFormat::Rigel => toml::from_str(&o.text).unwrap(),
                _ => {
                    let imp = rigel_import::import(&o.text, None).unwrap();
                    imp.collection.flatten()[0].1.request.clone()
                }
            };
            assert_eq!(back.method, "GET", "{f:?}");
            if f != ReqFormat::OpenApi {
                assert!(back.url.contains("/one"), "{f:?}: {}", back.url);
            }
            if f == ReqFormat::Rigel {
                assert!(!o.warnings.is_empty(), "the blanked secrets are reported");
            }
        }
    }

    /// Collection, folder and environment exports (the Export dialog) never hold a
    /// credential either.
    #[test]
    fn dialog_exports_have_no_secrets() {
        let c = seeded("Alpha");
        for f in Format::ALL {
            let o = xl::export(&c, f);
            let text = format!("{}{:?}", o.text, o.files);
            for s in SEEDS {
                assert!(!text.contains(s), "{f:?} holds {s}");
            }
        }
    }
}
