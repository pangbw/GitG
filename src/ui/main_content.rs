use cpui::Ui;

use crate::app::GitGApp;

/// 右侧主内容区占位，T8 接入 Git 提交图。
pub fn render(ui: &mut Ui<'_>, app: &mut GitGApp) {
    let theme = ui.theme();

    match &app.repo {
        Some(session) => {
            let worker_dead = session.worker_dead;
            let name = session.name.clone();
            ui.column()
                .fill()
                .items_center()
                .justify_center()
                .gap(8)
                .children(|ui| {
                    if worker_dead {
                        ui.text("仓库连接已断开").text_color(theme.danger);
                    } else {
                        ui.text("GitGraph（T8 实现）").muted();
                        ui.text(&name).text_sm().muted();
                    }
                });
        }
        None => {
            ui.column()
                .fill()
                .items_center()
                .justify_center()
                .gap(8)
                .children(|ui| {
                    ui.text("打开仓库（T14 实现）").muted();
                    ui.text("可以运行 cargo run -- <路径> 直接打开仓库")
                        .text_sm()
                        .muted();
                });
        }
    }
}
