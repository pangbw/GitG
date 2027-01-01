//! UI 冒烟测试专用的仓库测试夹具。

use std::fs;
use std::path::Path;

use git2::{IndexAddOption, Oid, Repository, Signature};
use tempfile::TempDir;

/// 新建带 user.name/user.email 配置的临时仓库。
pub fn init_repo() -> (TempDir, Repository) {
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
        index.add_path(Path::new("new.txt")).expect("add new path");
        index.write().expect("write index");
    }

    write_file(dir.path(), "tracked.txt", "one\ntwo\n");
    write_file(dir.path(), "untracked.txt", "new\n");

    dir
}

/// 在仓库根下写文件（自动建父目录）。
pub fn write_file(root: &Path, relative: &str, content: &str) {
    let path = root.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(path, content).expect("write file");
}

/// 暂存全部改动并提交到当前 HEAD，返回新提交的 oid。
pub fn commit_all(repo: &Repository, message: &str) -> Oid {
    commit_all_with_oid(repo, message)
}

fn commit_all_with_oid(repo: &Repository, message: &str) -> Oid {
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
    .expect("commit")
}

/// 包含一个已提交文件且工作区干净的临时仓库。
pub fn repo_clean() -> TempDir {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "tracked.txt", "one\n");
    commit_all(&repo, "base");
    dir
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

/// 包含 3 个提交（其中一个是合并提交）的临时仓库：
/// base -> branch work -> 原分支上的合并提交。
pub fn repo_with_merge_graph() -> TempDir {
    let (dir, repo) = init_repo();
    write_file(dir.path(), "base.txt", "base\n");
    let base = commit_all_with_oid(&repo, "base");
    let main_branch = repo
        .head()
        .expect("head")
        .shorthand()
        .expect("branch name")
        .to_string();
    repo.branch("b", &repo.find_commit(base).expect("base commit"), false)
        .expect("create branch b");

    repo.set_head("refs/heads/b").expect("set head b");
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    repo.checkout_head(Some(&mut checkout)).expect("checkout b");
    write_file(dir.path(), "b.txt", "branch\n");
    let branch_commit = commit_all_with_oid(&repo, "branch work");

    repo.set_head(&format!("refs/heads/{main_branch}"))
        .expect("set head main");
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    repo.checkout_head(Some(&mut checkout))
        .expect("checkout main");
    let annotated = repo
        .find_annotated_commit(branch_commit)
        .expect("annotated branch");
    repo.merge(&[&annotated], None, None).expect("merge branch");
    let merge_tree_id = {
        let mut index = repo.index().expect("index");
        let id = index.write_tree().expect("write tree");
        index.write().expect("write index");
        id
    };
    let merge_tree = repo.find_tree(merge_tree_id).expect("merge tree");
    let signature = Signature::now("Test", "test@example.com").expect("signature");
    let base_commit = repo.find_commit(base).expect("base commit");
    let branch_obj = repo.find_commit(branch_commit).expect("branch commit");
    repo.commit(
        Some("HEAD"),
        &signature,
        &signature,
        "merge b",
        &merge_tree,
        &[&base_commit, &branch_obj],
    )
    .expect("merge commit");
    dir
}
