Add-Type @"
using System; using System.Text; using System.Runtime.InteropServices;
public static class DPW {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
  [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr v);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint f);
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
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
  public static bool Launch(string exe, string desk, out int pid) {
    SI si = new SI(); si.cb = Marshal.SizeOf(typeof(SI)); si.lpDesktop = desk; PI pi;
    bool ok = CreateProcessW(exe, null, IntPtr.Zero, IntPtr.Zero, false, CREATE_NO_WINDOW, IntPtr.Zero, null, ref si, out pi);
    pid = ok ? pi.dwProcessId : 0; return ok;
  }
}
"@
Add-Type -AssemblyName System.Drawing
[void][DPW]::SetProcessDpiAwarenessContext([IntPtr](-4))
Get-Process gitg -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Seconds 2
$h = [DPW]::CreateDesktop("GT7", [IntPtr]::Zero, [IntPtr]::Zero, 0, 0x001F, $null)
$pid0 = 0
[void][DPW]::Launch("C:\Users\27612\Github\GitG\target\release\gitg.exe", "GT7", [ref]$pid0)
Start-Sleep -Seconds 14
$script:hit = [IntPtr]::Zero
[void][DPW]::EnumDesktopWindows($h, {
  param($x, $l)
  if (-not [DPW]::IsWindowVisible($x)) { return $true }
  $p = 0
  [void][DPW]::GetWindowThreadProcessId($x, [ref]$p)
  if ($p -ne $pid0) { return $true }
  $sb = New-Object System.Text.StringBuilder 512
  [void][DPW]::GetWindowText($x, $sb, 512)
  if ($sb.ToString() -eq "GitG") { $script:hit = $x }
  return $true
}, [IntPtr]::Zero)
if ($script:hit -eq [IntPtr]::Zero) { "NOWINDOW"; exit 1 }
$cr = New-Object DPW+RECT
[void][DPW]::GetClientRect($script:hit, [ref]$cr)
$w = $cr.Right - $cr.Left; $hg = $cr.Bottom - $cr.Top
"client=${w}x${hg}"
foreach ($flag in @(1, 2)) {
  $bmp = New-Object System.Drawing.Bitmap $w, $hg
  $gfx = [System.Drawing.Graphics]::FromImage($bmp)
  $hdc = $gfx.GetHdc()
  $ok = [DPW]::PrintWindow($script:hit, $hdc, $flag)
  $gfx.ReleaseHdc($hdc)
  $distinct = 0
  for ($y = 0; $y -lt $hg; $y += 9) {
    for ($x = 0; $x -lt $w; $x += 9) {
      $c = $bmp.GetPixel($x, $y)
      if ($c.GetBrightness() -lt 0.99) { $distinct = $distinct + 1 }
    }
  }
  "flag=$flag printed=$ok nonwhite sampled=$distinct"
  $bmp.Dispose()
}
Get-Process gitg -ErrorAction SilentlyContinue | Stop-Process -Force
