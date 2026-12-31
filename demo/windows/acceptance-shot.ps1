# 验收截图（重试门版）—— 按 @rust 的裁决定口径：
#   启动 -> 等 12 秒 -> 枚举窗口 -> 主窗口不在位就重开，最多 5 轮。
#   **以窗口枚举为准，不以日志为准**：落地抖动时两种情况的启动日志完全一样。
#
# 用法： powershell -NoProfile -ExecutionPolicy Bypass -File acceptance-shot.ps1 [-Exe <gitg.exe>] [-Repo <path>] [-Out <png>]
param(
    [string]$Exe = "gitg.exe",
    [string]$Repo = "",
    [string]$Out = "$env:TEMP\gitg-acceptance.png",
    [int]$MaxRounds = 5,
    [int]$WaitSeconds = 12
)

Add-Type -AssemblyName System.Drawing
Add-Type -AssemblyName System.Windows.Forms
Add-Type @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public class Accept {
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
# 不感知 DPI 的话量到的是虚拟化坐标（要再乘 2 才是真的）
[void][Accept]::SetProcessDpiAwarenessContext([IntPtr](-4))

function Find-MainWindow([int]$ProcId) {
    $script:hit = $null
    [Accept]::EnumWindows({
        param($h, $l)
        if (-not [Accept]::IsWindowVisible($h)) { return $true }
        $p = 0
        [void][Accept]::GetWindowThreadProcessId($h, [ref]$p)
        if ($p -ne $ProcId) { return $true }
        $sb = New-Object System.Text.StringBuilder 512
        [void][Accept]::GetWindowText($h, $sb, 512)
        if ($sb.ToString() -ne "GitG") { return $true }
        $r = New-Object Accept+RECT
        [void][Accept]::GetWindowRect($h, [ref]$r)
        # 停在 -32000,-32000 或宽不过 500 的都是没就位的辅助/停放窗口
        if (($r.Right - $r.Left) -gt 500 -and $r.Left -gt -1000) {
            $script:hit = $r
            $script:found_hwnd = $h
        }
        return $true
    }, [IntPtr]::Zero) | Out-Null
    return $script:hit
}

for ($round = 1; $round -le $MaxRounds; $round++) {
    Get-Process gitg -ErrorAction SilentlyContinue | Stop-Process -Force
    Start-Sleep -Seconds 2
    if ($Repo -ne "") {
        $proc = Start-Process -FilePath $Exe -ArgumentList @($Repo) -PassThru
    } else {
        $proc = Start-Process -FilePath $Exe -PassThru
    }
    Start-Sleep -Seconds $WaitSeconds
    $rect = Find-MainWindow $proc.Id
    if ($rect) {
        $w = $rect.Right - $rect.Left
        $h = $rect.Bottom - $rect.Top
        Write-Output "ROUND=$round WINDOW=$($w)x$h at $($rect.Left),$($rect.Top)"
        # PrintWindow + PW_CLIENTONLY(1)：CopyFromScreen 会把压在上面的窗口一起拍进来，
        # flag=2 在这台 GPU 后端上给出整片背景色；设计师实测 client-only 有实内容。
        $client = New-Object Accept+RECT
        [void][Accept]::GetClientRect($script:found_hwnd, [ref]$client)
        $cw = $client.Right - $client.Left
        $ch = $client.Bottom - $client.Top
        $bmp = New-Object System.Drawing.Bitmap $cw, $ch
        $gfx = [System.Drawing.Graphics]::FromImage($bmp)
        $hdc = $gfx.GetHdc()
        [void][Accept]::PrintWindow($script:found_hwnd, $hdc, 1)
        $gfx.ReleaseHdc($hdc)
        $bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
        Write-Output "SAVED $Out ${cw}x${ch}"
        # 尺寸是必要条件，画面是充分条件：抓完图跑设计师那三条像素断言。
        $assert = Join-Path (Split-Path $PSCommandPath) "content-assert.ps1"
        if (Test-Path $assert) {
            . $assert
            $res = Test-Content $bmp
            Write-Output "CONTENT=$($res[0]) $($res[1])"
        } else {
            Write-Output "CONTENT=SKIPPED (找不到 content-assert.ps1)"
        }
        exit 0
    }
    Write-Output "ROUND=$round main window not in place (parked/aux only) -> retry"
}
Write-Output "FAILED after $MaxRounds rounds"
exit 1
