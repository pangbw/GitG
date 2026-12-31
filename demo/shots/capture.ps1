param([string]$Out = "C:\Users\27612\AppData\Local\Temp\gitgpatch\shot.png", [string]$Title = "GitG")
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Text;
using System.Runtime.InteropServices;
public class C {
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumWindowsProc lp, IntPtr l);
  public delegate bool EnumWindowsProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint flags);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
}
"@
$target = [IntPtr]::Zero
[C]::EnumWindows({
  param($h, $l)
  if ([C]::IsWindowVisible($h)) {
    $sb = New-Object System.Text.StringBuilder 512
    [void][C]::GetWindowText($h, $sb, 512)
    if ($sb.ToString().StartsWith($Title)) { $script:target = $h }
  }
  return $true
}, [IntPtr]::Zero) | Out-Null
if ($target -eq [IntPtr]::Zero) { Write-Output "NOWINDOW"; exit 1 }
$r = New-Object C+RECT
[void][C]::GetWindowRect($target, [ref]$r)
$w = $r.Right - $r.Left
$hgt = $r.Bottom - $r.Top
$bmp = New-Object System.Drawing.Bitmap $w, $hgt
$gfx = [System.Drawing.Graphics]::FromImage($bmp)
$hdc = $gfx.GetHdc()
[void][C]::PrintWindow($target, $hdc, 2)
$gfx.ReleaseHdc($hdc)
$bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
Write-Output ("RECT {0},{1} {2}x{3}" -f $r.Left, $r.Top, $w, $hgt)
Write-Output ("SAVED {0}" -f $Out)
