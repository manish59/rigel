# A tour of the window

![The Rigel window with its parts labelled: title bar, rail, sidebar, request tabs, request editor, response](../images/layout-tour.png)

```text
+------------------------------------------------------------------------------+
| *  Shop v                      (o) staging v   theme layout search gear      |  title bar
+----+--------------------+----------------------------------------------------+
| Pr | PROJECT     [+]    | [GET List users] [POST Create user x]              |  request tabs
| En | v orders           |----------------------------------------------------|
| Cn |     GET  List      |  URL bar, request panels, response                 |
| Hi | > payments         |                                                    |
| -- |                    |                                                    |
| Ru |                    |                                                    |
| Lo |                    |                                                    |
| Mo |                    |                                                    |
| .. |                    |                                                    |
| Se |                    |                                                    |
+----+--------------------+----------------------------------------------------+
 rail  section sidebar
```

## The title bar

- The **project name** on the left. Its menu has Open project…, New project…, Import…,
  Project settings…, recent projects and Close project. The git branch name shows here too.
- The **environment picker** on the right (the dot shows the environment's colour). Switching
  it changes every request and every connection of the project at once, and the choice is saved.
- The **command palette** (Cmd+K, or Ctrl+K on Windows and Linux). Every command is in it.
- **Save all** appears while something is unsaved. Settings is the gear.

## The rail (left edge)

The rail switches what the sidebar shows:

| Item | Shows | Shortcut (macOS / Windows, Linux) |
|---|---|---|
| Project | The tree of services, folders and requests | ⌃⌘1 / Ctrl+Alt+1 |
| Environments | Your environments, with Edit environments… | ⌃⌘2 / Ctrl+Alt+2 |
| Connections | Databases, messaging, storage, logs and traces, with test buttons | ⌃⌘3 / Ctrl+Alt+3 |
| History | Past sends | ⌃⌘4 / Ctrl+Alt+4 |

Below the divider are the tools: **Runs**, **Load tests** and **Mocks**. **More** lists the
rest: Database, Kafka, Messaging, Realtime, gRPC, Proxy, **Capture inbox**, Network checks,
Network log, Safety, API design, Console and Compare. Settings is at the bottom.

Click the active rail item again (or press Cmd+B) to hide the sidebar.

## The request editor

Each request has panels: **Params**, **Authorization**, **Headers**, **Body**, **Scripts**,
**Settings** and **Docs**. The URL bar highlights `{{variables}}`; hover one to see where its
value comes from. A variable nothing gives a value is flagged.

## The response

Status, time and size on top, then **Pretty**, **Tree**, **Raw**, **Headers**, **Cookies**,
**Tests**, **Output**, **Timeline** and **Request**. Large responses are spooled to disk, so
a 50 MB body opens quickly.

## Words Rigel uses

The app says **project**, **folder** (a top-level folder is a *service folder*) and
**request**. Values come from the **Environment**, or from **earlier steps** (what a script
passed on). See [Variables and secrets](../concepts/variables-and-secrets.md).
