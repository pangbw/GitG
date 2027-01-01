mod bar_b;
mod diff_view;
mod drawer;
mod main_content;
mod modal;
pub mod row_style;
mod sidebar;
mod sync_bar;

use cpui::{Place, Style, Ui};

use crate::app::{GitGApp, ToastKind};

/// 渲染窗口外壳：Bar B、280px 侧边栏、主区域和 toast。
pub fn render(ui: &mut Ui<'_>, app: &mut GitGApp) {
    let theme = ui.theme();
    let has_repo = app.has_repo();
    let toast = app
        .view
        .toast
        .as_ref()
        .map(|toast| (toast.message.clone(), toast.kind, toast.detail.clone()));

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

        if let Some((message, kind, detail)) = toast {
            let (background, foreground) = match kind {
                ToastKind::Info => (theme.tooltip, theme.tooltip_foreground),
                ToastKind::Error => (theme.danger, theme.danger_foreground),
            };
            let ((), response) = ui
                .container(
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
                .children_with_response(|ui| {
                    ui.text(message).text_sm().text_color(foreground);
                });
            // 有底层原文时挂悬停提示，主文案保持不变。
            if !detail.is_empty() {
                ui.tooltip(&response, detail);
            }
        }

        if ui.files_hovering() {
            let (window_width, _) = ui.window_size();
            let width = 240.0_f32.min((window_width - 32.0).max(120.0));
            let x = ((window_width - width) / 2.0).max(16.0);
            ui.overlay(Place::At(x, 12.0))
                .w(width)
                .p(8)
                .items_center()
                .justify_center()
                .rounded(theme.radius)
                .border(1.0, theme.accent)
                .bg(theme.surface)
                .shadow(8, 2, theme.shadow)
                .children(|ui| {
                    ui.text("松开以打开仓库").text_sm().text_color(theme.accent);
                });
        }
    });
}
