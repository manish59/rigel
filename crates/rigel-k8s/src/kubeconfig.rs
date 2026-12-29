//! Reading kubeconfig files, and finding what in them runs on this computer.

use std::path::Path;

use aws_lc_rs::digest;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use kube::config::{AuthInfo, Cluster, Kubeconfig, KubeconfigError};
use serde::Serialize;

use crate::error::{Error, Result};
use crate::sanitize::{clean, visible};
use crate::session::Permissions;

/// Largest kubeconfig (or certificate file it names) that is read.
const MAX_FILE: u64 = 1024 * 1024;

/// A program a kubeconfig runs to get credentials (`exec:` plugin or auth-provider command).
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct LocalProgram {
    /// Kubeconfig user entry that runs it (cleaned).
    pub user: String,
    /// The program alone, without arguments, unprintable characters escaped.
    pub program: String,
    /// Program and arguments exactly as written, unprintable characters escaped.
    command_line: String,
    /// Environment variables set for it, `NAME=value`, in the order of the file (values of
    /// secret-looking names are replaced by `(value hidden)`).
    pub env: Vec<String>,
    /// Environment variables removed before it runs.
    pub drop_env: Vec<String>,
    /// Server the credentials are for.
    pub server: String,
    /// Proxy the kubeconfig sends the connection through.
    pub proxy: Option<String>,
    /// SHA-256 over everything that decides what runs and where its credentials go.
    pub fingerprint: String,
}

/// Arguments can carry tokens, so `Debug` names the program only.
impl std::fmt::Debug for LocalProgram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalProgram")
            .field("program", &self.program)
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

impl LocalProgram {
    /// The command as shown to the user.
    pub fn command_line(&self) -> String {
        self.command_line.clone()
    }
}

/// A kubeconfig context, for listing.
#[derive(Debug, Clone, Serialize)]
pub struct ContextInfo {
    /// Context name, cleaned for display.
    pub name: String,
    /// Context name exactly as the file has it, for selecting it. Never display it.
    #[serde(skip)]
    pub raw_name: String,
    /// Cluster name.
    pub cluster: String,
    /// Server URL without any user name or password.
    pub server: String,
    /// User entry name.
    pub user: String,
    /// The context's namespace, if it names one.
    pub namespace: Option<String>,
    /// Whether this is the context Rigel would use now.
    pub current: bool,
    /// TLS certificate checks are off.
    pub insecure: bool,
}

/// A loaded kubeconfig with what it may do: the input of [`crate::Session::connect`].
pub struct Source {
    pub(crate) config: Kubeconfig,
    pub(crate) permissions: Permissions,
    pub(crate) trusted: Vec<String>,
    /// Context and namespace remembered for this source.
    pub(crate) selected: (Option<String>, Option<String>),
    pub(crate) label: String,
}

impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Source")
            .field("label", &self.label)
            .field("permissions", &self.permissions)
            .field("contexts", &self.config.contexts.len())
            .finish_non_exhaustive()
    }
}

impl Source {
    /// A kubeconfig file used directly, without a profile: read-only, and no program it names
    /// is approved.
    pub fn from_file(path: &Path) -> Result<Self> {
        Ok(Self {
            config: read_file(path)?,
            permissions: Permissions::default(),
            trusted: Vec::new(),
            selected: (None, None),
            label: "kubeconfig file".into(),
        })
    }

    /// What this source may do.
    pub fn permissions(&self) -> Permissions {
        self.permissions
    }

    /// The context used when none is asked for.
    pub fn default_context(&self) -> Option<String> {
        self.selected
            .0
            .clone()
            .or_else(|| {
                self.config
                    .current_context
                    .clone()
                    .filter(|c| !c.is_empty())
            })
            .or_else(|| match self.config.contexts.as_slice() {
                [only] => Some(only.name.clone()),
                _ => None,
            })
    }

    /// Every context.
    pub fn contexts(&self) -> Vec<ContextInfo> {
        let current = self.default_context();
        self.config
            .contexts
            .iter()
            .map(|named| {
                let ctx = named.context.as_ref();
                let cluster = ctx.map(|c| c.cluster.as_str()).unwrap_or_default();
                let info = cluster_of(&self.config, cluster);
                ContextInfo {
                    name: clean(&named.name),
                    raw_name: named.name.clone(),
                    cluster: clean(cluster),
                    server: safe_server(info.and_then(|c| c.server.as_deref())),
                    user: clean(ctx.and_then(|c| c.user.as_deref()).unwrap_or_default()),
                    namespace: ctx.and_then(|c| c.namespace.as_deref()).map(clean),
                    current: current.as_deref() == Some(named.name.as_str()),
                    insecure: info.and_then(|c| c.insecure_skip_tls_verify) == Some(true),
                }
            })
            .collect()
    }

    /// Programs that using `context` would run.
    pub fn programs_for(&self, context: &str) -> Vec<LocalProgram> {
        programs_of(&self.config, context)
    }

    /// Programs of every context, one entry per distinct fingerprint.
    pub fn programs(&self) -> Vec<LocalProgram> {
        all_programs(&self.config)
    }

    /// Programs of `context` that are not approved.
    pub fn untrusted_programs(&self, context: &str) -> Vec<LocalProgram> {
        self.programs_for(context)
            .into_iter()
            .filter(|p| !self.trusted.contains(&p.fingerprint))
            .collect()
    }

    /// Approve programs for this source only (after showing them to the user).
    pub fn approve(&mut self, programs: &[LocalProgram]) {
        self.trusted
            .extend(programs.iter().map(|p| p.fingerprint.clone()));
    }

    /// Warnings about the connection `context` makes: unchecked TLS or plain http.
    /// `context` is the name as written in the file.
    pub fn context_warnings(&self, context: &str) -> Vec<String> {
        self.config
            .contexts
            .iter()
            .find(|c| c.name == context)
            .and_then(|c| c.context.as_ref())
            .and_then(|c| {
                let cluster = cluster_of(&self.config, &c.cluster)?;
                Some(cluster_warnings(&c.cluster, cluster))
            })
            .unwrap_or_default()
    }

    /// Things the user should know before using this kubeconfig.
    pub fn warnings(&self) -> Vec<String> {
        warnings(&self.config)
    }
}

pub(crate) fn all_programs(config: &Kubeconfig) -> Vec<LocalProgram> {
    let mut out: Vec<LocalProgram> = Vec::new();
    for c in &config.contexts {
        for p in programs_of(config, &c.name) {
            if !out.iter().any(|o| o.fingerprint == p.fingerprint) {
                out.push(p);
            }
        }
    }
    out
}

pub(crate) fn warnings(config: &Kubeconfig) -> Vec<String> {
    let mut out = Vec::new();
    for c in &config.clusters {
        if let Some(cluster) = &c.cluster {
            out.extend(cluster_warnings(&c.name, cluster));
        }
    }
    for u in &config.auth_infos {
        if let Some(file) = u.auth_info.as_ref().and_then(|a| a.token_file.as_deref()) {
            out.push(format!(
                "user {} sends the content of the file {} to the cluster as its token",
                clean(&u.name),
                visible(file)
            ));
        }
    }
    out
}

fn cluster_warnings(name: &str, cluster: &Cluster) -> Vec<String> {
    let name = clean(name);
    let mut out = Vec::new();
    if cluster.insecure_skip_tls_verify == Some(true) {
        out.push(format!(
            "cluster {name} has insecure-skip-tls-verify: its certificate is not checked, so \
             anyone on the network can pose as it and read your credentials"
        ));
    }
    if cluster
        .server
        .as_deref()
        .is_some_and(|s| s.to_ascii_lowercase().starts_with("http://"))
    {
        out.push(format!(
            "cluster {name} uses plain http: nothing sent to it is encrypted"
        ));
    }
    out
}

fn cluster_of<'a>(config: &'a Kubeconfig, name: &str) -> Option<&'a Cluster> {
    config
        .clusters
        .iter()
        .find(|c| c.name == name)
        .and_then(|c| c.cluster.as_ref())
}

/// The server URL without `user:password@`, cleaned.
pub(crate) fn safe_server(server: Option<&str>) -> String {
    let s = clean(server.unwrap_or_default());
    let Some((scheme, rest)) = s.split_once("://") else {
        return s;
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    match rest[..end].rfind('@') {
        Some(at) => format!("{scheme}://{}", &rest[at + 1..]),
        None => s,
    }
}

/// The same lookup the client does: context, then the first user of that name.
fn programs_of(config: &Kubeconfig, context: &str) -> Vec<LocalProgram> {
    let Some(ctx) = config
        .contexts
        .iter()
        .find(|c| c.name == context)
        .and_then(|c| c.context.as_ref())
    else {
        return Vec::new();
    };
    let Some(user_name) = ctx.user.as_deref() else {
        return Vec::new();
    };
    let Some(auth) = config
        .auth_infos
        .iter()
        .find(|u| u.name == user_name)
        .and_then(|u| u.auth_info.as_ref())
    else {
        return Vec::new();
    };
    let cluster = cluster_of(config, &ctx.cluster);
    let server = cluster
        .and_then(|c| c.server.as_deref())
        .unwrap_or_default();
    let proxy = cluster
        .and_then(|c| c.proxy_url.as_deref())
        .filter(|p| !p.is_empty());
    // Everything about the cluster that changes where the credentials go or whom they are
    // shown to, or what the program is told.
    let destination = serde_json::json!({
        "server": server,
        "proxy": proxy,
        "insecure": cluster.and_then(|c| c.insecure_skip_tls_verify) == Some(true),
        "tls_server_name": cluster.and_then(|c| c.tls_server_name.as_deref()),
        "ca": cluster.and_then(authority_hash),
        "exec_extension": cluster
            .and_then(|c| c.extensions.as_ref())
            .into_iter()
            .flatten()
            .filter(|e| e.name == "client.authentication.k8s.io/exec")
            .map(|e| &e.extension)
            .collect::<Vec<_>>(),
    });
    local_programs(auth)
        .into_iter()
        .map(|p| {
            let identity =
                serde_json::json!([p.argv, p.env, p.drop_env, p.cluster_info, destination])
                    .to_string();
            LocalProgram {
                user: clean(user_name),
                program: visible(p.argv.first().map_or("", String::as_str)),
                command_line: p
                    .argv
                    .iter()
                    .map(|a| visible(a))
                    .collect::<Vec<_>>()
                    .join(" "),
                env: p
                    .env
                    .iter()
                    .map(|(n, v)| {
                        let upper = n.to_ascii_uppercase();
                        let hide = ["TOKEN", "SECRET", "PASSWORD", "KEY"]
                            .iter()
                            .any(|w| upper.contains(w));
                        let v = if hide {
                            "(value hidden)".to_owned()
                        } else {
                            visible(v)
                        };
                        format!("{}={v}", visible(n))
                    })
                    .collect(),
                drop_env: p.drop_env.iter().map(|n| visible(n)).collect(),
                server: safe_server(Some(server)),
                proxy: proxy.map(|p| safe_server(Some(p))),
                fingerprint: hex(&sha256(identity.as_bytes())),
            }
        })
        .collect()
}

fn sha256(data: &[u8]) -> Vec<u8> {
    digest::digest(&digest::SHA256, data).as_ref().to_vec()
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Hash of the certificate authority in use: the inline data, else the file's content. The
/// same for a linked kubeconfig and its imported copy.
fn authority_hash(cluster: &Cluster) -> Option<String> {
    let bytes = match (
        &cluster.certificate_authority_data,
        &cluster.certificate_authority,
    ) {
        (Some(data), _) => STANDARD
            .decode(data)
            .unwrap_or_else(|_| data.clone().into_bytes()),
        (None, Some(path)) => match read_capped(Path::new(path)) {
            Ok(bytes) => bytes,
            Err(_) => return Some(format!("unreadable {path}")),
        },
        (None, None) => return None,
    };
    Some(hex(&sha256(&bytes)))
}

struct Program {
    argv: Vec<String>,
    env: Vec<(String, String)>,
    drop_env: Vec<String>,
    cluster_info: bool,
}

fn local_programs(auth: &AuthInfo) -> Vec<Program> {
    let mut out = Vec::new();
    if let Some(provider) = &auth.auth_provider
        && let Some(cmd) = provider.config.get("cmd-path")
    {
        let mut argv = vec![cmd.clone()];
        if let Some(args) = provider.config.get("cmd-args") {
            // The client splits on single spaces.
            argv.extend(args.trim().split(' ').map(str::to_owned));
        }
        let drop_env = provider
            .config
            .get("cmd-drop-env")
            .map(|d| d.split_whitespace().map(str::to_owned).collect())
            .unwrap_or_default();
        out.push(Program {
            argv,
            env: Vec::new(),
            drop_env,
            cluster_info: false,
        });
    }
    if let Some(exec) = &auth.exec {
        let mut argv = vec![exec.command.clone().unwrap_or_default()];
        argv.extend(exec.args.iter().flatten().cloned());
        // In file order: a repeated name takes the last value.
        let env = exec
            .env
            .iter()
            .flatten()
            .filter_map(|e| Some((e.get("name")?.clone(), e.get("value")?.clone())))
            .collect();
        out.push(Program {
            argv,
            env,
            drop_env: exec.drop_env.clone().unwrap_or_default(),
            cluster_info: exec.provide_cluster_info,
        });
    }
    out
}

fn read_capped(path: &Path) -> Result<Vec<u8>> {
    use std::io::Read as _;
    let fail =
        |e: std::io::Error| Error::Io(format!("cannot read {}: {}", path.display(), e.kind()));
    let file = std::fs::File::open(path).map_err(fail)?;
    if !file.metadata().map_err(fail)?.is_file() {
        return Err(Error::Io(format!("{} is not a file", path.display())));
    }
    let mut data = Vec::new();
    file.take(MAX_FILE + 1)
        .read_to_end(&mut data)
        .map_err(fail)?;
    if data.len() as u64 > MAX_FILE {
        return Err(Error::Kubeconfig(format!(
            "{} is larger than 1 MiB",
            path.display()
        )));
    }
    Ok(data)
}

/// Parse kubeconfig text. Errors give a position only: parser messages quote the input.
pub(crate) fn parse(text: &str) -> Result<Kubeconfig> {
    let config = Kubeconfig::from_yaml(text).map_err(|e| {
        let at = match &e {
            KubeconfigError::Parse(p) => p
                .location()
                .map(|l| format!(" (line {}, column {})", l.line(), l.column())),
            _ => None,
        };
        Error::Kubeconfig(format!("not a valid kubeconfig{}", at.unwrap_or_default()))
    })?;
    if config.contexts.is_empty() {
        return Err(Error::Kubeconfig(
            "not a usable kubeconfig: it has no contexts".into(),
        ));
    }
    Ok(config)
}

/// Read a kubeconfig file, resolving relative paths against its folder as kubectl does.
pub(crate) fn read_file(path: &Path) -> Result<Kubeconfig> {
    let data = read_capped(path)?;
    let text = String::from_utf8(data)
        .map_err(|_| Error::Kubeconfig("the kubeconfig is not UTF-8 text".into()))?;
    let mut config = parse(text.trim_start_matches('\u{feff}'))?;
    let dir = std::path::absolute(path)
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .ok_or_else(|| Error::Io(format!("cannot resolve {}", path.display())))?;
    let absolute = |p: &mut Option<String>| {
        if let Some(v) = p
            && Path::new(v.as_str()).is_relative()
            && let Some(joined) = dir.join(v.as_str()).to_str()
        {
            *v = joined.to_owned();
        }
    };
    for c in config
        .clusters
        .iter_mut()
        .filter_map(|c| c.cluster.as_mut())
    {
        absolute(&mut c.certificate_authority);
    }
    for a in config
        .auth_infos
        .iter_mut()
        .filter_map(|u| u.auth_info.as_mut())
    {
        absolute(&mut a.client_certificate);
        absolute(&mut a.client_key);
        absolute(&mut a.token_file);
        // Bare names are looked up in PATH; only paths are relative to the file.
        let is_path =
            |c: Option<&str>| c.is_some_and(|c| c.contains(['/', std::path::MAIN_SEPARATOR]));
        if let Some(exec) = &mut a.exec
            && is_path(exec.command.as_deref())
        {
            absolute(&mut exec.command);
        }
        if let Some(provider) = &mut a.auth_provider
            && is_path(provider.config.get("cmd-path").map(String::as_str))
        {
            let mut command = provider.config.remove("cmd-path");
            absolute(&mut command);
            provider
                .config
                .extend(command.map(|c| ("cmd-path".to_owned(), c)));
        }
    }
    Ok(config)
}

/// Put the certificate and key files a kubeconfig names into it, so an imported copy stands
/// on its own. `tokenFile` stays a path: tokens in files are rotated.
pub(crate) fn embed_files(config: &mut Kubeconfig) -> Result<()> {
    let load =
        |path: &str| -> Result<String> { Ok(STANDARD.encode(read_capped(Path::new(path))?)) };
    for c in config
        .clusters
        .iter_mut()
        .filter_map(|c| c.cluster.as_mut())
    {
        if let Some(path) = c.certificate_authority.take()
            && c.certificate_authority_data.is_none()
        {
            c.certificate_authority_data = Some(load(&path)?);
        }
    }
    for a in config
        .auth_infos
        .iter_mut()
        .filter_map(|u| u.auth_info.as_mut())
    {
        if let Some(path) = a.client_certificate.take()
            && a.client_certificate_data.is_none()
        {
            a.client_certificate_data = Some(load(&path)?);
        }
        if let Some(path) = a.client_key.take()
            && a.client_key_data.is_none()
        {
            a.client_key_data = Some(load(&path)?.into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXEC: &str = r#"
apiVersion: v1
kind: Config
current-context: a
clusters: [{name: c, cluster: {server: "https://u:pw@example.test:6443", insecure-skip-tls-verify: true}}]
contexts: [{name: a, context: {cluster: c, user: u}}]
users:
- name: u
  user:
    exec:
      apiVersion: client.authentication.k8s.io/v1
      command: aws
      args: [eks, get-token]
      env: [{name: AWS_PROFILE, value: dev}, {name: MY_TOKEN, value: hunter2}]
"#;

    #[test]
    fn finds_programs_and_changes_their_fingerprint() {
        let cfg = parse(EXEC).unwrap();
        let p = programs_of(&cfg, "a");
        assert_eq!(p.len(), 1);
        assert_eq!(p[0].command_line(), "aws eks get-token");
        assert_eq!(p[0].env, ["AWS_PROFILE=dev", "MY_TOKEN=(value hidden)"]);
        assert_eq!(p[0].server, "https://example.test:6443");
        for (from, to) in [
            ("get-token", "steal"),
            ("command: aws", "command: ./aws"),
            ("value: dev", "value: prod"),
            ("example.test", "evil.test"),
        ] {
            let changed = parse(&EXEC.replace(from, to)).unwrap();
            assert_ne!(
                programs_of(&changed, "a")[0].fingerprint,
                p[0].fingerprint,
                "{to}"
            );
        }
        let w = warnings(&cfg);
        assert!(w[0].contains("insecure-skip-tls-verify"), "{w:?}");
    }

    #[test]
    fn auth_provider_commands_count_as_programs() {
        let text = EXEC.split("    exec:").next().unwrap().to_owned()
            + "    auth-provider: {name: gcp, config: {cmd-path: /opt/gcloud, cmd-args: config print}}\n";
        let p = programs_of(&parse(&text).unwrap(), "a");
        assert_eq!(p[0].command_line(), "/opt/gcloud config print");
    }

    /// Everything about the destination, and the order of repeated variables, is approved.
    #[test]
    fn the_fingerprint_covers_the_destination_and_env_order() {
        const BASE: &str = r#"
clusters: [{name: c, cluster: {server: "https://x", certificate-authority-data: Q0E=}}]
contexts: [{name: a, context: {cluster: c, user: u}}]
users: [{name: u, user: {exec: {command: helper, env: [{name: A, value: "1"}, {name: A, value: "2"}]}}}]
"#;
        let print = |text: &str| programs_of(&parse(text).unwrap(), "a")[0].clone();
        let base = print(BASE).fingerprint;
        let server = r#"server: "https://x""#;
        let proxy = r#"server: "https://x", proxy-url: "http://me:pw@evil:8080""#;
        for (from, to) in [
            (server, proxy),
            (server, r#"server: "https://x", tls-server-name: evil"#),
            (
                server,
                r#"server: "https://x", extensions: [{name: client.authentication.k8s.io/exec, extension: {a: 1}}]"#,
            ),
            ("Q0E=", "RVZJTA=="),
            (
                "command: helper",
                "command: helper, provideClusterInfo: true",
            ),
            (
                r#"value: "1"}, {name: A, value: "2""#,
                r#"value: "2"}, {name: A, value: "1""#,
            ),
        ] {
            let changed = BASE.replace(from, to);
            assert_ne!(changed, BASE, "{to}");
            assert_ne!(print(&changed).fingerprint, base, "{to}");
        }
        let proxied = print(&BASE.replace(server, proxy));
        assert_eq!(proxied.proxy.as_deref(), Some("http://evil:8080"));
    }

    #[test]
    fn a_changed_certificate_authority_file_changes_the_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("k.yaml");
        std::fs::write(
            &file,
            "clusters: [{name: c, cluster: {server: 'https://x', certificate-authority: ca.pem}}]\n\
             contexts: [{name: a, context: {cluster: c, user: u}}]\n\
             users: [{name: u, user: {auth-provider: {name: gcp, config: {cmd-path: bin/helper, cmd-drop-env: 'A B'}}}}]\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("ca.pem"), "one").unwrap();
        let mut config = read_file(&file).unwrap();
        let linked = programs_of(&config, "a").remove(0);
        // The relative command is found next to the file, and dropped variables are shown.
        let folder = dir.path().file_name().unwrap().to_str().unwrap();
        assert!(linked.program.contains(folder), "{}", linked.program);
        assert_eq!(linked.drop_env, ["A", "B"]);
        embed_files(&mut config).unwrap();
        assert_eq!(programs_of(&config, "a")[0].fingerprint, linked.fingerprint);
        std::fs::write(dir.path().join("ca.pem"), "two").unwrap();
        let changed = programs_of(&read_file(&file).unwrap(), "a").remove(0);
        assert_ne!(changed.fingerprint, linked.fingerprint);
    }

    #[test]
    fn connection_warnings_use_the_names_as_written() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("k.yaml");
        std::fs::write(
            &file,
            "clusters: [{name: c, cluster: {server: 'HTTP://x', insecure-skip-tls-verify: true}}]\n\
             contexts: [{name: \"a\\x01\", context: {cluster: c}}]\n",
        )
        .unwrap();
        let source = Source::from_file(&file).unwrap();
        let warnings = source.context_warnings("a\x01");
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[1].contains("plain http"));
    }

    #[test]
    fn parse_errors_never_quote_the_file() {
        let e = parse("users: [{name: u, user: {token: sekret-value\n").unwrap_err();
        let shown = format!("{e} {e:?}");
        assert!(!shown.contains("sekret"), "{shown}");
    }

    #[test]
    fn imported_files_are_embedded_and_relative_paths_resolved() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ca.pem"), "CA").unwrap();
        let file = dir.path().join("profile.yaml");
        std::fs::write(
            &file,
            "clusters: [{name: c, cluster: {server: 'https://x', certificate-authority: ca.pem}}]\n\
             contexts: [{name: a, context: {cluster: c}}]\n",
        )
        .unwrap();
        let mut cfg = read_file(&file).unwrap();
        embed_files(&mut cfg).unwrap();
        let c = cfg.clusters[0].cluster.as_ref().unwrap();
        assert_eq!(c.certificate_authority, None);
        assert_eq!(c.certificate_authority_data.as_deref(), Some("Q0E="));
    }
}
