# Rigel GitHub Action

Runs a Rigel collection in CI. It installs the `rigel` release binary for the runner,
verifies it against the release `SHA256SUMS`, runs the collection, writes a markdown
report to the job summary, and can keep a single pull request comment up to date.

```yaml
- uses: actions/checkout@v4
- uses: manish59/rigel/integrations/github-action@v0.9.0-beta.3
  with:
    version: "0.9.0-beta.3"
    collection: ./api
    environment: staging
    trust: "true"
    comment-on-pr: "true"
```

A full workflow is in [`examples/api-tests.yml`](examples/api-tests.yml). Give the job
`pull-requests: write` when using `comment-on-pr`.

## Inputs

| Input | Default | Description |
|---|---|---|
| `version` | required | Release version to install, without `v`. |
| `collection` | `.` | Collection directory. |
| `environment` | | Environment name or file. |
| `trust` | `false` | Run the collection's scripts and tests (`rigel run --trust`). A fresh checkout is untrusted: without this, scripts are skipped and the run fails with exit 1, because nothing was checked. Enable it only for collections whose scripts you are willing to run in the job. |
| `args` | | Extra `rigel run` arguments, whitespace separated (no quoting). |
| `fail-on-test-failure` | `true` | Fail the job when a request or test fails. Set `false` to report only. |
| `comment-on-pr` | `false` | Create or update one PR comment (identified by a hidden marker). |
| `github-token` | `github.token` | Token for the PR comment. |
| `repository` | `manish59/rigel` | Repository hosting the releases. |

## Outputs

`exit-code`, `report-markdown` (path), `report-junit` (path). Upload the JUnit file with
`actions/upload-artifact` or a test-report action if you want it in the checks UI.

## Platforms

Linux (x64, arm64), macOS (x64, arm64) and Windows (x64) runners. The archive checksum is
checked against `SHA256SUMS` from the same release; a mismatch fails the job.

## Notes

- PR comments are cut at 60,000 bytes (GitHub's limit is 65,536); the job summary gets the
  full report, which the reporter itself caps below 1 MiB.
- Comments from fork PRs cannot be written with the default token; the step will fail
  there. Use `comment-on-pr: "false"` for forks.
- The same report is available locally with `rigel run -r markdown`.
