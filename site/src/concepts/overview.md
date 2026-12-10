# How the pieces fit

Rigel has a few ideas. Learn these five and the rest of the app makes sense.

| Idea | One line |
|---|---|
| **Project** | Your app. A folder (a git repository) that holds everything below. |
| **Collection** | The tests for one service of your app (orders, payments, users). |
| **Request** | One step: an HTTP call, a database query, a message check, an email. |
| **Environment** | Where the values live: `local`, `staging`, `prod`. The only place for variables. |
| **Connection** | How Rigel reaches a database, a broker, storage or a log store. |

```text
Project  (shop/)
 |
 +-- Environments      local, staging, prod        {{base_url}}, {{pg_host}}, secrets by name
 |
 +-- Connections       orders-db, events (Kafka), cache (Redis), smtp
 |
 +-- Collections       one per service
       +-- orders/     folders of requests; each folder is a test
       +-- payments/
       +-- products/
```

A request uses `{{variables}}` from the selected environment and refers to connections by
name. Switch the environment in the title bar and every request and connection follows.

## Everything is a file

```text
shop/                        # the project (a git repository)
  rigel-project.toml         # name, id, selected environment
  environments/
    local.toml  staging.toml # variables, plain key = value
    .local/                  # your personal values (git-ignored)
  connections/
    databases/orders-db.toml
    messaging/events.toml
  collections/
    orders/
      rigel.toml             # collection name, shared auth and scripts
      checkout/
        folder.toml
        01-login.req.toml    # one request per file
        02-create-order.req.toml
```

Because these are small text files, you review a test change in a pull request like code.
Git is your own tool: Rigel has no git screens, and shows the branch name in the title bar.

## Learn each piece

- [Project](project.md)
- [Collections, folders and requests](collections.md)
- [Environments](environments.md)
- [Variables and secrets](variables-and-secrets.md)
- [Connections](connections.md)
