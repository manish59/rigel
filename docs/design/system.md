# Rigel design system

The desktop app is the product. This document is the contract for how it looks and
behaves; the tokens live in `apps/rigel-desktop/src/theme.rs` and the components in
`apps/rigel-desktop/src/ui.rs`. Panels must build on those and never hard-code colors,
sizes or glyphs.

## Principles

1. **Calm.** Neutral graphite (dark) and cool paper (light). One accent. Color carries
   meaning (method, status), never decoration.
2. **Dense.** Compact by default (24 px controls, 26 px rows). Comfortable mode (28 / 32 px)
   is a density toggle (`theme::set_density`). Information per screen beats whitespace.
3. **Keyboard first.** Every control is focusable (`tab_index(0)`) with a visible 1 px
   accent focus ring; every tooltip shows its shortcut as a key chip; menus right-align
   shortcuts; the palette (`Cmd-K`) reaches everything.
4. **Information-rich.** Counts, badges, method labels and status are always visible; empty
   states say what to do next.
5. **Consistent.** One icon set, one type scale, one spacing grid, one radius scale. A new
   panel should need no new constants.

## Color tokens

Defined in `theme::Palette`. Both palettes pass WCAG AA (text >= 4.5:1) on every surface they
sit on; `theme::tests::contrast_aa` enforces it (text, muted, faint on bg/chrome/panel/raised;
semantic and method colors on bg/chrome/panel/raised; accent as text on bg/chrome; on-accent
text on accent; borders >= 1.4:1 on panel and bg).

| Token | Dark | Light | Use |
|---|---|---|---|
| `bg` | `#14161a` | `#ffffff` | editor and main surface |
| `chrome` | `#1a1d22` | `#f5f6f8` | title bar, sidebar, tab strip, status bar |
| `panel` | `#1e2228` | `#ffffff` | cards, inputs, popovers |
| `raised` | `#2a2f37` | `#eceef2` | hover, selected, segmented track, tooltips |
| `border` | `#3d434d` | `#c9cfd9` | control and card borders |
| `hairline` | `#2b3038` | `#e3e6ec` | quiet dividers between rows and sections |
| `text` / `muted` / `faint` | `#e9ecf1` / `#a9b0bd` / `#9199a7` | `#14181f` / `#464e5c` / `#565e6d` | primary, secondary, tertiary text |
| `accent` / `accent_hi` | `#7c9cff` / `#a0b8ff` | `#2457d6` / `#3a6cea` | the one accent, hover |
| `on_accent` | `#0a1020` | `#ffffff` | text on accent |
| `ok` `warn` `err` `info` | `#4fd69c` `#f2bb54` `#ff7b7e` `#6fb4ff` | `#0b7a4f` `#8a5a00` `#b3262d` `#0c64b8` | semantic |

Method colors: GET `ok`, POST `warn`, PUT `info`, PATCH `violet`, DELETE `err`, others `muted`.
Status codes: 2xx `ok`, 3xx `info`, 4xx `warn`, 5xx `err`.

## Typography

UI font: the platform system font (San Francisco on macOS, Segoe UI on Windows). An Inter-like
face can be vendored later (SIL OFL fonts are license-safe); the scale below does not depend
on it. Code: Menlo / Consolas / DejaVu Sans Mono (`font::MONO`).

| Token | px | Use |
|---|---|---|
| `font::XS` | 10.5 | labels, counts, key chips |
| `font::S` | 12 | secondary text, toolbar, tooltips |
| `font::M` | 13 | body UI text |
| `font::L` | 15 | dialog and empty-state titles |

Weights: regular body, MEDIUM for controls and tabs, SEMIBOLD for titles and badges.
Section labels are uppercase XS SEMIBOLD in `faint`.

## Spacing, radii, elevation, focus, motion

- **Spacing** uses a 4 px grid: 4, 8, 12, 16, 24. Control padding 6-12, panel padding 12-16.
- **Radii** (`theme::radius`): `S` 4 (chips, key caps), `M` 6 (buttons, rows, inputs),
  `L` 10 (cards, popovers, dialogs).
- **Elevation**: flat surfaces have a hairline or border only. Popovers, menus and tooltips use
  `shadow_md`/`shadow_lg` plus a `border`. Dialogs add a 45% black scrim.
- **Focus ring**: 1 px `accent` border on the focused control (inputs: accent border).
- **Motion**: none beyond hover/press color changes (instant). The loading spinner is the only
  animation. No transitions that delay input.
- **Density**: `theme::control_h()` and `row_h()` read the density setting; components use
  them instead of fixed heights.

## Iconography

Lucide (ISC, `apps/rigel-desktop/assets/icons/LICENSE`), embedded with `include_bytes!` in
`src/assets.rs` and served through gpui's `AssetSource`; no third-party dependency added.
Rules:

- Always `ui::icon(name, size, color)`; never a text glyph (no `⚙ ✕ ▶ ▼ +`).
- 15 px in controls and menus, 13 px for chevrons, 12 px in the status bar, 22 px in empty
  states. Stroke style only, tinted with a text token (`muted` idle, `text` hover, `accent`
  active, `err` danger).
- `icon_btn(id, "@name", tooltip)` for icon buttons; legacy glyphs map to icons
  automatically. Add an icon by dropping the SVG in `assets/icons/` and its name in
  `assets.rs`.
- Icon vocabulary: settings (gear), plus, file-plus, folder-plus, folder, folder-open, chevrons,
  x (close), play/send, circle-stop, search, filter, ellipsis, copy, download, upload, trash-2,
  pencil, pin, database, plug (realtime), radio (messaging), layers (kafka), server (grpc),
  history, terminal, shield-check (trust), git-branch, sun/moon/monitor (theme).

## Components (`ui.rs`)

| Component | Notes |
|---|---|
| `button(id, label, icon, BtnKind, BtnSize, loading, p)` | Primary (filled accent), Secondary (outline), Ghost, Danger; sizes 24/28/32; loading shows a spinner icon |
| `icon_btn` | 24 px square, hover/pressed/focus states, tooltip with shortcut chip |
| `segmented` | Raised track, selected segment on `panel` with shadow |
| `tab` | Underline style, optional count badge |
| `pill`, `badge`, `method_label` | Status pill, square tag, fixed-width method text |
| `toolbar`, `panel_header` | Strip with hairline; header with icon, title, right-aligned actions |
| `kv_row`, `kv_header`, `kv_col` | Aligned key/value tables with quiet dividers |
| `empty_state_i` | Icon tile, title, hint, optional primary action |
| `toast` | Icon and message; `is_error_msg` picks danger style |
| `menu_item`, `menu_sep` | Icon, label, right-aligned shortcut, danger variant |
| `status_item` | Icon and text for the status bar |
| `tip` | Tooltip; a trailing "(shortcut)" becomes a key chip |

Old helpers (`icon_btn`, `pill`, `empty_state`, `kbd`) keep their signatures and delegate, so
every screen picks up the look.

## Screens

Before (main, dark) and after:

- Before: `screens/before-main-dark-0.png`, `screens/before-main-light-0.png`,
  `screens/before-palette-0.png`
- After: see the `after-*.png` files in `docs/design/screens/` (main dark/light, sidebar, tabs,
  request and response, palette, context menu, Database, Kafka).
