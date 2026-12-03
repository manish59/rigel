# Mock from OpenAPI + record mode

Catalog rows: `api.mock-openapi`, `api.mock-record` (`docs/features.toml`).

## Goal

1. **Mock from a spec.** Importing an OpenAPI 3.x / Swagger 2.0 document turns every
   documented response into a saved example on its request: the spec's `example` /
   `examples` (media type, `$ref`'d `components/examples`, Swagger 2 `examples`), else a
   body generated from the schema (deterministic; `readOnly` kept, `writeOnly` dropped).
   The existing mock then serves the imported collection unchanged.
   `rigel mock --spec <file>` serves a spec directly; `--validate` checks each incoming
   request against the spec (parameters, required body, JSON body schema) and answers
   `400 application/problem+json` when it does not match. Clients pick a response with
   `Prefer: code=404` / `Prefer: example=<name>` (Prism-compatible).
2. **Record mode.** `rigel mock record <collection> [-e env]` runs the collection once
   against the real API and saves each response as an example (`Recorded <status>`,
   replaced on re-record) on its request file; `rigel mock <collection>` then serves it
   offline. Recorded examples never hold secrets: `Authorization`, `Cookie`, `Set-Cookie`
   and other credential headers are dropped or redacted, secret variable values and
   credential header values seen on the wire are masked in bodies, and anything the
   secret scanner flags is replaced with `[REDACTED]`.

3. **Mock from any file** (scope addition, `api.mock-from-file`). `rigel mock --from <file|dir>`
   detects OpenAPI (YAML/JSON), Postman v2.0/v2.1, HAR, other importable formats or a Rigel
   collection folder (`rigel_mock::source::load`, in memory, nothing written). Postman saved
   responses and HAR responses (new in the HAR importer; credential headers dropped) become
   examples; HTTP requests still without one answer a generated `200` (empty body, or the
   request's JSON body echoed for POST/PUT/PATCH) and are listed on start. The route table
   (method, path, example, status) prints to stdout. Matching: `:id`, `{id}`, `{{var}}`
   segments match any segment; `x-rigel-example: <name>` or `Prefer: example=` / `code=`
   pick an example, else 2xx first, then declaration order. `--validate` works with an
   OpenAPI `--from`.

Desktop: the Mock servers window gains "Mock from file…" (picker for a file or folder,
format detected, starts at once, shows the URL and route table), a "Validate" switch (OpenAPI sources only)
and a "Record" action that records the open collection with the environment picked
beside it (no host.rs change needed) and reloads the routes.

## Files owned

- `crates/rigel-import/src/openapi.rs`, `crates/rigel-import/tests/openapi_examples.rs`,
  `crates/rigel-import/src/har.rs` (responses -> examples)
- `crates/rigel-mock/src/source.rs`, `crates/rigel-mock/tests/from_file.rs`,
  `crates/rigel-mock/tests/fixtures/{pets.postman.json,shop.har}`
- `crates/rigel-mock/**` (new modules `validate.rs`, `record.rs`; `Cargo.toml` adds the
  workspace crates `rigel-engine`, `rigel-import` and `rigel-secretscan`, no external deps)
- `crates/rigel-cli/src/cmd_mock.rs`, `crates/rigel-cli/tests/e2e_mock_spec.rs` (new), and
  the `Mock` doc comment + dispatch line in `main.rs` (`run` now takes `json`, returns `bool`)
- `apps/rigel-desktop/src/panels/traffic/mock.rs`, mock tests in
  `apps/rigel-desktop/src/e2e_tests/traffic.rs`
- `docs/features.toml` (the two rows), `docs/PROJECT_AUDIT.md` (crate row),
  `docs/testing-guide.md` (section 12)

## Contracts used, not changed

- `rigel_engine::contract::ContractChecker` (request validation goes through
  `rigel_spec::contract::SpecContract`; only `Side::Request` violations count).
- `RunOptions::contract` is the record hook: a checker that never reports, only copies
  each exchange. Sequential runs only (record forces `parallel = 0`).
- `rigel_model::Example`, `fs::save_request`.

## Tests

- Importer: media-type example, `$ref`'d named examples, schema-generated deterministic
  bodies, 2xx-first ordering, `default`, 204, Swagger 2.
- Mock: `Prefer` selection, 2xx preferred over error examples, validation pass/fail with
  problem details.
- Record: wiremock upstream -> recorded examples (secrets redacted) -> mock serves them.
- CLI e2e: `rigel mock --spec --validate`, `rigel mock record`.
