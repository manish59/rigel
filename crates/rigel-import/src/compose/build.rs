//! From a service of the compose file to a connection file, its secrets and (when asked) a
//! host alias; and writing them. Passwords go to the vault, never to a file.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};

use rigel_model::connection::{self, Family};

use super::{Area, Found, Product, Redacted, ServiceInfo};

/// Which address the connection uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HostChoice {
    /// `localhost` and the port Docker published on this computer.
    #[default]
    Localhost,
    /// The compose service name and the container port.
    ServiceName,
}

/// Where passwords go: the project vault (a fake one in tests).
pub trait SecretSink {
    /// Store a secret under `name` (project level, every environment) only when none of that
    /// name exists, in one step: `Ok(true)` stored, `Ok(false)` one was already there.
    fn put_new(&mut self, name: &str, value: &str) -> Result<bool, String>;
    /// Whether a secret called `name` is already stored (ASCII case ignored; the import never
    /// overwrites one). An error means the vault cannot be read.
    fn exists(&self, name: &str) -> Result<bool, String>;
    /// Remove a secret that [`SecretSink::put_new`] stored in this import (a later step
    /// failed). Only called for names this import created.
    fn forget(&mut self, name: &str) -> Result<(), String>;
}

/// One connection to create.
#[derive(Debug, Clone)]
pub struct Draft {
    /// File name (without `.toml`).
    pub name: String,
    /// Group.
    pub area: Area,
    /// Connection kind.
    pub kind: &'static str,
    /// What the file will hold (no credentials).
    pub table: toml::Table,
    /// Secrets to store first: `(vault name, value)`. The value never shows in `Debug`.
    pub secrets: Vec<(String, Redacted)>,
    /// A host name to map to 127.0.0.1 in the active environment's local file. Always a
    /// name in the connection's own address, never one a broker only announces.
    pub alias: Option<String>,
    /// For a Kafka broker that announces a name this computer cannot find: the line for
    /// the system hosts file (`127.0.0.1 kafka`) to copy.
    pub hosts_line: Option<String>,
    /// Things the person should know.
    pub warnings: Vec<String>,
}

/// What [`write`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Written {
    /// Files created.
    pub files: Vec<PathBuf>,
    /// Host names mapped to 127.0.0.1.
    pub aliases: Vec<String>,
    /// Problems that did not stop the import (an alias that could not be written).
    pub warnings: Vec<String>,
}

fn family_of(area: Area) -> Option<Family> {
    match area {
        Area::Databases => None,
        Area::Messaging => Some(Family::Messaging),
        Area::Storage => Some(Family::Storage),
    }
}

/// Why `name` cannot be used for a new connection, or `None`. `taken` are the names that
/// exist; `others` the other names being created.
pub fn name_problem(name: &str, taken: &[String], others: &[&str]) -> Option<String> {
    let n = name.trim();
    if n.is_empty() {
        return Some("Enter a name.".into());
    }
    if !connection::valid_name(n) {
        return Some("A name cannot have slashes or colons, or start with a dot.".into());
    }
    if taken.iter().any(|t| t.eq_ignore_ascii_case(n)) {
        return Some(format!("A connection named `{n}` already exists."));
    }
    if others.iter().any(|o| o.trim().eq_ignore_ascii_case(n)) {
        return Some("Two connections cannot have the same name.".into());
    }
    None
}

/// A service name Compose accepts as a host name: letters, digits, `_` and `-` (no dots).
pub fn is_service_host(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

/// A usable first name for a service: letters, digits, `-` and `_` only.
pub fn default_name(service: &str) -> String {
    let s: String = service
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .collect();
    s.trim_start_matches(['-', '.']).to_owned()
}

fn put(t: &mut toml::Table, key: &str, v: impl Into<toml::Value>) {
    t.insert(key.to_owned(), v.into());
}

/// The vault name for a connection's secret. Databases use the Database form's
/// `DB_<CONN>_<FIELD>`; the others `<CONN>_<FIELD>`. Always a valid variable name: letters,
/// digits and `_`, not starting with a digit, at most 64 characters.
pub fn secret_name_for(area: Area, conn: &str, field: &str) -> String {
    let mut n = match area {
        Area::Databases => {
            let mut stem = connection::secret_name(conn, "");
            stem.pop();
            stem.truncate(64usize.saturating_sub(4 + field.len()));
            format!("DB_{stem}_{}", field.to_ascii_uppercase())
        }
        _ => {
            let mut n = connection::secret_name(conn, field);
            n.truncate(64);
            n
        }
    };
    if n.starts_with(|c: char| c.is_ascii_digit()) {
        n.insert_str(0, "S_");
        n.truncate(64);
    }
    n
}

/// How a password reaches the file: a `*_var` name. A literal goes to `secrets`; `${VAR}`
/// with no value names `VAR` itself; a longer text with an unset variable cannot be stored.
fn secret_ref(
    area: Area,
    conn: &str,
    field: &str,
    value: &Redacted,
    secrets: &mut Vec<(String, Redacted)>,
    warnings: &mut Vec<String>,
) -> Option<String> {
    if let Some(var) = value.variable() {
        return Some(var.to_owned());
    }
    if value.is_partial() {
        warnings.push(format!(
            "The {field} has an unset variable inside longer text. Set the {field} yourself."
        ));
        return None;
    }
    let name = secret_name_for(area, conn, field);
    secrets.push((name.clone(), value.clone()));
    Some(name)
}

/// Build the connection for `service`. `alias`: also map the host name that needs it (the
/// service name, or a Kafka broker's advertised host that this computer cannot find) to
/// 127.0.0.1.
pub fn build(
    service: &ServiceInfo,
    name: &str,
    host: HostChoice,
    alias: bool,
) -> Result<Draft, String> {
    let f = service
        .found
        .as_ref()
        .filter(|f| f.product.supported())
        .ok_or_else(|| format!("`{}` is not a supported service.", service.service))?;
    let (addr, port) = match host {
        HostChoice::Localhost => {
            let p = f.published.ok_or_else(|| {
                format!(
                    "`{}` has no published port, so it cannot be reached on this computer. \
                     Use the service name, or add a ports: entry to the compose file.",
                    service.service
                )
            })?;
            ("localhost".to_owned(), p)
        }
        HostChoice::ServiceName => (service.service.clone(), f.container_port),
    };
    let mut secrets = Vec::new();
    let mut warnings = Vec::new();
    let mut t = toml::Table::new();
    put(&mut t, "kind", f.product.kind());
    fill(f, name, &addr, port, &mut t, &mut secrets, &mut warnings);
    connection::check_save(&t)?;
    // A broker's announced name is resolved by the operating system, not through a Rigel
    // alias (docs/host-aliases.md): the fix is advertised.listeners or the hosts file.
    let mut hosts_line = None;
    if let Some(k) = f
        .kafka
        .as_ref()
        .filter(|k| k.resolves == Some(false) && !k.advertised_host.contains("{{"))
    {
        let at = format!("{}:{}", k.advertised_host, k.advertised_port);
        warnings.push(format!(
            "The broker says it is at {at}, which this computer can't find. Set \
             advertised.listeners on the broker to an address clients can reach, or add the \
             hosts line (Copy hosts line)."
        ));
        hosts_line = Some(rigel_model::hosts::hosts_file_line(
            &k.advertised_host,
            IpAddr::V4(Ipv4Addr::LOCALHOST),
        ));
    }
    let alias_host = (host == HostChoice::ServiceName && is_service_host(&service.service))
        .then(|| service.service.clone());
    if host == HostChoice::ServiceName && port != f.published.unwrap_or(port) {
        warnings.push(format!(
            "Docker publishes this service on port {} of this computer, not {}. The alias \
             points at this computer, so use localhost unless both match.",
            f.published.unwrap_or(port),
            port
        ));
    }
    Ok(Draft {
        name: name.trim().to_owned(),
        area: f.product.area(),
        kind: f.product.kind(),
        table: t,
        secrets,
        alias: alias.then_some(alias_host).flatten(),
        hosts_line,
        warnings,
    })
}

fn fill(
    f: &Found,
    name: &str,
    host: &str,
    port: u16,
    t: &mut toml::Table,
    secrets: &mut Vec<(String, Redacted)>,
    warnings: &mut Vec<String>,
) {
    let mut pw = |field: &str, v: &Redacted, t: &mut toml::Table, key: &str| {
        if let Some(r) = secret_ref(f.product.area(), name, field, v, secrets, warnings) {
            put(t, key, r);
        }
    };
    match f.product {
        Product::Postgres
        | Product::Mysql
        | Product::Mariadb
        | Product::Mssql
        | Product::Mongodb
        | Product::Redis => {
            put(t, "host", host);
            put(t, "port", i64::from(port));
            if let Some(d) = &f.database {
                put(t, "database", d.as_str());
            }
            if let Some(u) = &f.user {
                put(t, "user", u.as_str());
            }
            if let Some(p) = &f.password {
                pw("password", p, t, "password_var");
            }
        }
        Product::Dynamodb => {
            let mut o = toml::Table::new();
            put(&mut o, "endpoint", format!("http://{host}:{port}"));
            put(
                &mut o,
                "region",
                f.region.clone().unwrap_or_else(|| "us-east-1".to_owned()),
            );
            put(t, "options", o);
            // DynamoDB Local accepts any key; Rigel needs one to sign requests.
            put(t, "user", "local");
            let dummy = Redacted::new("local".to_owned());
            pw("password", &dummy, t, "password_var");
        }
        Product::Kafka => put(t, "brokers", format!("{host}:{port}")),
        Product::Rabbitmq => {
            put(t, "host", host);
            put(t, "port", i64::from(port));
            if let Some(u) = &f.user {
                put(t, "username", u.as_str());
            }
            if let Some(v) = &f.vhost {
                put(t, "vhost", v.as_str());
            }
            if let Some(p) = &f.password {
                pw("password", p, t, "password_var");
            }
        }
        Product::Nats => {
            put(
                t,
                "servers",
                vec![toml::Value::from(format!("{host}:{port}"))],
            );
            if let Some(u) = &f.user {
                put(t, "username", u.as_str());
            }
            if let Some(p) = &f.password {
                pw("password", p, t, "password_var");
            }
            if let Some(p) = &f.token {
                pw("token", p, t, "token_var");
            }
        }
        Product::Mosquitto | Product::Smtp => {
            put(t, "host", host);
            put(t, "port", i64::from(port));
            if f.product == Product::Smtp {
                put(t, "security", "none");
            }
        }
        Product::Minio => {
            put(t, "endpoint", format!("http://{host}:{port}"));
            put(
                t,
                "region",
                f.region.clone().unwrap_or_else(|| "us-east-1".to_owned()),
            );
            put(t, "path_style", true);
            // An access key is a credential: it goes to the vault like the secret key.
            if let Some(u) = &f.user {
                let key = Redacted::new(u.clone());
                pw("access_key", &key, t, "access_key_var");
            }
            if let Some(p) = &f.password {
                pw("password", p, t, "secret_key_var");
            }
        }
    }
}

fn exists_anywhere(root: &Path, name: &str) -> bool {
    let file = format!("{name}.toml");
    ["databases", "messaging", "storage", "observability"]
        .iter()
        .any(|d| root.join(d).join(&file).exists())
}

/// Every string under a key ending `_var` in `t` (the secret and variable names it uses).
fn var_refs(t: &toml::Table, out: &mut Vec<String>) {
    for (k, v) in t {
        match v {
            toml::Value::String(s) if k.ends_with("_var") => out.push(s.clone()),
            toml::Value::Table(sub) => var_refs(sub, out),
            _ => {}
        }
    }
}

/// Secret and variable names the existing connection files already use (upper case).
fn existing_refs(root: &Path) -> BTreeSet<String> {
    let mut out = Vec::new();
    for d in ["databases", "messaging", "storage", "observability"] {
        let Ok(rd) = std::fs::read_dir(root.join(d)) else {
            continue;
        };
        for e in rd.flatten() {
            let path = e.path();
            if path.extension().and_then(|x| x.to_str()) != Some("toml") {
                continue;
            }
            if e.metadata().map_or(true, |m| m.len() > 1 << 20) {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(&path)
                && let Ok(t) = text.parse::<toml::Table>()
            {
                var_refs(&t, &mut out);
            }
        }
    }
    out.into_iter().map(|n| n.to_ascii_uppercase()).collect()
}

/// Point the `*_var` entries of `t` that name `old` at `new`.
fn rename_ref(t: &mut toml::Table, old: &str, new: &str) {
    for (k, v) in t.iter_mut() {
        match v {
            toml::Value::String(s) if k.ends_with("_var") && s == old => *s = new.to_owned(),
            toml::Value::Table(sub) => rename_ref(sub, old, new),
            _ => {}
        }
    }
}

/// Give every secret of `drafts` a name no other secret, vault entry or connection uses
/// (case-insensitive): a clash gets a `_2`, `_3`, ... suffix. Returns a note per rename.
fn unique_secret_names(
    drafts: &mut [Draft],
    connections: &Path,
    sink: &dyn SecretSink,
) -> Result<Vec<String>, String> {
    let mut taken = existing_refs(connections);
    // A name a draft only refers to (an unset `${VAR}`) must not be stored over by another.
    for d in drafts.iter() {
        let mut refs = Vec::new();
        var_refs(&d.table, &mut refs);
        for r in refs {
            if !d.secrets.iter().any(|(n, _)| *n == r) {
                taken.insert(r.to_ascii_uppercase());
            }
        }
    }
    let mut notes = Vec::new();
    for d in drafts.iter_mut() {
        for i in 0..d.secrets.len() {
            let old = d.secrets[i].0.clone();
            let mut new = old.clone();
            let mut n = 1;
            while taken.contains(&new.to_ascii_uppercase()) || sink_has(sink, &new)? {
                n += 1;
                if n > MAX_SUFFIX {
                    return Err(format!(
                        "Too many secrets are already named like {old}. Remove some or rename \
                         `{}`.",
                        d.name
                    ));
                }
                let suffix = format!("_{n}");
                let mut base = old.clone();
                base.truncate(64usize.saturating_sub(suffix.len()));
                new = format!("{base}{suffix}");
            }
            taken.insert(new.to_ascii_uppercase());
            if new != old {
                rename_ref(&mut d.table, &old, &new);
                notes.push(format!(
                    "The password of `{}` is saved as {new}, because {old} is already used.",
                    d.name
                ));
                d.secrets[i].0 = new;
            }
        }
    }
    Ok(notes)
}

/// The most `_N` suffixes tried to find a free secret name.
const MAX_SUFFIX: usize = 100;

fn sink_has(sink: &dyn SecretSink, name: &str) -> Result<bool, String> {
    sink.exists(name)
        .map_err(|e| format!("The project vault cannot be opened: {e}"))
}

/// Remove what a failed import created. Returns a sentence about secrets that could not
/// be removed (empty when all went).
fn undo(sink: &mut dyn SecretSink, stored: &[String], files: &[PathBuf]) -> String {
    for p in files {
        let _ = std::fs::remove_file(p);
    }
    let left: Vec<&str> = stored
        .iter()
        .filter(|n| sink.forget(n).is_err())
        .map(String::as_str)
        .collect();
    match left.len() {
        0 => String::new(),
        n => format!(
            " {n} secret{} could not be removed again: {}. Delete {} from the project's secrets.",
            if n == 1 { "" } else { "s" },
            left.join(", "),
            if n == 1 { "it" } else { "them" },
        ),
    }
}

/// Create the connection files and store their secrets. Every name is checked first (valid,
/// unique, not taken by a file) and nothing is written when one is not. Secret names are
/// made unique among themselves, the vault and the existing connections (never overwriting
/// anything). The secrets go in first; if a step then fails, the files and the secrets this
/// call stored are removed again, and nothing that existed before is touched.
/// `alias_to`: the project folder and the active environment, for host aliases.
pub fn write(
    connections: &Path,
    drafts: &[Draft],
    taken: &[String],
    sink: &mut dyn SecretSink,
    alias_to: Option<(&Path, &str)>,
) -> Result<Written, String> {
    for (i, d) in drafts.iter().enumerate() {
        let others: Vec<&str> = drafts
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .map(|(_, o)| o.name.as_str())
            .collect();
        if let Some(p) = name_problem(&d.name, taken, &others) {
            return Err(format!("{}: {p}", d.name));
        }
        if exists_anywhere(connections, &d.name) {
            return Err(format!(
                "{}: A connection named `{}` already exists.",
                d.name, d.name
            ));
        }
    }
    let mut drafts: Vec<Draft> = drafts.to_vec();
    let notes = unique_secret_names(&mut drafts, connections, &*sink)?;
    let drafts = &drafts[..];
    let mut stored: Vec<String> = Vec::new();
    for d in drafts {
        for (n, v) in &d.secrets {
            // Create-only in one step: never replace a value.
            let put = match sink.put_new(n, v.reveal()) {
                Ok(true) => Ok(()),
                Ok(false) => Err("that name was just taken".to_owned()),
                Err(e) => Err(e),
            };
            if let Err(e) = put {
                let more = undo(sink, &stored, &[]);
                return Err(format!(
                    "Cannot save the secret for `{}`: {e}.{more}",
                    d.name
                ));
            }
            stored.push(n.clone());
        }
    }
    let mut out = Written {
        warnings: notes,
        ..Written::default()
    };
    for d in drafts {
        match save_one(connections, d) {
            Ok(p) => out.files.push(p),
            Err(e) => {
                let more = undo(sink, &stored, &out.files);
                return Err(format!("{}: {e}{more}", d.name));
            }
        }
    }
    if let Some((root, env)) = alias_to {
        let mut seen: Vec<&str> = Vec::new();
        for host in drafts.iter().filter_map(|d| d.alias.as_deref()) {
            if seen.contains(&host) {
                continue;
            }
            seen.push(host);
            let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
            match rigel_model::hosts::add_alias_to_environment(root, env, host, ip) {
                Ok(_) => out.aliases.push(host.to_owned()),
                Err(e) => out
                    .warnings
                    .push(format!("Could not add the alias for `{host}`: {e}")),
            }
        }
    } else if drafts.iter().any(|d| d.alias.is_some()) {
        out.warnings
            .push("No environment is active, so no host alias was added.".to_owned());
    }
    Ok(out)
}

fn save_one(connections: &Path, d: &Draft) -> Result<PathBuf, String> {
    let dir = match family_of(d.area) {
        Some(family) => {
            if !family.kinds().contains(&d.kind) {
                return Err(format!("unknown {} kind `{}`", family.dir(), d.kind));
            }
            family.dir()
        }
        None => "databases",
    };
    create_file(connections, dir, &d.name, &d.table)
}

/// `<root>/<dir>/<name>.toml`, created in one step and never over an existing file; a file
/// that could not be written completely is removed again.
fn create_file(root: &Path, dir: &str, name: &str, t: &toml::Table) -> Result<PathBuf, String> {
    use std::io::Write as _;
    if !connection::valid_name(name) {
        return Err(format!("invalid connection name `{name}`"));
    }
    connection::check_save(t)?;
    let dir = root.join(dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join(format!("{name}.toml"));
    let text = toml::to_string(t).map_err(|e| e.to_string())?;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::AlreadyExists {
                format!("a connection named `{name}` already exists")
            } else {
                format!("{}: {e}", path.display())
            }
        })?;
    if let Err(e) = f.write_all(text.as_bytes()).and_then(|()| f.flush()) {
        drop(f);
        let _ = std::fs::remove_file(&path);
        return Err(format!("{}: {e}", path.display()));
    }
    Ok(path)
}
