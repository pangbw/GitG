use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use cpui::{
    Align, Color, CursorIcon, FileDialog, LineCap, Painter, Path, Place, Rect, StrokeStyle, Style,
    Theme, Ui,
};

use crate::app::{
    build_badge_menu, current_branch_name, execute_badge_action, relative_time,
    select_commit_object, BadgeMenuAction, BadgeMenuState, GitGApp, RepoSession, Toast, ViewState,
};
use crate::git::types::{GraphRow, HeadState, RefBadge, RefKind, Snapshot};

const GRAPH_HEADER_HEIGHT: f32 = 34.0;
const GRAPH_ROW_HEIGHT: f32 = 30.0;
const GRAPH_MIN_WIDTH: f32 = 46.0;
const LANE_START_X: f32 = 10.0;
const LANE_SPACING: f32 = 18.0;
const MAX_LANES: usize = 8;
const BADGE_HEIGHT: f32 = 20.0;
const BADGE_MENU_WIDTH: f32 = 240.0;
const BADGE_MENU_MARGIN: f32 = 8.0;
const BADGE_MENU_GAP: f32 = 4.0;
const BADGE_MENU_PADDING: f32 = 4.0;
const BADGE_MENU_ITEM_HEIGHT: f32 = 29.0;
const BADGE_MENU_SEPARATOR_HEIGHT: f32 = 9.0;

/// 图 lane 的水平中心，限制在引擎的 lane 上限内。
pub fn lane_x(lane: usize) -> f32 {
    LANE_START_X + lane.min(MAX_LANES - 1) as f32 * LANE_SPACING
}

fn graph_column_width(rows: &[GraphRow]) -> f32 {
    let mut max_lane = 0usize;
    for row in rows {
        max_lane = max_lane.max(row.lane);
        for edge in &row.edges {
            max_lane = max_lane.max(edge.from_lane).max(edge.to_lane);
        }
    }
    let max_lane = max_lane.min(MAX_LANES - 1);
    (lane_x(max_lane) + 10.0).max(GRAPH_MIN_WIDTH)
}

fn head_label(snapshot: Option<&Snapshot>, meta: Option<&crate::git::types::RepoMeta>) -> String {
    match snapshot.map(|snapshot| &snapshot.head) {
        Some(HeadState::Normal { branch, .. }) => branch.clone(),
        Some(HeadState::Detached { oid }) => format!("HEAD@{}", short_hash(oid)),
        Some(HeadState::Unborn) => meta
            .and_then(|meta| {
                meta.worktrees
                    .iter()
                    .find(|worktree| worktree.is_current)
                    .or_else(|| meta.worktrees.first())
            })
            .and_then(|worktree| worktree.branch.clone())
            .filter(|branch| !branch.is_empty())
            .unwrap_or_else(|| "HEAD".to_string()),
        None => "HEAD".to_string(),
    }
}

fn short_hash(hash: &str) -> String {
    hash.chars().take(7).collect()
}

fn recent_display_name(path: &std::path::Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| path.display().to_string())
}

fn render_empty_state(ui: &mut Ui<'_>, app: &mut GitGApp) {
    let theme = ui.theme();
    let hovering = ui.files_hovering();
    let mut open_dialog = false;
    let mut open_path: Option<PathBuf> = None;
    let mut remove_path: Option<PathBuf> = None;
    let border_color = if hovering {
        theme.accent
    } else {
        theme.border
    };
    let border_width = if hovering { 2.0 } else { 1.0 };

    ui.column()
        .fill()
        .items_center()
        .justify_center()
        .bg(theme.background)
        .children(|ui| {
            ui.container(
                Style::column()
                    .w(460.0)
                    .p(24.0)
                    .items_center()
                    .gap(10.0)
                    .rounded(theme.radius_lg)
                    .bg(theme.surface)
                    .border(border_width, border_color),
            )
            .children(|ui| {
                ui.text("打开一个 Git 仓库")
                    .text_size(24.0)
                    .font_bold()
                    .text_color(theme.foreground);
                ui.text("选择本地仓库文件夹，或把文件夹拖进窗口")
                    .text_sm()
                    .text_color(theme.muted_foreground);
                if hovering {
                    ui.text("松开以打开仓库")
                        .text_sm()
                        .text_color(theme.accent);
                }
                let open_button = ui.button("打开仓库").primary();
                if open_button.clicked() {
                    open_dialog = true;
                }

                if !app.recent.is_empty() {
                    ui.container(Style::column().h(4.0)).children(|_| {});
                    ui.text("最近打开")
                        .text_sm()
                        .text_color(theme.muted_foreground);
                    for path in &app.recent {
                        let name = recent_display_name(path);
                        let row_bg = theme.background;
                        let hover_bg = theme.surface.mix(theme.accent, 0.12);
                        ui.row()
                            .w_fill()
                            .items_center()
                            .gap(6.0)
                            .children(|ui| {
                                let (_, response) = ui
                                    .container(
                                        Style::row()
                                            .fill()
                                            .items_center()
                                            .px(10.0)
                                            .py(7.0)
                                            .rounded(theme.radius_sm)
                                            .bg(row_bg),
                                    )
                                    .hover(move |style| style.bg(hover_bg))
                                    .children_with_response(|ui| {
                                        ui.column()
                                            .w_fill()
                                            .gap(2.0)
                                            .overflow_hidden()
                                            .children(|ui| {
                                                ui.text(&name)
                                                    .text_sm()
                                                    .font_medium()
                                                    .text_color(theme.foreground)
                                                    .truncate()
                                                    .w_fill();
                                                ui.text(path.display())
                                                    .text_size(11.0)
                                                    .text_color(theme.muted_foreground)
                                                    .truncate()
                                                    .w_fill();
                                            });
                                    });
                                if response.hovered() {
                                    ui.set_cursor(CursorIcon::Pointer);
                                }
                                if response.clicked() {
                                    open_path = Some(path.clone());
                                }
                                let remove = ui
                                    .button("×")
                                    .small()
                                    .ghost()
                                    .tooltip("从最近列表移除");
                                if remove.clicked() {
                                    remove_path = Some(path.clone());
                                }
                            });
                    }
                }
            });
        });

    if open_dialog {
        ui.show_file_dialog(
            super::bar_b::OPEN_REPO_DIALOG,
            FileDialog::open_folder().title("打开仓库"),
        );
    }
    if let Some(path) = remove_path {
        app.remove_recent(&path);
    }
    if let Some(path) = open_path
        && let Err(err) = app.open_repo(&path) {
            app.view.toast = Some(Toast::error(err.user_message));
        }
}

/// 右侧提交图视图。
pub fn render(ui: &mut Ui<'_>, app: &mut GitGApp) {
    let theme = ui.theme();
    if app.current().is_none() {
        render_empty_state(ui, app);
        return;
    }
    let GitGApp { repos, active, view, .. } = app;
    let Some(session) = repos.get_mut(*active) else {
        return;
    };

    if session.worker_dead {
        ui.column()
            .fill()
            .items_center()
            .justify_center()
            .children(|ui| {
                ui.text("仓库连接已断开").text_color(theme.danger);
            });
        return;
    }

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let selected_commit = view.selected_commit.clone();
    let rows = &session.graph;
    let graph_width = graph_column_width(rows);
    let head_text = head_label(session.snapshot.as_ref(), session.meta.as_ref());
    let mut filter_clicked = false;
    let mut sync_action = None;

    ui.column()
        .fill()
        .bg(theme.background)
        .children(|ui| {
            ui.row()
                .w_fill()
                .h(GRAPH_HEADER_HEIGHT)
                .px(12)
                .items_center()
                .justify_between()
                .children(|ui| {
                    ui.row()
                        .fill()
                        .items_center()
                        .gap(6)
                        .overflow_hidden()
                        .children(|ui| {
                            ui.text("提交图").font_semibold();
                            ui.text(format_args!(
                                "· {} · {} · 最近 {} 条",
                                session.name,
                                head_text,
                                rows.len()
                            ))
                            .text_sm()
                            .muted()
                            .truncate()
                            .w_fill();
                        });
                    if ui.button("筛选").small().ghost().clicked() {
                        filter_clicked = true;
                    }
                });
            ui.separator();
            sync_action = super::sync_bar::render(ui, session, view);

            if rows.is_empty() {
                ui.column()
                    .fill()
                    .items_center()
                    .justify_center()
                    .children(|ui| {
                        if session.graph_loading {
                            ui.text("正在加载提交图…").text_sm().muted();
                        } else {
                            ui.text("还没有提交 · 做出第一次提交后会显示在这里")
                                .text_sm()
                                .muted();
                        }
                    });
            } else {
                let mut clicked_commit: Option<String> = None;
                let mut active_above = [false; MAX_LANES];
                ui.scroll().fill().children(|ui| {
                    for row in rows {
                        let above = active_above;
                        let is_selected =
                            selected_commit.as_deref() == Some(row.hash.as_str());
                        match render_graph_row(
                            ui,
                            row,
                            &above,
                            graph_width,
                            is_selected,
                            now_secs,
                        ) {
                            RowClick::Select => clicked_commit = Some(row.hash.clone()),
                            RowClick::Badge {
                                ref_name,
                                kind,
                                rect,
                            } => {
                                view.badge_menu = Some(BadgeMenuState {
                                    ref_name,
                                    kind,
                                    anchor_x: rect.x,
                                    anchor_y: rect.y,
                                });
                            }
                            RowClick::None => {}
                        }
                        let lane = row.lane.min(MAX_LANES - 1);
                        active_above[lane] = false;
                        for edge in &row.edges {
                            let to = edge.to_lane.min(MAX_LANES - 1);
                            active_above[to] = true;
                        }
                    }
                });
                if let Some(hash) = clicked_commit {
                    view.selected_commit = Some(hash.clone());
                    view.current_object = Some(select_commit_object(&hash));
                }
                let footer = if session.graph_has_more {
                    format!("已显示最近 {} 条提交", rows.len())
                } else {
                    format!(
                        "共 {} 条",
                        session.graph_total.unwrap_or(rows.len() as u32)
                    )
                };
                ui.row()
                    .w_fill()
                    .h(24.0)
                    .px(12.0)
                    .items_center()
                    .children(|ui| {
                        ui.text(footer).text_sm().muted();
                    });
            }

            if filter_clicked {
                view.toast = Some(Toast::info("筛选：后续版本"));
            }

            super::drawer::render(ui, session, view);
        });

    if let Some(action) = sync_action {
        match action {
            super::sync_bar::SyncBarAction::Continue => session.start_continue(),
            super::sync_bar::SyncBarAction::Pull => {
                session.push_rejected = None;
                session.start_pull(view.pull_strategy);
            }
            super::sync_bar::SyncBarAction::DismissReject => {
                session.push_rejected = None;
            }
        }
    }

    render_badge_menu(ui, session, view);
}

enum RowClick {
    None,
    Select,
    Badge {
        ref_name: String,
        kind: RefKind,
        rect: Rect,
    },
}

fn render_graph_row(
    ui: &mut Ui<'_>,
    row: &GraphRow,
    active_above: &[bool; MAX_LANES],
    graph_width: f32,
    is_selected: bool,
    now_secs: i64,
) -> RowClick {
    let theme = ui.theme();
    let row_bg = if is_selected {
        theme.background.mix(theme.accent, 0.14)
    } else {
        theme.background
    };
    let strip = if is_selected { theme.accent } else { row_bg };
    let style = Style::row()
        .w_fill()
        .h(GRAPH_ROW_HEIGHT)
        .pr(10)
        .items_center()
        .bg(row_bg);

    let mut clicked_badge: Option<RowClick> = None;
    let (_, response) = ui.container(style).children_with_response(|ui| {
        ui.container(Style::default().w(2).h_fill().bg(strip));
        ui.canvas(graph_width, GRAPH_ROW_HEIGHT)
            .pointer_events_none()
            .paint(|p| draw_graph_cell(p, row, active_above, row_bg));
        ui.row()
            .w_fill()
            .pl(4)
            .gap(5)
            .items_center()
            .overflow_hidden()
            .children(|ui| {
                for badge in &row.refs {
                    let (rect, clicked) = render_badge(ui, badge, &theme);
                    if clicked {
                        clicked_badge = Some(RowClick::Badge {
                            ref_name: badge.name.clone(),
                            kind: badge.kind,
                            rect,
                        });
                    }
                }
                let subject = if row.subject.trim().is_empty() {
                    "（无提交信息）"
                } else {
                    row.subject.as_str()
                };
                ui.text(subject).truncate().w_fill();
            });
        let author = if row.author.trim().is_empty() {
            "—"
        } else {
            row.author.as_str()
        };
        ui.text(author)
            .text_sm()
            .muted()
            .truncate()
            .w(52.0)
            .text_align(Align::End);
        ui.text(relative_time(now_secs, row.time))
            .text_sm()
            .muted()
            .truncate()
            .w(76.0)
            .text_align(Align::End);
    });

    if let Some(badge) = clicked_badge {
        return badge;
    }
    if response.clicked() {
        RowClick::Select
    } else {
        RowClick::None
    }
}

fn render_badge(ui: &mut Ui<'_>, badge: &RefBadge, theme: &Theme) -> (Rect, bool) {
    let (foreground, background, border) = match badge.kind {
        RefKind::Head => (theme.accent_foreground, theme.accent, theme.accent),
        RefKind::LocalBranch => (theme.accent, theme.accent.alpha(0.12), theme.accent),
        RefKind::Remote => (theme.muted_foreground, theme.surface, theme.border_strong),
        RefKind::Tag => (theme.warning, theme.warning.alpha(0.12), theme.warning),
    };
    let clickable = matches!(badge.kind, RefKind::LocalBranch | RefKind::Remote);
    let (_, response) = ui
        .container(
            Style::row()
                .items_center()
                .px(5.0)
                .py(1.0)
                .rounded(theme.radius_lg)
                .border(1.0, border)
                .bg(background),
        )
        .hover(move |style| {
            if clickable {
                style.border(1.0, foreground).border_dashed()
            } else {
                style
            }
        })
        .children_with_response(|ui| {
            ui.text(&badge.name)
                .text_size(10.0)
                .mono()
                .text_color(foreground);
        });
    if clickable && response.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    (response.rect(), clickable && response.clicked())
}

fn render_badge_menu(ui: &mut Ui<'_>, session: &mut RepoSession, view: &mut ViewState) {
    let Some(state) = view.badge_menu.clone() else {
        return;
    };
    let current_branch = current_branch_name(session);
    let items = build_badge_menu(
        &state.ref_name,
        state.kind,
        current_branch.as_deref(),
        session.meta.as_ref(),
    );
    if items.is_empty() {
        view.badge_menu = None;
        return;
    }
    let (scroll, scroll_x, pointer, pressed) = {
        let input = ui.input();
        (
            input.scroll,
            input.scroll_x,
            input.pointer,
            input.pressed,
        )
    };
    if scroll != 0.0 || scroll_x != 0.0 {
        view.badge_menu = None;
        return;
    }

    let theme = ui.theme();
    let (window_width, window_height) = ui.window_size();
    let separators = items.iter().filter(|item| item.separator_before).count();
    let estimated_height = BADGE_MENU_PADDING * 2.0
        + items.len() as f32 * BADGE_MENU_ITEM_HEIGHT
        + separators as f32 * BADGE_MENU_SEPARATOR_HEIGHT
        + 2.0;
    let mut x = state.anchor_x;
    if x + BADGE_MENU_WIDTH > window_width - BADGE_MENU_MARGIN {
        x = state.anchor_x - BADGE_MENU_WIDTH;
    }
    let max_x = (window_width - BADGE_MENU_WIDTH - BADGE_MENU_MARGIN).max(BADGE_MENU_MARGIN);
    x = x.clamp(BADGE_MENU_MARGIN, max_x);
    let mut y = state.anchor_y + BADGE_HEIGHT + BADGE_MENU_GAP;
    if y + estimated_height > window_height - BADGE_MENU_MARGIN {
        y = state.anchor_y - estimated_height - BADGE_MENU_GAP;
    }
    let max_y = (window_height - estimated_height - BADGE_MENU_MARGIN).max(BADGE_MENU_MARGIN);
    y = y.clamp(BADGE_MENU_MARGIN, max_y);

    let mut chosen: Option<BadgeMenuAction> = None;
    let (_, panel_response) = ui
        .overlay(Place::At(x, y))
        .w(BADGE_MENU_WIDTH)
        .p(BADGE_MENU_PADDING)
        .rounded(theme.radius)
        .border(1.0, theme.border_strong)
        .bg(theme.surface)
        .shadow(16, 4, theme.shadow)
        .children_with_response(|ui| {
            for item in &items {
                if item.separator_before {
                    ui.container(Style::column().w_fill().py(4.0))
                        .children(|ui| {
                            ui.separator();
                        });
                }
                let (_, response) = ui
                    .container(
                        Style::row()
                            .w_fill()
                            .items_center()
                            .justify_between()
                            .gap(8.0)
                            .px(8.0)
                            .py(5.0)
                            .rounded(theme.radius_sm),
                    )
                    .hover(move |style| {
                        style.bg(theme.surface.mix(theme.foreground, 0.08))
                    })
                    .children_with_response(|ui| {
                        ui.text(&item.label)
                            .text_sm()
                            .text_color(theme.foreground)
                            .truncate();
                        if !item.hint.is_empty() {
                            ui.text(&item.hint)
                                .text_sm()
                                .text_color(theme.muted_foreground);
                        }
                    });
                if response.hovered() {
                    ui.set_cursor(CursorIcon::Pointer);
                }
                if response.clicked() {
                    chosen = Some(item.action);
                }
            }
        });

    if let Some(action) = chosen {
        view.badge_menu = None;
        execute_badge_action(session, action, &state.ref_name);
        return;
    }

    let menu_rect = panel_response.rect();
    let pointer_in_menu = pointer.is_some_and(|(px, py)| {
        menu_rect.w > 0.0 && menu_rect.h > 0.0 && menu_rect.contains(px, py)
    });
    let pointer_in_anchor = pointer.is_some_and(|(px, py)| {
        px >= state.anchor_x - 4.0
            && px <= state.anchor_x + 160.0
            && py >= state.anchor_y - 2.0
            && py <= state.anchor_y + BADGE_HEIGHT + 2.0
    });
    if pressed && !pointer_in_menu && !pointer_in_anchor {
        view.badge_menu = None;
    }
}

fn lane_color(lane: usize, theme: &Theme) -> Color {
    match lane.min(MAX_LANES - 1) % 4 {
        0 => theme.accent,
        1 => theme.success,
        2 => theme.warning,
        _ => theme.danger,
    }
}

fn draw_graph_cell(
    p: &mut Painter<'_>,
    row: &GraphRow,
    active_above: &[bool; MAX_LANES],
    row_bg: Color,
) {
    let theme = *p.theme();
    let height = GRAPH_ROW_HEIGHT;
    let mid_y = height / 2.0;
    let line_width = 1.6;
    let row_lane = row.lane.min(MAX_LANES - 1);

    // 来自上一行的入向竖线。当前行自身的 lane 在节点处终止；
    // 贯穿的 lane 继续延伸到底部。
    for (lane, active) in active_above.iter().enumerate() {
        if !*active {
            continue;
        }
        let x = lane_x(lane);
        let end_y = if lane == row_lane { mid_y } else { height };
        p.line(
            (x, 0.0),
            (x, end_y),
            line_width,
            lane_color(lane, &theme),
        );
    }

    // 从节点到下方 lane 的出向边。
    for edge in &row.edges {
        let from = edge.from_lane.min(MAX_LANES - 1);
        let to = edge.to_lane.min(MAX_LANES - 1);
        let x0 = lane_x(from);
        let x1 = lane_x(to);
        let color = lane_color(to, &theme);
        if from == to {
            p.line((x0, mid_y), (x0, height), line_width, color);
        } else {
            let mut path = Path::new();
            path.move_to(x0, mid_y);
            let middle = (mid_y + height) / 2.0;
            path.cubic_to(x0, middle, x1, middle, x1, height);
            p.stroke_path(
                &path,
                StrokeStyle::new(line_width).cap(LineCap::Round),
                color,
            );
        }
    }

    // 空心节点：先用行背景填充遮住内部线条，再画 2px 的 lane 色圆环。
    let center_x = lane_x(row_lane);
    p.rounded(
        Rect::new(center_x - 4.5, mid_y - 4.5, 9.0, 9.0),
        4.5,
        row_bg,
    );
    p.circle((center_x, mid_y), 4.0, 2.0, lane_color(row_lane, &theme));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::types::{EdgeKind, GraphEdge};

    #[test]
    fn lane_positions_follow_spacing_and_clamp() {
        assert_eq!(lane_x(0), 10.0);
        assert_eq!(lane_x(1), 28.0);
        assert_eq!(lane_x(2), 46.0);
        assert_eq!(lane_x(7), 136.0);
        assert_eq!(lane_x(8), 136.0);
        assert_eq!(lane_x(usize::MAX), 136.0);
    }

    #[test]
    fn graph_column_width_expands_only_for_extra_lanes() {
        assert_eq!(graph_column_width(&[]), 46.0);
        let row = GraphRow {
            hash: "a".repeat(40),
            subject: "subject".to_string(),
            author: "Test".to_string(),
            time: 0,
            parents: Vec::new(),
            refs: Vec::new(),
            lane: 0,
            edges: vec![GraphEdge {
                from_lane: 0,
                to_lane: 1,
                kind: EdgeKind::BranchOut,
            }],
        };
        assert_eq!(graph_column_width(std::slice::from_ref(&row)), 46.0);
        let wider = GraphRow {
            lane: 2,
            edges: vec![GraphEdge {
                from_lane: 2,
                to_lane: 2,
                kind: EdgeKind::Straight,
            }],
            ..row
        };
        assert!(graph_column_width(&[wider]) > 46.0);
    }
}
