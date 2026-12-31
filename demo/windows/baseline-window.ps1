param([int]$Rounds = 20, [int]$WaitSeconds = 12, [switch]$UseDesk)
Add-Type @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public class T20 {
  [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr v);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc lp, IntPtr l);
  public delegate bool EnumWindowsProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumDesktopWindows(IntPtr desktop, EnumWindowsProc lp, IntPtr l);
  [DllImport("user32.dll")] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint flags);
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
}
"@
[void][T20]::SetProcessDpiAwarenessContext([IntPtr](-4))
function Get-InPlaceHwnd([int]$ProcId) {
    $script:hwd = [IntPtr]::Zero
    [T20]::EnumWindows({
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
        if (($r.Right - $r.Left) -gt 500 -and $r.Left -gt -1000) {
            $script:hwd = $h
        }
        return $true
    }, [IntPtr]::Zero) | Out-Null
    return $script:hwd
}
# 第二桌面：CreateDesktop 拿到句柄，gitg 生在那个桌面上，Owner 当前桌面零闪现。
# 枚举必须走 EnumDesktopWindows —— EnumWindows 是调用线程桌面作用域的，
# 别的桌面上的窗口一只都看不见，20 轮会全记成 NOWINDOW（@rust 拆的坑）。
function New-GitGTestDesktop {
Add-Type @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public static class GTGDesk {
  [DllImport("user32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
  public static extern IntPtr CreateDesktop(string name, IntPtr dev, IntPtr tmpl, uint flags, uint access, string mode);
  [DllImport("user32.dll", SetLastError=true)]
  public static extern bool EnumDesktopWindows(IntPtr h, EnumProc cb, IntPtr l);
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [StructLayout(LayoutKind.Sequential, CharSet=CharSet.Unicode)]
  public struct SI {
    public int cb; public string lpReserved; public string lpDesktop; public string lpTitle;
    public int dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags;
    public short wShowWindow, cbReserved2; public IntPtr lpReserved2;
    public IntPtr hStdInput, hStdOutput, hStdError;
  }
  [StructLayout(LayoutKind.Sequential)]
  public struct PI { public IntPtr hProcess, hThread; public int dwProcessId, dwThreadId; }
  [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)]
  static extern bool CreateProcessW(string app, StringBuilder cmd, IntPtr pa, IntPtr ta, bool inherit, uint flags, IntPtr env, string dir, ref SI si, out PI pi);
  public const uint CREATE_NO_WINDOW = 0x08000000;
  public static int LastErr { get { return Marshal.GetLastWin32Error(); } }
  public static bool Launch(string exe, string desk, out int pid) {
    SI si = new SI(); si.cb = Marshal.SizeOf(typeof(SI)); si.lpDesktop = desk; PI pi;
    bool ok = CreateProcessW(exe, null, IntPtr.Zero, IntPtr.Zero, false, CREATE_NO_WINDOW, IntPtr.Zero, null, ref si, out pi);
    pid = ok ? pi.dwProcessId : 0; return ok;
  }
}
"@
    $h = [GTGDesk]::CreateDesktop("GitGTest", [IntPtr]::Zero, [IntPtr]::Zero, 0, 0x001F, $null)
    return $h
}

function Start-OnDesktop([string]$Exe, [IntPtr]$Desktop) {
    $script:deskPid = 0
    $ok = [GTGDesk]::Launch($Exe, "GitGTest", [ref]$script:deskPid)
    return @{ ok = $ok; pid = $script:deskPid; err = [GTGDesk]::LastErr }
}

function Classify([int]$ProcId, [double]$ScaleFactor) {
    $script:best = "NOWINDOW"
    $script:info = ""
    $script:placed_hwnd = [IntPtr]::Zero
    # 一个回调、两条枚举路：EnumWindows 是调用线程桌面作用域的，
    # 窗口生在 GitGTest 上时一只都看不见（20 轮会全记成 NOWINDOW）。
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
        $w = $r.Right - $r.Left
        $script:info = "vis=True $($r.Left),$($r.Top) ${w}x$($r.Bottom - $r.Top)"
        if ($w -gt 500 -and $r.Left -gt -1000) {
            $script:placed_hwnd = $h
            $client = New-Object T20+RECT
            [void][T20]::GetClientRect($h, [ref]$client)
            $cw = $client.Right - $client.Left
            # 尺寸相对 sf：宿主 200%->125% 之后写死的物理阈值每轮判 MISSED。
            $wantW = [int][math]::Round(1100 * $ScaleFactor)
            if ([math]::Abs($cw - $wantW) -le 10) {
                if ($script:best -ne "PARKED") { $script:best = "OK_SIZE" }
            } elseif ($script:best -eq "NOWINDOW") {
                $script:best = "MISSED"
            }
            $script:info = "vis=True client=${cw}x$($client.Bottom - $client.Top) $($r.Left),$($r.Top)"
        } elseif ($script:best -eq "NOWINDOW") {
            $script:best = "PARKED"
        }
        return $true
    }
    if ($script:desk -ne [IntPtr]::Zero) {
        [T20]::EnumDesktopWindows($script:desk, $cb, [IntPtr]::Zero) | Out-Null
    } else {
        [T20]::EnumWindows($cb, [IntPtr]::Zero) | Out-Null
    }
    return @($script:best, $script:info, $script:placed_hwnd)
}
$exe = "C:\Users\27612\Github\GitG\target\release\gitg.exe"
$demo = "C:\Users\27612\.config\alma\scratch\gitg-demo"
$counts = @{}
$rows = New-Object System.Collections.ArrayList
$script:outFile = "C:\Users\27612\AppData\Local\Temp\gitgpatch\t20-formal.txt"
$script:desk = [IntPtr]::Zero
if ($UseDesk) { $script:desk = New-GitGTestDesktop }
for ($i = 1; $i -le $Rounds; $i++) {
    Get-Process gitg -ErrorAction SilentlyContinue | Stop-Process -Force
    Start-Sleep -Seconds 2
    $log = "C:\Users\27612\AppData\Local\Temp\gitgpatch\t20-$i.log"
    # -Desktop：进程生在第二桌面上，Owner 当前桌面零闪现、零焦点抢占。
    # 枚举改走 EnumDesktopWindows —— EnumWindows 看不见别的桌面上的窗口。
    if ($UseDesk) {
        $start = Start-OnDesktop $exe $script:desk
        Start-Sleep -Seconds $WaitSeconds
    } else {
        $p0 = Start-Process -FilePath $exe -ArgumentList @($demo) -PassThru -RedirectStandardError $log
        $start = @{ ok = $true; pid = $p0.Id; err = 0 }
    }
    $procPid = $start.pid
    # sf 从日志读：断言随 sf 相对计算。
    # 桌面模式下 CreateProcessW 没有 stderr 重定向，$log 不存在，
    # 读不到就退回默认 1.25（当前配置就是 125%，实测值一致）。
    $sf = 1.25
    if (Test-Path $log) {
        $hit = Select-String -Path $log -Pattern "scale_factor=" -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($hit -and $hit.Line -match "scale_factor=([0-9.]+)") { $sf = [double]$Matches[1] }
    }
    $res = Classify $procPid $sf
    $kind = $res[0]
    $hwd = $res[2]
    # 尺寸是必要条件、画面是充分条件：尺寸过关的轮次再跑画面断言。
    if ($kind -eq "OK_SIZE" -and $hwd -ne [IntPtr]::Zero) {
        $assert = Join-Path $PSScriptRoot "content-assert.ps1"
        Add-Type -AssemblyName System.Drawing
        # `\wsl.localhost\...` 这种 UNC 路径下 `. $assert` 不会把函数定义进当前作用域
        # （Test-Content 直接 CommandNotFoundException）。改成读文本再 dot-source。
        Invoke-Expression (Get-Content -LiteralPath $assert -Raw)
        $cr = New-Object T20+RECT
        [void][T20]::GetClientRect($hwd, [ref]$cr)
        $cw2 = $cr.Right - $cr.Left
        $ch2 = $cr.Bottom - $cr.Top
        $bmp = New-Object System.Drawing.Bitmap $cw2, $ch2
        $gfx = [System.Drawing.Graphics]::FromImage($bmp)
        $hdc2 = $gfx.GetHdc()
        [void][T20]::PrintWindow($hwd, $hdc2, 1)
        $gfx.ReleaseHdc($hdc2)
        $shot = Join-Path $env:TEMP ("t20-" + $i + ".png")
        $bmp.Save($shot, [System.Drawing.Imaging.ImageFormat]::Png)
        # 断言随 sf 相对计算：宿主从 200% 换到 125% 后写死的物理阈值每轮判 MISSED。
        $sfLine = $null
        if (Test-Path $log) { $sfLine = (Select-String -Path $log -Pattern "scale_factor=" | Select-Object -First 1) }
        $sf = 1.25
        if ($sfLine) {
            if ($sfLine.Line -match "scale_factor=([0-9.]+)") { $sf = [double]$Matches[1] }
        }
        $content = Test-Content -bmp $bmp -ScaleFactor $sf
        Add-Content -Path $script:outFile -Value ("      dbg content type={0} count={1}" -f $(if ($content) { $content.GetType().Name } else { "null" }), $(if ($content) { @($content).Count } else { -1 }))
        $kind = "$kind/" + $(if ($content) { $content[0] } else { "NO_CONTENT" })
        $res = @($kind, ($($res[1]) + " " + $(if ($content) { $content[1] } else { "content=null" })))
    }
    $diag = ""
    if (Test-Path $log) {
        $zoom = (Select-String -Path $log -Pattern "diag zoom applied" -SimpleMatch | Select-Object -First 1)
        $mon = (Select-String -Path $log -Pattern "diag monitor ready" -SimpleMatch | Select-Object -First 1)
        $diag = ($(if ($zoom) { ($zoom.Line -split " ")[3] } else { "none" })) + "/" + ($(if ($mon) { ($mon.Line -split " ")[3] } else { "none" }))
    }
    if ($counts.ContainsKey($kind)) { $counts[$kind] = $counts[$kind] + 1 } else { $counts[$kind] = 1 }
    $line = ("round={0} kind={1} {2} zoom+ms/monitor+ms={3}" -f $i, $kind, $res[1], $diag)
    [void]$rows.Add($line)
    # 每轮立刻落盘，别等整轮跑完 —— 上次攒着不打印，看起来像卡死。
    Add-Content -Path $script:outFile -Value $line
}
$rows
"--- 汇总 ---"
foreach ($k in $counts.Keys) { Add-Content -Path $script:outFile -Value "$k = $($counts[$k]) / $Rounds" }