mod app;
mod demo;
mod fonts;
mod git;
mod recent;
mod ui;

use cpui::{Appearance, Options, Theme};

/// 禁用态不透明度。CPUI 默认 0.5，在暗色主题下把主色按钮的文字压到
/// 与底色几乎同亮度（设计师量到 `#2d518d` 配暗蓝灰文字）。禁用态本身保持置灰，
/// 只把这一档提亮，让「不可点」仍然读得出来。
pub const DISABLED_OPACITY: f32 = 0.9;

/// 把主题的禁用态不透明度提到 `DISABLED_OPACITY`。
///
/// 这是 CPUI 暴露出来的唯一旋钮：按钮 builder 没有 `opacity()`/`style()`，
/// 禁用变暗整体由 `Theme::disabled_opacity` 驱动。
pub fn tune_theme(mut theme: cpui::Theme) -> cpui::Theme {
    theme.disabled_opacity = DISABLED_OPACITY;
    theme
}

fn main() -> Result<(), cpui::Error> {
    let options = Options::new("GitG")
        .size(1100, 720)
        .min_size(900, 600)
        .centered()
        .themes(tune_theme(Theme::light()), tune_theme(Theme::dark()))
        .appearance(Appearance::Dark)
        .fonts(fonts::font_set());

    cpui::run(options, app::GitGApp::from_args())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 禁用态提亮一档：必须高于 CPUI 默认值，且不超过 1.0。
    #[test]
    fn disabled_opacity_is_one_notch_brighter_than_cpui_default() {
        let cpui_default = Theme::dark().disabled_opacity;
        assert!(
            DISABLED_OPACITY > cpui_default,
            "{} 必须高于 CPUI 默认 {cpui_default}",
            DISABLED_OPACITY
        );
        assert!(DISABLED_OPACITY <= 1.0);
        assert_eq!(cpui_default, 0.5);
    }

    #[test]
    fn tune_theme_applies_to_both_light_and_dark() {
        for theme in [Theme::light(), Theme::dark()] {
            let tuned = tune_theme(theme);
            assert_eq!(tuned.disabled_opacity, DISABLED_OPACITY);
        }
    }
}
