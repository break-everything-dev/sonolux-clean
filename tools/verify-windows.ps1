<#
.SYNOPSIS
The real programs on a real Windows desktop: the background visualizer, its
control commands, the transparent layer (clicks go through it, it never takes
the focus), full screen, a window, the control panel and start at sign-in.

.DESCRIPTION
Usage: pwsh tools/verify-windows.ps1 [-Bin target/debug] [-Out FOLDER]
Pictures of the screen go to FOLDER. It uses its own settings and socket and
puts your start-up entry back, but it moves the mouse and clicks: leave the
PC alone while it runs. CI runs it with Mesa's software OpenGL next to the
programs, because its machines have no graphics card.
#>
param([string]$Bin = "target/debug", [string]$Out = (Join-Path ([IO.Path]::GetTempPath()) "sonolux-verify"))

$ErrorActionPreference = "Stop"
$PSNativeCommandUseErrorActionPreference = $false
$Bin = (Resolve-Path $Bin).Path
$null = New-Item -ItemType Directory -Force $Out
$Out = (Resolve-Path $Out).Path
$work = Join-Path ([IO.Path]::GetTempPath()) ("sonolux-" + [Guid]::NewGuid().ToString("N").Substring(0, 8))
$null = New-Item -ItemType Directory $work
$env:SONOLUX_CONFIG = Join-Path $work "config.toml"
$env:SONOLUX_SOCKET = Join-Path $work "s.sock"
$env:APPDATA = Join-Path $work "roaming"
$env:LOCALAPPDATA = Join-Path $work "local"
@"
[audio]
backend = "synthetic"
[render]
osd = false
pause_on_fullscreen_app = false
[[instance]]
name = "desktop"
anchor = "bottom"
height = "35%"
preset = "bars"
"@ | Set-Content $env:SONOLUX_CONFIG

Add-Type -AssemblyName System.Windows.Forms, System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class Win {
    public delegate bool Each(IntPtr w, IntPtr p);
    [DllImport("user32.dll")] public static extern bool EnumWindows(Each f, IntPtr p);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr w, out uint pid);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr w);
    [DllImport("user32.dll")] public static extern int GetWindowLong(IntPtr w, int i);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
    [DllImport("user32.dll")] public static extern void mouse_event(uint f, int x, int y, uint d, UIntPtr e);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr w, StringBuilder s, int n);
    // Extended style of the first visible window of a process, or 0.
    public static int Style(uint pid) {
        int found = 0;
        EnumWindows((w, p) => {
            uint owner; GetWindowThreadProcessId(w, out owner);
            if (owner == pid && IsWindowVisible(w)) { found = GetWindowLong(w, -20); return false; }
            return true;
        }, IntPtr.Zero);
        return found;
    }
}
"@
$null = [Win]::SetProcessDPIAware()
[Console]::OutputEncoding = [Text.Encoding]::UTF8

$script:failed = 0
function Check([string]$name, [bool]$ok, $detail = "") {
    if ($ok) { Write-Host "PASS  $name" } else { Write-Host "FAIL  $name  $detail"; $script:failed++ }
}
function Sonolux { & "$Bin\sonolux.exe" @args 2>&1 | Out-String }
# Nothing when no visualizer answers.
function Status { & "$Bin\sonolux.exe" status --json 2>$null | Out-String | ConvertFrom-Json | Where-Object pid }
function Wait-For([scriptblock]$test, [int]$seconds = 20) {
    $end = (Get-Date).AddSeconds($seconds)
    while ((Get-Date) -lt $end) { if (& $test) { return $true }; [Windows.Forms.Application]::DoEvents(); Start-Sleep -Milliseconds 200 }
    return $false
}
function Shot([string]$name) {
    $b = [Windows.Forms.Screen]::PrimaryScreen.Bounds
    $bmp = New-Object Drawing.Bitmap $b.Width, $b.Height
    $g = [Drawing.Graphics]::FromImage($bmp)
    $g.CopyFromScreen($b.Location, [Drawing.Point]::Empty, $b.Size)
    $bmp.Save((Join-Path $Out "$name.png"))
    return $bmp
}
# How many of a grid of points in a part of the picture (0..1) differ from a colour.
function Other($bmp, [Drawing.Color]$than, $top, $bottom) {
    $n = 0
    for ($y = [int]($bmp.Height * $top); $y -lt [int]($bmp.Height * $bottom); $y += 7) {
        for ($x = 3; $x -lt $bmp.Width; $x += 7) {
            $c = $bmp.GetPixel($x, $y)
            if ([Math]::Abs($c.R - $than.R) + [Math]::Abs($c.G - $than.G) + [Math]::Abs($c.B - $than.B) -gt 60) { $n++ }
        }
    }
    return $n
}

$runKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
$before = (Get-ItemProperty $runKey -ErrorAction SilentlyContinue).Sonolux
$form = $null
$panel = $null
try {
    Write-Host (Sonolux doctor)
    Sonolux next | Out-Null
    Check "without a visualizer, commands say so (exit status 3)" ($LASTEXITCODE -eq 3) $LASTEXITCODE

    # A plain window under the layer: its colour shows through, its clicks count.
    $colour = [Drawing.Color]::FromArgb(40, 90, 60)
    $form = New-Object Windows.Forms.Form
    $form.FormBorderStyle = "None"; $form.BackColor = $colour; $form.StartPosition = "Manual"; $form.ShowInTaskbar = $false
    $form.Bounds = [Windows.Forms.Screen]::PrimaryScreen.Bounds
    $script:clicks = 0
    $form.Add_MouseDown({ $script:clicks++ })
    $form.Show(); $form.Activate()
    [Windows.Forms.Application]::DoEvents()
    $focus = [Win]::GetForegroundWindow()

    $text = Sonolux daemon --detach
    Check "starts in the background" ($LASTEXITCODE -eq 0) $text
    $ready = Wait-For { $s = Status; $s -and $s.graphics.renderer }
    $s = Status
    Check "draws" $ready ($s | ConvertTo-Json -Depth 6)
    Start-Sleep 2
    [Windows.Forms.Application]::DoEvents()
    $shot = Shot "desktop-on-top"
    $drawn = Other $shot $colour 0.65 1.0
    $above = Other $shot $colour 0.02 0.6
    Check "the layer shows on top of the window" ($drawn -gt 200) $drawn
    Check "and nothing outside it" ($above -eq 0) $above
    $corner = $shot.GetPixel(2, [int]($shot.Height * 0.66))
    Check "transparent where nothing is drawn" (([Math]::Abs($corner.G - $colour.G) + [Math]::Abs($corner.R - $colour.R)) -lt 20) $corner
    Check "the focus stayed where it was" ([Win]::GetForegroundWindow() -eq $focus)
    $style = [Win]::Style($s.pid)
    Check "click-through, no focus, not in Alt+Tab" (($style -band 0x080800A0) -eq 0x080800A0) ("{0:x}" -f $style)
    $size = [Windows.Forms.Screen]::PrimaryScreen.Bounds
    [Windows.Forms.Cursor]::Position = New-Object Drawing.Point ([int]($size.Width * 0.1)), ([int]($size.Height * 0.97))
    [Win]::mouse_event(2, 0, 0, 0, [UIntPtr]::Zero); [Win]::mouse_event(4, 0, 0, 0, [UIntPtr]::Zero)
    Check "a click goes through it" (Wait-For { $script:clicks -gt 0 } 5)

    $was = (Status).instances[0].preset
    Sonolux next | Out-Null
    Check "next" ((Status).instances[0].preset -ne $was)
    Sonolux set bars | Out-Null
    Sonolux layer desktop | Out-Null
    Start-Sleep 1; [Windows.Forms.Application]::DoEvents()
    Check "on the desktop, it is behind the window" ((Other (Shot "desktop-behind") $colour 0.65 1.0) -lt 20)
    Sonolux layer top | Out-Null

    Sonolux fullscreen --preset aurora | Out-Null
    $full = Wait-For { (Status).instances.Count -eq 2 }
    Start-Sleep 3
    Check "full screen covers everything" ($full -and (Other (Shot "fullscreen") $colour 0.0 1.0) -gt 5000)
    Sonolux stop fullscreen | Out-Null
    Sonolux start win --mode window --preset pulse-ring | Out-Null
    Start-Sleep 3
    $null = Shot "window"
    Check "a window" ((Status).instances.name -contains "win")
    Sonolux stop win | Out-Null

    # The window under the layer fills the screen, as a game or a film does.
    Sonolux quit | Out-Null
    $null = Wait-For { -not (Status) } 10
    Sonolux config set render.pause_on_fullscreen_app true | Out-Null
    $form.Activate(); [Windows.Forms.Application]::DoEvents()
    Sonolux daemon --detach | Out-Null
    Start-Sleep 4; [Windows.Forms.Application]::DoEvents()
    $one = Shot "paused"; Start-Sleep 1; $two = Shot "paused"
    $moved = 0
    for ($x = 3; $x -lt $one.Width; $x += 5) { for ($y = [int]($one.Height * 0.65); $y -lt $one.Height; $y += 5) {
        if ($one.GetPixel($x, $y) -ne $two.GetPixel($x, $y)) { $moved++ } } }
    Check "pauses behind a full-screen app" ($moved -lt 5) $moved
    $form.Hide()
    $s = Status

    # The panel stays connected while the visualizer quits.
    $panel = Start-Process "$Bin\sonolux-gui.exe" -PassThru
    Start-Sleep 6
    $null = Shot "panel"
    Check "the control panel stays open" (-not $panel.HasExited)
    Sonolux quit | Out-Null
    Check "quit" (Wait-For { -not (Get-Process -Id $s.pid -ErrorAction SilentlyContinue) } 10)
    Check "and the socket is gone" (-not (Test-Path $env:SONOLUX_SOCKET))
    Start-Sleep 1; $null = Shot "panel-stopped"
    $panel.Kill(); $panel = $null

    # What Windows does at sign-in: run the entry's command.
    Sonolux service enable --no-start | Out-Null
    $entry = (Get-ItemProperty $runKey).Sonolux
    Check "start at sign-in: the entry" ($entry -like '*sonolux-gui.exe" --start-visualizer') $entry
    # (Not -Wait: that would wait for the visualizer it starts, too.)
    $starter = Start-Process "$Bin\sonolux-gui.exe" "--start-visualizer" -PassThru
    Check "the entry starts it" ($starter.WaitForExit(20000) -and $null -ne (Status))
    Sonolux service disable | Out-Null
    Check "off again: no entry, and stopped" (-not (Get-ItemProperty $runKey).Sonolux -and (Wait-For { -not (Status) } 10))
} finally {
    if ($panel -and -not $panel.HasExited) { $panel.Kill() }
    Sonolux quit | Out-Null
    if ($form) { $form.Dispose() }
    if ($script:failed) { Get-Content "$env:LOCALAPPDATA\Sonolux\cache\daemon.log" -Tail 60 -ErrorAction SilentlyContinue }
    if ($before) { Set-ItemProperty $runKey Sonolux $before }
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
Write-Host ("{0}; pictures in {1}" -f $(if ($script:failed) { "$($script:failed) failed" } else { "all passed" }), $Out)
exit $(if ($script:failed) { 1 } else { 0 })
