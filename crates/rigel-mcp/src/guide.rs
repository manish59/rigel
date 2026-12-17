//! The `validation_guide` prompt: how an AI assistant builds a validation protocol for a data
//! platform with Rigel (ADR 0041). Every example request below is parsed by a test through
//! `rigel-model`, so the guide cannot drift from the file format.

/// The validation guide for protocols (`docs/validation.md`) as an MCP resource.
pub const VALIDATION_DOC: &str = include_str!("../../../docs/validation.md");
/// URI of [`VALIDATION_DOC`].
pub const VALIDATION_URI: &str = "rigel://docs/validation";

/// Platforms the guide has examples for.
pub const PLATFORMS: &[&str] = &["databricks", "aws", "snowflake", "postgres", "mysql"];

/// A request or connection file shown in the guide.
pub struct Example {
    /// File name under the project (`.req.toml` items, or a connection file).
    pub file: &'static str,
    /// File text.
    pub text: &'static str,
}

const DATABRICKS: &[Example] = &[Example {
    file: "collections/databricks/oq/01-no-duplicate-orders.req.toml",
    text: r#"name = "No duplicate order_id in sales.orders"
method = "POST"
url = "https://{{databricks_host}}/api/2.0/sql/statements"

[auth]
type = "bearer"
token = "{{databricks_token}}"       # secret = true in every environment, never the value

[body]
type = "json"
text = '''
{
  "warehouse_id": "{{databricks_warehouse_id}}",
  "statement": "SELECT COUNT(*) - COUNT(DISTINCT order_id) AS dupes FROM main.sales.orders",
  "wait_timeout": "30s",
  "on_wait_timeout": "CANCEL"
}
'''

[scripts.tests]
lang = "python"
code = '''
@rigel.test("statement succeeded")
def _():
    assert rigel.response.code == 200, rigel.response.text()
    assert rigel.response.json()["status"]["state"] == "SUCCEEDED"

@rigel.test("no duplicate order ids")
def _():
    assert rigel.response.json()["result"]["data_array"][0][0] == "0"
'''

[validation]
verifies = ["REQ-001"]
risk = "high"
phase = "OQ"
expected = "The query returns 0: no two rows share an order_id."
"#,
}];

const AWS: &[Example] = &[
    Example {
        file: "collections/aws/oq/01-athena-start.req.toml",
        text: r#"name = "Athena: start the duplicate-order query"
seq = 1
method = "POST"
url = "https://athena.{{aws_region}}.amazonaws.com/"

[[headers]]
key = "X-Amz-Target"
value = "AmazonAthena.StartQueryExecution"

[[headers]]
key = "Content-Type"
value = "application/x-amz-json-1.1"

[auth]
type = "aws_sigv4"
access_key = "{{aws_access_key_id}}"
secret_key = "{{aws_secret_access_key}}"
region = "{{aws_region}}"
service = "athena"

[body]
type = "raw"
text = '''
{
  "QueryString": "SELECT count(*) - count(DISTINCT order_id) AS dupes FROM sales.orders",
  "WorkGroup": "{{athena_workgroup}}"
}
'''

[[extract]]
name = "athena_query_id"
from = "json"
path = "QueryExecutionId"

[scripts.tests]
lang = "python"
code = '''
@rigel.test("query accepted")
def _():
    assert rigel.response.code == 200, rigel.response.text()
    assert "QueryExecutionId" in rigel.response.json()
'''

[validation]
verifies = ["REQ-001"]
risk = "high"
phase = "OQ"
expected = "Athena accepts the query."
"#,
    },
    Example {
        file: "collections/aws/oq/02-athena-result.req.toml",
        text: r#"name = "Athena: no duplicate order_id"
seq = 2
method = "POST"
url = "https://athena.{{aws_region}}.amazonaws.com/"

[[headers]]
key = "X-Amz-Target"
value = "AmazonAthena.GetQueryResults"

[[headers]]
key = "Content-Type"
value = "application/x-amz-json-1.1"

[auth]
type = "aws_sigv4"
access_key = "{{aws_access_key_id}}"
secret_key = "{{aws_secret_access_key}}"
region = "{{aws_region}}"
service = "athena"

[body]
type = "raw"
text = '{"QueryExecutionId": "{{athena_query_id}}"}'

[scripts.tests]
lang = "python"
code = '''
# Row 0 is the header row; the first data row is row 1. If the query is still RUNNING the
# call answers 400 InvalidRequestException: put a GetQueryExecution step with
# rigel.eventually(...) in front of this one for long queries.
@rigel.test("no duplicate order ids")
def _():
    rows = rigel.response.json()["ResultSet"]["Rows"]
    assert rows[1]["Data"][0]["VarCharValue"] == "0", rows[1]
'''

[validation]
verifies = ["REQ-001"]
risk = "high"
phase = "OQ"
expected = "The query returns 0: no two rows share an order_id."
"#,
    },
    Example {
        file: "collections/aws/oq/03-redshift-execute.req.toml",
        text: r#"name = "Redshift Data API: run the row-count query"
seq = 3
method = "POST"
url = "https://redshift-data.{{aws_region}}.amazonaws.com/"

[[headers]]
key = "X-Amz-Target"
value = "RedshiftData.ExecuteStatement"

[[headers]]
key = "Content-Type"
value = "application/x-amz-json-1.1"

[auth]
type = "aws_sigv4"
access_key = "{{aws_access_key_id}}"
secret_key = "{{aws_secret_access_key}}"
region = "{{aws_region}}"
service = "redshift-data"

[body]
type = "raw"
text = '''
{
  "ClusterIdentifier": "{{redshift_cluster}}",
  "Database": "{{redshift_database}}",
  "DbUser": "{{redshift_db_user}}",
  "Sql": "SELECT count(*) FROM sales.orders"
}
'''

[[extract]]
name = "redshift_statement_id"
from = "json"
path = "Id"

[scripts.tests]
lang = "python"
code = '''
# Then call RedshiftData.DescribeStatement ({"Id": "{{redshift_statement_id}}"}) until
# Status is FINISHED, and RedshiftData.GetStatementResult for the rows.
@rigel.test("statement accepted")
def _():
    assert rigel.response.code == 200, rigel.response.text()
'''

[validation]
verifies = ["REQ-002"]
risk = "medium"
phase = "IQ"
expected = "Redshift accepts the statement."
"#,
    },
];

const SNOWFLAKE: &[Example] = &[Example {
    file: "collections/snowflake/oq/01-no-duplicate-orders.req.toml",
    text: r#"name = "No duplicate order_id in SALES.ORDERS"
method = "POST"
url = "https://{{snowflake_account}}.snowflakecomputing.com/api/v2/statements"

[[headers]]
key = "Authorization"
value = "Bearer {{snowflake_token}}"   # a key-pair JWT or an OAuth token; secret = true

[[headers]]
key = "X-Snowflake-Authorization-Token-Type"
value = "{{snowflake_token_type}}"     # KEYPAIR_JWT or OAUTH: a plain (secret = false) variable

[body]
type = "json"
text = '''
{
  "statement": "SELECT COUNT(*) - COUNT(DISTINCT order_id) AS dupes FROM SALES.PUBLIC.ORDERS",
  "timeout": 60,
  "warehouse": "{{snowflake_warehouse}}",
  "role": "{{snowflake_role}}"
}
'''

[scripts.tests]
lang = "python"
code = '''
@rigel.test("no duplicate order ids")
def _():
    assert rigel.response.code == 200, rigel.response.text()
    assert rigel.response.json()["data"][0][0] == "0"
'''

[validation]
verifies = ["REQ-001"]
risk = "high"
phase = "OQ"
expected = "The query returns 0: no two rows share an order_id."
"#,
}];

const POSTGRES: &[Example] = &[
    Example {
        file: "connections/databases/warehouse-pg.toml",
        text: r#"kind = "postgres"
host = "{{pg_host}}"
port = 5432
database = "sales"
user_var = "PG_USER"
password_var = "PG_PASSWORD"
# Read-only by default: never set allow_writes for a validation protocol.
"#,
    },
    Example {
        file: "collections/postgres/oq/01-no-duplicate-orders.req.toml",
        text: r#"name = "No duplicate order_id in orders"
kind = "db"

[db]
connection = "warehouse-pg"
sql = "SELECT count(*) - count(DISTINCT order_id) AS dupes FROM orders WHERE created_at >= $1"
params = ["{{window_start}}"]

[scripts.tests]
lang = "python"
code = '''
@rigel.test("no duplicate order ids")
def _():
    rows = rigel.response.json()["rows"]
    assert int(rows[0]["dupes"]) == 0, rows
'''

[validation]
verifies = ["REQ-001"]
risk = "high"
phase = "OQ"
expected = "The query returns 0: no two rows share an order_id."
"#,
    },
];

const MYSQL: &[Example] = &[
    Example {
        file: "connections/databases/warehouse-mysql.toml",
        text: r#"kind = "mysql"
host = "{{mysql_host}}"
port = 3306
database = "sales"
user_var = "MYSQL_USER"
password_var = "MYSQL_PASSWORD"
"#,
    },
    Example {
        file: "collections/mysql/oq/01-orders-have-customers.req.toml",
        text: r#"name = "Every order has a customer"
kind = "db"

[db]
connection = "warehouse-mysql"
sql = "SELECT COUNT(*) AS orphans FROM orders o LEFT JOIN customers c ON c.id = o.customer_id WHERE c.id IS NULL AND o.region = ?"
params = ["{{region}}"]

[scripts.tests]
lang = "python"
code = '''
@rigel.test("no orphan orders")
def _():
    rows = rigel.response.json()["rows"]
    assert int(rows[0]["orphans"]) == 0, rows
'''

[validation]
verifies = ["REQ-003"]
risk = "medium"
phase = "OQ"
expected = "No order points at a missing customer."
"#,
    },
];

/// The examples shown for `platform` (lowercase), or `None` for an unknown platform.
pub fn examples(platform: &str) -> Option<&'static [Example]> {
    match platform {
        "databricks" => Some(DATABRICKS),
        "aws" => Some(AWS),
        "snowflake" => Some(SNOWFLAKE),
        "postgres" => Some(POSTGRES),
        "mysql" => Some(MYSQL),
        _ => None,
    }
}

fn notes(platform: &str) -> &'static str {
    match platform {
        "databricks" => {
            "Databricks: use the SQL Statement Execution API. POST /api/2.0/sql/statements with \
             `warehouse_id`, `statement` and `wait_timeout` (5s to 50s; `on_wait_timeout = \
             \"CANCEL\"` stops a slow query instead of leaving it running). Authenticate with a \
             personal access token or an OAuth token as a bearer variable. A finished statement \
             answers `status.state = SUCCEEDED` and `result.data_array` (rows of strings). Check \
             tables, schemas, grants and jobs with SELECT on `information_schema` and with \
             SHOW/DESCRIBE statements; `GET /api/2.1/jobs/get?job_id=` and \
             `GET /api/2.0/unity-catalog/tables/{full_name}` are read-only too."
        }
        "aws" => {
            "AWS: every call is an HTTPS POST signed with SigV4 (`[auth] type = \"aws_sigv4\"`, \
             keys as variables). Athena uses the JSON 1.1 protocol: header `X-Amz-Target: \
             AmazonAthena.StartQueryExecution` (then `GetQueryExecution` until State is \
             SUCCEEDED, then `GetQueryResults`; the first result row is the header). Redshift \
             Data API: `RedshiftData.ExecuteStatement` (returns `Id`), `DescribeStatement` until \
             Status is FINISHED, then `GetStatementResult`. Put the Id in `[[extract]]` so later \
             steps use `{{id}}`. Glue, S3 and IAM checks are read-only GET/List/Get calls on the \
             service's own endpoint."
        }
        "snowflake" => {
            "Snowflake: the SQL API. POST /api/v2/statements with `statement`, `timeout`, \
             `warehouse`, `role`. Authenticate with a key-pair JWT (header \
             `X-Snowflake-Authorization-Token-Type`, KEYPAIR_JWT) or an OAuth token (OAUTH); put the \
             token in a secret variable and the token type in a plain variable \
             (`snowflake_token_type`, secret = false) so the secret scanner does not flag it. A finished statement answers 200 with `data` (rows of \
             strings); a long one answers 202 with a `statementHandle` to poll at \
             GET /api/v2/statements/{handle}."
        }
        "postgres" | "mysql" => {
            "Postgres/MySQL: use a Rigel database connection (connections/databases/<name>.toml, \
             credentials only through `user_var` / `password_var`) and a `kind = \"db\"` item. \
             Values go in `params` with the driver's placeholder ($1 for PostgreSQL, ? for MySQL), \
             never as `{{variables}}` inside `sql`. The result is \
             `{\"rows\": [{...}], \"count\": N}` in `rigel.response.json()`. Connections are \
             read-only unless `allow_writes = true`: never set it for a protocol. For a \
             cross-service check (API then database) use create_cross_test."
        }
        _ => "",
    }
}

/// The text of the `validation_guide` prompt for `platform`, with the user's own description of
/// the system when given. `Err` names the supported platforms.
/// The reports part of the validation guide (ADR 0045); the example template follows it.
const REPORTS_GUIDE: &str = "## Reports (PDF)\n\
     * A test script hands computed findings to the report with \
     `rigel.evidence.publish(key, value)` (JavaScript or Python; `pm.evidence.publish` is the \
     same): a JSON value stored under the step's `published` in evidence.json, secrets masked, \
     hashed with the rest. Keys: 1-64 characters of A-Z a-z 0-9 _ . -; at most 256 KiB per step \
     (beyond that the script errors and the step fails). Example: \
     `rigel.evidence.publish(\"rule.R-7\", {ok: true, checked: rows.length})`.\n\
     * render_report (or `rigel protocol report <evidence> [--template reports/<name>.typ] \
     [--pdfa]`) renders a PDF with Typst and adds it to the evidence folder through its change \
     history; it never changes a result. Without a template it renders the built-in report.\n\
     * Project templates are `reports/<name>.typ`, reviewed in the pull request; everything \
     under `reports/` is in the freeze digest. A template reads `json(\"evidence.json\")`, the \
     captures and screenshots it names, and files next to the template (no `..`, no symlinks, \
     no network, no `@preview` packages: vendor one next to the template). `sys.inputs` has \
     `evidence-sha256`, `verdict` (pass|fail|incomplete), `verdict-text`, `freeze-line`, \
     `frozen`, `scope`, `rigel-version`, `template`. Only the bundled font (Libertinus Serif) \
     is available; the date is the run's end time, so the same inputs give the same bytes. \
     Typst errors come back as `reports/<name>.typ:line:column: error: ...`.\n\
     * A complete template:\n```typst\n";

pub fn validation_guide(platform: &str, system: Option<&str>) -> Result<String, String> {
    let platform = platform.trim().to_ascii_lowercase();
    let exs = examples(&platform).ok_or_else(|| {
        format!(
            "unknown platform {platform:?}; use one of: {}",
            PLATFORMS.join(", ")
        )
    })?;
    let mut t = String::new();
    t.push_str(
        "You are building a validation protocol (GxP / SOX style) for a data platform, as plain \
         files a person reviews in a git pull request. Rigel runs them and writes the evidence. \
         You never run production writes, and a human approves everything.\n\n",
    );
    if let Some(s) = system.map(str::trim).filter(|s| !s.is_empty()) {
        t.push_str(&format!("The user describes the system as: {s}\n\n"));
    }
    t.push_str(&format!("Platform: {platform}.\n\n"));
    t.push_str(
        "## Order of work\n\
         0. If the tools say there is no Rigel project yet, call create_project first (it makes \
         the project and a first collection in this folder, and the session switches to it).\n\
         1. Read the user's repository and infrastructure code first (SQL, dbt, Terraform, job \
         definitions, grants, docs). Call project_overview and read rigel://docs/file-format and \
         rigel://docs/validation. Call list_requirements: do not duplicate what exists.\n\
         2. Draft the requirements: one sentence each, testable, ids REQ-001, REQ-002 ... with a \
         risk (high = harm to patients, money or compliance if it fails). Call add_requirement \
         for each. The user's own wording and source documents beat your guesses: put the \
         document and section in `source`.\n\
         3. Write tests linked to them with create_test_case (automated) or create_test_case \
         with `instructions` (a manual step for what only a person can check). Every test needs \
         `validation`: `verifies` (requirement ids), `phase`, `expected` (what a pass looks like, \
         in plain English), and optionally `risk`. Every high-risk requirement needs an \
         automated test, not only a manual one. A cross-service test (create_cross_test with \
         `validation`) carries the links on every step, so any failing step fails the \
         requirement; traceability counts each step as a test. Put IQ tests, then OQ, then PQ in folders named \
         `01-iq`, `02-oq`, `03-pq` and call set_folder_order (or pass `folder_order` to the create \
         tools) so the protocol runs them in that order.\n\
         4. Call traceability: every requirement covered, no problems. Call validate, and run \
         one test at a time with `run` against a non-production environment to see that it \
         can pass; use `prove` to see that it can fail.\n\
         5. Stop. Tell the user to review the files and open a pull request. Only after it is \
         merged do they run `rigel protocol run <project> --env <env> --tester \"Name\"`; \
         run_protocol is available to you only in a trusted project and only with the user's \
         approval in this chat. Never delete requirements: removing one is a human decision.\n\n\
         ## Phases\n\
         * IQ (installed and configured): the tables, schemas, views, jobs, warehouses, roles \
         and permissions exist as specified (information_schema lookups, SHOW/DESCRIBE, \
         read-only API GETs).\n\
         * OQ (works as specified): transformations give the right numbers, constraints hold \
         (no duplicate keys, no nulls where forbidden, referential integrity), reconciliations \
         match between source and target, access controls deny (a role without the grant must \
         get an error: assert the refusal).\n\
         * PQ (works under real conditions): row counts and totals at production volume, \
         freshness and timeliness (the latest load is newer than the agreed window), job \
         durations within limits. Keep these cheap: aggregate in SQL, do not pull rows.\n\n\
         ## Safety rules\n\
         * SELECT-only. No INSERT, UPDATE, DELETE, MERGE, DDL or GRANT, and never write to \
         production. Rigel refuses writes on production environments and on connections without \
         `allow_writes`; do not try to get around it.\n\
         * Secrets only as `{{variables}}` from the environments (secret = true, empty value) \
         or the vault. A literal token, password or key in any file is refused, and would be \
         a finding in review.\n\
         * Keep result sets small: aggregate (COUNT, SUM, MIN/MAX of a date) and assert on the \
         number. Evidence stores what each step returned.\n\
         * Anything that changes data and that you start outside run_protocol (POST, PUT, PATCH, \
         DELETE, a database write, a message publish) is put to the user as a question first; \
         explore with GET and read-only queries. If the client cannot ask, the call is refused \
         and the user may start the server with `--allow-agent-writes`. A folder run asks once \
         and says how many writes it contains. `send_request` sends one request that is not \
         saved; `delete_item` removes a test file or folder you made by mistake.\n\
         * A request body is a `[body]` table with `type` (`json`, `raw`, `form_urlencoded`, \
         ...) and the payload in `text`: `text = '''...'''`. There is no `content` field.\n\
         * Order inside a folder: sub-folders (`folder.toml` `seq`) and items (`seq`) share ONE \
         ordering, sorted by `seq` and then by name, so a folder with seq 2 runs after an item \
         with seq 1 and before an item with seq 3.\n\
         * Say plainly in `expected` what a reviewer should see. A test that asserts nothing is \
         flagged by summarize.\n\n",
    );
    t.push_str(REPORTS_GUIDE);
    t.push_str(rigel_assure::report_pdf::EXAMPLE_TEMPLATE);
    t.push_str("```\n\n");
    t.push_str("## How to call this platform\n");
    t.push_str(notes(&platform));
    t.push_str("\n\n## Examples (adapt names; they validate as written)\n");
    for e in exs {
        t.push_str(&format!("\n`{}`:\n```toml\n{}```\n", e.file, e.text));
    }
    if platform == "postgres" || platform == "mysql" {
        t.push_str(
            "\nThe connection file is created by the user or with the Rigel app; reference it \
             by file name in `connection`. Check it exists with project_overview.\n",
        );
    }
    Ok(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::{Request, RequestKind};

    #[test]
    fn reports_are_documented_with_the_same_example_template() {
        let ex = rigel_assure::report_pdf::EXAMPLE_TEMPLATE;
        let g = validation_guide("postgres", None).unwrap();
        assert!(g.contains("rigel.evidence.publish") && g.contains("render_report"));
        assert!(g.contains(ex), "the guide lost the example template");
        assert!(
            VALIDATION_DOC.contains(ex),
            "docs/validation.md differs from report_example.typ"
        );
    }

    #[test]
    fn every_example_parses_through_the_model() {
        for p in PLATFORMS {
            let exs = examples(p).unwrap();
            assert!(!exs.is_empty(), "{p}");
            for e in exs {
                if e.file.starts_with("connections/") {
                    let t: toml::Table =
                        e.text.parse().unwrap_or_else(|x| panic!("{}: {x}", e.file));
                    assert!(t.contains_key("kind"), "{}", e.file);
                    continue;
                }
                let r: Request =
                    toml::from_str(e.text).unwrap_or_else(|x| panic!("{}: {x}", e.file));
                let v = r
                    .validation
                    .unwrap_or_else(|| panic!("{} has no [validation]", e.file));
                assert!(!v.verifies.is_empty() && v.phase.is_some() && v.expected.is_some());
                assert!(r.scripts.tests.is_some(), "{} asserts nothing", e.file);
                if e.file.contains("postgres") || e.file.contains("mysql") {
                    assert_eq!(r.kind, RequestKind::Db);
                    let db = r.db.unwrap();
                    assert_eq!(db.params.len(), 1);
                } else {
                    assert!(r.url.starts_with("https://"), "{}", e.file);
                }
            }
        }
    }

    #[test]
    fn guide_names_the_rules_and_rejects_unknown_platforms() {
        let g = validation_guide("Databricks", Some("orders lakehouse")).unwrap();
        for needle in [
            "orders lakehouse",
            "SELECT-only",
            "REQ-001",
            "wait_timeout",
            "IQ (installed",
            "pull request",
        ] {
            assert!(g.contains(needle), "{needle}");
        }
        assert!(
            validation_guide("oracle", None)
                .unwrap_err()
                .contains("databricks")
        );
        assert!(
            validation_guide("aws", None)
                .unwrap()
                .contains("AmazonAthena.StartQueryExecution")
        );
    }
}
