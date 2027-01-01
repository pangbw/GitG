use super::*;

fn line(kind: DiffLineKind, old: Option<u32>, new: Option<u32>, content: &str) -> DiffLine {
    DiffLine {
        kind,
        old_lineno: old,
        new_lineno: new,
        content: content.to_string(),
    }
}

fn hunk(lines: Vec<DiffLine>) -> Hunk {
    Hunk {
        old_start: 1,
        old_lines: 1,
        new_start: 1,
        new_lines: 1,
        header: "@@ -1,1 +1,1 @@".to_string(),
        lines,
    }
}

#[test]
fn split_rows_keeps_context_on_both_sides() {
    let hunk = hunk(vec![
        line(DiffLineKind::Context, Some(1), Some(1), "one"),
        line(DiffLineKind::Context, Some(2), Some(2), "two"),
    ]);
    let rows = split_rows(&hunk);
    assert_eq!(rows.len(), 2);
    for (index, row) in rows.iter().enumerate() {
        let left = row.left.expect("left");
        let right = row.right.expect("right");
        assert_eq!(left.kind, DiffLineKind::Context);
        assert_eq!(left.content, if index == 0 { "one" } else { "two" });
        assert_eq!(left.content, right.content);
    }
}

#[test]
fn split_rows_pairs_del_and_add_blocks() {
    let equal = hunk(vec![
        line(DiffLineKind::Del, Some(1), None, "old1"),
        line(DiffLineKind::Del, Some(2), None, "old2"),
        line(DiffLineKind::Add, None, Some(1), "new1"),
        line(DiffLineKind::Add, None, Some(2), "new2"),
    ]);
    let rows = split_rows(&equal);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].left.unwrap().content, "old1");
    assert_eq!(rows[0].right.unwrap().content, "new1");
    assert_eq!(rows[1].left.unwrap().content, "old2");
    assert_eq!(rows[1].right.unwrap().content, "new2");

    let more_dels = hunk(vec![
        line(DiffLineKind::Del, Some(1), None, "old1"),
        line(DiffLineKind::Del, Some(2), None, "old2"),
        line(DiffLineKind::Add, None, Some(1), "new1"),
    ]);
    let rows = split_rows(&more_dels);
    assert_eq!(rows.len(), 2);
    assert!(rows[0].right.is_some());
    assert!(rows[1].right.is_none());
    assert_eq!(rows[1].left.unwrap().content, "old2");

    let more_adds = hunk(vec![
        line(DiffLineKind::Del, Some(1), None, "old1"),
        line(DiffLineKind::Add, None, Some(1), "new1"),
        line(DiffLineKind::Add, None, Some(2), "new2"),
    ]);
    let rows = split_rows(&more_adds);
    assert_eq!(rows.len(), 2);
    assert!(rows[0].left.is_some());
    assert!(rows[1].left.is_none());
    assert_eq!(rows[1].right.unwrap().content, "new2");
}

#[test]
fn split_rows_handles_multiple_blocks_and_conflict_markers() {
    let multiple = hunk(vec![
        line(DiffLineKind::Del, Some(1), None, "a"),
        line(DiffLineKind::Add, None, Some(1), "b"),
        line(DiffLineKind::Context, Some(2), Some(2), "ctx"),
        line(DiffLineKind::Del, Some(3), None, "c"),
        line(DiffLineKind::Add, None, Some(3), "d"),
    ]);
    let rows = split_rows(&multiple);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].left.unwrap().content, "a");
    assert_eq!(rows[0].right.unwrap().content, "b");
    assert_eq!(rows[1].left.unwrap().content, "ctx");
    assert_eq!(rows[2].left.unwrap().content, "c");
    assert_eq!(rows[2].right.unwrap().content, "d");

    let conflict = hunk(vec![
        line(DiffLineKind::Context, Some(1), Some(1), "<<<<<<< HEAD"),
        line(DiffLineKind::Del, Some(2), None, "ours"),
        line(DiffLineKind::Context, Some(3), Some(3), "======="),
        line(DiffLineKind::Add, None, Some(2), "theirs"),
        line(DiffLineKind::Context, Some(4), Some(4), ">>>>>>> branch"),
    ]);
    let rows = split_rows(&conflict);
    assert_eq!(rows.len(), 5);
    assert!(is_conflict_marker(rows[0].left.unwrap()));
    assert!(is_conflict_marker(rows[2].left.unwrap()));
    assert!(is_conflict_marker(rows[4].left.unwrap()));
    assert_eq!(rows[1].left.unwrap().kind, DiffLineKind::Del);
    assert!(rows[1].right.is_none());
    assert!(rows[3].left.is_none());
    assert_eq!(rows[3].right.unwrap().kind, DiffLineKind::Add);

    let diff = FileDiff {
        old_path: None,
        binary: false,
        truncated: false,
        additions: 0,
        deletions: 0,
        hunks: vec![conflict],
    };
    assert_eq!(conflict_count(&diff), 1);
}

#[test]
fn word_diff_spans_handles_empty_and_pure_add_del() {
    assert_eq!(word_diff_spans("", ""), (Vec::new(), Vec::new()));
    assert_eq!(word_diff_spans("", "added"), (Vec::new(), vec![(0, 5)]));
    assert_eq!(word_diff_spans("removed", ""), (vec![(0, 7)], Vec::new()));
    assert_eq!(
        word_diff_spans("same line", "same line"),
        (Vec::new(), Vec::new())
    );
    // CJK 保留为单词 token；末尾的标点属于变更。
    assert_eq!(
        word_diff_spans("你好，世界", "你好，世界！"),
        (Vec::new(), vec![(15, 18)])
    );
}

#[test]
fn word_diff_spans_marks_changed_words_and_multiple_spots() {
    assert_eq!(
        word_diff_spans("hello world", "hello rust"),
        (vec![(6, 11)], vec![(6, 10)])
    );
    assert_eq!(
        word_diff_spans("alpha beta gamma", "alpha BETA gamma delta"),
        (vec![(6, 10)], vec![(6, 10), (16, 22)])
    );
    assert_eq!(
        word_diff_spans("fn main() {", "fn run() {"),
        (vec![(3, 7)], vec![(3, 6)])
    );
}

#[test]
fn overview_segments_hide_short_diffs_and_map_long_diff_positions() {
    let short = FileDiff {
        old_path: None,
        binary: false,
        truncated: false,
        additions: 1,
        deletions: 1,
        hunks: vec![hunk(vec![
            line(DiffLineKind::Del, Some(1), None, "old"),
            line(DiffLineKind::Add, None, Some(1), "new"),
        ])],
    };
    assert!(overview_segments(&short).is_empty());

    let mut lines = Vec::new();
    for index in 0..10 {
        lines.push(line(
            DiffLineKind::Context,
            Some(index),
            Some(index),
            "context",
        ));
    }
    for index in 0..5 {
        lines.push(line(DiffLineKind::Del, Some(20 + index), None, "del"));
    }
    for index in 0..5 {
        lines.push(line(DiffLineKind::Add, None, Some(20 + index), "add"));
    }
    for index in 0..20 {
        lines.push(line(
            DiffLineKind::Context,
            Some(30 + index),
            Some(30 + index),
            "context",
        ));
    }
    let diff = FileDiff {
        old_path: None,
        binary: false,
        truncated: false,
        additions: 5,
        deletions: 5,
        hunks: vec![hunk(lines)],
    };
    let segments = overview_segments(&diff);
    assert_eq!(segments.len(), 10);
    assert!(segments[0].kind == DiffLineKind::Del);
    assert!(segments[4].kind == DiffLineKind::Del);
    assert!(segments[5].kind == DiffLineKind::Add);
    assert!(segments[9].kind == DiffLineKind::Add);
    assert!((segments[0].start - 10.0 / 40.0).abs() < 1e-6);
    assert!((segments[0].height - 1.0 / 40.0).abs() < 1e-6);
    assert!((segments[5].start - 15.0 / 40.0).abs() < 1e-6);
    for pair in segments.windows(2) {
        assert!(pair[0].start < pair[1].start);
    }

    // 恰好等于阈值时显示；低于阈值时隐藏。
    let mut threshold_lines: Vec<DiffLine> = (0..29)
        .map(|index| line(DiffLineKind::Context, Some(index), Some(index), "ctx"))
        .collect();
    let below = FileDiff {
        old_path: None,
        binary: false,
        truncated: false,
        additions: 0,
        deletions: 0,
        hunks: vec![hunk(threshold_lines.clone())],
    };
    assert!(overview_segments(&below).is_empty());
    threshold_lines.push(line(DiffLineKind::Add, None, Some(1), "new"));
    let at_threshold = FileDiff {
        old_path: None,
        binary: false,
        truncated: false,
        additions: 1,
        deletions: 0,
        hunks: vec![hunk(threshold_lines)],
    };
    assert_eq!(overview_segments(&at_threshold).len(), 1);
}

/// WCAG 2.x 相对亮度对比度（与 row_style / sidebar 测试同一实现）。
fn contrast(a: Color, b: Color) -> f32 {
    let lum = |c: Color| {
        let f = |v: f32| {
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b)
    };
    let (la, lb) = (lum(a), lum(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// H：diff 头状态字母胶囊的文字色改走行级色板后，两主题 × 各状态字母色
/// 对各自胶囊底（行级色 alpha 0.14 叠 surface，与 render_capsule 同一套
/// 混合；设计师实测底：亮 M #FAECDC、A #DEF2E5、D #FAE0E0、R #E0E9FC，
/// 暗 D #3C2428、R #232D41）全部 >= 4.5:1。胶囊底色不动。
#[test]
fn capsule_letters_pass_aa_on_capsule_backgrounds() {
    let (light, dark) = crate::app::tuned_themes();
    let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let hex = |c: Color| (q(c.r) << 16) | (q(c.g) << 8) | q(c.b);
    for (name, theme) in [("light", &light), ("dark", &dark)] {
        for kind in [
            EntryKind::New,
            EntryKind::Modified,
            EntryKind::Deleted,
            EntryKind::Renamed,
            EntryKind::Typechange,
        ] {
            let color = entry_color(&kind, theme);
            let bg = super::super::row_style::capsule_background(color, theme, 0.14);
            let ratio = contrast(color, bg);
            assert!(
                ratio >= 4.5,
                "{name} {kind:?} 胶囊：文字 #{:06X} 对底 #{:06X} 对比度 {ratio:.2}:1 < 4.5:1",
                hex(color),
                hex(bg)
            );
        }
        // 冲突「!」胶囊同样过（行级 danger 对各自冲突底）。
        let palette = super::super::row_style::RowPalette::for_theme(theme);
        let bg = super::super::row_style::capsule_background(palette.danger, theme, 0.14);
        let ratio = contrast(palette.danger, bg);
        assert!(ratio >= 4.5, "{name} 冲突胶囊 {ratio:.2}:1 < 4.5:1");
    }
    // 设计师点名的底与六个数复算一遍（口径校正）。注意亮 A/D 的实测底
    // 四舍五入后是 #DEF2E6 / #FAE1E1（设计师写的 #DEF2E5 / #FAE0E0 差 1）。
    assert_eq!(hex(dark.surface.mix(Color::hex(0xef4444), 0.14)), 0x3C2428);
    assert_eq!(hex(dark.surface.mix(Color::hex(0x3b82f6), 0.14)), 0x232D41);
    assert_eq!(hex(light.surface.mix(Color::hex(0xd97706), 0.14)), 0xFAECDC);
    assert_eq!(hex(light.surface.mix(Color::hex(0x16a34a), 0.14)), 0xDEF2E6);
    assert_eq!(hex(light.surface.mix(Color::hex(0xdc2626), 0.14)), 0xFAE1E1);
    assert_eq!(hex(light.surface.mix(Color::hex(0x2563eb), 0.14)), 0xE0E9FC);
    assert!((contrast(Color::hex(0xff7b7b), Color::hex(0x3c2428)) - 5.67).abs() < 0.02);
    assert!((contrast(Color::hex(0x60a5fa), Color::hex(0x232d41)) - 5.42).abs() < 0.02);
    assert!((contrast(Color::hex(0x92400e), Color::hex(0xfaecdc)) - 6.11).abs() < 0.02);
    assert!((contrast(Color::hex(0x166534), Color::hex(0xdef2e6)) - 6.09).abs() < 0.02);
    // 亮 D 底实算 #FAE1E1（设计师写 #FAE0E0 差 1）：对 #FAE1E1 是 5.21，
    // 对设计师的 #FAE0E0 是 5.18，两个口径都过 AA，这里按实算值钉。
    assert!((contrast(Color::hex(0xb91c1c), Color::hex(0xfae1e1)) - 5.21).abs() < 0.02);
    assert!((contrast(Color::hex(0x1d4ed8), Color::hex(0xe0e9fc)) - 5.5).abs() < 0.02);
}
