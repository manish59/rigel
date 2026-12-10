# Project

**What it is.** A project is your app. It is one folder, normally one git repository, that
groups everything needed to test that app: environments, connections and one collection per
service. Every collection lives in a project, so there is one layout.

![The project tree in the sidebar: the project, its service folders, then folders and requests](../images/project-tree.png)

## On disk

```text
shop/
  rigel-project.toml         # name, id, selected environment
  environments/
  connections/
  collections/
    orders/
    payments/
  .gitignore                 # keeps .rigel/ and environments/.local/ out of git
```

`rigel-project.toml`:

```toml
name = "Shop"
id = "4b0c2a4e-..."          # random; scopes this project's secrets. Leave it alone.
environment = "local"        # used by `rigel run`, `rigel send` and MCP when you pass no -e
```

## Create one

**In the app:** welcome screen, **New project…**. Give it a name and a folder. Rigel writes the
project, a working green `local` environment with a `base_url`, and a first collection.
See [Create a project](../guides/create-project.md).

**With the CLI:**

```sh
rigel new project shop --name Shop --base-url http://localhost:3000
```

Or scaffold a project with a collection in it from a template:

```sh
rigel new my-api                       # my-api/ becomes the project
rigel new my-tests --template crud-flow
rigel new --list-templates
```

Opening a folder that is not a project offers **Create project here** in the app. The CLI says
`not in a Rigel project; run rigel new project`.

## In the sidebar

The Project tree is one tree: the project, its service folders (one per
`collections/<service>/`), then their folders and requests. Click a request of another service
and that service becomes current at once.
