# Install

Rigel runs on macOS (Apple silicon and Intel), Linux (Wayland or X11) and Windows 10 and 11
(x64). It needs 4 GB of RAM and no dedicated graphics card.

## Option 1: one line (recommended)

The script downloads the latest release, checks every file against the release's `SHA256SUMS`
(a mismatch stops the install), and installs for your user. It needs no admin rights and no
Rust.

macOS and Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/manish59/rigel/main/scripts/install.sh | sh
```

Windows (PowerShell):

```powershell
irm https://raw.githubusercontent.com/manish59/rigel/main/scripts/install.ps1 | iex
```

It installs both the desktop app and the `rigel` command:

| System | Desktop app | `rigel` command |
|---|---|---|
| macOS | `~/Applications/Rigel.app` | `~/.local/bin/rigel` |
| Linux | an app-menu entry | `~/.local/bin/rigel` |
| Windows | Start menu entry | `%LOCALAPPDATA%\Programs\Rigel` (added to your `PATH`; open a new terminal) |

Files the script downloads are not quarantined, so the unsigned beta opens without a
Gatekeeper or SmartScreen prompt.

Useful options (macOS and Linux):

```sh
curl -fsSL https://raw.githubusercontent.com/manish59/rigel/main/scripts/install.sh | sh -s -- --cli-only
curl -fsSL https://raw.githubusercontent.com/manish59/rigel/main/scripts/install.sh | sh -s -- --version 0.9.0-beta.4
curl -fsSL https://raw.githubusercontent.com/manish59/rigel/main/scripts/install.sh | sh -s -- --uninstall
```

On Windows use the scriptblock form to pass `-Version`, `-Channel`, `-CliOnly` or `-Uninstall`,
or set `RIGEL_VERSION` or `RIGEL_CHANNEL` first. The install scripts are also copied next to
this guide: [install.sh](../install.sh) and [install.ps1](../install.ps1).

## Option 2: download a package

Open the [releases page](https://github.com/manish59/rigel/releases) and pick:

- `.msi` for Windows
- `.dmg` for macOS
- `.deb`, `.rpm` or `.AppImage` for Linux

Beta builds are not signed yet, so the first start asks once:

- **Windows:** "Windows protected your PC" appears. Click **More info**, then **Run anyway**.
- **macOS 15:** open **System Settings**, then **Privacy & Security**, then **Open Anyway**.

## Option 3: build from source

You need CMake (for the Kafka client). The script sets up Rust privately if it is missing.

```sh
git clone https://github.com/manish59/rigel && cd rigel
./scripts/install.sh --from-source --deps        # macOS and Ubuntu/Debian
```

Windows build steps are in the
[Windows install notes](https://github.com/manish59/rigel/blob/main/docs/install-windows.md).

## Check it works

```sh
rigel --version
```

Open the app from your applications menu or Start menu.

## Connect your AI assistants

If the script finds Claude Code, Codex, Cursor, Gemini CLI or another supported assistant, it
asks once whether to add Rigel's MCP server to it. Say yes, or run it later:

```sh
rigel mcp status
rigel mcp install --client all --scope user --write --profile all
```

The script and the app's Connect button register `--profile all` (every tool, validation
included); `rigel mcp` alone serves the smaller `core` set. `--with-mcp` answers yes up front
and `--no-mcp` skips the question. See
[Set up your AI assistant](../validation/ai-assistant.md).

## Updates

The app checks for updates and the CLI has `rigel update check` and `rigel update apply`.
Updates are signed, and a mismatched signature is refused.
