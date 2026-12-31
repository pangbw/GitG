param([int]$ImgX = 930, [int]$ImgY = 103, [int]$DelayMs = 900)
Add-Type @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public class M2 {
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc lp, IntPtr l);
  public delegate bool EnumWindowsProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern void mouse_event(uint flags, uint dx, uint dy, uint data, IntPtr extra);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
}
"@
$target = [IntPtr]::Zero
[M2]::EnumWindows({
  param($h, $l)
  if ([M2]::IsWindowVisible($h)) {
    $sb = New-Object System.Text.StringBuilder 512
    [void][M2]::GetWindowText($h, $sb, 512)
    if ($sb.ToString().StartsWith("GitG")) { $script:target = $h }
  }
  return $true
}, [IntPtr]::Zero) | Out-Null
if ($target -eq [IntPtr]::Zero) { "NOWINDOW"; exit 1 }
$script:rect = New-Object M2+RECT
[void][M2]::GetWindowRect($target, [ref]$rect)
$ox = $rect.Left
$oy = $rect.Top
[void][M2]::SetForegroundWindow($target)
Start-Sleep -Milliseconds 400
$x = $ox + $ImgX
$y = $oy + $ImgY
[M2]::SetCursorPos($x, $y)
Start-Sleep -Milliseconds 250
[M2]::mouse_event([uint32]0x02, 0, 0, 0, [IntPtr]::Zero)
Start-Sleep -Milliseconds 70
[M2]::mouse_event([uint32]0x04, 0, 0, 0, [IntPtr]::Zero)
Start-Sleep -Milliseconds $DelayMs
"CLICKED img=($ImgX,$ImgY) screen=($x,$y) origin=($ox,$oy)"
