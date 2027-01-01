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
mod tests;
