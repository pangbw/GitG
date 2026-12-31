param([string]$Dir, [string]$Na, [string]$Nb)
Add-Type -AssemblyName System.Drawing
$pa = Join-Path $Dir $Na
$pb = Join-Path $Dir $Nb
$a = New-Object System.Drawing.Bitmap $pa
$b = New-Object System.Drawing.Bitmap $pb
$w = $a.Width
if ($b.Width -lt $w) { $w = $b.Width }
$h = $a.Height
if ($b.Height -lt $h) { $h = $b.Height }
Write-Output ("sizes {0}x{1} vs {2}x{3}" -f $a.Width, $a.Height, $b.Width, $b.Height)
for ($y = 0; $y -lt $h; $y = $y + 4) {
  $n = 0
  $x0 = -1
  $x1 = -1
  for ($x = 0; $x -lt $w; $x = $x + 2) {
    $ca = $a.GetPixel($x, $y)
    $cb = $b.GetPixel($x, $y)
    $d = [Math]::Abs($ca.R - $cb.R) + [Math]::Abs($ca.G - $cb.G) + [Math]::Abs($ca.B - $cb.B)
    if ($d -gt 30) {
      $n = $n + 1
      if ($x0 -lt 0) { $x0 = $x }
      $x1 = $x
    }
  }
  if ($n -gt 3) { Write-Output ("y={0} diff={1} span={2}..{3}" -f $y, $n, $x0, $x1) }
}
