mod bar_b;
mod diff_view;
mod drawer;
mod main_content;
mod modal;
mod sidebar;
mod sync_bar;

use cpui::{Style, Ui};

use crate::app::{GitGApp, ToastKind};

/// 渲染窗口外壳：Bar B、280px 侧边栏、主区域和 toast。
pub fn render(ui: &mut Ui<'_>, app: &mut GitGApp) {
    let theme = ui.theme();
    let has_repo = app.has_repo();
    let toast = app
        .view
        .toast
        .as_ref()
        .map(|toast| (toast.message.clone(), toast.kind));

    ui.stack().fill().children(|ui| {
        ui.column().fill().children(|ui| {
            bar_b::render(ui, app);
            ui.separator();
            ui.row().w_fill().h_fill().children(|ui| {
                if has_repo {
                    sidebar::render(ui, app);
                    ui.vertical_separator();
                }
                main_content::render(ui, app);
            });
        });

        modal::render(ui, app);

        if let Some((message, kind)) = toast {
            let (background, foreground) = match kind {
                ToastKind::Info => (theme.tooltip, theme.tooltip_foreground),
                ToastKind::Error => (theme.danger, theme.danger_foreground),
            };
            ui.container(
                Style::row()
                    .absolute()
                    .bottom(16)
                    .right(16)
                    .max_w(420)
                    .p(10)
                    .rounded(theme.radius)
                    .bg(background)
                    .shadow(12, 2, theme.shadow),
            )
            .children(|ui| {
                ui.text(message).text_sm().text_color(foreground);
            });
        }
    });
}
