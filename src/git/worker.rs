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
            match self.rx.recv_timeout(remaining) {
                Ok(event) => {
                    if self.is_stale(&event) {
                        continue;
                    }
                    return Ok(event);
                }
                Err(err) => return Err(err),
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
    generation < latest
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
        refresh_snapshot(engine, ctx);
        refresh_meta(engine, ctx);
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
mod tests {
    use super::*;
    use crate::git::types::{
        BranchInfo, Capabilities, CommitDetail, DiffArea, DiffLine, FileDiff, GraphPage, HeadState,
        Hunk, RepoMeta, RepoOpState, SyncOp, WorktreeInfo,
    };
    use std::path::Path;
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;

    type GraphCalls = Arc<Mutex<Vec<(usize, usize)>>>;

    #[derive(Default)]
    struct FakeEngine {
        snapshot_delay: Duration,
        diff_delay: Duration,
        stats_delay: Duration,
        write_delay: Duration,
        panic_on_diff: bool,
        fetch_progress: bool,
        snapshot_calls: Option<Arc<AtomicUsize>>,
        graph_calls: Option<GraphCalls>,
        graph_page: Option<GraphPage>,
    }

    impl FakeEngine {
        fn sleep(&self, duration: Duration) {
            if !duration.is_zero() {
                thread::sleep(duration);
            }
        }
    }

    fn empty_snapshot() -> Snapshot {
        Snapshot::new(HeadState::Unborn, Vec::new())
    }

    fn fake_diff() -> FileDiff {
        FileDiff {
            old_path: None,
            binary: false,
            truncated: false,
            additions: 1,
            deletions: 0,
            hunks: vec![Hunk {
                old_start: 0,
                old_lines: 0,
                new_start: 1,
                new_lines: 1,
                header: "@@ -0,0 +1,1 @@".to_string(),
                lines: vec![DiffLine {
                    kind: crate::git::types::DiffLineKind::Add,
                    old_lineno: None,
                    new_lineno: Some(1),
                    content: "fake".to_string(),
                }],
            }],
        }
    }

    impl GitEngine for FakeEngine {
        fn open(_path: &Path) -> Result<Self, GitError> {
            Ok(Self::default())
        }

        fn snapshot(&mut self) -> Result<Snapshot, GitError> {
            self.sleep(self.snapshot_delay);
            if let Some(calls) = &self.snapshot_calls {
                calls.fetch_add(1, Ordering::SeqCst);
            }
            Ok(empty_snapshot())
        }

        fn diff(&mut self, _path: &Path, _area: DiffArea) -> Result<FileDiff, GitError> {
            self.sleep(self.diff_delay);
            if self.panic_on_diff {
                panic!("fake diff panic");
            }
            Ok(fake_diff())
        }

        fn stats(&mut self) -> Result<Vec<FileStat>, GitError> {
            self.sleep(self.stats_delay);
            Ok(Vec::new())
        }

        fn stage(&mut self, _path: &Path) -> Result<(), GitError> {
            self.sleep(self.write_delay);
            Ok(())
        }

        fn unstage(&mut self, _path: &Path) -> Result<(), GitError> {
            self.sleep(self.write_delay);
            Ok(())
        }

        fn stage_all(&mut self) -> Result<(), GitError> {
            self.sleep(self.write_delay);
            Ok(())
        }

        fn unstage_all(&mut self) -> Result<(), GitError> {
            self.sleep(self.write_delay);
            Ok(())
        }

        fn commit(&mut self, _message: &str) -> Result<String, GitError> {
            self.sleep(self.write_delay);
            Ok("fake-oid".to_string())
        }

        fn graph(&mut self, limit: usize, skip: usize) -> Result<GraphPage, GitError> {
            if let Some(calls) = &self.graph_calls
                && let Ok(mut calls) = calls.lock()
            {
                calls.push((limit, skip));
            }
            Ok(self.graph_page.clone().unwrap_or(GraphPage {
                commits: Vec::new(),
                has_more: false,
                total: Some(0),
            }))
        }

        fn commit_detail(&mut self, _oid: &str) -> Result<CommitDetail, GitError> {
            Err(GitError {
                kind: GitErrorKind::Other,
                user_message: "not implemented in fake".to_string(),
                detail: String::new(),
            })
        }

        fn commit_diff(&mut self, _oid: &str, _path: &Path) -> Result<FileDiff, GitError> {
            Ok(fake_diff())
        }

        fn branches(&mut self) -> Result<Vec<BranchInfo>, GitError> {
            Ok(Vec::new())
        }

        fn worktrees(&mut self) -> Result<Vec<WorktreeInfo>, GitError> {
            Ok(Vec::new())
        }

        fn op_state(&mut self) -> Result<RepoOpState, GitError> {
            Ok(RepoOpState::None)
        }

        fn checkout_branch(&mut self, _branch: &str) -> Result<(), GitError> {
            self.sleep(self.write_delay);
            Ok(())
        }

        fn fetch(
            &mut self,
            _remote: Option<&str>,
            progress: &mut dyn FnMut(SyncProgress),
        ) -> Result<(), GitError> {
            if self.fetch_progress {
                progress(SyncProgress {
                    op: SyncOp::Fetch,
                    stage: "counting".to_string(),
                    done: 1,
                    total: Some(2),
                    percent: Some(50),
                });
            }
            self.sleep(self.write_delay);
            Ok(())
        }

        fn pull(
            &mut self,
            _strategy: PullStrategy,
            _progress: &mut dyn FnMut(SyncProgress),
        ) -> Result<(), GitError> {
            self.sleep(self.write_delay);
            Ok(())
        }

        fn push(
            &mut self,
            _opts: PushOptions,
            _progress: &mut dyn FnMut(SyncProgress),
        ) -> Result<PushOutcome, GitError> {
            self.sleep(self.write_delay);
            Ok(PushOutcome::Pushed)
        }

        fn fast_forward_branch(
            &mut self,
            _branch: &str,
            _progress: &mut dyn FnMut(SyncProgress),
        ) -> Result<(), GitError> {
            self.sleep(self.write_delay);
            Ok(())
        }

        fn push_branch(
            &mut self,
            _branch: &str,
            _force_with_lease: bool,
            _progress: &mut dyn FnMut(SyncProgress),
        ) -> Result<PushOutcome, GitError> {
            self.sleep(self.write_delay);
            Ok(PushOutcome::Pushed)
        }

        fn merge(&mut self, _branch: &str) -> Result<(), GitError> {
            self.sleep(self.write_delay);
            Ok(())
        }

        fn rebase(&mut self, _onto: &str) -> Result<(), GitError> {
            self.sleep(self.write_delay);
            Ok(())
        }

        fn continue_op(&mut self) -> Result<(), GitError> {
            self.sleep(self.write_delay);
            Ok(())
        }

        fn abort_op(&mut self) -> Result<(), GitError> {
            self.sleep(self.write_delay);
            Ok(())
        }

        fn capabilities(&mut self) -> Capabilities {
            Capabilities::default()
        }
    }

    fn recv_event(rx: &EventRx) -> RepoEvent {
        rx.recv_timeout(Duration::from_secs(2))
            .expect("expected worker event")
    }

    fn wait_until(mut condition: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            if condition() {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
        condition()
    }

    #[test]
    fn stale_query_results_are_dropped_by_worker() {
        let engine = FakeEngine {
            snapshot_delay: Duration::from_millis(50),
            ..Default::default()
        };
        let (handle, rx) = spawn_repo_worker(engine);
        let gen1 = handle.snapshot();
        let gen2 = handle.snapshot();
        assert_eq!(gen1, 1);
        assert_eq!(gen2, 2);

        let raw = rx
            .rx
            .recv_timeout(Duration::from_secs(2))
            .expect("expected snapshot event");
        match raw {
            RepoEvent::Snapshot {
                r#gen: event_gen, ..
            } => assert_eq!(event_gen, 2),
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(matches!(
            rx.rx.recv_timeout(Duration::from_millis(200)),
            Err(RecvTimeoutError::Timeout)
        ));
        handle.shutdown();
    }

    #[test]
    fn different_query_kinds_do_not_cancel_each_other() {
        let engine = FakeEngine {
            diff_delay: Duration::from_millis(60),
            ..Default::default()
        };
        let (handle, rx) = spawn_repo_worker(engine);
        let diff_gen = handle.diff(PathBuf::from("a.txt"), DiffArea::Unstaged);
        let snapshot_gen = handle.snapshot();
        assert_eq!(diff_gen, 1);
        assert_eq!(snapshot_gen, 1);

        let first = recv_event(&rx);
        let second = recv_event(&rx);
        assert!(matches!(
            first,
            RepoEvent::Diff { r#gen: event_gen, result: Ok(_), .. } if event_gen == diff_gen
        ));
        assert!(matches!(
            second,
            RepoEvent::Snapshot { r#gen: event_gen, .. } if event_gen == snapshot_gen
        ));
        handle.shutdown();
    }

    #[test]
    fn stats_query_is_generation_filtered_and_independent() {
        let engine = FakeEngine {
            stats_delay: Duration::from_millis(50),
            ..Default::default()
        };
        let (handle, rx) = spawn_repo_worker(engine);
        let gen1 = handle.stats();
        let gen2 = handle.stats();
        assert_eq!(gen1, 1);
        assert_eq!(gen2, 2);

        let raw = rx
            .rx
            .recv_timeout(Duration::from_secs(2))
            .expect("expected stats event");
        match raw {
            RepoEvent::Stats { r#gen, result } => {
                assert_eq!(r#gen, 2);
                assert!(result.is_ok());
            }
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(matches!(
            rx.rx.recv_timeout(Duration::from_millis(200)),
            Err(RecvTimeoutError::Timeout)
        ));
        handle.shutdown();
    }

    #[test]
    fn stats_and_snapshot_do_not_cancel_each_other() {
        let engine = FakeEngine {
            stats_delay: Duration::from_millis(30),
            ..Default::default()
        };
        let (handle, rx) = spawn_repo_worker(engine);
        let stats_gen = handle.stats();
        let snapshot_gen = handle.snapshot();
        assert_eq!(stats_gen, 1);
        assert_eq!(snapshot_gen, 1);

        let first = recv_event(&rx);
        let second = recv_event(&rx);
        assert!(matches!(
            first,
            RepoEvent::Stats { r#gen: event_gen, result: Ok(_) } if event_gen == stats_gen
        ));
        assert!(matches!(
            second,
            RepoEvent::Snapshot { r#gen: event_gen, .. } if event_gen == snapshot_gen
        ));
        handle.shutdown();
    }

    #[test]
    fn successful_write_auto_refreshes_snapshot() {
        let (handle, rx) = spawn_repo_worker(FakeEngine::default());
        let snapshot_gen = handle.snapshot();
        assert_eq!(snapshot_gen, 1);
        assert!(matches!(
            recv_event(&rx),
            RepoEvent::Snapshot { r#gen: 1, .. }
        ));

        let op_id = handle.stage(PathBuf::from("a.txt"));
        assert_eq!(op_id, 1);

        let finished = recv_event(&rx);
        match finished {
            RepoEvent::OpFinished { id, op, result } => {
                assert_eq!(id, 1);
                assert_eq!(op, OpKind::Stage);
                assert_eq!(result, Ok(OpOutcome::Unit));
            }
            other => panic!("expected OpFinished, got {other:?}"),
        }

        let snapshot = recv_event(&rx);
        match snapshot {
            RepoEvent::Snapshot {
                r#gen: event_gen, ..
            } => assert_eq!(event_gen, 1),
            other => panic!("expected Snapshot, got {other:?}"),
        }
        handle.shutdown();
    }

    #[test]
    fn fast_write_emits_no_job_events() {
        let (handle, rx) = spawn_repo_worker(FakeEngine::default());
        handle.stage(PathBuf::from("fast.txt"));
        let mut events = vec![recv_event(&rx), recv_event(&rx)];
        events.extend(rx.recv_timeout(Duration::from_millis(200)).ok());
        assert!(
            events
                .iter()
                .all(|event| !matches!(event, RepoEvent::Job(_)))
        );
        assert!(events.iter().any(|event| matches!(
            event,
            RepoEvent::OpFinished {
                op: OpKind::Stage,
                ..
            }
        )));
        assert!(
            events
                .iter()
                .any(|event| matches!(event, RepoEvent::Snapshot { .. }))
        );
        handle.shutdown();
    }

    #[test]
    fn slow_write_emits_started_and_finished_jobs() {
        let engine = FakeEngine {
            write_delay: Duration::from_millis(200),
            ..Default::default()
        };
        let (handle, rx) = spawn_repo_worker(engine);
        handle.stage(PathBuf::from("slow.txt"));

        let events: Vec<RepoEvent> = (0..4).map(|_| recv_event(&rx)).collect();
        let started = match &events[0] {
            RepoEvent::Job(job) => {
                assert_eq!(job.state, JobState::Started);
                job.id
            }
            other => panic!("expected Job Started first, got {other:?}"),
        };
        match &events[1] {
            RepoEvent::Job(job) => {
                assert_eq!(job.id, started);
                assert_eq!(job.state, JobState::Finished);
            }
            other => panic!("expected Job Finished second, got {other:?}"),
        }
        assert!(matches!(
            &events[2],
            RepoEvent::OpFinished {
                op: OpKind::Stage,
                result: Ok(OpOutcome::Unit),
                ..
            }
        ));
        assert!(matches!(&events[3], RepoEvent::Snapshot { .. }));

        handle.shutdown();
    }

    #[test]
    fn sync_progress_waits_for_started_job() {
        let engine = FakeEngine {
            write_delay: Duration::from_millis(200),
            fetch_progress: true,
            ..Default::default()
        };
        let (handle, rx) = spawn_repo_worker(engine);
        let op_id = handle.fetch();
        assert_eq!(op_id, 1);

        let events: Vec<RepoEvent> = (0..6).map(|_| recv_event(&rx)).collect();
        let started_index = events
            .iter()
            .position(|event| {
                matches!(
                    event,
                    RepoEvent::Job(Job {
                        state: JobState::Started,
                        ..
                    })
                )
            })
            .expect("expected Job Started");
        let progress_index = events
            .iter()
            .position(|event| {
                matches!(
                    event,
                    RepoEvent::Job(Job {
                        state: JobState::Progress { .. },
                        ..
                    })
                )
            })
            .expect("expected Job Progress");
        let sync_index = events
            .iter()
            .position(|event| matches!(event, RepoEvent::SyncProgress(_)))
            .expect("expected SyncProgress");
        let finished_index = events
            .iter()
            .position(|event| {
                matches!(
                    event,
                    RepoEvent::Job(Job {
                        state: JobState::Finished,
                        ..
                    })
                )
            })
            .expect("expected Job Finished");

        assert_eq!(started_index, 0);
        assert!(progress_index > started_index);
        assert!(sync_index > started_index);
        assert!(finished_index > progress_index);
        assert!(finished_index > sync_index);
        match &events[sync_index] {
            RepoEvent::SyncProgress(progress) => {
                assert_eq!(progress.op, SyncOp::Fetch);
                assert_eq!(progress.done, 1);
                assert_eq!(progress.total, Some(2));
            }
            _ => unreachable!(),
        }
        assert!(matches!(
            &events[4],
            RepoEvent::OpFinished {
                id: 1,
                op: OpKind::Fetch,
                result: Ok(OpOutcome::Unit)
            }
        ));
        assert!(matches!(&events[5], RepoEvent::Snapshot { .. }));
        handle.shutdown();
    }

    #[test]
    fn pull_and_push_branch_emit_expected_ops_and_refreshes() {
        let (handle, rx) = spawn_repo_worker(FakeEngine::default());
        let pull_id = handle.pull_branch("main".into());
        match recv_event(&rx) {
            RepoEvent::OpFinished { id, op, result } => {
                assert_eq!(id, pull_id);
                assert_eq!(op, OpKind::PullBranch);
                assert_eq!(result, Ok(OpOutcome::Unit));
            }
            other => panic!("expected PullBranch OpFinished, got {other:?}"),
        }
        let mut saw_snapshot = false;
        let mut saw_meta = false;
        for _ in 0..2 {
            match recv_event(&rx) {
                RepoEvent::Snapshot { .. } => saw_snapshot = true,
                RepoEvent::Meta { result, .. } => {
                    assert!(result.is_ok());
                    saw_meta = true;
                }
                other => panic!("unexpected refresh event: {other:?}"),
            }
        }
        assert!(saw_snapshot && saw_meta);

        let push_id = handle.push_branch("main".into(), false);
        match recv_event(&rx) {
            RepoEvent::OpFinished { id, op, result } => {
                assert_eq!(id, push_id);
                assert_eq!(op, OpKind::PushBranch);
                assert_eq!(result, Ok(OpOutcome::Push(PushOutcome::Pushed)));
            }
            other => panic!("expected PushBranch OpFinished, got {other:?}"),
        }
        let _ = recv_event(&rx);
        let _ = recv_event(&rx);
        handle.shutdown();
    }

    #[test]
    fn panic_in_engine_is_reported_and_worker_survives() {
        let engine = FakeEngine {
            panic_on_diff: true,
            ..Default::default()
        };
        let (handle, rx) = spawn_repo_worker(engine);
        let diff_gen = handle.diff(PathBuf::from("boom"), DiffArea::Unstaged);
        assert_eq!(diff_gen, 1);

        match recv_event(&rx) {
            RepoEvent::Error(err) => {
                assert_eq!(err.kind, GitErrorKind::Other);
                assert!(err.user_message.contains("仓库操作崩溃"));
            }
            other => panic!("expected Error event, got {other:?}"),
        }

        let snapshot_gen = handle.snapshot();
        assert_eq!(snapshot_gen, 1);
        match recv_event(&rx) {
            RepoEvent::Snapshot { r#gen: got, .. } => assert_eq!(got, snapshot_gen),
            other => panic!("expected Snapshot after panic, got {other:?}"),
        }
        handle.shutdown();
    }

    #[test]
    fn shutdown_and_dropped_handle_disconnect_rx() {
        let (handle, rx) = spawn_repo_worker(FakeEngine::default());
        handle.shutdown();
        assert!(wait_until(|| rx.is_disconnected()));
        assert!(rx.is_disconnected());
        assert!(wait_until(|| handle.is_closed()));

        let (handle, rx) = spawn_repo_worker(FakeEngine::default());
        drop(handle);
        assert!(wait_until(|| rx.is_disconnected()));
        assert!(rx.is_disconnected());
    }

    #[test]
    fn event_notifier_runs_when_worker_sends_events() {
        let (handle, rx) = spawn_repo_worker(FakeEngine::default());
        let count = Arc::new(AtomicUsize::new(0));
        let count_clone = Arc::clone(&count);
        handle.set_event_notifier(move || {
            count_clone.fetch_add(1, Ordering::SeqCst);
        });

        handle.snapshot();
        let _ = recv_event(&rx);
        assert!(wait_until(|| count.load(Ordering::SeqCst) >= 1));
        handle.shutdown();
    }

    #[test]
    fn event_rx_filters_stale_generations() {
        let gens = GenCounters::new();
        let (tx, raw_rx) = mpsc::channel();
        let rx = EventRx {
            rx: raw_rx,
            gens: gens.clone(),
            closed: Arc::new(AtomicBool::new(false)),
        };

        let stale_gen = GenCounters::next(&gens.snapshot);
        let fresh_gen = GenCounters::next(&gens.snapshot);
        assert_eq!(stale_gen, 1);
        assert_eq!(fresh_gen, 2);

        tx.send(RepoEvent::Snapshot {
            r#gen: stale_gen,
            snapshot: empty_snapshot(),
        })
        .unwrap();
        tx.send(RepoEvent::Snapshot {
            r#gen: fresh_gen,
            snapshot: empty_snapshot(),
        })
        .unwrap();

        match rx.try_recv() {
            Some(RepoEvent::Snapshot {
                r#gen: event_gen, ..
            }) => {
                assert_eq!(event_gen, fresh_gen)
            }
            other => panic!("expected fresh snapshot, got {other:?}"),
        }
        assert!(rx.try_recv().is_none());

        // 单独的过期事件会被跳过并报告为无事件。
        let stale_gen = GenCounters::next(&gens.snapshot);
        tx.send(RepoEvent::Snapshot {
            r#gen: stale_gen - 1,
            snapshot: empty_snapshot(),
        })
        .unwrap();
        assert!(rx.try_recv().is_none());

        let graph_stale = GenCounters::next(&gens.graph);
        let graph_fresh = GenCounters::next(&gens.graph);
        let page = GraphPage {
            commits: Vec::new(),
            has_more: true,
            total: Some(3),
        };
        tx.send(RepoEvent::Graph {
            r#gen: graph_stale,
            page: Ok(page.clone()),
        })
        .unwrap();
        tx.send(RepoEvent::Graph {
            r#gen: graph_fresh,
            page: Ok(page),
        })
        .unwrap();
        match rx.try_recv() {
            Some(RepoEvent::Graph {
                r#gen: event_gen, ..
            }) => {
                assert_eq!(event_gen, graph_fresh)
            }
            other => panic!("expected fresh graph, got {other:?}"),
        }
        assert!(rx.try_recv().is_none());

        let meta = RepoMeta {
            op_state: RepoOpState::None,
            worktrees: Vec::new(),
            branches: Vec::new(),
            capabilities: Capabilities::default(),
        };
        let meta_stale = GenCounters::next(&gens.meta);
        let meta_fresh = GenCounters::next(&gens.meta);
        tx.send(RepoEvent::Meta {
            r#gen: meta_stale,
            result: Ok(meta.clone()),
        })
        .unwrap();
        tx.send(RepoEvent::Meta {
            r#gen: meta_fresh,
            result: Ok(meta),
        })
        .unwrap();
        match rx.try_recv() {
            Some(RepoEvent::Meta {
                r#gen: event_gen, ..
            }) => {
                assert_eq!(event_gen, meta_fresh)
            }
            other => panic!("expected fresh meta, got {other:?}"),
        }
        assert!(rx.try_recv().is_none());
    }

    #[test]
    fn graph_query_forwards_paging_and_emits_page() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let page = GraphPage {
            commits: Vec::new(),
            has_more: true,
            total: Some(5),
        };
        let engine = FakeEngine {
            graph_calls: Some(Arc::clone(&calls)),
            graph_page: Some(page.clone()),
            ..Default::default()
        };
        let (handle, rx) = spawn_repo_worker(engine);
        let generation = handle.graph(2, 2);
        assert_eq!(generation, 1);
        match recv_event(&rx) {
            RepoEvent::Graph {
                r#gen,
                page: result,
            } => {
                assert_eq!(r#gen, generation);
                assert_eq!(result, Ok(page));
            }
            other => panic!("expected graph event, got {other:?}"),
        }
        let recorded = calls.lock().map(|calls| calls.clone()).unwrap_or_default();
        assert_eq!(recorded, vec![(2, 2)]);
        handle.shutdown();
    }

    #[test]
    fn meta_query_and_write_refresh_emit_meta_events() {
        let (handle, rx) = spawn_repo_worker(FakeEngine::default());
        let generation = handle.meta();
        assert_eq!(generation, 1);
        match recv_event(&rx) {
            RepoEvent::Meta { r#gen, result } => {
                assert_eq!(r#gen, 1);
                assert!(result.is_ok());
            }
            other => panic!("expected meta event, got {other:?}"),
        }

        handle.stage(PathBuf::from("a.txt"));
        let mut saw_snapshot = false;
        let mut saw_meta = false;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && !(saw_snapshot && saw_meta) {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(RepoEvent::Snapshot { .. }) => saw_snapshot = true,
                Ok(RepoEvent::Meta { result, .. }) => {
                    assert!(result.is_ok());
                    saw_meta = true;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        assert!(saw_snapshot && saw_meta);
        handle.shutdown();
    }
}
