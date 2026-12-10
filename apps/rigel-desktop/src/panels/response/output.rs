//! Output tab: every `print()` / `console.log` line of this send's scripts,
//! grouped by script (collection, folders, request; pre-request, then tests),
//! with script errors and their tracebacks in place. The global Console still
//! gets everything; this is the per-response view.

use gpui::prelude::*;
use gpui::{AnyElement, FontWeight, IntoElement, SharedString, div};
use rigel_script::ConsoleLine;

use crate::theme::{Palette, font, s};

/// Lines rendered at most (Copy still copies all).
const MAX_SHOWN: usize = 2_000;

/// One line of a group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutLine {
    /// `log`, `info`, `warn`, `error`, `debug`.
    pub level: String,
    /// The text (an error may span lines: its traceback).
    pub message: String,
}

/// The lines one script printed, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// "Service folder · Pre-request", "Folder Users · Tests", "Request · Tests", "Rigel".
    pub title: String,
    /// Its lines.
    pub lines: Vec<OutLine>,
}

/// Script and message of an engine error such as
/// `pre-request script (folder "Users"): NameError ...` or `test script: ...`:
/// the error belongs to that script's group.
fn split_script_error(msg: &str) -> Option<(String, &str)> {
    let (phase, rest) = if let Some(r) = msg.strip_prefix("pre-request script") {
        ("pre-request", r)
    } else {
        ("tests", msg.strip_prefix("test script")?)
    };
    if let Some(r) = rest.strip_prefix(": ") {
        return Some((format!("request {phase}"), r));
    }
    let r = rest.strip_prefix(" (")?;
    let (owner, text) = r.split_once("): ")?;
    Some((format!("{owner} {phase}"), text))
}

/// A readable group title for an engine source (`folder "Users" tests`).
fn title_of(source: Option<&str>) -> String {
    let Some(src) = source else {
        return "Rigel".to_owned();
    };
    let (owner, phase) = match src.rsplit_once(' ') {
        Some((o, "tests")) => (o, "Tests"),
        Some((o, "pre-request")) => (o, "Pre-request"),
        _ => (src, ""),
    };
    let owner = if owner == "collection" {
        "Service folder".to_owned()
    } else if owner == "request" {
        "Request".to_owned()
    } else if let Some(name) = owner.strip_prefix("folder ") {
        format!("Folder {}", name.trim_matches('"'))
    } else {
        owner.to_owned()
    };
    if phase.is_empty() {
        owner
    } else {
        format!("{owner} · {phase}")
    }
}

/// Group console lines by the script that printed them, keeping run order.
pub fn groups(lines: &[ConsoleLine]) -> Vec<Group> {
    let mut out: Vec<(Option<String>, Group)> = Vec::new();
    for l in lines {
        let (source, message) = match (&l.source, l.level.as_str()) {
            (Some(src), _) => (Some(src.clone()), l.message.as_str()),
            (None, "error") => match split_script_error(&l.message) {
                Some((src, msg)) => (Some(src), msg),
                None => (None, l.message.as_str()),
            },
            (None, _) => (None, l.message.as_str()),
        };
        let line = OutLine {
            level: l.level.clone(),
            message: message.to_owned(),
        };
        match out.last_mut() {
            Some((key, g)) if *key == source => g.lines.push(line),
            _ => {
                let title = title_of(source.as_deref());
                out.push((
                    source,
                    Group {
                        title,
                        lines: vec![line],
                    },
                ));
            }
        }
    }
    out.into_iter().map(|(_, g)| g).collect()
}

/// Number of lines (the tab's badge).
pub fn count(lines: &[ConsoleLine]) -> usize {
    lines.len()
}

/// Plain text of every group (Copy).
pub fn copy_text(groups: &[Group]) -> String {
    let mut s = String::new();
    for g in groups {
        if !s.is_empty() {
            s.push('\n');
        }
        s.push_str("# ");
        s.push_str(&g.title);
        s.push('\n');
        for l in &g.lines {
            if l.level != "log" {
                s.push('[');
                s.push_str(&l.level);
                s.push_str("] ");
            }
            s.push_str(&l.message);
            s.push('\n');
        }
    }
    s
}

/// The groups as a scrolling list; `copy` is the Copy button.
pub fn view(groups: &[Group], copy: AnyElement, p: Palette) -> AnyElement {
    if groups.is_empty() {
        return crate::ui::empty_state(
            "No script output",
            "print() and console.log lines of this send's scripts show here.",
            p,
        )
        .child(copy)
        .into_any_element();
    }
    let total: usize = groups.iter().map(|g| g.lines.len()).sum();
    let mut shown = 0usize;
    let mut list = crate::qa::idiv("resp-output")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .py(s(6.));
    for (gi, g) in groups.iter().enumerate() {
        if shown >= MAX_SHOWN {
            break;
        }
        list = list.child(
            div()
                .flex()
                .items_center()
                .gap(s(8.))
                .px(s(16.))
                .pt(s(if gi == 0 { 4. } else { 12. }))
                .pb(s(4.))
                .text_size(s(font::S))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.c(p.muted))
                .child(g.title.clone())
                .child(
                    div()
                        .text_color(p.c(p.faint))
                        .font_weight(FontWeight::NORMAL)
                        .child(format!("{}", g.lines.len())),
                ),
        );
        for (li, l) in g.lines.iter().enumerate() {
            if shown >= MAX_SHOWN {
                break;
            }
            shown += 1;
            let color = match l.level.as_str() {
                "error" => p.err,
                "warn" => p.warn,
                "info" | "debug" => p.muted,
                _ => p.text,
            };
            let mut text = div().flex().flex_col().flex_1().min_w_0();
            for part in l.message.split('\n') {
                text = text.child(SharedString::from(part.to_owned()));
            }
            list = list.child(
                crate::qa::idiv(("out-line", gi * 100_000 + li))
                    .flex()
                    .items_start()
                    .gap(s(8.))
                    .px(s(16.))
                    .py(s(2.))
                    .font_family(font::MONO)
                    .text_size(s(font::S + 0.5))
                    .text_color(p.c(color))
                    .when(l.level == "error", |d| d.bg(p.c(p.err).opacity(0.08)))
                    .child(div().w(s(44.)).flex_none().text_color(p.c(p.faint)).child(
                        if l.level == "log" {
                            String::new()
                        } else {
                            l.level.clone()
                        },
                    ))
                    .child(text),
            );
        }
    }
    if total > shown {
        list = list.child(
            div()
                .px(s(16.))
                .py(s(6.))
                .text_size(s(font::S))
                .text_color(p.c(p.faint))
                .child(format!(
                    "{} more lines: Copy takes them all.",
                    total - shown
                )),
        );
    }
    div()
        .flex()
        .flex_col()
        .size_full()
        .child(
            div()
                .flex()
                .items_center()
                .flex_none()
                .px(s(12.))
                .py(s(4.))
                .gap(s(8.))
                .border_b_1()
                .border_color(p.c(p.border))
                .child(
                    div()
                        .flex_1()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(format!(
                            "{total} line{} from {} script{}",
                            if total == 1 { "" } else { "s" },
                            groups.len(),
                            if groups.len() == 1 { "" } else { "s" }
                        )),
                )
                .child(copy),
        )
        .child(list)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(level: &str, msg: &str, src: Option<&str>) -> ConsoleLine {
        ConsoleLine {
            level: level.into(),
            message: msg.into(),
            source: src.map(str::to_owned),
        }
    }

    #[test]
    fn prints_are_grouped_by_script_in_run_order() {
        let lines = [
            line("log", "coll", Some("collection pre-request")),
            line("log", "users 1", Some("folder \"Users\" pre-request")),
            line("log", "users 2", Some("folder \"Users\" pre-request")),
            line("log", "token=abc", Some("request pre-request")),
            line("warn", "slow", Some("request tests")),
            line(
                "error",
                "test script: KeyError: 'id' (line 2)\nTraceback (most recent call last):\n  File \"<script>\", line 2, in <module>",
                None,
            ),
        ];
        let g = groups(&lines);
        let titles: Vec<&str> = g.iter().map(|g| g.title.as_str()).collect();
        assert_eq!(
            titles,
            [
                "Service folder · Pre-request",
                "Folder Users · Pre-request",
                "Request · Pre-request",
                "Request · Tests"
            ]
        );
        assert_eq!(g[1].lines.len(), 2);
        // The test script's error joins its group, traceback and all.
        let last = &g[3].lines[1];
        assert_eq!(last.level, "error");
        assert!(last.message.starts_with("KeyError: 'id'"));
        assert!(last.message.contains("Traceback"));
        let text = copy_text(&g);
        assert!(text.contains("# Folder Users · Pre-request\nusers 1\nusers 2\n"));
        assert!(text.contains("[warn] slow"));
        assert_eq!(count(&lines), 6);
    }

    #[test]
    fn folder_script_errors_find_their_group() {
        let lines = [line(
            "error",
            "pre-request script (folder \"Auth\"): NameError: x",
            None,
        )];
        let g = groups(&lines);
        assert_eq!(g[0].title, "Folder Auth · Pre-request");
        assert_eq!(g[0].lines[0].message, "NameError: x");
        // Lines Rigel adds itself (extraction warnings) have their own group.
        let g = groups(&[line("warn", "extract id: no match", None)]);
        assert_eq!(g[0].title, "Rigel");
    }
}
