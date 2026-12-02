# 0002. On-disk format: TOML, one file per request

- **Status:** accepted (2026-12-02, first commit `d80c985`)
- **Sources:** `ARCHITECTURE.md` ("On-disk format"), `crates/rigel-model/src/fs.rs`

## Context

Collections must be reviewable in pull requests and mergeable like code. Postman's single
JSON file, with generated ids, produces large diffs that conflict easily. Bruno showed that a
plain-text layout with one file per request works well with git. Users also edit
collections by hand.

## Decision

A collection is a directory:
- `rigel.toml` holds the collection meta, variables, auth and scripts;
- `environments/*.toml` holds one environment per file;
- each folder is a directory with an optional `folder.toml`;
- each request is one `*.req.toml` file.

Scripts are TOML multi-line strings with a `lang` field. `format = 1` in `rigel.toml`
versions the format. Secret variable values are never written (`secret = true`); the values
come from the OS keychain or from `RIGEL_SECRET_<KEY>`.

## Consequences

- Diffs are readable and merge conflicts stay local. A semantic, request-level diff is
  possible (`rigel-vcs` pull summaries, the desktop Git panel).
- TOML, unlike YAML, has no indentation-sensitive surprises or type-coercion traps, and it has
  a fast, strict Rust parser (`toml 1`).
- A collection is many small files. A 10k-request workspace stays within the startup budget
  only through the parallel loader and the binary workspace index in `rigel-workspace`.
- Writes must be atomic (`rigel_model::fs::atomic_write`). The model must stay backward
  compatible: new fields are add-only and have defaults (see the
  `old_files_without_new_fields_load` test in `fs.rs`).
- A collection from an untrusted repository is data that can reference files and run
  scripts. See the threat model in `SECURITY.md`.
