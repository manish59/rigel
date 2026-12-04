//! `rigel bug-report`: print scrubbed diagnostics and a prefilled GitHub issue link.
//!
//! Nothing is sent: the link opens the issue form, and the user reviews and
//! submits it on GitHub. `--open` only hands the link to the browser.

use anyhow::{Result, bail};
use rigel_diag::issue::{self, Draft, Kind};
use rigel_diag::{Diagnostics, Scrubber};
use serde::Serialize;

#[derive(clap::Args)]
pub struct BugReportArgs {
    /// Issue title.
    #[arg(long)]
    title: Option<String>,
    /// What happened (bug) or the problem to solve (feature).
    #[arg(long)]
    what: Option<String>,
    /// Steps to reproduce (bug) or the proposed solution (feature).
    #[arg(long)]
    steps: Option<String>,
    /// Open the feature request form instead of the bug report form.
    #[arg(long)]
    feature: bool,
    /// Leave diagnostics out of the report.
    #[arg(long)]
    no_diagnostics: bool,
    /// Open the prefilled issue form in the browser.
    #[arg(long)]
    open: bool,
}

/// The `--json` payload.
#[derive(Serialize)]
struct Out<'a> {
    diagnostics: Option<&'a Diagnostics>,
    diagnostics_text: Option<String>,
    url: &'a str,
    /// Text that did not fit in the link and must be pasted into the form.
    paste: Option<&'a str>,
    truncated: bool,
    crash: Option<String>,
}

/// Build the draft and its link (no I/O besides reading the log and crash files).
fn build(a: &BugReportArgs) -> (Draft, Option<std::path::PathBuf>) {
    let dir = rigel_diag::default_dir();
    let scrubber = Scrubber::from_process();
    let mut crash_path = None;
    let diagnostics = (!a.no_diagnostics).then(|| {
        let mut d = Diagnostics::system("rigel");
        if let Some(dir) = &dir {
            d = d.with_log(dir);
            if let Some((p, c)) = rigel_diag::crash::pending(&rigel_diag::crash_dir(dir)) {
                d.crash = Some(c);
                crash_path = Some(p);
            }
        }
        d.scrubbed(&scrubber)
    });
    let kind = if a.feature { Kind::Feature } else { Kind::Bug };
    let title = a.title.clone().unwrap_or_else(|| {
        diagnostics
            .as_ref()
            .and_then(|d| d.crash.as_ref())
            .map(|c| c.title())
            .unwrap_or_default()
    });
    let mut draft = Draft {
        kind,
        title,
        what: a.what.clone().unwrap_or_default(),
        steps: a.steps.clone().unwrap_or_default(),
        component: Some("CLI".into()),
        diagnostics,
    };
    draft.scrub_with(&scrubber);
    (draft, crash_path)
}

/// Run the command.
pub fn run(a: BugReportArgs, json: bool) -> Result<bool> {
    let (draft, crash_path) = build(&a);
    let link = issue::link(&draft);
    let text = draft.diagnostics.as_ref().map(Diagnostics::to_text);
    if json {
        crate::json_out::emit(
            "bug-report",
            true,
            &Out {
                diagnostics: draft.diagnostics.as_ref(),
                diagnostics_text: text.clone(),
                url: &link.url,
                paste: link.clipboard.as_deref(),
                truncated: link.truncated,
                crash: crash_path.as_ref().map(|p| p.display().to_string()),
            },
            &[],
        );
    } else {
        match &text {
            Some(t) => {
                println!("Diagnostics (scrubbed — review before sharing):\n");
                println!("{t}");
            }
            None => println!("Diagnostics: not included.\n"),
        }
        println!("Prefilled issue form (nothing is sent until you submit it on GitHub):");
        println!("{}", link.url);
        if link.clipboard.is_some() {
            println!(
                "\nThe report was too long for the link: paste the diagnostics above into the form."
            );
        }
    }
    if a.open {
        open_browser(&link.url)?;
        if let Some(p) = crash_path {
            let _ = rigel_diag::crash::mark_handled(&p);
        }
    }
    Ok(true)
}

/// Hand a URL to the system browser (no shell; `RIGEL_NO_BROWSER=1` prints instead).
fn open_browser(url: &str) -> Result<()> {
    if !url.starts_with("https://") {
        bail!("refusing to open a non-https link");
    }
    if std::env::var_os("RIGEL_NO_BROWSER").is_some_and(|v| !v.is_empty()) {
        eprintln!("RIGEL_NO_BROWSER is set; not opening the browser.");
        return Ok(());
    }
    let mut cmd = if cfg!(target_os = "macos") {
        std::process::Command::new("open")
    } else if cfg!(windows) {
        let mut c = std::process::Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    } else {
        std::process::Command::new("xdg-open")
    };
    let status = cmd.arg(url).status()?;
    if !status.success() {
        bail!("could not open the browser; open the link above yourself");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(feature: bool, no_diag: bool) -> BugReportArgs {
        BugReportArgs {
            title: Some("Run hangs with ghp_aB3dE5fG7hI9jK1lM3nO5pQ7rS9tU1vW3xY5".into()),
            what: Some("GET https://api.example.com/x?api_key=SECRET1".into()),
            steps: None,
            feature,
            no_diagnostics: no_diag,
            open: false,
        }
    }

    #[test]
    fn bug_report_link_is_prefilled_and_scrubbed() {
        let (d, _) = build(&args(false, false));
        let l = issue::link(&d);
        assert!(
            l.url
                .starts_with(&format!("{}/issues/new?", issue::repo_url()))
        );
        assert!(l.url.contains("template=bug_report.yml"));
        assert!(l.url.contains("component=CLI"));
        assert!(l.url.contains("version="));
        assert!(!l.url.contains("ghp_aB3d"));
        assert!(!l.url.contains("SECRET1"));
        assert!(d.diagnostics.unwrap().to_text().contains("App: rigel "));
    }

    #[test]
    fn no_diagnostics_and_feature_form() {
        let (d, _) = build(&args(true, true));
        let l = issue::link(&d);
        assert!(l.url.contains("template=feature_request.yml"));
        assert!(!l.url.contains("diagnostics="));
        assert!(!l.url.contains("version="));
    }

    #[test]
    fn open_refuses_non_https() {
        assert!(open_browser("file:///etc/passwd").is_err());
    }
}
