mod app;
mod demo;
mod git;
mod recent;
mod ui;

use cpui::{Appearance, Options, Theme};

fn main() -> Result<(), cpui::Error> {
    let options = Options::new("GitG")
        .size(1100, 720)
        .min_size(900, 600)
        .centered()
        .themes(Theme::light(), Theme::dark())
        .appearance(Appearance::Dark)
        .font(cpui::FontSpec::Bytes(include_bytes!(
            "../assets/fonts/Inter-Regular.ttf"
        )))
        .font(cpui::FontSpec::Bytes(include_bytes!(
            "../assets/fonts/NotoSansSC-Regular.ttf"
        )));

    cpui::run(options, app::GitGApp::from_args())
}
