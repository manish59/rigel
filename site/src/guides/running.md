# Run collections, in the app and in CI

## In the app

Open the **Runner** (Cmd+Alt+R, or **Runs** on the rail). Choose what to run, the environment,
and optionally a data file, then press **Run**. You can run:

- the **whole project** (each service folder in turn, one report),
- a service folder, a folder, or a single request.

Shortcuts: right-click a folder for **Run folder…**, or the sidebar background for **Run
collection…**.

![The runner set up to run one folder, with environment and data file chosen](../images/runner-setup.png)

Results list every request with its tests, status and timing. Every database, Kafka, Redis and
mail step shows on a timeline.

![The run results: each request with its tests passing, and the totals](../images/runner-results.png)

## On the command line

```sh
rigel run .                              # the whole project, selected environment
rigel run . -e staging                   # choose an environment
rigel run collections/orders/checkout    # one folder
rigel run . --capture                    # also start the mail, SMS and webhook capture servers
rigel run . -d data/users.csv            # once per data row
rigel run . -n 3 --bail                  # three iterations, stop at the first failure
```

```text
Rigel · Shop / local

→ checkout / Create order
  POST http://localhost:3000/orders [201 Created, 212 B, 38 ms]
  ✓ HTTP status is 201

                executed  failed
  iterations           1       0
  requests             1       0
  tests                1       0

  ✓ all passed
```

The exit code tells CI the result: **0** all passed, **1** a request or test failed (or scripts
were skipped because the project is not trusted), **2** a usage error, **3** a network or file
failure, **4** a configuration error.

### Trust in CI

A project you just cloned is untrusted: requests send, but scripts do not run, and the run exits
1 because nothing was checked. In CI pass `--trust` or set `RIGEL_TRUST=1`. Only do so for
projects whose scripts you are willing to run.

### Data files

`data/users.csv`:

```csv
email,plan
ada@example.test,free
grace@example.test,pro
```

Each row runs the requests once; the columns are `{{email}}` and `{{plan}}` (also
`rigel.iterationData.get("plan")`). `-d data.json` takes an array of objects.

### Reports

```sh
rigel run . -r cli -r junit -r html --report-junit report.xml --report-html report.html
```

Reporters are `cli`, `junit`, `json`, `markdown` and `html`. The HTML report is one
self-contained file. Every report names the project and environment (`Shop / staging`).

### History, diffs and baselines

```sh
rigel run . --save-results             # store the run under .rigel/runs/ (local, git-ignored)
rigel runs list
rigel runs baseline latest             # pin a known-good run
rigel run --config runs/smoke.run.toml --against-baseline   # exit 1 if any response changed
```

A baseline catches changes nobody wrote an assertion for. Ignore volatile fields in
`runs/diff.toml`.

### Saved runs

`runs/smoke.run.toml` stores a repeatable run (selection, environment, iterations, data file,
reporters). Commit it and run `rigel run --config runs/smoke.run.toml`.

## In GitHub Actions

Rigel has a ready-made action:

```yaml
name: API tests
on: [pull_request]
permissions:
  contents: read
  pull-requests: write
jobs:
  e2e:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: manish59/rigel/integrations/github-action@main
        with:
          version: "0.9.0-beta.3"
          collection: .
          environment: staging
          trust: "true"
          comment-on-pr: "true"
        env:
          RIGEL_SECRET_API_KEY: ${{ secrets.API_KEY }}
```

The action installs the `rigel` release (verified against `SHA256SUMS`), runs the project,
writes a report to the job summary, and can keep one pull request comment up to date. See the
[action's README](https://github.com/manish59/rigel/blob/main/integrations/github-action/README.md)
for every input.

Any other CI works too: install with the one-line script, then run `rigel run`:

```sh
curl -fsSL https://raw.githubusercontent.com/manish59/rigel/main/scripts/install.sh | sh -s -- --cli-only
RIGEL_SECRET_DB_PASSWORD="$DB_PASSWORD" rigel run . -e ci --trust -r junit --report-junit report.xml
```

Make missing values fail early with `rigel env check ci --no-keychain`.
