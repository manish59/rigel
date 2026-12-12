# Object storage checks: `rigel.storage`

End-to-end tests often end in a file: the exported report, the uploaded avatar, the invoice
PDF. `rigel.storage` reads (and, when you allow it, writes) objects in any S3-compatible store
and lets a test assert on content, metadata, size and content type.

Works with AWS S3, MinIO, Cloudflare R2 and Google Cloud Storage (through its S3
interoperability API with HMAC keys). Requests are signed with the same SigV4 code as the
AWS auth type, so there is no SDK and no extra process.

## A connection

One file per store in the collection's `storage/` folder, like database connections:

```toml
# storage/minio.toml
kind = "minio"                       # s3 | minio | r2 | gcs
endpoint = "http://localhost:9000"   # optional for s3 (defaults to the regional AWS endpoint)
region = "us-east-1"                 # "auto" for r2 and gcs
access_key = "{{MINIO_USER}}"        # or access_key_var = "NAME_OF_A_SECRET"
secret_key_var = "MINIO_SECRET"      # a secret, never written in the file
# session_token_var = "AWS_SESSION_TOKEN"
# path_style = true                  # default when an endpoint is set
# allow_writes = true                # needed for put and delete (off by default)
# timeout_ms = 10000
# max_bytes = 8388608                # largest body `get` returns
```

`*_var` fields name a secret. Rigel looks it up in the run's variables, then the keychain,
then the environment (`RIGEL_SECRET_<NAME>` only; a bare `<NAME>` is not read, so a collection file cannot name an unrelated process variable), exactly like database
passwords. Other string fields may use `{{vars}}`. A literal `secret_key` (or another
secret) is refused when the file is saved and warned about when it is loaded.

`environments = ["dev", "staging"]` limits where the connection exists (absent: every
environment), as for database and messaging connections; using it in another environment
fails with "connection `x` is not available in environment 'prod' (it exists in dev,
staging)". In the desktop, the Connections section of the sidebar (rail → Connections) lists storage
connections under **Storage**; **+ → Storage** opens the connection form, which
stores the secret key in the OS keychain and writes only its name ("Write the file instead"
edits the TOML directly, checked the same way before it is saved).

| kind | endpoint | region |
|---|---|---|
| `s3` | `https://s3.<region>.amazonaws.com` (default) | your bucket's region |
| `minio` | `http://localhost:9000` | `us-east-1` |
| `r2` | `https://<account>.r2.cloudflarestorage.com` | `auto` |
| `gcs` | `https://storage.googleapis.com` (default) | `auto` |

## The script API

Every call takes the connection name, bucket and key, and returns a promise (so
`await` works; so does ignoring the promise in a `rigel.test` callback that is `async`).

```js
rigel.test("the export landed in the bucket", async () => {
  // Eventually-consistent: poll until the object exists (and `until` holds).
  const f = await rigel.storage.waitFor("minio", "reports", "daily/2025-01-01.json",
    { timeout: 15000, until: (o) => o.size > 0 });

  rigel.expect(f.contentType).to.equal("application/json");
  rigel.expect(f.metadata.generated_by).to.equal("export-job");   // x-amz-meta-*
  rigel.expect(f.json().rows).to.be.above(0);                     // f.text, f.bytes() too

  rigel.expect(await rigel.storage.exists("minio", "reports", "daily/missing.json")).to.be.false;
  const keys = await rigel.storage.list("minio", "reports", { prefix: "daily/", maxKeys: 100 });
  rigel.expect(keys.map((k) => k.key)).to.include("daily/2025-01-01.json");
});
```

| Call | Result |
|---|---|
| `get(conn, bucket, key, {maxBytes, timeout})` | `{key, size, contentType, etag, lastModified, metadata, text, truncated}` plus `json()` and `bytes()`. Rejects when the key does not exist. |
| `head(conn, bucket, key)` | The same without the body. |
| `exists(conn, bucket, key)` | `true` or `false`. |
| `list(conn, bucket, {prefix, maxKeys})` | `[{key, size, etag, lastModified}]` (one page, up to `maxKeys`, default 1000). |
| `put(conn, bucket, key, body, {contentType, metadata})` | `{etag, size}`. `body` is a string, an object (sent as JSON) or a `Uint8Array`. |
| `delete(conn, bucket, key)` | `{deleted: true}`. |
| `waitFor(conn, bucket, key, {timeout, interval, until})` | Polls `get` through `rigel.eventually`; resolves to the object. |

Python is the same with snake_case: `rigel.storage.get(...)`, `exists`, `list(conn, bucket,
prefix=..., max_keys=...)`, `put(..., content_type=..., metadata=...)`, `wait_for(...)`.
`o["text"]`, `o.json()` and `o.bytes()` read the object.

## Safety

* Read-only unless the connection file sets `allow_writes = true`. In a production run
  (`--production`, or an environment named like `prod`), writes are refused unless the run
  passes `--allow-prod-writes`.
* Restricted (untrusted) collections cannot use `rigel.storage` at all.
* Every URL goes through the run's network policy guard.
* Object bodies and secret values never appear in the run timeline: a step records the
  operation, `bucket/key`, duration and a short outcome (`1234 bytes`).
* `get` stops reading at `max_bytes` (default 8 MiB) and sets `truncated: true`.

## In run results

Each call is a step on the request's timeline (`storage get minio: reports: daily/…`), in
the CLI JSON report, the HTML report and the desktop run inspector.
