//! 每个仓库的 worker 线程与消息传递边界。
//!
//! UI 从不直接访问 [`GitEngine`]。它通过 [`RepoHandle`] 发送命令，
//! 并从 [`EventRx`] 接收 [`RepoEvent`] 事件。读查询
//! 带有按类型划分的 generation，因此过期结果可在计算前后被丢弃；
//! 写操作则封装在延迟的 [`Job`] 事件中。

use std::any::Any;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use super::engine::{GitEngine, GitError, GitErrorKind};
use super::types::{
    CommitDetail, DiffArea, FileDiff, FileStat, GraphPage, Job, JobState, PullStrategy,
    PushOptions, PushOutcome, RepoMeta, Snapshot, SyncProgress,
};

/// 写操作只有在此延迟之后才会以 `Job` 形式通知。
const JOB_DELAY: Duration = Duration::from_millis(150);

type EventNotifier = Arc<dyn Fn() + Send + Sync>;

/// 从 worker 发送回 UI 的事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoEvent {
    Snapshot {
        r#gen: u64,
        snapshot: Snapshot,
    },
    Diff {
        r#gen: u64,
        path: PathBuf,
        area: DiffArea,
        result: Result<FileDiff, GitError>,
    },
    Stats {
        r#gen: u64,
        result: Result<Vec<FileStat>, GitError>,
    },
    Graph {
        r#gen: u64,
        page: Result<GraphPage, GitError>,
    },
    CommitDetail {
        r#gen: u64,
        oid: String,
        result: Result<CommitDetail, GitError>,
    },
    CommitDiff {
        r#gen: u64,
        oid: String,
        path: PathBuf,
        result: Result<FileDiff, GitError>,
    },
    Meta {
        r#gen: u64,
        result: Result<RepoMeta, GitError>,
    },
    OpFinished {
        id: u64,
        op: OpKind,
        result: Result<OpOutcome, GitError>,
    },
    Job(Job),
    SyncProgress(SyncProgress),
    Error(GitError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpKind {
    Stage,
    Unstage,
    StageAll,
    UnstageAll,
    Commit,
    Checkout,
    Merge,
    Rebase,
    Continue,
    Abort,
    Fetch,
    Pull,
    Push,
    PullBranch,
    PushBranch,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpOutcome {
    Unit,
    Commit { oid: String },
    Push(PushOutcome),
}

enum Cmd {
    Snapshot {
        generation: u64,
    },
    Diff {
        generation: u64,
        path: PathBuf,
        area: DiffArea,
    },
    Stats {
        generation: u64,
    },
    Graph {
        generation: u64,
        limit: usize,
        skip: usize,
    },
    CommitDetail {
        generation: u64,
        oid: String,
    },
    CommitDiff {
        generation: u64,
        oid: String,
        path: PathBuf,
    },
    Meta {
        generation: u64,
    },
    Stage {
        id: u64,
        path: PathBuf,
    },
    Unstage {
        id: u64,
        path: PathBuf,
    },
    StageAll {
        id: u64,
    },
    UnstageAll {
        id: u64,
    },
    Commit {
        id: u64,
        message: String,
    },
    Checkout {
        id: u64,
        branch: String,
    },
    Merge {
        id: u64,
        branch: String,
    },
    Rebase {
        id: u64,
        onto: String,
    },
    Continue {
        id: u64,
    },
    Abort {
        id: u64,
    },
    Fetch {
        id: u64,
    },
    Pull {
        id: u64,
        strategy: PullStrategy,
    },
    Push {
        id: u64,
        opts: PushOptions,
    },
    PullBranch {
        id: u64,
        branch: String,
    },
    PushBranch {
        id: u64,
        branch: String,
        force_with_lease: bool,
    },
    Shutdown,
}

#[derive(Clone)]
struct GenCounters {
    snapshot: Arc<AtomicU64>,
    diff: Arc<AtomicU64>,
    stats: Arc<AtomicU64>,
    graph: Arc<AtomicU64>,
    commit_detail: Arc<AtomicU64>,
    commit_diff: Arc<AtomicU64>,
    meta: Arc<AtomicU64>,
}

impl GenCounters {
    fn new() -> Self {
        Self {
            snapshot: Arc::new(AtomicU64::new(0)),
            diff: Arc::new(AtomicU64::new(0)),
            stats: Arc::new(AtomicU64::new(0)),
            graph: Arc::new(AtomicU64::new(0)),
            commit_detail: Arc::new(AtomicU64::new(0)),
            commit_diff: Arc::new(AtomicU64::new(0)),
            meta: Arc::new(AtomicU64::new(0)),
        }
    }

    fn next(counter: &AtomicU64) -> u64 {
        counter.fetch_add(1, Ordering::SeqCst).wrapping_add(1)
    }

    fn latest(counter: &AtomicU64) -> u64 {
        counter.load(Ordering::SeqCst)
    }
}

/// UI 侧用于向仓库 worker 提交命令的句柄。
#[derive(Clone)]
pub struct RepoHandle {
    tx: Sender<Cmd>,
    gens: GenCounters,
    next_op_id: Arc<AtomicU64>,
    closed: Arc<AtomicBool>,
    notifier: Arc<Mutex<Option<EventNotifier>>>,
}

impl RepoHandle {
    fn send(&self, cmd: Cmd) {
        if self.tx.send(cmd).is_err() {
            self.closed.store(true, Ordering::SeqCst);
        }
    }

    fn next_op(&self) -> u64 {
        self.next_op_id
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1)
    }

    /// worker 停止接收命令后返回 true。
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// 注册一个在每次发送事件后运行的回调，用于唤醒空闲的 UI。
    pub fn set_event_notifier(&self, notify: impl Fn() + Send + Sync + 'static) {
        let mut guard = match self.notifier.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        *guard = Some(Arc::new(notify));
    }

    pub fn snapshot(&self) -> u64 {
        let generation = GenCounters::next(&self.gens.snapshot);
        self.send(Cmd::Snapshot { generation });
        generation
    }

    pub fn diff(&self, path: PathBuf, area: DiffArea) -> u64 {
        let generation = GenCounters::next(&self.gens.diff);
        self.send(Cmd::Diff {
            generation,
            path,
            area,
        });
        generation
    }

    pub fn stats(&self) -> u64 {
        let generation = GenCounters::next(&self.gens.stats);
        self.send(Cmd::Stats { generation });
        generation
    }

    pub fn graph(&self, limit: usize, skip: usize) -> u64 {
        let generation = GenCounters::next(&self.gens.graph);
        self.send(Cmd::Graph {
            generation,
            limit,
            skip,
        });
        generation
    }

    pub fn commit_detail(&self, oid: String) -> u64 {
        let generation = GenCounters::next(&self.gens.commit_detail);
        self.send(Cmd::CommitDetail { generation, oid });
        generation
    }

    pub fn commit_diff(&self, oid: String, path: PathBuf) -> u64 {
        let generation = GenCounters::next(&self.gens.commit_diff);
        self.send(Cmd::CommitDiff {
            generation,
            oid,
            path,
        });
        generation
    }

    pub fn meta(&self) -> u64 {
        let generation = GenCounters::next(&self.gens.meta);
        self.send(Cmd::Meta { generation });
        generation
    }

    pub fn stage(&self, path: PathBuf) -> u64 {
        let id = self.next_op();
        self.send(Cmd::Stage { id, path });
        id
    }

    pub fn unstage(&self, path: PathBuf) -> u64 {
        let id = self.next_op();
        self.send(Cmd::Unstage { id, path });
        id
    }

    pub fn stage_all(&self) -> u64 {
        let id = self.next_op();
        self.send(Cmd::StageAll { id });
        id
    }

    pub fn unstage_all(&self) -> u64 {
        let id = self.next_op();
        self.send(Cmd::UnstageAll { id });
        id
    }

    pub fn commit(&self, message: String) -> u64 {
        let id = self.next_op();
        self.send(Cmd::Commit { id, message });
        id
    }

    pub fn checkout_branch(&self, branch: String) -> u64 {
        let id = self.next_op();
        self.send(Cmd::Checkout { id, branch });
        id
    }

    pub fn merge(&self, branch: String) -> u64 {
        let id = self.next_op();
        self.send(Cmd::Merge { id, branch });
        id
    }

    pub fn rebase(&self, onto: String) -> u64 {
        let id = self.next_op();
        self.send(Cmd::Rebase { id, onto });
        id
    }

    pub fn continue_op(&self) -> u64 {
        let id = self.next_op();
        self.send(Cmd::Continue { id });
        id
    }

    pub fn abort_op(&self) -> u64 {
        let id = self.next_op();
        self.send(Cmd::Abort { id });
        id
    }

    pub fn fetch(&self) -> u64 {
        let id = self.next_op();
        self.send(Cmd::Fetch { id });
        id
    }

    pub fn pull(&self, strategy: PullStrategy) -> u64 {
        let id = self.next_op();
        self.send(Cmd::Pull { id, strategy });
        id
    }

    pub fn push(&self, opts: PushOptions) -> u64 {
        let id = self.next_op();
        self.send(Cmd::Push { id, opts });
        id
    }

    pub fn pull_branch(&self, branch: String) -> u64 {
        let id = self.next_op();
        self.send(Cmd::PullBranch { id, branch });
        id
    }

    pub fn push_branch(&self, branch: String, force_with_lease: bool) -> u64 {
        let id = self.next_op();
        self.send(Cmd::PushBranch {
            id,
            branch,
            force_with_lease,
        });
        id
    }

    /// 请求 worker 退出。**契约(B1)**:命令边界生效,不抢占——飞行中的
    /// libgit2 操作(网络/凭据弹窗)跑完才退出;不 join 线程(UI 不阻塞)。
    /// 测试里要等 TempDir 删除前 worker 放手,用 `is_closed()` 轮询
    /// (见 worker/tests.rs 的 wait_until 模式),否则 Windows 上目录删除
    /// 可能因文件句柄未释放而静默失败,%TEMP% 泄漏堆积。
    pub fn shutdown(&self) {
        self.send(Cmd::Shutdown);
    }
}

/// UI 侧接收 worker 事件的接收端；按 generation 过滤陈旧的读结果。
pub struct EventRx {
    rx: Receiver<RepoEvent>,
    gens: GenCounters,
    closed: Arc<AtomicBool>,
}

impl EventRx {
    /// 返回下一个未过期的事件，若尚无事件就绪则返回 `None`。
    pub fn try_recv(&self) -> Option<RepoEvent> {
        loop {
            match self.rx.try_recv() {
                Ok(event) => {
                    if self.is_stale(&event) {
                        continue;
                    }
                    return Some(event);
                }
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => return None,
            }
        }
    }

    /// 最多阻塞 `timeout` 以等待下一个未过期的事件。
    pub fn recv_timeout(&self, timeout: Duration) -> Result<RepoEvent, RecvTimeoutError> {
        let start = Instant::now();
        loop {
            let remaining = timeout.saturating_sub(start.elapsed());
            {
                let event = self.rx.recv_timeout(remaining)?;
                if self.is_stale(&event) {
                    continue;
                }
                return Ok(event);
            }
        }
    }

    /// worker 停止后返回 true。
    pub fn is_disconnected(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    fn is_stale(&self, event: &RepoEvent) -> bool {
        match event {
            RepoEvent::Snapshot {
                r#gen: event_gen, ..
            } => *event_gen != GenCounters::latest(&self.gens.snapshot),
            RepoEvent::Diff {
                r#gen: event_gen, ..
            } => *event_gen != GenCounters::latest(&self.gens.diff),
            RepoEvent::Stats {
                r#gen: event_gen, ..
            } => *event_gen != GenCounters::latest(&self.gens.stats),
            RepoEvent::Graph {
                r#gen: event_gen, ..
            } => *event_gen != GenCounters::latest(&self.gens.graph),
            RepoEvent::CommitDetail {
                r#gen: event_gen, ..
            } => *event_gen != GenCounters::latest(&self.gens.commit_detail),
            RepoEvent::CommitDiff {
                r#gen: event_gen, ..
            } => *event_gen != GenCounters::latest(&self.gens.commit_diff),
            RepoEvent::Meta {
                r#gen: event_gen, ..
            } => *event_gen != GenCounters::latest(&self.gens.meta),
            RepoEvent::OpFinished { .. }
            | RepoEvent::Job(_)
            | RepoEvent::SyncProgress(_)
            | RepoEvent::Error(_) => false,
        }
    }
}

struct WorkerCtx {
    tx: Sender<RepoEvent>,
    gens: GenCounters,
    event_closed: Arc<AtomicBool>,
    notifier: Arc<Mutex<Option<EventNotifier>>>,
}

impl WorkerCtx {
    fn emit(&self, event: RepoEvent) {
        send_event(&self.tx, &self.event_closed, &self.notifier, event);
    }
}

#[derive(Default)]
struct JobShared {
    started_sent: bool,
    finished: bool,
    finished_sent: bool,
    pending_progress: Option<SyncProgress>,
}

struct JobHandle {
    tx: Sender<RepoEvent>,
    event_closed: Arc<AtomicBool>,
    notifier: Arc<Mutex<Option<EventNotifier>>>,
    id: u64,
    label: String,
    shared: Arc<Mutex<JobShared>>,
}

impl JobHandle {
    fn start(ctx: &WorkerCtx, id: u64, label: &str) -> Self {
        let label = label.to_string();
        let shared = Arc::new(Mutex::new(JobShared::default()));
        let handle = JobHandle {
            tx: ctx.tx.clone(),
            event_closed: Arc::clone(&ctx.event_closed),
            notifier: Arc::clone(&ctx.notifier),
            id,
            label: label.clone(),
            shared: Arc::clone(&shared),
        };

        let tx = ctx.tx.clone();
        let event_closed = Arc::clone(&ctx.event_closed);
        let notifier = Arc::clone(&ctx.notifier);
        let shared_for_thread = Arc::clone(&shared);
        let label_for_thread = label.clone();
        let spawned = thread::Builder::new()
            .name("gitg-job".to_string())
            .spawn(move || {
                thread::sleep(JOB_DELAY);
                let mut guard = lock_shared(&shared_for_thread);
                if guard.finished || guard.started_sent {
                    if guard.finished && crate::git::git2_engine::trace_progress_enabled() {
                        eprintln!(
                            "[gitg] job suppressed (<{:?}) label={}",
                            JOB_DELAY, label_for_thread
                        );
                    }
                    return;
                }
                guard.started_sent = true;
                send_event(
                    &tx,
                    &event_closed,
                    &notifier,
                    RepoEvent::Job(Job {
                        id,
                        label: label_for_thread.clone(),
                        state: JobState::Started,
                    }),
                );
                if let Some(sync) = guard.pending_progress.take() {
                    if crate::git::git2_engine::trace_progress_enabled() {
                        eprintln!(
                            "[gitg] job progress publish id={id} label={:?} op={:?} stage={} done={} total={}",
                            label_for_thread.clone(),
                            sync.op,
                            sync.stage,
                            sync.done,
                            sync.total
                                .map(|t| t.to_string())
                                .unwrap_or_else(|| "-".into())
                        );
                    }
                    let progress_job = Job {
                        id,
                        label: label_for_thread,
                        state: JobState::Progress {
                            done: sync.done,
                            total: sync.total,
                        },
                    };
                    send_event(&tx, &event_closed, &notifier, RepoEvent::Job(progress_job));
                    send_event(&tx, &event_closed, &notifier, RepoEvent::SyncProgress(sync));
                }
            });

        if spawned.is_err() {
            let mut guard = lock_shared(&shared);
            if !guard.finished && !guard.started_sent {
                guard.started_sent = true;
                send_event(
                    &ctx.tx,
                    &ctx.event_closed,
                    &ctx.notifier,
                    RepoEvent::Job(Job {
                        id,
                        label,
                        state: JobState::Started,
                    }),
                );
            }
        }

        handle
    }

    fn progress(&self, progress: SyncProgress) {
        let mut guard = lock_shared(&self.shared);
        if guard.finished {
            return;
        }
        if guard.started_sent {
            let state = JobState::Progress {
                done: progress.done,
                total: progress.total,
            };
            send_event(
                &self.tx,
                &self.event_closed,
                &self.notifier,
                RepoEvent::Job(Job {
                    id: self.id,
                    label: self.label.clone(),
                    state,
                }),
            );
            send_event(
                &self.tx,
                &self.event_closed,
                &self.notifier,
                RepoEvent::SyncProgress(progress),
            );
        } else {
            guard.pending_progress = Some(progress);
        }
    }

    fn finish(&self) {
        let mut guard = lock_shared(&self.shared);
        if guard.finished {
            return;
        }
        guard.finished = true;
        if guard.started_sent && !guard.finished_sent {
            guard.finished_sent = true;
            send_event(
                &self.tx,
                &self.event_closed,
                &self.notifier,
                RepoEvent::Job(Job {
                    id: self.id,
                    label: self.label.clone(),
                    state: JobState::Finished,
                }),
            );
        }
    }
}

impl Drop for JobHandle {
    fn drop(&mut self) {
        self.finish();
    }
}

fn lock_shared(shared: &Mutex<JobShared>) -> MutexGuard<'_, JobShared> {
    match shared.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

fn send_event(
    tx: &Sender<RepoEvent>,
    event_closed: &AtomicBool,
    notifier: &Mutex<Option<EventNotifier>>,
    event: RepoEvent,
) {
    if tx.send(event).is_ok() {
        let callback = match notifier.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        if let Some(callback) = callback {
            callback();
        }
    } else {
        event_closed.store(true, Ordering::SeqCst);
    }
}

fn panic_message(payload: Box<dyn Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown panic".to_string()
    }
}

fn stale(generation: u64, latest: u64) -> bool {
    // m3:与 UI 侧 EventRx::is_stale 同一判据(!=)。gen 只增不减(u64 回绕在
    // 实际寿命内不可达,见 GenCounters 注释);旧版 worker 侧用 <、UI 侧用
    // !=,回绕后两侧对「谁陈旧」给出相反答案,白算一轮。
    generation != latest
}

fn compute_meta<E: GitEngine>(engine: &mut E) -> Result<RepoMeta, GitError> {
    let branches = engine.branches()?;
    let worktrees = engine.worktrees()?;
    let op_state = engine.op_state()?;
    let capabilities = engine.capabilities();
    Ok(RepoMeta {
        op_state,
        worktrees,
        branches,
        capabilities,
    })
}

fn refresh_meta<E: GitEngine>(engine: &mut E, ctx: &WorkerCtx) {
    let result = compute_meta(engine);
    let generation = GenCounters::latest(&ctx.gens.meta);
    ctx.emit(RepoEvent::Meta {
        r#gen: generation,
        result,
    });
}

fn refresh_snapshot<E: GitEngine>(engine: &mut E, ctx: &WorkerCtx) {
    match engine.snapshot() {
        Ok(snapshot) => {
            let generation = GenCounters::latest(&ctx.gens.snapshot);
            ctx.emit(RepoEvent::Snapshot {
                r#gen: generation,
                snapshot,
            });
        }
        Err(err) => ctx.emit(RepoEvent::Error(err)),
    }
}

fn handle_write<E: GitEngine>(
    engine: &mut E,
    ctx: &WorkerCtx,
    next_job_id: &mut u64,
    id: u64,
    op: OpKind,
    label: &str,
    action: impl FnOnce(&mut E, &JobHandle) -> Result<OpOutcome, GitError>,
) {
    let job_id = *next_job_id;
    *next_job_id = next_job_id.wrapping_add(1);
    let job = JobHandle::start(ctx, job_id, label);
    let result = action(engine, &job);
    job.finish();
    ctx.emit(RepoEvent::OpFinished {
        id,
        op,
        result: result.clone(),
    });
    if result.is_ok() {
        // B1:通道已关(UI 关闭了仓库)就跳过收尾刷新——事件没人收,旧行为
        // 还会白跑一轮 libgit2 的 snapshot+meta。
        //
        // B2(时序契约,记录在案):收尾刷新与 UI 侧存在「盖戳竞态」——UI 处理
        // OpFinished 时会 request_meta,若 worker 的 refresh_meta 在那之后才读
        // latest,同一 gen 的 Meta 会双发双收(UI 的 != 过滤无法区分自动刷新与
        // 显式请求)。结局是幂等重复应用或旧结果被丢弃后靠重请求自愈,无用户
        // 可见错误;每次成功写操作后系统性发生但代价一轮 libgit2 读取。改成
        // 单一真源(由 UI 统一请求)需动事件协议,权衡记录见 REVIEW-2027-01-02.md。
        if !ctx.event_closed.load(Ordering::SeqCst) {
            refresh_snapshot(engine, ctx);
            refresh_meta(engine, ctx);
        }
    }
}

fn process_command<E: GitEngine>(engine: &mut E, cmd: Cmd, ctx: &WorkerCtx, next_job_id: &mut u64) {
    match cmd {
        Cmd::Snapshot { generation } => {
            if stale(generation, GenCounters::latest(&ctx.gens.snapshot)) {
                return;
            }
            let result = engine.snapshot();
            if stale(generation, GenCounters::latest(&ctx.gens.snapshot)) {
                return;
            }
            match result {
                Ok(snapshot) => ctx.emit(RepoEvent::Snapshot {
                    r#gen: generation,
                    snapshot,
                }),
                Err(err) => ctx.emit(RepoEvent::Error(err)),
            }
        }
        Cmd::Diff {
            generation,
            path,
            area,
        } => {
            if stale(generation, GenCounters::latest(&ctx.gens.diff)) {
                return;
            }
            let result = engine.diff(&path, area);
            if stale(generation, GenCounters::latest(&ctx.gens.diff)) {
                return;
            }
            ctx.emit(RepoEvent::Diff {
                r#gen: generation,
                path,
                area,
                result,
            });
        }
        Cmd::Stats { generation } => {
            if stale(generation, GenCounters::latest(&ctx.gens.stats)) {
                return;
            }
            let result = engine.stats();
            if stale(generation, GenCounters::latest(&ctx.gens.stats)) {
                return;
            }
            ctx.emit(RepoEvent::Stats {
                r#gen: generation,
                result,
            });
        }
        Cmd::Graph {
            generation,
            limit,
            skip,
        } => {
            if stale(generation, GenCounters::latest(&ctx.gens.graph)) {
                return;
            }
            let result = engine.graph(limit, skip);
            if stale(generation, GenCounters::latest(&ctx.gens.graph)) {
                return;
            }
            ctx.emit(RepoEvent::Graph {
                r#gen: generation,
                page: result,
            });
        }
        Cmd::CommitDetail { generation, oid } => {
            if stale(generation, GenCounters::latest(&ctx.gens.commit_detail)) {
                return;
            }
            let result = engine.commit_detail(&oid);
            if stale(generation, GenCounters::latest(&ctx.gens.commit_detail)) {
                return;
            }
            ctx.emit(RepoEvent::CommitDetail {
                r#gen: generation,
                oid,
                result,
            });
        }
        Cmd::CommitDiff {
            generation,
            oid,
            path,
        } => {
            if stale(generation, GenCounters::latest(&ctx.gens.commit_diff)) {
                return;
            }
            let result = engine.commit_diff(&oid, &path);
            if stale(generation, GenCounters::latest(&ctx.gens.commit_diff)) {
                return;
            }
            ctx.emit(RepoEvent::CommitDiff {
                r#gen: generation,
                oid,
                path,
                result,
            });
        }
        Cmd::Meta { generation } => {
            if stale(generation, GenCounters::latest(&ctx.gens.meta)) {
                return;
            }
            let result = compute_meta(engine);
            if stale(generation, GenCounters::latest(&ctx.gens.meta)) {
                return;
            }
            ctx.emit(RepoEvent::Meta {
                r#gen: generation,
                result,
            });
        }
        Cmd::Stage { id, path } => handle_write(
            engine,
            ctx,
            next_job_id,
            id,
            OpKind::Stage,
            "暂存",
            |engine, _job| {
                engine.stage(&path)?;
                Ok(OpOutcome::Unit)
            },
        ),
        Cmd::Unstage { id, path } => handle_write(
            engine,
            ctx,
            next_job_id,
            id,
            OpKind::Unstage,
            "取消暂存",
            |engine, _job| {
                engine.unstage(&path)?;
                Ok(OpOutcome::Unit)
            },
        ),
        Cmd::StageAll { id } => handle_write(
            engine,
            ctx,
            next_job_id,
            id,
            OpKind::StageAll,
            "暂存",
            |engine, _job| {
                engine.stage_all()?;
                Ok(OpOutcome::Unit)
            },
        ),
        Cmd::UnstageAll { id } => handle_write(
            engine,
            ctx,
            next_job_id,
            id,
            OpKind::UnstageAll,
            "取消暂存",
            |engine, _job| {
                engine.unstage_all()?;
                Ok(OpOutcome::Unit)
            },
        ),
        Cmd::Commit { id, message } => handle_write(
            engine,
            ctx,
            next_job_id,
            id,
            OpKind::Commit,
            "提交",
            |engine, _job| {
                let oid = engine.commit(&message)?;
                Ok(OpOutcome::Commit { oid })
            },
        ),
        Cmd::Checkout { id, branch } => handle_write(
            engine,
            ctx,
            next_job_id,
            id,
            OpKind::Checkout,
            "切换分支",
            |engine, _job| {
                engine.checkout_branch(&branch)?;
                Ok(OpOutcome::Unit)
            },
        ),
        Cmd::Merge { id, branch } => handle_write(
            engine,
            ctx,
            next_job_id,
            id,
            OpKind::Merge,
            "合并",
            |engine, _job| {
                engine.merge(&branch)?;
                Ok(OpOutcome::Unit)
            },
        ),
        Cmd::Rebase { id, onto } => handle_write(
            engine,
            ctx,
            next_job_id,
            id,
            OpKind::Rebase,
            "变基",
            |engine, _job| {
                engine.rebase(&onto)?;
                Ok(OpOutcome::Unit)
            },
        ),
        Cmd::Continue { id } => handle_write(
            engine,
            ctx,
            next_job_id,
            id,
            OpKind::Continue,
            "继续操作",
            |engine, _job| {
                engine.continue_op()?;
                Ok(OpOutcome::Unit)
            },
        ),
        Cmd::Abort { id } => handle_write(
            engine,
            ctx,
            next_job_id,
            id,
            OpKind::Abort,
            "中止操作",
            |engine, _job| {
                engine.abort_op()?;
                Ok(OpOutcome::Unit)
            },
        ),
        Cmd::Fetch { id } => handle_write(
            engine,
            ctx,
            next_job_id,
            id,
            OpKind::Fetch,
            "抓取",
            |engine, job| {
                let mut progress = |p: SyncProgress| job.progress(p);
                engine.fetch(None, &mut progress)?;
                Ok(OpOutcome::Unit)
            },
        ),
        Cmd::Pull { id, strategy } => handle_write(
            engine,
            ctx,
            next_job_id,
            id,
            OpKind::Pull,
            "拉取",
            |engine, job| {
                let mut progress = |p: SyncProgress| job.progress(p);
                engine.pull(strategy, &mut progress)?;
                Ok(OpOutcome::Unit)
            },
        ),
        Cmd::Push { id, opts } => handle_write(
            engine,
            ctx,
            next_job_id,
            id,
            OpKind::Push,
            "推送",
            |engine, job| {
                let mut progress = |p: SyncProgress| job.progress(p);
                let outcome = engine.push(opts, &mut progress)?;
                Ok(OpOutcome::Push(outcome))
            },
        ),
        Cmd::PullBranch { id, branch } => handle_write(
            engine,
            ctx,
            next_job_id,
            id,
            OpKind::PullBranch,
            "拉取分支",
            |engine, job| {
                let mut progress = |p: SyncProgress| job.progress(p);
                engine.fast_forward_branch(&branch, &mut progress)?;
                Ok(OpOutcome::Unit)
            },
        ),
        Cmd::PushBranch {
            id,
            branch,
            force_with_lease,
        } => handle_write(
            engine,
            ctx,
            next_job_id,
            id,
            OpKind::PushBranch,
            "推送分支",
            |engine, job| {
                let mut progress = |p: SyncProgress| job.progress(p);
                let outcome = engine.push_branch(&branch, force_with_lease, &mut progress)?;
                Ok(OpOutcome::Push(outcome))
            },
        ),
        Cmd::Shutdown => {}
    }
}

/// 启动一个拥有 `engine` 并按顺序处理命令的 worker 线程。
pub fn spawn_repo_worker<E: GitEngine + Send + 'static>(engine: E) -> (RepoHandle, EventRx) {
    let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
    let (event_tx, event_rx) = mpsc::channel::<RepoEvent>();
    let gens = GenCounters::new();
    let closed = Arc::new(AtomicBool::new(false));
    let event_closed = Arc::new(AtomicBool::new(false));
    let notifier: Arc<Mutex<Option<EventNotifier>>> = Arc::new(Mutex::new(None));

    let handle = RepoHandle {
        tx: cmd_tx,
        gens: gens.clone(),
        next_op_id: Arc::new(AtomicU64::new(0)),
        closed: Arc::clone(&closed),
        notifier: Arc::clone(&notifier),
    };
    let rx = EventRx {
        rx: event_rx,
        gens: gens.clone(),
        closed: Arc::clone(&closed),
    };

    let thread_gens = gens;
    let thread_closed = Arc::clone(&closed);
    let thread_event_closed = Arc::clone(&event_closed);
    let thread_notifier = notifier;
    let spawned = thread::Builder::new()
        .name("gitg-worker".to_string())
        .spawn(move || {
            struct ClosedGuard(Arc<AtomicBool>);
            impl Drop for ClosedGuard {
                fn drop(&mut self) {
                    self.0.store(true, Ordering::SeqCst);
                }
            }

            let _guard = ClosedGuard(thread_closed);
            let ctx = WorkerCtx {
                tx: event_tx,
                gens: thread_gens,
                event_closed: thread_event_closed,
                notifier: thread_notifier,
            };
            let mut engine = engine;
            let mut next_job_id: u64 = 1;

            while let Ok(cmd) = cmd_rx.recv() {
                let is_shutdown = matches!(&cmd, Cmd::Shutdown);
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    process_command(&mut engine, cmd, &ctx, &mut next_job_id);
                }));
                if let Err(payload) = outcome {
                    let detail = panic_message(payload);
                    ctx.emit(RepoEvent::Error(GitError {
                        kind: GitErrorKind::Other,
                        user_message: format!("仓库操作崩溃：{detail}"),
                        detail: String::new(),
                    }));
                }
                if is_shutdown || ctx.event_closed.load(Ordering::SeqCst) {
                    break;
                }
            }
        });

    if spawned.is_err() {
        closed.store(true, Ordering::SeqCst);
    }

    (handle, rx)
}

#[cfg(test)]
mod tests;
