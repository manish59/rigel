# Message matching and absence

Used by `pm.messages.waitFor`, `pm.messages.expectNone`, Kafka consume items and message
`wait` items.

## Match fields

| Script (`match: {...}`) | Item TOML (`filter`) | Meaning |
|---|---|---|
| `key` | `key` | Key equals this. |
| `bodyContains` | `body_contains` | Body text contains this. |
| `json: {path, value}` | `json_path`, `json_value` | JSON path (`$.a.b[0]`) equals the value. |
| `header: "name"` | `header` | A header with this name exists (case-insensitive). |
| `header: {name, value}` | `header` + `header_equals` | The header's value equals this. |
| `header: {name, contains}` | `header` + `header_contains` | The header's value contains this text. |
| `keyRegex` (string or `RegExp`) | `key_regex` | The key matches this regular expression (unanchored). |
| `bodyRegex` (string or `RegExp`) | `body_regex` | The body matches this regular expression (unanchored). |

Every field that is set must match. Regular expressions use Rust `regex` syntax (no
look-around, no backtracking), with a size limit; an invalid one fails the step with a clear
message.

```toml
# Runner item: wait for an order event whose key looks like order-<digits> and that has a
# `type` header containing "created".
[message]
source = "kafka:orders"
[message.wait]
timeout_ms = 10000
[message.wait.filter]
key_regex = "^order-\\d+$"
header = "type"
header_contains = "created"
```

## "No message arrived" (`expect = "none"`)

```toml
[message.wait]
expect = "none"      # "" or "match" (default): a match must arrive
timeout_ms = 3000    # the window; 0 = the default wait
[message.wait.filter]
body_regex = "payment_failed"
```

The item passes when nothing matching arrives during the window, and fails, naming the
matching message's key, when one does. The same `expect` works in `[kafka.consume]`.

Scripts:

```js
pm.messages.listen("kafka:orders");                    // start buffering before the action
await pm.sendRequest(...);
await pm.messages.expectNone(
  { source: "kafka:orders", match: { bodyRegex: /payment_failed/ } },
  { within: 3000 });                                    // default 5000 ms
```

```python
pm.messages.expect_none(source="kafka:orders", match={"bodyRegex": "payment_failed"}, within=3000)
```

A wait consumes what it reads from the source (topics and streams) for that call; use
`listen` first when the message may arrive before the check.

## Redis stream consumer groups

A message item on `redis:stream:<name>` reads through a consumer group when `group` and
`consumer` are set. The group is created (with the stream) if missing, starting at new
entries, and entries read are acknowledged (XACK).

```toml
[message]
source = "redis:stream:orders"
group = "billing"
consumer = "rigel"
```

CLI: `rigel redis xreadgroup orders --group billing --consumer rigel [--start 0] [--no-ack]`.
With `--no-ack` the entries stay pending for another consumer.
