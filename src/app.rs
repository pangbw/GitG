use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use cpui::{App, Appearance, Color, Key, Shortcut, Theme, Ui};

use crate::git::types::{
    CommitDetail, DiffArea, EntryKind, FileDiff, FileStat, GraphRow, HeadState, Job, JobState,
    PullStrategy, PushOptions, PushOutcome, RefKind, RepoMeta, RepoOpState, Snapshot, SyncOp,
    SyncProgress,
};
use crate::git::worker::{EventRx, OpKind, OpOutcome, RepoEvent, RepoHandle};
use crate::git::GitError;

/// toast 保持可见的时长。
pub const TOAST_DURATION: Duration = Duration::from_secs(3);

/// 图视图请求的最近提交数量。
pub const GRAPH_LIMIT: usize = 200;

/// 应用唯一模态遮罩层使用的对话框 key。
pub const MODAL_DIALOG_KEY: &str = "gitg.modal";

/// 轻量级定期重扫回退的间隔。
#[cfg_attr(not(test), allow(dead_code))]
pub const AUTO_RESCAN_INTERVAL: Duration = Duration::from_millis(1500);

/// 当前是否应执行定期轻量重扫。
#[cfg_attr(not(test), allow(dead_code))]
pub fn is_auto_rescan_due(
    now: Instant,
    last_auto: Option<Instant>,
    pending: bool,
    syncing: bool,
    modal_open: bool,
) -> bool {
    if pending || syncing || modal_open {
        return false;
    }
    match last_auto {
        None => true,
        Some(last) => now.saturating_duration_since(last) >= AUTO_RESCAN_INTERVAL,
    }
}

/// 对拖放到窗口上的路径应执行的操作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropAction {
    Open(PathBuf),
    Toast(String),
}

/// 分派拖放的路径：目录作为仓库打开，其他情况显示 toast。
pub fn drop_paths_to_actions(paths: &[PathBuf]) -> Vec<DropAction> {
    paths
        .iter()
        .map(|path| {
            if path.is_dir() {
                DropAction::Open(path.clone())
            } else {
                DropAction::Toast(format!("请拖入仓库文件夹：{}", path.display()))
            }
        })
        .collect()
}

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
    /// 底层原始错误（`code: message`）；主文案只放可读提示，原文放在这里的悬停提示中。
    pub detail: String,
}

impl Toast {
    pub fn info(message: impl Into<String>) -> Self {
        let message = message.into();
        if std::env::var_os("GITG_TRACE_TOAST").is_some() {
            eprintln!("[gitg] toast info {message}");
        }
        Self {
            message,
            kind: ToastKind::Info,
            at: Instant::now(),
            detail: String::new(),
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        let message = message.into();
        // GITG_TRACE_TOAST=1：把 toast 文案打到日志，截图脚本据此校验文案而不是靠肉眼。
        if std::env::var_os("GITG_TRACE_TOAST").is_some() {
            eprintln!("[gitg] toast error {message}");
        }
        Self {
            message,
            kind: ToastKind::Error,
            at: Instant::now(),
            detail: String::new(),
        }
    }

    /// 从 `GitError` 构造错误 toast：可读文案进主文案，`detail` 里的原始错误进悬停提示。
    pub fn git_error(err: &GitError) -> Self {
        let mut toast = Self::error(err.user_message.clone());
        toast.detail = err.detail.clone();
        // 复核用的证据：主文案是中文提示，原始 `code: message` 留在 detail 里。
        if std::env::var_os("GITG_TRACE_TOAST").is_some() && !toast.detail.is_empty() {
            eprintln!("[gitg] toast detail {}", toast.detail);
        }
        toast
    }
}

/// 底部抽屉当前检查的对象。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum CurrentObject {
    Commit { oid: String },
    Change { section: ListSection, path: PathBuf },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiffMode {
    #[default]
    Unified,
    Split,
}

/// 两个内置配色主题。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    /// 夜航：深色外观。
    #[default]
    Night,
    /// 晴昼：浅色外观。
    Day,
}

impl ThemeMode {
    /// 在夜航与晴昼之间切换。
    pub fn toggled(self) -> Self {
        match self {
            ThemeMode::Night => ThemeMode::Day,
            ThemeMode::Day => ThemeMode::Night,
        }
    }

    /// 此模式对应的 CPUI 外观。
    pub fn appearance(self) -> Appearance {
        match self {
            ThemeMode::Night => Appearance::Dark,
            ThemeMode::Day => Appearance::Light,
        }
    }

    /// 显示当前模式的小切换按钮标签。
    pub fn icon(self) -> &'static str {
        match self {
            ThemeMode::Night => "◐",
            ThemeMode::Day => "☀",
        }
    }

    /// 描述切换按钮所执行操作的 tooltip。
    pub fn toggle_tooltip(self) -> &'static str {
        match self {
            ThemeMode::Night => "切换到晴昼（浅色）",
            ThemeMode::Day => "切换到夜航（深色）",
        }
    }
}

/// 标识抽屉当前期望显示的 diff。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DiffKey {
    Commit { oid: String, path: PathBuf },
    Change { section: ListSection, path: PathBuf },
}

/// 活跃索引信号保持有效的时长。
pub const INDEX_ACTIVE_WINDOW: Duration = Duration::from_millis(400);
/// 「index 完成」对勾保持高亮的时长。
pub const INDEX_DONE_WINDOW: Duration = Duration::from_millis(1500);
/// 索引 spinner 至少保持可见的时长。
pub const INDEX_MIN_SPIN: Duration = Duration::from_millis(800);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexIndicatorState {
    Idle,
    Indexing,
    Done,
}

/// 由时间戳推导出的 index 指示器视觉状态。
pub fn index_indicator_state(
    now: Instant,
    active_until: Option<Instant>,
    min_spin_until: Option<Instant>,
    last_done_at: Option<Instant>,
) -> IndexIndicatorState {
    let active =
        active_until.is_some_and(|at| now.saturating_duration_since(at) < INDEX_ACTIVE_WINDOW);
    let spinning = min_spin_until.is_some_and(|until| now < until);
    if active || spinning {
        return IndexIndicatorState::Indexing;
    }
    if last_done_at.is_some_and(|at| now.saturating_duration_since(at) < INDEX_DONE_WINDOW) {
        return IndexIndicatorState::Done;
    }
    IndexIndicatorState::Idle
}

#[derive(Debug, Clone, Copy, Default)]
pub struct IndexIndicator {
    /// 最近一次观察到索引活动的时间。
    pub active_until: Option<Instant>,
    /// spinner 必须保持可见直到此时刻。
    pub min_spin_until: Option<Instant>,
    /// 最近一次索引/snapshot 请求完成的时间。
    pub last_done_at: Option<Instant>,
}

impl IndexIndicator {
    pub fn mark_active(&mut self, now: Instant) {
        let was_active = self
            .active_until
            .is_some_and(|at| now.saturating_duration_since(at) < INDEX_ACTIVE_WINDOW);
        self.active_until = Some(now);
        if !was_active {
            self.min_spin_until = Some(now + INDEX_MIN_SPIN);
        }
    }

    pub fn mark_done(&mut self, now: Instant) {
        self.active_until = None;
        self.last_done_at = Some(now);
    }
}

/// 一个已打开仓库及其 worker 连接。
pub struct RepoSession {
    pub path: PathBuf,
    pub name: String,
    pub handle: RepoHandle,
    pub events: EventRx,
    pub snapshot: Option<Snapshot>,
    /// 当前快照对应的逐文件增删统计。
    pub file_stats: Vec<FileStat>,
    /// 上次发起 stats 请求时所对应的 snapshot generation，用于去重。
    pub last_stats_snapshot_gen: Option<u64>,
    pub graph: Vec<GraphRow>,
    pub graph_loading: bool,
    pub detail: Option<CommitDetail>,
    pub detail_oid: Option<String>,
    pub drawer_file: Option<PathBuf>,
    pub drawer_diff: Option<FileDiff>,
    pub drawer_diff_key: Option<DiffKey>,
    pub active_job: Option<Job>,
    pub worker_dead: bool,
    pub meta: Option<RepoMeta>,
    pub pending_meta: Option<u64>,
    pub graph_has_more: bool,
    pub graph_total: Option<u32>,
    pub index_indicator: IndexIndicator,
    pub syncing: bool,
    /// 当前正在执行的同步操作，用于放置 spinner。
    pub syncing_op: Option<SyncOp>,
    /// 检出/合并/变基/继续/中止等本地操作的可读描述(`syncing_op` 为 None 时)。
    /// 同步条据此显示「检出 main」等,不再把本地操作误标成「同步」+远端目标。
    pub syncing_desc: Option<String>,
    /// 操作运行期间 worker 报告的最新同步进度。
    pub sync_progress: Option<SyncProgress>,
    /// 当 sync bar 显示非快进 push 拒绝时存在。
    pub push_rejected: Option<Option<usize>>,
    /// 是否已经执行过首次冲突自动选择。
    pub conflict_autoselect_done: bool,
    /// `GITG_DEMO_PROGRESS` 注入的计时状态。
    demo_injection: crate::demo::Injection,
}

impl RepoSession {
    /// 请求新的 snapshot 并将 index 指示器标记为活跃。
    pub fn request_snapshot(&mut self) {
        self.handle.snapshot();
        self.index_indicator.mark_active(Instant::now());
    }

    pub fn request_meta(&mut self) {
        self.pending_meta = Some(self.handle.meta());
    }

    /// 收到新快照后请求文件统计；相同 snapshot generation 不重复请求。
    pub fn request_stats_for_snapshot(&mut self, snapshot_gen: u64) {
        if self.last_stats_snapshot_gen == Some(snapshot_gen) {
            return;
        }
        self.last_stats_snapshot_gen = Some(snapshot_gen);
        self.handle.stats();
    }

    /// 显式手动刷新：snapshot、metadata 以及图的第一页。
    pub fn refresh(&mut self) {
        self.graph_loading = true;
        self.request_snapshot();
        self.request_meta();
        self.handle.graph(GRAPH_LIMIT, 0);
    }

    pub fn start_fetch(&mut self) {
        self.syncing = true;
        self.syncing_op = Some(SyncOp::Fetch);
        self.sync_progress = None;
        self.demo_injection.begin(self.syncing_op);
        self.handle.fetch();
    }

    pub fn start_pull(&mut self, strategy: PullStrategy) {
        self.syncing = true;
        self.syncing_op = Some(SyncOp::Pull);
        self.sync_progress = None;
        self.demo_injection.begin(self.syncing_op);
        self.handle.pull(strategy);
    }

    pub fn start_push(&mut self) {
        self.start_push_with(PushOptions {
            force_with_lease: false,
            set_upstream: false,
        });
    }

    pub fn start_push_with(&mut self, opts: PushOptions) {
        self.syncing = true;
        self.syncing_op = Some(SyncOp::Push);
        self.sync_progress = None;
        self.demo_injection.begin(self.syncing_op);
        self.handle.push(opts);
    }

    pub fn start_continue(&mut self) {
        self.syncing = true;
        self.syncing_op = None;
        self.syncing_desc = Some("继续操作".to_string());
        self.sync_progress = None;
        self.demo_injection.begin(self.syncing_op);
        self.handle.continue_op();
    }

    pub fn start_abort(&mut self) {
        self.syncing = true;
        self.syncing_op = None;
        self.syncing_desc = Some("中止操作".to_string());
        self.sync_progress = None;
        self.demo_injection.begin(self.syncing_op);
        self.handle.abort_op();
    }

    pub fn start_checkout(&mut self, branch: &str) {
        self.syncing = true;
        self.syncing_op = None;
        self.syncing_desc = Some(format!("检出 {branch}"));
        self.sync_progress = None;
        self.demo_injection.begin(self.syncing_op);
        self.handle.checkout_branch(branch.to_string());
    }

    pub fn start_merge(&mut self, branch: &str) {
        self.syncing = true;
        self.syncing_op = None;
        self.syncing_desc = Some(format!("合并 {branch}"));
        self.sync_progress = None;
        self.demo_injection.begin(self.syncing_op);
        self.handle.merge(branch.to_string());
    }

    pub fn start_rebase(&mut self, onto: &str) {
        self.syncing = true;
        self.syncing_op = None;
        self.syncing_desc = Some(format!("变基到 {onto}"));
        self.sync_progress = None;
        self.demo_injection.begin(self.syncing_op);
        self.handle.rebase(onto.to_string());
    }

    pub fn start_pull_branch(&mut self, branch: &str) {
        self.syncing = true;
        self.syncing_op = Some(SyncOp::Pull);
        self.sync_progress = None;
        self.demo_injection.begin(self.syncing_op);
        self.handle.pull_branch(branch.to_string());
    }

    pub fn start_push_branch(&mut self, branch: &str, force_with_lease: bool) {
        self.syncing = true;
        self.syncing_op = Some(SyncOp::Push);
        self.sync_progress = None;
        self.demo_injection.begin(self.syncing_op);
        self.handle
            .push_branch(branch.to_string(), force_with_lease);
    }
}

/// 居中显示在应用上方、带半透明遮罩的模态对话框。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Modal {
    FirstPush { branch: String, remote: String },
    ForceWithLease { remote_ahead: Option<usize> },
    /// 中止的目标操作名:「合并」「变基」「Cherry-pick」「Revert」。
    /// 原先是 `rebasing: bool`,Cherry-pick/Revert 进行中会误标「中止合并」。
    AbortOp { op: String },
    /// `label` 是同步条上继续按钮的文字(「继续合并」/「继续变基」/「继续」),
    /// 弹框正文按实际按钮指代,不再按 rebasing 二选一。
    ContinueBlocked { conflicts: usize, label: String },
}

/// 同步操作运行期间 sync bar 显示的进度载荷。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncBarProgress {
    pub op: Option<SyncOp>,
    pub stage: Option<String>,
    pub done: Option<u64>,
    pub total: Option<u64>,
    pub percent: Option<u8>,
}

/// sync bar 显示的状态，按优先级排列。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncBarState {
    None,
    Progress(SyncBarProgress),
    Merge {
        source: String,
        target: String,
        conflicts: usize,
    },
    Rebase {
        source: String,
        target: String,
        step: u32,
        total: Option<u32>,
        conflicts: usize,
    },
    OtherOp {
        label: String,
        conflicts: usize,
        rebasing: bool,
    },
    Rejected {
        branch: String,
        remote_ahead: Option<usize>,
    },
}

/// 根据分支的 upstream 配置决定点击 push 时应执行的操作。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushEntry {
    FirstPush { branch: String, remote: String },
    PushNow,
}

/// 从 snapshot head 获取当前分支名，回退到仓库 metadata。
pub fn current_branch_name(session: &RepoSession) -> Option<String> {
    if let Some(snapshot) = session.snapshot.as_ref()
        && let HeadState::Normal { branch, .. } = &snapshot.head
    {
        return Some(branch.clone());
    }
    if let Some(meta) = &session.meta {
        if let Some(branch) = meta
            .branches
            .iter()
            .find(|branch| branch.is_current && !branch.is_remote)
        {
            return Some(branch.name.clone());
        }
        if let Some(worktree) = meta
            .worktrees
            .iter()
            .find(|worktree| worktree.is_current || worktree.path == session.path)
            && let Some(branch) = worktree.branch.as_deref().filter(|name| !name.is_empty())
        {
            return Some(branch.to_string());
        }
    }
    None
}

/// 当前 worktree/分支的 upstream 目标（如果已配置）。
pub fn current_upstream(session: &RepoSession) -> Option<String> {
    let meta = session.meta.as_ref()?;
    if let Some(worktree) = meta
        .worktrees
        .iter()
        .find(|worktree| worktree.is_current || worktree.path == session.path)
        && let Some(upstream) = worktree
            .upstream
            .as_deref()
            .map(str::trim)
            .filter(|upstream| !upstream.is_empty())
    {
        return Some(upstream.to_string());
    }
    if let Some(branch) = meta
        .branches
        .iter()
        .find(|branch| branch.is_current && !branch.is_remote)
        && let Some(upstream) = branch
            .upstream
            .as_deref()
            .map(str::trim)
            .filter(|upstream| !upstream.is_empty())
    {
        return Some(upstream.to_string());
    }
    None
}

/// 同步进度条中显示的目标。
/// 同步条上显示的目标。统一用远端名：抓取的对象是远端，分支名留在标签字段里。
pub fn sync_target(session: &RepoSession) -> String {
    let upstream = current_upstream(session).unwrap_or_default();
    remote_name(&upstream).unwrap_or_else(|| "origin".to_string())
}

/// 从 `origin/main` 这样的上游名里取出远端名；没有 `/` 或远端名为空时返回 None。
pub fn remote_name(upstream: &str) -> Option<String> {
    let (remote, _) = upstream.split_once('/')?;
    let remote = remote.trim();
    (!remote.is_empty()).then(|| remote.to_string())
}

/// 选择 sync bar 状态，优先级为 progress > merge/rebase > reject > none。
pub fn pick_sync_bar(session: &RepoSession) -> SyncBarState {
    if session.syncing || session.sync_progress.is_some() {
        let progress = match &session.sync_progress {
            Some(progress) => SyncBarProgress {
                op: Some(progress.op),
                stage: Some(progress.stage.clone()),
                done: Some(progress.done),
                total: progress.total,
                percent: progress.percent,
            },
            None => SyncBarProgress {
                op: session.syncing_op,
                stage: None,
                done: None,
                total: None,
                percent: None,
            },
        };
        return SyncBarState::Progress(progress);
    }

    let op_state = session
        .meta
        .as_ref()
        .map(|meta| &meta.op_state)
        .or_else(|| session.snapshot.as_ref().map(|snapshot| &snapshot.op_state));
    let conflicts = session
        .snapshot
        .as_ref()
        .map(|snapshot| snapshot.conflicts.len())
        .unwrap_or(0);
    if let Some(op_state) = op_state {
        match op_state {
            RepoOpState::None => {}
            RepoOpState::Merging { source, target } => {
                return SyncBarState::Merge {
                    source: source.clone(),
                    target: target.clone(),
                    conflicts,
                };
            }
            RepoOpState::Rebasing {
                source,
                target,
                step,
                total,
            } => {
                return SyncBarState::Rebase {
                    source: source.clone(),
                    target: target.clone(),
                    step: *step,
                    total: *total,
                    conflicts,
                };
            }
            RepoOpState::CherryPick { .. } => {
                return SyncBarState::OtherOp {
                    label: "Cherry-pick 中".to_string(),
                    conflicts,
                    rebasing: false,
                };
            }
            RepoOpState::Revert { .. } => {
                return SyncBarState::OtherOp {
                    label: "Revert 中".to_string(),
                    conflicts,
                    rebasing: false,
                };
            }
        }
    }

    if let Some(remote_ahead) = session.push_rejected {
        let branch = current_branch_name(session).unwrap_or_else(|| "HEAD".to_string());
        return SyncBarState::Rejected {
            branch,
            remote_ahead,
        };
    }
    SyncBarState::None
}

/// push 被拒时 sync bar 的文本。`remote` 是推送目标的真实远端名
/// (由 upstream/branch 配置解析,回退 origin),不再写死 "origin"。
pub fn rejected_sync_text(branch: &str, remote_ahead: Option<usize>, remote: &str) -> String {
    match remote_ahead {
        Some(count) => {
            format!("⚠ 推送被拒（非快进）· {remote}/{branch} 有 {count} 个本地没有的提交")
        }
        None => format!("⚠ 推送被拒（非快进）· {remote}/{branch} 远端有新提交"),
    }
}

/// 合并进行中时 sync bar 的文本。
pub fn merge_sync_text(source: &str, target: &str, conflicts: usize) -> String {
    if conflicts > 0 {
        format!(
            "合并中 · {source} → {target} · 还有 {conflicts} 个冲突未解决 — 在外部编辑器解决并标记已解决后，再点『继续合并』"
        )
    } else {
        format!("合并中 · {source} → {target} · 冲突已全部标记为已解决，可以继续")
    }
}

/// rebase 进行中时 sync bar 的文本。
pub fn rebase_sync_text(
    source: &str,
    target: &str,
    step: u32,
    total: Option<u32>,
    conflicts: usize,
) -> String {
    let prefix = match total {
        Some(total) => format!("变基中 {step}/{total} · {source} → {target}"),
        None => format!("变基中 {step} · {source} → {target}"),
    };
    if conflicts > 0 {
        format!("{prefix} · 还有 {conflicts} 个冲突未解决")
    } else {
        format!("{prefix} · 冲突已全部标记为已解决，可以继续")
    }
}

/// 决定 push 时是打开首次 push 对话框还是直接推送。
pub fn push_entry(session: &RepoSession) -> PushEntry {
    let branch = match session.snapshot.as_ref().map(|snapshot| &snapshot.head) {
        Some(HeadState::Normal { branch, .. }) => branch.clone(),
        _ => return PushEntry::PushNow,
    };
    let Some(meta) = session.meta.as_ref() else {
        return PushEntry::PushNow;
    };
    let mut known = false;
    // 首次推送弹框要报真实远端:branch.<name>.remote 配置(BranchInfo.remote),
    // 未配置回退 origin——与引擎 push_branch_impl 的远程解析同口径,不再写死。
    let mut configured_remote: Option<String> = None;
    if let Some(worktree) = meta
        .worktrees
        .iter()
        .find(|worktree| worktree.is_current || worktree.path == session.path)
    {
        known = true;
        if worktree
            .upstream
            .as_deref()
            .is_some_and(|upstream| !upstream.trim().is_empty())
        {
            return PushEntry::PushNow;
        }
    }
    if let Some(info) = meta
        .branches
        .iter()
        .find(|info| !info.is_remote && (info.is_current || info.name == branch))
    {
        known = true;
        if info
            .upstream
            .as_deref()
            .is_some_and(|upstream| !upstream.trim().is_empty())
        {
            return PushEntry::PushNow;
        }
        configured_remote = info.remote.clone();
    }
    if known {
        PushEntry::FirstPush {
            branch,
            remote: configured_remote.unwrap_or_else(|| "origin".to_string()),
        }
    } else {
        PushEntry::PushNow
    }
}

/// 非空侧边栏分区标题提供的批量操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BulkAction {
    StageAll,
    UnstageAll,
}

impl BulkAction {
    pub fn label(self) -> &'static str {
        match self {
            BulkAction::StageAll => "全部暂存",
            BulkAction::UnstageAll => "全部取消",
        }
    }
}

/// 分区的批量标题按钮：仅对至少有一行的 staged/unstaged 显示。
pub fn section_bulk_action(section: ListSection, count: usize) -> Option<BulkAction> {
    if count == 0 {
        return None;
    }
    match section {
        ListSection::Staged => Some(BulkAction::UnstageAll),
        ListSection::Unstaged => Some(BulkAction::StageAll),
        ListSection::Conflict => None,
    }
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

/// 由可点击 ref 徽标打开的浮动菜单。
#[derive(Debug, Clone, PartialEq)]
pub struct BadgeMenuState {
    pub ref_name: String,
    pub kind: RefKind,
    pub anchor_x: f32,
    pub anchor_y: f32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BadgeMenuAction {
    Checkout,
    Pull,
    Push,
    Merge,
    Rebase,
    Fetch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadgeMenuItem {
    pub label: String,
    pub hint: String,
    pub action: BadgeMenuAction,
    pub separator_before: bool,
}

/// 用于 ref 徽标点击的纯菜单模型。
pub fn build_badge_menu(
    ref_name: &str,
    kind: RefKind,
    current_branch: Option<&str>,
    meta: Option<&RepoMeta>,
) -> Vec<BadgeMenuItem> {
    let current = current_branch.unwrap_or("HEAD");
    match kind {
        RefKind::LocalBranch => {
            let branch_info = meta.and_then(|meta| {
                meta.branches
                    .iter()
                    .find(|branch| !branch.is_remote && branch.name == ref_name)
            });
            let has_upstream = branch_info.is_some_and(|info| info.upstream.is_some());
            let pull_hint = if has_upstream {
                format!(
                    "仅快进 · ↓{}",
                    branch_info.and_then(|info| info.behind).unwrap_or(0)
                )
            } else {
                "无上游".to_string()
            };
            let push_hint = if has_upstream {
                format!("↑{}", branch_info.and_then(|info| info.ahead).unwrap_or(0))
            } else {
                "首次设上游".to_string()
            };
            let is_current = current_branch == Some(ref_name);
            let mut items = Vec::new();
            if !is_current {
                items.push(BadgeMenuItem {
                    label: format!("检出 {ref_name}"),
                    hint: String::new(),
                    action: BadgeMenuAction::Checkout,
                    separator_before: false,
                });
            }
            items.push(BadgeMenuItem {
                label: format!("拉取 {ref_name}"),
                hint: pull_hint,
                action: BadgeMenuAction::Pull,
                separator_before: false,
            });
            items.push(BadgeMenuItem {
                label: format!("推送 {ref_name}"),
                hint: push_hint,
                action: BadgeMenuAction::Push,
                separator_before: false,
            });
            if !is_current {
                items.push(BadgeMenuItem {
                    label: format!("合并 {ref_name} 到 {current}"),
                    hint: String::new(),
                    action: BadgeMenuAction::Merge,
                    separator_before: true,
                });
                items.push(BadgeMenuItem {
                    label: format!("把 {current} 变基到 {ref_name}"),
                    hint: String::new(),
                    action: BadgeMenuAction::Rebase,
                    separator_before: false,
                });
            }
            items
        }
        RefKind::Remote => {
            let remote = ref_name
                .split_once('/')
                .map(|(remote, _)| remote)
                .unwrap_or(ref_name);
            vec![
                BadgeMenuItem {
                    label: format!("抓取 {remote}"),
                    hint: String::new(),
                    action: BadgeMenuAction::Fetch,
                    separator_before: false,
                },
                BadgeMenuItem {
                    label: format!("合并 {ref_name} 到 {current}"),
                    hint: String::new(),
                    action: BadgeMenuAction::Merge,
                    separator_before: false,
                },
                BadgeMenuItem {
                    label: format!("把 {current} 变基到 {ref_name}"),
                    hint: String::new(),
                    action: BadgeMenuAction::Rebase,
                    separator_before: false,
                },
            ]
        }
        RefKind::Head | RefKind::Tag => Vec::new(),
    }
}

/// 在活动会话上执行徽标菜单操作。
pub fn execute_badge_action(session: &mut RepoSession, action: BadgeMenuAction, ref_name: &str) {
    match action {
        BadgeMenuAction::Checkout => session.start_checkout(ref_name),
        BadgeMenuAction::Pull => session.start_pull_branch(ref_name),
        BadgeMenuAction::Push => session.start_push_branch(ref_name, false),
        BadgeMenuAction::Merge => session.start_merge(ref_name),
        BadgeMenuAction::Rebase => session.start_rebase(ref_name),
        BadgeMenuAction::Fetch => session.start_fetch(),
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
    pub current_object: Option<CurrentObject>,
    pub drawer_height: f32,
    pub drawer_collapsed: bool,
    pub diff_mode: DiffMode,
    pub commit_file: Option<PathBuf>,
    pub pull_menu_open: bool,
    pub pull_strategy: PullStrategy,
    pub modal: Option<Modal>,
    pub badge_menu: Option<BadgeMenuState>,
    /// 上一帧指针悬停的仓库标签页。
    pub hover_repo_tab: Option<usize>,
    /// 当前活动配色主题。
    pub theme: ThemeMode,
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
            current_object: None,
            drawer_height: 272.0,
            drawer_collapsed: false,
            diff_mode: DiffMode::Unified,
            commit_file: None,
            pull_menu_open: false,
            pull_strategy: PullStrategy::Merge,
            modal: None,
            badge_menu: None,
            hover_repo_tab: None,
            theme: ThemeMode::Night,
        }
    }
}

/// 窗口参数诊断键：(宽, 高, scale_factor×100, zoom×100, 显示器矩形)。
pub type DiagKey = (i32, i32, i32, i32, Option<(i32, i32, i32)>);

#[derive(Default)]
pub struct GitGApp {
    pub repos: Vec<RepoSession>,
    pub active: usize,
    pub view: ViewState,
    pub recent: Vec<PathBuf>,
    pub recent_path: Option<PathBuf>,
    pub last_focused: Option<bool>,
    /// 上次推送给 CPUI 的主题，以便仅在变化时应用。
    pub applied_theme: Option<ThemeMode>,
    /// 最近一次打印视图诊断时看到的窗口参数。
    pub last_diag_key: Option<DiagKey>,
    /// 显式请求的界面缩放（--zoom / GITG_ZOOM）；None 表示 1.0。
    pub requested_zoom: Option<f32>,
    /// 是否已经调用过 set_zoom（保证只调一次）。
    pub zoom_applied: bool,
    /// 缩放来源（flag / env / default），仅用于启动日志。
    pub zoom_source: Option<&'static str>,
    /// 显式请求的窗口初始逻辑尺寸（--size / GITG_SIZE）；None 表示使用 main.rs 的默认尺寸。
    pub requested_size: Option<(f32, f32)>,
    /// 是否已经调用过 set_window_size（保证只调一次）。
    pub size_applied: bool,
    /// 尺寸来源（flag / env / default），仅用于启动日志。
    pub size_source: Option<&'static str>,
    /// 是否已经对默认尺寸做过工作区收缩（只做一次）。
    pub size_clamped: bool,
    /// 实际交给 set_zoom 的值，仅用于启动日志区分显式与自适应。
    pub applied_zoom: Option<f32>,
    /// T20 诊断：zoom 下发时刻（+ms）与首次拿到 window_monitor 的时刻（+ms）。
    pub diag_zoom_at_ms: Option<u64>,
    pub diag_monitor_at_ms: Option<u64>,
    /// 为了等 monitor 就绪已经跳过的帧数；超过上限就不再等，避免窗口永远不出现。
    pub zoom_wait_frames: u32,
    /// T20 第二层探针：上一次量到的 outer 位置/尺寸，用于去重。
    pub last_placement: Option<(i32, i32, u32, u32)>,
    /// 探针已经跑了多少帧。
    pub probe_frames: u32,
    /// 补救只跑一次：窗口出现的那一帧。
    pub probe_window_seen: Option<()>,
}

impl GitGApp {
    /// 打开作为第一个 CLI 参数传入的仓库（如果有）。
    pub fn from_args() -> Self {
        boot_ms();
        let recent_path = crate::recent::recent_file_path();
        let mut app = Self {
            recent: crate::recent::load_recent(&recent_path),
            recent_path: Some(recent_path),
            ..Self::default()
        };
        // args_os：非 UTF-8 参数（Windows 拖放/资源管理器可能传）静默丢弃，
        // 不让 std::env::args() 在启动即崩。
        let args: Vec<String> = std::env::args_os()
            .skip(1)
            .filter_map(|arg| arg.into_string().ok())
            .collect();
        let env_zoom = std::env::var("GITG_ZOOM").ok();
        let (zoom, source) = parse_zoom_setting(&args, env_zoom.as_deref());
        app.requested_zoom = Some(zoom);
        app.zoom_source = Some(source);
        let env_size = std::env::var("GITG_SIZE").ok();
        let (size, size_source) = parse_size_setting(&args, env_size.as_deref());
        app.requested_size = size;
        app.size_source = Some(size_source);
        if let Some(argument) = first_positional_arg(&args) {
            let path = PathBuf::from(argument);
            if let Err(err) = app.open_repo(&path) {
                app.view.toast = Some(Toast::git_error(&err));
            }
        }
        app
    }

    pub fn current(&self) -> Option<&RepoSession> {
        self.repos.get(self.active)
    }

    pub fn current_mut(&mut self) -> Option<&mut RepoSession> {
        self.repos.get_mut(self.active)
    }

    pub fn has_repo(&self) -> bool {
        self.current().is_some()
    }

    /// 打开仓库并启动其 worker，请求 snapshot、图数据与 meta。
    pub fn open_session(path: &Path) -> Result<RepoSession, crate::git::GitError> {
        let (handle, events) = crate::git::open_repo_worker(path)?;
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let name = canonical
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("repository")
            .to_string();
        let mut session = RepoSession {
            path: canonical,
            name,
            handle,
            events,
            snapshot: None,
            file_stats: Vec::new(),
            last_stats_snapshot_gen: None,
            graph: Vec::new(),
            graph_loading: true,
            detail: None,
            detail_oid: None,
            drawer_file: None,
            drawer_diff: None,
            drawer_diff_key: None,
            active_job: None,
            worker_dead: false,
            meta: None,
            pending_meta: None,
            graph_has_more: false,
            graph_total: None,
            index_indicator: IndexIndicator::default(),
            syncing: false,
            syncing_op: None,
            syncing_desc: None,
            sync_progress: None,
            push_rejected: None,
            conflict_autoselect_done: false,
            demo_injection: crate::demo::Injection::default(),
        };
        session.request_snapshot();
        session.handle.graph(GRAPH_LIMIT, 0);
        session.request_meta();
        Ok(session)
    }

    /// 在新会话或现有会话中打开 `path` 并将其设为活动。
    pub fn open_repo(&mut self, path: &Path) -> Result<usize, crate::git::GitError> {
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if let Some(index) = self
            .repos
            .iter()
            .position(|session| session.path == canonical)
        {
            self.activate_repo(index);
            self.remember_recent(&canonical);
            return Ok(index);
        }
        let session = Self::open_session(path)?;
        let session_path = session.path.clone();
        self.repos.push(session);
        let index = self.repos.len() - 1;
        self.active = index;
        self.view.badge_menu = None;
        self.remember_recent(&session_path);
        Ok(index)
    }

    fn remember_recent(&mut self, path: &Path) {
        crate::recent::push_recent(&mut self.recent, path);
        if let Some(file) = &self.recent_path {
            let _ = crate::recent::save_recent(file, &self.recent);
        }
    }

    /// 从最近列表中移除路径（并持久化该变更）。
    pub fn remove_recent(&mut self, path: &Path) {
        if crate::recent::remove_recent(&mut self.recent, path)
            && let Some(file) = &self.recent_path
        {
            let _ = crate::recent::save_recent(file, &self.recent);
        }
    }

    /// 关闭位于 `index` 的仓库会话，并关闭其 worker。
    pub fn close_repo(&mut self, index: usize) {
        if index >= self.repos.len() {
            return;
        }
        let was_active = index == self.active;
        let session = self.repos.remove(index);
        session.handle.shutdown();
        self.view.badge_menu = None;
        self.view.hover_repo_tab = None;
        if self.repos.is_empty() {
            self.active = 0;
            self.reset_repo_selection();
            return;
        }
        if index < self.active {
            self.active -= 1;
        } else if was_active {
            self.active = self.active.min(self.repos.len() - 1);
            // m5:活动仓库换了,全局 ViewState 里指向旧仓库的选中/抽屉键必须重置。
            self.reset_repo_selection();
            if let Some(session) = self.repos.get_mut(self.active)
                && !session.worker_dead
                && session.pending_meta.is_none()
                && !session.syncing
            {
                session.request_snapshot();
                session.request_meta();
            }
        }
    }

    /// m5:ViewState 是全局的——切换/关闭仓库后,`selected`/`focus`/`hover`/
    /// `selected_commit`/`current_object`/`commit_file` 还指向旧仓库的行与 oid。
    /// 不重置时 `sync_drawer_requests` 会把旧仓库的 commit_detail 发给新仓库的
    /// worker,B 的界面弹出关于 A 提交的错误 toast,列表高亮着 A 的行。
    fn reset_repo_selection(&mut self) {
        self.view.selected = None;
        self.view.focus = None;
        self.view.hover = None;
        self.view.selected_commit = None;
        self.view.current_object = None;
        self.view.commit_file = None;
        // 模态框也是针对旧仓库开的(确认时作用于 current()),一并关掉。
        self.view.modal = None;
    }

    /// 当选中的主题变化时将其应用到 CPUI。
    fn apply_theme(&mut self, ui: &mut Ui<'_>) {
        if self.applied_theme != Some(self.view.theme) {
            // 与 main.rs 的 Options::themes 共用同一份定制主题：首帧若直接
            // set_themes(Theme::light(), Theme::dark()) 会把启动时调好的
            // muted_foreground / disabled_opacity 重置回 CPUI 默认。
            let (light, dark) = tuned_themes();
            ui.set_themes(light, dark);
            ui.set_appearance(self.view.theme.appearance());
            self.applied_theme = Some(self.view.theme);
        }
    }

    fn handle_dropped_files(&mut self, ui: &mut Ui<'_>) {
        let dropped = ui.dropped_files().to_vec();
        // 与 CLI/文件对话框路径统一:错误走 Toast::git_error(可读文案 + detail
        // 悬停原文),不再吞掉 GitError 一律误报「不是 Git 仓库」;多路径失败
        // 合并为一条(旧行为循环里逐条覆盖,只剩最后一条)。
        let mut first_toast: Option<Toast> = None;
        let mut failed = 0usize;
        for action in drop_paths_to_actions(&dropped) {
            match action {
                DropAction::Open(path) => {
                    if let Err(err) = self.open_repo(&path) {
                        failed += 1;
                        if first_toast.is_none() {
                            first_toast = Some(Toast::git_error(&err));
                        }
                    }
                }
                DropAction::Toast(message) => {
                    failed += 1;
                    if first_toast.is_none() {
                        first_toast = Some(Toast::error(message));
                    }
                }
            }
        }
        if let Some(mut toast) = first_toast {
            if failed > 1 {
                toast.message = format!("{}（{} 项失败）", toast.message, failed);
            }
            self.view.toast = Some(toast);
        }
    }

    /// 窗口重新获得焦点时重扫每个已打开仓库。
    fn rescan_on_focus(&mut self) {
        for session in &mut self.repos {
            if session.worker_dead
                || session.syncing
                || session.active_job.is_some()
                || session.pending_meta.is_some()
            {
                continue;
            }
            session.handle.snapshot();
            session.request_meta();
        }
    }

    /// 切换活动仓库，刷新其 snapshot 和 meta。
    pub fn activate_repo(&mut self, index: usize) {
        if index >= self.repos.len() || index == self.active {
            return;
        }
        self.active = index;
        self.view.badge_menu = None;
        // m5:同上——切到新仓库,旧仓库的选中/抽屉键/模态框全部重置。
        self.reset_repo_selection();
        let Some(session) = self.repos.get_mut(index) else {
            return;
        };
        if session.worker_dead {
            return;
        }
        session.file_stats.clear();
        session.last_stats_snapshot_gen = None;
        session.request_snapshot();
        session.request_meta();
        if session.graph.is_empty() {
            session.graph_loading = true;
            session.handle.graph(GRAPH_LIMIT, 0);
        }
    }

    /// UI-05 门控：提交文本域拥有键盘焦点时为 true。
    pub fn is_editing(&self) -> bool {
        self.view.commit_input_focused
    }

    /// 通过与提交按钮相同的路径发送提交请求。
    pub fn submit_commit(&mut self) -> bool {
        let Self {
            repos,
            active,
            view,
            ..
        } = self;
        let Some(session) = repos.get(*active) else {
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

    /// 关闭已打开的模态框，不执行任何操作。
    pub fn cancel_modal(&mut self) {
        self.view.modal = None;
    }

    /// 确认已打开的模态框，应用其主要操作。
    pub fn confirm_modal(&mut self) {
        let Some(modal) = self.view.modal.clone() else {
            return;
        };
        self.view.modal = None;
        match modal {
            Modal::ContinueBlocked { .. } => {}
            Modal::FirstPush { .. } => {
                if let Some(session) = self.current_mut() {
                    session.start_push_with(PushOptions {
                        force_with_lease: false,
                        set_upstream: true,
                    });
                }
            }
            Modal::ForceWithLease { .. } => {
                if let Some(session) = self.current_mut() {
                    session.start_push_with(PushOptions {
                        force_with_lease: true,
                        set_upstream: false,
                    });
                }
            }
            Modal::AbortOp { .. } => {
                if let Some(session) = self.current_mut() {
                    session.start_abort();
                }
            }
        }
    }

    fn process_events(&mut self) {
        let Self {
            repos,
            active,
            view,
            ..
        } = self;
        let active_index = *active;

        for (index, session) in repos.iter_mut().enumerate() {
            let is_active = index == active_index;
            while let Some(event) = session.events.try_recv() {
                match event {
                    RepoEvent::Snapshot { r#gen, snapshot } => {
                        let old_head = session.snapshot.as_ref().map(|old| old.head.clone());
                        let head_changed =
                            old_head.as_ref().is_some_and(|head| head != &snapshot.head);
                        let head_state = snapshot.head.clone();
                        let conflict_paths: Vec<PathBuf> = snapshot
                            .conflicts
                            .iter()
                            .map(|conflict| conflict.path.clone())
                            .collect();
                        session.snapshot = Some(snapshot);
                        session.request_stats_for_snapshot(r#gen);
                        session.index_indicator.mark_done(Instant::now());
                        if conflict_paths.is_empty() {
                            session.conflict_autoselect_done = false;
                        }
                        if is_active {
                            let rows = session
                                .snapshot
                                .as_ref()
                                .map(flatten_rows)
                                .unwrap_or_default();
                            repair_view_rows(view, &rows);
                            repair_current_object(view, &rows);
                            if view.current_object.is_none()
                                && let HeadState::Normal { oid, .. } = &head_state
                            {
                                view.current_object =
                                    Some(CurrentObject::Commit { oid: oid.clone() });
                            }
                            if let Some(first_conflict) = conflict_paths.first()
                                && !session.conflict_autoselect_done
                            {
                                let eligible = matches!(
                                    view.current_object,
                                    None | Some(CurrentObject::Commit { .. })
                                );
                                if eligible && view.selected.is_none() {
                                    view.selected = Some(RowKey {
                                        section: ListSection::Conflict,
                                        path: first_conflict.clone(),
                                    });
                                    view.current_object = Some(CurrentObject::Change {
                                        section: ListSection::Conflict,
                                        path: first_conflict.clone(),
                                    });
                                }
                                session.conflict_autoselect_done = true;
                            }
                        }
                        if head_changed {
                            if is_active {
                                view.badge_menu = None;
                            }
                            session.graph_loading = true;
                            session.handle.graph(GRAPH_LIMIT, 0);
                            session.request_meta();
                        }
                    }
                    RepoEvent::Graph { page, .. } => {
                        let (commits, has_more, total) = match page {
                            Ok(page) => (page.commits, page.has_more, page.total),
                            Err(_) => (Vec::new(), false, None),
                        };
                        session.graph = commits;
                        session.graph_has_more = has_more;
                        session.graph_total = total;
                        session.graph_loading = false;
                        if is_active {
                            repair_selected_commit(view, &session.graph);
                            let commit_missing = matches!(
                                &view.current_object,
                                Some(CurrentObject::Commit { oid })
                                    if !session.graph.iter().any(|row| row.hash == *oid)
                            );
                            if commit_missing {
                                view.current_object = view
                                    .selected_commit
                                    .clone()
                                    .map(|oid| CurrentObject::Commit { oid });
                            }
                            if view.current_object.is_none()
                                && let Some(oid) = &view.selected_commit
                            {
                                view.current_object =
                                    Some(CurrentObject::Commit { oid: oid.clone() });
                            }
                        }
                    }
                    RepoEvent::Meta { result, .. } => {
                        session.pending_meta = None;
                        match result {
                            Ok(meta) => session.meta = Some(meta),
                            // m6:与 diff 家族同口径——后台仓库的刷新错误不打断
                            // 前台提示(view.toast 是全局单槽,后到者覆盖)。
                            Err(err) => {
                                if is_active {
                                    view.toast = Some(Toast::git_error(&err));
                                }
                            }
                        }
                    }
                    RepoEvent::SyncProgress(progress) => {
                        session.sync_progress = Some(progress);
                    }
                    RepoEvent::CommitDetail { oid, result, .. } => {
                        let active = is_active
                            && matches!(
                                &view.current_object,
                                Some(CurrentObject::Commit { oid: current }) if current == &oid
                            )
                            && session.detail_oid.as_deref() == Some(oid.as_str());
                        if active {
                            match result {
                                Ok(detail) => session.detail = Some(detail),
                                Err(err) => {
                                    session.detail = None;
                                    view.toast = Some(Toast::git_error(&err));
                                }
                            }
                        }
                    }
                    RepoEvent::CommitDiff {
                        oid, path, result, ..
                    } => {
                        let key = diff_key_for_commit(&oid, &path);
                        let active = is_active
                            && matches!(
                                &view.current_object,
                                Some(CurrentObject::Commit { oid: current }) if current == &oid
                            )
                            && view.commit_file.as_ref() == Some(&path)
                            && diff_key_matches(session.drawer_diff_key.as_ref(), &key);
                        if active {
                            match result {
                                Ok(diff) => {
                                    session.drawer_file = Some(path);
                                    session.drawer_diff = Some(diff);
                                }
                                Err(err) => {
                                    session.drawer_diff = None;
                                    view.toast = Some(Toast::git_error(&err));
                                }
                            }
                        }
                    }
                    RepoEvent::Diff {
                        path, area, result, ..
                    } => {
                        let section = section_for_diff_area(area);
                        let key = diff_key_for_change(section, &path);
                        let active = is_active
                            && matches!(
                                &view.current_object,
                                Some(CurrentObject::Change { section: current_section, path: current_path })
                                    if *current_section == section && *current_path == path
                            )
                            && diff_key_matches(session.drawer_diff_key.as_ref(), &key);
                        if active {
                            match result {
                                Ok(diff) => {
                                    session.drawer_file = Some(path);
                                    session.drawer_diff = Some(diff);
                                }
                                Err(err) => {
                                    session.drawer_diff = None;
                                    view.toast = Some(Toast::git_error(&err));
                                }
                            }
                        }
                    }
                    RepoEvent::Stats { result, .. } => match result {
                        // m4:stats 是独立的索引读取,不与快照 gen 绑定——极端交错下
                        // 可能出现「T 时刻的快照 + T+δ 时刻的统计」的瞬态不一致
                        // (下次刷新自愈)。绑定快照 gen 需改事件协议,权衡后记录在
                        // REVIEW-2027-01-02.md,暂不实现。
                        Ok(stats) => session.file_stats = stats,
                        Err(_) => session.file_stats.clear(),
                    },
                    RepoEvent::Job(job) => {
                        let now = Instant::now();
                        if job.state == JobState::Finished {
                            session.active_job = None;
                            session.syncing = false;
                            session.syncing_op = None;
                            session.syncing_desc = None;
                            session.sync_progress = None;
                            session.index_indicator.last_done_at = Some(now);
                        } else {
                            session.active_job = Some(job);
                            // 同步类 job（抓取/拉取/推送等）不点亮索引指示器：
                            // syncing/syncing_op 已表明身份，索引指示器只留给
                            // request_snapshot / stats 这类真索引请求。
                        }
                    }
                    RepoEvent::Error(err) => {
                        // m6:同 Meta 错误口径——只报前台仓库。
                        if is_active {
                            view.toast = Some(Toast::git_error(&err));
                        }
                    }
                    RepoEvent::OpFinished { op, result, .. } => {
                        // 写操作后续的自动快照复用当前 generation，允许重新请求 stats。
                        if result.is_ok() {
                            session.last_stats_snapshot_gen = None;
                        }
                        session.syncing = false;
                        session.syncing_op = None;
                        session.syncing_desc = None;
                        session.sync_progress = None;
                        session.request_meta();
                        match (op, result) {
                            (OpKind::Commit, Ok(OpOutcome::Commit { oid })) => {
                                if is_active {
                                    view.commit_message.clear();
                                    let target = match session
                                        .snapshot
                                        .as_ref()
                                        .map(|snapshot| &snapshot.head)
                                    {
                                        Some(HeadState::Normal { branch, .. }) => branch.clone(),
                                        Some(HeadState::Detached { .. })
                                        | Some(HeadState::Unborn)
                                        | None => "HEAD".to_string(),
                                    };
                                    let short: String = oid.chars().take(7).collect();
                                    view.toast = Some(Toast::info(format!(
                                        "已提交 {short} 到 {target}（未运行 Git hooks）"
                                    )));
                                }
                            }
                            (OpKind::Push | OpKind::PushBranch, Ok(OpOutcome::Push(outcome))) => {
                                match outcome {
                                    PushOutcome::Pushed | PushOutcome::UpToDate => {
                                        session.push_rejected = None;
                                    }
                                    PushOutcome::RejectedNonFastForward { remote_ahead } => {
                                        session.push_rejected = Some(remote_ahead);
                                    }
                                }
                            }
                            (OpKind::Fetch | OpKind::Pull | OpKind::PullBranch, Ok(_outcome)) => {
                                session.push_rejected = None;
                            }
                            (op, Ok(_outcome)) => {
                                if is_active
                                    && matches!(op, OpKind::Stage | OpKind::Unstage)
                                    && let Some(snapshot) = &session.snapshot
                                {
                                    let rows = flatten_rows(snapshot);
                                    if let Some(focus) = view.focus.as_ref() {
                                        view.selected = space_target_after_stage(&rows, focus);
                                        view.current_object = current_object_from_selection(view);
                                    }
                                }
                            }
                            (_, Err(err)) => {
                                // m6:后台仓库的写失败不打断前台提示(与上方
                                // Commit 成功提示的 is_active 门控同口径)。
                                if is_active {
                                    view.toast = Some(Toast::git_error(&err));
                                }
                            }
                        }
                    }
                }
            }

            if session.events.is_disconnected() || session.handle.is_closed() {
                if !session.worker_dead {
                    session.worker_dead = true;
                    // UX#7:断连不再是死路——给前台仓库一条带出口的提示
                    // (旧行为:两处「仓库连接已断开」展示后无任何动作入口,
                    // F5 也被 !worker_dead 守卫吞掉)。
                    if is_active {
                        view.toast = Some(Toast::error(format!(
                            "「{}」的仓库连接已断开，请关闭该标签后重新打开",
                            session.name
                        )));
                    }
                }
                session.active_job = None;
            }
        }
    }

    fn sync_drawer_requests(&mut self) {
        let Self {
            repos,
            active,
            view,
            ..
        } = self;
        let Some(session) = repos.get_mut(*active) else {
            return;
        };
        if session.worker_dead {
            return;
        }

        match view.current_object.clone() {
            Some(CurrentObject::Commit { oid }) => {
                if session.detail_oid.as_deref() != Some(oid.as_str()) {
                    session.detail = None;
                    session.detail_oid = Some(oid.clone());
                    session.drawer_diff = None;
                    session.drawer_diff_key = None;
                    session.drawer_file = None;
                    session.handle.commit_detail(oid);
                    return;
                }

                match &session.detail {
                    Some(detail) => {
                        let file_valid = view
                            .commit_file
                            .as_ref()
                            .is_some_and(|path| detail.files.iter().any(|file| file.path == *path));
                        if !file_valid {
                            view.commit_file = detail.files.first().map(|file| file.path.clone());
                        }
                        session.drawer_file = view.commit_file.clone();
                        match view.commit_file.clone() {
                            Some(path) => {
                                let key = diff_key_for_commit(&oid, &path);
                                if session.drawer_diff_key.as_ref() != Some(&key) {
                                    session.drawer_diff_key = Some(key);
                                    session.drawer_diff = None;
                                    session.handle.commit_diff(oid.clone(), path);
                                }
                            }
                            None => {
                                session.drawer_diff = None;
                                session.drawer_diff_key = None;
                            }
                        }
                    }
                    None => {
                        session.drawer_diff = None;
                        session.drawer_diff_key = None;
                    }
                }
            }
            Some(CurrentObject::Change { section, path }) => {
                if session.detail.is_some() || session.detail_oid.is_some() {
                    session.detail = None;
                    session.detail_oid = None;
                }
                let key = diff_key_for_change(section, &path);
                if session.drawer_diff_key.as_ref() != Some(&key) {
                    session.drawer_diff_key = Some(key);
                    session.drawer_diff = None;
                    session.drawer_file = Some(path.clone());
                    session.handle.diff(path, diff_area_for_section(section));
                }
            }
            None => {
                session.detail = None;
                session.detail_oid = None;
                session.drawer_file = None;
                session.drawer_diff = None;
                session.drawer_diff_key = None;
            }
        }
    }

    fn handle_keyboard(&mut self, ui: &mut Ui<'_>) {
        if self.view.modal.is_some() {
            if ui.take_key(Key::Escape) {
                self.cancel_modal();
                ui.close_dialog(MODAL_DIALOG_KEY);
            }
            // Enter 不再在 app 层无条件劫持成确认:对话框里聚焦的按钮自己原生
            // 激活(Space/Enter),确认按钮在打开时被 focus_on_open 提名为默认
            // 焦点(见 ui/modal.rs)。旧行为 take_key(Enter) 在按钮看到键之前
            // 就吞掉它,键盘用户 Tab 到「取消」按 Enter 也会执行确认——
            // force-with-lease/中止这类危险操作是实打实的误触。
            return;
        }
        if self.view.badge_menu.is_some() && ui.take_key(Key::Escape) {
            self.view.badge_menu = None;
            return;
        }
        if ui.take_key(Key::Escape) {
            if self.is_editing() {
                ui.clear_focus();
                self.view.commit_input_focused = false;
            } else {
                self.view.selected = None;
                self.view.current_object =
                    escape_current_object(self.view.selected_commit.as_deref());
            }
            return;
        }

        let commit_shortcut = Shortcut::new(Key::Enter).ctrl();
        if ui.input().shortcuts.contains(&commit_shortcut) {
            // 也捕获 Enter，以免获得焦点的文本域同时插入换行。
            ui.take_key(Key::Enter);
            self.submit_commit();
        }

        // 即使提交文本域拥有焦点，手动刷新仍然有效。
        if (ui.take_key(Key::F5) || ui.shortcut_pressed(Shortcut::new('r').ctrl()))
            && let Some(session) = self.current_mut()
            && !session.worker_dead
        {
            session.refresh();
        }

        if self.is_editing() {
            return;
        }

        let Some(session) = self.current() else {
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
            self.view.current_object = current_object_from_selection(&self.view);
        }
        if previous_row {
            self.view.selected = move_selection(&rows, self.view.selected.as_ref(), -1);
            self.view.current_object = current_object_from_selection(&self.view);
        }

        if ui.take_key(Key::Down) {
            self.view.focus = move_focus(&rows, self.view.focus.as_ref(), 1);
        }
        if ui.take_key(Key::Up) {
            self.view.focus = move_focus(&rows, self.view.focus.as_ref(), -1);
        }

        // UX#8:Space 两种情况都要有反馈——无焦点环时告诉用户怎么建;
        // 冲突行给出下一步(与 merge_sync_text 同口径),不是只说「先解决」。
        if ui.take_key(Key::Space) {
            let focused_row = self
                .view
                .focus
                .as_ref()
                .and_then(|focus| rows.iter().find(|row| row_matches(row, focus)));
            match focused_row {
                None => {
                    self.view.toast = Some(Toast::info(
                        "先用 ↑/↓ 把焦点环移到目标行，再按 Space 暂存或取消暂存",
                    ));
                }
                Some(row) => match row.section {
                    ListSection::Conflict => {
                        self.view.toast = Some(Toast::info(
                            "冲突文件：在外部编辑器解决冲突并暂存该文件标记已解决后，再点『继续』",
                        ));
                    }
                    ListSection::Staged => {
                        handle.unstage(row.path.clone());
                    }
                    ListSection::Unstaged => {
                        handle.stage(row.path.clone());
                    }
                },
            }
        }
    }
}

/// 校验单个缩放值：必须是 0.25..=2.0 之间的有限数，否则返回 None。
pub fn validate_zoom(raw: &str) -> Option<f32> {
    let v: f32 = raw.trim().parse().ok()?;
    if v.is_finite() && (0.25..=2.0).contains(&v) {
        Some(v)
    } else {
        None
    }
}

/// 解析界面缩放：命令行 --zoom <f> 优先于环境变量 GITG_ZOOM，都没有返回 (1.0, "default")。
/// 取值必须落在 0.25..=2.0，非法值（越界、NaN、inf、非数字）忽略并 warning，回落到下一来源。
/// 默认窗口的逻辑尺寸常量。**真值来源是常量，不是 `window_size()` 反算** ——
/// 窗口没落地时 `window_size()` 的读数是垃圾（同一函数一帧读到 2200×1440、
/// 另一帧读到 1100×720），拿它除 scale_factor 等于拿垃圾喂窗口。
pub const DEFAULT_LOGICAL: (f32, f32) = (1100.0, 720.0);

/// 窗口尺寸的请求值：显式 `--size`/`GITG_SIZE` 用请求值，隐式用常量真值。
///
/// 返回 `(逻辑尺寸, 是否来自常量)`。两条路合流成同一次无条件 `set_window_size(逻辑)`，
/// 所以显式路径**不经任何除法**；第二个值只用于日志。
pub fn window_size_request(requested: Option<(f32, f32)>) -> ((f32, f32), bool) {
    match requested {
        Some(size) => (size, false),
        None => (DEFAULT_LOGICAL, true),
    }
}

/// 等 monitor 就绪最多跳过的帧数。monitor 一直拿不到时（某些平台/无头环境）
/// 不能无限等，否则窗口永远不出现。
pub const MAX_ZOOM_WAIT_FRAMES: u32 = 120;

/// T20 第二层诊断探针：从 app 侧量主窗口的实际 outer 位置与尺寸。
///
/// CPUI 不把 winit 的 window handle 暴露出来（`move_to_middle` 是私有的），
/// 所以拿 x/y 只能走 Win32。`199x34` 这个指纹本身已经指向两种可能：
/// 居中计算拿到未初始化的 outer_size，或者 move 之后被 winit 的摆放覆盖。
/// 时序数据分不出这两种，得从 app 侧看。
///
/// 返回 `None` 表示还没量到（窗口未创建），调用方据此打「探针没触发」那一档。
#[cfg(target_os = "windows")]
pub fn probe_window_rect() -> Option<(i32, i32, u32, u32)> {
    unsafe extern "system" {
        fn EnumWindows(proc: EnumWindowsProc, lparam: isize) -> i32;
        fn GetWindowTextW(hwnd: isize, buf: *mut u16, n: i32) -> i32;
        fn IsWindowVisible(hwnd: isize) -> i32;
        fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
        fn GetWindowRect(hwnd: isize, rect: *mut Rect) -> i32;
    }
    #[repr(C)]
    #[derive(Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }
    type EnumWindowsProc = unsafe extern "system" fn(isize, isize) -> i32;

    let mut found: Option<(i32, i32, u32, u32)> = None;
    let me: u32 = std::process::id();

    // cb 必须是真正的 fn 指针：闭包捕获不了 me，所以 me 跟 found 一起打包走 lparam。
    #[repr(C)]
    struct ProbeArg {
        found: *mut Option<(i32, i32, u32, u32)>,
        pid: u32,
    }

    unsafe extern "system" fn cb(hwnd: isize, lparam: isize) -> i32 {
        let arg = unsafe { &*(lparam as *const ProbeArg) };
        let found = unsafe { &mut *arg.found };
        let me = arg.pid;
        let mut pid: u32 = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid != me {
            return 1;
        }
        if unsafe { IsWindowVisible(hwnd) } == 0 {
            return 1;
        }
        let mut buf = [0u16; 512];
        let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), 512) };
        if len <= 0 {
            return 1;
        }
        let title = String::from_utf16_lossy(&buf[..len as usize]);
        if title != "GitG" {
            return 1;
        }
        let mut r = Rect::default();
        if unsafe { GetWindowRect(hwnd, &mut r) } == 0 {
            return 1;
        }
        // 只认摆好位的候选：停放位 (-32000) 也算，因为那正是我们要量的东西。
        *found = Some((
            r.left,
            r.top,
            (r.right - r.left) as u32,
            (r.bottom - r.top) as u32,
        ));
        0
    }

    let arg = ProbeArg {
        found: &mut found as *mut Option<(i32, i32, u32, u32)>,
        pid: me,
    };
    unsafe {
        EnumWindows(cb, (&raw const arg) as isize);
    }
    found
}

/// 补救窗口落停放位：把左上角摆到屏幕中央（物理像素，SetWindowPos 要物理）。
///
/// @rust 裁法：头 N 帧里探针 raw 从 None 变 Some 的那一帧（窗口刚创建、还没被摆好），
/// 显式补一次居中。PARKED 轮 = 居中算完时窗口还没创建，创建后摆放拿的是未初始化
/// outer_size，落 -32000,-32000。补救幂等：只认刚出现那一帧 + 只在停放位时动。
///
/// 坐标系：GetWindowRect/SetWindowPos 全程物理，不用换算。
#[cfg(target_os = "windows")]
pub fn remedy_place_parked(hwnd: isize) -> bool {
    unsafe extern "system" {
        fn GetSystemMetrics(index: i32) -> i32;
        fn GetWindowRect(hwnd: isize, rect: *mut RemedyRect) -> i32;
        fn SetWindowPos(
            hwnd: isize,
            after: isize,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
    }
    #[repr(C)]
    #[derive(Default)]
    pub struct RemedyRect {
        pub left: i32,
        pub top: i32,
        pub right: i32,
        pub bottom: i32,
    }
    const SM_CXSCREEN: i32 = 0;
    const SM_CYSCREEN: i32 = 1;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_NOSIZE: u32 = 0x0001;

    let sw = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let sh = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    let mut r = RemedyRect::default();
    if unsafe { GetWindowRect(hwnd, &mut r) } == 0 {
        return false;
    }
    if r.left > -1000 {
        return false;
    }
    let w = r.right - r.left;
    let h = r.bottom - r.top;
    let x = (sw - w) / 2;
    let y = (sh - h) / 2;
    unsafe { SetWindowPos(hwnd, 0, x, y, 0, 0, SWP_NOZORDER | SWP_NOSIZE) != 0 }
}

#[cfg(not(target_os = "windows"))]
pub fn remedy_place_parked(_hwnd: isize) -> bool {
    false
}

/// 拿到主窗口句柄（补救需要它）。
#[cfg(target_os = "windows")]
pub fn probe_window_hwnd() -> Option<isize> {
    unsafe extern "system" {
        fn EnumWindows(proc: unsafe extern "system" fn(isize, isize) -> i32, lparam: isize) -> i32;
        fn GetWindowTextW(hwnd: isize, buf: *mut u16, n: i32) -> i32;
        fn IsWindowVisible(hwnd: isize) -> i32;
        fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
    }

    let mut found: Option<isize> = None;

    unsafe extern "system" fn cb(hwnd: isize, lparam: isize) -> i32 {
        let found = unsafe { &mut *(lparam as *mut Option<isize>) };
        let mut pid: u32 = 0;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid != std::process::id() {
            return 1;
        }
        if unsafe { IsWindowVisible(hwnd) } == 0 {
            return 1;
        }
        let mut buf = [0u16; 512];
        let len = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), 512) };
        if len <= 0 {
            return 1;
        }
        let title = String::from_utf16_lossy(&buf[..len as usize]);
        if title != "GitG" {
            return 1;
        }
        *found = Some(hwnd);
        0
    }

    unsafe {
        EnumWindows(cb, &mut found as *mut Option<isize> as isize);
    }
    found
}

#[cfg(not(target_os = "windows"))]
pub fn probe_window_hwnd() -> Option<isize> {
    None
}
/// 非 Windows 平台：探针没有可用的量法，返回 None。
#[cfg(not(target_os = "windows"))]
pub fn probe_window_rect() -> Option<(i32, i32, u32, u32)> {
    None
}

/// 进程启动以来的毫秒数。T20 诊断用：竞态的两个时间点（monitor 就绪 / zoom 下发）
/// 都要相对同一个基准才能比。
pub fn boot_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}

/// 本次启动会向 `set_zoom` 下发哪几个值（按顺序）。
///
/// 抽出来是为了让「隐式分支**恰好一次** `set_zoom(1.0)`」这条契约能被单测钉住 ——
/// 契约的结果是「无有效补偿、zoom=1.0」，不是「零次调用」：实测 `set_window_size`
/// 不会创建窗口，窗口落地依赖 `set_zoom` 的副作用，所以那一次调用不能删。
pub fn zoom_calls(requested_zoom: Option<f32>, scale_factor: f32) -> Vec<f32> {
    if let Some(z) = requested_zoom.filter(|z| (z - 1.0).abs() > 0.001) {
        return vec![z];
    }
    vec![auto_zoom_target(scale_factor, requested_zoom).unwrap_or(1.0)]
}

/// 隐式自适应的缩放目标：未显式请求且 `scale_factor != 1.0` 时补偿 `1/scale_factor`，
/// 否则 None（不发 set_zoom）。显式请求永远走显式分支，不参与这里的计算。
///
/// 与 clamp / size 同一条规则：**隐式适应、显式优先**。`scale_factor` 是 OS 直接上报的，
/// 不是可见区启发式，所以不违背 P0-2 当初「拒绝自动推断」的决定。
pub fn auto_zoom_target(scale_factor: f32, requested: Option<f32>) -> Option<f32> {
    if requested.is_some_and(|z| (z - 1.0).abs() > 0.001) {
        return None;
    }
    if !(scale_factor.is_finite() && scale_factor > 0.01) {
        return None;
    }
    if (scale_factor - 1.0).abs() <= 0.001 {
        return None;
    }
    // 实测 panel 物理宽随 zoom 线性变化：zoom=0.5 -> 280，zoom=2.0 -> 1137，
    // 比例 4.06 与 zoom 比 4 一致。目标 550 反推 zoom ~= 1.0，也就是**不需要补偿**：
    // 常量真值把窗口写成 1100x720 逻辑之后，CPUI 自己就按 scale_factor 铺满
    // 2200 物理像素，再乘一次就是重复补偿。
    let _ = scale_factor;
    None
}

pub fn parse_zoom_setting(args: &[String], env_value: Option<&str>) -> (f32, &'static str) {
    let mut flag_raw: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--zoom" {
            if i + 1 < args.len() {
                flag_raw = Some(args[i + 1].as_str());
            } else {
                eprintln!("[gitg] --zoom 缺少参数，已忽略");
            }
            break;
        }
        if let Some(rest) = args[i].strip_prefix("--zoom=") {
            flag_raw = Some(rest);
            break;
        }
        i += 1;
    }
    if let Some(raw) = flag_raw {
        match validate_zoom(raw) {
            Some(v) => return (v, "flag"),
            None => eprintln!("[gitg] 忽略非法 --zoom 值：{raw}（应在 0.25..=2.0 之间）"),
        }
    }
    if let Some(raw) = env_value {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            match validate_zoom(trimmed) {
                Some(v) => return (v, "env"),
                None => eprintln!("[gitg] 忽略非法 GITG_ZOOM 值：{raw}（应在 0.25..=2.0 之间）"),
            }
        }
    }
    (1.0, "default")
}

/// 解析窗口初始逻辑尺寸：命令行 `--size WxH` 优先，其次环境变量 `GITG_SIZE`，只认小写 x 分隔。
/// 非法值打印 warning 并回落到下一来源；都没有返回 (None, "default")，使用默认 1100×720。
pub fn parse_size_setting(
    args: &[String],
    env_value: Option<&str>,
) -> (Option<(f32, f32)>, &'static str) {
    let mut flag_raw: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--size" {
            if i + 1 < args.len() {
                flag_raw = Some(args[i + 1].as_str());
            } else {
                eprintln!("[gitg] --size 缺少参数，已忽略");
            }
            break;
        }
        if let Some(rest) = args[i].strip_prefix("--size=") {
            flag_raw = Some(rest);
            break;
        }
        i += 1;
    }
    if let Some(raw) = flag_raw {
        match parse_size_value(raw) {
            Some(v) => return (Some(v), "flag"),
            None => eprintln!("[gitg] 忽略非法 --size 值：{raw}（应为 WxH，如 1138x779）"),
        }
    }
    if let Some(raw) = env_value {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            match parse_size_value(trimmed) {
                Some(v) => return (Some(v), "env"),
                None => eprintln!("[gitg] 忽略非法 GITG_SIZE 值：{raw}（应为 WxH，如 1138x779）"),
            }
        }
    }
    (None, "default")
}

/// 解析 `WxH` 字符串（只认小写 x），宽高都必须是正数。
fn parse_size_value(raw: &str) -> Option<(f32, f32)> {
    let (w, h) = raw.split_once('x')?;
    let w = w.trim().parse::<f32>().ok()?;
    let h = h.trim().parse::<f32>().ok()?;
    if w.is_finite() && h.is_finite() && w >= 1.0 && h >= 1.0 {
        Some((w, h))
    } else {
        None
    }
}

/// 未显式指定尺寸时，把默认窗口尺寸收缩到显示器工作区内；无需收缩返回 None。
/// 默认尺寸是否超出工作区，超出则返回收缩后的**逻辑**尺寸。
///
/// `ui.window_size()` 报的是物理像素，`monitor.work_area` 是逻辑像素 —— 两边必须先对齐
/// 到同一个单位再比，否则 2× 缩放下 1100×720 逻辑（=2200×1440 物理）会被当成装不进
/// 1440×852 的工作区，凭空开出误枪。`scale_factor <= 0` 或非有限值时按 1.0 处理，
/// 行为与引入这个参数之前完全一致（WSLg 出图路径是 scale_factor=1.0）。
pub fn clamp_default_size(
    window_w: f32,
    window_h: f32,
    work_w: f32,
    work_h: f32,
    scale_factor: f32,
) -> Option<(f32, f32)> {
    let scale = if scale_factor.is_finite() && scale_factor > 0.01 {
        scale_factor
    } else {
        1.0
    };
    // 物理 -> 逻辑，之后所有比较与返回值都在逻辑单位里。
    let window_w = window_w / scale;
    let window_h = window_h / scale;
    let max_w = (work_w - 8.0).max(320.0);
    let max_h = (work_h - 32.0).max(240.0);
    if window_w > max_w || window_h > max_h {
        Some((window_w.min(max_w), window_h.min(max_h)))
    } else {
        None
    }
}

/// 去掉 `--zoom <f>` / `--size WxH` 及其取值之后剩下的第一个非选项参数（仓库路径）。
pub fn first_positional_arg(args: &[String]) -> Option<&str> {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--zoom" || a == "--size" {
            i += 2;
            continue;
        }
        if a.starts_with("--zoom=") || a.starts_with("--size=") {
            i += 1;
            continue;
        }
        return Some(a);
    }
    None
}

impl GitGApp {
    /// 应用显式请求的界面缩放（--zoom / GITG_ZOOM）与窗口初始尺寸（--size / GITG_SIZE），各只调用一次，保证幂等。
    fn apply_requested_zoom(&mut self, ui: &mut Ui<'_>) {
        if !self.zoom_applied {
            // **创建触发延迟到 monitor 就绪那一帧**（@rust 裁法）：20 轮基线里
            // PARKED 独占 100%、NOWINDOW=0，而每一轮（含成功轮）窗口都在 monitor
            // 就绪前 2–3ms 被创建 —— 时序结构上真实。延迟之后判别信号变成
            // 「monitor ready 先于 zoom applied」。
            //
            // `zoom_calls` 契约不破：仍然恰好一次，变的只是时机。
            let monitor_ready = ui.window_monitor().is_some();
            if !monitor_ready && self.zoom_wait_frames < MAX_ZOOM_WAIT_FRAMES {
                self.zoom_wait_frames += 1;
                return;
            }
            self.zoom_applied = true;
            // 显式与隐式合流成同一次下发：显式用请求值，隐式用 auto_zoom_target
            // 的结果（现在恒 1.0，即无有效补偿）。隐式那一次**不能省** —— 实测
            // set_window_size 不会让窗口落地，窗口是 set_zoom 的副作用。
            // 契约由 zoom_calls 的单测钉住；按 @rust 的裁决不打专属日志行，
            // 证据由通用的 `[gitg] window=… zoom=… applied_zoom=… source=…` 给出。
            let z = zoom_calls(self.requested_zoom, ui.scale_factor())[0];
            self.applied_zoom = Some(z);
            ui.set_zoom(z);
            self.diag_zoom_at_ms = Some(boot_ms());
            eprintln!(
                "[gitg] diag zoom applied +{}ms value={z:.2} scale_factor={:.2} monitor_ready={} waited_frames={}",
                self.diag_zoom_at_ms.unwrap(),
                ui.scale_factor(),
                monitor_ready,
                self.zoom_wait_frames
            );
            if !monitor_ready {
                eprintln!(
                    "[gitg] diag zoom fallback: monitor 一直未就绪，等了 {} 帧后照样下发",
                    MAX_ZOOM_WAIT_FRAMES
                );
            }
        }
        if !self.size_applied {
            self.size_applied = true;
            // 显式请求用请求值，隐式用常量真值，两条路合流成同一次无条件写。
            let ((w, h), from_constant) = window_size_request(self.requested_size);
            let source = self.size_source.unwrap_or("default");
            ui.set_window_size(w, h);
            eprintln!(
                "[gitg] set window size {w:.0}x{h:.0} logical source={source} constant={} clamp_after=true",
                from_constant
            );
        }
    }

    /// 仅在未显式指定 --size / GITG_SIZE 时，把默认尺寸收缩进显示器工作区（小屏设备用），触发时打日志。
    fn clamp_default_size(&mut self, ui: &mut Ui<'_>) {
        if self.size_clamped || self.requested_size.is_some() {
            return;
        }
        let Some(monitor) = ui.window_monitor() else {
            return;
        };
        let (w, h) = ui.window_size();
        // 除数必须是 **OS 上报的缩放比**（monitor.scale），不是 ui.scale_factor()：
        // 自适应那一步已经 set_zoom 过，ui.scale_factor() 返回的是缩放后的有效值（2.00 -> 1.00），
        // 而 window_size() 仍是放大过的像素，两者不同源，拿它换算等于没换算。
        // monitor.scale 同样是现读，显示器中途换缩放比不会用到过期值。
        let monitor_scale = monitor.scale;
        let scale_factor = if monitor_scale.is_finite() && monitor_scale > 0.01 {
            monitor_scale
        } else {
            ui.scale_factor()
        };
        if let Some((nw, nh)) =
            clamp_default_size(w, h, monitor.work_area.w, monitor.work_area.h, scale_factor)
        {
            self.size_clamped = true;
            ui.set_window_size(nw, nh);
            eprintln!(
                "[gitg] clamp window {w:.0}x{h:.0}phys -> {nw:.0}x{nh:.0} logical (work area {:.0}x{:.0} logical, scale_factor={scale_factor:.2})",
                monitor.work_area.w, monitor.work_area.h
            );
        }
    }

    /// T20 第二层探针：主窗口 outer 位置/尺寸变化时打一行。
    /// 只在变化时打 —— 每帧都打会刷掉日志。
    fn log_placement_probe(&mut self, ui: &mut Ui<'_>) {
        self.probe_frames += 1;
        // F1:探针是验收期工装,不是常驻功能——头 30 帧(补救窗口)逐帧全量
        // EnumWindows;之后降频到约每秒一次(每 60 帧),迟到窗口的诊断仍在线,
        // 每帧开销降为 1/60。GITG_DEBUG_LAYOUT=1 保持逐帧(复查用)。
        if self.probe_frames > 30
            && self.probe_frames % 60 != 0
            && std::env::var_os("GITG_DEBUG_LAYOUT").is_none()
        {
            return;
        }
        let raw = probe_window_rect();
        if self.probe_frames <= 3 {
            eprintln!(
                "[gitg] diag probe frame={} raw={:?}",
                self.probe_frames, raw
            );
        }
        // 头 30 帧里 raw 从 None 变 Some 的那一帧 = 窗口刚被创建。
        // 这一帧显式补一次居中（幂等补救，@rust 裁法）。
        if raw.is_some() && self.probe_window_seen.is_none() && self.probe_frames <= 30 {
            self.probe_window_seen = Some(());
            if let Some(hwnd) = probe_window_hwnd() {
                let ok = remedy_place_parked(hwnd);
                eprintln!(
                    "[gitg] diag remedy on window-created frame={} ok={ok}",
                    self.probe_frames
                );
            }
        }
        let Some((x, y, w, h)) = raw else {
            return;
        };
        if self.last_placement == Some((x, y, w, h)) {
            return;
        }
        self.last_placement = Some((x, y, w, h));
        let parked = x < -1000;
        let tag = if parked { "PARKED" } else { "placed" };
        eprintln!(
            "[gitg] diag placement {tag} x={x} y={y} outer={w}x{h} sf={:.2} monitor_ready={}",
            ui.scale_factor(),
            self.diag_monitor_at_ms.is_some()
        );
    }

    /// 记录首次拿到 window_monitor 的时刻，只打一次。
    fn log_monitor_ready(&mut self, ui: &mut Ui<'_>) {
        if self.diag_monitor_at_ms.is_some() {
            return;
        }
        if ui.window_monitor().is_some() {
            self.diag_monitor_at_ms = Some(boot_ms());
            eprintln!(
                "[gitg] diag monitor ready +{}ms (zoom applied at {:?})",
                self.diag_monitor_at_ms.unwrap(),
                self.diag_zoom_at_ms
            );
        }
    }

    /// 视图参数变化时打印一行诊断日志，便于在宿主上确认 applied_zoom。
    fn log_viewport(&mut self, ui: &mut Ui<'_>) {
        let (w, h) = ui.window_size();
        let scale_factor = ui.scale_factor();
        let zoom = ui.zoom().max(0.01);
        let display_scale = scale_factor / zoom;
        let monitor = ui.window_monitor();
        let mon_key = monitor.map(|m| {
            (
                m.work_area.w.round() as i32,
                m.work_area.h.round() as i32,
                (m.scale * 100.0) as i32,
            )
        });
        let key: DiagKey = (
            w.round() as i32,
            h.round() as i32,
            (scale_factor * 100.0) as i32,
            (zoom * 100.0) as i32,
            mon_key,
        );
        if self.last_diag_key == Some(key) {
            return;
        }
        self.last_diag_key = Some(key);
        let (req_w, req_h) = self.requested_size.unwrap_or((1100.0, 720.0));
        eprintln!(
            "[gitg] window={w:.0}x{h:.0} scale_factor={scale_factor:.2} display_scale={display_scale:.2} zoom={zoom:.2} applied_zoom={:.2} source={} requested_size={req_w:.0}x{req_h:.0} size_source={} monitor={mon_key:?}",
            self.applied_zoom.unwrap_or(1.0),
            self.zoom_source.unwrap_or("default"),
            self.size_source.unwrap_or("default")
        );
    }

    /// `GITG_DEMO_PROGRESS=<n>` 开启时，在 UI 侧合成进度，验证同步条链路。
    /// 返回距离下一步的等待时间，用来保证空闲时也有帧可画。
    fn advance_demo_progress(&mut self, ui: &mut Ui<'_>) {
        let trace = crate::git::git2_engine::trace_progress_enabled();
        let mut next: Option<std::time::Duration> = None;
        for session in &mut self.repos {
            while let Some(progress) = session.demo_injection.current() {
                if trace {
                    eprintln!(
                        "[gitg] demo progress inject op={:?} stage={} done={} total={}",
                        progress.op,
                        progress.stage,
                        progress.done,
                        progress.total.unwrap_or(0)
                    );
                }
                session.sync_progress = Some(progress);
            }
            if session.demo_injection.active()
                && let Some(wait) = session.demo_injection.until_next_step() {
                    next = Some(next.map_or(wait, |current| current.min(wait)));
                }
        }
        if let Some(wait) = next {
            ui.request_repaint_after(wait);
        }
    }
}

impl App for GitGApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        self.apply_theme(ui);
        // monitor 就绪的诊断要先打：修法的判别信号就是「monitor ready 先于 zoom applied」，
        // 两行都在这一个帧路径里产出，顺序写反就把时序说反了。
        self.log_monitor_ready(ui);
        self.log_placement_probe(ui);
        self.apply_requested_zoom(ui);
        self.clamp_default_size(ui);
        self.log_viewport(ui);
        self.process_events();
        self.advance_demo_progress(ui);
        self.handle_dropped_files(ui);

        let focused = ui.window_focused();
        let regained_focus = self.last_focused == Some(false) && focused;
        self.last_focused = Some(focused);
        if regained_focus {
            self.rescan_on_focus();
        }

        let waker = ui.waker();
        for session in &self.repos {
            let waker = waker.clone();
            session.handle.set_event_notifier(move || waker.wake());
        }

        if let Some(toast) = &self.view.toast
            && toast.at.elapsed() >= TOAST_DURATION
        {
            self.view.toast = None;
        }

        self.handle_keyboard(ui);
        self.sync_drawer_requests();
        crate::ui::render(ui, self);
        self.sync_drawer_requests();

        if let Some(toast) = &self.view.toast {
            let remaining = TOAST_DURATION.saturating_sub(toast.at.elapsed());
            if !remaining.is_zero() {
                ui.request_repaint_after(remaining);
            }
        }
    }
}

/// 两个内置主题（亮、暗）的 GitG 定制版本：`Options::themes` 与
/// `apply_theme` 首帧共用同一份，避免首帧 `set_themes` 把启动时调好的
/// 主题重置回 CPUI 默认（gtask_4658822919 底座必修，与 disabled_opacity
/// A/B 之谜同因）。
///
/// 定制点只有一个 token：`muted_foreground`（暗 `#A1A1AA` -> `#B4B4BD`、
/// 亮 `#6D6D76` -> `#56565E`），让侧栏次要文字在四张底
/// （surface / hover / 选中 / 选中+hover）上全部 >= 5.3:1，
/// 且暗色 muted 对 surface <= 9:1 保留主次层级。其余颜色一律不动。
///
/// 亮色比设计稿的 `#57575F` 深一档：`#57575F` 对选中+hover 底
/// （`surface mix accent 0.22` = `#CFDDFB`）只有 5.23:1，差 0.07 到不了
/// 验收线；`#56565E` 四张底 5.31–7.27 全过（已与设计对齐）。
///
/// `disabled_opacity` 保持 CPUI 默认 0.5：`main.rs` 的 `tune_theme` 曾试图
/// 提到 0.7，但一直被首帧重置吃掉、从未生效；禁用提交按钮已改自绘
/// （`disabled_commit_button_colors`），0.5 正是验收过的 `#2D518D` 底色的来源。
pub fn tuned_themes() -> (Theme, Theme) {
    let light = Theme {
        muted_foreground: Color::hex(0x56565E),
        ..Theme::light()
    };
    let dark = Theme {
        muted_foreground: Color::hex(0xB4B4BD),
        ..Theme::dark()
    };
    (light, dark)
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
    OpInProgress,
    EmptyMessage,
    NoStaged,
    Clean,
}

impl CommitBlock {
    pub fn reason(self) -> &'static str {
        match self {
            CommitBlock::Conflict => "有冲突未解决",
            CommitBlock::OpInProgress => "正在合并 / 变基中，请用同步条的继续或中止",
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

/// 提交按钮状态机：conflict > 操作进行中 > 消息/已暂存变更。
pub fn commit_button_state(snapshot: &Snapshot, message: &str) -> Result<(), CommitBlock> {
    if snapshot.entries.iter().any(|entry| entry.conflict) {
        return Err(CommitBlock::Conflict);
    }
    if snapshot.op_state != RepoOpState::None {
        return Err(CommitBlock::OpInProgress);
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
        Err(CommitBlock::OpInProgress) => CommitBlock::OpInProgress.reason().to_string(),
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

/// 记住所选的 pull 策略并关闭 pull 菜单。
pub fn choose_pull_strategy(view: &mut ViewState, strategy: PullStrategy) {
    view.pull_strategy = strategy;
    view.pull_menu_open = false;
}

pub fn select_commit_object(oid: &str) -> CurrentObject {
    CurrentObject::Commit {
        oid: oid.to_string(),
    }
}

pub fn select_change_object(section: ListSection, path: &Path) -> CurrentObject {
    CurrentObject::Change {
        section,
        path: path.to_path_buf(),
    }
}

pub fn escape_current_object(selected_commit: Option<&str>) -> Option<CurrentObject> {
    selected_commit.map(|oid| CurrentObject::Commit {
        oid: oid.to_string(),
    })
}

pub fn diff_area_for_section(section: ListSection) -> DiffArea {
    match section {
        ListSection::Conflict => DiffArea::Conflict,
        ListSection::Staged => DiffArea::Staged,
        ListSection::Unstaged => DiffArea::Unstaged,
    }
}

pub fn section_for_diff_area(area: DiffArea) -> ListSection {
    match area {
        DiffArea::Conflict => ListSection::Conflict,
        DiffArea::Staged => ListSection::Staged,
        DiffArea::Unstaged => ListSection::Unstaged,
    }
}

pub fn diff_key_for_commit(oid: &str, path: &Path) -> DiffKey {
    DiffKey::Commit {
        oid: oid.to_string(),
        path: path.to_path_buf(),
    }
}

pub fn diff_key_for_change(section: ListSection, path: &Path) -> DiffKey {
    DiffKey::Change {
        section,
        path: path.to_path_buf(),
    }
}

pub fn diff_key_matches(expected: Option<&DiffKey>, actual: &DiffKey) -> bool {
    expected == Some(actual)
}

/// 根据侧边栏选择推导当前对象（或回退到提交）。
pub fn current_object_from_selection(view: &ViewState) -> Option<CurrentObject> {
    match &view.selected {
        Some(key) => Some(CurrentObject::Change {
            section: key.section,
            path: key.path.clone(),
        }),
        None => escape_current_object(view.selected_commit.as_deref()),
    }
}

/// 当前 Change 不再存在时回退到选中的提交。
pub fn repair_current_object(view: &mut ViewState, rows: &[Row]) {
    if let Some(CurrentObject::Change { section, path }) = &view.current_object {
        let exists = rows
            .iter()
            .any(|row| row.section == *section && row.path == *path);
        if !exists {
            view.current_object = escape_current_object(view.selected_commit.as_deref());
        }
    }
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
    // 每帧多次调用(handle_keyboard/事件处理),预分配到上界:
    // 冲突行每条目至多 1 行,非冲突条目至多 staged+unstaged 2 行。
    let mut rows = Vec::with_capacity(snapshot.entries.len().saturating_mul(2));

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
mod tests;
