# Suite N: API design (OpenAPI editor, lint, diff, test generation, docs, contract)

Automated cases run with `scripts/qa/run.sh <ID>` (see [`../README.md`](../README.md)).
Unless stated, preconditions are a fresh QA run, the test collection copied, trusted and
opened, environment `local`. Each case copies these specs into the collection's `api/`
folder: the test collection's `openapi.yaml`, and from [`../data/import/`](../data/import/)
`openapi3.yaml` as `shop-v1.openapi.yaml`, `openapi3-v2.yaml` as `shop-v2.openapi.yaml`
(GET /orders removed, `page` made required, DELETE /users/{id} and `phone` added) and
`openapi3-lint.yaml` as `lint.openapi.yaml`.
The API design window opens from the command palette (⌘K). Screenshots: `$OUT/<ID>/`.

## N1 OpenAPI editor

### N1.1 Spec editor: opens the collection's spec, outline, jump

- **Steps:** ⌘K "API: edit an OpenAPI spec…"; look at every tab; click the 4th outline entry.
- **Expected:** `api/openapi.yaml` opens; title "Rigel test API"; 10+ operations; the outline is filled; all six tabs (Editor, Problems, Changes, Test generation, Documentation, Contract) are shown; clicking an outline entry moves the cursor there.
- **Automated:** `--qa=N1.1` (`apps/rigel-desktop/src/qa/n.rs`)
- **Screenshots:** `01-editor.png`, `02-outline-jump.png`

### N1.2 Spec editor: live diagnostics, save, reopen

- **Steps:** Pick `shop-v1.openapi.yaml`; click in the editor; ⌘↓, Enter, type `x-broken: [unclosed`; ⌘Z; type `x-owner: qa`; click **Save**.
- **Expected:** 0 errors at first; the broken line raises an error and marks the spec unsaved; after the fix and Save the file on disk holds `x-owner: qa` and the spec is no longer dirty.
- **Automated:** `--qa=N1.2`
- **Screenshots:** `01-error.png`, `02-saved.png`

### N1.3 Spec editor: switch spec file

- **Steps:** Click the spec picker; click the scrim (closes); pick `shop-v2.openapi.yaml`.
- **Expected:** The picker lists the four specs; the scrim closes it; the picked spec shows version 2.0.0.
- **Automated:** `--qa=N1.3`
- **Screenshots:** `01-picker.png`, `02-switched.png`

### N1.4 Form edit and "create requests from spec" (known limitation)

- **Expected:** The inventory line lists a form editor. There is none: the spec is edited as
  text with live diagnostics and the outline. Requests are created from a spec with Import
  (M1.5) or Test generation (N2.3). Recorded as **needs decision**, not built here.

## N2 Lint, diff, tests, docs, contract

### N2.1 Lint: problems, severity filter, rule switch, SARIF

- **Steps:** Pick `lint.openapi.yaml`; Problems tab; click each severity filter (All, Errors, Warnings, Info); **Rules**; switch the first rule off and on; **Export SARIF** (the save dialog is manual: the case writes `api/lint.sarif` through the same code).
- **Expected:** Findings are listed; each filter selects; switching a rule off removes its findings and on restores them; the SARIF file is version 2.1.0 with results.
- **Automated:** `--qa=N2.1`
- **Screenshots:** `01-problems.png`, `02-rules.png`, `03-rule-off.png`, `04-sarif.png`

### N2.2 Spec diff: breaking changes against the previous version

- **Steps:** Pick `shop-v2.openapi.yaml`; Changes tab (no base yet); click **Base** and pick `shop-v1.openapi.yaml`; click **Breaking only**.
- **Expected:** Without a base the tab says to pick one; with it: 2+ breaking changes including the removed `/orders`; the added DELETE is listed as non-breaking; Breaking only hides the rest.
- **Automated:** `--qa=N2.2`
- **Screenshots:** `01-no-base.png`, `02-diff.png`, `03-breaking-only.png`

### N2.3 Test generation: preview, kinds, write into the collection

- **Steps:** Pick `shop-v1.openapi.yaml`; Test generation tab; switch "Missing required field" off and on; switch "Positive" on and off; click a case; type `../outside` as the target and click **Generate tests**; type `tests/generated` and click it again.
- **Expected:** 8 requests from 4 operations by default (Positive is off by default); fewer without missing-required, more with Positive; the case's TOML is shown; `../outside` is refused ("Choose a folder inside the collection…"); `tests/generated` gets one `.req.toml` per previewed test.
- **Automated:** `--qa=N2.3`
- **Screenshots:** `01-preview.png`, `02-with-positive.png`, `03-case-detail.png`, `04-written.png`

### N2.4 Documentation site: files listed and written

- **Steps:** Documentation tab; type the title `QA API docs`; **Refresh preview**; **Generate site**.
- **Expected:** The files to write are listed; `docs-site/index.html` is written with the title and no remote scripts or styles. **Open in browser** is manual (system browser).
- **Automated:** `--qa=N2.4`
- **Screenshots:** `01-files.png`, `02-written.png`

### N2.5 Contract: sends are checked against the spec

- **Steps:** Contract tab; **Use the open spec**; Escape; send `01-health` and `09-status-418`; reopen the Contract tab; switch checking off; **Clear**.
- **Expected:** Contract checking is on for the collection; both sends get a verdict; GET /health conforms; the switch turns checking off; Clear empties the log.
- **Automated:** `--qa=N2.5`
- **Screenshots:** `01-contract-off.png`, `02-contract-on.png`, `03-verdicts.png`, `04-cleared.png`

## Manual checklist

- [ ] N-man.1 **Export SARIF** opens the OS save dialog; the file is written where chosen.
- [ ] N-man.2 Documentation **Open in browser** opens `index.html` in the default browser; it renders offline.
- [ ] N-man.3 Spec diff **Copy Markdown** puts the change list on the clipboard.
- [ ] N-man.4 Open a spec outside the collection with the picker's **Browse…** (OS dialog), and with **Open spec file…** when the collection has no spec.
