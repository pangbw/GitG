mod main_content;
mod sidebar;
mod status_bar;

use cpui::Ui;

use crate::app::GitGApp;

/// 渲染整个窗口：上方为侧边栏与主内容区，下方为状态栏。
pub fn render(ui: &mut Ui<'_>, app: &mut GitGApp) {
    ui.column().fill().children(|ui| {
        ui.row().w_fill().h_fill().children(|ui| {
            sidebar::render(ui, app);
            ui.vertical_separator();
            main_content::render(ui, app);
        });
        ui.separator();
        status_bar::render(ui, app);
    });
}
