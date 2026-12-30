use cpui::Ui;

use crate::app::{GitGApp, Section};

/// 左侧仓库与导航占位区域。
pub fn render(ui: &mut Ui<'_>, app: &mut GitGApp) {
    let theme = ui.theme();

    ui.column()
        .w(220)
        .h_fill()
        .p(8)
        .gap(2)
        .bg(theme.muted)
        .children(|ui| {
            ui.sidebar_label("GitG");

            for section in Section::ALL {
                ui.sidebar_item(&mut app.section, section, section.label());
            }

            ui.spacer();
            ui.sidebar_label("Repository");

            match app.repository.as_deref() {
                Some(name) => {
                    ui.text(name).text_sm().truncate();
                }
                None => {
                    ui.text("No repository opened")
                        .text_sm()
                        .muted()
                        .truncate();
                }
            }
        });
}
