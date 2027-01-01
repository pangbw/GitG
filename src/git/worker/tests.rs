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
