# FAQ and troubleshooting

## General

**Does Rigel need an account or send telemetry?**
No. There is no sign-in and no telemetry. The desktop app does check GitHub for a new version
once a day; turn that off in **Settings → Updates** ([details](security.md#no-telemetry)).

**Is there a paid edition?**
No. Rigel is Apache-2.0 and fully open source.

**Can I use my Postman collections?**
Yes. [Import them](../guides/import.md). Most Postman scripts run as they are; the exceptions are listed under [Differences from Postman](../guides/scripts-and-tests.md#differences-from-postman).

**Does Rigel test web pages in a browser?**
Rigel tests what your app sends and stores. An optional [browser check](../guides/browser.md) can
drive a real Chrome for the few cases that need it.

**Where is git in the app?**
Git is your own tool. Rigel shows the branch name in the title bar and keeps local state out of git
with a `.gitignore`. Use a terminal, VS Code, GitHub Desktop or JetBrains.

## Install

**Windows says "Windows protected your PC".**
The beta is not code-signed yet. Click **More info**, then **Run anyway**. The one-line PowerShell
installer does not trigger this.

**macOS 15 blocks the app.**
Open **System Settings**, **Privacy & Security**, then **Open Anyway**.

**The app does not start on Linux.**
It needs a Vulkan-capable driver. Mesa's `lavapipe` works without a GPU. If graphics cannot start,
Rigel says so and the `rigel` command still works.

## Projects and files

**"not in a Rigel project; run rigel new project".**
A folder with a `rigel.toml` and no `rigel-project.toml` above it is not opened. Run
`rigel new project`, or in the app choose **Create project here**.

**I upgraded from beta.1 and my collections do not open.**
The project layout changed in beta.2. Re-import your Postman collections, or create a project and
move your collections into `collections/`, environments into `environments/` and connection folders
into `connections/`. Enter your secrets again too.

**A connection file is refused because of `[env.…]`.**
Connections have one set of values now. Write what differs as a `{{variable}}` and put its values in
each environment.

## Variables and environments

**A request says a variable is unresolved.**
Hover it to see where its value should come from. Add it to the environment, or make an earlier
step set it. `rigel env check` lists every missing name.

**A value I set in a script is gone next time.**
Values a script sets live for the run only and are never written to files. Put lasting values in
an environment.

## Secrets

**"Can't decrypt a project's saved secrets".**
The vault was copied from another machine, or changed. Rigel changes nothing. Run
`rigel secrets reset` to set the old file aside, then enter the secrets again.

**macOS asks for the keychain password.**
It asks at most once per session, for the one master key.

## Running

**`rigel run` exits 1 and no tests ran.**
The project is not trusted, so scripts were skipped. Run `rigel trust .`, or pass `--trust` (or set
`RIGEL_TRUST=1`) in CI.

**A connection dot is amber.**
A secret has no value yet, or the project is restricted. Add the value or trust the project.

**A connection dot is red.**
Read the message when you hover the dot. Check the host and port the selected environment gives and
that the service is running.

**Kafka: "The broker says it is at kafka:9092, which this computer can't find."**
See [Host aliases](../guides/host-aliases.md). The reliable fix is the broker's `advertised.listeners`.

**A database write is refused.**
Connections are read-only by default. Set `allow_writes = true` on the connection. In a production
environment writes also ask first.

## Capture

**My app's mail never arrives in the inbox.**
Check the app sends to `127.0.0.1:1025` (or the address the Test services panel shows) with TLS and
STARTTLS off. From Docker use `host.docker.internal` and start the servers with
`--smtp 0.0.0.0:1025 --allow-remote`.

**`rigel.mail.waitFor` times out.**
Use a longer `timeout`, and check your filter. With `runOnly: true`, the recipient must be
`run-<id>+…` or the item must carry the run id.

## Still stuck?

Press Cmd+K and choose **Report a problem…**: it attaches a redacted log. Or open an issue:
<https://github.com/manish59/rigel/issues>.
