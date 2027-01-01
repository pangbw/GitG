use std::path::Path;

use cpui::{Align, Color, IconName, Rect, Sizing, Style, Theme, Ui};

use crate::app::DiffMode;
use crate::git::types::{DiffArea, DiffLine, DiffLineKind, EntryKind, FileDiff, Hunk};

use super::row_style::render_stats_pair;

const LINE_NUMBER_WIDTH: f32 = 46.0;
const MARKER_WIDTH: f32 = 22.0;
const SPLIT_LINE_NUMBER_WIDTH: f32 = 40.0;
const SPLIT_MIN_CODE_WIDTH: f32 = 160.0;
const OVERVIEW_WIDTH: f32 = 5.0;
/// 行数少于该阈值的 diff 不显示变更概览条。
pub const OVERVIEW_MIN_LINES: usize = 30;

/// 行中已变更 token 的字节范围。
pub type ByteSpans = Vec<(usize, usize)>;

/// diff 概览条中的一个彩色片段。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverviewSegment {
    /// 在整个 diff 中的归一化起点（0..1）。
    pub start: f32,
    /// 在整个 diff 中的归一化高度（0..1）。
    pub height: f32,
    pub kind: DiffLineKind,
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// 将文本拆分为单词、空白与标点 token，并附带字节范围。
fn tokenize_words(text: &str) -> Vec<(usize, usize)> {
    let mut tokens = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        let mut end = start + ch.len_utf8();
        let word = is_word_char(ch);
        let whitespace = ch.is_whitespace();
        if word || whitespace {
            while let Some(&(next_start, next_ch)) = chars.peek() {
                if next_start != end {
                    break;
                }
                let same = if word {
                    is_word_char(next_ch)
                } else {
                    next_ch.is_whitespace()
                };
                if !same {
                    break;
                }
                end = next_start + next_ch.len_utf8();
                chars.next();
            }
        }
        tokens.push((start, end));
    }
    tokens
}

fn token_eq(old: &str, old_token: (usize, usize), new: &str, new_token: (usize, usize)) -> bool {
    old.get(old_token.0..old_token.1) == new.get(new_token.0..new_token.1)
}

fn merge_spans(spans: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for &(start, end) in spans {
        if start >= end {
            continue;
        }
        if let Some(last) = merged.last_mut()
            && start <= last.1
        {
            last.1 = last.1.max(end);
            continue;
        }
        merged.push((start, end));
    }
    merged
}

/// 两行之间的词级 diff：在 `old` 和 `new` 中发生变化的字节区间。
///
/// 文本被分词为单词、连续空白和标点。公共前缀/后缀
/// token 会被裁剪，中间部分用 LCS 匹配，使重排的单词不会
/// 导致高亮扩散。字节范围可直接用于对输入字符串进行切片。
pub fn word_diff_spans(old: &str, new: &str) -> (ByteSpans, ByteSpans) {
    let old_tokens = tokenize_words(old);
    let new_tokens = tokenize_words(new);

    let mut prefix = 0usize;
    while prefix < old_tokens.len()
        && prefix < new_tokens.len()
        && token_eq(old, old_tokens[prefix], new, new_tokens[prefix])
    {
        prefix += 1;
    }
    let mut old_end = old_tokens.len();
    let mut new_end = new_tokens.len();
    while old_end > prefix
        && new_end > prefix
        && token_eq(old, old_tokens[old_end - 1], new, new_tokens[new_end - 1])
    {
        old_end -= 1;
        new_end -= 1;
    }

    let old_mid = &old_tokens[prefix..old_end];
    let new_mid = &new_tokens[prefix..new_end];
    let mut old_changed: Vec<(usize, usize)> = Vec::new();
    let mut new_changed: Vec<(usize, usize)> = Vec::new();

    if old_mid.len().saturating_mul(new_mid.len()) > 1_000_000 {
        old_changed.extend_from_slice(old_mid);
        new_changed.extend_from_slice(new_mid);
    } else if !old_mid.is_empty() && !new_mid.is_empty() {
        let cols = new_mid.len() + 1;
        let mut dp = vec![0u32; (old_mid.len() + 1) * cols];
        for i in (0..old_mid.len()).rev() {
            for j in (0..new_mid.len()).rev() {
                let value = if token_eq(old, old_mid[i], new, new_mid[j]) {
                    dp[(i + 1) * cols + (j + 1)] + 1
                } else {
                    dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
                };
                dp[i * cols + j] = value;
            }
        }
        let mut old_matched = vec![false; old_mid.len()];
        let mut new_matched = vec![false; new_mid.len()];
        let mut i = 0usize;
        let mut j = 0usize;
        while i < old_mid.len() && j < new_mid.len() {
            if token_eq(old, old_mid[i], new, new_mid[j]) {
                old_matched[i] = true;
                new_matched[j] = true;
                i += 1;
                j += 1;
            } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
                i += 1;
            } else {
                j += 1;
            }
        }
        for (index, token) in old_mid.iter().enumerate() {
            if !old_matched[index] {
                old_changed.push(*token);
            }
        }
        for (index, token) in new_mid.iter().enumerate() {
            if !new_matched[index] {
                new_changed.push(*token);
            }
        }
    } else {
        old_changed.extend_from_slice(old_mid);
        new_changed.extend_from_slice(new_mid);
    }

    (merge_spans(&old_changed), merge_spans(&new_changed))
}

/// diff 概览条的片段；diff 短于阈值时为空。
pub fn overview_segments(diff: &FileDiff) -> Vec<OverviewSegment> {
    let total: usize = diff.hunks.iter().map(|hunk| hunk.lines.len()).sum();
    if total < OVERVIEW_MIN_LINES {
        return Vec::new();
    }
    let mut segments = Vec::new();
    let mut index = 0usize;
    for hunk in &diff.hunks {
        for line in &hunk.lines {
            if matches!(line.kind, DiffLineKind::Add | DiffLineKind::Del) {
                segments.push(OverviewSegment {
                    start: index as f32 / total as f32,
                    height: 1.0 / total as f32,
                    kind: line.kind,
                });
            }
            index += 1;
        }
    }
    segments
}

fn spans_to_runs<'a>(text: &'a str, spans: &[(usize, usize)]) -> Vec<(bool, &'a str)> {
    let mut runs = Vec::new();
    let mut cursor = 0usize;
    for &(start, end) in spans {
        if start < cursor || end <= start || end > text.len() {
            continue;
        }
        if !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            continue;
        }
        if start > cursor {
            runs.push((false, &text[cursor..start]));
        }
        runs.push((true, &text[start..end]));
        cursor = end;
    }
    if cursor < text.len() {
        runs.push((false, &text[cursor..]));
    }
    runs
}

fn word_highlight_color(kind: DiffLineKind, theme: &Theme) -> Color {
    match kind {
        DiffLineKind::Del => theme.danger.alpha(0.38),
        DiffLineKind::Add => theme.success.alpha(0.38),
        DiffLineKind::Context => theme.muted,
    }
}

fn render_code_line(
    ui: &mut Ui<'_>,
    content: &str,
    spans: &[(usize, usize)],
    highlight: Color,
    width: Option<f32>,
) {
    let runs = spans_to_runs(content, spans);
    let mut element = ui.rich_text::<()>(|t| {
        if runs.is_empty() {
            t.text("").mono();
        } else {
            for (changed, text) in &runs {
                let run = t.text(*text).mono();
                if *changed {
                    run.bg(highlight);
                }
            }
        }
    });
    if let Some(width) = width {
        element = element.w(width);
    } else {
        element = element.w_fill();
    }
    element.truncate();
}

fn unified_line_spans(hunk: &Hunk) -> Vec<Option<Vec<(usize, usize)>>> {
    let mut result = vec![None; hunk.lines.len()];
    let mut index = 0usize;
    while index < hunk.lines.len() {
        match hunk.lines[index].kind {
            DiffLineKind::Context => index += 1,
            DiffLineKind::Del | DiffLineKind::Add => {
                let mut deletions: Vec<(usize, &DiffLine)> = Vec::new();
                let mut additions: Vec<(usize, &DiffLine)> = Vec::new();
                while index < hunk.lines.len() {
                    match hunk.lines[index].kind {
                        DiffLineKind::Del => {
                            deletions.push((index, &hunk.lines[index]));
                            index += 1;
                        }
                        DiffLineKind::Add => {
                            additions.push((index, &hunk.lines[index]));
                            index += 1;
                        }
                        DiffLineKind::Context => break,
                    }
                }
                let count = deletions.len().max(additions.len());
                for pair in 0..count {
                    if let (Some((del_index, del)), Some((add_index, add))) =
                        (deletions.get(pair), additions.get(pair))
                    {
                        let (old_spans, new_spans) = word_diff_spans(&del.content, &add.content);
                        result[*del_index] = Some(old_spans);
                        result[*add_index] = Some(new_spans);
                    }
                }
            }
        }
    }
    result
}

fn render_overview(ui: &mut Ui<'_>, segments: &[OverviewSegment], theme: &Theme) {
    let add = theme.success;
    let del = theme.danger;
    let track = theme.border.alpha(0.5);
    let segments = segments.to_vec();
    ui.canvas(OVERVIEW_WIDTH, Sizing::FILL).paint(move |p| {
        let (width, height) = p.size();
        if height <= 0.0 {
            return;
        }
        p.rect(Rect::new(0.0, 0.0, width, height), track);
        for segment in &segments {
            let y = segment.start * height;
            let segment_height = (segment.height * height).max(1.5).min(height - y);
            if segment_height <= 0.0 {
                continue;
            }
            let color = match segment.kind {
                DiffLineKind::Add => add,
                DiffLineKind::Del => del,
                DiffLineKind::Context => continue,
            };
            p.rect(Rect::new(0.0, y, width, segment_height), color);
        }
    });
}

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
    // H：胶囊文字色改走行级色板（与侧栏状态字母同一套），不再吃全局 token。
    super::row_style::status_color(kind, theme)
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
            render_stats_pair(ui, theme, diff.additions, diff.deletions);
        }
    }
}

#[allow(clippy::too_many_arguments)]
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
                    if let Some(parent) = path
                        .parent()
                        .filter(|parent| !parent.as_os_str().is_empty())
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
                // H：冲突胶囊文字色也走行级色板（对 #3C2428 / #FAE0E0 都过 AA）。
                render_capsule(
                    ui,
                    "!",
                    super::row_style::RowPalette::for_theme(&theme).danger,
                    &theme,
                );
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
            let highlights = unified_line_spans(hunk);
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

            for (line_index, line) in hunk.lines.iter().enumerate() {
                let marker_line = is_conflict_marker(line);
                let (background, marker, marker_color) = match line.kind {
                    DiffLineKind::Add => (theme.success.alpha(0.14), "+", theme.success),
                    DiffLineKind::Del => (theme.danger.alpha(0.14), "-", theme.danger),
                    DiffLineKind::Context if marker_line => {
                        (theme.muted, " ", theme.muted_foreground)
                    }
                    DiffLineKind::Context => (theme.background, " ", theme.muted_foreground),
                };
                let spans = highlights
                    .get(line_index)
                    .and_then(|entry| entry.as_deref())
                    .unwrap_or(&[]);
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
                            render_code_line(
                                ui,
                                &line.content,
                                spans,
                                word_highlight_color(line.kind, &theme),
                                None,
                            );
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
                let full_width_marker = row.left.is_some_and(is_conflict_marker)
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

                let paired_spans = match (row.left, row.right) {
                    (Some(left), Some(right))
                        if left.kind == DiffLineKind::Del && right.kind == DiffLineKind::Add =>
                    {
                        Some(word_diff_spans(&left.content, &right.content))
                    }
                    _ => None,
                };
                let left_spans = paired_spans
                    .as_ref()
                    .map(|(old, _)| old.as_slice())
                    .unwrap_or(&[]);
                let right_spans = paired_spans
                    .as_ref()
                    .map(|(_, new)| new.as_slice())
                    .unwrap_or(&[]);

                let left_bg = match row.left.map(|line| line.kind) {
                    Some(DiffLineKind::Del) => theme.danger.alpha(0.14),
                    _ => theme.background,
                };
                let right_bg = match row.right.map(|line| line.kind) {
                    Some(DiffLineKind::Add) => theme.success.alpha(0.14),
                    _ => theme.background,
                };

                ui.row()
                    .min_w(min_width)
                    .min_h(20.0)
                    .items_center()
                    .children(|ui| {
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
                                render_code_line(
                                    ui,
                                    &line.content,
                                    left_spans,
                                    word_highlight_color(DiffLineKind::Del, &theme),
                                    Some((left_width - 8.0).max(0.0)),
                                );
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
                                render_code_line(
                                    ui,
                                    &line.content,
                                    right_spans,
                                    word_highlight_color(DiffLineKind::Add, &theme),
                                    Some((right_width - 8.0).max(0.0)),
                                );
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
    render_header(ui, path, resolved_old, kind, conflict, area, diff, mode);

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
                format!("重命名 {} → {} · 无内容改动", old.display(), path.display())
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
            let segments = overview_segments(diff);
            ui.row().w_fill().h_fill().children(|ui| {
                match *mode {
                    DiffMode::Unified => render_unified(ui, diff),
                    DiffMode::Split => render_split(ui, diff),
                }
                if !segments.is_empty() {
                    render_overview(ui, &segments, &theme);
                }
            });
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
}
