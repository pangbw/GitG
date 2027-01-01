use std::path::PathBuf;
use std::time::Instant;

use cpui::{FileDialog, IconName, Rect, Response, Style, Ui};

use crate::app::{
    GitGApp, INDEX_DONE_WINDOW, IndexIndicatorState, Modal, PushEntry, RepoSession, ViewState,
    choose_pull_strategy, index_indicator_state, push_entry,
};
use crate::git::types::{
    HeadState, PullStrategy, RepoOpState, Snapshot, SyncOp, SyncProgress, WorktreeInfo,
};

pub const REPO_ROW_HEIGHT: f32 = 34.0;
pub const WORKTREE_ROW_HEIGHT: f32 = 30.0;
pub const BAR_B_HEIGHT: f32 = REPO_ROW_HEIGHT + WORKTREE_ROW_HEIGHT;
pub const BAR_B_TOTAL_HEIGHT: f32 = BAR_B_HEIGHT + 1.0;

pub const OPEN_REPO_DIALOG: &str = "gitg.open_repo";
const SYNC_BUTTON_HEIGHT: f32 = 23.0;

enum BarAction {
    ActivateRepo(usize),
    CloseRepo(usize),
    OpenPath(PathBuf),
    WorktreePath(PathBuf),
    Toast(String),
    SyncFetch,
    SyncPull(PullStrategy),
    SyncPush,
}

/// 一个 worktree 标签页上显示的文本片段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeTabText {
    pub branch: String,
    pub dirty: Option<String>,
    pub upstream: Option<String>,
}

impl WorktreeTabText {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn full(&self) -> String {
        let mut parts = vec![self.branch.clone()];
        if let Some(dirty) = &self.dirty {
            parts.push(dirty.clone());
        }
        if let Some(upstream) = &self.upstream {
            parts.push(upstream.clone());
        }
        parts.join(" ")
    }
}

/// 格式化 worktree 标签页的标签文本。
pub fn format_worktree_tab(info: &WorktreeInfo, dirty: usize) -> WorktreeTabText {
    let branch = if info.detached {
        let short: String = info
            .head_oid
            .as_deref()
            .unwrap_or("")
            .chars()
            .take(7)
            .collect();
        if short.is_empty() {
            "HEAD".to_string()
        } else {
            format!("HEAD@{short}")
        }
    } else if let Some(branch) = info.branch.as_deref().filter(|branch| !branch.is_empty()) {
        branch.to_string()
    } else {
        "(未命名分支)".to_string()
    };

    let dirty = (dirty > 0).then(|| format!("●{dirty}"));

    let upstream = if info.detached {
        None
    } else if info
        .upstream
        .as_deref()
        .is_some_and(|upstream| !upstream.is_empty())
    {
        Some(format!(
            "↑{} ↓{}",
            info.ahead.unwrap_or(0),
            info.behind.unwrap_or(0)
        ))
    } else {
        Some("无上游".to_string())
    };

    WorktreeTabText {
        branch,
        dirty,
        upstream,
    }
}

/// 格式化显示在 worktree 标签页与同步控件之间的操作状态徽标。
pub fn op_state_label(state: &RepoOpState) -> Option<String> {
    match state {
        RepoOpState::None => None,
        RepoOpState::Merging { source, target } => Some(format!("合并中 · {source} → {target}")),
        RepoOpState::Rebasing {
            source,
            target,
            step,
            total,
        } => Some(match total {
            Some(total) => format!("变基中 {step}/{total} · {source} → {target}"),
            None => format!("变基中 {step} · {source} → {target}"),
        }),
        RepoOpState::CherryPick { .. } => Some("Cherry-pick 中".to_string()),
        RepoOpState::Revert { .. } => Some("Revert 中".to_string()),
    }
}

/// 具有任何已暂存、未暂存或冲突变更的条目数量。
pub fn snapshot_dirty_count(snapshot: &Snapshot) -> usize {
    snapshot
        .entries
        .iter()
        .filter(|entry| entry.conflict || entry.staged.is_some() || entry.unstaged.is_some())
        .count()
}

/// 渲染 Bar B 的两行并将产生的操作应用到应用。
pub fn render(ui: &mut Ui<'_>, app: &mut GitGApp) {
    let dialog_path = ui
        .file_dialog_result(OPEN_REPO_DIALOG)
        .and_then(|paths| paths.first().cloned());

    let mut actions = Vec::new();
    {
        let GitGApp {
            repos,
            active,
            view,
            ..
        } = app;
        render_repo_row(ui, repos, *active, view, &mut actions);
        if let Some(session) = repos.get(*active) {
            render_worktree_row(ui, session, view, &mut actions);
        }
    }

    if let Some(path) = dialog_path {
        actions.push(BarAction::OpenPath(path));
    }

    for action in actions {
        apply_action(app, action);
    }
}

fn apply_action(app: &mut GitGApp, action: BarAction) {
    match action {
        BarAction::ActivateRepo(index) => app.activate_repo(index),
        BarAction::CloseRepo(index) => app.close_repo(index),
        BarAction::OpenPath(path) | BarAction::WorktreePath(path) => {
            if let Err(err) = app.open_repo(&path) {
                app.view.toast = Some(crate::app::Toast::git_error(&err));
            }
        }
        BarAction::Toast(message) => {
            app.view.toast = Some(crate::app::Toast::info(message));
        }
        BarAction::SyncFetch => {
            if let Some(session) = app.current_mut() {
                session.start_fetch();
            }
        }
        BarAction::SyncPull(strategy) => {
            if let Some(session) = app.current_mut() {
                session.start_pull(strategy);
            }
        }
        BarAction::SyncPush => {
            let entry = match app.current() {
                Some(session) => push_entry(session),
                None => return,
            };
            match entry {
                PushEntry::FirstPush { branch, remote } => {
                    app.view.modal = Some(Modal::FirstPush { branch, remote });
                }
                PushEntry::PushNow => {
                    if let Some(session) = app.current_mut() {
                        session.start_push();
                    }
                }
            }
        }
    }
}

fn render_repo_row(
    ui: &mut Ui<'_>,
    repos: &[RepoSession],
    active: usize,
    view: &mut ViewState,
    actions: &mut Vec<BarAction>,
) {
    let theme = ui.theme();
    let prev_hover = view.hover_repo_tab;
    let mut hover_now = None;
    ui.row()
        .w_fill()
        .h(REPO_ROW_HEIGHT)
        .px(8.0)
        .gap(6.0)
        .items_center()
        .bg(theme.surface)
        .children(|ui| {
            ui.text("GitG").font_bold().text_color(theme.foreground);

            for (index, session) in repos.iter().enumerate() {
                let is_active = index == active;
                let tab_bg = if is_active {
                    theme.surface.mix(theme.accent, 0.12)
                } else {
                    theme.surface
                };
                let show_close = prev_hover == Some(index);
                let mut close_clicked = false;
                let (_, response) = ui
                    .container(
                        Style::column()
                            .h(REPO_ROW_HEIGHT)
                            .px(10.0)
                            .justify_end()
                            .bg(tab_bg),
                    )
                    .children_with_response(|ui| {
                        ui.row()
                            .w_fill()
                            .h(REPO_ROW_HEIGHT - 2.0)
                            .items_center()
                            .gap(4.0)
                            .overflow_hidden()
                            .children(|ui| {
                                ui.text(&session.name)
                                    .text_sm()
                                    .truncate()
                                    .w(if show_close { 130.0 } else { 150.0 })
                                    .text_color(if is_active {
                                        theme.foreground
                                    } else {
                                        theme.muted_foreground
                                    });
                                if show_close {
                                    let close = ui.button("×").small().ghost().tooltip("关闭仓库");
                                    if close.clicked() {
                                        close_clicked = true;
                                    }
                                }
                            });
                        ui.container(Style::default().w_fill().h(2.0).bg(if is_active {
                            theme.accent
                        } else {
                            tab_bg
                        }))
                        .children(|_| {});
                    });
                ui.tooltip(&response, session.path.display());
                if response.hovered() {
                    hover_now = Some(index);
                }
                if close_clicked || response.middle_clicked() {
                    actions.push(BarAction::CloseRepo(index));
                } else if response.clicked() && !is_active {
                    actions.push(BarAction::ActivateRepo(index));
                }
            }

            let open_button = ui.button("打开仓库").small().ghost().icon(IconName::Plus);
            if open_button.clicked() {
                ui.show_file_dialog(
                    OPEN_REPO_DIALOG,
                    FileDialog::open_folder().title("打开仓库"),
                );
            }

            ui.spacer();

            let theme_mode = view.theme;
            let toggle = ui
                .button(theme_mode.icon())
                .small()
                .ghost()
                .tooltip(theme_mode.toggle_tooltip());
            if toggle.clicked() {
                view.theme = theme_mode.toggled();
            }
        });
    view.hover_repo_tab = hover_now;
}

fn placeholder_worktree(session: &RepoSession) -> Option<WorktreeInfo> {
    let snapshot = session.snapshot.as_ref()?;
    let dirty_count = Some(snapshot_dirty_count(snapshot));
    match &snapshot.head {
        HeadState::Normal {
            branch,
            oid,
            ahead,
            behind,
        } => Some(WorktreeInfo {
            name: session.name.clone(),
            branch: Some(branch.clone()),
            path: session.path.clone(),
            is_current: true,
            is_main: true,
            upstream: if ahead.is_some() || behind.is_some() {
                Some(String::new())
            } else {
                None
            },
            ahead: *ahead,
            behind: *behind,
            dirty_count,
            detached: false,
            head_oid: Some(oid.clone()),
        }),
        HeadState::Detached { oid } => Some(WorktreeInfo {
            name: session.name.clone(),
            branch: None,
            path: session.path.clone(),
            is_current: true,
            is_main: true,
            upstream: None,
            ahead: None,
            behind: None,
            dirty_count,
            detached: true,
            head_oid: Some(oid.clone()),
        }),
        HeadState::Unborn => Some(WorktreeInfo {
            name: session.name.clone(),
            branch: None,
            path: session.path.clone(),
            is_current: true,
            is_main: true,
            upstream: None,
            ahead: None,
            behind: None,
            dirty_count,
            detached: false,
            head_oid: None,
        }),
    }
}

fn render_worktree_row(
    ui: &mut Ui<'_>,
    session: &RepoSession,
    view: &mut ViewState,
    actions: &mut Vec<BarAction>,
) {
    let theme = ui.theme();
    let worktrees = match &session.meta {
        Some(meta) => meta.worktrees.clone(),
        None => placeholder_worktree(session).into_iter().collect(),
    };
    let live_dirty = session
        .snapshot
        .as_ref()
        .map(snapshot_dirty_count)
        .unwrap_or(0);

    ui.row()
        .w_fill()
        .h(WORKTREE_ROW_HEIGHT)
        .px(8.0)
        .gap(6.0)
        .items_center()
        .overflow_hidden()
        .bg(theme.surface)
        .children(|ui| {
            for info in &worktrees {
                let dirty = if info.is_current && session.snapshot.is_some() {
                    live_dirty
                } else {
                    info.dirty_count.unwrap_or(0)
                };
                let label = format_worktree_tab(info, dirty);
                let tab_bg = if info.is_current {
                    theme.surface.mix(theme.accent, 0.10)
                } else {
                    theme.surface
                };
                let (_, response) = ui
                    .container(
                        Style::row()
                            .h(24.0)
                            .px(6.0)
                            .gap(4.0)
                            .items_center()
                            .rounded(theme.radius_sm)
                            .bg(tab_bg),
                    )
                    .children_with_response(|ui| {
                        if info.is_current {
                            ui.text("▷").text_sm().font_bold().text_color(theme.accent);
                        }
                        ui.text(&label.branch)
                            .text_sm()
                            .font_medium()
                            .truncate()
                            .w(160.0)
                            .text_color(if info.is_current {
                                theme.foreground
                            } else {
                                theme.muted_foreground
                            });
                        if let Some(dirty) = &label.dirty {
                            ui.text(dirty).text_sm().text_color(theme.warning);
                        }
                        if let Some(upstream) = &label.upstream {
                            ui.text(upstream).text_sm().muted();
                        }
                    });
                ui.tooltip(&response, info.path.display());
                if response.clicked() && !info.is_current {
                    actions.push(BarAction::WorktreePath(info.path.clone()));
                }
            }

            let add_button = ui.button("＋").small().ghost().tooltip("添加工作树");
            if add_button.clicked() {
                actions.push(BarAction::Toast("添加工作树：后续版本".to_string()));
            }

            ui.spacer();

            if let Some(op_state) = session
                .meta
                .as_ref()
                .map(|meta| &meta.op_state)
                .or_else(|| session.snapshot.as_ref().map(|snapshot| &snapshot.op_state))
            {
                render_op_state_label(ui, op_state);
            }

            render_sync_controls(ui, session, view, actions);
            render_index_indicator(ui, session);
        });
}

fn render_op_state_label(ui: &mut Ui<'_>, state: &RepoOpState) {
    let theme = ui.theme();
    let Some(label) = op_state_label(state) else {
        return;
    };
    let (foreground, background, prominent) = match state {
        RepoOpState::Merging { .. } | RepoOpState::Rebasing { .. } => {
            (theme.warning, theme.warning.alpha(0.16), true)
        }
        _ => (theme.muted_foreground, theme.muted, false),
    };
    ui.container(
        Style::row()
            .h(22.0)
            .px(6.0)
            .items_center()
            .rounded(theme.radius_sm)
            .bg(background),
    )
    .children(|ui| {
        let text = ui.text(label).text_sm().text_color(foreground);
        if prominent {
            text.font_semibold();
        }
    });
}

fn toolbar_button(
    ui: &mut Ui<'_>,
    icon: IconName,
    label: &str,
    enabled: bool,
    loading: bool,
    percent: Option<u8>,
    tooltip: &str,
) -> Response {
    let theme = ui.theme();
    let (_, response) = ui
        .container(
            Style::row()
                .h(SYNC_BUTTON_HEIGHT)
                .px(6.0)
                .gap(4.0)
                .items_center()
                .rounded(theme.radius_sm)
                .bg(theme.surface.mix(theme.foreground, 0.06))
                .opacity(if enabled { 1.0 } else { theme.disabled_opacity }),
        )
        .children_with_response(|ui| {
            if loading {
                ui.spinner().size(12.0);
                if let Some(percent) = percent {
                    ui.text(format!("{label} {percent}%")).text_sm();
                } else {
                    ui.text(label).text_sm();
                }
            } else {
                ui.icon(icon).size(12.0).text_color(theme.muted_foreground);
                ui.text(label).text_sm();
            }
        });
    ui.tooltip(&response, tooltip);
    // GITG_DEBUG_LAYOUT=1：打印同步按钮的客户区坐标，供截图脚本精确定位点击点。
    if std::env::var_os("GITG_DEBUG_LAYOUT").is_some() {
        use std::cell::RefCell;
        thread_local! {
            static LAST: RefCell<Option<Rect>> = const { RefCell::new(None) };
        }
        LAST.with(|last| {
            let rect = response.rect();
            let mut last = last.borrow_mut();
            if last.as_ref() != Some(&rect) {
                *last = Some(rect);
                eprintln!("[gitg] layout {label:?} rect={rect:?}");
            }
        });
    }
    response
}

/// 同步按钮上正在跑的操作显示的百分比：只有当前正在跑的那个操作、
/// 且 worker 报了进度百分比时才返回值；否则 None。
///
/// 索引指示器不再携带百分比（gtask_29e6729e5e）：百分比属于同步进度，
/// 只在对应按钮上显示。
pub fn sync_button_percent(
    syncing_op: Option<SyncOp>,
    op: SyncOp,
    progress: Option<&SyncProgress>,
) -> Option<u8> {
    if syncing_op != Some(op) {
        return None;
    }
    progress.filter(|progress| progress.op == op).and_then(|p| p.percent)
}

/// 拉取按钮的悬停提示（gtask_f2540bf3f6）。
///
/// 文案矩阵：
/// - 可点 且 behind ≥ 1：「拉取 · 落后 N 个提交」（N 与 worktree 标签 ↓N 同源同值，
///   都来自 snapshot.head 的 behind）；
/// - 可点 且 behind 为 0/None（无上游、游离 HEAD、快照未到）：保持原文案
///   「拉取（选择策略）」，不写「落后 0」也不写「已是最新」；
/// - 禁用：只说原因 —— worker 断连说「仓库连接已断开」，同步中按当前操作说
///   「正在抓取…/正在拉取…/正在推送…」，禁用态不带落后数。
pub fn pull_tooltip(
    head: Option<&HeadState>,
    can_sync: bool,
    worker_dead: bool,
    syncing_op: Option<SyncOp>,
) -> String {
    if worker_dead {
        return "仓库连接已断开".to_string();
    }
    if !can_sync {
        return match syncing_op {
            Some(SyncOp::Fetch) => "正在抓取…".to_string(),
            Some(SyncOp::Pull) => "正在拉取…".to_string(),
            Some(SyncOp::Push) => "正在推送…".to_string(),
            None => "正在同步…".to_string(),
        };
    }
    if let Some(HeadState::Normal {
        behind: Some(behind), ..
    }) = head
        && *behind >= 1
    {
        return format!("拉取 · 落后 {behind} 个提交");
    }
    "拉取（选择策略）".to_string()
}

fn render_sync_controls(
    ui: &mut Ui<'_>,
    session: &RepoSession,
    view: &mut ViewState,
    actions: &mut Vec<BarAction>,
) {
    let can_sync = !session.syncing && !session.worker_dead;
    let loading_fetch = session.syncing && session.syncing_op == Some(SyncOp::Fetch);
    let loading_pull = session.syncing && session.syncing_op == Some(SyncOp::Pull);
    let loading_push = session.syncing && session.syncing_op == Some(SyncOp::Push);

    let fetch_percent =
        sync_button_percent(session.syncing_op, SyncOp::Fetch, session.sync_progress.as_ref());
    let pull_percent =
        sync_button_percent(session.syncing_op, SyncOp::Pull, session.sync_progress.as_ref());
    let push_percent =
        sync_button_percent(session.syncing_op, SyncOp::Push, session.sync_progress.as_ref());

    let fetch = toolbar_button(
        ui,
        IconName::Refresh,
        "抓取",
        can_sync,
        loading_fetch,
        if loading_fetch { fetch_percent } else { None },
        "抓取远程更新",
    );
    if fetch.clicked() && can_sync {
        actions.push(BarAction::SyncFetch);
    }

    // 落后数在 fetch 之后、push 之前取：拉取按钮的悬停提示要用
    // （gtask_f2540bf3f6；与 worktree 标签 ↓N 同源，都来自 snapshot.head）。
    let head = session.snapshot.as_ref().map(|snapshot| &snapshot.head);

    let pull_tooltip = pull_tooltip(head, can_sync, session.worker_dead, session.syncing_op);
    let pull = toolbar_button(
        ui,
        IconName::ArrowDown,
        "拉取 ⌄",
        can_sync,
        loading_pull,
        if loading_pull { pull_percent } else { None },
        &pull_tooltip,
    );
    if can_sync {
        let current = view.pull_strategy;
        let mut chosen = None;
        let menu_open = ui
            .dropdown_menu(&pull)
            .children(|ui| {
                for (strategy, label) in [
                    (PullStrategy::FfOnly, "仅快进 --ff-only"),
                    (PullStrategy::Merge, "合并 --no-rebase"),
                    (PullStrategy::Rebase, "变基 --rebase"),
                ] {
                    let mut item = ui.menu_item(label);
                    if current == strategy {
                        item = item.icon(IconName::Check);
                    }
                    if item.clicked() {
                        chosen = Some(strategy);
                    }
                }
            })
            .is_some();
        view.pull_menu_open = menu_open && chosen.is_none();
        if let Some(strategy) = chosen {
            choose_pull_strategy(view, strategy);
            actions.push(BarAction::SyncPull(strategy));
        }
    } else {
        view.pull_menu_open = false;
    }

    let push_head_ok = matches!(head, Some(HeadState::Normal { .. }));
    let push_enabled = can_sync && push_head_ok;
    let push = toolbar_button(
        ui,
        IconName::ArrowUp,
        "推送",
        push_enabled,
        loading_push,
        if loading_push { push_percent } else { None },
        "推送当前分支",
    );
    if push.clicked() && push_enabled {
        actions.push(BarAction::SyncPush);
    }
}

fn render_index_indicator(ui: &mut Ui<'_>, session: &RepoSession) {
    let theme = ui.theme();
    let now = Instant::now();
    let indicator = &session.index_indicator;
    let state = index_indicator_state(
        now,
        indicator.active_until,
        indicator.min_spin_until,
        indicator.last_done_at,
    );

    ui.row().items_center().gap(4.0).children(|ui| match state {
        IndexIndicatorState::Indexing => {
            ui.spinner().size(12.0);
            ui.text("索引中").text_sm().muted();
        }
        IndexIndicatorState::Done => {
            ui.text("✓ 索引完成").text_sm().text_color(theme.success);
            if let Some(done_at) = indicator.last_done_at {
                let elapsed = now.saturating_duration_since(done_at);
                if let Some(remaining) = INDEX_DONE_WINDOW.checked_sub(elapsed)
                    && !remaining.is_zero()
                {
                    ui.request_repaint_after(remaining);
                }
            }
        }
        IndexIndicatorState::Idle => {
            ui.text("✓ 索引完成").text_sm().muted();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 从 snapshot.head 构造一个带 ahead/behind 的 HeadState。
    fn normal_head(ahead: Option<usize>, behind: Option<usize>) -> HeadState {
        HeadState::Normal {
            branch: "main".to_string(),
            oid: "abc123".to_string(),
            ahead,
            behind,
        }
    }

    fn fetch_progress(percent: Option<u8>) -> SyncProgress {
        SyncProgress {
            op: SyncOp::Fetch,
            stage: "counting".to_string(),
            done: 3,
            total: Some(10),
            percent,
        }
    }

    /// 同步按钮百分比只属于正在跑的那个操作（gtask_29e6729e5e）。
    #[test]
    fn sync_button_percent_follows_the_running_op() {
        // 非 syncing -> None（指示器不再喂百分比）。
        assert_eq!(sync_button_percent(None, SyncOp::Fetch, None), None);
        // 在跑但不是这个操作 -> None。
        assert_eq!(
            sync_button_percent(
                Some(SyncOp::Fetch),
                SyncOp::Pull,
                Some(&fetch_progress(Some(30)))
            ),
            None
        );
        // fetch + 30% -> Some(30)。
        assert_eq!(
            sync_button_percent(
                Some(SyncOp::Fetch),
                SyncOp::Fetch,
                Some(&fetch_progress(Some(30)))
            ),
            Some(30)
        );
        // 进度事件没带百分比 -> None。
        assert_eq!(
            sync_button_percent(
                Some(SyncOp::Push),
                SyncOp::Push,
                Some(&fetch_progress(None))
            ),
            None
        );
    }

    /// 拉取按钮悬停提示的文案矩阵（gtask_f2540bf3f6）。
    #[test]
    fn pull_tooltip_covers_every_branch() {
        let head = normal_head(Some(2), Some(7));
        // 可点且落后 >= 1：带落后数。
        assert_eq!(
            pull_tooltip(Some(&head), true, false, None),
            "拉取 · 落后 7 个提交"
        );
        // 可点且落后 == Some(0)：保持原文案，不写「落后 0」。
        let up_to_date = normal_head(Some(0), Some(0));
        assert_eq!(
            pull_tooltip(Some(&up_to_date), true, false, None),
            "拉取（选择策略）"
        );
        // behind None（无上游/快照未到）：保持原文案。
        let no_upstream = normal_head(None, None);
        assert_eq!(
            pull_tooltip(Some(&no_upstream), true, false, None),
            "拉取（选择策略）"
        );
        // 游离 HEAD / 快照未到（None）：保持原文案。
        let detached = HeadState::Detached {
            oid: "abc123".to_string(),
        };
        assert_eq!(
            pull_tooltip(Some(&detached), true, false, None),
            "拉取（选择策略）"
        );
        assert_eq!(pull_tooltip(None, true, false, None), "拉取（选择策略）");
        // worker 断连：只说原因，不带落后数。
        assert_eq!(
            pull_tooltip(Some(&head), false, true, None),
            "仓库连接已断开"
        );
        // 同步中：按当前操作说原因，不带落后数。
        assert_eq!(
            pull_tooltip(Some(&head), false, false, Some(SyncOp::Fetch)),
            "正在抓取…"
        );
        assert_eq!(
            pull_tooltip(Some(&head), false, false, Some(SyncOp::Pull)),
            "正在拉取…"
        );
        assert_eq!(
            pull_tooltip(Some(&head), false, false, Some(SyncOp::Push)),
            "正在推送…"
        );
    }

    fn worktree(
        branch: Option<&str>,
        detached: bool,
        head_oid: Option<&str>,
        upstream: Option<&str>,
        ahead: Option<usize>,
        behind: Option<usize>,
        dirty_count: Option<usize>,
    ) -> WorktreeInfo {
        WorktreeInfo {
            name: "wt".to_string(),
            branch: branch.map(str::to_string),
            path: PathBuf::from("/tmp/wt"),
            is_current: true,
            is_main: true,
            upstream: upstream.map(str::to_string),
            ahead,
            behind,
            dirty_count,
            detached,
            head_oid: head_oid.map(str::to_string),
        }
    }

    #[test]
    fn worktree_tab_formats_branch_dirty_and_upstream() {
        let info = worktree(
            Some("main"),
            false,
            Some("abcdef1234567890"),
            Some("origin/main"),
            Some(2),
            Some(1),
            Some(3),
        );
        let text = format_worktree_tab(&info, 3);
        assert_eq!(text.branch, "main");
        assert_eq!(text.dirty.as_deref(), Some("●3"));
        assert_eq!(text.upstream.as_deref(), Some("↑2 ↓1"));
        assert_eq!(text.full(), "main ●3 ↑2 ↓1");
    }

    #[test]
    fn worktree_tab_hides_zero_dirty_and_keeps_zero_ahead_behind() {
        let info = worktree(
            Some("feature"),
            false,
            Some("abcdef1234567890"),
            Some("origin/feature"),
            Some(0),
            Some(0),
            Some(0),
        );
        let text = format_worktree_tab(&info, 0);
        assert_eq!(text.branch, "feature");
        assert!(text.dirty.is_none());
        assert_eq!(text.upstream.as_deref(), Some("↑0 ↓0"));
        assert_eq!(text.full(), "feature ↑0 ↓0");
    }

    #[test]
    fn worktree_tab_shows_no_upstream_when_missing() {
        let info = worktree(Some("main"), false, Some("abc"), None, None, None, None);
        let text = format_worktree_tab(&info, 0);
        assert_eq!(text.upstream.as_deref(), Some("无上游"));
        assert_eq!(text.full(), "main 无上游");
    }

    #[test]
    fn worktree_tab_formats_detached_and_unborn() {
        let detached = worktree(None, true, Some("1234567890abcdef"), None, None, None, None);
        let text = format_worktree_tab(&detached, 0);
        assert_eq!(text.branch, "HEAD@1234567");
        assert!(text.upstream.is_none());
        assert_eq!(text.full(), "HEAD@1234567");

        let unborn = worktree(None, false, None, None, None, None, None);
        let text = format_worktree_tab(&unborn, 0);
        assert_eq!(text.branch, "(未命名分支)");
        assert_eq!(text.upstream.as_deref(), Some("无上游"));
        assert_eq!(text.full(), "(未命名分支) 无上游");
    }

    #[test]
    fn op_state_label_formats_each_variant() {
        assert_eq!(op_state_label(&RepoOpState::None), None);
        assert_eq!(
            op_state_label(&RepoOpState::Merging {
                source: "feature".into(),
                target: "main".into(),
            })
            .as_deref(),
            Some("合并中 · feature → main")
        );
        assert_eq!(
            op_state_label(&RepoOpState::Rebasing {
                source: "feature".into(),
                target: "main".into(),
                step: 2,
                total: Some(5),
            })
            .as_deref(),
            Some("变基中 2/5 · feature → main")
        );
        assert_eq!(
            op_state_label(&RepoOpState::Rebasing {
                source: "feature".into(),
                target: "main".into(),
                step: 2,
                total: None,
            })
            .as_deref(),
            Some("变基中 2 · feature → main")
        );
        assert_eq!(
            op_state_label(&RepoOpState::CherryPick {
                source: "abc".into(),
                target: "main".into(),
            })
            .as_deref(),
            Some("Cherry-pick 中")
        );
        assert_eq!(
            op_state_label(&RepoOpState::Revert {
                source: "abc".into(),
                target: "main".into(),
            })
            .as_deref(),
            Some("Revert 中")
        );
    }
}
