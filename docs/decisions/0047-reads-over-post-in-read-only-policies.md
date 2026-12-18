# 0047: Reads sent as POST: classified by content, not by method

- Status: proposed
- Date: 2026-12-16
- Builds on: 0041 (validation against production stays read-only)

## Context

A `read_only` policy rule allows only `GET`, `HEAD` and `OPTIONS`
(`READ_METHODS` in `crates/rigel-policy/src/model.rs`). Agent writes need a person's OK, and
"write" means a data-changing method (docs/ai.md). Both judge an HTTP request by its **method**.

Many read-only operations are sent as POST:

- **SQL over HTTP:** the platforms ADR 0041 names for validation all take a `SELECT` in a POST
  body: Databricks SQL Statement Execution, Snowflake SQL API, Athena `StartQueryExecution`,
  the Redshift Data API.
- **GraphQL:** queries are POSTs. RIGEL-AUDIT-083 already special-cases the schema fetch.
- **Search:** Elasticsearch and OpenSearch `_search`, and many vendor "query" and "export"
  endpoints.
- **Asynchronous read jobs:** for example, starting a metadata scan whose result is fetched
  later.

So a validation protocol against production, which must be read-only, either cannot run its
`SELECT` checks, or has to give up `read_only` altogether. Database connections do not have
this problem: the SQL classifier (`crates/rigel-db/src/classify.rs`) decides read or write by
the statement.

## Decision

1. **Classify by content where a standard defines it.** Built-in, audited classifiers:
   - **GraphQL:** the operation type in the body. `query` is a read; `mutation` and
     `subscription` are writes. A document with several operations counts as a write if any
     operation is one.
   - **SQL over HTTP:** for declared API shapes (Databricks, Snowflake, Athena, Redshift Data),
     the statement is taken from the documented JSON field and run through the existing SQL
     classifier. A read is a POST whose statement the classifier calls read-only.
   
   Anything a classifier cannot parse is a **write** (fail closed).
2. **Declared read endpoints only from a policy at the level that set `read_only`.** For POSTs
   no classifier understands (search, scan jobs), a policy may list them:
   ```toml
   [[read_requests]]
   id = "es-search"
   methods = ["POST"]
   hosts = ["search.internal.example"]
   paths = ["/*/_search"]
   ```
   Policies only restrict (docs/policy.md), and treating a POST as a read loosens a
   `read_only` rule. So a `read_requests` entry counts only when it comes from the same or a
   higher level than the rule it relaxes.
   - Collection files, environment files and agents can never declare one.
   - Project-level `.rigel/policy.toml` can declare one only for its own project-level rules.
3. **Recorded:** every request that was allowed as a read despite its method carries the reason
   (`graphql:query`, `sql:select`, `policy:<id>`) in the run result, the policy decision log and
   protocol evidence.

## Agent support (MCP)

- **Approval prompts:** a POST classified as a read is shown as a read, with its reason. It
  needs no write approval, so an agent can run a production `SELECT` check with the same rules
  as a `GET`.
- **Tool responses:** `validate` and the run tools tell the agent why a POST was refused
  ("not classifiable as a read; ask an administrator for a `read_requests` entry"), so it does
  not retry or work around the refusal.

## Consequences

- ADR 0041's data platforms become usable under a production `read_only` rule over their
  HTTP APIs, as the ADR intended.
- **Maintenance:** classifiers for vendor API shapes are code. Each one names the API version
  it parses, and a shape change fails closed (treated as a write) rather than open.
- **Audit:** RIGEL-AUDIT-083's GraphQL special case folds into the general classifier.
