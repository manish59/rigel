# Import from Postman, cURL or OpenAPI

Rigel reads Postman v2.0 and v2.1 collections and environments, OpenAPI 3.x and Swagger 2.0,
HAR, Insomnia, Bruno and cURL. The format is detected for you.

## In the app

- **Import…** on the welcome screen or in the project menu (Cmd+Shift+I),
- drop a file on the window,
- or copy a `curl ...` command and choose **Import cURL from clipboard**.

![The Import dialog with a Postman collection chosen](../images/import-dialog.png)

With a project open, the import lands in its `collections/`. With no project open Rigel asks
whether to put it in a new project or an existing one.

A cURL command opens as a new tab in the open project.

A Postman environment file joins the open project's environments. If the name is taken the new
one is saved as `<name>-2` and Rigel tells you; nothing is overwritten. Postman collection
variables and globals go into each imported environment.

## With the CLI

```sh
rigel import products.postman_collection.json ./shop
rigel import create-product.curl ./shop
rigel import api.yaml ./shop
```

If the folder is a project root, the import lands in `collections/<name>/`. Any other folder
becomes the collection (and, outside a project, the project too).

```text
Imported 2 request(s) into ./shop/collections/products
```

A cURL import becomes an ordinary request file:

```toml
name = "POST /products"
seq = 1
method = "POST"
url = "http://127.0.0.1:4010/products"

[[headers]]
key = "Content-Type"
value = "application/json"

[body]
type = "json"
text = '{"name": "Chair", "price": 45}'
```

## Scripts and trust

Postman test scripts come along, and most run as they are (`pm.test`, `pm.expect`, and more: `pm` is the same object as Rigel's `rigel`). A few Postman APIs differ: see [Differences from Postman](scripts-and-tests.md#differences-from-postman). An
imported project is **not trusted** until you say so, so its scripts do not run at first. In the
app click **Trust this collection**; in the CLI run `rigel trust <dir>`, or pass `--trust` for
one run. See [Security model](../reference/security.md).

## Export

```sh
rigel export . --format postman -o ../products.postman.json
rigel export . --format postman-env --env local -o ../local.postman_environment.json
rigel export . --format openapi -o ../openapi.json
rigel export . --format curl --env local
```

The Postman export writes scripts' `rigel.` as `pm.` (Postman only knows `pm`); text inside
strings and comments is left as it is.

## From an OpenAPI spec: tests too

```sh
rigel spec gen-tests openapi.yaml -o tests/generated      # requests with test scripts
rigel run . --contract openapi.yaml                       # check every response against the spec
```

`--contract` adds a test per exchange (`contract: GET /pets/{id}`) that fails on an
undocumented status, a missing header or a body that does not match the schema.
