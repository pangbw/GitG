use super::*;

/// WCAG 2.x 相对亮度对比度（与 sidebar.rs 测试里同一实现）。
fn contrast(a: Color, b: Color) -> f32 {
    let lum = |c: Color| {
        let f = |v: f32| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b)
    };
    let (la, lb) = (lum(a), lum(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

fn hex8(c: Color) -> u32 {
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    (q(c.r) << 16) | (q(c.g) << 8) | q(c.b)
}

/// 设计师钉死的色值：暗 = 对 #1F1F23 / #232F45，亮 = 对 #FFFFFF / #DCE6FC。
fn assert_palette(theme: &Theme, is_dark: bool) {
    let palette = RowPalette::for_theme(theme);
    let (success, danger, warning, accent) = (
        hex8(palette.success),
        hex8(palette.danger),
        hex8(palette.warning),
        hex8(palette.accent),
    );
    if is_dark {
        assert_eq!((success, danger, warning, accent), (0x22C55E, 0xFF7B7B, 0xF59E0B, 0x60A5FA));
    } else {
        assert_eq!((success, danger, warning, accent), (0x166534, 0xB91C1C, 0x92400E, 0x1D4ED8));
    }
}

/// 两主题 × 各自两张行底（surface / 选中），+N / −N / 4 种状态色全部 >= 4.5:1。
/// 行底与 `render_row` 同一套 mix：选中 = surface mix accent 0.16。
#[test]
fn row_palette_beats_aa_on_every_row_background() {
    let (light, dark) = crate::app::tuned_themes();
    for (name, theme, is_dark) in [("light", light, false), ("dark", dark, true)] {
        assert_palette(&theme, is_dark);
        let surfaces = [
            theme.surface,
            theme.surface.mix(theme.accent, 0.16),
        ];
        // 设计师实测：亮选中底 #DCE6FC、暗选中底 #232F45（CPUI mix 出来不是
        // 设计稿上的 #E0EBFE / #232F45 之外的值）。
        let expected_selected = if is_dark { 0x232F45 } else { 0xDCE6FC };
        assert_eq!(hex8(surfaces[1]), expected_selected, "{name} 选中底");
        let colors = [
            ("+N/状态A", RowPalette::for_theme(&theme).success),
            ("−N/状态D", RowPalette::for_theme(&theme).danger),
            ("M/T", RowPalette::for_theme(&theme).warning),
            ("R", RowPalette::for_theme(&theme).accent),
        ];
        for (bg_index, bg) in surfaces.iter().enumerate() {
            for (label, color) in colors {
                let ratio = contrast(color, *bg);
                assert!(
                    ratio >= 4.5,
                    "{name} 底#{bg_index}（#{:06X}）上 {label} #{:06X} 对比度 {ratio:.2}:1 < 4.5:1",
                    hex8(*bg),
                    hex8(color)
                );
            }
        }
    }
}

/// 状态字母四色与 +N/−N 同板：New→success、Modified/Typechange→warning、
/// Deleted→danger、Renamed→accent（ Conflict 在 sidebar 里单独走 danger）。
#[test]
fn status_color_uses_the_row_palette() {
    let (light, dark) = crate::app::tuned_themes();
    for theme in [light, dark] {
        let palette = RowPalette::for_theme(&theme);
        assert_eq!(status_color(&EntryKind::New, &theme), palette.success);
        assert_eq!(status_color(&EntryKind::Modified, &theme), palette.warning);
        assert_eq!(status_color(&EntryKind::Typechange, &theme), palette.warning);
        assert_eq!(status_color(&EntryKind::Deleted, &theme), palette.danger);
        assert_eq!(status_color(&EntryKind::Renamed, &theme), palette.accent);
    }
}

/// 0 值那项走 muted_foreground 弱化、非 0 走行级色：直接调生产函数
/// `stat_color`（`render_stats_pair` 的取色也走它），不再重抄判断。
#[test]
fn zero_value_falls_back_to_muted_foreground() {
    let (light, dark) = crate::app::tuned_themes();
    for theme in [light, dark] {
        let palette = RowPalette::for_theme(&theme);
        assert_eq!(stat_color(0, palette.success, &theme), theme.muted_foreground);
        assert_eq!(stat_color(0, palette.danger, &theme), theme.muted_foreground);
        assert_eq!(stat_color(3, palette.success, &theme), palette.success);
        assert_eq!(stat_color(3, palette.danger, &theme), palette.danger);
    }
}
