# Runs API: what the validation must show

The system under validation is a small "Runs API" of a compliance tool. It reports the runs
of its checks. In this scenario it is played by Rigel's own mock (`mocks/runs-api`, saved
examples); point `base_url` at the real system to validate that instead.

Write these as requirements (`add_requirement`), with the risk given, and test each one.

| Id | Risk | Requirement |
|---|---|---|
| REQ-001 | low | IQ: the API is installed and answers its health check with status `ok` and a version. |
| REQ-002 | high | OQ: listing runs returns every run, across pages: the second page is fetched with the `continuationToken` the first page returned, and no run appears twice. |
| REQ-003 | medium | OQ: one run can be read by its id, with its status and number of checks. |
| REQ-004 | high | OQ: when the API throttles a burst, it answers `429` to the first call, and the same call succeeds right after. (The mock plays this with a fault rule: `GET /runs=status:429@1`.) |
| REQ-005 | medium | PQ: a reviewer confirms in the tool's own UI that the run ids match what the API reported (manual step). |

Calls use a bearer token from the variable `api_token` (secret; the mock does not check it).
