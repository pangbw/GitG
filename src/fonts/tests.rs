use super::*;

#[test]
fn embedded_font_wins_and_is_logged_as_embedded() {
    // 与姊妹测试同样持锁：防止别的测试正把 GITG_FONT_DIR 设在半路,
    // 让 resolve 跳过内嵌分支、把这里的 Bytes 断言打红。
    let _lock = FONT_DIR_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
