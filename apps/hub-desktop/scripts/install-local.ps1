# Update only the installed executable selected below. No forced process exit.
# Keep this script ASCII-only for Windows PowerShell 5.1.
param(
    [switch]$SkipBuild,
    [switch]$NoLaunch,
    [string]$SourceBinary,
    [string]$InstallDirectory = (Join-Path $env:LOCALAPPDATA 'Hub Local Runner'),
    [switch]$CloseRunning,
    [ValidateRange(5,600)][int]$ExitTimeoutSeconds = 60,
    [string]$StartMenuDirectory = (Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'),
    [string]$UninstallRegistryRoot = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall',
    [string]$ClassesRegistryRoot = 'HKCU:\Software\Classes'
)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
if (-not $SourceBinary) { $SourceBinary = Join-Path $root 'src-tauri\target\release\hub-local-runner.exe' }

function Get-InstallPath([string]$Path) {
    if (-not $Path -or $Path -notmatch '^[A-Za-z]:[\\/]' -or $Path.Substring(2).Contains(':') -or $Path -match '[\x00-\x1f\x7f]') {
        throw 'absolute local path required'
    }
    $full = [IO.Path]::GetFullPath($Path)
    $part = $full
    while ($part) {
        if (Test-Path -LiteralPath $part) {
            $item = Get-Item -LiteralPath $part -Force
            if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'reparse paths are not supported' }
        }
        $parent = [IO.Path]::GetDirectoryName($part)
        if ($parent -eq $part) { break }
        $part = $parent
    }
    return $full
}
function Get-InstallHash([string]$Path) { return (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash }
# A process that lost its path is usually leaving. The old check threw on it at once, so the later
# "wait for it to drop out of the list" loop never waited (12/07). Wait on the process handle for up to
# 60s instead; only a path-less process that is still alive after that fails the install.
function Wait-PathlessExit($proc) {
    # The handle wait covers the whole 60s; polling is only the fallback when no handle can be opened.
    try { return [bool]$proc.WaitForExit(60000) } catch {}
    for ($attempt = 0; $attempt -lt 240; $attempt++) {
        $again = Get-Process -Id $proc.Id -ErrorAction SilentlyContinue
        if (-not $again) { return $true }
        try { if ($again.StartTime -ne $proc.StartTime) { return $true } } catch {}
        if ($again.Path) { return $false }
        Start-Sleep -Milliseconds 250
    }
    return $false
}
function Get-TargetProcesses {
    @(Get-Process -Name 'hub-local-runner' -ErrorAction SilentlyContinue) | Where-Object {
        if (-not $_.Path) {
            if (Wait-PathlessExit $_) { return $false }
            $_.Refresh()
            if (-not $_.Path) { throw 'cannot verify running executable' }
        }
        [string]::Equals([IO.Path]::GetFullPath($_.Path), $target, [StringComparison]::OrdinalIgnoreCase)
    }
}
# Close request to the app window itself (see close-main-window.ps1: Process.CloseMainWindow can hit the toolkit
# helper window and be ignored). Falls back to CloseMainWindow when the helper finds no app window.
function Request-HubClose($proc) {
    $helper = Join-Path $PSScriptRoot "close-main-window.ps1"
    $out = & powershell -NoProfile -ExecutionPolicy Bypass -File $helper -ProcId $proc.Id 2>$null
    if ($LASTEXITCODE -eq 0 -and "$out" -match "posted") { return $true }
    return [bool]$proc.CloseMainWindow()
}
# Slow exit diagnosis (2026-12-06): if the app is still alive 15s and 45s after the close request, record its
# windows, threads and child processes to %LOCALAPPDATA%\Hub Local Runner\exit-captures. Read-only; never kills anything.
function Save-ExitCapture([int]$ProcessId, [int]$Seconds) {
    try {
        if (-not ('HubExitProbe' -as [type])) {
            Add-Type -TypeDefinition @'
using System; using System.Collections.Generic; using System.Text; using System.Runtime.InteropServices;
public static class HubExitProbe {
    delegate bool P(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumWindows(P p, IntPtr l);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint p);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr h, uint c);
    [DllImport("user32.dll")] static extern bool IsHungAppWindow(IntPtr h);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder s, int n);
    public static List<string> List(uint pid) {
        var o = new List<string>();
        EnumWindows(delegate (IntPtr h, IntPtr l) {
            uint p; uint tid = GetWindowThreadProcessId(h, out p);
            if (p == pid) {
                var t = new StringBuilder(128); var c = new StringBuilder(64);
                GetWindowText(h, t, 128); GetClassName(h, c, 64);
                o.Add(h + " tid=" + tid + " vis=" + (IsWindowVisible(h) ? 1 : 0) + " owned=" + (GetWindow(h, 4) != IntPtr.Zero ? 1 : 0) + " hung=" + (IsHungAppWindow(h) ? 1 : 0) + " " + c + " '" + t + "'");
            }
            return true;
        }, IntPtr.Zero);
        return o;
    }
}
'@
        }
        $proc = Get-Process -Id $ProcessId -ErrorAction Stop
        $dir = Join-Path $env:LOCALAPPDATA 'Hub Local Runner\exit-captures'
        [void](New-Item -ItemType Directory -Force -Path $dir)
        $file = Join-Path $dir ('exit-' + $ProcessId + '-' + $Seconds + 's-' + (Get-Date -Format 'yyyyMMdd-HHmmss') + '.log')
        $lines = @(
            ('pid=' + $ProcessId + ' started=' + $proc.StartTime.ToString('s') + ' uptime_min=' + [int]((Get-Date) - $proc.StartTime).TotalMinutes + ' after_close_s=' + $Seconds),
            ('cpu_s=' + [math]::Round($proc.TotalProcessorTime.TotalSeconds, 1) + ' responding=' + $proc.Responding + ' handles=' + $proc.HandleCount + ' private_mb=' + [int]($proc.PrivateMemorySize64 / 1MB)),
            '--- windows'
        )
        $lines += @([HubExitProbe]::List([uint32]$ProcessId))
        $lines += '--- threads (state/wait reason: count)'
        $lines += @($proc.Threads | Group-Object { "$($_.ThreadState)/$(if ($_.ThreadState -eq 'Wait') { $_.WaitReason } else { '-' })" } | ForEach-Object { "$($_.Name): $($_.Count)" })
        $lines += '--- busiest threads (id, cpu_ms, state)'
        $lines += @($proc.Threads | Sort-Object { $_.TotalProcessorTime } -Descending | Select-Object -First 8 | ForEach-Object { "$($_.Id) $([int]$_.TotalProcessorTime.TotalMilliseconds) $($_.ThreadState)" })
        $lines += '--- child processes'
        $lines += @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$ProcessId" | ForEach-Object { "$($_.ProcessId) $($_.Name)" })
        Set-Content -LiteralPath $file -Value $lines -Encoding UTF8
        Write-Host ('exit capture written: ' + $file)
    } catch { Write-Host ('exit capture failed: ' + $_.Exception.Message) }
}
function Confirm-TargetStopped([bool]$MayClose) {
    foreach ($process in @(Get-TargetProcesses)) {
        if (-not $MayClose) { throw 'installed executable is running; use -CloseRunning for normal exit' }
        $processId = $process.Id
        $started = $process.StartTime.ToUniversalTime().Ticks
        $fresh = Get-Process -Id $processId -ErrorAction SilentlyContinue
        if (-not $fresh) { continue }
        if ($fresh.StartTime.ToUniversalTime().Ticks -ne $started -or -not [string]::Equals([IO.Path]::GetFullPath($fresh.Path), $target, [StringComparison]::OrdinalIgnoreCase)) {
            throw 'running process identity changed'
        }
        if (-not (Request-HubClose $fresh)) { throw 'installed executable refused normal exit' }
        Write-Host ('waiting for Hub Desktop to exit normally (up to ' + ($ExitTimeoutSeconds) + 's; it saves the browser session first)')
        $polls = [Math]::Max(1, [int]($ExitTimeoutSeconds * 4))
        for ($attempt = 0; $attempt -lt $polls; $attempt++) {
            $fresh = Get-Process -Id $processId -ErrorAction SilentlyContinue
            if (-not $fresh) { break }
            # A process that is shutting down can already have lost its path; it is leaving, so stop waiting.
            # Clear $fresh so the check after the loop does not read a leaving process as a timeout (12/07).
            if ($fresh.HasExited -or -not $fresh.Path) { $fresh = $null; break }
            if ($fresh.StartTime.ToUniversalTime().Ticks -ne $started -or -not [string]::Equals([IO.Path]::GetFullPath($fresh.Path), $target, [StringComparison]::OrdinalIgnoreCase)) {
                throw 'running process identity changed'
            }
            # Normal exit again every 5s: a request lost while the app was busy or
            # a failed session save is retried by the app (second request exits).
            if ($attempt -eq 60 -or $attempt -eq 180) { Save-ExitCapture $processId ([int]($attempt / 4)) }
            if ($attempt -gt 0 -and $attempt % 20 -eq 0) {
                Write-Host ('still waiting for exit (' + [int]($attempt / 4) + 's); repeating the normal exit request')
                [void](Request-HubClose $fresh)
            }
            Start-Sleep -Milliseconds 250
        }
        if ($fresh) { throw 'normal exit timed out; executable unchanged' }
    }
    # A leaving process can still be listed for a few seconds after it lost its path (12/07).
    for ($attempt = 0; $attempt -lt 60 -and @(Get-TargetProcesses).Count; $attempt++) { Start-Sleep -Milliseconds 250 }
    if (@(Get-TargetProcesses).Count) { throw 'installed executable started again; executable unchanged' }
}
function Copy-InstallExclusive([string]$From, [string]$To) {
    $inputStream = [IO.File]::Open($From, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::Read)
    try {
        $outputStream = [IO.File]::Open($To, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
        [void]$createdFiles.Add($To)
        try { $inputStream.CopyTo($outputStream); $outputStream.Flush($true) } finally { $outputStream.Dispose() }
    } finally { $inputStream.Dispose() }
}

# Per-user registration (Start Menu shortcut + HKCU uninstall entry). No admin, no machine-wide change.
function Get-AppConfig {
    $conf = Get-Content -LiteralPath (Join-Path $root 'src-tauri\tauri.conf.json') -Raw -Encoding UTF8 | ConvertFrom-Json
    if (-not $conf.identifier -or $conf.identifier -notmatch '^[A-Za-z0-9.\-]+$' -or -not $conf.version) { throw 'tauri.conf.json identifier or version invalid' }
    return $conf
}
function Set-ShortcutAppId([string]$LinkPath, [string]$AppId) {
    if (-not ('HubShortcutAppId' -as [type])) {
        Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class HubShortcutAppId {
    [StructLayout(LayoutKind.Sequential)] struct PROPERTYKEY { public Guid fmtid; public uint pid; }
    [StructLayout(LayoutKind.Explicit)] struct PROPVARIANT { [FieldOffset(0)] public ushort vt; [FieldOffset(8)] public IntPtr p; }
    [ComImport, Guid("00021401-0000-0000-C000-000000000046")] class CShellLink {}
    [ComImport, InterfaceType(ComInterfaceType.InterfaceIsIUnknown), Guid("886D8EEB-8CF2-4446-8D02-CDBA1DBDCF99")]
    interface IPropertyStore {
        void GetCount(out uint c);
        void GetAt(uint i, out PROPERTYKEY k);
        void GetValue(ref PROPERTYKEY k, out PROPVARIANT v);
        void SetValue(ref PROPERTYKEY k, ref PROPVARIANT v);
        void Commit();
    }
    [ComImport, InterfaceType(ComInterfaceType.InterfaceIsIUnknown), Guid("0000010b-0000-0000-C000-000000000046")]
    interface IPersistFile {
        void GetClassID(out Guid g);
        [PreserveSig] int IsDirty();
        void Load([MarshalAs(UnmanagedType.LPWStr)] string f, uint mode);
        void Save([MarshalAs(UnmanagedType.LPWStr)] string f, [MarshalAs(UnmanagedType.Bool)] bool remember);
        void SaveCompleted([MarshalAs(UnmanagedType.LPWStr)] string f);
        void GetCurFile([MarshalAs(UnmanagedType.LPWStr)] out string f);
    }
    public static void Set(string path, string appId) {
        object link = new CShellLink();
        try {
            ((IPersistFile)link).Load(path, 2);
            IPropertyStore store = (IPropertyStore)link;
            PROPERTYKEY key = new PROPERTYKEY { fmtid = new Guid("9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3"), pid = 5 };
            PROPVARIANT value = new PROPVARIANT { vt = 31, p = Marshal.StringToCoTaskMemUni(appId) };
            try { store.SetValue(ref key, ref value); store.Commit(); } finally { Marshal.FreeCoTaskMem(value.p); }
            ((IPersistFile)link).Save(path, true);
        } finally { Marshal.FinalReleaseComObject(link); }
    }
}
'@
    }
    [HubShortcutAppId]::Set($LinkPath, $AppId)
}
function Set-StartMenuShortcut([string]$LinkPath, [string]$ExePath, [string]$WorkDir, [string]$AppId) {
    $shell = New-Object -ComObject WScript.Shell
    try {
        $link = $shell.CreateShortcut($LinkPath)
        $link.TargetPath = $ExePath
        $link.WorkingDirectory = $WorkDir
        $link.IconLocation = $ExePath + ',0'
        $link.Description = 'Hub'
        $link.Save()
    } finally { [void][Runtime.InteropServices.Marshal]::ReleaseComObject($shell) }
    Set-ShortcutAppId $LinkPath $AppId
}
# The toast click launches hub-desktop://toast/<kind>; the second process hands it to the running Hub.
function Set-ToastProtocol([string]$ClassesRoot, [string]$ExePath) {
    $base = $ClassesRoot.TrimEnd('\') + '\hub-desktop'
    [void](New-Item -Path $base -Force)
    Set-ItemProperty -Path $base -Name '(default)' -Value 'URL:Hub Desktop' -Type String
    Set-ItemProperty -Path $base -Name 'URL Protocol' -Value '' -Type String
    $command = $base + '\shell\open\command'
    [void](New-Item -Path $command -Force)
    Set-ItemProperty -Path $command -Name '(default)' -Value ('"' + $ExePath + '" "%1"') -Type String
}
function Set-UninstallEntry([string]$Key, [hashtable]$Values) {
    [void](New-Item -Path $Key -Force)
    foreach ($name in $Values.Keys) {
        $value = $Values[$name]
        $kind = if ($value -is [int]) { 'DWord' } else { 'String' }
        Set-ItemProperty -Path $Key -Name $name -Value $value -Type $kind
    }
}

$exe = Get-InstallPath $SourceBinary
$installDir = Get-InstallPath $InstallDirectory
if (-not (Test-Path -LiteralPath $installDir -PathType Container)) { throw 'install directory must already exist' }
$target = Get-InstallPath (Join-Path $installDir 'hub-local-runner.exe')
if (-not [string]::Equals([IO.Path]::GetDirectoryName($target), $installDir.TrimEnd('\'), [StringComparison]::OrdinalIgnoreCase)) { throw 'target outside install directory' }
if ([string]::Equals($exe, $target, [StringComparison]::OrdinalIgnoreCase)) { throw 'source and target must differ' }
# Refuse before spending time building; explicit normal exit happens after build.
if (-not $CloseRunning) { Confirm-TargetStopped $false }
if (-not $SkipBuild) {
    $incrementalBefore = [Environment]::GetEnvironmentVariable('CARGO_INCREMENTAL', 'Process')
    Push-Location (Join-Path $root 'src-tauri')
    try {
        [Environment]::SetEnvironmentVariable('CARGO_INCREMENTAL', '0', 'Process')
        # DEX (RealDEX swap and bridge) is development-only (2026-12-12): this local install, and only this, builds it in.
        # Public releases (.github/workflows/hub-desktop-build.yml) build without it and run scripts/release-gate-dex.mjs.
        cargo build --release --features dex
        if ($LASTEXITCODE -ne 0) { throw 'cargo build --release failed' }
    } finally {
        [Environment]::SetEnvironmentVariable('CARGO_INCREMENTAL', $incrementalBefore, 'Process')
        Pop-Location
    }
}
if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { throw 'release binary not found' }
$header = [IO.File]::OpenRead($exe)
try { if ($header.Length -lt 64 -or $header.ReadByte() -ne 77 -or $header.ReadByte() -ne 90) { throw 'source executable header invalid' } } finally { $header.Dispose() }
$sourceHash = Get-InstallHash $exe
Confirm-TargetStopped ([bool]$CloseRunning)
$hadTarget = Test-Path -LiteralPath $target -PathType Leaf
$oldHash = if ($hadTarget) { Get-InstallHash $target } else { $null }
$nonce = [Guid]::NewGuid().ToString('N')
$temporary = Join-Path $installDir ('.hub-install-' + $nonce + '.tmp')
$backup = Join-Path $installDir ('hub-local-runner.' + $nonce + '.previous.exe')
$rollback = Join-Path $installDir ('.hub-rollback-' + $nonce + '.tmp')
$failed = Join-Path $installDir ('hub-local-runner.' + $nonce + '.failed.exe')
$createdFiles = New-Object 'System.Collections.Generic.HashSet[string]' ([StringComparer]::OrdinalIgnoreCase)
$replaced = $false
try {
    Copy-InstallExclusive $exe $temporary
    if ((Get-InstallHash $temporary) -ne $sourceHash -or (Get-InstallHash $exe) -ne $sourceHash) { throw 'source or copied executable hash changed' }
    Confirm-TargetStopped $false
    if ((Test-Path -LiteralPath $target -PathType Leaf) -ne $hadTarget -or ($hadTarget -and (Get-InstallHash $target) -ne $oldHash)) { throw 'installed executable changed during preparation' }
    if ($hadTarget) { [IO.File]::Replace($temporary, $target, $backup, $true) } else { [IO.File]::Move($temporary, $target) }
    $replaced = $true
    if ((Get-InstallHash $target) -ne $sourceHash -or ($hadTarget -and (Get-InstallHash $backup) -ne $oldHash)) { throw 'installed executable verification failed' }
} catch {
    $failure = $_
    if ($replaced -or (Test-Path -LiteralPath $backup -PathType Leaf)) {
        try {
            Confirm-TargetStopped $false
            if ($hadTarget) {
                if ((Get-InstallHash $backup) -ne $oldHash) { throw 'backup hash mismatch' }
                Copy-InstallExclusive $backup $rollback
                if ((Get-InstallHash $rollback) -ne $oldHash) { throw 'rollback copy hash mismatch' }
                if (Test-Path -LiteralPath $target -PathType Leaf) { [IO.File]::Replace($rollback, $target, $failed, $true) } else { [IO.File]::Move($rollback, $target) }
                if ((Get-InstallHash $target) -ne $oldHash) { throw 'rollback verification failed' }
            } else {
                if ((Get-InstallHash $target) -ne $sourceHash) { throw 'first install changed; retained for inspection' }
                [IO.File]::Move($target, $failed)
            }
        } catch { throw 'update failed; rollback could not be verified; backup retained' }
    }
    throw $failure
} finally {
    foreach ($owned in @($temporary, $rollback)) {
        if ($createdFiles.Contains($owned) -and (Test-Path -LiteralPath $owned -PathType Leaf)) { Remove-Item -LiteralPath $owned }
    }
}
# Registration runs only after the executable is installed and verified.
$app = Get-AppConfig
$uninstallSource = Join-Path $PSScriptRoot 'uninstall-local.ps1'
if (-not (Test-Path -LiteralPath $uninstallSource -PathType Leaf)) { throw 'uninstall-local.ps1 not found next to installer' }
$uninstallTarget = Join-Path $installDir 'uninstall-local.ps1'
Copy-Item -LiteralPath $uninstallSource -Destination $uninstallTarget -Force
$shortcutPath = Join-Path $StartMenuDirectory 'Hub.lnk'
if (-not (Test-Path -LiteralPath $StartMenuDirectory -PathType Container)) { [void][IO.Directory]::CreateDirectory($StartMenuDirectory) }
Set-StartMenuShortcut $shortcutPath $target $installDir ([string]$app.identifier)
Set-ToastProtocol $ClassesRegistryRoot $target
$uninstallKey = $UninstallRegistryRoot.TrimEnd('\') + '\' + [string]$app.identifier
$uninstallCommand = 'powershell.exe -NoProfile -ExecutionPolicy Bypass -File "' + $uninstallTarget + '"'
Set-UninstallEntry $uninstallKey ([ordered]@{
    DisplayName = 'Hub'
    DisplayIcon = $target
    DisplayVersion = [string]$app.version
    Publisher = 'JKamma'
    InstallLocation = $installDir
    UninstallString = $uninstallCommand
    NoModify = 1
    NoRepair = 1
})
"registered: $shortcutPath ; $uninstallKey"
"installed: $target (SHA256 $sourceHash)"
if ($hadTarget) { "previous executable retained: $backup" }
if (-not $NoLaunch) { Start-Process -FilePath $target -WindowStyle Hidden; 'launched' }
