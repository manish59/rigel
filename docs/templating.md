# Templating

Rigel interpolates `{{ ... }}` in URLs, headers, bodies and auth fields. Plain names keep
Postman semantics; anything that looks like an expression is evaluated with
[minijinja](https://docs.rs/minijinja) (Jinja syntax).

## Resolution order for `{{ x }}`

1. A variable named `x` (scopes: local, data, environment, collection, globals). This
   includes names like `my-var` and `a.b`.
2. A dynamic variable (`{{$guid}}`, `{{$timestamp}}`, ...).
3. An expression, if the text contains an operator or call character
   (`( ) " ' ~ | [ ] % < > = ! , + * /` or ` - `).

If an expression fails (syntax error, unknown helper, undefined variable), the token is
left literal, like an unresolved variable. Use `preview` to see the error.

## Expressions

```
{{ "PLE" ~ random.int(1,9) ~ random.digits(6) }}     PLE7482913
{{ id + 1 }}                                         integer-looking variables are numbers
{{ now()|format("%Y-%m-%d") }}                       2026-12-02
{{ faker.email() }}                                  ada.khan42@example.org
{{ "user:pass"|base64 }}   {{ body|sha256 }}
```

Helpers:

| Helper | Result |
|---|---|
| `random.int(a, b)` | integer in `a..=b` |
| `random.digits(n)` / `random.string(n)` | `n` digits / alphanumerics (`n <= 1,000,000`) |
| `random.choice(list)` | one element, e.g. `random.choice(["a","b"])` |
| `random.uuid()` | v4-shaped UUID |
| `faker.name/first_name/last_name/email/address/phone/company()` | built-in word lists |
| `faker.<name>()` | any `{{$random<Name>}}` dynamic variable: `faker.job_title()` = `faker.jobTitle()` = `{{$randomJobTitle}}`, `faker.ip()` = `{{$randomIP}}` |
| `now()` | ISO-8601 UTC; `now()\|format("...")` accepts `%Y %y %m %d %H %M %S %f %j %b %B %a %A %s %z %%` |
| `seq()` | per-run counter starting at 1 |
| `\|base64`, `\|sha256` | Base64 / lowercase hex digest of the value's text |
| `\|tojson` | JSON text of a value (strings quoted and escaped, lists, `dict(...)`) |
| `\|urlencode` | percent-encodes a string (keeps `/`); a `dict(...)` becomes `k=v&k2=v2` |
| `"%05d"\|format(n)` | printf-style formatting of anything that is not `now()` |

All minijinja built-in filters (`upper`, `lower`, `int`, `join`, ...) are available.
Dict literals (`{...}`) are only evaluated inside block text; in a plain `{{ }}` use
`dict(key=value)`.

## Dynamic variables

`{{$name}}` works anywhere a variable does. `rigel_engine::vars::DYNAMIC_NAMES` lists all of
them (104, the Postman set without the image URLs): `$guid`, `$randomUUID`, `$timestamp`,
`$isoTimestamp`, `$runId`, and `$random*` for text and numbers, colors, internet (IP, IPv6,
MAC, password, user agent, semver), names, jobs, phone and address, finance (IBAN with a valid
check digit, BIC, card mask, currency), business, databases, dates (relative to now), domains,
emails and usernames, files and MIME types, store products, grammar and lorem ipsum. Emails and
URLs only use `example.com/.org/.net`; phone numbers use the reserved `555-01xx` range. With a
seed (`rigel run --seed N`) every value repeats. The tutorial
[03-fake-data](tutorials/03-fake-data.md) lists each one with sample output.
Variables named `random`, `faker`, `now` or `seq` do not shadow the helpers.

## Blocks

`{% for %}` and `{% if %}` render when the text contains `{%`:

```
[{% for i in range(3) %}{"id": {{ id + i }}}{% if not loop.last %},{% endif %}{% endfor %}]
```

In block text, undefined variables are an error and the whole text falls back to plain
interpolation (the blocks stay literal). Dotted variable names (`{{a.b}}` defined as a flat
key) are not reachable inside block text; use plain `{{ }}` outside blocks for those.

## Seed, trace, preview (Rust API, `rigel_engine::template`)

- `TemplateCtx { seed, now_ms, .. }` / `TemplateCtx::with_seed(Some(n))`: same seed, same
  output. Clones share one random stream and one `seq()` counter, so reuse a context for a
  whole run. `now_ms` fixes the clock.
- `interpolate_traced(text, vars, &ctx) -> (String, Vec<Generated>)`: also returns each
  generated value (`expression`, `value`). Expressions are recorded whole; inside blocks,
  each helper call is recorded.
- `preview(text, vars, &ctx) -> Result<String, TemplateError>`: renders, or returns the
  first error with `line` (1-based) and byte `range` in the input. Use a fresh context
  with the same seed to reproduce a preview when sending.
- `check_expression(expr, vars)`: editor diagnostics. App-core's
  `VarContext::classify_spans` returns `Variable | Expression | Unresolved | Error` per span.

## Sandbox

No filesystem, environment variables, network or includes. Each evaluation has a fuel limit
(200,000 instructions), nesting depth 10 for templates inside variable values, output
capped at 16 MiB, and `random.digits/string` capped at 1,000,000 characters.
