param(
    [string]$Url = "https://www.youtube.com/",
    [switch]$DebugBuild,
    [switch]$NoBuild
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
$env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"

if (-not $NoBuild) {
    $profile = if ($DebugBuild) { "debug" } else { "release" }
    if ($DebugBuild) {
        & cargo build
    } else {
        & cargo build --release
    }
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}

$exe = if ($DebugBuild) {
    Join-Path $root "target\debug\rust-browser.exe"
} else {
    Join-Path $root "target\release\rust-browser.exe"
}
if (-not (Test-Path $exe)) {
    Write-Error "Не найден $exe. Запустите без -NoBuild."
    exit 1
}

Start-Process -FilePath $exe -ArgumentList $Url
