//! Streaming pod logs, with grep and context lines. Memory is bounded: lines are cut at
//! 64 KiB, and a slow reader slows the download instead of piling lines up.

use std::collections::VecDeque;
use std::pin::pin;

use futures_util::io::{AsyncBufRead, AsyncBufReadExt as _};
use k8s_openapi::api::core::v1::Pod;
use kube::api::{Api, ListParams, LogParams};
use regex::{Regex, RegexBuilder};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::error::{Error, Result};
use crate::sanitize::clean;
use crate::session::Session;

/// Most pods one selector may stream at once.
pub const MAX_LOG_SOURCES: usize = 20;
const MAX_LINE: usize = 64 * 1024;
const MAX_CONTEXT: usize = 1000;
/// Most bytes of not-yet-matched lines kept per pod for context.
const MAX_CONTEXT_BYTES: usize = 1024 * 1024;
/// Lines waiting for the reader.
const QUEUE: usize = 64;

/// What to read.
#[derive(Debug, Clone, Default)]
pub struct LogRequest {
    /// One pod. Give this or `selector`.
    pub pod: Option<String>,
    /// Label selector: all matching pods.
    pub selector: Option<String>,
    /// Container; else the pod's default or first one.
    pub container: Option<String>,
    /// Keep streaming.
    pub follow: bool,
    /// The previous run of a restarted container.
    pub previous: bool,
    /// Server timestamps on each line.
    pub timestamps: bool,
    /// Only lines newer than this.
    pub since_seconds: Option<i64>,
    /// Only the last lines.
    pub tail: Option<i64>,
    /// Only lines matching this regular expression.
    pub grep: Option<String>,
    /// Match without regard to case.
    pub ignore_case: bool,
    /// Lines of context around each match.
    pub context: usize,
}

/// One log line, cleaned of terminal control sequences.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    /// Pod.
    pub pod: String,
    /// Container.
    pub container: String,
    /// The line.
    pub text: String,
    /// Matched the grep expression (false for context lines).
    pub matched: bool,
}

/// What a [`LogStream`] yields.
#[derive(Debug)]
pub enum LogItem {
    /// A line.
    Line(LogLine),
    /// Lines were skipped between two groups of matches in this pod.
    Gap(String),
    /// Something the user should know.
    Note(String),
    /// One pod's log could not be read; the others continue.
    Failed {
        /// Pod.
        pod: String,
        /// Why.
        error: Error,
    },
}

/// Lines from one or more pods, as they arrive. Dropping it stops the downloads.
#[derive(Debug)]
pub struct LogStream {
    rx: mpsc::Receiver<LogItem>,
    /// Whether lines should be prefixed with their pod.
    pub multiple: bool,
    _tasks: JoinSet<()>,
}

impl LogStream {
    /// The next item; `None` when every log has ended.
    pub async fn next(&mut self) -> Option<LogItem> {
        self.rx.recv().await
    }
}

/// `30s`, `5m`, `2h`, `1d` or a mix like `1h30m`, in seconds.
pub fn parse_since(text: &str) -> Result<i64> {
    let bad = || Error::Invalid(format!("not a duration like 30s, 5m, 2h or 1d: {text:?}"));
    let mut total: i64 = 0;
    let mut number = String::new();
    for c in text.chars() {
        if c.is_ascii_digit() {
            number.push(c);
            continue;
        }
        let unit = match c {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86_400,
            _ => return Err(bad()),
        };
        let n: i64 = number.parse().map_err(|_| bad())?;
        total = n
            .checked_mul(unit)
            .and_then(|v| total.checked_add(v))
            .ok_or_else(bad)?;
        number.clear();
    }
    if total > 0 && number.is_empty() {
        Ok(total)
    } else {
        Err(bad())
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Filtered {
    Gap,
    Line(String, bool),
}

/// `grep -C`.
struct Grep {
    re: Option<Regex>,
    context: usize,
    before: VecDeque<String>,
    before_bytes: usize,
    after: usize,
    skipped: bool,
    any: bool,
}

impl Grep {
    fn new(re: Option<Regex>, context: usize) -> Self {
        Self {
            re,
            context: context.min(MAX_CONTEXT),
            before: VecDeque::new(),
            before_bytes: 0,
            after: 0,
            skipped: false,
            any: false,
        }
    }

    fn push(&mut self, line: String, out: &mut Vec<Filtered>) {
        let Some(re) = &self.re else {
            out.push(Filtered::Line(line, false));
            return;
        };
        if re.is_match(&line) {
            if self.context > 0 && self.any && self.skipped {
                out.push(Filtered::Gap);
            }
            out.extend(self.before.drain(..).map(|l| Filtered::Line(l, false)));
            self.before_bytes = 0;
            out.push(Filtered::Line(line, true));
            self.after = self.context;
            self.skipped = false;
            self.any = true;
        } else if self.after > 0 {
            self.after -= 1;
            out.push(Filtered::Line(line, false));
        } else if self.context > 0 {
            self.before_bytes += line.len();
            self.before.push_back(line);
            while self.before.len() > self.context || self.before_bytes > MAX_CONTEXT_BYTES {
                let Some(old) = self.before.pop_front() else {
                    break;
                };
                self.before_bytes -= old.len();
                self.skipped = true;
            }
        } else {
            self.skipped = true;
        }
    }
}

/// The next line without its newline, cut at [`MAX_LINE`]; `None` at the end.
async fn next_line<R: AsyncBufRead + Unpin>(reader: &mut R) -> std::io::Result<Option<String>> {
    let mut line = Vec::new();
    let mut cut = false;
    let mut any = false;
    loop {
        let buf = reader.fill_buf().await?;
        if buf.is_empty() {
            break;
        }
        any = true;
        let end = buf.iter().position(|b| *b == b'\n');
        let part = &buf[..end.unwrap_or(buf.len())];
        let room = MAX_LINE - line.len();
        cut |= part.len() > room;
        line.extend_from_slice(&part[..part.len().min(room)]);
        let used = end.map_or(buf.len(), |e| e + 1);
        reader.consume_unpin(used);
        if end.is_some() {
            break;
        }
    }
    if !any {
        return Ok(None);
    }
    let mut text = clean(&String::from_utf8_lossy(&line));
    if cut {
        text.push_str(" [line cut at 64 KiB]");
    }
    Ok(Some(text))
}

/// The container used when none is named, and how many there are.
pub(crate) fn default_container(pod: &Pod) -> (Option<String>, usize) {
    let containers = pod
        .spec
        .as_ref()
        .map(|s| s.containers.as_slice())
        .unwrap_or_default();
    let named = pod
        .metadata
        .annotations
        .as_ref()
        .and_then(|a| a.get("kubectl.kubernetes.io/default-container"))
        .filter(|n| containers.iter().any(|c| &c.name == *n));
    let chosen = named
        .cloned()
        .or_else(|| containers.first().map(|c| c.name.clone()));
    (chosen, containers.len())
}

async fn pump(
    api: Api<Pod>,
    pod: String,
    params: LogParams,
    mut grep: Grep,
    tx: mpsc::Sender<LogItem>,
) {
    let container = clean(params.container.as_deref().unwrap_or_default());
    let name = clean(&pod);
    let failed = |error| LogItem::Failed {
        pod: name.clone(),
        error,
    };
    let opened = tokio::time::timeout(
        crate::session::REQUEST_TIMEOUT,
        api.log_stream(&pod, &params),
    )
    .await;
    let stream = match opened {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            let _ = tx.send(failed(Error::from_kube(&e))).await;
            return;
        }
        Err(_) => {
            let e = Error::Unreachable("the cluster did not answer in time (timed out)".into());
            let _ = tx.send(failed(e)).await;
            return;
        }
    };
    let mut stream = pin!(stream);
    let mut out = Vec::new();
    loop {
        match next_line(&mut stream).await {
            Ok(Some(line)) => grep.push(line, &mut out),
            Ok(None) => return,
            Err(e) => {
                let e = Error::Unreachable(format!("the log connection broke: {}", e.kind()));
                let _ = tx.send(failed(e)).await;
                return;
            }
        }
        for item in out.drain(..) {
            let item = match item {
                Filtered::Gap => LogItem::Gap(name.clone()),
                Filtered::Line(text, matched) => LogItem::Line(LogLine {
                    pod: name.clone(),
                    container: container.clone(),
                    text,
                    matched,
                }),
            };
            if tx.send(item).await.is_err() {
                return;
            }
        }
    }
}

impl Session {
    /// Read or follow logs.
    pub async fn logs(&self, request: LogRequest) -> Result<LogStream> {
        let re = request
            .grep
            .as_deref()
            .map(|g| {
                RegexBuilder::new(g)
                    .case_insensitive(request.ignore_case)
                    .build()
                    .map_err(|e| Error::Invalid(format!("bad --grep expression: {e}")))
            })
            .transpose()?;
        if request.tail.is_some_and(|t| t < 0) {
            return Err(Error::Invalid("--tail cannot be negative".into()));
        }
        let api: Api<Pod> = self.namespaced();
        let (pods, multiple) = match (&request.pod, &request.selector) {
            (Some(name), None) => (vec![self.get_pod(name).await?], false),
            (None, Some(selector)) => {
                let params = ListParams::default()
                    .labels(selector)
                    .limit(MAX_LOG_SOURCES as u32 + 1);
                let found = self.call(api.list(&params)).await?;
                if found.items.is_empty() {
                    return Err(Error::NotFound(format!(
                        "no pods match {selector:?} in namespace {}",
                        self.namespace()
                    )));
                }
                if found.items.len() > MAX_LOG_SOURCES {
                    return Err(Error::Invalid(format!(
                        "the selector matches more than {MAX_LOG_SOURCES} pods; narrow it"
                    )));
                }
                (found.items, true)
            }
            _ => return Err(Error::Invalid("give either a pod or a selector".into())),
        };
        let (tx, rx) = mpsc::channel(QUEUE);
        let mut notes = Vec::new();
        let mut tasks = JoinSet::new();
        for pod in pods {
            let Some(name) = pod.metadata.name.clone() else {
                continue;
            };
            let (default, count) = default_container(&pod);
            let container = request.container.clone().or(default);
            if request.container.is_none() && count > 1 {
                notes.push(format!(
                    "{} has {count} containers; showing {} (choose with -c)",
                    clean(&name),
                    clean(container.as_deref().unwrap_or_default())
                ));
            }
            let params = LogParams {
                container,
                follow: request.follow,
                previous: request.previous,
                timestamps: request.timestamps,
                since_seconds: request.since_seconds,
                tail_lines: request.tail,
                ..LogParams::default()
            };
            let grep = Grep::new(re.clone(), request.context);
            tasks.spawn(pump(api.clone(), name, params, grep, tx.clone()));
        }
        let notes_tx = tx;
        tasks.spawn(async move {
            for n in notes {
                if notes_tx.send(LogItem::Note(n)).await.is_err() {
                    break;
                }
            }
        });
        Ok(LogStream {
            rx,
            multiple,
            _tasks: tasks,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(context: usize, lines: &[&str]) -> Vec<String> {
        let mut g = Grep::new(Some(Regex::new("err").unwrap()), context);
        let mut out = Vec::new();
        for l in lines {
            g.push((*l).to_owned(), &mut out);
        }
        out.into_iter()
            .map(|f| match f {
                Filtered::Gap => "--".to_owned(),
                Filtered::Line(l, m) => format!("{}{l}", if m { "*" } else { "" }),
            })
            .collect()
    }

    #[test]
    fn grep_with_context() {
        let lines = ["a", "b", "err1", "c", "d", "e", "f", "err2", "g"];
        assert_eq!(run(0, &lines), ["*err1", "*err2"]);
        assert_eq!(run(1, &lines), ["b", "*err1", "c", "--", "f", "*err2", "g"]);
        // Touching groups join.
        assert_eq!(run(2, &["err", "a", "b", "c", "d", "err"]).len(), 6);
    }

    #[test]
    fn context_lines_are_bounded_by_bytes() {
        let mut g = Grep::new(Some(Regex::new("err").unwrap()), MAX_CONTEXT);
        let mut out = Vec::new();
        for _ in 0..200 {
            g.push("x".repeat(MAX_LINE), &mut out);
            assert!(g.before.iter().map(String::len).sum::<usize>() <= MAX_CONTEXT_BYTES);
        }
        g.push("err".to_owned(), &mut out);
        assert_eq!(out.len(), MAX_CONTEXT_BYTES / MAX_LINE + 1);
    }

    #[tokio::test]
    async fn lines_are_split_cleaned_and_cut() {
        let data = format!("a\x1b[2J\r\n\n{}\nlast", "x".repeat(MAX_LINE + 10));
        let mut reader = futures_util::io::BufReader::with_capacity(7, data.as_bytes());
        let mut got = Vec::new();
        while let Some(l) = next_line(&mut reader).await.unwrap() {
            got.push(l);
        }
        assert_eq!(got.len(), 4);
        assert_eq!(
            (got[0].as_str(), got[1].as_str(), got[3].as_str()),
            ("a", "", "last")
        );
        assert!(got[2].ends_with("[line cut at 64 KiB]"));
    }

    #[test]
    fn durations() {
        assert_eq!(parse_since("90s").unwrap(), 90);
        assert_eq!(parse_since("1h30m").unwrap(), 5400);
        assert_eq!(parse_since("2d").unwrap(), 172_800);
        for bad in ["", "5", "m", "5x", "0s", "99999999999999999d"] {
            assert!(parse_since(bad).is_err(), "{bad}");
        }
    }
}
