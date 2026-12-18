# 0045: Evidence reports from templates, rendered to PDF in-process (Typst)

- Status: proposed
- Date: 2026-12-16
- Builds on: 0041

## Context

A protocol run writes an evidence folder with a self-contained `report.html` (ADR 0041,
`crates/rigel-assure/src/protocol_report.rs`). Getting a PDF means printing it from a browser:
a manual step whose output depends on the browser, is not reproducible byte for byte, and is
not an archival format (PDF/A).

Teams also need **their own report layouts** over the same evidence:

- a GxP validation summary report;
- SOX ITGC test-of-controls workpapers;
- customer acceptance and assessment reports that present computed findings, not just steps.

Rigel's scripts cannot write files (the sandbox, ADR 0012 and 0043), and must not. So whatever
turns a run into a document has to be part of Rigel itself.

## Decision

1. **`rigel protocol report <evidence-dir> [--template <file.typ>] [--pdf] [--pdfa]`.**
   - A built-in default template renders what `report.html` shows today, so every evidence
     folder can have a PDF.
   - A project may add its own templates under `reports/*.typ`. They are versioned in git and
     included in the protocol freeze digest, so a frozen protocol fixes its report layout too.
2. **Typst, embedded as a library.** It is pure Rust with real typesetting (tables, page
   numbers, headings, cross-references) and supports PDF/A output.
   - Templates read only the evidence folder: `evidence.json` and the files it lists.
   - No network, no package downloads (Typst packages vendored in the template folder or
     refused), no other file access.
3. **Structured results for reports: `rigel.evidence.publish(key, value)`.** A test script may
   publish a JSON value into the step's evidence record. Examples: a rule outcome, a computed
   table, a count. Templates read these values.
   - This is the general way for tests to hand computed findings to a report without writing
     files.
   - The values are part of `evidence.json`, so they are hashed with everything else.
4. **Reproducible bytes.**
   - Fonts are bundled.
   - The document date is the run's end time.
   - Template, evidence and Rigel version fully determine the output, so a reviewer can
     regenerate the PDF and compare hashes.
5. **Adding a report after the run is provable.** The PDF is written into the evidence folder
   the way `sign-step` changes it:
   - the previous `SHA256SUMS` is kept in `history/`;
   - a line is appended to `log.jsonl` (template path and hash, Rigel version);
   - `SHA256SUMS` is rewritten last.
   
   `rigel protocol verify` replays the history. A report can never change a step result.

### Alternatives rejected

- **Headless Chrome HTML-to-PDF:** it needs a browser on the machine (not true on CI runners
  or locked-down hosts) and its output is not reproducible.
- **`printpdf` / `genpdf`:** manual layout of every table cell; unfit for multi-page reports.
- **External tools (pandoc, LaTeX):** extra installs outside Rigel's evidence trail.

## Agent support (MCP)

- **`render_report` tool:** an agent may render a report for an evidence folder. Rendering only
  adds files through the history mechanism above and never alters results.
- **Template authoring:** templates are written like other project files. `validate` compiles
  each template against a sample evidence file and reports Typst errors with line numbers.
- **Guide and docs:** `validation_guide` documents `rigel.evidence.publish` and the template
  inputs, with one complete example template.

## Consequences

- **Binary size:** Typst and the bundled fonts add several MB (to be measured). If that is too
  much for the default build, they become a cargo feature, as Python is.
- **Licenses:** Typst is Apache-2.0. The bundled fonts' licenses go into
  `THIRD_PARTY_NOTICES.txt` (ADR 0043).
- **`report.html` stays** for quick viewing. The PDF becomes the archival record.
