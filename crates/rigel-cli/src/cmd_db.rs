//! `rigel db`: list connections, run SQL or NoSQL operations, show the schema.

use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Subcommand, ValueEnum};
use rigel_db::{
    ConfirmHook, ConnectionConfig, Database, DbValue, Dialect, QueryOptions, QueryResult,
    ResolveContext, SchemaInfo, WritePolicy, WriteRequest, list_connections, load_connection,
    split_statements,
};
use rigel_model::fs::{load_collection, load_environment};
use rigel_script::VariableScopes;
use serde_json::json;

#[derive(clap::Args)]
pub struct DbArgs {
    #[command(subcommand)]
    command: DbCommand,
}

#[derive(Subcommand)]
enum DbCommand {
    /// List the connections in `<collection>/databases/`.
    List {
        /// Collection directory.
        #[arg(default_value = ".")]
        collection: PathBuf,
    },
    /// Run a SQL statement (read-only unless the connection or `--allow-writes` permits writes).
    Query(Box<QueryArgs>),
    /// Run a `.sql` file statement by statement, with a result per statement (same safety
    /// rules as `query`: read-only unless allowed, production writes ask).
    RunFile(Box<RunFileArgs>),
    /// Print databases, schemas, tables, columns and indexes.
    Schema(Box<SchemaArgs>),
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Format {
    Table,
    Json,
    Csv,
}

#[derive(clap::Args)]
struct Common {
    /// Collection directory (contains rigel.toml).
    collection: PathBuf,
    /// Connection name (file stem in `databases/`).
    connection: String,
    /// Environment name or file, for `{{variables}}` and secrets.
    #[arg(short, long)]
    environment: Option<String>,
    /// Set a variable: KEY=VALUE (repeatable).
    #[arg(long = "env-var", value_name = "KEY=VALUE")]
    env_vars: Vec<String>,
    /// Treat the target as production: writes ask for confirmation on the terminal.
    #[arg(long)]
    production: bool,
    /// Override the per-query timeout, in milliseconds.
    #[arg(long, value_name = "MS")]
    timeout_ms: Option<u64>,
    /// Override the row cap.
    #[arg(long, value_name = "N")]
    max_rows: Option<usize>,
    /// Output format (ignored with --json).
    #[arg(long, value_enum, default_value_t = Format::Table)]
    format: Format,
    /// Trust the collection for this command (or set RIGEL_TRUST=1; see `rigel trust`).
    #[arg(long)]
    trust: bool,
    #[command(flatten)]
    policy: crate::cmd_policy::PolicyOpts,
}

#[derive(clap::Args)]
struct QueryArgs {
    #[command(flatten)]
    common: Common,
    /// SQL text. For MongoDB, Redis and DynamoDB connections: `SELECT {"op":...}` for reads or
    /// `UPDATE {"op":...}` for writes (see `--op`).
    #[arg(long, conflicts_with_all = ["file", "op"])]
    sql: Option<String>,
    /// Read SQL from a file (`-` for stdin).
    #[arg(long, conflicts_with = "op")]
    file: Option<PathBuf>,
    /// NoSQL operation (MongoDB `find`, Redis `get`, DynamoDB `query`, ...). The statement is
    /// built for the connection's driver; writes still need `allow_writes` or `--allow-writes`.
    #[arg(long)]
    op: Option<String>,
    /// NoSQL target: Mongo collection, Redis key, DynamoDB table.
    #[arg(long, requires = "op")]
    target: Option<String>,
    /// NoSQL arguments as a JSON value.
    #[arg(long, requires = "op", value_name = "JSON")]
    args: Option<String>,
    /// Bind a positional parameter (repeatable). `null`, `true`/`false`, numbers are typed;
    /// prefix with `s:` to force text.
    #[arg(long = "param", value_name = "VALUE")]
    params: Vec<String>,
    /// Permit writing statements even though the connection file says `allow_writes = false`.
    #[arg(long)]
    allow_writes: bool,
    /// With several statements, print the result of every statement, not just the last.
    #[arg(long)]
    all_results: bool,
}

#[derive(clap::Args)]
struct RunFileArgs {
    #[command(flatten)]
    common: Common,
    /// The `.sql` file (`-` for stdin).
    file: PathBuf,
    /// Keep going after a statement fails (default: stop at the first error).
    #[arg(long)]
    continue_on_error: bool,
    /// Run only these statements (1-based; e.g. `2,4-6`). See them with `--list`.
    #[arg(long, value_name = "LIST")]
    only: Option<String>,
    /// Print the statements with their numbers and lines; run nothing.
    #[arg(long)]
    list: bool,
    /// Permit writing statements even though the connection file says `allow_writes = false`.
    #[arg(long)]
    allow_writes: bool,
}

#[derive(clap::Args)]
struct SchemaArgs {
    #[command(flatten)]
    common: Common,
}

pub async fn run(args: DbArgs, json: bool) -> Result<bool> {
    match args.command {
        DbCommand::List { collection } => list(&collection, json),
        DbCommand::Query(a) => query(*a, json).await,
        DbCommand::RunFile(a) => run_file(*a, json).await,
        DbCommand::Schema(a) => schema(*a, json).await,
    }
}

/// The project's `connections/` folder (holding `databases/`) for the collection at `dir`
/// (ADR 0030). Fails outside a project.
fn connections(dir: &Path) -> Result<std::path::PathBuf> {
    Ok(rigel_model::project::context_for(dir)?.connections_root)
}

fn list(collection: &Path, json: bool) -> Result<bool> {
    let conns = list_connections(&connections(collection)?)?;
    if json {
        let items: Vec<_> = conns
            .iter()
            .map(|(n, c)| {
                json!({
                    "name": n, "kind": c.kind, "host": c.host, "database": c.database,
                    "allow_writes": c.allow_writes,
                })
            })
            .collect();
        crate::json_out::emit("db", true, &items, &[]);
        return Ok(true);
    }
    if conns.is_empty() {
        eprintln!(
            "no connections (add files under {}/databases/)",
            collection.display()
        );
    }
    for (name, c) in conns {
        println!(
            "{name}\t{}\t{}\t{}",
            c.kind,
            c.host.as_deref().or(c.database.as_deref()).unwrap_or("-"),
            if c.allow_writes {
                "read-write"
            } else {
                "read-only"
            }
        );
    }
    Ok(true)
}

/// Open the named connection with variables and secrets resolved.
async fn open(
    c: &Common,
    allow_writes: bool,
    confirm: bool,
) -> Result<(Database, ConnectionConfig)> {
    // A connection file can name any host, ssh bastion and secret: like `rigel run`,
    // nothing is opened from a collection the user has not trusted.
    if crate::cmd_trust::decide(&c.collection, c.trust) != rigel_engine::Trust::Full {
        anyhow::bail!(
            "workspace not trusted: `rigel db` does not open its connections. Trust it with \
             `rigel trust {}` (or pass --trust for this command only)",
            c.collection.display()
        );
    }
    let collection = load_collection(&c.collection)?;
    let file = load_connection(&connections(&c.collection)?, &c.connection)?;

    let mut vars = VariableScopes::default();
    let mut env_name = None;
    let mut env_production = false;
    if let Some(sel) = &c.environment {
        let env = if Path::new(sel).is_file() {
            load_environment(Path::new(sel))?
        } else {
            collection
                .environment(sel)
                .cloned()
                .with_context(|| format!("no environment named {sel:?}"))?
        };
        env_name = Some(env.name.clone());
        env_production = rigel_model::env::is_production_env(&env);
        for v in env.variables.iter().filter(|v| v.enabled) {
            vars.environment.insert(v.key.clone(), v.value.clone());
        }
    }
    for kv in &c.env_vars {
        let (k, v) = kv
            .split_once('=')
            .with_context(|| format!("--env-var expects KEY=VALUE, got {kv:?}"))?;
        vars.environment.insert(k.to_owned(), v.to_owned());
    }

    let root = std::fs::canonicalize(&c.collection)?;
    let scope = rigel_model::project::context_for(&root)?.id;
    let keychain = rigel_secrets::default_store();
    let ctx = ResolveContext {
        vars: &vars,
        store: Some(&*keychain),
        scope: &scope,
        environment: env_name.as_deref(),
    };
    if let Some(why) = file.environment_problem(&c.connection, env_name.as_deref()) {
        bail!("{why}");
    }
    // Safety follows the active environment (ADR 0038): in production every write asks.
    let production = c.production || env_production;
    let mut config = file.clone();
    config.allow_writes |= allow_writes;
    if let Some(t) = c.timeout_ms {
        config.timeout_ms = t;
    }
    if let Some(m) = c.max_rows {
        config.max_rows = m;
    }
    let spec = config.resolve(&ctx)?;
    // The governance policy, as `rigel run` applies it to a connection (RIGEL-AUDIT-094):
    // every host the driver dials, before the password goes there.
    crate::cmd_policy::check_db_connect(
        &c.policy,
        &c.collection,
        &c.connection,
        &spec,
        env_name.as_deref(),
        &collection.meta.name,
    )
    .await?;
    let hook: Option<ConfirmHook> = confirm.then(|| {
        let h: ConfirmHook = Arc::new(prompt_confirm);
        h
    });
    let policy = WritePolicy {
        allow_writes: spec.allow_writes,
        env_is_production: production,
        confirm: hook,
    };
    let mut registry =
        rigel_plugin::manager::registry_with_plugins(&rigel_plugin::PluginStore::default_store());
    rigel_db_nosql::register(&mut registry);
    let db = Database::open(&registry, &spec, policy).await?;
    Ok((db, config))
}

/// Ask on the terminal before a production write; non-interactive runs decline.
fn prompt_confirm(req: &WriteRequest) -> bool {
    if !std::io::stdin().is_terminal() {
        return false;
    }
    eprintln!("PRODUCTION write ({}):\n  {}", req.reason, req.sql);
    eprint!("type 'yes' to run it: ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).is_ok() && line.trim() == "yes"
}

fn parse_param(s: &str) -> DbValue {
    if let Some(t) = s.strip_prefix("s:") {
        return DbValue::Text(t.to_owned());
    }
    match s {
        "null" | "NULL" => return DbValue::Null,
        "true" => return DbValue::Bool(true),
        "false" => return DbValue::Bool(false),
        _ => {}
    }
    if let Ok(i) = s.parse::<i64>()
        && i.to_string() == s
    {
        return DbValue::Int(i);
    }
    if let Ok(f) = s.parse::<f64>()
        && f.is_finite()
        && s.contains(['.', 'e', 'E'])
        && s.chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | 'e' | 'E' | '+'))
    {
        return DbValue::Float(f);
    }
    DbValue::Text(s.to_owned())
}

/// Canonical NoSQL driver name for a connection kind, if it is one.
fn nosql_kind(kind: &str) -> Option<&'static str> {
    match kind.to_ascii_lowercase().as_str() {
        "mongodb" | "mongo" => Some("mongodb"),
        "redis" => Some("redis"),
        "dynamodb" | "dynamo" => Some("dynamodb"),
        _ => None,
    }
}

/// The `SELECT|UPDATE {json}` statement for `--op/--target/--args`.
fn nosql_statement(
    kind: &str,
    op: &str,
    target: Option<&str>,
    args: Option<&str>,
) -> Result<String> {
    let kind = nosql_kind(kind).with_context(|| {
        format!("--op needs a mongodb, redis or dynamodb connection, not {kind:?}")
    })?;
    let mut q = rigel_db_nosql::Query::new(op, target);
    if let Some(a) = args {
        let v: serde_json::Value = serde_json::from_str(a).context("--args is not valid JSON")?;
        q = q.with_args(v);
    }
    Ok(rigel_db_nosql::statement(kind, &q)?)
}

async fn query(args: QueryArgs, json: bool) -> Result<bool> {
    if let Some(op) = &args.op {
        let config = load_connection(
            &connections(&args.common.collection)?,
            &args.common.connection,
        )?;
        let sql = nosql_statement(
            &config.kind,
            op,
            args.target.as_deref(),
            args.args.as_deref(),
        )?;
        return run_statement(&args, sql, json).await;
    }
    let sql = match (&args.sql, &args.file) {
        (Some(s), _) => s.clone(),
        (None, Some(f)) if f == Path::new("-") => {
            let mut s = String::new();
            std::io::stdin().read_to_string(&mut s)?;
            s
        }
        (None, Some(f)) => {
            std::fs::read_to_string(f).with_context(|| format!("reading {}", f.display()))?
        }
        (None, None) => bail!("give the statement with --sql, --file or --op"),
    };
    run_statement(&args, sql, json).await
}

async fn run_statement(args: &QueryArgs, sql: String, json: bool) -> Result<bool> {
    let params: Vec<DbValue> = args.params.iter().map(|p| parse_param(p)).collect();
    let (db, config) = open(&args.common, args.allow_writes, args.common.production).await?;
    let opts = QueryOptions {
        timeout: Duration::from_millis(config.timeout_ms),
        max_rows: config.max_rows,
    };
    // Statements run one by one so later ones see the effects of earlier ones; each is
    // classified on its own by the database's read-only guard.
    let statements = split_statements(&sql, Dialect::for_kind(&config.kind));
    if statements.is_empty() {
        let _ = db.close().await;
        bail!("no SQL statements found");
    }
    if statements.len() > 1 && !params.is_empty() {
        let _ = db.close().await;
        bail!(
            "--param needs a single statement (found {})",
            statements.len()
        );
    }
    let mut results = Vec::with_capacity(statements.len());
    let mut failure = None;
    let sql_driver = nosql_kind(&config.kind).is_none();
    for (n, stmt) in statements.iter().enumerate() {
        let outcome = if sql_driver && rigel_db::script::reports_affected(stmt) {
            let started = std::time::Instant::now();
            db.execute(stmt, &params)
                .await
                .map(|affected| Outcome::Affected {
                    affected,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                })
        } else {
            db.query(stmt, &params, Some(opts)).await.map(Outcome::Rows)
        };
        match outcome {
            Ok(r) => results.push(r),
            Err(e) => {
                failure = Some(if statements.len() > 1 {
                    anyhow::anyhow!("statement {} of {}: {e}", n + 1, statements.len())
                } else {
                    e.into()
                });
                break;
            }
        }
    }
    let _ = db.close().await;
    if let Some(e) = failure {
        return Err(e);
    }
    if args.all_results && results.len() > 1 {
        if json {
            let all: Vec<_> = results.iter().map(outcome_json).collect();
            crate::json_out::emit("db", true, &all, &[]);
        } else {
            for r in &results {
                print_outcome(r, args.common.format)?;
            }
        }
    } else if let Some(result) = results.last() {
        if json {
            crate::json_out::emit("db", true, &outcome_json(result), &[]);
        } else {
            print_outcome(result, args.common.format)?;
        }
    }
    Ok(true)
}

/// What one statement produced: rows, or a count of rows written.
enum Outcome {
    Rows(QueryResult),
    Affected { affected: u64, elapsed_ms: u64 },
}

/// Parse `--only` (1-based, `2,4-6`) into 0-based indexes; every index must exist.
fn parse_only(spec: &str, total: usize) -> Result<Vec<usize>> {
    let mut out = Vec::new();
    for part in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (a, b) = match part.split_once('-') {
            Some((a, b)) => (a.trim(), b.trim()),
            None => (part, part),
        };
        let a: usize = a
            .parse()
            .with_context(|| format!("--only: {part:?} is not a number or range"))?;
        let b: usize = b
            .parse()
            .with_context(|| format!("--only: {part:?} is not a number or range"))?;
        if a == 0 || b < a || b > total {
            bail!("--only: {part:?} is outside 1-{total}");
        }
        out.extend(a - 1..b);
    }
    if out.is_empty() {
        bail!("--only selects no statements");
    }
    Ok(out)
}

/// `rigel db run-file`: preview or run a `.sql` file statement by statement.
async fn run_file(args: RunFileArgs, json: bool) -> Result<bool> {
    let text = if args.file == Path::new("-") {
        let mut s = String::new();
        std::io::stdin().read_to_string(&mut s)?;
        s
    } else {
        std::fs::read_to_string(&args.file)
            .with_context(|| format!("reading {}", args.file.display()))?
    };
    let kind = load_connection(
        &connections(&args.common.collection)?,
        &args.common.connection,
    )?
    .kind;
    let stmts = rigel_db::split_script(&text, Dialect::for_kind(&kind));
    if stmts.is_empty() {
        bail!("no SQL statements found in {}", args.file.display());
    }
    let only = args
        .only
        .as_deref()
        .map(|s| parse_only(s, stmts.len()))
        .transpose()?;
    if args.list {
        if json {
            let all: Vec<_> = stmts
                .iter()
                .enumerate()
                .map(|(i, s)| json!({ "n": i + 1, "line": s.line, "sql": s.sql }))
                .collect();
            crate::json_out::emit("db", true, &all, &[]);
        } else {
            for (i, s) in stmts.iter().enumerate() {
                println!("[{}] line {}: {}", i + 1, s.line, first_line(&s.sql));
            }
        }
        return Ok(true);
    }
    let (db, config) = open(&args.common, args.allow_writes, args.common.production).await?;
    let opts = rigel_db::ScriptOptions {
        on_error: if args.continue_on_error {
            rigel_db::OnError::Continue
        } else {
            rigel_db::OnError::Stop
        },
        only,
        query: Some(QueryOptions {
            timeout: Duration::from_millis(config.timeout_ms),
            max_rows: config.max_rows,
        }),
        sql_driver: nosql_kind(&config.kind).is_none(),
    };
    let outcomes = rigel_db::run_script(&db, &stmts, &opts, None).await;
    let _ = db.close().await;
    let failed = outcomes.iter().filter(|o| o.failed()).count();
    if json {
        let all: Vec<_> = outcomes.iter().map(statement_json).collect();
        let errors: Vec<String> = outcomes
            .iter()
            .filter_map(|o| match &o.status {
                rigel_db::StatementStatus::Failed(e) => {
                    Some(format!("statement {} (line {}): {e}", o.index + 1, o.line))
                }
                _ => None,
            })
            .collect();
        crate::json_out::emit("db", failed == 0, &all, &errors);
    } else {
        for o in &outcomes {
            let st = &stmts[o.index];
            let mark = match &o.status {
                rigel_db::StatementStatus::Failed(_) => "FAIL",
                rigel_db::StatementStatus::Skipped(_) => "skip",
                _ => "ok",
            };
            println!(
                "[{}] {mark:<4} line {:<5} {:>6} ms  {}  {}",
                o.index + 1,
                o.line,
                o.elapsed_ms,
                first_line(&st.sql),
                o.summary()
            );
        }
        let ran = outcomes
            .iter()
            .filter(|o| !matches!(o.status, rigel_db::StatementStatus::Skipped(_)))
            .count();
        eprintln!(
            "{ran} of {} statements run, {failed} failed",
            outcomes.len()
        );
    }
    Ok(failed == 0)
}

/// First line of a statement, cut to 60 characters, for listings.
fn first_line(sql: &str) -> String {
    let l = sql
        .lines()
        .find(|l| !l.trim().is_empty() && !l.trim_start().starts_with("--"))
        .unwrap_or("")
        .trim();
    if l.chars().count() > 60 {
        format!("{}…", l.chars().take(59).collect::<String>())
    } else {
        l.to_owned()
    }
}

fn statement_json(o: &rigel_db::StatementOutcome) -> serde_json::Value {
    use rigel_db::StatementStatus as S;
    let mut v = json!({ "n": o.index + 1, "line": o.line, "elapsed_ms": o.elapsed_ms });
    match &o.status {
        S::Rows(r) => v["result"] = result_json(r),
        S::Affected(n) => v["affected"] = json!(n),
        S::Failed(e) => v["error"] = json!(e),
        S::Skipped(why) => v["skipped"] = json!(why),
    }
    v
}

fn outcome_json(o: &Outcome) -> serde_json::Value {
    match o {
        Outcome::Rows(r) => result_json(r),
        Outcome::Affected {
            affected,
            elapsed_ms,
        } => json!({ "affected": affected, "elapsed_ms": elapsed_ms }),
    }
}

fn print_outcome(o: &Outcome, format: Format) -> Result<()> {
    match o {
        Outcome::Rows(r) => print_result(r, format),
        Outcome::Affected {
            affected,
            elapsed_ms,
        } => {
            if format == Format::Json {
                println!("{}", serde_json::to_string_pretty(&outcome_json(o))?);
            } else {
                eprintln!(
                    "({affected} row{} affected, {elapsed_ms} ms)",
                    if *affected == 1 { "" } else { "s" }
                );
            }
            Ok(())
        }
    }
}

fn result_json(r: &QueryResult) -> serde_json::Value {
    let rows: Vec<serde_json::Value> = r
        .rows
        .iter()
        .map(|row| {
            let mut m = serde_json::Map::new();
            for (c, v) in r.columns.iter().zip(row) {
                m.insert(c.name.clone(), v.to_json());
            }
            serde_json::Value::Object(m)
        })
        .collect();
    json!({
        "columns": r.columns,
        "rows": rows,
        "truncated": r.truncated,
        "elapsed_ms": r.elapsed_ms,
    })
}

fn print_result(r: &QueryResult, format: Format) -> Result<()> {
    match format {
        Format::Json => println!("{}", serde_json::to_string_pretty(&result_json(r))?),
        Format::Csv => {
            let mut w = csv::Writer::from_writer(std::io::stdout().lock());
            w.write_record(r.columns.iter().map(|c| c.name.as_str()))?;
            for row in &r.rows {
                w.write_record(row.iter().map(|v| match v {
                    DbValue::Null => String::new(),
                    other => other.display(),
                }))?;
            }
            w.flush()?;
        }
        Format::Table => {
            print!("{}", render_table(r));
            eprintln!(
                "({} row{}{}, {} ms)",
                r.rows.len(),
                if r.rows.len() == 1 { "" } else { "s" },
                if r.truncated {
                    ", truncated at the row cap"
                } else {
                    ""
                },
                r.elapsed_ms
            );
        }
    }
    Ok(())
}

fn cell(v: &DbValue) -> String {
    let mut s = v.display().replace('\n', "\\n").replace('\t', " ");
    if s.chars().count() > 60 {
        s = s.chars().take(59).collect::<String>() + "…";
    }
    s
}

fn render_table(r: &QueryResult) -> String {
    let header: Vec<String> = r.columns.iter().map(|c| c.name.clone()).collect();
    let body: Vec<Vec<String>> = r
        .rows
        .iter()
        .map(|row| row.iter().map(cell).collect())
        .collect();
    let mut widths: Vec<usize> = header.iter().map(|h| h.chars().count()).collect();
    for row in &body {
        for (i, c) in row.iter().enumerate() {
            if let Some(w) = widths.get_mut(i) {
                *w = (*w).max(c.chars().count());
            }
        }
    }
    let line = |cells: &[String]| {
        let parts: Vec<String> = cells
            .iter()
            .zip(&widths)
            .map(|(c, w)| format!("{c:<w$}", w = *w))
            .collect();
        format!("{}\n", parts.join(" | ").trim_end())
    };
    let mut out = line(&header);
    out.push_str(
        &widths
            .iter()
            .map(|w| "-".repeat(*w))
            .collect::<Vec<_>>()
            .join("-+-"),
    );
    out.push('\n');
    for row in &body {
        out.push_str(&line(row));
    }
    out
}

async fn schema(args: SchemaArgs, json: bool) -> Result<bool> {
    let (db, _) = open(&args.common, false, false).await?;
    let schema = db.schema().await;
    let _ = db.close().await;
    let schema = schema?;
    if json || args.common.format == Format::Json {
        if json {
            crate::json_out::emit("db", true, &schema, &[]);
        } else {
            println!("{}", serde_json::to_string_pretty(&schema)?);
        }
    } else {
        print!("{}", render_schema(&schema));
    }
    Ok(true)
}

fn render_schema(s: &SchemaInfo) -> String {
    let mut out = format!("databases: {}\n", s.databases.join(", "));
    for sc in &s.schemas {
        out.push_str(&format!("\nschema {}\n", sc.name));
        for t in &sc.tables {
            let kind = match t.kind {
                rigel_db::core::TableKind::Table => "table",
                rigel_db::core::TableKind::View => "view",
            };
            out.push_str(&format!("  {kind} {}\n", t.name));
            for c in &t.columns {
                out.push_str(&format!(
                    "    {}{} {}{}{}\n",
                    c.name,
                    if c.primary_key { " [pk]" } else { "" },
                    c.data_type,
                    if c.nullable { "" } else { " not null" },
                    c.default
                        .as_deref()
                        .map_or(String::new(), |d| format!(" default {d}")),
                ));
            }
            for i in &t.indexes {
                out.push_str(&format!(
                    "    index {}{} ({})\n",
                    i.name,
                    if i.unique { " unique" } else { "" },
                    i.columns.join(", ")
                ));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_db::Column;
    use rigel_db::script::reports_affected;

    #[test]
    fn only_ranges_are_one_based_and_checked() {
        assert_eq!(parse_only("2,4-5", 5).unwrap(), vec![1, 3, 4]);
        assert!(parse_only("0", 5).is_err());
        assert!(parse_only("4-9", 5).is_err());
        assert!(parse_only("x", 5).is_err());
        assert_eq!(first_line("-- note\nSELECT 1\nFROM t"), "SELECT 1");
    }

    #[test]
    fn writes_without_returning_report_affected_rows() {
        for sql in [
            "INSERT INTO t VALUES (1)",
            "  update t set a = 1",
            "DELETE FROM t",
            "create table x(a int)",
            "DROP TABLE x",
            "TRUNCATE t",
        ] {
            assert!(reports_affected(sql), "{sql}");
        }
        for sql in [
            "SELECT 1",
            "INSERT INTO t VALUES (1) RETURNING id",
            "DELETE FROM t OUTPUT deleted.id",
            "WITH x AS (SELECT 1) SELECT * FROM x",
            "SELECT {\"op\":\"get\"}",
            "",
        ] {
            assert!(!reports_affected(sql), "{sql}");
        }
        // A column merely named like the keyword does not count.
        assert!(reports_affected("UPDATE t SET returning_customer = true"));
    }

    #[test]
    fn params_are_typed() {
        assert_eq!(parse_param("42"), DbValue::Int(42));
        assert_eq!(parse_param("007"), DbValue::Text("007".into()));
        assert_eq!(parse_param("1.5"), DbValue::Float(1.5));
        assert_eq!(parse_param("null"), DbValue::Null);
        assert_eq!(parse_param("true"), DbValue::Bool(true));
        assert_eq!(parse_param("s:42"), DbValue::Text("42".into()));
        assert_eq!(parse_param("ada"), DbValue::Text("ada".into()));
        assert_eq!(parse_param("1-2"), DbValue::Text("1-2".into()));
    }

    #[test]
    fn table_rendering_aligns_columns() {
        let r = QueryResult {
            columns: vec![
                Column {
                    name: "id".into(),
                    type_name: "INT".into(),
                },
                Column {
                    name: "name".into(),
                    type_name: "TEXT".into(),
                },
            ],
            rows: vec![
                vec![DbValue::Int(1), DbValue::Text("ada".into())],
                vec![DbValue::Int(22), DbValue::Null],
            ],
            truncated: false,
            elapsed_ms: 1,
        };
        assert_eq!(
            render_table(&r),
            "id | name\n---+-----\n1  | ada\n22 | NULL\n"
        );
        let j = result_json(&r);
        assert_eq!(j["rows"][0]["name"], "ada");
        assert!(j["rows"][1]["name"].is_null());
    }
}
