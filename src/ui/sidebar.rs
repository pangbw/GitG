use std::path::Path;

use cpui::{Color, IconName, Rect, Style, Theme, Ui};

use crate::app::{
    BulkAction, GitGApp, ListSection, Row, RowKey, RowKind, Toast, ViewState, commit_button_state,
    commit_status_text, flatten_rows, section_bulk_action, select_change_object, try_submit_commit,
};
use crate::git::types::{DiffArea, EntryKind, FileStat, Snapshot};
use crate::git::worker::RepoHandle;

use super::row_style::{RowPalette, render_stats_pair};

enum RowAction {
    Stage(std::path::PathBuf),
    Unstage(std::path::PathBuf),
    Open(std::path::PathBuf),
}

/// 左侧变更侧边栏：冲突、已暂存和未暂存分区。
pub fn render(ui: &mut Ui<'_>, app: &mut GitGApp) {
    let theme = ui.theme();
    let GitGApp {
        repos,
        active,
        view,
        ..
    } = app;
    let Some(session) = repos.get(*active) else {
        view.commit_input_focused = false;
        ui.column()
            .w(280)
            .h_fill()
            .bg(theme.surface)
            .children(|ui| {
                ui.row().w_fill().px(12).py(8).children(|ui| {
                    ui.text("改动").text_sm().font_semibold().muted();
                });
                ui.column()
                    .fill()
                    .items_center()
                    .justify_center()
                    .children(|ui| {
                        ui.text("未打开仓库").text_sm().muted();
                    });
            });
        return;
    };

    let snapshot = session.snapshot.clone();
    let file_stats = session.file_stats.clone();
    let rows = snapshot.as_ref().map(flatten_rows).unwrap_or_default();
    let snapshot_loaded = snapshot.is_some();
    let worker_dead = session.worker_dead;
    let handle = session.handle.clone();
    let repo_root = session.path.clone();

    let mut hovered_key: Option<RowKey> = None;

    ui.column()
        .w(280)
        .h_fill()
        .bg(theme.surface)
        .children(|ui| {
            ui.row()
                .w_fill()
                .px(12)
                .py(8)
                .items_center()
                .children(|ui| {
                    ui.text("改动").text_sm().font_semibold().muted();
                });

            ui.scroll().fill().children(|ui| {
                if worker_dead {
                    ui.column()
                        .fill()
                        .items_center()
                        .justify_center()
                        .children(|ui| {
                            ui.text("仓库连接已断开").text_color(theme.danger);
                        });
                    return;
                }
                if !snapshot_loaded {
                    ui.column()
                        .fill()
                        .items_center()
                        .justify_center()
                        .children(|ui| {
                            ui.text("正在读取仓库…").text_sm().muted();
                        });
                    return;
                }
                if rows.is_empty() {
                    ui.column()
                        .fill()
                        .items_center()
                        .justify_center()
                        .children(|ui| {
                            ui.text("工作区干净").text_sm().muted();
                        });
                    return;
                }

                for section in [
                    ListSection::Conflict,
                    ListSection::Staged,
                    ListSection::Unstaged,
                ] {
                    let section_rows: Vec<&Row> =
                        rows.iter().filter(|row| row.section == section).collect();
                    if section_rows.is_empty() {
                        continue;
                    }
                    let title = section_title(section);
                    let count = section_rows.len();
                    let bulk = section_bulk_action(section, count);
                    ui.row()
                        .w_fill()
                        .px(12)
                        .pt(10)
                        .pb(4)
                        .items_center()
                        .justify_between()
                        .children(|ui| {
                            ui.text(format!("{title} {count}"))
                                .text_sm()
                                .font_semibold()
                                .muted();
                            if let Some(action) = bulk
                                && ui.button(action.label()).small().ghost().clicked()
                            {
                                match action {
                                    BulkAction::StageAll => {
                                        handle.stage_all();
                                    }
                                    BulkAction::UnstageAll => {
                                        handle.unstage_all();
                                    }
                                }
                            }
                        });
                    for row in section_rows {
                        render_row(
                            ui,
                            view,
                            row,
                            &handle,
                            &repo_root,
                            &file_stats,
                            &mut hovered_key,
                        );
                    }
                }
            });

            render_commit_area(ui, view, snapshot.as_ref(), &handle, worker_dead);
        });

    if view.hover != hovered_key {
        view.hover = hovered_key;
        ui.request_repaint();
    }
}

fn render_commit_area(
    ui: &mut Ui<'_>,
    view: &mut ViewState,
    snapshot: Option<&Snapshot>,
    handle: &RepoHandle,
    worker_dead: bool,
) {
    let theme = ui.theme();
    ui.separator();
    ui.column()
        .w_fill()
        .p(10)
        .gap(8)
        .bg(theme.surface)
        .children(|ui| {
            let response = ui
                .textarea(&mut view.commit_message)
                .placeholder("提交信息（首行主题，空行后正文）")
                .multiline(4)
                .w_fill()
                .response();
            view.commit_input_focused = response.focused();

            let (status, enabled) = match snapshot {
                Some(snapshot) if !worker_dead => {
                    let state = commit_button_state(snapshot, &view.commit_message);
                    let status = commit_status_text(snapshot, &view.commit_message);
                    (status, state.is_ok())
                }
                Some(_) => ("仓库连接已断开".to_string(), false),
                None if worker_dead => ("仓库连接已断开".to_string(), false),
                None => ("正在读取仓库…".to_string(), false),
            };
            // gtask_fb370a6d33 也修这行：muted（#A1A1AA）对 #1F1F23 只有 3.07:1，AA 要 4.5。
            // 直写 #D4D4D4 = 5.30:1，留 18% 余量（#C4C4C4 4.50 骑线，子像素抗锯齿会拉下线）。
            ui.text(status)
                .text_sm()
                .text_color(Color::hex(0xd4d4d4))
                .truncate()
                .w_fill();

            // gtask_fb370a6d33 两处一起修：① 按钮上的「提交」二字（旧版是 #162846 压在
            // #2D518D 上，约 1.5:1）改自绘直写 #D4D4D4（见下）；② 上面这行状态提示
            // （旧版量到的 #A1A1AA，对面板面 3.07:1，AA 不过）同改 #D4D4D4。
            let clicked = if enabled {
                ui.button("提交").primary().w_fill().clicked()
            } else {
                disabled_commit_button(ui, &theme);
                false
            };
            if clicked
                && enabled
                && let Some(snapshot) = snapshot
            {
                let _ = try_submit_commit(view, snapshot, handle);
            }
        });
}

/// 禁用态提交按钮的两色：(底色, 文字色)。
///
/// 底色 = 主色按 `theme.disabled_opacity` 叠在面板面上 —— 暗色主题下就是
/// `#3B82F6` 50% 叠 `#1F1F23` = **#2D518D**，与旧版 `.disabled(true)` 渲染出来的
/// 底色逐位一致（验收断言 3 认的就是这个色）。从主题算出来是为了浅色主题也跟着对。
///
/// 文字色按主题取（I：原先两主题都写死 `#D4D4D4`）：
/// - 暗色：`#D4D4D4`（gtask_fb370a6d33），对 `#2D518D` 是 **5.30:1**，AA 门槛
///   4.5:1 之上留了 18% 余量；`#C4C4C4` 只有 4.50 骑线，子像素抗锯齿会把边缘拉下线。
/// - 亮色：底是 `#2563EB` 50% 叠 `#FFFFFF` = **#92B1F5**，`#D4D4D4` 对它只有
///   2.14:1；改用 `theme.foreground`（#18181B），对 `#92B1F5` 是 **8.29:1**。
pub fn disabled_commit_button_colors(theme: &Theme) -> (Color, Color) {
    let bg = theme.accent.mix(theme.surface, 1.0 - theme.disabled_opacity);
    let fg = if theme.is_dark() {
        Color::hex(0xd4d4d4)
    } else {
        theme.foreground
    };
    (bg, fg)
}

/// 禁用态提交按钮：CPUI 的 `.disabled(true)` 把底 + 字整行按 `disabled_opacity`
/// 压暗，按钮又没有单独的文字色旋钮（`accent_foreground` 是主题级字段，动它会连带
/// 启用态），所以禁用态照按钮同一套尺寸（高 `control_height`、圆角 `radius`、全宽居中、
/// 字号 `font_size`）自己画一层，文字色按主题取（见 `disabled_commit_button_colors`）。
fn disabled_commit_button(ui: &mut Ui<'_>, theme: &Theme) {
    let (bg, fg) = disabled_commit_button_colors(theme);
    ui.container(
        Style::row()
            .w_fill()
            .h(theme.control_height)
            .rounded(theme.radius)
            .bg(bg)
            .center(),
    )
    .children(|ui| {
        ui.text("提交").text_color(fg);
    });
}

fn section_title(section: ListSection) -> &'static str {
    match section {
        ListSection::Conflict => "冲突",
        ListSection::Staged => "已暂存",
        ListSection::Unstaged => "未暂存",
    }
}

fn render_row(
    ui: &mut Ui<'_>,
    view: &mut ViewState,
    row: &Row,
    handle: &RepoHandle,
    repo_root: &Path,
    file_stats: &[FileStat],
    hovered_key: &mut Option<RowKey>,
) {
    let theme = ui.theme();
    let key = row.key();
    let is_selected = view.selected.as_ref() == Some(&key);
    let is_focused = view.focus.as_ref() == Some(&key);
    let is_hovered = view.hover.as_ref() == Some(&key);

    let base = theme.surface;
    let hover_bg = base.mix(theme.foreground, 0.05);
    let selected_bg = base.mix(theme.accent, 0.16);
    let bg = if is_selected {
        if is_hovered {
            base.mix(theme.accent, 0.22)
        } else {
            selected_bg
        }
    } else if is_hovered {
        hover_bg
    } else {
        base
    };
    let strip = if is_selected { theme.accent } else { bg };

    let mut style = Style::row().w_fill().h(26).items_center().bg(bg);
    if is_focused {
        style = style.border(1, theme.accent);
    }

    let mut action: Option<RowAction> = None;

    let (_, response) = ui.container(style).children_with_response(|ui| {
        ui.container(Style::default().w(2).h_fill().bg(strip));
        ui.row()
            .fill()
            .pl(6)
            .pr(8)
            .gap(6)
            .items_center()
            .children(|ui| {
                match row.section {
                    ListSection::Conflict => {
                        ui.container(Style::default().w(14).h(14)).children(|_| {});
                    }
                    ListSection::Staged | ListSection::Unstaged => {
                        let checked = row.section == ListSection::Staged;
                        let checkbox = ui.canvas(14.0, 14.0).rounded(3.0).paint(|p| {
                            let rect = Rect::new(0.0, 0.0, 14.0, 14.0);
                            if checked {
                                p.rounded(rect, 3.0, theme.accent);
                                p.icon(
                                    IconName::Check,
                                    Rect::new(2.0, 2.0, 10.0, 10.0),
                                    theme.accent_foreground,
                                );
                            } else {
                                p.rounded(rect, 3.0, theme.border_strong);
                                p.rounded(Rect::new(1.0, 1.0, 12.0, 12.0), 2.5, bg);
                            }
                        });
                        if checkbox.clicked() {
                            action = Some(if checked {
                                RowAction::Unstage(row.path.clone())
                            } else {
                                RowAction::Stage(row.path.clone())
                            });
                        }
                    }
                }

                ui.icon(file_icon(row))
                    .size(14)
                    .text_color(theme.muted_foreground);

                if let RowKind::Change(EntryKind::Renamed) = &row.kind {
                    let name = row
                        .path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| row.path.to_string_lossy().into_owned());
                    let old = row
                        .old_path
                        .as_ref()
                        .map(|path| path.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    ui.text(name).font_medium().truncate().w_fill();
                    if !old.is_empty() {
                        ui.text(format!("← {old}"))
                            .text_sm()
                            .muted()
                            .truncate()
                            .w(72.0);
                    }
                } else {
                    let name = row
                        .path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| row.path.to_string_lossy().into_owned());
                    let dir = row
                        .path
                        .parent()
                        .filter(|parent| !parent.as_os_str().is_empty())
                        .map(|parent| format!("{}/", parent.to_string_lossy()));
                    ui.text(name).font_medium().truncate().w_fill();
                    if let Some(dir) = dir {
                        ui.text(dir).text_sm().muted().truncate().w(64.0);
                    }
                }

                ui.row()
                    .w(84)
                    .gap(6)
                    .justify_end()
                    .items_center()
                    .children(|ui| {
                        if is_hovered {
                            let label = match row.section {
                                ListSection::Conflict => "打开",
                                ListSection::Staged => "取消暂存",
                                ListSection::Unstaged => "暂存",
                            };
                            if ui.button(label).small().ghost().clicked() {
                                action = Some(match row.section {
                                    ListSection::Conflict => RowAction::Open(row.path.clone()),
                                    ListSection::Staged => RowAction::Unstage(row.path.clone()),
                                    ListSection::Unstaged => RowAction::Stage(row.path.clone()),
                                });
                            }
                        } else {
                            if let Some(stat) = stat_for_row(file_stats, row) {
                                // 为 0 的一项也显示，但用弱化色，避免误以为没有统计。
                                render_stats_pair(ui, &theme, stat.additions, stat.deletions);
                            }
                            ui.text(row.letter())
                                .text_sm()
                                .font_bold()
                                .text_color(status_color(row, &theme));
                        }
                    });
            });
    });

    if response.hovered() {
        *hovered_key = Some(key.clone());
    }

    if response.clicked() {
        view.selected = Some(key.clone());
        view.focus = Some(key.clone());
        view.current_object = Some(select_change_object(row.section, &row.path));
    }

    if let Some(action) = action {
        view.selected = Some(key.clone());
        view.focus = Some(key.clone());
        view.current_object = Some(select_change_object(row.section, &row.path));
        match action {
            RowAction::Stage(path) => {
                handle.stage(path);
            }
            RowAction::Unstage(path) => {
                handle.unstage(path);
            }
            RowAction::Open(path) => {
                let full_path = repo_root.join(&path);
                if let Err(message) = open_in_system(&full_path) {
                    view.toast = Some(Toast::error(message));
                }
            }
        }
    }
}

fn stat_for_row<'a>(stats: &'a [FileStat], row: &Row) -> Option<&'a FileStat> {
    let area = match row.section {
        ListSection::Staged => DiffArea::Staged,
        ListSection::Unstaged => DiffArea::Unstaged,
        ListSection::Conflict => return None,
    };
    stats
        .iter()
        .find(|stat| stat.area == area && stat.path == row.path)
}

fn file_icon(row: &Row) -> IconName {
    match &row.kind {
        RowKind::Conflict => IconName::Alert,
        RowKind::Change(EntryKind::Deleted) => IconName::File,
        _ => IconName::FileText,
    }
}

fn status_color(row: &Row, theme: &Theme) -> Color {
    let palette = RowPalette::for_theme(theme);
    match &row.kind {
        RowKind::Conflict => palette.danger,
        RowKind::Change(kind) => super::row_style::status_color(kind, theme),
    }
}

fn open_in_system(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    const OPENER: &str = "open";
    #[cfg(target_os = "windows")]
    const OPENER: &str = "explorer";
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    const OPENER: &str = "xdg-open";

    std::process::Command::new(OPENER)
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("无法打开文件 {}：{err}", path.display()))
}


#[cfg(test)]
mod tests {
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
            assert_eq!(tuned.muted_foreground != original.muted_foreground, true, "{name}");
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
}
