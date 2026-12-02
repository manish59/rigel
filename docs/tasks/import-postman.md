# Task: Postman Collection v2.0 / v2.1 importer

## You own
- `crates/rigel-import/src/postman.rs` (you may split into `src/postman/` submodules)
- `crates/rigel-import/tests/postman.rs` and `crates/rigel-import/tests/fixtures/postman/*`

Do not edit any other file. No new dependencies (`serde`, `serde_json` are available).

## Contract

`PostmanImporter` implements `rigel_import::Importer` (see `src/lib.rs`).
`detect` is already written — keep it. Implement `import(&self, input) -> Result<Imported, ImportError>`.
Build the result starting from `rigel_import::empty_collection(name)`. The
model types are in `crates/rigel-model/src/lib.rs`; read them first.
`Folder.path` / `RequestItem.path` may be left empty (the writer derives
paths). Anything you cannot convert faithfully → push a human-readable
string to `Imported.warnings` (include the request/folder name) and continue.
Invalid JSON or a non-collection document → `ImportError::Invalid { format: "postman", .. }`.

## Mapping

| Postman | Rigel |
|---|---|
| `info.name`, `info.description` (string or `{content}`) | `meta.name`, `meta.description` |
| `variable[]` (`key`, `value`, `disabled`) | `meta.variables` (value stringified if not a string) |
| collection `auth`, `event[]` | `meta.auth`, `meta.scripts` **and** `root.auth`, `root.scripts` |
| `item[]` with `item` key | `Item::Folder` (recursive; folder `auth`, `event`, `description`) |
| `item[]` with `request` | `Item::Request` (`name` default `"Untitled"`, `description` → `docs`) |
| `request` as a plain string | GET to that URL |
| `request.method` | uppercase; default `GET` |
| `request.url` string, or object with `raw`, `query[]` | `url` = raw **without** `?query`; `params` from `query[]` (keep `disabled` → `enabled=false`, `description`); if no `query[]`, parse from raw. Object without `raw` → rebuild from `protocol`, `host[]`, `port`, `path[]` |
| `header[]` (`disabled`) | `headers` |
| `body.mode = raw`, `options.raw.language` | `json` → `Body::Json`; `xml`/`html`/`javascript`/`text` → `Body::Raw` with content type `application/xml`, `text/html`, `application/javascript`, `text/plain` |
| `urlencoded[]` | `Body::FormUrlencoded` |
| `formdata[]` (`type: text|file`, `src`) | `Body::Multipart` (file parts: `file = src`; array `src` → first + warning) |
| `graphql {query, variables}` | `Body::Graphql` |
| `file {src}` | `Body::Binary` |
| `body.disabled: true` | `Body::None` |
| `event[]` `listen: prerequest|test`, `script.exec` (array of lines → join `\n`, or string) | `scripts.pre_request` / `scripts.tests`, `lang = js` |
| `protocolProfileBehavior.followRedirects=false`, `strictSSL=false` | `settings.follow_redirects`, `settings.verify_tls` |
| `response[]` (saved examples) | not imported; one summary warning with the count |

### Auth (`auth.type` + params)
Params are `[{key, value, type}]` in v2.1 and an object `{key: value}` in v2.0 — support both.

| Postman | Rigel |
|---|---|
| `noauth` | `Auth::None` |
| `inherit` / missing | `Auth::Inherit` (collection level: `Auth::None`) |
| `basic` (`username`, `password`) | `Auth::Basic` |
| `bearer` (`token`) | `Auth::Bearer` |
| `apikey` (`key`, `value`, `in`: `header`/`query`) | `Auth::ApiKey` |
| `digest` (`username`, `password`) | `Auth::Digest` |
| `oauth2` with `grant_type` `client_credentials` / `password_credentials` (`accessTokenUrl`, `clientId`, `clientSecret`, `scope`, `audience`, `username`, `password`, `client_authentication`: `header`/`body`) | `Auth::OAuth2` |
| `oauth2` other grants | `Auth::None` + warning |
| `awsv4` (`accessKey`, `secretKey`, `region`, `service`, `sessionToken`) | `Auth::AwsSigV4` |
| `jwt` (`algorithm` HS256/384/512, `secret`, `payload`, `addTokenTo` `header`/`queryParam`, `headerPrefix`, `queryParamKey`) | `Auth::Jwt`; RS*/ES*/PS* → `Auth::None` + warning |
| anything else | `Auth::None` + warning |

Keep `{{variables}}` exactly as written.

## Required tests
1. A realistic fixture `tests/fixtures/postman/v21.json` you write by hand
   (≥ 2 nested folders, every body mode, every auth type above, scripts at
   collection/folder/request level, disabled params/headers, variables,
   saved examples) → assert the resulting model precisely.
2. A v2.0 fixture with object-style auth params.
3. Round trip: import → `rigel_model::fs::save_collection` to a `tempfile`
   dir → `load_collection` → same requests in the same order.
4. Errors: invalid JSON; JSON without `info`/`item`.
5. `rigel_import::import(text, None)` auto-detects the v2.1 fixture.

## Done when
Quality gates in `/CLAUDE.md` pass. Report: what you built, test count, any
spec ambiguities or contract problems.
