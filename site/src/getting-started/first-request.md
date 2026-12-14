# First launch and first request

## First launch

Open Rigel. The welcome screen is project first:

![The Rigel welcome screen with New project, Open project, Clone from git and Import](../images/welcome-screen.png)

- **New project…** makes a project for your app (see [Create a project](../guides/create-project.md)).
- **Open project…** opens a folder that already is a project.
- **Import…** brings in Postman, Insomnia, Bruno, OpenAPI, HAR or cURL.
- **Just try a request** opens a blank scratch request. Nothing is written to a folder of
  yours until you save it.

Rigel has no sign-in and sends no telemetry. The desktop app checks GitHub for updates once a
day; you can turn that off in **Settings → Updates**.

## Try the built-in demo

If you built Rigel from source and want to look around, the app has an offline demo API and
collection:

```sh
cargo run -p rigel-desktop --release -- --demo
```

## Your first request

1. Press **Cmd+N** (**Ctrl+N** on Windows and Linux) for a new request.
2. Type a URL in the URL bar, for example `https://httpbin.org/get?hello=world`.
3. Press **Cmd+Enter** (**Ctrl+Enter**) to send.

The status, size and timing appear above the response. **Pretty**, **Raw**, **Headers**,
**Cookies** and **Tests** show the answer in different ways. **Preview** shows the exact
request before it is sent.

![A GET request sent: URL bar, params, and a 200 OK response with Pretty view](../images/first-request.png)

## The same thing in the terminal

`rigel send` is curl with assertions:

```sh
rigel send GET https://httpbin.org/get?hello=world --expect status=200
```

```text
200 OK · <time> · <size>
{ ... the response body ... }
expect ok: status=200
```

## Save it

Press **Cmd+S**. Rigel asks which project to save into (a recent one, **Existing project…**,
or a new one) and writes one readable file per request, for example `list-users.req.toml`.
You can edit those files in any editor.

Next: [a tour of the window](tour.md), then [how the pieces fit](../concepts/overview.md).
