# UI audit findings (full pass, 2026-12-02)

Screenshots: `docs/ui-audit/full/` (window only), settings before/after: `docs/ui-audit/settings/`.
About 55 captures: main window (empty, request, response, 15 tabs, dark), all 12 auth schemes,
Params/Auth/Headers/Body (4 modes)/Scripts/Settings/Docs, tools (runner, runs, history, console,
import, export, inbox, examples, settings, app-settings, codegen, picker), context menu, rename,
delete confirm. Protocol windows were captured but are deferred to the unified-tabs lane.
Not captured: welcome screen, spec-*/mock/proxy/netcheck tools (no RIGEL_OPEN_TOOL hook in this
tree), palette (no demo hook).

| # | Screen | Issue | Severity | Fixed |
|---|---|---|---|---|
| 1 | Authorization | Secret field narrower than the others (Show button beside it) | major | yes: toggle moved inside the field |
| 2 | Main split | Request editor got 45% height while the empty response took the rest; form-data showed 2 rows | major | yes: default split 0.55 |
| 3 | History | Search input borderless, placeholder read like content | major | yes |
| 4 | Export | Tiny sheet, no icon, hand-rolled buttons, unlike Import | major | yes: Import-style header, ui::button |
| 5 | Capture inbox | Port inputs clipped ("102S"), unbordered search, cramped bars | major | yes |
| 6 | Codegen | Language names clipped | minor | yes: 230px column |
| 7 | Console | Search squeezed to "Search cor", unbordered | major | yes: header wraps, bordered search |
| 8 | Settings (app, collection, request tab) | Scrappy: chips, checkboxes, mixed widths | major | yes: see "desktop: redesign settings screens" |
| 9 | Collection settings | 40px inputs, text-link Close/Save, no title | minor | yes (part of 8) |
| 10 | Headers | Automatic headers expanded by default push user rows out of a short pane | minor | no |
| 11 | Runner | Run is an outlined chip, not the filled primary button | minor | no |
| 12 | Codegen | Copy/Close text links; no syntax highlighting | polish | no |
| 13 | Runs | Sheet frame differs from other tool windows | polish | no |
| 14 | Tab bar (15 tabs) | Left tab clipped to "documen" | minor | deferred to unified-tabs lane |
| 15 | Database, Realtime, gRPC, Kafka, Messaging | Captured as tool sheets | n/a | deferred to unified-tabs lane |

Gate note: `cargo clippy --workspace -D warnings` fails in rigel-engine (collapsible_match,
authsec.rs:212) and rigel-import (insomnia.rs:791) on this toolchain; rigel-desktop is clean.

## Settings redesign
New `ui.rs` helpers: `settings_group`, `settings_card`, `settings_row` (260px control column),
`switch`, `reset_link`, `field_box`, `select_trigger`. App and collection settings have a left
nav (icon + label); the request Settings tab uses the same groups. Booleans are switches, enums
are selects, timeout has an `ms` suffix, non-default values show Reset. Remaining: the per-request
network override sub-form and the collection Auth/Scripts/Network tabs embed older widgets.
