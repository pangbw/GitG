use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use cpui::{Align, Color, CursorIcon, Style, Theme, Ui};

use super::diff_view;
use crate::app::{
    diff_area_for_section, diff_key_for_change, diff_key_for_commit, relative_time, CurrentObject,
    ListSection, RepoSession, ViewState,
};
use crate::git::types::{CommitFile, EntryKind, HeadState, Snapshot};

const DRAWER_GRIP_HEIGHT: f32 = 7.0;
const DRAWER_BAR_HEIGHT: f32 = 33.0;
const DRAWER_COLLAPSED_HEIGHT: f32 = 40.0;
const DRAWER_MIN_HEIGHT: f32 = 130.0;
const DRAWER_BOTTOM_RESERVE: f32 = 170.0;
const FILE_LIST_WIDTH: f32 = 246.0;

fn short_hash(hash: &str) -> String {
    hash.chars().take(7).collect()
}

fn branch_label(snapshot: Option<&Snapshot>) -> String {
    match snapshot.map(|snapshot| &snapshot.head) {
        Some(HeadState::Normal { branch, .. }) => branch.clone(),
        Some(HeadState::Detached { oid }) => format!("HEAD@{}", short_hash(oid)),
        Some(HeadState::Unborn) | None => "HEAD".to_string(),
    }
}

fn change_info(
    snapshot: Option<&Snapshot>,
    section: ListSection,
    path: &Path,
) -> (Option<EntryKind>, Option<PathBuf>, bool) {
    if section == ListSection::Conflict {
        return (None, None, true);
    }
    let Some(snapshot) = snapshot else {
        return (None, None, false);
    };
    let Some(entry) = snapshot.entries.iter().find(|entry| entry.path == path) else {
        return (None, None, false);
    };
    let change = match section {
        ListSection::Staged => entry.staged.as_ref(),
        ListSection::Unstaged => entry.unstaged.as_ref(),
        ListSection::Conflict => None,
    };
    match change {
        Some(change) => (Some(change.kind.clone()), change.old_path.clone(), false),
        None => (None, None, false),
    }
}

fn render_pill(ui: &mut Ui<'_>, text: &str, foreground: Color, background: Color, border: Color, theme: &Theme) {
    ui.container(
        Style::row()
            .items_center()
            .px(6.0)
            .py(1.0)
            .rounded(theme.radius_sm)
            .border(1.0, border)
            .bg(background),
    )
    .children(|ui| {
        ui.text(text).text_sm().font_semibold().text_color(foreground);
    });
}

pub fn render(ui: &mut Ui<'_>, session: &RepoSession, view: &mut ViewState) {
    let theme = ui.theme();
    let (_, window_height) = ui.window_size();
    let main_height = (window_height - super::bar_b::BAR_B_TOTAL_HEIGHT).max(0.0);
    let max_height = (main_height - DRAWER_BOTTOM_RESERVE).max(DRAWER_MIN_HEIGHT);
    let clamped_height = view
        .drawer_height
        .clamp(DRAWER_MIN_HEIGHT, max_height);
    view.drawer_height = clamped_height;
    let height = if view.drawer_collapsed {
        DRAWER_COLLAPSED_HEIGHT
    } else {
        clamped_height
    };

    ui.column()
        .w_fill()
        .h(height)
        .bg(theme.surface)
        .children(|ui| {
            let (_, grip) = ui
                .container(
                    Style::row()
                        .w_fill()
                        .h(DRAWER_GRIP_HEIGHT)
                        .items_center()
                        .justify_center()
                        .bg(theme.surface),
                )
                .children_with_response(|ui| {
                    ui.container(
                        Style::default()
                            .w(36.0)
                            .h(2.0)
                            .rounded(1.0)
                            .bg(theme.border_strong),
                    )
                    .children(|_| {});
                });
            if grip.hovered() {
                ui.set_cursor(CursorIcon::ResizeVertical);
            }
            if grip.double_clicked() {
                view.drawer_collapsed = !view.drawer_collapsed;
            } else if grip.pressed() && !view.drawer_collapsed
                && let Some((_, pointer_y)) = ui.pointer() {
                    view.drawer_height =
                        (window_height - pointer_y).clamp(DRAWER_MIN_HEIGHT, max_height);
                }

            let now_secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_secs() as i64)
                .unwrap_or(0);
            render_detail_bar(ui, session, view, now_secs);

            if !view.drawer_collapsed {
                ui.separator();
                let body_height = (height - DRAWER_COLLAPSED_HEIGHT - 1.0).max(0.0);
                if body_height > 0.0 {
                    render_body(ui, session, view, body_height);
                }
            }
        });
}

fn render_detail_bar(
    ui: &mut Ui<'_>,
    session: &RepoSession,
    view: &mut ViewState,
    now_secs: i64,
) {
    let theme = ui.theme();
    ui.row()
        .w_fill()
        .h(DRAWER_BAR_HEIGHT)
        .px(10.0)
        .gap(6.0)
        .items_center()
        .overflow_hidden()
        .bg(theme.surface)
        .children(|ui| {
            let toggle = if view.drawer_collapsed { "⌃" } else { "⌄" };
            if ui.button(toggle).small().ghost().clicked() {
                view.drawer_collapsed = !view.drawer_collapsed;
            }

            match view.current_object.clone() {
                Some(CurrentObject::Commit { oid }) => {
                    render_pill(
                        ui,
                        &short_hash(&oid),
                        theme.accent_foreground,
                        theme.accent,
                        theme.accent,
                        &theme,
                    );
                    let detail = session
                        .detail
                        .as_ref()
                        .filter(|_| session.detail_oid.as_deref() == Some(oid.as_str()));
                    if let Some(detail) = detail {
                        ui.text(&detail.subject)
                            .font_medium()
                            .truncate()
                            .w_fill();
                        ui.text(&detail.author)
                            .text_sm()
                            .muted()
                            .truncate()
                            .w(80.0)
                            .text_align(Align::End);
                        ui.text(relative_time(now_secs, detail.time))
                            .text_sm()
                            .muted()
                            .w(76.0)
                            .text_align(Align::End);
                        let parents = if detail.parents.is_empty() {
                            "（根提交）".to_string()
                        } else {
                            let names: Vec<String> = detail
                                .parents
                                .iter()
                                .map(|parent| short_hash(parent))
                                .collect();
                            format!("父 {}", names.join(" + "))
                        };
                        ui.text(parents)
                            .text_sm()
                            .muted()
                            .truncate()
                            .w(130.0)
                            .text_align(Align::End);
                        ui.text(format!("+{}", detail.additions))
                            .text_sm()
                            .text_color(theme.success);
                        ui.text(format!("−{}", detail.deletions))
                            .text_sm()
                            .text_color(theme.danger);
                    } else {
                        ui.text("加载中…").text_sm().muted().w_fill();
                    }
                }
                Some(CurrentObject::Change { section, path }) => {
                    let (label, color) = match section {
                        ListSection::Staged => ("已暂存", theme.accent),
                        ListSection::Unstaged => ("未暂存", theme.warning),
                        ListSection::Conflict => ("冲突 · 待解决", theme.danger),
                    };
                    render_pill(ui, label, color, color.alpha(0.14), color, &theme);
                    let (_kind, old_path, is_conflict) =
                        change_info(session.snapshot.as_ref(), section, &path);
                    let display_path = match &old_path {
                        Some(old) => format!("{} → {}", old.display(), path.display()),
                        None => path.to_string_lossy().into_owned(),
                    };
                    ui.text(display_path).truncate().w_fill();

                    let expected_key = diff_key_for_change(section, &path);
                    let diff = if session.drawer_diff_key.as_ref() == Some(&expected_key) {
                        session.drawer_diff.as_ref()
                    } else {
                        None
                    };
                    match diff {
                        Some(diff) if is_conflict || section == ListSection::Conflict => {
                            ui.text(format!("{} 处冲突", diff_view::conflict_count(diff)))
                                .text_sm()
                                .text_color(theme.warning);
                        }
                        Some(diff) if diff.binary => {
                            ui.text("二进制").text_sm().muted();
                        }
                        Some(diff) if diff.hunks.is_empty() && old_path.is_some() => {
                            ui.text("无内容改动").text_sm().muted();
                        }
                        Some(diff) => {
                            ui.text(format!("+{}", diff.additions))
                                .text_sm()
                                .text_color(theme.success);
                            ui.text(format!("−{}", diff.deletions))
                                .text_sm()
                                .text_color(theme.danger);
                        }
                        None => {
                            ui.text("加载中…").text_sm().muted();
                        }
                    }
                    let description = format!(
                        "工作树 {} 的未提交改动（未进入提交图）",
                        branch_label(session.snapshot.as_ref())
                    );
                    ui.text(description)
                        .text_sm()
                        .muted()
                        .truncate()
                        .w(230.0)
                        .text_align(Align::End);
                }
                None => {
                    let message = if session.snapshot.is_some() {
                        "未选择对象"
                    } else {
                        "加载中…"
                    };
                    ui.text(message).text_sm().muted();
                }
            }
        });
}

fn render_body(ui: &mut Ui<'_>, session: &RepoSession, view: &mut ViewState, height: f32) {
    let theme = ui.theme();
    match view.current_object.clone() {
        Some(CurrentObject::Commit { oid }) => {
            let detail = session
                .detail
                .as_ref()
                .filter(|_| session.detail_oid.as_deref() == Some(oid.as_str()));
            let selected_path = view.commit_file.clone();
            ui.row()
                .w_fill()
                .h(height)
                .bg(theme.background)
                .children(|ui| {
                    ui.scroll()
                        .w(FILE_LIST_WIDTH)
                        .h(height)
                        .bg(theme.surface)
                        .children(|ui| {
                            if let Some(detail) = detail {
                                for file in &detail.files {
                                    let is_selected =
                                        selected_path.as_ref() == Some(&file.path);
                                    if render_commit_file_row(ui, file, is_selected, &theme) {
                                        view.commit_file = Some(file.path.clone());
                                    }
                                }
                            } else {
                                ui.column()
                                    .w_fill()
                                    .p(10.0)
                                    .children(|ui| {
                                        ui.text("加载中…").text_sm().muted();
                                    });
                            }
                        });
                    ui.vertical_separator();
                    ui.column()
                        .w_fill()
                        .h_fill()
                        .children(|ui| {
                            let Some(detail) = detail else {
                                ui.column()
                                    .fill()
                                    .items_center()
                                    .justify_center()
                                    .children(|ui| {
                                        ui.text("加载中…").text_sm().muted();
                                    });
                                return;
                            };
                            let Some(path) = selected_path.as_ref() else {
                                ui.column()
                                    .fill()
                                    .items_center()
                                    .justify_center()
                                    .children(|ui| {
                                        ui.text("该提交没有文件改动").text_sm().muted();
                                    });
                                return;
                            };
                            let file = detail.files.iter().find(|file| file.path == *path);
                            let key = diff_key_for_commit(&oid, path);
                            let diff = if session.drawer_diff_key.as_ref() == Some(&key) {
                                session.drawer_diff.as_ref()
                            } else {
                                None
                            };
                            diff_view::render(
                                ui,
                                path,
                                file.and_then(|file| file.old_path.as_deref()),
                                file.map(|file| &file.kind),
                                false,
                                None,
                                diff,
                                &mut view.diff_mode,
                            );
                        });
                });
        }
        Some(CurrentObject::Change { section, path }) => {
            let (kind, old_path, is_conflict) =
                change_info(session.snapshot.as_ref(), section, &path);
            let expected_key = diff_key_for_change(section, &path);
            let diff = if session.drawer_diff_key.as_ref() == Some(&expected_key) {
                session.drawer_diff.as_ref()
            } else {
                None
            };
            ui.column()
                .w_fill()
                .h(height)
                .bg(theme.background)
                .children(|ui| {
                    diff_view::render(
                        ui,
                        &path,
                        old_path.as_deref(),
                        kind.as_ref(),
                        is_conflict,
                        Some(diff_area_for_section(section)),
                        diff,
                        &mut view.diff_mode,
                    );
                });
        }
        None => {
            ui.column()
                .w_fill()
                .h(height)
                .items_center()
                .justify_center()
                .children(|ui| {
                    ui.text("在提交图点一行，或在左栏选中一个文件查看详情")
                        .text_sm()
                        .muted();
                });
        }
    }
}

fn render_commit_file_row(
    ui: &mut Ui<'_>,
    file: &CommitFile,
    selected: bool,
    theme: &Theme,
) -> bool {
    let background = if selected {
        theme.background.mix(theme.accent, 0.14)
    } else {
        theme.surface
    };
    let color = diff_view::entry_color(&file.kind, theme);
    let (_, response) = ui
        .container(
            Style::row()
                .w_fill()
                .h(24.0)
                .px(8.0)
                .gap(6.0)
                .items_center()
                .bg(background),
        )
        .children_with_response(|ui| {
            ui.text(diff_view::entry_letter(&file.kind))
                .text_sm()
                .font_bold()
                .text_color(color);
            ui.row()
                .w_fill()
                .items_center()
                .gap(2.0)
                .overflow_hidden()
                .children(|ui| {
                    if let Some(parent) = file
                        .path
                        .parent()
                        .filter(|parent| !parent.as_os_str().is_empty())
                    {
                        ui.text(format!("{}/", parent.to_string_lossy()))
                            .text_sm()
                            .muted()
                            .truncate();
                    }
                    let name = file
                        .path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| file.path.to_string_lossy().into_owned());
                    ui.text(name).text_sm().truncate();
                });
            ui.row()
                .gap(4.0)
                .items_center()
                .children(|ui| {
                    ui.text(format!("+{}", file.additions))
                        .text_sm()
                        .text_color(theme.success);
                    ui.text(format!("−{}", file.deletions))
                        .text_sm()
                        .text_color(theme.danger);
                });
        });
    response.clicked()
}
