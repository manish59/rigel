# Build Rigel from this checkout and install it for the current user (Windows).
#
#   powershell -ExecutionPolicy Bypass -File scripts\install.ps1
#   ... -NoPython     build without the Python script engine
#   ... -Uninstall    remove what this script installed
#
# Installs to %LOCALAPPDATA%\Programs\Rigel, adds a Start menu shortcut and puts that
# folder on the user PATH. Needs Rust (https://rustup.rs) with the MSVC toolchain,
# Visual Studio Build Tools (C++), CMake, Perl and NASM (the Kafka client builds C code).
# Not yet verified on a real Windows machine: report problems as GitHub issues.
param([switch]$NoPython, [switch]$Uninstall)
$ErrorActionPreference = "Stop"

$root = Split-Path -Parent $PSScriptRoot
$dest = Join-Path $env:LOCALAPPDATA "Programs\Rigel"
$shortcut = Join-Path ([Environment]::GetFolderPath("Programs")) "Rigel.lnk"

if ($Uninstall) {
    Remove-Item -Recurse -Force $dest -ErrorAction SilentlyContinue
    Remove-Item -Force $shortcut -ErrorAction SilentlyContinue
    Write-Host "Removed Rigel. Your collections and settings were left in place."
    exit 0
}

foreach ($tool in "cargo", "cmake", "perl", "nasm") {
    if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) {
        Write-Error "$tool is not installed. Rust: https://rustup.rs ; others: winget install Kitware.CMake StrawberryPerl.StrawberryPerl NASM.NASM"
    }
}

$args = @("build", "--profile", "install", "--locked", "-p", "rigel-cli", "-p", "rigel-desktop")
if ($NoPython) { $args += "--no-default-features" }
Write-Host "==> Building Rigel (install profile: optimized, built in parallel)."
Push-Location $root
try { & cargo @args; if ($LASTEXITCODE -ne 0) { throw "cargo build failed" } } finally { Pop-Location }

New-Item -ItemType Directory -Force $dest | Out-Null
Copy-Item (Join-Path $root "target\install\rigel.exe") $dest -Force
Copy-Item (Join-Path $root "target\install\rigel-desktop.exe") $dest -Force
Copy-Item (Join-Path $root "packaging\icons\rigel.ico") $dest -Force

$ws = New-Object -ComObject WScript.Shell
$lnk = $ws.CreateShortcut($shortcut)
$lnk.TargetPath = Join-Path $dest "rigel-desktop.exe"
$lnk.IconLocation = Join-Path $dest "rigel.ico"
$lnk.Save()

$userPath = [Environment]::GetEnvironmentVariable("Path", "User")
if (($userPath -split ";") -notcontains $dest) {
    [Environment]::SetEnvironmentVariable("Path", "$userPath;$dest", "User")
    Write-Host "Added $dest to your PATH (open a new terminal to use 'rigel')."
}
Write-Host "==> Installed Rigel to $dest (Start menu: Rigel)"
