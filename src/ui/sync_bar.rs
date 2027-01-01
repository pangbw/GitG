use cpui::{Rect, Ui};

use crate::app::{
    Modal, RepoSession, SyncBarProgress, SyncBarState, ViewState, merge_sync_text, pick_sync_bar,
    rebase_sync_text, rejected_sync_text, sync_target,
};
use crate::git::types::SyncOp;

pub const SYNC_BAR_HEIGHT: f32 = 32.0;
const PROGRESS_BAR_WIDTH: f32 = 200.0;

/// sync bar 委托回主内容应用状态的操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncBarAction {
    Continue,
    Pull,
    DismissReject,
}

fn conflict_status_text(conflicts: usize) -> String {
    if conflicts > 0 {
        format!("还有 {conflicts} 个冲突未解决")
    } else {
        "冲突已全部标记为已解决，可以继续".to_string()
    }
}

fn render_progress(ui: &mut Ui<'_>, session: &RepoSession, progress: &SyncBarProgress) {
    let theme = ui.theme();
    // 本地操作(检出/合并/变基/继续/中止)不再被标成「同步 origin」:
    // 有描述用描述、无远端目标;网络操作照旧显示操作名 + 真实远端。
    let (action_label, target) = match progress.op {
        Some(SyncOp::Fetch) => ("抓取".to_string(), Some(sync_target(session))),
        Some(SyncOp::Pull) => ("拉取".to_string(), Some(sync_target(session))),
        Some(SyncOp::Push) => ("推送".to_string(), Some(sync_target(session))),
        None => (
            session
                .syncing_desc
                .clone()
                .unwrap_or_else(|| "同步".to_string()),
            None,
        ),
    };
    // 复核用的证据：同步条上的目标、阶段与计数都打一行，截图脚本据此断言文案。
    if std::env::var_os("GITG_TRACE_TOAST").is_some() {
        eprintln!(
            "[gitg] sync bar target={:?} op={} stage={:?} done={:?} total={:?}",
            target,
            action_label,
            progress.stage, progress.done, progress.total
        );
    }
    let percent = progress.percent.map(|value| value.min(100));
    ui.row()
        .w_fill()
        .h(SYNC_BAR_HEIGHT)
        .px(12.0)
        .gap(8.0)
        .items_center()
        .overflow_hidden()
        .bg(theme.surface.mix(theme.accent, 0.08))
        .children(|ui| {
            ui.spinner().size(12.0);
            ui.text(action_label).text_sm().font_medium();
            if let Some(target) = &target {
                ui.text(target).text_sm().muted();
            }
            if let Some(stage) = &progress.stage {
                ui.text(stage).text_sm().muted().truncate();
            }
            if let Some(done) = progress.done {
                let count = match progress.total {
                    Some(total) => format!("{done}/{total}"),
                    None => format!("{done}"),
                };
                ui.text(count).text_sm().muted();
            }
            ui.spacer();
            let track = theme.border;
            let accent = theme.accent;
            ui.canvas(PROGRESS_BAR_WIDTH, 4.0).paint(move |p| {
                p.rounded(Rect::new(0.0, 0.0, PROGRESS_BAR_WIDTH, 4.0), 2.0, track);
                match percent {
                    Some(percent) => {
                        let fill = PROGRESS_BAR_WIDTH * (percent as f32 / 100.0);
                        if fill > 0.0 {
                            p.rounded(Rect::new(0.0, 0.0, fill, 4.0), 2.0, accent);
                        }
                    }
                    None => {
                        let segment = PROGRESS_BAR_WIDTH * 0.3;
                        p.rounded(
                            Rect::new((PROGRESS_BAR_WIDTH - segment) / 2.0, 0.0, segment, 4.0),
                            2.0,
                            accent.alpha(0.65),
                        );
                    }
                }
            });
            if let Some(percent) = percent {
                ui.text(format!("{percent}%")).text_sm().muted();
            }
        });
}

fn render_op_bar(
    ui: &mut Ui<'_>,
    text: &str,
    conflicts: usize,
    op_name: &str,
    continue_label: &str,
    view: &mut ViewState,
    action: &mut Option<SyncBarAction>,
) {
    let theme = ui.theme();
    let magenta = theme.danger.mix(theme.accent, 0.5);
    ui.row()
        .w_fill()
        .h(SYNC_BAR_HEIGHT)
        .px(12.0)
        .gap(8.0)
        .items_center()
        .overflow_hidden()
        .bg(magenta.alpha(0.16))
        .children(|ui| {
            ui.text(text).text_sm().font_medium().truncate().w_fill();
            if ui.button(continue_label).small().primary().clicked() {
                if conflicts > 0 {
                    view.modal = Some(Modal::ContinueBlocked {
                        conflicts,
                        label: continue_label.to_string(),
                    });
                } else {
                    *action = Some(SyncBarAction::Continue);
                }
            }
            if ui.button("中止").small().outline().clicked() {
                // 按实际操作命名(合并/变基/Cherry-pick/Revert),不再二选一。
                view.modal = Some(Modal::AbortOp {
                    op: op_name.to_string(),
                });
            }
        });
}

fn render_rejected(
    ui: &mut Ui<'_>,
    session: &RepoSession,
    branch: &str,
    remote_ahead: Option<usize>,
    view: &mut ViewState,
    action: &mut Option<SyncBarAction>,
) {
    let theme = ui.theme();
    // 拒绝条报真实远端名(upstream/branch 配置解析,回退 origin),与推送目标一致。
    let remote = sync_target(session);
    let text = rejected_sync_text(branch, remote_ahead, &remote);
    ui.row()
        .w_fill()
        .h(SYNC_BAR_HEIGHT)
        .px(12.0)
        .gap(8.0)
        .items_center()
        .overflow_hidden()
        .bg(theme.warning.alpha(0.22))
        .children(|ui| {
            ui.text(text).text_sm().font_medium().truncate().w_fill();
            if ui.button("先拉取").small().outline().clicked() {
                *action = Some(SyncBarAction::Pull);
            }
            if ui
                .button("强制推送（force-with-lease）…")
                .small()
                .danger()
                .clicked()
            {
                view.modal = Some(Modal::ForceWithLease { remote_ahead });
            }
            if ui.button("×").small().ghost().clicked() {
                *action = Some(SyncBarAction::DismissReject);
            }
        });
}

/// 在图层头部下方、提交列表上方渲染 sync bar。
/// 返回一个需要在渲染后修改 session 的操作。
pub fn render(
    ui: &mut Ui<'_>,
    session: &RepoSession,
    view: &mut ViewState,
) -> Option<SyncBarAction> {
    let state = pick_sync_bar(session);
    if matches!(state, SyncBarState::None) {
        return None;
    }
    let mut action = None;
    match state {
        SyncBarState::None => {}
        SyncBarState::Progress(progress) => {
            render_progress(ui, session, &progress);
        }
        SyncBarState::Merge {
            source,
            target,
            conflicts,
        } => {
            let text = merge_sync_text(&source, &target, conflicts);
            render_op_bar(
                ui,
                &text,
                conflicts,
                "合并",
                "继续合并",
                view,
                &mut action,
            );
        }
        SyncBarState::Rebase {
            source,
            target,
            step,
            total,
            conflicts,
        } => {
            let text = rebase_sync_text(&source, &target, step, total, conflicts);
            render_op_bar(
                ui,
                &text,
                conflicts,
                "变基",
                "继续变基",
                view,
                &mut action,
            );
        }
        SyncBarState::OtherOp { label, conflicts, .. } => {
            let text = format!("{label} · {}", conflict_status_text(conflicts));
            // 「Cherry-pick 中」→「Cherry-pick」:中止弹框按实际操作命名。
            let op_name = label.trim_end_matches(" 中");
            render_op_bar(
                ui,
                &text,
                conflicts,
                op_name,
                "继续",
                view,
                &mut action,
            );
        }
        SyncBarState::Rejected {
            branch,
            remote_ahead,
        } => {
            render_rejected(ui, session, &branch, remote_ahead, view, &mut action);
        }
    }
    ui.separator();
    action
}
