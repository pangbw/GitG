use super::*;
use cpui::Theme;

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
