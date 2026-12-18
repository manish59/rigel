# Install Rigel (desktop app + `rigel` CLI) for the current user on Windows. No admin needed.
#
#   irm https://raw.githubusercontent.com/manish59/rigel/main/scripts/install.ps1 | iex
#   & ([scriptblock]::Create((irm https://raw.githubusercontent.com/manish59/rigel/main/scripts/install.ps1))) -Version 0.9.0-beta.1
#   powershell -ExecutionPolicy Bypass -File scripts\install.ps1 [options]
#
#   -Version X      a specific release (default: the newest of -Channel)
#   -Channel beta   newest release including pre-releases (default: stable)
#   -CliOnly        only the `rigel` command
#   -FromSource     build this checkout instead (needs VS Build Tools, CMake, Perl, NASM;
#                   Rust is set up privately if missing or too old)
#   -NoPython       with -FromSource: build without the Python script engine
#   -Check          check prerequisites only
#   -Uninstall      remove what this script installed (prebuilt or from source)
#   -WithMcp        also connect Rigel's MCP server to the AI assistants found (Claude Code,
#                   Codex, Cursor, ...) without asking (env RIGEL_WITH_MCP=1)
#   -NoMcp          never offer to connect AI assistants (env RIGEL_NO_MCP=1)
#
# AI assistants: after installing, the script looks for installed assistants. If it finds any
# and the console is interactive, it asks once whether to add Rigel's MCP server to their
# user-level config (`rigel mcp install --client all --scope user --write`); otherwise it only
# prints that command. It never trusts a project and never lets the agent write without asking.
# -Uninstall removes the entries again.
#
# Environment: RIGEL_VERSION, RIGEL_CHANNEL, RIGEL_REPO, RIGEL_RELEASE_BASE_URL (download
# from here instead of GitHub; needs RIGEL_VERSION), RIGEL_INSTALL_DIR, RIGEL_RUST_DIR.
#
# Installs to %LOCALAPPDATA%\Programs\Rigel, adds a Start menu shortcut and puts that folder on
# the user PATH. Every download is checked against the release's SHA256SUMS first; a mismatch
# stops the install. Files fetched here carry no Mark-of-the-Web, so the unsigned beta starts
# without a SmartScreen prompt.
#
# From source: if Rust is missing or older than the workspace's rust-version, a private
# toolchain goes to %LOCALAPPDATA%\rigel\rust (RUSTUP_HOME/CARGO_HOME set for this build only);
# your own rustup default, %USERPROFILE%\.cargo and PATH are never changed.
param(
    [string]$Version = $env:RIGEL_VERSION,
    [string]$Channel = $(if ($env:RIGEL_CHANNEL) { $env:RIGEL_CHANNEL } else { "stable" }),
    [switch]$CliOnly,
    [switch]$FromSource,
    [switch]$NoPython,
    [switch]$Check,
    [switch]$Uninstall,
    [switch]$WithMcp = ($env:RIGEL_WITH_MCP -eq "1"),
    [switch]$NoMcp = ($env:RIGEL_NO_MCP -eq "1")
)
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue" # Invoke-WebRequest is far slower with the progress bar

# Everything lives in a function so `irm ... | iex` never runs `exit` in the user's shell.
function Install-Rigel {
    $repo = if ($env:RIGEL_REPO) { $env:RIGEL_REPO } else { "manish59/rigel" }
    $dest = if ($env:RIGEL_INSTALL_DIR) { $env:RIGEL_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA "Programs\Rigel" }
    $rustDir = if ($env:RIGEL_RUST_DIR) { $env:RIGEL_RUST_DIR } else { Join-Path $env:LOCALAPPDATA "rigel\rust" }
    $shortcut = Join-Path ([Environment]::GetFolderPath("Programs")) "Rigel.lnk"
    function Say($m) { Write-Host "==> $m" }

    if ($Uninstall) {
        # Disconnect the AI assistants first (best effort): the command needs the binary.
        $exe = Join-Path $dest "rigel.exe"
        if (Test-Path $exe) {
            try {
                & $exe mcp uninstall --client all --scope user --write
                if ($LASTEXITCODE -ne 0) { Say "Could not remove Rigel from every AI assistant config; check them by hand." }
            } catch { Say "Could not remove Rigel from the AI assistant configs; check them by hand." }
        }
        Remove-Item -Recurse -Force $dest -ErrorAction SilentlyContinue
        Remove-Item -Force $shortcut -ErrorAction SilentlyContinue
        Remove-Item -Recurse -Force $rustDir -ErrorAction SilentlyContinue
        $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
        if ($userPath) {
            $kept = ($userPath -split ";") | Where-Object { $_ -and $_ -ne $dest }
            [Environment]::SetEnvironmentVariable("Path", ($kept -join ";"), "User")
        }
        Say "Removed Rigel. Your collections and settings were left in place."
        Say "(An MSI install is removed from Settings > Apps > Rigel.)"
        return
    }
    if ($Channel -notin @("stable", "beta")) { throw "-Channel must be stable or beta" }

    if ($FromSource) { Install-FromSource -Dest $dest -RustDir $rustDir -Shortcut $shortcut; return }

    # ------------------------------------------------------------------- prebuilt
    $arch = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
    $targets = if ($arch -eq "ARM64") {
        @("aarch64-pc-windows-msvc", "x86_64-pc-windows-msvc") # x64 runs emulated if no ARM build
    } else { @("x86_64-pc-windows-msvc") }
    if ($Check) { Say "Prerequisites OK (prebuilt for $($targets[0]))"; return }

    $ver = if ($Version) { $Version.TrimStart("v") } else { "" }
    $base = $env:RIGEL_RELEASE_BASE_URL
    if ($base) {
        if (-not $ver) { throw "RIGEL_RELEASE_BASE_URL needs RIGEL_VERSION (or -Version)" }
        $base = $base.TrimEnd("/")
    } else {
        if (-not $ver) {
            $api = "https://api.github.com/repos/$repo/releases"
            $headers = @{ "Accept" = "application/vnd.github+json"; "User-Agent" = "rigel-installer" }
            $tag = $null
            if ($Channel -eq "stable") {
                try { $tag = (Invoke-RestMethod -Headers $headers "$api/latest").tag_name } catch { $tag = $null }
            }
            if (-not $tag) {
                try { $tag = @(Invoke-RestMethod -Headers $headers "$api`?per_page=1")[0].tag_name } catch { $tag = $null }
                if ($tag -and $Channel -eq "stable") { Say "No stable release yet; using the newest pre-release." }
            }
            if (-not $tag) {
                throw "No Rigel release found on github.com/$repo yet. Build from a checkout instead: git clone https://github.com/$repo; .\rigel\scripts\install.ps1 -FromSource"
            }
            $ver = $tag.TrimStart("v")
        }
        $base = "https://github.com/$repo/releases/download/v$ver"
    }

    $tmp = Join-Path ([IO.Path]::GetTempPath()) ("rigel-install-" + [Guid]::NewGuid().ToString("N"))
    New-Item -ItemType Directory -Force $tmp | Out-Null
    try {
        try { Invoke-WebRequest -UseBasicParsing "$base/SHA256SUMS" -OutFile "$tmp\SHA256SUMS" }
        catch { throw "Release $ver has no SHA256SUMS at $base; refusing to install unverified files (no such release? try -FromSource)" }
        $sums = @{}
        foreach ($line in Get-Content "$tmp\SHA256SUMS") {
            if ($line -match '^([0-9a-fA-F]{64}) \*?(.+)$') { $sums[$Matches[2].Trim()] = $Matches[1].ToLower() }
        }
        $target = $targets | Where-Object { $sums.ContainsKey("rigel-$ver-$_.zip") } | Select-Object -First 1
        if (-not $target) { throw "Release $ver has no Windows build ($($targets -join ', '))" }
        if ($target -ne $targets[0]) { Say "No $($targets[0]) build in $ver; installing $target (runs emulated)." }

        function Fetch($name) {
            if (-not $sums.ContainsKey($name)) { throw "$name is not listed in SHA256SUMS" }
            Say "Downloading $name"
            $f = Join-Path $tmp $name
            Invoke-WebRequest -UseBasicParsing "$base/$name" -OutFile $f
            $got = (Get-FileHash -Algorithm SHA256 $f).Hash.ToLower()
            if ($got -ne $sums[$name]) {
                throw "Checksum mismatch for $name (expected $($sums[$name]), got $got); nothing was installed"
            }
            return $f
        }
        $cliZip = Fetch "rigel-$ver-$target.zip"
        $deskZip = if (-not $CliOnly) { Fetch "rigel-desktop-$ver-$target.zip" } else { $null }

        # Everything is verified: install.
        Say "Installing Rigel $ver for $target to $dest"
        New-Item -ItemType Directory -Force $dest | Out-Null
        Expand-Archive -Force $cliZip -DestinationPath "$tmp\cli"
        Copy-Item -Force (Get-ChildItem -Recurse "$tmp\cli" -Filter rigel.exe | Select-Object -First 1).FullName $dest
        if ($deskZip) {
            Expand-Archive -Force $deskZip -DestinationPath "$tmp\desk"
            $exe = Get-ChildItem -Recurse "$tmp\desk" -Filter rigel-desktop.exe | Select-Object -First 1
            Copy-Item -Force $exe.FullName $dest
            $ico = Join-Path $exe.DirectoryName "rigel.ico"
            if (Test-Path $ico) { Copy-Item -Force $ico $dest }
            Add-Shortcut -Dest $dest -Shortcut $shortcut
        }
        Add-ToUserPath $dest
        Connect-Mcp $dest
        Say "Done. Open Rigel from the Start menu, or run 'rigel --help' in a new terminal."
    } finally {
        Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
    }
}

function Add-Shortcut([string]$Dest, [string]$Shortcut) {
    $ws = New-Object -ComObject WScript.Shell
    $lnk = $ws.CreateShortcut($Shortcut)
    $lnk.TargetPath = Join-Path $Dest "rigel-desktop.exe"
    $lnk.WorkingDirectory = $Dest
    $ico = Join-Path $Dest "rigel.ico"
    if (Test-Path $ico) { $lnk.IconLocation = $ico }
    $lnk.Save()
}

function Add-ToUserPath([string]$Dir) {
    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    if (-not $userPath) { $userPath = "" }
    if (($userPath -split ";") -notcontains $Dir) {
        $new = if ($userPath) { "$userPath;$Dir" } else { $Dir }
        [Environment]::SetEnvironmentVariable("Path", $new, "User")
        Write-Host "==> Added $Dir to your PATH (open a new terminal to use 'rigel')."
    }
    if (($env:Path -split ";") -notcontains $Dir) { $env:Path = "$env:Path;$Dir" }
}

# Offers to add Rigel's MCP server to the AI assistants found on this machine.
function Connect-Mcp([string]$Dir) {
    if ($NoMcp) { return }
    $exe = Join-Path $Dir "rigel.exe"
    if (-not (Test-Path $exe)) { return }
    $cmd = "rigel mcp install --client all --scope user --write"
    try { $found = @(& $exe mcp status --porcelain 2>$null) } catch { return }
    if ($LASTEXITCODE -ne 0) { return }
    # Every tool, validation included (`rigel mcp` alone serves only `core`, ADR 0049); a
    # release without profiles does not know the flag.
    $profileArgs = @()
    try { if (@(& $exe mcp install --help 2>$null) -match '--profile') { $profileArgs = @('--profile', 'all') } } catch { }
    if ($profileArgs.Count -gt 0) { $cmd = "$cmd --profile all" }
    $names = @($found | ForEach-Object { $p = $_ -split "`t"; if ($p.Count -ge 3 -and $p[2] -eq "not-connected") { $p[1] } })
    if ($names.Count -eq 0) { return }
    $list = $names -join ", "
    if (-not $WithMcp) {
        # Nobody to ask in CI, a non-interactive host or redirected input: print the command.
        if ($env:CI -or -not [Environment]::UserInteractive -or [Console]::IsInputRedirected) {
            Write-Host "==> Found AI assistants ($list). To connect Rigel's MCP server to them, run: $cmd"
            return
        }
        try { $answer = Read-Host "Connect Rigel to $list? [Y/n]" }
        catch {
            Write-Host "==> Found AI assistants ($list). To connect Rigel's MCP server to them, run: $cmd"
            return
        }
        if ($answer -and $answer -notmatch '^(y|yes)$') {
            Write-Host "==> Skipped. To connect later, run: $cmd"
            return
        }
    }
    try {
        & $exe mcp install --client all --scope user --write @profileArgs
        if ($LASTEXITCODE -ne 0) { Write-Host "==> Could not connect every assistant. Run `"$cmd`" to see why." }
    } catch { Write-Host "==> Could not connect the AI assistants ($($_.Exception.Message)). Run `"$cmd`" to see why." }
}

# `rustc --version` of $Rustc is at least $Need ("1.97")?
function Test-RustVersion([string]$Rustc, [string]$Need) {
    try { $out = & $Rustc --version 2>$null } catch { return $false }
    if (-not $out -or $out -notmatch '^rustc (\d+)\.(\d+)\.(\d+)') { return $false }
    $have = [version]"$($Matches[1]).$($Matches[2]).$($Matches[3])"
    $want = [version]($(if ($Need -match '^\d+\.\d+$') { "$Need.0" } else { $Need }))
    return $have -ge $want
}

function Install-FromSource([string]$Dest, [string]$RustDir, [string]$Shortcut) {
    if (-not $PSScriptRoot) { throw "-FromSource runs from a checkout: git clone https://github.com/manish59/rigel; .\rigel\scripts\install.ps1 -FromSource" }
    $root = Split-Path -Parent $PSScriptRoot
    $need = (Select-String -Path (Join-Path $root "Cargo.toml") -Pattern '^rust-version = "(.+)"' |
        Select-Object -First 1).Matches[0].Groups[1].Value

    $sysRustc = Get-Command rustc -ErrorAction SilentlyContinue
    if ((Get-Command cargo -ErrorAction SilentlyContinue) -and $sysRustc -and (Test-RustVersion $sysRustc.Source $need)) {
        Write-Host "==> Using installed Rust ($(& rustc --version))"
    } else {
        # Private toolchain, for this process only.
        $env:RUSTUP_HOME = Join-Path $RustDir "rustup"
        $env:CARGO_HOME = Join-Path $RustDir "cargo"
        $env:Path = "$(Join-Path $env:CARGO_HOME 'bin');$env:Path"
        $rustup = Join-Path $env:CARGO_HOME "bin\rustup.exe"
        if (Test-Path $rustup) {
            Write-Host "==> Updating Rigel's private Rust toolchain in $RustDir"
            & $rustup update stable --no-self-update | Out-Null
        } else {
            $found = if ($sysRustc) { & rustc --version } else { "none" }
            Write-Host "==> Rust $need+ is needed (found: $found). Installing a private toolchain in $RustDir"
            Write-Host "==> (your own Rust setup is not changed)"
            $a = if (($env:PROCESSOR_ARCHITEW6432, $env:PROCESSOR_ARCHITECTURE) -contains "ARM64") { "aarch64" } else { "x86_64" }
            $init = Join-Path ([IO.Path]::GetTempPath()) "rustup-init-rigel.exe"
            Invoke-WebRequest -UseBasicParsing "https://static.rust-lang.org/rustup/dist/$a-pc-windows-msvc/rustup-init.exe" -OutFile $init
            & $init -y --no-modify-path --profile minimal --default-toolchain stable | Out-Null
            Remove-Item -Force $init -ErrorAction SilentlyContinue
        }
        if (-not (Test-RustVersion (Join-Path $env:CARGO_HOME "bin\rustc.exe") $need)) {
            throw "Could not set up Rust $need+ in $RustDir"
        }
        Write-Host "==> Using Rust $(& (Join-Path $env:CARGO_HOME 'bin\rustc.exe') --version) from $RustDir"
    }

    $missing = @("cmake", "perl", "nasm") | Where-Object { -not (Get-Command $_ -ErrorAction SilentlyContinue) }
    $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
    $vc = (Test-Path $vswhere) -and (& $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath)
    if (-not $vc) { $missing += "Visual Studio Build Tools (C++)" }
    if ($missing) {
        throw "Missing: $($missing -join ', '). Install with: winget install Kitware.CMake StrawberryPerl.StrawberryPerl NASM.NASM Microsoft.VisualStudio.2022.BuildTools (C++ workload)"
    }
    if ($Check) { Write-Host "==> Prerequisites OK"; return }

    $cargoArgs = @("build", "--profile", "local", "--locked", "-p", "rigel-cli", "-p", "rigel-desktop")
    if ($NoPython) { $cargoArgs += "--no-default-features" }
    Write-Host "==> Building Rigel (local profile: optimized, built in parallel)."
    Push-Location $root
    try {
        & cargo @cargoArgs
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
    } finally { Pop-Location }

    New-Item -ItemType Directory -Force $Dest | Out-Null
    Copy-Item -Force (Join-Path $root "target\local\rigel.exe") $Dest
    Copy-Item -Force (Join-Path $root "target\local\rigel-desktop.exe") $Dest
    Copy-Item -Force (Join-Path $root "packaging\icons\rigel.ico") $Dest
    Add-Shortcut -Dest $Dest -Shortcut $Shortcut
    Add-ToUserPath $Dest
    Connect-Mcp $Dest
    Write-Host "==> Installed Rigel to $Dest (Start menu: Rigel). Update later with: git pull; .\scripts\install.ps1 -FromSource"
}

Install-Rigel
