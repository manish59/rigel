# 2. Templates in depth

Everything between `{{ }}` is a template. Plain names behave exactly like Postman; anything
that looks like an expression is evaluated with Jinja (the [minijinja](https://docs.rs/minijinja)
engine). This page shows what works, where, and what happens when it goes wrong.

Example: [`examples/tutorials/02-templates`](../../examples/tutorials/02-templates)

```sh
cd examples/tutorials/02-templates
rigel mock --from api.yaml --port 4010        # terminal 1
rigel run . -e local --trust                  # terminal 2
```

## `{{var}}` or `{{ expression }}`?

Rigel looks at the text inside the braces, in this order:

1. **A variable** with that exact name (`{{base}}`, `{{my-var}}`, `{{a.b}}`).
2. **A dynamic variable** if it starts with `$` (`{{$guid}}`, `{{$randomEmail}}`; see
   [tutorial 3](03-fake-data.md)).
3. **An expression** if it contains any of `( ) " ' ~ | [ ] % < > = ! , + * /` or ` - `
   (a minus with spaces).

So `{{customer}}` is a lookup, `{{ customer|upper }}` is an expression. Spaces inside the
braces don't matter. Integer-looking variables are numbers inside expressions:
`{{ qty * unit_price }}` with `qty = "3"` and `unit_price = "250"` is `750`.

## Where templates are evaluated

| Place | Plain `{{var}}` | Expressions and `{% %}` blocks |
|---|---|---|
| URL, query parameters | yes | yes |
| Header values | yes | yes |
| Body (JSON, raw, form fields, GraphQL) | yes | yes; `{% for %}` / `{% if %}` blocks too |
| Auth fields (bearer token, API key, basic user/password, ...) | yes | yes |
| Variable values (a variable can contain `{{other}}`) | yes, 10 levels deep | yes |
| Scripts (`rigel.*` JavaScript) | no: read values with `rigel.variables.get("x")` | no |

`rigel.variables.replaceIn("...")` in a script resolves plain variables only (not `$dynamic` or
expressions).

## URL, query and headers

```toml
# 01-url-and-query.req.toml
url = "{{base}}/search?q={{ customer|urlencode }}&page={{ page|default(1) }}&region={{ region|upper }}"
```

```text
→ 01 URL and query
  GET http://127.0.0.1:4010/search?q=Ada%20Lovelace&page=1&region=EU [200 OK, 2 B, 11 ms]
```

`page` is not defined anywhere, so `|default(1)` fills it in. Without the default, an undefined
name in an expression is an error (see [Errors](#errors-and-how-they-show)).

```toml
# 02-headers-and-auth.req.toml
url = "{{base}}/orders/{{ 1000 + 1 }}"

[[headers]]
key = "X-Request-Id"
value = "{{ 'req-' ~ random.string(8)|lower }}"

[[headers]]
key = "X-Customer"
value = "{{ customer|lower|replace(' ', '.') }}"

[auth]
type = "bearer"
token = "{{ 'tok-' ~ ('demo:' ~ region)|base64 }}"
```

`~` joins strings. The tests check what was actually sent: `GET .../orders/1001`,
`X-Customer: ada.lovelace`, `Authorization: Bearer tok-ZGVtbzpldQ==`.

## Building a JSON body

Bodies can use blocks: `{% for %}`, `{% if %}`, and `{%- -%}` to trim whitespace.

```jinja
{
  "customer": {{ customer|tojson }},
  "note": {{ note|tojson }},
  "reference": "{{ 'ORD-%05d'|format(qty * 7) }}",
  "total_cents": {{ qty * unit_price }},
  "priority": {{ 'true' if qty > 2 else 'false' }},
  "items": [
{%- for i in range(qty) %}
    {"line": {{ loop.index }}, "sku": "SKU-{{ '%03d'|format(i + 1) }}"}{% if not loop.last %},{% endif %}
{%- endfor %}
  ],
{%- if region == "eu" %}
  "vat_included": true,
{%- endif %}
  "ordered_on": "{{ now()|format('%Y-%m-%d') }}"
}
```

What Rigel sent (`rigel run . -e local --trust --folder "03 Build a JSON body" -v` prints the
script's `console.log(rigel.request.body.raw)`):

```text
  [log] {
  "customer": "Ada Lovelace",
  "note": "She said \"hi\"",
  "reference": "ORD-00021",
  "total_cents": 750,
  "priority": true,
  "items": [
    {"line": 1, "sku": "SKU-001"},
    {"line": 2, "sku": "SKU-002"},
    {"line": 3, "sku": "SKU-003"}
  ],
  "vat_included": true,
  "ordered_on": "2026-12-03"
}
```

Tips:

- Put strings into JSON with `|tojson`: it adds the quotes and escapes `"` and `\`. `note` is
  `She said "hi"`; pasted as `"{{note}}"` it would break the JSON.
- `dict(name=customer, qty=qty)|tojson` builds a whole object; so does a dict literal,
  `{{ {"name": customer, "qty": qty}|tojson }}`.
- `loop.index` (1-based), `loop.index0`, `loop.first`, `loop.last`, `loop.length` work in loops.

## Helpers, filters and tests

Rigel's own helpers (seeded per run, see [tutorial 3](03-fake-data.md)):

| Helper | Example | Result |
|---|---|---|
| `random.int(a, b)` | `{{ random.int(1, 6) }}` | `4` |
| `random.digits(n)`, `random.string(n)` | `{{ random.digits(6) }}` | `482913` |
| `random.choice(list)` | `{{ random.choice(["eu", "us"]) }}` | `us` |
| `random.uuid()` | `{{ random.uuid() }}` | v4 UUID |
| `faker.*()` | `{{ faker.email() }}`, `{{ faker.job_title() }}` | every `$random...` variable as a method |
| `now()` | `{{ now() }}` | `2026-12-03T22:36:35.597Z` |
| `now()\|format(fmt)` | `{{ now()\|format('%d %b %Y') }}` | `03 Dec 2026`; `%Y %y %m %d %H %M %S %f %j %b %B %a %A %s %z %%` |
| `seq()` | `{{ seq() }}` | 1, 2, 3 ... per run |

Filters (Rigel's plus the Jinja built-ins):

| Kind | Filters |
|---|---|
| Rigel | `base64`, `sha256`, `tojson`, `urlencode`, `format` (printf-style `'%05d'\|format(n)`, or strftime on `now()`) |
| Strings | `upper`, `lower`, `title`, `capitalize`, `trim`, `replace(a, b)`, `split(sep)`, `lines`, `indent(n)`, `string`, `safe`, `escape`/`e` |
| Numbers | `int`, `float`, `abs`, `round(n)`, `sum`, `min`, `max` |
| Lists and maps | `length`/`count`, `first`, `last`, `join(sep)`, `sort`, `reverse`, `unique`, `list`, `batch(n)`, `slice(n)`, `map(...)`, `select`/`reject`, `selectattr`/`rejectattr`, `groupby`, `items`, `dictsort`, `chain`, `zip`, `attr`, `pprint` |
| Fallbacks | `default(x)` / `d(x)`, `bool` |

Functions: `range(n)`, `dict(k=v)`, `namespace()`, `debug()`. Tests (`x is ...`): `defined`,
`none`, `number`, `integer`, `float`, `string`, `boolean`, `sequence`, `mapping`, `iterable`,
`odd`, `even`, `lower`, `upper`, `eq`, `ne`, `lt`, `le`, `gt`, `ge`, `in`, `true`, `false`.

Operators: `+ - * / // % **`, `~` (join), `==  !=  <  >  <=  >=`, `and or not`, `in`,
`x if cond else y`.

Not available (sandbox): `{% include %}`, `{% import %}`, macros, files, environment variables,
network. Each evaluation has an instruction budget, so a runaway loop stops instead of hanging.

## Literal braces and unknown names

```toml
# 04-literal-braces.req.toml
[body]
type = "raw"
text = '''
{% if true %}kept: {% raw %}{{ handlebars }}{% endraw %}{% endif %}
'''

[[headers]]
key = "X-Unknown"
value = "{{not_defined}}"
```

- An unknown plain name is sent as written (`X-Unknown: {{not_defined}}`), so a typo is easy to
  spot in what was sent.
- In text with blocks, `{% raw %}...{% endraw %}` keeps braces literal. Without blocks, any
  `{{ }}` that is not a known variable or a valid expression stays as typed.

## Errors and how they show

A broken expression (`{{ 1 + }}`, an unknown helper, an undefined name without `|default`) is
**left literal** and the request is still sent, just like an unknown variable:

```text
→ broken
  POST http://127.0.0.1:4010/orders?x={{ 1 + }} [201 Created, 39 B, 23 ms]
```

In a body with `{% %}` blocks, an undefined variable or a syntax error makes the whole body fall
back to plain `{{var}}` substitution, with the blocks left as text:

```text
  [log] {% if customr == 1 %}x{% endif %} Ada Lovelace
```

In the desktop app, hovering a `{{variable}}` in the URL bar shows its value, and a red
"Unresolved variable: {{name}}" line appears under the URL bar when a name does not resolve.
Expression errors (with line and position) are computed by the engine but not shown in either
the app or the CLI yet. Note that the app currently flags **every** expression as
"unresolved", and the JSON checker rejects a templated body, even though both are sent
correctly (the response below is the real `201`):

![Expressions flagged as unresolved in the desktop app](img/02-templates-desktop.png)

Until that is fixed, look at the URL in the run output, or assert on `rigel.request` in a test as
this tutorial's collection does:

```js
const sent = JSON.parse(rigel.request.body.raw);   // the rendered body
rigel.request.url.toString();                      // the rendered URL
rigel.request.headers.get("X-Customer");           // a rendered header
```

### Autocomplete: type `{{` to pick a variable

In the desktop app, typing `{{` in a field that takes templates opens a list of every variable
you can use there. It works in the URL bar, the value cells of Params, Headers and form bodies,
the Authorization fields, the raw/JSON/XML body editor, GraphQL variables, the target and
message fields of protocol tabs (WebSocket, gRPC, Kafka, messaging) and the value cells of the
environment editor. Script editors use `rigel.*` (or `pm.*`) completion instead.

- Each variable shows the scope whose value wins (`ENV`, `COLL`, `GLOBAL`, `LOCAL`, `DATA`),
  "overrides collection" when a lower scope defines it too, and a one-line preview of the value.
  Secrets show as `••••••`; long values are cut with `…`.
- `$dynamic` variables come after your variables, each with a description and an example value.
  Type `{{$` to list only them.
- After `|` the list offers filters (`tojson`, `default`, `urlencode`, `upper`, `lower`, …);
  filters that take arguments are inserted as `default()` with the caret inside the parentheses.
- Keep typing to filter: matching is case-insensitive and fuzzy (`bsu` finds `base_url`);
  prefix matches come first.
- ↑/↓ move, Enter or Tab inserts the name and closes the `}}` (an existing `}}` is reused, never
  doubled), Escape closes the list, and the list closes when the caret leaves the braces.
  ⌃Space (Ctrl+Space on Windows and Linux) reopens it inside an open `{{ … }}`. A click works too.
- When the name you typed does not exist, the last entry is **Create variable '<name>' in
  environment '<active>'** (a project always has one selected). It
  inserts the name and opens the environment editor with a new row for it, value focused.

![Autocomplete in the URL bar: variables with their scope and masked secret](../screenshots/autocomplete/url.png)

![Autocomplete in the JSON body editor](../screenshots/autocomplete/body.png)

![`{{$` lists the dynamic variables with an example each](../screenshots/autocomplete/dynamic.png)

### Preview: see the request before you send it

**Preview** (the button next to Send, ⌘⇧↵, or "Preview request" in ⌘K) shows exactly what Send
will transmit for the active tab: the final URL with query parameters, the method, every header
(including the ones the client adds and the auth inherited from folders), and the body after
templates and dynamic variables. It runs the same preparation code as Send, with the same seed,
so `{{$guid}}` or `{{ faker.name() }}` show the values the next send will use.

- Template errors show the field, line and column; unresolved names are listed by name.
- Secret values (secret variables, `Authorization`, cookies, API keys) show as `••••••`. Each one
  has its own reveal toggle, and Copy copies what is shown.
- JSON, XML and HTML bodies have a Pretty/Raw toggle.
- Pre-request scripts do not run on their own. The notice "Pre-request script will run on send
  and may change this" offers **Run script and preview** when you want to see their effect.
- Every kind works: GraphQL, WebSocket, SSE, Socket.IO and gRPC show their payload, Kafka and
  messaging show the message, and database requests show the resolved query and parameters.

![Preview of a JSON template body with a masked secret header](../screenshots/preview-netlog/preview-http.png)

More reference: [templating.md](../templating.md). Next: [Fake and dynamic data](03-fake-data.md).
