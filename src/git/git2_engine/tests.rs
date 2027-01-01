use super::*;
use crate::git::test_support::{commit_all, init_repo, write_file};
use crate::git::worker::{OpKind, OpOutcome, RepoEvent, spawn_repo_worker};
use git2::{IndexAddOption, MergeOptions, Signature};
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// 读回文件并统一换行符为 LF（G：Windows 上 git checkout / merge 会按
/// `core.autocrlf=true` 把 LF 写成 CRLF，测试断言先归一再比，
/// Windows 与 WSL 都能过；只动测试夹具，不动生产语义）。
fn read_file_lf(path: PathBuf) -> String {
    fs::read_to_string(path)
        .unwrap()
        .replace("\r\n", "\n")
}

fn find_entry<'a>(snapshot: &'a Snapshot, path: &str) -> &'a FileStatus {
    snapshot
        .entries
        .iter()
        .find(|entry| entry.path == Path::new(path))
        .expect("expected file status entry")
}

#[test]
fn empty_repo_and_untracked_file() {
    let (dir, _repo) = init_repo();
    let mut engine = Git2Engine::open(dir.path()).unwrap();

    let snapshot = engine.snapshot().unwrap();
    assert_eq!(snapshot.head, HeadState::Unborn);
    assert!(snapshot.entries.is_empty());

    write_file(dir.path(), "hello.txt", "one\ntwo\n");

    let snapshot = engine.snapshot().unwrap();
    assert_eq!(snapshot.head, HeadState::Unborn);
    assert_eq!(snapshot.entries.len(), 1);
    let entry = &snapshot.entries[0];
    assert_eq!(entry.path, PathBuf::from("hello.txt"));
    assert!(!entry.conflict);
    assert!(entry.staged.is_none());
    assert_eq!(
        entry.unstaged,
        Some(Change {
            kind: EntryKind::New,
            old_path: None
        })
    );

    let diff = engine
        .diff(Path::new("hello.txt"), DiffArea::Unstaged)
        .unwrap();
    assert!(!diff.binary);
    assert!(!diff.truncated);
    assert_eq!(diff.additions, 2);
    assert_eq!(diff.deletions, 0);
    assert_eq!(diff.hunks.len(), 1);
    let hunk = &diff.hunks[0];
    assert_eq!(hunk.old_start, 0);
    assert_eq!(hunk.old_lines, 0);
    assert_eq!(hunk.new_start, 1);
    assert_eq!(hunk.new_lines, 2);
    assert_eq!(hunk.header, "@@ -0,0 +1,2 @@");
    assert_eq!(hunk.lines.len(), 2);
    assert_eq!(hunk.lines[0].kind, DiffLineKind::Add);
    assert_eq!(hunk.lines[0].old_lineno, None);
    assert_eq!(hunk.lines[0].new_lineno, Some(1));
    assert_eq!(hunk.lines[0].content, "one");
    assert_eq!(hunk.lines[1].content, "two");
}

#[test]
fn normal_repo_staged_and_unstaged_changes() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "a.txt", "line1\nline2\n");
    commit_all(&repo, "init");

    write_file(dir.path(), "a.txt", "line1\nline2 changed\n");
    let mut engine = Git2Engine::open(dir.path()).unwrap();
    let snapshot = engine.snapshot().unwrap();
    match &snapshot.head {
        HeadState::Normal {
            branch,
            ahead,
            behind,
            ..
        } => {
            assert!(!branch.is_empty());
            assert_eq!(*ahead, None);
            assert_eq!(*behind, None);
        }
        other => panic!("expected normal head, got {other:?}"),
    }
    let entry = find_entry(&snapshot, "a.txt");
    assert!(!entry.has_both());
    assert!(entry.staged.is_none());
    assert_eq!(
        entry.unstaged.as_ref().map(|change| &change.kind),
        Some(&EntryKind::Modified)
    );

    {
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("a.txt")).unwrap();
        index.write().unwrap();
    }
    write_file(dir.path(), "a.txt", "line1\nline2 staged then modified\n");

    let snapshot = engine.snapshot().unwrap();
    let entry = find_entry(&snapshot, "a.txt");
    assert!(entry.has_both());
    assert_eq!(
        entry.staged.as_ref().map(|change| &change.kind),
        Some(&EntryKind::Modified)
    );
    assert_eq!(
        entry.unstaged.as_ref().map(|change| &change.kind),
        Some(&EntryKind::Modified)
    );

    let staged = engine.diff(Path::new("a.txt"), DiffArea::Staged).unwrap();
    let unstaged = engine.diff(Path::new("a.txt"), DiffArea::Unstaged).unwrap();
    assert_ne!(staged, unstaged);
    assert!(
        staged
            .hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .any(|line| line.kind == DiffLineKind::Add && line.content == "line2 changed")
    );
    assert!(
        unstaged
            .hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .any(|line| line.kind == DiffLineKind::Add
                && line.content == "line2 staged then modified")
    );
}

#[test]
fn staged_rename_is_detected() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "old.txt", "same content\nline2\n");
    commit_all(&repo, "init");

    fs::rename(dir.path().join("old.txt"), dir.path().join("new.txt")).unwrap();
    {
        let mut index = repo.index().unwrap();
        index.remove_path(Path::new("old.txt")).unwrap();
        index.add_path(Path::new("new.txt")).unwrap();
        index.write().unwrap();
    }

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    let snapshot = engine.snapshot().unwrap();
    let entry = find_entry(&snapshot, "new.txt");
    assert!(!entry.conflict);
    let staged = entry.staged.as_ref().expect("expected staged rename");
    assert_eq!(staged.kind, EntryKind::Renamed);
    assert_eq!(staged.old_path, Some(PathBuf::from("old.txt")));

    let diff = engine.diff(Path::new("new.txt"), DiffArea::Staged).unwrap();
    assert_eq!(diff.old_path, Some(PathBuf::from("old.txt")));
    assert!(!diff.binary);
    assert!(diff.hunks.is_empty());
    assert_eq!(diff.additions, 0);
    assert_eq!(diff.deletions, 0);
}

#[test]
fn binary_files_are_flagged() {
    let (dir, repo) = init_repo();
    fs::write(dir.path().join("data.bin"), b"\x00\x01\x02hello").unwrap();

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    let diff = engine
        .diff(Path::new("data.bin"), DiffArea::Unstaged)
        .unwrap();
    assert!(diff.binary);
    assert!(diff.hunks.is_empty());

    commit_all(&repo, "add binary");
    fs::write(dir.path().join("data.bin"), b"\x00\x01\x02world\x00").unwrap();
    let diff = engine
        .diff(Path::new("data.bin"), DiffArea::Unstaged)
        .unwrap();
    assert!(diff.binary);
    assert!(diff.hunks.is_empty());
}

#[test]
fn large_untracked_file_is_truncated() {
    let (dir, _repo) = init_repo();
    let content: String = (1..=20_050)
        .map(|index| format!("line {index}\n"))
        .collect();
    write_file(dir.path(), "big.txt", &content);

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    let diff = engine
        .diff(Path::new("big.txt"), DiffArea::Unstaged)
        .unwrap();
    assert!(diff.truncated);
    assert!(!diff.binary);
    assert_eq!(diff.additions, 20_050);
    let total_lines: usize = diff.hunks.iter().map(|hunk| hunk.lines.len()).sum();
    assert_eq!(total_lines, 20_000);
}

#[test]
fn head_states_with_upstream_and_detached() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "base.txt", "base\n");
    let base = commit_all(&repo, "base");
    let default_branch = repo.head().unwrap().shorthand().unwrap().to_string();

    repo.branch("feature", &repo.find_commit(base).unwrap(), false)
        .unwrap();
    repo.reference("refs/remotes/origin/main", base, true, "test")
        .unwrap();
    {
        let mut config = repo.config().unwrap();
        config
            .set_str("remote.origin.url", "file:///nonexistent")
            .unwrap();
        config
            .set_str("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*")
            .unwrap();
        config.set_str("branch.feature.remote", "origin").unwrap();
        config
            .set_str("branch.feature.merge", "refs/heads/main")
            .unwrap();
    }
    repo.set_head("refs/heads/feature").unwrap();
    write_file(dir.path(), "feature.txt", "feature\n");
    let feature_commit = commit_all(&repo, "feature work");

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    let snapshot = engine.snapshot().unwrap();
    match snapshot.head {
        HeadState::Normal {
            branch,
            oid,
            ahead,
            behind,
        } => {
            assert_eq!(branch, "feature");
            assert_eq!(oid, feature_commit.to_string());
            assert_eq!(ahead, Some(1));
            assert_eq!(behind, Some(0));
        }
        other => panic!("expected normal head, got {other:?}"),
    }

    let branches = engine.branches().unwrap();
    let feature = branches
        .iter()
        .find(|branch| !branch.is_remote && branch.name == "feature")
        .expect("feature branch");
    assert!(feature.is_current);
    assert_eq!(feature.upstream.as_deref(), Some("origin/main"));
    assert_eq!(feature.ahead, Some(1));
    assert_eq!(feature.behind, Some(0));
    assert!(
        branches
            .iter()
            .any(|branch| branch.is_remote && branch.name == "origin/main")
    );
    assert!(
        branches
            .iter()
            .any(|branch| !branch.is_remote && branch.name == default_branch)
    );

    repo.set_head_detached(feature_commit).unwrap();
    let snapshot = engine.snapshot().unwrap();
    assert_eq!(
        snapshot.head,
        HeadState::Detached {
            oid: feature_commit.to_string()
        }
    );
}

#[test]
fn error_mapping_table_covers_every_kind_with_readable_chinese() {
    use git2::{ErrorClass, ErrorCode};
    // 映射表：底层原始错误 -> 期望 kind 与中文 user_message 片段。
    let cases: Vec<(git2::Error, GitErrorKind, &str)> = vec![
        (
            git2::Error::new(
                ErrorCode::NotFound,
                ErrorClass::Http,
                "unexpected http status code: 404",
            ),
            GitErrorKind::NotFound,
            "远程仓库不存在或无权访问",
        ),
        (
            git2::Error::new(
                ErrorCode::Auth,
                ErrorClass::Http,
                "unexpected http status code: 401",
            ),
            GitErrorKind::Auth,
            "认证失败 · 请检查令牌、凭据助手或 SSH 密钥",
        ),
        (
            git2::Error::new(
                ErrorCode::Auth,
                ErrorClass::Http,
                "unexpected http status code: 403",
            ),
            // 403 文案中性化：认证或权限被拒，不再一律「认证失败」。
            GitErrorKind::Auth,
            "认证或权限被拒",
        ),
        (
            git2::Error::new(
                ErrorCode::GenericError,
                ErrorClass::Http,
                "unexpected http status code: 407",
            ),
            GitErrorKind::Auth,
            "代理需要认证",
        ),
        (
            git2::Error::new(
                ErrorCode::GenericError,
                ErrorClass::Ssh,
                "host key verification failed",
            ),
            GitErrorKind::Network,
            "主机密钥",
        ),
        (
            git2::Error::new(
                ErrorCode::Auth,
                ErrorClass::Callback,
                "credential callback failed: authentication required",
            ),
            GitErrorKind::Auth,
            "认证失败",
        ),
        (
            git2::Error::new(
                ErrorCode::Certificate,
                ErrorClass::Ssl,
                "SSL error: error:0A000126:SSL routines::unexpected eof while reading",
            ),
            GitErrorKind::Network,
            "与远程的安全连接失败 · 请检查网络、代理或证书",
        ),
        (
            git2::Error::new(
                ErrorCode::GenericError,
                ErrorClass::Net,
                "connection refused",
            ),
            GitErrorKind::Network,
            "无法连接远程服务器",
        ),
        (
            git2::Error::new(
                ErrorCode::GenericError,
                ErrorClass::Net,
                "failed to resolve address for github.com: hostname not found",
            ),
            GitErrorKind::Network,
            "无法连接远程服务器",
        ),
        (
            git2::Error::new(
                ErrorCode::NotFastForward,
                ErrorClass::Reference,
                "cannot push non-fastforwardable reference",
            ),
            GitErrorKind::NonFastForward,
            "远端有新的提交，请先拉取再推送",
        ),
        (
            git2::Error::new(
                ErrorCode::GenericError,
                ErrorClass::Reference,
                "failed to push some refs",
            ),
            GitErrorKind::NonFastForward,
            "远端有新的提交，请先拉取再推送",
        ),
        (
            git2::Error::new(
                ErrorCode::GenericError,
                ErrorClass::Os,
                "failed to lock file '.git/index.lock': File exists",
            ),
            GitErrorKind::Locked,
            "仓库正被其他工具占用，请稍后重试",
        ),
        (
            git2::Error::new(
                ErrorCode::GenericError,
                ErrorClass::Invalid,
                "unexpected failure XYZ",
            ),
            GitErrorKind::Other,
            "操作失败 · 详情见悬停提示",
        ),
    ];
    // 用户文案里不能漏出底层库原文前缀。
    let banned = ["error:", "SSL", "unexpected http", "status code"];
    for (err, want_kind, want_msg) in cases {
        let raw = err.message().to_string();
        let mapped = git_error(err);
        assert_eq!(mapped.kind, want_kind, "kind mismatch for {raw}");
        assert!(
            mapped.user_message.contains(want_msg),
            "user_message={} 不包含 {want_msg}（原文 {raw}）",
            mapped.user_message
        );
        for bad in banned {
            assert!(
                !mapped.user_message.contains(bad),
                "user_message 泄漏底层原文 {bad}：{}",
                mapped.user_message
            );
        }
        // 原始错误必须保留在 detail 里，供悬停提示/复制排查。
        assert!(
            mapped.detail.contains(&raw),
            "detail 丢了原始错误：{}",
            mapped.detail
        );
    }
    // 每个 kind 的兜底文案都必须非空且干净。
    let all_kinds = [
        GitErrorKind::NotARepo,
        GitErrorKind::Io,
        GitErrorKind::NotFound,
        GitErrorKind::Auth,
        GitErrorKind::Network,
        GitErrorKind::Conflict,
        GitErrorKind::NonFastForward,
        GitErrorKind::Locked,
        GitErrorKind::NothingToCommit,
        GitErrorKind::InvalidMessage,
        GitErrorKind::Unsupported,
        GitErrorKind::Other,
    ];
    for kind in all_kinds {
        let msg = fallback_message(kind);
        assert!(!msg.trim().is_empty(), "{kind:?} 缺少兜底文案");
        for bad in banned {
            assert!(!msg.contains(bad), "{kind:?} 兜底文案泄漏 {bad}: {msg}");
        }
    }
}

#[test]
fn merge_conflict_is_reported_and_parsed() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "conflict.txt", "base\n");
    let base = commit_all(&repo, "base");
    let main_branch = repo.head().unwrap().shorthand().unwrap().to_string();

    repo.branch("other", &repo.find_commit(base).unwrap(), false)
        .unwrap();

    write_file(dir.path(), "conflict.txt", "ours\n");
    commit_all(&repo, "ours");

    repo.set_head("refs/heads/other").unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    repo.checkout_head(Some(&mut checkout)).unwrap();
    write_file(dir.path(), "conflict.txt", "theirs\n");
    let theirs = commit_all(&repo, "theirs");

    repo.set_head(&format!("refs/heads/{main_branch}")).unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    repo.checkout_head(Some(&mut checkout)).unwrap();

    let annotated = repo.find_annotated_commit(theirs).unwrap();
    let mut merge_options = MergeOptions::new();
    repo.merge(&[&annotated], Some(&mut merge_options), None)
        .unwrap();

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    let snapshot = engine.snapshot().unwrap();
    let entry = find_entry(&snapshot, "conflict.txt");
    assert!(entry.conflict);
    assert!(entry.staged.is_none());
    assert!(entry.unstaged.is_none());

    match engine.op_state().unwrap() {
        RepoOpState::Merging { source, target } => {
            assert_eq!(target, main_branch);
            assert!(!source.is_empty());
            assert!(
                source == "other"
                    || source
                        .chars()
                        .all(|character| character.is_ascii_hexdigit())
            );
        }
        other => panic!("expected merging state, got {other:?}"),
    }

    let diff = engine
        .diff(Path::new("conflict.txt"), DiffArea::Conflict)
        .unwrap();
    assert!(!diff.binary);
    let lines: Vec<&DiffLine> = diff.hunks.iter().flat_map(|hunk| &hunk.lines).collect();
    assert!(
        lines
            .iter()
            .any(|line| line.kind == DiffLineKind::Del && line.content == "ours")
    );
    assert!(
        lines
            .iter()
            .any(|line| line.kind == DiffLineKind::Add && line.content == "theirs")
    );
    assert!(
        lines
            .iter()
            .any(|line| line.kind == DiffLineKind::Context
                && line.content.starts_with("<<<<<<<"))
    );
    assert!(
        lines
            .iter()
            .any(|line| line.kind == DiffLineKind::Context
                && line.content.starts_with("======="))
    );
    assert!(
        lines
            .iter()
            .any(|line| line.kind == DiffLineKind::Context
                && line.content.starts_with(">>>>>>>"))
    );
}

#[test]
fn read_only_operations_do_not_touch_index() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "a.txt", "hello\n");
    commit_all(&repo, "init");
    write_file(dir.path(), "a.txt", "hello world\n");

    let index_path = dir.path().join(".git/index");
    let before_mtime = fs::metadata(&index_path).unwrap().modified().unwrap();
    let before_bytes = fs::read(&index_path).unwrap();

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    let _ = engine.snapshot().unwrap();
    let _ = engine.diff(Path::new("a.txt"), DiffArea::Unstaged).unwrap();
    let _ = engine.diff(Path::new("a.txt"), DiffArea::Staged).unwrap();

    let after_mtime = fs::metadata(&index_path).unwrap().modified().unwrap();
    let after_bytes = fs::read(&index_path).unwrap();
    assert_eq!(before_mtime, after_mtime);
    assert_eq!(before_bytes, after_bytes);
    assert!(!dir.path().join(".git/index.lock").exists());
}

#[test]
fn graph_commit_detail_and_capabilities() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "a.txt", "one\n");
    let first = commit_all(&repo, "first commit");

    let object = repo.find_object(first, None).unwrap();
    repo.tag_lightweight("v0.1", &object, false).unwrap();
    repo.branch("feature", &repo.find_commit(first).unwrap(), false)
        .unwrap();

    write_file(dir.path(), "a.txt", "one\ntwo\n");
    let second = commit_all(&repo, "second commit");

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    let rows = engine.graph(10, 0).unwrap().commits;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].hash, second.to_string());
    assert_eq!(rows[0].subject, "second commit");
    assert_eq!(rows[0].author, "Test");
    assert_eq!(rows[0].parents, vec![first.to_string()]);
    assert!(
        rows[0]
            .refs
            .iter()
            .any(|badge| badge.kind == RefKind::Head && badge.name == "HEAD")
    );
    assert_eq!(rows[0].lane, 0);
    assert_eq!(
        rows[0].edges,
        vec![GraphEdge {
            from_lane: 0,
            to_lane: 0,
            kind: EdgeKind::Straight,
        }]
    );

    let first_row = rows
        .iter()
        .find(|row| row.hash == first.to_string())
        .unwrap();
    assert!(
        first_row
            .refs
            .iter()
            .any(|badge| badge.kind == RefKind::LocalBranch && badge.name == "feature")
    );
    assert!(
        first_row
            .refs
            .iter()
            .any(|badge| badge.kind == RefKind::Tag && badge.name == "#v0.1")
    );

    let detail = engine.commit_detail(&second.to_string()).unwrap();
    assert_eq!(detail.hash, second.to_string());
    assert_eq!(detail.subject, "second commit");
    assert_eq!(detail.author, "Test");
    assert_eq!(detail.email, "test@example.com");
    assert_eq!(detail.parents, vec![first.to_string()]);
    assert_eq!(detail.files.len(), 1);
    assert_eq!(detail.files[0].path, PathBuf::from("a.txt"));
    assert_eq!(detail.files[0].kind, EntryKind::Modified);
    assert_eq!(detail.files[0].additions, 1);
    assert_eq!(detail.files[0].deletions, 0);
    assert_eq!(detail.additions, 1);
    assert_eq!(detail.deletions, 0);

    let diff = engine
        .commit_diff(&second.to_string(), Path::new("a.txt"))
        .unwrap();
    assert_eq!(diff.additions, 1);
    assert_eq!(diff.deletions, 0);
    assert!(
        diff.hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .any(|line| line.kind == DiffLineKind::Add && line.content == "two")
    );

    let worktrees = engine.worktrees().unwrap();
    assert!(
        worktrees
            .iter()
            .any(|worktree| worktree.is_main && worktree.is_current)
    );
    assert_eq!(engine.op_state().unwrap(), RepoOpState::None);

    let capabilities = engine.capabilities();
    assert!(!capabilities.hooks_supported);
    if let Some(version) = &capabilities.git_cli_version {
        assert!(
            version
                .chars()
                .next()
                .is_some_and(|character| character.is_ascii_digit())
        );
        assert!(version.contains('.'));
    }
}
#[test]
fn stage_untracked_file_and_modification() {
    let (dir, _repo) = init_repo();
    write_file(dir.path(), "new.txt", "one\n");
    let mut engine = Git2Engine::open(dir.path()).unwrap();

    engine.stage(Path::new("new.txt")).unwrap();
    let snapshot = engine.snapshot().unwrap();
    let entry = find_entry(&snapshot, "new.txt");
    assert_eq!(
        entry.staged,
        Some(Change {
            kind: EntryKind::New,
            old_path: None
        })
    );
    assert!(entry.unstaged.is_none());
    assert!(!entry.has_both());

    write_file(dir.path(), "new.txt", "one\ntwo\n");
    let snapshot = engine.snapshot().unwrap();
    let entry = find_entry(&snapshot, "new.txt");
    assert_eq!(
        entry.staged.as_ref().map(|change| &change.kind),
        Some(&EntryKind::New)
    );
    assert_eq!(
        entry.unstaged.as_ref().map(|change| &change.kind),
        Some(&EntryKind::Modified)
    );
    assert!(entry.has_both());

    let err = engine.stage(Path::new("../outside.txt")).unwrap_err();
    assert_eq!(err.kind, GitErrorKind::NotFound);
    let err = engine.stage(Path::new("missing.txt")).unwrap_err();
    assert_eq!(err.kind, GitErrorKind::NotFound);
}

#[test]
fn stage_deleted_file() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "gone.txt", "bye\n");
    commit_all(&repo, "initial");

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    fs::remove_file(dir.path().join("gone.txt")).unwrap();
    engine.stage(Path::new("gone.txt")).unwrap();

    let snapshot = engine.snapshot().unwrap();
    let entry = find_entry(&snapshot, "gone.txt");
    assert_eq!(
        entry.staged.as_ref().map(|change| &change.kind),
        Some(&EntryKind::Deleted)
    );
    assert!(entry.unstaged.is_none());
}

#[test]
fn unstage_new_file() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "base.txt", "base\n");
    commit_all(&repo, "initial");

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    write_file(dir.path(), "new.txt", "new\n");
    engine.stage(Path::new("new.txt")).unwrap();
    let snapshot = engine.snapshot().unwrap();
    let entry = find_entry(&snapshot, "new.txt");
    assert_eq!(
        entry.staged.as_ref().map(|change| &change.kind),
        Some(&EntryKind::New)
    );

    engine.unstage(Path::new("new.txt")).unwrap();
    let snapshot = engine.snapshot().unwrap();
    let entry = find_entry(&snapshot, "new.txt");
    assert!(entry.staged.is_none());
    assert_eq!(
        entry.unstaged.as_ref().map(|change| &change.kind),
        Some(&EntryKind::New)
    );

    // Unborn 仓库：unstage 仅从 index 中移除该条目。
    let (unborn_dir, _unborn_repo) = init_repo();
    let mut unborn_engine = Git2Engine::open(unborn_dir.path()).unwrap();
    write_file(unborn_dir.path(), "new.txt", "new\n");
    unborn_engine.stage(Path::new("new.txt")).unwrap();
    unborn_engine.unstage(Path::new("new.txt")).unwrap();
    let snapshot = unborn_engine.snapshot().unwrap();
    let entry = find_entry(&snapshot, "new.txt");
    assert!(entry.staged.is_none());
    assert_eq!(
        entry.unstaged.as_ref().map(|change| &change.kind),
        Some(&EntryKind::New)
    );
}

#[test]
fn unstage_staged_rename_restores_old_path() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "old.txt", "same content\nline2\n");
    commit_all(&repo, "initial");
    let old_blob = repo
        .head()
        .unwrap()
        .peel_to_tree()
        .unwrap()
        .get_path(Path::new("old.txt"))
        .unwrap()
        .id();

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    fs::rename(dir.path().join("old.txt"), dir.path().join("new.txt")).unwrap();
    engine.stage(Path::new("old.txt")).unwrap();
    engine.stage(Path::new("new.txt")).unwrap();

    let snapshot = engine.snapshot().unwrap();
    let entry = find_entry(&snapshot, "new.txt");
    let staged = entry.staged.as_ref().expect("expected staged rename");
    assert_eq!(staged.kind, EntryKind::Renamed);
    assert_eq!(staged.old_path, Some(PathBuf::from("old.txt")));

    engine.unstage(Path::new("new.txt")).unwrap();
    let index = engine.repo.index().unwrap();
    let restored = index
        .get_path(Path::new("old.txt"), 0)
        .expect("old path restored in index");
    assert_eq!(restored.id, old_blob);
    assert!(index.get_path(Path::new("new.txt"), 0).is_none());

    let snapshot = engine.snapshot().unwrap();
    assert!(snapshot.entries.iter().all(|entry| entry.staged.is_none()));
}

#[test]
fn stage_all_and_unstage_all_mixed_changes() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "a.txt", "a1\n");
    write_file(dir.path(), "b.txt", "b1\n");
    commit_all(&repo, "initial");

    write_file(dir.path(), "a.txt", "a2\n");
    fs::remove_file(dir.path().join("b.txt")).unwrap();
    write_file(dir.path(), "c.txt", "c1\n");

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    engine.stage_all().unwrap();
    let snapshot = engine.snapshot().unwrap();
    assert_eq!(snapshot.entries.len(), 3);
    for entry in &snapshot.entries {
        assert!(entry.staged.is_some(), "expected staged entry: {entry:?}");
        assert!(
            entry.unstaged.is_none(),
            "expected clean workdir: {entry:?}"
        );
    }
    assert_eq!(
        find_entry(&snapshot, "a.txt")
            .staged
            .as_ref()
            .map(|change| &change.kind),
        Some(&EntryKind::Modified)
    );
    assert_eq!(
        find_entry(&snapshot, "b.txt")
            .staged
            .as_ref()
            .map(|change| &change.kind),
        Some(&EntryKind::Deleted)
    );
    assert_eq!(
        find_entry(&snapshot, "c.txt")
            .staged
            .as_ref()
            .map(|change| &change.kind),
        Some(&EntryKind::New)
    );

    engine.unstage_all().unwrap();
    let snapshot = engine.snapshot().unwrap();
    assert_eq!(snapshot.entries.len(), 3);
    for entry in &snapshot.entries {
        assert!(
            entry.staged.is_none(),
            "expected no staged entry: {entry:?}"
        );
    }
    assert_eq!(
        find_entry(&snapshot, "a.txt")
            .unstaged
            .as_ref()
            .map(|change| &change.kind),
        Some(&EntryKind::Modified)
    );
    assert_eq!(
        find_entry(&snapshot, "b.txt")
            .unstaged
            .as_ref()
            .map(|change| &change.kind),
        Some(&EntryKind::Deleted)
    );
    assert_eq!(
        find_entry(&snapshot, "c.txt")
            .unstaged
            .as_ref()
            .map(|change| &change.kind),
        Some(&EntryKind::New)
    );
}

#[test]
fn commit_success_updates_head_and_graph() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "a.txt", "one\n");
    commit_all(&repo, "initial");

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    write_file(dir.path(), "a.txt", "one\ntwo\n");
    engine.stage(Path::new("a.txt")).unwrap();
    let oid = engine.commit("second commit\n\nbody text").unwrap();
    assert_eq!(oid.len(), 40);
    assert!(oid.chars().all(|c| c.is_ascii_hexdigit()));

    let snapshot = engine.snapshot().unwrap();
    match snapshot.head {
        HeadState::Normal {
            oid: ref head_oid, ..
        } => assert_eq!(head_oid, &oid),
        other => panic!("expected normal head, got {other:?}"),
    }
    assert!(snapshot.entries.is_empty());

    let rows = engine.graph(10, 0).unwrap().commits;
    assert_eq!(rows[0].hash, oid);
    assert_eq!(rows[0].subject, "second commit");

    let detail = engine.commit_detail(&oid).unwrap();
    assert_eq!(detail.subject, "second commit");
    assert!(detail.body.contains("body text"));
}

#[test]
fn commit_validation_rejects_empty_message_and_nothing_to_commit() {
    let (dir, _repo) = init_repo();
    write_file(dir.path(), "a.txt", "one\n");
    let mut engine = Git2Engine::open(dir.path()).unwrap();

    let err = engine.commit("   \n").unwrap_err();
    assert_eq!(err.kind, GitErrorKind::InvalidMessage);
    assert_eq!(err.user_message, "提交信息不能为空");

    let err = engine.commit("valid message").unwrap_err();
    assert_eq!(err.kind, GitErrorKind::NothingToCommit);
    assert_eq!(err.user_message, "没有已暂存的改动");

    let (dir2, repo2) = init_repo();
    write_file(dir2.path(), "a.txt", "one\n");
    commit_all(&repo2, "initial");
    let mut engine2 = Git2Engine::open(dir2.path()).unwrap();
    let err = engine2.commit("nothing staged").unwrap_err();
    assert_eq!(err.kind, GitErrorKind::NothingToCommit);
    assert_eq!(err.user_message, "没有已暂存的改动");
}

#[test]
fn commit_rejects_conflicts() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "conflict.txt", "base\n");
    let base = commit_all(&repo, "base");
    let main_branch = repo.head().unwrap().shorthand().unwrap().to_string();

    repo.branch("other", &repo.find_commit(base).unwrap(), false)
        .unwrap();
    write_file(dir.path(), "conflict.txt", "ours\n");
    commit_all(&repo, "ours");

    repo.set_head("refs/heads/other").unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    repo.checkout_head(Some(&mut checkout)).unwrap();
    write_file(dir.path(), "conflict.txt", "theirs\n");
    let theirs = commit_all(&repo, "theirs");

    repo.set_head(&format!("refs/heads/{main_branch}")).unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    repo.checkout_head(Some(&mut checkout)).unwrap();
    let annotated = repo.find_annotated_commit(theirs).unwrap();
    let mut merge_options = MergeOptions::new();
    repo.merge(&[&annotated], Some(&mut merge_options), None)
        .unwrap();

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    let err = engine.commit("try to commit").unwrap_err();
    assert_eq!(err.kind, GitErrorKind::Conflict);
    assert_eq!(err.user_message, "还有冲突未解决，不能提交");
}

#[test]
fn commit_requires_identity() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "a.txt", "one\n");
    {
        let mut config = repo.config().unwrap();
        config.set_str("user.name", "").unwrap();
        config.set_str("user.email", "").unwrap();
    }

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    engine.stage(Path::new("a.txt")).unwrap();
    let err = engine.commit("needs identity").unwrap_err();
    assert_eq!(err.kind, GitErrorKind::Other);
    assert!(err.user_message.contains("git config user.name"));
    assert!(err.user_message.contains("git config user.email"));
}

#[test]
fn unborn_first_commit() {
    let (dir, _repo) = init_repo();
    write_file(dir.path(), "first.txt", "first\n");
    let mut engine = Git2Engine::open(dir.path()).unwrap();

    engine.stage(Path::new("first.txt")).unwrap();
    let oid = engine.commit("first commit").unwrap();
    assert_eq!(oid.len(), 40);

    let snapshot = engine.snapshot().unwrap();
    match snapshot.head {
        HeadState::Normal {
            oid: ref head_oid, ..
        } => assert_eq!(head_oid, &oid),
        other => panic!("expected normal head, got {other:?}"),
    }
    assert!(snapshot.entries.is_empty());

    let rows = engine.graph(10, 0).unwrap().commits;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].hash, oid);
}

#[test]
fn worker_end_to_end_stage_and_commit() {
    let (dir, _repo) = init_repo();
    write_file(dir.path(), "hello.txt", "hello\n");
    let engine = Git2Engine::open(dir.path()).unwrap();
    let (handle, rx) = spawn_repo_worker(engine);

    let stage_id = handle.stage(PathBuf::from("hello.txt"));
    let commit_id = handle.commit("initial commit".to_string());

    let mut commit_oid: Option<String> = None;
    let mut final_snapshot: Option<Snapshot> = None;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(RepoEvent::OpFinished { id, op, result }) => match op {
                OpKind::Stage => {
                    assert_eq!(id, stage_id);
                    assert_eq!(result, Ok(OpOutcome::Unit));
                }
                OpKind::Commit => {
                    assert_eq!(id, commit_id);
                    match result {
                        Ok(OpOutcome::Commit { oid }) => commit_oid = Some(oid),
                        other => panic!("unexpected commit result: {other:?}"),
                    }
                }
                other => panic!("unexpected op: {other:?}"),
            },
            Ok(RepoEvent::Snapshot { snapshot, .. }) => {
                if commit_oid.is_some() {
                    final_snapshot = Some(snapshot);
                    break;
                }
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }

    let oid = commit_oid.expect("expected commit oid");
    assert_eq!(oid.len(), 40);
    let snapshot = final_snapshot.expect("expected final snapshot");
    match snapshot.head {
        HeadState::Normal {
            oid: ref head_oid, ..
        } => assert_eq!(head_oid, &oid),
        other => panic!("expected normal head, got {other:?}"),
    }
    assert!(snapshot.entries.is_empty());
    handle.shutdown();
}
fn linear_three_commits() -> (TempDir, Repository, (Oid, Oid, Oid)) {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "a.txt", "one\n");
    let first = commit_all(&repo, "first");
    write_file(dir.path(), "a.txt", "two\n");
    let second = commit_all(&repo, "second");
    write_file(dir.path(), "a.txt", "three\n");
    let third = commit_all(&repo, "third");
    (dir, repo, (first, second, third))
}

#[test]
fn graph_linear_history_lanes_and_edges() {
    let (dir, _repo, (first, second, third)) = linear_three_commits();
    let mut engine = Git2Engine::open(dir.path()).unwrap();
    let rows = engine.graph(10, 0).unwrap().commits;
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows.iter().map(|row| row.hash.as_str()).collect::<Vec<_>>(),
        vec![third.to_string(), second.to_string(), first.to_string()]
    );
    for row in &rows {
        assert_eq!(row.lane, 0);
    }
    let straight = GraphEdge {
        from_lane: 0,
        to_lane: 0,
        kind: EdgeKind::Straight,
    };
    assert_eq!(rows[0].edges, vec![straight.clone()]);
    assert_eq!(rows[1].edges, vec![straight]);
    assert!(rows[2].edges.is_empty());
}

#[test]
fn graph_respects_limit() {
    let (dir, _repo, (first, second, third)) = linear_three_commits();
    let mut engine = Git2Engine::open(dir.path()).unwrap();
    let rows = engine.graph(2, 0).unwrap().commits;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].hash, third.to_string());
    assert_eq!(rows[1].hash, second.to_string());
    assert_ne!(rows[0].hash, first.to_string());
}

#[test]
fn graph_unborn_is_empty() {
    let (dir, _repo) = init_repo();
    let mut engine = Git2Engine::open(dir.path()).unwrap();
    let page = engine.graph(10, 0).unwrap();
    assert!(page.commits.is_empty());
    assert!(!page.has_more);
    assert_eq!(page.total, Some(0));
}

#[test]
fn graph_pages_and_caches_total() {
    let (dir, repo) = init_repo();
    for index in 0..5 {
        write_file(dir.path(), "a.txt", &format!("line {index}\n"));
        commit_all(&repo, &format!("commit {index}"));
    }
    let mut engine = Git2Engine::open(dir.path()).unwrap();

    let first = engine.graph(2, 0).unwrap();
    assert_eq!(first.commits.len(), 2);
    assert!(first.has_more);
    assert_eq!(first.total, Some(5));
    assert_eq!(engine.graph_total_recomputes, 1);

    let second = engine.graph(2, 0).unwrap();
    assert_eq!(second.total, Some(5));
    assert_eq!(second.commits, first.commits);
    assert_eq!(engine.graph_total_recomputes, 1);

    let second_page = engine.graph(2, 2).unwrap();
    assert_eq!(second_page.commits.len(), 2);
    assert!(second_page.has_more);
    assert_eq!(second_page.total, None);

    let last_page = engine.graph(2, 4).unwrap();
    assert_eq!(last_page.commits.len(), 1);
    assert!(!last_page.has_more);
    assert_eq!(last_page.total, None);
    assert_eq!(engine.graph_total_recomputes, 1);

    let beyond = engine.graph(2, 10).unwrap();
    assert!(beyond.commits.is_empty());
    assert!(!beyond.has_more);
    assert_eq!(beyond.total, None);
}

#[test]
fn graph_paged_merge_rows_match_full_graph() {
    let dir = crate::git::test_support::repo_with_merge_graph();
    let mut engine = Git2Engine::open(dir.path()).unwrap();
    let full = engine.graph(10, 0).unwrap();
    assert_eq!(full.commits.len(), 3);
    assert!(!full.has_more);
    assert_eq!(full.total, Some(3));

    let mut paged = Vec::new();
    for skip in 0..3 {
        let page = engine.graph(1, skip).unwrap();
        assert_eq!(page.commits.len(), 1);
        assert_eq!(page.has_more, skip < 2);
        assert_eq!(page.total, if skip == 0 { Some(3) } else { None });
        paged.extend(page.commits);
    }
    assert_eq!(paged, full.commits);
}

#[test]
fn graph_merge_commit_lanes_and_branch_edges() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "base.txt", "base\n");
    let base = commit_all(&repo, "base");
    let main_branch = repo.head().unwrap().shorthand().unwrap().to_string();
    repo.branch("b", &repo.find_commit(base).unwrap(), false)
        .unwrap();

    repo.set_head("refs/heads/b").unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    repo.checkout_head(Some(&mut checkout)).unwrap();
    write_file(dir.path(), "b.txt", "branch\n");
    let branch_commit = commit_all(&repo, "branch work");

    repo.set_head(&format!("refs/heads/{main_branch}")).unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    repo.checkout_head(Some(&mut checkout)).unwrap();
    let annotated = repo.find_annotated_commit(branch_commit).unwrap();
    repo.merge(&[&annotated], None, None).unwrap();
    let merge_tree_oid = {
        let mut index = repo.index().unwrap();
        let oid = index.write_tree().unwrap();
        index.write().unwrap();
        oid
    };
    let merge_tree = repo.find_tree(merge_tree_oid).unwrap();
    let signature = Signature::now("Test", "test@example.com").unwrap();
    let base_commit = repo.find_commit(base).unwrap();
    let branch_obj = repo.find_commit(branch_commit).unwrap();
    let merge_commit = repo
        .commit(
            Some("HEAD"),
            &signature,
            &signature,
            "merge b",
            &merge_tree,
            &[&base_commit, &branch_obj],
        )
        .unwrap();

    write_file(dir.path(), "after.txt", "after\n");
    let after = commit_all(&repo, "after merge");

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    let rows = engine.graph(10, 0).unwrap().commits;
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0].hash, after.to_string());
    assert_eq!(rows[1].hash, merge_commit.to_string());
    assert_eq!(rows[2].hash, branch_commit.to_string());
    assert_eq!(rows[3].hash, base.to_string());

    // 合并之后的新提交回到 lane 0。
    assert_eq!(rows[0].lane, 0);
    assert_eq!(
        rows[0].edges,
        vec![GraphEdge {
            from_lane: 0,
            to_lane: 0,
            kind: EdgeKind::Straight,
        }]
    );

    // 合并行保持在 lane 0，并分支到 lane 1 上的分支。
    assert_eq!(rows[1].lane, 0);
    assert!(rows[1].edges.contains(&GraphEdge {
        from_lane: 0,
        to_lane: 0,
        kind: EdgeKind::Straight,
    }));
    assert!(rows[1].edges.contains(&GraphEdge {
        from_lane: 0,
        to_lane: 1,
        kind: EdgeKind::BranchOut,
    }));

    // 分支提交位于 lane 1，并合并回 lane 0。
    assert_eq!(rows[2].lane, 1);
    assert!(rows[2].edges.contains(&GraphEdge {
        from_lane: 1,
        to_lane: 0,
        kind: EdgeKind::MergeIn,
    }));

    // 根提交回到 lane 0 且没有边。
    assert_eq!(rows[3].lane, 0);
    assert!(rows[3].edges.is_empty());

    let detail = engine.commit_detail(&merge_commit.to_string()).unwrap();
    assert_eq!(
        detail.parents,
        vec![base.to_string(), branch_commit.to_string()]
    );
}

#[test]
fn graph_ref_badges_are_ordered_and_located() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "a.txt", "one\n");
    let first = commit_all(&repo, "first");
    let current_branch = repo.head().unwrap().shorthand().unwrap().to_string();
    repo.branch("feature", &repo.find_commit(first).unwrap(), false)
        .unwrap();
    repo.tag_lightweight("v0.0", &repo.find_object(first, None).unwrap(), false)
        .unwrap();

    write_file(dir.path(), "a.txt", "two\n");
    let second = commit_all(&repo, "second");
    repo.branch("other", &repo.find_commit(second).unwrap(), false)
        .unwrap();
    repo.reference("refs/remotes/origin/main", second, true, "test")
        .unwrap();
    let second_obj = repo.find_object(second, None).unwrap();
    repo.tag_lightweight("v0.1", &second_obj, false).unwrap();
    let signature = Signature::now("Test", "test@example.com").unwrap();
    repo.tag("v0.2", &second_obj, &signature, "annotated tag", false)
        .unwrap();

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    let rows = engine.graph(10, 0).unwrap().commits;
    let head_row = rows
        .iter()
        .find(|row| row.hash == second.to_string())
        .unwrap();
    assert_eq!(
        head_row.refs.first(),
        Some(&RefBadge {
            name: "HEAD".to_string(),
            kind: RefKind::Head,
        })
    );
    let local: Vec<&RefBadge> = head_row
        .refs
        .iter()
        .filter(|badge| badge.kind == RefKind::LocalBranch)
        .collect();
    assert!(local.iter().any(|badge| badge.name == current_branch));
    assert!(local.iter().any(|badge| badge.name == "other"));
    assert_eq!(
        local.first().map(|badge| badge.name.as_str()),
        Some(current_branch.as_str())
    );
    assert!(
        head_row
            .refs
            .iter()
            .any(|badge| badge.kind == RefKind::Remote && badge.name == "origin/main")
    );
    assert!(
        head_row
            .refs
            .iter()
            .any(|badge| badge.kind == RefKind::Tag && badge.name == "#v0.1")
    );
    assert!(
        head_row
            .refs
            .iter()
            .any(|badge| badge.kind == RefKind::Tag && badge.name == "#v0.2")
    );
    let ranks: Vec<u8> = head_row
        .refs
        .iter()
        .map(|badge| match badge.kind {
            RefKind::Head => 0,
            RefKind::LocalBranch => 1,
            RefKind::Remote => 2,
            RefKind::Tag => 3,
        })
        .collect();
    assert!(ranks.windows(2).all(|pair| pair[0] <= pair[1]));

    let first_row = rows
        .iter()
        .find(|row| row.hash == first.to_string())
        .unwrap();
    assert!(
        first_row
            .refs
            .iter()
            .any(|badge| badge.kind == RefKind::LocalBranch && badge.name == "feature")
    );
    assert!(
        first_row
            .refs
            .iter()
            .any(|badge| badge.kind == RefKind::Tag && badge.name == "#v0.0")
    );
}

#[test]
fn commit_detail_covers_renames_adds_deletes_binary_and_message() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "old.txt", "line one\nline two\n");
    write_file(dir.path(), "remove_me.txt", "gone\n");
    let root = commit_all(&repo, "root subject\n\nroot body line");
    let mut engine = Git2Engine::open(dir.path()).unwrap();

    let root_detail = engine.commit_detail(&root.to_string()).unwrap();
    assert_eq!(root_detail.hash, root.to_string());
    assert_eq!(root_detail.subject, "root subject");
    assert_eq!(root_detail.body, "root body line");
    assert!(root_detail.parents.is_empty());
    assert_eq!(root_detail.author, "Test");
    assert_eq!(root_detail.email, "test@example.com");
    assert!(root_detail.time > 0);
    assert_eq!(root_detail.files.len(), 2);
    for file in &root_detail.files {
        assert_eq!(file.kind, EntryKind::New);
        assert!(file.old_path.is_none());
    }
    let old_file = root_detail
        .files
        .iter()
        .find(|file| file.path == Path::new("old.txt"))
        .unwrap();
    assert_eq!(old_file.additions, 2);
    assert_eq!(old_file.deletions, 0);
    assert_eq!(
        root_detail.additions,
        root_detail
            .files
            .iter()
            .map(|file| file.additions)
            .sum::<u32>()
    );
    assert_eq!(root_detail.deletions, 0);

    fs::rename(dir.path().join("old.txt"), dir.path().join("new.txt")).unwrap();
    fs::remove_file(dir.path().join("remove_me.txt")).unwrap();
    write_file(dir.path(), "added.txt", "brand new\nline 2\nline 3\n");
    fs::write(dir.path().join("binary.bin"), b"\x00\x01\x02binary").unwrap();
    {
        let mut index = repo.index().unwrap();
        index.remove_path(Path::new("old.txt")).unwrap();
        index.remove_path(Path::new("remove_me.txt")).unwrap();
        index.add_path(Path::new("new.txt")).unwrap();
        index.add_path(Path::new("added.txt")).unwrap();
        index.add_path(Path::new("binary.bin")).unwrap();
        index.write().unwrap();
    }
    let second = commit_all(&repo, "second subject\n\nsecond body\nline two");

    let detail = engine.commit_detail(&second.to_string()).unwrap();
    assert_eq!(detail.subject, "second subject");
    assert_eq!(detail.body, "second body\nline two");
    assert_eq!(detail.parents, vec![root.to_string()]);

    let renamed = detail
        .files
        .iter()
        .find(|file| file.path == Path::new("new.txt"))
        .unwrap();
    assert_eq!(renamed.kind, EntryKind::Renamed);
    assert_eq!(renamed.old_path, Some(PathBuf::from("old.txt")));
    assert_eq!(renamed.additions, 0);
    assert_eq!(renamed.deletions, 0);

    let added = detail
        .files
        .iter()
        .find(|file| file.path == Path::new("added.txt"))
        .unwrap();
    assert_eq!(added.kind, EntryKind::New);
    assert_eq!(added.additions, 3);

    let deleted = detail
        .files
        .iter()
        .find(|file| file.path == Path::new("remove_me.txt"))
        .unwrap();
    assert_eq!(deleted.kind, EntryKind::Deleted);
    assert_eq!(deleted.deletions, 1);

    let binary = detail
        .files
        .iter()
        .find(|file| file.path == Path::new("binary.bin"))
        .unwrap();
    assert_eq!(binary.additions, 0);
    assert_eq!(binary.deletions, 0);

    let total_additions: u32 = detail.files.iter().map(|file| file.additions).sum();
    let total_deletions: u32 = detail.files.iter().map(|file| file.deletions).sum();
    assert_eq!(detail.additions, total_additions);
    assert_eq!(detail.deletions, total_deletions);

    let err = engine.commit_detail(&"0".repeat(40)).unwrap_err();
    assert_eq!(err.kind, GitErrorKind::NotFound);
}

#[test]
fn commit_diff_handles_root_normal_rename_and_missing_paths() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "a.txt", "one\ntwo\n");
    write_file(dir.path(), "keep.txt", "keep\n");
    let root = commit_all(&repo, "root");
    let mut engine = Git2Engine::open(dir.path()).unwrap();

    let root_diff = engine
        .commit_diff(&root.to_string(), Path::new("a.txt"))
        .unwrap();
    assert!(!root_diff.binary);
    assert_eq!(root_diff.old_path, None);
    assert_eq!(root_diff.additions, 2);
    assert_eq!(root_diff.deletions, 0);
    let root_lines: Vec<&DiffLine> = root_diff
        .hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .collect();
    assert_eq!(root_lines.len(), 2);
    assert!(root_lines.iter().all(|line| line.kind == DiffLineKind::Add));
    assert_eq!(root_lines[0].content, "one");

    write_file(dir.path(), "a.txt", "one\nTWO\n");
    let second = commit_all(&repo, "modify a");
    let second_diff = engine
        .commit_diff(&second.to_string(), Path::new("a.txt"))
        .unwrap();
    assert_eq!(second_diff.additions, 1);
    assert_eq!(second_diff.deletions, 1);
    let lines: Vec<&DiffLine> = second_diff
        .hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .collect();
    assert!(
        lines
            .iter()
            .any(|line| line.kind == DiffLineKind::Add && line.content == "TWO")
    );
    assert!(
        lines
            .iter()
            .any(|line| line.kind == DiffLineKind::Del && line.content == "two")
    );

    fs::rename(dir.path().join("a.txt"), dir.path().join("renamed.txt")).unwrap();
    {
        let mut index = repo.index().unwrap();
        index.remove_path(Path::new("a.txt")).unwrap();
        index.add_path(Path::new("renamed.txt")).unwrap();
        index.write().unwrap();
    }
    let rename_commit = commit_all(&repo, "rename a");
    let rename_diff = engine
        .commit_diff(&rename_commit.to_string(), Path::new("renamed.txt"))
        .unwrap();
    assert_eq!(rename_diff.old_path, Some(PathBuf::from("a.txt")));
    assert!(rename_diff.hunks.is_empty());
    assert_eq!(rename_diff.additions, 0);
    assert_eq!(rename_diff.deletions, 0);

    let unchanged = engine
        .commit_diff(&second.to_string(), Path::new("keep.txt"))
        .unwrap_err();
    assert_eq!(unchanged.kind, GitErrorKind::NotFound);
    let missing = engine
        .commit_diff(&second.to_string(), Path::new("nope.txt"))
        .unwrap_err();
    assert_eq!(missing.kind, GitErrorKind::NotFound);
    let bad_oid = engine
        .commit_diff(&"0".repeat(40), Path::new("a.txt"))
        .unwrap_err();
    assert_eq!(bad_oid.kind, GitErrorKind::NotFound);
}
#[test]
fn branches_report_upstream_ahead_behind_and_unborn_branch() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "a.txt", "base\n");
    let base = commit_all(&repo, "base");
    let current = repo.head().unwrap().shorthand().unwrap().to_string();
    repo.branch("feature", &repo.find_commit(base).unwrap(), false)
        .unwrap();
    repo.branch("side", &repo.find_commit(base).unwrap(), false)
        .unwrap();
    repo.reference(
        &format!("refs/remotes/origin/{current}"),
        base,
        true,
        "test",
    )
    .unwrap();
    {
        let mut config = repo.config().unwrap();
        config
            .set_str("remote.origin.url", "file:///nonexistent")
            .unwrap();
        config
            .set_str("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*")
            .unwrap();
        config
            .set_str(&format!("branch.{current}.remote"), "origin")
            .unwrap();
        config
            .set_str(
                &format!("branch.{current}.merge"),
                &format!("refs/heads/{current}"),
            )
            .unwrap();
    }
    write_file(dir.path(), "a.txt", "ahead\n");
    let ahead_commit = commit_all(&repo, "ahead");

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    let branches = engine.branches().unwrap();
    let expected_upstream = format!("origin/{current}");
    let main = branches
        .iter()
        .find(|branch| !branch.is_remote && branch.name == current)
        .unwrap();
    assert!(main.is_current);
    assert_eq!(main.upstream.as_deref(), Some(expected_upstream.as_str()));
    assert_eq!(main.ahead, Some(1));
    assert_eq!(main.behind, Some(0));
    assert_eq!(main.oid, ahead_commit.to_string());

    for name in ["feature", "side"] {
        let branch = branches
            .iter()
            .find(|branch| !branch.is_remote && branch.name == name)
            .unwrap();
        assert!(!branch.is_current);
        assert!(branch.upstream.is_none());
        assert!(branch.ahead.is_none());
        assert!(branch.behind.is_none());
        assert_eq!(branch.oid, base.to_string());
    }
    let remote = branches
        .iter()
        .find(|branch| branch.is_remote && branch.name == expected_upstream)
        .unwrap();
    assert!(remote.upstream.is_none());
    assert!(remote.ahead.is_none());
    assert!(remote.behind.is_none());

    let (unborn_dir, _unborn_repo) = init_repo();
    let mut unborn_engine = Git2Engine::open(unborn_dir.path()).unwrap();
    let unborn_branches = unborn_engine.branches().unwrap();
    let unborn = unborn_branches
        .iter()
        .find(|branch| !branch.is_remote && branch.is_current)
        .expect("unborn current branch");
    assert!(!unborn.name.is_empty());
    assert_eq!(unborn.oid, "");
    assert!(unborn.upstream.is_none());
    assert!(unborn.ahead.is_none());
    assert!(unborn.behind.is_none());
}

#[test]
fn worktrees_report_branch_status_and_dirty_counts() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "base.txt", "base\n");
    let base = commit_all(&repo, "base");
    let main_branch = repo.head().unwrap().shorthand().unwrap().to_string();
    repo.branch("other", &repo.find_commit(base).unwrap(), false)
        .unwrap();

    let wt_parent = tempfile::tempdir().unwrap();
    let wt_path = wt_parent.path().join("wt1");
    let other_ref = repo.find_reference("refs/heads/other").unwrap();
    let mut opts = git2::WorktreeAddOptions::new();
    opts.reference(Some(&other_ref));
    let worktree = repo.worktree("wt1", &wt_path, Some(&opts)).unwrap();
    drop(worktree);

    write_file(dir.path(), "base.txt", "changed\n");
    fs::write(wt_path.join("untracked-wt.txt"), "x\n").unwrap();

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    let worktrees = engine.worktrees().unwrap();
    assert_eq!(worktrees.len(), 2);
    let main = worktrees
        .iter()
        .find(|worktree| worktree.is_main)
        .expect("main worktree");
    assert!(main.is_current);
    assert_eq!(normalize_path(&main.path), normalize_path(dir.path()));
    assert_eq!(main.branch.as_deref(), Some(main_branch.as_str()));
    assert_eq!(main.upstream, None);
    assert_eq!(main.ahead, None);
    assert_eq!(main.behind, None);
    assert_eq!(main.dirty_count, Some(1));
    assert!(!main.detached);
    assert_eq!(main.head_oid, Some(base.to_string()));

    let linked = worktrees
        .iter()
        .find(|worktree| !worktree.is_main)
        .expect("linked worktree");
    assert!(!linked.is_current);
    assert_eq!(normalize_path(&linked.path), normalize_path(&wt_path));
    assert_eq!(linked.name, "wt1");
    assert_eq!(linked.branch.as_deref(), Some("other"));
    assert_eq!(linked.upstream, None);
    assert_eq!(linked.ahead, None);
    assert_eq!(linked.behind, None);
    assert_eq!(linked.dirty_count, Some(1));
    assert!(!linked.detached);
    assert_eq!(linked.head_oid, Some(base.to_string()));
}

#[test]
fn op_state_reads_rebase_files() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "a.txt", "base\n");
    commit_all(&repo, "base");
    let mut engine = Git2Engine::open(dir.path()).unwrap();
    assert_eq!(engine.op_state().unwrap(), RepoOpState::None);

    let rebase_dir = repo.path().join("rebase-merge");
    fs::create_dir_all(&rebase_dir).unwrap();
    fs::write(rebase_dir.join("head-name"), "refs/heads/feature\n").unwrap();
    fs::write(
        rebase_dir.join("onto"),
        "1234567890abcdef1234567890abcdef12345678\n",
    )
    .unwrap();
    fs::write(rebase_dir.join("msgnum"), "2\n").unwrap();
    fs::write(rebase_dir.join("end"), "3\n").unwrap();
    match engine.op_state().unwrap() {
        RepoOpState::Rebasing {
            source,
            target,
            step,
            total,
        } => {
            assert_eq!(source, "1234567");
            assert_eq!(target, "feature");
            assert_eq!(step, 2);
            assert_eq!(total, Some(3));
        }
        other => panic!("expected rebasing state, got {other:?}"),
    }
    fs::remove_dir_all(&rebase_dir).unwrap();
    assert_eq!(engine.op_state().unwrap(), RepoOpState::None);

    let apply_dir = repo.path().join("rebase-apply");
    fs::create_dir_all(&apply_dir).unwrap();
    fs::write(apply_dir.join("head-name"), "refs/heads/applied\n").unwrap();
    fs::write(
        apply_dir.join("onto"),
        "abcdef1234567890abcdef1234567890abcdef12\n",
    )
    .unwrap();
    fs::write(apply_dir.join("next"), "1\n").unwrap();
    fs::write(apply_dir.join("last"), "4\n").unwrap();
    match engine.op_state().unwrap() {
        RepoOpState::Rebasing {
            source,
            target,
            step,
            total,
        } => {
            assert_eq!(source, "abcdef1");
            assert_eq!(target, "applied");
            assert_eq!(step, 1);
            assert_eq!(total, Some(4));
        }
        other => panic!("expected rebasing state, got {other:?}"),
    }
    fs::remove_dir_all(&apply_dir).unwrap();
    assert_eq!(engine.op_state().unwrap(), RepoOpState::None);
}

#[test]
fn op_state_detects_cherry_pick_and_revert() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "a.txt", "base\n");
    commit_all(&repo, "base");
    let branch = repo.head().unwrap().shorthand().unwrap().to_string();
    let mut engine = Git2Engine::open(dir.path()).unwrap();

    let cherry_oid = "1234567890abcdef1234567890abcdef12345678";
    fs::write(
        repo.path().join("CHERRY_PICK_HEAD"),
        format!("{cherry_oid}\n"),
    )
    .unwrap();
    match engine.op_state().unwrap() {
        RepoOpState::CherryPick { source, target } => {
            assert_eq!(source, "1234567");
            assert_eq!(target, branch);
        }
        other => panic!("expected cherry-pick state, got {other:?}"),
    }
    fs::write(
        repo.path().join("MERGE_MSG"),
        "cherry picked from commit abc\n",
    )
    .unwrap();
    assert!(matches!(
        engine.op_state().unwrap(),
        RepoOpState::CherryPick { source, .. } if source == "1234567"
    ));
    fs::remove_file(repo.path().join("CHERRY_PICK_HEAD")).unwrap();
    fs::remove_file(repo.path().join("MERGE_MSG")).unwrap();
    assert_eq!(engine.op_state().unwrap(), RepoOpState::None);

    let revert_oid = "abcdef1234567890abcdef1234567890abcdef12";
    fs::write(repo.path().join("REVERT_HEAD"), format!("{revert_oid}\n")).unwrap();
    match engine.op_state().unwrap() {
        RepoOpState::Revert { source, target } => {
            assert_eq!(source, "abcdef1");
            assert_eq!(target, branch);
        }
        other => panic!("expected revert state, got {other:?}"),
    }
    fs::remove_file(repo.path().join("REVERT_HEAD")).unwrap();
    assert_eq!(engine.op_state().unwrap(), RepoOpState::None);

    repo.set_head_detached(repo.head().unwrap().target().unwrap())
        .unwrap();
    fs::write(
        repo.path().join("CHERRY_PICK_HEAD"),
        format!("{cherry_oid}\n"),
    )
    .unwrap();
    match engine.op_state().unwrap() {
        RepoOpState::CherryPick { source, target } => {
            assert_eq!(source, "1234567");
            assert!(target.starts_with("HEAD@"));
        }
        other => panic!("expected cherry-pick state, got {other:?}"),
    }
}

#[test]
fn stats_counts_staged_unstaged_untracked_binary_and_rename() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "mod.txt", "one\ntwo\nthree\n");
    write_file(dir.path(), "del.txt", "gone\n");
    write_file(dir.path(), "rename_old.txt", "alpha\nbeta\n");
    write_file(dir.path(), "tracked.txt", "base\n");
    fs::write(dir.path().join("binary.dat"), b"\x00base").unwrap();
    commit_all(&repo, "base");

    // 已暂存修改：+2 -1。
    write_file(dir.path(), "mod.txt", "one\nTWO\nthree\nfour\n");
    // 已暂存新增：+3 -0。
    write_file(dir.path(), "new_staged.txt", "n1\nn2\nn3\n");
    // 已暂存删除：+0 -1。
    fs::remove_file(dir.path().join("del.txt")).unwrap();
    // 已暂存重命名：内容不变 +0 -0。
    fs::rename(
        dir.path().join("rename_old.txt"),
        dir.path().join("rename_new.txt"),
    )
    .unwrap();
    // 已暂存二进制修改：+0 -0。
    fs::write(dir.path().join("binary.dat"), b"\x00changed").unwrap();
    {
        let mut index = repo.index().unwrap();
        index.add_path(Path::new("mod.txt")).unwrap();
        index.add_path(Path::new("new_staged.txt")).unwrap();
        index.remove_path(Path::new("del.txt")).unwrap();
        index.remove_path(Path::new("rename_old.txt")).unwrap();
        index.add_path(Path::new("rename_new.txt")).unwrap();
        index.add_path(Path::new("binary.dat")).unwrap();
        index.write().unwrap();
    }

    // 未暂存修改：+1 -0。
    write_file(dir.path(), "tracked.txt", "base\nmore\n");
    // 未跟踪文本：+2 -0。
    write_file(dir.path(), "untracked.txt", "u1\nu2\n");
    // 未跟踪二进制：+0 -0。
    fs::write(dir.path().join("untracked_bin.bin"), b"\x00\x01\x02").unwrap();

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    let stats = engine.stats().unwrap();
    let find = |path: &str, area: DiffArea| -> Option<(u32, u32)> {
        stats
            .iter()
            .find(|stat| stat.path == Path::new(path) && stat.area == area)
            .map(|stat| (stat.additions, stat.deletions))
    };

    assert_eq!(find("mod.txt", DiffArea::Staged), Some((2, 1)));
    assert_eq!(find("new_staged.txt", DiffArea::Staged), Some((3, 0)));
    assert_eq!(find("del.txt", DiffArea::Staged), Some((0, 1)));
    assert_eq!(find("rename_new.txt", DiffArea::Staged), Some((0, 0)));
    assert_eq!(find("rename_old.txt", DiffArea::Staged), None);
    assert_eq!(find("binary.dat", DiffArea::Staged), Some((0, 0)));
    assert_eq!(find("tracked.txt", DiffArea::Unstaged), Some((1, 0)));
    assert_eq!(find("untracked.txt", DiffArea::Unstaged), Some((2, 0)));
    assert_eq!(find("untracked_bin.bin", DiffArea::Unstaged), Some((0, 0)));
    // 已暂存的改动不应出现在未暂存侧。
    assert_eq!(find("mod.txt", DiffArea::Unstaged), None);
}

#[test]
fn snapshot_conflicts_and_entries_are_from_same_index_read() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "conflict.txt", "base\n");
    let base = commit_all(&repo, "base");
    let main_branch = repo.head().unwrap().shorthand().unwrap().to_string();
    repo.branch("other", &repo.find_commit(base).unwrap(), false)
        .unwrap();

    write_file(dir.path(), "conflict.txt", "ours\n");
    commit_all(&repo, "ours");

    repo.set_head("refs/heads/other").unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    repo.checkout_head(Some(&mut checkout)).unwrap();
    write_file(dir.path(), "conflict.txt", "theirs\n");
    let theirs = commit_all(&repo, "theirs");

    repo.set_head(&format!("refs/heads/{main_branch}")).unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    repo.checkout_head(Some(&mut checkout)).unwrap();
    let annotated = repo.find_annotated_commit(theirs).unwrap();
    let mut merge_options = MergeOptions::new();
    repo.merge(&[&annotated], Some(&mut merge_options), None)
        .unwrap();

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    let snapshot = engine.snapshot().unwrap();
    let conflict_entries: Vec<&FileStatus> = snapshot
        .entries
        .iter()
        .filter(|entry| entry.conflict)
        .collect();
    assert!(!conflict_entries.is_empty());
    assert_eq!(snapshot.conflicts.len(), conflict_entries.len());
    let mut snapshot_paths: Vec<&PathBuf> =
        snapshot.conflicts.iter().map(|entry| &entry.path).collect();
    let mut entry_paths: Vec<&PathBuf> =
        conflict_entries.iter().map(|entry| &entry.path).collect();
    snapshot_paths.sort();
    entry_paths.sort();
    assert_eq!(snapshot_paths, entry_paths);
    assert!(
        conflict_entries
            .iter()
            .all(|entry| entry.staged.is_none() && entry.unstaged.is_none())
    );
    assert!(matches!(snapshot.op_state, RepoOpState::Merging { .. }));
    let status = snapshot.status();
    assert_eq!(status.head, snapshot.head);
    assert_eq!(status.op_state, snapshot.op_state);
    assert_eq!(status.conflicts, snapshot.conflicts);

    // 冲突条目不出现在 stats 中。
    let stats = engine.stats().unwrap();
    assert!(
        stats
            .iter()
            .all(|stat| stat.path != Path::new("conflict.txt"))
    );
}

#[test]
fn worker_meta_reports_worktrees_and_refreshes_after_write() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "a.txt", "one\n");
    commit_all(&repo, "base");
    write_file(dir.path(), "b.txt", "new\n");
    let engine = Git2Engine::open(dir.path()).unwrap();
    let (handle, rx) = spawn_repo_worker(engine);

    let generation = handle.meta();
    assert_eq!(generation, 1);
    let meta = match rx.recv_timeout(Duration::from_secs(2)).expect("meta event") {
        RepoEvent::Meta { r#gen, result } => {
            assert_eq!(r#gen, generation);
            result.expect("meta result")
        }
        other => panic!("unexpected event before meta: {other:?}"),
    };
    assert!(!meta.worktrees.is_empty());
    assert!(!meta.branches.is_empty());
    assert!(matches!(meta.op_state, RepoOpState::None));
    assert!(!meta.capabilities.hooks_supported);

    handle.stage(PathBuf::from("b.txt"));
    let mut saw_snapshot = false;
    let mut saw_meta = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !(saw_snapshot && saw_meta) {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(RepoEvent::Snapshot { .. }) => saw_snapshot = true,
            Ok(RepoEvent::Meta { result, .. }) => {
                assert!(result.is_ok());
                saw_meta = true;
            }
            Ok(RepoEvent::OpFinished {
                op: OpKind::Stage,
                result,
                ..
            }) => {
                assert_eq!(result, Ok(OpOutcome::Unit));
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    assert!(saw_snapshot && saw_meta);
    handle.shutdown();
}
struct RemoteFixture {
    _root: TempDir,
    bare: PathBuf,
    a_dir: PathBuf,
    b_dir: PathBuf,
    repo_a: Repository,
    repo_b: Repository,
    branch: String,
    base: Oid,
}

fn configure_test_repo(repo: &Repository) {
    let mut config = repo.config().unwrap();
    config.set_str("user.name", "Test").unwrap();
    config.set_str("user.email", "test@example.com").unwrap();
}

fn head_oid(repo: &Repository) -> Oid {
    repo.head().unwrap().target().unwrap()
}

fn make_remote_and_seed() -> RemoteFixture {
    let root = tempfile::tempdir().unwrap();
    let bare = root.path().join("remote.git");
    let bare_repo = Repository::init_bare(&bare).unwrap();

    let seed_dir = root.path().join("seed");
    let seed = Repository::init(&seed_dir).unwrap();
    configure_test_repo(&seed);
    write_file(&seed_dir, "base.txt", "base\n");
    commit_all(&seed, "base");
    let branch = seed.head().unwrap().shorthand().unwrap().to_string();
    let base = head_oid(&seed);
    seed.remote("origin", bare.to_str().unwrap()).unwrap();
    {
        let mut remote = seed.find_remote("origin").unwrap();
        let refspec = format!("refs/heads/{branch}:refs/heads/{branch}");
        remote.push(&[refspec.as_str()], None).unwrap();
    }
    drop(seed);
    bare_repo.set_head(&format!("refs/heads/{branch}")).unwrap();

    let a_dir = root.path().join("a");
    let b_dir = root.path().join("b");
    let repo_a = Repository::clone(bare.to_str().unwrap(), &a_dir).unwrap();
    configure_test_repo(&repo_a);
    let repo_b = Repository::clone(bare.to_str().unwrap(), &b_dir).unwrap();
    configure_test_repo(&repo_b);

    RemoteFixture {
        _root: root,
        bare,
        a_dir,
        b_dir,
        repo_a,
        repo_b,
        branch,
        base,
    }
}

#[test]
fn fetch_advances_remote_tracking_branch() {
    let fixture = make_remote_and_seed();
    let mut engine_a = Git2Engine::open(&fixture.a_dir).unwrap();
    let mut engine_b = Git2Engine::open(&fixture.b_dir).unwrap();
    write_file(&fixture.a_dir, "from-a.txt", "from a\n");
    commit_all(&fixture.repo_a, "a commit");
    let new_oid = head_oid(&fixture.repo_a);
    let mut push_progress = Vec::new();
    let outcome = engine_a
        .push(PushOptions::default(), &mut |progress| {
            push_progress.push(progress)
        })
        .unwrap();
    assert_eq!(outcome, PushOutcome::Pushed);
    assert!(!push_progress.is_empty());
    assert!(
        push_progress
            .iter()
            .all(|progress| progress.op == SyncOp::Push)
    );

    let mut fetch_progress = Vec::new();
    engine_b
        .fetch(None, &mut |progress| fetch_progress.push(progress))
        .unwrap();
    assert!(!fetch_progress.is_empty());
    assert!(
        fetch_progress
            .iter()
            .all(|progress| progress.op == SyncOp::Fetch)
    );
    let branches = engine_b.branches().unwrap();
    let expected_remote = format!("origin/{}", fixture.branch);
    let remote_branch = branches
        .iter()
        .find(|branch| branch.is_remote && branch.name == expected_remote)
        .unwrap();
    assert_eq!(remote_branch.oid, new_oid.to_string());
}

#[test]
fn first_push_sets_upstream_and_then_is_up_to_date() {
    let fixture = make_remote_and_seed();
    let branch = fixture.branch.clone();
    {
        let mut config = fixture.repo_a.config().unwrap();
        let _ = config.remove(&format!("branch.{branch}.remote"));
        let _ = config.remove(&format!("branch.{branch}.merge"));
    }
    if let Ok(mut reference) = fixture
        .repo_a
        .find_reference(&format!("refs/remotes/origin/{branch}"))
    {
        let _ = reference.delete();
    }
    write_file(&fixture.a_dir, "first.txt", "first\n");
    commit_all(&fixture.repo_a, "first local");

    let mut engine = Git2Engine::open(&fixture.a_dir).unwrap();
    let outcome = engine.push(PushOptions::default(), &mut |_| {}).unwrap();
    assert_eq!(outcome, PushOutcome::Pushed);

    let branches = engine.branches().unwrap();
    let main = branches
        .iter()
        .find(|branch_info| !branch_info.is_remote && branch_info.is_current)
        .unwrap();
    let expected_upstream = format!("origin/{branch}");
    assert_eq!(main.upstream.as_deref(), Some(expected_upstream.as_str()));
    let config = fixture.repo_a.config().unwrap();
    assert_eq!(
        config
            .get_string(&format!("branch.{branch}.remote"))
            .unwrap(),
        "origin"
    );
    assert_eq!(
        config
            .get_string(&format!("branch.{branch}.merge"))
            .unwrap(),
        format!("refs/heads/{branch}")
    );
    let outcome2 = engine.push(PushOptions::default(), &mut |_| {}).unwrap();
    assert_eq!(outcome2, PushOutcome::UpToDate);
}
#[test]
fn push_non_fast_forward_returns_rejected_outcome() {
    let fixture = make_remote_and_seed();
    let mut engine_a = Git2Engine::open(&fixture.a_dir).unwrap();
    write_file(&fixture.a_dir, "a.txt", "a\n");
    commit_all(&fixture.repo_a, "a1");
    assert_eq!(
        engine_a.push(PushOptions::default(), &mut |_| {}).unwrap(),
        PushOutcome::Pushed
    );
    write_file(&fixture.b_dir, "b.txt", "b\n");
    commit_all(&fixture.repo_b, "b1");
    let mut engine_b = Git2Engine::open(&fixture.b_dir).unwrap();
    let outcome = engine_b.push(PushOptions::default(), &mut |_| {}).unwrap();
    match outcome {
        PushOutcome::RejectedNonFastForward { remote_ahead } => {
            assert!(remote_ahead.is_some())
        }
        other => panic!("expected rejected outcome, got {other:?}"),
    }
}

#[test]
fn push_force_with_lease_precheck_and_forced_push() {
    let fixture = make_remote_and_seed();
    let branch = fixture.branch.clone();
    let mut engine_a = Git2Engine::open(&fixture.a_dir).unwrap();
    write_file(&fixture.a_dir, "a2.txt", "a2\n");
    commit_all(&fixture.repo_a, "a2");
    assert_eq!(
        engine_a.push(PushOptions::default(), &mut |_| {}).unwrap(),
        PushOutcome::Pushed
    );
    {
        let mut engine_b = Git2Engine::open(&fixture.b_dir).unwrap();
        engine_b.fetch(None, &mut |_| {}).unwrap();
    }
    {
        let base_commit = fixture.repo_b.find_commit(fixture.base).unwrap();
        fixture
            .repo_b
            .reset(base_commit.as_object(), ResetType::Hard, None)
            .unwrap();
        write_file(&fixture.b_dir, "b1.txt", "b1\n");
        commit_all(&fixture.repo_b, "b1");
    }
    let b_oid = head_oid(&fixture.repo_b);
    let mut engine_b = Git2Engine::open(&fixture.b_dir).unwrap();
    let outcome = engine_b
        .push(
            PushOptions {
                force_with_lease: true,
                set_upstream: false,
            },
            &mut |_| {},
        )
        .unwrap();
    assert_eq!(outcome, PushOutcome::Pushed);
    let bare_repo = Repository::open_bare(&fixture.bare).unwrap();
    let remote_refname = format!("refs/heads/{branch}");
    assert_eq!(
        bare_repo.find_reference(&remote_refname).unwrap().target(),
        Some(b_oid)
    );

    drop(engine_b);
    engine_a.fetch(None, &mut |_| {}).unwrap();
    {
        let origin_oid = fixture
            .repo_a
            .find_reference(&format!("refs/remotes/origin/{branch}"))
            .unwrap()
            .target()
            .unwrap();
        let origin_commit = fixture.repo_a.find_commit(origin_oid).unwrap();
        fixture
            .repo_a
            .reset(origin_commit.as_object(), ResetType::Hard, None)
            .unwrap();
    }
    write_file(&fixture.a_dir, "a3.txt", "a3\n");
    commit_all(&fixture.repo_a, "a3");
    let a_new = head_oid(&fixture.repo_a);
    drop(engine_a);
    let mut engine_a = Git2Engine::open(&fixture.a_dir).unwrap();
    assert_eq!(
        engine_a.push(PushOptions::default(), &mut |_| {}).unwrap(),
        PushOutcome::Pushed
    );

    let mut engine_b = Git2Engine::open(&fixture.b_dir).unwrap();
    let outcome = engine_b
        .push(
            PushOptions {
                force_with_lease: true,
                set_upstream: false,
            },
            &mut |_| {},
        )
        .unwrap();
    assert!(matches!(
        outcome,
        PushOutcome::RejectedNonFastForward { .. }
    ));
    assert_eq!(
        bare_repo.find_reference(&remote_refname).unwrap().target(),
        Some(a_new)
    );
}

#[test]
fn pull_ff_only_fast_forwards_and_rejects_divergence() {
    let fixture = make_remote_and_seed();
    let mut engine_a = Git2Engine::open(&fixture.a_dir).unwrap();
    let mut engine_b = Git2Engine::open(&fixture.b_dir).unwrap();
    write_file(&fixture.a_dir, "update.txt", "v2\n");
    commit_all(&fixture.repo_a, "update");
    let a2 = head_oid(&fixture.repo_a);
    assert_eq!(
        engine_a.push(PushOptions::default(), &mut |_| {}).unwrap(),
        PushOutcome::Pushed
    );
    let mut progress = Vec::new();
    engine_b
        .pull(PullStrategy::FfOnly, &mut |item| progress.push(item))
        .unwrap();
    assert_eq!(head_oid(&fixture.repo_b), a2);
    assert_eq!(
        read_file_lf(fixture.b_dir.join("update.txt")),
        "v2\n"
    );
    assert!(progress.iter().any(|item| item.op == SyncOp::Pull));

    let before = head_oid(&fixture.repo_b);
    engine_b.pull(PullStrategy::FfOnly, &mut |_| {}).unwrap();
    assert_eq!(head_oid(&fixture.repo_b), before);

    write_file(&fixture.b_dir, "b-local.txt", "local\n");
    commit_all(&fixture.repo_b, "b local");
    let b_local = head_oid(&fixture.repo_b);
    write_file(&fixture.a_dir, "a-next.txt", "next\n");
    commit_all(&fixture.repo_a, "a next");
    assert_eq!(
        engine_a.push(PushOptions::default(), &mut |_| {}).unwrap(),
        PushOutcome::Pushed
    );
    let err = engine_b
        .pull(PullStrategy::FfOnly, &mut |_| {})
        .unwrap_err();
    assert_eq!(err.kind, GitErrorKind::NonFastForward);
    assert_eq!(head_oid(&fixture.repo_b), b_local);
}

#[test]
fn pull_merge_handles_clean_merge_and_conflict_continue() {
    let fixture = make_remote_and_seed();
    let mut engine_a = Git2Engine::open(&fixture.a_dir).unwrap();
    write_file(&fixture.b_dir, "b.txt", "b\n");
    commit_all(&fixture.repo_b, "b local");
    let b_local = head_oid(&fixture.repo_b);
    write_file(&fixture.a_dir, "a.txt", "a\n");
    commit_all(&fixture.repo_a, "a remote");
    let a_remote = head_oid(&fixture.repo_a);
    assert_eq!(
        engine_a.push(PushOptions::default(), &mut |_| {}).unwrap(),
        PushOutcome::Pushed
    );
    let mut engine_b = Git2Engine::open(&fixture.b_dir).unwrap();
    engine_b.pull(PullStrategy::Merge, &mut |_| {}).unwrap();
    assert_eq!(engine_b.op_state().unwrap(), RepoOpState::None);
    let rows = engine_b.graph(5, 0).unwrap().commits;
    assert_eq!(rows[0].parents.len(), 2);
    assert_eq!(rows[0].parents[0], b_local.to_string());
    assert_eq!(rows[0].parents[1], a_remote.to_string());
    assert_eq!(
        read_file_lf(fixture.b_dir.join("a.txt")),
        "a\n"
    );
    assert_eq!(
        read_file_lf(fixture.b_dir.join("b.txt")),
        "b\n"
    );

    let fixture = make_remote_and_seed();
    let branch = fixture.branch.clone();
    let mut engine_a = Git2Engine::open(&fixture.a_dir).unwrap();
    write_file(&fixture.a_dir, "conflict.txt", "remote\n");
    commit_all(&fixture.repo_a, "remote change");
    assert_eq!(
        engine_a.push(PushOptions::default(), &mut |_| {}).unwrap(),
        PushOutcome::Pushed
    );
    write_file(&fixture.b_dir, "conflict.txt", "local\n");
    commit_all(&fixture.repo_b, "local change");
    let b_before = head_oid(&fixture.repo_b);
    let mut engine_b = Git2Engine::open(&fixture.b_dir).unwrap();
    engine_b.pull(PullStrategy::Merge, &mut |_| {}).unwrap();
    let snapshot = engine_b.snapshot().unwrap();
    assert!(
        snapshot
            .entries
            .iter()
            .any(|entry| entry.path == Path::new("conflict.txt") && entry.conflict)
    );
    match engine_b.op_state().unwrap() {
        RepoOpState::Merging { source, target } => {
            assert_eq!(target, branch);
            let remote_name = format!("origin/{branch}");
            assert!(
                source == remote_name
                    || source
                        .chars()
                        .all(|character| character.is_ascii_hexdigit())
            );
        }
        other => panic!("expected merging state, got {other:?}"),
    }
    let err = engine_b.continue_op().unwrap_err();
    assert_eq!(err.kind, GitErrorKind::Conflict);
    write_file(&fixture.b_dir, "conflict.txt", "resolved\n");
    engine_b.stage(Path::new("conflict.txt")).unwrap();
    engine_b.continue_op().unwrap();
    assert_eq!(engine_b.op_state().unwrap(), RepoOpState::None);
    let snapshot = engine_b.snapshot().unwrap();
    assert!(snapshot.entries.iter().all(|entry| !entry.conflict));
    let rows = engine_b.graph(5, 0).unwrap().commits;
    assert_eq!(rows[0].parents.len(), 2);
    assert_eq!(rows[0].parents[0], b_before.to_string());
    assert_eq!(
        read_file_lf(fixture.b_dir.join("conflict.txt")),
        "resolved\n"
    );
}

#[test]
fn abort_merge_restores_pre_merge_state() {
    let fixture = make_remote_and_seed();
    let mut engine_a = Git2Engine::open(&fixture.a_dir).unwrap();
    write_file(&fixture.a_dir, "base.txt", "remote\n");
    commit_all(&fixture.repo_a, "remote change");
    assert_eq!(
        engine_a.push(PushOptions::default(), &mut |_| {}).unwrap(),
        PushOutcome::Pushed
    );
    write_file(&fixture.b_dir, "base.txt", "local\n");
    commit_all(&fixture.repo_b, "local change");
    let b_before = head_oid(&fixture.repo_b);
    let mut engine_b = Git2Engine::open(&fixture.b_dir).unwrap();
    engine_b.pull(PullStrategy::Merge, &mut |_| {}).unwrap();
    assert!(matches!(
        engine_b.op_state().unwrap(),
        RepoOpState::Merging { .. }
    ));
    assert!(
        engine_b
            .snapshot()
            .unwrap()
            .entries
            .iter()
            .any(|entry| entry.conflict)
    );
    engine_b.abort_op().unwrap();
    assert_eq!(engine_b.op_state().unwrap(), RepoOpState::None);
    let snapshot = engine_b.snapshot().unwrap();
    assert!(snapshot.entries.iter().all(|entry| !entry.conflict));
    let rows = engine_b.graph(5, 0).unwrap().commits;
    assert_eq!(rows[0].hash, b_before.to_string());
    assert_eq!(
        read_file_lf(fixture.b_dir.join("base.txt")),
        "local\n"
    );
}

#[test]
fn pull_rebase_linearizes_and_handles_conflict_abort_and_continue() {
    let fixture = make_remote_and_seed();
    let mut engine_a = Git2Engine::open(&fixture.a_dir).unwrap();
    write_file(&fixture.b_dir, "b.txt", "b\n");
    commit_all(&fixture.repo_b, "b local");
    write_file(&fixture.a_dir, "a.txt", "a\n");
    commit_all(&fixture.repo_a, "a remote");
    let a_remote = head_oid(&fixture.repo_a);
    assert_eq!(
        engine_a.push(PushOptions::default(), &mut |_| {}).unwrap(),
        PushOutcome::Pushed
    );
    let mut engine_b = Git2Engine::open(&fixture.b_dir).unwrap();
    engine_b.pull(PullStrategy::Rebase, &mut |_| {}).unwrap();
    assert_eq!(engine_b.op_state().unwrap(), RepoOpState::None);
    let rows = engine_b.graph(5, 0).unwrap().commits;
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].parents.len(), 1);
    assert_eq!(rows[0].parents[0], a_remote.to_string());
    assert_eq!(
        read_file_lf(fixture.b_dir.join("a.txt")),
        "a\n"
    );
    assert_eq!(
        read_file_lf(fixture.b_dir.join("b.txt")),
        "b\n"
    );

    let fixture = make_remote_and_seed();
    let branch = fixture.branch.clone();
    let mut engine_a = Git2Engine::open(&fixture.a_dir).unwrap();
    write_file(&fixture.a_dir, "base.txt", "remote\n");
    commit_all(&fixture.repo_a, "remote change");
    let a_remote = head_oid(&fixture.repo_a);
    assert_eq!(
        engine_a.push(PushOptions::default(), &mut |_| {}).unwrap(),
        PushOutcome::Pushed
    );
    write_file(&fixture.b_dir, "base.txt", "local\n");
    commit_all(&fixture.repo_b, "local change");
    let b_before = head_oid(&fixture.repo_b);
    let mut engine_b = Git2Engine::open(&fixture.b_dir).unwrap();
    engine_b.pull(PullStrategy::Rebase, &mut |_| {}).unwrap();
    match engine_b.op_state().unwrap() {
        RepoOpState::Rebasing { source, target, .. } => {
            assert_eq!(target, branch);
            assert_eq!(source, short_hash(&a_remote.to_string()));
        }
        other => panic!("expected rebasing state, got {other:?}"),
    }
    assert!(
        engine_b
            .snapshot()
            .unwrap()
            .entries
            .iter()
            .any(|entry| entry.conflict)
    );
    engine_b.abort_op().unwrap();
    assert_eq!(engine_b.op_state().unwrap(), RepoOpState::None);
    assert!(
        engine_b
            .snapshot()
            .unwrap()
            .entries
            .iter()
            .all(|entry| !entry.conflict)
    );
    assert_eq!(
        engine_b.graph(5, 0).unwrap().commits[0].hash,
        b_before.to_string()
    );
    assert_eq!(
        read_file_lf(fixture.b_dir.join("base.txt")),
        "local\n"
    );

    let mut engine_b = Git2Engine::open(&fixture.b_dir).unwrap();
    engine_b.pull(PullStrategy::Rebase, &mut |_| {}).unwrap();
    assert!(matches!(
        engine_b.op_state().unwrap(),
        RepoOpState::Rebasing { .. }
    ));
    write_file(&fixture.b_dir, "base.txt", "resolved\n");
    engine_b.stage(Path::new("base.txt")).unwrap();
    engine_b.continue_op().unwrap();
    assert_eq!(engine_b.op_state().unwrap(), RepoOpState::None);
    let rows = engine_b.graph(10, 0).unwrap().commits;
    assert_eq!(rows[0].parents.len(), 1);
    assert_eq!(rows[0].parents[0], a_remote.to_string());
    assert_eq!(
        read_file_lf(fixture.b_dir.join("base.txt")),
        "resolved\n"
    );
    assert!(
        engine_b
            .snapshot()
            .unwrap()
            .entries
            .iter()
            .all(|entry| !entry.conflict)
    );
}

#[test]
fn checkout_branch_switches_files_and_refuses_overwrite() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "shared.txt", "base\n");
    commit_all(&repo, "base");
    let main_branch = repo.head().unwrap().shorthand().unwrap().to_string();
    let base = head_oid(&repo);
    repo.branch("b", &repo.find_commit(base).unwrap(), false)
        .unwrap();
    repo.set_head("refs/heads/b").unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    repo.checkout_head(Some(&mut checkout)).unwrap();
    write_file(dir.path(), "b.txt", "b only\n");
    write_file(dir.path(), "shared.txt", "b\n");
    commit_all(&repo, "b change");
    repo.set_head(&format!("refs/heads/{main_branch}")).unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    repo.checkout_head(Some(&mut checkout)).unwrap();

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    assert_eq!(
        read_file_lf(dir.path().join("shared.txt")),
        "base\n"
    );
    assert!(!dir.path().join("b.txt").exists());
    engine.checkout_branch("b").unwrap();
    assert_eq!(
        read_file_lf(dir.path().join("shared.txt")),
        "b\n"
    );
    assert_eq!(
        read_file_lf(dir.path().join("b.txt")),
        "b only\n"
    );
    engine.checkout_branch(&main_branch).unwrap();
    assert_eq!(
        read_file_lf(dir.path().join("shared.txt")),
        "base\n"
    );
    assert!(!dir.path().join("b.txt").exists());
    write_file(dir.path(), "shared.txt", "dirty\n");
    let err = engine.checkout_branch("b").unwrap_err();
    assert!(!err.user_message.is_empty());
    assert_eq!(
        read_file_lf(dir.path().join("shared.txt")),
        "dirty\n"
    );
    assert_eq!(
        engine.repo.head().unwrap().shorthand().unwrap(),
        main_branch
    );
}

#[test]
fn checkout_branch_creates_local_branch_from_remote_tracking() {
    let fixture = make_remote_and_seed();
    fixture
        .repo_b
        .reference(
            "refs/remotes/origin/feat",
            fixture.base,
            true,
            "test remote branch",
        )
        .unwrap();
    let mut engine = Git2Engine::open(&fixture.b_dir).unwrap();
    engine.checkout_branch("origin/feat").unwrap();
    assert_eq!(engine.repo.head().unwrap().shorthand().unwrap(), "feat");
    let branches = engine.branches().unwrap();
    let local = branches
        .iter()
        .find(|branch| !branch.is_remote && branch.name == "feat")
        .unwrap();
    assert_eq!(local.upstream.as_deref(), Some("origin/feat"));
}

#[test]
fn worker_fetch_reports_op_snapshot_and_meta() {
    let fixture = make_remote_and_seed();
    let mut engine_a = Git2Engine::open(&fixture.a_dir).unwrap();
    write_file(&fixture.a_dir, "remote-new.txt", "new\n");
    commit_all(&fixture.repo_a, "remote new");
    assert_eq!(
        engine_a.push(PushOptions::default(), &mut |_| {}).unwrap(),
        PushOutcome::Pushed
    );

    let engine_b = Git2Engine::open(&fixture.b_dir).unwrap();
    let (handle, rx) = spawn_repo_worker(engine_b);
    let id = handle.fetch();
    let mut got_finished = false;
    let mut got_snapshot = false;
    let mut got_meta = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline && !(got_finished && got_snapshot && got_meta) {
        match rx.recv_timeout(Duration::from_millis(500)) {
            Ok(RepoEvent::OpFinished {
                id: got_id,
                op: OpKind::Fetch,
                result,
            }) => {
                assert_eq!(got_id, id);
                assert_eq!(result, Ok(OpOutcome::Unit));
                got_finished = true;
            }
            Ok(RepoEvent::Snapshot { .. }) => got_snapshot = true,
            Ok(RepoEvent::Meta { result, .. }) => {
                assert!(result.is_ok());
                got_meta = true;
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    assert!(got_finished && got_snapshot && got_meta);
    handle.shutdown();
}
#[test]
fn first_push_handles_branch_with_slash_in_config() {
    let fixture = make_remote_and_seed();
    let base = fixture.base;
    fixture
        .repo_a
        .branch(
            "feat/graph",
            &fixture.repo_a.find_commit(base).unwrap(),
            false,
        )
        .unwrap();
    fixture.repo_a.set_head("refs/heads/feat/graph").unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    fixture.repo_a.checkout_head(Some(&mut checkout)).unwrap();
    write_file(&fixture.a_dir, "slash.txt", "slash\n");
    commit_all(&fixture.repo_a, "slash branch");

    let mut engine = Git2Engine::open(&fixture.a_dir).unwrap();
    let outcome = engine.push(PushOptions::default(), &mut |_| {}).unwrap();
    assert_eq!(outcome, PushOutcome::Pushed);
    let branches = engine.branches().unwrap();
    let local = branches
        .iter()
        .find(|branch| !branch.is_remote && branch.name == "feat/graph")
        .unwrap();
    assert_eq!(local.upstream.as_deref(), Some("origin/feat/graph"));
    let config = fixture.repo_a.config().unwrap();
    assert_eq!(
        config.get_string("branch.feat/graph.remote").unwrap(),
        "origin"
    );
    assert_eq!(
        config.get_string("branch.feat/graph.merge").unwrap(),
        "refs/heads/feat/graph"
    );
}
#[test]
fn fast_forward_branch_advances_non_current_branch_only_ref() {
    let fixture = make_remote_and_seed();
    let branch = fixture.branch.clone();
    let base = fixture.base;
    let mut engine_a = Git2Engine::open(&fixture.a_dir).unwrap();
    write_file(&fixture.a_dir, "from-a.txt", "from a\n");
    commit_all(&fixture.repo_a, "a new");
    let new_oid = head_oid(&fixture.repo_a);
    assert_eq!(
        engine_a.push(PushOptions::default(), &mut |_| {}).unwrap(),
        PushOutcome::Pushed
    );

    fixture
        .repo_b
        .branch("feature", &fixture.repo_b.find_commit(base).unwrap(), false)
        .unwrap();
    fixture.repo_b.set_head("refs/heads/feature").unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    fixture.repo_b.checkout_head(Some(&mut checkout)).unwrap();
    let head_before = head_oid(&fixture.repo_b);

    let mut engine_b = Git2Engine::open(&fixture.b_dir).unwrap();
    let mut progress = Vec::new();
    engine_b
        .fast_forward_branch(&branch, &mut |progress_item| progress.push(progress_item))
        .unwrap();
    assert!(!progress.is_empty());
    assert!(progress.iter().all(|item| item.op == SyncOp::Fetch));

    let repo_b = Repository::open(&fixture.b_dir).unwrap();
    let refname = format!("refs/heads/{branch}");
    assert_eq!(
        repo_b.find_reference(&refname).unwrap().target(),
        Some(new_oid)
    );
    assert_eq!(head_oid(&repo_b), head_before);
    assert_eq!(repo_b.head().unwrap().shorthand(), Some("feature"));
    assert!(!fixture.b_dir.join("from-a.txt").exists());

    engine_b.fast_forward_branch(&branch, &mut |_| {}).unwrap();
    assert_eq!(
        repo_b.find_reference(&refname).unwrap().target(),
        Some(new_oid)
    );
    assert_eq!(head_oid(&repo_b), head_before);
}

#[test]
fn fast_forward_branch_rejects_diverged_and_missing_upstream() {
    let fixture = make_remote_and_seed();
    let branch = fixture.branch.clone();
    let base = fixture.base;
    let mut engine_a = Git2Engine::open(&fixture.a_dir).unwrap();
    write_file(&fixture.a_dir, "a.txt", "a\n");
    commit_all(&fixture.repo_a, "a");
    engine_a.push(PushOptions::default(), &mut |_| {}).unwrap();

    write_file(&fixture.b_dir, "b.txt", "b\n");
    let b_main = commit_all(&fixture.repo_b, "b");
    fixture
        .repo_b
        .branch("feature", &fixture.repo_b.find_commit(base).unwrap(), false)
        .unwrap();
    fixture
        .repo_b
        .branch("noup", &fixture.repo_b.find_commit(base).unwrap(), false)
        .unwrap();
    fixture.repo_b.set_head("refs/heads/feature").unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    fixture.repo_b.checkout_head(Some(&mut checkout)).unwrap();

    let mut engine_b = Git2Engine::open(&fixture.b_dir).unwrap();
    let err = engine_b
        .fast_forward_branch(&branch, &mut |_| {})
        .unwrap_err();
    assert_eq!(err.kind, GitErrorKind::NonFastForward);
    let repo_b = Repository::open(&fixture.b_dir).unwrap();
    assert_eq!(
        repo_b
            .find_reference(&format!("refs/heads/{branch}"))
            .unwrap()
            .target(),
        Some(b_main)
    );

    let err = engine_b
        .fast_forward_branch("noup", &mut |_| {})
        .unwrap_err();
    assert_eq!(err.kind, GitErrorKind::NotFound);
    assert!(err.user_message.contains("上游"));
}

#[test]
fn push_branch_pushes_non_current_branch_and_sets_upstream() {
    let fixture = make_remote_and_seed();
    let base = fixture.base;
    let main_branch = fixture.branch.clone();
    fixture
        .repo_b
        .branch(
            "feat/push",
            &fixture.repo_b.find_commit(base).unwrap(),
            false,
        )
        .unwrap();
    fixture.repo_b.set_head("refs/heads/feat/push").unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    fixture.repo_b.checkout_head(Some(&mut checkout)).unwrap();
    write_file(&fixture.b_dir, "feat.txt", "feat\n");
    let feat_oid = commit_all(&fixture.repo_b, "feat");
    fixture
        .repo_b
        .set_head(&format!("refs/heads/{main_branch}"))
        .unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    fixture.repo_b.checkout_head(Some(&mut checkout)).unwrap();

    let mut engine_b = Git2Engine::open(&fixture.b_dir).unwrap();
    let mut progress = Vec::new();
    let outcome = engine_b
        .push_branch("feat/push", false, &mut |progress_item| {
            progress.push(progress_item)
        })
        .unwrap();
    assert_eq!(outcome, PushOutcome::Pushed);
    assert!(!progress.is_empty());
    assert!(progress.iter().all(|item| item.op == SyncOp::Push));

    let bare = Repository::open_bare(&fixture.bare).unwrap();
    assert_eq!(
        bare.find_reference("refs/heads/feat/push")
            .unwrap()
            .target(),
        Some(feat_oid)
    );
    let config = fixture.repo_b.config().unwrap();
    assert_eq!(
        config.get_string("branch.feat/push.remote").unwrap(),
        "origin"
    );
    assert_eq!(
        config.get_string("branch.feat/push.merge").unwrap(),
        "refs/heads/feat/push"
    );
    let branches = engine_b.branches().unwrap();
    let feat = branches
        .iter()
        .find(|branch| !branch.is_remote && branch.name == "feat/push")
        .unwrap();
    assert_eq!(feat.upstream.as_deref(), Some("origin/feat/push"));
    let repo_b = Repository::open(&fixture.b_dir).unwrap();
    assert_eq!(
        repo_b.head().unwrap().shorthand(),
        Some(main_branch.as_str())
    );
}

#[test]
fn push_branch_non_fast_forward_is_rejected() {
    let fixture = make_remote_and_seed();
    let base = fixture.base;
    let main_branch = fixture.branch.clone();
    fixture
        .repo_a
        .branch("feat", &fixture.repo_a.find_commit(base).unwrap(), false)
        .unwrap();
    fixture.repo_a.set_head("refs/heads/feat").unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    fixture.repo_a.checkout_head(Some(&mut checkout)).unwrap();
    write_file(&fixture.a_dir, "a-feat.txt", "a\n");
    let a_oid = commit_all(&fixture.repo_a, "a feat");
    {
        let mut remote = fixture.repo_a.find_remote("origin").unwrap();
        remote
            .push(&["refs/heads/feat:refs/heads/feat"], None)
            .unwrap();
    }

    fixture
        .repo_b
        .branch("feat", &fixture.repo_b.find_commit(base).unwrap(), false)
        .unwrap();
    fixture.repo_b.set_head("refs/heads/feat").unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    fixture.repo_b.checkout_head(Some(&mut checkout)).unwrap();
    write_file(&fixture.b_dir, "b-feat.txt", "b\n");
    commit_all(&fixture.repo_b, "b feat");
    fixture
        .repo_b
        .set_head(&format!("refs/heads/{main_branch}"))
        .unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    fixture.repo_b.checkout_head(Some(&mut checkout)).unwrap();

    let mut engine_b = Git2Engine::open(&fixture.b_dir).unwrap();
    let outcome = engine_b.push_branch("feat", false, &mut |_| {}).unwrap();
    assert!(matches!(
        outcome,
        PushOutcome::RejectedNonFastForward { .. }
    ));
    let bare = Repository::open_bare(&fixture.bare).unwrap();
    assert_eq!(
        bare.find_reference("refs/heads/feat").unwrap().target(),
        Some(a_oid)
    );
}

// ---------------------------------------------------------------------------
// P3 引擎语义：cherry-pick/revert 与变基的继续/中止、pull 远端解析、
// force-with-lease 首推、错误映射与 diff3 冲突段等。
// ---------------------------------------------------------------------------

/// 与 `commit_all` 相同，但 author/committer 用指定签名。
fn commit_all_as(repo: &Repository, signature: &Signature, message: &str) -> Oid {
    let mut index = repo.index().unwrap();
    index
        .add_all(["*"].iter(), IndexAddOption::DEFAULT, None)
        .unwrap();
    index.write().unwrap();
    let tree_id = index.write_tree().unwrap();
    let tree = repo.find_tree(tree_id).unwrap();
    let parents: Vec<git2::Commit<'_>> = repo
        .head()
        .ok()
        .and_then(|head| head.peel_to_commit().ok())
        .into_iter()
        .collect();
    let parent_refs: Vec<&git2::Commit<'_>> = parents.iter().collect();
    repo.commit(Some("HEAD"), signature, signature, message, &tree, &parent_refs)
        .unwrap()
}

/// 造「cherry-pick/revert 遇到冲突」的真实现场：从 base 分叉后在 pick 分支
/// 上提交，回到主分支提交，再用 `repo.merge`（merge-base 即 base）模拟 git
/// 内部做的三方合并，得到冲突状态（索引 unmerged + 工作区标记），最后手写
/// CHERRY_PICK_HEAD 或 REVERT_HEAD + MERGE_MSG（git 对 pick/revert 不写
/// MERGE_HEAD）。返回（临时目录、仓库、被 pick/revert 提交的 oid、冲突前
/// 主分支 HEAD）。
fn pick_conflict_fixture(
    head_file: &str,
) -> (TempDir, Repository, Oid /*picked*/, Oid /*main head*/) {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "conflict.txt", "original\n");
    let base = commit_all(&repo, "base");
    let main_branch = repo.head().unwrap().shorthand().unwrap().to_string();
    repo.branch("pickme", &repo.find_commit(base).unwrap(), false)
        .unwrap();
    repo.set_head("refs/heads/pickme").unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    repo.checkout_head(Some(&mut checkout)).unwrap();
    write_file(dir.path(), "conflict.txt", "theirs\n");
    // pick 提交用不同的作者名，便于断言「继续时保留原作者」。
    let pick_author = Signature::now("Pick Author", "pick@example.com").unwrap();
    let picked = commit_all_as(&repo, &pick_author, "pick me");

    repo.set_head(&format!("refs/heads/{main_branch}"))
        .unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    repo.checkout_head(Some(&mut checkout)).unwrap();
    write_file(dir.path(), "conflict.txt", "ours\n");
    let main_head = commit_all(&repo, "ours");

    {
        let annotated = repo.find_annotated_commit(picked).unwrap();
        repo.merge(&[&annotated], None, None).unwrap();
    }
    fs::remove_file(repo.path().join("MERGE_HEAD")).unwrap();
    fs::write(repo.path().join(head_file), format!("{picked}\n")).unwrap();
    let message = if head_file == "REVERT_HEAD" {
        format!("Revert \"pick me\"\n\nThis reverts commit {picked}.\n")
    } else {
        format!("pick me\n\n(cherry picked from commit {picked})\n")
    };
    fs::write(repo.path().join("MERGE_MSG"), message).unwrap();
    (dir, repo, picked, main_head)
}

#[test]
fn cherry_pick_continue_completes_commit_and_preserves_author() {
    let (dir, repo, _picked, main_head) = pick_conflict_fixture("CHERRY_PICK_HEAD");
    let mut engine = Git2Engine::open(dir.path()).unwrap();
    assert!(matches!(
        engine.op_state().unwrap(),
        RepoOpState::CherryPick { .. }
    ));

    // 冲突未全解决：报清晰的冲突错误。
    let err = engine.continue_op().unwrap_err();
    assert_eq!(err.kind, GitErrorKind::Conflict);

    // 解决冲突后继续：父提交是 pick 前的 HEAD，作者/邮箱保留 pick 提交的，
    // 消息取自 MERGE_MSG。
    write_file(dir.path(), "conflict.txt", "resolved\n");
    engine.stage(Path::new("conflict.txt")).unwrap();
    engine.continue_op().unwrap();
    assert_eq!(engine.op_state().unwrap(), RepoOpState::None);
    let rows = engine.graph(5, 0).unwrap().commits;
    assert_eq!(rows[0].parents, vec![main_head.to_string()]);
    let detail = engine.commit_detail(&rows[0].hash).unwrap();
    assert_eq!(detail.author, "Pick Author");
    assert_eq!(detail.email, "pick@example.com");
    assert_eq!(detail.subject, "pick me");
    assert!(!dir.path().join(".git/CHERRY_PICK_HEAD").exists());
    assert!(!dir.path().join(".git/MERGE_MSG").exists());
    assert_eq!(read_file_lf(dir.path().join("conflict.txt")), "resolved\n");
    assert_ne!(head_oid(&repo), main_head);
}

#[test]
fn cherry_pick_abort_restores_pre_pick_state() {
    let (dir, repo, _picked, main_head) = pick_conflict_fixture("CHERRY_PICK_HEAD");
    let mut engine = Git2Engine::open(dir.path()).unwrap();
    assert!(matches!(
        engine.op_state().unwrap(),
        RepoOpState::CherryPick { .. }
    ));
    engine.abort_op().unwrap();
    assert_eq!(engine.op_state().unwrap(), RepoOpState::None);
    // HEAD 未动过，工作区/索引复位回 pick 前状态。
    assert_eq!(head_oid(&repo), main_head);
    let snapshot = engine.snapshot().unwrap();
    assert!(
        snapshot
            .entries
            .iter()
            .all(|entry| !entry.conflict)
    );
    assert_eq!(read_file_lf(dir.path().join("conflict.txt")), "ours\n");
    assert!(!dir.path().join(".git/CHERRY_PICK_HEAD").exists());
    assert!(!dir.path().join(".git/MERGE_MSG").exists());
}

#[test]
fn revert_continue_completes_after_resolving() {
    let (dir, repo, _reverted, main_head) = pick_conflict_fixture("REVERT_HEAD");
    let mut engine = Git2Engine::open(dir.path()).unwrap();
    assert!(matches!(
        engine.op_state().unwrap(),
        RepoOpState::Revert { .. }
    ));
    let err = engine.continue_op().unwrap_err();
    assert_eq!(err.kind, GitErrorKind::Conflict);
    write_file(dir.path(), "conflict.txt", "reverted\n");
    engine.stage(Path::new("conflict.txt")).unwrap();
    engine.continue_op().unwrap();
    assert_eq!(engine.op_state().unwrap(), RepoOpState::None);
    let rows = engine.graph(5, 0).unwrap().commits;
    assert_eq!(rows[0].parents, vec![main_head.to_string()]);
    let detail = engine.commit_detail(&rows[0].hash).unwrap();
    assert_eq!(detail.subject, "Revert \"pick me\"");
    assert!(!dir.path().join(".git/REVERT_HEAD").exists());
    assert!(!dir.path().join(".git/MERGE_MSG").exists());
    assert_eq!(
        read_file_lf(dir.path().join("conflict.txt")),
        "reverted\n"
    );
    assert_ne!(head_oid(&repo), main_head);
}

/// 模拟变基进行中：「重放」提交落在临时分支上、HEAD 游离，目标分支 ref
/// 停在 orig（与真实 git rebase 的行为一致），便于手工搭状态目录。
fn detach_head_mid_rebase(repo: &Repository, dir: &Path, base: Oid, tmp_branch: &str) {
    repo.branch(tmp_branch, &repo.find_commit(base).unwrap(), false)
        .unwrap();
    repo.set_head(&format!("refs/heads/{tmp_branch}"))
        .unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    repo.checkout_head(Some(&mut checkout)).unwrap();
    write_file(dir, "b.txt", "replayed\n");
    commit_all(repo, "replayed");
    let mid = head_oid(repo);
    repo.set_head_detached(mid).unwrap();
}

#[test]
fn abort_unopenable_rebase_state_restores_head_and_branch() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "a.txt", "base\n");
    let base = commit_all(&repo, "base");
    let branch = repo.head().unwrap().shorthand().unwrap().to_string();

    // 第一阶段：rebase-merge 状态目录（无 cmt/todo 文件，libgit2 打不开，
    // 走手工复位分支）。
    detach_head_mid_rebase(&repo, dir.path(), base, "mid-tmp");
    let rebase_dir = repo.path().join("rebase-merge");
    fs::create_dir_all(&rebase_dir).unwrap();
    fs::write(
        rebase_dir.join("head-name"),
        format!("refs/heads/{branch}\n"),
    )
    .unwrap();
    fs::write(rebase_dir.join("onto"), format!("{base}\n")).unwrap();
    fs::write(rebase_dir.join("orig-head"), format!("{base}\n")).unwrap();
    fs::write(rebase_dir.join("msgnum"), "1\n").unwrap();
    fs::write(rebase_dir.join("end"), "1\n").unwrap();

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    assert!(matches!(
        engine.op_state().unwrap(),
        RepoOpState::Rebasing { .. }
    ));
    engine.abort_op().unwrap();
    assert_eq!(engine.op_state().unwrap(), RepoOpState::None);
    // HEAD 回到分支，分支与工作区复位回 orig-head。
    assert_eq!(repo.head().unwrap().shorthand().unwrap(), branch);
    assert_eq!(head_oid(
&repo), base);
    assert!(!dir.path().join("b.txt").exists());
    assert_eq!(read_file_lf(dir.path().join("a.txt")), "base\n");
    assert!(!rebase_dir.exists());

    // 第二阶段：rebase-apply（am）状态目录，复位行为相同。
    detach_head_mid_rebase(&repo, dir.path(), base, "mid-tmp2");
    let apply_dir = repo.path().join("rebase-apply");
    fs::create_dir_all(&apply_dir).unwrap();
    fs::write(
        apply_dir.join("head-name"),
        format!("refs/heads/{branch}\n"),
    )
    .unwrap();
    fs::write(apply_dir.join("onto"), format!("{base}\n")).unwrap();
    fs::write(apply_dir.join("orig-head"), format!("{base}\n")).unwrap();
    fs::write(apply_dir.join("next"), "1\n").unwrap();
    fs::write(apply_dir.join("last"), "1\n").unwrap();

    assert!(matches!(
        engine.op_state().unwrap(),
        RepoOpState::Rebasing { .. }
    ));
    engine.abort_op().unwrap();
    assert_eq!(engine.op_state().unwrap(), RepoOpState::None);
    assert_eq!(repo.head().unwrap().shorthand().unwrap(), branch);
    assert_eq!(head_oid(&repo), base);
    assert!(!dir.path().join("b.txt").exists());
    assert!(!apply_dir.exists());
}

#[test]
fn continue_op_on_unopenable_rebase_reports_unsupported() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "a.txt", "base\n");
    let base = commit_all(&repo, "base");
    let branch = repo.head().unwrap().shorthand().unwrap().to_string();
    detach_head_mid_rebase(&repo, dir.path(), base, "mid-tmp");

    let rebase_dir = repo.path().join("rebase-merge");
    fs::create_dir_all(&rebase_dir).unwrap();
    fs::write(
        rebase_dir.join("head-name"),
        format!("refs/heads/{branch}\n"),
    )
    .unwrap();
    fs::write(rebase_dir.join("onto"), format!("{base}\n")).unwrap();
    fs::write(rebase_dir.join("orig-head"), format!("{base}\n")).unwrap();
    fs::write(rebase_dir.join("msgnum"), "1\n").unwrap();
    fs::write(rebase_dir.join("end"), "1\n").unwrap();

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    assert!(matches!(
        engine.op_state().unwrap(),
        RepoOpState::Rebasing { .. }
    ));
    let err = engine.continue_op().unwrap_err();
    assert_eq!(err.kind, GitErrorKind::Unsupported);
    assert!(err.user_message.contains("变基"));
    // 不误清理：状态目录还在，操作状态保留。
    assert!(rebase_dir.exists());
    assert!(matches!(
        engine.op_state().unwrap(),
        RepoOpState::Rebasing { .. }
    ));
}

#[test]
fn pull_fetches_the_configured_remote_not_origin() {
    let fixture = make_remote_and_seed();
    let branch = fixture.branch.clone();

    // 第二个裸远端 fork：repo_a 向它推一个新提交，origin 保持在 base。
    let fork = fixture._root.path().join("fork.git");
    let fork_repo = Repository::init_bare(&fork).unwrap();
    fork_repo
        .set_head(&format!("refs/heads/{branch}"))
        .unwrap();
    drop(fork_repo);
    fixture
        .repo_a
        .remote("fork", fork.to_str().unwrap())
        .unwrap();
    write_file(&fixture.a_dir, "from-fork.txt", "fork\n");
    let fork_tip = commit_all(&fixture.repo_a, "fork change");
    {
        let mut remote = fixture.repo_a.find_remote("fork").unwrap();
        let refspec = format!("refs/heads/{branch}:refs/heads/{branch}");
        remote.push(&[refspec.as_str()], None).unwrap();
    }

    // repo_b：添加 fork 远程，并把分支 upstream 指到 fork。
    fixture
        .repo_b
        .remote("fork", fork.to_str().unwrap())
        .unwrap();
    {
        let mut config = fixture.repo_b.config().unwrap();
        config
            .set_str(&format!("branch.{branch}.remote"), "fork")
            .unwrap();
        config
            .set_str(
                &format!("branch.{branch}.merge"),
                &format!("refs/heads/{branch}"),
            )
            .unwrap();
    }
    fixture
        .repo_b
        .reference(
            &format!("refs/remotes/fork/{branch}"),
            fixture.base,
            true,
            "test",
        )
        .unwrap();

    let mut engine = Git2Engine::open(&fixture.b_dir).unwrap();
    engine.pull(PullStrategy::FfOnly, &mut |_| {}).unwrap();

    let repo_b = Repository::open(&fixture.b_dir).unwrap();
    // 抓取的是 fork：其跟踪引用前进到新提交，origin 的跟踪引用不动。
    assert_eq!(
        repo_b
            .find_reference(&format!("refs/remotes/fork/{branch}"))
            .unwrap()
            .target(),
        Some(fork_tip)
    );
    assert_eq!(
        repo_b
            .find_reference(&format!("refs/remotes/origin/{branch}"))
            .unwrap()
            .target(),
        Some(fixture.base)
    );
    assert_eq!(head_oid(&repo_b), fork_tip);
    assert_eq!(read_file_lf(fixture.b_dir.join("from-fork.txt")), "fork\n");
}

#[test]
fn force_with_lease_allows_first_push_without_tracking_ref() {
    let fixture = make_remote_and_seed();
    let base = fixture.base;
    // 新分支：远程还没有它，本地也没有跟踪引用。
    fixture
        .repo_b
        .branch(
            "feat-lease",
            &fixture.repo_b.find_commit(base).unwrap(),
            false,
        )
        .unwrap();
    fixture.repo_b.set_head("refs/heads/feat-lease").unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    fixture.repo_b.checkout_head(Some(&mut checkout)).unwrap();
    write_file(&fixture.b_dir, "lease.txt", "lease\n");
    let feat_oid = commit_all(&fixture.repo_b, "lease");

    let mut engine = Git2Engine::open(&fixture.b_dir).unwrap();
    let outcome = engine
        .push(
            PushOptions {
                force_with_lease: true,
                set_upstream: false,
            },
            &mut |_| {},
        )
        .unwrap();
    // 远程与跟踪引用都没有这个分支：租约成立，照常推送。
    assert_eq!(outcome, PushOutcome::Pushed);
    let bare = Repository::open_bare(&fixture.bare).unwrap();
    assert_eq!(
        bare.find_reference("refs/heads/feat-lease").unwrap().target(),
        Some(feat_oid)
    );
}

#[test]
fn path_git_error_preserves_kind_and_prefixes_the_path() {
    use git2::{ErrorClass, ErrorCode};
    // 非 NotFound/Io 的 kind 保留原语义，用户文案加路径前缀。
    let mapped = path_git_error(
        Path::new("some/file.txt"),
        git2::Error::new(
            ErrorCode::Conflict,
            ErrorClass::Reference,
            "conflict in index entry",
        ),
    );
    assert_eq!(mapped.kind, GitErrorKind::Conflict);
    assert!(mapped.user_message.starts_with("some/file.txt"));

    // NotFound 原样保留（兜底文案自带语境）。
    let mapped = path_git_error(
        Path::new("x.txt"),
        git2::Error::new(ErrorCode::NotFound, ErrorClass::Os, "entry not found"),
    );
    assert_eq!(mapped.kind, GitErrorKind::NotFound);
}

#[test]
fn bare_repo_error_maps_to_unsupported_not_not_a_repo() {
    use git2::{ErrorClass, ErrorCode};
    // 裸仓库也是仓库，不该误报「不是一个 Git 仓库」。
    let mapped = git_error(git2::Error::new(
        ErrorCode::BareRepo,
        ErrorClass::Invalid,
        "cannot checkout in a bare repository",
    ));
    assert_eq!(mapped.kind, GitErrorKind::Unsupported);
    assert!(mapped.user_message.contains("裸仓库"));
}

#[test]
fn diff_conflict_treats_diff3_ancestor_section_as_context() {
    let (dir, repo) = init_repo();
    {
        let mut config = repo.config().unwrap();
        config.set_str("merge.conflictStyle", "diff3").unwrap();
    }
    write_file(dir.path(), "c.txt", "base\n");
    let base = commit_all(&repo, "base");
    let main_branch = repo.head().unwrap().shorthand().unwrap().to_string();
    repo.branch("other", &repo.find_commit(base).unwrap(), false)
        .unwrap();
    repo.set_head("refs/heads/other").unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    repo.checkout_head(Some(&mut checkout)).unwrap();
    write_file(dir.path(), "c.txt", "theirs\n");
    let theirs = commit_all(&repo, "theirs");
    repo.set_head(&format!("refs/heads/{main_branch}"))
        .unwrap();
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    repo.checkout_head(Some(&mut checkout)).unwrap();
    write_file(dir.path(), "c.txt", "ours\n");
    commit_all(&repo, "ours");

    let annotated = repo.find_annotated_commit(theirs).unwrap();
    let mut merge_options = MergeOptions::new();
    repo.merge(&[&annotated], Some(&mut merge_options), None)
        .unwrap();

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    let diff = engine.diff(Path::new("c.txt"), DiffArea::Conflict).unwrap();
    let lines: Vec<&DiffLine> = diff.hunks.iter().flat_map(|hunk| &hunk.lines).collect();
    // diff3 三段：ours=删、theirs=增、祖先段只作上下文展示。
    assert!(lines
        .iter()
        .any(|line| line.kind == DiffLineKind::Del && line.content == "ours"));
    assert!(lines
        .iter()
        .any(|line| line.kind == DiffLineKind::Add && line.content == "theirs"));
    assert!(lines
        .iter()
        .any(|line| line.kind == DiffLineKind::Context && line.content == "base"));
    assert!(
        !lines.iter().any(
            |line| (line.kind == DiffLineKind::Del || line.kind == DiffLineKind::Add)
                && line.content == "base"
        )
    );
    assert!(lines
        .iter()
        .any(|line| line.kind == DiffLineKind::Context && line.content.starts_with("|||||||")));
    assert_eq!(diff.deletions, 1);
    assert_eq!(diff.additions, 1);
}

#[test]
fn checkout_branch_rejects_branch_checked_out_in_another_worktree() {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "base.txt", "base\n");
    let base = commit_all(&repo, "base");
    repo.branch("wt-branch", &repo.find_commit(base).unwrap(), false)
        .unwrap();
    repo.branch("free", &repo.find_commit(base).unwrap(), false)
        .unwrap();

    let wt_parent = tempfile::tempdir().unwrap();
    let wt_path = wt_parent.path().join("wt1");
    let wt_ref = repo.find_reference("refs/heads/wt-branch").unwrap();
    let mut opts = git2::WorktreeAddOptions::new();
    opts.reference(Some(&wt_ref));
    let worktree = repo.worktree("wt1", &wt_path, Some(&opts)).unwrap();
    drop(worktree);

    let mut engine = Git2Engine::open(dir.path()).unwrap();
    // 已被其它工作树检出的分支：报清晰错误。
    let err = engine.checkout_branch("wt-branch").unwrap_err();
    assert_eq!(err.kind, GitErrorKind::Conflict);
    assert!(err.user_message.contains("wt-branch"));
    // 未被占用的分支仍可正常切换。
    engine.checkout_branch("free").unwrap();
    assert_eq!(repo.head().unwrap().shorthand().unwrap(), "free");
}

/// D3:open 走 discover——从仓库子目录打开能找到所在仓库,
/// 不再误报「不是一个 Git 仓库」;workdir 指向仓库根。
#[test]
fn open_from_subdirectory_discovers_enclosing_repo() {
    let dir = init_repo().0;
    let sub = dir.path().join("nested").join("deeper");
    fs::create_dir_all(&sub).unwrap();
    let engine = Git2Engine::open(&sub).expect("子目录应 discover 到父仓库");
    assert_eq!(
        engine.workdir.file_name(),
        dir.path().file_name(),
        "workdir 应指向仓库根:{:?}",
        engine.workdir
    );
}
