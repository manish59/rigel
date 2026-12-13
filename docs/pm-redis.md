# rigel.redis: check and set up Redis from a script

`rigel.redis` talks to a **database connection** of kind `redis` (`connections/databases/<name>.toml`),
so it uses the same credentials, environments and safety rules as the Redis console and
`rigel.db`. Reads always work. Writes (`set`, `del`) follow the connection's rule: refused unless
the connection allows writes, and in a production environment refused unless that
environment's own section allows them (ADR 0027). Dangerous commands (`FLUSHALL`, `CONFIG`,
...) are never allowed. Script helpers send only `get`, `set`, `del`, `exists`, `ttl`, `hgetall`
and `xrange` (`xrange` is capped at the row limit); anything else is for the Redis console.

JavaScript (every call can be awaited; the last argument may carry `{timeout}`):

| Call | Returns |
|---|---|
| `rigel.redis.get(conn, key)` | string or `null` |
| `rigel.redis.set(conn, key, value, {ex, px})` | `"OK"` (a write) |
| `rigel.redis.del(conn, ...keys)` | number deleted (a write) |
| `rigel.redis.exists(conn, key)` | boolean |
| `rigel.redis.ttl(conn, key)` | seconds; `-1` no expiry, `-2` no such key |
| `rigel.redis.hgetall(conn, key)` | object (`{}` when missing) |
| `rigel.redis.xrange(conn, key, start, end, {count})` | `[{id, fields}]` (`-`/`+` by default) |
| `rigel.redis.expectKey(conn, key, spec)` | throws when the key does not look as described |

`expectKey` spec: `{exists: true|false, equals, field, fieldEquals, ttlBetween: [min, max]}`.

```js
await rigel.redis.expectKey("cache", "session:42", { field: "user", fieldEquals: "42", ttlBetween: [1, 3600] });
await rigel.redis.expectKey("cache", "lock:order-7", { exists: false });
```

Python: `rigel.redis.get/set/delete/exists/ttl/hgetall/xrange/expect_key(conn, key, exists=True,
equals=None, field=None, field_equals=None, ttl_between=None)`; `expect_key` raises
`AssertionError`.

Limit: a hash that has exactly one field named `value` reads back as that field's value in
`hgetall` (the store layer wraps plain replies as `{"value": ...}`).
