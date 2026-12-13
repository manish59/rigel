# Match Kafka and Redis messages

`rigel.messages.waitFor`, `rigel.messages.expectNone`, Kafka consume items and message `wait` items all
use the same matching rules.

## Match fields

| Script (`match: {...}`) | Item file (`filter`) | Meaning |
|---|---|---|
| `key` | `key` | The key equals this |
| `bodyContains` | `body_contains` | The body text contains this |
| `json: {path, value}` | `json_path`, `json_value` | A JSON path (`$.a.b[0]`) equals the value |
| `header: "name"` | `header` | A header with this name exists |
| `header: {name, value}` | `header` + `header_equals` | The header's value equals this |
| `header: {name, contains}` | `header` + `header_contains` | The header's value contains this |
| `keyRegex` | `key_regex` | The key matches this regular expression |
| `bodyRegex` | `body_regex` | The body matches this regular expression |

Every field you set must match. Regular expressions use Rust `regex` syntax (no look-around).

```toml
# a message item: wait for an order event whose key looks like order-<digits>
[message]
source = "kafka:orders"

[message.wait]
timeout_ms = 10000

[message.wait.filter]
key_regex = "^order-\\d+$"
header = "type"
header_contains = "created"
```

## "No message arrived"

Some tests must prove something did **not** happen: no `payment_failed` event after a good
payment.

```toml
[message.wait]
expect = "none"      # the default is "match": a match must arrive
timeout_ms = 3000    # the window to watch
[message.wait.filter]
body_regex = "payment_failed"
```

The step passes when nothing matching arrives during the window, and fails (naming the matching
message's key) when one does. In a script:

```js
rigel.messages.listen("kafka:orders");                    // start buffering before the action
await rigel.sendRequest(/* the action */);
await rigel.messages.expectNone(
  { source: "kafka:orders", match: { bodyRegex: /payment_failed/ } },
  { within: 3000 });
```

**Call `listen` before the action.** A consumer that attaches late never sees a message sent
before it, which could hide an earlier send. The step result tells you if the consumer attached
when the step began.

## Redis streams

A message item on `redis:stream:<name>` reads through a consumer group when `group` and `consumer`
are set:

```toml
[message]
source = "redis:stream:orders"
group = "billing"
consumer = "rigel"
```

The group is created if it is missing, starting at new entries, and every entry read is
acknowledged. Use a group of your own, never the application's. Reading through a group is refused
in a production environment unless you pass `--allow-prod-publish`.

CLI: `rigel redis xreadgroup orders --group billing --consumer rigel [--start 0] [--ack]`.

## The Redis helpers

`rigel.redis` checks keys with the same credentials as your Redis connection:
`get`, `set`, `del`, `exists`, `ttl`, `hgetall`, `xrange` and `expectKey`. See
[Add and test connections](connections.md#redis).
