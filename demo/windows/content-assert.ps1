# Picture assertions, DPI-relative.
# Size is a necessary condition, picture is a sufficient one.
#
# ASCII-ONLY ON PURPOSE: PowerShell 5.1 reads .ps1 as ANSI unless there is a BOM;
# the Chinese literals here once turned into mojibake, the parser broke and
# Test-Content was never defined. Keep this file ASCII.
#
# Everything is expressed in logical pixels and scaled by the caller's
# -ScaleFactor, because the host moved from 200% (monitor=(1440,852,200)) to
# 125% (monitor=(2048,1104,125)) and hard-coded physical thresholds then
# reported MISSED on every round.
#
#   client width  = 1100 * sf, +/- 10
#   separator x   =  280 * sf, +/- 5
#   button height >= 27 * sf   (real button is 32 logical; 27 is the floor)
#
# Per-colour bbox is REQUIRED, not cosmetic: at 125% #3B82F6 also appears at
# y579..599 (the staged-file checkbox) inside the same scan window, so merging
# colours yields 579..887 = 308 and button_h lies. At 200% that is where 492
# came from.

function Test-Content {
    param(
        [System.Drawing.Bitmap]$bmp,
        [double]$ScaleFactor = 1.25
    )

    $sf = if ($ScaleFactor -gt 0.01) { $ScaleFactor } else { 1.25 }
    $reasons = @()
    $detail = "sf=$sf"

    # 1) client width, relative
    $wantW = [int][math]::Round(1100 * $sf)
    if ([math]::Abs($bmp.Width - $wantW) -gt 10) {
        $reasons += "width=$($bmp.Width) outside $wantW +/- 10 (1100 x sf)"
    }
    $detail += " width=$($bmp.Width)/$wantW"

    # 2) left panel separator #2E2E33, relative
    $wantX = [int][math]::Round(280 * $sf)
    $lo = $wantX - 60
    $hi = $wantX + 60
    if ($lo -lt 1) { $lo = 1 }
    $hitX = -1
    for ($x = $lo; $x -le $hi; $x++) {
        $c = $bmp.GetPixel($x, [int]($bmp.Height / 2))
        if (("{0:X2}{1:X2}{2:X2}" -f $c.R, $c.G, $c.B) -eq "2E2E33") { $hitX = $x; break }
    }
    if ($hitX -lt 0) {
        $reasons += "no #2E2E33 separator near x=$wantX (scan $lo..$hi)"
    } elseif ([math]::Abs($hitX - $wantX) -gt 5) {
        $reasons += "separator x=$hitX outside $wantX +/- 5"
    }
    $detail += " sep_x=$hitX/$wantX"

    # 3) commit button block, measured PER COLOUR
    $ButtonColors = @("2D518D", "3B82F6")
    $boxes = @{}
    $heights = @{}
    $counts = @{}
    for ($y = [int]($bmp.Height * 0.55); $y -lt $bmp.Height; $y++) {
        for ($x = 0; $x -lt [int]($bmp.Width / 3); $x++) {
            $c = $bmp.GetPixel($x, $y)
            $hex = "{0:X2}{1:X2}{2:X2}" -f $c.R, $c.G, $c.B
            if ($ButtonColors -contains $hex) {
                if ($counts.ContainsKey($hex)) { $counts[$hex] = $counts[$hex] + 1 } else { $counts[$hex] = 1 }
                if (-not $boxes.ContainsKey($hex)) { $boxes[$hex] = @(-1, -1) }
                $box = $boxes[$hex]
                if ($box[0] -lt 0) { $box[0] = $y }
                $box[1] = $y
            }
        }
    }
    if ($counts.Count -eq 0) {
        $reasons += "no #2D518D or #3B82F6 block in the scan window"
    } else {
        foreach ($k in $ButtonColors) {
            if ($boxes.ContainsKey($k)) {
                $box = $boxes[$k]
                $h = $box[1] - $box[0] + 1
                $heights[$k] = $h
                $detail += " $($k)_h=$h(y$($box[0])..$($box[1]))"
            }
        }
        # button_h is the disabled button's own colour block (#2D518D) when present;
        # otherwise the tallest per-colour block, and the detail line says which.
        $which = ""
        $buttonH = 0
        if ($heights.ContainsKey("2D518D")) {
            $buttonH = $heights["2D518D"]
            $which = "2D518D"
        } else {
            foreach ($k in $heights.Keys) {
                if ($heights[$k] -gt $buttonH) { $buttonH = $heights[$k]; $which = $k }
            }
        }
        $detail += " button_h=$buttonH(from=$which)"
        $floor = [int][math]::Round(27 * $sf)
        if ($buttonH -lt $floor) {
            $reasons += "button_h=$buttonH below $floor (27 x sf)"
        }
        foreach ($k in $counts.Keys) { $detail += " $($k)x$($counts[$k])" }
    }

    if ($reasons.Count -eq 0) { return @("OK_CONTENT", $detail) }
    return @("BAD_CONTENT", ($reasons -join "; ") + " | " + $detail)
}
