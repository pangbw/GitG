//! 以纯文本文件存储的最近打开仓库列表。

use std::path::{Path, PathBuf};

/// 最近列表中保留的最大条目数。
pub const MAX_RECENT: usize = 10;

/// 最近列表的默认位置：`$XDG_CONFIG_HOME/gitg/recent.txt`，
/// Windows 上为 `%APPDATA%/gitg/recent.txt`，或 `$HOME/.config/gitg/recent.txt`。
pub fn recent_file_path() -> PathBuf {
    #[cfg(target_os = "windows")]
    if let Some(appdata) = std::env::var_os("APPDATA")
        && !appdata.is_empty() {
            return PathBuf::from(appdata).join("gitg").join("recent.txt");
        }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("gitg").join("recent.txt");
    }
    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home)
            .join(".config")
            .join("gitg")
            .join("recent.txt");
    }
    PathBuf::from(".config").join("gitg").join("recent.txt")
}

/// 将 `path` 移到 `list` 开头，去重并限制为 [`MAX_RECENT`] 条。
pub fn push_recent(list: &mut Vec<PathBuf>, path: &Path) {
    list.retain(|entry| entry != path);
    list.insert(0, path.to_path_buf());
    list.truncate(MAX_RECENT);
}

/// 从 `list` 中移除 `path`；返回它是否存在。
pub fn remove_recent(list: &mut Vec<PathBuf>, path: &Path) -> bool {
    let before = list.len();
    list.retain(|entry| entry != path);
    list.len() != before
}

/// 解析最近列表文件内容：每行一个绝对路径，最新的在前。
pub fn parse_recent(text: &str) -> Vec<PathBuf> {
    let mut list = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let path = PathBuf::from(line);
        if list.contains(&path) {
            continue;
        }
        list.push(path);
        if list.len() >= MAX_RECENT {
            break;
        }
    }
    list
}

/// 将最近列表格式化为每行一个路径。
pub fn format_recent(list: &[PathBuf]) -> String {
    let mut output = String::new();
    for path in list.iter().take(MAX_RECENT) {
        output.push_str(&path.to_string_lossy());
        output.push('\n');
    }
    output
}

/// 加载最近列表，文件缺失或不可读时返回空列表。
pub fn load_recent(file: &Path) -> Vec<PathBuf> {
    match std::fs::read_to_string(file) {
        Ok(text) => parse_recent(&text),
        Err(_) => Vec::new(),
    }
}

/// 写入最近列表，必要时创建父目录。
pub fn save_recent(file: &Path, list: &[PathBuf]) -> std::io::Result<()> {
    if let Some(parent) = file.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(file, format_recent(list))
}

#[cfg(test)]
mod tests;
