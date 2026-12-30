use cpui::Ui;

use crate::app::{GitGApp, Section};

/// 当前选中分区的中央占位区域。
pub fn render(ui: &mut Ui<'_>, app: &mut GitGApp) {
    ui.column().fill().p(24).gap(12).children(|ui| {
        ui.heading(app.section.label());
        ui.text(description(app.section)).muted();
        ui.separator();
        ui.text("Git features will appear here.")
            .text_sm()
            .muted();
    });
}

fn description(section: Section) -> &'static str {
    match section {
        Section::Repositories => "Open or clone a repository to get started.",
        Section::Branches => "Branches of the opened repository will be listed here.",
        Section::Commits => "The commit history of the opened repository will be shown here.",
        Section::Settings => "Application settings will live here.",
    }
}
