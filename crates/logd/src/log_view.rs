//! 日志视口：自建滚动 + 自绘滚动条 + 行渲染 + 后台索引/筛选。
//!
//! **为什么不用 `uniform_list` / `virtual_list`**：gpui 的 `Pixels` 是 `f32`。
//! 5 亿行 × 18px = 9e9 px，f32 尾数 24 位，超过约 1.67e7 px（≈93 万行）滚动偏移
//! 就开始丢精度、抖动、跳行。任何「以像素总高为基准」的虚拟列表在这个量级都不可用。
//!
//! 滚动位置由 [`logd_core::Viewport`] 维护成 `(anchor_line: u64, pixel_offset: f32)`，
//! 比例运算全走 f64，只在最后一步落到像素。滚动数学在 `logd-core` 里有单测。

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_kit::component::input::{Copy, Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::scroll::{AutoScroll, Scrollbar, ScrollbarHandle, ScrollbarMode};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::{GlobalState, Icon, IconName};
use logd_core::{
    cache, index::HEAD_BYTES, scan_all_with_query_and_counts_for_filters, scan_query_all,
    CompileOptions, Document, Encoding, FileSource, FilterScanResult, FilterSpec, LineIndex,
    MatcherSet, Progress, Query, RenderRow, ScanOutcome, ScrollTo,
};
use rayon::prelude::*;

use crate::i18n::{text, Key, Language};
use crate::theme;

#[derive(Clone)]
struct LogScrollHandle {
    area: Rc<Cell<Bounds<Pixels>>>,
    fraction: Rc<Cell<Point<f32>>>,
    content: Rc<Cell<Size<Pixels>>>,
    changed: Rc<Cell<bool>>,
}

impl LogScrollHandle {
    fn new(area: Rc<Cell<Bounds<Pixels>>>) -> Self {
        Self {
            area,
            fraction: Rc::new(Cell::new(point(0., 0.))),
            content: Rc::new(Cell::new(size(px(1.), px(1.)))),
            changed: Rc::new(Cell::new(false)),
        }
    }
}

impl ScrollbarHandle for LogScrollHandle {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.area.get()
    }
    fn offset(&self) -> Point<Pixels> {
        let content = self.content.get();
        let viewport = self.area.get().size;
        point(
            (content.width - viewport.width).max(px(0.)) * -self.fraction.get().x,
            (content.height - viewport.height).max(px(0.)) * -self.fraction.get().y,
        )
    }
    fn set_offset(&self, offset: Point<Pixels>) {
        let content = self.content.get();
        let viewport = self.area.get().size;
        let max_x = (content.width - viewport.width).max(px(0.));
        let max_y = (content.height - viewport.height).max(px(0.));
        self.fraction.set(point(
            if max_x > px(0.) {
                (-offset.x / max_x).clamp(0., 1.)
            } else {
                0.
            },
            if max_y > px(0.) {
                (-offset.y / max_y).clamp(0., 1.)
            } else {
                0.
            },
        ));
        self.changed.set(true);
    }
    fn content_size(&self) -> Size<Pixels> {
        self.content.get()
    }
}

const MIN_FONT_SIZE: f32 = 8.0;
const MAX_FONT_SIZE: f32 = 32.0;
const LINE_HEIGHT_PADDING: f32 = 5.0;
const SEARCH_RESULT_FLASH_DURATION: Duration = Duration::from_millis(1_200);
const AUTO_REFRESH_INTERVAL: Duration = Duration::from_secs(1);

/// 打开文件的**易错部分**：mmap + 编码探测 + 首屏索引。
///
/// 和构造视图分开，是因为 `cx.new()` 的闭包必须返回 `Self` 而不是 `Result<Self>`。
pub struct Loaded {
    pub(crate) source: Arc<FileSource>,
    index: Arc<LineIndex>,
    /// 索引是不是从磁盘缓存直接读出来的（省掉一整趟扫描）
    from_cache: bool,
}

#[derive(Clone)]
struct RefreshScanSnapshot {
    matcher: Arc<MatcherSet>,
    query: Arc<Query>,
    multi_file_filter_mask: Arc<Vec<bool>>,
    matches: Option<Arc<Vec<u64>>>,
    filter_counts: Option<Arc<Vec<u64>>>,
    selected_filter_lines: Option<Arc<Vec<u64>>>,
    search_matches: Option<Arc<Vec<u64>>>,
}

struct IncrementalRefreshResults {
    matches: Option<Arc<Vec<u64>>>,
    filter_counts: Arc<Vec<u64>>,
    selected_filter_lines: Option<Arc<Vec<u64>>>,
    search_matches: Option<Arc<Vec<u64>>>,
}

pub(crate) struct AddFilterFromSelection(pub(crate) String);
pub(crate) struct MarkAdded;

#[derive(Clone, Copy)]
struct FilterNavigation {
    filter_index: usize,
    file_line: u64,
    ordinal: Option<u64>,
}

pub struct LogView {
    doc: Document,
    focus: FocusHandle,
    /// 视口在窗口里的矩形。由 `canvas` 在 prepaint 阶段回填，render 读上一帧的值。
    area: Rc<Cell<Bounds<Pixels>>>,
    last_area: Bounds<Pixels>,
    /// 正在拖滚动条：记录抓取点在滑块内的偏移。
    drag_grab: Option<f32>,
    /// 正在拖动横向滚动条滑块。
    h_drag_grab: Option<f32>,
    indexing: Option<Arc<Progress>>,
    scanning: Option<Arc<Progress>>,
    filter_match_counts: Option<Arc<Vec<u64>>>,
    multi_file_filter_mask: Arc<Vec<bool>>,
    multi_file_filter_matches: Option<Arc<Vec<u64>>>,
    search_query: Arc<Query>,
    search_highlighter: Arc<MatcherSet>,
    search_matches: Option<Arc<Vec<u64>>>,
    search_scanning: Option<Arc<Progress>>,
    search_result_flash: Option<(u64, u64)>,
    search_result_flash_epoch: u64,
    search_result_flash_task: Option<Task<()>>,
    /// 每次发起筛选自增。回调里对不上就说明结果已经过期，直接丢弃。
    scan_gen: u64,
    search_scan_gen: u64,
    filter_navigation_gen: u64,
    last_filter_navigation: Option<FilterNavigation>,
    filter_ordinal_progress: Option<Arc<Progress>>,
    /// 过滤器变了但这个标签页还没重扫（非活动标签页先记账，切过去再扫）
    dirty: bool,
    /// 正则编译失败之类的提示
    error: Option<String>,
    from_cache: bool,
    selection: Option<LineSelection>,
    result_selection: ResultSelection,
    selecting: bool,
    text_selection: Option<TextSelection>,
    text_selecting: bool,
    selection_auto_scroll: AutoScroll,
    selection_h_auto_scroll: AutoScroll,
    selection_drag_position: Option<Point<Pixels>>,
    scrollbar_handle: LogScrollHandle,
    edits: BTreeMap<u64, String>,
    /// 修改是否已经写入编辑副本。保存后仍保留编辑内容用于显示。
    edits_saved: bool,
    /// 当前已绘制行中观测到的最长内容宽度，避免滚动后横向范围跳变。
    max_line_width: f32,
    editing_line: Option<u64>,
    /// 每个可见文件行对应一个输入状态。只保留视口附近的状态，避免把整个大文件
    /// 物化进输入控件，同时让 InputState 接管光标、选择、复制和编辑交互。
    line_inputs: BTreeMap<u64, Entity<InputState>>,
    active_input_line: Option<u64>,
    editing_changed: bool,
    font_size: f32,
    line_height: f32,
    /// File-line numbers explicitly saved by the user for the Mark dock.
    marked_lines: BTreeSet<u64>,
    language: Language,
}

#[derive(Clone, Copy)]
struct LineSelection {
    // File identities survive changes to the filtered/search presentation.
    anchor_line: u64,
    active_line: u64,
}

#[derive(Default)]
struct ResultSelection {
    first: Option<u64>,
    second: Option<u64>,
}

impl ResultSelection {
    fn contains(&self, line: u64) -> bool {
        self.first == Some(line) || self.second == Some(line)
    }

    fn pick(&mut self, line: u64, anchor: Option<u64>) {
        if self.first.is_none() {
            self.first = anchor.filter(|&anchor| anchor != line);
        }
        if self.second == Some(line) {
            self.second = None;
        } else if self.first == Some(line) {
            self.first = self.second.take();
        } else if self.first.is_none() || self.second.is_some() {
            self.first = Some(line);
            self.second = None;
        } else {
            self.second = Some(line);
        }
    }

    fn pair(&self) -> Option<(u64, u64)> {
        Some((self.first?, self.second?))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct TextPoint {
    file_line: u64,
    byte: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TextSelection {
    anchor: TextPoint,
    active: TextPoint,
}

impl LineSelection {
    fn range(self) -> std::ops::RangeInclusive<u64> {
        self.anchor_line.min(self.active_line)..=self.anchor_line.max(self.active_line)
    }
}

impl TextSelection {
    fn multi_line_range(self) -> Option<std::ops::RangeInclusive<u64>> {
        let (start, end) = self.ordered();
        (start.file_line != end.file_line).then_some(start.file_line..=end.file_line)
    }

    fn ordered(self) -> (TextPoint, TextPoint) {
        if self.anchor <= self.active {
            (self.anchor, self.active)
        } else {
            (self.active, self.anchor)
        }
    }

    fn is_empty(self) -> bool {
        self.anchor == self.active
    }

    fn range_for_row(self, file_line: u64, line_len: usize) -> Option<std::ops::Range<usize>> {
        let (start, end) = self.ordered();
        if !(start.file_line..=end.file_line).contains(&file_line) {
            return None;
        }
        if start.file_line == end.file_line {
            return Some(start.byte.min(line_len)..end.byte.min(line_len));
        }

        let range = if file_line == start.file_line {
            start.byte.min(line_len)..line_len
        } else if file_line == end.file_line {
            0..end.byte.min(line_len)
        } else {
            0..line_len
        };
        Some(range)
    }
}

impl LogView {
    /// 打开文件但先不建视图。失败在这一步暴露。
    pub fn load(path: &Path) -> Result<Loaded> {
        let source = Arc::new(FileSource::open(path)?);
        // M5：命中索引缓存就整趟扫描都省了，50GB 二次打开 <1s
        if !source.is_transcoded() {
            if let Ok(Some(cached)) = cache::load(path) {
                return Ok(Loaded {
                    source,
                    index: Arc::new(cached),
                    from_cache: true,
                });
            }
        }
        // 阶段 A：只索引头部，先把首屏顶出来
        let index = Arc::new(LineIndex::build_head(source.data(), HEAD_BYTES));
        Ok(Loaded {
            source,
            index,
            from_cache: false,
        })
    }

    pub fn new(
        loaded: Loaded,
        language: Language,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let complete = loaded.index.complete;
        let search_query = Arc::new(Query::always_true());
        let search_highlighter = Arc::new(MatcherSet::empty());
        let area = Rc::new(Cell::new(Bounds::default()));
        let mut view = Self {
            doc: Document::new(loaded.source, loaded.index, theme::LINE_HEIGHT),
            focus: cx.focus_handle(),
            area: area.clone(),
            last_area: Bounds::default(),
            drag_grab: None,
            h_drag_grab: None,
            indexing: None,
            scanning: None,
            filter_match_counts: None,
            multi_file_filter_mask: Arc::new(Vec::new()),
            multi_file_filter_matches: None,
            search_query,
            search_highlighter,
            search_matches: None,
            search_scanning: None,
            search_result_flash: None,
            search_result_flash_epoch: 0,
            search_result_flash_task: None,
            scan_gen: 0,
            search_scan_gen: 0,
            filter_navigation_gen: 0,
            last_filter_navigation: None,
            filter_ordinal_progress: None,
            dirty: false,
            error: None,
            from_cache: loaded.from_cache,
            selection: None,
            result_selection: ResultSelection::default(),
            selecting: false,
            text_selection: None,
            text_selecting: false,
            selection_auto_scroll: AutoScroll::default(),
            selection_h_auto_scroll: AutoScroll::default(),
            selection_drag_position: None,
            scrollbar_handle: LogScrollHandle::new(area.clone()),
            edits: BTreeMap::new(),
            edits_saved: true,
            max_line_width: 0.0,
            editing_line: None,
            line_inputs: BTreeMap::new(),
            active_input_line: None,
            editing_changed: false,
            font_size: theme::FONT_SIZE,
            line_height: theme::LINE_HEIGHT,
            marked_lines: BTreeSet::new(),
            language,
        };
        window.focus(&view.focus, cx);
        // 阶段 B：文件没索引完就丢到后台跑全量
        if !complete {
            view.start_full_index(cx);
        }
        view.start_auto_refresh(cx);
        view
    }

    // ---- 只读状态，给状态栏用 ----

    pub fn doc(&self) -> &Document {
        &self.doc
    }

    pub fn indexing_progress(&self) -> Option<f32> {
        self.indexing.as_ref().map(|p| p.fraction())
    }

    pub fn scanning_progress(&self) -> Option<f32> {
        self.scanning.as_ref().map(|p| p.fraction())
    }

    pub fn filter_match_counts(&self) -> Option<Arc<Vec<u64>>> {
        self.filter_match_counts.clone()
    }

    pub fn has_multi_file_filter_results(&self) -> bool {
        self.multi_file_filter_mask
            .iter()
            .zip(self.doc.matcher().filters())
            .any(|(selected, filter)| *selected && !filter.excluding)
    }

    pub fn multi_file_filter_matches(&self) -> Option<Arc<Vec<u64>>> {
        self.multi_file_filter_matches.clone()
    }

    pub fn search_scanning_progress(&self) -> Option<f32> {
        self.search_scanning.as_ref().map(|p| p.fraction())
    }

    pub fn search_matches(&self) -> Option<Arc<Vec<u64>>> {
        self.search_matches.clone()
    }

    /// Rebuild only the main view's presentation set. Configured filters and
    /// title-bar search retain separate scans and separate result ownership.
    fn refresh_display_matches(&mut self) {
        let filter_active = !self.doc.matcher().is_noop();
        let search_active = !self.search_query.is_empty();
        let filter_matches = self.doc.matched_lines();
        let display_matches = match (filter_active, search_active) {
            (false, false) => None,
            (true, false) => filter_matches,
            (false, true) => Some(
                self.search_matches
                    .clone()
                    .unwrap_or_else(|| Arc::new(Vec::new())),
            ),
            (true, true) => match (filter_matches, &self.search_matches) {
                (Some(filtered), Some(searched)) => Some(Arc::new(union_sorted(
                    filtered.as_slice(),
                    searched.as_slice(),
                ))),
                (Some(filtered), None) => Some(filtered),
                (None, Some(searched)) => Some(searched.clone()),
                (None, None) => Some(Arc::new(Vec::new())),
            },
        };
        self.doc.set_display_matches(display_matches);
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn from_cache(&self) -> bool {
        self.from_cache
    }

    /// Return the marked file lines in stable file order. File lines, rather
    /// than filtered view rows, keep marks valid while filters change.
    pub fn marked_lines(&self) -> impl ExactSizeIterator<Item = u64> + '_ {
        self.marked_lines.iter().copied()
    }

    pub fn is_marked(&self, file_line: u64) -> bool {
        self.marked_lines.contains(&file_line)
    }

    pub fn marked_row(&self, file_line: u64, matcher: &MatcherSet) -> Option<RenderRow> {
        self.doc
            .row_at_file_line(file_line, matcher, Some(&self.search_highlighter))
    }

    pub fn set_language(&mut self, language: Language, cx: &mut Context<Self>) {
        if self.language != language {
            self.language = language;
            cx.notify();
        }
    }

    pub fn unmark_lines<I>(&mut self, lines: I, cx: &mut Context<Self>)
    where
        I: IntoIterator<Item = u64>,
    {
        let mut changed = false;
        for file_line in lines {
            changed |= self.marked_lines.remove(&file_line);
        }
        if changed {
            cx.notify();
        }
    }

    fn toggle_mark(&mut self, file_line: u64, cx: &mut Context<Self>) {
        if self.marked_lines.insert(file_line) {
            cx.emit(MarkAdded);
        } else {
            self.marked_lines.remove(&file_line);
        }
        cx.notify();
    }

    // ---- 后台索引 ----

    fn start_full_index(&mut self, cx: &mut Context<Self>) {
        let source = self.doc.source().clone();
        let progress = Arc::new(Progress::new(source.len()));
        self.indexing = Some(progress.clone());

        let for_task = progress.clone();
        cx.spawn(async move |this, cx| {
            let path = source.path().to_path_buf();
            let built = cx
                .background_executor()
                .spawn(async move {
                    let idx = LineIndex::build_full(source.data(), &for_task);
                    // 顺手落盘，下次打开就不用再扫了。写失败不影响功能。
                    if !source.is_transcoded() {
                        if let Some(i) = idx.as_ref() {
                            let _ = cache::store(&path, i);
                        }
                    }
                    idx
                })
                .await;
            this.update(cx, |this, cx| {
                if let Some(index) = built {
                    this.doc.set_index(Arc::new(index));
                    // 之前基于部分索引扫出来的命中集不完整，重扫
                    if !this.doc.matcher().is_noop() {
                        this.start_scan(cx);
                    }
                    if !this.search_query.is_empty() {
                        this.start_search_scan(cx);
                    }
                }
                this.indexing = None;
                cx.notify();
            })
            .ok();
        })
        .detach();

        self.poll_while_busy(cx);
    }

    /// 后台任务跑着的时候 30Hz 刷一次，进度和行数才会动。
    fn poll_while_busy(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(33))
                .await;
            let busy = this
                .update(cx, |this, cx| {
                    cx.notify();
                    this.indexing.is_some()
                        || this.scanning.is_some()
                        || this.search_scanning.is_some()
                })
                .unwrap_or(false);
            if !busy {
                break;
            }
        })
        .detach();
    }

    /// Watch an append-only log without retaining another file handle. Each
    /// refresh opens a new shared mapping and swaps it in only after its index
    /// is ready, so rendering never observes mismatched data and offsets.
    fn start_auto_refresh(&self, cx: &mut Context<Self>) {
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| loop {
            executor.timer(AUTO_REFRESH_INTERVAL).await;

            let snapshot = match this.update(cx, |this, _| {
                (this.indexing.is_none()
                    && this.scanning.is_none()
                    && this.search_scanning.is_none())
                .then(|| {
                    (
                        this.doc.source().clone(),
                        this.doc.index().clone(),
                        RefreshScanSnapshot {
                            matcher: this.doc.matcher().clone(),
                            query: this.search_query.clone(),
                            multi_file_filter_mask: this.multi_file_filter_mask.clone(),
                            matches: this.doc.matched_lines(),
                            filter_counts: this.filter_match_counts.clone(),
                            selected_filter_lines: this.multi_file_filter_matches.clone(),
                            search_matches: this.search_matches.clone(),
                        },
                    )
                })
            }) {
                Ok(snapshot) => snapshot,
                Err(_) => break,
            };
            let Some((old_source, old_index, scan_snapshot)) = snapshot else {
                continue;
            };

            let path = old_source.path().to_path_buf();
            let metadata_path = path.clone();
            let disk_len = executor
                .spawn(async move { std::fs::metadata(metadata_path).map(|meta| meta.len()) })
                .await;
            let Ok(disk_len) = disk_len else {
                // Rotation can briefly leave the original path absent.
                continue;
            };
            if disk_len == old_source.disk_len() {
                continue;
            }

            let progress = Arc::new(Progress::default());
            let accepted = this
                .update(cx, |this, cx| {
                    if this.indexing.is_some() || !Arc::ptr_eq(this.doc.source(), &old_source) {
                        return false;
                    }
                    this.indexing = Some(progress.clone());
                    this.poll_while_busy(cx);
                    cx.notify();
                    true
                })
                .unwrap_or(false);
            if !accepted {
                continue;
            }

            let old_source_for_build = old_source.clone();
            let old_index_for_build = old_index.clone();
            let scan_snapshot_for_build = scan_snapshot.clone();
            let build_progress = progress.clone();
            let refreshed = executor
                .spawn(async move {
                    let source = Arc::new(FileSource::open(path)?);
                    let append_only = source.disk_len() > old_source_for_build.disk_len()
                        && source.preserves_prefix(&old_source_for_build);
                    let refresh_line = if old_source_for_build.is_empty()
                        || old_source_for_build.data().last() == Some(&b'\n')
                    {
                        old_index_for_build.total_lines
                    } else {
                        old_index_for_build
                            .chunks
                            .last()
                            .map(|chunk| chunk.start_line)
                            .unwrap_or(0)
                    };
                    let index = if append_only {
                        LineIndex::extend(&old_index_for_build, source.data(), &build_progress)
                    } else {
                        LineIndex::build_full(source.data(), &build_progress)
                    };
                    Ok::<_, anyhow::Error>(index.map(|index| {
                        let index = Arc::new(index);
                        let results = append_only.then(|| {
                            incremental_refresh_results(
                                &old_source_for_build,
                                &old_index_for_build,
                                &source,
                                &index,
                                refresh_line,
                                &scan_snapshot_for_build,
                            )
                        });
                        (
                            source,
                            index,
                            results.flatten(),
                            append_only.then_some(refresh_line),
                        )
                    }))
                })
                .await;

            if this
                .update(cx, |this, cx| {
                    if !Arc::ptr_eq(this.doc.source(), &old_source) {
                        return;
                    }
                    this.indexing = None;
                    if let Ok(Some((source, index, results, unchanged_before))) = refreshed {
                        let filters_unchanged =
                            Arc::ptr_eq(this.doc.matcher(), &scan_snapshot.matcher)
                                && Arc::ptr_eq(
                                    &this.multi_file_filter_mask,
                                    &scan_snapshot.multi_file_filter_mask,
                                );
                        let search_unchanged =
                            Arc::ptr_eq(&this.search_query, &scan_snapshot.query);
                        this.invalidate_filter_navigation_task();
                        // An append doesn't change the ordinal before the rebuilt tail.
                        this.last_filter_navigation = this.last_filter_navigation.filter(|nav| {
                            unchanged_before.is_some_and(|line| nav.file_line < line)
                        });
                        if unchanged_before.is_none() {
                            this.result_selection = ResultSelection::default();
                        }
                        this.doc.replace_source_and_index(
                            source,
                            index,
                            unchanged_before.is_some(),
                        );
                        this.from_cache = false;
                        let filter_results_ready = filters_unchanged && results.is_some();
                        let search_results_ready = search_unchanged
                            && (this.search_query.is_empty()
                                || results
                                    .as_ref()
                                    .is_some_and(|results| results.search_matches.is_some()));

                        if filter_results_ready {
                            this.apply_incremental_filter_results(
                                results.as_ref().expect("filter result was checked"),
                            );
                        } else {
                            this.start_scan(cx);
                        }
                        if search_results_ready {
                            if this.search_query.is_empty() {
                                this.search_matches = None;
                            } else {
                                this.apply_incremental_search_results(
                                    results.as_ref().expect("search result was checked"),
                                );
                            }
                        } else {
                            this.start_search_scan(cx);
                        }
                    }
                    cx.notify();
                })
                .is_err()
            {
                break;
            }
        })
        .detach();
    }

    fn apply_incremental_filter_results(&mut self, results: &IncrementalRefreshResults) {
        self.scan_gen = self.scan_gen.wrapping_add(1);
        self.doc.set_matches(results.matches.clone());
        self.filter_match_counts = Some(results.filter_counts.clone());
        self.multi_file_filter_matches = results.selected_filter_lines.clone();
        self.refresh_display_matches();
    }

    fn apply_incremental_search_results(&mut self, results: &IncrementalRefreshResults) {
        self.search_scan_gen = self.search_scan_gen.wrapping_add(1);
        self.search_matches = results.search_matches.clone();
        self.refresh_display_matches();
    }

    // ---- 筛选 ----

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// 换一套过滤器。非活动标签页可以先 [`mark_dirty`]，切过去时再调这个。
    pub fn apply_filters(&mut self, filters: Vec<FilterSpec>, cx: &mut Context<Self>) {
        self.dirty = false;
        let matcher = match MatcherSet::new(filters, self.doc.encoding()) {
            Ok(matcher) => Arc::new(matcher),
            Err(e) => {
                self.error = Some(format!("{e:#}"));
                cx.notify();
                return;
            }
        };
        self.error = None;
        // Visible spans come from the current matcher each frame. In-flight scan
        // and navigation jobs only return full-pattern hits, so their results
        // are still valid for a paint-target-only edit and contain no old spans.
        if self.doc.update_regex_highlights(matcher.clone()) {
            cx.notify();
            return;
        }
        self.invalidate_filter_navigation_task();
        self.last_filter_navigation = None;
        self.filter_match_counts = None;
        self.multi_file_filter_mask = Arc::new(
            matcher
                .filters()
                .iter()
                .map(|filter| {
                    filter.is_active() && filter.scope == logd_core::FilterScope::AllFiles
                })
                .collect(),
        );
        self.multi_file_filter_matches = None;
        self.selecting = false;
        self.text_selecting = false;
        self.doc.set_matcher(matcher);
        // Keep completed search hits visible while the independent
        // configured-filter scan catches up.
        self.refresh_display_matches();
        self.start_scan(cx);
    }

    pub fn set_show_only_filtered(&mut self, on: bool, cx: &mut Context<Self>) {
        if self.doc.show_only_filtered() != on {
            self.result_selection = ResultSelection::default();
        }
        self.selecting = false;
        self.text_selecting = false;
        self.doc.set_show_only_filtered(on);
        cx.notify();
    }

    pub fn set_show_only_filtered_at_pointer(
        &mut self,
        on: bool,
        pointer_y: f32,
        cx: &mut Context<Self>,
    ) {
        if self.doc.pinned_file_line().is_some() || !self.doc.show_only_filtered() || on {
            self.set_show_only_filtered(on, cx);
            return;
        }

        // The mouse may be over the menu/toolbar rather than a log row. In
        // that case keep the clicked line instead of clamping to a view edge.
        let pointer_in_view = pointer_y >= f32::from(self.last_area.origin.y)
            && pointer_y < f32::from(self.last_area.bottom());
        let pointer_line = self
            .row_at_y(pointer_y)
            .filter(|_| pointer_in_view)
            .and_then(|row| self.doc.row_to_file_line(row))
            .or_else(|| {
                self.active_input_line
                    .filter(|file_line| self.line_inputs.contains_key(file_line))
            })
            .or_else(|| self.selection.map(|selection| selection.active_line));

        if let Some(file_line) = pointer_line {
            self.doc.pin_file_line(file_line);
        }
        self.set_show_only_filtered(on, cx);
    }

    pub fn set_encoding(
        &mut self,
        enc: Encoding,
        filters: Vec<FilterSpec>,
        search_query: String,
        search_keywords: Vec<String>,
        fuzzy_search_enabled: bool,
        cx: &mut Context<Self>,
    ) {
        self.clear_text_selection(cx);
        self.doc.set_encoding(enc);
        // 关键字要按新编码重新编码成字节串，matcher 必须重建
        self.apply_filters(filters, cx);
        self.apply_search(search_query, search_keywords, fuzzy_search_enabled, cx);
    }

    pub fn apply_search(
        &mut self,
        query_source: String,
        search_keywords: Vec<String>,
        fuzzy_search_enabled: bool,
        cx: &mut Context<Self>,
    ) {
        // Use the first structured log timestamp as the date context for
        // time-of-day queries. This keeps searches on logs with an explicit
        // year aligned with the same file's timestamps.
        let base_date = self
            .doc
            .source()
            .data()
            .split(|byte| *byte == b'\n')
            .take(64)
            .find_map(|line| {
                let line = line.strip_suffix(&[b'\r']).unwrap_or(line);
                let line = line.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(line);
                logd_core::logline::parse(line)
            })
            .and_then(|line| line.ts);
        let query = Query::parse(
            &query_source,
            CompileOptions {
                base_date,
                encoding: Some(self.doc.encoding()),
                fuzzy_text: fuzzy_search_enabled,
                ..Default::default()
            },
        );
        match query {
            Ok(query) => {
                let search_highlights = search_keywords
                    .into_iter()
                    .map(|text| FilterSpec {
                        text,
                        mode: logd_core::HighlightMode::Field,
                        ..Default::default()
                    })
                    .collect();
                match MatcherSet::new(search_highlights, self.doc.encoding()) {
                    Ok(highlighter) => self.search_highlighter = Arc::new(highlighter),
                    Err(error) => {
                        self.error = Some(format!("{error:#}"));
                        cx.notify();
                        return;
                    }
                }
                self.search_query = Arc::new(query);
                self.start_search_scan(cx);
            }
            Err(error) => {
                self.error = Some(format!("{error:#}"));
                cx.notify();
            }
        }
    }

    fn start_scan(&mut self, cx: &mut Context<Self>) {
        // 上一轮还在跑就叫停，它的结果会被 scan_gen 挡掉
        if let Some(p) = self.scanning.take() {
            p.cancel();
        }
        self.filter_match_counts = None;
        self.multi_file_filter_matches = None;
        // Invalidate callbacks from the previous filter scan even when the
        // new matcher is a no-op and no replacement scan is needed.
        self.scan_gen = self.scan_gen.wrapping_add(1);
        if self.doc.matcher().is_noop() {
            self.filter_match_counts = Some(Arc::new(vec![0; self.doc.matcher().filters().len()]));
            self.doc.set_matches(None);
            self.refresh_display_matches();
            cx.notify();
            return;
        }

        let gen = self.scan_gen;
        let source = self.doc.source().clone();
        let index = self.doc.index().clone();
        let matcher = self.doc.matcher().clone();
        let multi_file_filter_mask = self.multi_file_filter_mask.clone();
        let query = Query::always_true();
        let progress = Arc::new(Progress::new(index.indexed_bytes.max(1)));
        self.scanning = Some(progress.clone());

        cx.spawn(async move |this, cx| {
            let out = cx
                .background_executor()
                .spawn(async move {
                    scan_all_with_query_and_counts_for_filters(
                        source.data(),
                        &index,
                        &matcher,
                        &query,
                        multi_file_filter_mask.as_slice(),
                        &progress,
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                // 结果过期了（用户又改了过滤器）就丢掉
                if this.scan_gen != gen {
                    return;
                }
                match out {
                    Some(FilterScanResult {
                        outcome,
                        filter_counts,
                        selected_filter_lines,
                    }) => {
                        this.filter_match_counts = Some(Arc::new(filter_counts));
                        this.multi_file_filter_matches = this
                            .has_multi_file_filter_results()
                            .then(|| Arc::new(selected_filter_lines));
                        match outcome {
                            ScanOutcome::Matched(lines) => {
                                this.doc.set_matches(Some(Arc::new(lines)))
                            }
                            ScanOutcome::AllVisible => this.doc.set_matches(None),
                        }
                        this.refresh_display_matches();
                    }
                    None => {} // 被取消
                }
                this.scanning = None;
                cx.notify();
            })
            .ok();
        })
        .detach();

        self.poll_while_busy(cx);
    }

    fn start_search_scan(&mut self, cx: &mut Context<Self>) {
        if let Some(progress) = self.search_scanning.take() {
            progress.cancel();
        }
        self.search_matches = None;
        self.refresh_display_matches();
        self.search_scan_gen += 1;
        let generation = self.search_scan_gen;
        if self.search_query.is_empty() {
            cx.notify();
            return;
        }

        let source = self.doc.source().clone();
        let index = self.doc.index().clone();
        let query = self.search_query.clone();
        let progress = Arc::new(Progress::new(index.indexed_bytes.max(1)));
        self.search_scanning = Some(progress.clone());

        cx.spawn(async move |this, cx| {
            let out = cx
                .background_executor()
                .spawn(async move { scan_query_all(source.data(), &index, &query, &progress) })
                .await;
            this.update(cx, |this, cx| {
                if this.search_scan_gen != generation {
                    return;
                }
                match out {
                    Some(ScanOutcome::Matched(lines)) => {
                        this.search_matches = Some(Arc::new(lines));
                    }
                    Some(ScanOutcome::AllVisible) => this.search_matches = None,
                    None => {}
                }
                this.refresh_display_matches();
                this.search_scanning = None;
                cx.notify();
            })
            .ok();
        })
        .detach();

        self.poll_while_busy(cx);
    }

    pub fn goto_file_line(&mut self, file_line: u64, cx: &mut Context<Self>) {
        self.clear_text_selection(cx);
        self.selection = None;
        self.selecting = false;
        self.doc.pin_file_line(file_line);
        self.doc.goto_file_line(file_line, ScrollTo::Center);
        self.doc.pin_file_line(file_line);
        cx.notify();
    }

    pub fn reveal_search_result(&mut self, file_line: u64, cx: &mut Context<Self>) {
        self.goto_file_line(file_line, cx);
        self.search_result_flash_epoch = self.search_result_flash_epoch.wrapping_add(1);
        let epoch = self.search_result_flash_epoch;
        self.search_result_flash = Some((file_line, epoch));
        self.search_result_flash_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(SEARCH_RESULT_FLASH_DURATION)
                .await;
            this.update(cx, |this, cx| {
                if this.search_result_flash == Some((file_line, epoch)) {
                    this.search_result_flash = None;
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    fn current_filter_navigation(&self) -> Option<FilterNavigation> {
        self.last_filter_navigation
            .filter(|nav| self.doc.pinned_file_line() == Some(nav.file_line))
    }

    pub(crate) fn filter_match_position(&self) -> Option<(usize, Option<u64>)> {
        self.current_filter_navigation()
            .map(|nav| (nav.filter_index, nav.ordinal))
    }

    pub(crate) fn cancel_filter_ordinal(&mut self) {
        if let Some(progress) = self.filter_ordinal_progress.take() {
            progress.cancel();
        }
    }

    fn invalidate_filter_navigation_task(&mut self) {
        self.filter_navigation_gen = self.filter_navigation_gen.wrapping_add(1);
        self.cancel_filter_ordinal();
    }

    pub(crate) fn prepare_filter_match_position(&mut self, cx: &mut Context<Self>) {
        let Some(nav) = self.current_filter_navigation() else {
            self.cancel_filter_ordinal();
            return;
        };
        if nav.ordinal.is_some() || self.filter_ordinal_progress.is_some() {
            return;
        }
        let Some(&total) = self
            .filter_match_counts
            .as_deref()
            .and_then(|counts| counts.get(nav.filter_index))
        else {
            return;
        };
        let Some(filter) = self.doc.matcher().filters().get(nav.filter_index).cloned() else {
            return;
        };
        let source = self.doc.source().clone();
        let index = self.doc.index().clone();
        let encoding = self.doc.encoding();
        let progress = Arc::new(Progress::default());
        self.filter_ordinal_progress = Some(progress.clone());
        let worker_progress = progress.clone();
        cx.spawn(async move |this, cx| {
            let ordinal = cx
                .background_executor()
                .spawn(async move {
                    let matcher = MatcherSet::new(vec![filter], encoding).ok()?;
                    filter_match_ordinal(
                        source.data(),
                        &index,
                        &matcher,
                        nav.file_line,
                        total,
                        &worker_progress,
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                if this
                    .filter_ordinal_progress
                    .as_ref()
                    .is_some_and(|active| Arc::ptr_eq(active, &progress))
                {
                    this.filter_ordinal_progress = None;
                    this.last_filter_navigation = ordinal.map(|ordinal| FilterNavigation {
                        ordinal: Some(ordinal),
                        ..nav
                    });
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Find the previous/next line hit by one configured filter without
    /// materialising a per-filter line index for every filter. The scan runs
    /// off the UI thread and starts from the centre of the current viewport.
    pub fn jump_filter_match(
        &mut self,
        filter_index: usize,
        forward: bool,
        cx: &mut Context<Self>,
    ) {
        if !self
            .doc
            .matcher()
            .filters()
            .get(filter_index)
            .is_some_and(FilterSpec::is_active)
        {
            return;
        }
        let viewport = self.doc.viewport();
        let first_visible = self.doc.row_to_file_line(viewport.anchor_line());
        let last_visible = self.doc.row_to_file_line(viewport.last_visible_line());
        let remembered = self.current_filter_navigation().filter(|nav| {
            nav.filter_index == filter_index
                && first_visible.is_some_and(|first| nav.file_line >= first)
                && last_visible.is_some_and(|last| nav.file_line <= last)
        });
        let reference_row = viewport.anchor_line()
            + viewport
                .last_visible_line()
                .saturating_sub(viewport.anchor_line())
                / 2;
        let Some(reference_line) = remembered
            .map(|nav| nav.file_line)
            .or_else(|| self.doc.row_to_file_line(reference_row))
        else {
            return;
        };
        let source = self.doc.source().clone();
        let index = self.doc.index().clone();
        let matcher = self.doc.matcher().clone();
        self.filter_navigation_gen = self.filter_navigation_gen.wrapping_add(1);
        let generation = self.filter_navigation_gen;

        cx.spawn(async move |this, cx| {
            let found = cx
                .background_executor()
                .spawn(async move {
                    find_filter_match(
                        source.data(),
                        &index,
                        &matcher,
                        filter_index,
                        reference_line,
                        forward,
                        remembered.is_none(),
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                if this.filter_navigation_gen == generation {
                    if let Some(file_line) = found {
                        // Adjacent navigation can update a known ordinal without another scan.
                        let ordinal = remembered.and_then(|previous| {
                            this.last_filter_navigation
                                .filter(|nav| {
                                    nav.file_line == previous.file_line
                                        && nav.filter_index == filter_index
                                })
                                .and_then(|nav| nav.ordinal)
                                .and_then(|ordinal| {
                                    if forward {
                                        ordinal.checked_add(1)
                                    } else {
                                        ordinal.checked_sub(1)
                                    }
                                })
                        });
                        this.cancel_filter_ordinal();
                        this.last_filter_navigation = Some(FilterNavigation {
                            filter_index,
                            file_line,
                            ordinal,
                        });
                        this.reveal_search_result(file_line, cx);
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    // ---- 输入 ----

    pub fn selected_text(&self, cx: &App) -> Option<String> {
        if let Some(selection) = self
            .text_selection
            .filter(|selection| !selection.is_empty())
        {
            let (start, end) = selection.ordered();
            let mut output = String::new();
            let start_row = self.doc.file_line_to_row(start.file_line);
            let end_row = self.doc.file_line_to_row(end.file_line);
            let mut first = true;
            for view_row in start_row..=end_row {
                let Some(file_line) = self.doc.row_to_file_line(view_row) else {
                    continue;
                };
                let text = self
                    .edits
                    .get(&file_line)
                    .cloned()
                    .or_else(|| self.doc.line_text(file_line))
                    .unwrap_or_default();
                let Some(range) = selection.range_for_row(file_line, text.len()) else {
                    continue;
                };
                if !first {
                    output.push('\n');
                }
                first = false;
                output.push_str(&text[range]);
            }
            return (!output.is_empty()).then_some(output);
        }

        if let Some(input) = self
            .active_input_line
            .and_then(|file_line| self.line_inputs.get(&file_line))
        {
            let input = input.read(cx);
            let range = input.selected_range();
            if !range.is_empty() {
                return Some(input.selected_value().to_string());
            }
        }

        let Some(selection) = self.selection else {
            return None;
        };
        let mut output = String::new();
        let range = selection.range();
        let start_row = self.doc.file_line_to_row(*range.start());
        let end_row = self.doc.file_line_to_row(*range.end());
        for row in start_row..=end_row {
            let Some(file_line) = self.doc.row_to_file_line(row) else {
                continue;
            };
            if !range.contains(&file_line) {
                continue;
            }
            if !output.is_empty() {
                output.push('\n');
            }
            if let Some(edited) = self.edits.get(&file_line) {
                output.push_str(edited);
            } else if let Some(text) = self.doc.line_text(file_line) {
                output.push_str(&text);
            }
        }
        (!output.is_empty()).then_some(output)
    }

    pub fn copy_selection(&self, cx: &mut App) {
        if let Some(output) = self.selected_text(cx) {
            cx.write_to_clipboard(output.into());
        }
    }

    fn clear_text_selection(&mut self, cx: &mut Context<Self>) {
        self.text_selection = None;
        self.text_selecting = false;
        let inputs = self.line_inputs.values().cloned().collect::<Vec<_>>();
        for input in inputs {
            let state = input.read(cx);
            let range = state.selected_range();
            let cursor = state.cursor();
            if !range.is_empty() {
                input.update(cx, |state, cx| state.set_selected_range(cursor..cursor, cx));
            }
        }
    }

    fn discard_text_selection(&mut self) -> bool {
        let had_selection = self.text_selection.take().is_some();
        self.text_selecting = false;
        had_selection
    }

    fn apply_text_selection(&self, cx: &mut Context<Self>) {
        let Some(selection) = self.text_selection else {
            return;
        };
        let inputs = self
            .line_inputs
            .iter()
            .map(|(&file_line, input)| (file_line, input.clone()))
            .collect::<Vec<_>>();
        for (file_line, input) in inputs {
            let state = input.read(cx);
            let current = state.selected_range();
            let cursor = state.cursor();
            let desired = selection
                .range_for_row(file_line, state.value().len())
                .unwrap_or(cursor..cursor);
            if current != desired {
                input.update(cx, |state, cx| state.set_selected_range(desired, cx));
            }
        }
    }

    fn text_byte_at_x(
        &self,
        text: &str,
        x: Pixels,
        gutter_w: f32,
        font_size: f32,
        window: &mut Window,
    ) -> usize {
        if text.is_empty() {
            return 0;
        }
        let run = TextRun {
            len: text.len(),
            font: font(theme::MONO),
            ..Default::default()
        };
        let local_x = f32::from(x) - f32::from(self.last_area.origin.x) - gutter_w - 8.0
            + self.doc.viewport().h_scroll();
        window
            .text_system()
            .shape_line(text.into(), px(font_size), &[run], None)
            .closest_index_for_x(px(local_x.max(0.0)))
    }

    fn begin_text_selection(
        &mut self,
        view_row: u64,
        position: Point<Pixels>,
        gutter_w: f32,
        font_size: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file_line) = self.doc.row_to_file_line(view_row) else {
            return;
        };
        let Some(input) = self.line_inputs.get(&file_line).cloned() else {
            return;
        };
        let active_byte = {
            let state = input.read(cx);
            self.text_byte_at_x(&state.value(), position.x, gutter_w, font_size, window)
        };
        let anchor_byte = active_byte;

        self.doc.pin_file_line(file_line);
        self.selection = None;
        self.selecting = false;
        self.active_input_line = Some(file_line);
        self.text_selection = Some(TextSelection {
            anchor: TextPoint {
                file_line,
                byte: anchor_byte,
            },
            active: TextPoint {
                file_line,
                byte: active_byte,
            },
        });
        self.text_selecting = true;
        input.update(cx, |state, cx| {
            state.set_selected_range(active_byte..active_byte, cx)
        });
        window.focus(&self.focus, cx);
        self.apply_text_selection(cx);
        cx.notify();
    }

    fn extend_text_selection(
        &mut self,
        position: Point<Pixels>,
        gutter_w: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(view_row) = self.row_at_y(f32::from(position.y)) else {
            return;
        };
        let Some(file_line) = self.doc.row_to_file_line(view_row) else {
            return;
        };
        let Some(input) = self.line_inputs.get(&file_line) else {
            return;
        };
        let text = input.read(cx).value();
        let byte = if text.is_empty() {
            0
        } else {
            self.text_byte_at_x(&text, position.x, gutter_w, self.font_size, window)
        };
        let Some(selection) = &mut self.text_selection else {
            return;
        };
        let active = TextPoint { file_line, byte };
        if selection.active == active {
            return;
        }
        selection.active = active;
        self.apply_text_selection(cx);
        cx.notify();
    }

    fn update_selection_auto_scroll(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        self.selection_drag_position = Some(position);
        let delta = AutoScroll::compute_delta(position.y, self.last_area);
        self.selection_auto_scroll
            .set(delta, cx, |delta, this, cx| {
                this.doc.viewport_mut().scroll_by_pixels(f32::from(delta));
                if this.selecting {
                    if let Some(position) = this.selection_drag_position {
                        this.extend_selection_to_y(f32::from(position.y), cx);
                    }
                } else if this.text_selecting {
                    if let Some(position) = this.selection_drag_position {
                        if let Some(file_line) = this
                            .row_at_y(f32::from(position.y))
                            .and_then(|row| this.doc.row_to_file_line(row))
                        {
                            let Some(selection) = this.text_selection.as_mut() else {
                                return;
                            };
                            selection.active.file_line = file_line;
                            this.apply_text_selection(cx);
                        }
                    }
                }
                cx.notify();
            });
        let bounds = self.last_area;
        let edge = 16.0;
        let x = f32::from(position.x);
        let left = f32::from(bounds.origin.x) + edge;
        let right = f32::from(bounds.right()) - edge;
        let h_delta = if x < left {
            Some(px(-((left - x).clamp(12.0, 64.0))))
        } else if x > right {
            Some(px((x - right).clamp(12.0, 64.0)))
        } else {
            None
        };
        self.selection_h_auto_scroll
            .set(h_delta, cx, |delta, this, cx| {
                this.doc.viewport_mut().scroll_h_by(f32::from(delta));
                if let Some(selection) = this.text_selection.as_mut() {
                    let file_line = selection.active.file_line;
                    if file_line < this.doc.total_file_lines() {
                        let text = this
                            .edits
                            .get(&file_line)
                            .cloned()
                            .or_else(|| this.doc.line_text(file_line))
                            .unwrap_or_default();
                        let steps = (f32::from(delta).abs() / (this.font_size * 0.62).max(1.0))
                            .ceil() as usize;
                        if delta > px(0.) {
                            for _ in 0..steps {
                                selection.active.byte =
                                    next_char_boundary(&text, selection.active.byte);
                            }
                        } else {
                            for _ in 0..steps {
                                selection.active.byte =
                                    prev_char_boundary(&text, selection.active.byte);
                            }
                        }
                        this.apply_text_selection(cx);
                    }
                }
                cx.notify();
            });
    }

    pub fn edit_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self
            .selection
            .map(|selection| self.doc.file_line_to_row(selection.active_line))
            .unwrap_or_else(|| self.doc.viewport().anchor_line());
        self.focus_row_input(row, window, cx);
    }

    fn focus_row_input(&mut self, row: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file_line) = self.doc.row_to_file_line(row) else {
            return;
        };
        let Some(input) = self.line_inputs.get(&file_line).cloned() else {
            return;
        };
        self.clear_text_selection(cx);
        if let Some(previous) = self.editing_line.filter(|previous| *previous != file_line) {
            self.commit_line_input(previous, cx);
        }
        self.editing_line = Some(file_line);
        self.active_input_line = Some(file_line);
        self.doc.pin_file_line(file_line);
        self.editing_changed = false;
        self.selection = None;
        let focus = input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    fn commit_line_input(&mut self, file_line: u64, cx: &mut Context<Self>) {
        let Some(input) = self.line_inputs.get(&file_line) else {
            return;
        };
        let value = input.read(cx).value().to_string();
        let original = self.doc.line_text(file_line).unwrap_or_default();
        let previous = self.edits.get(&file_line).cloned();
        if value == original {
            self.edits.remove(&file_line);
        } else {
            self.edits.insert(file_line, value);
        }
        if previous != self.edits.get(&file_line).cloned() {
            self.edits_saved = false;
        }
        self.editing_changed = false;
    }

    fn sync_line_inputs(
        &mut self,
        rows: &[RenderRow],
        h_scroll: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let visible = rows
            .iter()
            .map(|row| row.file_line)
            .collect::<BTreeSet<_>>();
        if let Some(file_line) = self.editing_line.filter(|line| !visible.contains(line)) {
            self.commit_line_input(file_line, cx);
            self.editing_line = None;
            self.active_input_line = None;
            window.focus(&self.focus, cx);
        }
        self.line_inputs
            .retain(|file_line, _| visible.contains(file_line));

        for row in rows {
            let file_line = row.file_line;
            let expected = self
                .edits
                .get(&file_line)
                .cloned()
                .unwrap_or_else(|| row.text.clone());
            if !self.line_inputs.contains_key(&file_line) {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .default_value(expected.clone())
                        .context_menu(true)
                });
                cx.subscribe_in(
                    &input,
                    window,
                    move |this, _, event: &InputEvent, window, cx| match event {
                        InputEvent::Focus => {
                            if let Some(previous) =
                                this.editing_line.filter(|previous| *previous != file_line)
                            {
                                this.commit_line_input(previous, cx);
                                this.editing_line = None;
                            }
                            this.active_input_line = Some(file_line);
                            this.doc.pin_file_line(file_line);
                            this.selection = None;
                            cx.notify();
                        }
                        InputEvent::Change if this.editing_line == Some(file_line) => {
                            this.editing_changed = true;
                            this.discard_text_selection();
                            cx.notify();
                        }
                        InputEvent::PressEnter { .. } => this.commit_edit(window, cx),
                        InputEvent::Blur if this.editing_line == Some(file_line) => {
                            this.commit_line_input(file_line, cx);
                            this.editing_line = None;
                            cx.notify();
                        }
                        _ => {}
                    },
                )
                .detach();
                self.line_inputs.insert(file_line, input);
            } else if self.editing_line != Some(file_line) {
                let input = &self.line_inputs[&file_line];
                if input.read(cx).value().as_ref() != expected {
                    input.update(cx, |state, cx| state.set_value(expected, window, cx));
                }
            }
        }

        let offset = point(px(-h_scroll), px(0.));
        for input in self.line_inputs.values() {
            if input.read(cx).scroll_offset() != offset {
                input.update(cx, |state, cx| state.set_scroll_offset(offset, cx));
            }
        }
        self.apply_text_selection(cx);
    }

    pub fn save_edited_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing_line.is_some() {
            self.commit_edit(window, cx);
        }
        if self.edits.is_empty() {
            return;
        }
        let source = self.doc.source().clone();
        let index = self.doc.index().clone();
        let encoding = self.doc.encoding();
        let edits = self.edits.clone();
        let saved_edits = edits.clone();
        let directory = source.path().parent().unwrap_or_else(|| Path::new("."));
        let name = source
            .path()
            .file_name()
            .map(|name| format!("{}.edited", name.to_string_lossy()))
            .unwrap_or_else(|| "log.edited".to_string());
        let target = cx.prompt_for_new_path(directory, Some(&name));
        let executor = cx.background_executor().clone();

        cx.spawn_in(window, async move |this, window| {
            let Some(target) = target.await.ok().and_then(Result::ok).flatten() else {
                return;
            };
            if target == source.path() {
                _ = window.update(|_, cx| {
                    _ = this.update(cx, |this, cx| {
                        this.error = Some("edited copy must use a new path".to_string());
                        cx.notify();
                    });
                });
                return;
            }
            let result = executor
                .spawn(async move { write_edited_copy(target, source, index, encoding, edits) })
                .await;
            _ = window.update(|_, cx| {
                _ = this.update(cx, |this, cx| {
                    this.error = result.err().map(|error| format!("{error:#}"));
                    if this.error.is_none() && this.edits == saved_edits {
                        this.edits_saved = true;
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Whether the current file has a complete, stable result that can be
    /// exported without racing an index/filter scan.
    pub fn can_export(&self) -> bool {
        self.doc.index_complete()
            && self.indexing.is_none()
            && self.scanning.is_none()
            && self.search_scanning.is_none()
    }

    pub fn export_filtered(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing_line.is_some() {
            self.commit_edit(window, cx);
        }
        if !self.can_export() {
            return;
        }
        let source = self.doc.source().clone();
        let index = self.doc.index().clone();
        let encoding = self.doc.encoding();
        let lines = self.doc.matched_lines();
        let edits = self.edits.clone();
        let directory = source.path().parent().unwrap_or_else(|| Path::new("."));
        let name = source
            .path()
            .file_name()
            .map(|name| format!("{}.filtered", name.to_string_lossy()))
            .unwrap_or_else(|| "log.filtered".to_string());
        let target = cx.prompt_for_new_path(directory, Some(&name));
        let executor = cx.background_executor().clone();

        cx.spawn_in(window, async move |this, window| {
            let Some(target) = target.await.ok().and_then(Result::ok).flatten() else {
                return;
            };
            if target == source.path() {
                _ = window.update(|_, cx| {
                    _ = this.update(cx, |this, cx| {
                        this.error = Some("export must use a new path".to_string());
                        cx.notify();
                    });
                });
                return;
            }
            let result = executor
                .spawn(async move {
                    write_filtered_export(target, source, index, encoding, lines, edits)
                })
                .await;
            _ = window.update(|_, cx| {
                _ = this.update(cx, |this, cx| {
                    this.error = result.err().map(|error| format!("{error:#}"));
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn commit_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file_line) = self.editing_line.take() else {
            return;
        };
        self.commit_line_input(file_line, cx);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn cancel_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(file_line) = self.editing_line.take() {
            let value = self
                .edits
                .get(&file_line)
                .cloned()
                .or_else(|| self.doc.line_text(file_line))
                .unwrap_or_default();
            if let Some(input) = self.line_inputs.get(&file_line) {
                input.update(cx, |state, cx| state.set_value(value, window, cx));
            }
            self.editing_changed = false;
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    fn select_row(&mut self, row: u64, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file_line) = self.doc.row_to_file_line(row) else {
            return;
        };
        self.doc.pin_file_line(file_line);
        self.clear_text_selection(cx);
        self.active_input_line = None;
        self.selection = match (extend, self.selection) {
            (true, Some(selection)) => Some(LineSelection {
                active_line: file_line,
                ..selection
            }),
            _ => Some(LineSelection {
                anchor_line: file_line,
                active_line: file_line,
            }),
        };
        self.selecting = true;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn row_at_y(&self, y: f32) -> Option<u64> {
        let area = self.last_area;
        if area.size.height <= px(0.) {
            return None;
        }
        // Clamp to the viewport edge. This is important during a drag: once
        // the pointer leaves the view, the endpoint should remain on the first
        // or last visible row while auto-scroll advances the viewport.
        let local = (y - f32::from(area.origin.y)).clamp(0.0, f32::from(area.size.height).max(1.0));
        self.doc.viewport().row_at_offset(local)
    }

    fn extend_selection_to_y(&mut self, y: f32, cx: &mut Context<Self>) {
        let Some(row) = self.row_at_y(y) else {
            return;
        };
        let Some(file_line) = self.doc.row_to_file_line(row) else {
            return;
        };
        if let Some(selection) = &mut self.selection {
            if selection.active_line != file_line {
                selection.active_line = file_line;
                cx.notify();
            }
        }
    }

    fn fold_action(&self, file_line: u64) -> Option<FoldMenuAction> {
        if self.editing_line.is_some() {
            return None;
        }
        let selection = self.selection.map(LineSelection::range).or_else(|| {
            self.text_selection
                .and_then(TextSelection::multi_line_range)
        });
        if let Some(range) = selection {
            let (start, last) = (*range.start(), *range.end());
            if range.contains(&file_line) && self.doc.can_fold_range(start, last) {
                return Some(FoldMenuAction::Fold(start, last));
            }
        }
        self.doc
            .fold_header_for_line(file_line)
            .map(|(header, collapsed)| FoldMenuAction::Toggle(header, collapsed))
    }

    fn text_menu_commands(&self, cx: &App) -> (bool, Option<String>) {
        let spans_rows = self
            .text_selection
            .and_then(TextSelection::multi_line_range)
            .is_some()
            || self
                .selection
                .is_some_and(|selection| selection.anchor_line != selection.active_line);
        if spans_rows {
            // Don't decode a potentially huge selection just to build the menu.
            return (true, None);
        }
        let selection = self.selected_text(cx);
        (
            selection.is_some(),
            selection
                .as_deref()
                .and_then(filter_keyword)
                .map(str::to_owned),
        )
    }

    fn on_scroll(&mut self, ev: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let lh = self.line_height;
        let (mut dx, mut dy) = match ev.delta {
            ScrollDelta::Pixels(p) => (f32::from(p.x), f32::from(p.y)),
            ScrollDelta::Lines(l) => (l.x * lh, l.y * lh * theme::WHEEL_LINES),
        };
        if crate::platform::primary_modifier(&ev.modifiers) {
            let step = if dy > 0.0 {
                1.0
            } else if dy < 0.0 {
                -1.0
            } else {
                0.0
            };
            if step != 0.0 {
                self.set_font_size(self.font_size + step, cx);
            }
            return;
        }
        // Windows already translates Shift+wheel into an X delta. Keep this
        // fallback for platforms that leave it as a vertical wheel event.
        if ev.modifiers.shift && dx == 0.0 {
            dx = dy;
            dy = 0.0;
        }
        // gpui 的 dy 是「内容跟随手指」的方向，视口位移要取反
        let vp = self.doc.viewport_mut();
        vp.scroll_by_pixels(-dy);
        if dx != 0.0 {
            vp.scroll_h_by(-dx);
        }
        cx.notify();
    }

    fn set_font_size(&mut self, size: f32, cx: &mut Context<Self>) {
        let size = size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        if (size - self.font_size).abs() < f32::EPSILON {
            return;
        }
        self.font_size = size;
        self.line_height = size + LINE_HEIGHT_PADDING;
        self.doc.viewport_mut().set_line_height(self.line_height);
        self.max_line_width = 0.0;
        cx.notify();
    }

    fn on_key(&mut self, ev: &KeyDownEvent, _window: &mut Window, cx: &mut Context<Self>) {
        let ks = &ev.keystroke;
        let primary = crate::platform::primary_modifier(&ks.modifiers);
        let input_focused = self
            .active_input_line
            .and_then(|file_line| self.line_inputs.get(&file_line))
            .is_some_and(|input| input.read(cx).focus_handle(cx).is_focused(_window));
        if input_focused {
            if primary && ks.modifiers.shift && ks.key == "f" {
                // Let the app-level "selection to filter" shortcut inspect
                // the selection before ordinary input handling clears it.
                return;
            }
            if primary
                && ks.key == "c"
                && self
                    .text_selection
                    .is_some_and(|selection| !selection.is_empty())
            {
                // The focused per-row input copies only its own fragment. This
                // handler runs while the event bubbles and replaces it with the
                // complete cross-row selection.
                self.copy_selection(cx);
                return;
            }
            if ks.key == "escape" {
                self.cancel_edit(_window, cx);
                return;
            }
            if self.discard_text_selection() {
                cx.notify();
            }
            return;
        }
        if primary && ks.key == "c" {
            self.copy_selection(cx);
            return;
        }
        if ks.key == "enter" {
            self.edit_selected(_window, cx);
            return;
        }
        if ks.key == "escape" {
            self.result_selection = ResultSelection::default();
            self.cancel_edit(_window, cx);
            cx.notify();
            return;
        }
        let vp = self.doc.viewport_mut();
        match ks.key.as_str() {
            "up" => vp.scroll_by_lines(-1),
            "down" => vp.scroll_by_lines(1),
            "pageup" => vp.page(-1),
            "pagedown" => vp.page(1),
            "home" if primary => vp.scroll_to_top(),
            "end" if primary => vp.scroll_to_bottom(),
            "home" => vp.scroll_h_by(-f32::MAX),
            "end" => vp.scroll_h_by(f32::MAX),
            "left" => vp.scroll_h_by(-40.0),
            "right" => vp.scroll_h_by(40.0),
            _ => return,
        }
        cx.notify();
    }

    // ---- 滚动条 ----

    fn track(&self) -> (f32, f32) {
        let a = self.last_area;
        let height = (f32::from(a.size.height)
            - if self.doc.viewport().max_h_scroll() > 0.0 {
                theme::SCROLLBAR_W
            } else {
                0.0
            })
        .max(0.0);
        (f32::from(a.origin.y), height)
    }

    fn on_drag_move(&mut self, y: f32, cx: &mut Context<Self>) {
        let Some(grab) = self.drag_grab else { return };
        let (top, len) = self.track();
        self.doc
            .viewport_mut()
            .set_thumb_offset(y - top - grab, len, theme::MIN_THUMB);
        cx.notify();
    }

    fn h_track(&self, gutter_w: f32, vertical: bool) -> (f32, f32) {
        let a = self.last_area;
        let left = f32::from(a.origin.x) + gutter_w;
        let width =
            (f32::from(a.size.width) - gutter_w - if vertical { theme::SCROLLBAR_W } else { 0.0 })
                .max(0.0);
        (left, width)
    }

    fn on_hdrag_move(&mut self, x: f32, gutter_w: f32, vertical: bool, cx: &mut Context<Self>) {
        let Some(grab) = self.h_drag_grab else { return };
        let (left, track) = self.h_track(gutter_w, vertical);
        self.doc
            .viewport_mut()
            .set_h_thumb_offset(x - left - grab, track, track, theme::MIN_THUMB);
        cx.notify();
    }

    // ---- 渲染 ----

    fn render_row(
        &self,
        row: &RenderRow,
        view_row: u64,
        gutter_w: f32,
        h_scroll: f32,
        palette: theme::Palette,
        has_filter_descriptions: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let filters = self.doc.matcher().filters();
        let style = LogRowStyle::new(row, filters);
        let row_font_size = style.font_size();
        let result_selected = self.result_selection.contains(row.file_line)
            && self.doc.is_display_result(row.file_line);
        let selected = result_selected
            || self
                .selection
                .is_some_and(|selection| selection.range().contains(&row.file_line))
            || self.doc.pinned_file_line() == Some(row.file_line);
        let fold_header = self.doc.fold_header_at(row.file_line);
        let fold_range = if fold_header == Some(true) {
            self.doc.collapsed_fold_range_at(row.file_line)
        } else {
            None
        };
        let (context_top, context_bottom) =
            self.doc.expanded_context_edges(view_row, row.file_line);
        let marked = self.marked_lines.contains(&row.file_line);
        let file_line = row.file_line;
        let language = self.language;
        let edited = self.edits.get(&row.file_line);
        let is_editing = self.editing_line == Some(row.file_line);
        let input = self
            .line_inputs
            .get(&row.file_line)
            .expect("visible rows have synchronized InputState instances");
        let text_selection_bounds = self
            .text_selection
            .filter(|selection| !selection.is_empty())
            .and_then(|selection| {
                let text = input.read(cx).value();
                let range = selection.range_for_row(row.file_line, text.len())?;
                let run = TextRun {
                    len: text.len(),
                    font: font(theme::MONO),
                    ..Default::default()
                };
                let shaped = window.text_system().shape_line(
                    text,
                    px(row_font_size.unwrap_or(self.font_size)),
                    &[run],
                    None,
                );
                let start_x = f32::from(shaped.x_for_index(range.start));
                let end_x = f32::from(shaped.x_for_index(range.end));
                Some((8.0 + start_x - h_scroll, (end_x - start_x).max(1.0)))
            });
        let caret_x = self
            .text_selection
            .filter(|selection| selection.is_empty() && selection.active.file_line == row.file_line)
            .map(|selection| {
                let text = input.read(cx).value();
                let run = TextRun {
                    len: text.len(),
                    font: font(theme::MONO),
                    ..Default::default()
                };
                let shaped = window.text_system().shape_line(
                    text,
                    px(row_font_size.unwrap_or(self.font_size)),
                    &[run],
                    None,
                );
                8.0 + f32::from(shaped.x_for_index(selection.active.byte.min(shaped.len())))
                    - h_scroll
            });

        let mut content = style.apply_text(div().flex_none().ml(px(-h_scroll)));

        let show_description = has_filter_descriptions && !is_editing;
        let plain_text = edited
            .or_else(|| (row.spans.is_empty() && row.search_spans.is_empty()).then_some(&row.text));
        let styled = if let Some(plain_text) = plain_text {
            if show_description {
                Some(StyledText::new(plain_text.clone()))
            } else {
                content = content.child(plain_text.clone());
                None
            }
        } else {
            Some(style.styled_text(palette.search_foreground))
        };
        if let Some(styled) = styled {
            content = if show_description {
                let view = cx.weak_entity();
                content.child(
                    InteractiveText::new(("log-filter-description", file_line as usize), styled)
                        .tooltip(move |_, window, cx| {
                            // A tooltip uses the current document, not a match result
                            // cached when this virtual row was painted.
                            let view = view.upgrade()?;
                            let view = view.read(cx);
                            if view.text_selecting || view.selecting || view.editing_line.is_some()
                            {
                                return None;
                            }
                            let descriptions = view.doc.filter_descriptions_at(file_line);
                            if descriptions.is_empty() {
                                return None;
                            }
                            let descriptions: Vec<SharedString> =
                                descriptions.into_iter().map(SharedString::from).collect();
                            Some(
                                Tooltip::element(move |_, _| {
                                    div()
                                        .flex()
                                        .flex_col()
                                        .children(descriptions.iter().cloned())
                                })
                                .max_w(px(420.))
                                .build(window, cx),
                            )
                        }),
                )
            } else {
                content.child(styled)
            };
        }

        let mut input = Input::new(input)
            .xsmall()
            .appearance(false)
            .bordered(false)
            .focus_bordered(false)
            .readonly(!is_editing)
            .px_0()
            .text_size(px(row_font_size.unwrap_or(self.font_size)))
            .line_height(px(
                row_font_size.map_or(self.line_height, |size| size + LINE_HEIGHT_PADDING)
            ));
        input.style().size.height = Some(relative(1.).into());
        let input = if is_editing {
            input
        } else {
            // The normal rendering underneath retains field-level highlight
            // spans. This transparent InputState layer supplies native caret,
            // selection and clipboard behavior without painting duplicate text.
            input.text_color(transparent_black())
        };
        let line_content = div()
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .pl_2()
            .overflow_hidden()
            .cursor_text()
            .when_some(text_selection_bounds, |el, (left, width)| {
                el.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(left))
                        .w(px(width))
                        .bg(palette.selection),
                )
            })
            .when_some(caret_x, |el, left| {
                el.child(
                    div()
                        .absolute()
                        .top(px(2.))
                        .bottom(px(2.))
                        .left(px(left))
                        .w(px(2.))
                        .bg(palette.caret),
                )
            })
            .when(!is_editing, |el| {
                el.child(
                    div()
                        .absolute()
                        .top_0()
                        .right_0()
                        .bottom_0()
                        .left(px(8.))
                        .flex()
                        .items_center()
                        .whitespace_nowrap()
                        .child(content),
                )
            })
            // InputState is only mounted while editing. Keeping a transparent
            // read-only Input over every row steals pointer hit-testing from the
            // viewport (its caret snaps to the line end and it consumes wheel
            // events), which makes drag selection feel offset and prevents
            // scrolling. Read-only rows use the LogView selection model below.
            .when(is_editing, |el| el.child(input));
        let line_content = if let Some((_, epoch)) = self
            .search_result_flash
            .filter(|(file_line, _)| *file_line == row.file_line)
        {
            let flash = palette.search_foreground;
            line_content
                .with_animation(
                    ElementId::NamedInteger("search-result-flash".into(), epoch),
                    Animation::new(SEARCH_RESULT_FLASH_DURATION),
                    move |line, phase| {
                        let fade = if phase < 0.2 {
                            1.0
                        } else {
                            1.0 - (phase - 0.2) / 0.8
                        };
                        line.bg(flash.opacity(0.45 * fade.clamp(0.0, 1.0)))
                    },
                )
                .into_any_element()
        } else {
            line_content.into_any_element()
        };

        div()
            .id(("log-row", view_row as usize))
            .relative()
            .flex()
            .flex_row()
            .h(px(self.doc.viewport().row_height(view_row)))
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .when_some(style.background(), |el, color| el.bg(color))
            .when(fold_range.is_some(), |el| {
                el.bg(palette.fold_indicator.opacity(0.16))
            })
            // Show selected rows across the gutter and body, even when a
            // filter supplies a background. Keep the log text styling intact.
            .when(selected, |el| el.bg(palette.selection))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    if (event.modifiers.control
                        || crate::platform::primary_modifier(&event.modifiers))
                        && this.editing_line.is_none()
                        && this.doc.is_display_result(file_line)
                    {
                        if this
                            .result_selection
                            .first
                            .is_some_and(|line| !this.doc.is_display_result(line))
                        {
                            this.result_selection = ResultSelection::default();
                        }
                        let anchor = this.doc.pinned_file_line().filter(|&line| {
                            this.doc.is_display_result(line)
                                && this.doc.row_to_file_line(this.doc.file_line_to_row(line))
                                    == Some(line)
                        });
                        this.clear_text_selection(cx);
                        this.doc.clear_pin();
                        this.active_input_line = None;
                        this.selection = None;
                        this.result_selection.pick(file_line, anchor);
                        window.focus(&this.focus, cx);
                        cx.notify();
                        return;
                    }
                    this.result_selection = ResultSelection::default();
                    let in_content = f32::from(event.position.x)
                        >= f32::from(this.last_area.origin.x) + gutter_w;
                    if in_content {
                        this.begin_text_selection(
                            view_row,
                            event.position,
                            gutter_w,
                            row_font_size.unwrap_or(this.font_size),
                            window,
                            cx,
                        );
                        return;
                    }
                    if this.editing_line.is_some() {
                        this.commit_edit(window, cx);
                    }
                    GlobalState::init(cx);
                    GlobalState::suppress_text_selection(cx);
                    this.select_row(view_row, event.modifiers.shift, window, cx);
                }),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .w(px(gutter_w))
                    .pr_1()
                    .gap_1()
                    .items_center()
                    .justify_end()
                    .bg(if fold_range.is_some() {
                        transparent_black()
                    } else if selected {
                        palette.selection
                    } else {
                        palette.gutter
                    })
                    .text_color(if fold_range.is_some() {
                        palette.fold_indicator
                    } else if result_selected {
                        palette.context_boundary
                    } else {
                        palette.muted
                    })
                    .child(
                        div()
                            .id(("log-mark", file_line as usize))
                            .flex()
                            .items_center()
                            .justify_center()
                            .flex_none()
                            .w(px(14.))
                            .h_full()
                            .when(marked, |marker| {
                                marker.child(
                                    Icon::new(IconName::ArrowRight)
                                        .xsmall()
                                        .text_color(palette.tab_active_indicator),
                                )
                            })
                            .when(!marked, |marker| {
                                marker.child(
                                    div()
                                        .w(px(10.))
                                        .h(px(10.))
                                        .rounded_full()
                                        .border_1()
                                        .border_color(palette.muted),
                                )
                            })
                            .tooltip(move |window, cx| {
                                gpui_kit::component::tooltip::Tooltip::new(text(
                                    Key::ToggleMark,
                                    language,
                                ))
                                .build(window, cx)
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _, cx| {
                                    // The dot is an independent command, not a row-selection click.
                                    cx.stop_propagation();
                                    this.toggle_mark(file_line, cx);
                                }),
                            ),
                    )
                    .when_some(fold_header, |gutter, collapsed| {
                        gutter.child(
                            div()
                                .id(("log-fold-header", file_line as usize))
                                .flex_none()
                                .w(px(12.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .text_color(if fold_range.is_some() {
                                    palette.fold_indicator
                                } else {
                                    palette.tab_active_indicator
                                })
                                .child(
                                    Icon::new(if collapsed {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronUp
                                    })
                                    .xsmall(),
                                )
                                .tooltip(move |window, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(text(
                                        if collapsed {
                                            Key::UnfoldLogRows
                                        } else {
                                            Key::RefoldLogRows
                                        },
                                        language,
                                    ))
                                    .build(window, cx)
                                })
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        if this.doc.toggle_fold_at(file_line) {
                                            cx.notify();
                                        }
                                    }),
                                ),
                        )
                    })
                    .child(
                        div()
                            .flex_none()
                            .text_right()
                            .when_some(fold_range, |labels, (start, end)| {
                                labels
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .line_height(px(self.font_size + 1.0))
                                    .font_weight(FontWeight::BOLD)
                                    .child(format!("{}", start + 1))
                                    .child(div().w(px(1.)).h(px(6.)).bg(palette.fold_indicator))
                                    .child(format!("{}", end + 1))
                            })
                            .when(fold_range.is_none(), |labels| {
                                labels.child(format!("{}", row.file_line + 1))
                            }),
                    ),
            )
            .child(line_content)
            .when(context_top, |el| {
                el.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(2.))
                        .bg(palette.context_boundary),
                )
            })
            .when(context_bottom, |el| {
                el.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .h(px(2.))
                        .bg(palette.context_boundary),
                )
            })
            .into_any_element()
    }

    /// 行号槽宽度按总行数的位数算，别让它随滚动跳来跳去。
    fn gutter_width(&self) -> f32 {
        let digits = (self.doc.total_file_lines().max(1) as f64).log10().floor() as usize + 1;
        (digits.max(4) as f32) * (self.font_size * 0.62) + 38.0
    }
}

fn write_edited_copy(
    target: PathBuf,
    source: Arc<FileSource>,
    index: Arc<LineIndex>,
    encoding: Encoding,
    edits: BTreeMap<u64, String>,
) -> anyhow::Result<()> {
    let mut output = std::io::BufWriter::new(std::fs::File::create(&target)?);
    let data = source.data();
    let mut cursor = 0usize;
    let mut spans = Vec::with_capacity(1);
    for (file_line, text) in edits {
        index.line_spans(data, file_line, 1, &mut spans);
        let Some(&(start, end)) = spans.first() else {
            continue;
        };
        let mut start = start as usize;
        if start == 0 {
            start = source.bom_len().min(end as usize);
        }
        output.write_all(&data[cursor..start])?;
        output.write_all(&logd_core::matcher::encode_pattern(&text, encoding))?;
        cursor = end as usize;
    }
    output.write_all(&data[cursor..])?;
    output.flush()?;
    Ok(())
}

fn write_filtered_export(
    target: PathBuf,
    source: Arc<FileSource>,
    index: Arc<LineIndex>,
    encoding: Encoding,
    lines: Option<Arc<Vec<u64>>>,
    edits: BTreeMap<u64, String>,
) -> anyhow::Result<()> {
    let mut output = std::io::BufWriter::new(std::fs::File::create(&target)?);
    let data = source.data();
    if source.bom_len() > 0 {
        output.write_all(&data[..source.bom_len().min(data.len())])?;
    }
    let mut spans = Vec::with_capacity(1);
    if let Some(lines) = lines {
        for &file_line in lines.iter() {
            write_filtered_line(
                &mut output,
                data,
                &source,
                &index,
                encoding,
                file_line,
                &edits,
                &mut spans,
            )?;
        }
    } else {
        for file_line in 0..index.total_lines {
            write_filtered_line(
                &mut output,
                data,
                &source,
                &index,
                encoding,
                file_line,
                &edits,
                &mut spans,
            )?;
        }
    }
    output.flush()?;
    Ok(())
}

fn write_filtered_line(
    output: &mut std::io::BufWriter<std::fs::File>,
    data: &[u8],
    source: &FileSource,
    index: &LineIndex,
    encoding: Encoding,
    file_line: u64,
    edits: &BTreeMap<u64, String>,
    spans: &mut Vec<(u64, u64)>,
) -> anyhow::Result<()> {
    index.line_spans(data, file_line, 1, spans);
    let Some(&(raw_start, raw_end)) = spans.first() else {
        return Ok(());
    };
    let raw_start = raw_start as usize;
    let raw_end = raw_end as usize;
    if let Some(edited) = edits.get(&file_line) {
        output.write_all(&logd_core::matcher::encode_pattern(edited, encoding))?;
    } else {
        let content_start = if file_line == 0 {
            source.bom_len().min(raw_end)
        } else {
            raw_start
        };
        output.write_all(&data[content_start..raw_end])?;
    }
    if let Some(next_start) = index.line_start(data, file_line + 1) {
        output.write_all(&data[raw_end..next_start as usize])?;
    }
    Ok(())
}

impl Focusable for LogView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// Shared by the viewport and marked-line previews so both paint the same
/// decoded text and resolve overlapping search and filter highlights alike.
pub(crate) struct LogRowStyle<'a> {
    row: &'a RenderRow,
    filters: &'a [FilterSpec],
}

impl<'a> LogRowStyle<'a> {
    pub(crate) fn new(row: &'a RenderRow, filters: &'a [FilterSpec]) -> Self {
        Self { row, filters }
    }

    fn line_spec(&self) -> Option<&FilterSpec> {
        self.row
            .line_filter
            .and_then(|index| self.filters.get(index))
    }

    pub(crate) fn background(&self) -> Option<Rgba> {
        self.line_spec()?.back.map(theme::c)
    }

    fn font_size(&self) -> Option<f32> {
        self.line_spec()
            .and_then(|filter| filter.font_size)
            .or_else(|| {
                self.row
                    .spans
                    .iter()
                    .find_map(|span| self.filters.get(span.filter)?.font_size)
            })
            .map(f32::from)
    }

    pub(crate) fn apply_text(&self, content: Div) -> Div {
        let line_spec = self.line_spec();
        content
            .when_some(line_spec.and_then(|f| f.fore), |el, c| {
                el.text_color(theme::c(c))
            })
            .when(line_spec.is_some_and(|f| f.bold), |el| {
                el.font_weight(FontWeight::BOLD)
            })
            .when(line_spec.is_some_and(|f| f.italic), |el| el.italic())
            .when_some(self.font_size(), |el, size| el.text_size(px(size)))
    }

    pub(crate) fn styled_text(&self, search_foreground: Hsla) -> StyledText {
        StyledText::new(self.row.text.clone()).with_highlights(self.highlights(search_foreground))
    }

    fn highlights(&self, search_foreground: Hsla) -> Vec<(std::ops::Range<usize>, HighlightStyle)> {
        let Self { row, filters } = self;
        let mut runs = Vec::new();
        for span in &row.spans {
            let Some(filter) = filters.get(span.filter) else {
                continue;
            };
            let style = HighlightStyle {
                color: filter
                    .fore
                    .map(|color| Hsla::from(theme::c(color)))
                    .or_else(|| {
                        (filter.regex
                            && !filter.regex_highlight.is_full_match()
                            && filter.back.is_none()
                            && !filter.bold
                            && !filter.italic)
                            .then_some(search_foreground)
                    }),
                background_color: filter.back.map(|color| Hsla::from(theme::c(color))),
                font_weight: filter.bold.then_some(FontWeight::BOLD),
                font_style: filter.italic.then_some(FontStyle::Italic),
                ..Default::default()
            };
            let mut start = span.start;
            for search in &row.search_spans {
                if search.end <= start {
                    continue;
                }
                if search.start >= span.end {
                    break;
                }
                if start < search.start {
                    runs.push((start..search.start.min(span.end), style.clone()));
                }
                start = start.max(search.end);
                if start >= span.end {
                    break;
                }
            }
            if start < span.end {
                runs.push((start..span.end, style));
            }
        }
        runs.extend(row.search_spans.iter().map(|span| {
            (
                span.start..span.end,
                HighlightStyle {
                    color: Some(search_foreground),
                    ..Default::default()
                },
            )
        }));
        runs.sort_unstable_by_key(|(range, _)| range.start);
        runs
    }
}

#[cfg(test)]
mod row_style_tests {
    use super::{theme, Hsla, LogRowStyle, RenderRow};
    use logd_core::{FilterSpec, RegexHighlight, Span};

    #[test]
    fn clearing_search_restores_overlapping_capture_style() {
        let color = |rgb| Hsla::from(theme::c(rgb));
        let search = color(0x5599dd);
        let capture = color(0x996633);
        let filters = [FilterSpec {
            fore: Some(0x996633),
            regex: true,
            regex_highlight: RegexHighlight::CaptureIndex(1),
            ..Default::default()
        }];
        let mut row = RenderRow {
            file_line: 0,
            text: "中文 520".into(),
            truncated: false,
            line_filter: None,
            spans: vec![Span {
                start: 7,
                end: 10,
                filter: 0,
            }],
            search_spans: vec![Span {
                start: 8,
                end: 9,
                filter: 0,
            }],
        };
        let ranges_and_colors = |row: &RenderRow| {
            LogRowStyle::new(row, &filters)
                .highlights(search)
                .into_iter()
                .map(|(range, style)| (row.text[range].to_string(), style.color))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ranges_and_colors(&row),
            [
                ("5".into(), Some(capture)),
                ("2".into(), Some(search)),
                ("0".into(), Some(capture)),
            ]
        );
        row.search_spans.clear();
        assert_eq!(ranges_and_colors(&row), [("520".into(), Some(capture))]);
        row.spans.clear();
        assert!(ranges_and_colors(&row).is_empty());
    }
}

impl Render for LogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::palette(cx);
        // 上一帧 canvas 量到的尺寸；首帧是 0，canvas 回填后会触发再画一次
        let area = self.area.get();
        if area != self.last_area {
            self.last_area = area;
            self.doc
                .viewport_mut()
                .set_height(f32::from(area.size.height));
        }
        if self.scrollbar_handle.changed.replace(false) {
            let requested = self.scrollbar_handle.fraction.get();
            self.doc.viewport_mut().set_scroll_fraction(requested.y);
            self.doc.viewport_mut().set_h_scroll_fraction(requested.x);
        }

        let gutter_w = self.gutter_width();
        let configured_line_height = self
            .doc
            .matcher()
            .filters()
            .iter()
            .filter(|filter| filter.is_active())
            .filter_map(|filter| filter.font_size)
            .map(f32::from)
            .fold(self.font_size + LINE_HEIGHT_PADDING, |height, size| {
                height.max(size + LINE_HEIGHT_PADDING)
            });
        if (configured_line_height - self.line_height).abs() > f32::EPSILON {
            self.line_height = configured_line_height;
            self.doc
                .viewport_mut()
                .set_line_height(configured_line_height);
        }
        let initial_anchor = self.doc.viewport().anchor_line();
        let mut rows = self
            .doc
            .rows_with_search_highlighter(Some(&self.search_highlighter));
        let editing_line = self.editing_line;
        let editing_text = editing_line
            .and_then(|file_line| self.line_inputs.get(&file_line))
            .map(|input| input.read(cx).value().to_string());
        let estimated_width = rows
            .iter()
            .map(|row| {
                let text = if editing_line == Some(row.file_line) {
                    editing_text.as_deref().unwrap_or(&row.text)
                } else {
                    self.edits
                        .get(&row.file_line)
                        .map(String::as_str)
                        .unwrap_or(&row.text)
                };
                let font_size = LogRowStyle::new(row, self.doc.matcher().filters())
                    .font_size()
                    .unwrap_or(self.font_size);
                text.chars()
                    .map(|ch| if ch.is_ascii() { 0.62 } else { 1.0 })
                    .sum::<f32>()
                    * font_size
            })
            .fold(0.0, f32::max);
        // Rendered text has the same left padding as `line_content` below.
        self.max_line_width = self.max_line_width.max(estimated_width + 8.0);
        let full_height = f32::from(area.size.height);
        self.doc.viewport_mut().set_height(full_height);
        let vertical_thumb_len = self.doc.viewport().thumb(full_height, theme::MIN_THUMB).1;
        let show_vertical = self.doc.display_rows() > 0 && vertical_thumb_len < full_height;
        let content_viewport_width = (f32::from(area.size.width)
            - gutter_w
            - if show_vertical {
                theme::SCROLLBAR_W
            } else {
                0.0
            })
        .max(0.0);
        self.doc
            .viewport_mut()
            .set_max_h_scroll((self.max_line_width - content_viewport_width).max(0.0));
        let show_horizontal =
            self.doc.viewport().h_scroll() > 0.0 || self.doc.viewport().max_h_scroll() > 0.0;
        let viewport_height = (full_height
            - if show_horizontal {
                theme::SCROLLBAR_W
            } else {
                0.0
            })
        .max(0.0);
        self.doc.viewport_mut().set_height(viewport_height);
        let (_thumb_off, _thumb_len) = self.doc.viewport().thumb(viewport_height, theme::MIN_THUMB);
        let (_h_track_left, h_track_len) = self.h_track(gutter_w, show_vertical);
        let (_h_thumb_off, _h_thumb_len) =
            self.doc
                .viewport()
                .h_thumb(h_track_len, h_track_len, theme::MIN_THUMB);
        let vp = self.doc.viewport();
        let h_scroll = vp.h_scroll();
        let pixel_offset = vp.pixel_offset();
        let first_row = vp.anchor_line();
        if first_row != initial_anchor || rows.len() != vp.visible_rows() {
            rows = self
                .doc
                .rows_with_search_highlighter(Some(&self.search_highlighter));
        }
        self.scrollbar_handle.fraction.set(point(
            if self.doc.viewport().max_h_scroll() > 0.0 {
                self.doc.viewport().h_scroll() / self.doc.viewport().max_h_scroll()
            } else {
                0.0
            },
            self.doc.viewport().scroll_fraction(),
        ));
        let content_height = (self.doc.viewport().content_height() as f32).max(full_height);
        self.scrollbar_handle.content.set(size(
            px(self.max_line_width.max(content_viewport_width)),
            px(content_height),
        ));
        let scrollbar = Scrollbar::vertical(&self.scrollbar_handle)
            .id("logd-native-vscrollbar")
            .mode(ScrollbarMode::Always)
            .viewport_bounds(area);
        let h_scrollbar = Scrollbar::horizontal(&self.scrollbar_handle)
            .id("logd-native-hscrollbar")
            .mode(ScrollbarMode::Always)
            .viewport_bounds(area);
        self.sync_line_inputs(&rows, h_scroll, window, cx);
        let has_filter_descriptions = self.doc.matcher().filters().iter().any(|filter| {
            filter.is_active() && !filter.excluding && !filter.description.trim().is_empty()
        });
        let rendered_rows = rows
            .iter()
            .enumerate()
            .map(|(index, row)| {
                self.render_row(
                    row,
                    first_row + index as u64,
                    gutter_w,
                    h_scroll,
                    palette,
                    has_filter_descriptions,
                    window,
                    cx,
                )
            })
            .collect::<Vec<_>>();

        let bounds_sink = self.area.clone();
        let handle = cx.entity().downgrade();
        let drag_handle = cx.entity().downgrade();
        let context_handle = cx.entity().downgrade();
        let language = self.language;

        div()
            .id("log-view")
            .key_context("LogView")
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .overflow_hidden()
            .cursor_default()
            .bg(palette.background)
            .text_color(palette.foreground)
            .font_family(theme::MONO)
            .text_size(px(self.font_size))
            .line_height(px(self.line_height))
            .capture_action(cx.listener(|this, _: &Copy, _window, cx| {
                if this
                    .text_selection
                    .is_some_and(|selection| !selection.is_empty())
                {
                    this.copy_selection(cx);
                    cx.stop_propagation();
                }
            }))
            .on_key_down(cx.listener(Self::on_key))
            .on_scroll(cx.listener(|this, ev, window, cx| {
                this.on_scroll(ev, window, cx);
                cx.stop_propagation();
            }))
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, window, cx| {
                if this.drag_grab.is_some() || this.h_drag_grab.is_some() {
                    return;
                }
                if this.text_selecting && ev.pressed_button == Some(MouseButton::Left) {
                    this.extend_text_selection(ev.position, gutter_w, window, cx);
                    this.update_selection_auto_scroll(ev.position, cx);
                } else if this.selecting && ev.pressed_button == Some(MouseButton::Left) {
                    this.extend_selection_to_y(f32::from(ev.position.y), cx);
                    this.update_selection_auto_scroll(ev.position, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _ev: &MouseUpEvent, _w, _cx| {
                    this.selecting = false;
                    this.text_selecting = false;
                    this.selection_drag_position = None;
                    this.selection_auto_scroll.stop();
                    this.selection_h_auto_scroll.stop();
                }),
            )
            // 量视口尺寸：prepaint 回填，尺寸真变了才 notify，避免每帧重画
            .child(
                canvas(
                    move |bounds, window, _cx| {
                        if bounds_sink.get() != bounds {
                            bounds_sink.set(bounds);
                            let handle = handle.clone();
                            // Rows are computed during render from the previous measured bounds.
                            // Notify after this frame finishes so the invalidation cannot be
                            // consumed by the frame that performed the measurement.
                            window.on_next_frame(move |_, cx| {
                                handle.update(cx, |_, cx| cx.notify()).ok();
                            });
                        }
                    },
                    move |_bounds, _, window, _| {
                        window.on_mouse_event({
                            let drag_handle = drag_handle.clone();
                            move |ev: &MouseMoveEvent, phase, window, cx| {
                                if phase != DispatchPhase::Capture
                                    || ev.pressed_button != Some(MouseButton::Left)
                                {
                                    return;
                                }
                                drag_handle
                                    .update(cx, |this, cx| {
                                        if this.h_drag_grab.is_some() {
                                            this.on_hdrag_move(
                                                f32::from(ev.position.x),
                                                gutter_w,
                                                show_vertical,
                                                cx,
                                            );
                                        } else if this.drag_grab.is_some() {
                                            this.on_drag_move(f32::from(ev.position.y), cx);
                                        } else if this.text_selecting {
                                            // This listener is registered on the window in
                                            // capture phase, so it continues receiving pointer
                                            // moves after the cursor leaves the viewport. That
                                            // is what enables edge auto-scroll during selection.
                                            this.extend_text_selection(
                                                ev.position,
                                                gutter_w,
                                                window,
                                                cx,
                                            );
                                            this.update_selection_auto_scroll(ev.position, cx);
                                        } else if this.selecting {
                                            this.extend_selection_to_y(
                                                f32::from(ev.position.y),
                                                cx,
                                            );
                                            this.update_selection_auto_scroll(ev.position, cx);
                                        }
                                    })
                                    .ok();
                            }
                        });
                        window.on_mouse_event({
                            let drag_handle = drag_handle.clone();
                            move |ev: &MouseUpEvent, phase, _, cx| {
                                if phase != DispatchPhase::Capture || ev.button != MouseButton::Left
                                {
                                    return;
                                }
                                drag_handle
                                    .update(cx, |this, cx| {
                                        let was_dragging = this.drag_grab.take().is_some();
                                        let was_h_dragging = this.h_drag_grab.take().is_some();
                                        if was_dragging || was_h_dragging {
                                            cx.notify();
                                        }
                                        if this.text_selecting || this.selecting {
                                            this.text_selecting = false;
                                            this.selecting = false;
                                            this.selection_drag_position = None;
                                            this.selection_auto_scroll.stop();
                                            this.selection_h_auto_scroll.stop();
                                            cx.notify();
                                        }
                                    })
                                    .ok();
                            }
                        });
                    },
                )
                .absolute()
                .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .top(px(-pixel_offset))
                    .left_0()
                    .right_0()
                    .flex()
                    .flex_col()
                    .children(rendered_rows),
            )
            .when(show_vertical, |el| el.child(scrollbar))
            .when(show_horizontal, |el| el.child(h_scrollbar))
            .context_menu(move |mut menu, window, cx| {
                let position = window.mouse_position();
                let Ok((
                    (can_copy, keyword),
                    file_line,
                    fold_action,
                    result_pair,
                    cancel_fold,
                    collapse_context,
                )) = context_handle.update(cx, |this, cx| {
                    let file_line = this
                        .last_area
                        .contains(&position)
                        .then(|| this.row_at_y(f32::from(position.y)))
                        .flatten()
                        .and_then(|row| this.doc.row_to_file_line(row));
                    let in_gutter = position.x < this.last_area.origin.x + px(gutter_w);
                    let fold_action = file_line.and_then(|line| this.fold_action(line));
                    let selection = if this.editing_line.is_none() && !in_gutter {
                        this.text_menu_commands(cx)
                    } else {
                        (false, None)
                    };
                    let result_pair = file_line
                        .and(this.result_selection.pair())
                        .filter(|&(a, b)| this.doc.can_expand_result_context(a, b));
                    let cancel_fold = file_line.is_some_and(|line| this.doc.has_fold_at(line));
                    let collapse_context =
                        file_line.is_some_and(|line| this.doc.has_result_context_at(line));
                    (
                        selection,
                        file_line,
                        fold_action,
                        result_pair,
                        cancel_fold,
                        collapse_context,
                    )
                })
                else {
                    return menu;
                };

                if let Some((a, b)) = result_pair {
                    let handle = context_handle.clone();
                    menu = menu.item(
                        PopupMenuItem::new(text(Key::ExpandSelectedResultContext, language))
                            .on_click(move |_, _, cx| {
                                handle
                                    .update(cx, |this, cx| {
                                        if this.doc.expand_result_context(a, b) {
                                            this.result_selection = ResultSelection::default();
                                            cx.notify();
                                        }
                                    })
                                    .ok();
                            }),
                    );
                }

                if let Some(action) = fold_action {
                    let handle = context_handle.clone();
                    let label = match action {
                        FoldMenuAction::Fold(..) => Key::FoldLogRows,
                        FoldMenuAction::Toggle(_, true) => Key::UnfoldLogRows,
                        FoldMenuAction::Toggle(_, false) => Key::RefoldLogRows,
                    };
                    menu = menu.item(PopupMenuItem::new(text(label, language)).on_click(
                        move |_, _, cx| {
                            handle
                                .update(cx, |this, cx| {
                                    let changed = match action {
                                        FoldMenuAction::Fold(start, last) => {
                                            this.doc.fold_range(start, last)
                                        }
                                        FoldMenuAction::Toggle(line, _) => {
                                            this.doc.toggle_fold_at(line)
                                        }
                                    };
                                    if changed {
                                        this.selection = None;
                                        this.clear_text_selection(cx);
                                        this.active_input_line = None;
                                        cx.notify();
                                    }
                                })
                                .ok();
                        },
                    ));
                    if matches!(action, FoldMenuAction::Fold(..))
                        && !cancel_fold
                        && result_pair.is_none()
                        && !can_copy
                    {
                        return menu;
                    }
                }

                if can_copy {
                    let copy_handle = context_handle.clone();
                    menu = menu.item(PopupMenuItem::new(text(Key::Copy, language)).on_click(
                        move |_, _, cx| {
                            copy_handle
                                .update(cx, |this, cx| this.copy_selection(cx))
                                .ok();
                        },
                    ));
                    if let Some(keyword) = keyword {
                        let add_handle = context_handle.clone();
                        menu = menu.item(
                            PopupMenuItem::new(text(Key::AddSelectionToFilters, language))
                                .on_click(move |_, _, cx| {
                                    add_handle
                                        .update(cx, |_, cx| {
                                            cx.emit(AddFilterFromSelection(keyword.clone()))
                                        })
                                        .ok();
                                }),
                        );
                    }
                }

                let Some(file_line) = file_line else {
                    return menu;
                };
                if can_copy && (cancel_fold || collapse_context) {
                    menu = menu.separator();
                }
                for (label, available) in [
                    (Key::CancelLogFold, cancel_fold),
                    (Key::CollapseResultContext, collapse_context),
                ] {
                    if !available {
                        continue;
                    }
                    let handle = context_handle.clone();
                    menu = menu.item(PopupMenuItem::new(text(label, language)).on_click(
                        move |_, _, cx| {
                            handle
                                .update(cx, |this, cx| {
                                    let changed = if matches!(label, Key::CancelLogFold) {
                                        this.doc.cancel_fold_at(file_line)
                                    } else {
                                        this.doc.collapse_result_context_at(file_line)
                                    };
                                    if changed {
                                        cx.notify();
                                    }
                                })
                                .ok();
                        },
                    ));
                }
                menu
            })
    }
}

impl EventEmitter<AddFilterFromSelection> for LogView {}
impl EventEmitter<MarkAdded> for LogView {}

#[derive(Clone, Copy)]
enum FoldMenuAction {
    Fold(u64, u64),
    Toggle(u64, bool),
}

impl Drop for LogView {
    fn drop(&mut self) {
        self.cancel_filter_ordinal();
    }
}

/// The filter editor and matcher consume a single log-line keyword. Keep the
/// selected substring intact rather than flattening a multi-line selection.
pub(crate) fn filter_keyword(selection: &str) -> Option<&str> {
    let keyword = selection.trim();
    (!keyword.is_empty() && !keyword.contains(['\r', '\n'])).then_some(keyword)
}

fn incremental_refresh_results(
    old_source: &FileSource,
    old_index: &LineIndex,
    new_source: &FileSource,
    new_index: &LineIndex,
    refresh_line: u64,
    snapshot: &RefreshScanSnapshot,
) -> Option<IncrementalRefreshResults> {
    let has_filter = !snapshot.matcher.is_noop();
    let has_selected_filters = snapshot
        .multi_file_filter_mask
        .iter()
        .zip(snapshot.matcher.filters())
        .any(|(selected, filter)| *selected && !filter.excluding);
    let old_tail = old_index.suffix_from_line(refresh_line);
    let new_tail = new_index.suffix_from_line(refresh_line);
    let old_tail_results = scan_all_with_query_and_counts_for_filters(
        old_source.data(),
        &old_tail,
        &snapshot.matcher,
        &Query::always_true(),
        snapshot.multi_file_filter_mask.as_slice(),
        &Progress::default(),
    )?;
    let new_tail_results = scan_all_with_query_and_counts_for_filters(
        new_source.data(),
        &new_tail,
        &snapshot.matcher,
        &Query::always_true(),
        snapshot.multi_file_filter_mask.as_slice(),
        &Progress::default(),
    )?;

    let mut filter_counts = snapshot.filter_counts.as_ref()?.as_ref().clone();
    for ((total, old_count), new_count) in filter_counts
        .iter_mut()
        .zip(old_tail_results.filter_counts)
        .zip(new_tail_results.filter_counts)
    {
        *total = total.saturating_sub(old_count).saturating_add(new_count);
    }

    let matches = if has_filter {
        let ScanOutcome::Matched(tail) = new_tail_results.outcome else {
            return None;
        };
        Some(Arc::new(merge_refreshed_lines(
            snapshot.matches.as_ref()?.as_slice(),
            refresh_line,
            tail,
        )))
    } else {
        None
    };

    let selected_filter_lines = if has_selected_filters {
        Some(Arc::new(merge_refreshed_lines(
            snapshot.selected_filter_lines.as_ref()?.as_slice(),
            refresh_line,
            new_tail_results.selected_filter_lines,
        )))
    } else {
        None
    };

    let search_matches = if snapshot.query.is_empty() {
        None
    } else {
        let ScanOutcome::Matched(tail) = scan_query_all(
            new_source.data(),
            &new_tail,
            &snapshot.query,
            &Progress::default(),
        )?
        else {
            return None;
        };
        Some(Arc::new(merge_refreshed_lines(
            snapshot.search_matches.as_ref()?.as_slice(),
            refresh_line,
            tail,
        )))
    };

    Some(IncrementalRefreshResults {
        matches,
        filter_counts: Arc::new(filter_counts),
        selected_filter_lines,
        search_matches,
    })
}

fn merge_refreshed_lines(previous: &[u64], refresh_line: u64, tail: Vec<u64>) -> Vec<u64> {
    let keep = previous.partition_point(|line| *line < refresh_line);
    let mut merged = Vec::with_capacity(keep + tail.len());
    merged.extend_from_slice(&previous[..keep]);
    merged.extend(tail);
    merged
}

fn union_sorted(left: &[u64], right: &[u64]) -> Vec<u64> {
    let mut out = Vec::with_capacity(left.len().saturating_add(right.len()));
    let (mut i, mut j) = (0, 0);
    while i < left.len() || j < right.len() {
        match (left.get(i), right.get(j)) {
            (Some(&a), Some(&b)) if a < b => {
                out.push(a);
                i += 1;
            }
            (Some(&a), Some(&b)) if b < a => {
                out.push(b);
                j += 1;
            }
            (Some(&a), Some(_)) => {
                out.push(a);
                i += 1;
                j += 1;
            }
            (Some(&a), None) => {
                out.push(a);
                i += 1;
            }
            (None, Some(&b)) => {
                out.push(b);
                j += 1;
            }
            (None, None) => break,
        }
    }
    out
}

fn find_filter_match(
    data: &[u8],
    index: &LineIndex,
    matcher: &MatcherSet,
    filter_index: usize,
    reference_line: u64,
    forward: bool,
    include_reference: bool,
) -> Option<u64> {
    const BATCH_LINES: u64 = 4096;
    if filter_index >= matcher.filters().len() || index.total_lines == 0 {
        return None;
    }
    let mut spans = Vec::with_capacity(BATCH_LINES as usize);
    let mut hits = Vec::with_capacity(matcher.filters().len());

    if forward {
        let mut first = reference_line.saturating_add(u64::from(!include_reference));
        while first < index.total_lines {
            let count = (index.total_lines - first).min(BATCH_LINES) as usize;
            index.line_spans(data, first, count, &mut spans);
            for (offset, &(start, end)) in spans.iter().enumerate() {
                matcher.matching_filters(&data[start as usize..end as usize], &mut hits);
                if hits.get(filter_index).copied().unwrap_or(false) {
                    return Some(first + offset as u64);
                }
            }
            first = first.saturating_add(count as u64);
        }
    } else {
        let mut end = reference_line
            .saturating_add(u64::from(include_reference))
            .min(index.total_lines);
        while end > 0 {
            let first = end.saturating_sub(BATCH_LINES);
            index.line_spans(data, first, (end - first) as usize, &mut spans);
            for (offset, &(start, line_end)) in spans.iter().enumerate().rev() {
                matcher.matching_filters(&data[start as usize..line_end as usize], &mut hits);
                if hits.get(filter_index).copied().unwrap_or(false) {
                    return Some(first + offset as u64);
                }
            }
            end = first;
        }
    }
    None
}

/// Count only the nearer side of a known hit. Nothing proportional to the
/// number of matching lines is retained for the ordinal display.
fn filter_match_ordinal(
    data: &[u8],
    index: &LineIndex,
    matcher: &MatcherSet,
    file_line: u64,
    total: u64,
    progress: &Progress,
) -> Option<u64> {
    const BATCH_LINES: u64 = 4096;
    if progress.is_cancelled() || total == 0 || file_line >= index.total_lines {
        return None;
    }
    if total == index.total_lines {
        return Some(file_line + 1);
    }
    let count_after = index.total_lines - file_line - 1 < file_line;
    let (start, end) = if count_after {
        (file_line + 1, index.total_lines)
    } else {
        (0, file_line)
    };
    let adjacent_count: u64 = index
        .chunks
        .par_iter()
        .map(|chunk| {
            let mut first = chunk.start_line.max(start);
            let end = (chunk.start_line + chunk.line_count).min(end);
            if first >= end {
                return 0;
            }
            let mut spans = Vec::new();
            let mut hits = Vec::new();
            let mut count = 0;
            while first < end && !progress.is_cancelled() {
                let batch = (end - first).min(BATCH_LINES);
                index.line_spans(data, first, batch as usize, &mut spans);
                for &(start, end) in &spans {
                    matcher.matching_filters(&data[start as usize..end as usize], &mut hits);
                    count += u64::from(hits.first() == Some(&true));
                }
                first += batch;
            }
            count
        })
        .sum();
    if progress.is_cancelled() {
        return None;
    }
    let ordinal = if count_after {
        total.checked_sub(adjacent_count)?
    } else {
        adjacent_count + 1
    };
    (ordinal > 0 && ordinal <= total).then_some(ordinal)
}

fn next_char_boundary(text: &str, byte: usize) -> usize {
    let mut byte = byte.min(text.len());
    if byte == text.len() {
        return byte;
    }
    byte += 1;
    while byte < text.len() && !text.is_char_boundary(byte) {
        byte += 1;
    }
    byte
}

fn prev_char_boundary(text: &str, byte: usize) -> usize {
    let mut byte = byte.min(text.len());
    if byte == 0 {
        return 0;
    }
    byte -= 1;
    while byte > 0 && !text.is_char_boundary(byte) {
        byte -= 1;
    }
    byte
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::Arc;

    use logd_core::{
        scan_all_with_query_and_counts_for_filters, Document, FileSource, FilterSpec, LineIndex,
        MatcherSet, Progress, Query, ScanOutcome, ScrollTo,
    };

    use super::{
        filter_keyword, filter_match_ordinal, find_filter_match, incremental_refresh_results,
        merge_refreshed_lines, union_sorted, LineSelection, RefreshScanSnapshot, ResultSelection,
        TextPoint, TextSelection,
    };

    fn selection(anchor: (u64, usize), active: (u64, usize)) -> TextSelection {
        TextSelection {
            anchor: TextPoint {
                file_line: anchor.0,
                byte: anchor.1,
            },
            active: TextPoint {
                file_line: active.0,
                byte: active.1,
            },
        }
    }

    #[test]
    fn ctrl_click_extends_the_plain_click_and_still_allows_two_ctrl_clicks() {
        let mut picked = ResultSelection::default();
        picked.pick(20, Some(90));
        assert_eq!(picked.pair(), Some((90, 20)));
        picked.pick(20, None);
        assert!(picked.contains(90));
        assert!(!picked.contains(20));

        let mut picked = ResultSelection::default();
        picked.pick(9, Some(9));
        assert!(picked.contains(9));
        assert_eq!(picked.pair(), None);
        picked.pick(15, None);
        assert_eq!(picked.pair(), Some((9, 15)));

        let mut picked = ResultSelection::default();
        picked.pick(14, None);
        picked.pick(21, None);
        assert_eq!(picked.pair(), Some((14, 21)));
    }

    #[test]
    fn only_multi_line_text_selection_has_a_fold_range() {
        assert_eq!(selection((4, 2), (2, 3)).multi_line_range(), Some(2..=4));
        assert_eq!(selection((3, 5), (3, 0)).multi_line_range(), None);
    }

    #[test]
    fn text_selection_splits_across_rows() {
        let selection = selection((2, 3), (4, 2));

        assert_eq!(selection.range_for_row(1, 10), None);
        assert_eq!(selection.range_for_row(2, 10), Some(3..10));
        assert_eq!(selection.range_for_row(3, 7), Some(0..7));
        assert_eq!(selection.range_for_row(4, 10), Some(0..2));
        assert_eq!(selection.range_for_row(5, 10), None);
    }

    #[test]
    fn text_selection_supports_upward_dragging() {
        let selection = selection((4, 2), (2, 3));

        assert_eq!(selection.range_for_row(2, 10), Some(3..10));
        assert_eq!(selection.range_for_row(3, 7), Some(0..7));
        assert_eq!(selection.range_for_row(4, 10), Some(0..2));
    }

    #[test]
    fn text_selection_keeps_single_row_offsets() {
        let selection = selection((8, 7), (8, 2));

        assert_eq!(selection.range_for_row(8, 10), Some(2..7));
    }

    #[test]
    fn caret_and_row_selection_follow_file_identity_after_results_change() {
        let path = std::env::temp_dir().join(format!(
            "logd-selection-{}-{:?}.log",
            std::process::id(),
            std::thread::current().id()
        ));
        let text: String = (0..100).map(|line| format!("row {line}\n")).collect();
        std::fs::write(&path, text).unwrap();
        let source = Arc::new(FileSource::open(&path).unwrap());
        let index = Arc::new(LineIndex::build_full(source.data(), &Progress::default()).unwrap());
        let mut doc = Document::new(source, index, 10.0);
        doc.viewport_mut().set_height(30.0);
        doc.goto_file_line(40, ScrollTo::Top);
        doc.pin_file_line(42);
        let caret = selection((42, 3), (42, 3));
        let selected = LineSelection {
            anchor_line: 42,
            active_line: 42,
        };

        doc.set_show_only_filtered(true);
        for matches in [vec![0, 7, 21, 40, 55, 60, 70, 80], vec![], vec![2, 42, 44]] {
            doc.set_display_matches(Some(Arc::new(matches)));
            let rows = doc.rows();
            let clicked = rows
                .iter()
                .find(|row| row.file_line == caret.active.file_line)
                .unwrap();
            assert_eq!(clicked.text, "row 42");
            assert_eq!(
                caret.range_for_row(clicked.file_line, clicked.text.len()),
                Some(3..3)
            );
            assert_eq!(
                rows.iter()
                    .filter(|row| selected.range().contains(&row.file_line))
                    .count(),
                1
            );
            assert_eq!(
                doc.row_to_file_line(doc.file_line_to_row(caret.active.file_line)),
                Some(42)
            );
        }
        drop(doc);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn refreshed_lines_replace_only_the_rescanned_tail() {
        assert_eq!(
            merge_refreshed_lines(&[1, 4, 8, 12], 8, vec![9, 11, 15]),
            vec![1, 4, 9, 11, 15]
        );
    }

    #[test]
    fn union_sorted_merges_filter_and_search_rows_without_duplicates() {
        assert_eq!(
            union_sorted(&[1, 4, 9], &[0, 4, 7, 10]),
            vec![0, 1, 4, 7, 9, 10]
        );
        assert_eq!(union_sorted(&[], &[2, 3]), vec![2, 3]);
        assert_eq!(union_sorted(&[2, 3], &[]), vec![2, 3]);
    }

    #[test]
    fn filter_navigation_searches_on_each_side_of_current_view() {
        let data = b"zero\nhit one\nmiss\nhit two\nlast\n";
        let index = LineIndex::build_head(data, data.len() as u64);
        let matcher = MatcherSet::new(
            vec![FilterSpec {
                text: "hit".into(),
                ..Default::default()
            }],
            logd_core::Encoding::Utf8,
        )
        .unwrap();

        assert_eq!(
            find_filter_match(data, &index, &matcher, 0, 1, true, false),
            Some(3)
        );
        assert_eq!(
            find_filter_match(data, &index, &matcher, 0, 4, false, false),
            Some(3)
        );
        assert_eq!(
            find_filter_match(data, &index, &matcher, 0, 1, false, false),
            None
        );
        assert_eq!(
            find_filter_match(data, &index, &matcher, 1, 0, true, false),
            None
        );
        assert_eq!(
            find_filter_match(data, &index, &matcher, 0, 1, true, true),
            Some(1)
        );
    }

    #[test]
    fn filter_navigation_includes_lines_without_a_selected_highlight() {
        let data = b"miss\nx=12 x=34\nx\nx=\n";
        let index = LineIndex::build_head(data, data.len() as u64);
        for regex_highlight in [
            logd_core::RegexHighlight::CaptureIndex(1),
            logd_core::RegexHighlight::from_numbers("1,3"),
        ] {
            let matcher = MatcherSet::new(
                vec![FilterSpec {
                    text: r"x(?:=(\d*))?".into(),
                    regex: true,
                    regex_highlight,
                    ..Default::default()
                }],
                logd_core::Encoding::Utf8,
            )
            .unwrap();
            assert_eq!(
                find_filter_match(data, &index, &matcher, 0, 1, true, false),
                Some(2)
            );
            assert_eq!(
                find_filter_match(data, &index, &matcher, 0, 3, false, false),
                Some(2)
            );
        }
    }

    #[test]
    fn selection_for_filter_is_a_nonempty_single_line_keyword() {
        assert_eq!(filter_keyword("  camera HDR  "), Some("camera HDR"));
        assert_eq!(filter_keyword("\r\n  "), None);
        assert_eq!(filter_keyword("camera\r\nHDR"), None);
    }

    #[test]
    fn filter_ordinal_counts_matching_lines_not_occurrences_in_either_direction() {
        let data = b"hit hit\r\nnoise\r\nHIT\r\nnoise\r\nnoise\r\nlast hit";
        let index = LineIndex::build_head(data, data.len() as u64);
        let matcher = MatcherSet::new(
            vec![FilterSpec {
                text: "hit".into(),
                excluding: true,
                ..Default::default()
            }],
            logd_core::Encoding::Utf8,
        )
        .unwrap();
        let progress = Progress::default();
        assert_eq!(
            filter_match_ordinal(data, &index, &matcher, 0, 3, &progress),
            Some(1)
        );
        assert_eq!(
            filter_match_ordinal(data, &index, &matcher, 2, 3, &progress),
            Some(2)
        );
        assert_eq!(
            filter_match_ordinal(data, &index, &matcher, 5, 3, &progress),
            Some(3)
        );
        assert_eq!(
            filter_match_ordinal(data, &index, &matcher, 6, 3, &progress),
            None
        );

        progress.cancel();
        assert_eq!(
            filter_match_ordinal(data, &index, &matcher, 2, 3, &progress),
            None
        );
    }

    #[test]
    fn incremental_refresh_updates_matches_and_filter_counts() {
        let directory = std::env::temp_dir().join(format!(
            "logd-refresh-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("live.log");
        std::fs::write(&path, b"hit\nmiss\npartial").unwrap();

        let old_source = Arc::new(FileSource::open(&path).unwrap());
        let old_index =
            Arc::new(LineIndex::build_full(old_source.data(), &Progress::default()).unwrap());
        let matcher = Arc::new(
            MatcherSet::new(
                vec![FilterSpec {
                    text: "hit".into(),
                    ..Default::default()
                }],
                old_source.encoding(),
            )
            .unwrap(),
        );
        let query = Arc::new(Query::always_true());
        let initial = scan_all_with_query_and_counts_for_filters(
            old_source.data(),
            &old_index,
            &matcher,
            &Query::always_true(),
            &[true],
            &Progress::default(),
        )
        .unwrap();
        let ScanOutcome::Matched(initial_matches) = initial.outcome else {
            panic!("active filter must return matched lines");
        };
        let snapshot = RefreshScanSnapshot {
            matcher,
            query,
            multi_file_filter_mask: Arc::new(vec![true]),
            matches: Some(Arc::new(initial_matches)),
            filter_counts: Some(Arc::new(initial.filter_counts)),
            selected_filter_lines: Some(Arc::new(initial.selected_filter_lines)),
            search_matches: None,
        };

        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b" hit\nnew hit\n")
            .unwrap();
        let new_source = Arc::new(FileSource::open(&path).unwrap());
        let new_index = Arc::new(
            LineIndex::extend(&old_index, new_source.data(), &Progress::default()).unwrap(),
        );
        let refresh_line = old_index.chunks.last().unwrap().start_line;
        let refreshed = incremental_refresh_results(
            &old_source,
            &old_index,
            &new_source,
            &new_index,
            refresh_line,
            &snapshot,
        )
        .unwrap();

        assert_eq!(refreshed.matches.unwrap().as_slice(), &[0, 2, 3]);
        assert_eq!(refreshed.filter_counts.as_slice(), &[3]);
        assert_eq!(
            refreshed.selected_filter_lines.unwrap().as_slice(),
            &[0, 2, 3]
        );

        drop(new_source);
        drop(old_source);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }
}
