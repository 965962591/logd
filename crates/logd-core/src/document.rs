//! 一个打开的日志文件的完整可视状态：数据源 + 行索引 + 过滤器 + 命中集 + 视口。
//!
//! 刻意不依赖 gpui：产出的是纯 [`RenderRow`]，由 UI 层翻译成元素。
//! 这样「第 N 行该显示什么、行号是几、哪段要高亮」这套最容易出错的逻辑可以单测。
//!
//! 「行」有两个坐标系，混了就会显示错行号：
//! - **文件行号**（`file_line`）：文件里的真实行号，0-based。行号槽里显示的是这个 +1。
//! - **视图行号**（`row`）：当前列表里的第几项。先应用筛选、临时展开和锁定行，
//!   再跳过用户手动折叠的行。

use std::{collections::HashSet, sync::Arc};

use crate::index::LineIndex;
use crate::matcher::{MatcherSet, Span};
use crate::render::{prepare_line_with_extra_spans, prepare_plain, DEFAULT_MAX_RENDER_BYTES};
use crate::source::{Encoding, FileSource};
use crate::viewport::{ScrollTo, Viewport};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderRow {
    /// 文件里的真实行号，0-based。
    pub file_line: u64,
    pub text: String,
    pub truncated: bool,
    /// 命中的行模式过滤器下标 → 整行上色。
    pub line_filter: Option<usize>,
    /// 字段模式命中区间，坐标已经是 `text` 的字节偏移且落在 char 边界。
    pub spans: Vec<Span>,
    /// 标题栏搜索命中区间，与过滤器结果和样式独立。
    pub search_spans: Vec<Span>,
}

#[derive(Clone, Copy)]
struct ViewAnchor {
    file_line: u64,
    row_offset: u64,
    pixel_offset: f32,
}

/// A revealed interval between two results, excluding its endpoints.
/// Its interior may include results; those rows are represented only once.
struct ExpandedContext {
    start: u64,
    end: u64,
    /// First interior row before accounting for the single pin.
    row: u64,
    matches_before: usize,
    matches_inside: usize,
    extra_before: u64,
}

impl ExpandedContext {
    fn len(&self) -> u64 {
        self.end - self.start
    }

    fn extra(&self) -> u64 {
        self.len() - self.matches_inside as u64
    }
}

/// A half-open range of file lines. The first *visible* line stays as the
/// header, including when a filter temporarily hides the original first line.
struct FoldedRange {
    start: u64,
    end: u64,
    collapsed: bool,
    base_row: u64,
    hidden: u64,
    hidden_before: u64,
}

pub struct Document {
    source: Arc<FileSource>,
    index: Arc<LineIndex>,
    matcher: Arc<MatcherSet>,
    /// `Some` = 已经跑过筛选；`None` = 还没筛过。
    matches: Option<Arc<Vec<u64>>>,
    /// “仅显示筛选结果”模式实际展示的文件行。默认与 `matches` 相同，
    /// UI 可在不改变过滤器结果的前提下合并独立搜索结果。
    display_matches: Option<Arc<Vec<u64>>>,
    /// UI 的「仅显示筛选结果」开关。
    show_only_filtered: bool,
    expanded_contexts: Vec<ExpandedContext>,
    folds: Vec<FoldedRange>,
    /// The clicked file line and its preferred position within the viewport.
    pinned_line: Option<ViewAnchor>,
    /// Virtual insertion into display_matches; never copy the result array.
    pinned_match_row: Option<u64>,
    /// Detect deliberate scrolling without replacing the preferred position
    /// when a temporary empty/short result clamps the viewport.
    last_restored_scroll: (u64, f32),
    viewport: Viewport,
    max_render_bytes: usize,
    /// 生效的编码。`FileSource` 在 `Arc` 里改不动，所以用户手动切换的编码存这儿。
    encoding: Encoding,
}

impl Document {
    pub fn new(source: Arc<FileSource>, index: Arc<LineIndex>, line_height: f32) -> Self {
        let encoding = source.encoding();
        let mut d = Self {
            source,
            index,
            matcher: Arc::new(MatcherSet::empty()),
            matches: None,
            display_matches: None,
            show_only_filtered: false,
            expanded_contexts: Vec::new(),
            folds: Vec::new(),
            pinned_line: None,
            pinned_match_row: None,
            last_restored_scroll: (0, 0.0),
            viewport: Viewport::new(line_height),
            max_render_bytes: DEFAULT_MAX_RENDER_BYTES,
            encoding,
        };
        d.sync_viewport();
        d
    }

    #[inline]
    pub fn encoding(&self) -> Encoding {
        self.encoding
    }

    /// 手动切换编码。行索引不受影响——菜单中的编码都是 ASCII 兼容的字节流，
    /// `b'\n'` 的位置不变；但关键字要按新编码重新编码，所以命中集作废。
    pub fn set_encoding(&mut self, enc: Encoding) {
        if self.encoding != enc {
            let keep = self.view_anchor();
            self.encoding = enc;
            self.matches = None;
            self.display_matches = None;
            self.expanded_contexts.clear();
            self.restore_view_anchor(keep);
        }
    }

    // ---- 状态读取 ----

    pub fn source(&self) -> &Arc<FileSource> {
        &self.source
    }

    pub fn index(&self) -> &Arc<LineIndex> {
        &self.index
    }

    pub fn matcher(&self) -> &Arc<MatcherSet> {
        &self.matcher
    }

    pub fn viewport(&self) -> &Viewport {
        &self.viewport
    }

    pub fn viewport_mut(&mut self) -> &mut Viewport {
        &mut self.viewport
    }

    pub fn total_file_lines(&self) -> u64 {
        self.index.total_lines
    }

    /// 索引是否已覆盖整个文件。false 时行数显示应带 `+`。
    pub fn index_complete(&self) -> bool {
        self.index.complete
    }

    pub fn match_count(&self) -> Option<usize> {
        self.matches.as_ref().map(|m| m.len())
    }

    /// The complete set of file lines selected by the configured filters.
    /// `None` means every line is visible (there is no active restriction, or
    /// the completed scan determined that all lines match).
    pub fn matched_lines(&self) -> Option<Arc<Vec<u64>>> {
        self.matches.clone()
    }

    pub fn show_only_filtered(&self) -> bool {
        self.show_only_filtered
    }

    /// The one file line retained by the last click/navigation, if still valid.
    pub fn pinned_file_line(&self) -> Option<u64> {
        self.pinned_line.map(|pin| pin.file_line)
    }

    /// 当前视图里有多少项。
    pub fn display_rows(&self) -> u64 {
        self.base_rows() - self.folds.last().map_or(0, |f| f.hidden_before + f.hidden)
    }

    fn base_rows(&self) -> u64 {
        match self.active_matches() {
            Some(m) => {
                let extra = self
                    .expanded_contexts
                    .last()
                    .map_or(0, |context| context.extra_before + context.extra());
                m.len() as u64 + extra + u64::from(self.pinned_match_row.is_some())
            }
            None => self.index.total_lines,
        }
    }

    /// 真正生效的命中集：只有开了「仅显示筛选」且确实筛过，才用它。
    fn active_matches(&self) -> Option<&Arc<Vec<u64>>> {
        if self.show_only_filtered {
            self.display_matches.as_ref()
        } else {
            None
        }
    }

    // ---- 状态更新 ----

    /// 后台全量索引完成。
    pub fn set_index(&mut self, index: Arc<LineIndex>) {
        let keep = self.view_anchor();
        self.index = index;
        self.restore_view_anchor(keep);
    }

    /// Replace a file snapshot and its matching index together. Readers at
    /// the end keep following new lines; readers inspecting older content
    /// retain their current position.
    pub fn replace_source_and_index(
        &mut self,
        source: Arc<FileSource>,
        index: Arc<LineIndex>,
        preserves_line_numbers: bool,
    ) {
        let keep = self.view_anchor();
        let follow_tail = self.pinned_line.is_none() && self.viewport.is_at_bottom();
        self.source = source;
        self.index = index;
        self.matches = None;
        self.display_matches = None;
        self.expanded_contexts.clear();
        if !preserves_line_numbers {
            self.folds.clear();
        }
        self.restore_view_anchor(keep);
        if follow_tail {
            self.viewport.scroll_to_bottom();
        }
    }

    /// Fold a contiguous selection of displayed rows, keeping its first row.
    /// A selection crossing an older fold incorporates it without losing its tail.
    pub fn fold_range(&mut self, start: u64, last: u64) -> bool {
        if !self.can_fold_range(start, last) {
            return false;
        }
        let keep = self.top_file_line().map(|file_line| ViewAnchor {
            file_line,
            row_offset: 0,
            pixel_offset: self.viewport.pixel_offset(),
        });
        let end = last + 1;
        let first = self.folds.partition_point(|f| f.end <= start);
        let past = self.folds.partition_point(|f| f.start < end);
        let (start, end) = if first < past {
            (
                start.min(self.folds[first].start),
                end.max(self.folds[past - 1].end),
            )
        } else {
            (start, end)
        };
        self.folds.splice(
            first..past,
            [FoldedRange {
                start,
                end,
                collapsed: true,
                base_row: 0,
                hidden: 0,
                hidden_before: 0,
            }],
        );
        self.restore_view_anchor(keep);
        true
    }

    pub fn can_fold_range(&self, start: u64, last: u64) -> bool {
        start < last
            && self.file_line_to_row(start) < self.file_line_to_row(last)
            && self.row_to_file_line(self.file_line_to_row(start)) == Some(start)
            && self.row_to_file_line(self.file_line_to_row(last)) == Some(last)
    }

    fn fold_for_line(&self, file_line: u64) -> Option<usize> {
        let i = self
            .folds
            .partition_point(|f| f.start <= file_line)
            .checked_sub(1)?;
        (file_line < self.folds[i].end).then_some(i)
    }

    /// The header is kept in both states as long as the view includes this range.
    pub fn fold_header_at(&self, file_line: u64) -> Option<bool> {
        let (header, collapsed) = self.fold_header_for_line(file_line)?;
        (header == file_line).then_some(collapsed)
    }

    /// Find the visible toggle target from any line inside a fold.
    pub fn fold_header_for_line(&self, file_line: u64) -> Option<(u64, bool)> {
        let f = &self.folds[self.fold_for_line(file_line)?];
        let header = self.base_row_to_file_line(f.base_row)?;
        (header < f.end).then_some((header, f.collapsed))
    }

    /// Original inclusive file boundaries of a header hiding rows in this view.
    pub fn collapsed_fold_range_at(&self, file_line: u64) -> Option<(u64, u64)> {
        let f = &self.folds[self.fold_for_line(file_line)?];
        (f.hidden > 0 && self.base_row_to_file_line(f.base_row) == Some(file_line))
            .then_some((f.start, f.end - 1))
    }

    pub fn has_fold_at(&self, file_line: u64) -> bool {
        self.fold_for_line(file_line).is_some()
    }

    pub fn toggle_fold_at(&mut self, file_line: u64) -> bool {
        let Some(collapsed) = self.fold_header_at(file_line) else {
            return false;
        };
        let i = self.fold_for_line(file_line).expect("valid fold header");
        let keep = self.anchor_at(file_line);
        self.folds[i].collapsed = !collapsed;
        self.restore_view_anchor(Some(keep));
        true
    }

    pub fn cancel_fold_at(&mut self, file_line: u64) -> bool {
        let Some(i) = self.fold_for_line(file_line) else {
            return false;
        };
        let keep = self.view_anchor();
        self.folds.remove(i);
        self.restore_view_anchor(keep);
        true
    }

    /// 过滤器变了：命中集立即作废，等新的扫描结果。
    pub fn set_matcher(&mut self, matcher: Arc<MatcherSet>) {
        let keep = self.view_anchor();
        self.matcher = matcher;
        self.matches = None;
        self.display_matches = None;
        self.expanded_contexts.clear();
        self.restore_view_anchor(keep);
    }

    /// Swap only the render target on the owning thread. Existing hit lists and
    /// viewport state are kept; return false without changes for non-target edits.
    pub fn update_regex_highlights(&mut self, matcher: Arc<MatcherSet>) -> bool {
        if !self.matcher.only_regex_highlight_changed(&matcher) {
            return false;
        }
        self.matcher = matcher;
        true
    }

    pub fn set_matches(&mut self, matches: Option<Arc<Vec<u64>>>) {
        let keep = self.view_anchor();
        self.matches = matches.clone();
        self.display_matches = matches;
        self.rebuild_expanded_contexts();
        self.restore_view_anchor(keep);
    }

    /// Override only the filtered main view's rows. The configured-filter
    /// result returned by [`matched_lines`](Self::matched_lines) is unchanged.
    pub fn set_display_matches(&mut self, matches: Option<Arc<Vec<u64>>>) {
        let keep = self.view_anchor();
        self.display_matches = matches;
        self.rebuild_expanded_contexts();
        self.restore_view_anchor(keep);
    }

    /// 切换「仅显示筛选结果」。优先保持可见的锁定行及其屏幕位置，
    /// 没有可见锁定行时保持当前顶端所在的文件行。
    pub fn set_show_only_filtered(&mut self, on: bool) {
        if self.show_only_filtered == on {
            return;
        }
        let keep = self.view_anchor();
        self.show_only_filtered = on;
        if !on {
            self.expanded_contexts.clear();
        }
        self.restore_view_anchor(keep);
    }

    /// Whether this file line belongs to the current filtered result, not a
    /// virtual row carried by the caret or revealed by an interval.
    pub fn is_display_result(&self, file_line: u64) -> bool {
        self.active_matches()
            .is_some_and(|m| m.binary_search(&file_line).is_ok())
    }

    pub fn can_expand_result_context(&self, a: u64, b: u64) -> bool {
        let (left, right) = (a.min(b), a.max(b));
        if right - left < 2 || !self.is_display_result(left) || !self.is_display_result(right) {
            return false;
        }
        let start = left + 1;
        let i = self.expanded_contexts.partition_point(|c| c.end < start);
        !self
            .expanded_contexts
            .get(i)
            .is_some_and(|c| c.start <= start && c.end >= right)
    }

    /// Reveal the full interval in file order without duplicating interior hits.
    /// Overlapping intervals coalesce; all counts and highlighting are unchanged.
    pub fn expand_result_context(&mut self, a: u64, b: u64) -> bool {
        if !self.can_expand_result_context(a, b) {
            return false;
        }
        let keep = self.view_anchor();
        let (start, end) = (a.min(b) + 1, a.max(b));
        let first = self.expanded_contexts.partition_point(|c| c.end < start);
        let past = self.expanded_contexts.partition_point(|c| c.start <= end);
        let (start, end) = if first < past {
            (
                start.min(self.expanded_contexts[first].start),
                end.max(self.expanded_contexts[past - 1].end),
            )
        } else {
            (start, end)
        };
        self.expanded_contexts.splice(
            first..past,
            [ExpandedContext {
                start,
                end,
                row: 0,
                matches_before: 0,
                matches_inside: 0,
                extra_before: 0,
            }],
        );
        self.rebuild_expanded_contexts();
        self.restore_view_anchor(keep);
        true
    }

    // Also accept either endpoint for the context-menu command. A result
    // shared by two intervals belongs to the preceding interval here.
    fn context_at(&self, file_line: u64) -> Option<usize> {
        self.active_matches()?;
        let i = self
            .expanded_contexts
            .partition_point(|c| c.end < file_line);
        let c = self.expanded_contexts.get(i)?;
        (file_line >= c.start - 1).then_some(i)
    }

    pub fn has_result_context_at(&self, file_line: u64) -> bool {
        self.context_at(file_line).is_some()
    }

    pub fn collapse_result_context_at(&mut self, file_line: u64) -> bool {
        let Some(i) = self.context_at(file_line) else {
            return false;
        };
        let keep = self.view_anchor();
        self.expanded_contexts.remove(i);
        self.rebuild_expanded_contexts();
        self.restore_view_anchor(keep);
        true
    }

    /// Top/bottom edges on the first/last displayed interior rows, even if
    /// manual folding hides one of the original edges.
    pub fn expanded_context_edges(&self, row: u64, file_line: u64) -> (bool, bool) {
        let Some(i) = self.context_at(file_line) else {
            return (false, false);
        };
        let c = &self.expanded_contexts[i];
        if file_line < c.start || file_line >= c.end {
            return (false, false);
        }
        let before = row
            .checked_sub(1)
            .and_then(|row| self.row_to_file_line(row));
        let after = self.row_to_file_line(row + 1);
        (
            before.is_none_or(|line| line < c.start),
            after.is_none_or(|line| line >= c.end),
        )
    }

    fn rebuild_expanded_contexts(&mut self) {
        let Some(matches) = &self.display_matches else {
            self.expanded_contexts.clear();
            return;
        };
        let mut extra = 0;
        self.expanded_contexts.retain_mut(|c| {
            let Ok(left) = matches.binary_search(&(c.start - 1)) else {
                return false;
            };
            let Ok(right) = matches.binary_search(&c.end) else {
                return false;
            };
            if c.end >= self.index.total_lines {
                return false;
            }
            c.matches_before = left + 1;
            c.matches_inside = right - c.matches_before;
            c.row = c.matches_before as u64 + extra;
            c.extra_before = extra;
            extra += c.extra();
            true
        });
    }

    fn anchor_at(&self, file_line: u64) -> ViewAnchor {
        ViewAnchor {
            file_line,
            row_offset: self
                .file_line_to_row(file_line)
                .saturating_sub(self.viewport.anchor_line()),
            pixel_offset: self.viewport.pixel_offset(),
        }
    }
    /// On the owning thread, retain one valid file line across display changes,
    /// even when it no longer matches. Invalid lines leave the pin unchanged.
    /// Uses O(1) space and O(log matches) time; filter/search results are untouched.
    pub fn pin_file_line(&mut self, file_line: u64) {
        if file_line >= self.total_file_lines() {
            return;
        }
        let keep = ViewAnchor {
            file_line,
            row_offset: self
                .file_line_to_row(file_line)
                .saturating_sub(self.viewport.anchor_line()),
            pixel_offset: self.viewport.pixel_offset(),
        };
        self.pinned_line = Some(keep);
        self.restore_view_anchor(Some(keep));
    }

    pub fn clear_pin(&mut self) {
        if self.pinned_line.is_some() {
            let keep = self.top_file_line().map(|line| self.anchor_at(line));
            self.pinned_line = None;
            self.restore_view_anchor(keep);
        }
    }

    pub fn set_max_render_bytes(&mut self, n: usize) {
        self.max_render_bytes = n.max(16);
    }

    fn sync_viewport(&mut self) {
        if self
            .pinned_line
            .is_some_and(|pin| pin.file_line >= self.total_file_lines())
        {
            self.pinned_line = None;
        }
        self.pinned_match_row = self.pinned_line.and_then(|pin| {
            let matches = self.active_matches()?;
            let row = matches.binary_search(&pin.file_line).err()? as u64;
            let preceding = self
                .expanded_contexts
                .partition_point(|c| c.start <= pin.file_line);
            if let Some(c) = preceding.checked_sub(1).map(|i| &self.expanded_contexts[i]) {
                if pin.file_line < c.end {
                    return None;
                }
            }
            Some(row + self.expanded_rows_before(pin.file_line, row as usize))
        });
        // Precompute the two coordinates and hidden prefix for each range.
        // Do not scan the file or copy the result array when folding.
        let total = self.total_file_lines();
        self.folds.retain_mut(|f| {
            f.end = f.end.min(total);
            f.end > f.start + 1
        });
        let mut hidden_before = 0;
        for i in 0..self.folds.len() {
            let base_row = self.base_file_line_to_row(self.folds[i].start);
            let end = self.folds[i].end;
            let hidden = if self.folds[i].collapsed {
                self.base_file_line_to_row(end).saturating_sub(base_row + 1)
            } else {
                0
            };
            let f = &mut self.folds[i];
            f.base_row = base_row;
            f.hidden = hidden;
            f.hidden_before = hidden_before;
            hidden_before += hidden;
        }
        let n = self.display_rows();
        self.viewport.set_rows(
            n,
            self.folds
                .iter()
                .filter(|f| f.hidden > 0)
                .map(|f| f.base_row - f.hidden_before),
        );
    }

    fn view_anchor(&self) -> Option<ViewAnchor> {
        if let Some(pin) = self.pinned_line {
            let row = self.file_line_to_row(pin.file_line);
            if row >= self.viewport.anchor_line()
                && row <= self.viewport.last_visible_line()
                && self.row_to_file_line(row) == Some(pin.file_line)
            {
                let scroll = (self.viewport.anchor_line(), self.viewport.pixel_offset());
                return Some(if scroll == self.last_restored_scroll {
                    pin
                } else {
                    ViewAnchor {
                        row_offset: row - scroll.0,
                        pixel_offset: scroll.1,
                        ..pin
                    }
                });
            }
        }
        self.top_file_line().map(|file_line| ViewAnchor {
            file_line,
            row_offset: 0,
            pixel_offset: self.viewport.pixel_offset(),
        })
    }

    fn restore_view_anchor(&mut self, keep: Option<ViewAnchor>) {
        self.sync_viewport();
        if let Some(keep) = keep {
            if self
                .pinned_line
                .is_some_and(|pin| pin.file_line == keep.file_line)
            {
                self.pinned_line = Some(keep);
            }
            let row = self.file_line_to_row(keep.file_line);
            self.viewport
                .scroll_to_line(row.saturating_sub(keep.row_offset), ScrollTo::Top);
            if row >= keep.row_offset {
                let height = self.viewport.row_height(self.viewport.anchor_line());
                self.viewport
                    .scroll_by_pixels(keep.pixel_offset.min(height - 0.001));
            }
        }
        self.last_restored_scroll = (self.viewport.anchor_line(), self.viewport.pixel_offset());
    }

    // ---- 坐标换算 ----

    fn expanded_rows_before(&self, file_line: u64, matches_before: usize) -> u64 {
        let preceding = self
            .expanded_contexts
            .partition_point(|c| c.start < file_line);
        preceding.checked_sub(1).map_or(0, |i| {
            let c = &self.expanded_contexts[i];
            let interior_matches = (matches_before - c.matches_before).min(c.matches_inside);
            c.extra_before + (file_line.min(c.end) - c.start) - interior_matches as u64
        })
    }

    /// 视图行号 → 文件行号。
    pub fn row_to_file_line(&self, row: u64) -> Option<u64> {
        let preceding = self
            .folds
            .partition_point(|f| f.base_row - f.hidden_before < row);
        let hidden = preceding.checked_sub(1).map_or(0, |i| {
            let f = &self.folds[i];
            f.hidden_before + f.hidden
        });
        self.base_row_to_file_line(row.checked_add(hidden)?)
    }

    fn base_row_to_file_line(&self, row: u64) -> Option<u64> {
        match self.active_matches() {
            Some(m) => {
                let row = match self.pinned_match_row {
                    Some(pin_row) if row == pin_row => {
                        return self.pinned_line.map(|pin| pin.file_line);
                    }
                    Some(pin_row) if row > pin_row => row - 1,
                    _ => row,
                };
                let preceding = self.expanded_contexts.partition_point(|c| c.row <= row);
                let row = if let Some(i) = preceding.checked_sub(1) {
                    let c = &self.expanded_contexts[i];
                    let offset = row - c.row;
                    if offset < c.len() {
                        return Some(c.start + offset);
                    }
                    row - c.extra_before - c.extra()
                } else {
                    row
                };
                m.get(row as usize).copied()
            }
            None => (row < self.index.total_lines).then_some(row),
        }
    }

    /// 文件行号 → 视图行号。隐藏行定位到折叠头；未命中行定位到之后最近的一行。
    pub fn file_line_to_row(&self, file_line: u64) -> u64 {
        let base_row = self.base_file_line_to_row(file_line);
        let preceding = self.folds.partition_point(|f| f.base_row < base_row);
        let hidden = preceding.checked_sub(1).map_or(0, |i| {
            let f = &self.folds[i];
            f.hidden_before + (base_row - f.base_row).min(f.hidden)
        });
        base_row - hidden
    }

    fn base_file_line_to_row(&self, file_line: u64) -> u64 {
        match self.active_matches() {
            Some(m) => {
                let row = m.partition_point(|&l| l < file_line);
                row as u64
                    + self.expanded_rows_before(file_line, row)
                    + u64::from(
                        self.pinned_match_row.is_some()
                            && self
                                .pinned_line
                                .is_some_and(|pin| pin.file_line < file_line),
                    )
            }
            None => file_line,
        }
    }

    pub fn top_file_line(&self) -> Option<u64> {
        self.row_to_file_line(self.viewport.anchor_line())
    }

    /// Decode one file line without changing the viewport. UI-only edit and
    /// copy operations use this to keep their buffers proportional to the
    /// user's selection rather than to the mapped file size.
    pub fn line_text(&self, file_line: u64) -> Option<String> {
        let raw = self.line_bytes(file_line)?;
        Some(prepare_plain(raw, self.encoding, self.max_render_bytes).text)
    }

    /// Look up enabled include descriptions for one original, zero-based file line.
    /// Intended for UI hover: uses the compiled matcher on the untruncated bytes,
    /// without changing the viewport or scan state. Returns no entries for an
    /// invalid line and suppresses blank or repeated descriptions in rule order.
    pub fn filter_descriptions_at(&self, file_line: u64) -> Vec<&str> {
        let Some(raw) = self.line_bytes(file_line) else {
            return Vec::new();
        };
        let mut hits = Vec::new();
        self.matcher.matching_filters(raw, &mut hits);
        let mut seen = HashSet::new();
        self.matcher
            .filters()
            .iter()
            .zip(hits)
            .filter(|(filter, hit)| *hit && !filter.excluding)
            .map(|(filter, _)| filter.description.trim())
            .filter(|desc| !desc.is_empty() && seen.insert(*desc))
            .collect()
    }

    fn line_bytes(&self, file_line: u64) -> Option<&[u8]> {
        let data = self.source.data();
        let mut line_buf = Vec::with_capacity(1);
        self.index.line_spans(data, file_line, 1, &mut line_buf);
        let &(start, end) = line_buf.first()?;
        Some(self.line_slice(start, end))
    }

    fn line_slice(&self, start: u64, end: u64) -> &[u8] {
        let mut start = start as usize;
        if start == 0 {
            start = self.source.bom_len().min(end as usize);
        }
        &self.source.data()[start..end as usize]
    }

    /// 按**文件行号**跳转，两种视图下都好用。
    pub fn goto_file_line(&mut self, file_line: u64, how: ScrollTo) {
        // Explicit navigation should reveal its target, not stop at the header.
        if let Some(i) = self.fold_for_line(file_line) {
            let f = &self.folds[i];
            if f.hidden > 0 && self.base_file_line_to_row(file_line) > f.base_row {
                self.folds[i].collapsed = false;
                self.sync_viewport();
            }
        }
        let row = self.file_line_to_row(file_line);
        self.viewport.scroll_to_line(row, how);
    }

    // ---- 渲染 ----

    /// 当前视口应该画的那些行。每帧调用。
    pub fn rows(&self) -> Vec<RenderRow> {
        self.rows_with_search_highlighter(None)
    }

    /// Prepare one original line, even when hidden by the viewport's filters
    /// or folds. The caller may provide current styles for a tab whose scan
    /// is deferred; this never changes its hits, folds, or scroll position.
    pub fn row_at_file_line(
        &self,
        file_line: u64,
        matcher: &MatcherSet,
        search_highlighter: Option<&MatcherSet>,
    ) -> Option<RenderRow> {
        Some(self.make_row(
            file_line,
            self.line_bytes(file_line)?,
            matcher,
            &mut Vec::new(),
            &mut Vec::new(),
            search_highlighter,
        ))
    }

    pub fn rows_with_search_highlighter(
        &self,
        search_highlighter: Option<&MatcherSet>,
    ) -> Vec<RenderRow> {
        let count = self.viewport.visible_rows();
        if count == 0 {
            return Vec::new();
        }
        let first = self.viewport.anchor_line();
        let mut out = Vec::with_capacity(count);
        let mut line_buf = Vec::with_capacity(count);
        let mut spans = Vec::new();
        let mut search_spans = Vec::new();

        match (self.active_matches(), self.folds.is_empty()) {
            // Locate each visible run once, including contiguous context rows.
            (Some(_), _) | (_, false) => {
                let mut lines = (first..first + count as u64)
                    .map_while(|row| self.row_to_file_line(row))
                    .peekable();
                while let Some(file_line) = lines.next() {
                    let mut run = 1;
                    while lines.peek() == Some(&(file_line + run as u64)) {
                        lines.next();
                        run += 1;
                    }
                    self.index
                        .line_spans(self.source.data(), file_line, run, &mut line_buf);
                    for (offset, &(s, e)) in line_buf.iter().enumerate() {
                        out.push(self.make_row(
                            file_line + offset as u64,
                            self.line_slice(s, e),
                            &self.matcher,
                            &mut spans,
                            &mut search_spans,
                            search_highlighter,
                        ));
                    }
                }
            }
            // 全部视图：一次锚点定位后顺序扫，最省
            (None, true) => {
                self.index
                    .line_spans(self.source.data(), first, count, &mut line_buf);
                for (i, &(s, e)) in line_buf.iter().enumerate() {
                    out.push(self.make_row(
                        first + i as u64,
                        self.line_slice(s, e),
                        &self.matcher,
                        &mut spans,
                        &mut search_spans,
                        search_highlighter,
                    ));
                }
            }
        }
        out
    }

    fn make_row(
        &self,
        file_line: u64,
        raw: &[u8],
        matcher: &MatcherSet,
        spans: &mut Vec<Span>,
        search_spans: &mut Vec<Span>,
        search_highlighter: Option<&MatcherSet>,
    ) -> RenderRow {
        let enc = self.encoding;

        if matcher.is_noop() && search_highlighter.is_none_or(MatcherSet::is_noop) {
            let line = prepare_plain(raw, enc, self.max_render_bytes);
            return RenderRow {
                file_line,
                text: line.text,
                truncated: line.truncated,
                line_filter: None,
                spans: Vec::new(),
                search_spans: Vec::new(),
            };
        }

        let verdict = matcher.analyze(raw, spans);
        search_spans.clear();
        if let Some(highlighter) = search_highlighter {
            highlighter.analyze(raw, search_spans);
        }
        let line =
            prepare_line_with_extra_spans(raw, enc, spans, search_spans, self.max_render_bytes);
        RenderRow {
            file_line,
            text: line.text,
            truncated: line.truncated,
            line_filter: verdict.line_filter,
            spans: std::mem::take(spans),
            search_spans: std::mem::take(search_spans),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::matcher::{FilterSpec, HighlightMode, RegexHighlight};
    use crate::progress::Progress;
    use crate::source::Encoding;

    /// 造一个不落盘的 Document。
    fn doc_from(text: &str, line_height: f32, height: f32) -> Document {
        let src = Arc::new(FileSource::from_bytes_for_test(
            text.as_bytes().to_vec(),
            Encoding::Utf8,
        ));
        let index = Arc::new(LineIndex::build_full(src.data(), &Progress::default()).unwrap());
        let mut d = Document::new(src, index, line_height);
        d.viewport_mut().set_height(height);
        d
    }

    fn sample() -> Document {
        let mut s = String::new();
        for i in 0..1000 {
            if i % 10 == 0 {
                s.push_str(&format!("{i:04} TARGET payload\n"));
            } else {
                s.push_str(&format!("{i:04} filler payload\n"));
            }
        }
        // 行高 10、视口 50 → 每屏 5 行
        doc_from(&s, 10.0, 50.0)
    }

    fn set_filter(d: &mut Document, f: FilterSpec) {
        d.set_matcher(Arc::new(MatcherSet::new(vec![f], Encoding::Utf8).unwrap()));
    }

    fn run_scan(d: &mut Document) {
        let out = crate::scan::scan_all(
            d.source().data(),
            d.index(),
            d.matcher(),
            &Progress::default(),
        )
        .unwrap();
        match out {
            crate::scan::ScanOutcome::Matched(v) => d.set_matches(Some(Arc::new(v))),
            crate::scan::ScanOutcome::AllVisible => d.set_matches(None),
        }
    }

    #[test]
    fn rows_start_at_viewport_anchor() {
        let d = sample();
        let rows = d.rows();
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0].file_line, 0);
        assert_eq!(rows[0].text, "0000 TARGET payload");
        assert_eq!(rows[4].file_line, 4);
    }

    #[test]
    fn rows_follow_scroll() {
        let mut d = sample();
        d.viewport_mut().scroll_to_line(100, ScrollTo::Top);
        let rows = d.rows();
        assert_eq!(rows[0].file_line, 100);
        assert_eq!(rows[0].text, "0100 TARGET payload");
    }

    #[test]
    fn line_text_decodes_without_moving_viewport() {
        let d = sample();
        assert_eq!(d.line_text(10).as_deref(), Some("0010 TARGET payload"));
        assert_eq!(d.viewport().anchor_line(), 0);
        assert_eq!(d.line_text(1000), None);
    }

    #[test]
    fn file_line_preview_tracks_filter_and_search_styles_without_changing_view() {
        let mut d = doc_from("\u{feff}中文 tag CWV:520 尾部 520\r\nvisible\n", 10., 30.);
        let mut filters = vec![
            FilterSpec {
                text: "tag".into(),
                mode: HighlightMode::Line,
                back: Some(0x336699),
                ..Default::default()
            },
            FilterSpec {
                text: r"CWV:(\d+)".into(),
                regex: true,
                regex_highlight: RegexHighlight::CaptureIndex(1),
                ..Default::default()
            },
        ];
        let matcher = Arc::new(MatcherSet::new(filters.clone(), Encoding::Utf8).unwrap());
        d.set_matcher(matcher.clone());
        let search = MatcherSet::new(
            vec![FilterSpec {
                text: "520".into(),
                mode: HighlightMode::Field,
                ..Default::default()
            }],
            Encoding::Utf8,
        )
        .unwrap();
        let viewport = d.rows_with_search_highlighter(Some(&search));
        let row = d.row_at_file_line(0, &matcher, Some(&search)).unwrap();
        assert_eq!(row, viewport[0]);
        assert!(row.text.starts_with("中文"));
        assert_eq!(row.line_filter, Some(0));
        assert_eq!(row.spans.len(), 1);
        assert_eq!(row.spans[0].start, row.text.find("520").unwrap());
        assert_eq!(row.search_spans.len(), 2);

        // A marked line can be hidden by the cached results of an inactive tab.
        d.set_matches(Some(Arc::new(vec![1])));
        d.set_show_only_filtered(true);
        assert_eq!(d.top_file_line(), Some(1));
        let no_search = d.row_at_file_line(0, &matcher, None).unwrap();
        assert_eq!(no_search.spans, row.spans);
        assert!(no_search.search_spans.is_empty());

        for filter in &mut filters {
            filter.enabled = false;
        }
        let disabled = MatcherSet::new(filters, Encoding::Utf8).unwrap();
        let no_filter = d.row_at_file_line(0, &disabled, Some(&search)).unwrap();
        assert_eq!(no_filter.line_filter, None);
        assert!(no_filter.spans.is_empty());
        assert_eq!(no_filter.search_spans, row.search_spans);
        let plain = d.row_at_file_line(0, &disabled, None).unwrap();
        assert_eq!(plain.text, row.text);
        assert!(plain.search_spans.is_empty());
        assert!(d.row_at_file_line(2, &disabled, None).is_none());
        assert!(Arc::ptr_eq(d.matcher(), &matcher));
        assert_eq!(d.matched_lines().unwrap().as_ref(), &[1]);
        assert_eq!(d.top_file_line(), Some(1));
        assert_eq!(d.pinned_file_line(), None);
        assert!(d.show_only_filtered());
    }

    #[test]
    fn filter_descriptions_use_original_line_hits_in_rule_order() {
        let mut d = doc_from(
            "\u{feff}用于截断的中文前缀 CWV CWV blocked\r\nblocked\r\ncwv\r\n",
            10.,
            50.,
        );
        d.set_max_render_bytes(16);
        let literal = |text: &str, description: &str| FilterSpec {
            text: text.into(),
            description: description.into(),
            case_sensitive: true,
            ..Default::default()
        };
        let rules = vec![
            FilterSpec {
                text: r"CWV(?::(\d+))?".into(),
                regex: true,
                regex_highlight: RegexHighlight::CaptureIndex(1),
                ..literal("CWV", "曝光字段")
            },
            literal("CWV", " 同一行的第二条说明 "),
            literal("CWV", "曝光字段"),
            literal("CWV", " "),
            FilterSpec {
                enabled: false,
                ..literal("CWV", "禁用规则")
            },
            FilterSpec {
                excluding: true,
                ..literal("blocked", "排除规则")
            },
        ];
        d.set_matcher(Arc::new(MatcherSet::new(rules, Encoding::Utf8).unwrap()));
        let row = &d.rows()[0];
        assert!(row.truncated);
        assert!(!row.text.contains("CWV"));
        assert_eq!(
            d.filter_descriptions_at(0),
            ["曝光字段", "同一行的第二条说明"]
        );
        assert!(d.filter_descriptions_at(1).is_empty());
        assert!(d.filter_descriptions_at(2).is_empty());
        assert!(d.filter_descriptions_at(3).is_empty());
        assert_eq!(d.viewport().anchor_line(), 0);
    }

    #[test]
    fn display_rows_is_file_lines_when_unfiltered() {
        let d = sample();
        assert_eq!(d.display_rows(), 1000);
        assert_eq!(d.viewport().total_lines(), 1000);
    }

    #[test]
    fn folding_preserves_file_numbers_and_expands_at_the_same_position() {
        let mut d = sample();
        d.goto_file_line(40, ScrollTo::Top);
        d.pin_file_line(44); // The anchor of an upward drag may become hidden.
        assert!(!d.fold_range(42, 42));
        assert!(!d.fold_range(42, 1000));
        assert!(d.fold_range(42, 44));
        assert_eq!(d.display_rows(), 998);
        assert_eq!(d.total_file_lines(), 1000);
        assert_eq!(d.fold_header_at(42), Some(true));
        assert_eq!(d.collapsed_fold_range_at(42), Some((42, 44)));
        assert_eq!(d.fold_header_at(43), None);
        assert_eq!(d.file_line_to_row(44), 42);
        assert_eq!(d.viewport().row_at_offset(35.0), Some(42));
        assert_eq!(d.viewport().row_at_offset(40.0), Some(43));
        let visible = |d: &Document| d.rows().iter().map(|r| r.file_line).collect::<Vec<_>>();
        assert_eq!(visible(&d), vec![40, 41, 42, 45]);
        assert!(d.toggle_fold_at(42));
        assert_eq!(d.fold_header_at(42), Some(false));
        assert_eq!(d.fold_header_for_line(43), Some((42, false)));
        assert_eq!(d.collapsed_fold_range_at(42), None);
        assert_eq!(visible(&d), vec![40, 41, 42, 43, 44]);
        assert!(d.toggle_fold_at(42));
        assert_eq!(visible(&d), vec![40, 41, 42, 45]);
        assert!(d.toggle_fold_at(42));
        assert!(d.cancel_fold_at(43));
        assert_eq!(d.fold_header_at(42), None);
        assert_eq!(d.fold_header_for_line(43), None);
        assert!(!d.toggle_fold_at(42));
    }

    #[test]
    fn multiple_folds_keep_prefix_offsets_and_merge_overlapping_selections() {
        let mut d = sample();
        assert!(d.fold_range(1, 3));
        assert!(d.fold_range(6, 8));
        assert_eq!(d.file_line_to_row(9), 5);
        assert_eq!(d.row_to_file_line(5), Some(9));
        assert!(!d.can_fold_range(2, 5)); // Stale hidden endpoint.
        assert!(d.fold_range(1, 6)); // Include the older second fold's hidden tail.
        assert_eq!(d.fold_header_at(1), Some(true));
        assert_eq!(d.row_to_file_line(2), Some(9));
        assert_eq!(d.row_to_file_line(d.display_rows()), None);
        d.goto_file_line(7, ScrollTo::Top);
        assert_eq!(d.top_file_line(), Some(7));
        assert_eq!(d.display_rows(), 1000);
        assert_eq!(d.fold_header_at(1), Some(false));
    }

    #[test]
    fn folds_compose_with_filtered_context_without_changing_results() {
        let mut d = sample();
        let matches = Arc::new(vec![2, 5, 9, 20]);
        d.set_matches(Some(matches.clone()));
        d.set_show_only_filtered(true);
        assert!(d.expand_result_context(5, 9));
        assert!(d.fold_range(2, 7));
        assert_eq!(d.fold_header_at(2), Some(true));
        assert_eq!(d.row_to_file_line(1), Some(8));
        assert_eq!(d.row_to_file_line(2), Some(9));
        assert!(Arc::ptr_eq(&d.matched_lines().unwrap(), &matches));
        assert_eq!(d.match_count(), Some(4));

        d.set_display_matches(Some(Arc::new(vec![4, 6, 9])));
        assert_eq!(d.fold_header_at(2), None);
        assert_eq!(d.fold_header_at(4), Some(true));
        assert_eq!(d.collapsed_fold_range_at(4), Some((2, 7)));
        assert_eq!(d.row_to_file_line(1), Some(9));
        d.set_display_matches(Some(Arc::new(vec![])));
        assert_eq!(d.display_rows(), 0);
        d.set_show_only_filtered(false);
        assert_eq!(d.fold_header_at(2), Some(true));
        assert_eq!(d.row_to_file_line(3), Some(8));
    }

    #[test]
    fn expanded_context_marks_only_visible_interval_edges() {
        let mut d = sample();
        d.set_matches(Some(Arc::new(vec![2, 6, 8])));
        d.set_show_only_filtered(true);
        let edges = |d: &Document, line| d.expanded_context_edges(d.file_line_to_row(line), line);
        assert_eq!(edges(&d, 2), (false, false));
        assert!(d.expand_result_context(2, 6));
        assert!(d.expand_result_context(8, 6));
        assert_eq!(edges(&d, 3), (true, false));
        assert_eq!(edges(&d, 4), (false, false));
        assert_eq!(edges(&d, 5), (false, true));
        assert_eq!(edges(&d, 6), (false, false));
        assert_eq!(edges(&d, 7), (true, true));
        assert!(d.fold_range(2, 4));
        assert_eq!(edges(&d, 5), (true, true));
        assert!(d.collapse_result_context_at(6));
        assert_eq!(edges(&d, 6), (false, false));
        assert_eq!(edges(&d, 7), (true, true));
        d.set_show_only_filtered(false);
        assert_eq!(edges(&d, 5), (false, false));
        assert_eq!(edges(&d, 7), (false, false));
    }

    #[test]
    fn folds_survive_append_but_do_not_carry_to_rewritten_files() {
        let mut d = doc_from("a\nb\nc\nd\n", 10.0, 20.0);
        assert!(d.fold_range(1, 3));
        let grown = Arc::new(FileSource::from_bytes_for_test(
            b"a\nb\nc\nd\ne\n".to_vec(),
            Encoding::Utf8,
        ));
        let index = Arc::new(LineIndex::build_full(grown.data(), &Progress::default()).unwrap());
        d.replace_source_and_index(grown.clone(), index.clone(), true);
        assert_eq!(d.fold_header_at(1), Some(true));
        assert_eq!(d.row_to_file_line(2), Some(4));
        d.replace_source_and_index(grown, index, false);
        assert_eq!(d.display_rows(), 5);
        assert_eq!(d.fold_header_at(1), None);
    }

    #[test]
    fn filtered_view_shows_only_matches_but_keeps_file_line_numbers() {
        let mut d = sample();
        set_filter(
            &mut d,
            FilterSpec {
                text: "TARGET".into(),
                ..Default::default()
            },
        );
        run_scan(&mut d);
        d.set_show_only_filtered(true);

        assert_eq!(d.display_rows(), 100);
        assert_eq!(d.viewport().total_lines(), 100);

        let rows = d.rows();
        assert_eq!(rows.len(), 5);
        // 关键：行号槽里必须是原始文件行号，不是 0..5
        assert_eq!(
            rows.iter().map(|r| r.file_line).collect::<Vec<_>>(),
            vec![0, 10, 20, 30, 40]
        );
    }

    #[test]
    fn display_matches_can_include_search_rows_without_changing_filter_matches() {
        let mut d = sample();
        d.set_matches(Some(Arc::new(vec![10, 20])));
        d.set_display_matches(Some(Arc::new(vec![3, 10, 20])));
        d.set_show_only_filtered(true);

        assert_eq!(d.match_count(), Some(2));
        assert_eq!(d.matched_lines().unwrap().as_slice(), &[10, 20]);
        assert_eq!(d.display_rows(), 3);
        assert_eq!(
            d.rows().iter().map(|row| row.file_line).collect::<Vec<_>>(),
            vec![3, 10, 20]
        );
    }

    #[test]
    fn clicked_line_keeps_its_pixel_position_across_filter_and_search_updates() {
        let mut d = sample();
        d.viewport_mut().scroll_to_line(500, ScrollTo::Top);
        d.viewport_mut().scroll_by_pixels(3.5);
        d.viewport_mut().set_max_h_scroll(200.0);
        d.viewport_mut().scroll_h_by(75.0);
        d.pin_file_line(502);
        let screen_y = |d: &Document| {
            (d.file_line_to_row(502) - d.viewport().anchor_line()) as f32 * 10.0
                - d.viewport().pixel_offset()
        };
        let expected_y = screen_y(&d);

        set_filter(
            &mut d,
            FilterSpec {
                text: "TARGET".into(),
                ..Default::default()
            },
        );
        d.set_show_only_filtered(true);
        run_scan(&mut d);
        assert_eq!(screen_y(&d), expected_y);
        assert!(d.rows().iter().any(|row| row.file_line == 502));
        assert_eq!(d.match_count(), Some(100), "pin is not a filter hit");

        let searched = Arc::new(vec![100, 200, 300, 400, 501, 600, 700, 800]);
        d.set_display_matches(Some(searched.clone()));
        assert_eq!(screen_y(&d), expected_y);
        assert_eq!(d.viewport().h_scroll(), 75.0);
        assert!(Arc::ptr_eq(d.display_matches.as_ref().unwrap(), &searched));

        // A search in flight can temporarily have no hits. Its final result
        // must recover the preferred position rather than inherit the clamp.
        d.set_display_matches(Some(Arc::new(vec![])));
        assert_eq!(d.display_rows(), 1);
        assert_eq!(d.rows()[0].file_line, 502);
        d.set_display_matches(Some(searched));
        assert_eq!(screen_y(&d), expected_y);
        d.set_show_only_filtered(false);
        assert_eq!(screen_y(&d), expected_y);
        d.set_show_only_filtered(true);
        assert_eq!(screen_y(&d), expected_y);
    }

    #[test]
    fn virtual_pin_is_sorted_unique_and_round_trips_at_result_boundaries() {
        for (pin, matches, expected) in [
            (5, vec![10, 30], vec![5, 10, 30]),
            (20, vec![10, 30], vec![10, 20, 30]),
            (40, vec![10, 30], vec![10, 30, 40]),
            (10, vec![10, 30], vec![10, 30]),
            (20, vec![], vec![20]),
        ] {
            let mut d = sample();
            let matches = Arc::new(matches);
            d.set_matches(Some(matches.clone()));
            d.set_show_only_filtered(true);
            d.pin_file_line(pin);
            d.viewport_mut().scroll_to_top();
            assert_eq!(d.display_rows(), expected.len() as u64);
            assert_eq!(
                d.rows().iter().map(|row| row.file_line).collect::<Vec<_>>(),
                expected
            );
            for (row, &file_line) in expected.iter().enumerate() {
                assert_eq!(d.row_to_file_line(row as u64), Some(file_line));
                assert_eq!(d.file_line_to_row(file_line), row as u64);
            }
            for file_line in 0..=50 {
                assert_eq!(
                    d.file_line_to_row(file_line),
                    expected.partition_point(|&line| line < file_line) as u64
                );
            }
            assert_eq!(d.row_to_file_line(expected.len() as u64), None);
            assert!(Arc::ptr_eq(&d.matched_lines().unwrap(), &matches));
            assert!(Arc::ptr_eq(d.display_matches.as_ref().unwrap(), &matches));
        }
    }

    #[test]
    fn clicking_another_line_replaces_the_previous_pin() {
        let mut d = sample();
        d.set_matches(Some(Arc::new(vec![10, 30])));
        d.set_show_only_filtered(true);
        d.pin_file_line(20);
        d.pin_file_line(30);
        assert_eq!(d.display_rows(), 2);
        assert_eq!(
            d.rows().iter().map(|row| row.file_line).collect::<Vec<_>>(),
            vec![10, 30]
        );
        d.set_display_matches(Some(Arc::new(vec![])));
        assert_eq!(d.rows()[0].file_line, 30);
    }

    #[test]
    fn revealed_gaps_are_sorted_and_do_not_change_real_matches() {
        let mut d = sample();
        let matches = Arc::new(vec![10, 20, 27, 28, 35, 42]);
        d.set_matches(Some(matches.clone()));
        d.set_show_only_filtered(true);
        d.pin_file_line(14);
        assert!(!d.expand_result_context(27, 28));
        assert!(!d.expand_result_context(10, 14));
        assert!(!d.expand_result_context(10, 10));
        assert!(d.expand_result_context(35, 27));
        assert!(d.expand_result_context(10, 20));
        assert!(d.has_result_context_at(20));
        assert!(!d.expand_result_context(20, 10));

        for pin in [14, 33, 23, 5, 49] {
            d.pin_file_line(pin);
            let mut expected = (10..=20)
                .chain(27..=35)
                .chain([42, pin])
                .collect::<Vec<_>>();
            expected.sort_unstable();
            expected.dedup();
            assert_eq!(d.display_rows(), expected.len() as u64);
            for (row, &line) in expected.iter().enumerate() {
                assert_eq!(d.row_to_file_line(row as u64), Some(line));
            }
            for line in 0..=50 {
                assert_eq!(
                    d.file_line_to_row(line),
                    expected.partition_point(|&n| n < line) as u64
                );
            }
            assert_eq!(d.row_to_file_line(expected.len() as u64), None);
        }
        assert!(Arc::ptr_eq(&d.matched_lines().unwrap(), &matches));
        assert_eq!(d.match_count(), Some(6));
        assert!(d.collapse_result_context_at(20));
        assert!(!d.has_result_context_at(10));
        assert!(d.has_result_context_at(35));
    }

    #[test]
    fn expanding_keeps_the_pinned_result_at_its_screen_offset() {
        let mut d = sample();
        d.set_matches(Some(Arc::new(vec![10, 30, 40, 50, 60, 70, 80])));
        d.set_show_only_filtered(true);
        d.viewport_mut().scroll_by_pixels(3.0);
        d.pin_file_line(30);
        assert!(d.expand_result_context(10, 30));
        assert_eq!(d.viewport().pixel_offset(), 3.0);
        assert_eq!(d.file_line_to_row(30) - d.viewport().anchor_line(), 1);
        let visible: Vec<_> = d.rows().into_iter().map(|r| r.file_line).collect();
        assert_eq!(visible, [29, 30, 40, 50, 60, 70]);
        assert!(d.collapse_result_context_at(30));
        assert_eq!(d.file_line_to_row(30) - d.viewport().anchor_line(), 1);
    }

    #[test]
    fn context_survives_new_interior_hits_but_not_removed_endpoints() {
        let mut d = sample();
        d.set_matches(Some(Arc::new(vec![10, 20, 30])));
        d.set_show_only_filtered(true);
        d.expand_result_context(10, 20);
        d.expand_result_context(20, 30);
        d.set_display_matches(Some(Arc::new(vec![10, 15, 20, 30])));
        assert_eq!(d.display_rows(), 21);
        d.set_display_matches(Some(Arc::new(vec![11, 15, 20, 30])));
        assert!(!d.has_result_context_at(15));
        assert!(d.has_result_context_at(25));
        assert_eq!(d.display_rows(), 13);
        d.set_show_only_filtered(false);
        assert!(!d.has_result_context_at(25));
        d.set_show_only_filtered(true);
        assert_eq!(d.display_rows(), 4);
    }

    #[test]
    fn overlapping_context_preserves_intermediate_filter_highlighting() {
        let mut d = doc_from(
            "outer\nnoise\ninner\nnoise\nouter\nnoise\nouter\n",
            10.0,
            90.0,
        );
        d.set_matcher(Arc::new(
            MatcherSet::new(
                vec![
                    FilterSpec {
                        text: "outer".into(),
                        ..FilterSpec::default()
                    },
                    FilterSpec {
                        text: "inner".into(),
                        back: Some(0xff4400),
                        ..FilterSpec::default()
                    },
                ],
                Encoding::Utf8,
            )
            .unwrap(),
        ));
        run_scan(&mut d);
        d.set_show_only_filtered(true);
        assert_eq!(d.rows()[1].line_filter, Some(1));
        assert!(d.expand_result_context(4, 0));
        assert!(d.expand_result_context(2, 6));
        assert_eq!(d.match_count(), Some(4));
        let rows = d.rows();
        assert_eq!(
            rows.iter().map(|r| r.file_line).collect::<Vec<_>>(),
            (0..7).collect::<Vec<_>>()
        );
        assert_eq!(rows[2].line_filter, Some(1));
        assert_eq!(d.expanded_context_edges(1, 1), (true, false));
        assert_eq!(d.expanded_context_edges(5, 5), (false, true));
        assert!(d.collapse_result_context_at(4));
        assert_eq!(
            d.rows().iter().map(|r| r.file_line).collect::<Vec<_>>(),
            [0, 2, 4, 6]
        );
    }

    #[test]
    fn manual_scroll_updates_the_pins_preferred_position() {
        let mut d = sample();
        d.viewport_mut().scroll_to_line(500, ScrollTo::Top);
        d.pin_file_line(502);
        d.viewport_mut().scroll_by_pixels(10.0);
        d.set_matches(Some(Arc::new((0..1000).step_by(10).collect())));
        d.set_show_only_filtered(true);
        assert_eq!(d.file_line_to_row(502) - d.viewport().anchor_line(), 1);

        // Scrolling away stays possible; a later scan preserves that reading
        // position instead of pulling the clicked line back onto the screen.
        d.goto_file_line(800, ScrollTo::Top);
        d.set_display_matches(Some(Arc::new((0..1000).step_by(5).collect())));
        assert_eq!(d.top_file_line(), Some(800));
    }

    #[test]
    fn replacing_a_grown_filtered_source_keeps_the_clicked_line() {
        let mut d = doc_from("a\nb\nc\nd\ne\nf\n", 10.0, 20.0);
        d.set_matches(Some(Arc::new(vec![1, 3, 5])));
        d.set_show_only_filtered(true);
        d.viewport_mut().scroll_to_bottom();
        d.pin_file_line(3);
        let grown = Arc::new(FileSource::from_bytes_for_test(
            b"a\nb\nc\nd\ne\nf\ng\nh\n".to_vec(),
            Encoding::Utf8,
        ));
        let index = Arc::new(LineIndex::build_full(grown.data(), &Progress::default()).unwrap());
        d.replace_source_and_index(grown, index, true);
        d.set_matches(Some(Arc::new(vec![1, 5, 7])));
        assert_eq!(d.rows()[0].file_line, 3);
        assert!(!d.viewport().is_at_bottom());
    }

    #[test]
    fn invalid_or_removed_pins_do_not_create_phantom_rows() {
        let mut d = sample();
        d.pin_file_line(502);
        d.pin_file_line(1000);
        d.set_show_only_filtered(true);
        d.set_display_matches(Some(Arc::new(vec![])));
        assert_eq!(d.rows()[0].file_line, 502);

        let source = Arc::new(FileSource::from_bytes_for_test(Vec::new(), Encoding::Utf8));
        let index = Arc::new(LineIndex::build_full(source.data(), &Progress::default()).unwrap());
        d.replace_source_and_index(source, index, false);
        d.set_display_matches(Some(Arc::new(vec![])));
        assert_eq!(d.display_rows(), 0);
        assert!(d.rows().is_empty());
    }

    #[test]
    fn toggling_filter_view_keeps_top_file_line() {
        let mut d = sample();
        set_filter(
            &mut d,
            FilterSpec {
                text: "TARGET".into(),
                ..Default::default()
            },
        );
        run_scan(&mut d);

        d.viewport_mut().scroll_to_line(500, ScrollTo::Top);
        assert_eq!(d.top_file_line(), Some(500));

        d.set_show_only_filtered(true);
        // 500 是命中行（500 % 10 == 0），应正好停在它上面
        assert_eq!(d.top_file_line(), Some(500));

        d.set_show_only_filtered(false);
        assert_eq!(d.top_file_line(), Some(500));
    }

    #[test]
    fn toggling_from_unmatched_line_lands_on_next_match() {
        let mut d = sample();
        set_filter(
            &mut d,
            FilterSpec {
                text: "TARGET".into(),
                ..Default::default()
            },
        );
        run_scan(&mut d);
        d.viewport_mut().scroll_to_line(503, ScrollTo::Top);
        d.set_show_only_filtered(true);
        assert_eq!(d.top_file_line(), Some(510), "该落到之后最近的命中行");
    }

    #[test]
    fn goto_file_line_works_in_filtered_view() {
        let mut d = sample();
        set_filter(
            &mut d,
            FilterSpec {
                text: "TARGET".into(),
                ..Default::default()
            },
        );
        run_scan(&mut d);
        d.set_show_only_filtered(true);
        d.goto_file_line(300, ScrollTo::Top);
        assert_eq!(d.rows()[0].file_line, 300);
    }

    #[test]
    fn line_mode_filter_marks_whole_row() {
        let mut d = sample();
        set_filter(
            &mut d,
            FilterSpec {
                text: "TARGET".into(),
                mode: HighlightMode::Line,
                ..Default::default()
            },
        );
        let rows = d.rows();
        assert_eq!(rows[0].line_filter, Some(0));
        assert!(rows[0].spans.is_empty());
        assert_eq!(rows[1].line_filter, None, "没命中的行不该上色");
    }

    #[test]
    fn field_mode_filter_yields_spans_on_matched_row_only() {
        let mut d = sample();
        set_filter(
            &mut d,
            FilterSpec {
                text: "TARGET".into(),
                mode: HighlightMode::Field,
                ..Default::default()
            },
        );
        let rows = d.rows();
        assert_eq!(rows[0].line_filter, None);
        assert_eq!(rows[0].spans.len(), 1);
        assert_eq!(
            &rows[0].text[rows[0].spans[0].start..rows[0].spans[0].end],
            "TARGET"
        );
        assert!(rows[1].spans.is_empty(), "span 不该串到下一行");
    }

    #[test]
    fn regex_capture_highlights_only_target_values_in_display_text() {
        let text = "\u{feff}曝光 AVGY/AVGYF/CWV/CWR/CWS:576/576/520 EvIdx:1349 尾部 520\r\n中文 CWV/CWR/CWS:576/576/521 CWV/CWR/CWS:576/576/1000\n";
        let mut d = doc_from(text, 18., 100.);
        let mut rule = FilterSpec {
            text: r"CWV/CWR/CWS:\d+/\d+/(\d+)".into(),
            regex: true,
            mode: HighlightMode::Field,
            ..Default::default()
        };
        set_filter(&mut d, rule.clone());
        d.set_matches(Some(Arc::new(vec![0, 1])));
        let mut rows = d.rows();
        let full = rows[0].spans[0];
        assert_eq!(
            &rows[0].text[full.start..full.end],
            "CWV/CWR/CWS:576/576/520"
        );

        rule.regex_highlight = RegexHighlight::CaptureIndex(1);
        assert!(d.update_regex_highlights(Arc::new(
            MatcherSet::new(vec![rule], Encoding::Utf8).unwrap()
        )));
        assert_eq!(d.matched_lines().unwrap().as_ref(), &[0, 1]);
        rows = d.rows();
        let first = &rows[0];
        assert!(first.text.starts_with("曝光"));
        assert_eq!(first.spans.len(), 1);
        assert_eq!(first.spans[0].start, first.text.find("520").unwrap());
        assert_ne!(first.spans[0].start, first.text.rfind("520").unwrap());
        assert_eq!(&first.text[first.spans[0].start..first.spans[0].end], "520");
        let second = &rows[1];
        let ranges: Vec<_> = second
            .spans
            .iter()
            .map(|s| &second.text[s.start..s.end])
            .collect();
        assert_eq!(ranges, ["521", "1000"]);
    }

    #[test]
    fn regex_number_highlights_reuse_matches_and_follow_display_offsets() {
        let mut d = doc_from("\u{feff}中文 x=20/30/40 x=50 尾部 40\r\n", 18., 100.);
        let mut rule = FilterSpec {
            text: r"x=\d+(?:/\d+/\d+)?".into(),
            regex: true,
            mode: HighlightMode::Field,
            ..Default::default()
        };
        set_filter(&mut d, rule.clone());
        let matches = Arc::new(vec![0]);
        d.set_matches(Some(matches.clone()));

        rule.regex_highlight = RegexHighlight::from_numbers("1 3");
        assert!(d.update_regex_highlights(Arc::new(
            MatcherSet::new(vec![rule], Encoding::Utf8).unwrap()
        )));
        let retained_matches = d.matched_lines().unwrap();
        assert!(Arc::ptr_eq(&matches, &retained_matches));
        let rows = d.rows();
        let row = &rows[0];
        assert!(row.text.starts_with("中文"));
        let highlighted: Vec<_> = row
            .spans
            .iter()
            .map(|s| &row.text[s.start..s.end])
            .collect();
        assert_eq!(highlighted, ["20", "40", "50"]);
        assert_eq!(row.spans[1].start, row.text.find("40").unwrap());
    }

    #[test]
    fn search_highlights_are_separate_from_filter_highlights() {
        let mut d = sample();
        set_filter(
            &mut d,
            FilterSpec {
                text: "TARGET".into(),
                mode: HighlightMode::Field,
                ..Default::default()
            },
        );
        let search = MatcherSet::new(
            vec![FilterSpec {
                text: "payload".into(),
                mode: HighlightMode::Field,
                ..Default::default()
            }],
            Encoding::Utf8,
        )
        .unwrap();

        let rows = d.rows_with_search_highlighter(Some(&search));
        assert_eq!(
            &rows[0].text[rows[0].spans[0].start..rows[0].spans[0].end],
            "TARGET"
        );
        assert_eq!(
            &rows[0].text[rows[0].search_spans[0].start..rows[0].search_spans[0].end],
            "payload"
        );
        assert!(rows[1].spans.is_empty());
        assert_eq!(
            &rows[1].text[rows[1].search_spans[0].start..rows[1].search_spans[0].end],
            "payload"
        );
    }

    #[test]
    fn changing_filter_invalidates_matches() {
        let mut d = sample();
        set_filter(
            &mut d,
            FilterSpec {
                text: "TARGET".into(),
                ..Default::default()
            },
        );
        run_scan(&mut d);
        d.set_show_only_filtered(true);
        assert_eq!(d.display_rows(), 100);

        set_filter(
            &mut d,
            FilterSpec {
                text: "filler".into(),
                ..Default::default()
            },
        );
        assert_eq!(d.match_count(), None, "换了过滤器旧命中集必须作废");
        assert_eq!(d.display_rows(), 1000, "没有命中集时回退到显示全部");
    }

    #[test]
    fn growing_index_extends_display_rows() {
        let mut s = String::new();
        for i in 0..1000 {
            s.push_str(&format!("{i:04} payload\n"));
        }
        let src = Arc::new(FileSource::from_bytes_for_test(
            s.into_bytes(),
            Encoding::Utf8,
        ));
        // 先只索引头部
        let head = Arc::new(LineIndex::build_head(src.data(), 1000));
        let mut d = Document::new(src.clone(), head, 10.0);
        d.viewport_mut().set_height(50.0);
        assert!(!d.index_complete());
        let partial = d.display_rows();
        assert!(partial > 0 && partial < 1000);

        let full = Arc::new(LineIndex::build_full(src.data(), &Progress::default()).unwrap());
        d.set_index(full);
        assert!(d.index_complete());
        assert_eq!(d.display_rows(), 1000);
    }

    #[test]
    fn replacing_grown_source_follows_tail_only_when_already_at_bottom() {
        let mut following = doc_from("one\ntwo\nthree\n", 10.0, 20.0);
        following.viewport_mut().scroll_to_bottom();
        let grown = Arc::new(FileSource::from_bytes_for_test(
            b"one\ntwo\nthree\nfour\nfive\n".to_vec(),
            Encoding::Utf8,
        ));
        let grown_index =
            Arc::new(LineIndex::build_full(grown.data(), &Progress::default()).unwrap());
        following.replace_source_and_index(grown.clone(), grown_index.clone(), true);
        assert!(following.viewport().is_at_bottom());

        let mut reading = doc_from("one\ntwo\nthree\n", 10.0, 10.0);
        reading.viewport_mut().scroll_to_top();
        reading.replace_source_and_index(grown, grown_index, true);
        assert_eq!(reading.viewport().anchor_line(), 0);
        assert!(!reading.viewport().is_at_bottom());
    }

    #[test]
    fn bom_is_not_rendered() {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(b"first line\nsecond\n");
        let src = Arc::new(FileSource::from_bytes_for_test(bytes, Encoding::Utf8));
        let index = Arc::new(LineIndex::build_full(src.data(), &Progress::default()).unwrap());
        let mut d = Document::new(src, index, 10.0);
        d.viewport_mut().set_height(50.0);
        let rows = d.rows();
        assert_eq!(rows[0].text, "first line", "BOM 不该出现在正文里");
    }

    #[test]
    fn empty_file_renders_nothing() {
        let d = doc_from("", 10.0, 50.0);
        assert_eq!(d.display_rows(), 0);
        assert!(d.rows().is_empty());
    }

    #[test]
    fn last_page_does_not_overrun() {
        let mut d = sample();
        d.viewport_mut().scroll_to_bottom();
        let rows = d.rows();
        assert_eq!(rows.last().unwrap().file_line, 999);
        assert!(rows.len() <= 6);
    }

    #[test]
    fn long_line_is_truncated() {
        let mut s = "x".repeat(10_000);
        s.push('\n');
        let mut d = doc_from(&s, 10.0, 50.0);
        d.set_max_render_bytes(100);
        let rows = d.rows();
        assert!(rows[0].truncated);
        assert!(rows[0].text.chars().count() <= 101);
    }
}
