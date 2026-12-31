# T20 formal harness (virtual desktop edition).
#
# Why a private desktop: the test window used to pop up on the owner's desktop
# 20 times in a row and steal focus. Here the window is born on a desktop of
# its own ("GitGTest") and the owner's desktop never switches:
#   CreateDesktop -> CreateProcess with STARTUPINFO.lpDesktop -> EnumDesktopWindows
# EnumWindows is desktop-scoped and would see nothing on another desktop, so
# every enumeration here goes through the desktop handle (EnumDesktopWindows).
#
# ASCII-ONLY ON PURPOSE (PowerShell 5.1 reads BOM-less .ps1 as ANSI).
param(
    [int]$Rounds = 20,
    [int]$WaitSeconds = 12,
    [string]$Tag = "vd",
    [string]$OutFile = "",
    [string]$Exe = "C:\Users\27612\Github\GitG\target\release\gitg.exe",
    [string]$Repo = "C:\Users\27612\.config\alma\scratch\gitg-demo",
    [string]$DesktopName = "GitGTest",
    [string]$AssertPath = "",
    [switch]$ActiveDesktop,
    [switch]$KeepShots
)

Add-Type @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public class T20 {
  [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr v);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc lp, IntPtr l);
  [DllImport("user32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
  public static extern IntPtr CreateDesktopW(string name, IntPtr dev, IntPtr devmode, uint flags, uint access, IntPtr sa);
  [DllImport("user32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
  public static extern IntPtr OpenDesktopW(string name, uint flags, bool inherit, uint access);
  [DllImport("user32.dll", SetLastError=true)] public static extern bool CloseDesktop(IntPtr h);
  [DllImport("user32.dll", SetLastError=true)] public static extern bool EnumDesktopWindows(IntPtr hdesk, EnumWindowsProc lp, IntPtr l);
  public delegate bool EnumWindowsProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint flags);
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }

  [StructLayout(LayoutKind.Sequential, CharSet=CharSet.Unicode)]
  public struct STARTUPINFO {
    public int cb; public string lpReserved; public string lpDesktop; public string lpTitle;
    public int dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags;
    public short wShowWindow, cbReserved2;
    public IntPtr lpReserved2, hStdInput, hStdOutput, hStdError;
  }
  [StructLayout(LayoutKind.Sequential)]
  public struct PROCESS_INFORMATION { public IntPtr hProcess, hThread; public int dwProcessId, dwThreadId; }
  [StructLayout(LayoutKind.Sequential)]
  public struct SECURITY_ATTRIBUTES { public int nLength; public IntPtr lpSecurityDescriptor; public bool bInheritHandle; }

  [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
  public static extern IntPtr CreateFileW(string name, uint access, uint share, ref SECURITY_ATTRIBUTES sa, uint disp, uint flags, IntPtr tmpl);
  [DllImport("kernel32.dll", SetLastError=true)] public static extern bool CloseHandle(IntPtr h);
  [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
  public static extern bool CreateProcessW(string app, StringBuilder cmd, IntPtr pa, IntPtr ta, bool inherit, uint flags, IntPtr env, string cwd, ref STARTUPINFO si, out PROCESS_INFORMATION pi);

  public static int lastErr = 0;
  // Starts the exe on the given desktop (empty = caller's desktop), stderr+stdout
  // redirected to logPath. Returns the pid, or -1 on failure.
  public static int StartOnDesktop(string exe, string args, string desktop, string logPath) {
    SECURITY_ATTRIBUTES sa = new SECURITY_ATTRIBUTES();
    sa.nLength = Marshal.SizeOf(typeof(SECURITY_ATTRIBUTES));
    sa.bInheritHandle = true;
    IntPtr hFile = CreateFileW(logPath, 0x40000000, 3, ref sa, 2, 0x80, IntPtr.Zero);
    if (hFile == new IntPtr(-1)) { lastErr = Marshal.GetLastWin32Error(); return -2; }
    STARTUPINFO si = new STARTUPINFO();
    si.cb = Marshal.SizeOf(typeof(STARTUPINFO));
    if (desktop != null && desktop.Length > 0) si.lpDesktop = desktop;
    si.dwFlags = 0x100;
    si.hStdOutput = hFile;
    si.hStdError = hFile;
    si.hStdInput = IntPtr.Zero;
    PROCESS_INFORMATION pi;
    StringBuilder cmd = new StringBuilder("\"" + exe + "\" " + args);
    bool ok = CreateProcessW(exe, cmd, IntPtr.Zero, IntPtr.Zero, true, 0, IntPtr.Zero, null, ref si, out pi);
    if (!ok) { lastErr = Marshal.GetLastWin32Error(); CloseHandle(hFile); return -3; }
    CloseHandle(hFile);
    CloseHandle(pi.hThread);
    CloseHandle(pi.hProcess);
    return pi.dwProcessId;
  }
}
"@
[void][T20]::SetProcessDpiAwarenessContext([IntPtr](-4))
Add-Type -AssemblyName System.Drawing

$deskName = ""
$script:hDesk = [IntPtr]::Zero
if (-not $ActiveDesktop) {
    $script:hDesk = [T20]::CreateDesktopW($DesktopName, [IntPtr]::Zero, [IntPtr]::Zero, 0, 0x000F01FF, [IntPtr]::Zero)
    if ($script:hDesk.ToInt64() -eq 0) {
        $err = [System.Runtime.InteropServices.Marshal]::GetLastWin32Error()
        $script:hDesk = [T20]::OpenDesktopW($DesktopName, 0, $false, 0x000F01FF)
        Write-Output ("CreateDesktop failed err={0}; OpenDesktop handle={1}" -f $err, $script:hDesk)
    }
    if ($script:hDesk.ToInt64() -eq 0) {
        Write-Output ("FATAL: no desktop handle, err={0}" -f [System.Runtime.InteropServices.Marshal]::GetLastWin32Error())
        exit 2
    }
    $deskName = $DesktopName
    Write-Output ("desktop={0} handle={1}" -f $deskName, $script:hDesk)
}

$script:pids = @()

function Get-ProcWindow([int]$ProcId, [IntPtr]$Hdesk) {
    $script:hwd = [IntPtr]::Zero
    $cb = {
        param($h, $l)
        if (-not [T20]::IsWindowVisible($h)) { return $true }
        $p = 0
        [void][T20]::GetWindowThreadProcessId($h, [ref]$p)
        if ($p -ne $ProcId) { return $true }
        $sb = New-Object System.Text.StringBuilder 512
        [void][T20]::GetWindowText($h, $sb, 512)
        if ($sb.ToString() -ne "GitG") { return $true }
        $r = New-Object T20+RECT
        [void][T20]::GetWindowRect($h, [ref]$r)
        if (($r.Right - $r.Left) -gt 500 -and $r.Left -gt -1000) { $script:hwd = $h }
        return $true
    }
    if ($Hdesk -ne [IntPtr]::Zero) { [void][T20]::EnumDesktopWindows($Hdesk, $cb, [IntPtr]::Zero) }
    else { [void][T20]::EnumWindows($cb, [IntPtr]::Zero) }
    return $script:hwd
}

function Classify([int]$ProcId, [double]$ScaleFactor, [IntPtr]$Hdesk) {
    $script:best = "NOWINDOW"
    $script:info = ""
    $script:placed_hwnd = [IntPtr]::Zero
    $script:seen = 0
    $cb = {
        param($h, $l)
        $p = 0
        [void][T20]::GetWindowThreadProcessId($h, [ref]$p)
        if ($p -ne $ProcId) { return $true }
        $sb = New-Object System.Text.StringBuilder 512
        [void][T20]::GetWindowText($h, $sb, 512)
        if ($sb.ToString() -ne "GitG") { return $true }
        $script:seen = $script:seen + 1
        $r = New-Object T20+RECT
        [void][T20]::GetWindowRect($h, [ref]$r)
        $w = $r.Right - $r.Left
        $vis = [T20]::IsWindowVisible($h)
        $script:info = ("vis={0} {1},{2} {3}x{4}" -f $vis, $r.Left, $r.Top, $w, ($r.Bottom - $r.Top))
        if (-not $vis) { return $true }
        $placed = ($w -gt 500 -and $r.Left -gt -1000)
        if ($placed) {
            $script:placed_hwnd = $h
            $client = New-Object T20+RECT
            [void][T20]::GetClientRect($h, [ref]$client)
            $cw = $client.Right - $client.Left
            $wantW = [int][math]::Round(1100 * $ScaleFactor)
            if ([math]::Abs($cw - $wantW) -le 10) {
                if ($script:best -ne "PARKED") { $script:best = "OK_SIZE" }
            } elseif ($script:best -eq "NOWINDOW") {
                $script:best = "MISSED"
            }
            $script:info = ("vis={0} client={1}x{2} {3},{4}" -f $vis, $cw, ($client.Bottom - $client.Top), $r.Left, $r.Top)
        } elseif ($script:best -eq "NOWINDOW") {
            $script:best = "PARKED"
        }
        return $true
    }
    if ($Hdesk -ne [IntPtr]::Zero) { [void][T20]::EnumDesktopWindows($Hdesk, $cb, [IntPtr]::Zero) }
    else { [void][T20]::EnumWindows($cb, [IntPtr]::Zero) }
    return @($script:best, $script:info, $script:placed_hwnd, $script:seen)
}

# Non-solid check: sample the bitmap on a 5px grid, report distinct colours and
# the share of the most common one. A blank / all-background frame has distinct=1.
function Get-ShotStats([System.Drawing.Bitmap]$Bmp) {
    $c = @{}
    $n = 0
    for ($y = 0; $y -lt $Bmp.Height; $y += 5) {
        for ($x = 0; $x -lt $Bmp.Width; $x += 5) {
            $p = $Bmp.GetPixel($x, $y)
            $h = ("{0:X2}{1:X2}{2:X2}" -f $p.R, $p.G, $p.B)
            $n++
            if ($c.ContainsKey($h)) { $c[$h] = $c[$h] + 1 } else { $c[$h] = 1 }
        }
    }
    $top = 0
    foreach ($k in $c.Keys) { if ($c[$k] -gt $top) { $top = $c[$k] } }
    $share = 0
    if ($n -gt 0) { $share = [math]::Round(100.0 * $top / $n) }
    return @($c.Count, $share, $n)
}

if ($AssertPath -eq "") { $AssertPath = Join-Path $PSScriptRoot "content-assert.ps1" }
$workDir = "C:\Users\27612\AppData\Local\Temp\t20vd"
if ($OutFile -eq "") { $OutFile = Join-Path $workDir ("t20-" + $Tag + ".txt") }
Remove-Item -ErrorAction SilentlyContinue $OutFile
$exeItem = Get-Item $Exe
$exeHash = (Get-FileHash -Algorithm SHA256 $Exe).Hash.Substring(0, 12)
$deskLabel = "active"
if ($deskName) { $deskLabel = $deskName }
Add-Content -Path $OutFile -Value ("# tag={0} rounds={1} wait={2}s desktop={3} exe={4} bytes={5} mtime={6} sha256={7} started={8}" -f $Tag, $Rounds, $WaitSeconds, $deskLabel, $Exe, $exeItem.Length, $exeItem.LastWriteTime.ToString("yyyy-MM-dd HH:mm:ss"), $exeHash, (Get-Date -Format "yyyy-MM-dd HH:mm:ss"))

$counts = @{}
$rows = New-Object System.Collections.ArrayList
try {
    $i = 0
    while ($i -lt $Rounds) {
        $i++
        $attempt = 0
        while ($true) {
        $attempt++
        foreach ($old in $script:pids) { Stop-Process -Id $old -Force -ErrorAction SilentlyContinue }
        $script:pids = @()
        Start-Sleep -Seconds 2
        $log = Join-Path $workDir ("t20-{0}-{1}.log" -f $Tag, $i)
        Remove-Item -ErrorAction SilentlyContinue $log
        $procId = [T20]::StartOnDesktop($Exe, ('"' + $Repo + '"'), $deskName, $log)
        if ($procId -lt 0) {
            $line = ("round={0} kind=STARTFAIL rc={1} err={2}" -f $i, $procId, [T20]::lastErr)
            [void]$rows.Add($line)
            Add-Content -Path $OutFile -Value $line
            break
        }
        $script:pids = @($procId)
        Start-Sleep -Seconds $WaitSeconds
        # Interference guard: if the process died while we waited AND the app had
        # already logged a placement, something outside killed it (another test
        # runner doing Stop-Process gitg). That is not a verdict on placement, so
        # the round is retried instead of being recorded as NOWINDOW.
        $alive = $null -ne (Get-Process -Id $procId -ErrorAction SilentlyContinue)
        $hadPlace = $false
        if (Test-Path $log) { $hadPlace = $null -ne (Select-String -Path $log -Pattern "diag placement" -SimpleMatch | Select-Object -First 1) }
        if ((-not $alive) -and $hadPlace -and $attempt -lt 3) {
            Write-Output ("round={0} interference: process {1} died after placement, retry {2}" -f $i, $procId, $attempt)
            continue
        }
        break
        }

        $sf = 1.25
        if (Test-Path $log) {
            $hit = Select-String -Path $log -Pattern "scale_factor=" | Select-Object -First 1
            if ($hit -and $hit.Line -match "scale_factor=([0-9.]+)") { $sf = [double]$Matches[1] }
        }
        $res = Classify $procId $sf $script:hDesk
        $kind = $res[0]
        $info = $res[1]
        $hwd = $res[2]
        $seen = $res[3]
        $extra = ""
        if ($kind -eq "OK_SIZE" -and $hwd -ne [IntPtr]::Zero) {
            Invoke-Expression (Get-Content -LiteralPath $AssertPath -Raw)
            $cr = New-Object T20+RECT
            [void][T20]::GetClientRect($hwd, [ref]$cr)
            $cw2 = $cr.Right - $cr.Left
            $ch2 = $cr.Bottom - $cr.Top
            $bmp = New-Object System.Drawing.Bitmap $cw2, $ch2
            $gfx = [System.Drawing.Graphics]::FromImage($bmp)
            $hdc2 = $gfx.GetHdc()
            [void][T20]::PrintWindow($hwd, $hdc2, 3)
            $gfx.ReleaseHdc($hdc2)
            $gfx.Dispose()
            $shot = Join-Path $workDir ("t20-" + $Tag + "-" + $i + ".png")
            $bmp.Save($shot, [System.Drawing.Imaging.ImageFormat]::Png)
            $stats = Get-ShotStats $bmp
            $content = Test-Content -bmp $bmp -ScaleFactor $sf
            $bmp.Dispose()
            if (-not $KeepShots) { Remove-Item -ErrorAction SilentlyContinue $shot }
            $ckind = "NO_CONTENT"
            $cdetail = "content=null"
            if ($content) { $ckind = $content[0]; $cdetail = $content[1] }
            $kind = "$kind/$ckind"
            $info = $info + " " + $cdetail
            $extra = (" distinct={0} top={1}% sampled={2}" -f $stats[0], $stats[1], $stats[2])
        }
        $diag = ""
        $remedy = "none"
        if (Test-Path $log) {
            $zoom = (Select-String -Path $log -Pattern "diag zoom applied" -SimpleMatch | Select-Object -First 1)
            $mon = (Select-String -Path $log -Pattern "diag monitor ready" -SimpleMatch | Select-Object -First 1)
            $zpart = "none"
            $mpart = "none"
            if ($zoom) { $zpart = ($zoom.Line -split " ")[3] }
            if ($mon) { $mpart = ($mon.Line -split " ")[3] }
            $diag = $zpart + "/" + $mpart
            $rem = Select-String -Path $log -Pattern "diag remedy" -SimpleMatch | Select-Object -First 1
            if ($rem -and $rem.Line -match "frame=(\d+) ok=(\w+)") { $remedy = ("{0}:{1}" -f $Matches[1], $Matches[2]) }
            $pl = Select-String -Path $log -Pattern "diag placement" -SimpleMatch
            if ($pl) {
                $tags = @()
                foreach ($p in $pl) { if ($p.Line -match "diag placement (\w+)") { $tags += $Matches[1] } }
                $extra = $extra + " place=" + ($tags -join ",")
            }
        }
        if ($counts.ContainsKey($kind)) { $counts[$kind] = $counts[$kind] + 1 } else { $counts[$kind] = 1 }
        $line = ("round={0} kind={1} {2}{3} zoom+ms/monitor+ms={4} remedy={5} seen={6} attempt={7}" -f $i, $kind, $info, $extra, $diag, $remedy, $seen, $attempt)
        [void]$rows.Add($line)
        Add-Content -Path $OutFile -Value $line
    }
} finally {
    foreach ($old in $script:pids) { Stop-Process -Id $old -Force -ErrorAction SilentlyContinue }
    if ($script:hDesk -ne [IntPtr]::Zero) { [void][T20]::CloseDesktop($script:hDesk) }
}

$rows
"--- summary ---"
foreach ($k in $counts.Keys) {
    $sum = "$k = $($counts[$k]) / $Rounds"
    Write-Output $sum
    Add-Content -Path $OutFile -Value $sum
}
