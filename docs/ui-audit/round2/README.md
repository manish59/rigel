# UI audit round 2 (desktop builder lane: response, scripts, settings, session)

Window-only captures of a debug build (`--demo`, own PID), 2000 px wide.

| Screen | File | Result |
|---|---|---|
| App settings, light | `settings-light.png` | Opened too early in the first capture (shows the main window); see dark |
| App settings, dark | `settings-dark.png` | Layout, sections and states OK. Finding fixed after capture: "Add client certificate" stretched to full width (now content-sized). Not re-captured. |
| Response Tree tab | `response-tree-light.png` | Tree, JSONPath filter box, Expand/Collapse all, cURL button present. Root and first level readable, key/number colors from the JSON palette. |

Not captured: Scripts language selector and Python snippets, find options bar (Aa / W / .*), per-row header copy, session restore (needs two launches). Covered by unit and gpui tests instead.
