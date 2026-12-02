//! Body panel (read-only summary for now). The editor, type switcher and
//! file pickers land here later; the pickers live in `widgets::file_pick`.

use std::path::{Path, PathBuf};

use gpui::prelude::*;
use gpui::{AnyView, App, Context, Entity, IntoElement, Subscription, Window, div};
use rigel_model::Body;

use super::{PanelCtx, PanelDef};
use crate::model::{Draft, human_size};
use crate::theme::{font, pal, s};
use crate::ui::{empty_state, label};
use crate::widgets::file_pick::file_size_label;

/// Registration entry for this panel.
pub const DEF: PanelDef = PanelDef {
    id: "body",
    title: "Body",
    badge: |r| (!r.body.is_none()).then(|| "•".to_owned()),
    build,
};

fn build(ctx: &PanelCtx, _: &mut Window, cx: &mut App) -> AnyView {
    let draft = ctx.draft.clone();
    let root = ctx.root.clone();
    cx.new(|cx| BodyPanel::new(draft, root, cx)).into()
}

/// Read-only body summary.
pub struct BodyPanel {
    draft: Entity<Draft>,
    root: Option<PathBuf>,
    _sub: Subscription,
}

impl BodyPanel {
    fn new(draft: Entity<Draft>, root: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        let sub = cx.observe(&draft, |_, _, cx| cx.notify());
        Self {
            draft,
            root,
            _sub: sub,
        }
    }
}

/// One-line description of a body, e.g.
/// `form-data · 3 fields · 1 file: avatar.png (24 KB)`.
pub fn summarize(body: &Body, root: Option<&Path>) -> String {
    let file_label = |p: &str| {
        let name = p.rsplit(['/', '\\']).next().unwrap_or(p);
        match file_size_label(root, p) {
            Some(sz) => format!("{name} ({sz})"),
            None => format!("{name} (missing)"),
        }
    };
    match body {
        Body::None => "No body".to_owned(),
        Body::Raw { text, content_type } => format!(
            "raw · {}{}",
            human_size(text.len() as u64),
            content_type
                .as_ref()
                .map(|c| format!(" · {c}"))
                .unwrap_or_default()
        ),
        Body::Json { text } => format!(
            "json · {} lines · {}",
            text.lines().count(),
            human_size(text.len() as u64)
        ),
        Body::FormUrlencoded { fields } => {
            format!("x-www-form-urlencoded · {} fields", fields.len())
        }
        Body::Multipart { parts } => {
            let files: Vec<&str> = parts.iter().filter_map(|p| p.file.as_deref()).collect();
            let fields = parts.len() - files.len();
            let mut s = format!(
                "form-data · {fields} field{}",
                if fields == 1 { "" } else { "s" }
            );
            if !files.is_empty() {
                s += &format!(
                    " · {} file{}: {}",
                    files.len(),
                    if files.len() == 1 { "" } else { "s" },
                    files
                        .iter()
                        .map(|f| file_label(f))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            s
        }
        Body::Graphql { query, .. } => format!("graphql · {} lines", query.lines().count()),
        Body::Binary { path } => format!("binary · file: {}", file_label(path)),
    }
}

impl Render for BodyPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let body = self.draft.read(cx).request.body.clone();
        if body.is_none() {
            return div().flex().size_full().child(empty_state(
                "No body",
                "This request sends no body. Body editing arrives with the Body panel.",
                p,
            ));
        }
        let outside = match &body {
            Body::Multipart { parts } => parts
                .iter()
                .filter_map(|x| x.file.as_deref())
                .any(|f| Path::new(f).is_absolute()),
            Body::Binary { path } => Path::new(path).is_absolute(),
            _ => false,
        };
        div()
            .flex()
            .flex_col()
            .gap(s(8.))
            .p(s(16.))
            .child(label("Body", p))
            .child(
                div()
                    .font_family(font::MONO)
                    .text_size(s(font::M))
                    .text_color(p.c(p.text))
                    .child(summarize(&body, self.root.as_deref())),
            )
            .when(outside, |d| {
                d.child(div().text_size(s(font::S)).text_color(p.c(p.warn)).child(
                    "References a file by absolute path: sending needs the outside-files opt-in. Copying it into the collection keeps the request portable.",
                ))
            })
            .child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child("Read-only summary. The body editor is not built yet."),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::MultipartPart;

    #[test]
    fn multipart_summary_with_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("avatar.png"), vec![0u8; 24 * 1024]).unwrap();
        let part = |k: &str, f: Option<&str>| MultipartPart {
            key: k.into(),
            value: String::new(),
            file: f.map(str::to_owned),
            enabled: true,
        };
        let b = Body::Multipart {
            parts: vec![
                part("a", None),
                part("b", None),
                part("avatar", Some("avatar.png")),
            ],
        };
        assert_eq!(
            summarize(&b, Some(dir.path())),
            "form-data · 2 fields · 1 file: avatar.png (24.0 KB)"
        );
        assert_eq!(summarize(&Body::None, None), "No body");
        assert!(
            summarize(
                &Body::Binary {
                    path: "x.bin".into()
                },
                Some(dir.path())
            )
            .contains("missing")
        );
    }
}
