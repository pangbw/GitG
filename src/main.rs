mod app;
mod demo;
mod fonts;
mod git;
mod recent;
mod ui;

use cpui::{Appearance, Options, Theme};

/// 把 GitG 定制过的两个主题（亮、暗）装进启动选项。
///
/// 定制只有一个 token：`muted_foreground`（侧栏次要文字对比度，
/// gtask_4658822919），底座在 `app::tuned_themes`。此前这里还有一条
/// `DISABLED_OPACITY = 0.7` 的提亮档，但 `apply_theme` 首帧
/// `set_themes(Theme::light(), Theme::dark())` 会把它重置回 CPUI 默认，
/// 从未生效（A/B 之谜同因）；现在两处共用 `tuned_themes()`，
/// `disabled_opacity` 统一钉在 CPUI 默认 0.5 —— 禁用提交按钮已改自绘，
/// `#2D518D` 底色对 `#D4D4D4` 文字 5.30:1 的验收就是按 0.5 量的。
pub fn startup_options() -> Options {
    let (light, dark) = app::tuned_themes();
    Options::new("GitG")
        .size(1100, 720)
        .min_size(900, 600)
        .centered()
        .themes(light, dark)
        .appearance(Appearance::Dark)
        .fonts(fonts::font_set())
}

fn main() -> Result<(), cpui::Error> {
    cpui::run(startup_options(), app::GitGApp::from_args())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 共享主题入口必须真的把定制值装上：两档主题的 `muted_foreground`
    /// 是设计师定的目标值，`disabled_opacity` 保持 CPUI 默认 0.5
    /// （0.7 提亮档从未生效，统一入口后也不让它生效）。
    #[test]
    fn startup_options_carry_the_tuned_shared_themes() {
        let options = startup_options();
        let (light, dark) = options.themes;
        assert_eq!(
            (light.muted_foreground.r * 255.0).round() as u32,
            0x56
        );
        assert_eq!(
            (light.muted_foreground.g * 255.0).round() as u32,
            0x56
        );
        assert_eq!(
            (light.muted_foreground.b * 255.0).round() as u32,
            0x5E
        );
        assert_eq!(
            (dark.muted_foreground.r * 255.0).round() as u32,
            0xB4
        );
        assert_eq!(
            (dark.muted_foreground.g * 255.0).round() as u32,
            0xB4
        );
        assert_eq!(
            (dark.muted_foreground.b * 255.0).round() as u32,
            0xBD
        );
        assert_eq!(light.disabled_opacity, 0.5);
        assert_eq!(dark.disabled_opacity, 0.5);
        assert_eq!(Theme::dark().disabled_opacity, 0.5);
        assert!(options.appearance == Appearance::Dark);
    }

    /// 防首帧重置回归：浅 ↔ 深切一次之后，运行时主题仍然是目标值，
    /// 不是 CPUI 默认。
    #[test]
    fn tuned_themes_survive_a_light_dark_switch() {
        let (light, dark) = app::tuned_themes();
        let mut ctx = cpui::Context::new(dark);
        let before = *ctx.theme();
        assert_eq!(before.muted_foreground, dark.muted_foreground);
        ctx.set_appearance(Appearance::Light);
        ctx.set_appearance(Appearance::Dark);
        let after = *ctx.theme();
        assert_eq!(after.muted_foreground, dark.muted_foreground);
        assert_eq!(after, before);
        // 亮色档同理。
        let mut ctx = cpui::Context::new(light);
        ctx.set_appearance(Appearance::Dark);
        ctx.set_appearance(Appearance::Light);
        assert_eq!(ctx.theme().muted_foreground, light.muted_foreground);
    }
}
