use cpui::Ui;

use crate::app::{GitGApp, MODAL_DIALOG_KEY, Modal};

enum ModalAction {
    Cancel,
    Confirm,
}

struct ModalContent {
    title: String,
    lines: Vec<String>,
    confirm: &'static str,
    danger: bool,
    show_cancel: bool,
}

fn modal_content(modal: &Modal) -> ModalContent {
    match modal {
        Modal::FirstPush { branch, remote } => ModalContent {
            title: "首次推送".to_string(),
            lines: vec![format!("设置上游 {remote}/{branch}？")],
            confirm: "推送并设置上游",
            danger: false,
            show_cancel: true,
        },
        Modal::ForceWithLease { remote_ahead } => {
            let mut lines = vec![
                "只在远端仍指向你上次看到的提交时才覆盖；如果远端已有别人的新提交，推送会被拒绝，不会静默覆盖。".to_string(),
            ];
            if let Some(count) = remote_ahead {
                lines.push(format!("会丢弃远端 {count} 个本地没有的提交。"));
            }
            ModalContent {
                title: "强制推送（force-with-lease）".to_string(),
                lines,
                confirm: "force-with-lease 推送",
                danger: true,
                show_cancel: true,
            }
        }
        Modal::AbortOp { op } => ModalContent {
            title: format!("中止{op}"),
            lines: vec![format!("将丢弃{op}带入的工作区改动并回到操作前的状态。")],
            confirm: "中止",
            danger: true,
            show_cancel: true,
        },
        Modal::ContinueBlocked { conflicts, label } => ModalContent {
            title: format!("还有 {conflicts} 个冲突未解决"),
            lines: vec![format!(
                "请先在外部编辑器解决冲突并标记已解决（暂存该文件），然后再点『{label}』。"
            )],
            confirm: "知道了",
            danger: false,
            show_cancel: false,
        },
    }
}

/// 在应用上方带半透明遮罩渲染居中的模态对话框。
pub fn render(ui: &mut Ui<'_>, app: &mut GitGApp) {
    let Some(modal) = app.view.modal.clone() else {
        return;
    };
    ui.open_dialog(MODAL_DIALOG_KEY);
    let content = modal_content(&modal);
    let mut action: Option<ModalAction> = None;
    ui.dialog(MODAL_DIALOG_KEY)
        .title(&content.title)
        .children(|ui| {
            ui.column().w_fill().gap(8.0).children(|ui| {
                for line in &content.lines {
                    ui.text(line).text_sm();
                }
                ui.row().w_fill().gap(8.0).justify_end().children(|ui| {
                    if content.show_cancel && ui.button("取消").outline().clicked() {
                        action = Some(ModalAction::Cancel);
                    }
                    let confirm_response = if content.danger {
                        ui.button(content.confirm).danger().response()
                    } else {
                        ui.button(content.confirm).primary().response()
                    };
                    // 默认焦点提名给确认按钮:focus_on_open 只在打开的首次构建
                    // 生效一次,之后 Tab 到「取消」不会被抢回。Enter 由聚焦按钮
                    // 原生激活(app 层不再劫持,见 GitGApp::handle_keyboard)。
                    ui.focus_on_open(&confirm_response);
                    if confirm_response.clicked() {
                        action = Some(ModalAction::Confirm);
                    }
                });
            });
        });

    if let Some(action) = action {
        match action {
            ModalAction::Cancel => app.cancel_modal(),
            ModalAction::Confirm => app.confirm_modal(),
        }
        ui.close_dialog(MODAL_DIALOG_KEY);
    } else if ui.dialog_dismissed(MODAL_DIALOG_KEY) {
        app.view.modal = None;
    }
}
