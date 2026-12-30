//! Git 数据模型与引擎契约。
//!
//! 此处的类型是 Git 引擎（worker）与 UI 之间的共享契约。
//! 本模块不依赖任何 UI 类型，UI 代码也不得依赖 `git2`。

#![allow(dead_code)]

use std::path::Path;

pub mod engine;
pub mod git2_engine;
#[cfg(test)]
pub mod test_support;
pub mod types;
pub mod worker;

#[allow(unused_imports)]
pub use engine::{GitEngine, GitError, GitErrorKind};
#[allow(unused_imports)]
pub use git2_engine::Git2Engine;
#[allow(unused_imports)]
pub use types::*;
#[allow(unused_imports)]
pub use worker::{
    spawn_repo_worker, EventRx, OpKind, OpOutcome, RepoEvent, RepoHandle,
};

/// 使用 git2 引擎打开 `path` 并启动其 worker 线程。
pub fn open_repo_worker(path: &Path) -> Result<(RepoHandle, EventRx), GitError> {
    let engine = Git2Engine::open(path)?;
    Ok(spawn_repo_worker(engine))
}
