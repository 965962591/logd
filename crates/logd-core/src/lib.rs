//! logd 引擎层：内存映射、稀疏行索引、多关键字匹配、并行筛选、`.logd`/`.tat` 配置读写。
//!
//! 这一层完全不依赖 UI，可以单独 `cargo test -p logd-core`。

pub mod autocomplete;
pub mod cache;
pub mod document;
pub mod index;
mod log_templates;
pub mod logd;
pub mod logline;
pub mod matcher;
pub mod merge;
pub mod progress;
pub mod query;
pub mod render;
pub mod rowmap;
pub mod scan;
pub mod source;
pub mod tat;
pub mod viewport;

pub use autocomplete::{
    fuzzy_match, fuzzy_score, FieldCatalog, FuzzyPattern, LogField, Suggestion,
};
pub use document::{Document, RenderRow};
pub use index::{ChunkIndex, LineIndex, ANCHOR_STRIDE};
pub use log_templates::{
    mine_log_templates, read_template_hits, LogTemplate, LogTemplateReport, TemplateHit,
    TemplateHitCursor, TEMPLATE_HIT_PAGE_SIZE,
};
pub use logd::LogdFile;
pub use logline::{Level, LogLine, Ts};
pub use matcher::{
    FilterScope, FilterSpec, HighlightMode, MatcherSet, RegexHighlight, Span, Verdict,
};
pub use merge::{MergedRow, MergedView, TimedLine};
pub use progress::Progress;
pub use query::{CompileOptions, Query, QueryScratch};
pub use render::{prepare_line, prepare_plain, RenderLine, DEFAULT_MAX_RENDER_BYTES};
pub use rowmap::{ContextMap, Matches, RowIndex, Segment};
pub use scan::{
    scan_all, scan_all_with_query, scan_all_with_query_and_counts,
    scan_all_with_query_and_counts_for_filters,
    scan_all_with_temporary_query_and_counts_for_filters, scan_query_all, FilterScanResult,
    ScanOutcome,
};
pub use source::{Encoding, FileSource};
pub use tat::TatFile;
pub use viewport::{ScrollTo, Viewport};
