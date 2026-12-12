# databricks-sim: Databricks on your laptop, for Rigel tests

Databricks has no local edition. This is a small stand-in: a Python server that answers the
Databricks REST APIs Rigel's validation tests call, in Databricks' JSON format, with the data in
[DuckDB](https://duckdb.org). It lets the Databricks validation protocol
(`examples/validation-databricks`) run offline, on a laptop or in CI, with no account and no cost.

**It is a test double, not Databricks.** It shows that Rigel and your tests work: requests,
auth, assertions, traceability, evidence. It does not show that Databricks behaves the same.
Run the same tests against a real workspace (the free edition is enough) before relying on
them; only the environment changes (`-e local` here, `-e qa` there).

## Start it

```sh
scripts/test-services.sh up databricks      # Docker, port 18180
# or without Docker:
pip install duckdb && python3 testenv/databricks-sim/server.py --port 18180
```

## Run the Databricks protocol against it

```sh
cd examples/validation-databricks
export RIGEL_SECRET_DATABRICKS_TOKEN=sim-validator-token
export RIGEL_SECRET_DATABRICKS_RESTRICTED_TOKEN=sim-restricted-token
rigel run collections/databricks -e local --trust            # 16 checks pass
rigel protocol run . --env local --tester "Your Name" --trust   # evidence folder
```

Switch the data to see every check fail for the right reason, then switch back:

```sh
curl -X POST -d '{"seed":"broken"}' http://127.0.0.1:18180/sim/reset   # 6 checks fail
curl -X POST -d '{"seed":"good"}'   http://127.0.0.1:18180/sim/reset
```

`broken` has one defect per requirement: a duplicate `batch_id`, a null `released_by`, a blank
`created_by`, a row lost between raw and curated, a load two days old, and a paused job.

## What it answers

| Endpoint | Notes |
|---|---|
| `POST /api/2.0/sql/statements` | `INLINE` + `JSON_ARRAY` only. Values are strings, as in Databricks. `wait_timeout` `0s` (then poll) or `5s`-`50s`; `on_wait_timeout` `CANCEL` or `CONTINUE`. Named `parameters` (`:name` markers). |
| `GET /api/2.0/sql/statements/{id}` | Poll a statement started with `wait_timeout: "0s"` or `CONTINUE`. |
| `POST /api/2.0/sql/statements/{id}/cancel` | |
| `GET /api/2.1/jobs/get?job_id=` | Jobs from `seed/<seed>.jobs.json`. |
| `GET /api/2.1/unity-catalog/tables/{full_name}` | Columns, types and nullability from DuckDB. |
| `GET /sim/health`, `POST /sim/reset` | Stand-in only. `reset` has no auth: the port is bound to 127.0.0.1. |

Tokens map to principals in `sim.json`, each with `read` and `write` grants (glob patterns on
`catalog.schema.table`):

| Token (throwaway) | Principal | Grants |
|---|---|---|
| `sim-validator-token` | validation-sp | read `gxp.*` |
| `sim-restricted-token` | no-grants-sp | none: every table query FAILS with `PERMISSION_DENIED` |
| `sim-loader-token` | etl-sp | read `gxp.*`, write `gxp.raw.*`, `gxp.mes.*` |

No token, or an unknown one: HTTP 401.

### Testing slow queries

A statement containing `/* sim:delay_s=N */` takes N seconds (at most 120). With
`wait_timeout: "5s"` and `on_wait_timeout: "CANCEL"` it ends `CANCELED`, so a timeout check has a
failing case too.

## Differences from Databricks

- SQL is DuckDB's, with a few Databricks forms translated: `<catalog>.information_schema.*`,
  `current_timestamp()`, `:name` parameters and backtick identifiers. Spark-only SQL
  (`DESCRIBE HISTORY`, `OPTIMIZE`, Delta time travel, `SHOW GRANTS`, ...) is not supported and
  answers `FAILED`.
- Grants are checked on the three-part table names in the statement, not by a query planner.
- Error codes and messages follow Databricks' shapes but not every wording.
- No `EXTERNAL_LINKS`, Arrow, chunking, warehouses API, clusters, notebooks or DBFS.
- Data is in memory and resets on restart or `POST /sim/reset`.

## Add your own data

Put `seed/<name>.sql` (DuckDB SQL; the `gxp` catalog is attached, create schemas and tables in
it) and optionally `seed/<name>.jobs.json`, then `POST /sim/reset {"seed": "<name>"}`. More
catalogs: list them in `sim.json` under `catalogs`.
