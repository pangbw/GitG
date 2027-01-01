use super::*;

/// 从 snapshot.head 构造一个带 ahead/behind 的 HeadState。
fn normal_head(ahead: Option<usize>, behind: Option<usize>) -> HeadState {
    HeadState::Normal {
        branch: "main".to_string(),
        oid: "abc123".to_string(),
        ahead,
        behind,
    }
}

fn fetch_progress(percent: Option<u8>) -> SyncProgress {
    SyncProgress {
        op: SyncOp::Fetch,
        stage: "counting".to_string(),
        done: 3,
        total: Some(10),
        percent,
    }
}

/// 同步按钮百分比只属于正在跑的那个操作（gtask_29e6729e5e）。
#[test]
fn sync_button_percent_follows_the_running_op() {
    // 非 syncing -> None（指示器不再喂百分比）。
    assert_eq!(sync_button_percent(None, SyncOp::Fetch, None), None);
    // 在跑但不是这个操作 -> None。
    assert_eq!(
        sync_button_percent(
            Some(SyncOp::Fetch),
            SyncOp::Pull,
            Some(&fetch_progress(Some(30)))
        ),
        None
    );
    // fetch + 30% -> Some(30)。
    assert_eq!(
        sync_button_percent(
            Some(SyncOp::Fetch),
            SyncOp::Fetch,
            Some(&fetch_progress(Some(30)))
        ),
        Some(30)
    );
    // 进度事件没带百分比 -> None。
    assert_eq!(
        sync_button_percent(
            Some(SyncOp::Push),
            SyncOp::Push,
            Some(&fetch_progress(None))
        ),
        None
    );
}

/// 拉取按钮悬停提示的文案矩阵（gtask_f2540bf3f6）。
#[test]
fn pull_tooltip_covers_every_branch() {
    let head = normal_head(Some(2), Some(7));
    // 可点且落后 >= 1：带落后数。
    assert_eq!(
        pull_tooltip(Some(&head), true, false, None),
        "拉取 · 落后 7 个提交"
    );
    // 可点且落后 == Some(0)：保持原文案，不写「落后 0」。
    let up_to_date = normal_head(Some(0), Some(0));
    assert_eq!(
        pull_tooltip(Some(&up_to_date), true, false, None),
        "拉取（选择策略）"
    );
    // behind None（无上游/快照未到）：保持原文案。
    let no_upstream = normal_head(None, None);
    assert_eq!(
        pull_tooltip(Some(&no_upstream), true, false, None),
        "拉取（选择策略）"
    );
    // 游离 HEAD / 快照未到（None）：保持原文案。
    let detached = HeadState::Detached {
        oid: "abc123".to_string(),
    };
    assert_eq!(
        pull_tooltip(Some(&detached), true, false, None),
        "拉取（选择策略）"
    );
    assert_eq!(pull_tooltip(None, true, false, None), "拉取（选择策略）");
    // worker 断连：只说原因，不带落后数。
    assert_eq!(
        pull_tooltip(Some(&head), false, true, None),
        "仓库连接已断开"
    );
    // 同步中：按当前操作说原因，不带落后数。
    assert_eq!(
        pull_tooltip(Some(&head), false, false, Some(SyncOp::Fetch)),
        "正在抓取…"
    );
    assert_eq!(
        pull_tooltip(Some(&head), false, false, Some(SyncOp::Pull)),
        "正在拉取…"
    );
    assert_eq!(
        pull_tooltip(Some(&head), false, false, Some(SyncOp::Push)),
        "正在推送…"
    );
}

fn worktree(
    branch: Option<&str>,
    detached: bool,
    head_oid: Option<&str>,
    upstream: Option<&str>,
    ahead: Option<usize>,
    behind: Option<usize>,
    dirty_count: Option<usize>,
) -> WorktreeInfo {
    WorktreeInfo {
        name: "wt".to_string(),
        branch: branch.map(str::to_string),
        path: PathBuf::from("/tmp/wt"),
        is_current: true,
        is_main: true,
        upstream: upstream.map(str::to_string),
        ahead,
        behind,
        dirty_count,
        detached,
        head_oid: head_oid.map(str::to_string),
    }
}

#[test]
fn worktree_tab_formats_branch_dirty_and_upstream() {
    let info = worktree(
        Some("main"),
        false,
        Some("abcdef1234567890"),
        Some("origin/main"),
        Some(2),
        Some(1),
        Some(3),
    );
    let text = format_worktree_tab(&info, 3);
    assert_eq!(text.branch, "main");
    assert_eq!(text.dirty.as_deref(), Some("●3"));
    assert_eq!(text.upstream.as_deref(), Some("↑2 ↓1"));
    assert_eq!(text.full(), "main ●3 ↑2 ↓1");
}

#[test]
fn worktree_tab_hides_zero_dirty_and_keeps_zero_ahead_behind() {
    let info = worktree(
        Some("feature"),
        false,
        Some("abcdef1234567890"),
        Some("origin/feature"),
        Some(0),
        Some(0),
        Some(0),
    );
    let text = format_worktree_tab(&info, 0);
    assert_eq!(text.branch, "feature");
    assert!(text.dirty.is_none());
    assert_eq!(text.upstream.as_deref(), Some("↑0 ↓0"));
    assert_eq!(text.full(), "feature ↑0 ↓0");
}

#[test]
fn worktree_tab_shows_no_upstream_when_missing() {
    let info = worktree(Some("main"), false, Some("abc"), None, None, None, None);
    let text = format_worktree_tab(&info, 0);
    assert_eq!(text.upstream.as_deref(), Some("无上游"));
    assert_eq!(text.full(), "main 无上游");
}

#[test]
fn worktree_tab_formats_detached_and_unborn() {
    let detached = worktree(None, true, Some("1234567890abcdef"), None, None, None, None);
    let text = format_worktree_tab(&detached, 0);
    assert_eq!(text.branch, "HEAD@1234567");
    assert!(text.upstream.is_none());
    assert_eq!(text.full(), "HEAD@1234567");

    let unborn = worktree(None, false, None, None, None, None, None);
    let text = format_worktree_tab(&unborn, 0);
    assert_eq!(text.branch, "(未命名分支)");
    assert_eq!(text.upstream.as_deref(), Some("无上游"));
    assert_eq!(text.full(), "(未命名分支) 无上游");
}

#[test]
fn op_state_label_formats_each_variant() {
    assert_eq!(op_state_label(&RepoOpState::None), None);
    assert_eq!(
        op_state_label(&RepoOpState::Merging {
            source: "feature".into(),
            target: "main".into(),
        })
        .as_deref(),
        Some("合并中 · feature → main")
    );
    assert_eq!(
        op_state_label(&RepoOpState::Rebasing {
            source: "feature".into(),
            target: "main".into(),
            step: 2,
            total: Some(5),
        })
        .as_deref(),
        Some("变基中 2/5 · feature → main")
    );
    assert_eq!(
        op_state_label(&RepoOpState::Rebasing {
            source: "feature".into(),
            target: "main".into(),
            step: 2,
            total: None,
        })
        .as_deref(),
        Some("变基中 2 · feature → main")
    );
    assert_eq!(
        op_state_label(&RepoOpState::CherryPick {
            source: "abc".into(),
            target: "main".into(),
        })
        .as_deref(),
        Some("Cherry-pick 中")
    );
    assert_eq!(
        op_state_label(&RepoOpState::Revert {
            source: "abc".into(),
            target: "main".into(),
        })
        .as_deref(),
        Some("Revert 中")
    );
}

/// UX#10:推送/抓取的禁用态 tooltip 给原因,与 pull_tooltip 同口径——
/// 旧行为恒显「推送当前分支」「抓取远程更新」,点击被吞时用户拿不到解释。
#[test]
fn push_and_fetch_tooltips_explain_disabled_state() {
    let detached = HeadState::Detached {
        oid: "abc123".to_string(),
    };
    assert_eq!(
        push_tooltip(Some(&detached), true, false, None),
        "detached HEAD 不能推送，请先切换到本地分支"
    );
    assert_eq!(
        push_tooltip(None, true, false, None),
        "还没有提交，先提交后再推送"
    );
    assert_eq!(
        push_tooltip(Some(&normal_head(None, None)), true, false, None),
        "推送当前分支"
    );
    assert_eq!(
        push_tooltip(None, false, false, Some(SyncOp::Push)),
        "正在推送…"
    );
    assert_eq!(
        push_tooltip(None, false, true, None),
        "仓库连接已断开"
    );
    assert_eq!(
        fetch_tooltip(false, false, Some(SyncOp::Pull)),
        "正在拉取…"
    );
    assert_eq!(fetch_tooltip(true, true, None), "仓库连接已断开");
    assert_eq!(fetch_tooltip(true, false, None), "抓取远程更新");
}
