param([int]$Rounds = 20, [int]$WaitSeconds = 12)
Add-Type @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public class T20 {
  [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr v);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc lp, IntPtr l);
  public delegate bool EnumWindowsProc(IntPtr h, IntPtr l);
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
        if (($r.Right - $r.Left) -gt 500 -and $r.Left -gt -1000) { $script:hwd = $h }
        return $true
    }, [IntPtr]::Zero) | Out-Null
    return $script:hwd
}
function Classify([int]$ProcId) {
    $script:best = "NOWINDOW"
    $script:info = ""
    [T20]::EnumWindows({
        param($h, $l)
        $p = 0
        [void][T20]::GetWindowThreadProcessId($h, [ref]$p)
        if ($p -ne $ProcId) { return $true }
        $sb = New-Object System.Text.StringBuilder 512
        [void][T20]::GetWindowText($h, $sb, 512)
        if ($sb.ToString() -ne "GitG") { return $true }
        $r = New-Object T20+RECT
        [void][T20]::GetWindowRect($h, [ref]$r)
        $w = $r.Right - $r.Left
        $vis = [T20]::IsWindowVisible($h)
        $script:info = "vis=$vis $($r.Left),$($r.Top) ${w}x$($r.Bottom - $r.Top)"
        if (-not $vis) { return $true }
        $placed = ($w -gt 500 -and $r.Left -gt -1000)
        if ($placed) {
            # 就位还要尺寸对：client 宽 2000..2400（逻辑 1100 ±20%）。
            # 只看位置会把 8e56bdb 那种 550x360 算成成功。
            $client = New-Object T20+RECT
            [void][T20]::GetClientRect($h, [ref]$client)
            $cw = $client.Right - $client.Left
            # 尺寸收紧到设计师那条：2190..2210，不是 ±20%。
            if ($cw -ge 2190 -and $cw -le 2210) {
                if ($script:best -ne "PARKED") { $script:best = "OK_SIZE" }
            } elseif ($script:best -eq "NOWINDOW") {
                $script:best = "MISSED"
            }
            $script:info = "vis=$vis client=${cw}x$($client.Bottom - $client.Top) $($r.Left),$($r.Top)"
        } elseif ($script:best -eq "NOWINDOW") {
            $script:best = "PARKED"
        }
        return $true
    }, [IntPtr]::Zero) | Out-Null
    return @($script:best, $script:info)
}

$exe = "C:\Users\27612\Github\GitG\target\release\gitg.exe"
$demo = "C:\Users\27612\.config\alma\scratch\gitg-demo"
$counts = @{}
$rows = New-Object System.CollectionsArrayList
$script:outFile = "C:\Users\27612\AppData\Local\Temp\gitgpatch\t20-formal.txt"
for ($i = 1; $i -le $Rounds; $i++) {
    Get-Process gitg -ErrorAction SilentlyContinue | Stop-Process -Force
    Start-Sleep -Seconds 2
    $log = "C:\Users\27612\AppData\Local\Temp\gitgpatch\t20-$i.log"
    $p = Start-Process -FilePath $exe -ArgumentList @($demo) -PassThru -RedirectStandardError $log
    Start-Sleep -Seconds $WaitSeconds
    $res = Classify $p.Id
    $kind = $res[0]
    # 尺寸是必要条件、画面是充分条件：尺寸过关的轮次再跑画面断言。
    if ($kind -eq "OK_SIZE") {
        $assert = Join-Path $PSScriptRoot "content-assert.ps1"
        if (-not (Test-Path $assert)) { $assert = Join-Path (Split-Path $PSCommandPath) "content-assert.ps1" }
        Add-Content -Path $script:outFile -Value ("      dbg assert={0} exists={1} pscmd={2}" -f $assert, (Test-Path $assert), $PSCommandPath)
        if (Test-Path $assert) {
            Add-Type -AssemblyName System.Drawing
                        Add-Content -Path $script:outFile -Value "      dbg step=addtype"
            . $assert
                        Add-Content -Path $script:outFile -Value "      dbg step=dotsourced"
            try { $hwd = Get-InPlaceHwnd $p.Id } catch {
                Add-Content -Path $script:outFile -Value ("      dbg gethwd err={0}" -f $_.Exception.Message)
                $hwd = [IntPtr]::Zero
            }
            # 调试：上一轮跑完 kind 从没变成 OK_SIZE/OK_CONTENT，先看清是哪一步断了。
            Add-Content -Path $script:outFile -Value ("      dbg assert={0} hwd={1}" -f (Test-Path $assert), $hwd)
            if ($hwd -ne [IntPtr]::Zero) {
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
                $content = Test-Content $bmp
                $kind = "$kind/" + $content[0]
                $res = @($kind, ($res[1] + " " + $content[1]))
            }
        }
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
