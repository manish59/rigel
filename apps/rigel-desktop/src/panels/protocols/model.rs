//! Shared view-model of the protocol screens: a capped message log, filters,
//! JSON pretty-printing, secret masking and small parsers. Pure logic, no gpui.

use std::collections::VecDeque;
use std::sync::Arc;

/// Messages kept per log; the oldest are evicted first.
pub const LOG_CAP: usize = 10_000;
/// Bytes of one body shown at once; longer bodies offer "Show full".
pub const SHOW_CAP: usize = 1 << 20;
/// Bytes of one body kept at all (the rest is cut when the line is stored).
pub const KEEP_CAP: usize = 16 << 20;

/// Who produced a line.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dir {
    /// We sent it.
    Sent,
    /// The peer sent it.
    Received,
    /// A local notice (connect, close, status).
    Info,
    /// A failure.
    Error,
}

impl Dir {
    /// Index into per-direction counters.
    fn ix(self) -> usize {
        match self {
            Dir::Sent => 0,
            Dir::Received => 1,
            Dir::Info => 2,
            Dir::Error => 3,
        }
    }

    /// Arrow shown in the row.
    pub fn glyph(self) -> &'static str {
        match self {
            Dir::Sent => "↑",
            Dir::Received => "↓",
            Dir::Info => "•",
            Dir::Error => "!",
        }
    }
}

/// One log line (a message, a notice or an error).
#[derive(Clone, Debug)]
pub struct Line {
    /// Sequence number within its log (assigned on push).
    pub seq: u64,
    /// Wall-clock time in epoch milliseconds.
    pub ts_ms: u64,
    /// Direction.
    pub dir: Dir,
    /// Kind, event name, topic or method.
    pub label: String,
    /// Body text (binary is shown as hex).
    pub body: Arc<str>,
    /// Size of the original payload in bytes.
    pub size: usize,
    /// True when the payload was binary.
    pub binary: bool,
    /// True when the body was cut to [`KEEP_CAP`].
    pub cut: bool,
}

/// Current epoch milliseconds.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl Line {
    /// A line stamped now; the size is the body length.
    pub fn new(dir: Dir, label: impl Into<String>, body: impl Into<String>) -> Self {
        let body: String = body.into();
        Line {
            seq: 0,
            ts_ms: now_ms(),
            dir,
            label: label.into(),
            size: body.len(),
            body: body.into(),
            binary: false,
            cut: false,
        }
    }

    /// A line for a binary payload, shown as spaced hex.
    pub fn binary(dir: Dir, label: impl Into<String>, bytes: &[u8]) -> Self {
        let mut l = Line::new(dir, label, hex_preview(bytes));
        l.size = bytes.len();
        l.binary = true;
        l
    }

    /// An info notice.
    pub fn info(text: impl Into<String>) -> Self {
        Line::new(Dir::Info, "info", text)
    }

    /// An error line.
    pub fn error(text: impl Into<String>) -> Self {
        Line::new(Dir::Error, "error", text)
    }
}

/// Spaced lowercase hex of `bytes`, at most 64 KiB of input.
pub fn hex_preview(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let cut = bytes.len().min(64 * 1024);
    let mut s = String::with_capacity(cut * 3);
    for (i, b) in bytes[..cut].iter().enumerate() {
        if i > 0 {
            s.push(' ');
        }
        let _ = write!(s, "{b:02x}");
    }
    if cut < bytes.len() {
        s.push_str(" …");
    }
    s
}

/// Replace every non-empty secret in `text` with `***`.
pub fn mask(text: &str, secrets: &[String]) -> String {
    let mut out = text.to_owned();
    for s in secrets.iter().filter(|s| !s.is_empty()) {
        if out.contains(s.as_str()) {
            out = out.replace(s.as_str(), "***");
        }
    }
    out
}

/// A bounded log. While paused new lines wait in a side queue.
pub struct LineLog {
    cap: usize,
    lines: VecDeque<Line>,
    held: Vec<Line>,
    next_seq: u64,
    evicted: u64,
    paused: bool,
    secrets: Vec<String>,
    rev: u64,
    /// Stored lines per direction (`Dir::ix`).
    counts: [usize; 4],
}

impl LineLog {
    /// An empty log keeping at most `cap` lines.
    pub fn new(cap: usize) -> Self {
        LineLog {
            cap: cap.max(1),
            lines: VecDeque::new(),
            held: Vec::new(),
            next_seq: 0,
            evicted: 0,
            paused: false,
            secrets: Vec::new(),
            rev: 0,
            counts: [0; 4],
        }
    }

    /// Values masked as `***` in every line stored from now on.
    pub fn set_secrets(&mut self, secrets: Vec<String>) {
        self.secrets = secrets;
    }

    /// Append a line (or hold it while paused). Bodies are masked and capped.
    pub fn push(&mut self, mut line: Line) {
        if !self.secrets.is_empty() {
            line.body = mask(&line.body, &self.secrets).into();
        }
        if line.body.len() > KEEP_CAP {
            let (head, _) = clip(&line.body, KEEP_CAP);
            line.body = head.to_owned().into();
            line.cut = true;
        }
        if self.paused {
            if self.held.len() >= self.cap {
                self.held.remove(0);
                self.evicted += 1;
            }
            self.held.push(line);
            return;
        }
        self.store(line);
    }

    fn store(&mut self, mut line: Line) {
        line.seq = self.next_seq;
        self.next_seq += 1;
        self.counts[line.dir.ix()] += 1;
        self.lines.push_back(line);
        while self.lines.len() > self.cap {
            if let Some(old) = self.lines.pop_front() {
                self.counts[old.dir.ix()] -= 1;
            }
            self.evicted += 1;
        }
        self.rev += 1;
    }

    /// Hold new lines until [`LineLog::resume`].
    pub fn pause(&mut self) {
        self.paused = true;
    }

    /// Release held lines in arrival order.
    pub fn resume(&mut self) {
        self.paused = false;
        for l in std::mem::take(&mut self.held) {
            self.store(l);
        }
    }

    /// True while paused.
    pub fn paused(&self) -> bool {
        self.paused
    }

    /// Lines waiting while paused.
    pub fn held(&self) -> usize {
        self.held.len()
    }

    /// Drop every line (held ones too).
    pub fn clear(&mut self) {
        self.lines.clear();
        self.held.clear();
        self.counts = [0; 4];
        self.rev += 1;
    }

    /// Stored lines of direction `d` (messages only: `Sent`/`Received`;
    /// notices and errors are counted apart).
    pub fn count(&self, d: Dir) -> usize {
        self.counts[d.ix()]
    }

    /// Lines stored.
    pub fn len(&self) -> usize {
        self.lines.len()
    }

    /// True when no line is stored.
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }

    /// Lines evicted since creation.
    pub fn evicted(&self) -> u64 {
        self.evicted
    }

    /// Line at `ix` (oldest first).
    pub fn get(&self, ix: usize) -> Option<&Line> {
        self.lines.get(ix)
    }

    /// Line with sequence number `seq`.
    pub fn by_seq(&self, seq: u64) -> Option<&Line> {
        let first = self.lines.front()?.seq;
        self.lines.get(seq.checked_sub(first)? as usize)
    }

    /// Changes whenever the stored lines change.
    pub fn rev(&self) -> u64 {
        self.rev
    }

    /// Stored lines, oldest first.
    pub fn iter(&self) -> impl Iterator<Item = &Line> {
        self.lines.iter()
    }
}

/// Which lines the log pane shows.
#[derive(Clone, Default, Debug)]
pub struct LineFilter {
    /// Case-insensitive text searched in label and body.
    pub query: String,
    /// Only this direction (all when `None`).
    pub dir: Option<Dir>,
    /// Only messages (sent or received), no notices or errors.
    pub messages: bool,
}

/// ASCII case-insensitive substring test; `needle_lower` is already lowercase.
pub fn contains_ci(hay: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    let (h, n) = (hay.as_bytes(), needle_lower.as_bytes());
    if n.len() > h.len() {
        return false;
    }
    h.windows(n.len())
        .any(|w| w.iter().zip(n).all(|(a, b)| a.to_ascii_lowercase() == *b))
}

impl LineFilter {
    /// True when `l` passes.
    pub fn accepts(&self, l: &Line, query_lower: &str) -> bool {
        if self.dir.is_some_and(|d| d != l.dir) {
            return false;
        }
        if self.messages && !matches!(l.dir, Dir::Sent | Dir::Received) {
            return false;
        }
        query_lower.is_empty()
            || contains_ci(&l.label, query_lower)
            || contains_ci(&l.body, query_lower)
    }

    /// Indices into `log` of the lines that pass.
    pub fn shown(&self, log: &LineLog) -> Vec<usize> {
        let q = self.query.to_lowercase();
        log.iter()
            .enumerate()
            .filter(|(_, l)| self.accepts(l, &q))
            .map(|(i, _)| i)
            .collect()
    }
}

/// Longest prefix of `s` that fits `max` bytes on a char boundary, and whether it was cut.
pub fn clip(s: &str, max: usize) -> (&str, bool) {
    if s.len() <= max {
        return (s, false);
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    (&s[..end], true)
}

/// Pretty JSON when `s` is a JSON object or array within 1 MiB.
pub fn pretty(s: &str) -> Option<String> {
    let t = s.trim();
    if t.len() > SHOW_CAP || !matches!(t.as_bytes().first(), Some(b'{' | b'[')) {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(t).ok()?;
    serde_json::to_string_pretty(&v).ok()
}

/// One-line preview of a body for list rows.
pub fn preview(body: &str, max_chars: usize) -> String {
    body.chars()
        .take(max_chars)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// Human size: `812 B`, `3.4 KB`, `1.2 MB`.
pub fn size_label(n: usize) -> String {
    match n {
        0..=1023 => format!("{n} B"),
        1024..=1_048_575 => format!("{:.1} KB", n as f64 / 1024.0),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.0),
    }
}

/// `HH:MM:SS.mmm` of an epoch-millisecond time at a UTC offset.
pub fn clock_ms(at_ms: u64, tz_offset_min: i32) -> String {
    const DAY: i64 = 86_400_000;
    let ms = (at_ms as i64 + tz_offset_min as i64 * 60_000).rem_euclid(DAY);
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

/// Parse `Name: value` lines (blank lines and `#` comments skipped).
pub fn parse_pairs(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let l = raw.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let Some((k, v)) = l.split_once(':') else {
            return Err(format!("line {}: expected `Name: value`", i + 1));
        };
        let k = k.trim();
        if k.is_empty() {
            return Err(format!("line {}: empty name", i + 1));
        }
        out.push((k.to_owned(), v.trim().to_owned()));
    }
    Ok(out)
}

/// Header names whose values are treated as secrets in logs.
pub fn is_secret_header(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    matches!(
        n.as_str(),
        "authorization" | "proxy-authorization" | "cookie" | "set-cookie"
    ) || n.contains("token")
        || n.contains("secret")
        || n.contains("api-key")
        || n.contains("apikey")
        || n.contains("password")
}

/// Secret values among header pairs (for [`LineLog::set_secrets`]); a
/// `Bearer x` value also yields `x`.
pub fn header_secrets(headers: &[(String, String)]) -> Vec<String> {
    let mut out = Vec::new();
    for (_, v) in headers.iter().filter(|(k, _)| is_secret_header(k)) {
        if v.len() >= 4 {
            out.push(v.clone());
        }
        if let Some((_, rest)) = v.split_once(' ')
            && rest.len() >= 4
        {
            out.push(rest.to_owned());
        }
    }
    out
}

/// Parse a number from a text box.
pub fn parse_num<T: std::str::FromStr>(s: &str, what: &str) -> Result<T, String> {
    s.trim()
        .parse::<T>()
        .map_err(|_| format!("{what}: `{}` is not a valid number", s.trim()))
}

/// Connection state shown as a pill.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub enum ConnState {
    /// Not connected.
    #[default]
    Idle,
    /// Connecting.
    Connecting,
    /// Connected / running.
    Connected,
    /// Ended normally, with a note.
    Closed(String),
    /// Failed, with the reason.
    Failed(String),
}

impl ConnState {
    /// Text for the pill.
    pub fn label(&self) -> String {
        match self {
            ConnState::Idle => "Not connected".into(),
            ConnState::Connecting => "Connecting…".into(),
            ConnState::Connected => "Connected".into(),
            ConnState::Closed(w) if w.is_empty() => "Closed".into(),
            ConnState::Closed(w) => format!("Closed: {w}"),
            ConnState::Failed(w) => format!("Failed: {w}"),
        }
    }

    /// True while a session is open or opening.
    pub fn active(&self) -> bool {
        matches!(self, ConnState::Connecting | ConnState::Connected)
    }
}

/// Events from a background session to its view.
#[derive(Debug)]
pub enum Ev {
    /// A new log line.
    Line(Line),
    /// The connection state changed.
    State(ConnState),
}

/// Names of `{{variables}}` still present in already-resolved `texts`: what
/// the active environment did not define. Only identifier-like names count
/// (`{{ a.b-c }}`), so JSON such as `{{"a":1}}` is not mistaken for one.
pub fn leftover_vars(texts: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in texts {
        for seg in crate::model::var_segments(t) {
            if let crate::model::Segment::Var(_, name) = seg
                && is_var_name(&name)
                && !out.contains(&name)
            {
                out.push(name);
            }
        }
    }
    out
}

fn is_var_name(n: &str) -> bool {
    let mut cs = n.chars();
    matches!(cs.next(), Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '$')
        && cs.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '$'))
}

/// The error shown instead of connecting when variables are not set, or
/// `None` when every variable resolved.
pub fn unresolved_error(names: &[String]) -> Option<String> {
    match names {
        [] => None,
        [one] => Some(format!(
            "Variable {one} is not set. Select an environment or define it."
        )),
        many => Some(format!(
            "Variables {} are not set. Select an environment or define them.",
            many.join(", ")
        )),
    }
}

/// The primary (request-bar) action of a message tab, which follows the
/// active sub-tab: the Message tab sends, the Consume / Subscribe tab listens.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Primary {
    /// Kafka: produce the message.
    Produce,
    /// Messaging: publish the message.
    Publish,
    /// Kafka: start consuming.
    Consume,
    /// Messaging: start listening.
    Subscribe,
    /// Cloud queues: read N messages and release them.
    Receive,
    /// Stop the running consume / subscription.
    Stop,
    /// Kafka: connect and list topics again.
    Refresh,
    /// Kafka: load consumer groups.
    LoadGroups,
    /// Kafka: connect.
    Connect,
    /// Redis: run the console command.
    Run,
    /// Redis: read the watched keys.
    ReadKeys,
    /// A connection is being opened (no action).
    Connecting,
}

const ICON_STOP: &str = "circle-stop";
const ICON_PLAY: &str = "play";
const ICON_REFRESH: &str = "refresh-cw";
const ICON_CONNECT: &str = "plug";
const ICON_SEND: &str = "send";

impl Primary {
    /// Button caption.
    pub fn label(self) -> &'static str {
        match self {
            Primary::Produce => "Produce",
            Primary::Publish => "Publish",
            Primary::Consume => "Consume",
            Primary::Subscribe => "Subscribe",
            Primary::Receive => "Receive",
            Primary::Stop => "Stop",
            Primary::Refresh => "Refresh",
            Primary::LoadGroups => "Load groups",
            Primary::Connect => "Connect",
            Primary::Run => "Run",
            Primary::ReadKeys => "Read keys",
            Primary::Connecting => "Connecting…",
        }
    }

    /// Button icon.
    pub fn icon(self) -> &'static str {
        match self {
            Primary::Stop => ICON_STOP,
            Primary::Consume | Primary::Subscribe | Primary::Run => ICON_PLAY,
            Primary::Receive => "inbox",
            Primary::Refresh | Primary::LoadGroups | Primary::ReadKeys => ICON_REFRESH,
            Primary::Connecting => "loader-circle",
            Primary::Connect => ICON_CONNECT,
            Primary::Produce | Primary::Publish => ICON_SEND,
        }
    }

    /// The button stops something (drawn as a stop button).
    pub fn busy(self) -> bool {
        self == Primary::Stop
    }
}

/// Kafka's primary action on sub-tab `sub`.
pub fn kafka_primary(sub: &str, consuming: bool, connecting: bool) -> Primary {
    match sub {
        "consume" if consuming => Primary::Stop,
        _ if connecting => Primary::Connecting,
        "consume" => Primary::Consume,
        "topics" => Primary::Refresh,
        "groups" => Primary::LoadGroups,
        "connection" => Primary::Connect,
        _ => Primary::Produce,
    }
}

/// A message source's primary action on sub-tab `sub`. Cloud queues
/// (`on_demand`) are never watched: their read tab receives N messages.
pub fn messaging_primary(sub: &str, subscribing: bool, on_demand: bool) -> Primary {
    match sub {
        "subscribe" if on_demand && subscribing => Primary::Connecting,
        "subscribe" if on_demand => Primary::Receive,
        "subscribe" if subscribing => Primary::Stop,
        "subscribe" => Primary::Subscribe,
        "console" => Primary::Run,
        "keys" => Primary::ReadKeys,
        _ => Primary::Publish,
    }
}

/// What post-response scripts see of a live log: the received messages as
/// `{ "messages": [...] }` (JSON bodies parsed, others `{ "data": text }`),
/// a one-line summary and a key that changes with every new message.
/// `None` until something was received. At most the last 1000 messages.
pub fn received_snapshot(log: &LineLog) -> Option<(u64, serde_json::Value, String)> {
    let recv: Vec<&Line> = log.iter().filter(|l| l.dir == Dir::Received).collect();
    if recv.is_empty() {
        return None;
    }
    let skip = recv.len().saturating_sub(1000);
    let messages: Vec<serde_json::Value> = recv[skip..]
        .iter()
        .map(|l| {
            serde_json::from_str(&l.body)
                .unwrap_or_else(|_| serde_json::json!({ "data": &*l.body, "event": l.label }))
        })
        .collect();
    let key = recv.len() as u64 + log.evicted();
    let summary = format!("{} messages", recv.len());
    Some((key, serde_json::json!({ "messages": messages }), summary))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn l(i: usize) -> Line {
        Line::new(Dir::Received, "text", format!("msg {i}"))
    }

    #[test]
    fn log_is_capped_and_sequenced() {
        let mut log = LineLog::new(100);
        for i in 0..250 {
            log.push(l(i));
        }
        assert_eq!(log.len(), 100);
        assert_eq!(log.evicted(), 150);
        assert_eq!(log.get(0).unwrap().seq, 150);
        assert_eq!(&*log.by_seq(249).unwrap().body, "msg 249");
        assert!(log.by_seq(10).is_none());
    }

    #[test]
    fn default_cap_is_ten_thousand() {
        let mut log = LineLog::new(LOG_CAP);
        for i in 0..10_050 {
            log.push(l(i));
        }
        assert_eq!(log.len(), 10_000);
    }

    #[test]
    fn pause_holds_then_releases_in_order() {
        let mut log = LineLog::new(10);
        log.push(l(0));
        log.pause();
        log.push(l(1));
        log.push(l(2));
        assert_eq!(log.len(), 1);
        assert_eq!(log.held(), 2);
        log.resume();
        assert_eq!(log.len(), 3);
        assert_eq!(&*log.get(2).unwrap().body, "msg 2");
        assert_eq!(log.held(), 0);
    }

    #[test]
    fn huge_bodies_are_cut_and_secrets_masked() {
        let mut log = LineLog::new(10);
        log.set_secrets(vec!["s3cr3t".into()]);
        log.push(Line::new(Dir::Sent, "text", "token=s3cr3t ok"));
        assert_eq!(&*log.get(0).unwrap().body, "token=*** ok");
        let big = "é".repeat(KEEP_CAP);
        log.push(Line::new(Dir::Received, "text", big));
        let last = log.get(1).unwrap();
        assert!(last.cut);
        assert!(last.body.len() <= KEEP_CAP);
        assert_eq!(last.size, KEEP_CAP * 2);
    }

    #[test]
    fn filter_by_text_and_direction() {
        let mut log = LineLog::new(10);
        log.push(Line::new(Dir::Sent, "text", "Hello"));
        log.push(Line::new(Dir::Received, "text", "hello world"));
        log.push(Line::new(Dir::Received, "event", "bye"));
        let mut f = LineFilter {
            query: "HELLO".into(),
            dir: None,
            messages: false,
        };
        assert_eq!(f.shown(&log), vec![0, 1]);
        f.dir = Some(Dir::Received);
        assert_eq!(f.shown(&log), vec![1]);
        f.query = "event".into(); // matches the label
        assert_eq!(f.shown(&log), vec![2]);
        log.push(Line::info("connected"));
        let m = LineFilter {
            messages: true,
            ..Default::default()
        };
        assert_eq!(m.shown(&log), vec![0, 1, 2], "notices are not messages");
    }

    #[test]
    fn clip_respects_char_boundaries() {
        let (h, cut) = clip("aé", 2);
        assert_eq!(h, "a");
        assert!(cut);
        assert_eq!(clip("abc", 10), ("abc", false));
    }

    #[test]
    fn pretty_prints_json_only() {
        assert_eq!(pretty("{\"a\":1}").unwrap(), "{\n  \"a\": 1\n}");
        assert!(pretty("plain").is_none());
        assert!(pretty("{bad").is_none());
    }

    #[test]
    fn pairs_and_header_secrets() {
        let p = parse_pairs("A: 1\n# c\n\nAuthorization: Bearer abcd1234\n").unwrap();
        assert_eq!(p.len(), 2);
        assert!(parse_pairs("nocolon").is_err());
        let s = header_secrets(&p);
        assert!(s.contains(&"Bearer abcd1234".to_owned()));
        assert!(s.contains(&"abcd1234".to_owned()));
        assert!(!s.contains(&"1".to_owned()));
    }

    #[test]
    fn counts_only_real_messages_per_direction() {
        let mut log = LineLog::new(3);
        log.push(Line::new(Dir::Sent, "t", "{}"));
        log.push(Line::info("delivered 1 message(s)"));
        assert_eq!(
            log.count(Dir::Sent),
            1,
            "the delivery notice is not a message"
        );
        assert_eq!(log.count(Dir::Error), 0, "a notice is not an error");
        log.push(Line::error("boom"));
        log.push(Line::new(Dir::Received, "t", "x"));
        // Capped at 3: the oldest (sent) line was evicted and uncounted.
        assert_eq!(log.count(Dir::Sent), 0);
        assert_eq!(log.count(Dir::Received), 1);
        assert_eq!(log.count(Dir::Error), 1);
        log.clear();
        assert_eq!(log.count(Dir::Info), 0);
    }

    #[test]
    fn leftover_variables_are_reported() {
        assert!(leftover_vars(&["amqp://h:5672", "rigel"]).is_empty());
        let v = leftover_vars(&["{{mq_pw}}", "x{{ host }}y", "{{mq_pw}}"]);
        assert_eq!(v, vec!["mq_pw".to_owned(), "host".to_owned()]);
        // JSON payloads with braces are not variables.
        assert!(leftover_vars(&[r#"{{"a":1}}"#, "{}"]).is_empty());
        assert!(unresolved_error(&[]).is_none());
        let e = unresolved_error(&["mq_pw".into()]).unwrap();
        assert!(e.contains("mq_pw is not set"), "{e}");
        assert!(
            unresolved_error(&["a".into(), "b".into()])
                .unwrap()
                .contains("a, b")
        );
    }

    #[test]
    fn primary_action_follows_the_sub_tab() {
        assert_eq!(kafka_primary("message", false, false), Primary::Produce);
        assert_eq!(kafka_primary("consume", false, false), Primary::Consume);
        assert_eq!(kafka_primary("consume", true, false), Primary::Stop);
        // Producing while a consume runs stays possible from the Message tab.
        assert_eq!(kafka_primary("message", true, false), Primary::Produce);
        assert_eq!(kafka_primary("topics", false, false), Primary::Refresh);
        assert_eq!(kafka_primary("groups", false, false), Primary::LoadGroups);
        assert_eq!(kafka_primary("message", false, true), Primary::Connecting);
        assert_eq!(kafka_primary("scripts", false, false), Primary::Produce);
        assert_eq!(messaging_primary("message", true, false), Primary::Publish);
        assert_eq!(
            messaging_primary("subscribe", false, false),
            Primary::Subscribe
        );
        assert_eq!(messaging_primary("subscribe", true, false), Primary::Stop);
        assert_eq!(
            messaging_primary("subscribe", false, true),
            Primary::Receive
        );
        assert_eq!(
            messaging_primary("subscribe", true, true),
            Primary::Connecting
        );
        assert_eq!(messaging_primary("message", false, true), Primary::Publish);
        assert_eq!(messaging_primary("console", false, false), Primary::Run);
        assert!(Primary::Stop.busy() && !Primary::Consume.busy());
        assert_eq!(Primary::Consume.label(), "Consume");
    }

    #[test]
    fn formatting() {
        assert_eq!(size_label(2048), "2.0 KB");
        assert_eq!(clock_ms(3_723_004, 0), "01:02:03.004");
        assert_eq!(hex_preview(&[1, 0xab]), "01 ab");
        assert_eq!(Line::binary(Dir::Sent, "b", &[1, 2, 3]).size, 3);
    }
}
