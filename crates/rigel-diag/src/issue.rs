//! Prefilled GitHub issue links and the markdown "Copy report" text.
//!
//! The link opens the repository's issue form (`.github/ISSUE_TEMPLATE/*.yml`)
//! with its fields filled from query parameters named by the fields' `id`s.
//! Opening the link sends nothing: the user reviews and submits on GitHub.

use crate::Diagnostics;

/// The one repository problem reports go to.
pub const REPO_URL: &str = "https://github.com/manish59/rigel";
/// Longest URL we hand to the browser; longer bodies go to the clipboard.
pub const MAX_URL: usize = 7_500;
/// Diagnostics field text when the diagnostics went to the clipboard.
pub const CLIPBOARD_NOTE: &str = "Diagnostics were copied to your clipboard — paste them here.";
/// Diagnostics field text when even the description did not fit.
pub const CLIPBOARD_FULL_NOTE: &str =
    "The full report was copied to your clipboard — paste it here.";
const TRUNCATED: &str = "\n\n(Truncated — the full report is on your clipboard.)";

/// The repository URL. Debug and test builds may point at a fork with
/// `RIGEL_ISSUE_REPO=https://github.com/<owner>/<repo>`; release builds never do.
pub fn repo_url() -> String {
    if cfg!(debug_assertions)
        && let Ok(v) = std::env::var("RIGEL_ISSUE_REPO")
        && v.starts_with("https://")
    {
        return v.trim_end_matches('/').to_owned();
    }
    REPO_URL.to_owned()
}

/// Which issue form to open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kind {
    /// `bug_report.yml`.
    #[default]
    Bug,
    /// `feature_request.yml`.
    Feature,
}

impl Kind {
    /// Issue form file.
    pub fn template(self) -> &'static str {
        match self {
            Kind::Bug => "bug_report.yml",
            Kind::Feature => "feature_request.yml",
        }
    }

    /// Label added to the issue.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Bug => "bug",
            Kind::Feature => "enhancement",
        }
    }

    /// Form field ids for "what happened" and "steps" (bug) or "problem" and "proposal".
    fn fields(self) -> (&'static str, &'static str) {
        match self {
            Kind::Bug => ("description", "steps"),
            Kind::Feature => ("problem", "proposal"),
        }
    }

    /// Section headings in the markdown report.
    pub fn headings(self) -> (&'static str, &'static str) {
        match self {
            Kind::Bug => ("What happened?", "Steps to reproduce"),
            Kind::Feature => ("Problem", "Proposed solution"),
        }
    }
}

/// What the user wrote, plus the (already scrubbed) diagnostics they chose to include.
#[derive(Debug, Clone, Default)]
pub struct Draft {
    /// Bug or feature.
    pub kind: Kind,
    /// Issue title.
    pub title: String,
    /// "What happened?" (bug) or "Problem" (feature).
    pub what: String,
    /// "Steps to reproduce" (bug) or "Proposed solution" (feature).
    pub steps: String,
    /// `Component` dropdown value (`Desktop app`, `CLI`).
    pub component: Option<String>,
    /// Included diagnostics; `None` when the user unticked them.
    pub diagnostics: Option<Diagnostics>,
}

impl Draft {
    /// Mask secrets, URLs and the home path in what the user typed.
    pub fn scrub_with(&mut self, s: &crate::Scrubber) {
        self.title = s.scrub(&self.title);
        self.what = s.scrub(&self.what);
        self.steps = s.scrub(&self.steps);
    }

    /// The report as markdown (for "Copy report").
    pub fn markdown(&self) -> String {
        let (h1, h2) = self.kind.headings();
        let mut s = String::new();
        if !self.title.trim().is_empty() {
            s.push_str(&format!("# {}\n\n", self.title.trim()));
        }
        s.push_str(&format!("## {h1}\n\n{}\n", or_none(&self.what)));
        if !self.steps.trim().is_empty() {
            s.push_str(&format!("\n## {h2}\n\n{}\n", self.steps.trim()));
        }
        if let Some(d) = &self.diagnostics {
            s.push_str(&format!(
                "\n## Diagnostics\n\n```text\n{}```\n",
                d.to_text()
            ));
        }
        s
    }
}

fn or_none(s: &str) -> &str {
    let t = s.trim();
    if t.is_empty() { "_No description._" } else { t }
}

/// A link to open plus what (if anything) must go on the clipboard first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Link {
    /// The `issues/new?...` URL.
    pub url: String,
    /// Text to copy before opening the URL (diagnostics or the full report).
    pub clipboard: Option<String>,
    /// The description had to be shortened to fit.
    pub truncated: bool,
}

fn build_url(base: &str, d: &Draft, what: &str, steps: &str, diag: Option<&str>) -> String {
    let (f_what, f_steps) = d.kind.fields();
    let mut q = url::form_urlencoded::Serializer::new(String::new());
    q.append_pair("template", d.kind.template());
    q.append_pair("labels", d.kind.label());
    if !d.title.trim().is_empty() {
        q.append_pair("title", d.title.trim());
    }
    if !what.trim().is_empty() {
        q.append_pair(f_what, what.trim());
    }
    if !steps.trim().is_empty() {
        q.append_pair(f_steps, steps.trim());
    }
    if let (Kind::Bug, Some(c)) = (d.kind, &d.component) {
        q.append_pair("component", c);
    }
    if let Some(dg) = &d.diagnostics {
        if d.kind == Kind::Bug {
            q.append_pair("version", &dg.version_line());
            q.append_pair("os", &dg.os_line());
        }
        if let Some(text) = diag {
            q.append_pair("diagnostics", text);
        }
    }
    format!("{base}/issues/new?{}", q.finish())
}

fn cut(s: &str, chars: usize) -> String {
    s.chars().take(chars).collect()
}

/// The issue link for `d`, at most [`MAX_URL`] long.
pub fn link(d: &Draft) -> Link {
    link_with(d, &repo_url(), MAX_URL)
}

/// The issue link for `d` against `base`, at most `limit` characters long.
///
/// When the diagnostics make the URL too long they go to the clipboard and the
/// form gets [`CLIPBOARD_NOTE`]. When the description alone is still too long it
/// is shortened and the whole markdown report goes to the clipboard.
pub fn link_with(d: &Draft, base: &str, limit: usize) -> Link {
    let diag_text = d.diagnostics.as_ref().map(Diagnostics::to_text);
    let url = build_url(base, d, &d.what, &d.steps, diag_text.as_deref());
    if url.len() <= limit {
        return Link {
            url,
            clipboard: None,
            truncated: false,
        };
    }
    if let Some(text) = diag_text {
        let url = build_url(base, d, &d.what, &d.steps, Some(CLIPBOARD_NOTE));
        if url.len() <= limit {
            return Link {
                url,
                clipboard: Some(text),
                truncated: false,
            };
        }
    }
    // Even the description is too long: shorten it, put everything on the clipboard.
    let note = d.diagnostics.as_ref().map(|_| CLIPBOARD_FULL_NOTE);
    let (mut w, mut st) = (d.what.chars().count(), d.steps.chars().count());
    loop {
        let what = format!("{}{TRUNCATED}", cut(&d.what, w));
        let steps = cut(&d.steps, st);
        let url = build_url(base, d, &what, &steps, note);
        if url.len() <= limit || (w == 0 && st == 0) {
            return Link {
                url,
                clipboard: Some(d.markdown()),
                truncated: true,
            };
        }
        w = w * 3 / 4;
        st = st * 3 / 4;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diag() -> Diagnostics {
        Diagnostics {
            app: "rigel-desktop".into(),
            version: "0.1.0".into(),
            commit: "abc1234".into(),
            os: "macOS 15.2".into(),
            arch: "aarch64".into(),
            install: "app bundle".into(),
            ..Default::default()
        }
    }

    fn query(url: &str) -> Vec<(String, String)> {
        let u = url::Url::parse(url).unwrap();
        u.query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }

    fn get<'a>(q: &'a [(String, String)], k: &str) -> Option<&'a str> {
        q.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
    }

    #[test]
    fn bug_link_prefills_the_form_fields_by_id() {
        let d = Draft {
            kind: Kind::Bug,
            title: "Send hangs & spins".into(),
            what: "It hangs.\nForever?".into(),
            steps: "1. Send".into(),
            component: Some("Desktop app".into()),
            diagnostics: Some(diag()),
        };
        let l = link_with(&d, REPO_URL, MAX_URL);
        assert!(
            l.url
                .starts_with("https://github.com/manish59/rigel/issues/new?")
        );
        assert_eq!(l.clipboard, None);
        let q = query(&l.url);
        assert_eq!(get(&q, "template"), Some("bug_report.yml"));
        assert_eq!(get(&q, "labels"), Some("bug"));
        assert_eq!(get(&q, "title"), Some("Send hangs & spins"));
        assert_eq!(get(&q, "description"), Some("It hangs.\nForever?"));
        assert_eq!(get(&q, "steps"), Some("1. Send"));
        assert_eq!(get(&q, "component"), Some("Desktop app"));
        assert_eq!(get(&q, "version"), Some("0.1.0 (abc1234)"));
        assert_eq!(get(&q, "os"), Some("macOS 15.2 (aarch64)"));
        assert!(
            get(&q, "diagnostics")
                .unwrap()
                .contains("Install: app bundle")
        );
    }

    #[test]
    fn without_diagnostics_nothing_about_the_system_is_sent() {
        let d = Draft {
            title: "t".into(),
            what: "w".into(),
            ..Default::default()
        };
        let q = query(&link_with(&d, REPO_URL, MAX_URL).url);
        for k in ["version", "os", "diagnostics", "steps"] {
            assert_eq!(get(&q, k), None, "{k}");
        }
    }

    #[test]
    fn feature_link_uses_the_feature_form() {
        let d = Draft {
            kind: Kind::Feature,
            title: "Dark mode".into(),
            what: "Too bright".into(),
            steps: "A toggle".into(),
            component: Some("Desktop app".into()),
            diagnostics: Some(diag()),
        };
        let q = query(&link_with(&d, REPO_URL, MAX_URL).url);
        assert_eq!(get(&q, "template"), Some("feature_request.yml"));
        assert_eq!(get(&q, "labels"), Some("enhancement"));
        assert_eq!(get(&q, "problem"), Some("Too bright"));
        assert_eq!(get(&q, "proposal"), Some("A toggle"));
        assert_eq!(get(&q, "component"), None);
        assert_eq!(get(&q, "version"), None);
        assert!(get(&q, "diagnostics").is_some());
    }

    #[test]
    fn long_diagnostics_go_to_the_clipboard() {
        let mut dg = diag();
        dg.log_tail = (0..400)
            .map(|i| format!("2026 WARN line {i} ...."))
            .collect();
        let d = Draft {
            title: "t".into(),
            what: "short".into(),
            diagnostics: Some(dg.clone()),
            ..Default::default()
        };
        let l = link_with(&d, REPO_URL, MAX_URL);
        assert!(l.url.len() <= MAX_URL, "{}", l.url.len());
        assert_eq!(l.clipboard.as_deref(), Some(dg.to_text().as_str()));
        assert!(!l.truncated);
        let q = query(&l.url);
        assert_eq!(get(&q, "diagnostics"), Some(CLIPBOARD_NOTE));
        assert_eq!(get(&q, "description"), Some("short"));
        assert_eq!(get(&q, "version"), Some("0.1.0 (abc1234)"));
    }

    #[test]
    fn a_huge_description_is_shortened_and_copied_in_full() {
        let d = Draft {
            title: "t".into(),
            what: "é".repeat(10_000),
            steps: "s".repeat(3_000),
            diagnostics: Some(diag()),
            ..Default::default()
        };
        let l = link_with(&d, REPO_URL, MAX_URL);
        assert!(l.url.len() <= MAX_URL, "{}", l.url.len());
        assert!(l.truncated);
        let clip = l.clipboard.unwrap();
        assert!(clip.contains(&"é".repeat(10_000)));
        assert!(clip.contains("## Diagnostics"));
        let q = query(&l.url);
        assert!(get(&q, "description").unwrap().ends_with(TRUNCATED));
        assert_eq!(get(&q, "diagnostics"), Some(CLIPBOARD_FULL_NOTE));
    }

    #[test]
    fn markdown_report_has_sections() {
        let d = Draft {
            title: "Boom".into(),
            what: "It broke".into(),
            diagnostics: Some(diag()),
            ..Default::default()
        };
        let md = d.markdown();
        assert!(md.starts_with("# Boom\n\n## What happened?\n\nIt broke\n"));
        assert!(!md.contains("Steps to reproduce"));
        assert!(md.contains("## Diagnostics\n\n```text\nApp: rigel-desktop 0.1.0 (abc1234)\n"));
    }

    #[test]
    fn user_text_is_scrubbed_before_it_is_linked() {
        let mut d = Draft {
            title: "token ghp_aB3dE5fG7hI9jK1lM3nO5pQ7rS9tU1vW3xY5".into(),
            what: "GET https://api.x.io/a?key=1 from /Users/ann/c".into(),
            ..Default::default()
        };
        d.scrub_with(&crate::Scrubber::new(Some("/Users/ann"), None, []));
        let url = link_with(&d, REPO_URL, MAX_URL).url;
        let q = query(&url);
        assert!(!get(&q, "title").unwrap().contains("ghp_"));
        assert_eq!(
            get(&q, "description"),
            Some("GET https://api.x.io/a?[REDACTED] from ~/c")
        );
    }

    #[test]
    fn the_repo_is_a_single_constant() {
        assert_eq!(REPO_URL, "https://github.com/manish59/rigel");
        if std::env::var_os("RIGEL_ISSUE_REPO").is_none() {
            assert_eq!(repo_url(), REPO_URL);
        }
    }
}
