use super::*;

/// WCAG 2.x 相对亮度对比度。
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

/// 禁用态按钮底色必须还是旧版量到的 #2D518D（验收断言 3 认这个色），
/// 文字色必须是 #D4D4D4（gtask_fb370a6d33 的修法）。
#[test]
fn disabled_commit_button_colors_are_the_measured_pair() {
    let (bg, fg) = disabled_commit_button_colors(&Theme::dark());
    assert_eq!(hex8(bg), 0x2D518D);
    assert_eq!(hex8(fg), 0xD4D4D4);
}

/// I：亮色禁用按钮文字色改 theme.foreground 后，两主题各自的
/// (底, 字) 对比度都 >= 4.5，且暗色返回值仍是验收过的
/// (#2D518D, #D4D4D4)；亮色底是 accent 50% 叠 surface = #92B1F5，
/// 字是 #18181B，设计师复算 8.29:1。
#[test]
fn disabled_button_pair_passes_aa_in_both_themes() {
    let (light, dark) = crate::app::tuned_themes();
    // 暗色：验收过的两色一个都不能动。
    let (dark_bg, dark_fg) = disabled_commit_button_colors(&dark);
    assert_eq!(hex8(dark_bg), 0x2D518D);
    assert_eq!(hex8(dark_fg), 0xD4D4D4);
    let dark_ratio = contrast(dark_bg, dark_fg);
    assert!(dark_ratio >= 4.5, "暗色禁用按钮 {dark_ratio:.2}:1 < 4.5:1");
    // 亮色：底 #92B1F5、字 #18181B。
    let (light_bg, light_fg) = disabled_commit_button_colors(&light);
    assert_eq!(hex8(light_bg), 0x92B1F5);
    assert_eq!(hex8(light_fg), 0x18181B);
    let light_ratio = contrast(light_bg, light_fg);
    assert!(light_ratio >= 4.5, "亮色禁用按钮 {light_ratio:.2}:1 < 4.5:1");
    assert!(
        (light_ratio - 8.29).abs() < 0.02,
        "设计师复算 8.29:1，实得 {light_ratio:.2}:1"
    );
    // 旧修法在亮色下确实不过（口径钉死，防止回退没人发现）。
    let old_ratio = contrast(light_bg, Color::hex(0xd4d4d4));
    assert!(old_ratio < 4.5, "旧 #D4D4D4 在亮色底上应当不过 AA，实得 {old_ratio:.2}:1");
}

/// 验收判据：禁用态文字对底色 >= 4.5:1（小字号 AA）。
#[test]
fn disabled_commit_button_text_passes_aa() {
    let (bg, fg) = disabled_commit_button_colors(&Theme::dark());
    let ratio = contrast(bg, fg);
    assert!(ratio >= 4.5, "contrast {ratio:.2}:1 below AA 4.5:1");
    assert!(ratio > 5.0, "designer measured 5.30:1, got {ratio:.2}:1");
}

/// 统一主题入口之后，禁用提交按钮的两色不许变：底色仍是验收过的
/// `#2D518D`（`disabled_opacity` 保持 CPUI 默认 0.5），文字仍是 `#D4D4D4`。
/// 若有人把 0.7 提亮档放回来，这里会先红（底色变 #3364B7、对比掉到 3.88）。
#[test]
fn tuned_dark_keeps_the_measured_disabled_button_pair() {
    let (_, dark) = crate::app::tuned_themes();
    let (bg, fg) = disabled_commit_button_colors(&dark);
    assert_eq!(hex8(bg), 0x2D518D);
    assert_eq!(hex8(fg), 0xD4D4D4);
    assert_eq!(dark.disabled_opacity, 0.5);
}

/// 侧栏行的四张底（gtask_4658822919）：与 `render_row` 同一套 mix。
/// 注意选中态不是 0.16/0.22 两档 —— `render_row` 里选中是 `selected_bg`
/// （0.16），选中 + hover 才是 0.22；这里按设计稿口径直接量四张目标底。
fn sidebar_backgrounds(theme: &Theme) -> [Color; 4] {
    let base = theme.surface;
    [
        base,
        base.mix(theme.foreground, 0.05),
        base.mix(theme.accent, 0.16),
        base.mix(theme.accent, 0.22),
    ]
}

/// 两主题 × 四张底：muted_foreground 全部 >= 5.3:1（设计师目标），
/// 且暗色 muted 对 surface <= 9:1（保留主次层级）。
#[test]
fn muted_foreground_beats_5_3_on_every_sidebar_background() {
    let (light, dark) = crate::app::tuned_themes();
    // 先把设计师给的四个基准数复算一遍（口径校正）：
    // 3.07:1 是 #A1A1AA 对旧禁用按钮底 #2D518D 的比值，不是对侧栏底；
    // #A1A1AA 对暗色侧栏底 #1F1F23 实为 6.41:1，本来就过 AA。
    assert!(
        (contrast(Color::hex(0xA1A1AA), Color::hex(0x2D518D)) - 3.07).abs() < 0.02,
        "3.07:1 口径复核失败"
    );
    assert!(
        (contrast(Color::hex(0xA1A1AA), Color::hex(0x1F1F23)) - 6.41).abs() < 0.02,
        "6.41:1 口径复核失败"
    );
    // 目标值本身：亮 #56565E、暗 #B4B4BD。
    assert_eq!(hex8(light.muted_foreground), 0x56565E);
    assert_eq!(hex8(dark.muted_foreground), 0xB4B4BD);
    for (name, theme) in [("light", light), ("dark", dark)] {
        for (index, bg) in sidebar_backgrounds(&theme).into_iter().enumerate() {
            let ratio = contrast(theme.muted_foreground, bg);
            assert!(
                ratio >= 5.3,
                "{name} 底#{index}（#{:06X}）对比度 {ratio:.2}:1 < 5.3:1",
                hex8(bg)
            );
        }
    }
    let dark_ratio = contrast(dark.muted_foreground, dark.surface);
    assert!(
        dark_ratio <= 9.0,
        "暗色 muted 对 surface {dark_ratio:.2}:1 > 9:1，主次层级没了"
    );
}

/// 暗色主题下除了 muted_foreground 一个 token，其它颜色一个都不许动。
#[test]
fn tuning_touches_only_muted_foreground() {
    let (light, dark) = crate::app::tuned_themes();
    for (name, tuned, original) in [
        ("light", light, Theme::light()),
        ("dark", dark, Theme::dark()),
    ] {
        assert_eq!(tuned.background, original.background, "{name}");
        assert_eq!(tuned.foreground, original.foreground, "{name}");
        assert_eq!(tuned.surface, original.surface, "{name}");
        assert_eq!(tuned.muted, original.muted, "{name}");
        assert!(tuned.muted_foreground != original.muted_foreground, "{name}");
        assert_eq!(tuned.border, original.border, "{name}");
        assert_eq!(tuned.border_strong, original.border_strong, "{name}");
        assert_eq!(tuned.accent, original.accent, "{name}");
        assert_eq!(tuned.accent_hover, original.accent_hover, "{name}");
        assert_eq!(tuned.accent_active, original.accent_active, "{name}");
        assert_eq!(tuned.accent_foreground, original.accent_foreground, "{name}");
        assert_eq!(tuned.switch_thumb_off, original.switch_thumb_off, "{name}");
        assert_eq!(tuned.secondary, original.secondary, "{name}");
        assert_eq!(tuned.secondary_foreground, original.secondary_foreground, "{name}");
        assert_eq!(tuned.danger, original.danger, "{name}");
        assert_eq!(tuned.danger_hover, original.danger_hover, "{name}");
        assert_eq!(tuned.danger_active, original.danger_active, "{name}");
        assert_eq!(tuned.danger_foreground, original.danger_foreground, "{name}");
        assert_eq!(tuned.success, original.success, "{name}");
        assert_eq!(tuned.success_foreground, original.success_foreground, "{name}");
        assert_eq!(tuned.warning, original.warning, "{name}");
        assert_eq!(tuned.warning_foreground, original.warning_foreground, "{name}");
        assert_eq!(tuned.ring, original.ring, "{name}");
        assert_eq!(tuned.shadow, original.shadow, "{name}");
        assert_eq!(tuned.scrim, original.scrim, "{name}");
        assert_eq!(tuned.tooltip, original.tooltip, "{name}");
        assert_eq!(tuned.tooltip_foreground, original.tooltip_foreground, "{name}");
        assert_eq!(tuned.selection, original.selection, "{name}");
        assert_eq!(tuned.font_size, original.font_size, "{name}");
        assert_eq!(tuned.font_size_sm, original.font_size_sm, "{name}");
        assert_eq!(tuned.font_size_heading, original.font_size_heading, "{name}");
        assert_eq!(tuned.font_size_title, original.font_size_title, "{name}");
        assert_eq!(tuned.text_scale, original.text_scale, "{name}");
        assert_eq!(tuned.radius_sm, original.radius_sm, "{name}");
        assert_eq!(tuned.radius, original.radius, "{name}");
        assert_eq!(tuned.radius_lg, original.radius_lg, "{name}");
        assert_eq!(tuned.control_height_sm, original.control_height_sm, "{name}");
        assert_eq!(tuned.control_height, original.control_height, "{name}");
        assert_eq!(tuned.control_height_lg, original.control_height_lg, "{name}");
        assert_eq!(tuned.row_height, original.row_height, "{name}");
        assert_eq!(tuned.spacing, original.spacing, "{name}");
        assert_eq!(tuned.motion, original.motion, "{name}");
        assert_eq!(tuned.disabled_opacity, original.disabled_opacity, "{name}");
    }
}

/// 提交状态行文字色按主题取：暗色保持验收值 #D4D4D4（对 #1F1F23 5.30:1）；
/// 亮色走 muted_foreground（#56565E，对四张侧栏底 ≥5.3:1）。
/// 回归钉：原先两主题都写死 #D4D4D4，对晴昼白底只有 1.48:1，近乎隐形。
#[test]
fn commit_status_color_is_theme_aware_and_passes_aa() {
    let (light, dark) = crate::app::tuned_themes();
    assert_eq!(hex8(commit_status_color(&dark)), 0xD4D4D4);
    assert_eq!(hex8(commit_status_color(&light)), 0x56565E);
    for (name, theme) in [("light", light), ("dark", dark)] {
        for (index, bg) in sidebar_backgrounds(&theme).into_iter().enumerate() {
            let ratio = contrast(commit_status_color(&theme), bg);
            assert!(
                ratio >= 4.5,
                "{name} 底#{index}（#{:06X}）对比度 {ratio:.2}:1 < 4.5:1",
                hex8(bg)
            );
        }
    }
    // 反例记录：写死的 #D4D4D4 对亮色 surface 本来就不过 AA。
    assert!(contrast(Color::hex(0xd4d4d4), light.surface) < 2.0);
}
