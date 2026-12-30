use cpui::{App, Ui};

/// 侧边栏中展示的顶层导航分区。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Repositories,
    Branches,
    Commits,
    Settings,
}

impl Section {
    pub const ALL: [Section; 4] = [
        Section::Repositories,
        Section::Branches,
        Section::Commits,
        Section::Settings,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Section::Repositories => "Repositories",
            Section::Branches => "Branches",
            Section::Commits => "Commits",
            Section::Settings => "Settings",
        }
    }
}

/// 应用状态；真实的 Git 集成将放在这里。
pub struct GitGApp {
    pub section: Section,
    pub repository: Option<String>,
    pub status: String,
}

impl Default for GitGApp {
    fn default() -> Self {
        Self {
            section: Section::Repositories,
            repository: None,
            status: "Ready".into(),
        }
    }
}

impl App for GitGApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        crate::ui::render(ui, self);
    }
}
