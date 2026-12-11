# Build the PUBLIC Hub Desktop binary (the one published to J-KAMMA/hub-desktop-build).
# Keep this script ASCII-only for Windows PowerShell 5.1.
#
# DEX (RealDEX swap and bridge) is development-only (2026-12-12, owner decision) and is never in a public release:
#   1. this script builds with the default features (no `dex`) and refuses any feature switch in the environment,
#   2. scripts/release-gate-dex.mjs --source must pass before the build,
#   3. scripts/release-gate-dex.mjs <exe> must find no DEX string in the built binary,
#   4. the user folder and the repository path must not be in the binary (paths are remapped).
# A local build for the owner's machine is install-local.ps1, which builds WITH the feature.
param(
    [string]$OutputDirectory
)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$repo = Split-Path (Split-Path $root -Parent) -Parent
$tauri = Join-Path $root 'src-tauri'

foreach ($name in 'CARGO_BUILD_FEATURES', 'CARGO_FEATURES', 'HUB_DEX') {
    if ([Environment]::GetEnvironmentVariable($name, 'Process')) { throw "$name is set; a public release is built with the default features only" }
}

node (Join-Path $PSScriptRoot 'release-gate-dex.mjs') --source
if ($LASTEXITCODE -ne 0) { throw 'release gate (sources) failed' }

$flags = @("--remap-path-prefix=$repo=/hub")
if ($env:CARGO_HOME) { $flags += "--remap-path-prefix=$($env:CARGO_HOME)=/cargo" }
if ($env:USERPROFILE) { $flags += "--remap-path-prefix=$($env:USERPROFILE)=/home" }
$previous = @{ RUSTFLAGS = $env:RUSTFLAGS; CARGO_INCREMENTAL = $env:CARGO_INCREMENTAL }
Push-Location $tauri
try {
    $env:RUSTFLAGS = $flags -join ' '
    $env:CARGO_INCREMENTAL = '0'
    cargo build --release
    if ($LASTEXITCODE -ne 0) { throw 'cargo build --release failed' }
} finally {
    $env:RUSTFLAGS = $previous.RUSTFLAGS
    $env:CARGO_INCREMENTAL = $previous.CARGO_INCREMENTAL
    Pop-Location
}

$targetDirectory = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $tauri 'target' }
$exe = Join-Path $targetDirectory 'release\hub-local-runner.exe'
if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { throw 'release binary not found' }

node (Join-Path $PSScriptRoot 'release-gate-dex.mjs') $exe
if ($LASTEXITCODE -ne 0) { throw 'release gate (binary) failed: DEX strings are in the binary' }
node (Join-Path $PSScriptRoot 'scan-release-dev-hooks.mjs') $exe
if ($LASTEXITCODE -ne 0) { throw 'release gate (dev hooks) failed' }

$bytes = [IO.File]::ReadAllBytes($exe)
$text = [Text.Encoding]::GetEncoding('latin1').GetString($bytes)
# The bare user name is not scanned: it also occurs inside ad-block list entries. The user folder path is.
foreach ($secret in @(("Users\" + $env:USERNAME), ("Users/" + $env:USERNAME), $repo)) {
    if ($secret -and $text.IndexOf($secret, [StringComparison]::OrdinalIgnoreCase) -ge 0) { throw 'the binary contains a local user folder or repository path' }
}

if ($OutputDirectory) {
    New-Item -ItemType Directory -Force $OutputDirectory | Out-Null
    Copy-Item -LiteralPath $exe -Destination (Join-Path $OutputDirectory 'Hub-Desktop-Windows-x64.exe') -Force
}
(Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash.ToLower() + '  hub-local-runner.exe'
