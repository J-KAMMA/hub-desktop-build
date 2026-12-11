# Ask a running Hub Desktop to close its main window, like the user clicking the close button.
#   close-main-window.ps1 -ProcId <pid>      prints "posted" or "no-window"; exit 0 when a request was sent
#
# Why not Process.CloseMainWindow(): it posts WM_CLOSE to Process.MainWindowHandle, which is the first visible
# top-level window in z-order. The window toolkit also creates a helper window ("Tao Thread Event Target"). When the
# app window sits below it (HUB_DESKTOP_NO_ACTIVATE=1 places it at the bottom), MainWindowHandle is that helper and
# the close request is lost: the app ignores it until a second request. This script posts to the app window itself.
# Keep this script ASCII-only.
param([Parameter(Mandatory)][int]$ProcId)
$ErrorActionPreference = 'Stop'
Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Text;
using System.Runtime.InteropServices;
public static class HubCloseWindow {
    delegate bool EnumProc(IntPtr h, IntPtr l);
    [StructLayout(LayoutKind.Sequential)] struct RECT { public int L, T, R, B; }
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc c, IntPtr l);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint p);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll")] static extern IntPtr GetWindow(IntPtr h, uint c);
    [DllImport("user32.dll")] static extern int GetClassName(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out RECT r);
    [DllImport("user32.dll")] static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
    // Posts WM_CLOSE to the largest visible, unowned "Tauri Window" of the process. False when there is none.
    public static bool Close(uint pid) {
        IntPtr best = IntPtr.Zero; long bestArea = -1;
        EnumWindows(delegate (IntPtr h, IntPtr l) {
            uint owner; GetWindowThreadProcessId(h, out owner);
            if (owner != pid || !IsWindowVisible(h) || GetWindow(h, 4) != IntPtr.Zero) return true;
            var name = new StringBuilder(64); GetClassName(h, name, 64);
            if (name.ToString() != "Tauri Window") return true;
            RECT r; GetWindowRect(h, out r);
            long area = (long)(r.R - r.L) * (r.B - r.T);
            if (area > bestArea) { bestArea = area; best = h; }
            return true;
        }, IntPtr.Zero);
        return best != IntPtr.Zero && PostMessage(best, 0x0010, IntPtr.Zero, IntPtr.Zero);
    }
}
'@
if ([HubCloseWindow]::Close([uint32]$ProcId)) { 'posted'; exit 0 }
# No app window found (not started yet, or a different toolkit version): fall back to the ordinary request.
$p = Get-Process -Id $ProcId -ErrorAction SilentlyContinue
if ($p -and $p.CloseMainWindow()) { 'posted'; exit 0 }
'no-window'; exit 1
