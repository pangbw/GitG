use std::path::Path;

use cpui::{Color, IconName, Rect, Style, Theme, Ui};

use crate::app::{
    BulkAction, GitGApp, ListSection, Row, RowKey, RowKind, Toast, ViewState, commit_button_state,
    commit_status_text, flatten_rows, section_bulk_action, select_change_object, try_submit_commit,
};
use crate::git::types::{DiffArea, EntryKind, FileStat, Snapshot};
use crate::git::worker::RepoHandle;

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
            // 禁用态下这行状态就是提交按钮的对照物。#A1A1AA（theme.muted_foreground）
            // 对深背景只有 3.07:1，小字号 AA 门槛 4.5:1。设计师实测 #D4D4D4 到 5.30:1，
            // 留足余量（#C4C4C4 只有 4.50 骑线，子像素抗锯齿会拉下去）。
            // 底色 #2D518D 不动，保住与主色 #3B82F6 的层级关系。
            let status_color = cpui::Color::hex(0xd4d4d4);
            ui.text(status)
                .text_sm()
                .text_color(status_color)
                .truncate()
                .w_fill();

            let clicked = ui
                .button("提交")
                .primary()
                .w_fill()
                .disabled(!enabled)
                .clicked();
            if clicked
                && enabled
                && let Some(snapshot) = snapshot
            {
                let _ = try_submit_commit(view, snapshot, handle);
            }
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
                                let add_color = if stat.additions > 0 {
                                    theme.success
                                } else {
                                    theme.muted_foreground
                                };
                                let del_color = if stat.deletions > 0 {
                                    theme.danger
                                } else {
                                    theme.muted_foreground
                                };
                                ui.text(format!("+{}", stat.additions))
                                    .text_sm()
                                    .text_color(add_color);
                                ui.text(format!("−{}", stat.deletions))
                                    .text_sm()
                                    .text_color(del_color);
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
    match &row.kind {
        RowKind::Conflict => theme.danger,
        RowKind::Change(EntryKind::New) => theme.success,
        RowKind::Change(EntryKind::Modified) => theme.warning,
        RowKind::Change(EntryKind::Deleted) => theme.danger,
        RowKind::Change(EntryKind::Renamed) => theme.accent,
        RowKind::Change(EntryKind::Typechange) => theme.warning,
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
