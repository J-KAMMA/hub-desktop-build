# Restart the installed Hub Desktop behind the other windows, for automated checks over CDP.
#   hub-background.ps1            start behind, debug port open on 127.0.0.1 only
#   hub-background.ps1 -Normal    back to a normal start (no debug port; the window may come forward once)
# The debug port can press anything in the app: always finish with -Normal. Keep this script ASCII-only.
param([switch]$Normal, [ValidateRange(1024, 65535)][int]$Port = 9333)
$ErrorActionPreference = 'Stop'
$exe = Join-Path $env:LOCALAPPDATA 'Hub Local Runner\hub-local-runner.exe'
foreach ($p in @(Get-Process hub-local-runner -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exe })) {
    # Not Process.CloseMainWindow(): a background-started instance has its window below the toolkit's helper window, and the request is lost.
    [void](& (Join-Path $PSScriptRoot 'close-main-window.ps1') -ProcId $p.Id)
    if (-not $p.WaitForExit(60000)) { throw 'Hub Desktop did not exit' }
}
$env:HUB_DESKTOP_NO_ACTIVATE = $null
$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = $null
if (-not $Normal) {
    $env:HUB_DESKTOP_NO_ACTIVATE = '1'
    $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = "--remote-debugging-port=$Port --remote-allow-origins=http://127.0.0.1:$Port --disable-backgrounding-occluded-windows --disable-renderer-backgrounding"
}
try { Start-Process $exe } finally {
    $env:HUB_DESKTOP_NO_ACTIVATE = $null
    $env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = $null
}
if ($Normal) { 'started, no debug port'; exit 0 }
foreach ($i in 1..40) {
    try { [void](Invoke-WebRequest -UseBasicParsing -TimeoutSec 2 "http://127.0.0.1:$Port/json/version"); "ready on $Port"; exit 0 } catch { Start-Sleep -Milliseconds 500 }
}
throw 'debug port did not open'
