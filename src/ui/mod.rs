mod main_content;
mod sidebar;

use cpui::{Style, Ui};

use crate::app::GitGApp;

/// 渲染窗口外壳：预留顶栏、280px 侧边栏、主区与 toast。
pub fn render(ui: &mut Ui<'_>, app: &mut GitGApp) {
    let theme = ui.theme();
    let toast = app
        .view
        .toast
        .as_ref()
        .map(|(message, _)| message.clone());

    ui.stack().fill().children(|ui| {
        ui.column().fill().children(|ui| {
            // 预留给 T12 的 Bar B。
            ui.row()
                .w_fill()
                .h(38)
                .bg(theme.surface)
                .children(|_| {});
            ui.separator();
            ui.row().w_fill().h_fill().children(|ui| {
                sidebar::render(ui, app);
                ui.vertical_separator();
                main_content::render(ui, app);
            });
        });

        if let Some(message) = toast {
            ui.container(
                Style::row()
                    .absolute()
                    .bottom(16)
                    .right(16)
                    .max_w(420)
                    .p(10)
                    .rounded(theme.radius)
                    .bg(theme.tooltip)
                    .shadow(12, 2, theme.shadow),
            )
            .children(|ui| {
                ui.text(message)
                    .text_sm()
                    .text_color(theme.tooltip_foreground);
            });
        }
    });
}
