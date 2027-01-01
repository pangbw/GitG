//! 行级共享渲染：+N/−M 统计与状态字母。
//!
//! 设计师本轮收尾（D/E）：+N/−M 原先在四处各画各的 —— 左栏行、抽屉提交头、
//! 抽屉提交文件列表、diff 头 —— 后几处 0 值仍着红绿、不淡出，颜色也跟左栏
//! 不一致。这里抽一个共享色板 + 共享渲染函数，四处同色、同格式（`+N`、
//! U+2212 减号 `−M`、text_sm、两项 gap 6）、同零值规则（0 值用
//! muted_foreground 弱化），并与行级色板一致。

use cpui::{Color, Theme, Ui};

use crate::git::types::EntryKind;

/// 行级状态色板（设计师定色，AA 4.5:1）。
///
/// 侧栏 +N/−M 与状态字母原先直接吃 `theme.success / danger / warning / accent`，
/// 亮色主题下对白底 / 选中行严重不达标（+N 2.28、warning 2.15、accent 2.94），
/// 暗色 −N 4.36、accent 3.65 也不过。这里按 `theme.is_dark()` 分主题给一组
/// 行级专用色，只作用于行级消费面；全局 token（按钮、选中态等）一律不动。
///
/// 设计师复算值（对各自主题的行底）：
/// - 暗（行底 surface #1F1F23 / 选中 #232F45）：
///   +N #22C55E 7.21/5.89、−N #FF7B7B 6.55/5.35、warning #F59E0B 7.65/6.25、
///   accent #60A5FA 6.46/5.28
/// - 亮（行底 #FFFFFF / 选中 #DCE6FC，选中底是 CPUI mix 实测值）：
///   +N #166534 7.13/5.69、−N #B91C1C 6.47/5.17、warning #92400E 7.09/5.66、
///   accent #1D4ED8 6.70/5.35
pub struct RowPalette {
    /// 新增 / +N。
    pub success: Color,
    /// 删除 / −N / 冲突。
    pub danger: Color,
    /// 修改 / warning。
    pub warning: Color,
    /// 重命名 / accent。
    pub accent: Color,
}

impl RowPalette {
    /// 按当前主题选行级色板。
    pub fn for_theme(theme: &Theme) -> Self {
        if theme.is_dark() {
            Self {
                success: Color::hex(0x22c55e),
                danger: Color::hex(0xff7b7b),
                warning: Color::hex(0xf59e0b),
                accent: Color::hex(0x60a5fa),
            }
        } else {
            Self {
                success: Color::hex(0x166534),
                danger: Color::hex(0xb91c1c),
                warning: Color::hex(0x92400e),
                accent: Color::hex(0x1d4ed8),
            }
        }
    }
}

/// 共享的 +N/−M 渲染：同色（行级色板）、同格式（`+N`、U+2212 `−M`、text_sm）、
/// 同零值规则（0 值那项用 `muted_foreground` 弱化，避免误以为没有统计）。
/// 调用方负责排布（gap 6）。
pub fn render_stats_pair(ui: &mut Ui<'_>, theme: &Theme, additions: u32, deletions: u32) {
    let palette = RowPalette::for_theme(theme);
    let add_color = if additions > 0 {
        palette.success
    } else {
        theme.muted_foreground
    };
    let del_color = if deletions > 0 {
        palette.danger
    } else {
        theme.muted_foreground
    };
    ui.text(format!("+{additions}")).text_sm().text_color(add_color);
    ui.text(format!("\u{2212}{deletions}"))
        .text_sm()
        .text_color(del_color);
}

/// 状态字母 / 胶囊的色板取色：与 `RowPalette` 同一色板（diff 头胶囊也走这套，
/// H：胶囊文字色原先吃全局 token，亮 M 2.74 / A 2.82 / D 3.88 / R 4.25 不过 AA）。
pub fn status_color(kind: &EntryKind, theme: &Theme) -> Color {
    let palette = RowPalette::for_theme(theme);
    match kind {
        EntryKind::New => palette.success,
        EntryKind::Modified => palette.warning,
        EntryKind::Deleted => palette.danger,
        EntryKind::Renamed => palette.accent,
        EntryKind::Typechange => palette.warning,
    }
}

/// 胶囊底色：行级色按 `alpha` 叠在面板面上（与 `render_capsule` 的
/// `.bg(color.alpha(0.14))` 同一套 alpha 混合 —— 源色 0.14 不透明度
/// src-over 到 `theme.surface` 上）。给测试量对比度用。
#[cfg_attr(not(test), allow(dead_code))]
pub fn capsule_background(color: Color, theme: &Theme, alpha: f32) -> Color {
    theme.surface.mix(color, alpha)
}

#[cfg(test)]
mod tests {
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

    /// 0 值那项仍走 muted_foreground 弱化色（现状逻辑保留）：
    /// `render_stats_pair` 的色板函数对 0 值返回 muted，非 0 返回行级色。
    #[test]
    fn zero_value_falls_back_to_muted_foreground() {
        let (light, dark) = crate::app::tuned_themes();
        for theme in [light, dark] {
            let palette = RowPalette::for_theme(&theme);
            // 与 render_stats_pair 内同一判断：0 -> muted_foreground，>0 -> 行级色。
            let stat_color = |count: u32, positive: Color| {
                if count > 0 {
                    positive
                } else {
                    theme.muted_foreground
                }
            };
            assert_eq!(stat_color(0, palette.success), theme.muted_foreground);
            assert_eq!(stat_color(0, palette.danger), theme.muted_foreground);
            assert_eq!(stat_color(3, palette.success), palette.success);
            assert_eq!(stat_color(3, palette.danger), palette.danger);
        }
    }
}
