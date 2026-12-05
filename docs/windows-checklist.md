# Windows manual test checklist

For a person testing a Rigel release on a real Windows 11 laptop. CI already proves the build,
the unit and integration tests, a scripted window start and the silent MSI install
(`docs/decisions/0021-windows-first-class.md`); this pass covers what only a human sees.

Allow about 90 minutes (sections 1-9 about 60; 10-13 cover features added for beta 1). Tick each box; for anything that fails, take the screenshot named in
**[shot]**, note the step number, and report it with "Report a problem…" in the app (or a GitHub
issue). Use Win+Shift+S for screenshots; include the whole Rigel window, not just a crop.

**Record first:** Windows edition and version (Win+R → `winver`), laptop model, display scaling
(Settings → System → Display → Scale, e.g. 150 %), CPU (x64 or ARM), corporate network/proxy
(yes/no), Rigel version.

## 1. Install

- [ ] 1.1 Script install: in PowerShell run
  `irm https://raw.githubusercontent.com/manish59/rigel/main/scripts/install.ps1 | iex`.
  It ends with "Done" and no red text. **[shot]** the PowerShell window.
- [ ] 1.2 Open a **new** terminal: `rigel --version` prints the release version. The script
  installed to `%LOCALAPPDATA%\Programs\Rigel` (no admin prompt).
- [ ] 1.3 Start menu → "Rigel" exists with the Rigel icon (not a blank icon).
- [ ] 1.4 Uninstall it again (`… install.ps1))) -Uninstall`, see install-windows.md), then
  install the **MSI** from the releases page by double-clicking it in Downloads.
- [ ] 1.5 SmartScreen shows "Windows protected your PC" → **More info** → **Run anyway** works.
  **[shot]** the SmartScreen dialog (both screens). Note the exact wording.
- [ ] 1.6 The installer finishes; `C:\Program Files\Rigel` has `rigel.exe` and
  `rigel-desktop.exe`; a new terminal runs `rigel --version`.

## 2. First launch

- [ ] 2.1 Start Rigel from the Start menu. It opens in under 3 seconds. Note the time.
- [ ] 2.2 Text is sharp at your scaling (not blurry). Move the window to a second monitor with
  a different scale (if you have one): it stays sharp. **[shot]** if blurry.
- [ ] 2.3 Title bar: minimize, maximize/restore, close buttons work; dragging the title bar
  moves the window; double-click maximizes; Win+Arrow snapping works. **[shot]** the title bar.
- [ ] 2.4 Fonts look like Windows (Segoe UI), code/JSON in a monospace font (Consolas).
- [ ] 2.5 Light/dark: switch Windows to light mode (Settings → Personalization → Colors) and
  restart Rigel: it follows.
- [ ] 2.6 Tooltips and menus say **Ctrl**, **Alt**, **Shift** (e.g. "Send request Ctrl+Enter"),
  never ⌘ or ⌥. Hover the Send button, the sidebar "+" buttons, the response "Find" button.
  **[shot]** any tooltip that shows ⌘, ⌥, ⇧ or "Cmd".

## 3. Demo collection and sending

- [ ] 3.1 Open the demo collection from the welcome screen. The sidebar shows its folders.
- [ ] 3.2 Pick the environment, open "List users", press **Ctrl+Enter**. A 200 response
  appears with JSON. **[shot]** the window with the response.
- [ ] 3.3 Send a request to a real HTTPS site, e.g. `GET https://httpbin.org/get`. 200, no TLS
  error.
- [ ] 3.4 Ctrl+T new tab, Ctrl+W close tab, Ctrl+K command palette, Ctrl+S save, Ctrl+F find in
  the response all work.
- [ ] 3.5 Create a new request named `CON` and a folder named `Users` next to an existing
  `users` folder: both are created, no error, nothing overwritten. **[shot]** the sidebar.

## 4. Environments and secrets

- [ ] 4.1 Create an environment `dev` with `base_url` and a **secret** `token`. Use
  `{{token}}` in a header and send: the value is used.
- [ ] 4.2 Open Credential Manager (Start → "Credential Manager" → Windows Credentials →
  Generic Credentials): an entry ending in `.dev.rigel.Rigel` exists. **[shot]** the list.
- [ ] 4.3 The collection's `environments\dev.toml` (open it in Notepad) has an empty value for
  `token`.
- [ ] 4.4 Paste a secret longer than 1300 characters: Rigel shows a clear "Credential Manager
  holds at most 1280" error, not a silent cut. **[shot]** the message.

## 5. Import and run

- [ ] 5.1 Import a Postman collection (v2.1 JSON) via Ctrl+Shift+I. Requests appear with the
  right names. **[shot]** the import result.
- [ ] 5.2 Run the collection (Runner). The summary shows passed/failed tests.
- [ ] 5.3 In a terminal: `rigel run <collection folder>` gives the same result.
- [ ] 5.4 Multipart upload: add a form-data file part, pick a file with the file picker
  (a file inside the collection, then one in Downloads: Rigel asks whether to copy it in).
- [ ] 5.5 Load test: open Load test, run 10 virtual users for 20 s against the demo or httpbin.
  Charts update; CPU stays reasonable. **[shot]** the results.

## 6. Optional: corporate network, Kafka, proxy

- [ ] 6.1 On a company network with a TLS-inspecting proxy: HTTPS requests work without
  turning off verification (the company root CA in the Windows store is trusted).
- [ ] 6.2 With a manual system proxy (Settings → Network & internet → Proxy): requests go
  through it. With a PAC script only: note that Rigel needs the proxy set in its own settings.
- [ ] 6.3 Kafka (if you have a broker): connect, produce one message, consume it.
- [ ] 6.4 Capture inbox: start it and send mail/HTTP to the shown ports; items appear.

## 7. Git with Git for Windows

- [ ] 7.1 `git config --global core.autocrlf` (likely `true`). Clone a collection repository
  by URL in Rigel's welcome screen. It opens.
- [ ] 7.2 Edit a request, save, and look at Rigel's git panel diff: only your change, not
  every line (no CRLF/LF churn). **[shot]** the diff.
- [ ] 7.3 Commit and push from Rigel to a branch; the push succeeds with your normal Git
  credentials (Git Credential Manager).
- [ ] 7.4 A request whose body has several lines, from a CRLF checkout, sends without `\r`
  (compare with the body echoed by `https://httpbin.org/post`).

## 8. Update

- [ ] 8.1 With an older version installed, Settings → Updates → check: the newer version is
  offered. Install it: Rigel closes, the installer runs, start Rigel again: new version shown.
  **[shot]** the update dialog and any installer prompt.

## 9. Uninstall

- [ ] 9.1 Settings → Apps → Installed apps → Rigel → Uninstall. `C:\Program Files\Rigel` is
  gone, the Start menu entry is gone, `rigel` is no longer found in a new terminal.
- [ ] 9.2 Your collections and `%APPDATA%\rigel` / `%LOCALAPPDATA%\rigel` are still there
  (by design).

## 10. Paths, accounts and storage

- [ ] 10.1 A Windows user name with a space or a non-ASCII letter (e.g. `Ana María`), or a
  collection under `C:\Users\<you>\My Projects\API tests`: open, edit, save and send all work.
- [ ] 10.2 OneDrive "Documents" backup on (common on new laptops): the default collections
  folder under Documents opens; saving does not leave OneDrive conflict copies.
- [ ] 10.3 A deep folder tree (path longer than 260 characters, e.g. a collection five
  folders deep with long names): saving and importing work, or a clear error names the path.
- [ ] 10.4 Microsoft Defender (or the company antivirus) does not quarantine `rigel.exe` or
  `rigel-desktop.exe`; note any scan delay at first launch.
- [ ] 10.5 Display scaling 100 %, 125 %, 150 % and 175 %: dialogs (Import, Export, Code
  snippet, API design, Version control) fit in the window with their buttons visible.
  **[shot]** any dialog whose buttons are cut off.

## 11. Import, export and code snippets

- [ ] 11.1 Import (Ctrl+Shift+I) each of: a Postman v2.1 file, an OpenAPI YAML with
  `$ref`s to other files, a HAR from Edge DevTools, an Insomnia export, a **Bruno folder**
  (Choose folder…). Each preview shows the right counts; Import opens the new collection.
- [ ] 11.2 Drag a Postman file from Explorer onto the window: it is imported. Paste a
  `curl` command copied from Edge DevTools ("Copy as cURL (cmd)" **and** "(bash)") into an
  open collection: a request is added.
- [ ] 11.3 Export (Ctrl+Shift+E) as Postman, cURL and Bruno into a folder under Documents;
  the Save dialog opens there; the files appear in Explorer.
- [ ] 11.4 Code snippet (Ctrl+Shift+C): pick "cURL (Windows cmd)" and "PowerShell
  (Invoke-RestMethod)", Copy, paste into cmd.exe / PowerShell and run against the demo: it
  works. **[shot]** the console.

## 12. API design and version control

- [ ] 12.1 Command palette → "API: edit an OpenAPI spec…": pick a spec, type an error, the
  Problems count updates; Save writes the file with the line endings it had (open it in
  Notepad: no mixed CRLF/LF).
- [ ] 12.2 "API: generate tests from a spec…" writes into `tests\generated`; "API: generate
  documentation site…" writes `index.html`; "Open in browser" opens it in Edge.
- [ ] 12.3 Git panel: create a branch, switch back, pull and push work with Git Credential
  Manager. "Git: merge and resolve conflicts" resolves a conflict with "Use theirs".

## 13. Connections, capture and firewall

- [ ] 13.1 Starting the capture inbox or a mock server the first time: Windows Defender
  Firewall asks about network access. Rigel still works when you choose **Cancel** (it
  listens on 127.0.0.1 only). **[shot]** the firewall prompt.
- [ ] 13.2 Database connection (if you have a Postgres or SQL Server): connect, run a query,
  the password is in Credential Manager, not in the collection files.

## Reporting

For every failed box send: step number, what you expected, what happened, the **[shot]**, and
the diagnostics from "Report a problem…" (crash reports are in
`%LOCALAPPDATA%\rigel\Rigel\data\diagnostics\crashes`).
