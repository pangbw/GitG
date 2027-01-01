//! 以纯文本文件存储的最近打开仓库列表。

use std::path::{Path, PathBuf};

/// 最近列表中保留的最大条目数。
pub const MAX_RECENT: usize = 10;

/// 最近列表的默认位置：`$XDG_CONFIG_HOME/gitg/recent.txt`，
/// Windows 上为 `%APPDATA%/gitg/recent.txt`，或 `$HOME/.config/gitg/recent.txt`。
pub fn recent_file_path() -> PathBuf {
    #[cfg(target_os = "windows")]
    if let Some(appdata) = std::env::var_os("APPDATA") {
        if !appdata.is_empty() {
            return PathBuf::from(appdata).join("gitg").join("recent.txt");
        }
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
mod tests {
    use super::*;

    fn p(name: &str) -> PathBuf {
        PathBuf::from("/tmp").join(name)
    }

    #[test]
    fn push_recent_dedupes_moves_to_front_and_caps() {
        let mut list = Vec::new();
        for index in 0..12 {
            push_recent(&mut list, &p(&format!("repo-{index}")));
        }
        assert_eq!(list.len(), MAX_RECENT);
        assert_eq!(list[0], p("repo-11"));
        assert_eq!(list[9], p("repo-2"));

        push_recent(&mut list, &p("repo-5"));
        assert_eq!(list.len(), MAX_RECENT);
        assert_eq!(list[0], p("repo-5"));
        assert_eq!(
            list.iter().filter(|entry| **entry == p("repo-5")).count(),
            1
        );
        assert_eq!(list[9], p("repo-2"));
    }

    #[test]
    fn remove_recent_reports_presence() {
        let mut list = vec![p("a"), p("b"), p("c")];
        assert!(remove_recent(&mut list, &p("b")));
        assert_eq!(list, vec![p("a"), p("c")]);
        assert!(!remove_recent(&mut list, &p("b")));
    }

    #[test]
    fn parse_recent_skips_blanks_dedupes_and_caps() {
        let text = "\n/tmp/a\n/tmp/b\n/tmp/a\n\n/tmp/c\n";
        assert_eq!(parse_recent(text), vec![p("a"), p("b"), p("c")]);

        let many: String = (0..15).map(|index| format!("/tmp/r{index}\n")).collect();
        let parsed = parse_recent(&many);
        assert_eq!(parsed.len(), MAX_RECENT);
        assert_eq!(parsed[0], p("r0"));
        assert_eq!(parsed[9], p("r9"));
    }

    #[test]
    fn save_and_load_roundtrip_uses_tempfile() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("gitg").join("recent.txt");
        assert!(load_recent(&file).is_empty());

        let list = vec![p("first"), p("second"), p("third")];
        save_recent(&file, &list).unwrap();
        assert_eq!(load_recent(&file), list);
        let raw = std::fs::read_to_string(&file).unwrap();
        // G：Windows 上 PathBuf::join 用 `\`，p() 造的 `/tmp/...` 会写成
        // `/tmp\first`；期望路径用 PathBuf 组装再比对，两平台都过。
        let expected = list
            .iter()
            .map(|path| format!("{}\n", path.display()))
            .collect::<String>();
        assert_eq!(raw, expected);
    }
}
