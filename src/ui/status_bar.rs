use cpui::Ui;

use crate::app::GitGApp;

/// 底部状态栏占位。
pub fn render(ui: &mut Ui<'_>, app: &mut GitGApp) {
    let theme = ui.theme();

    ui.row()
        .w_fill()
        .h(28)
        .px(12)
        .items_center()
        .gap(12)
        .bg(theme.surface)
        .children(|ui| {
            ui.text(&app.status).text_sm().muted();
            ui.spacer();

            match app.repository.as_deref() {
                Some(name) => {
                    ui.text(format_args!("Repository: {name}"))
                        .text_sm()
                        .muted();
                }
                None => {
                    ui.text("No repository").text_sm().muted();
                }
            }
        });
}
