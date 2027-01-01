use super::*;
use crate::git::types::{
    BranchInfo, Capabilities, Change, FileStatus, HeadState, RepoMeta, RepoOpState,
    SyncProgress, WorktreeInfo,
};
use crate::git::GitErrorKind;
use cpui::{Context, Key, Offscreen, Shortcut, Theme};

fn status(
    path: &str,
    staged: Option<EntryKind>,
    unstaged: Option<EntryKind>,
    conflict: bool,
) -> FileStatus {
    FileStatus {
        path: PathBuf::from(path),
        staged: staged.map(|kind| {
            let old_path = if kind == EntryKind::Renamed {
                Some(PathBuf::from("old.txt"))
            } else {
                None
            };
            Change { kind, old_path }
        }),
        unstaged: unstaged.map(|kind| Change {
            kind,
            old_path: None,
        }),
        conflict,
    }
}

fn sample_snapshot() -> Snapshot {
    Snapshot::new(
        HeadState::Unborn,
        vec![
            status("conflict.txt", None, None, true),
            status(
                "both.txt",
                Some(EntryKind::Modified),
                Some(EntryKind::Modified),
                false,
            ),
            status("new.txt", Some(EntryKind::Renamed), None, false),
            status("staged_new.txt", Some(EntryKind::New), None, false),
            status("untracked.txt", None, Some(EntryKind::New), false),
        ],
    )
}

fn key(section: ListSection, path: &str) -> RowKey {
    RowKey {
        section,
        path: PathBuf::from(path),
    }
}

#[test]
fn flatten_rows_groups_conflicts_staged_and_unstaged() {
    let rows = flatten_rows(&sample_snapshot());
    assert_eq!(rows.len(), 6);

    assert_eq!(rows[0].section, ListSection::Conflict);
    assert_eq!(rows[0].path, PathBuf::from("conflict.txt"));
    assert_eq!(rows[0].letter(), "!");

    assert_eq!(rows[1].section, ListSection::Staged);
    assert_eq!(rows[1].path, PathBuf::from("both.txt"));
    assert_eq!(rows[1].letter(), "M");

    assert_eq!(rows[2].section, ListSection::Staged);
    assert_eq!(rows[2].path, PathBuf::from("new.txt"));
    assert_eq!(rows[2].letter(), "R");
    assert_eq!(rows[2].old_path, Some(PathBuf::from("old.txt")));

    assert_eq!(rows[3].section, ListSection::Staged);
    assert_eq!(rows[3].path, PathBuf::from("staged_new.txt"));
    assert_eq!(rows[3].letter(), "A");

    assert_eq!(rows[4].section, ListSection::Unstaged);
    assert_eq!(rows[4].path, PathBuf::from("both.txt"));
    assert_eq!(rows[4].letter(), "M");

    assert_eq!(rows[5].section, ListSection::Unstaged);
    assert_eq!(rows[5].path, PathBuf::from("untracked.txt"));
    assert_eq!(rows[5].letter(), "A");
}

#[test]
fn selection_moves_cyclically_across_sections() {
    let rows = flatten_rows(&sample_snapshot());
    let first = rows[0].key();
    let second = rows[1].key();
    let last = rows[5].key();

    assert_eq!(move_selection(&rows, None, 1), Some(first.clone()));
    assert_eq!(move_selection(&rows, None, -1), Some(last.clone()));
    assert_eq!(move_selection(&rows, Some(&first), 1), Some(second));
    assert_eq!(move_selection(&rows, Some(&last), 1), Some(first.clone()));
    assert_eq!(move_selection(&rows, Some(&first), -1), Some(last));
    assert_eq!(move_selection(&[], None, 1), None);
}

#[test]
fn focus_moves_without_wrapping() {
    let rows = flatten_rows(&sample_snapshot());
    let first = rows[0].key();
    let second = rows[1].key();
    let last = rows[5].key();

    assert_eq!(move_focus(&rows, None, 1), Some(first.clone()));
    assert_eq!(move_focus(&rows, None, -1), Some(last.clone()));
    assert_eq!(move_focus(&rows, Some(&first), -1), Some(first.clone()));
    assert_eq!(move_focus(&rows, Some(&first), 1), Some(second));
    assert_eq!(move_focus(&rows, Some(&last), 1), Some(last));
    assert_eq!(move_focus(&[], None, 1), None);
}

#[test]
fn space_target_stays_within_section_with_fallback() {
    let rows = flatten_rows(&sample_snapshot());
    // 已暂存：both.txt、new.txt、staged_new.txt。
    assert_eq!(
        space_target_after_stage(&rows, &key(ListSection::Staged, "both.txt")),
        Some(key(ListSection::Staged, "new.txt"))
    );
    assert_eq!(
        space_target_after_stage(&rows, &key(ListSection::Staged, "staged_new.txt")),
        Some(key(ListSection::Staged, "new.txt"))
    );
    // 未暂存：both.txt、untracked.txt。
    assert_eq!(
        space_target_after_stage(&rows, &key(ListSection::Unstaged, "both.txt")),
        Some(key(ListSection::Unstaged, "untracked.txt"))
    );
    assert_eq!(
        space_target_after_stage(&rows, &key(ListSection::Unstaged, "untracked.txt")),
        Some(key(ListSection::Unstaged, "both.txt"))
    );
    // 冲突：其分区中唯一的一行。
    assert_eq!(
        space_target_after_stage(&rows, &key(ListSection::Conflict, "conflict.txt")),
        None
    );
}

#[test]
fn repair_view_clears_missing_rows() {
    let rows = flatten_rows(&sample_snapshot());
    let mut view = ViewState {
        selected: Some(key(ListSection::Staged, "gone.txt")),
        focus: Some(key(ListSection::Staged, "both.txt")),
        hover: Some(key(ListSection::Unstaged, "untracked.txt")),
        commit_message: String::new(),
        toast: None,
        commit_input_focused: false,
        selected_commit: None,
        current_object: None,
        drawer_height: 272.0,
        drawer_collapsed: false,
        diff_mode: DiffMode::Unified,
        commit_file: None,
        pull_menu_open: false,
        pull_strategy: PullStrategy::Merge,
        modal: None,
        badge_menu: None,
        hover_repo_tab: None,
        theme: ThemeMode::Night,
    };
    repair_view_rows(&mut view, &rows);
    assert!(view.selected.is_none());
    assert_eq!(view.focus, Some(key(ListSection::Staged, "both.txt")));
    assert_eq!(
        view.hover,
        Some(key(ListSection::Unstaged, "untracked.txt"))
    );
}

fn test_fonts() -> cpui::FontSet {
    let mut fonts = cpui::FontSet::default();
    // 与真窗口用同一条解析路径，测试才不会掩盖回退分支。
    fonts.ui = crate::fonts::ui_fonts();
    fonts.mono = crate::fonts::mono_fonts();
    fonts
}

fn test_target() -> Offscreen {
    Offscreen::with_fonts(1100.0, 720.0, 1.0, &test_fonts()).unwrap()
}

fn settle_snapshot(ctx: &mut Context, target: &mut Offscreen, app: &mut GitGApp) {
    for _ in 0..200 {
        ctx.frame(target, app);
        if app
            .current()
            .is_some_and(|session| session.snapshot.is_some())
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("snapshot did not arrive in time");
}

/// B1 契约:shutdown 非抢占(命令边界生效、不 join)。发完 shutdown 立刻让
/// TempDir drop 会与仍持有文件句柄的 worker 竞态——Windows 上目录删除可能
/// 静默失败,%TEMP% 泄漏堆积(QA m6)。轮询等 worker 真正退出再放夹具。
fn wait_worker_exit(session: &RepoSession) {
    for _ in 0..500 {
        if session.events.is_disconnected() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn auto_zoom_compensates_only_when_nothing_was_requested() {
    // Windows 200%：不补偿就 2× 排版挤掉左栏。
    assert_eq!(auto_zoom_target(2.0, None), None);
    assert_eq!(auto_zoom_target(1.25, None), None);
    assert_eq!(auto_zoom_target(1.5, None), None);
    // WSLg（scale_factor=1.0）不触发，出图路径零影响。
    assert_eq!(auto_zoom_target(1.0, None), None);
    // 显式请求优先，且不与自适应叠加。
    assert_eq!(auto_zoom_target(2.0, Some(0.75)), None);
    assert_eq!(auto_zoom_target(2.0, Some(1.5)), None);
    // 显式写了 1.0 等于没请求，仍然自适应。
    assert_eq!(auto_zoom_target(2.0, Some(1.0)), None);
    // 坏值不 panic。
    assert_eq!(auto_zoom_target(0.0, None), None);
    assert_eq!(auto_zoom_target(-2.0, None), None);
    assert!(auto_zoom_target(f32::NAN, None).is_none());
    assert!(auto_zoom_target(f32::INFINITY, None).is_none());
}

#[test]
fn validate_zoom_accepts_only_spec_range() {
    assert_eq!(validate_zoom("0.5"), Some(0.5));
    assert_eq!(validate_zoom(" 1.25 "), Some(1.25));
    assert_eq!(validate_zoom("0.25"), Some(0.25));
    assert_eq!(validate_zoom("2.0"), Some(2.0));
    assert_eq!(validate_zoom("0"), None);
    assert_eq!(validate_zoom("-1"), None);
    assert_eq!(validate_zoom("0.2"), None);
    assert_eq!(validate_zoom("2.5"), None);
    assert_eq!(validate_zoom("NaN"), None);
    assert_eq!(validate_zoom("inf"), None);
    assert_eq!(validate_zoom("abc"), None);
}

/// 隐式分支恰好一次 `set_zoom(1.0)`；显式分支照办且不叠加。
/// 这条钉的是「无有效补偿」，不是「零次调用」—— 窗口靠 set_zoom 落地。
#[test]
fn zoom_calls_are_exactly_one_and_one_for_the_implicit_path() {
    // 隐式：恰好一次，值为 1.0（2× / 1.25× / 1× 都一样，因为不补偿）。
    for scale in [2.0, 1.25, 1.0, 0.5] {
        let calls = zoom_calls(None, scale);
        assert_eq!(calls.len(), 1, "scale={scale} 必须恰好下发一次");
        assert_eq!(calls[0], 1.0, "scale={scale} 的值必须是 1.0");
    }
    // 显式写 1.0 等于没请求，仍然走隐式那一次 1.0。
    assert_eq!(zoom_calls(Some(1.0), 2.0), vec![1.0]);
    // 显式给了别的值：照办，一次，且不与 scale_factor 叠加成 1/4。
    for requested in [0.5, 1.5, 2.0] {
        let calls = zoom_calls(Some(requested), 2.0);
        assert_eq!(calls, vec![requested], "requested={requested} 必须逐位透传");
    }
}

/// 窗口尺寸真值来源：显式用请求值且不经除法，隐式恰好一次写常量。
#[test]
fn window_size_request_uses_constant_only_for_the_implicit_path() {
    // 隐式：常量真值，且标记为常量来源。
    let ((w, h), from_constant) = window_size_request(None);
    assert_eq!((w, h), (1100.0, 720.0));
    assert!(from_constant);
    assert_eq!(DEFAULT_LOGICAL, (1100.0, 720.0));
    // 显式：原值照用，不除不乘（2× 缩放下也不变）。
    for requested in [
        (1138.0, 779.0),
        (900.0, 600.0),
        (2560.0, 1440.0),
        (0.0, 0.0),
    ] {
        let ((w, h), from_constant) = window_size_request(Some(requested));
        assert_eq!((w, h), requested, "显式值必须逐位透传");
        assert!(!from_constant);
    }
    // scale_factor 完全不参与这条路径：显式尺寸与缩放无关。
    assert_eq!(
        window_size_request(Some((1138.0, 779.0))).0,
        (1138.0, 779.0)
    );
}

/// 单位对齐的表驱动用例：物理尺寸 + scale_factor 进，逻辑结果出。
#[test]
fn clamp_default_size_compares_in_logical_units() {
    // (window_w, window_h, work_w, work_h, scale_factor, 期望结果)
    type Case = (&'static str, f32, f32, f32, f32, f32, Option<(f32, f32)>);
    let cases: &[Case] = &[
        // 2× 下 1100×720 逻辑 = 2200×1440 物理，工作区 1440×852 逻辑：装得下，不该裁。
        // 这条就是宿主上误开那一枪的反例。
        ("2x fits", 2200.0, 1440.0, 1440.0, 852.0, 2.0, None),
        // 真超出：2000×1200 逻辑 = 4000×2880 物理，工作区 1440×852 逻辑
        // -> 收缩到 1432×820（logical）。
        (
            "2x over",
            4000.0,
            2880.0,
            1440.0,
            852.0,
            2.0,
            Some((1432.0, 820.0)),
        ),
        // scale_factor=1.0：物理就是逻辑，行为与旧逻辑逐字一致。
        ("1x fits", 1100.0, 720.0, 1440.0, 852.0, 1.0, None),
        (
            "1x over",
            2000.0,
            1200.0,
            1440.0,
            852.0,
            1.0,
            Some((1432.0, 820.0)),
        ),
        // 边界：刚好等于上限不裁。
        ("at limit", 1432.0, 820.0, 1440.0, 852.0, 1.0, None),
        (
            "one over",
            1433.0,
            820.0,
            1440.0,
            852.0,
            1.0,
            Some((1432.0, 820.0)),
        ),
        // 坏 scale_factor 退化成 1.0，不 panic 也不除零。
        ("bad scale zero", 1100.0, 720.0, 1440.0, 852.0, 0.0, None),
        (
            "bad scale nan",
            1100.0,
            720.0,
            1440.0,
            852.0,
            f32::NAN,
            None,
        ),
        (
            "bad scale negative",
            2000.0,
            1200.0,
            1440.0,
            852.0,
            -2.0,
            Some((1432.0, 820.0)),
        ),
        // 极小工作区时下限保护仍然生效（320×240）。
        (
            "tiny work area",
            400.0,
            300.0,
            100.0,
            100.0,
            1.0,
            Some((320.0, 240.0)),
        ),
    ];
    for (name, w, h, ww, wh, scale, expected) in cases {
        assert_eq!(
            clamp_default_size(*w, *h, *ww, *wh, *scale),
            *expected,
            "case={name}"
        );
    }
}

#[test]
fn clamp_default_size_fits_or_shrinks_into_work_area() {
    // 工作区足够大：不收缩。
    assert_eq!(clamp_default_size(1100.0, 720.0, 1440.0, 900.0, 1.0), None);
    // 1366×768 @125%（逻辑工作区 1093×614）：默认 1100×720 超界 -> 收缩。
    assert_eq!(
        clamp_default_size(1100.0, 720.0, 1093.0, 614.0, 1.0),
        Some((1085.0, 582.0))
    );
    // 只有高度超界。
    assert_eq!(
        clamp_default_size(900.0, 720.0, 1440.0, 600.0, 1.0),
        Some((900.0, 568.0))
    );
}

/// 探针的平台分支：非 Windows 一律 None。
/// 钉住这一点，否则 cfg 写反时探针会在 Windows 上静默而单测全绿。
#[test]
fn probe_window_rect_returns_none_off_windows() {
    #[cfg(not(target_os = "windows"))]
    assert_eq!(probe_window_rect(), None);
    // Windows 分支冒烟：测试进程里没创建过 GitG 主窗口（offscreen 测试
    // 不建真窗口），必须返回 None 且不 panic——否则本测试在 Windows 宿主上
    // 是零断言永远绿的空测试。
    #[cfg(target_os = "windows")]
    assert_eq!(probe_window_rect(), None);
}

#[test]
fn parse_size_setting_handles_flags_env_and_invalid() {
    let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        parse_size_setting(&a(&["--size", "1138x779", "/repo"]), None),
        (Some((1138.0, 779.0)), "flag")
    );
    assert_eq!(
        parse_size_setting(&a(&["--size=1200x800"]), None),
        (Some((1200.0, 800.0)), "flag")
    );
    assert_eq!(
        parse_size_setting(&a(&["/repo"]), Some("1138x779")),
        (Some((1138.0, 779.0)), "env")
    );
    assert_eq!(parse_size_setting(&a(&["/repo"]), None), (None, "default"));
    // 只认小写 x；非法值回退到下一来源。
    assert_eq!(
        parse_size_setting(&a(&["--size", "1200X800"]), None),
        (None, "default")
    );
    assert_eq!(
        parse_size_setting(&a(&["--size", "bad"]), Some("1138x779")),
        (Some((1138.0, 779.0)), "env")
    );
    assert_eq!(parse_size_setting(&[], Some("abc")), (None, "default"));
}

#[test]
fn first_positional_arg_skips_zoom_and_size_values() {
    let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        first_positional_arg(&a(&["--zoom", "0.5", "/repo"])),
        Some("/repo")
    );
    assert_eq!(
        first_positional_arg(&a(&["--size", "1138x779", "/repo"])),
        Some("/repo")
    );
    assert_eq!(first_positional_arg(&a(&["/repo"])), Some("/repo"));
    assert_eq!(first_positional_arg(&a(&["--zoom=0.5"])), None);
}

#[test]
fn parse_zoom_setting_prefers_flag_then_env_then_default() {
    let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    // 命令行 --zoom 优先于环境变量。
    assert_eq!(
        parse_zoom_setting(&a(&["--zoom", "0.5", "/repo"]), Some("2")),
        (0.5, "flag")
    );
    // --zoom=0.75 形式。
    assert_eq!(
        parse_zoom_setting(&a(&["--zoom=0.75"]), None),
        (0.75, "flag")
    );
    // 只有环境变量。
    assert_eq!(
        parse_zoom_setting(&a(&["/repo"]), Some("0.5")),
        (0.5, "env")
    );
    // 都没有 -> 1.0 / default。
    assert_eq!(parse_zoom_setting(&a(&["/repo"]), None), (1.0, "default"));
    // 命令行非法 -> 忽略并回落到环境变量。
    assert_eq!(
        parse_zoom_setting(&a(&["--zoom", "0", "/repo"]), Some("0.5")),
        (0.5, "env")
    );
    // 越界/NaN/inf 都忽略 -> default。
    assert_eq!(
        parse_zoom_setting(&a(&["/repo"]), Some("NaN")),
        (1.0, "default")
    );
    assert_eq!(
        parse_zoom_setting(&a(&["/repo"]), Some("inf")),
        (1.0, "default")
    );
    assert_eq!(
        parse_zoom_setting(&a(&["--zoom", "abc"]), None),
        (1.0, "default")
    );
    assert_eq!(parse_zoom_setting(&a(&[]), Some("10")), (1.0, "default"));
    assert_eq!(parse_zoom_setting(&a(&[]), Some("0.1")), (1.0, "default"));
    // 位置参数：跳过 --zoom 及其值。
    assert_eq!(
        first_positional_arg(&a(&["--zoom", "0.5", "/repo"])),
        Some("/repo")
    );
    assert_eq!(first_positional_arg(&a(&["/repo"])), Some("/repo"));
    assert_eq!(first_positional_arg(&a(&["--zoom=0.5"])), None);
}

#[test]
fn offscreen_sidebar_requests_and_uses_file_stats() {
    let dir = crate::git::test_support::repo_with_changes();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());

    wait_for(&mut ctx, &mut target, &mut app, |app| {
        app.current()
            .is_some_and(|session| session.snapshot.is_some() && !session.file_stats.is_empty())
    });

    let stats = app.current().unwrap().file_stats.clone();
    let find = |path: &str, area: DiffArea| -> Option<(u32, u32)> {
        stats
            .iter()
            .find(|stat| stat.path == Path::new(path) && stat.area == area)
            .map(|stat| (stat.additions, stat.deletions))
    };
    assert_eq!(find("tracked.txt", DiffArea::Unstaged), Some((1, 0)));
    assert_eq!(find("untracked.txt", DiffArea::Unstaged), Some((1, 0)));
    assert_eq!(find("new.txt", DiffArea::Staged), Some((0, 0)));

    // 再渲染一帧，确认带统计的侧边栏行渲染不 panic。
    ctx.frame(&mut target, &mut app);
    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}

#[test]
fn offscreen_renders_changes_sidebar() {
    let dir = crate::git::test_support::repo_with_changes();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());

    settle_snapshot(&mut ctx, &mut target, &mut app);

    let snapshot = app
        .current()
        .and_then(|session| session.snapshot.as_ref())
        .expect("snapshot loaded");
    let rows = flatten_rows(snapshot);
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows.iter()
            .filter(|row| row.section == ListSection::Staged)
            .count(),
        1
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row.section == ListSection::Unstaged)
            .count(),
        2
    );

    // 额外渲染一帧以确认渲染这些行不会 panic。
    ctx.frame(&mut target, &mut app);
    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}

#[test]
fn offscreen_keyboard_navigation_and_escape() {
    let dir = crate::git::test_support::repo_with_changes();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());

    settle_snapshot(&mut ctx, &mut target, &mut app);
    let snapshot = app
        .current()
        .and_then(|session| session.snapshot.as_ref())
        .expect("snapshot loaded");
    let rows = flatten_rows(snapshot);
    assert!(rows.len() >= 2);

    ctx.input.push_shortcut(Shortcut::new('j'));
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.view.selected, Some(rows[0].key()));

    ctx.input.push_key(Key::Down);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.view.focus, Some(rows[0].key()));

    ctx.input.push_key(Key::Down);
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.view.focus, Some(rows[1].key()));
    assert_eq!(app.view.selected, Some(rows[0].key()));

    ctx.input.push_key(Key::Escape);
    ctx.frame(&mut target, &mut app);
    assert!(app.view.selected.is_none());
    assert_eq!(app.view.focus, Some(rows[1].key()));

    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}
fn wait_for_snapshot(
    ctx: &mut Context,
    target: &mut Offscreen,
    app: &mut GitGApp,
    mut done: impl FnMut(&Snapshot) -> bool,
) {
    for _ in 0..200 {
        ctx.frame(target, app);
        let ready = app
            .current()
            .and_then(|session| session.snapshot.as_ref())
            .is_some_and(&mut done);
        if ready {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("snapshot condition not reached in time");
}

#[test]
fn commit_button_state_covers_all_rules() {
    // Unborn + staged + message -> 启用。
    let unborn_staged = Snapshot::new(
        HeadState::Unborn,
        vec![status("first.txt", Some(EntryKind::New), None, false)],
    );
    assert_eq!(commit_button_state(&unborn_staged, "first"), Ok(()));

    // 即使消息为空，冲突也会阻止。
    let conflict = sample_snapshot();
    assert_eq!(
        commit_button_state(&conflict, ""),
        Err(CommitBlock::Conflict)
    );
    assert_eq!(
        commit_button_state(&conflict, "msg"),
        Err(CommitBlock::Conflict)
    );

    // 空/空白消息会阻止。
    let staged = Snapshot::new(
        HeadState::Normal {
            branch: "main".into(),
            oid: "abc".into(),
            ahead: None,
            behind: None,
        },
        vec![status("a.txt", Some(EntryKind::Modified), None, false)],
    );
    assert_eq!(
        commit_button_state(&staged, "   \n"),
        Err(CommitBlock::EmptyMessage)
    );

    // 没有已暂存变更，但工作区有脏改动。
    let unstaged_only = Snapshot::new(
        HeadState::Unborn,
        vec![status("a.txt", None, Some(EntryKind::New), false)],
    );
    assert_eq!(
        commit_button_state(&unstaged_only, "msg"),
        Err(CommitBlock::NoStaged)
    );
    assert_eq!(
        commit_status_text(&unstaged_only, "msg"),
        "已暂存 0 个文件 · 没有已暂存的改动"
    );

    // 干净仓库。
    let clean = Snapshot::new(
        HeadState::Normal {
            branch: "main".into(),
            oid: "abc".into(),
            ahead: None,
            behind: None,
        },
        Vec::new(),
    );
    assert_eq!(commit_button_state(&clean, "msg"), Err(CommitBlock::Clean));
    assert_eq!(commit_button_state(&clean, ""), Err(CommitBlock::Clean));
    assert_eq!(
        commit_status_text(&clean, ""),
        "工作区干净 · 没有可提交的改动"
    );
}

#[test]
fn editing_gate_blocks_list_keys_and_esc_exits_input() {
    let dir = crate::git::test_support::repo_with_changes();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());
    settle_snapshot(&mut ctx, &mut target, &mut app);

    let snapshot = app
        .current()
        .and_then(|session| session.snapshot.as_ref())
        .expect("snapshot loaded");
    let rows = flatten_rows(snapshot);
    assert!(rows.len() >= 2);
    let first = rows[0].key();
    app.view.selected = Some(first.clone());

    // 模拟输入焦点，此时 J 和 Down 不得移动列表状态。
    app.view.commit_input_focused = true;
    assert!(app.is_editing());
    ctx.input.push_shortcut(Shortcut::new('j'));
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.view.selected, Some(first.clone()));

    app.view.commit_input_focused = true;
    ctx.input.push_key(Key::Down);
    ctx.frame(&mut target, &mut app);
    assert!(app.view.focus.is_none());

    app.view.commit_input_focused = true;
    ctx.input.push_key(Key::Escape);
    ctx.frame(&mut target, &mut app);
    assert!(!app.view.commit_input_focused);
    assert_eq!(app.view.selected, Some(first.clone()));

    // 关闭编辑后，J 再次移动选择。
    ctx.input.push_shortcut(Shortcut::new('j'));
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.view.selected, Some(rows[1].key()));

    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}

#[test]
fn offscreen_stage_commit_loop_normal_repo() {
    let dir = crate::git::test_support::repo_with_unstaged_change();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());

    wait_for_snapshot(&mut ctx, &mut target, &mut app, |snapshot| {
        snapshot
            .entries
            .iter()
            .any(|entry| entry.unstaged.is_some())
    });

    let path = PathBuf::from("tracked.txt");
    app.current().unwrap().handle.stage(path.clone());
    wait_for_snapshot(&mut ctx, &mut target, &mut app, |snapshot| {
        snapshot.entries.iter().any(|entry| entry.staged.is_some())
    });

    app.view.commit_message = "test: first".to_string();
    if let Some(snapshot) = app.current().and_then(|session| session.snapshot.as_ref()) {
        assert_eq!(
            commit_button_state(snapshot, &app.view.commit_message),
            Ok(())
        );
    }
    assert!(app.submit_commit());

    wait_for_snapshot(&mut ctx, &mut target, &mut app, |snapshot| {
        snapshot.entries.is_empty() && matches!(snapshot.head, HeadState::Normal { .. })
    });

    assert!(app.view.commit_message.is_empty());
    let toast = app.view.toast.as_ref().expect("toast after commit");
    assert_eq!(toast.kind, ToastKind::Info);
    assert!(toast.message.starts_with("已提交 "));
    assert!(toast.message.contains(" 到 "));
    assert_eq!(
        crate::git::test_support::latest_commit_subject(dir.path()).as_deref(),
        Some("test: first")
    );

    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}

#[test]
fn offscreen_stage_commit_loop_unborn_repo() {
    let dir = crate::git::test_support::repo_unborn();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());

    wait_for_snapshot(&mut ctx, &mut target, &mut app, |snapshot| {
        matches!(snapshot.head, HeadState::Unborn) && !snapshot.entries.is_empty()
    });

    let path = PathBuf::from("first.txt");
    app.current().unwrap().handle.stage(path.clone());
    wait_for_snapshot(&mut ctx, &mut target, &mut app, |snapshot| {
        snapshot.entries.iter().any(|entry| entry.staged.is_some())
    });

    app.view.commit_message = "test: first".to_string();
    // Unborn + staged + message 必须启用，以便进行首次提交。
    if let Some(snapshot) = app.current().and_then(|session| session.snapshot.as_ref()) {
        assert_eq!(
            commit_button_state(snapshot, &app.view.commit_message),
            Ok(())
        );
    }
    assert!(app.submit_commit());

    wait_for_snapshot(&mut ctx, &mut target, &mut app, |snapshot| {
        snapshot.entries.is_empty()
            && matches!(snapshot.head, HeadState::Normal { ref oid, .. } if !oid.is_empty())
    });

    assert!(app.view.commit_message.is_empty());
    let toast = app.view.toast.as_ref().expect("toast after first commit");
    assert_eq!(toast.kind, ToastKind::Info);
    assert!(toast.message.starts_with("已提交 "));
    assert_eq!(
        crate::git::test_support::latest_commit_subject(dir.path()).as_deref(),
        Some("test: first")
    );

    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}

#[test]
fn offscreen_ctrl_enter_submits_when_ready() {
    let dir = crate::git::test_support::repo_with_unstaged_change();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());

    wait_for_snapshot(&mut ctx, &mut target, &mut app, |snapshot| {
        snapshot
            .entries
            .iter()
            .any(|entry| entry.unstaged.is_some())
    });
    app.current()
        .unwrap()
        .handle
        .stage(PathBuf::from("tracked.txt"));
    wait_for_snapshot(&mut ctx, &mut target, &mut app, |snapshot| {
        snapshot.entries.iter().any(|entry| entry.staged.is_some())
    });

    app.view.commit_message = "test: shortcut".to_string();
    ctx.input.push_shortcut(Shortcut::new(Key::Enter).ctrl());
    ctx.frame(&mut target, &mut app);
    wait_for_snapshot(&mut ctx, &mut target, &mut app, |snapshot| {
        snapshot.entries.is_empty()
    });
    assert!(app.view.commit_message.is_empty());
    assert_eq!(
        crate::git::test_support::latest_commit_subject(dir.path()).as_deref(),
        Some("test: shortcut")
    );

    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}
#[test]
fn relative_time_boundaries() {
    let now = 1_700_000_000;
    assert_eq!(relative_time(now, now), "刚刚");
    assert_eq!(relative_time(now, now - 59), "刚刚");
    assert_eq!(relative_time(now, now - 60), "1 分钟前");
    assert_eq!(relative_time(now, now - 59 * 60), "59 分钟前");
    assert_eq!(relative_time(now, now - 3_600), "1 小时前");
    assert_eq!(relative_time(now, now - 86_400), "1 天前");
    assert_eq!(relative_time(now, now - 29 * 86_400), "29 天前");
    assert_eq!(relative_time(40 * 86_400, 0), "1970-01-01");
    assert_eq!(relative_time(now + 40 * 86_400, now), "2023-11-14");
}

fn graph_row(hash: &str) -> GraphRow {
    GraphRow {
        hash: hash.to_string(),
        subject: "subject".to_string(),
        author: "Test".to_string(),
        time: 0,
        parents: Vec::new(),
        refs: Vec::new(),
        lane: 0,
        edges: Vec::new(),
    }
}

#[test]
fn selected_commit_repairs_to_head_or_clears() {
    let mut view = ViewState::default();
    let rows = vec![graph_row("aaa")];
    repair_selected_commit(&mut view, &rows);
    assert_eq!(view.selected_commit.as_deref(), Some("aaa"));
    view.selected_commit = Some("bbb".to_string());
    repair_selected_commit(&mut view, &rows);
    assert_eq!(view.selected_commit.as_deref(), Some("aaa"));
    repair_selected_commit(&mut view, &[]);
    assert!(view.selected_commit.is_none());
}

fn wait_for_graph(
    ctx: &mut Context,
    target: &mut Offscreen,
    app: &mut GitGApp,
    mut done: impl FnMut(&RepoSession) -> bool,
) {
    for _ in 0..200 {
        ctx.frame(target, app);
        let ready = app
            .current()
            .is_some_and(|session| !session.graph_loading && done(session));
        if ready {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("graph condition not reached in time");
}

#[test]
fn offscreen_graph_shows_merge_history_and_selects_head() {
    let dir = crate::git::test_support::repo_with_merge_graph();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());

    wait_for_graph(&mut ctx, &mut target, &mut app, |session| {
        session.snapshot.is_some() && session.graph.len() == 3
    });

    let session = app.current().unwrap();
    assert_eq!(session.graph.len(), 3);
    let head_hash = session.graph[0].hash.clone();
    assert_eq!(session.graph[0].parents.len(), 2);
    assert!(matches!(
        session.snapshot.as_ref().map(|snapshot| &snapshot.head),
        Some(HeadState::Normal { oid, .. }) if oid == &head_hash
    ));
    assert_eq!(
        app.view.selected_commit.as_deref(),
        Some(head_hash.as_str())
    );

    ctx.frame(&mut target, &mut app);
    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}

#[test]
fn offscreen_graph_unborn_shows_empty_placeholder() {
    let dir = crate::git::test_support::repo_unborn();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());

    wait_for_graph(&mut ctx, &mut target, &mut app, |session| {
        session.snapshot.is_some()
    });
    assert!(app.current().unwrap().graph.is_empty());
    assert!(app.view.selected_commit.is_none());

    ctx.frame(&mut target, &mut app);
    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}

#[test]
fn offscreen_graph_click_selects_second_row() {
    let dir = crate::git::test_support::repo_with_merge_graph();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());

    wait_for_graph(&mut ctx, &mut target, &mut app, |session| {
        session.snapshot.is_some() && session.graph.len() == 3
    });
    let second_hash = app.current().unwrap().graph[1].hash.clone();
    assert_ne!(app.current().unwrap().graph[0].hash, second_hash);

    // Bar B 64 + 分隔条 = 65；main 从 280 sidebar + 1 分隔条 = 281 之后开始。
    // Header 34 + 分隔条 = 35；fixture 留下了 MERGE_HEAD，因此 sync bar 增加
    // 32 + 1；第二行中心 = 65 + 35 + 33 + 30 + 15。
    let x = 281.0 + 46.0 + 120.0;
    let y = 65.0 + 34.0 + 1.0 + 33.0 + 30.0 + 15.0;
    ctx.input.pointer = Some((x, y));
    ctx.input.pressed = true;
    ctx.frame(&mut target, &mut app);
    ctx.input.pointer = Some((x, y));
    ctx.input.released = true;
    ctx.frame(&mut target, &mut app);
    assert_eq!(
        app.view.selected_commit.as_deref(),
        Some(second_hash.as_str())
    );

    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}
#[test]
fn current_object_transitions_and_diff_keys() {
    assert_eq!(
        select_commit_object("abc"),
        CurrentObject::Commit {
            oid: "abc".to_string()
        }
    );
    assert_eq!(
        select_change_object(ListSection::Unstaged, Path::new("a.txt")),
        CurrentObject::Change {
            section: ListSection::Unstaged,
            path: PathBuf::from("a.txt")
        }
    );
    assert_eq!(
        escape_current_object(Some("abc")),
        Some(CurrentObject::Commit {
            oid: "abc".to_string()
        })
    );
    assert_eq!(escape_current_object(None), None);

    let mut view = ViewState {
        selected: Some(key(ListSection::Staged, "b.txt")),
        ..ViewState::default()
    };
    assert_eq!(
        current_object_from_selection(&view),
        Some(CurrentObject::Change {
            section: ListSection::Staged,
            path: PathBuf::from("b.txt")
        })
    );
    view.selected = None;
    view.selected_commit = Some("abc".to_string());
    assert_eq!(
        current_object_from_selection(&view),
        Some(CurrentObject::Commit {
            oid: "abc".to_string()
        })
    );

    let rows = flatten_rows(&sample_snapshot());
    view.current_object = Some(CurrentObject::Change {
        section: ListSection::Unstaged,
        path: PathBuf::from("missing.txt"),
    });
    repair_current_object(&mut view, &rows);
    assert_eq!(
        view.current_object,
        Some(CurrentObject::Commit {
            oid: "abc".to_string()
        })
    );
    view.current_object = Some(CurrentObject::Change {
        section: ListSection::Unstaged,
        path: PathBuf::from("untracked.txt"),
    });
    repair_current_object(&mut view, &rows);
    assert_eq!(
        view.current_object,
        Some(CurrentObject::Change {
            section: ListSection::Unstaged,
            path: PathBuf::from("untracked.txt")
        })
    );

    let commit_key = diff_key_for_commit("abc", Path::new("a.txt"));
    assert!(diff_key_matches(
        Some(&commit_key),
        &diff_key_for_commit("abc", Path::new("a.txt"))
    ));
    assert!(!diff_key_matches(
        Some(&commit_key),
        &diff_key_for_commit("def", Path::new("a.txt"))
    ));
    let change_key = diff_key_for_change(ListSection::Staged, Path::new("a.txt"));
    assert!(diff_key_matches(Some(&change_key), &change_key));
    assert!(!diff_key_matches(None, &change_key));
    assert_eq!(
        diff_area_for_section(ListSection::Conflict),
        DiffArea::Conflict
    );
    assert_eq!(
        section_for_diff_area(DiffArea::Unstaged),
        ListSection::Unstaged
    );
}

fn wait_for(
    ctx: &mut Context,
    target: &mut Offscreen,
    app: &mut GitGApp,
    mut done: impl FnMut(&GitGApp) -> bool,
) {
    for _ in 0..400 {
        ctx.frame(target, app);
        if done(app) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("condition not reached in time");
}

#[test]
fn offscreen_drawer_commit_and_change_diff_modes() {
    let dir = crate::git::test_support::repo_with_merge_graph();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());

    wait_for(&mut ctx, &mut target, &mut app, |app| {
        app.current().is_some_and(|session| {
            session.graph.len() == 3
                && !session.graph_loading
                && session.detail.is_some()
                && session.drawer_diff.is_some()
        })
    });

    let head_hash = app.current().unwrap().graph[0].hash.clone();
    assert_eq!(
        app.current().unwrap().detail_oid.as_deref(),
        Some(head_hash.as_str())
    );
    assert_eq!(app.view.commit_file, Some(PathBuf::from("b.txt")));
    assert!(matches!(
        &app.view.current_object,
        Some(CurrentObject::Commit { oid }) if oid == &head_hash
    ));

    app.view.diff_mode = DiffMode::Split;
    ctx.frame(&mut target, &mut app);

    std::fs::write(dir.path().join("base.txt"), "changed\n").unwrap();
    app.current().unwrap().handle.snapshot();
    wait_for(&mut ctx, &mut target, &mut app, |app| {
        app.current()
            .and_then(|session| session.snapshot.as_ref())
            .is_some_and(|snapshot| {
                snapshot.entries.iter().any(|entry| {
                    entry.path == Path::new("base.txt") && entry.unstaged.is_some()
                })
            })
    });

    app.view.current_object = Some(CurrentObject::Change {
        section: ListSection::Unstaged,
        path: PathBuf::from("base.txt"),
    });
    app.view.selected = Some(RowKey {
        section: ListSection::Unstaged,
        path: PathBuf::from("base.txt"),
    });
    wait_for(&mut ctx, &mut target, &mut app, |app| {
        app.current().is_some_and(|session| {
            session.drawer_diff_key
                == Some(DiffKey::Change {
                    section: ListSection::Unstaged,
                    path: PathBuf::from("base.txt"),
                })
                && session.drawer_diff.is_some()
        })
    });

    assert_eq!(app.view.diff_mode, DiffMode::Split);
    ctx.frame(&mut target, &mut app);
    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}

#[test]
fn index_indicator_state_covers_idle_indexing_and_done() {
    let base = Instant::now();
    // 从未索引 -> idle。
    assert_eq!(
        index_indicator_state(base, None, None, None),
        IndexIndicatorState::Idle
    );

    // 活跃信号在 100ms 前刷新 -> indexing。
    assert_eq!(
        index_indicator_state(
            base + Duration::from_millis(100),
            Some(base + Duration::from_millis(100)),
            None,
            None
        ),
        IndexIndicatorState::Indexing
    );

    // 活跃信号已过期，但最小 spinner 时间仍在持续 -> indexing。
    assert_eq!(
        index_indicator_state(
            base + Duration::from_millis(500),
            Some(base),
            Some(base + Duration::from_millis(800)),
            Some(base)
        ),
        IndexIndicatorState::Indexing
    );

    // 最小 spinner 时间已过且刚刚完成 -> done。
    assert_eq!(
        index_indicator_state(
            base + Duration::from_millis(900),
            None,
            Some(base + Duration::from_millis(800)),
            Some(base + Duration::from_millis(800))
        ),
        IndexIndicatorState::Done
    );

    // done 窗口已过（超过 1.5s）-> idle。
    assert_eq!(
        index_indicator_state(
            base + Duration::from_millis(2_400),
            None,
            Some(base + Duration::from_millis(800)),
            Some(base + Duration::from_millis(800))
        ),
        IndexIndicatorState::Idle
    );
}

#[test]
fn index_indicator_mark_active_and_done_keep_min_spin() {
    let base = Instant::now();
    let mut indicator = IndexIndicator::default();
    indicator.mark_active(base);
    assert_eq!(indicator.active_until, Some(base));
    assert_eq!(indicator.min_spin_until, Some(base + INDEX_MIN_SPIN));
    indicator.mark_done(base + Duration::from_millis(50));
    assert!(indicator.active_until.is_none());
    assert_eq!(
        indicator.last_done_at,
        Some(base + Duration::from_millis(50))
    );
    // spinner 保持可见直到最小 spinner 间隔结束。
    assert_eq!(
        index_indicator_state(
            base + Duration::from_millis(300),
            indicator.active_until,
            indicator.min_spin_until,
            indicator.last_done_at
        ),
        IndexIndicatorState::Indexing
    );
}

#[test]
fn commit_button_state_blocks_operation_in_progress() {
    let mut rebasing = Snapshot::new(
        HeadState::Normal {
            branch: "main".into(),
            oid: "abc".into(),
            ahead: None,
            behind: None,
        },
        vec![status("a.txt", Some(EntryKind::Modified), None, false)],
    );
    rebasing.op_state = RepoOpState::Rebasing {
        source: "feature".into(),
        target: "main".into(),
        step: 1,
        total: Some(2),
    };
    assert_eq!(
        commit_button_state(&rebasing, "msg"),
        Err(CommitBlock::OpInProgress)
    );
    assert_eq!(
        commit_button_state(&rebasing, ""),
        Err(CommitBlock::OpInProgress)
    );
    assert_eq!(
        commit_status_text(&rebasing, "msg"),
        CommitBlock::OpInProgress.reason()
    );

    // 冲突优先于 op_state。
    rebasing
        .entries
        .push(status("conflict.txt", None, None, true));
    assert_eq!(
        commit_button_state(&rebasing, "msg"),
        Err(CommitBlock::Conflict)
    );
}

#[test]
fn pull_strategy_choice_is_remembered() {
    let mut view = ViewState::default();
    assert_eq!(view.pull_strategy, PullStrategy::Merge);
    view.pull_menu_open = true;
    choose_pull_strategy(&mut view, PullStrategy::Rebase);
    assert_eq!(view.pull_strategy, PullStrategy::Rebase);
    assert!(!view.pull_menu_open);
    choose_pull_strategy(&mut view, PullStrategy::FfOnly);
    assert_eq!(view.pull_strategy, PullStrategy::FfOnly);
}

#[test]
fn offscreen_open_repo_loads_bar_b_worktrees_meta_and_graph() {
    let dir = crate::git::test_support::repo_with_merge_graph();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    assert_eq!(app.repos.len(), 1);
    assert_eq!(app.active, 0);
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());

    wait_for(&mut ctx, &mut target, &mut app, |app| {
        app.current().is_some_and(|session| {
            session.snapshot.is_some()
                && session.meta.is_some()
                && !session.graph_loading
                && session.graph.len() == 3
        })
    });

    let session = app.current().unwrap();
    assert!(
        session
            .meta
            .as_ref()
            .is_some_and(|meta| !meta.worktrees.is_empty())
    );
    assert_eq!(session.graph.len(), 3);
    assert!(!session.graph_has_more);
    assert_eq!(session.graph_total, Some(3));

    // 额外渲染一帧以确认带 worktree 标签页和图页脚的 Bar B 可以渲染。
    ctx.frame(&mut target, &mut app);
    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}

#[test]
fn offscreen_empty_repos_render_placeholder_without_panicking() {
    let mut app = GitGApp::default();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());
    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }
    assert!(app.repos.is_empty());
    assert!(!app.has_repo());
}

#[test]
fn offscreen_repo_tabs_switch_and_deduplicate_sessions() {
    let dir_a = crate::git::test_support::repo_with_merge_graph();
    let dir_b = crate::git::test_support::repo_with_changes();
    let mut app = GitGApp::default();
    app.open_repo(dir_a.path()).unwrap();
    app.open_repo(dir_b.path()).unwrap();
    assert_eq!(app.repos.len(), 2);
    assert_eq!(app.active, 1);

    app.activate_repo(0);
    assert_eq!(app.active, 0);
    let index = app.open_repo(dir_b.path()).unwrap();
    assert_eq!(index, 1);
    assert_eq!(app.repos.len(), 2);
    assert_eq!(app.active, 1);

    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}

#[test]
fn offscreen_fetch_error_clears_syncing_and_toasts() {
    let dir = crate::git::test_support::repo_with_unstaged_change();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());
    settle_snapshot(&mut ctx, &mut target, &mut app);

    app.current_mut().unwrap().start_fetch();
    assert!(app.current().unwrap().syncing);
    wait_for(&mut ctx, &mut target, &mut app, |app| {
        app.current().is_some_and(|session| !session.syncing) && app.view.toast.is_some()
    });
    let toast = app.view.toast.as_ref().expect("fetch error toast");
    assert_eq!(toast.kind, ToastKind::Error);
    assert!(toast.message.contains("origin"));

    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}

fn test_meta(
    op_state: RepoOpState,
    worktrees: Vec<WorktreeInfo>,
    branches: Vec<BranchInfo>,
) -> RepoMeta {
    RepoMeta {
        op_state,
        worktrees,
        branches,
        capabilities: Capabilities::default(),
    }
}

fn test_worktree(branch: &str, path: &Path, upstream: Option<&str>) -> WorktreeInfo {
    WorktreeInfo {
        name: "repo".to_string(),
        branch: Some(branch.to_string()),
        path: path.to_path_buf(),
        is_current: true,
        is_main: true,
        upstream: upstream.map(str::to_string),
        ahead: None,
        behind: None,
        dirty_count: None,
        detached: false,
        head_oid: Some("abc123".to_string()),
    }
}

fn test_branch(name: &str, is_current: bool, upstream: Option<&str>) -> BranchInfo {
    BranchInfo {
        name: name.to_string(),
        is_current,
        is_remote: false,
        upstream: upstream.map(str::to_string),
        remote: None,
        ahead: None,
        behind: None,
        oid: "abc123".to_string(),
    }
}

fn normal_snapshot(branch: &str) -> Snapshot {
    Snapshot::new(
        HeadState::Normal {
            branch: branch.to_string(),
            oid: "abc123".to_string(),
            ahead: None,
            behind: None,
        },
        Vec::new(),
    )
}

#[test]
fn sync_target_shows_the_remote_name_not_the_upstream_branch() {
    let dir = crate::git::test_support::repo_unborn();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let session = app.current_mut().unwrap();
    // 没有上游时退回 origin。
    assert_eq!(sync_target(session), "origin");
    assert_eq!(remote_name("origin/main"), Some("origin".to_string()));
    assert_eq!(
        remote_name("upstream/feature/x"),
        Some("upstream".to_string())
    );
    assert_eq!(remote_name("origin"), None);
    assert_eq!(remote_name("/main"), None);
}

#[test]
fn toast_from_git_error_keeps_readable_text_and_raw_detail() {
    let err = GitError {
        kind: GitErrorKind::Auth,
        user_message: "认证失败 · 请检查令牌、凭据助手或 SSH 密钥".to_string(),
        detail: "Auth: unexpected http status code: 401".to_string(),
    };
    let toast = Toast::git_error(&err);
    // 主文案只有可读提示，底层原文留在 detail 里供悬停/复制。
    assert_eq!(toast.kind, ToastKind::Error);
    assert_eq!(toast.message, err.user_message);
    assert!(!toast.message.contains("unexpected http"));
    assert_eq!(toast.detail, err.detail);
    // 没有底层错误时 detail 为空，不挂悬停提示。
    assert!(Toast::info("已提交 abc1234").detail.is_empty());
}

#[test]
fn pick_sync_bar_respects_priority_order() {
    let dir = crate::git::test_support::repo_unborn();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let session = app.current_mut().unwrap();
    session.snapshot = Some(Snapshot::new(
        HeadState::Normal {
            branch: "main".to_string(),
            oid: "abc123".to_string(),
            ahead: None,
            behind: None,
        },
        vec![
            status("conflict.txt", None, None, true),
            status("other.txt", None, None, true),
        ],
    ));
    session.meta = Some(test_meta(
        RepoOpState::Merging {
            source: "feature".to_string(),
            target: "main".to_string(),
        },
        Vec::new(),
        Vec::new(),
    ));
    session.push_rejected = Some(Some(2));
    session.syncing = true;
    session.sync_progress = Some(SyncProgress {
        op: SyncOp::Fetch,
        stage: "counting".to_string(),
        done: 3,
        total: Some(10),
        percent: Some(30),
    });

    match pick_sync_bar(session) {
        SyncBarState::Progress(progress) => {
            assert_eq!(progress.op, Some(SyncOp::Fetch));
            assert_eq!(progress.stage.as_deref(), Some("counting"));
            assert_eq!(progress.done, Some(3));
            assert_eq!(progress.total, Some(10));
            assert_eq!(progress.percent, Some(30));
        }
        other => panic!("expected progress state, got {other:?}"),
    }

    session.syncing = false;
    session.sync_progress = None;
    assert_eq!(
        pick_sync_bar(session),
        SyncBarState::Merge {
            source: "feature".to_string(),
            target: "main".to_string(),
            conflicts: 2,
        }
    );

    // op 态分支全覆盖：Rebasing 带步进、CherryPick/Revert 走 OtherOp。
    session.meta.as_mut().unwrap().op_state = RepoOpState::Rebasing {
        source: "feature".to_string(),
        target: "main".to_string(),
        step: 2,
        total: Some(5),
    };
    assert_eq!(
        pick_sync_bar(session),
        SyncBarState::Rebase {
            source: "feature".to_string(),
            target: "main".to_string(),
            step: 2,
            total: Some(5),
            conflicts: 2,
        }
    );
    session.meta.as_mut().unwrap().op_state = RepoOpState::CherryPick {
        source: "abc123".to_string(),
        target: "main".to_string(),
    };
    assert_eq!(
        pick_sync_bar(session),
        SyncBarState::OtherOp {
            label: "Cherry-pick 中".to_string(),
            conflicts: 2,
            rebasing: false,
        }
    );
    session.meta.as_mut().unwrap().op_state = RepoOpState::Revert {
        source: "def456".to_string(),
        target: "main".to_string(),
    };
    assert_eq!(
        pick_sync_bar(session),
        SyncBarState::OtherOp {
            label: "Revert 中".to_string(),
            conflicts: 2,
            rebasing: false,
        }
    );

    session.meta.as_mut().unwrap().op_state = RepoOpState::None;
    assert_eq!(
        pick_sync_bar(session),
        SyncBarState::Rejected {
            branch: "main".to_string(),
            remote_ahead: Some(2),
        }
    );

    session.push_rejected = None;
    assert_eq!(pick_sync_bar(session), SyncBarState::None);
    session.handle.shutdown();
    wait_worker_exit(session);
}

#[test]
fn sync_bar_texts_cover_reject_merge_and_rebase() {
    let rejected = rejected_sync_text("main", Some(3), "origin");
    assert!(rejected.contains("推送被拒（非快进）"));
    assert!(rejected.contains("origin/main"));
    assert!(rejected.contains("3 个本地没有的提交"));
    let rejected_unknown = rejected_sync_text("feature", None, "origin");
    assert!(rejected_unknown.contains("origin/feature"));
    assert!(rejected_unknown.contains("远端有新提交"));
    // 远端名来自参数,不再写死 origin:upstream 在 fork 时报 fork/branch。
    let rejected_fork = rejected_sync_text("main", Some(1), "fork");
    assert!(rejected_fork.contains("fork/main"));
    assert!(!rejected_fork.contains("origin"));

    let merge_conflicts = merge_sync_text("feature", "main", 2);
    assert!(merge_conflicts.contains("合并中 · feature → main"));
    assert!(merge_conflicts.contains("还有 2 个冲突未解决"));
    assert!(merge_conflicts.contains("继续合并"));
    let merge_clean = merge_sync_text("feature", "main", 0);
    assert!(merge_clean.contains("合并中 · feature → main"));
    assert!(merge_clean.contains("冲突已全部标记为已解决，可以继续"));

    let rebase_step = rebase_sync_text("feature", "main", 2, Some(5), 1);
    assert!(rebase_step.contains("变基中 2/5 · feature → main"));
    assert!(rebase_step.contains("还有 1 个冲突未解决"));
    let rebase_total_none = rebase_sync_text("feature", "main", 2, None, 0);
    assert!(rebase_total_none.contains("变基中 2 · feature → main"));
    assert!(rebase_total_none.contains("冲突已全部标记为已解决，可以继续"));
}

#[test]
fn push_entry_uses_upstream_presence() {
    let dir = crate::git::test_support::repo_unborn();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let session = app.current_mut().unwrap();
    session.snapshot = Some(normal_snapshot("main"));
    let path = session.path.clone();

    // 无 metadata：假设 upstream 存在并直接 push。
    assert_eq!(push_entry(session), PushEntry::PushNow);

    // worktree 报告无 upstream 且分支也报告没有：首次 push 模态框。
    session.meta = Some(test_meta(
        RepoOpState::None,
        vec![test_worktree("main", &path, None)],
        vec![test_branch("main", true, None)],
    ));
    assert_eq!(
        push_entry(session),
        PushEntry::FirstPush {
            branch: "main".to_string(),
            remote: "origin".to_string(),
        }
    );

    // 首次推送报真实远端:branch.<name>.remote(BranchInfo.remote)优先,
    // 弹框不再写死 origin(与引擎 push_branch_impl 的远程解析同口径)。
    session.meta = Some(test_meta(
        RepoOpState::None,
        vec![test_worktree("main", &path, None)],
        vec![BranchInfo {
            remote: Some("fork".to_string()),
            ..test_branch("main", true, None)
        }],
    ));
    assert_eq!(
        push_entry(session),
        PushEntry::FirstPush {
            branch: "main".to_string(),
            remote: "fork".to_string(),
        }
    );

    // worktree 存在 upstream：直接 push。
    session.meta = Some(test_meta(
        RepoOpState::None,
        vec![test_worktree("main", &path, Some("origin/main"))],
        vec![test_branch("main", true, Some("origin/main"))],
    ));
    assert_eq!(push_entry(session), PushEntry::PushNow);

    // worktree 无 upstream，但当前分支 metadata 有：直接 push。
    session.meta = Some(test_meta(
        RepoOpState::None,
        vec![test_worktree("main", &path, None)],
        vec![test_branch("main", true, Some("origin/main"))],
    ));
    assert_eq!(push_entry(session), PushEntry::PushNow);

    // meta 完全没有当前 worktree/分支：假设 upstream 存在。
    session.meta = Some(test_meta(RepoOpState::None, Vec::new(), Vec::new()));
    assert_eq!(push_entry(session), PushEntry::PushNow);
    session.handle.shutdown();
    wait_worker_exit(session);
}

fn repo_with_merge_conflict() -> tempfile::TempDir {
    use git2::{IndexAddOption, MergeOptions, Oid, Repository, Signature};
    use std::fs;

    fn write(root: &Path, name: &str, content: &str) {
        fs::write(root.join(name), content).expect("write fixture file");
    }
    fn commit_all(repo: &Repository, message: &str) -> Oid {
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

    let dir = tempfile::tempdir().expect("tempdir");
    let repo = Repository::init(dir.path()).expect("init repo");
    {
        let mut config = repo.config().expect("repo config");
        config.set_str("user.name", "Test").expect("user.name");
        config
            .set_str("user.email", "test@example.com")
            .expect("user.email");
    }
    write(dir.path(), "conflict.txt", "base\n");
    let base = commit_all(&repo, "base");
    let main_branch = repo
        .head()
        .expect("head")
        .shorthand()
        .expect("branch name")
        .to_string();
    repo.branch(
        "other",
        &repo.find_commit(base).expect("base commit"),
        false,
    )
    .expect("create branch other");

    write(dir.path(), "conflict.txt", "ours\n");
    commit_all(&repo, "ours");

    repo.set_head("refs/heads/other").expect("set head other");
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    repo.checkout_head(Some(&mut checkout))
        .expect("checkout other");
    write(dir.path(), "conflict.txt", "theirs\n");
    let theirs = commit_all(&repo, "theirs");

    repo.set_head(&format!("refs/heads/{main_branch}"))
        .expect("set head main");
    let mut checkout = git2::build::CheckoutBuilder::new();
    checkout.force();
    repo.checkout_head(Some(&mut checkout))
        .expect("checkout main");

    let annotated = repo.find_annotated_commit(theirs).expect("annotated");
    let mut options = MergeOptions::new();
    repo.merge(&[&annotated], Some(&mut options), None)
        .expect("merge other");
    let git_dir = repo.path().to_path_buf();
    fs::write(git_dir.join("MERGE_HEAD"), format!("{theirs}\n")).expect("MERGE_HEAD");
    fs::write(git_dir.join("MERGE_MSG"), "Merge branch 'other'\n").expect("MERGE_MSG");
    dir
}

#[test]
fn offscreen_conflict_merge_shows_sync_bar_and_autoselects_conflict() {
    let dir = repo_with_merge_conflict();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());

    wait_for(&mut ctx, &mut target, &mut app, |app| {
        app.current()
            .is_some_and(|session| session.snapshot.is_some() && session.meta.is_some())
    });

    {
        let session = app.current().unwrap();
        match pick_sync_bar(session) {
            SyncBarState::Merge {
                source,
                target,
                conflicts,
            } => {
                assert_eq!(source, "other");
                assert!(!target.is_empty());
                assert_eq!(conflicts, 1);
            }
            other => panic!("expected merge sync bar, got {other:?}"),
        }
    }
    let conflict_path = PathBuf::from("conflict.txt");
    assert_eq!(
        app.view.current_object,
        Some(CurrentObject::Change {
            section: ListSection::Conflict,
            path: conflict_path.clone(),
        })
    );

    wait_for(&mut ctx, &mut target, &mut app, |app| {
        app.current().is_some_and(|session| {
            session.drawer_diff_key
                == Some(diff_key_for_change(ListSection::Conflict, &conflict_path))
                && session.drawer_diff.is_some()
        })
    });
    {
        let session = app.current().unwrap();
        let diff = session.drawer_diff.as_ref().expect("conflict diff");
        assert!(!diff.binary);
        let markers = diff
            .hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .filter(|line| line.content.starts_with("======="))
            .count();
        assert!(markers >= 1);
    }

    ctx.frame(&mut target, &mut app);
    app.view.diff_mode = DiffMode::Split;
    ctx.frame(&mut target, &mut app);
    app.view.diff_mode = DiffMode::Unified;

    app.view.modal = Some(Modal::ForceWithLease {
        remote_ahead: Some(2),
    });
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    assert!(matches!(
        app.view.modal,
        Some(Modal::ForceWithLease {
            remote_ahead: Some(2)
        })
    ));

    for modal in [
        Modal::AbortOp {
            op: "变基".to_string(),
        },
        Modal::ContinueBlocked {
            conflicts: 1,
            label: "继续合并".to_string(),
        },
    ] {
        app.view.modal = Some(modal);
        ctx.frame(&mut target, &mut app);
    }
    assert!(app.view.modal.is_some());

    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}

/// D1 回归钉:模态框打开时 app 层不再把 Enter 劫持成「确认」。
/// 确认按钮在对话框打开时被 focus_on_open 提名为默认焦点(Enter=确认仍成立);
/// Shift+Tab 移到「取消」后 Enter 应取消而非确认——旧行为 take_key(Enter)
/// 在按钮看到键之前就吞掉了它,焦点在取消上按 Enter 也会执行确认。
#[test]
fn offscreen_modal_enter_activates_focused_button_not_hijacked() {
    let dir = repo_with_merge_conflict();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());
    wait_for(&mut ctx, &mut target, &mut app, |app| {
        app.current().is_some_and(|s| {
            s.snapshot
                .as_ref()
                .is_some_and(|snap| matches!(snap.op_state, RepoOpState::Merging { .. }))
                && s.pending_meta.is_none()
        })
    });

    // 取消路径:Shift+Tab 到「取消」,Enter 应取消,合并态保留。
    app.view.modal = Some(Modal::AbortOp {
        op: "合并".to_string(),
    });
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    assert!(app.view.modal.is_some(), "对话框应先处于打开状态");
    ctx.input.shift = true;
    ctx.input.push_key(Key::Tab);
    ctx.input.shift = false;
    ctx.frame(&mut target, &mut app);
    ctx.input.push_key(Key::Enter);
    ctx.frame(&mut target, &mut app);
    assert!(
        app.view.modal.is_none(),
        "Enter 应激活聚焦中的按钮(取消)并关闭对话框"
    );
    // 没走确认:事件静置后仍应是合并中。
    for _ in 0..20 {
        ctx.frame(&mut target, &mut app);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        app.current().is_some_and(|s| s
            .snapshot
            .as_ref()
            .is_some_and(|snap| matches!(snap.op_state, RepoOpState::Merging { .. }))),
        "取消后应仍在合并中(确认才会中止)"
    );

    // 确认路径:重开对话框,不动焦点,Enter 激活默认提名的确认按钮。
    app.view.modal = Some(Modal::AbortOp {
        op: "合并".to_string(),
    });
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    ctx.input.push_key(Key::Enter);
    ctx.frame(&mut target, &mut app);
    assert!(
        app.view.modal.is_none(),
        "Enter 应激活默认聚焦的确认按钮(中止)"
    );
    wait_for(&mut ctx, &mut target, &mut app, |app| {
        app.current().is_some_and(|s| {
            s.snapshot
                .as_ref()
                .is_some_and(|snap| !matches!(snap.op_state, RepoOpState::Merging { .. }))
        })
    });

    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}

#[test]
fn build_badge_menu_covers_local_current_non_current_remote_and_non_clickable() {
    let meta = test_meta(
        RepoOpState::None,
        Vec::new(),
        vec![
            BranchInfo {
                ahead: Some(2),
                behind: Some(3),
                ..test_branch("main", true, Some("origin/main"))
            },
            BranchInfo {
                ahead: Some(1),
                behind: Some(4),
                ..test_branch("feat/graph", false, Some("origin/feat/graph"))
            },
            test_branch("noup", false, None),
        ],
    );

    let current = build_badge_menu("main", RefKind::LocalBranch, Some("main"), Some(&meta));
    let labels: Vec<&str> = current.iter().map(|item| item.label.as_str()).collect();
    assert_eq!(labels, vec!["拉取 main", "推送 main"]);
    assert_eq!(current[0].hint, "仅快进 · ↓3");
    assert_eq!(current[1].hint, "↑2");
    assert_eq!(current[0].action, BadgeMenuAction::Pull);
    assert_eq!(current[1].action, BadgeMenuAction::Push);

    let other = build_badge_menu(
        "feat/graph",
        RefKind::LocalBranch,
        Some("main"),
        Some(&meta),
    );
    let labels: Vec<&str> = other.iter().map(|item| item.label.as_str()).collect();
    assert_eq!(
        labels,
        vec![
            "检出 feat/graph",
            "拉取 feat/graph",
            "推送 feat/graph",
            "合并 feat/graph 到 main",
            "把 main 变基到 feat/graph",
        ]
    );
    assert_eq!(other[1].hint, "仅快进 · ↓4");
    assert_eq!(other[2].hint, "↑1");
    assert!(other[3].separator_before);
    assert!(!other[4].separator_before);
    assert_eq!(other[0].action, BadgeMenuAction::Checkout);
    assert_eq!(other[3].action, BadgeMenuAction::Merge);
    assert_eq!(other[4].action, BadgeMenuAction::Rebase);

    let no_upstream = build_badge_menu("noup", RefKind::LocalBranch, Some("main"), Some(&meta));
    let noup_pull = no_upstream
        .iter()
        .find(|item| item.action == BadgeMenuAction::Pull)
        .unwrap();
    let noup_push = no_upstream
        .iter()
        .find(|item| item.action == BadgeMenuAction::Push)
        .unwrap();
    assert_eq!(noup_pull.hint, "无上游");
    assert_eq!(noup_push.hint, "首次设上游");

    let remote = build_badge_menu("origin/main", RefKind::Remote, Some("main"), Some(&meta));
    let labels: Vec<&str> = remote.iter().map(|item| item.label.as_str()).collect();
    assert_eq!(
        labels,
        vec![
            "抓取 origin",
            "合并 origin/main 到 main",
            "把 main 变基到 origin/main",
        ]
    );
    assert_eq!(remote[0].action, BadgeMenuAction::Fetch);
    assert!(remote.iter().all(|item| item.hint.is_empty()));

    assert!(build_badge_menu("#v1", RefKind::Tag, Some("main"), Some(&meta)).is_empty());
    assert!(build_badge_menu("HEAD", RefKind::Head, Some("main"), Some(&meta)).is_empty());
}

#[test]
fn badge_menu_closes_on_escape_outside_click_and_scroll() {
    let dir = crate::git::test_support::repo_with_merge_graph();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());
    wait_for_graph(&mut ctx, &mut target, &mut app, |session| {
        session.snapshot.is_some() && session.graph.len() == 3
    });
    let open_menu = || {
        Some(BadgeMenuState {
            ref_name: "main".to_string(),
            kind: RefKind::LocalBranch,
            anchor_x: 350.0,
            anchor_y: 140.0,
        })
    };

    app.view.badge_menu = open_menu();
    ctx.input.push_key(Key::Escape);
    ctx.frame(&mut target, &mut app);
    assert!(app.view.badge_menu.is_none());

    app.view.badge_menu = open_menu();
    ctx.frame(&mut target, &mut app);
    ctx.input.pointer = Some((10.0, 10.0));
    ctx.input.pressed = true;
    ctx.frame(&mut target, &mut app);
    assert!(app.view.badge_menu.is_none());

    app.view.badge_menu = open_menu();
    ctx.frame(&mut target, &mut app);
    ctx.input.scroll = -24.0;
    ctx.frame(&mut target, &mut app);
    assert!(app.view.badge_menu.is_none());

    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}

#[test]
fn switching_repo_clears_badge_menu() {
    let first = crate::git::test_support::repo_with_merge_graph();
    let second = crate::git::test_support::repo_with_changes();
    let mut app = GitGApp::default();
    app.open_repo(first.path()).unwrap();
    app.view.badge_menu = Some(BadgeMenuState {
        ref_name: "main".to_string(),
        kind: RefKind::LocalBranch,
        anchor_x: 350.0,
        anchor_y: 140.0,
    });
    app.open_repo(second.path()).unwrap();
    assert_eq!(app.active, 1);
    assert!(app.view.badge_menu.is_none());

    app.view.badge_menu = Some(BadgeMenuState {
        ref_name: "main".to_string(),
        kind: RefKind::LocalBranch,
        anchor_x: 350.0,
        anchor_y: 140.0,
    });
    app.activate_repo(0);
    assert_eq!(app.active, 0);
    assert!(app.view.badge_menu.is_none());

    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}

#[test]
fn offscreen_badge_menu_renders_and_badge_click_opens_menu() {
    let dir = crate::git::test_support::repo_with_merge_graph();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());
    wait_for_graph(&mut ctx, &mut target, &mut app, |session| {
        session.snapshot.is_some() && session.graph.len() == 3
    });
    let head_hash = app.current().unwrap().graph[0].hash.clone();
    let head_branch = match app
        .current()
        .and_then(|session| session.snapshot.as_ref())
        .map(|snapshot| &snapshot.head)
    {
        Some(HeadState::Normal { branch, .. }) => branch.clone(),
        other => panic!("expected normal head, got {other:?}"),
    };
    assert_eq!(
        app.view.selected_commit.as_deref(),
        Some(head_hash.as_str())
    );

    app.view.badge_menu = Some(BadgeMenuState {
        ref_name: head_branch.clone(),
        kind: RefKind::LocalBranch,
        anchor_x: 360.0,
        anchor_y: 134.0,
    });
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    assert!(app.view.badge_menu.is_some());
    app.view.badge_menu = None;

    let y = 65.0 + 34.0 + 1.0 + 33.0 + 15.0;
    let mut opened = false;
    for x in [380.0, 390.0, 400.0, 410.0, 420.0] {
        app.view.badge_menu = None;
        ctx.input.pointer = Some((x, y));
        ctx.input.pressed = true;
        ctx.frame(&mut target, &mut app);
        ctx.input.pointer = Some((x, y));
        ctx.input.released = true;
        ctx.frame(&mut target, &mut app);
        if app.view.badge_menu.is_some() {
            opened = true;
            break;
        }
    }
    assert!(
        opened,
        "clicking the local branch badge should open the menu"
    );
    let state = app.view.badge_menu.clone().expect("badge menu state");
    assert_eq!(state.ref_name, head_branch);
    assert_eq!(state.kind, RefKind::LocalBranch);
    assert_eq!(
        app.view.selected_commit.as_deref(),
        Some(head_hash.as_str())
    );

    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}
#[test]
fn is_auto_rescan_due_covers_all_branches() {
    let last = Instant::now();
    let later = last + AUTO_RESCAN_INTERVAL + Duration::from_millis(1);
    let earlier = last + Duration::from_millis(500);

    assert!(is_auto_rescan_due(later, None, false, false, false));
    assert!(is_auto_rescan_due(later, Some(last), false, false, false));
    assert!(!is_auto_rescan_due(
        earlier,
        Some(last),
        false,
        false,
        false
    ));
    assert!(!is_auto_rescan_due(later, Some(last), true, false, false));
    assert!(!is_auto_rescan_due(later, Some(last), false, true, false));
    assert!(!is_auto_rescan_due(later, Some(last), false, false, true));
    assert!(!is_auto_rescan_due(later, None, true, true, true));
}

#[test]
fn drop_paths_to_actions_opens_dirs_and_toasts_files() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("note.txt");
    std::fs::write(&file, "hello").unwrap();
    let missing = dir.path().join("missing");
    let paths = vec![dir.path().to_path_buf(), file.clone(), missing.clone()];
    let actions = drop_paths_to_actions(&paths);
    assert_eq!(actions.len(), 3);
    assert_eq!(actions[0], DropAction::Open(dir.path().to_path_buf()));
    match &actions[1] {
        DropAction::Toast(message) => assert!(message.contains("文件夹")),
        other => panic!("expected toast for file, got {other:?}"),
    }
    match &actions[2] {
        DropAction::Toast(message) => assert!(message.contains("文件夹")),
        other => panic!("expected toast for missing path, got {other:?}"),
    }
}

#[test]
fn open_repo_records_recent_only_on_success() {
    let dir = crate::git::test_support::repo_with_changes();
    let config = tempfile::tempdir().unwrap();
    let recent_file = config.path().join("gitg").join("recent.txt");
    let mut app = GitGApp {
        recent_path: Some(recent_file.clone()),
        ..GitGApp::default()
    };

    app.open_repo(dir.path()).unwrap();
    let canonical = dir.path().canonicalize().unwrap();
    assert_eq!(app.recent, vec![canonical.clone()]);
    assert_eq!(
        crate::recent::load_recent(&recent_file),
        vec![canonical.clone()]
    );

    let not_repo = tempfile::tempdir().unwrap();
    assert!(app.open_repo(not_repo.path()).is_err());
    assert_eq!(app.recent, vec![canonical.clone()]);
    assert_eq!(
        crate::recent::load_recent(&recent_file),
        vec![canonical.clone()]
    );

    app.remove_recent(&canonical);
    assert!(app.recent.is_empty());
    assert!(crate::recent::load_recent(&recent_file).is_empty());
    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}

#[test]
fn close_repo_shuts_down_and_returns_to_empty_state() {
    let dir_a = crate::git::test_support::repo_with_changes();
    let dir_b = crate::git::test_support::repo_with_unstaged_change();
    let mut app = GitGApp::default();
    app.open_repo(dir_a.path()).unwrap();
    app.open_repo(dir_b.path()).unwrap();
    assert_eq!(app.repos.len(), 2);
    assert_eq!(app.active, 1);

    app.close_repo(1);
    assert_eq!(app.repos.len(), 1);
    assert_eq!(app.active, 0);

    app.close_repo(0);
    assert!(app.repos.is_empty());
    assert_eq!(app.active, 0);

    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    assert!(!app.has_repo());
}

#[test]
fn offscreen_empty_state_with_recent_list_renders() {
    let mut app = GitGApp {
        recent: vec![
            PathBuf::from("/tmp/gitg-recent-one"),
            PathBuf::from("/tmp/gitg-recent-two"),
        ],
        ..GitGApp::default()
    };
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());
    for _ in 0..3 {
        ctx.frame(&mut target, &mut app);
    }
    assert!(app.repos.is_empty());
    assert_eq!(app.recent.len(), 2);
}

#[test]
fn offscreen_dropped_file_toasts_and_dropped_repo_opens() {
    let repo = crate::git::test_support::repo_with_changes();
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("dropped.txt");
    std::fs::write(&file, "x").unwrap();
    let mut app = GitGApp::default();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());

    ctx.input.dropped.push(file);
    ctx.frame(&mut target, &mut app);
    assert!(app.repos.is_empty());
    let toast = app.view.toast.as_ref().expect("file drop toast");
    assert_eq!(toast.kind, ToastKind::Error);
    assert!(toast.message.contains("文件夹"));

    ctx.input.dropped.push(repo.path().to_path_buf());
    ctx.frame(&mut target, &mut app);
    assert_eq!(app.repos.len(), 1);
    ctx.frame(&mut target, &mut app);
    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}

#[test]
fn section_bulk_action_only_for_non_empty_staged_and_unstaged() {
    assert_eq!(
        section_bulk_action(ListSection::Staged, 2),
        Some(BulkAction::UnstageAll)
    );
    assert_eq!(
        section_bulk_action(ListSection::Unstaged, 1),
        Some(BulkAction::StageAll)
    );
    assert_eq!(section_bulk_action(ListSection::Staged, 0), None);
    assert_eq!(section_bulk_action(ListSection::Unstaged, 0), None);
    assert_eq!(section_bulk_action(ListSection::Conflict, 3), None);
    assert_eq!(BulkAction::StageAll.label(), "全部暂存");
    assert_eq!(BulkAction::UnstageAll.label(), "全部取消");
}

#[test]
fn theme_mode_toggles_and_maps_to_appearance() {
    let mode = ThemeMode::default();
    assert_eq!(mode, ThemeMode::Night);
    assert_eq!(mode.appearance(), Appearance::Dark);
    assert_eq!(mode.icon(), "◐");
    assert!(mode.toggle_tooltip().contains("晴昼"));

    let day = mode.toggled();
    assert_eq!(day, ThemeMode::Day);
    assert_eq!(day.appearance(), Appearance::Light);
    assert_eq!(day.icon(), "☀");
    assert!(day.toggle_tooltip().contains("夜航"));
    assert_eq!(day.toggled(), ThemeMode::Night);
}

#[test]
fn offscreen_f5_refreshes_even_while_commit_input_focused() {
    let dir = crate::git::test_support::repo_with_changes();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());
    settle_snapshot(&mut ctx, &mut target, &mut app);

    let session = app.current_mut().expect("session");
    session.index_indicator = IndexIndicator::default();
    app.view.commit_input_focused = true;
    ctx.input.push_key(Key::F5);
    ctx.frame(&mut target, &mut app);
    let session = app.current().expect("session");
    assert!(
        session.index_indicator.active_until.is_some()
            || session.index_indicator.last_done_at.is_some()
    );
    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}

#[test]
fn offscreen_clean_repo_renders_clean_changes_state() {
    let dir = crate::git::test_support::repo_clean();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());
    wait_for(&mut ctx, &mut target, &mut app, |app| {
        app.current()
            .and_then(|session| session.snapshot.as_ref())
            .is_some_and(|snapshot| snapshot.entries.is_empty())
    });
    assert!(flatten_rows(app.current().unwrap().snapshot.as_ref().unwrap()).is_empty());
    ctx.frame(&mut target, &mut app);
    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}

#[test]
fn offscreen_sync_walkthrough_renders_all_five_states() {
    let dir = crate::git::test_support::repo_with_unstaged_change();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());
    // 等 snapshot 与 meta 都落地:open_repo 一次下发三条命令,settle_snapshot 只等
    // snapshot。只等 snapshot 时,迟到的真实 Meta 会在第 4 步之后覆盖注入的假
    // meta,op_state 落回 None 使断言 flaky(姊妹测试等双条件,从未红)。
    wait_for(&mut ctx, &mut target, &mut app, |app| {
        app.current().is_some_and(|session| {
            session.snapshot.is_some()
                && session.meta.is_some()
                && session.pending_meta.is_none()
        })
    });

    // 1. 同步中的进度条。
    {
        let session = app.current_mut().unwrap();
        session.syncing = true;
        session.syncing_op = Some(SyncOp::Fetch);
        session.sync_progress = Some(SyncProgress {
            op: SyncOp::Fetch,
            stage: "counting".to_string(),
            done: 3,
            total: Some(10),
            percent: Some(30),
        });
    }
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    assert!(matches!(
        pick_sync_bar(app.current().unwrap()),
        SyncBarState::Progress(_)
    ));

    // 2. 非快进拒绝条。
    {
        let session = app.current_mut().unwrap();
        session.syncing = false;
        session.syncing_op = None;
        session.sync_progress = None;
        session.push_rejected = Some(Some(2));
    }
    ctx.frame(&mut target, &mut app);
    assert!(matches!(
        pick_sync_bar(app.current().unwrap()),
        SyncBarState::Rejected { .. }
    ));

    // 3. 首次 push 确认模态框。
    {
        let session = app.current_mut().unwrap();
        session.push_rejected = None;
    }
    app.view.modal = Some(Modal::FirstPush {
        branch: "main".to_string(),
        remote: "origin".to_string(),
    });
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    assert!(matches!(app.view.modal, Some(Modal::FirstPush { .. })));
    app.cancel_modal();
    ctx.frame(&mut target, &mut app);

    // 4. 带冲突 snapshot 的 pull/merge 冲突条。
    {
        let session = app.current_mut().unwrap();
        session.meta = Some(test_meta(
            RepoOpState::Merging {
                source: "origin/main".to_string(),
                target: "main".to_string(),
            },
            Vec::new(),
            Vec::new(),
        ));
        session.snapshot = Some(Snapshot::new(
            HeadState::Normal {
                branch: "main".to_string(),
                oid: "abc123".to_string(),
                ahead: None,
                behind: None,
            },
            vec![status("conflict.txt", None, None, true)],
        ));
    }
    app.view.current_object = None;
    app.view.selected = None;
    app.view.focus = None;
    ctx.frame(&mut target, &mut app);
    ctx.frame(&mut target, &mut app);
    assert!(matches!(
        pick_sync_bar(app.current().unwrap()),
        SyncBarState::Merge { conflicts: 1, .. }
    ));

    // 5. 认证失败 toast。
    app.view.toast = Some(Toast::error("推送失败：认证失败"));
    ctx.frame(&mut target, &mut app);
    let toast = app.view.toast.as_ref().expect("auth toast");
    assert_eq!(toast.kind, ToastKind::Error);
    assert!(toast.message.contains("认证失败"));

    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}

#[test]
fn offscreen_long_diff_renders_word_highlights_and_overview_bar() {
    use crate::git::types::{DiffLine, DiffLineKind, Hunk};

    let dir = crate::git::test_support::repo_with_unstaged_change();
    let mut app = GitGApp::default();
    app.open_repo(dir.path()).unwrap();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());
    settle_snapshot(&mut ctx, &mut target, &mut app);

    let mut lines = Vec::new();
    for index in 0..10u32 {
        lines.push(DiffLine {
            kind: DiffLineKind::Context,
            old_lineno: Some(index + 1),
            new_lineno: Some(index + 1),
            content: format!("context line {index}"),
        });
    }
    for index in 0..5u32 {
        lines.push(DiffLine {
            kind: DiffLineKind::Del,
            old_lineno: Some(11 + index),
            new_lineno: None,
            content: format!("let value = foo(old_{index}, keep);"),
        });
    }
    for index in 0..5u32 {
        lines.push(DiffLine {
            kind: DiffLineKind::Add,
            old_lineno: None,
            new_lineno: Some(11 + index),
            content: format!("let value = foo(new_{index}, keep);"),
        });
    }
    for index in 0..20u32 {
        lines.push(DiffLine {
            kind: DiffLineKind::Context,
            old_lineno: Some(16 + index),
            new_lineno: Some(16 + index),
            content: format!("tail line {index}"),
        });
    }
    let diff = FileDiff {
        old_path: None,
        binary: false,
        truncated: false,
        additions: 5,
        deletions: 5,
        hunks: vec![Hunk {
            old_start: 1,
            old_lines: 35,
            new_start: 1,
            new_lines: 35,
            header: "@@ -1,35 +1,35 @@".to_string(),
            lines,
        }],
    };
    let path = PathBuf::from("tracked.txt");
    {
        let session = app.current_mut().unwrap();
        session.drawer_diff_key = Some(diff_key_for_change(ListSection::Unstaged, &path));
        session.drawer_diff = Some(diff);
        session.drawer_file = Some(path.clone());
    }
    app.view.selected = Some(RowKey {
        section: ListSection::Unstaged,
        path: path.clone(),
    });
    app.view.current_object = Some(CurrentObject::Change {
        section: ListSection::Unstaged,
        path,
    });
    app.view.diff_mode = DiffMode::Unified;
    ctx.frame(&mut target, &mut app);
    app.view.diff_mode = DiffMode::Split;
    ctx.frame(&mut target, &mut app);
    assert!(
        app.current()
            .is_some_and(|session| session.drawer_diff.is_some())
    );
    for session in &app.repos {
        session.handle.shutdown();
        wait_worker_exit(session);
    }
}

#[test]
fn offscreen_theme_switches_at_runtime_between_night_and_day() {
    let mut app = GitGApp::default();
    let mut target = test_target();
    let mut ctx = Context::new(Theme::dark());
    ctx.frame(&mut target, &mut app);
    assert_eq!(ctx.appearance(), Appearance::Dark);
    assert_eq!(app.applied_theme, Some(ThemeMode::Night));

    app.view.theme = ThemeMode::Day;
    ctx.frame(&mut target, &mut app);
    assert_eq!(ctx.appearance(), Appearance::Light);
    assert_eq!(app.applied_theme, Some(ThemeMode::Day));

    app.view.theme = ThemeMode::Night;
    ctx.frame(&mut target, &mut app);
    assert_eq!(ctx.appearance(), Appearance::Dark);
    assert_eq!(app.applied_theme, Some(ThemeMode::Night));
}
