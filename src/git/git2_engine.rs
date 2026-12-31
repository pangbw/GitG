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
    RepoOpState, Snapshot, SyncOp, SyncProgress, WorktreeInfo,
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
            } else if raw.starts_with("=======") && section == ConflictSection::Ours {
                section = ConflictSection::Theirs;
                DiffLineKind::Context
            } else if raw.starts_with(">>>>>>>") && section == ConflictSection::Theirs {
                section = ConflictSection::Normal;
                DiffLineKind::Context
            } else {
                match section {
                    ConflictSection::Normal => DiffLineKind::Context,
                    ConflictSection::Ours => DiffLineKind::Del,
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
            let rebase = self.repo.open_rebase(None).map_err(rebase_git_error)?;
            return self.drive_rebase(rebase, true);
        }

        Err(GitError {
            kind: GitErrorKind::NotFound,
            user_message: "没有进行中的操作".to_string(),
            detail: String::new(),
        })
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
                Err(_) => {
                    let _ = self.repo.cleanup_state();
                    let _ = fs::remove_dir_all(git_dir.join("rebase-merge"));
                    let _ = fs::remove_dir_all(git_dir.join("rebase-apply"));
                }
            }
            return Ok(());
        }

        Err(GitError {
            kind: GitErrorKind::NotFound,
            user_message: "没有进行中的操作".to_string(),
            detail: String::new(),
        })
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
            let lease_ok = matches!(
                (remote_tip, tracking_oid),
                (Some(remote_oid), Some(tracked_oid)) if remote_oid == tracked_oid
            );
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

    fn checkout_branch_impl(&self, branch: &str) -> Result<(), GitError> {
        if self.repo.state() != RepositoryState::Clean {
            return Err(GitError {
                kind: GitErrorKind::Conflict,
                user_message: "仓库有进行中的合并或变基操作，无法切换分支".to_string(),
                detail: String::new(),
            });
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
        let repo = Repository::open(path).map_err(|err| {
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
            result.push(BranchInfo {
                name,
                is_current,
                is_remote: false,
                upstream,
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
        self.fetch_remote(None, SyncOp::Pull, progress)?;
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

/// 把 libgit2 / OpenSSL 的网络与认证错误翻译成可读的中文提示；非网络类错误返回 None。
/// 把 libgit2 / OpenSSL 的原始错误翻译成映射表里的可读中文提示；不在映射范围内返回 None。
fn readable_remote_error(err: &git2::Error) -> Option<GitError> {
    let msg = err.message();
    let lower = msg.to_ascii_lowercase();
    let detail = error_detail(err);
    // 仓库/引用锁：任何类别都可能出现，优先于网络判断。
    if lower.contains("index.lock")
        || lower.contains("cannot lock ref")
        || lower.contains("failed to lock")
        || (lower.contains("unable to create") && lower.contains(".lock"))
    {
        return Some(
            GitError::new(GitErrorKind::Locked, "仓库正被其他工具占用，请稍后重试")
                .with_detail(detail),
        );
    }
    // 非快进被拒：libgit2 在 push 回调里以 Reference 类别的英文文本报告。
    if err.code() == ErrorCode::NotFastForward
        || lower.contains("not fast-forward")
        || lower.contains("non-fast-forward")
        || lower.contains("failed to push some refs")
    {
        return Some(
            GitError::new(
                GitErrorKind::NonFastForward,
                "远端有新的提交，请先拉取再推送",
            )
            .with_detail(detail),
        );
    }
    let is_remote = matches!(
        err.class(),
        ErrorClass::Net
            | ErrorClass::Ssl
            | ErrorClass::Http
            | ErrorClass::Ssh
            | ErrorClass::Callback
    ) || err.code() == ErrorCode::Auth;
    if !is_remote {
        return None;
    }
    let (kind, message) = if lower.contains("404") {
        (GitErrorKind::NotFound, "远程仓库不存在或无权访问")
    } else if lower.contains("401")
        || lower.contains("403")
        || lower.contains("authentication")
        || lower.contains("unauthorized")
        || err.code() == ErrorCode::Auth
    {
        (
            GitErrorKind::Auth,
            "认证失败 · 请检查令牌、凭据助手或 SSH 密钥",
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
    Some(GitError::new(kind, message).with_detail(detail))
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
    let kind = match err.code() {
        ErrorCode::NotFound => GitErrorKind::NotFound,
        ErrorCode::Auth => GitErrorKind::Auth,
        ErrorCode::Conflict | ErrorCode::MergeConflict | ErrorCode::Unmerged => {
            GitErrorKind::Conflict
        }
        ErrorCode::NotFastForward => GitErrorKind::NonFastForward,
        ErrorCode::BareRepo => GitErrorKind::NotARepo,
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
        GitErrorKind::NotFound | GitErrorKind::Io => mapped,
        _ => GitError::new(
            GitErrorKind::Io,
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

fn progress_percent(done: u64, total: Option<u64>) -> Option<u8> {
    total
        .filter(|total| *total > 0)
        .map(|total| ((done.saturating_mul(100)) / total).min(255) as u8)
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
mod tests {
    use super::*;
    use crate::git::worker::{OpKind, OpOutcome, RepoEvent, spawn_repo_worker};
    use git2::{IndexAddOption, MergeOptions, Signature};
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    fn init_repo() -> (TempDir, Repository) {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        {
            let mut config = repo.config().unwrap();
            config.set_str("user.name", "Test").unwrap();
            config.set_str("user.email", "test@example.com").unwrap();
        }
        (dir, repo)
    }

    fn write_file(root: &Path, rel: &str, content: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    fn commit_all(repo: &Repository, message: &str) -> Oid {
        let mut index = repo.index().unwrap();
        index
            .add_all(["*"].iter(), IndexAddOption::DEFAULT, None)
            .unwrap();
        index.write().unwrap();
        let tree_id = index.write_tree().unwrap();
        let tree = repo.find_tree(tree_id).unwrap();
        let signature = Signature::now("Test", "test@example.com").unwrap();
        let parents: Vec<git2::Commit<'_>> = repo
            .head()
            .ok()
            .and_then(|head| head.peel_to_commit().ok())
            .into_iter()
            .collect();
        let parent_refs: Vec<&git2::Commit<'_>> = parents.iter().collect();
        repo.commit(
            Some("HEAD"),
            &signature,
            &signature,
            message,
            &tree,
            &parent_refs,
        )
        .unwrap()
    }

    fn find_entry<'a>(snapshot: &'a Snapshot, path: &str) -> &'a FileStatus {
        snapshot
            .entries
            .iter()
            .find(|entry| entry.path == PathBuf::from(path))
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
                GitErrorKind::Auth,
                "认证失败",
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
            .find(|file| file.path == PathBuf::from("old.txt"))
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
            .find(|file| file.path == PathBuf::from("new.txt"))
            .unwrap();
        assert_eq!(renamed.kind, EntryKind::Renamed);
        assert_eq!(renamed.old_path, Some(PathBuf::from("old.txt")));
        assert_eq!(renamed.additions, 0);
        assert_eq!(renamed.deletions, 0);

        let added = detail
            .files
            .iter()
            .find(|file| file.path == PathBuf::from("added.txt"))
            .unwrap();
        assert_eq!(added.kind, EntryKind::New);
        assert_eq!(added.additions, 3);

        let deleted = detail
            .files
            .iter()
            .find(|file| file.path == PathBuf::from("remove_me.txt"))
            .unwrap();
        assert_eq!(deleted.kind, EntryKind::Deleted);
        assert_eq!(deleted.deletions, 1);

        let binary = detail
            .files
            .iter()
            .find(|file| file.path == PathBuf::from("binary.bin"))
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
                .find(|stat| stat.path == PathBuf::from(path) && stat.area == area)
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
                .all(|stat| stat.path != PathBuf::from("conflict.txt"))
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
            fs::read_to_string(fixture.b_dir.join("update.txt")).unwrap(),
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
            fs::read_to_string(fixture.b_dir.join("a.txt")).unwrap(),
            "a\n"
        );
        assert_eq!(
            fs::read_to_string(fixture.b_dir.join("b.txt")).unwrap(),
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
                .any(|entry| entry.path == PathBuf::from("conflict.txt") && entry.conflict)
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
            fs::read_to_string(fixture.b_dir.join("conflict.txt")).unwrap(),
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
            fs::read_to_string(fixture.b_dir.join("base.txt")).unwrap(),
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
            fs::read_to_string(fixture.b_dir.join("a.txt")).unwrap(),
            "a\n"
        );
        assert_eq!(
            fs::read_to_string(fixture.b_dir.join("b.txt")).unwrap(),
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
            fs::read_to_string(fixture.b_dir.join("base.txt")).unwrap(),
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
            fs::read_to_string(fixture.b_dir.join("base.txt")).unwrap(),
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
            fs::read_to_string(dir.path().join("shared.txt")).unwrap(),
            "base\n"
        );
        assert!(!dir.path().join("b.txt").exists());
        engine.checkout_branch("b").unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("shared.txt")).unwrap(),
            "b\n"
        );
        assert_eq!(
            fs::read_to_string(dir.path().join("b.txt")).unwrap(),
            "b only\n"
        );
        engine.checkout_branch(&main_branch).unwrap();
        assert_eq!(
            fs::read_to_string(dir.path().join("shared.txt")).unwrap(),
            "base\n"
        );
        assert!(!dir.path().join("b.txt").exists());
        write_file(dir.path(), "shared.txt", "dirty\n");
        let err = engine.checkout_branch("b").unwrap_err();
        assert!(!err.user_message.is_empty());
        assert_eq!(
            fs::read_to_string(dir.path().join("shared.txt")).unwrap(),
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
}
