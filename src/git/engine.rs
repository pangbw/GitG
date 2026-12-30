//! Git 引擎契约。
//!
//! 引擎由单个 worker 独占拥有；每个方法都接收 `&mut self`。
//! 实现不得通过此 trait 泄漏 `git2`（或任何其他后端）的错误类型。

use std::fmt;
use std::path::Path;

use super::types::{
    BranchInfo, Capabilities, CommitDetail, DiffArea, FileDiff, FileStat, GraphPage, PullStrategy,
    PushOptions, PushOutcome, RepoOpState, Snapshot, SyncProgress, WorktreeInfo,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitErrorKind {
    NotARepo,
    Io,
    NotFound,
    Auth,
    Network,
    Conflict,
    NonFastForward,
    NothingToCommit,
    InvalidMessage,
    Unsupported,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitError {
    pub kind: GitErrorKind,
    pub user_message: String,
}

impl fmt::Display for GitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.user_message)
    }
}

impl std::error::Error for GitError {}

pub trait GitEngine: Sized {
    fn open(path: &Path) -> Result<Self, GitError>;
    /// 取自同一原子时刻的 HEAD 与文件状态。
    fn snapshot(&mut self) -> Result<Snapshot, GitError>;
    fn diff(&mut self, path: &Path, area: DiffArea) -> Result<FileDiff, GitError>;
    /// 返回所有改动文件（已暂存与未暂存分区域）的增删行数统计。
    fn stats(&mut self) -> Result<Vec<FileStat>, GitError>;
    fn stage(&mut self, path: &Path) -> Result<(), GitError>;
    fn unstage(&mut self, path: &Path) -> Result<(), GitError>;
    fn stage_all(&mut self) -> Result<(), GitError>;
    fn unstage_all(&mut self) -> Result<(), GitError>;
    /// 返回新提交的 oid。
    fn commit(&mut self, message: &str) -> Result<String, GitError>;
    fn graph(&mut self, limit: usize, skip: usize) -> Result<GraphPage, GitError>;
    fn commit_detail(&mut self, oid: &str) -> Result<CommitDetail, GitError>;
    fn commit_diff(&mut self, oid: &str, path: &Path) -> Result<FileDiff, GitError>;
    fn branches(&mut self) -> Result<Vec<BranchInfo>, GitError>;
    fn worktrees(&mut self) -> Result<Vec<WorktreeInfo>, GitError>;
    fn op_state(&mut self) -> Result<RepoOpState, GitError>;
    fn checkout_branch(&mut self, branch: &str) -> Result<(), GitError>;
    fn fetch(
        &mut self,
        remote: Option<&str>,
        progress: &mut dyn FnMut(SyncProgress),
    ) -> Result<(), GitError>;
    fn pull(
        &mut self,
        strategy: PullStrategy,
        progress: &mut dyn FnMut(SyncProgress),
    ) -> Result<(), GitError>;
    fn push(
        &mut self,
        opts: PushOptions,
        progress: &mut dyn FnMut(SyncProgress),
    ) -> Result<PushOutcome, GitError>;
    /// 获取本地分支的 upstream 并仅快进其 ref，不触及
    /// 工作区或 HEAD。
    fn fast_forward_branch(
        &mut self,
        branch: &str,
        progress: &mut dyn FnMut(SyncProgress),
    ) -> Result<(), GitError>;
    /// 将本地分支推送到其 upstream 远程（未配置时为 `origin`），并在
    /// 成功时记录 upstream。
    fn push_branch(
        &mut self,
        branch: &str,
        force_with_lease: bool,
        progress: &mut dyn FnMut(SyncProgress),
    ) -> Result<PushOutcome, GitError>;
    fn merge(&mut self, branch: &str) -> Result<(), GitError>;
    fn rebase(&mut self, onto: &str) -> Result<(), GitError>;
    fn continue_op(&mut self) -> Result<(), GitError>;
    fn abort_op(&mut self) -> Result<(), GitError>;
    fn capabilities(&mut self) -> Capabilities;
}
