//! 仓库状态、diff、历史记录与同步操作的共享数据模型。

use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntryKind {
    New,
    Modified,
    Deleted,
    Renamed,
    Typechange,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub kind: EntryKind,
    pub old_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStatus {
    pub path: PathBuf,
    pub staged: Option<Change>,
    pub unstaged: Option<Change>,
    pub conflict: bool,
}

impl FileStatus {
    pub fn has_both(&self) -> bool {
        self.staged.is_some() && self.unstaged.is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffArea {
    Staged,
    Unstaged,
    Conflict,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLineKind {
    Context,
    Add,
    Del,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub old_lineno: Option<u32>,
    pub new_lineno: Option<u32>,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    pub header: String,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    pub old_path: Option<PathBuf>,
    pub binary: bool,
    pub truncated: bool,
    pub additions: u32,
    pub deletions: u32,
    pub hunks: Vec<Hunk>,
}

/// 单个文件在某个 diff 区域中的增删行数统计。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileStat {
    pub path: PathBuf,
    pub area: DiffArea,
    pub additions: u32,
    pub deletions: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadState {
    Unborn,
    Normal {
        branch: String,
        oid: String,
        ahead: Option<usize>,
        behind: Option<usize>,
    },
    Detached {
        oid: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictEntry {
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub head: HeadState,
    pub entries: Vec<FileStatus>,
    pub op_state: RepoOpState,
    pub conflicts: Vec<ConflictEntry>,
}

impl Snapshot {
    pub fn new(head: HeadState, entries: Vec<FileStatus>) -> Snapshot {
        let conflicts = entries
            .iter()
            .filter(|entry| entry.conflict)
            .map(|entry| ConflictEntry {
                path: entry.path.clone(),
            })
            .collect();
        Snapshot {
            head,
            entries,
            op_state: RepoOpState::None,
            conflicts,
        }
    }

    pub fn status(&self) -> RepoStatus {
        RepoStatus {
            head: self.head.clone(),
            op_state: self.op_state.clone(),
            conflicts: self.conflicts.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoStatus {
    pub head: HeadState,
    pub op_state: RepoOpState,
    pub conflicts: Vec<ConflictEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobState {
    Started,
    Progress { done: u64, total: Option<u64> },
    Finished,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub id: u64,
    pub label: String,
    pub state: JobState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefKind {
    Head,
    LocalBranch,
    Remote,
    Tag,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefBadge {
    pub name: String,
    pub kind: RefKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphPage {
    pub commits: Vec<GraphRow>,
    pub has_more: bool,
    pub total: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphRow {
    pub hash: String,
    pub subject: String,
    pub author: String,
    pub time: i64,
    pub parents: Vec<String>,
    pub refs: Vec<RefBadge>,
    pub lane: usize,
    pub edges: Vec<GraphEdge>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphEdge {
    pub from_lane: usize,
    pub to_lane: usize,
    pub kind: EdgeKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeKind {
    Straight,
    BranchOut,
    MergeIn,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitFile {
    pub path: PathBuf,
    pub kind: EntryKind,
    pub old_path: Option<PathBuf>,
    pub additions: u32,
    pub deletions: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitDetail {
    pub hash: String,
    pub subject: String,
    pub body: String,
    pub author: String,
    pub email: String,
    pub time: i64,
    pub parents: Vec<String>,
    pub files: Vec<CommitFile>,
    pub additions: u32,
    pub deletions: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncOp {
    Fetch,
    Pull,
    Push,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncProgress {
    pub op: SyncOp,
    pub stage: String,
    pub done: u64,
    pub total: Option<u64>,
    pub percent: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullStrategy {
    FfOnly,
    Merge,
    Rebase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PushOptions {
    pub force_with_lease: bool,
    pub set_upstream: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PushOutcome {
    Pushed,
    UpToDate,
    RejectedNonFastForward { remote_ahead: Option<usize> },
    AuthFailed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoOpState {
    None,
    Merging {
        source: String,
        target: String,
    },
    Rebasing {
        source: String,
        target: String,
        step: u32,
        total: Option<u32>,
    },
    CherryPick {
        source: String,
        target: String,
    },
    Revert {
        source: String,
        target: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchInfo {
    pub name: String,
    pub is_current: bool,
    pub is_remote: bool,
    pub upstream: Option<String>,
    pub ahead: Option<usize>,
    pub behind: Option<usize>,
    pub oid: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeInfo {
    pub name: String,
    pub branch: Option<String>,
    pub path: PathBuf,
    pub is_current: bool,
    pub is_main: bool,
    pub upstream: Option<String>,
    pub ahead: Option<usize>,
    pub behind: Option<usize>,
    pub dirty_count: Option<usize>,
    pub detached: bool,
    pub head_oid: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoMeta {
    pub op_state: RepoOpState,
    pub worktrees: Vec<WorktreeInfo>,
    pub branches: Vec<BranchInfo>,
    pub capabilities: Capabilities,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub git_cli_version: Option<String>,
    pub hooks_supported: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_both_requires_staged_and_unstaged() {
        let staged_only = FileStatus {
            path: PathBuf::from("a.txt"),
            staged: Some(Change {
                kind: EntryKind::New,
                old_path: None,
            }),
            unstaged: None,
            conflict: false,
        };
        assert!(!staged_only.has_both());

        let both = FileStatus {
            path: PathBuf::from("b.txt"),
            staged: Some(Change {
                kind: EntryKind::Modified,
                old_path: None,
            }),
            unstaged: Some(Change {
                kind: EntryKind::Deleted,
                old_path: None,
            }),
            conflict: false,
        };
        assert!(both.has_both());
    }

    #[test]
    fn snapshot_constructs_with_head_and_entries() {
        let snapshot = Snapshot::new(
            HeadState::Normal {
                branch: "main".into(),
                oid: "abc123".into(),
                ahead: Some(1),
                behind: None,
            },
            vec![
                FileStatus {
                    path: PathBuf::from("src/main.rs"),
                    staged: None,
                    unstaged: Some(Change {
                        kind: EntryKind::Modified,
                        old_path: None,
                    }),
                    conflict: false,
                },
                FileStatus {
                    path: PathBuf::from("conflict.txt"),
                    staged: None,
                    unstaged: None,
                    conflict: true,
                },
            ],
        );

        assert_eq!(snapshot.entries.len(), 2);
        assert_eq!(snapshot.entries[0].path, PathBuf::from("src/main.rs"));
        assert_eq!(
            snapshot.conflicts,
            vec![ConflictEntry {
                path: PathBuf::from("conflict.txt"),
            }]
        );
        assert_eq!(snapshot.op_state, RepoOpState::None);
        let status = snapshot.status();
        assert_eq!(status.head, snapshot.head);
        assert_eq!(status.conflicts, snapshot.conflicts);
        assert!(matches!(
            snapshot.head,
            HeadState::Normal {
                ahead: Some(1),
                behind: None,
                ..
            }
        ));
    }

    #[test]
    fn default_options_are_off() {
        let options = PushOptions::default();
        assert!(!options.force_with_lease);
        assert!(!options.set_upstream);

        let capabilities = Capabilities::default();
        assert_eq!(capabilities.git_cli_version, None);
        assert!(!capabilities.hooks_supported);
    }
}

pub fn progress_percent(done: u64, total: Option<u64>) -> Option<u8> {
    total
        .filter(|total| *total > 0)
        .map(|total| ((done.saturating_mul(100)) / total).min(255) as u8)
}
