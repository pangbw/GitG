mod app;
mod git;
mod recent;
mod ui;

use cpui::Options;

fn main() -> Result<(), cpui::Error> {
    let options = Options::new("GitG")
        .size(1100, 720)
        .min_size(720, 480)
        .centered()
        .font(cpui::FontSpec::Bytes(include_bytes!(
            "../assets/fonts/Inter-Regular.ttf"
        )))
        .font(cpui::FontSpec::Bytes(include_bytes!(
            "../assets/fonts/NotoSansSC-Subset.ttf"
        )));

    cpui::run(options, app::GitGApp::from_args())
}
