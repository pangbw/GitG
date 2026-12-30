use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cpui::{App, Key, Shortcut, Ui};

use crate::git::types::{EntryKind, Job, JobState, Snapshot};
use crate::git::worker::{EventRx, OpKind, RepoEvent, RepoHandle};

/// toast 保持可见的时长。
pub const TOAST_DURATION: Duration = Duration::from_secs(3);

/// 一个已打开仓库及其 worker 连接。
pub struct RepoSession {
    pub path: PathBuf,
    pub name: String,
    pub handle: RepoHandle,
    pub events: EventRx,
    pub snapshot: Option<Snapshot>,
    pub active_job: Option<Job>,
    pub worker_dead: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ListSection {
    Conflict,
    Staged,
    Unstaged,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RowKey {
    pub section: ListSection,
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowKind {
    Conflict,
    Change(EntryKind),
}

/// 左侧变更列表中的单行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub section: ListSection,
    pub path: PathBuf,
    pub old_path: Option<PathBuf>,
    pub kind: RowKind,
}

impl Row {
    pub fn key(&self) -> RowKey {
        RowKey {
            section: self.section,
            path: self.path.clone(),
        }
    }

    pub fn letter(&self) -> &'static str {
        match &self.kind {
            RowKind::Conflict => "!",
            RowKind::Change(kind) => match kind {
                EntryKind::New => "A",
                EntryKind::Modified => "M",
                EntryKind::Deleted => "D",
                EntryKind::Renamed => "R",
                EntryKind::Typechange => "T",
            },
        }
    }
}

pub struct ViewState {
    pub selected: Option<RowKey>,
    pub focus: Option<RowKey>,
    pub hover: Option<RowKey>,
    /// 预留给 T6 的提交区。
    #[allow(dead_code)]
    pub commit_message: String,
    pub toast: Option<(String, Instant)>,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            selected: None,
            focus: None,
            hover: None,
            commit_message: String::new(),
            toast: None,
        }
    }
}

pub struct GitGApp {
    pub repo: Option<RepoSession>,
    pub view: ViewState,
}

impl Default for GitGApp {
    fn default() -> Self {
        Self {
            repo: None,
            view: ViewState::default(),
        }
    }
}

impl GitGApp {
    /// 打开作为第一个 CLI 参数传入的仓库（如果有）。
    pub fn from_args() -> Self {
        let mut app = Self::default();
        if let Some(argument) = std::env::args().nth(1) {
            let path = PathBuf::from(argument);
            match Self::open_session(&path) {
                Ok(session) => app.repo = Some(session),
                Err(err) => app.view.toast = Some((err.user_message, Instant::now())),
            }
        }
        app
    }

    /// 打开仓库并启动其 worker，同时请求首份快照。
    pub fn open_session(path: &Path) -> Result<RepoSession, crate::git::GitError> {
        let (handle, events) = crate::git::open_repo_worker(path)?;
        let canonical = path
            .canonicalize()
            .unwrap_or_else(|_| path.to_path_buf());
        let name = canonical
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("repository")
            .to_string();
        let session = RepoSession {
            path: canonical,
            name,
            handle,
            events,
            snapshot: None,
            active_job: None,
            worker_dead: false,
        };
        session.handle.snapshot();
        Ok(session)
    }

    /// UI-05 的占位开关：T6 会报告文本输入框是否正在编辑。
    fn is_editing(&self) -> bool {
        false
    }

    fn process_events(&mut self) {
        let Self { repo, view } = self;
        let Some(session) = repo.as_mut() else {
            return;
        };

        loop {
            let Some(event) = session.events.try_recv() else {
                break;
            };
            match event {
                RepoEvent::Snapshot { snapshot, .. } => {
                    session.snapshot = Some(snapshot);
                    if let Some(snapshot) = &session.snapshot {
                        let rows = flatten_rows(snapshot);
                        repair_view_rows(view, &rows);
                    }
                }
                RepoEvent::Job(job) => {
                    if job.state == JobState::Finished {
                        session.active_job = None;
                    } else {
                        session.active_job = Some(job);
                    }
                }
                RepoEvent::Error(err) => {
                    view.toast = Some((err.user_message, Instant::now()));
                }
                RepoEvent::OpFinished { op, result, .. } => match result {
                    Ok(_outcome) => {
                        if matches!(op, OpKind::Stage | OpKind::Unstage) {
                            if let Some(snapshot) = &session.snapshot {
                                let rows = flatten_rows(snapshot);
                                if let Some(focus) = view.focus.as_ref() {
                                    view.selected = space_target_after_stage(&rows, focus);
                                }
                            }
                        }
                    }
                    Err(err) => {
                        view.toast = Some((err.user_message, Instant::now()));
                    }
                },
                _ => {}
            }
        }

        if session.events.is_disconnected() || session.handle.is_closed() {
            session.worker_dead = true;
            session.active_job = None;
        }
    }

    fn handle_keyboard(&mut self, ui: &mut Ui<'_>) {
        if self.is_editing() {
            return;
        }
        let Some(session) = self.repo.as_ref() else {
            return;
        };
        let rows = session
            .snapshot
            .as_ref()
            .map(flatten_rows)
            .unwrap_or_default();
        let handle = session.handle.clone();

        let next_row = ui.shortcut_pressed(Shortcut::new('j'))
            || ui.shortcut_pressed(Shortcut::new('j').shift());
        let previous_row = ui.shortcut_pressed(Shortcut::new('k'))
            || ui.shortcut_pressed(Shortcut::new('k').shift());
        if next_row {
            self.view.selected = move_selection(&rows, self.view.selected.as_ref(), 1);
        }
        if previous_row {
            self.view.selected = move_selection(&rows, self.view.selected.as_ref(), -1);
        }

        if ui.take_key(Key::Down) {
            self.view.focus = move_focus(&rows, self.view.focus.as_ref(), 1);
        }
        if ui.take_key(Key::Up) {
            self.view.focus = move_focus(&rows, self.view.focus.as_ref(), -1);
        }

        if ui.take_key(Key::Space) {
            if let Some(focus) = self.view.focus.clone() {
                if let Some(row) = rows.iter().find(|row| row_matches(row, &focus)) {
                    match row.section {
                        ListSection::Conflict => {
                            self.view.toast = Some((
                                "冲突文件请先解决冲突".to_string(),
                                Instant::now(),
                            ));
                        }
                        ListSection::Staged => {
                            handle.unstage(row.path.clone());
                        }
                        ListSection::Unstaged => {
                            handle.stage(row.path.clone());
                        }
                    }
                }
            }
        }

        if ui.take_key(Key::Escape) {
            self.view.selected = None;
        }
    }
}

impl App for GitGApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        self.process_events();

        if let Some(session) = &self.repo {
            let waker = ui.waker();
            session.handle.set_event_notifier(move || waker.wake());
        }

        if let Some((_, at)) = &self.view.toast {
            if at.elapsed() >= TOAST_DURATION {
                self.view.toast = None;
            }
        }

        self.handle_keyboard(ui);
        crate::ui::render(ui, self);

        if let Some((_, at)) = &self.view.toast {
            let remaining = TOAST_DURATION.saturating_sub(at.elapsed());
            if !remaining.is_zero() {
                ui.request_repaint_after(remaining);
            }
        }
    }
}

fn row_matches(row: &Row, key: &RowKey) -> bool {
    row.section == key.section && row.path == key.path
}

fn row_index(rows: &[Row], key: &RowKey) -> Option<usize> {
    rows.iter().position(|row| row_matches(row, key))
}

/// 将 snapshot 展平为显示行：conflicts、staged，然后是 unstaged。
pub fn flatten_rows(snapshot: &Snapshot) -> Vec<Row> {
    let mut rows = Vec::new();

    for entry in &snapshot.entries {
        if entry.conflict {
            rows.push(Row {
                section: ListSection::Conflict,
                path: entry.path.clone(),
                old_path: None,
                kind: RowKind::Conflict,
            });
        }
    }
    for entry in &snapshot.entries {
        if entry.conflict {
            continue;
        }
        if let Some(change) = &entry.staged {
            rows.push(Row {
                section: ListSection::Staged,
                path: entry.path.clone(),
                old_path: change.old_path.clone(),
                kind: RowKind::Change(change.kind.clone()),
            });
        }
    }
    for entry in &snapshot.entries {
        if entry.conflict {
            continue;
        }
        if let Some(change) = &entry.unstaged {
            rows.push(Row {
                section: ListSection::Unstaged,
                path: entry.path.clone(),
                old_path: change.old_path.clone(),
                kind: RowKind::Change(change.kind.clone()),
            });
        }
    }

    rows
}

/// 在所有分区之间循环移动选中的行。
pub fn move_selection(rows: &[Row], current: Option<&RowKey>, step: isize) -> Option<RowKey> {
    if rows.is_empty() {
        return None;
    }
    let len = rows.len() as isize;
    let index = match current.and_then(|key| row_index(rows, key)) {
        Some(index) => (index as isize + step).rem_euclid(len),
        None => {
            if step < 0 {
                len - 1
            } else {
                0
            }
        }
    };
    rows.get(index as usize).map(Row::key)
}

/// 移动焦点环，不越过两端回绕。
pub fn move_focus(rows: &[Row], current: Option<&RowKey>, step: isize) -> Option<RowKey> {
    if rows.is_empty() {
        return None;
    }
    let len = rows.len() as isize;
    let index = match current.and_then(|key| row_index(rows, key)) {
        Some(index) => (index as isize + step).clamp(0, len - 1),
        None => {
            if step < 0 {
                len - 1
            } else {
                0
            }
        }
    };
    rows.get(index as usize).map(Row::key)
}

/// ST-28：stage/unstage 成功后，选择同一分区中的下一行，
/// 若没有则回退到上一行，该分区没有其他行时为 `None`。
pub fn space_target_after_stage(rows: &[Row], target: &RowKey) -> Option<RowKey> {
    let index = row_index(rows, target)?;
    if let Some(next) = rows
        .iter()
        .enumerate()
        .skip(index.saturating_add(1))
        .find(|(_, row)| row.section == target.section)
    {
        return Some(next.1.key());
    }
    rows.iter()
        .take(index)
        .rev()
        .find(|row| row.section == target.section)
        .map(Row::key)
}

/// 清除指向已不存在行的 selection/focus/hover。
pub fn repair_view_rows(view: &mut ViewState, rows: &[Row]) {
    let exists = |key: &RowKey| rows.iter().any(|row| row_matches(row, key));
    if view.selected.as_ref().is_some_and(|key| !exists(key)) {
        view.selected = None;
    }
    if view.focus.as_ref().is_some_and(|key| !exists(key)) {
        view.focus = None;
    }
    if view.hover.as_ref().is_some_and(|key| !exists(key)) {
        view.hover = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::types::{Change, FileStatus, HeadState};
    use cpui::{Context, Key, Offscreen, Shortcut, Theme};

    fn status(
        path: &str,
        staged: Option<EntryKind>,
        unstaged: Option<EntryKind>,
        conflict: bool,
    ) -> FileStatus {
        FileStatus {
            path: PathBuf::from(path),
            staged: staged.map(|kind| {
                let old_path = if kind == EntryKind::Renamed {
                    Some(PathBuf::from("old.txt"))
                } else {
                    None
                };
                Change { kind, old_path }
            }),
            unstaged: unstaged.map(|kind| Change {
                kind,
                old_path: None,
            }),
            conflict,
        }
    }

    fn sample_snapshot() -> Snapshot {
        Snapshot {
            head: HeadState::Unborn,
            entries: vec![
                status("conflict.txt", None, None, true),
                status(
                    "both.txt",
                    Some(EntryKind::Modified),
                    Some(EntryKind::Modified),
                    false,
                ),
                status("new.txt", Some(EntryKind::Renamed), None, false),
                status("staged_new.txt", Some(EntryKind::New), None, false),
                status("untracked.txt", None, Some(EntryKind::New), false),
            ],
        }
    }

    fn key(section: ListSection, path: &str) -> RowKey {
        RowKey {
            section,
            path: PathBuf::from(path),
        }
    }

    #[test]
    fn flatten_rows_groups_conflicts_staged_and_unstaged() {
        let rows = flatten_rows(&sample_snapshot());
        assert_eq!(rows.len(), 6);

        assert_eq!(rows[0].section, ListSection::Conflict);
        assert_eq!(rows[0].path, PathBuf::from("conflict.txt"));
        assert_eq!(rows[0].letter(), "!");

        assert_eq!(rows[1].section, ListSection::Staged);
        assert_eq!(rows[1].path, PathBuf::from("both.txt"));
        assert_eq!(rows[1].letter(), "M");

        assert_eq!(rows[2].section, ListSection::Staged);
        assert_eq!(rows[2].path, PathBuf::from("new.txt"));
        assert_eq!(rows[2].letter(), "R");
        assert_eq!(rows[2].old_path, Some(PathBuf::from("old.txt")));

        assert_eq!(rows[3].section, ListSection::Staged);
        assert_eq!(rows[3].path, PathBuf::from("staged_new.txt"));
        assert_eq!(rows[3].letter(), "A");

        assert_eq!(rows[4].section, ListSection::Unstaged);
        assert_eq!(rows[4].path, PathBuf::from("both.txt"));
        assert_eq!(rows[4].letter(), "M");

        assert_eq!(rows[5].section, ListSection::Unstaged);
        assert_eq!(rows[5].path, PathBuf::from("untracked.txt"));
        assert_eq!(rows[5].letter(), "A");
    }

    #[test]
    fn selection_moves_cyclically_across_sections() {
        let rows = flatten_rows(&sample_snapshot());
        let first = rows[0].key();
        let second = rows[1].key();
        let last = rows[5].key();

        assert_eq!(move_selection(&rows, None, 1), Some(first.clone()));
        assert_eq!(move_selection(&rows, None, -1), Some(last.clone()));
        assert_eq!(move_selection(&rows, Some(&first), 1), Some(second));
        assert_eq!(move_selection(&rows, Some(&last), 1), Some(first.clone()));
        assert_eq!(move_selection(&rows, Some(&first), -1), Some(last));
        assert_eq!(move_selection(&[], None, 1), None);
    }

    #[test]
    fn focus_moves_without_wrapping() {
        let rows = flatten_rows(&sample_snapshot());
        let first = rows[0].key();
        let second = rows[1].key();
        let last = rows[5].key();

        assert_eq!(move_focus(&rows, None, 1), Some(first.clone()));
        assert_eq!(move_focus(&rows, None, -1), Some(last.clone()));
        assert_eq!(move_focus(&rows, Some(&first), -1), Some(first.clone()));
        assert_eq!(move_focus(&rows, Some(&first), 1), Some(second));
        assert_eq!(move_focus(&rows, Some(&last), 1), Some(last));
        assert_eq!(move_focus(&[], None, 1), None);
    }

    #[test]
    fn space_target_stays_within_section_with_fallback() {
        let rows = flatten_rows(&sample_snapshot());
        // 已暂存：both.txt、new.txt、staged_new.txt。
        assert_eq!(
            space_target_after_stage(&rows, &key(ListSection::Staged, "both.txt")),
            Some(key(ListSection::Staged, "new.txt"))
        );
        assert_eq!(
            space_target_after_stage(&rows, &key(ListSection::Staged, "staged_new.txt")),
            Some(key(ListSection::Staged, "new.txt"))
        );
        // 未暂存：both.txt、untracked.txt。
        assert_eq!(
            space_target_after_stage(&rows, &key(ListSection::Unstaged, "both.txt")),
            Some(key(ListSection::Unstaged, "untracked.txt"))
        );
        assert_eq!(
            space_target_after_stage(&rows, &key(ListSection::Unstaged, "untracked.txt")),
            Some(key(ListSection::Unstaged, "both.txt"))
        );
        // 冲突：其分区中唯一的一行。
        assert_eq!(
            space_target_after_stage(&rows, &key(ListSection::Conflict, "conflict.txt")),
            None
        );
    }

    #[test]
    fn repair_view_clears_missing_rows() {
        let rows = flatten_rows(&sample_snapshot());
        let mut view = ViewState {
            selected: Some(key(ListSection::Staged, "gone.txt")),
            focus: Some(key(ListSection::Staged, "both.txt")),
            hover: Some(key(ListSection::Unstaged, "untracked.txt")),
            commit_message: String::new(),
            toast: None,
        };
        repair_view_rows(&mut view, &rows);
        assert!(view.selected.is_none());
        assert_eq!(view.focus, Some(key(ListSection::Staged, "both.txt")));
        assert_eq!(view.hover, Some(key(ListSection::Unstaged, "untracked.txt")));
    }

    fn test_fonts() -> cpui::FontSet {
        let mut fonts = cpui::FontSet::default();
        fonts.ui = vec![
            cpui::FontSpec::Bytes(include_bytes!("../assets/fonts/Inter-Regular.ttf")),
            cpui::FontSpec::Bytes(include_bytes!("../assets/fonts/NotoSansSC-Subset.ttf")),
        ];
        fonts.mono = vec![cpui::FontSpec::Bytes(include_bytes!(
            "../assets/fonts/Inter-Regular.ttf"
        ))];
        fonts
    }

    fn test_target() -> Offscreen {
        Offscreen::with_fonts(1100.0, 720.0, 1.0, &test_fonts()).unwrap()
    }

    fn settle_snapshot(ctx: &mut Context, target: &mut Offscreen, app: &mut GitGApp) {
        for _ in 0..200 {
            ctx.frame(target, app);
            if app
                .repo
                .as_ref()
                .is_some_and(|session| session.snapshot.is_some())
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("snapshot did not arrive in time");
    }

    #[test]
    fn offscreen_renders_changes_sidebar() {
        let dir = crate::git::test_support::repo_with_changes();
        let session = GitGApp::open_session(dir.path()).unwrap();
        let mut app = GitGApp {
            repo: Some(session),
            view: ViewState::default(),
        };
        let mut target = test_target();
        let mut ctx = Context::new(Theme::dark());

        settle_snapshot(&mut ctx, &mut target, &mut app);

        let snapshot = app
            .repo
            .as_ref()
            .and_then(|session| session.snapshot.as_ref())
            .expect("snapshot loaded");
        let rows = flatten_rows(snapshot);
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows.iter()
                .filter(|row| row.section == ListSection::Staged)
                .count(),
            1
        );
        assert_eq!(
            rows.iter()
                .filter(|row| row.section == ListSection::Unstaged)
                .count(),
            2
        );

        // 额外渲染一帧以确认渲染这些行不会 panic。
        ctx.frame(&mut target, &mut app);
        if let Some(session) = &app.repo {
            session.handle.shutdown();
        }
    }

    #[test]
    fn offscreen_keyboard_navigation_and_escape() {
        let dir = crate::git::test_support::repo_with_changes();
        let session = GitGApp::open_session(dir.path()).unwrap();
        let mut app = GitGApp {
            repo: Some(session),
            view: ViewState::default(),
        };
        let mut target = test_target();
        let mut ctx = Context::new(Theme::dark());

        settle_snapshot(&mut ctx, &mut target, &mut app);
        let snapshot = app
            .repo
            .as_ref()
            .and_then(|session| session.snapshot.as_ref())
            .expect("snapshot loaded");
        let rows = flatten_rows(snapshot);
        assert!(rows.len() >= 2);

        ctx.input.push_shortcut(Shortcut::new('j'));
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.view.selected, Some(rows[0].key()));

        ctx.input.push_key(Key::Down);
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.view.focus, Some(rows[0].key()));

        ctx.input.push_key(Key::Down);
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.view.focus, Some(rows[1].key()));
        assert_eq!(app.view.selected, Some(rows[0].key()));

        ctx.input.push_key(Key::Escape);
        ctx.frame(&mut target, &mut app);
        assert!(app.view.selected.is_none());
        assert_eq!(app.view.focus, Some(rows[1].key()));

        if let Some(session) = &app.repo {
            session.handle.shutdown();
        }
    }
}
