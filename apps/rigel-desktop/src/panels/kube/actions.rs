//! What can be done with a pod or deployment: details, logs, commands, port forwards and
//! confirmed changes.

use futures_util::FutureExt as _;
use gpui::{ClipboardItem, Context, ScrollStrategy, Window, point};
use rigel_k8s::sanitize::clean;
use rigel_k8s::{ExecEvent, ForwardEvent, LogItem, LogRequest, PortSpec, parse_since};

use super::model::{
    Line, LineKind, Splitter, shell_command, split_command, window_text, without_cli_advice,
};
use super::{Change, Dialog, ExecPane, Forward, KubeView, MAX_FORWARDS, PodPane, PodTab};
use crate::exec::runtime;
use crate::theme::s;

/// Most stream items taken in one redraw.
const BATCH: usize = 500;

impl KubeView {
    // ---- the pod -----------------------------------------------------------------

    fn clear_pane(&mut self) {
        self.logs.task = None;
        self.logs.running = false;
        self.logs.lines.clear();
        self.logs.error = None;
        self.logs.selected = None;
        self.exec = ExecPane::default();
    }

    /// Show pod `name`.
    pub fn open_pod(&mut self, name: String, cx: &mut Context<Self>) {
        self.clear_pane();
        self.pod = Some(PodPane {
            name: Some(name),
            selector: None,
            tab: PodTab::Details,
            detail: None,
            error: None,
            container: None,
        });
        self.reload_pod(cx);
        cx.notify();
    }

    /// Show the logs of every pod matching the typed label selector.
    pub fn open_selector_logs(&mut self, cx: &mut Context<Self>) {
        let selector = self.inputs.selector.read(cx).value().trim().to_owned();
        if selector.is_empty() {
            self.notice = Some(Err("Enter a label selector first, such as app=web.".into()));
            cx.notify();
            return;
        }
        self.clear_pane();
        self.pod = Some(PodPane {
            name: None,
            selector: Some(selector),
            tab: PodTab::Logs,
            detail: None,
            error: None,
            container: None,
        });
        self.start_logs(cx);
    }

    /// Back to the list.
    pub fn close_pod(&mut self, cx: &mut Context<Self>) {
        self.clear_pane();
        self.pod = None;
        cx.notify();
    }

    /// Describe the open pod again.
    pub(super) fn reload_pod(&mut self, cx: &mut Context<Self>) {
        let (Some(session), Some(name)) = (
            self.session.clone(),
            self.pod.as_ref().and_then(|p| p.name.clone()),
        ) else {
            return;
        };
        let asked = name.clone();
        self.request(
            cx,
            async move { session.describe_pod(&asked).await },
            move |v, r, _| {
                let Some(pane) = v.pod.as_mut().filter(|p| p.name.as_ref() == Some(&name)) else {
                    return;
                };
                match r {
                    Ok(detail) => {
                        pane.detail = Some(detail);
                        pane.error = None;
                    }
                    Err(e) => {
                        pane.detail = None;
                        pane.error = Some(window_text(&e));
                    }
                }
            },
        );
    }

    /// Switch between details, logs and commands; logs start the first time.
    pub fn show_pod_tab(&mut self, tab: PodTab, cx: &mut Context<Self>) {
        let Some(pane) = &mut self.pod else { return };
        pane.tab = tab;
        if tab == PodTab::Logs && !self.logs.running && self.logs.lines.len() == 0 {
            self.start_logs(cx);
        }
        cx.notify();
    }

    /// Use another container for logs, commands and the shell.
    pub fn choose_container(&mut self, container: String, cx: &mut Context<Self>) {
        let Some(pane) = &mut self.pod else { return };
        pane.container = Some(container);
        if pane.tab == PodTab::Logs {
            self.start_logs(cx);
        }
        cx.notify();
    }

    // ---- logs ----------------------------------------------------------------------

    /// What the log controls ask for.
    fn log_request(&self, cx: &gpui::App) -> Result<LogRequest, String> {
        let pane = self.pod.as_ref().ok_or("No pod is open.")?;
        let text = |i: &gpui::Entity<gpui_component::input::InputState>| {
            let v = i.read(cx).value().trim().to_owned();
            (!v.is_empty()).then_some(v)
        };
        let since_seconds = text(&self.inputs.since)
            .map(|s| parse_since(&s).map_err(|e| e.to_string()))
            .transpose()?;
        let tail = text(&self.inputs.tail)
            .map(|t| {
                t.parse::<i64>()
                    .ok()
                    .filter(|n| *n >= 0)
                    .ok_or_else(|| format!("Last lines must be a number, not {t:?}."))
            })
            .transpose()?;
        Ok(LogRequest {
            pod: pane.name.clone(),
            selector: pane.selector.clone(),
            container: pane.container.clone(),
            follow: self.logs.follow && !self.logs.previous,
            previous: self.logs.previous,
            since_seconds,
            tail,
            grep: text(&self.inputs.grep),
            ignore_case: self.logs.ignore_case,
            ..LogRequest::default()
        })
    }

    /// Stop reading logs, keeping what arrived.
    pub fn stop_logs(&mut self, cx: &mut Context<Self>) {
        self.logs.task = None;
        self.logs.running = false;
        cx.notify();
    }

    /// Read (or follow) logs with the current settings.
    pub fn start_logs(&mut self, cx: &mut Context<Self>) {
        self.logs.task = None;
        self.logs.running = false;
        self.logs.lines.clear();
        self.logs.selected = None;
        self.logs.error = None;
        let Some(session) = self.session.clone() else {
            return;
        };
        let request = match self.log_request(cx) {
            Ok(r) => r,
            Err(e) => {
                self.logs.error = Some(e);
                cx.notify();
                return;
            }
        };
        self.logs.running = true;
        let opened = runtime().spawn(async move { session.logs(request).await });
        // Dropping this task drops the stream, which stops the downloads.
        self.logs.task = Some(cx.spawn(async move |this, cx| {
            let mut stream = match opened.await {
                Ok(Ok(s)) => s,
                other => {
                    let why = match other {
                        Ok(Err(e)) => window_text(&e),
                        _ => "Reading the log stopped unexpectedly.".into(),
                    };
                    this.update(cx, |v, cx| {
                        v.logs.running = false;
                        v.logs.error = Some(why);
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };
            let multiple = stream.multiple;
            while let Some(first) = stream.next().await {
                let mut batch = vec![first];
                while batch.len() < BATCH {
                    match stream.next().now_or_never() {
                        Some(Some(item)) => batch.push(item),
                        _ => break,
                    }
                }
                let alive = this.update(cx, |v, cx| {
                    v.add_log_lines(batch.into_iter().map(|i| log_line(i, multiple)));
                    cx.notify();
                });
                if alive.is_err() {
                    return;
                }
                // Let the window draw between batches of a fast log.
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(30))
                    .await;
            }
            this.update(cx, |v, cx| {
                v.logs.running = false;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Keep new log lines. The view goes to the end while following; with a line selected
    /// it stays on that line when older ones are dropped.
    pub(crate) fn add_log_lines(&mut self, lines: impl IntoIterator<Item = Line>) {
        let before = self.logs.lines.dropped();
        for line in lines {
            self.logs.lines.push(line);
        }
        let dropped = self.logs.lines.dropped() - before;
        if let Some(number) = self.logs.selected
            && self.logs.lines.position(number).is_none()
        {
            self.logs.selected = None;
        }
        if self.logs.follow && self.logs.selected.is_none() {
            self.line_scroll
                .scroll_to_item(self.logs.lines.len().saturating_sub(1), ScrollStrategy::Top);
        } else if dropped > 0 {
            let handle = self.line_scroll.0.borrow().base_handle.clone();
            let at = handle.offset();
            let y = (at.y + s(super::LINE_H) * dropped as f32).min(gpui::px(0.));
            handle.set_offset(point(at.x, y));
        }
    }

    /// Copy the kept log lines.
    pub fn copy_logs(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.logs.lines.text()));
    }

    // ---- commands --------------------------------------------------------------------

    /// Run the typed command in the open pod.
    pub fn run_command(&mut self, cx: &mut Context<Self>) {
        // Enter in the command field while one runs must not start it again.
        if self.exec.running {
            return;
        }
        let (Some(session), Some(pane)) = (self.session.clone(), self.pod.as_ref()) else {
            return;
        };
        let Some(pod) = pane.name.clone() else { return };
        let container = pane.container.clone();
        let command = self.inputs.command.read(cx).value().to_string();
        self.exec = ExecPane::default();
        let args = match split_command(&command) {
            Ok(a) => a,
            Err(e) => {
                self.exec.result = Some(Err(e));
                cx.notify();
                return;
            }
        };
        self.exec.running = true;
        let started =
            runtime().spawn(async move { session.exec(&pod, container.as_deref(), args).await });
        self.exec.task = Some(cx.spawn(async move |this, cx| {
            let mut run = match started.await {
                Ok(Ok(run)) => run,
                other => {
                    let why = match other {
                        Ok(Err(e)) => window_text(&e),
                        _ => "Running the command stopped unexpectedly.".into(),
                    };
                    this.update(cx, |v, cx| {
                        v.exec.running = false;
                        v.exec.result = Some(Err(why));
                        cx.notify();
                    })
                    .ok();
                    return;
                }
            };
            let (mut out, mut err) = (Splitter::default(), Splitter::default());
            while let Some(first) = run.next().await {
                let mut batch = vec![first];
                while batch.len() < BATCH {
                    match run.next().now_or_never() {
                        Some(Some(event)) => batch.push(event),
                        _ => break,
                    }
                }
                let alive = this.update(cx, |v, cx| {
                    for event in batch {
                        let lines = &mut v.exec.lines;
                        match event {
                            ExecEvent::Stdout(b) => out.push(&b, LineKind::Plain, lines),
                            ExecEvent::Stderr(b) => err.push(&b, LineKind::Stderr, lines),
                            ExecEvent::Exit(code) => v.exec.result = Some(Ok(code)),
                            ExecEvent::Failed(e) => v.exec.result = Some(Err(window_text(&e))),
                        }
                    }
                    if v.exec.result.is_some() {
                        out.finish(LineKind::Plain, &mut v.exec.lines);
                        err.finish(LineKind::Stderr, &mut v.exec.lines);
                        v.exec.running = false;
                    }
                    cx.notify();
                });
                if alive.is_err() {
                    return;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(30))
                    .await;
            }
            this.update(cx, |v, cx| {
                v.exec.running = false;
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    /// Close the connection of a running command (the program may keep running in the pod).
    pub fn stop_command(&mut self, cx: &mut Context<Self>) {
        self.exec.task = None;
        self.exec.running = false;
        self.exec.result = Some(Err("Disconnected. The command may still be running.".into()));
        cx.notify();
    }

    /// The command that opens a shell in the open pod from a terminal, or why none is
    /// offered.
    pub fn shell_command(&self) -> Option<Result<String, String>> {
        let session = self.session.as_ref()?;
        let pane = self.pod.as_ref()?;
        Some(shell_command(
            self.profile.as_deref()?,
            session.context(),
            session.namespace(),
            pane.name.as_deref()?,
            pane.container.as_deref(),
            cfg!(windows),
        ))
    }

    /// Put [`Self::shell_command`] on the clipboard.
    pub fn copy_shell_command(&mut self, cx: &mut Context<Self>) {
        if let Some(Ok(command)) = self.shell_command() {
            cx.write_to_clipboard(ClipboardItem::new_string(command));
            let paste = if cfg!(windows) {
                "Paste it in PowerShell."
            } else {
                "Paste it in a terminal."
            };
            self.notice = Some(Ok(format!("Shell command copied. {paste}")));
            cx.notify();
        }
    }

    /// Fill the command field (tests).
    #[cfg(test)]
    pub fn set_command(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.to_owned();
        self.inputs
            .command
            .update(cx, |t, cx| t.set_value(text, window, cx));
    }

    // ---- port forwards -----------------------------------------------------------------

    /// Fill the port fields (tests).
    #[cfg(test)]
    pub fn set_ports(
        &mut self,
        local: &str,
        remote: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for (input, value) in [
            (&self.inputs.local_port, local),
            (&self.inputs.remote_port, remote),
        ] {
            let value = value.to_owned();
            input.update(cx, |t, cx| t.set_value(value, window, cx));
        }
    }

    /// Fill the label selector (tests).
    #[cfg(test)]
    pub fn set_selector(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.to_owned();
        self.inputs
            .selector
            .update(cx, |t, cx| t.set_value(text, window, cx));
    }

    /// Forward a local port to the open pod.
    pub fn start_forward(&mut self, cx: &mut Context<Self>) {
        let (Some(session), Some(profile)) = (self.session.clone(), self.profile.clone()) else {
            return;
        };
        let Some(pod) = self.pod.as_ref().and_then(|p| p.name.clone()) else {
            return;
        };
        if self.forwards.len() >= MAX_FORWARDS {
            self.notice = Some(Err(format!(
                "At most {MAX_FORWARDS} port forwards: stop one first."
            )));
            cx.notify();
            return;
        }
        let local = self.inputs.local_port.read(cx).value().trim().to_owned();
        let remote = self.inputs.remote_port.read(cx).value().trim().to_owned();
        let spec = match format!("{local}:{remote}").parse::<PortSpec>() {
            Ok(s) => s,
            Err(_) => {
                self.notice = Some(Err(
                    "Enter a pod port (1 to 65535); leave the local port empty for any.".into(),
                ));
                cx.notify();
                return;
            }
        };
        let target = format!(
            "{} / {} / {pod}",
            clean(session.context()),
            session.namespace()
        );
        let epoch = self.epoch;
        let started = runtime().spawn(async move { session.port_forward(&pod, spec).await });
        Self::spawn(cx, started, move |v, r, cx| {
            // A forward started for a connection that is gone is dropped, which closes it.
            if v.epoch != epoch {
                return;
            }
            let mut forward = match r {
                Ok(f) => f,
                Err(e) => {
                    v.notice = Some(Err(window_text(&e)));
                    return;
                }
            };
            v.next_forward += 1;
            let id = v.next_forward;
            let address = forward.local_addr();
            v.notice = Some(Ok(format!("Listening on {address}.")));
            let task = cx.spawn(async move |this, cx| {
                while let Some(event) = forward.next().await {
                    let alive = this.update(cx, |v, cx| {
                        if let Some(f) = v.forwards.iter_mut().find(|f| f.id == id) {
                            match event {
                                ForwardEvent::Opened(_) => f.connections += 1,
                                ForwardEvent::Failed(why) => {
                                    f.error = Some(without_cli_advice(&why))
                                }
                            }
                            cx.notify();
                        }
                    });
                    if alive.is_err() {
                        return;
                    }
                }
            });
            v.forwards.push(Forward {
                id,
                profile,
                target,
                local: address,
                remote: spec.remote,
                connections: 0,
                error: None,
                _task: task,
            });
        });
    }

    /// Close one forwarded port.
    pub fn stop_forward(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.forwards.len() {
            self.forwards.remove(ix);
            cx.notify();
        }
    }

    // ---- changes -----------------------------------------------------------------------

    /// Ask before changing something. The library refuses it again if not allowed.
    pub fn ask(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        if !session.permissions().write {
            return;
        }
        if let Change::Scale(name) = &change {
            let now = self
                .deployments
                .rows
                .iter()
                .find(|d| &d.name == name)
                .map(|d| d.desired.to_string())
                .unwrap_or_default();
            self.inputs
                .replicas
                .update(cx, |t, cx| t.set_value(now, window, cx));
        }
        self.dialog_error = None;
        self.dialog = Some(Dialog::Confirm { session, change });
        cx.notify();
    }

    /// Carry out the confirmed change.
    pub fn confirm_change(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Confirm { session, change }) = &self.dialog else {
            return;
        };
        let (session, change) = (session.clone(), change.clone());
        let replicas = self.inputs.replicas.read(cx).value().trim().parse::<u32>();
        // Names the target: the answer is reported even when the window has moved on.
        let at = format!(
            "(profile {}, context {}, namespace {})",
            self.profile.as_deref().unwrap_or("-"),
            clean(session.context()),
            session.namespace()
        );
        let (done, failed) = match (&change, &replicas) {
            (Change::DeletePod(n), _) => (
                format!("Deleted pod {n} {at}."),
                format!("Could not delete pod {n} {at}"),
            ),
            (Change::Restart(n), _) => (
                format!("Restarting deployment {n} {at}."),
                format!("Could not restart deployment {n} {at}"),
            ),
            (Change::Scale(n), Ok(r)) => (
                format!("Scaled deployment {n} to {r} {at}."),
                format!("Could not scale deployment {n} {at}"),
            ),
            (Change::Scale(_), Err(_)) => {
                self.dialog_error = Some("Replicas must be a whole number.".into());
                cx.notify();
                return;
            }
        };
        self.dialog = None;
        let replicas = replicas.unwrap_or_default();
        let epoch = self.epoch;
        let job = runtime().spawn(async move {
            let result = match &change {
                Change::DeletePod(n) => session.delete_pod(n).await,
                Change::Restart(n) => session.restart_deployment(n).await,
                Change::Scale(n) => session.scale_deployment(n, replicas).await,
            };
            (change, result)
        });
        Self::spawn(cx, job, move |v, (change, result), cx| match result {
            Ok(()) => {
                v.notice = Some(Ok(done));
                // Only the connection it was made on has something to update.
                if v.epoch != epoch {
                    return;
                }
                if let Change::DeletePod(n) = &change
                    && v.pod.as_ref().is_some_and(|p| p.name.as_ref() == Some(n))
                {
                    v.close_pod(cx);
                }
                v.refresh(cx);
            }
            Err(e) => v.notice = Some(Err(format!("{failed}: {}", window_text(&e)))),
        });
        cx.notify();
    }
}

fn log_line(item: LogItem, multiple: bool) -> Line {
    match item {
        LogItem::Line(l) => Line {
            prefix: multiple.then_some(l.pod),
            text: l.text,
            kind: if l.matched {
                LineKind::Matched
            } else {
                LineKind::Plain
            },
        },
        LogItem::Gap(pod) => Line {
            prefix: multiple.then_some(pod),
            text: "--".into(),
            kind: LineKind::Note,
        },
        LogItem::Note(n) => Line::new(n, LineKind::Note),
        LogItem::Failed { pod, error } => {
            Line::new(format!("{pod}: {}", window_text(&error)), LineKind::Stderr)
        }
    }
}
