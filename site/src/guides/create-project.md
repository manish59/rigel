# Create a project

A project is one folder for the app you test. You can start empty, from a template, or by
importing what you already have.

## In the app

1. On the welcome screen choose **New project…** (also in the title bar's project menu).
2. Fill in the dialog: a **name**, a **folder**, a **template**, and the **base URL** of your
   app (for example `http://localhost:3000`).
3. Click **Create**.

![The New project dialog with name, folder, template and base URL](../images/new-project-dialog.png)

Rigel writes the project file, a green `local` environment that holds `base_url`, a
`.gitignore` that keeps local state out of git, and a first collection under `collections/`.

The sidebar then shows the project. A new empty project says "Nothing here yet. New request
(⌘N) · Import". Press **Cmd+N** to make your first request; with no folder yet Rigel makes
`collections/api` for it.

## Add more services

One collection per service keeps tests tidy. In the Project tree use the header's **New
folder**, or a template (**New folder from a template…** in the project menu). Each top-level
folder becomes `collections/<name>/`.

## With the CLI

```sh
rigel new project shop --name Shop --base-url http://localhost:3000
cd shop
rigel new billing                      # inside a project: adds collections/billing/
rigel env list
```

Outside a project, `rigel new my-api` makes `my-api/` the project and puts the collection in
`my-api/collections/my-api/`. Start from a template with `--template`; `rigel new
--list-templates` lists them (for example `crud-flow`).

## Open an existing project

**Open project…** and pick the folder. Rigel opens the project that was open when you quit.

If you pick a folder that is not a project, Rigel asks **Make *name* a project?** One click
writes `rigel-project.toml` and a `local` environment, then opens it.

## Put it in git

The project folder is the repository. Use your own tools (terminal, VS Code, GitHub Desktop):

```sh
cd shop
git init
git add .
git commit -m "Add Rigel tests"
```

Secrets are not in these files, and personal values in `environments/.local/` are ignored. A
teammate clones the repository, opens it as a project and fills in their own secrets.

## Next

- [Import](import.md) a Postman collection, cURL command or OpenAPI spec.
- [Work with environments](environments.md).
