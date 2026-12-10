# 0038: Connections live in the left sidebar and belong to the project

Date: 2026-12-10. Status: accepted (owner decision, 2026-12-10). Supersedes
[0036](0036-connections-in-one-window.md) (the Connections window) and the per-environment
parts of [0027](0027-connections-default-values-and-environment-overrides.md) (Default values
plus `[env.<name>]` sections, the environment tabs and the connection by environment grid).
Builds on [0032](0032-left-navigation-rail.md) (rail).

## Context

The Connections window (0036) was a modal sheet with a grid: one row per connection, one
column per environment, a cell for each. Editing a connection meant choosing, in every form,
which environment you were editing (Default, dev, staging, prod tabs). In use this was too
much: testers asked "which environment is this for?" every time they added a database, and
the grid wanted a wide window for a simple list. Environment variables carried per-variable
`choices` and a `multi` flag that drove matrix runs; almost nobody used them and they made
the variable table heavy.

## Decision

- **A sidebar section, not a window.** The rail's Connections item shows a tree like the
  project tree. Groups by kind (Databases, Messaging, Storage, Logs & traces, Browser) are
  collapsible folders showing a count, for example "Databases (2)". A connection is one
  compact row: a status dot (green: last test passed; red cross: failed; amber: cannot test,
  a secret is missing or the project is restricted; grey: not tested), its name, its kind and
  two small icon buttons, Test and Edit. Every button is an icon with a tooltip; a running
  test spins its icon; hovering the dot shows the result ("Connected in 42 ms" or the error).
  The section's header has Test all and New connection; each group header tests that group.
- **One place to add, edit and test.** New connection (+) opens a dialog with tabs
  Databases, Messaging, Storage, Logs & traces and Browser; each tab lists its products and
  choosing one opens the existing form (databases open the Database window's form, the
  others the shared connection form, a hand-written file for kinds without a form, the
  browser settings file). Saving puts the connection in its group. Requests still refer to
  connections by name.
- **Connections are project scope.** Adding or editing never asks for an environment. A
  connection file has one set of values. The `[env.<name>]` sections, the Default/dev/staging/
  prod tabs and the grid are gone; a file that still has a section is refused with a message
  that names the replacement. What differs per environment is written as `{{variable}}` and
  comes from the active environment, for every kind (databases, messaging including Kafka
  named profiles, storage, logs & traces, realtime, and the browser settings).
- **Secrets are unchanged.** `*_var` fields or a whole `{{SECRET}}` name a secret; values live
  in the vault (or `RIGEL_SECRET_*`); literal passwords in files are still refused.
- **Safety follows the active environment.** A production environment is read-only by
  default and writes ask first, as before; this is decided by the environment you have
  selected, not by a connection's section.
- **The environment switch tests again.** Switching the environment in the title bar tests
  every connection in the new environment, on the shared runtime (at most four at once, each
  bounded to 15 seconds), never on the UI thread.
- **Environment variables are plain `key = value`** (plus secret, enabled and a description).
  Per-variable `choices` and `multi`, the choice chips and the matrix run they drove are
  removed (`pm.variables.choices`, `--var NAME` without a value). Runs that vary a value
  stay possible with an iteration data file (`-d`/`--iteration-data`) or `--var NAME=a,b`.

The `environments = [..]` tag (where a connection is offered) stays: it is a list, not a set
of values, and an untagged connection is offered everywhere.

## Consequences

- The Connections window, its grid, the environment tabs and `Availability::NotSetUp` are
  removed; one editor path per kind remains (no duplicated forms).
- Per-environment hosts for the same connection are done with a variable, not a section, so
  the diff of a connection file is the whole story.
- Before 1.0 there is no migration: files with `[env.<name>]` sections must be edited by hand
  (the message says how).
