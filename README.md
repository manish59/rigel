# Rigel

A fast, native, open-source API client. Git-friendly collections, Postman-compatible
scripts, no forced login — and a self-hosted server for teams.

> Status: early. The engine and CLI work today; the desktop app and server are next.
> See [ARCHITECTURE.md](ARCHITECTURE.md) and [REQUIREMENTS.md](REQUIREMENTS.md).

## Try it

```sh
cargo build --release
./target/release/rigel new my-api
./target/release/rigel run my-api -e local
```

```
Rigel · my-api · env: local

→ examples / Get with query
  GET https://httpbin.org/get?hello=world [200 OK, 284 B, 399 ms]
  ✓ status is 200
  ✓ echoes the query
```

## CLI

```sh
rigel run <dir> [-e env] [--env-var K=V] [-d data.csv] [-n 3] [--folder Users] [--bail]
                [-r cli -r junit --report-junit out.xml] [-r json]
rigel import collection.postman.json my-api      # or a file containing a curl command
rigel new <dir>
```

Exit codes: `0` all passed, `1` failures, `2` usage or load error.
Secrets: mark an environment variable `secret = true`; supply it with `RIGEL_SECRET_<KEY>`.

## Collections are plain files

```
my-api/
  rigel.toml
  environments/local.toml
  users/get-user.req.toml
```

Commit them, review them in pull requests, merge them like code.

## Scripts

Postman's `pm.*` API works:

```js
pm.test("status is 200", () => pm.response.to.have.status(200));
pm.environment.set("token", pm.response.json().token);
```

Scripts run sandboxed (QuickJS): no file, network or process access, 64 MB memory cap, 5 s timeout.

## License

Apache-2.0
