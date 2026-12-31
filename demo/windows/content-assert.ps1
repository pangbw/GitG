# 画面断言（设计师给的三个像素数）—— 尺寸是必要条件，画面是充分条件。
#
# 1) 客户区宽 2190..2210（不是 ±20%：2000..2400 会把 1150 逻辑的错尺寸放进来）
# 2) 左栏分隔线：客户区坐标扫 x=500..620 找 #2E2E33 的连续列，命中即 x≈560±5
# 3) 左栏底部存在 #2D518D 色块（禁用态提交按钮），bbox 高 >= 60px
#
# 三条都中返回 OK，任一不中返回 BAD 并附原因。

function Test-Content([System.Drawing.Bitmap]$bmp) {
    $reasons = @()

    # 1) 客户区宽
    if ($bmp.Width -lt 2190 -or $bmp.Width -gt 2210) {
        $reasons += "width=$($bmp.Width) 不在 2190..2210"
    }

    # 2) 左栏分隔线：#2E2E33 的连续列
    $hitX = -1
    for ($x = 500; $x -le 620; $x++) {
        $c = $bmp.GetPixel($x, [int]($bmp.Height / 2))
        if (("{0:X2}{1:X2}{2:X2}" -f $c.R, $c.G, $c.B) -eq "2E2E33") { $hitX = $x; break }
    }
    if ($hitX -lt 0) {
        $reasons += "x=500..620 没有 #2E2E33 分隔线"
    } elseif ([math]::Abs($hitX - 560) -gt 5) {
        $reasons += "分隔线 x=$hitX 不在 560±5"
    }

    # 3) 左栏底部 #2D518D 色块（禁用态提交按钮），bbox 高 >= 60
    $minY = -1; $maxY = -1; $minX = 99999; $maxX = -1
    for ($y = [int]($bmp.Height * 0.6); $y -lt $bmp.Height; $y += 2) {
        for ($x = 0; $x -lt [int]($bmp.Width / 3); $x += 2) {
            $c = $bmp.GetPixel($x, $y)
            if (("{0:X2}{1:X2}{2:X2}" -f $c.R, $c.G, $c.B) -eq "2D518D") {
                if ($minY -lt 0) { $minY = $y }
                $maxY = $y
                if ($x -lt $minX) { $minX = $x }
                if ($x -gt $maxX) { $maxX = $x }
            }
        }
    }
    if ($minY -lt 0) {
        $reasons += "没有 #2D518D 色块"
    } else {
        $h = $maxY - $minY
        if ($h -lt 60) { $reasons += "#2D518D bbox 高 $h < 60" }
    }

    if ($reasons.Count -eq 0) {
        return @("OK_CONTENT", "sep_x=$hitX button_h=$($maxY - $minY)")
    }
    return @("BAD_CONTENT", ($reasons -join "; "))
}
