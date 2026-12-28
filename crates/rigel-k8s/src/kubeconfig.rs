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
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LocalProgram {
    /// Kubeconfig user entry that runs it (cleaned).
    pub user: String,
    /// Program and arguments exactly as written, unprintable characters escaped.
    command_line: String,
    /// Environment variables set for it, `NAME=value` (values of secret-looking names hidden).
    pub env: Vec<String>,
    /// Server the credentials are for.
    pub server: String,
    /// SHA-256 over everything that decides what runs and where its credentials go.
    pub fingerprint: String,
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
    /// Context name.
    pub name: String,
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
        let Some(cluster) = &c.cluster else { continue };
        let name = clean(&c.name);
        if cluster.insecure_skip_tls_verify == Some(true) {
            out.push(format!(
                "cluster {name} has insecure-skip-tls-verify: its certificate is not checked, so \
                 anyone on the network can pose as it and read your credentials"
            ));
        }
        if cluster
            .server
            .as_deref()
            .is_some_and(|s| s.starts_with("http://"))
        {
            out.push(format!(
                "cluster {name} uses plain http: nothing sent to it is encrypted"
            ));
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
    let insecure = cluster.and_then(|c| c.insecure_skip_tls_verify) == Some(true);
    local_programs(auth)
        .into_iter()
        .map(|(argv, env, drop_env)| {
            let identity = serde_json::json!([argv, env, drop_env, server, insecure]).to_string();
            let hash = digest::digest(&digest::SHA256, identity.as_bytes());
            LocalProgram {
                user: clean(user_name),
                command_line: argv
                    .iter()
                    .map(|a| visible(a))
                    .collect::<Vec<_>>()
                    .join(" "),
                env: env
                    .iter()
                    .map(|(n, v)| {
                        let upper = n.to_ascii_uppercase();
                        let hide = ["TOKEN", "SECRET", "PASSWORD", "KEY"]
                            .iter()
                            .any(|w| upper.contains(w));
                        let v = if hide { "***".to_owned() } else { visible(v) };
                        format!("{}={v}", visible(n))
                    })
                    .collect(),
                server: safe_server(Some(server)),
                fingerprint: hash.as_ref().iter().map(|b| format!("{b:02x}")).collect(),
            }
        })
        .collect()
}

type Program = (Vec<String>, Vec<(String, String)>, Vec<String>);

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
        let drop = provider.config.get("cmd-drop-env").cloned();
        out.push((argv, Vec::new(), drop.into_iter().collect()));
    }
    if let Some(exec) = &auth.exec {
        let mut argv = vec![exec.command.clone().unwrap_or_default()];
        argv.extend(exec.args.iter().flatten().cloned());
        let mut env: Vec<(String, String)> = exec
            .env
            .iter()
            .flatten()
            .filter_map(|e| Some((e.get("name")?.clone(), e.get("value")?.clone())))
            .collect();
        env.sort();
        out.push((argv, env, exec.drop_env.clone().unwrap_or_default()));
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
        if let Some(exec) = &mut a.exec
            && exec
                .command
                .as_deref()
                .is_some_and(|c| c.contains(['/', std::path::MAIN_SEPARATOR]))
        {
            absolute(&mut exec.command);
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
        assert_eq!(p[0].env, ["AWS_PROFILE=dev", "MY_TOKEN=***"]);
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
