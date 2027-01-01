mod app;
mod demo;
mod fonts;
mod git;
mod recent;
mod ui;

use cpui::{Appearance, Options};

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
#[path = "main/tests.rs"]
mod tests;
