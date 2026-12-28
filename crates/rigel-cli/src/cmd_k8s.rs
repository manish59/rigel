//! `rigel k8s`: kubeconfig profiles, pods, logs, exec, shell and port-forward (ADR 0050).
//! The work is in `rigel-k8s`; this module parses arguments, asks for consent and prints.

use std::io::{IsTerminal, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Subcommand};
use rigel_k8s::sanitize::visible;
use rigel_k8s::{
    AddOptions, ConnectOptions, Error, ErrorClass, ExecEvent, ExecSession, ForwardEvent, Listing,
    LocalProgram, LogItem, LogRequest, PodDetail, PortSpec, Prepared, ProfileStore, Scope, Session,
    Source, SourceKind, format_age, parse_since,
};
use serde_json::{Value, json};

use crate::json_out::{self, ErrorKind};

type Result<T> = std::result::Result<T, Error>;

/// Arguments of `rigel k8s`.
#[derive(Args)]
pub struct K8sArgs {
    #[command(subcommand)]
    command: K8sCommand,
    #[command(flatten)]
    target: Target,
}

/// Which cluster to talk to.
#[derive(Args, Clone, Default)]
struct Target {
    /// Profile to use (else `RIGEL_K8S_PROFILE`, else your only profile).
    #[arg(
        long,
        global = true,
        value_name = "NAME",
        conflicts_with = "kubeconfig"
    )]
    profile: Option<String>,
    /// Use a kubeconfig file directly, without a profile (read-only).
    #[arg(long, global = true, value_name = "FILE")]
    kubeconfig: Option<PathBuf>,
    /// Context for this command only.
    #[arg(long, global = true, value_name = "NAME")]
    kube_context: Option<String>,
    /// Namespace for this command only.
    #[arg(long, short = 'n', global = true)]
    namespace: Option<String>,
    /// Approve the programs the kubeconfig runs, after showing them, without asking.
    #[arg(long, global = true)]
    trust_program: bool,
}

#[derive(Subcommand)]
enum K8sCommand {
    /// Add, list, change and remove kubeconfig profiles.
    #[command(subcommand)]
    Profile(ProfileCommand),
    /// List the contexts of the kubeconfig.
    Contexts,
    /// Remember a context and/or namespace for the profile (`use prod -n shop`).
    Use {
        /// Context name.
        context: Option<String>,
    },
    /// List namespaces.
    Namespaces,
    /// List pods.
    Pods(ListArgs),
    /// Show one pod in detail, with its events.
    Describe {
        /// Pod name.
        pod: String,
    },
    /// List events.
    Events {
        /// All namespaces.
        #[arg(long, short = 'A', conflicts_with = "pod")]
        all_namespaces: bool,
        /// Only events about this pod.
        #[arg(long)]
        pod: Option<String>,
    },
    /// List deployments.
    Deployments(ListArgs),
    /// List services.
    Services(ListArgs),
    /// Print or follow logs of a pod, or of every pod matching `-l`.
    Logs(LogArgs),
    /// Run a command in a pod and exit with its exit code (`exec web-1 -- ls /`).
    Exec {
        /// Pod name.
        pod: String,
        /// Container (else the pod's default).
        #[arg(long, short = 'c')]
        container: Option<String>,
        /// The command and its arguments, after `--`.
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Open an interactive shell in a pod (bash, else sh).
    Shell {
        /// Pod name.
        pod: String,
        /// Container (else the pod's default).
        #[arg(long, short = 'c')]
        container: Option<String>,
    },
    /// Forward a port of 127.0.0.1 to a pod.
    PortForward {
        /// Pod name.
        pod: String,
        /// `8080:80`, `80`, or `:80` for any free local port.
        ports: String,
    },
    /// Rolling restarts.
    #[command(subcommand)]
    Rollout(RolloutCommand),
    /// Change the number of replicas of a deployment.
    Scale {
        /// Deployment name.
        deployment: String,
        /// Wanted replicas.
        #[arg(long)]
        replicas: u32,
        /// Do not ask for confirmation.
        #[arg(long, short = 'y')]
        yes: bool,
    },
    /// Delete resources.
    #[command(subcommand)]
    Delete(DeleteCommand),
}

#[derive(Subcommand)]
enum ProfileCommand {
    /// Add a kubeconfig as a profile. Its content is stored encrypted, outside any project.
    Add {
        /// Profile name.
        name: String,
        /// The kubeconfig file.
        #[arg(long)]
        file: PathBuf,
        /// Store only the file's path and read it on every use.
        #[arg(long)]
        link: bool,
        /// Allow exec, shell and port-forward (off by default).
        #[arg(long)]
        allow_exec: bool,
        /// Allow restart, scale and delete (off by default).
        #[arg(long)]
        allow_write: bool,
        /// Replace a profile of the same name.
        #[arg(long)]
        replace: bool,
    },
    /// List profiles.
    List,
    /// Remove a profile and its stored copy.
    Remove {
        /// Profile name.
        name: String,
    },
    /// Turn exec or changes on or off.
    Set {
        /// Profile name.
        name: String,
        /// exec, shell and port-forward.
        #[arg(long, value_name = "true|false")]
        allow_exec: Option<bool>,
        /// restart, scale and delete.
        #[arg(long, value_name = "true|false")]
        allow_write: Option<bool>,
    },
    /// Approve the programs a profile's kubeconfig runs (after it changed).
    Trust {
        /// Profile name.
        name: String,
    },
}

#[derive(Subcommand)]
enum RolloutCommand {
    /// Restart every pod of a deployment, a few at a time.
    Restart {
        /// Deployment name.
        deployment: String,
        /// Do not ask for confirmation.
        #[arg(long, short = 'y')]
        yes: bool,
    },
}

#[derive(Subcommand)]
enum DeleteCommand {
    /// Delete a pod (its controller usually starts a new one).
    Pod {
        /// Pod name.
        name: String,
        /// Do not ask for confirmation.
        #[arg(long, short = 'y')]
        yes: bool,
    },
}

#[derive(Args)]
struct ListArgs {
    /// All namespaces.
    #[arg(long, short = 'A')]
    all_namespaces: bool,
    /// Label selector, such as `app=web`.
    #[arg(long, short = 'l')]
    selector: Option<String>,
}

#[derive(Args)]
struct LogArgs {
    /// Pod name.
    #[arg(required_unless_present = "selector", conflicts_with = "selector")]
    pod: Option<String>,
    /// Label selector: logs of every matching pod, prefixed with its name.
    #[arg(long, short = 'l')]
    selector: Option<String>,
    /// Container (else the pod's default).
    #[arg(long, short = 'c')]
    container: Option<String>,
    /// Keep printing new lines.
    #[arg(long, short = 'f')]
    follow: bool,
    /// Only lines newer than this (`30s`, `5m`, `2h`, `1d`).
    #[arg(long)]
    since: Option<String>,
    /// Only the last N lines.
    #[arg(long, value_name = "N")]
    tail: Option<i64>,
    /// Logs of the previous run of a restarted container.
    #[arg(long, short = 'p')]
    previous: bool,
    /// Start each line with its time.
    #[arg(long)]
    timestamps: bool,
    /// Only lines matching this regular expression.
    #[arg(long, value_name = "REGEX")]
    grep: Option<String>,
    /// Match `--grep` without regard to case.
    #[arg(long, short = 'i', requires = "grep")]
    ignore_case: bool,
    /// Lines of context around each match.
    #[arg(long, short = 'C', value_name = "LINES", requires = "grep")]
    context: Option<usize>,
}

/// Entry point for `rigel k8s`.
pub async fn run(args: K8sArgs, json: bool) -> ExitCode {
    let mut json = json;
    let mut args = args;
    // Everything after `--` belongs to the remote command, including a `--json` that the
    // global flag handling took out: read it again from the real command line.
    if let K8sCommand::Exec { command, .. } = &mut args.command {
        let raw: Vec<String> = std::env::args_os()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        if let Some(at) = raw.iter().position(|a| a == "--") {
            *command = raw[at + 1..].to_vec();
            json = raw[..at].iter().any(|a| a == "--json");
        }
    }
    match dispatch(args, json).await {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            let kind = match e.class() {
                ErrorClass::Usage => ErrorKind::Usage,
                ErrorClass::Config => ErrorKind::Config,
                ErrorClass::Io => ErrorKind::Io,
            };
            let mut message = e.to_string();
            if matches!(e, Error::ProgramNotTrusted(_)) {
                message.push_str(
                    ". Review it, then approve it: pass --trust-program, or for a saved profile \
                     run `rigel k8s profile trust <name>`",
                );
            }
            if json {
                return json_out::emit_error_kind("k8s", kind, message);
            }
            eprintln!("error: {message}");
            ExitCode::from(kind.exit_code())
        }
    }
}

fn store() -> Result<ProfileStore> {
    Ok(ProfileStore::new(
        rigel_k8s::default_config_dir()?,
        rigel_secrets::default_store(),
    ))
}

/// The profile named on the command line or in the environment, else the only one.
fn profile_name(target: &Target, store: &ProfileStore) -> Result<String> {
    let asked = target.profile.clone().or_else(|| {
        std::env::var("RIGEL_K8S_PROFILE")
            .ok()
            .filter(|v| !v.is_empty())
    });
    if let Some(name) = asked {
        return Ok(name);
    }
    let mut all = store.list()?;
    match all.len() {
        1 => Ok(all.remove(0).name),
        0 => Err(Error::Profile(
            "no Kubernetes profile yet: add one with `rigel k8s profile add <name> --file \
             <kubeconfig>`, or pass --kubeconfig <file>"
                .into(),
        )),
        _ => Err(Error::Profile(format!(
            "several profiles: choose one with --profile ({})",
            all.iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

fn open_source(target: &Target) -> Result<Source> {
    match &target.kubeconfig {
        Some(path) => Source::from_file(path),
        None => {
            let store = store()?;
            store.source(&profile_name(target, &store)?)
        }
    }
}

async fn connect(target: &Target) -> Result<Session> {
    let mut source = open_source(target)?;
    let context = target
        .kube_context
        .clone()
        .or_else(|| source.default_context());
    if let Some(context) = &context {
        // A file used directly was never reviewed at `profile add`: show everything.
        let warnings = if target.kubeconfig.is_some() {
            source.warnings()
        } else {
            source.context_warnings(context)
        };
        for w in warnings {
            eprintln!("warning: {w}");
        }
        // Without a profile nothing is remembered, so approval is for this run.
        if target.kubeconfig.is_some() {
            let programs = source.untrusted_programs(context);
            if !programs.is_empty() && consent(&programs, target.trust_program)? {
                source.approve(&programs);
            }
        }
    }
    let options = ConnectOptions {
        context: target.kube_context.clone(),
        namespace: target.namespace.clone(),
        interactive_auth: std::io::stdin().is_terminal(),
    };
    Session::connect(&source, options).await
}

/// Show the programs and ask. `Ok(false)` when there is no terminal to ask on.
fn consent(programs: &[LocalProgram], approved: bool) -> Result<bool> {
    eprintln!("This kubeconfig runs programs on your computer to sign in:");
    for p in programs {
        eprintln!("  user {}, for {}:", p.user, p.server);
        eprintln!("    {}", p.command_line());
        for e in &p.env {
            eprintln!("    with {e}");
        }
        for name in &p.drop_env {
            eprintln!("    without {name}");
        }
        if let Some(proxy) = &p.proxy {
            eprintln!("    its credentials are sent through the proxy {proxy}");
        }
    }
    if approved {
        return Ok(true);
    }
    ask("Allow Rigel to run them?")
}

/// A yes/no question on the terminal; `Ok(false)` when there is none.
fn ask(question: &str) -> Result<bool> {
    if !std::io::stdin().is_terminal() {
        return Ok(false);
    }
    eprint!("{question} [y/N] ");
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| Error::Io(format!("cannot read the answer: {}", e.kind())))?;
    Ok(matches!(
        line.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn confirm(question: &str, yes: bool) -> Result<()> {
    if yes || ask(question)? {
        return Ok(());
    }
    Err(Error::Invalid(
        "not confirmed: answer y in a terminal or pass --yes".into(),
    ))
}

fn emit(data: &Value) {
    json_out::emit("k8s", true, data, &[]);
}

/// Columns padded to the widest cell.
fn table(header: &[&str], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = header.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (w, cell) in widths.iter_mut().zip(row) {
            *w = (*w).max(cell.chars().count());
        }
    }
    let line = |cells: Vec<&str>| {
        let mut out = String::new();
        for (cell, w) in cells.iter().zip(&widths) {
            out.push_str(&format!("{cell:w$}   "));
        }
        format!("{}\n", out.trim_end())
    };
    let mut out = line(header.to_vec());
    for row in rows {
        out.push_str(&line(row.iter().map(String::as_str).collect()));
    }
    out
}

fn or_dash(s: Option<&str>) -> String {
    s.filter(|s| !s.is_empty()).unwrap_or("-").to_owned()
}

fn joined(items: &[String]) -> String {
    if items.is_empty() {
        "-".into()
    } else {
        items.join(",")
    }
}

/// Print a listing; `all` adds the namespace column.
fn listing<T: serde::Serialize>(
    session: &Session,
    list: &Listing<T>,
    all: bool,
    json: bool,
    header: &[&str],
    namespace: impl Fn(&T) -> &str,
    cells: impl Fn(&T) -> Vec<String>,
) {
    if json {
        emit(&json!({
            "context": session.context(),
            "namespace": (!all).then(|| session.namespace()),
            "items": list.items,
            "truncated": list.truncated,
        }));
        return;
    }
    if list.items.is_empty() {
        eprintln!(
            "Nothing found{}.",
            if all {
                String::new()
            } else {
                format!(" in namespace {}", session.namespace())
            }
        );
        return;
    }
    let mut head = header.to_vec();
    if all {
        head.insert(0, "NAMESPACE");
    }
    let rows: Vec<Vec<String>> = list
        .items
        .iter()
        .map(|item| {
            let mut row = cells(item);
            if all {
                row.insert(0, namespace(item).to_owned());
            }
            row
        })
        .collect();
    print!("{}", table(&head, &rows));
    if list.truncated {
        eprintln!("Only the first {} are shown.", list.items.len());
    }
}

fn scope(all: bool) -> Scope {
    if all { Scope::All } else { Scope::Namespace }
}

fn no_json(json: bool, what: &str) -> Result<()> {
    if json {
        Err(Error::Invalid(format!(
            "--json is not available for {what}"
        )))
    } else {
        Ok(())
    }
}

async fn dispatch(args: K8sArgs, json: bool) -> Result<u8> {
    let K8sArgs { command, target } = args;
    match command {
        K8sCommand::Profile(p) => profile(p, &target, json)?,
        K8sCommand::Contexts => contexts(&target, json)?,
        K8sCommand::Use { context } => use_(&target, context.as_deref(), json)?,
        K8sCommand::Namespaces => {
            let s = connect(&target).await?;
            let list = s.namespaces().await?;
            listing(
                &s,
                &list,
                false,
                json,
                &["CURRENT", "NAME", "STATUS", "AGE"],
                |_| "",
                |n| {
                    vec![
                        if n.current { "*" } else { "" }.into(),
                        n.name.clone(),
                        n.status.clone(),
                        format_age(n.age_seconds),
                    ]
                },
            );
        }
        K8sCommand::Pods(a) => {
            let s = connect(&target).await?;
            let list = s
                .pods(scope(a.all_namespaces), a.selector.as_deref())
                .await?;
            listing(
                &s,
                &list,
                a.all_namespaces,
                json,
                &["NAME", "READY", "STATUS", "RESTARTS", "AGE", "NODE"],
                |p| &p.namespace,
                |p| {
                    vec![
                        p.name.clone(),
                        format!("{}/{}", p.ready, p.containers),
                        p.status.clone(),
                        p.restarts.to_string(),
                        format_age(p.age_seconds),
                        or_dash(p.node.as_deref()),
                    ]
                },
            );
        }
        K8sCommand::Deployments(a) => {
            let s = connect(&target).await?;
            let list = s
                .deployments(scope(a.all_namespaces), a.selector.as_deref())
                .await?;
            listing(
                &s,
                &list,
                a.all_namespaces,
                json,
                &["NAME", "READY", "UP-TO-DATE", "AVAILABLE", "AGE", "IMAGES"],
                |d| &d.namespace,
                |d| {
                    vec![
                        d.name.clone(),
                        format!("{}/{}", d.ready, d.desired),
                        d.up_to_date.to_string(),
                        d.available.to_string(),
                        format_age(d.age_seconds),
                        joined(&d.images),
                    ]
                },
            );
        }
        K8sCommand::Services(a) => {
            let s = connect(&target).await?;
            let list = s
                .services(scope(a.all_namespaces), a.selector.as_deref())
                .await?;
            listing(
                &s,
                &list,
                a.all_namespaces,
                json,
                &["NAME", "TYPE", "CLUSTER-IP", "EXTERNAL", "PORTS", "AGE"],
                |v| &v.namespace,
                |v| {
                    vec![
                        v.name.clone(),
                        v.kind.clone(),
                        or_dash(v.cluster_ip.as_deref()),
                        joined(&v.external),
                        joined(&v.ports),
                        format_age(v.age_seconds),
                    ]
                },
            );
        }
        K8sCommand::Events {
            all_namespaces,
            pod,
        } => {
            let s = connect(&target).await?;
            let list = s.events(scope(all_namespaces), pod.as_deref()).await?;
            listing(
                &s,
                &list,
                all_namespaces,
                json,
                &["LAST SEEN", "TYPE", "REASON", "OBJECT", "COUNT", "MESSAGE"],
                |e| &e.namespace,
                |e| {
                    vec![
                        format_age(e.last_seen_seconds),
                        e.kind.clone(),
                        e.reason.clone(),
                        e.object.clone(),
                        e.count.to_string(),
                        e.message.clone(),
                    ]
                },
            );
        }
        K8sCommand::Describe { pod } => {
            let s = connect(&target).await?;
            let detail = s.describe_pod(&pod).await?;
            if json {
                emit(&json!({"context": s.context(), "pod": detail}));
            } else {
                print!("{}", describe(&detail));
            }
        }
        K8sCommand::Logs(a) => {
            no_json(json, "logs")?;
            return logs(&target, a).await;
        }
        K8sCommand::Exec {
            pod,
            container,
            command,
        } => {
            no_json(json, "exec")?;
            let s = connect(&target).await?;
            let process = s.exec(&pod, container.as_deref(), command).await?;
            return print_exec(process).await;
        }
        K8sCommand::Shell { pod, container } => {
            no_json(json, "shell")?;
            if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
                return Err(Error::Invalid(
                    "shell needs a terminal; use `rigel k8s exec` in scripts".into(),
                ));
            }
            let s = connect(&target).await?;
            return shell(&s, &pod, container.as_deref()).await;
        }
        K8sCommand::PortForward { pod, ports } => {
            no_json(json, "port-forward")?;
            let ports: PortSpec = ports.parse()?;
            let s = connect(&target).await?;
            return port_forward(&s, &pod, ports).await;
        }
        K8sCommand::Rollout(RolloutCommand::Restart { deployment, yes }) => {
            let s = connect(&target).await?;
            if s.permissions().write {
                confirm(&question(&s, "Restart deployment", &deployment), yes)?;
            }
            s.restart_deployment(&deployment).await?;
            done(
                &s,
                json,
                "restarted",
                &deployment,
                "Restart started for deployment",
            );
        }
        K8sCommand::Scale {
            deployment,
            replicas,
            yes,
        } => {
            let s = connect(&target).await?;
            if s.permissions().write {
                let what = format!("Scale to {replicas} replicas: deployment");
                confirm(&question(&s, &what, &deployment), yes)?;
            }
            s.scale_deployment(&deployment, replicas).await?;
            let said = format!("Replicas set to {replicas} for deployment");
            done(&s, json, "scaled", &deployment, &said);
        }
        K8sCommand::Delete(DeleteCommand::Pod { name, yes }) => {
            let s = connect(&target).await?;
            if s.permissions().write {
                confirm(&question(&s, "Delete pod", &name), yes)?;
            }
            s.delete_pod(&name).await?;
            done(&s, json, "deleted", &name, "Deleted pod");
        }
    }
    Ok(0)
}

/// The confirmation question names where the change happens.
fn question(s: &Session, what: &str, name: &str) -> String {
    format!(
        "{what} {} in namespace {} of context {}?",
        visible(name),
        s.namespace(),
        visible(s.context())
    )
}

fn done(s: &Session, json: bool, result: &str, name: &str, said: &str) {
    if json {
        emit(&json!({
            "context": s.context(), "namespace": s.namespace(), "name": name, "result": result,
        }));
    } else {
        println!("{said} {name}.");
    }
}

fn profile(command: ProfileCommand, target: &Target, json: bool) -> Result<()> {
    let store = store()?;
    match command {
        ProfileCommand::Add {
            name,
            file,
            link,
            allow_exec,
            allow_write,
            replace,
        } => {
            let prepared = Prepared::read(&file)?;
            for w in &prepared.warnings {
                eprintln!("warning: {w}");
            }
            let approve_programs =
                !prepared.programs.is_empty() && consent(&prepared.programs, target.trust_program)?;
            let options = AddOptions {
                link,
                allow_exec,
                allow_write,
                replace,
                approve_programs,
            };
            store.add(&name, &prepared, options)?;
            if json {
                emit(&json!({
                    "profile": name, "linked": link,
                    "allow_exec": allow_exec, "allow_write": allow_write,
                    "warnings": prepared.warnings,
                }));
            } else {
                let how = if link {
                    "linked to the file"
                } else {
                    "stored encrypted"
                };
                println!(
                    "Added profile {name} ({how}; exec {}, changes {}).",
                    on_off(allow_exec),
                    on_off(allow_write)
                );
            }
        }
        ProfileCommand::List => {
            let all = store.list()?;
            if json {
                emit(&json!({"profiles": all}));
            } else if all.is_empty() {
                eprintln!("No Kubernetes profiles.");
            } else {
                let rows: Vec<Vec<String>> = all
                    .iter()
                    .map(|p| {
                        vec![
                            p.name.clone(),
                            match (p.source, &p.path) {
                                (SourceKind::Linked, Some(path)) => {
                                    visible(&path.display().to_string())
                                }
                                _ => "imported".into(),
                            },
                            on_off(p.allow_exec).into(),
                            on_off(p.allow_write).into(),
                            or_dash(p.context.as_deref()),
                            or_dash(p.namespace.as_deref()),
                        ]
                    })
                    .collect();
                let header = ["NAME", "SOURCE", "EXEC", "CHANGES", "CONTEXT", "NAMESPACE"];
                print!("{}", table(&header, &rows));
            }
        }
        ProfileCommand::Remove { name } => {
            store.remove(&name)?;
            if json {
                emit(&json!({"profile": name, "result": "removed"}));
            } else {
                println!("Removed profile {name}.");
            }
        }
        ProfileCommand::Set {
            name,
            allow_exec,
            allow_write,
        } => {
            if allow_exec.is_none() && allow_write.is_none() {
                return Err(Error::Invalid(
                    "give --allow-exec or --allow-write (true or false)".into(),
                ));
            }
            store.set_permissions(&name, allow_exec, allow_write)?;
            if json {
                emit(&json!({"profile": name, "result": "changed"}));
            } else {
                println!("Changed profile {name}.");
            }
        }
        ProfileCommand::Trust { name } => {
            let programs = store.source(&name)?.programs();
            if !programs.is_empty() && !consent(&programs, target.trust_program)? {
                return Err(Error::ProgramNotTrusted(programs));
            }
            store.approve(&name, &programs)?;
            if json {
                emit(&json!({"profile": name, "approved": programs}));
            } else if programs.is_empty() {
                println!("Profile {name} runs no programs.");
            } else {
                println!("Approved for profile {name}.");
            }
        }
    }
    Ok(())
}

fn on_off(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

fn contexts(target: &Target, json: bool) -> Result<()> {
    let source = open_source(target)?;
    let all = source.contexts();
    if json {
        emit(&json!({"contexts": all}));
        return Ok(());
    }
    let rows: Vec<Vec<String>> = all
        .iter()
        .map(|c| {
            vec![
                if c.current { "*" } else { "" }.into(),
                c.name.clone(),
                c.cluster.clone(),
                if c.insecure {
                    format!("{} (TLS not verified)", c.server)
                } else {
                    c.server.clone()
                },
                or_dash(Some(&c.user)),
                or_dash(c.namespace.as_deref()),
            ]
        })
        .collect();
    let header = ["CURRENT", "NAME", "CLUSTER", "SERVER", "USER", "NAMESPACE"];
    print!("{}", table(&header, &rows));
    Ok(())
}

fn use_(target: &Target, context: Option<&str>, json: bool) -> Result<()> {
    if target.kubeconfig.is_some() {
        return Err(Error::Invalid(
            "`use` remembers a choice for a profile; with --kubeconfig pass --kube-context and -n"
                .into(),
        ));
    }
    let store = store()?;
    let name = profile_name(target, &store)?;
    let context = context.or(target.kube_context.as_deref());
    store.select(&name, context, target.namespace.as_deref())?;
    let source = store.source(&name)?;
    let context = source.default_context();
    let namespace = store
        .list()?
        .into_iter()
        .find(|p| p.name == name)
        .and_then(|p| p.namespace)
        .or_else(|| {
            source
                .contexts()
                .into_iter()
                .find(|c| c.current)
                .and_then(|c| c.namespace)
        })
        .unwrap_or_else(|| "default".into());
    if json {
        emit(&json!({"profile": name, "context": context, "namespace": namespace}));
    } else {
        println!(
            "Profile {name}: context {}, namespace {namespace}.",
            context.map_or("-".into(), |c| visible(&c))
        );
    }
    Ok(())
}

fn describe(d: &PodDetail) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let p = &d.pod;
    let mut field = |name: &str, value: String| {
        let _ = writeln!(out, "{:<17}{value}", format!("{name}:"));
    };
    field("Name", p.name.clone());
    field("Namespace", p.namespace.clone());
    field("Status", p.status.clone());
    field("Ready", format!("{}/{}", p.ready, p.containers));
    field("Restarts", p.restarts.to_string());
    field("Age", format_age(p.age_seconds));
    field("Node", or_dash(p.node.as_deref()));
    field("IP", or_dash(d.ip.as_deref()));
    field("Service account", or_dash(d.service_account.as_deref()));
    field("Owner", or_dash(d.owner.as_deref()));
    let mut block = |title: &str, lines: Vec<String>| {
        if !lines.is_empty() {
            let _ = writeln!(out, "{title}:");
            for l in lines {
                let _ = writeln!(out, "  {l}");
            }
        }
    };
    let pairs = |m: &std::collections::BTreeMap<String, String>| {
        m.iter().map(|(k, v)| format!("{k}={v}")).collect()
    };
    block("Labels", pairs(&d.labels));
    block("Annotations", pairs(&d.annotations));
    block("Conditions", d.conditions.clone());
    for c in &d.details {
        let mut lines = vec![
            format!("Image:    {}", c.image),
            format!("State:    {}", c.state),
            format!("Ready:    {}", c.ready),
            format!("Restarts: {}", c.restarts),
        ];
        for (name, values) in [
            ("Ports:   ", &c.ports),
            ("Requests:", &c.requests),
            ("Limits:  ", &c.limits),
        ] {
            if !values.is_empty() {
                lines.push(format!("{name} {}", values.join(", ")));
            }
        }
        if !c.env.is_empty() {
            lines.push("Environment:".into());
            lines.extend(c.env.iter().map(|e| format!("  {e}")));
        }
        let kind = if c.init {
            "Init container"
        } else {
            "Container"
        };
        block(&format!("{kind} {}", c.name), lines);
    }
    block("Volumes", d.volumes.clone());
    match &d.events_error {
        Some(e) => block("Events", vec![format!("cannot read events: {e}")]),
        None => block(
            "Events",
            d.events
                .iter()
                .map(|e| {
                    format!(
                        "{}  {}  {}  {}",
                        format_age(e.last_seen_seconds),
                        e.kind,
                        e.reason,
                        e.message
                    )
                })
                .collect(),
        ),
    }
    out
}

async fn logs(target: &Target, a: LogArgs) -> Result<u8> {
    let request = LogRequest {
        since_seconds: a.since.as_deref().map(parse_since).transpose()?,
        pod: a.pod,
        selector: a.selector,
        container: a.container,
        follow: a.follow,
        previous: a.previous,
        timestamps: a.timestamps,
        tail: a.tail,
        grep: a.grep,
        ignore_case: a.ignore_case,
        context: a.context.unwrap_or(0),
    };
    let session = connect(target).await?;
    let mut stream = session.logs(request).await?;
    let multiple = stream.multiple;
    let mut code = 0;
    let mut out = std::io::stdout().lock();
    while let Some(item) = stream.next().await {
        let written = match item {
            LogItem::Line(l) if multiple => writeln!(out, "[{}] {}", l.pod, l.text),
            LogItem::Line(l) => writeln!(out, "{}", l.text),
            LogItem::Gap(_) => writeln!(out, "--"),
            LogItem::Note(n) => {
                eprintln!("note: {n}");
                Ok(())
            }
            LogItem::Failed { pod, error } => {
                eprintln!("error: {pod}: {error}");
                code = json_out::exit::NETWORK_IO;
                Ok(())
            }
        };
        match written {
            Ok(()) => {}
            // `logs -f | head` is a normal way to stop.
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => break,
            Err(e) => return Err(Error::Io(format!("cannot write: {}", e.kind()))),
        }
    }
    Ok(code)
}

/// Turns a byte stream into text across chunk borders, replacing what is not UTF-8.
#[derive(Default)]
struct Utf8Stream(Vec<u8>);

impl Utf8Stream {
    fn push(&mut self, bytes: &[u8]) -> String {
        self.0.extend_from_slice(bytes);
        let mut out = String::new();
        let mut start = 0;
        loop {
            match std::str::from_utf8(&self.0[start..]) {
                Ok(s) => {
                    out.push_str(s);
                    start = self.0.len();
                    break;
                }
                Err(e) => {
                    let valid = start + e.valid_up_to();
                    out.push_str(&String::from_utf8_lossy(&self.0[start..valid]));
                    match e.error_len() {
                        Some(n) => {
                            out.push('\u{fffd}');
                            start = valid + n;
                        }
                        // The rest of this character is in the next chunk.
                        None => {
                            start = valid;
                            break;
                        }
                    }
                }
            }
        }
        self.0.drain(..start);
        out
    }
}

/// Command output shown on a terminal keeps lines and tabs only: a program in the cluster
/// must not be able to drive the terminal.
fn inert(text: &str) -> String {
    text.chars()
        .filter(|&c| {
            c == '\n'
                || c == '\t'
                || !(c.is_control()
                    || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        })
        .collect()
}

/// Output of one stream: untouched when redirected, inert on a terminal.
struct Sink {
    terminal: bool,
    text: Utf8Stream,
}

impl Sink {
    fn new(terminal: bool) -> Self {
        Self {
            terminal,
            text: Utf8Stream::default(),
        }
    }

    fn write(&mut self, out: &mut impl std::io::Write, bytes: &[u8]) -> Result<()> {
        let written = if self.terminal {
            out.write_all(inert(&self.text.push(bytes)).as_bytes())
        } else {
            out.write_all(bytes)
        };
        written
            .and_then(|()| out.flush())
            .map_err(|e| Error::Io(format!("cannot write: {}", e.kind())))
    }
}

fn exit_byte(code: i32) -> u8 {
    u8::try_from(code).unwrap_or(1)
}

async fn print_exec(mut process: ExecSession) -> Result<u8> {
    let mut stdout = Sink::new(std::io::stdout().is_terminal());
    let mut stderr = Sink::new(std::io::stderr().is_terminal());
    while let Some(event) = process.next().await {
        match event {
            ExecEvent::Stdout(b) => stdout.write(&mut std::io::stdout(), &b)?,
            ExecEvent::Stderr(b) => stderr.write(&mut std::io::stderr(), &b)?,
            ExecEvent::Exit(code) => return Ok(exit_byte(code)),
            ExecEvent::Failed(e) => return Err(e),
        }
    }
    Err(Error::Unreachable("the connection closed".into()))
}

/// Raw terminal mode while the guard lives.
struct RawTerminal {
    #[cfg(windows)]
    modes: [(windows_sys::Win32::Foundation::HANDLE, u32); 2],
}

impl RawTerminal {
    fn new() -> Result<Self> {
        let fail = |e: std::io::Error| Error::Io(format!("cannot set up the terminal: {e}"));
        #[cfg(windows)]
        let modes = windows_console().map_err(fail)?;
        crossterm::terminal::enable_raw_mode().map_err(fail)?;
        let guard = Self {
            #[cfg(windows)]
            modes,
        };
        #[cfg(windows)]
        virtual_terminal(&guard.modes).map_err(fail)?;
        Ok(guard)
    }
}

impl Drop for RawTerminal {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
        #[cfg(windows)]
        for (handle, mode) in self.modes {
            // SAFETY: restores the mode read from the same standard handle.
            unsafe {
                windows_sys::Win32::System::Console::SetConsoleMode(handle, mode);
            }
        }
    }
}

/// Input and output console handles with their current modes.
#[cfg(windows)]
fn windows_console() -> std::io::Result<[(windows_sys::Win32::Foundation::HANDLE, u32); 2]> {
    use windows_sys::Win32::System::Console::{
        GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
    };
    let read = |which| {
        // SAFETY: plain console calls on the process's standard handles; `mode` is a local
        // out-parameter.
        unsafe {
            let handle = GetStdHandle(which);
            let mut mode = 0u32;
            if GetConsoleMode(handle, &mut mode) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok((handle, mode))
        }
    };
    Ok([read(STD_INPUT_HANDLE)?, read(STD_OUTPUT_HANDLE)?])
}

/// Make arrow and function keys arrive as escape sequences, and show the remote's sequences.
#[cfg(windows)]
fn virtual_terminal(
    handles: &[(windows_sys::Win32::Foundation::HANDLE, u32); 2],
) -> std::io::Result<()> {
    use windows_sys::Win32::System::Console::{
        DISABLE_NEWLINE_AUTO_RETURN, ENABLE_VIRTUAL_TERMINAL_INPUT,
        ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, SetConsoleMode,
    };
    let add = [
        ENABLE_VIRTUAL_TERMINAL_INPUT,
        ENABLE_VIRTUAL_TERMINAL_PROCESSING | DISABLE_NEWLINE_AUTO_RETURN,
    ];
    for ((handle, _), flags) in handles.iter().zip(add) {
        // SAFETY: as in `windows_console`.
        unsafe {
            let mut mode = 0u32;
            if GetConsoleMode(*handle, &mut mode) == 0 || SetConsoleMode(*handle, mode | flags) == 0
            {
                return Err(std::io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

/// The ssh-style way out of a shell that stopped answering: `~.` right after Enter
/// disconnects, `~~` sends one `~`.
struct Escape {
    line_start: bool,
    tilde: bool,
}

impl Escape {
    fn new() -> Self {
        Self {
            line_start: true,
            tilde: false,
        }
    }

    /// The bytes to send, and whether to disconnect.
    fn filter(&mut self, typed: &[u8]) -> (Vec<u8>, bool) {
        let mut out = Vec::with_capacity(typed.len() + 1);
        for &byte in typed {
            if self.tilde {
                self.tilde = false;
                match byte {
                    b'.' => return (out, true),
                    b'~' => {}
                    _ => out.push(b'~'),
                }
            } else if self.line_start && byte == b'~' {
                self.tilde = true;
                self.line_start = false;
                continue;
            }
            out.push(byte);
            self.line_start = matches!(byte, b'\r' | b'\n');
        }
        (out, false)
    }
}

/// Keys from the terminal, and a signal when the user typed the escape. A thread, because a
/// pending terminal read cannot be cancelled; it ends with the process.
fn keys() -> (
    tokio::sync::mpsc::Receiver<Vec<u8>>,
    tokio::sync::oneshot::Receiver<()>,
) {
    use std::io::Read as _;
    // Deep enough that the escape is still read when the shell takes no more input.
    let (tx, rx) = tokio::sync::mpsc::channel(256);
    let (quit, quit_rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buf = [0u8; 4096];
        let mut escape = Escape::new();
        loop {
            let typed: &[u8] = match stdin.read(&mut buf) {
                // The Windows console reports Ctrl-Z as the end of input.
                Ok(0) if cfg!(windows) => &[0x1a],
                Ok(0) | Err(_) => return,
                Ok(n) => &buf[..n],
            };
            let (send, leave) = escape.filter(typed);
            if !send.is_empty() && tx.blocking_send(send).is_err() {
                return;
            }
            if leave {
                let _ = quit.send(());
                return;
            }
        }
    });
    (rx, quit_rx)
}

/// Waits for SIGTERM or SIGHUP, so that the terminal can be restored before leaving. Gives
/// the exit code.
#[cfg(unix)]
fn stop_signal() -> Result<impl Future<Output = u8>> {
    use tokio::signal::unix::{SignalKind, signal};
    let fail = |e: std::io::Error| Error::Io(format!("cannot watch for signals: {e}"));
    let mut term = signal(SignalKind::terminate()).map_err(fail)?;
    let mut hup = signal(SignalKind::hangup()).map_err(fail)?;
    Ok(async move {
        tokio::select! {
            _ = term.recv() => 143,
            _ = hup.recv() => 129,
        }
    })
}

/// Windows has no such signals.
#[cfg(not(unix))]
fn stop_signal() -> Result<impl Future<Output = u8>> {
    Ok(std::future::pending())
}

async fn shell(session: &Session, pod: &str, container: Option<&str>) -> Result<u8> {
    use tokio::io::AsyncWriteExt as _;
    let (mut process, handle) = session.shell(pod, container).await?;
    let (mut input, mut resize) = handle.split();
    let stop = stop_signal()?;
    tokio::pin!(stop);
    eprintln!("To disconnect, type ~. right after Enter.");
    let raw = RawTerminal::new()?;
    let (mut keys, mut quit) = keys();
    // Typing has its own task: a large paste must not stop the output being read.
    let typing = tokio::spawn(async move {
        while let Some(chunk) = keys.recv().await {
            if input.write_all(&chunk).await.is_err() || input.flush().await.is_err() {
                break;
            }
        }
    });
    let mut size = (0, 0);
    let mut tick = tokio::time::interval(std::time::Duration::from_millis(250));
    // The Windows console accepts only whole UTF-8.
    let mut text = Utf8Stream::default();
    let mut disconnected = false;
    let result = loop {
        tokio::select! {
            _ = tick.tick() => {
                if let Ok(now) = crossterm::terminal::size()
                    && now != size
                {
                    size = now;
                    resize(now.0, now.1);
                }
            }
            code = &mut stop => break Ok(code),
            // An error only means the key thread ended without the escape.
            Ok(()) = &mut quit => {
                disconnected = true;
                break Ok(0);
            }
            event = process.next() => match event {
                Some(ExecEvent::Stdout(b) | ExecEvent::Stderr(b)) => {
                    let mut out = std::io::stdout();
                    let written = if cfg!(windows) {
                        out.write_all(text.push(&b).as_bytes())
                    } else {
                        out.write_all(&b)
                    };
                    if let Err(e) = written.and_then(|()| out.flush()) {
                        break Err(Error::Io(format!("cannot write: {}", e.kind())));
                    }
                }
                Some(ExecEvent::Exit(code)) => break Ok(exit_byte(code)),
                Some(ExecEvent::Failed(e)) => break Err(e),
                None => break Err(Error::Unreachable("the connection closed".into())),
            },
        }
    };
    typing.abort();
    drop(raw);
    if disconnected {
        eprintln!("\nDisconnected.");
    }
    result
}

async fn port_forward(session: &Session, pod: &str, ports: PortSpec) -> Result<u8> {
    let mut forward = session.port_forward(pod, ports).await?;
    println!(
        "Forwarding {} to port {} of pod {pod}. Press Ctrl-C to stop.",
        forward.local_addr(),
        ports.remote
    );
    let stop = tokio::signal::ctrl_c();
    tokio::pin!(stop);
    loop {
        tokio::select! {
            _ = &mut stop => return Ok(0),
            event = forward.next() => match event {
                Some(ForwardEvent::Opened(_)) => {}
                Some(ForwardEvent::Failed(why)) => eprintln!("error: {why}"),
                None => return Err(Error::Unreachable("the port forward stopped".into())),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[derive(Parser)]
    struct Line {
        #[command(flatten)]
        k8s: K8sArgs,
    }

    fn parse(line: &str) -> std::result::Result<K8sArgs, clap::Error> {
        Line::try_parse_from(line.split(' ')).map(|l| l.k8s)
    }

    #[test]
    fn global_flags_work_after_the_subcommand() {
        let a = parse("k8s logs -l app=web --grep err --context 3 --kube-context prod -n shop")
            .unwrap();
        assert_eq!(a.target.kube_context.as_deref(), Some("prod"));
        assert_eq!(a.target.namespace.as_deref(), Some("shop"));
        let K8sCommand::Logs(l) = a.command else {
            panic!("logs")
        };
        assert_eq!(
            (l.context, l.selector.as_deref()),
            (Some(3), Some("app=web"))
        );
        let a = parse("k8s exec web -c app -- ls -n /").unwrap();
        let K8sCommand::Exec { command, .. } = a.command else {
            panic!("exec")
        };
        assert_eq!(command, ["ls", "-n", "/"]);
        assert!(parse("k8s exec web ls").is_err());
        assert!(parse("k8s logs web -l app=web").is_err());
        assert!(parse("k8s pods --profile a --kubeconfig f").is_err());
    }

    #[test]
    fn terminal_output_is_inert_across_chunks() {
        let mut s = Utf8Stream::default();
        let bytes = "é\x1b]52;c;x\x07ok\r\n".as_bytes();
        let text: String = bytes.chunks(1).map(|c| s.push(c)).collect();
        assert_eq!(text, "é\x1b]52;c;x\x07ok\r\n");
        assert_eq!(inert(&text), "é]52;c;xok\n");
        assert_eq!(
            Utf8Stream::default().push(&[b'a', 0xff, b'b']),
            "a\u{fffd}b"
        );
    }

    #[test]
    fn the_shell_escape_works_after_enter_only() {
        let mut e = Escape::new();
        assert_eq!(e.filter(b"a~.b\r"), (b"a~.b\r".to_vec(), false));
        assert_eq!(e.filter(b"~"), (Vec::new(), false));
        assert_eq!(e.filter(b"~/x\r~/"), (b"~/x\r~/".to_vec(), false));
        assert_eq!(e.filter(b"\r~"), (b"\r".to_vec(), false));
        assert_eq!(e.filter(b"."), (Vec::new(), true));
        assert_eq!(Escape::new().filter(b"ls\r~.rm"), (b"ls\r".to_vec(), true));
    }

    #[test]
    fn tables_line_up() {
        let t = table(&["NAME", "AGE"], &[vec!["web-123".into(), "1d".into()]]);
        assert_eq!(t, "NAME      AGE\nweb-123   1d\n");
    }
}
