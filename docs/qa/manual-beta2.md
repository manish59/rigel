# Manual checks for 0.9.0-beta.2 (about 35 minutes)

These cover what the automated suites cannot drive: system dialogs, drag and drop from
Finder, the clipboard, a real browser login, and how the app feels. Use the beta.2 DMG on
your Mac. Tick each box; for anything wrong, note what you did and what you saw (a screenshot
helps).

Test API: `python3 testenv/api-server/server.py` (port 18080) and its collection in
`testenv/api-server/collection`.

## Install and start
- [ ] 1. Open the DMG, drag Rigel to Applications, Replace. It opens without a warning.
- [ ] 2. Bottom-right shows `v0.9.0-beta.2`; clicking it opens About with the GitHub links.

## Files and dialogs
- [ ] 3. Welcome → Open folder… → pick `testenv/api-server/collection` with the system dialog. It opens with a loading card, then the requests.
- [ ] 4. Drag a Postman collection `.json` from Finder onto the window. It imports and opens.
- [ ] 5. Import → paste a cURL command (copy one from your browser's dev tools). It becomes a new tab in the open collection. Paste a second one: both tabs stay.
- [ ] 6. Right-click a folder → Export folder… → the save dialog appears; the file is written where you chose.
- [ ] 7. Response → Save response… writes a file you can open.

## Clipboard and keyboard
- [ ] 8. Response → Copy as cURL, paste into Terminal: it runs and returns the same response.
- [ ] 9. ⌘S, ⌘⇧S, ⌘W, ⌘K (palette), ⌃⌘] / ⌃⌘[ (switch collections) all work, also right after closing a dialog.

## Real sign-ins
- [ ] 10. OAuth 2.0 authorization code (folder 03-auth): Get new token opens your real browser, you approve, the token arrives, Send returns 200.
- [ ] 11. After that, quit and reopen Rigel: the app does not crash and your tabs come back.

## Projects and environments (new)
- [ ] P1. Open a folder that has collections but no project: **Create project here** appears; click it, the project opens.
- [ ] P2. Import a Postman collection with an environment into a new folder: you get `rigel-project.toml`, `environments/`, `collections/<name>/`.
- [ ] P3. With two collections in one project, switch the title-bar environment: both use it. Quit and reopen: the same environment is selected. The picker has no "No environment".
- [ ] P4. Environment editor → Duplicate `local` as `staging`, **Keys only**: values are empty with grey hints from local; Send uses nothing from the hints.
- [ ] P5. Duplicate as `prod`: Production is ticked by itself; secret values are not copied (they show "needs value").
- [ ] P6. Add a key in one environment: it appears (empty, red) in all. Rename it: the dialog lists the requests using it; after Save they use the new name. Delete it: gone everywhere.
- [ ] P7. Leave a used value empty and press Send: "… is missing …. Fill them or send anyway?" Both buttons work. Same strip in the runner.
- [ ] P8. A script with `pm.collectionVariables.set("x", 1)` then `{{x}}` in the next request works; no file in the project changed (check `git status`).
- [ ] P9. New collection with a project open lands in `collections/` and shares its environments; with none open it creates a project.

## Connections (new design)
- [ ] 12. A database request → Connection tab → New connection (SQLite, any file). Add a `prod` tab with a different file. Switch the title-bar environment: the request follows.
- [ ] 13. Switch to an environment without values: the "isn't set up" message shows both buttons, and both work.
- [ ] 14. In prod, a write asks you to type the environment name.
- [ ] 15. View → Connections: the grid, Test all, Test every environment.

## Inbox (crash fixed in beta.2)
- [ ] 16. Start the Inbox, then press Send on any request: no crash.

## Feel
- [ ] 17. Resize the window narrow and wide: nothing overlaps or disappears; the project switcher truncates.
- [ ] 18. Light and dark theme both readable.
- [ ] 19. Anything slow, confusing or ugly? Write it down: those are the most useful notes.

## Windows laptop (separate, if possible before publishing)
- [ ] 20. PowerShell: `irm https://raw.githubusercontent.com/manish59/rigel/main/scripts/install.ps1 | iex` (after beta.2 is published, or use the zip from the dry run), then follow `docs/windows-checklist.md`.
