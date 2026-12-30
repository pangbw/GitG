//! UI 冒烟测试专用的仓库测试夹具。

use std::fs;
use std::path::Path;

use git2::{IndexAddOption, Repository, Signature};
use tempfile::TempDir;

fn init_repo() -> (TempDir, Repository) {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = Repository::init(dir.path()).expect("init repo");
    {
        let mut config = repo.config().expect("repo config");
        config.set_str("user.name", "Test").expect("user.name");
        config
            .set_str("user.email", "test@example.com")
            .expect("user.email");
    }
    (dir, repo)
}

/// 构建一个临时仓库，包含一个已暂存的重命名、一个未暂存的修改以及一个
/// 未跟踪文件：1 行已暂存、2 行未暂存。
pub fn repo_with_changes() -> TempDir {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "tracked.txt", "one\n");
    write_file(dir.path(), "old.txt", "same content\nline2\n");
    commit_all(&repo, "base");

    fs::rename(dir.path().join("old.txt"), dir.path().join("new.txt")).expect("rename");
    {
        let mut index = repo.index().expect("index");
        index
            .remove_path(Path::new("old.txt"))
            .expect("remove old path");
        index
            .add_path(Path::new("new.txt"))
            .expect("add new path");
        index.write().expect("write index");
    }

    write_file(dir.path(), "tracked.txt", "one\ntwo\n");
    write_file(dir.path(), "untracked.txt", "new\n");

    dir
}

fn write_file(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(path, content).expect("write file");
}

fn commit_all(repo: &Repository, message: &str) {
    let mut index = repo.index().expect("index");
    index
        .add_all(["*"].iter(), IndexAddOption::DEFAULT, None)
        .expect("add all");
    index.write().expect("write index");
    let tree_id = index.write_tree().expect("write tree");
    let tree = repo.find_tree(tree_id).expect("find tree");
    let signature = Signature::now("Test", "test@example.com").expect("signature");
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
    .expect("commit");
}

/// 包含一个已提交文件且该文件有未暂存修改的临时仓库。
pub fn repo_with_unstaged_change() -> TempDir {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "tracked.txt", "one\n");
    commit_all(&repo, "base");
    write_file(dir.path(), "tracked.txt", "one\ntwo\n");
    dir
}

/// 没有任何提交且包含一个未跟踪文件的临时仓库。
pub fn repo_unborn() -> TempDir {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "first.txt", "hello\n");
    drop(repo);
    dir
}

/// 返回 HEAD 提交的主题行（如果存在）。
pub fn latest_commit_subject(path: &Path) -> Option<String> {
    let repo = Repository::open(path).ok()?;
    let head = repo.head().ok()?;
    let commit = head.peel_to_commit().ok()?;
    commit.summary().map(str::to_string)
}
