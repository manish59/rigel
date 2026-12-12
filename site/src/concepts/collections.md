# Collections, folders and requests

## Collection (a service)

**What it is.** The tests for one service of your app. In the sidebar it is a top-level folder;
on disk it is `collections/<service>/` with a `rigel.toml`:

```toml
name = "Orders"
```

The collection file can also hold shared auth and shared scripts (`[scripts.setup]`,
`[scripts.teardown]`) that apply to everything inside.

A project for a shop might have `orders`, `payments` and `products`. They share the project's
environments and connections.

## Folder (a test)

A folder groups requests that belong together. Requests in a folder run in order, so a folder
is a **test**: log in, create an order, check the row, check the event.

```text
collections/orders/
  rigel.toml
  checkout/                    # a folder = a test
    folder.toml                # optional: display name, setup and teardown
    01-login.req.toml
    02-create-order.req.toml
    03-order-row.req.toml
```

A folder's `folder.toml` can hold a setup and a teardown script. Teardown always runs, even
after a failure, so a test can clean up after itself.

## Request (a step)

One request is one file ending in `.req.toml`. An HTTP request:

```toml
name = "Create note"
seq = 2
method = "POST"
url = "{{base_url}}/notes"

[body]
type = "json"
text = '''
{ "title": "Try Rigel", "done": false }
'''

[scripts.tests]
lang = "python"
code = '''
@rigel.test("created")
def _():
    assert rigel.response.code == 201
rigel.environment.set("note_id", rigel.response.json()["id"])
'''
```

`seq` sets the order. The kinds of request:

| Kind | Does |
|---|---|
| HTTP (the default) | REST, GraphQL, SOAP; every method, auth and body type |
| `db` | Runs one statement on a database connection |
| `message` | Publishes to, or waits for a message on, Kafka, RabbitMQ, NATS, MQTT, Redis, SQS |
| `kafka` | Produces or consumes Kafka records |
| Email | Sends a test email through an SMTP connection |
| gRPC, WebSocket, SSE, Socket.IO | Realtime and RPC |

Create one with **Cmd+N** in the app, or write the file by hand. See
[Scripts and tests](../guides/scripts-and-tests.md).

## Check a file without running it

```sh
rigel validate .
```

It lists every problem as `file:line` with a fix hint.
