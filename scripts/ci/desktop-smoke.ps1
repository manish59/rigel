# CI: run `rigel-desktop --smoke-test` (Windows), screenshot the window while it shows the
# response, collect logs into $OutDir, and fail on a non-zero exit or a timeout.
#
#   pwsh scripts/ci/desktop-smoke.ps1 -Exe target\debug\rigel-desktop.exe -OutDir smoke-out
param(
    [Parameter(Mandatory = $true)][string]$Exe,
    [string]$OutDir = "smoke-out",
    [int]$TimeoutSec = 90
)
$ErrorActionPreference = "Stop"
New-Item -ItemType Directory -Force $OutDir | Out-Null
$OutDir = (Resolve-Path $OutDir).Path
$result = Join-Path $OutDir "smoke-result.json"
Remove-Item -Force $result -ErrorAction SilentlyContinue

$p = Start-Process -FilePath $Exe -PassThru `
    -ArgumentList @("--smoke-test", "--smoke-out=$result", "--smoke-hold-ms=5000") `
    -RedirectStandardOutput (Join-Path $OutDir "stdout.txt") `
    -RedirectStandardError (Join-Path $OutDir "stderr.txt")
$null = $p.Handle # keeps ExitCode readable after the process ends

$deadline = (Get-Date).AddSeconds($TimeoutSec)
while (-not (Test-Path $result) -and -not $p.HasExited -and (Get-Date) -lt $deadline) {
    Start-Sleep -Milliseconds 250
}
Start-Sleep -Milliseconds 1500 # let the response paint

try {
    Add-Type -AssemblyName System.Windows.Forms, System.Drawing
    $b = [System.Windows.Forms.SystemInformation]::VirtualScreen
    $bmp = New-Object System.Drawing.Bitmap $b.Width, $b.Height
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen($b.Left, $b.Top, 0, 0, $bmp.Size)
    $bmp.Save((Join-Path $OutDir "smoke-windows.png"), [System.Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $bmp.Dispose()
} catch {
    Write-Warning "screenshot failed: $_"
}

if (-not $p.WaitForExit(30000)) {
    Stop-Process -Id $p.Id -Force -ErrorAction SilentlyContinue
    Write-Error "rigel-desktop --smoke-test did not exit"
}
Get-ChildItem -Directory -Path ([IO.Path]::GetTempPath()) -Filter "rigel-demo-diag-$($p.Id)" -ErrorAction SilentlyContinue |
    ForEach-Object { Copy-Item -Recurse -Force $_.FullName $OutDir }

Write-Host "--- stdout"; Get-Content (Join-Path $OutDir "stdout.txt") -ErrorAction SilentlyContinue
Write-Host "--- stderr"; Get-Content (Join-Path $OutDir "stderr.txt") -ErrorAction SilentlyContinue
$code = $p.ExitCode
if ($code -ne 0) { Write-Error "rigel-desktop --smoke-test exited with $code" }
$json = Get-Content $result -Raw | ConvertFrom-Json
if ($json.smoke -ne "ok") { Write-Error "smoke test failed: $($json | ConvertTo-Json -Compress)" }
Write-Host "smoke OK: $($json | ConvertTo-Json -Compress)"
