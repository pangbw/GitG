mod app;
mod git;
mod ui;

use cpui::Options;

fn main() -> Result<(), cpui::Error> {
    let options = Options::new("GitG")
        .size(1100, 720)
        .min_size(720, 480)
        .centered();

    cpui::run(options, app::GitGApp::default())
}
