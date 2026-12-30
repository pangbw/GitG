use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cpui::{App, Key, Shortcut, Ui};

use crate::git::types::{EntryKind, GraphRow, HeadState, Job, JobState, Snapshot};
use crate::git::worker::{EventRx, OpKind, OpOutcome, RepoEvent, RepoHandle};

/// toast 保持可见的时长。
pub const TOAST_DURATION: Duration = Duration::from_secs(3);

/// 图视图请求的最近提交数量。
pub const GRAPH_LIMIT: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Error,
}

#[derive(Debug, Clone)]
pub struct Toast {
    pub message: String,
    pub kind: ToastKind,
    pub at: Instant,
}

impl Toast {
    pub fn info(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: ToastKind::Info,
            at: Instant::now(),
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: ToastKind::Error,
            at: Instant::now(),
        }
    }
}

/// 一个已打开仓库及其 worker 连接。
pub struct RepoSession {
    pub path: PathBuf,
    pub name: String,
    pub handle: RepoHandle,
    pub events: EventRx,
    pub snapshot: Option<Snapshot>,
    pub graph: Vec<GraphRow>,
    pub graph_loading: bool,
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
    pub commit_message: String,
    pub toast: Option<Toast>,
    /// 提交消息文本域当前是否拥有键盘焦点。
    pub commit_input_focused: bool,
    /// 图视图中选中的提交行。
    pub selected_commit: Option<String>,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            selected: None,
            focus: None,
            hover: None,
            commit_message: String::new(),
            toast: None,
            commit_input_focused: false,
            selected_commit: None,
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
                Err(err) => app.view.toast = Some(Toast::error(err.user_message)),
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
            graph: Vec::new(),
            graph_loading: true,
            active_job: None,
            worker_dead: false,
        };
        session.handle.snapshot();
        session.handle.graph(GRAPH_LIMIT);
        Ok(session)
    }

    /// UI-05 门控：提交文本域拥有键盘焦点时为 true。
    pub fn is_editing(&self) -> bool {
        self.view.commit_input_focused
    }

    /// 通过与提交按钮相同的路径发送提交请求。
    pub fn submit_commit(&mut self) -> bool {
        let Self { repo, view } = self;
        let Some(session) = repo.as_ref() else {
            return false;
        };
        if session.worker_dead {
            return false;
        }
        let Some(snapshot) = session.snapshot.as_ref() else {
            return false;
        };
        try_submit_commit(view, snapshot, &session.handle)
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
                    let old_head = session.snapshot.as_ref().map(|old| old.head.clone());
                    let head_changed = old_head
                        .as_ref()
                        .is_some_and(|head| head != &snapshot.head);
                    session.snapshot = Some(snapshot);
                    if let Some(snapshot) = &session.snapshot {
                        let rows = flatten_rows(snapshot);
                        repair_view_rows(view, &rows);
                    }
                    if head_changed {
                        session.graph_loading = true;
                        session.handle.graph(GRAPH_LIMIT);
                    }
                }
                RepoEvent::Graph { rows, .. } => {
                    session.graph = rows;
                    session.graph_loading = false;
                    repair_selected_commit(view, &session.graph);
                }
                RepoEvent::Job(job) => {
                    if job.state == JobState::Finished {
                        session.active_job = None;
                    } else {
                        session.active_job = Some(job);
                    }
                }
                RepoEvent::Error(err) => {
                    view.toast = Some(Toast::error(err.user_message));
                }
                RepoEvent::OpFinished { op, result, .. } => match (op, result) {
                    (OpKind::Commit, Ok(OpOutcome::Commit { oid })) => {
                        view.commit_message.clear();
                        let target = match session.snapshot.as_ref().map(|snapshot| &snapshot.head) {
                            Some(HeadState::Normal { branch, .. }) => branch.clone(),
                            Some(HeadState::Detached { .. })
                            | Some(HeadState::Unborn)
                            | None => "HEAD".to_string(),
                        };
                        let short: String = oid.chars().take(7).collect();
                        view.toast =
                            Some(Toast::info(format!("已提交 {short} 到 {target}")));
                    }
                    (op, Ok(_outcome)) => {
                        if matches!(op, OpKind::Stage | OpKind::Unstage) {
                            if let Some(snapshot) = &session.snapshot {
                                let rows = flatten_rows(snapshot);
                                if let Some(focus) = view.focus.as_ref() {
                                    view.selected = space_target_after_stage(&rows, focus);
                                }
                            }
                        }
                    }
                    (_, Err(err)) => {
                        view.toast = Some(Toast::error(err.user_message));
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
        if ui.take_key(Key::Escape) {
            if self.is_editing() {
                ui.clear_focus();
                self.view.commit_input_focused = false;
            } else {
                self.view.selected = None;
            }
            return;
        }

        let commit_shortcut = Shortcut::new(Key::Enter).ctrl();
        if ui.input().shortcuts.contains(&commit_shortcut) {
            // 也捕获 Enter，以免获得焦点的文本域同时插入换行。
            ui.take_key(Key::Enter);
            self.submit_commit();
        }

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
                            self.view.toast =
                                Some(Toast::info("冲突文件请先解决冲突"));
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
    }
}

impl App for GitGApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        self.process_events();

        if let Some(session) = &self.repo {
            let waker = ui.waker();
            session.handle.set_event_notifier(move || waker.wake());
        }

        if let Some(toast) = &self.view.toast {
            if toast.at.elapsed() >= TOAST_DURATION {
                self.view.toast = None;
            }
        }

        self.handle_keyboard(ui);
        crate::ui::render(ui, self);

        if let Some(toast) = &self.view.toast {
            let remaining = TOAST_DURATION.saturating_sub(toast.at.elapsed());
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

/// 提交按钮被禁用的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitBlock {
    Conflict,
    EmptyMessage,
    NoStaged,
    Clean,
}

impl CommitBlock {
    pub fn reason(self) -> &'static str {
        match self {
            CommitBlock::Conflict => "有冲突未解决",
            CommitBlock::EmptyMessage => "请输入提交信息",
            CommitBlock::NoStaged => "没有已暂存的改动",
            CommitBlock::Clean => "工作区干净 · 没有可提交的改动",
        }
    }
}

/// 具有已暂存变更的非冲突条目数量。
pub fn staged_count(snapshot: &Snapshot) -> usize {
    snapshot
        .entries
        .iter()
        .filter(|entry| !entry.conflict && entry.staged.is_some())
        .count()
}

/// 提交按钮状态机：冲突 > 提交信息 > 已暂存改动。
pub fn commit_button_state(snapshot: &Snapshot, message: &str) -> Result<(), CommitBlock> {
    if snapshot.entries.iter().any(|entry| entry.conflict) {
        return Err(CommitBlock::Conflict);
    }
    if snapshot.entries.is_empty() {
        return Err(CommitBlock::Clean);
    }
    if message.trim().is_empty() {
        return Err(CommitBlock::EmptyMessage);
    }
    if staged_count(snapshot) == 0 {
        return Err(CommitBlock::NoStaged);
    }
    Ok(())
}

/// 显示在提交按钮上方的状态行。
pub fn commit_status_text(snapshot: &Snapshot, message: &str) -> String {
    let staged = staged_count(snapshot);
    match commit_button_state(snapshot, message) {
        Ok(()) => format!("已暂存 {staged} 个文件"),
        Err(CommitBlock::Clean) => CommitBlock::Clean.reason().to_string(),
        Err(block) => format!("已暂存 {staged} 个文件 · {}", block.reason()),
    }
}

/// 如果按钮状态允许则发送提交请求；不清空消息。
pub fn try_submit_commit(view: &mut ViewState, snapshot: &Snapshot, handle: &RepoHandle) -> bool {
    if commit_button_state(snapshot, &view.commit_message).is_err() {
        return false;
    }
    handle.commit(view.commit_message.clone());
    true
}

/// 如果选中的提交仍然存在则保留，否则回退到第一行。
pub fn repair_selected_commit(view: &mut ViewState, rows: &[GraphRow]) {
    let exists = view
        .selected_commit
        .as_ref()
        .is_some_and(|hash| rows.iter().any(|row| row.hash == *hash));
    if !exists {
        view.selected_commit = rows.first().map(|row| row.hash.clone());
    }
}

/// 相对于 `now_secs` 格式化提交时间（两者均为 Unix 秒）。
pub fn relative_time(now_secs: i64, time: i64) -> String {
    let diff = now_secs.saturating_sub(time).max(0);
    if diff < 60 {
        "刚刚".to_string()
    } else if diff < 3_600 {
        format!("{} 分钟前", diff / 60)
    } else if diff < 86_400 {
        format!("{} 小时前", diff / 3_600)
    } else if diff < 30 * 86_400 {
        format!("{} 天前", diff / 86_400)
    } else {
        let days = time.div_euclid(86_400);
        let (year, month, day) = days_to_date(days);
        format!("{year:04}-{month:02}-{day:02}")
    }
}

fn days_to_date(days_since_epoch: i64) -> (i64, u32, u32) {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    (year, month as u32, day as u32)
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
            commit_input_focused: false,
            selected_commit: None,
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
    fn wait_for_snapshot(
        ctx: &mut Context,
        target: &mut Offscreen,
        app: &mut GitGApp,
        mut done: impl FnMut(&Snapshot) -> bool,
    ) {
        for _ in 0..200 {
            ctx.frame(target, app);
            let ready = app
                .repo
                .as_ref()
                .and_then(|session| session.snapshot.as_ref())
                .is_some_and(&mut done);
            if ready {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("snapshot condition not reached in time");
    }

    #[test]
    fn commit_button_state_covers_all_rules() {
        // Unborn + staged + message -> 启用。
        let unborn_staged = Snapshot {
            head: HeadState::Unborn,
            entries: vec![status("first.txt", Some(EntryKind::New), None, false)],
        };
        assert_eq!(commit_button_state(&unborn_staged, "first"), Ok(()));

        // 即使消息为空，冲突也会阻止。
        let conflict = sample_snapshot();
        assert_eq!(
            commit_button_state(&conflict, ""),
            Err(CommitBlock::Conflict)
        );
        assert_eq!(commit_button_state(&conflict, "msg"), Err(CommitBlock::Conflict));

        // 空/空白消息会阻止。
        let staged = Snapshot {
            head: HeadState::Normal {
                branch: "main".into(),
                oid: "abc".into(),
                ahead: None,
                behind: None,
            },
            entries: vec![status("a.txt", Some(EntryKind::Modified), None, false)],
        };
        assert_eq!(
            commit_button_state(&staged, "   \n"),
            Err(CommitBlock::EmptyMessage)
        );

        // 没有已暂存变更，但工作区有脏改动。
        let unstaged_only = Snapshot {
            head: HeadState::Unborn,
            entries: vec![status("a.txt", None, Some(EntryKind::New), false)],
        };
        assert_eq!(
            commit_button_state(&unstaged_only, "msg"),
            Err(CommitBlock::NoStaged)
        );
        assert_eq!(
            commit_status_text(&unstaged_only, "msg"),
            "已暂存 0 个文件 · 没有已暂存的改动"
        );

        // 干净仓库。
        let clean = Snapshot {
            head: HeadState::Normal {
                branch: "main".into(),
                oid: "abc".into(),
                ahead: None,
                behind: None,
            },
            entries: Vec::new(),
        };
        assert_eq!(commit_button_state(&clean, "msg"), Err(CommitBlock::Clean));
        assert_eq!(commit_button_state(&clean, ""), Err(CommitBlock::Clean));
        assert_eq!(
            commit_status_text(&clean, ""),
            "工作区干净 · 没有可提交的改动"
        );
    }

    #[test]
    fn editing_gate_blocks_list_keys_and_esc_exits_input() {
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
        let first = rows[0].key();
        app.view.selected = Some(first.clone());

        // 模拟输入焦点，此时 J 和 Down 不得移动列表状态。
        app.view.commit_input_focused = true;
        assert!(app.is_editing());
        ctx.input.push_shortcut(Shortcut::new('j'));
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.view.selected, Some(first.clone()));

        app.view.commit_input_focused = true;
        ctx.input.push_key(Key::Down);
        ctx.frame(&mut target, &mut app);
        assert!(app.view.focus.is_none());

        app.view.commit_input_focused = true;
        ctx.input.push_key(Key::Escape);
        ctx.frame(&mut target, &mut app);
        assert!(!app.view.commit_input_focused);
        assert_eq!(app.view.selected, Some(first.clone()));

        // 关闭编辑后，J 再次移动选择。
        ctx.input.push_shortcut(Shortcut::new('j'));
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.view.selected, Some(rows[1].key()));

        if let Some(session) = &app.repo {
            session.handle.shutdown();
        }
    }

    #[test]
    fn offscreen_stage_commit_loop_normal_repo() {
        let dir = crate::git::test_support::repo_with_unstaged_change();
        let session = GitGApp::open_session(dir.path()).unwrap();
        let mut app = GitGApp {
            repo: Some(session),
            view: ViewState::default(),
        };
        let mut target = test_target();
        let mut ctx = Context::new(Theme::dark());

        wait_for_snapshot(&mut ctx, &mut target, &mut app, |snapshot| {
            snapshot
                .entries
                .iter()
                .any(|entry| entry.unstaged.is_some())
        });

        let path = PathBuf::from("tracked.txt");
        app.repo
            .as_ref()
            .unwrap()
            .handle
            .stage(path.clone());
        wait_for_snapshot(&mut ctx, &mut target, &mut app, |snapshot| {
            snapshot
                .entries
                .iter()
                .any(|entry| entry.staged.is_some())
        });

        app.view.commit_message = "test: first".to_string();
        if let Some(snapshot) = app.repo.as_ref().and_then(|session| session.snapshot.as_ref()) {
            assert_eq!(
                commit_button_state(snapshot, &app.view.commit_message),
                Ok(())
            );
        }
        assert!(app.submit_commit());

        wait_for_snapshot(&mut ctx, &mut target, &mut app, |snapshot| {
            snapshot.entries.is_empty() && matches!(snapshot.head, HeadState::Normal { .. })
        });

        assert!(app.view.commit_message.is_empty());
        let toast = app.view.toast.as_ref().expect("toast after commit");
        assert_eq!(toast.kind, ToastKind::Info);
        assert!(toast.message.starts_with("已提交 "));
        assert!(toast.message.contains(" 到 "));
        assert_eq!(
            crate::git::test_support::latest_commit_subject(dir.path()).as_deref(),
            Some("test: first")
        );

        if let Some(session) = &app.repo {
            session.handle.shutdown();
        }
    }

    #[test]
    fn offscreen_stage_commit_loop_unborn_repo() {
        let dir = crate::git::test_support::repo_unborn();
        let session = GitGApp::open_session(dir.path()).unwrap();
        let mut app = GitGApp {
            repo: Some(session),
            view: ViewState::default(),
        };
        let mut target = test_target();
        let mut ctx = Context::new(Theme::dark());

        wait_for_snapshot(&mut ctx, &mut target, &mut app, |snapshot| {
            matches!(snapshot.head, HeadState::Unborn) && !snapshot.entries.is_empty()
        });

        let path = PathBuf::from("first.txt");
        app.repo
            .as_ref()
            .unwrap()
            .handle
            .stage(path.clone());
        wait_for_snapshot(&mut ctx, &mut target, &mut app, |snapshot| {
            snapshot
                .entries
                .iter()
                .any(|entry| entry.staged.is_some())
        });

        app.view.commit_message = "test: first".to_string();
        // Unborn + staged + message 必须启用，以便进行首次提交。
        if let Some(snapshot) = app.repo.as_ref().and_then(|session| session.snapshot.as_ref()) {
            assert_eq!(
                commit_button_state(snapshot, &app.view.commit_message),
                Ok(())
            );
        }
        assert!(app.submit_commit());

        wait_for_snapshot(&mut ctx, &mut target, &mut app, |snapshot| {
            snapshot.entries.is_empty()
                && matches!(snapshot.head, HeadState::Normal { ref oid, .. } if !oid.is_empty())
        });

        assert!(app.view.commit_message.is_empty());
        let toast = app.view.toast.as_ref().expect("toast after first commit");
        assert_eq!(toast.kind, ToastKind::Info);
        assert!(toast.message.starts_with("已提交 "));
        assert_eq!(
            crate::git::test_support::latest_commit_subject(dir.path()).as_deref(),
            Some("test: first")
        );

        if let Some(session) = &app.repo {
            session.handle.shutdown();
        }
    }

    #[test]
    fn offscreen_ctrl_enter_submits_when_ready() {
        let dir = crate::git::test_support::repo_with_unstaged_change();
        let session = GitGApp::open_session(dir.path()).unwrap();
        let mut app = GitGApp {
            repo: Some(session),
            view: ViewState::default(),
        };
        let mut target = test_target();
        let mut ctx = Context::new(Theme::dark());

        wait_for_snapshot(&mut ctx, &mut target, &mut app, |snapshot| {
            snapshot
                .entries
                .iter()
                .any(|entry| entry.unstaged.is_some())
        });
        app.repo
            .as_ref()
            .unwrap()
            .handle
            .stage(PathBuf::from("tracked.txt"));
        wait_for_snapshot(&mut ctx, &mut target, &mut app, |snapshot| {
            snapshot
                .entries
                .iter()
                .any(|entry| entry.staged.is_some())
        });

        app.view.commit_message = "test: shortcut".to_string();
        ctx.input.push_shortcut(Shortcut::new(Key::Enter).ctrl());
        ctx.frame(&mut target, &mut app);
        wait_for_snapshot(&mut ctx, &mut target, &mut app, |snapshot| {
            snapshot.entries.is_empty()
        });
        assert!(app.view.commit_message.is_empty());
        assert_eq!(
            crate::git::test_support::latest_commit_subject(dir.path()).as_deref(),
            Some("test: shortcut")
        );

        if let Some(session) = &app.repo {
            session.handle.shutdown();
        }
    }
    #[test]
    fn relative_time_boundaries() {
        let now = 1_700_000_000;
        assert_eq!(relative_time(now, now), "刚刚");
        assert_eq!(relative_time(now, now - 59), "刚刚");
        assert_eq!(relative_time(now, now - 60), "1 分钟前");
        assert_eq!(relative_time(now, now - 59 * 60), "59 分钟前");
        assert_eq!(relative_time(now, now - 3_600), "1 小时前");
        assert_eq!(relative_time(now, now - 86_400), "1 天前");
        assert_eq!(relative_time(now, now - 29 * 86_400), "29 天前");
        assert_eq!(relative_time(40 * 86_400, 0), "1970-01-01");
        assert_eq!(relative_time(now + 40 * 86_400, now), "2023-11-14");
    }

    fn graph_row(hash: &str) -> GraphRow {
        GraphRow {
            hash: hash.to_string(),
            subject: "subject".to_string(),
            author: "Test".to_string(),
            time: 0,
            parents: Vec::new(),
            refs: Vec::new(),
            lane: 0,
            edges: Vec::new(),
        }
    }

    #[test]
    fn selected_commit_repairs_to_head_or_clears() {
        let mut view = ViewState::default();
        let rows = vec![graph_row("aaa")];
        repair_selected_commit(&mut view, &rows);
        assert_eq!(view.selected_commit.as_deref(), Some("aaa"));
        view.selected_commit = Some("bbb".to_string());
        repair_selected_commit(&mut view, &rows);
        assert_eq!(view.selected_commit.as_deref(), Some("aaa"));
        repair_selected_commit(&mut view, &[]);
        assert!(view.selected_commit.is_none());
    }

    fn wait_for_graph(
        ctx: &mut Context,
        target: &mut Offscreen,
        app: &mut GitGApp,
        mut done: impl FnMut(&RepoSession) -> bool,
    ) {
        for _ in 0..200 {
            ctx.frame(target, app);
            let ready = app
                .repo
                .as_ref()
                .is_some_and(|session| !session.graph_loading && done(session));
            if ready {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("graph condition not reached in time");
    }

    #[test]
    fn offscreen_graph_shows_merge_history_and_selects_head() {
        let dir = crate::git::test_support::repo_with_merge_graph();
        let session = GitGApp::open_session(dir.path()).unwrap();
        let mut app = GitGApp {
            repo: Some(session),
            view: ViewState::default(),
        };
        let mut target = test_target();
        let mut ctx = Context::new(Theme::dark());

        wait_for_graph(&mut ctx, &mut target, &mut app, |session| {
            session.snapshot.is_some() && session.graph.len() == 3
        });

        let session = app.repo.as_ref().unwrap();
        assert_eq!(session.graph.len(), 3);
        let head_hash = session.graph[0].hash.clone();
        assert_eq!(session.graph[0].parents.len(), 2);
        assert!(matches!(
            session.snapshot.as_ref().map(|snapshot| &snapshot.head),
            Some(HeadState::Normal { oid, .. }) if oid == &head_hash
        ));
        assert_eq!(app.view.selected_commit.as_deref(), Some(head_hash.as_str()));

        ctx.frame(&mut target, &mut app);
        if let Some(session) = &app.repo {
            session.handle.shutdown();
        }
    }

    #[test]
    fn offscreen_graph_unborn_shows_empty_placeholder() {
        let dir = crate::git::test_support::repo_unborn();
        let session = GitGApp::open_session(dir.path()).unwrap();
        let mut app = GitGApp {
            repo: Some(session),
            view: ViewState::default(),
        };
        let mut target = test_target();
        let mut ctx = Context::new(Theme::dark());

        wait_for_graph(&mut ctx, &mut target, &mut app, |session| {
            session.snapshot.is_some()
        });
        assert!(app.repo.as_ref().unwrap().graph.is_empty());
        assert!(app.view.selected_commit.is_none());

        ctx.frame(&mut target, &mut app);
        if let Some(session) = &app.repo {
            session.handle.shutdown();
        }
    }

    #[test]
    fn offscreen_graph_click_selects_second_row() {
        let dir = crate::git::test_support::repo_with_merge_graph();
        let session = GitGApp::open_session(dir.path()).unwrap();
        let mut app = GitGApp {
            repo: Some(session),
            view: ViewState::default(),
        };
        let mut target = test_target();
        let mut ctx = Context::new(Theme::dark());

        wait_for_graph(&mut ctx, &mut target, &mut app, |session| {
            session.snapshot.is_some() && session.graph.len() == 3
        });
        let second_hash = app.repo.as_ref().unwrap().graph[1].hash.clone();
        assert_ne!(
            app.repo.as_ref().unwrap().graph[0].hash,
            second_hash
        );

        // 顶栏 38 + 分隔线 = 39；主区从 280 侧边栏 + 1 分隔线 = 281 之后开始。
        // 表头 34 + 分隔线 = 35；第二行中心 = 39 + 35 + 30 + 15。
        let x = 281.0 + 46.0 + 120.0;
        let y = 39.0 + 34.0 + 1.0 + 30.0 + 15.0;
        ctx.input.pointer = Some((x, y));
        ctx.input.pressed = true;
        ctx.frame(&mut target, &mut app);
        ctx.input.pointer = Some((x, y));
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        assert_eq!(app.view.selected_commit.as_deref(), Some(second_hash.as_str()));

        if let Some(session) = &app.repo {
            session.handle.shutdown();
        }
    }
}
