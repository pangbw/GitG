//! 基于 `git2` 的 [`GitEngine`] 实现。

use std::cell::RefCell;
use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;

use git2::{
    AnnotatedCommit, BranchType, Cred, CredentialType, Delta, Diff, DiffFindOptions, DiffFlags,
    DiffFormat, DiffLineType, DiffOptions, Direction, ErrorClass, ErrorCode, FetchOptions,
    IndexAddOption, MergeOptions, Oid, PackBuilderStage, RebaseOptions, RemoteCallbacks,
    Repository, RepositoryState, ResetType, Sort, Status, StatusEntry, StatusOptions, Tree,
    build::CheckoutBuilder,
};

use super::engine::{GitEngine, GitError, GitErrorKind};
use super::types::{
    BranchInfo, Capabilities, Change, CommitDetail, CommitFile, ConflictEntry, DiffArea, DiffLine,
    DiffLineKind, EdgeKind, EntryKind, FileDiff, FileStat, FileStatus, GraphEdge, GraphPage,
    GraphRow, HeadState, Hunk, PullStrategy, PushOptions, PushOutcome, RefBadge, RefKind,
    RepoOpState, Snapshot, SyncOp, SyncProgress, WorktreeInfo, progress_percent,
};

/// [`FileDiff`] 中保留的最大 diff 行数。
const MAX_DIFF_LINES: usize = 20_000;
/// 用于检测二进制文件而检查 NUL 的前导字节数。
const BINARY_SNIFF_BYTES: usize = 8_000;
/// 提交图中绘制的最大 lane 数。
const MAX_GRAPH_LANES: usize = 8;

pub struct Git2Engine {
    repo: Repository,
    workdir: PathBuf,
    graph_total: Option<(Oid, u32)>,
    #[cfg(test)]
    graph_total_recomputes: usize,
}

impl std::fmt::Debug for Git2Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Git2Engine")
            .field("workdir", &self.workdir)
            .finish()
    }
}

impl Git2Engine {
    /// `branch.<name>.remote` 配置的推送远端名(未配置为 None)。
    /// 首次推送弹框报真实远端用,与 push_branch_impl/fast_forward_branch_impl
    /// 的远程解析同口径。
    fn configured_remote(&self, branch: &str) -> Option<String> {
        self.repo
            .config()
            .ok()?
            .get_string(&format!("branch.{branch}.remote"))
            .ok()
    }

    fn relative_path(&self, path: &Path) -> PathBuf {
        if path.is_absolute() {
            path.strip_prefix(&self.workdir)
                .map(Path::to_path_buf)
                .unwrap_or_else(|_| path.to_path_buf())
        } else {
            path.to_path_buf()
        }
    }

    /// 验证 `path` 位于仓库内，并返回其相对于仓库的路径。
    fn repo_relative_path(&self, path: &Path) -> Result<PathBuf, GitError> {
        let relative = if path.is_absolute() {
            match path.strip_prefix(&self.workdir) {
                Ok(relative) => relative,
                Err(_) => return Err(path_not_found(path)),
            }
        } else {
            path
        };

        let mut normalized = PathBuf::new();
        for component in relative.components() {
            match component {
                std::path::Component::Normal(part) => normalized.push(part),
                std::path::Component::CurDir => {}
                _ => return Err(path_not_found(path)),
            }
        }
        if normalized.as_os_str().is_empty() {
            return Err(path_not_found(path));
        }
        Ok(normalized)
    }

    fn head_tree(&self) -> Result<Option<Tree<'_>>, GitError> {
        match self.repo.head() {
            Ok(head) => match head.peel_to_tree() {
                Ok(tree) => Ok(Some(tree)),
                Err(err) if matches!(err.code(), ErrorCode::UnbornBranch | ErrorCode::NotFound) => {
                    Ok(None)
                }
                Err(err) => Err(git_error(err)),
            },
            Err(err) if matches!(err.code(), ErrorCode::UnbornBranch | ErrorCode::NotFound) => {
                Ok(None)
            }
            Err(err) => Err(git_error(err)),
        }
    }

    /// 收集索引中处于冲突状态的路径，用于从统计中排除。
    fn index_conflict_paths(&self) -> Result<Vec<PathBuf>, GitError> {
        let index = self.repo.index().map_err(git_error)?;
        let mut paths: Vec<PathBuf> = Vec::new();
        let conflicts = index.conflicts().map_err(git_error)?;
        for conflict in conflicts {
            let conflict = conflict.map_err(git_error)?;
            let path = [
                conflict.our.as_ref(),
                conflict.ancestor.as_ref(),
                conflict.their.as_ref(),
            ]
            .into_iter()
            .flatten()
            .next()
            .map(|entry| PathBuf::from(String::from_utf8_lossy(&entry.path).into_owned()));
            if let Some(path) = path
                && !paths.contains(&path)
            {
                paths.push(path);
            }
        }
        Ok(paths)
    }

    fn current_branch_name(&self) -> Option<String> {
        let head = self.repo.head().ok()?;
        if self.repo.head_detached().unwrap_or(false) || !head.is_branch() {
            return None;
        }
        head.shorthand().map(str::to_string)
    }

    fn detect_op_state(&self) -> Result<RepoOpState, GitError> {
        let git_dir = self.repo.path();

        if git_dir.join("MERGE_HEAD").is_file() {
            return Ok(RepoOpState::Merging {
                source: merge_source(git_dir),
                target: self.current_target_label(),
            });
        }

        for (dir_name, step_file, total_file) in [
            ("rebase-merge", "msgnum", "end"),
            ("rebase-apply", "next", "last"),
        ] {
            let dir = git_dir.join(dir_name);
            if dir.is_dir() {
                let target = read_trimmed(dir.join("head-name"))
                    .map(|name| {
                        name.strip_prefix("refs/heads/")
                            .unwrap_or(&name)
                            .to_string()
                    })
                    .or_else(|| self.current_branch_name())
                    .unwrap_or_else(|| self.current_target_label());
                let source = read_trimmed(dir.join("onto"))
                    .map(|oid| short_hash(&oid))
                    .unwrap_or_else(|| "HEAD".to_string());
                let step = read_trimmed(dir.join(step_file))
                    .and_then(|value| value.parse::<u32>().ok())
                    .unwrap_or(1);
                let total =
                    read_trimmed(dir.join(total_file)).and_then(|value| value.parse::<u32>().ok());
                return Ok(RepoOpState::Rebasing {
                    source,
                    target,
                    step,
                    total,
                });
            }
        }

        if git_dir.join("CHERRY_PICK_HEAD").is_file() {
            return Ok(RepoOpState::CherryPick {
                source: op_source(git_dir, "CHERRY_PICK_HEAD"),
                target: self.current_target_label(),
            });
        }

        if git_dir.join("REVERT_HEAD").is_file() {
            return Ok(RepoOpState::Revert {
                source: op_source(git_dir, "REVERT_HEAD"),
                target: self.current_target_label(),
            });
        }

        Ok(RepoOpState::None)
    }

    fn current_target_label(&self) -> String {
        if let Some(branch) = self.current_branch_name() {
            return branch;
        }
        match self.repo.head() {
            Ok(head) => head
                .target()
                .map(|oid| format!("HEAD@{}", short_hash(&oid.to_string())))
                .unwrap_or_else(|| "HEAD".to_string()),
            Err(_) => "HEAD".to_string(),
        }
    }

    fn main_worktree_path(&self) -> PathBuf {
        let commondir = self.repo.commondir();
        if let Some(workdir) = self.repo.workdir() {
            if commondir.file_name().and_then(|name| name.to_str()) == Some(".git")
                && let Some(parent) = commondir.parent()
                && !parent.as_os_str().is_empty()
            {
                return parent.to_path_buf();
            }
            return workdir.to_path_buf();
        }
        self.workdir.clone()
    }

    fn ahead_behind_for(
        &self,
        branch: &str,
        local_oid: Oid,
    ) -> Option<(Option<usize>, Option<usize>)> {
        let local = self.repo.find_branch(branch, BranchType::Local).ok()?;
        let upstream = local.upstream().ok()?;
        let upstream_oid = upstream.get().target()?;
        let (ahead, behind) = self.repo.graph_ahead_behind(local_oid, upstream_oid).ok()?;
        Some((Some(ahead), Some(behind)))
    }

    fn head_state(&self) -> Result<HeadState, GitError> {
        let head = match self.repo.head() {
            Ok(head) => head,
            Err(err) if matches!(err.code(), ErrorCode::UnbornBranch | ErrorCode::NotFound) => {
                return Ok(HeadState::Unborn);
            }
            Err(err) => return Err(git_error(err)),
        };
        let oid = match head.target() {
            Some(oid) => oid,
            None => head.peel_to_commit().map_err(git_error)?.id(),
        };
        let detached = self.repo.head_detached().map_err(git_error)? || !head.is_branch();
        if detached {
            return Ok(HeadState::Detached {
                oid: oid.to_string(),
            });
        }
        let branch = head.shorthand().unwrap_or("HEAD").to_string();
        let (ahead, behind) = self.ahead_behind_for(&branch, oid).unwrap_or((None, None));
        Ok(HeadState::Normal {
            branch,
            oid: oid.to_string(),
            ahead,
            behind,
        })
    }

    fn diff_staged(&self, rel: &Path) -> Result<FileDiff, GitError> {
        let head_tree = self.head_tree()?;
        let index = self.repo.index().map_err(git_error)?;

        let mut opts = DiffOptions::new();
        opts.include_typechange(true).update_index(false);
        let mut diff = self
            .repo
            .diff_tree_to_index(head_tree.as_ref(), Some(&index), Some(&mut opts))
            .map_err(git_error)?;
        find_renames(&mut diff, false)?;

        let workdir_nul = file_has_nul(&self.workdir.join(rel));
        if let Some(file_diff) = collect_file_diff(&diff, rel, workdir_nul)? {
            return Ok(file_diff);
        }

        let in_index = index.get_path(rel, 0).is_some();
        let in_head = head_tree
            .as_ref()
            .is_some_and(|tree| tree.get_path(rel).is_ok());
        if in_index || in_head || self.workdir.join(rel).exists() {
            Ok(empty_file_diff())
        } else {
            Err(path_not_found(&self.workdir.join(rel)))
        }
    }

    fn diff_unstaged(&self, rel: &Path) -> Result<FileDiff, GitError> {
        let index = self.repo.index().map_err(git_error)?;
        let in_index = index.get_path(rel, 0).is_some();
        let workdir_path = self.workdir.join(rel);

        if !in_index && workdir_path.exists() {
            return untracked_diff(&workdir_path);
        }

        let mut opts = DiffOptions::new();
        opts.include_typechange(true)
            .include_untracked(true)
            .recurse_untracked_dirs(true)
            .update_index(false);
        let mut diff = self
            .repo
            .diff_index_to_workdir(Some(&index), Some(&mut opts))
            .map_err(git_error)?;
        find_renames(&mut diff, true)?;

        let workdir_nul = file_has_nul(&workdir_path);
        if let Some(file_diff) = collect_file_diff(&diff, rel, workdir_nul)? {
            return Ok(file_diff);
        }

        if workdir_path.exists() || in_index {
            Ok(empty_file_diff())
        } else {
            Err(path_not_found(&workdir_path))
        }
    }

    fn diff_conflict(&self, rel: &Path) -> Result<FileDiff, GitError> {
        let full_path = self.workdir.join(rel);
        let bytes = fs::read(&full_path).map_err(|err| io_error(&full_path, err))?;
        if has_nul_in_prefix(&bytes) {
            return Ok(FileDiff {
                old_path: None,
                binary: true,
                truncated: false,
                additions: 0,
                deletions: 0,
                hunks: Vec::new(),
            });
        }

        let text = String::from_utf8_lossy(&bytes);
        let raw_lines: Vec<&str> = text.lines().collect();
        let has_markers = raw_lines.iter().any(|line| line.starts_with("<<<<<<<"))
            && raw_lines.iter().any(|line| line.starts_with("======="))
            && raw_lines.iter().any(|line| line.starts_with(">>>>>>>"));
        if !has_markers {
            return self.diff_unstaged(rel);
        }

        let mut section = ConflictSection::Normal;
        let mut old_no: u32 = 1;
        let mut new_no: u32 = 1;
        let mut lines: Vec<DiffLine> = Vec::new();
        let mut additions: u32 = 0;
        let mut deletions: u32 = 0;
        let mut truncated = false;

        for raw in &raw_lines {
            let kind = if raw.starts_with("<<<<<<<") {
                section = ConflictSection::Ours;
                DiffLineKind::Context
            } else if raw.starts_with("|||||||") && section == ConflictSection::Ours {
                // diff3/zdiff3：进入共同祖先段。
                section = ConflictSection::Ancestor;
                DiffLineKind::Context
            } else if raw.starts_with("=======")
                && matches!(section, ConflictSection::Ours | ConflictSection::Ancestor)
            {
                section = ConflictSection::Theirs;
                DiffLineKind::Context
            } else if raw.starts_with(">>>>>>>") && section == ConflictSection::Theirs {
                section = ConflictSection::Normal;
                DiffLineKind::Context
            } else {
                match section {
                    ConflictSection::Normal => DiffLineKind::Context,
                    ConflictSection::Ours => DiffLineKind::Del,
                    // 祖先段只作上下文展示，不计入增删。
                    ConflictSection::Ancestor => DiffLineKind::Context,
                    ConflictSection::Theirs => DiffLineKind::Add,
                }
            };

            let (old_lineno, new_lineno) = match kind {
                DiffLineKind::Context => {
                    let pair = (Some(old_no), Some(new_no));
                    old_no = old_no.saturating_add(1);
                    new_no = new_no.saturating_add(1);
                    pair
                }
                DiffLineKind::Del => {
                    let old = Some(old_no);
                    old_no = old_no.saturating_add(1);
                    deletions = deletions.saturating_add(1);
                    (old, None)
                }
                DiffLineKind::Add => {
                    let new = Some(new_no);
                    new_no = new_no.saturating_add(1);
                    additions = additions.saturating_add(1);
                    (None, new)
                }
            };

            if lines.len() < MAX_DIFF_LINES {
                lines.push(DiffLine {
                    kind,
                    old_lineno,
                    new_lineno,
                    content: (*raw).to_string(),
                });
            } else {
                truncated = true;
            }
        }

        let hunks = if lines.is_empty() {
            Vec::new()
        } else {
            let old_lines = old_no.saturating_sub(1);
            let new_lines = new_no.saturating_sub(1);
            vec![Hunk {
                old_start: 1,
                old_lines,
                new_start: 1,
                new_lines,
                header: format!("@@ -1,{old_lines} +1,{new_lines} @@"),
                lines,
            }]
        };

        Ok(FileDiff {
            old_path: None,
            binary: false,
            truncated,
            additions,
            deletions,
            hunks,
        })
    }

    fn ref_badges(&self) -> Result<HashMap<Oid, Vec<RefBadge>>, GitError> {
        let mut map: HashMap<Oid, Vec<RefBadge>> = HashMap::new();
        let references = self.repo.references().map_err(git_error)?;
        for reference in references {
            let reference = reference.map_err(git_error)?;
            let name = match reference.name() {
                Some(name) => name.to_string(),
                None => continue,
            };
            let shorthand = reference.shorthand().unwrap_or("").to_string();
            if shorthand.is_empty() {
                continue;
            }

            if name.starts_with("refs/heads/") {
                if let Some(oid) = reference.target() {
                    map.entry(oid).or_default().push(RefBadge {
                        name: shorthand,
                        kind: RefKind::LocalBranch,
                    });
                }
            } else if name.starts_with("refs/remotes/") {
                if shorthand.ends_with("/HEAD") {
                    continue;
                }
                if let Some(oid) = reference.target() {
                    map.entry(oid).or_default().push(RefBadge {
                        name: shorthand,
                        kind: RefKind::Remote,
                    });
                }
            } else if name.starts_with("refs/tags/") {
                let oid = reference
                    .peel_to_commit()
                    .ok()
                    .map(|commit| commit.id())
                    .or_else(|| reference.target_peel())
                    .or_else(|| reference.target());
                if let Some(oid) = oid {
                    map.entry(oid).or_default().push(RefBadge {
                        name: format!("#{shorthand}"),
                        kind: RefKind::Tag,
                    });
                }
            }
        }
        Ok(map)
    }

    fn fetch_remote(
        &self,
        remote: Option<&str>,
        op: SyncOp,
        progress: &mut dyn FnMut(SyncProgress),
    ) -> Result<(), GitError> {
        let name = remote.unwrap_or("origin");
        let mut remote = self.repo.find_remote(name).map_err(|err| {
            if err.code() == ErrorCode::NotFound {
                GitError {
                    kind: GitErrorKind::NotFound,
                    user_message: format!("没有名为 {name} 的远程"),
                    detail: String::new(),
                }
            } else {
                remote_git_error(err)
            }
        })?;
        emit_progress(progress, op, "开始", 0, None);
        let shared = share_progress(progress);
        let mut options = fetch_options(&self.repo, op, shared)?;
        let refspecs: &[&str] = &[];
        let result = remote.fetch(refspecs, Some(&mut options), None);
        drop(options);
        result.map_err(remote_git_error)?;
        emit_progress(progress, op, "解析增量", 0, None);
        emit_progress(progress, op, "更新引用", 0, None);
        emit_progress(progress, op, "完成", 1, Some(1));
        Ok(())
    }

    fn fast_forward_to(&self, target_oid: Oid, reflog_message: &str) -> Result<(), GitError> {
        let target = self.repo.find_commit(target_oid).map_err(git_error)?;
        let mut checkout = CheckoutBuilder::new();
        checkout.safe();
        self.repo
            .checkout_tree(target.as_object(), Some(&mut checkout))
            .map_err(checkout_git_error)?;
        if let Some(branch) = self.current_branch_name() {
            let refname = format!("refs/heads/{branch}");
            self.repo
                .reference(&refname, target_oid, true, reflog_message)
                .map_err(git_error)?;
            self.repo.set_head(&refname).map_err(git_error)?;
        } else {
            self.repo.set_head_detached(target_oid).map_err(git_error)?;
        }
        Ok(())
    }

    fn resolve_branch_annotated(
        &self,
        branch: &str,
    ) -> Result<(AnnotatedCommit<'_>, bool), GitError> {
        for (prefix, is_remote) in [("refs/heads/", false), ("refs/remotes/", true)] {
            let full = format!("{prefix}{branch}");
            if let Ok(reference) = self.repo.find_reference(&full)
                && let Ok(commit) = reference.peel_to_commit()
            {
                let annotated = self
                    .repo
                    .find_annotated_commit(commit.id())
                    .map_err(git_error)?;
                return Ok((annotated, is_remote));
            }
        }
        Err(GitError {
            kind: GitErrorKind::NotFound,
            user_message: format!("找不到分支：{branch}"),
            detail: String::new(),
        })
    }

    fn clear_merge_state(&self) {
        let _ = self.repo.cleanup_state();
        let git_dir = self.repo.path();
        for name in ["MERGE_HEAD", "MERGE_MSG", "MERGE_MODE", "ORIG_HEAD"] {
            let _ = fs::remove_file(git_dir.join(name));
        }
    }

    fn clear_pick_state(&self) {
        let _ = self.repo.cleanup_state();
        let git_dir = self.repo.path();
        for name in ["CHERRY_PICK_HEAD", "REVERT_HEAD", "MERGE_MSG", "AUTO_MERGE"] {
            let _ = fs::remove_file(git_dir.join(name));
        }
    }

    fn merge_into_current(&self, branch: &str) -> Result<(), GitError> {
        let (annotated, is_remote) = self.resolve_branch_annotated(branch)?;
        let target_oid = annotated.id();
        let (analysis, _preference) = self.repo.merge_analysis(&[&annotated]).map_err(git_error)?;
        if analysis.is_up_to_date() {
            return Ok(());
        }
        if analysis.is_fast_forward() || analysis.is_unborn() {
            return self.fast_forward_to(target_oid, "merge: fast-forward");
        }
        if !analysis.is_normal() {
            return Err(GitError {
                kind: GitErrorKind::Other,
                user_message: "无法合并：无法分析合并结果".to_string(),
                detail: String::new(),
            });
        }

        let orig_head = self.repo.head().ok().and_then(|head| head.target());
        let head_commit = self
            .repo
            .head()
            .map_err(git_error)?
            .peel_to_commit()
            .map_err(git_error)?;
        let target_commit = self.repo.find_commit(target_oid).map_err(git_error)?;
        let git_dir = self.repo.path();

        let _ = self.repo.cleanup_state();
        let _ = fs::remove_file(git_dir.join("ORIG_HEAD"));

        let mut merge_options = MergeOptions::new();
        self.repo
            .merge(&[&annotated], Some(&mut merge_options), None)
            .map_err(checkout_git_error)?;

        let message = if is_remote {
            format!("Merge remote-tracking branch '{branch}'")
        } else {
            format!("Merge branch '{branch}'")
        };
        let merge_head_path = git_dir.join("MERGE_HEAD");
        fs::write(&merge_head_path, format!("{target_oid}\n"))
            .map_err(|err| io_error(&merge_head_path, err))?;
        let merge_msg_path = git_dir.join("MERGE_MSG");
        fs::write(&merge_msg_path, format!("{message}\n"))
            .map_err(|err| io_error(&merge_msg_path, err))?;
        if let Some(orig) = orig_head {
            let orig_path = git_dir.join("ORIG_HEAD");
            fs::write(&orig_path, format!("{orig}\n")).map_err(|err| io_error(&orig_path, err))?;
        }

        let mut index = self.repo.index().map_err(git_error)?;
        if index.has_conflicts() {
            return Ok(());
        }

        let tree_oid = index.write_tree().map_err(git_error)?;
        index.write().map_err(git_error)?;
        let tree = self.repo.find_tree(tree_oid).map_err(git_error)?;
        let signature = self.repo.signature().map_err(signature_error)?;
        let commit_message = read_trimmed(merge_msg_path).unwrap_or_else(|| message.clone());
        self.repo
            .commit(
                Some("HEAD"),
                &signature,
                &signature,
                &commit_message,
                &tree,
                &[&head_commit, &target_commit],
            )
            .map_err(git_error)?;
        self.clear_merge_state();
        Ok(())
    }

    fn rebase_onto(&self, onto: &str) -> Result<(), GitError> {
        let (annotated, _is_remote) = self.resolve_branch_annotated(onto)?;
        let mut options = RebaseOptions::new();
        let rebase = self
            .repo
            .rebase(None, Some(&annotated), None, Some(&mut options))
            .map_err(rebase_git_error)?;
        self.drive_rebase(rebase, false)
    }

    fn drive_rebase(
        &self,
        mut rebase: git2::Rebase<'_>,
        resume_current: bool,
    ) -> Result<(), GitError> {
        let signature = self.repo.signature().map_err(signature_error)?;
        if resume_current && rebase.operation_current().is_some() {
            let index = self.repo.index().map_err(git_error)?;
            if index.has_conflicts() {
                return Err(conflict_error(&index));
            }
            match rebase.commit(None, &signature, None) {
                Ok(_) => {}
                Err(err) if err.code() == ErrorCode::Applied => {}
                Err(err) => return Err(rebase_git_error(err)),
            }
        }

        loop {
            match rebase.next() {
                Some(Ok(_operation)) => {
                    let index = self.repo.index().map_err(git_error)?;
                    if index.has_conflicts() {
                        return Ok(());
                    }
                    match rebase.commit(None, &signature, None) {
                        Ok(_) => {}
                        Err(err) if err.code() == ErrorCode::Applied => continue,
                        Err(err) => return Err(rebase_git_error(err)),
                    }
                }
                Some(Err(err)) => {
                    let index = self.repo.index().map_err(git_error)?;
                    if index.has_conflicts()
                        || matches!(err.code(), ErrorCode::Conflict | ErrorCode::Unmerged)
                    {
                        return Ok(());
                    }
                    return Err(rebase_git_error(err));
                }
                None => {
                    rebase.finish(Some(&signature)).map_err(rebase_git_error)?;
                    return Ok(());
                }
            }
        }
    }

    fn continue_op_impl(&mut self) -> Result<(), GitError> {
        let git_dir = self.repo.path().to_path_buf();
        if git_dir.join("MERGE_HEAD").is_file() {
            let mut index = self.repo.index().map_err(git_error)?;
            if index.has_conflicts() {
                return Err(conflict_error(&index));
            }
            let tree_oid = index.write_tree().map_err(git_error)?;
            index.write().map_err(git_error)?;
            let tree = self.repo.find_tree(tree_oid).map_err(git_error)?;
            let signature = self.repo.signature().map_err(signature_error)?;
            let message = read_trimmed(git_dir.join("MERGE_MSG"))
                .unwrap_or_else(|| "Merge commit".to_string());
            let head_commit = self
                .repo
                .head()
                .map_err(git_error)?
                .peel_to_commit()
                .map_err(git_error)?;
            let merge_head_oid = read_trimmed(git_dir.join("MERGE_HEAD")).and_then(|text| {
                text.lines()
                    .next()
                    .and_then(|line| Oid::from_str(line.trim()).ok())
            });
            let merge_head_commit = match merge_head_oid {
                Some(oid) => Some(self.repo.find_commit(oid).map_err(git_error)?),
                None => None,
            };
            let mut parents: Vec<&git2::Commit<'_>> = vec![&head_commit];
            if let Some(merge_head) = &merge_head_commit {
                parents.push(merge_head);
            }
            self.repo
                .commit(
                    Some("HEAD"),
                    &signature,
                    &signature,
                    &message,
                    &tree,
                    &parents,
                )
                .map_err(git_error)?;
            self.clear_merge_state();
            return Ok(());
        }

        if git_dir.join("rebase-merge").is_dir() || git_dir.join("rebase-apply").is_dir() {
            let index = self.repo.index().map_err(git_error)?;
            if index.has_conflicts() {
                return Err(conflict_error(&index));
            }
            match self.repo.open_rebase(None) {
                Ok(rebase) => return self.drive_rebase(rebase, true),
                Err(err) => {
                    // 交互式变基 / am 模式：libgit2 打不开，给明确指引，
                    // 不落进笼统的「操作失败」。
                    return Err(GitError::new(
                        GitErrorKind::Unsupported,
                        "该变基无法在此继续（交互式/am 模式暂不支持），请用命令行 git rebase --continue 完成，或先中止变基",
                    )
                    .with_detail(error_detail(&err)));
                }
            }
        }

        if git_dir.join("CHERRY_PICK_HEAD").is_file() || git_dir.join("REVERT_HEAD").is_file() {
            return self.continue_pick_or_revert(&git_dir);
        }

        Err(GitError {
            kind: GitErrorKind::NotFound,
            user_message: "没有进行中的操作".to_string(),
            detail: String::new(),
        })
    }

    /// 继续遇到冲突的 cherry-pick/revert：提交消息取自 MERGE_MSG，作者保留
    /// 被 pick/revert 提交的原作者（参照 `git cherry-pick --continue`），
    /// 提交成功后删除状态文件。
    fn continue_pick_or_revert(&self, git_dir: &Path) -> Result<(), GitError> {
        let head_file = if git_dir.join("CHERRY_PICK_HEAD").is_file() {
            "CHERRY_PICK_HEAD"
        } else {
            "REVERT_HEAD"
        };
        let picked_oid = read_trimmed(git_dir.join(head_file))
            .and_then(|text| Oid::from_str(text.trim()).ok())
            .ok_or_else(|| {
                GitError::new(
                    GitErrorKind::NotFound,
                    format!("无法读取 {head_file}，操作状态可能已损坏"),
                )
            })?;
        let mut index = self.repo.index().map_err(git_error)?;
        if index.has_conflicts() {
            return Err(conflict_error(&index));
        }
        let tree_oid = index.write_tree().map_err(git_error)?;
        index.write().map_err(git_error)?;
        let tree = self.repo.find_tree(tree_oid).map_err(git_error)?;
        let picked = self.repo.find_commit(picked_oid).map_err(git_error)?;
        let head_commit = self
            .repo
            .head()
            .map_err(git_error)?
            .peel_to_commit()
            .map_err(git_error)?;
        let author = picked.author();
        let committer = self.repo.signature().map_err(signature_error)?;
        let message = read_trimmed(git_dir.join("MERGE_MSG")).unwrap_or_else(|| {
            picked
                .summary()
                .map(str::to_string)
                .unwrap_or_else(|| "cherry-pick".to_string())
        });
        self.repo
            .commit(
                Some("HEAD"),
                &author,
                &committer,
                &message,
                &tree,
                &[&head_commit],
            )
            .map_err(git_error)?;
        self.clear_pick_state();
        Ok(())
    }

    fn abort_op_impl(&mut self) -> Result<(), GitError> {
        let git_dir = self.repo.path().to_path_buf();
        if git_dir.join("MERGE_HEAD").is_file() {
            let orig_oid = read_trimmed(git_dir.join("ORIG_HEAD"))
                .and_then(|text| Oid::from_str(text.trim()).ok())
                .or_else(|| self.repo.head().ok().and_then(|head| head.target()));
            if let Some(oid) = orig_oid {
                let commit = self.repo.find_commit(oid).map_err(git_error)?;
                self.repo
                    .reset(commit.as_object(), ResetType::Hard, None)
                    .map_err(checkout_git_error)?;
            }
            self.clear_merge_state();
            return Ok(());
        }

        if git_dir.join("rebase-merge").is_dir() || git_dir.join("rebase-apply").is_dir() {
            match self.repo.open_rebase(None) {
                Ok(mut rebase) => {
                    rebase.abort().map_err(rebase_git_error)?;
                }
                Err(err) => {
                    // 交互式变基 / am 模式：libgit2 打不开，按状态文件手工复位，
                    // 原始错误只进 detail。
                    self.restore_rebase_state(&git_dir)
                        .map_err(|mapped| mapped.with_detail(error_detail(&err)))?;
                }
            }
            return Ok(());
        }

        if git_dir.join("CHERRY_PICK_HEAD").is_file() || git_dir.join("REVERT_HEAD").is_file() {
            // cherry-pick/revert 中止：HEAD 尚未随 pick 前进，把索引与工作区
            // 复位回 HEAD 并删除状态文件即可（参照 `git cherry-pick --abort`，
            // 约等于 reset --merge）。
            if let Some(oid) = self.repo.head().ok().and_then(|head| head.target()) {
                let commit = self.repo.find_commit(oid).map_err(git_error)?;
                self.repo
                    .reset(commit.as_object(), ResetType::Hard, None)
                    .map_err(checkout_git_error)?;
            }
            self.clear_pick_state();
            return Ok(());
        }

        Err(GitError {
            kind: GitErrorKind::NotFound,
            user_message: "没有进行中的操作".to_string(),
            detail: String::new(),
        })
    }

    /// libgit2 打不开变基（交互式/am 模式或状态目录不完整）时手工复位：
    /// 读 `orig-head` 与 `head-name`，把工作区/索引 reset --hard 到
    /// orig-head 的树，并把 HEAD 指回 head-name 分支，最后清理状态目录。
    fn restore_rebase_state(&self, git_dir: &Path) -> Result<(), GitError> {
        let dir_name = if git_dir.join("rebase-merge").is_dir() {
            "rebase-merge"
        } else {
            "rebase-apply"
        };
        let dir = git_dir.join(dir_name);
        let orig_oid = read_trimmed(dir.join("orig-head"))
            .and_then(|text| Oid::from_str(text.trim()).ok());
        let head_name = read_trimmed(dir.join("head-name"));
        let mut restored = false;
        if let Some(oid) = orig_oid {
            let commit = self.repo.find_commit(oid).map_err(git_error)?;
            self.repo
                .reset(commit.as_object(), ResetType::Hard, None)
                .map_err(checkout_git_error)?;
            restored = true;
        }
        match head_name.as_deref() {
            Some(name) if name != "HEAD" => {
                self.repo.set_head(name).map_err(git_error)?;
                restored = true;
            }
            _ => {
                if let Some(oid) = orig_oid {
                    self.repo.set_head_detached(oid).map_err(git_error)?;
                    restored = true;
                }
            }
        }
        let _ = self.repo.cleanup_state();
        let _ = fs::remove_dir_all(git_dir.join("rebase-merge"));
        let _ = fs::remove_dir_all(git_dir.join("rebase-apply"));
        if restored {
            Ok(())
        } else {
            Err(GitError::new(
                GitErrorKind::NotFound,
                "变基状态目录缺少 orig-head/head-name，无法复位",
            ))
        }
    }

    fn fast_forward_branch_impl(
        &self,
        branch: &str,
        progress: &mut dyn FnMut(SyncProgress),
    ) -> Result<(), GitError> {
        let no_branch = || GitError {
            kind: GitErrorKind::NotFound,
            user_message: format!("找不到本地分支：{branch}"),
            detail: String::new(),
        };
        let no_upstream = || GitError {
            kind: GitErrorKind::NotFound,
            user_message: format!("分支 {branch} 没有上游，请先推送并设置上游"),
            detail: String::new(),
        };
        let (upstream_ref, remote_name) = {
            let local = self
                .repo
                .find_branch(branch, BranchType::Local)
                .map_err(|_| no_branch())?;
            let upstream = local.upstream().map_err(|_| no_upstream())?;
            let upstream_name = upstream
                .name()
                .map_err(git_error)?
                .ok_or_else(no_upstream)?
                .to_string();
            let upstream_ref = upstream
                .get()
                .name()
                .map(str::to_string)
                .ok_or_else(no_upstream)?;
            let configured = self
                .repo
                .config()
                .ok()
                .and_then(|config| config.get_string(&format!("branch.{branch}.remote")).ok())
                .filter(|name| !name.is_empty());
            let remote_name = configured
                .or_else(|| {
                    upstream_name
                        .split_once('/')
                        .map(|(remote, _)| remote.to_string())
                })
                .unwrap_or_else(|| "origin".to_string());
            (upstream_ref, remote_name)
        };

        self.fetch_remote(Some(&remote_name), SyncOp::Fetch, progress)?;

        let local_oid = self
            .repo
            .find_branch(branch, BranchType::Local)
            .map_err(|_| no_branch())?
            .get()
            .target()
            .ok_or_else(|| GitError {
                kind: GitErrorKind::NotFound,
                user_message: format!("分支 {branch} 没有可更新的提交"),
                detail: String::new(),
            })?;
        let upstream_oid = self
            .repo
            .find_reference(&upstream_ref)
            .ok()
            .and_then(|reference| reference.target())
            .ok_or_else(|| GitError {
                kind: GitErrorKind::NotFound,
                user_message: format!("找不到上游引用：{upstream_ref}"),
                detail: String::new(),
            })?;
        let (ahead, behind) = self
            .repo
            .graph_ahead_behind(local_oid, upstream_oid)
            .map_err(git_error)?;
        if behind == 0 {
            return Ok(());
        }
        if ahead > 0 {
            return Err(GitError {
                kind: GitErrorKind::NonFastForward,
                user_message: format!(
                    "分支 {branch} 已分叉，无法仅快进更新，请先在本分支合并或变基上游"
                ),
                detail: String::new(),
            });
        }
        let refname = format!("refs/heads/{branch}");
        self.repo
            .reference(&refname, upstream_oid, true, "pull-branch: fast-forward")
            .map_err(git_error)?;
        Ok(())
    }

    fn push_impl(
        &self,
        opts: PushOptions,
        progress: &mut dyn FnMut(SyncProgress),
    ) -> Result<PushOutcome, GitError> {
        let branch = self.current_branch_name().ok_or_else(|| GitError {
            kind: GitErrorKind::Other,
            user_message: "detached HEAD 不能推送，请先切换到本地分支".to_string(),
            detail: String::new(),
        })?;
        self.push_branch_impl(&branch, opts, progress)
    }

    fn push_branch_impl(
        &self,
        branch: &str,
        opts: PushOptions,
        progress: &mut dyn FnMut(SyncProgress),
    ) -> Result<PushOutcome, GitError> {
        let local_branch = self
            .repo
            .find_branch(branch, BranchType::Local)
            .map_err(|_| GitError {
                kind: GitErrorKind::NotFound,
                user_message: format!("找不到本地分支：{branch}"),
                detail: String::new(),
            })?;
        let local_oid = local_branch.get().target().ok_or_else(|| GitError {
            kind: GitErrorKind::NotFound,
            user_message: "当前分支没有可推送的提交".to_string(),
            detail: String::new(),
        })?;

        let upstream_branch = local_branch.upstream().ok();
        let had_upstream = upstream_branch.is_some();
        let upstream_name = upstream_branch
            .as_ref()
            .and_then(|upstream| upstream.name().ok().flatten().map(str::to_string));
        let configured_remote = self
            .repo
            .config()
            .ok()
            .and_then(|config| config.get_string(&format!("branch.{branch}.remote")).ok());
        let remote_name = if upstream_branch.is_some() {
            configured_remote
                .filter(|name| !name.is_empty())
                .or_else(|| {
                    upstream_name
                        .as_ref()
                        .and_then(|name| name.split_once('/').map(|(remote, _)| remote.to_string()))
                })
                .unwrap_or_else(|| "origin".to_string())
        } else {
            "origin".to_string()
        };

        let mut remote = self.repo.find_remote(&remote_name).map_err(|err| {
            if err.code() == ErrorCode::NotFound {
                GitError {
                    kind: GitErrorKind::NotFound,
                    user_message: format!("没有名为 {remote_name} 的远程"),
                    detail: String::new(),
                }
            } else {
                remote_git_error(err)
            }
        })?;
        let tracking_ref_name = format!("refs/remotes/{remote_name}/{branch}");
        let tracking_oid = self
            .repo
            .find_reference(&tracking_ref_name)
            .ok()
            .and_then(|reference| reference.target());
        let up_to_date = tracking_oid == Some(local_oid);
        let remote_ahead = self.remote_ahead_count(local_oid, tracking_oid);

        emit_progress(progress, SyncOp::Push, "开始", 0, None);

        if opts.force_with_lease {
            remote.connect(Direction::Fetch).map_err(remote_git_error)?;
            let remote_tip = remote.list().ok().and_then(|heads| {
                heads
                    .iter()
                    .find(|head| head.name() == format!("refs/heads/{branch}"))
                    .map(|head| head.oid())
            });
            let _ = remote.disconnect();
            let lease_ok = match (remote_tip, tracking_oid) {
                // 首推：远程与本地跟踪引用都还没有这个分支，没有租约可破。
                (None, None) => true,
                (Some(remote_oid), Some(tracked_oid)) => remote_oid == tracked_oid,
                _ => false,
            };
            if !lease_ok {
                return Ok(PushOutcome::RejectedNonFastForward { remote_ahead });
            }
        }

        let refspec = if opts.force_with_lease {
            format!("+refs/heads/{branch}:refs/heads/{branch}")
        } else {
            format!("refs/heads/{branch}:refs/heads/{branch}")
        };

        let shared = share_progress(progress);
        let rejected: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let rejected_callback = Rc::clone(&rejected);
        let mut callbacks = RemoteCallbacks::new();
        {
            let mut config = self.repo.config().map_err(git_error)?;
            let snapshot = config.snapshot().map_err(git_error)?;
            callbacks.credentials(credentials_callback(snapshot));
        }
        let shared_push = Rc::clone(&shared);
        callbacks.push_transfer_progress(move |current, total, _bytes| {
            emit_shared_progress(
                &shared_push,
                SyncOp::Push,
                "写入对象",
                current as u64,
                Some(total as u64),
            );
        });
        let shared_pack = Rc::clone(&shared);
        callbacks.pack_progress(move |stage, current, total| {
            let name = match stage {
                PackBuilderStage::AddingObjects => "计数对象",
                PackBuilderStage::Deltafication => "压缩对象",
            };
            emit_shared_progress(
                &shared_pack,
                SyncOp::Push,
                name,
                current as u64,
                Some(total as u64),
            );
        });
        callbacks.push_update_reference(move |_refname, status| {
            if let Some(status) = status
                && let Ok(mut slot) = rejected_callback.try_borrow_mut()
            {
                *slot = Some(status.to_string());
            }
            Ok(())
        });

        let mut push_options = git2::PushOptions::new();
        push_options.remote_callbacks(callbacks);
        let push_result = remote.push(&[refspec.as_str()], Some(&mut push_options));
        drop(push_options);
        drop(shared);

        if let Err(err) = push_result {
            if err.code() == ErrorCode::NotFastForward {
                return Ok(PushOutcome::RejectedNonFastForward { remote_ahead });
            }
            return Err(remote_git_error(err));
        }

        emit_progress(progress, SyncOp::Push, "更新远端引用", 0, None);
        emit_progress(progress, SyncOp::Push, "完成", 1, Some(1));

        let rejected_status = rejected.try_borrow().ok().and_then(|slot| slot.clone());
        if rejected_status.is_some() {
            return Ok(PushOutcome::RejectedNonFastForward { remote_ahead });
        }
        if up_to_date && had_upstream {
            return Ok(PushOutcome::UpToDate);
        }

        {
            let mut config = self.repo.config().map_err(git_error)?;
            config
                .set_str(&format!("branch.{branch}.remote"), &remote_name)
                .map_err(git_error)?;
            config
                .set_str(
                    &format!("branch.{branch}.merge"),
                    &format!("refs/heads/{branch}"),
                )
                .map_err(git_error)?;
        }
        self.repo
            .reference(&tracking_ref_name, local_oid, true, "push")
            .map_err(git_error)?;
        if up_to_date {
            Ok(PushOutcome::UpToDate)
        } else {
            Ok(PushOutcome::Pushed)
        }
    }

    fn remote_ahead_count(&self, local_oid: Oid, tracking_oid: Option<Oid>) -> Option<usize> {
        let tracked = tracking_oid?;
        self.repo
            .graph_ahead_behind(local_oid, tracked)
            .ok()
            .map(|(_ahead, behind)| behind)
    }

    /// 目标分支若已被其它工作树检出，返回那个工作树的路径。
    fn branch_checked_out_elsewhere(&self, branch: &str) -> Option<PathBuf> {
        let current = normalize_path(&self.workdir);
        let names = self.repo.worktrees().ok()?;
        for name in names.iter().flatten() {
            let worktree = match self.repo.find_worktree(name) {
                Ok(worktree) => worktree,
                Err(_) => continue,
            };
            let path = worktree.path();
            if normalize_path(path) == current {
                continue;
            }
            let opened = Repository::open_from_worktree(&worktree)
                .ok()
                .or_else(|| Repository::open(path).ok());
            let Some(repo) = opened else { continue };
            let head = match repo.head() {
                Ok(head) => head,
                Err(_) => continue,
            };
            if head.is_branch() && head.shorthand() == Some(branch) {
                return Some(path.to_path_buf());
            }
        }
        None
    }

    /// 解析当前分支的 pull 应该抓取哪个远程：`branch.<name>.remote` 优先，
    /// 其次 upstream 引用的远程前缀，最后回退 `origin`（与
    /// `fast_forward_branch_impl` 同口径）。
    fn pull_remote_name(&self) -> String {
        let Some(branch) = self.current_branch_name() else {
            return "origin".to_string();
        };
        if let Some(name) = self
            .repo
            .config()
            .ok()
            .and_then(|config| config.get_string(&format!("branch.{branch}.remote")).ok())
            .filter(|name| !name.is_empty())
        {
            return name;
        }
        if let Ok(local) = self.repo.find_branch(&branch, BranchType::Local)
            && let Ok(upstream) = local.upstream()
            && let Some(name) = upstream.name().ok().flatten()
            && let Some((remote, _)) = name.split_once('/')
        {
            return remote.to_string();
        }
        "origin".to_string()
    }

    fn checkout_branch_impl(&self, branch: &str) -> Result<(), GitError> {
        if self.repo.state() != RepositoryState::Clean {
            return Err(GitError {
                kind: GitErrorKind::Conflict,
                user_message: "仓库有进行中的合并或变基操作，无法切换分支".to_string(),
                detail: String::new(),
            });
        }
        if let Some(worktree_path) = self.branch_checked_out_elsewhere(branch) {
            return Err(GitError::new(
                GitErrorKind::Conflict,
                format!(
                    "分支 {branch} 已被工作树 {} 检出",
                    worktree_path.display()
                ),
            ));
        }
        let local_refname = format!("refs/heads/{branch}");
        let remote_refname = format!("refs/remotes/{branch}");
        let (commit, local_name, remote_upstream) =
            if let Ok(reference) = self.repo.find_reference(&local_refname) {
                let commit = reference.peel_to_commit().map_err(git_error)?;
                (commit, branch.to_string(), None)
            } else if let Ok(reference) = self.repo.find_reference(&remote_refname) {
                let commit = reference.peel_to_commit().map_err(git_error)?;
                let short = branch
                    .split_once('/')
                    .map(|(_remote, rest)| rest)
                    .unwrap_or(branch)
                    .to_string();
                if short.is_empty() {
                    return Err(GitError {
                        kind: GitErrorKind::NotFound,
                        user_message: format!("找不到分支：{branch}"),
                        detail: String::new(),
                    });
                }
                (commit, short, Some(branch.to_string()))
            } else {
                return Err(GitError {
                    kind: GitErrorKind::NotFound,
                    user_message: format!("找不到分支：{branch}"),
                    detail: String::new(),
                });
            };

        let mut checkout = CheckoutBuilder::new();
        checkout.safe();
        self.repo
            .checkout_tree(commit.as_object(), Some(&mut checkout))
            .map_err(checkout_git_error)?;

        if let Some(upstream) = remote_upstream {
            if self
                .repo
                .find_branch(&local_name, BranchType::Local)
                .is_err()
            {
                self.repo
                    .branch(&local_name, &commit, false)
                    .map_err(git_error)?;
            }
            let mut local_branch = self
                .repo
                .find_branch(&local_name, BranchType::Local)
                .map_err(git_error)?;
            local_branch
                .set_upstream(Some(&upstream))
                .map_err(git_error)?;
        }

        self.repo
            .set_head(&format!("refs/heads/{local_name}"))
            .map_err(git_error)?;
        Ok(())
    }
}

impl GitEngine for Git2Engine {
    fn open(path: &Path) -> Result<Self, GitError> {
        // D3:用 discover 而非 open——拖入仓库的**子目录**也能打开所在仓库
        // (旧行为报「不是一个 Git 仓库」,对用户是误导:它明明在仓库里)。
        let repo = Repository::discover(path).map_err(|err| {
            GitError::new(
                GitErrorKind::NotARepo,
                format!("不是一个 Git 仓库：{}", path.display()),
            )
            .with_detail(format!("{}: {}", path.display(), error_detail(&err)))
        })?;
        let workdir = repo
            .workdir()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| repo.path().to_path_buf());
        Ok(Self {
            repo,
            workdir,
            graph_total: None,
            #[cfg(test)]
            graph_total_recomputes: 0,
        })
    }

    fn snapshot(&mut self) -> Result<Snapshot, GitError> {
        let head = self.head_state()?;

        let conflict_paths = self.index_conflict_paths()?;

        let mut opts = StatusOptions::new();
        opts.include_untracked(true)
            .recurse_untracked_dirs(true)
            .include_ignored(false)
            .renames_head_to_index(true)
            .renames_index_to_workdir(true)
            .include_unmodified(false)
            .exclude_submodules(true);

        let statuses = self.repo.statuses(Some(&mut opts)).map_err(git_error)?;
        let mut entries = Vec::new();
        for entry in statuses.iter() {
            let status = entry.status();
            let path = match status_entry_path(&entry) {
                Some(path) => path,
                None => continue,
            };

            if conflict_paths.contains(&path) {
                entries.push(FileStatus {
                    path,
                    staged: None,
                    unstaged: None,
                    conflict: true,
                });
                continue;
            }

            let staged = staged_change(status, entry.head_to_index());
            let unstaged = unstaged_change(status, entry.index_to_workdir());
            if staged.is_none() && unstaged.is_none() {
                continue;
            }
            entries.push(FileStatus {
                path,
                staged,
                unstaged,
                conflict: false,
            });
        }

        // 确保每个 index 冲突路径都有匹配条目，使
        // `conflicts.len()` 始终等于冲突条目数。
        for path in &conflict_paths {
            if !entries
                .iter()
                .any(|entry| entry.conflict && entry.path == *path)
            {
                entries.push(FileStatus {
                    path: path.clone(),
                    staged: None,
                    unstaged: None,
                    conflict: true,
                });
            }
        }

        let conflicts = conflict_paths
            .into_iter()
            .map(|path| ConflictEntry { path })
            .collect();
        let op_state = self.detect_op_state()?;
        Ok(Snapshot {
            head,
            entries,
            op_state,
            conflicts,
        })
    }
    fn diff(&mut self, path: &Path, area: DiffArea) -> Result<FileDiff, GitError> {
        let rel = self.relative_path(path);
        match area {
            DiffArea::Staged => self.diff_staged(&rel),
            DiffArea::Unstaged => self.diff_unstaged(&rel),
            DiffArea::Conflict => self.diff_conflict(&rel),
        }
    }

    fn stats(&mut self) -> Result<Vec<FileStat>, GitError> {
        let conflict_paths = self.index_conflict_paths()?;
        let mut result = Vec::new();

        // 已暂存侧：HEAD 树（Unborn 时为空树）与 index 的差异。
        let head_tree = self.head_tree()?;
        let index = self.repo.index().map_err(git_error)?;
        let mut staged_opts = DiffOptions::new();
        staged_opts.include_typechange(true).update_index(false);
        let mut staged = self
            .repo
            .diff_tree_to_index(head_tree.as_ref(), Some(&index), Some(&mut staged_opts))
            .map_err(git_error)?;
        find_renames(&mut staged, false)?;
        collect_diff_stats(
            &staged,
            DiffArea::Staged,
            &conflict_paths,
            &self.workdir,
            &mut result,
        )?;

        // 未暂存侧：index 与工作区的差异（含未跟踪文件）。
        let mut unstaged_opts = DiffOptions::new();
        unstaged_opts
            .include_typechange(true)
            .include_untracked(true)
            .recurse_untracked_dirs(true)
            .update_index(false);
        let mut unstaged = self
            .repo
            .diff_index_to_workdir(Some(&index), Some(&mut unstaged_opts))
            .map_err(git_error)?;
        find_renames(&mut unstaged, true)?;
        collect_diff_stats(
            &unstaged,
            DiffArea::Unstaged,
            &conflict_paths,
            &self.workdir,
            &mut result,
        )?;

        Ok(result)
    }

    fn stage(&mut self, path: &Path) -> Result<(), GitError> {
        let relative = self.repo_relative_path(path)?;
        let full_path = self.workdir.join(&relative);
        let mut index = self.repo.index().map_err(git_error)?;

        if full_path.exists() {
            index
                .add_path(&relative)
                .map_err(|err| path_git_error(&relative, err))?;
        } else if index.get_path(&relative, 0).is_some() {
            index
                .remove_path(&relative)
                .map_err(|err| path_git_error(&relative, err))?;
        } else {
            return Err(path_not_found(&full_path));
        }

        index.write().map_err(git_error)?;
        Ok(())
    }

    fn unstage(&mut self, path: &Path) -> Result<(), GitError> {
        let relative = self.repo_relative_path(path)?;
        let snapshot = self.snapshot()?;
        let mut paths = vec![relative.clone()];
        if let Some(entry) = snapshot.entries.iter().find(|entry| entry.path == relative)
            && let Some(change) = &entry.staged
            && change.kind == EntryKind::Renamed
            && let Some(old_path) = &change.old_path
        {
            paths.insert(0, old_path.clone());
        }

        match self.repo.head() {
            Ok(head) => {
                let commit = head.peel_to_commit().map_err(git_error)?;
                self.repo
                    .reset_default(Some(commit.as_object()), paths.iter())
                    .map_err(git_error)?;
            }
            Err(err) if matches!(err.code(), ErrorCode::UnbornBranch | ErrorCode::NotFound) => {
                let mut index = self.repo.index().map_err(git_error)?;
                if index.get_path(&relative, 0).is_some() {
                    index
                        .remove_path(&relative)
                        .map_err(|err| path_git_error(&relative, err))?;
                }
                index.write().map_err(git_error)?;
            }
            Err(err) => return Err(git_error(err)),
        }
        Ok(())
    }

    fn stage_all(&mut self) -> Result<(), GitError> {
        let mut index = self.repo.index().map_err(git_error)?;
        index
            .add_all(["*"], IndexAddOption::DEFAULT, None)
            .map_err(git_error)?;
        index.update_all(["*"], None).map_err(git_error)?;
        index.write().map_err(git_error)?;
        Ok(())
    }

    fn unstage_all(&mut self) -> Result<(), GitError> {
        let head_tree = self.head_tree()?;
        let mut index = self.repo.index().map_err(git_error)?;
        match &head_tree {
            Some(tree) => {
                index.read_tree(tree).map_err(git_error)?;
            }
            None => {
                index.clear().map_err(git_error)?;
            }
        }
        index.write().map_err(git_error)?;
        Ok(())
    }

    fn commit(&mut self, message: &str) -> Result<String, GitError> {
        if message.trim().is_empty() {
            return Err(GitError {
                kind: GitErrorKind::InvalidMessage,
                user_message: "提交信息不能为空".to_string(),
                detail: String::new(),
            });
        }

        let mut index = self.repo.index().map_err(git_error)?;
        if index.has_conflicts() {
            return Err(GitError {
                kind: GitErrorKind::Conflict,
                user_message: "还有冲突未解决，不能提交".to_string(),
                detail: String::new(),
            });
        }

        let head_tree = self.head_tree()?;
        let index_tree_oid = index.write_tree().map_err(git_error)?;
        let nothing_to_commit = match &head_tree {
            Some(tree) => tree.id() == index_tree_oid,
            None => index.is_empty(),
        };
        if nothing_to_commit {
            return Err(GitError {
                kind: GitErrorKind::NothingToCommit,
                user_message: "没有已暂存的改动".to_string(),
                detail: String::new(),
            });
        }

        let signature = self.repo.signature().map_err(signature_error)?;

        let tree = self.repo.find_tree(index_tree_oid).map_err(git_error)?;
        let head_commit = match self.repo.head() {
            Ok(head) => Some(head.peel_to_commit().map_err(git_error)?),
            Err(err) if matches!(err.code(), ErrorCode::UnbornBranch | ErrorCode::NotFound) => None,
            Err(err) => return Err(git_error(err)),
        };
        let parents: Vec<&git2::Commit<'_>> = head_commit.iter().collect();
        let oid = self
            .repo
            .commit(
                Some("HEAD"),
                &signature,
                &signature,
                message,
                &tree,
                &parents,
            )
            .map_err(git_error)?;
        index.write().map_err(git_error)?;
        Ok(oid.to_string())
    }

    fn graph(&mut self, limit: usize, skip: usize) -> Result<GraphPage, GitError> {
        let head = match self.repo.head() {
            Ok(head) => head,
            Err(err) if matches!(err.code(), ErrorCode::UnbornBranch | ErrorCode::NotFound) => {
                return Ok(GraphPage {
                    commits: Vec::new(),
                    has_more: false,
                    total: Some(0),
                });
            }
            Err(err) => return Err(git_error(err)),
        };
        let head_oid = match head.target() {
            Some(oid) => oid,
            None => head.peel_to_commit().map_err(git_error)?.id(),
        };

        let total = if skip == 0 {
            let cached = self.graph_total;
            match cached {
                Some((cached_oid, cached_total)) if cached_oid == head_oid => Some(cached_total),
                _ => {
                    let count = count_reachable_commits(&self.repo, head_oid)?;
                    self.graph_total = Some((head_oid, count));
                    #[cfg(test)]
                    {
                        self.graph_total_recomputes += 1;
                    }
                    Some(count)
                }
            }
        } else {
            None
        };

        let mut badges = self.ref_badges()?;
        let head_badge = RefBadge {
            name: "HEAD".to_string(),
            kind: RefKind::Head,
        };
        match badges.get_mut(&head_oid) {
            Some(list) => list.insert(0, head_badge),
            None => {
                badges.insert(head_oid, vec![head_badge]);
            }
        }

        let mut walk = self.repo.revwalk().map_err(git_error)?;
        walk.set_sorting(Sort::TOPOLOGICAL | Sort::TIME)
            .map_err(git_error)?;
        walk.push(head_oid).map_err(git_error)?;

        let current_branch = self.current_branch_name();
        for list in badges.values_mut() {
            list.sort_by(|a, b| {
                badge_order(a, current_branch.as_deref())
                    .cmp(&badge_order(b, current_branch.as_deref()))
            });
        }

        let probe_index = skip.saturating_add(limit);
        let mut has_more = false;
        let mut lanes: Vec<Option<Oid>> = Vec::new();
        let mut rows = Vec::new();
        for (index, oid) in walk.enumerate() {
            let oid = oid.map_err(git_error)?;
            if index == probe_index {
                has_more = true;
                break;
            }
            let commit = self.repo.find_commit(oid).map_err(git_error)?;
            let parent_oids: Vec<Oid> = commit.parent_ids().collect();

            // 按 revwalk 顺序为每个提交更新 lane 状态（包括
            // 被跳过的页），使 lane 在各页之间保持一致。
            let lane = match lanes.iter().position(|slot| *slot == Some(oid)) {
                Some(index) => {
                    for (other, slot) in lanes.iter_mut().enumerate() {
                        if other != index && *slot == Some(oid) {
                            *slot = None;
                        }
                    }
                    index
                }
                None => assign_lane(&mut lanes, oid),
            };
            if let Some(slot) = lanes.get_mut(lane) {
                *slot = None;
            }

            let mut edges: Vec<GraphEdge> = Vec::new();
            for (parent_index, parent) in parent_oids.iter().copied().enumerate() {
                if parent_index == 0 {
                    if let Some(target) = lanes.iter().position(|slot| *slot == Some(parent)) {
                        push_edge(
                            &mut edges,
                            GraphEdge {
                                from_lane: lane,
                                to_lane: target,
                                kind: EdgeKind::MergeIn,
                            },
                        );
                    } else if let Some(slot) = lanes.get_mut(lane) {
                        *slot = Some(parent);
                        push_edge(
                            &mut edges,
                            GraphEdge {
                                from_lane: lane,
                                to_lane: lane,
                                kind: EdgeKind::Straight,
                            },
                        );
                    } else {
                        let target = assign_lane(&mut lanes, parent);
                        push_edge(
                            &mut edges,
                            GraphEdge {
                                from_lane: lane,
                                to_lane: target,
                                kind: EdgeKind::BranchOut,
                            },
                        );
                    }
                } else if let Some(target) = lanes.iter().position(|slot| *slot == Some(parent)) {
                    push_edge(
                        &mut edges,
                        GraphEdge {
                            from_lane: lane,
                            to_lane: target,
                            kind: EdgeKind::MergeIn,
                        },
                    );
                } else {
                    let target = assign_lane(&mut lanes, parent);
                    push_edge(
                        &mut edges,
                        GraphEdge {
                            from_lane: lane,
                            to_lane: target,
                            kind: EdgeKind::BranchOut,
                        },
                    );
                }
            }

            while matches!(lanes.last(), Some(None)) {
                lanes.pop();
            }

            if index >= skip {
                let parents: Vec<String> = parent_oids
                    .iter()
                    .map(|parent| parent.to_string())
                    .collect();
                let subject = commit.summary().unwrap_or("").to_string();
                let author = commit.author().name().unwrap_or("").to_string();
                let refs = badges.remove(&oid).unwrap_or_default();
                rows.push(GraphRow {
                    hash: oid.to_string(),
                    subject,
                    author,
                    time: commit.time().seconds(),
                    parents,
                    refs,
                    lane,
                    edges,
                });
            }
        }
        Ok(GraphPage {
            commits: rows,
            has_more,
            total,
        })
    }
    fn commit_detail(&mut self, oid: &str) -> Result<CommitDetail, GitError> {
        let oid = parse_oid(oid)?;
        let commit = self.repo.find_commit(oid).map_err(git_error)?;
        let old_tree = if commit.parent_count() > 0 {
            Some(
                commit
                    .parent(0)
                    .map_err(git_error)?
                    .tree()
                    .map_err(git_error)?,
            )
        } else {
            None
        };
        let new_tree = commit.tree().map_err(git_error)?;

        let mut opts = DiffOptions::new();
        opts.include_typechange(true);
        let mut diff = self
            .repo
            .diff_tree_to_tree(old_tree.as_ref(), Some(&new_tree), Some(&mut opts))
            .map_err(git_error)?;
        find_renames(&mut diff, false)?;

        let mut counts: HashMap<PathBuf, (u32, u32)> = HashMap::new();
        diff.print(DiffFormat::Patch, |delta, _hunk, line| {
            if delta.flags().contains(DiffFlags::BINARY) {
                return true;
            }
            let path = match delta_display_path(&delta) {
                Some(path) => path,
                None => return true,
            };
            match line.origin_value() {
                DiffLineType::Addition => {
                    let entry = counts.entry(path).or_insert((0, 0));
                    entry.0 = entry.0.saturating_add(1);
                }
                DiffLineType::Deletion => {
                    let entry = counts.entry(path).or_insert((0, 0));
                    entry.1 = entry.1.saturating_add(1);
                }
                _ => {}
            }
            true
        })
        .map_err(git_error)?;

        let mut files = Vec::new();
        let mut total_additions: u32 = 0;
        let mut total_deletions: u32 = 0;
        for delta in diff.deltas() {
            let kind = match delta.status() {
                Delta::Added => EntryKind::New,
                Delta::Deleted => EntryKind::Deleted,
                Delta::Modified => EntryKind::Modified,
                Delta::Renamed | Delta::Copied => EntryKind::Renamed,
                Delta::Typechange => EntryKind::Typechange,
                Delta::Conflicted => EntryKind::Modified,
                _ => continue,
            };
            let path = match delta_display_path(&delta) {
                Some(path) => path,
                None => continue,
            };
            let old_path = if matches!(delta.status(), Delta::Renamed | Delta::Copied) {
                delta.old_file().path().map(Path::to_path_buf)
            } else {
                None
            };
            let binary = delta.flags().contains(DiffFlags::BINARY);
            let (additions, deletions) = if binary {
                (0, 0)
            } else {
                counts.get(&path).copied().unwrap_or((0, 0))
            };
            total_additions = total_additions.saturating_add(additions);
            total_deletions = total_deletions.saturating_add(deletions);
            files.push(CommitFile {
                path,
                kind,
                old_path,
                additions,
                deletions,
            });
        }

        let raw_message = match commit.message() {
            Some(message) => message.to_string(),
            None => String::from_utf8_lossy(commit.message_bytes()).into_owned(),
        };
        let (subject, body) = split_commit_message(&raw_message);
        let author = commit.author();
        Ok(CommitDetail {
            hash: commit.id().to_string(),
            subject,
            body,
            author: author.name().unwrap_or("").to_string(),
            email: author.email().unwrap_or("").to_string(),
            time: commit.time().seconds(),
            parents: commit
                .parent_ids()
                .map(|parent| parent.to_string())
                .collect(),
            files,
            additions: total_additions,
            deletions: total_deletions,
        })
    }

    fn commit_diff(&mut self, oid: &str, path: &Path) -> Result<FileDiff, GitError> {
        let oid = parse_oid(oid)?;
        let commit = self.repo.find_commit(oid).map_err(git_error)?;
        let old_tree = if commit.parent_count() > 0 {
            Some(
                commit
                    .parent(0)
                    .map_err(git_error)?
                    .tree()
                    .map_err(git_error)?,
            )
        } else {
            None
        };
        let new_tree = commit.tree().map_err(git_error)?;
        let rel = self.relative_path(path);

        let mut opts = DiffOptions::new();
        opts.include_typechange(true);
        let mut diff = self
            .repo
            .diff_tree_to_tree(old_tree.as_ref(), Some(&new_tree), Some(&mut opts))
            .map_err(git_error)?;
        find_renames(&mut diff, false)?;

        if let Some(file_diff) = collect_file_diff(&diff, &rel, false)? {
            return Ok(file_diff);
        }

        Err(GitError {
            kind: GitErrorKind::NotFound,
            user_message: format!("该提交中没有此文件的改动：{}", rel.display()),
            detail: String::new(),
        })
    }

    fn branches(&mut self) -> Result<Vec<BranchInfo>, GitError> {
        let mut result = Vec::new();

        let local_branches = self
            .repo
            .branches(Some(BranchType::Local))
            .map_err(git_error)?;
        for item in local_branches {
            let (branch, _) = item.map_err(git_error)?;
            let name = branch.name().map_err(git_error)?.unwrap_or("").to_string();
            if name.is_empty() {
                continue;
            }
            let oid = branch.get().target();
            let is_current = branch.is_head();
            let upstream_branch = branch.upstream().ok();
            let upstream = upstream_branch
                .as_ref()
                .and_then(|branch| branch.name().ok().flatten().map(str::to_string));
            let (ahead, behind) = match (
                oid,
                upstream_branch
                    .as_ref()
                    .and_then(|branch| branch.get().target()),
            ) {
                (Some(local_oid), Some(upstream_oid)) => {
                    match self.repo.graph_ahead_behind(local_oid, upstream_oid) {
                        Ok((ahead, behind)) => (Some(ahead), Some(behind)),
                        Err(_) => (None, None),
                    }
                }
                _ => (None, None),
            };
            let remote = self.configured_remote(&name);
            result.push(BranchInfo {
                name,
                is_current,
                is_remote: false,
                upstream,
                remote,
                ahead,
                behind,
                oid: oid.map(|oid| oid.to_string()).unwrap_or_default(),
            });
        }

        let unborn_branch = self.repo.head().err().and_then(|err| {
            if matches!(err.code(), ErrorCode::UnbornBranch | ErrorCode::NotFound) {
                self.repo
                    .find_reference("HEAD")
                    .ok()
                    .and_then(|head| head.symbolic_target().map(str::to_string))
                    .map(|target| {
                        target
                            .strip_prefix("refs/heads/")
                            .unwrap_or(&target)
                            .to_string()
                    })
            } else {
                None
            }
        });
        if let Some(name) = unborn_branch
            && !name.is_empty()
            && !result
                .iter()
                .any(|branch| !branch.is_remote && branch.name == name)
        {
            result.push(BranchInfo {
                name,
                is_current: true,
                is_remote: false,
                upstream: None,
                remote: None,
                ahead: None,
                behind: None,
                oid: String::new(),
            });
        }

        let remote_branches = self
            .repo
            .branches(Some(BranchType::Remote))
            .map_err(git_error)?;
        for item in remote_branches {
            let (branch, _) = item.map_err(git_error)?;
            let name = branch.name().map_err(git_error)?.unwrap_or("").to_string();
            if name.is_empty() || name.ends_with("/HEAD") {
                continue;
            }
            let oid = branch.get().target();
            result.push(BranchInfo {
                name,
                is_current: false,
                is_remote: true,
                upstream: None,
                remote: None,
                ahead: None,
                behind: None,
                oid: oid.map(|oid| oid.to_string()).unwrap_or_default(),
            });
        }

        Ok(result)
    }

    fn worktrees(&mut self) -> Result<Vec<WorktreeInfo>, GitError> {
        let main_path = self.main_worktree_path();
        let current_norm = normalize_path(&self.workdir);
        let main_norm = normalize_path(&main_path);
        let main_name = main_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("main")
            .to_string();

        let mut result = Vec::new();
        if main_norm == current_norm {
            result.push(describe_worktree_repo(
                &self.repo,
                main_name,
                main_path.clone(),
                true,
                true,
            ));
        } else {
            let info = match Repository::open(&main_path) {
                Ok(repo) => {
                    describe_worktree_repo(&repo, main_name, main_path.clone(), false, true)
                }
                Err(_) => empty_worktree_info(main_name, main_path.clone(), false, true),
            };
            result.push(info);
        }

        let names = match self.repo.worktrees() {
            Ok(names) => names,
            Err(_) => return Ok(result),
        };
        for name in names.iter() {
            let name = match name {
                Some(name) => name,
                None => continue,
            };
            let worktree = match self.repo.find_worktree(name) {
                Ok(worktree) => worktree,
                Err(_) => continue,
            };
            let path = worktree.path().to_path_buf();
            let path_norm = normalize_path(&path);
            if path_norm == main_norm {
                continue;
            }
            let display_name = worktree.name().unwrap_or(name).to_string();
            let is_current = path_norm == current_norm;
            let opened = Repository::open_from_worktree(&worktree)
                .ok()
                .or_else(|| Repository::open(&path).ok());
            let info = match opened {
                Some(repo) => describe_worktree_repo(&repo, display_name, path, is_current, false),
                None => empty_worktree_info(display_name, path, is_current, false),
            };
            result.push(info);
        }

        Ok(result)
    }

    fn op_state(&mut self) -> Result<RepoOpState, GitError> {
        self.detect_op_state()
    }

    fn checkout_branch(&mut self, branch: &str) -> Result<(), GitError> {
        self.checkout_branch_impl(branch)
    }

    fn fetch(
        &mut self,
        remote: Option<&str>,
        progress: &mut dyn FnMut(SyncProgress),
    ) -> Result<(), GitError> {
        self.fetch_remote(remote, SyncOp::Fetch, progress)
    }

    fn pull(
        &mut self,
        strategy: PullStrategy,
        progress: &mut dyn FnMut(SyncProgress),
    ) -> Result<(), GitError> {
        let remote_name = self.pull_remote_name();
        self.fetch_remote(Some(&remote_name), SyncOp::Pull, progress)?;
        let no_upstream = || GitError {
            kind: GitErrorKind::NotFound,
            user_message: "当前分支没有上游，请先推送并设置上游".to_string(),
            detail: String::new(),
        };
        let branch_name = self.current_branch_name().ok_or_else(no_upstream)?;
        let local_branch = self
            .repo
            .find_branch(&branch_name, BranchType::Local)
            .map_err(git_error)?;
        let upstream_branch = local_branch.upstream().map_err(|_| no_upstream())?;
        let upstream_name = upstream_branch
            .name()
            .map_err(git_error)?
            .ok_or_else(no_upstream)?
            .to_string();
        let local_oid = local_branch.get().target().ok_or_else(no_upstream)?;
        let upstream_oid = upstream_branch.get().target().ok_or_else(no_upstream)?;
        let (ahead, behind) = self
            .repo
            .graph_ahead_behind(local_oid, upstream_oid)
            .map_err(git_error)?;

        match strategy {
            PullStrategy::FfOnly => {
                if behind == 0 {
                    return Ok(());
                }
                if ahead > 0 {
                    return Err(GitError {
                        kind: GitErrorKind::NonFastForward,
                        user_message: "分支已分叉，不能用仅快进，请改用合并或变基".to_string(),
                        detail: String::new(),
                    });
                }
                self.fast_forward_to(upstream_oid, "pull: fast-forward")?;
                emit_progress(progress, SyncOp::Pull, "合并", 1, Some(1));
                Ok(())
            }
            PullStrategy::Merge => {
                self.merge_into_current(&upstream_name)?;
                emit_progress(progress, SyncOp::Pull, "合并", 1, Some(1));
                Ok(())
            }
            PullStrategy::Rebase => {
                self.rebase_onto(&upstream_name)?;
                emit_progress(progress, SyncOp::Pull, "变基", 1, Some(1));
                Ok(())
            }
        }
    }

    fn push(
        &mut self,
        opts: PushOptions,
        progress: &mut dyn FnMut(SyncProgress),
    ) -> Result<PushOutcome, GitError> {
        self.push_impl(opts, progress)
    }

    fn fast_forward_branch(
        &mut self,
        branch: &str,
        progress: &mut dyn FnMut(SyncProgress),
    ) -> Result<(), GitError> {
        self.fast_forward_branch_impl(branch, progress)
    }

    fn push_branch(
        &mut self,
        branch: &str,
        force_with_lease: bool,
        progress: &mut dyn FnMut(SyncProgress),
    ) -> Result<PushOutcome, GitError> {
        self.push_branch_impl(
            branch,
            PushOptions {
                force_with_lease,
                set_upstream: false,
            },
            progress,
        )
    }

    fn merge(&mut self, branch: &str) -> Result<(), GitError> {
        self.merge_into_current(branch)
    }

    fn rebase(&mut self, onto: &str) -> Result<(), GitError> {
        self.rebase_onto(onto)
    }

    fn continue_op(&mut self) -> Result<(), GitError> {
        self.continue_op_impl()
    }

    fn abort_op(&mut self) -> Result<(), GitError> {
        self.abort_op_impl()
    }

    fn capabilities(&mut self) -> Capabilities {
        let git_cli_version =
            Command::new("git")
                .arg("--version")
                .output()
                .ok()
                .and_then(|output| {
                    if !output.status.success() {
                        return None;
                    }
                    let text = String::from_utf8_lossy(&output.stdout);
                    let line = text.lines().next()?.trim();
                    if line.is_empty() {
                        return None;
                    }
                    let version = line.strip_prefix("git version ").unwrap_or(line);
                    let version = version.split_whitespace().next().unwrap_or(version);
                    Some(version.to_string())
                });
        Capabilities {
            git_cli_version,
            hooks_supported: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConflictSection {
    Normal,
    Ours,
    /// diff3/zdiff3 风格的共同祖先段（`|||||||` 起）。
    Ancestor,
    Theirs,
}

fn normalize_path(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn empty_worktree_info(
    name: String,
    path: PathBuf,
    is_current: bool,
    is_main: bool,
) -> WorktreeInfo {
    WorktreeInfo {
        name,
        branch: None,
        path,
        is_current,
        is_main,
        upstream: None,
        ahead: None,
        behind: None,
        dirty_count: None,
        detached: false,
        head_oid: None,
    }
}

fn describe_worktree_repo(
    repo: &Repository,
    name: String,
    path: PathBuf,
    is_current: bool,
    is_main: bool,
) -> WorktreeInfo {
    let (branch, detached, head_oid) = worktree_head_info(repo);
    let (upstream, ahead, behind) = if detached {
        (None, None, None)
    } else if let Some(branch_name) = branch.as_deref() {
        match repo.find_branch(branch_name, BranchType::Local) {
            Ok(local) => {
                let local_oid = local.get().target();
                match local.upstream() {
                    Ok(upstream_branch) => {
                        let upstream_name =
                            upstream_branch.name().ok().flatten().map(str::to_string);
                        let upstream_oid = upstream_branch.get().target();
                        let (ahead, behind) = match (local_oid, upstream_oid) {
                            (Some(local_oid), Some(upstream_oid)) => {
                                match repo.graph_ahead_behind(local_oid, upstream_oid) {
                                    Ok((ahead, behind)) => (Some(ahead), Some(behind)),
                                    Err(_) => (None, None),
                                }
                            }
                            _ => (None, None),
                        };
                        (upstream_name, ahead, behind)
                    }
                    Err(_) => (None, None, None),
                }
            }
            Err(_) => (None, None, None),
        }
    } else {
        (None, None, None)
    };
    let dirty_count = count_worktree_statuses(repo);
    WorktreeInfo {
        name,
        branch,
        path,
        is_current,
        is_main,
        upstream,
        ahead,
        behind,
        dirty_count,
        detached,
        head_oid,
    }
}

fn worktree_head_info(repo: &Repository) -> (Option<String>, bool, Option<String>) {
    match repo.head() {
        Ok(head) => {
            let detached = repo.head_detached().unwrap_or(false) || !head.is_branch();
            let head_oid = head.target().map(|oid| oid.to_string());
            let branch = if detached {
                None
            } else {
                head.shorthand().map(str::to_string)
            };
            (branch, detached, head_oid)
        }
        Err(_) => {
            let branch = repo.find_reference("HEAD").ok().and_then(|head| {
                head.symbolic_target().map(|target| {
                    target
                        .strip_prefix("refs/heads/")
                        .unwrap_or(target)
                        .to_string()
                })
            });
            (branch, false, None)
        }
    }
}

fn count_worktree_statuses(repo: &Repository) -> Option<usize> {
    let mut opts = StatusOptions::new();
    opts.include_untracked(true)
        .recurse_untracked_dirs(true)
        .include_ignored(false)
        .renames_head_to_index(true)
        .renames_index_to_workdir(true)
        .include_unmodified(false)
        .exclude_submodules(true);
    let statuses = repo.statuses(Some(&mut opts)).ok()?;
    let mut count = 0usize;
    for entry in statuses.iter() {
        let status = entry.status();
        if status.contains(Status::CONFLICTED)
            || staged_change(status, entry.head_to_index()).is_some()
            || unstaged_change(status, entry.index_to_workdir()).is_some()
        {
            count += 1;
        }
    }
    Some(count)
}

fn assign_lane(lanes: &mut Vec<Option<Oid>>, oid: Oid) -> usize {
    if let Some(index) = lanes.iter().position(|slot| slot.is_none()) {
        if let Some(slot) = lanes.get_mut(index) {
            *slot = Some(oid);
        }
        return index;
    }
    if lanes.len() < MAX_GRAPH_LANES {
        lanes.push(Some(oid));
        return lanes.len().saturating_sub(1);
    }
    let last = MAX_GRAPH_LANES.saturating_sub(1);
    if let Some(slot) = lanes.get_mut(last) {
        *slot = Some(oid);
    }
    last
}

fn push_edge(edges: &mut Vec<GraphEdge>, edge: GraphEdge) {
    if edges
        .iter()
        .any(|existing| existing.from_lane == edge.from_lane && existing.to_lane == edge.to_lane)
    {
        return;
    }
    edges.push(edge);
}

fn badge_order(badge: &RefBadge, current_branch: Option<&str>) -> (u8, u8, String) {
    let kind = match badge.kind {
        RefKind::Head => 0,
        RefKind::LocalBranch => 1,
        RefKind::Remote => 2,
        RefKind::Tag => 3,
    };
    let current =
        if badge.kind == RefKind::LocalBranch && current_branch == Some(badge.name.as_str()) {
            0
        } else {
            1
        };
    (kind, current, badge.name.clone())
}

fn split_commit_message(message: &str) -> (String, String) {
    let mut lines = message.splitn(2, '\n');
    let subject = lines
        .next()
        .unwrap_or("")
        .trim_end_matches('\r')
        .to_string();
    let rest = lines.next().unwrap_or("");
    let body = rest.trim_start_matches(['\r', '\n']).to_string();
    (subject, body)
}

/// 把 libgit2 / OpenSSL 的网络与认证错误按 (code, class, message) 翻译成可读的
/// 中文提示；非网络类错误返回 None。拆成纯函数便于测试直接喂合成错误。
fn classify_remote_error(code: ErrorCode, class: ErrorClass, message: &str) -> Option<GitError> {
    let lower = message.to_ascii_lowercase();
    // 仓库/引用锁：任何类别都可能出现，优先于网络判断。
    if lower.contains("index.lock")
        || lower.contains("cannot lock ref")
        || lower.contains("failed to lock")
        || (lower.contains("unable to create") && lower.contains(".lock"))
    {
        return Some(
            GitError::new(GitErrorKind::Locked, "仓库正被其他工具占用，请稍后重试"),
        );
    }
    // 非快进被拒：libgit2 在 push 回调里以 Reference 类别的英文文本报告。
    if code == ErrorCode::NotFastForward
        || lower.contains("not fast-forward")
        || lower.contains("non-fast-forward")
        || lower.contains("failed to push some refs")
    {
        return Some(GitError::new(
            GitErrorKind::NonFastForward,
            "远端有新的提交，请先拉取再推送",
        ));
    }
    let is_remote = matches!(
        class,
        ErrorClass::Net
            | ErrorClass::Ssl
            | ErrorClass::Http
            | ErrorClass::Ssh
            | ErrorClass::Callback
    ) || code == ErrorCode::Auth;
    if !is_remote {
        return None;
    }
    let (kind, text) = if lower.contains("404") {
        (GitErrorKind::NotFound, "远程仓库不存在或无权访问")
    } else if lower.contains("403") {
        (
            GitErrorKind::Auth,
            "认证或权限被拒 · 请检查令牌或仓库权限",
        )
    } else if lower.contains("407") {
        (
            GitErrorKind::Auth,
            "代理需要认证（HTTP 407）· 请检查代理地址与凭据",
        )
    } else if lower.contains("401")
        || lower.contains("authentication")
        || lower.contains("unauthorized")
        || code == ErrorCode::Auth
    {
        (
            GitErrorKind::Auth,
            "认证失败 · 请检查令牌、凭据助手或 SSH 密钥",
        )
    } else if lower.contains("host key")
        || lower.contains("hostkey")
        || lower.contains("known_hosts")
    {
        (
            GitErrorKind::Network,
            "SSH 主机密钥校验失败 · 请在命令行确认主机指纹后重试",
        )
    } else if lower.contains("ssl")
        || lower.contains("tls")
        || lower.contains("certificate")
        || lower.contains("eof")
    {
        (
            GitErrorKind::Network,
            "与远程的安全连接失败 · 请检查网络、代理或证书",
        )
    } else if lower.contains("connection refused")
        || lower.contains("resolve")
        || lower.contains("hostname")
        || lower.contains("failed to connect")
        || lower.contains("timed out")
        || lower.contains("timeout")
        || lower.contains("connection reset")
    {
        (GitErrorKind::Network, "无法连接远程服务器")
    } else {
        (GitErrorKind::Network, "网络操作失败 · 详情见悬停提示")
    };
    Some(GitError::new(kind, text))
}

/// 把 libgit2 / OpenSSL 的原始错误翻译成映射表里的可读中文提示；不在映射范围内返回 None。
/// 原始错误原文只进 `detail`，供悬停提示/复制排查。
fn readable_remote_error(err: &git2::Error) -> Option<GitError> {
    classify_remote_error(err.code(), err.class(), err.message())
        .map(|error| error.with_detail(error_detail(err)))
}

/// 底层错误原文：`code: message`，放进 `detail` 供悬停提示/复制排查。
fn error_detail(err: &git2::Error) -> String {
    format!("{:?}: {}", err.code(), err.message())
}

/// 映射表的兜底文案：同一类错误都给一句可读中文，原始细节只进 `detail`。
fn fallback_message(kind: GitErrorKind) -> &'static str {
    match kind {
        GitErrorKind::NotARepo => "这不是一个 Git 仓库",
        GitErrorKind::Io => "读写仓库文件失败 · 详情见悬停提示",
        GitErrorKind::NotFound => "找不到对应的对象 · 详情见悬停提示",
        GitErrorKind::Auth => "认证失败 · 请检查令牌、凭据助手或 SSH 密钥",
        GitErrorKind::Network => "无法连接远程服务器",
        GitErrorKind::Conflict => "操作因冲突中止 · 详情见悬停提示",
        GitErrorKind::NonFastForward => "远端有新的提交，请先拉取再推送",
        GitErrorKind::Locked => "仓库正被其他工具占用，请稍后重试",
        GitErrorKind::NothingToCommit => "没有可提交的改动",
        GitErrorKind::InvalidMessage => "提交信息不合法",
        GitErrorKind::Unsupported => "当前版本不支持该操作",
        GitErrorKind::Other => "操作失败 · 详情见悬停提示",
    }
}

fn git_error(err: git2::Error) -> GitError {
    let detail = error_detail(&err);
    if let Some(readable) = readable_remote_error(&err) {
        return readable;
    }
    // 裸仓库也是仓库，不该误报「不是一个 Git 仓库」；单独给不支持的文案。
    if err.code() == ErrorCode::BareRepo {
        return GitError::new(GitErrorKind::Unsupported, "暂不支持裸仓库").with_detail(detail);
    }
    let kind = match err.code() {
        ErrorCode::NotFound => GitErrorKind::NotFound,
        ErrorCode::Auth => GitErrorKind::Auth,
        ErrorCode::Conflict | ErrorCode::MergeConflict | ErrorCode::Unmerged => {
            GitErrorKind::Conflict
        }
        ErrorCode::NotFastForward => GitErrorKind::NonFastForward,
        _ => match err.class() {
            ErrorClass::Net | ErrorClass::Ssl | ErrorClass::Http | ErrorClass::Ssh => {
                GitErrorKind::Network
            }
            ErrorClass::Os | ErrorClass::Filesystem => GitErrorKind::Io,
            _ => GitErrorKind::Other,
        },
    };
    GitError::new(kind, fallback_message(kind)).with_detail(detail)
}

fn path_git_error(path: &Path, err: git2::Error) -> GitError {
    let mapped = git_error(err);
    match mapped.kind {
        // NotFound/Io 的兜底文案本身已带路径语境，原样保留。
        GitErrorKind::NotFound | GitErrorKind::Io => mapped,
        // 其它 kind 保留原语义，只给用户文案加路径前缀。
        _ => GitError::new(
            mapped.kind,
            format!("{}: {}", path.display(), mapped.user_message),
        )
        .with_detail(mapped.detail),
    }
}

fn io_error(path: &Path, err: std::io::Error) -> GitError {
    let kind = if err.kind() == std::io::ErrorKind::NotFound {
        GitErrorKind::NotFound
    } else {
        GitErrorKind::Io
    };
    let message = if kind == GitErrorKind::NotFound {
        format!("找不到文件：{}", path.display())
    } else {
        format!("读写文件失败：{}", path.display())
    };
    GitError::new(kind, message).with_detail(format!("{}: {err}", path.display()))
}

fn path_not_found(path: &Path) -> GitError {
    GitError::new(
        GitErrorKind::NotFound,
        format!("找不到文件：{}", path.display()),
    )
    .with_detail(format!("path not found: {}", path.display()))
}

fn signature_error(err: git2::Error) -> GitError {
    GitError::new(
        GitErrorKind::Other,
        "无法获取提交身份：请先配置 git config user.name 和 git config user.email",
    )
    .with_detail(error_detail(&err))
}

fn remote_git_error(err: git2::Error) -> GitError {
    // 网络与认证类错误统一走可读映射；其它错误照旧。
    git_error(err)
}

fn rebase_git_error(err: git2::Error) -> GitError {
    if matches!(err.code(), ErrorCode::Conflict | ErrorCode::Unmerged) {
        GitError::new(GitErrorKind::Conflict, "变基遇到冲突 · 请先解决冲突再继续")
            .with_detail(error_detail(&err))
    } else {
        git_error(err)
    }
}

fn checkout_git_error(err: git2::Error) -> GitError {
    let mapped = git_error(err);
    match mapped.kind {
        GitErrorKind::Conflict => {
            GitError::new(GitErrorKind::Conflict, "无法更新工作区 · 请先解决冲突")
                .with_detail(mapped.detail)
        }
        _ => GitError::new(
            mapped.kind,
            format!(
                "无法更新工作区（可能存在未提交改动）：{}",
                mapped.user_message
            ),
        )
        .with_detail(mapped.detail),
    }
}

fn conflict_error(index: &git2::Index) -> GitError {
    let count = index
        .conflicts()
        .map(|conflicts| conflicts.filter_map(Result::ok).count())
        .unwrap_or(0)
        .max(1);
    GitError::new(GitErrorKind::Conflict, format!("还有 {count} 个冲突未解决"))
}

/// 进度追踪日志：`GITG_TRACE_PROGRESS=1` 时打印底层进度回调与 Job 发布两侧，
/// 用来判断某条传输路径到底有没有发出进度事件（被 150ms 规则抑制，还是根本没回调）。
pub fn trace_progress_enabled() -> bool {
    std::env::var_os("GITG_TRACE_PROGRESS").is_some()
}

pub fn trace_progress(where_from: &str, op: SyncOp, stage: &str, done: u64, total: Option<u64>) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNT: AtomicU64 = AtomicU64::new(0);
    if !trace_progress_enabled() {
        return;
    }
    let n = COUNT.fetch_add(1, Ordering::SeqCst) + 1;
    if n == 1 || n % 50 == 0 {
        eprintln!(
            "[gitg] {where_from} #{n} op={op:?} stage={stage} done={done} total={}",
            total.map(|t| t.to_string()).unwrap_or_else(|| "-".into())
        );
    }
}

fn emit_progress(
    progress: &mut dyn FnMut(SyncProgress),
    op: SyncOp,
    stage: &str,
    done: u64,
    total: Option<u64>,
) {
    trace_progress("transfer_callback", op, stage, done, total);
    progress(SyncProgress {
        op,
        stage: stage.to_string(),
        done,
        total,
        percent: progress_percent(done, total),
    });
}

type SharedProgress<'a> = Rc<RefCell<&'a mut dyn FnMut(SyncProgress)>>;

fn share_progress<'a>(progress: &'a mut dyn FnMut(SyncProgress)) -> SharedProgress<'a> {
    Rc::new(RefCell::new(progress))
}

fn emit_shared_progress(
    shared: &SharedProgress<'_>,
    op: SyncOp,
    stage: &str,
    done: u64,
    total: Option<u64>,
) {
    if let Ok(mut progress) = shared.try_borrow_mut() {
        emit_progress(&mut **progress, op, stage, done, total);
    }
}

fn credentials_callback(
    config: git2::Config,
) -> impl FnMut(&str, Option<&str>, CredentialType) -> Result<Cred, git2::Error> {
    move |url, username, _allowed| {
        let http = url.starts_with("https://") || url.starts_with("http://");
        if !http
            && let Some(user) = username
            && let Ok(credential) = Cred::ssh_key_from_agent(user)
        {
            return Ok(credential);
        }
        if let Ok(credential) = Cred::credential_helper(&config, url, username) {
            return Ok(credential);
        }
        Cred::default()
    }
}

fn fetch_options<'a>(
    repo: &Repository,
    op: SyncOp,
    shared: SharedProgress<'a>,
) -> Result<FetchOptions<'a>, GitError> {
    let mut config = repo.config().map_err(git_error)?;
    let snapshot = config.snapshot().map_err(git_error)?;
    let mut callbacks = RemoteCallbacks::new();
    callbacks.credentials(credentials_callback(snapshot));
    let shared_transfer = Rc::clone(&shared);
    callbacks.transfer_progress(move |progress| {
        let total = progress.total_objects() as u64;
        emit_shared_progress(
            &shared_transfer,
            op,
            "接收对象",
            progress.received_objects() as u64,
            Some(total),
        );
        true
    });
    let shared_pack = Rc::clone(&shared);
    callbacks.pack_progress(move |stage, current, total| {
        let name = match stage {
            PackBuilderStage::AddingObjects => "计数对象",
            PackBuilderStage::Deltafication => "压缩对象",
        };
        emit_shared_progress(&shared_pack, op, name, current as u64, Some(total as u64));
    });
    let mut options = FetchOptions::new();
    options.remote_callbacks(callbacks);
    Ok(options)
}

fn parse_oid(oid: &str) -> Result<Oid, GitError> {
    Oid::from_str(oid).map_err(|err| {
        GitError::new(GitErrorKind::NotFound, format!("无效的提交 ID：{oid}"))
            .with_detail(format!("invalid commit id '{oid}': {err}"))
    })
}

fn empty_file_diff() -> FileDiff {
    FileDiff {
        old_path: None,
        binary: false,
        truncated: false,
        additions: 0,
        deletions: 0,
        hunks: Vec::new(),
    }
}

fn find_renames(diff: &mut Diff<'_>, for_untracked: bool) -> Result<(), GitError> {
    let mut find = DiffFindOptions::new();
    find.renames(true);
    if for_untracked {
        find.for_untracked(true);
    }
    diff.find_similar(Some(&mut find)).map_err(git_error)?;
    Ok(())
}

fn status_entry_path(entry: &StatusEntry<'_>) -> Option<PathBuf> {
    let status = entry.status();
    if status.contains(Status::INDEX_RENAMED)
        && let Some(path) = entry
            .head_to_index()
            .and_then(|delta| delta.new_file().path().map(Path::to_path_buf))
    {
        return Some(path);
    }
    if status.contains(Status::WT_RENAMED)
        && let Some(path) = entry
            .index_to_workdir()
            .and_then(|delta| delta.new_file().path().map(Path::to_path_buf))
    {
        return Some(path);
    }
    entry
        .path()
        .map(PathBuf::from)
        .or_else(|| {
            entry
                .head_to_index()
                .and_then(|delta| delta_display_path(&delta))
        })
        .or_else(|| {
            entry
                .index_to_workdir()
                .and_then(|delta| delta_display_path(&delta))
        })
}

fn staged_change(status: Status, delta: Option<git2::DiffDelta<'_>>) -> Option<Change> {
    let old_path = delta.and_then(|delta| delta.old_file().path().map(Path::to_path_buf));
    if status.contains(Status::INDEX_NEW) {
        Some(Change {
            kind: EntryKind::New,
            old_path: None,
        })
    } else if status.contains(Status::INDEX_MODIFIED) {
        Some(Change {
            kind: EntryKind::Modified,
            old_path: None,
        })
    } else if status.contains(Status::INDEX_DELETED) {
        Some(Change {
            kind: EntryKind::Deleted,
            old_path: None,
        })
    } else if status.contains(Status::INDEX_RENAMED) {
        Some(Change {
            kind: EntryKind::Renamed,
            old_path,
        })
    } else if status.contains(Status::INDEX_TYPECHANGE) {
        Some(Change {
            kind: EntryKind::Typechange,
            old_path: None,
        })
    } else {
        None
    }
}

fn unstaged_change(status: Status, delta: Option<git2::DiffDelta<'_>>) -> Option<Change> {
    let old_path = delta.and_then(|delta| delta.old_file().path().map(Path::to_path_buf));
    if status.contains(Status::WT_NEW) {
        Some(Change {
            kind: EntryKind::New,
            old_path: None,
        })
    } else if status.contains(Status::WT_MODIFIED) {
        Some(Change {
            kind: EntryKind::Modified,
            old_path: None,
        })
    } else if status.contains(Status::WT_DELETED) {
        Some(Change {
            kind: EntryKind::Deleted,
            old_path: None,
        })
    } else if status.contains(Status::WT_RENAMED) {
        Some(Change {
            kind: EntryKind::Renamed,
            old_path,
        })
    } else if status.contains(Status::WT_TYPECHANGE) {
        Some(Change {
            kind: EntryKind::Typechange,
            old_path: None,
        })
    } else {
        None
    }
}

fn delta_display_path(delta: &git2::DiffDelta<'_>) -> Option<PathBuf> {
    delta
        .new_file()
        .path()
        .or_else(|| delta.old_file().path())
        .map(Path::to_path_buf)
}

/// 统计时统一使用的新路径：重命名取新路径，删除取旧路径。
fn delta_stat_path(delta: &git2::DiffDelta<'_>) -> Option<PathBuf> {
    if delta.status() == Delta::Deleted {
        delta
            .old_file()
            .path()
            .or_else(|| delta.new_file().path())
            .map(Path::to_path_buf)
    } else {
        delta_display_path(delta)
    }
}

/// 未跟踪文件按行数计 additions（全量计数，不设上限）；二进制文件计 0/0。
fn untracked_file_counts(path: &Path) -> (u32, u32) {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(_) => return (0, 0),
    };
    if has_nul_in_prefix(&bytes) {
        return (0, 0);
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines = u32::try_from(text.lines().count()).unwrap_or(u32::MAX);
    (lines, 0)
}

/// 累积单个 diff 的逐文件增删行数，冲突条目与二进制文件按 0/0 处理或不返回。
fn collect_diff_stats(
    diff: &Diff<'_>,
    area: DiffArea,
    conflict_paths: &[PathBuf],
    workdir: &Path,
    out: &mut Vec<FileStat>,
) -> Result<(), GitError> {
    let mut counts: HashMap<PathBuf, (u32, u32)> = HashMap::new();
    let mut untracked: HashMap<PathBuf, (u32, u32)> = HashMap::new();

    // 先为每个 delta 建条目，确保重命名无内容改动或二进制文件也以 0/0 出现。
    for delta in diff.deltas() {
        if delta.status() == Delta::Conflicted {
            continue;
        }
        let Some(path) = delta_stat_path(&delta) else {
            continue;
        };
        if conflict_paths.contains(&path) {
            continue;
        }
        if delta.status() == Delta::Untracked {
            untracked.insert(path.clone(), untracked_file_counts(&workdir.join(&path)));
        }
        counts.entry(path).or_insert((0, 0));
    }

    diff.print(DiffFormat::Patch, |delta, _hunk, line| {
        if delta.status() == Delta::Conflicted || delta.flags().contains(DiffFlags::BINARY) {
            return true;
        }
        let Some(path) = delta_stat_path(&delta) else {
            return true;
        };
        if conflict_paths.contains(&path) || delta.status() == Delta::Untracked {
            return true;
        }
        match line.origin_value() {
            DiffLineType::Addition => {
                let entry = counts.entry(path).or_insert((0, 0));
                entry.0 = entry.0.saturating_add(1);
            }
            DiffLineType::Deletion => {
                let entry = counts.entry(path).or_insert((0, 0));
                entry.1 = entry.1.saturating_add(1);
            }
            _ => {}
        }
        true
    })
    .map_err(git_error)?;

    for delta in diff.deltas() {
        if delta.status() == Delta::Conflicted {
            continue;
        }
        let Some(path) = delta_stat_path(&delta) else {
            continue;
        };
        if conflict_paths.contains(&path) {
            continue;
        }
        let (additions, deletions) = if delta.status() == Delta::Untracked {
            untracked.get(&path).copied().unwrap_or((0, 0))
        } else if delta.flags().contains(DiffFlags::BINARY) {
            (0, 0)
        } else {
            counts.get(&path).copied().unwrap_or((0, 0))
        };
        out.push(FileStat {
            path,
            area,
            additions,
            deletions,
        });
    }
    Ok(())
}

fn collect_file_diff(
    diff: &Diff<'_>,
    rel: &Path,
    workdir_nul: bool,
) -> Result<Option<FileDiff>, GitError> {
    let mut found = false;
    let mut target_old_path: Option<PathBuf> = None;
    let mut target_binary = false;

    for delta in diff.deltas() {
        let new_path = delta.new_file().path().map(Path::to_path_buf);
        let old_path = delta.old_file().path().map(Path::to_path_buf);
        let matches = new_path.as_deref() == Some(rel) || old_path.as_deref() == Some(rel);
        if matches {
            found = true;
            if matches!(delta.status(), Delta::Renamed | Delta::Copied) {
                target_old_path = old_path;
            }
            target_binary = delta.flags().contains(DiffFlags::BINARY);
            break;
        }
    }

    if !found {
        return Ok(None);
    }

    if target_binary || workdir_nul {
        return Ok(Some(FileDiff {
            old_path: target_old_path,
            binary: true,
            truncated: false,
            additions: 0,
            deletions: 0,
            hunks: Vec::new(),
        }));
    }

    let mut hunks: Vec<Hunk> = Vec::new();
    let mut additions: u32 = 0;
    let mut deletions: u32 = 0;
    let mut truncated = false;
    let mut stored: usize = 0;
    let mut current_hunk: Option<usize> = None;

    diff.print(DiffFormat::Patch, |delta, hunk, line| {
        let matches = delta.new_file().path() == Some(rel) || delta.old_file().path() == Some(rel);
        if !matches {
            return true;
        }

        match line.origin_value() {
            DiffLineType::HunkHeader => {
                if stored < MAX_DIFF_LINES {
                    if let Some(hunk) = hunk {
                        hunks.push(Hunk {
                            old_start: hunk.old_start(),
                            old_lines: hunk.old_lines(),
                            new_start: hunk.new_start(),
                            new_lines: hunk.new_lines(),
                            header: clean_line(hunk.header()),
                            lines: Vec::new(),
                        });
                        current_hunk = Some(hunks.len().saturating_sub(1));
                    }
                } else {
                    truncated = true;
                    current_hunk = None;
                }
            }
            DiffLineType::Context | DiffLineType::Addition | DiffLineType::Deletion => {
                let kind = match line.origin_value() {
                    DiffLineType::Addition => {
                        additions = additions.saturating_add(1);
                        DiffLineKind::Add
                    }
                    DiffLineType::Deletion => {
                        deletions = deletions.saturating_add(1);
                        DiffLineKind::Del
                    }
                    _ => DiffLineKind::Context,
                };

                if stored < MAX_DIFF_LINES {
                    if let Some(index) = current_hunk
                        && let Some(target) = hunks.get_mut(index)
                    {
                        target.lines.push(DiffLine {
                            kind,
                            old_lineno: line.old_lineno(),
                            new_lineno: line.new_lineno(),
                            content: clean_line(line.content()),
                        });
                        stored += 1;
                    }
                } else {
                    truncated = true;
                }
            }
            _ => {}
        }
        true
    })
    .map_err(git_error)?;

    Ok(Some(FileDiff {
        old_path: target_old_path,
        binary: false,
        truncated,
        additions,
        deletions,
        hunks,
    }))
}

fn untracked_diff(path: &Path) -> Result<FileDiff, GitError> {
    let bytes = fs::read(path).map_err(|err| io_error(path, err))?;
    if has_nul_in_prefix(&bytes) {
        return Ok(FileDiff {
            old_path: None,
            binary: true,
            truncated: false,
            additions: 0,
            deletions: 0,
            hunks: Vec::new(),
        });
    }

    let text = String::from_utf8_lossy(&bytes);
    let all_lines: Vec<&str> = text.lines().collect();
    let total = all_lines.len();
    let additions = u32::try_from(total).unwrap_or(u32::MAX);
    let truncated = total > MAX_DIFF_LINES;
    let kept = total.min(MAX_DIFF_LINES);

    let lines: Vec<DiffLine> = all_lines
        .iter()
        .take(kept)
        .enumerate()
        .map(|(index, content)| DiffLine {
            kind: DiffLineKind::Add,
            old_lineno: None,
            new_lineno: Some(u32::try_from(index + 1).unwrap_or(u32::MAX)),
            content: (*content).to_string(),
        })
        .collect();

    let hunks = if total == 0 {
        Vec::new()
    } else {
        vec![Hunk {
            old_start: 0,
            old_lines: 0,
            new_start: 1,
            new_lines: additions,
            header: format!("@@ -0,0 +1,{additions} @@"),
            lines,
        }]
    };

    Ok(FileDiff {
        old_path: None,
        binary: false,
        truncated,
        additions,
        deletions: 0,
        hunks,
    })
}

fn clean_line(bytes: &[u8]) -> String {
    let mut text = String::from_utf8_lossy(bytes).into_owned();
    if text.ends_with('\n') {
        text.pop();
        if text.ends_with('\r') {
            text.pop();
        }
    }
    text
}

fn has_nul_in_prefix(bytes: &[u8]) -> bool {
    bytes.iter().take(BINARY_SNIFF_BYTES).any(|&byte| byte == 0)
}

fn file_has_nul(path: &Path) -> bool {
    let mut file = match fs::File::open(path) {
        Ok(file) => file,
        Err(_) => return false,
    };
    let mut buf = [0u8; BINARY_SNIFF_BYTES];
    let mut filled = 0usize;
    while filled < buf.len() {
        match file.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(count) => filled += count,
            Err(_) => break,
        }
    }
    buf[..filled].contains(&0)
}

fn read_trimmed(path: PathBuf) -> Option<String> {
    let content = fs::read_to_string(path).ok()?;
    let trimmed = content.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn short_hash(hash: &str) -> String {
    hash.chars().take(7).collect()
}

fn merge_source(git_dir: &Path) -> String {
    op_source(git_dir, "MERGE_HEAD")
}

fn op_source(git_dir: &Path, head_file: &str) -> String {
    if let Some(message) = read_trimmed(git_dir.join("MERGE_MSG"))
        && let Some(name) = quoted_name(&message)
    {
        if name.len() >= 40 && name.chars().all(|character| character.is_ascii_hexdigit()) {
            return short_hash(&name);
        }
        return name;
    }
    if let Some(head) = read_trimmed(git_dir.join(head_file))
        && let Some(first) = head.lines().next()
    {
        let first = first.trim();
        if !first.is_empty() {
            return short_hash(first);
        }
    }
    head_file.to_string()
}

fn count_reachable_commits(repo: &Repository, head_oid: Oid) -> Result<u32, GitError> {
    let mut walk = repo.revwalk().map_err(git_error)?;
    walk.set_sorting(Sort::TOPOLOGICAL | Sort::TIME)
        .map_err(git_error)?;
    walk.push(head_oid).map_err(git_error)?;
    let mut count: u32 = 0;
    for oid in walk {
        oid.map_err(git_error)?;
        count = count.saturating_add(1);
    }
    Ok(count)
}

fn quoted_name(message: &str) -> Option<String> {
    let line = message.lines().next()?;
    let start = line.find(['\'', '"'])?;
    let quote = line[start..].chars().next()?;
    let rest = &line[start + quote.len_utf8()..];
    let end = rest.find(quote)?;
    let name = &rest[..end];
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

#[cfg(test)]
mod tests;
