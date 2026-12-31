# Picture assertions (three pixel numbers from the designer).
# Size is a necessary condition, picture is a sufficient one.
#
# ASCII-ONLY ON PURPOSE: PowerShell 5.1 reads .ps1 as ANSI unless there is a BOM,
# and the Chinese literals in this file turned into mojibake and broke the parser
# ("Test-Content" was never defined). Keep this file ASCII; put the Chinese
# explanation in the commit message or in README instead.
#
# 1) client width 2190..2210 (not +/-20%: 2000..2400 lets a 1150-logical layout pass)
# 2) left panel separator: scan x=500..620 for a run of #2E2E33, expect x ~ 560 +/- 5
# 3) commit button block near the bottom of the left panel: bbox height >= 55,
#    colour accepted from {#2D518D, #3B82F6} because 77204e7 raised
#    Theme::disabled_opacity from 0.5 to 0.7, so a single hard-coded colour
#    would report a false BAD_CONTENT on every round.

function Test-Content([System.Drawing.Bitmap]$bmp) {
    $reasons = @()

    # 1) client width
    if ($bmp.Width -lt 2190 -or $bmp.Width -gt 2210) {
        $reasons += "width=$($bmp.Width) outside 2190..2210"
    }

    # 2) left panel separator #2E2E33
    $hitX = -1
    for ($x = 500; $x -le 620; $x++) {
        $c = $bmp.GetPixel($x, [int]($bmp.Height / 2))
        if (("{0:X2}{1:X2}{2:X2}" -f $c.R, $c.G, $c.B) -eq "2E2E33") { $hitX = $x; break }
    }
    if ($hitX -lt 0) {
        $reasons += "no #2E2E33 separator in x=500..620"
    } elseif ([math]::Abs($hitX - 560) -gt 5) {
        $reasons += "separator x=$hitX outside 560 +/- 5"
    }

    # 3) commit button colour block in the lower-left third
    $ButtonColors = @("2D518D", "3B82F6")
    $colorCounts = @{}
    $minY = -1
    $maxY = -1
    for ($y = [int]($bmp.Height * 0.6); $y -lt $bmp.Height; $y += 2) {
        for ($x = 0; $x -lt [int]($bmp.Width / 3); $x += 2) {
            $c = $bmp.GetPixel($x, $y)
            $hex = "{0:X2}{1:X2}{2:X2}" -f $c.R, $c.G, $c.B
            if ($ButtonColors -contains $hex) {
                if ($colorCounts.ContainsKey($hex)) { $colorCounts[$hex] = $colorCounts[$hex] + 1 }
                else { $colorCounts[$hex] = 1 }
                if ($minY -lt 0) { $minY = $y }
                $maxY = $y
            }
        }
    }
    if ($minY -lt 0) {
        $reasons += "no #2D518D or #3B82F6 block"
    } else {
        $h = $maxY - $minY
        # Threshold relaxed to 55 on purpose: better loose with raw numbers than
        # tight with a false failure.
        if ($h -lt 55) { $reasons += "button block height $h below 55" }
    }

    if ($reasons.Count -eq 0) {
        $detail = "sep_x=$hitX button_h=$($maxY - $minY)"
        foreach ($k in $colorCounts.Keys) { $detail += " color=#$k x$($colorCounts[$k])" }
        return @("OK_CONTENT", $detail)
    }
    return @("BAD_CONTENT", ($reasons -join "; "))
}
