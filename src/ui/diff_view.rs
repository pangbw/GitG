use std::path::Path;

use cpui::{Align, Color, IconName, Style, Theme, Ui};

use crate::app::DiffMode;
use crate::git::types::{DiffArea, DiffLine, DiffLineKind, EntryKind, FileDiff, Hunk};

const LINE_NUMBER_WIDTH: f32 = 46.0;
const MARKER_WIDTH: f32 = 22.0;
const SPLIT_LINE_NUMBER_WIDTH: f32 = 40.0;
const SPLIT_MIN_CODE_WIDTH: f32 = 160.0;

/// 并排 diff 视图中的一行配对行。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitRow<'a> {
    pub left: Option<&'a DiffLine>,
    pub right: Option<&'a DiffLine>,
}

/// 将连续的 Del/Add 块配对为左右行；Context 保留在两侧。
pub fn split_rows(hunk: &Hunk) -> Vec<SplitRow<'_>> {
    let mut rows = Vec::new();
    let mut index = 0usize;
    while index < hunk.lines.len() {
        match hunk.lines[index].kind {
            DiffLineKind::Context => {
                let line = &hunk.lines[index];
                rows.push(SplitRow {
                    left: Some(line),
                    right: Some(line),
                });
                index += 1;
            }
            DiffLineKind::Del | DiffLineKind::Add => {
                let mut deletions: Vec<&DiffLine> = Vec::new();
                let mut additions: Vec<&DiffLine> = Vec::new();
                while index < hunk.lines.len() {
                    match hunk.lines[index].kind {
                        DiffLineKind::Del => {
                            deletions.push(&hunk.lines[index]);
                            index += 1;
                        }
                        DiffLineKind::Add => {
                            additions.push(&hunk.lines[index]);
                            index += 1;
                        }
                        DiffLineKind::Context => break,
                    }
                }
                let count = deletions.len().max(additions.len());
                for pair in 0..count {
                    rows.push(SplitRow {
                        left: deletions.get(pair).copied(),
                        right: additions.get(pair).copied(),
                    });
                }
            }
        }
    }
    rows
}

/// 判断上下文行是否为冲突标记行。
pub fn is_conflict_marker(line: &DiffLine) -> bool {
    line.kind == DiffLineKind::Context
        && (line.content.starts_with("<<<<<<<")
            || line.content.starts_with("=======")
            || line.content.starts_with(">>>>>>>"))
}

/// 稳定的冲突块计数：hunk 中 `=======` 分隔行的数量。
pub fn conflict_count(diff: &FileDiff) -> usize {
    diff.hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .filter(|line| line.kind == DiffLineKind::Context && line.content.starts_with("======="))
        .count()
}

pub fn entry_letter(kind: &EntryKind) -> &'static str {
    match kind {
        EntryKind::New => "A",
        EntryKind::Modified => "M",
        EntryKind::Deleted => "D",
        EntryKind::Renamed => "R",
        EntryKind::Typechange => "T",
    }
}

pub fn entry_color(kind: &EntryKind, theme: &Theme) -> Color {
    match kind {
        EntryKind::New => theme.success,
        EntryKind::Modified => theme.warning,
        EntryKind::Deleted => theme.danger,
        EntryKind::Renamed => theme.accent,
        EntryKind::Typechange => theme.warning,
    }
}

fn file_icon(kind: Option<&EntryKind>, conflict: bool) -> IconName {
    if conflict {
        IconName::Alert
    } else if matches!(kind, Some(EntryKind::Deleted)) {
        IconName::File
    } else {
        IconName::FileText
    }
}

fn render_capsule(ui: &mut Ui<'_>, text: &str, color: Color, theme: &Theme) {
    ui.container(
        Style::row()
            .items_center()
            .px(5.0)
            .py(1.0)
            .rounded(theme.radius_sm)
            .border(1.0, color)
            .bg(color.alpha(0.14)),
    )
    .children(|ui| {
        ui.text(text).text_sm().font_bold().text_color(color);
    });
}

fn render_stats(
    ui: &mut Ui<'_>,
    diff: Option<&FileDiff>,
    old_path: Option<&Path>,
    area: Option<DiffArea>,
    theme: &Theme,
) {
    match diff {
        None => {
            ui.text("加载中…").text_sm().muted();
        }
        Some(diff) if diff.binary => {
            ui.text("二进制").text_sm().muted();
        }
        Some(diff) if area == Some(DiffArea::Conflict) => {
            ui.text(format!("{} 处冲突", conflict_count(diff)))
                .text_sm()
                .text_color(theme.warning);
        }
        Some(diff) if diff.hunks.is_empty() && (diff.old_path.is_some() || old_path.is_some()) => {
            ui.text("无内容改动").text_sm().muted();
        }
        Some(diff) => {
            ui.text(format!("+{}", diff.additions))
                .text_sm()
                .text_color(theme.success);
            ui.text(format!("−{}", diff.deletions))
                .text_sm()
                .text_color(theme.danger);
        }
    }
}

fn render_header(
    ui: &mut Ui<'_>,
    path: &Path,
    old_path: Option<&Path>,
    kind: Option<&EntryKind>,
    conflict: bool,
    area: Option<DiffArea>,
    diff: Option<&FileDiff>,
    mode: &mut DiffMode,
) {
    let theme = ui.theme();
    ui.row()
        .w_fill()
        .h(32.0)
        .px(10.0)
        .gap(6.0)
        .items_center()
        .bg(theme.surface)
        .children(|ui| {
            ui.icon(file_icon(kind, conflict))
                .size(14.0)
                .text_color(theme.muted_foreground);

            ui.row()
                .w_fill()
                .items_center()
                .gap(2.0)
                .overflow_hidden()
                .children(|ui| {
                    if let Some(old) = old_path {
                        ui.text(format!("{} →", old.to_string_lossy()))
                            .text_sm()
                            .mono()
                            .muted()
                            .truncate();
                    }
                    if let Some(parent) = path.parent().filter(|parent| !parent.as_os_str().is_empty())
                    {
                        ui.text(format!("{}/", parent.to_string_lossy()))
                            .text_sm()
                            .mono()
                            .muted()
                            .truncate();
                    }
                    let name = path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.to_string_lossy().into_owned());
                    ui.text(name).mono().font_semibold().truncate();
                });

            if conflict {
                render_capsule(ui, "!", theme.danger, &theme);
            } else if let Some(kind) = kind {
                render_capsule(ui, entry_letter(kind), entry_color(kind, &theme), &theme);
            }

            render_stats(ui, diff, old_path, area, &theme);

            ui.row().gap(2.0).children(|ui| {
                for (value, label) in [(DiffMode::Unified, "统一"), (DiffMode::Split, "并排")] {
                    let button = if *mode == value {
                        ui.button(label).small().primary()
                    } else {
                        ui.button(label).small().ghost()
                    };
                    if button.clicked() {
                        *mode = value;
                    }
                }
            });
        });
    ui.separator();
}

fn render_unified(ui: &mut Ui<'_>, diff: &FileDiff) {
    let theme = ui.theme();
    let viewport = ui.available_width();
    ui.scroll().both_axes().fill().children(|ui| {
        for hunk in &diff.hunks {
            ui.container(
                Style::row()
                    .min_w(viewport)
                    .min_h(22.0)
                    .px(8.0)
                    .items_center()
                    .bg(theme.muted),
            )
            .children(|ui| {
                ui.text(&hunk.header)
                    .text_sm()
                    .mono()
                    .text_color(theme.foreground)
                    .truncate();
            });

            for line in &hunk.lines {
                let marker_line = is_conflict_marker(line);
                let (background, marker, marker_color) = match line.kind {
                    DiffLineKind::Add => (theme.success.alpha(0.14), "+", theme.success),
                    DiffLineKind::Del => (theme.danger.alpha(0.14), "-", theme.danger),
                    DiffLineKind::Context if marker_line => {
                        (theme.muted, " ", theme.muted_foreground)
                    }
                    DiffLineKind::Context => (theme.background, " ", theme.muted_foreground),
                };
                ui.row()
                    .min_w(viewport)
                    .min_h(20.0)
                    .items_center()
                    .bg(background)
                    .children(|ui| {
                        ui.text(
                            line.old_lineno
                                .map(|number| number.to_string())
                                .unwrap_or_default(),
                        )
                        .text_sm()
                        .mono()
                        .muted()
                        .w(LINE_NUMBER_WIDTH)
                        .text_align(Align::End);
                        ui.text(
                            line.new_lineno
                                .map(|number| number.to_string())
                                .unwrap_or_default(),
                        )
                        .text_sm()
                        .mono()
                        .muted()
                        .w(LINE_NUMBER_WIDTH)
                        .text_align(Align::End);
                        ui.text(marker)
                            .mono()
                            .text_color(marker_color)
                            .w(MARKER_WIDTH)
                            .text_align(Align::Center);
                        if marker_line {
                            ui.text(&line.content).mono().font_bold().truncate();
                        } else {
                            ui.text(&line.content).mono().truncate();
                        }
                    });
            }
        }
    });
}

fn text_units(text: &str) -> usize {
    text.chars()
        .map(|character| if character.is_ascii() { 1 } else { 2 })
        .sum()
}

fn code_column_width(units: usize) -> f32 {
    ((units as f32) * 9.0 + 16.0).max(SPLIT_MIN_CODE_WIDTH)
}

fn render_split(ui: &mut Ui<'_>, diff: &FileDiff) {
    let theme = ui.theme();
    let viewport = ui.available_width();
    let mut max_left = 0usize;
    let mut max_right = 0usize;
    for hunk in &diff.hunks {
        for line in &hunk.lines {
            let units = text_units(&line.content);
            match line.kind {
                DiffLineKind::Del => max_left = max_left.max(units),
                DiffLineKind::Add => max_right = max_right.max(units),
                DiffLineKind::Context => {
                    max_left = max_left.max(units);
                    max_right = max_right.max(units);
                }
            }
        }
    }
    let left_width = code_column_width(max_left);
    let right_width = code_column_width(max_right);
    let total_width = SPLIT_LINE_NUMBER_WIDTH * 2.0 + left_width + right_width;
    let min_width = viewport.max(total_width);

    ui.scroll().both_axes().fill().children(|ui| {
        for hunk in &diff.hunks {
            ui.container(
                Style::row()
                    .min_w(min_width)
                    .min_h(22.0)
                    .px(8.0)
                    .items_center()
                    .bg(theme.muted),
            )
            .children(|ui| {
                ui.text(&hunk.header)
                    .text_sm()
                    .mono()
                    .text_color(theme.foreground)
                    .truncate();
            });

            for row in split_rows(hunk) {
                let full_width_marker = row
                    .left
                    .is_some_and(is_conflict_marker)
                    && row.right.is_some_and(is_conflict_marker);
                if full_width_marker {
                    let content = row.left.map(|line| line.content.as_str()).unwrap_or("");
                    ui.container(
                        Style::row()
                            .min_w(min_width)
                            .min_h(20.0)
                            .px(8.0)
                            .items_center()
                            .bg(theme.muted),
                    )
                    .children(|ui| {
                        ui.text(content)
                            .mono()
                            .font_bold()
                            .text_color(theme.foreground)
                            .truncate();
                    });
                    continue;
                }

                let left_bg = match row.left.map(|line| line.kind) {
                    Some(DiffLineKind::Del) => theme.danger.alpha(0.14),
                    _ => theme.background,
                };
                let right_bg = match row.right.map(|line| line.kind) {
                    Some(DiffLineKind::Add) => theme.success.alpha(0.14),
                    _ => theme.background,
                };

                ui.row().min_w(min_width).min_h(20.0).items_center().children(|ui| {
                    ui.container(
                        Style::row()
                            .w(SPLIT_LINE_NUMBER_WIDTH)
                            .h(20.0)
                            .pr(4.0)
                            .justify_end()
                            .items_center()
                            .bg(left_bg),
                    )
                    .children(|ui| {
                        ui.text(
                            row.left
                                .and_then(|line| line.old_lineno)
                                .map(|number| number.to_string())
                                .unwrap_or_default(),
                        )
                        .text_sm()
                        .mono()
                        .muted();
                    });
                    ui.container(
                        Style::row()
                            .w(left_width)
                            .h(20.0)
                            .px(4.0)
                            .items_center()
                            .bg(left_bg),
                    )
                    .children(|ui| {
                        if let Some(line) = row.left {
                            ui.text(&line.content)
                                .mono()
                                .truncate()
                                .w((left_width - 8.0).max(0.0));
                        }
                    });
                    ui.container(
                        Style::row()
                            .w(SPLIT_LINE_NUMBER_WIDTH)
                            .h(20.0)
                            .pr(4.0)
                            .justify_end()
                            .items_center()
                            .bg(right_bg),
                    )
                    .children(|ui| {
                        ui.text(
                            row.right
                                .and_then(|line| line.new_lineno)
                                .map(|number| number.to_string())
                                .unwrap_or_default(),
                        )
                        .text_sm()
                        .mono()
                        .muted();
                    });
                    ui.container(
                        Style::row()
                            .w(right_width)
                            .h(20.0)
                            .px(4.0)
                            .items_center()
                            .bg(right_bg),
                    )
                    .children(|ui| {
                        if let Some(line) = row.right {
                            ui.text(&line.content)
                                .mono()
                                .truncate()
                                .w((right_width - 8.0).max(0.0));
                        }
                    });
                });
            }
        }
    });
}

/// 渲染 diff 头部和主体（unified 或 split）。
#[allow(clippy::too_many_arguments)]
pub fn render(
    ui: &mut Ui<'_>,
    path: &Path,
    old_path: Option<&Path>,
    kind: Option<&EntryKind>,
    conflict: bool,
    area: Option<DiffArea>,
    diff: Option<&FileDiff>,
    mode: &mut DiffMode,
) {
    let theme = ui.theme();
    let resolved_old = old_path.or_else(|| diff.and_then(|value| value.old_path.as_deref()));
    render_header(
        ui,
        path,
        resolved_old,
        kind,
        conflict,
        area,
        diff,
        mode,
    );

    if let Some(diff) = diff {
        if diff.truncated {
            ui.row()
                .w_fill()
                .h(22.0)
                .px(10.0)
                .items_center()
                .bg(theme.warning.alpha(0.14))
                .children(|ui| {
                    ui.text("diff 过大 · 仅显示前 20000 行")
                        .text_sm()
                        .text_color(theme.warning);
                });
        }
        if diff.binary {
            ui.column()
                .fill()
                .items_center()
                .justify_center()
                .children(|ui| {
                    ui.text("二进制文件 · 不显示内容").text_sm().muted();
                });
        } else if diff.hunks.is_empty() {
            let message = if let Some(old) = resolved_old {
                format!(
                    "重命名 {} → {} · 无内容改动",
                    old.display(),
                    path.display()
                )
            } else {
                "没有内容差异".to_string()
            };
            ui.column()
                .fill()
                .items_center()
                .justify_center()
                .children(|ui| {
                    ui.text(message).text_sm().muted();
                });
        } else {
            match *mode {
                DiffMode::Unified => render_unified(ui, diff),
                DiffMode::Split => render_split(ui, diff),
            }
        }
    } else {
        ui.column()
            .fill()
            .items_center()
            .justify_center()
            .children(|ui| {
                ui.text("加载中…").text_sm().muted();
            });
    }
}

#[cfg(test)]
mod tests {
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
}
