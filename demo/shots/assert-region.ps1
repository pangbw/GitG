param([string]$Dir, [string]$N, [int]$X0, [int]$Y0, [int]$X1, [int]$Y1)
Add-Type -AssemblyName System.Drawing
$p = Join-Path $Dir $N
$b = New-Object System.Drawing.Bitmap $p
$map = @{}
for ($y = $Y0; $y -lt $Y1; $y = $y + 1) {
  for ($x = $X0; $x -lt $X1; $x = $x + 1) {
    $c = $b.GetPixel($x, $y)
    $hex = "{0:X2}{1:X2}{2:X2}" -f $c.R, $c.G, $c.B
    if ($map.ContainsKey($hex)) { $map[$hex] = $map[$hex] + 1 } else { $map[$hex] = 1 }
  }
}
$map.GetEnumerator() | Sort-Object -Property Value -Descending | Select-Object -First 12 | ForEach-Object { "{0} count={1}" -f $_.Key, $_.Value }
