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

/// `GITG_FONT_DIR`：外部字体目录，验收回退分支用的开关。
///
/// 只在启动时读一次；指向的目录里没有可用字体时打 warning 并回退内嵌，不 panic。
pub fn font_dir() -> Option<PathBuf> {
    let raw = std::env::var("GITG_FONT_DIR").ok()?;
    let raw = raw.trim();
    if raw.is_empty() {
        eprintln!("[gitg] font_dir warning GITG_FONT_DIR 为空 -> 回退内嵌字体");
        return None;
    }
    let dir = PathBuf::from(raw);
    if !dir.is_dir() {
        eprintln!(
            "[gitg] font_dir warning {} 不是目录 -> 回退内嵌字体",
            dir.display()
        );
        return None;
    }
    eprintln!("[gitg] font_dir={}", dir.display());
    Some(dir)
}

/// 在候选目录里依次找一个可用的字体文件，返回第一个成功的。
///
/// 每个失败都打一行 `[gitg] font load failed path=... err=...`，所以坏路径的日志格式
/// 在真机上就能看到。
fn first_available(candidates: &[(&Path, &str, &str)]) -> Option<FontSpec> {
    for (dir, rel, source) in candidates {
        match from_disk(dir, rel) {
            Ok(path) => {
                eprintln!(
                    "[gitg] font load ok path={} source={source}",
                    path.display()
                );
                return Some(FontSpec::Path(path.to_path_buf()));
            }
            Err(err) => eprintln!("[gitg] font load failed path={rel} err={err}"),
        }
    }
    None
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
    // 设了 GITG_FONT_DIR 就跳过内嵌：这个开关存在的意义，正是让 exe_dir 与系统回退
    // 那两支在真机上被执行到，否则内嵌永远成功、回退分支没人走过。
    if let Some(font_dir) = font_dir() {
        let exe = exe_dir();
        let mut candidates: Vec<(&Path, &str, &str)> = vec![(&font_dir, rel, "font_dir")];
        if let Some(exe) = exe.as_deref() {
            candidates.push((exe, rel, "exe_dir"));
        }
        if let Some(spec) = first_available(&candidates) {
            return spec;
        }
        eprintln!(
            "[gitg] font_dir={} 与 exe 目录都没有 {rel} -> 不再用内嵌，直接系统回退",
            font_dir.display()
        );
        eprintln!("[gitg] font load failed path={rel} err=font_dir 生效且目录内没有该字体");
        eprintln!("[gitg] font fallback={rel} -> 系统无衬线字体");
        return FALLBACK_SPEC;
    }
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

    /// 每个测试用独立目录（带唯一后缀），并发跑不互踩（F：Windows 全量
    /// 并发时两个测试共用 `gitg-font-test` / `gitg-font-dir-test` 约一半概率挂）。
    fn unique_test_dir(name: &str) -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let serial = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "gitg-{name}-{}-{serial}",
            std::process::id()
        ));
        std::fs::create_dir_all(dir.join("assets").join("fonts")).unwrap();
        dir
    }

    /// GITG_FONT_DIR 相关测试的串行锁：`GITG_FONT_DIR` 是进程级环境变量，
    /// std 测试线程并发跑时会互相踩（一个测试设了、另一个测试的 resolve
    /// 读到）。锁保证同一时刻只有一个测试在动它。目录本身仍各自唯一。
    static FONT_DIR_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn empty_file_on_disk_counts_as_failure() {
        let _lock = FONT_DIR_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = unique_test_dir("font-test");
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

    /// 测试里改环境变量在 Rust 2024 是 unsafe，包一层免得每处都写 unsafe。
    fn set_env(key: &str, value: impl AsRef<str>) {
        unsafe { std::env::set_var(key, value.as_ref()) }
    }

    fn remove_env(key: &str) {
        unsafe { std::env::remove_var(key) }
    }

    #[test]
    fn font_dir_wins_over_embedded_and_falls_back_when_it_lacks_the_font() {
        let _lock = FONT_DIR_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = unique_test_dir("font-dir-test");
        // 目录里没这个字体：GITG_FONT_DIR 生效后 resolve 跳过内嵌，
        // font_dir 与 exe 目录都没有 -> 直接系统回退（不会悄悄用内嵌）。
        set_env("GITG_FONT_DIR", dir.to_str().unwrap());
        let spec = resolve(Some(&dir), "Absent.ttf", INTER_EMBEDDED);
        assert!(
            matches!(spec, FontSpec::Generic(_)),
            "开关生效后缺字体应回退系统字体，而不是悄悄用内嵌"
        );

        // 目录里有：走 font_dir 分支。注意 exe 目录（target/release 或
        // target/debug）里没有 FromDir.ttf，所以命中的只能是 font_dir 里的。
        std::fs::write(
            dir.join("assets").join("fonts").join("FromDir.ttf"),
            INTER_EMBEDDED,
        )
        .unwrap();
        let spec = resolve(Some(&dir), "FromDir.ttf", INTER_EMBEDDED);
        match spec {
            FontSpec::Path(path) => {
                assert_eq!(
                    path,
                    dir.join("assets").join("fonts").join("FromDir.ttf")
                );
            }
            other => panic!("expected font_dir hit, got {other:?}"),
        }
        remove_env("GITG_FONT_DIR");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bad_font_dir_is_a_warning_not_a_panic() {
        let _lock = FONT_DIR_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        set_env("GITG_FONT_DIR", "Z:/definitely/not/a/dir");
        assert!(font_dir().is_none());
        set_env("GITG_FONT_DIR", "   ");
        assert!(font_dir().is_none());
        remove_env("GITG_FONT_DIR");
        assert!(font_dir().is_none());
    }

    #[test]
    fn ui_and_mono_fonts_are_never_empty() {
        assert_eq!(ui_fonts().len(), 2);
        assert_eq!(mono_fonts().len(), 1);
    }
}
