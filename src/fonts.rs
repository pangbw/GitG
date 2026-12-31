//! 字体解析与回退。
//!
//! 主路径是 `include_bytes!` 编进二进制的字体，运行时不会失败；但为了让「字有点不一样」
//! 而不是白屏，任何一步失败都只打日志并回退，绝不 panic。路径一律从
//! `current_exe()` 所在目录解析，不能用 cwd —— 设计师双击 exe 时 cwd 是
//! `C:\Windows\System32`。

use std::path::{Path, PathBuf};

use cpui::{FontSpec, GenericFamily};

/// 二进制内嵌字体（编译期常量）。
pub const INTER_EMBEDDED: &[u8] = include_bytes!("../assets/fonts/Inter-Regular.ttf");
pub const NOTO_SC_EMBEDDED: &[u8] = include_bytes!("../assets/fonts/NotoSansSC-Regular.ttf");

/// 回退到系统无衬线字体：系统一定有，且不会因为路径挂掉而失败。
pub const FALLBACK_SPEC: FontSpec = FontSpec::Generic(GenericFamily::SansSerif);

/// 可执行文件所在目录；取不到时返回 None。
pub fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
}

/// 从 `dir/assets/fonts/<rel>` 找一个可用的字体文件；空文件也算失败。
fn from_disk(dir: &Path, rel: &str) -> Result<PathBuf, String> {
    let path = dir.join("assets").join("fonts").join(rel);
    let meta = std::fs::metadata(&path).map_err(|err| format!("{err}"))?;
    if !meta.is_file() {
        return Err(format!("{} 不是文件", path.display()));
    }
    if meta.len() == 0 {
        return Err(format!("{} 是空文件", path.display()));
    }
    Ok(path)
}

/// 解析一个字体：内嵌字节优先，其次 exe 同级的 `assets/fonts/`，最后系统字体。
///
/// 每一步都打日志：成功 `[gitg] font load ok path=… source=embedded|exe_dir`，
/// 失败 `[gitg] font load failed path=… err=…`。
pub fn resolve(dir: Option<&Path>, rel: &str, embedded: &'static [u8]) -> FontSpec {
    if !embedded.is_empty() {
        eprintln!(
            "[gitg] font load ok path={rel} source=embedded bytes={}",
            embedded.len()
        );
        return FontSpec::Bytes(embedded);
    }
    let Some(dir) = dir else {
        eprintln!("[gitg] font load failed path={rel} err=拿不到 current_exe 所在目录");
        eprintln!("[gitg] font fallback={rel} -> 系统无衬线字体");
        return FALLBACK_SPEC;
    };
    match from_disk(dir, rel) {
        Ok(path) => {
            eprintln!("[gitg] font load ok path={} source=exe_dir", path.display());
            FontSpec::Path(path)
        }
        Err(err) => {
            eprintln!("[gitg] font load failed path={rel} err={err}");
            eprintln!("[gitg] font fallback={rel} -> 系统无衬线字体");
            FALLBACK_SPEC
        }
    }
}

/// 界面字体：拉丁用 Inter，中文用 Noto Sans SC。
pub fn ui_fonts() -> Vec<FontSpec> {
    let dir = exe_dir();
    vec![
        resolve(dir.as_deref(), "Inter-Regular.ttf", INTER_EMBEDDED),
        resolve(dir.as_deref(), "NotoSansSC-Regular.ttf", NOTO_SC_EMBEDDED),
    ]
}

/// 组装 cpui 的字体集合。
pub fn font_set() -> cpui::FontSet {
    let mut set = cpui::FontSet::default();
    set.ui = ui_fonts();
    set.mono = mono_fonts();
    set
}

/// 等宽字体：直接用内嵌的 Inter。
pub fn mono_fonts() -> Vec<FontSpec> {
    let dir = exe_dir();
    vec![resolve(dir.as_deref(), "Inter-Regular.ttf", INTER_EMBEDDED)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_font_wins_and_is_logged_as_embedded() {
        // 内嵌字节非空时，无论磁盘上有什么都走内嵌。
        let spec = resolve(
            Some(Path::new("/definitely/not/here")),
            "X.ttf",
            INTER_EMBEDDED,
        );
        assert!(matches!(spec, FontSpec::Bytes(_)));
    }

    #[test]
    fn missing_file_falls_back_to_system_font_instead_of_panicking() {
        let spec = resolve(Some(Path::new("/definitely/not/here")), "X.ttf", &[]);
        // 回退必须是系统能解析的东西，而不是空列表让 UI 没字。
        assert!(matches!(spec, FontSpec::Generic(_)));
    }

    #[test]
    fn empty_file_on_disk_counts_as_failure() {
        let dir = std::env::temp_dir().join("gitg-font-test");
        std::fs::create_dir_all(dir.join("assets").join("fonts")).unwrap();
        let empty = dir.join("assets").join("fonts").join("Empty.ttf");
        std::fs::write(&empty, []).unwrap();
        let spec = resolve(Some(&dir), "Empty.ttf", &[]);
        assert!(
            matches!(spec, FontSpec::Generic(_)),
            "空文件不该被当成可用字体"
        );

        std::fs::write(&empty, INTER_EMBEDDED).unwrap();
        let spec = resolve(Some(&dir), "Empty.ttf", &[]);
        assert!(matches!(spec, FontSpec::Path(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ui_and_mono_fonts_are_never_empty() {
        assert_eq!(ui_fonts().len(), 2);
        assert_eq!(mono_fonts().len(), 1);
    }
}
