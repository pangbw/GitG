//! 基于 `git2` 的 [`GitEngine`] 实现。
//!
//! 已实现只读路径以及本地暂存与提交操作；网络、
//! 合并/变基与分支检出操作仍会返回
//! [`GitErrorKind::Unsupported`]，留待后续任务补齐。

use std::collections::HashMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use git2::{
    BranchType, Delta, Diff, DiffFindOptions, DiffFlags, DiffFormat, DiffLineType, DiffOptions,
    ErrorClass, ErrorCode, IndexAddOption, Oid, Repository, Sort, Status, StatusEntry,
    StatusOptions, Tree,
};

use super::engine::{GitEngine, GitError, GitErrorKind};
use super::types::{
    BranchInfo, Capabilities, Change, CommitDetail, CommitFile, DiffArea, DiffLine, DiffLineKind,
    EdgeKind, EntryKind, FileDiff, FileStatus, GraphEdge, GraphRow, HeadState, Hunk, PullStrategy,
    PushOptions, PushOutcome, RefBadge, RefKind, RepoOpState, Snapshot, SyncProgress, WorktreeInfo,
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
                Err(err)
                    if matches!(err.code(), ErrorCode::UnbornBranch | ErrorCode::NotFound) =>
                {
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

    fn current_branch_name(&self) -> Option<String> {
        let head = self.repo.head().ok()?;
        if self.repo.head_detached().unwrap_or(false) || !head.is_branch() {
            return None;
        }
        head.shorthand().map(str::to_string)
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
            if commondir.file_name().and_then(|name| name.to_str()) == Some(".git") {
                if let Some(parent) = commondir.parent() {
                    if !parent.as_os_str().is_empty() {
                        return parent.to_path_buf();
                    }
                }
            }
            return workdir.to_path_buf();
        }
        self.workdir.clone()
    }

    fn ahead_behind_for(&self, branch: &str, local_oid: Oid) -> Option<(Option<usize>, Option<usize>)> {
        let local = self.repo.find_branch(branch, BranchType::Local).ok()?;
        let upstream = local.upstream().ok()?;
        let upstream_oid = upstream.get().target()?;
        let (ahead, behind) = self
            .repo
            .graph_ahead_behind(local_oid, upstream_oid)
            .ok()?;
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
        let (ahead, behind) = self
            .ahead_behind_for(&branch, oid)
            .unwrap_or((None, None));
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
}

impl GitEngine for Git2Engine {
    fn open(path: &Path) -> Result<Self, GitError> {
        let repo = Repository::open(path).map_err(|err| GitError {
            kind: GitErrorKind::NotARepo,
            user_message: format!("not a Git repository: {} ({})", path.display(), err.message()),
        })?;
        let workdir = repo
            .workdir()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| repo.path().to_path_buf());
        Ok(Self { repo, workdir })
    }

    fn snapshot(&mut self) -> Result<Snapshot, GitError> {
        let head = self.head_state()?;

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

            if status.contains(Status::CONFLICTED) {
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

        Ok(Snapshot { head, entries })
    }

    fn diff(&mut self, path: &Path, area: DiffArea) -> Result<FileDiff, GitError> {
        let rel = self.relative_path(path);
        match area {
            DiffArea::Staged => self.diff_staged(&rel),
            DiffArea::Unstaged => self.diff_unstaged(&rel),
            DiffArea::Conflict => self.diff_conflict(&rel),
        }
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
        if let Some(entry) = snapshot.entries.iter().find(|entry| entry.path == relative) {
            if let Some(change) = &entry.staged {
                if change.kind == EntryKind::Renamed {
                    if let Some(old_path) = &change.old_path {
                        paths.insert(0, old_path.clone());
                    }
                }
            }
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
            });
        }

        let mut index = self.repo.index().map_err(git_error)?;
        if index.has_conflicts() {
            return Err(GitError {
                kind: GitErrorKind::Conflict,
                user_message: "还有冲突未解决，不能提交".to_string(),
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
            });
        }

        let signature = self.repo.signature().map_err(|err| GitError {
            kind: GitErrorKind::Other,
            user_message: format!(
                "无法获取提交身份：请先配置 git config user.name 和 git config user.email（{}）",
                err.message()
            ),
        })?;

        let tree = self.repo.find_tree(index_tree_oid).map_err(git_error)?;
        let head_commit = match self.repo.head() {
            Ok(head) => Some(head.peel_to_commit().map_err(git_error)?),
            Err(err) if matches!(err.code(), ErrorCode::UnbornBranch | ErrorCode::NotFound) => {
                None
            }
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

    fn graph(&mut self, limit: usize) -> Result<Vec<GraphRow>, GitError> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let head = match self.repo.head() {
            Ok(head) => head,
            Err(err) if matches!(err.code(), ErrorCode::UnbornBranch | ErrorCode::NotFound) => {
                return Ok(Vec::new());
            }
            Err(err) => return Err(git_error(err)),
        };
        let head_oid = match head.target() {
            Some(oid) => oid,
            None => head.peel_to_commit().map_err(git_error)?.id(),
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

        let mut lanes: Vec<Option<Oid>> = Vec::new();
        let mut rows = Vec::new();
        for oid in walk.take(limit) {
            let oid = oid.map_err(git_error)?;
            let commit = self.repo.find_commit(oid).map_err(git_error)?;
            let parent_oids: Vec<Oid> = commit.parent_ids().collect();
            let parents: Vec<String> = parent_oids.iter().map(|parent| parent.to_string()).collect();
            let subject = commit.summary().unwrap_or("").to_string();
            let author = commit.author().name().unwrap_or("").to_string();
            let refs = badges.remove(&oid).unwrap_or_default();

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
            for (index, parent) in parent_oids.iter().copied().enumerate() {
                if index == 0 {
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
                } else if let Some(target) =
                    lanes.iter().position(|slot| *slot == Some(parent))
                {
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
        Ok(rows)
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
            parents: commit.parent_ids().map(|parent| parent.to_string()).collect(),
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
                upstream_branch.as_ref().and_then(|branch| branch.get().target()),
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
        if let Some(name) = unborn_branch {
            if !name.is_empty()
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
                Some(repo) => {
                    describe_worktree_repo(&repo, display_name, path, is_current, false)
                }
                None => empty_worktree_info(display_name, path, is_current, false),
            };
            result.push(info);
        }

        Ok(result)
    }

    fn op_state(&mut self) -> Result<RepoOpState, GitError> {
        let git_dir = self.repo.path();

        if git_dir.join("MERGE_HEAD").is_file() {
            return Ok(RepoOpState::Merging {
                source: merge_source(git_dir),
                target: self.current_target_label(),
            });
        }

        for dir_name in ["rebase-merge", "rebase-apply"] {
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
                return Ok(RepoOpState::Rebasing { source, target });
            }
        }

        Ok(RepoOpState::None)
    }

    fn checkout_branch(&mut self, _branch: &str) -> Result<(), GitError> {
        Err(unsupported("checkout_branch"))
    }

    fn fetch(
        &mut self,
        _remote: Option<&str>,
        _progress: &mut dyn FnMut(SyncProgress),
    ) -> Result<(), GitError> {
        Err(unsupported("fetch"))
    }

    fn pull(
        &mut self,
        _strategy: PullStrategy,
        _progress: &mut dyn FnMut(SyncProgress),
    ) -> Result<(), GitError> {
        Err(unsupported("pull"))
    }

    fn push(
        &mut self,
        _opts: PushOptions,
        _progress: &mut dyn FnMut(SyncProgress),
    ) -> Result<PushOutcome, GitError> {
        Err(unsupported("push"))
    }

    fn merge(&mut self, _branch: &str) -> Result<(), GitError> {
        Err(unsupported("merge"))
    }

    fn rebase(&mut self, _onto: &str) -> Result<(), GitError> {
        Err(unsupported("rebase"))
    }

    fn continue_op(&mut self) -> Result<(), GitError> {
        Err(unsupported("continue_op"))
    }

    fn abort_op(&mut self) -> Result<(), GitError> {
        Err(unsupported("abort_op"))
    }

    fn capabilities(&mut self) -> Capabilities {
        let git_cli_version = Command::new("git")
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
                        let upstream_name = upstream_branch
                            .name()
                            .ok()
                            .flatten()
                            .map(str::to_string);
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
            let branch = repo
                .find_reference("HEAD")
                .ok()
                .and_then(|head| {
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
    let current = if badge.kind == RefKind::LocalBranch
        && current_branch == Some(badge.name.as_str())
    {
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
    let body = rest
        .trim_start_matches(|character| character == '\r' || character == '\n')
        .to_string();
    (subject, body)
}

fn git_error(err: git2::Error) -> GitError {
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
    GitError {
        kind,
        user_message: err.message().to_string(),
    }
}

fn path_git_error(path: &Path, err: git2::Error) -> GitError {
    let mapped = git_error(err);
    match mapped.kind {
        GitErrorKind::NotFound | GitErrorKind::Io => mapped,
        _ => GitError {
            kind: GitErrorKind::Io,
            user_message: format!("{}: {}", path.display(), mapped.user_message),
        },
    }
}

fn io_error(path: &Path, err: std::io::Error) -> GitError {
    let kind = if err.kind() == std::io::ErrorKind::NotFound {
        GitErrorKind::NotFound
    } else {
        GitErrorKind::Io
    };
    GitError {
        kind,
        user_message: format!("{}: {err}", path.display()),
    }
}

fn path_not_found(path: &Path) -> GitError {
    GitError {
        kind: GitErrorKind::NotFound,
        user_message: format!("path not found: {}", path.display()),
    }
}

fn unsupported(operation: &str) -> GitError {
    GitError {
        kind: GitErrorKind::Unsupported,
        user_message: format!("{operation} is not supported yet"),
    }
}

fn parse_oid(oid: &str) -> Result<Oid, GitError> {
    Oid::from_str(oid).map_err(|err| GitError {
        kind: GitErrorKind::NotFound,
        user_message: format!("invalid commit id '{oid}': {err}"),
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
    if status.contains(Status::INDEX_RENAMED) {
        if let Some(path) = entry
            .head_to_index()
            .and_then(|delta| delta.new_file().path().map(Path::to_path_buf))
        {
            return Some(path);
        }
    }
    if status.contains(Status::WT_RENAMED) {
        if let Some(path) = entry
            .index_to_workdir()
            .and_then(|delta| delta.new_file().path().map(Path::to_path_buf))
        {
            return Some(path);
        }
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
        let matches =
            delta.new_file().path() == Some(rel) || delta.old_file().path() == Some(rel);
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
                    if let Some(index) = current_hunk {
                        if let Some(target) = hunks.get_mut(index) {
                            target.lines.push(DiffLine {
                                kind,
                                old_lineno: line.old_lineno(),
                                new_lineno: line.new_lineno(),
                                content: clean_line(line.content()),
                            });
                            stored += 1;
                        }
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
    bytes
        .iter()
        .take(BINARY_SNIFF_BYTES)
        .any(|&byte| byte == 0)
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
    if let Some(message) = read_trimmed(git_dir.join("MERGE_MSG")) {
        if let Some(name) = quoted_name(&message) {
            if name.len() >= 40 && name.chars().all(|character| character.is_ascii_hexdigit()) {
                return short_hash(&name);
            }
            return name;
        }
    }
    if let Some(head) = read_trimmed(git_dir.join("MERGE_HEAD")) {
        if let Some(first) = head.lines().next() {
            let first = first.trim();
            if !first.is_empty() {
                return short_hash(first);
            }
        }
    }
    "MERGE_HEAD".to_string()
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
    use crate::git::worker::{spawn_repo_worker, OpKind, OpOutcome, RepoEvent};
    use git2::{IndexAddOption, MergeOptions, Signature};
    use tempfile::TempDir;
    use std::time::{Duration, Instant};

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
        assert!(staged
            .hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .any(|line| line.kind == DiffLineKind::Add && line.content == "line2 changed"));
        assert!(unstaged
            .hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .any(|line| line.kind == DiffLineKind::Add
                && line.content == "line2 staged then modified"));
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
        let content: String = (1..=20_050).map(|index| format!("line {index}\n")).collect();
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
        let default_branch = repo
            .head()
            .unwrap()
            .shorthand()
            .unwrap()
            .to_string();

        repo.branch("feature", &repo.find_commit(base).unwrap(), false)
            .unwrap();
        repo.reference("refs/remotes/origin/main", base, true, "test")
            .unwrap();
        {
            let mut config = repo.config().unwrap();
            config.set_str("remote.origin.url", "file:///nonexistent").unwrap();
            config
                .set_str("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*")
                .unwrap();
            config.set_str("branch.feature.remote", "origin").unwrap();
            config.set_str("branch.feature.merge", "refs/heads/main").unwrap();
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
        assert!(branches
            .iter()
            .any(|branch| branch.is_remote && branch.name == "origin/main"));
        assert!(branches
            .iter()
            .any(|branch| !branch.is_remote && branch.name == default_branch));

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

        repo.set_head(&format!("refs/heads/{main_branch}"))
            .unwrap();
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
                        || source.chars().all(|character| character.is_ascii_hexdigit())
                );
            }
            other => panic!("expected merging state, got {other:?}"),
        }

        let diff = engine
            .diff(Path::new("conflict.txt"), DiffArea::Conflict)
            .unwrap();
        assert!(!diff.binary);
        let lines: Vec<&DiffLine> = diff
            .hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .collect();
        assert!(lines
            .iter()
            .any(|line| line.kind == DiffLineKind::Del && line.content == "ours"));
        assert!(lines
            .iter()
            .any(|line| line.kind == DiffLineKind::Add && line.content == "theirs"));
        assert!(lines
            .iter()
            .any(|line| line.kind == DiffLineKind::Context && line.content.starts_with("<<<<<<<")));
        assert!(lines
            .iter()
            .any(|line| line.kind == DiffLineKind::Context && line.content.starts_with("=======")));
        assert!(lines
            .iter()
            .any(|line| line.kind == DiffLineKind::Context && line.content.starts_with(">>>>>>>")));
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
        let rows = engine.graph(10).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].hash, second.to_string());
        assert_eq!(rows[0].subject, "second commit");
        assert_eq!(rows[0].author, "Test");
        assert_eq!(rows[0].parents, vec![first.to_string()]);
        assert!(rows[0]
            .refs
            .iter()
            .any(|badge| badge.kind == RefKind::Head && badge.name == "HEAD"));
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
        assert!(first_row
            .refs
            .iter()
            .any(|badge| badge.kind == RefKind::LocalBranch && badge.name == "feature"));
        assert!(first_row
            .refs
            .iter()
            .any(|badge| badge.kind == RefKind::Tag && badge.name == "#v0.1"));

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
        assert!(diff
            .hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .any(|line| line.kind == DiffLineKind::Add && line.content == "two"));

        let worktrees = engine.worktrees().unwrap();
        assert!(worktrees
            .iter()
            .any(|worktree| worktree.is_main && worktree.is_current));
        assert_eq!(engine.op_state().unwrap(), RepoOpState::None);

        let capabilities = engine.capabilities();
        assert!(!capabilities.hooks_supported);
        if let Some(version) = &capabilities.git_cli_version {
            assert!(version
                .chars()
                .next()
                .is_some_and(|character| character.is_ascii_digit()));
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
        assert!(snapshot
            .entries
            .iter()
            .all(|entry| entry.staged.is_none()));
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
            assert!(entry.unstaged.is_none(), "expected clean workdir: {entry:?}");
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
            assert!(entry.staged.is_none(), "expected no staged entry: {entry:?}");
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

        let rows = engine.graph(10).unwrap();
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

        repo.set_head(&format!("refs/heads/{main_branch}"))
            .unwrap();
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

        let rows = engine.graph(10).unwrap();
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
        let rows = engine.graph(10).unwrap();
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
        let rows = engine.graph(2).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].hash, third.to_string());
        assert_eq!(rows[1].hash, second.to_string());
        assert_ne!(rows[0].hash, first.to_string());
    }

    #[test]
    fn graph_unborn_is_empty() {
        let (dir, _repo) = init_repo();
        let mut engine = Git2Engine::open(dir.path()).unwrap();
        assert!(engine.graph(10).unwrap().is_empty());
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

        repo.set_head(&format!("refs/heads/{main_branch}"))
            .unwrap();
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
        let rows = engine.graph(10).unwrap();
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
        let rows = engine.graph(10).unwrap();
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
        assert!(head_row
            .refs
            .iter()
            .any(|badge| badge.kind == RefKind::Remote && badge.name == "origin/main"));
        assert!(head_row
            .refs
            .iter()
            .any(|badge| badge.kind == RefKind::Tag && badge.name == "#v0.1"));
        assert!(head_row
            .refs
            .iter()
            .any(|badge| badge.kind == RefKind::Tag && badge.name == "#v0.2"));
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
        assert!(first_row
            .refs
            .iter()
            .any(|badge| badge.kind == RefKind::LocalBranch && badge.name == "feature"));
        assert!(first_row
            .refs
            .iter()
            .any(|badge| badge.kind == RefKind::Tag && badge.name == "#v0.0"));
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
            root_detail.files.iter().map(|file| file.additions).sum::<u32>()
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
        assert!(root_lines
            .iter()
            .all(|line| line.kind == DiffLineKind::Add));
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
        assert!(lines
            .iter()
            .any(|line| line.kind == DiffLineKind::Add && line.content == "TWO"));
        assert!(lines
            .iter()
            .any(|line| line.kind == DiffLineKind::Del && line.content == "two"));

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
            config.set_str("remote.origin.url", "file:///nonexistent").unwrap();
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
        match engine.op_state().unwrap() {
            RepoOpState::Rebasing { source, target } => {
                assert_eq!(source, "1234567");
                assert_eq!(target, "feature");
            }
            other => panic!("expected rebasing state, got {other:?}"),
        }
        fs::remove_dir_all(&rebase_dir).unwrap();
        assert_eq!(engine.op_state().unwrap(), RepoOpState::None);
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
        let meta = loop {
            match rx.recv_timeout(Duration::from_secs(2)).expect("meta event") {
                RepoEvent::Meta { r#gen, result } => {
                    assert_eq!(r#gen, generation);
                    break result.expect("meta result");
                }
                other => panic!("unexpected event before meta: {other:?}"),
            }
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
}
