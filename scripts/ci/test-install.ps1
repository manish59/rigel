# CI: exercise scripts/install.ps1 against a fake local release (no network to github.com):
# install the way `irm ... | iex` does, `rigel --version`, a tampered download must fail,
# uninstall leaves nothing. Run from the repository root after scripts/ci/fake-release.sh.
#
#   pwsh scripts/ci/test-install.ps1 -Release <dir> -Version 0.0.0-ci
param(
    [Parameter(Mandatory = $true)][string]$Release,
    [string]$Version = "0.0.0-ci"
)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent (Split-Path -Parent $PSScriptRoot)
$Release = (Resolve-Path $Release).Path
$port = 8766
$server = Start-Process -PassThru -WindowStyle Hidden python -ArgumentList @("-m", "http.server", "$port", "--bind", "127.0.0.1", "--directory", $Release)
try {
    foreach ($i in 1..40) {
        try { Invoke-WebRequest -UseBasicParsing "http://127.0.0.1:$port/SHA256SUMS" | Out-Null; break } catch { Start-Sleep -Milliseconds 250 }
    }
    $dest = Join-Path $env:RUNNER_TEMP "rigel-install-test"
    $env:RIGEL_INSTALL_DIR = $dest
    $env:RIGEL_RELEASE_BASE_URL = "http://127.0.0.1:$port"
    $env:RIGEL_VERSION = $Version
    $script = Get-Content -Raw (Join-Path $root "scripts\install.ps1")

    Write-Host "== install (as irm | iex does)"
    # A child scope, like an interactive prompt: install.ps1's own param($Version) must not
    # collide with this script's typed $Version parameter ("variable has been optimized").
    & { Invoke-Expression $script }
    & (Join-Path $dest "rigel.exe") --version
    if ($LASTEXITCODE -ne 0) { throw "rigel --version failed" }
    if (-not (Test-Path (Join-Path $dest "rigel-desktop.exe"))) { throw "rigel-desktop.exe missing" }
    $lnk = Join-Path ([Environment]::GetFolderPath("Programs")) "Rigel.lnk"
    if (-not (Test-Path $lnk)) { throw "Start menu shortcut missing" }
    if (([Environment]::GetEnvironmentVariable("Path", "User") -split ";") -notcontains $dest) { throw "not on the user PATH" }
    # Files fetched by the script have no Mark-of-the-Web (no SmartScreen prompt).
    if (Get-Item (Join-Path $dest "rigel-desktop.exe") -Stream Zone.Identifier -ErrorAction SilentlyContinue) {
        throw "rigel-desktop.exe carries a Zone.Identifier"
    }

    Write-Host "== a tampered download is refused"
    $sumsFile = Join-Path $Release "SHA256SUMS"
    $good = Get-Content -Raw -Path $sumsFile
    ($good -replace '(?m)^[0-9a-f]{8}', '00000000') | Set-Content -NoNewline -Path $sumsFile
    Remove-Item -Force (Join-Path $dest "rigel.exe")
    $failed = $false
    try { & ([scriptblock]::Create($script)) -CliOnly } catch { $failed = $true; Write-Host "refused: $_" }
    if (-not $failed) { throw "install succeeded with a bad checksum" }
    if (Test-Path (Join-Path $dest "rigel.exe")) { throw "rigel.exe was installed despite the mismatch" }
    Set-Content -NoNewline -Path $sumsFile -Value $good

    Write-Host "== uninstall"
    & ([scriptblock]::Create($script)) -Uninstall
    if (Test-Path $dest) { throw "$dest still exists" }
    if (Test-Path $lnk) { throw "shortcut still exists" }
    if (([Environment]::GetEnvironmentVariable("Path", "User") -split ";") -contains $dest) { throw "still on the user PATH" }
    Write-Host "install.ps1 OK"
} finally {
    Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue
}
