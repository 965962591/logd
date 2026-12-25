//! 多关键字匹配引擎。
//!
//! 现实中的 `.tat` 配置（见 `tat/ae_log.tat`）几乎全是 `regex="n"` 的字面量，
//! 所以主力是 Aho–Corasick：**一次遍历同时命中 20+ 关键字**，~1–2 GB/s/核。
//! 正则走 `regex::bytes::RegexSet` 判命中，取 span 时才逐条跑——那只发生在
//! 渲染的 ~60 行上，成本无所谓。
//!
//! 两个入口的分工很关键：
//! - [`MatcherSet::is_visible`] 给全量筛选扫描用，只回答 bool，尽量早退
//! - [`MatcherSet::analyze`] 给渲染用，同时给出行级样式和字段级 span

use aho_corasick::{AhoCorasick, AhoCorasickBuilder, MatchKind};
use anyhow::{Context, Result};
use regex::bytes::{Regex, RegexBuilder, RegexSet, RegexSetBuilder};
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

use crate::source::Encoding;

/// 单条过滤器命中后怎么上色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HighlightMode {
    /// 整行上色。TAT.NET 的原生语义，也是缺省。
    #[default]
    Line,
    /// 只给命中的那几个字符上色。
    Field,
}

impl HighlightMode {
    pub fn as_str(self) -> &'static str {
        match self {
            HighlightMode::Line => "line",
            HighlightMode::Field => "field",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "field" => HighlightMode::Field,
            _ => HighlightMode::Line,
        }
    }
}

/// A regex's paint target. Whole-match preserves the rule's existing line/field mode.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegexHighlight {
    #[default]
    FullMatch,
    CaptureIndex(usize),
    CaptureName(String),
    CaptureGroups(Vec<String>),
    MatchNumbers(Vec<String>),
}

impl RegexHighlight {
    /// Parse comma- or whitespace-separated selectors without compiling. Blank means
    /// full match; missing groups and empty comma-delimited entries fail validation.
    pub fn from_group(value: &str) -> Self {
        let value = value.trim();
        if value.is_empty() {
            return Self::FullMatch;
        }
        let groups = split_selectors(value);
        match groups.as_slice() {
            [single] => single
                .parse()
                .ok()
                .filter(|_| single.bytes().all(|b| b.is_ascii_digit()))
                .map_or_else(|| Self::CaptureName(single.clone()), Self::CaptureIndex),
            _ => Self::CaptureGroups(groups),
        }
    }

    /// Parse numeric ordinals from an editor or config without scanning any logs.
    /// Keep malformed input for validation on save; blank is invalid in this mode.
    pub fn from_numbers(value: &str) -> Self {
        Self::MatchNumbers(split_selectors(value))
    }

    /// Return the selector text for the editor or legacy config format.
    pub fn group(&self) -> String {
        match self {
            Self::FullMatch => String::new(),
            Self::CaptureIndex(index) => index.to_string(),
            Self::CaptureName(name) => name.clone(),
            Self::CaptureGroups(groups) | Self::MatchNumbers(groups) => groups.join(","),
        }
    }

    pub fn is_full_match(&self) -> bool {
        matches!(self, Self::FullMatch)
    }

    fn capture_indices(&self, regex: &Regex) -> Option<Vec<usize>> {
        let index = |i| (i > 0 && i < regex.captures_len()).then_some(i);
        let name = |name: &str| regex.capture_names().position(|n| n == Some(name));
        let mut indices = match self {
            Self::FullMatch => return Some(Vec::new()),
            Self::CaptureIndex(i) => vec![index(*i)?],
            Self::CaptureName(key) => vec![name(key)?],
            Self::MatchNumbers(_) => return None,
            Self::CaptureGroups(groups) if groups.is_empty() => return None,
            Self::CaptureGroups(groups) => groups
                .iter()
                .map(|key| {
                    if key.bytes().all(|b| b.is_ascii_digit()) {
                        key.parse().ok().and_then(index)
                    } else {
                        name(key)
                    }
                })
                .collect::<Option<Vec<_>>>()?,
        };
        indices.sort_unstable();
        indices.dedup();
        Some(indices)
    }
}

fn split_selectors(value: &str) -> Vec<String> {
    let mut selectors = Vec::new();
    for field in value.split([',', '，']) {
        let field = field.trim();
        if field.is_empty() {
            selectors.push(String::new());
        } else {
            selectors.extend(field.split_whitespace().map(str::to_owned));
        }
    }
    selectors
}

fn number_indices(selectors: &[String]) -> Option<Vec<usize>> {
    if selectors.is_empty() {
        return None;
    }
    let mut indices = selectors
        .iter()
        .map(|key| {
            key.parse::<usize>()
                .ok()
                .filter(|&i| i > 0 && key.bytes().all(|b| b.is_ascii_digit()))
        })
        .collect::<Option<Vec<_>>>()?;
    indices.sort_unstable();
    indices.dedup();
    Some(indices)
}

// ASCII decimal numbers with optional sign, fraction (including .5) and exponent.
// Scan raw bytes only within a complete regex match, so spans keep the same coordinates.
static MATCH_NUMBER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[+-]?(?:[0-9]+(?:\.[0-9]+)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?")
        .expect("constant number pattern")
});

enum RegexPaint {
    FullMatch,
    Captures(Vec<usize>),
    Numbers(&'static Regex, Vec<usize>),
    Invalid,
}

/// Which imported log files a configured filter applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FilterScope {
    /// Preserve the historical behavior of filters loaded from `.tat` files.
    #[default]
    AllFiles,
    /// Apply the filter only to the currently active log tab.
    CurrentFile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FilterSpec {
    pub enabled: bool,
    /// `.tat` 的 `excluding="y"`：命中就把整行藏掉。
    pub excluding: bool,
    pub description: String,
    /// Optional UI group. An empty value is shown in the ungrouped section.
    pub group: String,
    pub text: String,
    pub regex: bool,
    pub case_sensitive: bool,
    /// `.tat` 的 `type`，目前只见过 `matches_text`。原样保留以便回写。
    pub kind: String,
    /// 0xRRGGBB
    pub fore: Option<u32>,
    pub back: Option<u32>,
    // 以下是 logd 扩展；原生写入 `.logd`，导出 `.tat` 时用 `logd_` 前缀属性
    pub bold: bool,
    pub italic: bool,
    /// Optional per-filter font size in logical pixels. `None` means inherit the
    /// log view's default size; it is deliberately omitted from new filters.
    pub font_size: Option<u16>,
    pub mode: HighlightMode,
    #[serde(skip_serializing_if = "RegexHighlight::is_full_match")]
    pub regex_highlight: RegexHighlight,
    /// Whether this filter is shared by all imported files or only the active file.
    pub scope: FilterScope,
    /// 读到的、我们不认识的属性。回写时原样吐回去，保证 .tat 往返不丢信息。
    pub extra: Vec<(String, String)>,
}

impl Default for FilterSpec {
    fn default() -> Self {
        Self {
            enabled: true,
            excluding: false,
            description: String::new(),
            group: String::new(),
            text: String::new(),
            regex: false,
            case_sensitive: false,
            kind: "matches_text".to_string(),
            fore: None,
            back: None,
            bold: false,
            italic: false,
            font_size: None,
            mode: HighlightMode::default(),
            regex_highlight: RegexHighlight::default(),
            scope: FilterScope::default(),
            extra: Vec::new(),
        }
    }
}

impl FilterSpec {
    /// 参与匹配的条件：启用 + 关键字非空。
    pub fn is_active(&self) -> bool {
        self.enabled && !self.text.is_empty()
    }

    /// Validate one draft on save, even if disabled. An invalid regex returns
    /// its compile error; invalid selectors return false. No log is scanned, so
    /// a numeric ordinal that is absent from an individual match is not an error.
    pub fn validate_regex_highlight(&self) -> std::result::Result<bool, regex::Error> {
        if !self.regex {
            return Ok(true);
        }
        let regex = RegexBuilder::new(&self.regex_pattern()).build()?;
        Ok(match &self.regex_highlight {
            RegexHighlight::MatchNumbers(selectors) => number_indices(selectors).is_some(),
            target => target.capture_indices(&regex).is_some(),
        })
    }

    /// Number of numbered capture groups in the compiled pattern. Group 0 is
    /// the whole match and is intentionally excluded from this count.
    pub fn regex_capture_count(&self) -> std::result::Result<usize, regex::Error> {
        if !self.regex {
            return Ok(0);
        }
        Ok(RegexBuilder::new(&self.regex_pattern())
            .build()?
            .captures_len()
            .saturating_sub(1))
    }

    fn regex_pattern(&self) -> String {
        // Inline flag keeps case-sensitive and insensitive rules in the same RegexSet.
        if self.case_sensitive {
            self.text.clone()
        } else {
            format!("(?i){}", self.text)
        }
    }
}

/// 一段命中区间，`filter` 是它在 `MatcherSet::filters` 里的下标（下标即优先级）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub filter: usize,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Verdict {
    pub visible: bool,
    /// 命中的行模式过滤器里下标最小（优先级最高）的那个。
    pub line_filter: Option<usize>,
}

pub struct MatcherSet {
    encoding: Encoding,
    filters: Vec<FilterSpec>,
    ac_cs: Option<AhoCorasick>,
    ac_cs_ids: Vec<usize>,
    ac_ci: Option<AhoCorasick>,
    ac_ci_ids: Vec<usize>,
    re_set: Option<RegexSet>,
    re_ids: Vec<usize>,
    /// One compiled regex and resolved highlight target per rule, only used for visible rows.
    re_each: Vec<(usize, Regex, RegexPaint)>,
    has_include: bool,
    has_exclude: bool,
}

/// 把关键字转成目标文件编码下的字节串。
pub fn encode_pattern(text: &str, enc: Encoding) -> Vec<u8> {
    enc.codec().encode(text).0.into_owned()
}

impl MatcherSet {
    /// 一条过滤器都没有：全部行可见，无高亮。
    pub fn empty() -> Self {
        Self {
            encoding: Encoding::Utf8,
            filters: Vec::new(),
            ac_cs: None,
            ac_cs_ids: Vec::new(),
            ac_ci: None,
            ac_ci_ids: Vec::new(),
            re_set: None,
            re_ids: Vec::new(),
            re_each: Vec::new(),
            has_include: false,
            has_exclude: false,
        }
    }

    pub fn new(filters: Vec<FilterSpec>, enc: Encoding) -> Result<Self> {
        let (mut lit_cs, mut ac_cs_ids) = (Vec::new(), Vec::new());
        let (mut lit_ci, mut ac_ci_ids) = (Vec::new(), Vec::new());
        let (mut res, mut re_ids) = (Vec::new(), Vec::new());
        let mut re_each = Vec::new();
        let (mut has_include, mut has_exclude) = (false, false);

        for (i, f) in filters.iter().enumerate() {
            if !f.is_active() {
                continue;
            }
            if f.excluding {
                has_exclude = true;
            } else {
                has_include = true;
            }

            if f.regex {
                let pat = f.regex_pattern();
                let one = RegexBuilder::new(&pat)
                    .build()
                    .with_context(|| format!("正则编译失败：{}", f.text))?;
                let paint = match &f.regex_highlight {
                    RegexHighlight::FullMatch => RegexPaint::FullMatch,
                    RegexHighlight::MatchNumbers(selectors) => {
                        number_indices(selectors).map_or(RegexPaint::Invalid, |indices| {
                            // Compile the shared extractor before rendering any rows.
                            RegexPaint::Numbers(&MATCH_NUMBER, indices)
                        })
                    }
                    target => target
                        .capture_indices(&one)
                        .map_or(RegexPaint::Invalid, RegexPaint::Captures),
                };
                re_each.push((i, one, paint));
                res.push(pat);
                re_ids.push(i);
            } else {
                let bytes = encode_pattern(&f.text, enc);
                if f.case_sensitive {
                    lit_cs.push(bytes);
                    ac_cs_ids.push(i);
                } else {
                    lit_ci.push(bytes);
                    ac_ci_ids.push(i);
                }
            }
        }

        // MatchKind::Standard 是 find_overlapping_iter 的前提。
        // 不能用 leftmost 语义：模式 "abc" 和 "bcd" 在 "abcd" 里只会命中前者，
        // 后者对应的过滤器就被漏判了，可见性会算错。
        let build_ac = |pats: Vec<Vec<u8>>, ci: bool| -> Result<Option<AhoCorasick>> {
            if pats.is_empty() {
                return Ok(None);
            }
            let ac = AhoCorasickBuilder::new()
                .match_kind(MatchKind::Standard)
                .ascii_case_insensitive(ci)
                .build(&pats)
                .context("构建 Aho-Corasick 自动机失败")?;
            Ok(Some(ac))
        };

        let re_set = if res.is_empty() {
            None
        } else {
            Some(
                RegexSetBuilder::new(&res)
                    .build()
                    .context("构建 RegexSet 失败")?,
            )
        };

        Ok(Self {
            encoding: enc,
            ac_cs: build_ac(lit_cs, false)?,
            ac_cs_ids,
            ac_ci: build_ac(lit_ci, true)?,
            ac_ci_ids,
            re_set,
            re_ids,
            re_each,
            has_include,
            has_exclude,
            filters,
        })
    }

    pub fn filters(&self) -> &[FilterSpec] {
        &self.filters
    }

    pub(crate) fn only_regex_highlight_changed(&self, next: &Self) -> bool {
        if self.encoding != next.encoding || self.filters.len() != next.filters.len() {
            return false;
        }
        let mut changed = false;
        for (old, new) in self.filters.iter().zip(&next.filters) {
            if old.regex_highlight != new.regex_highlight {
                changed = true;
                let mut old = old.clone();
                old.regex_highlight = new.regex_highlight.clone();
                if old != *new {
                    return false;
                }
            } else if old != new {
                return false;
            }
        }
        changed
    }

    /// 一条过滤器都没启用时，全部行都可见，且没有任何高亮。
    pub fn is_noop(&self) -> bool {
        !self.has_include && !self.has_exclude
    }

    pub fn has_include(&self) -> bool {
        self.has_include
    }

    /// 筛选扫描的热路径。语义对齐 TAT.NET：
    /// `(无 include || 命中任一 include) && 命中 0 个 exclude`
    pub fn is_visible(&self, line: &[u8]) -> bool {
        if self.is_noop() {
            return true;
        }
        let mut hit_include = false;

        for (ac, ids) in [
            (&self.ac_cs, &self.ac_cs_ids),
            (&self.ac_ci, &self.ac_ci_ids),
        ] {
            let Some(ac) = ac else { continue };
            for m in ac.find_overlapping_iter(line) {
                let f = ids[m.pattern().as_usize()];
                if self.filters[f].excluding {
                    return false;
                }
                hit_include = true;
                // 没有 exclude 过滤器时，命中一个 include 就能定论。
                if !self.has_exclude {
                    return true;
                }
            }
        }

        if let Some(set) = &self.re_set {
            for pid in set.matches(line).iter() {
                let f = self.re_ids[pid];
                if self.filters[f].excluding {
                    return false;
                }
                hit_include = true;
                if !self.has_exclude {
                    return true;
                }
            }
        }

        !self.has_include || hit_include
    }

    /// Record every active filter that matches this line and return the
    /// configured-filter visibility verdict. A filter is recorded at most
    /// once even if its pattern occurs multiple times on the same line.
    pub fn matching_filters(&self, line: &[u8], hits: &mut Vec<bool>) -> bool {
        hits.clear();
        hits.resize(self.filters.len(), false);
        if self.is_noop() {
            return true;
        }

        for (ac, ids) in [
            (&self.ac_cs, &self.ac_cs_ids),
            (&self.ac_ci, &self.ac_ci_ids),
        ] {
            let Some(ac) = ac else { continue };
            for matched in ac.find_overlapping_iter(line) {
                hits[ids[matched.pattern().as_usize()]] = true;
            }
        }

        if let Some(set) = &self.re_set {
            for pattern in set.matches(line).iter() {
                hits[self.re_ids[pattern]] = true;
            }
        }

        let mut hit_include = false;
        for (index, hit) in hits.iter().copied().enumerate() {
            if !hit {
                continue;
            }
            if self.filters[index].excluding {
                return false;
            }
            hit_include = true;
        }
        !self.has_include || hit_include
    }

    /// 渲染路径。同时给出可见性、行级样式、以及字段模式的命中区间。
    ///
    /// `spans` 只装**字段模式**过滤器的命中；行模式不需要逐字区间。
    /// 返回前已经用 [`flatten_spans`] 拍平成互不重叠的有序区间。
    pub fn analyze(&self, line: &[u8], spans: &mut Vec<Span>) -> Verdict {
        spans.clear();
        if self.is_noop() {
            return Verdict {
                visible: true,
                line_filter: None,
            };
        }

        let mut hit_include = false;
        let mut excluded = false;
        let mut line_filter: Option<usize> = None;

        let mut note = |f: usize, range: Option<(usize, usize)>, spans: &mut Vec<Span>| {
            let spec = &self.filters[f];
            if spec.excluding {
                excluded = true;
                return;
            }
            hit_include = true;
            if spec.mode == HighlightMode::Line
                && (!spec.regex || spec.regex_highlight.is_full_match())
            {
                // 下标越小优先级越高
                line_filter = Some(line_filter.map_or(f, |cur| cur.min(f)));
            } else if let Some((start, end)) = range.filter(|(start, end)| start < end) {
                spans.push(Span {
                    filter: f,
                    start,
                    end,
                });
            }
        };

        for (ac, ids) in [
            (&self.ac_cs, &self.ac_cs_ids),
            (&self.ac_ci, &self.ac_ci_ids),
        ] {
            let Some(ac) = ac else { continue };
            for m in ac.find_overlapping_iter(line) {
                note(
                    ids[m.pattern().as_usize()],
                    Some((m.start(), m.end())),
                    spans,
                );
            }
        }

        if let Some(set) = &self.re_set {
            let hits = set.matches(line);
            if hits.matched_any() {
                // re_each、re_ids、RegexSet 的模式三者同序，下标可以直接对上。
                for (k, (f, re, paint)) in self.re_each.iter().enumerate() {
                    if !hits.matched(k) {
                        continue;
                    }
                    // Visibility is independent of whether the selected spans exist.
                    note(*f, None, spans);
                    let spec = &self.filters[*f];
                    if spec.excluding {
                        continue;
                    }
                    match paint {
                        RegexPaint::Captures(indices) => {
                            for matched in re.captures_iter(line) {
                                for group in indices.iter().filter_map(|&index| matched.get(index))
                                {
                                    note(*f, Some((group.start(), group.end())), spans);
                                }
                            }
                        }
                        RegexPaint::Numbers(extractor, indices) => {
                            for matched in re.find_iter(line) {
                                let start = matched.start();
                                let mut numbers = extractor.find_iter(&line[start..matched.end()]);
                                let mut previous = 0;
                                for &index in indices {
                                    // Sorted, unique, one-based ordinals. Stop after the last
                                    // requested number or when this match runs out of numbers.
                                    let Some(number) = numbers.nth(index - previous - 1) else {
                                        break;
                                    };
                                    note(
                                        *f,
                                        Some((start + number.start(), start + number.end())),
                                        spans,
                                    );
                                    previous = index;
                                }
                            }
                        }
                        RegexPaint::FullMatch if spec.mode == HighlightMode::Field => {
                            for m in re.find_iter(line) {
                                note(*f, Some((m.start(), m.end())), spans);
                            }
                        }
                        RegexPaint::FullMatch | RegexPaint::Invalid => {}
                    }
                }
            }
        }

        if excluded {
            spans.clear();
            return Verdict {
                visible: false,
                line_filter: None,
            };
        }

        let visible = !self.has_include || hit_include;
        if !visible {
            spans.clear();
        } else {
            flatten_spans(spans);
        }
        Verdict {
            visible,
            line_filter,
        }
    }
}

/// 把可能重叠的命中区间拍平成互不重叠、按 `start` 升序的序列。
///
/// 冲突规则：先开始的赢；同起点则过滤器下标小的（列表里靠前的）赢。
/// 被压住的区间会被裁掉左半段，整段被盖住就丢弃。
pub fn flatten_spans(spans: &mut Vec<Span>) {
    if spans.len() < 2 {
        return;
    }
    // 同起点时下标小的优先；同起点同下标时长的优先。
    spans.sort_unstable_by(|a, b| {
        a.start
            .cmp(&b.start)
            .then(a.filter.cmp(&b.filter))
            .then(b.end.cmp(&a.end))
    });

    let mut cursor = 0usize;
    let mut w = 0usize;
    for r in 0..spans.len() {
        let mut s = spans[r];
        if s.end <= cursor {
            continue;
        }
        s.start = s.start.max(cursor);
        cursor = s.end;
        spans[w] = s;
        w += 1;
    }
    spans.truncate(w);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lit(text: &str) -> FilterSpec {
        FilterSpec {
            text: text.to_string(),
            ..Default::default()
        }
    }

    fn set(filters: Vec<FilterSpec>) -> MatcherSet {
        MatcherSet::new(filters, Encoding::Utf8).unwrap()
    }

    #[test]
    fn no_filters_shows_everything() {
        let m = set(vec![]);
        assert!(m.is_noop());
        assert!(m.is_visible(b"anything"));
    }

    #[test]
    fn disabled_filter_is_ignored() {
        let m = set(vec![FilterSpec {
            enabled: false,
            ..lit("Magic:")
        }]);
        assert!(m.is_noop());
        assert!(m.is_visible(b"no magic here"));
    }

    #[test]
    fn include_only() {
        let m = set(vec![lit("Magic:")]);
        assert!(m.is_visible(b"[AE] Magic: 42"));
        assert!(!m.is_visible(b"[AE] nothing"));
    }

    #[test]
    fn case_insensitive_by_default() {
        let m = set(vec![lit("magic:")]);
        assert!(m.is_visible(b"MAGIC: 1"));

        let m = set(vec![FilterSpec {
            case_sensitive: true,
            ..lit("magic:")
        }]);
        assert!(!m.is_visible(b"MAGIC: 1"));
    }

    #[test]
    fn exclude_wins_over_include() {
        let m = set(vec![
            lit("ae"),
            FilterSpec {
                excluding: true,
                ..lit("noise")
            },
        ]);
        assert!(m.is_visible(b"ae flow"));
        assert!(!m.is_visible(b"ae flow with noise"));
    }

    #[test]
    fn exclude_only_hides_matching_and_keeps_rest() {
        let m = set(vec![FilterSpec {
            excluding: true,
            ..lit("noise")
        }]);
        assert!(m.is_visible(b"clean line"));
        assert!(!m.is_visible(b"has noise"));
    }

    #[test]
    fn matching_filters_reports_each_filter_once_per_line() {
        let m = set(vec![
            lit("alpha"),
            lit("beta"),
            FilterSpec {
                excluding: true,
                ..lit("noise")
            },
        ]);
        let mut hits = Vec::new();

        assert!(m.matching_filters(b"alpha alpha beta", &mut hits));
        assert_eq!(hits, vec![true, true, false]);
        assert!(!m.matching_filters(b"alpha noise", &mut hits));
        assert_eq!(hits, vec![true, false, true]);
    }

    /// 回归：非重叠的 leftmost 语义会让 "bcd" 被 "abc" 吃掉。
    #[test]
    fn overlapping_patterns_all_reported() {
        let m = set(vec![
            lit("abc"),
            FilterSpec {
                excluding: true,
                ..lit("bcd")
            },
        ]);
        assert!(!m.is_visible(b"xxabcdxx"), "重叠的 exclude 模式被漏掉了");
    }

    #[test]
    fn regex_filter() {
        let m = set(vec![FilterSpec {
            regex: true,
            ..lit(r"Magic:\s*\d+")
        }]);
        assert!(m.is_visible(b"Magic:  1234"));
        assert!(!m.is_visible(b"Magic: abc"));
    }

    #[test]
    fn capture_highlight_skips_unmatched_optional_and_empty_groups() {
        let matcher = set(vec![FilterSpec {
            regex: true,
            regex_highlight: RegexHighlight::CaptureName("value".into()),
            ..lit(r"ABC(?:=(?<value>\d*))?")
        }]);
        let line = b"ABC ABC= ABC=42";
        let mut spans = Vec::new();
        for raw in [b"ABC".as_slice(), b"ABC="] {
            assert!(matcher.analyze(raw, &mut spans).visible);
            assert!(spans.is_empty());
        }
        assert!(matcher.analyze(line, &mut spans).visible);
        assert_eq!(
            spans,
            vec![Span {
                filter: 0,
                start: 13,
                end: 15
            }]
        );
    }

    #[test]
    fn capture_target_validates_even_when_rule_is_disabled() {
        let mut rule = FilterSpec {
            enabled: false,
            regex: true,
            ..lit(r"x=(?<value>\d+)")
        };
        for selector in ["", "1", "value"] {
            rule.regex_highlight = RegexHighlight::from_group(selector);
            assert!(rule.validate_regex_highlight().unwrap(), "{selector}");
        }
        for selector in ["0", "2", "Value", "missing", "184467440737095516160"] {
            rule.regex_highlight = RegexHighlight::from_group(selector);
            assert!(!rule.validate_regex_highlight().unwrap(), "{selector}");
        }
        rule.enabled = true;
        let matcher = set(vec![rule.clone()]);
        let mut spans = Vec::new();
        assert!(matcher.analyze(b"x=12", &mut spans).visible);
        assert!(
            spans.is_empty(),
            "Invalid imported targets must not paint a fallback"
        );
        rule.text = "(".into();
        assert!(rule.validate_regex_highlight().is_err());
    }

    #[test]
    fn multiple_capture_highlights_accept_commas_spaces_and_names() {
        let line = b"x=12/23/34 x=45/56/67";
        for selector in ["1,3", "1 3", "1, 3", "1，3", "3 1 1 third", "first,third"] {
            let rule = FilterSpec {
                regex: true,
                regex_highlight: RegexHighlight::from_group(selector),
                ..lit(r"x=(?<first>\d+)/(\d+)/(?<third>\d+)")
            };
            assert!(rule.validate_regex_highlight().unwrap(), "{selector}");
            let mut spans = Vec::new();
            let verdict = set(vec![rule]).analyze(line, &mut spans);
            assert!(verdict.visible);
            assert!(verdict.line_filter.is_none());
            let highlighted: Vec<_> = spans.iter().map(|s| &line[s.start..s.end]).collect();
            assert_eq!(highlighted, [b"12", b"34", b"45", b"67"], "{selector}");
        }
    }

    #[test]
    fn example_with_one_capture_rejects_group_three() {
        let rule = FilterSpec {
            regex: true,
            regex_highlight: RegexHighlight::from_group("1,3"),
            ..lit(r"CWV/CWR/CWS:\d+/\d+/(\d+)")
        };
        assert_eq!(rule.regex_capture_count().unwrap(), 1);
        assert!(!rule.validate_regex_highlight().unwrap());
    }

    #[test]
    fn match_numbers_need_no_groups_and_only_paint_within_each_match() {
        let line = "前缀 99 CWV/CWR/CWS:576/577/520 CWV/CWR/CWS:521/578/1000 EvIdx:1349 520";
        for selector in ["1,3", "1 3", "1，3", "3,1 1"] {
            let rule = FilterSpec {
                regex: true,
                regex_highlight: RegexHighlight::from_numbers(selector),
                ..lit(r"CWV/CWR/CWS:\d+/\d+/\d+")
            };
            assert_eq!(rule.regex_capture_count().unwrap(), 0);
            assert!(rule.validate_regex_highlight().unwrap(), "{selector}");
            let mut spans = Vec::new();
            let verdict = set(vec![rule]).analyze(line.as_bytes(), &mut spans);
            assert!(verdict.visible);
            assert_eq!(verdict.line_filter, None);
            let highlighted: Vec<_> = spans.iter().map(|s| &line[s.start..s.end]).collect();
            assert_eq!(highlighted, ["576", "520", "521", "1000"], "{selector}");
            assert_eq!(spans[1].start, line.find("520").unwrap());
        }
    }

    #[test]
    fn match_numbers_include_sign_fraction_and_exponent_and_skip_missing_positions() {
        let rule = FilterSpec {
            regex: true,
            regex_highlight: RegexHighlight::from_numbers("1,3,99"),
            ..lit(r"x=[^ ]*")
        };
        let line = "x=-12/+3.5/-0.56e-7 x=+.4E+2 x= x=8/2/1000";
        assert!(rule.validate_regex_highlight().unwrap());
        let mut spans = Vec::new();
        let matcher = set(vec![rule]);
        assert!(matcher.analyze(line.as_bytes(), &mut spans).visible);
        let highlighted: Vec<_> = spans.iter().map(|s| &line[s.start..s.end]).collect();
        assert_eq!(highlighted, ["-12", "-0.56e-7", "+.4E+2", "8", "1000"]);
        assert!(matcher.analyze(b"x=", &mut spans).visible);
        assert!(spans.is_empty());
    }

    #[test]
    fn match_numbers_validate_only_positive_ordinals_and_do_not_fall_back() {
        for selector in [
            "",
            "0",
            "-1",
            "+1",
            "1,",
            "1,,3",
            "1, name",
            "1.3",
            "184467440737095516160",
        ] {
            let rule = FilterSpec {
                enabled: false,
                regex: true,
                regex_highlight: RegexHighlight::from_numbers(selector),
                ..lit(r"x=\d+")
            };
            assert!(!rule.validate_regex_highlight().unwrap(), "{selector}");
            let mut spans = Vec::new();
            assert!(
                set(vec![FilterSpec {
                    enabled: true,
                    ..rule
                }])
                .analyze(b"x=12", &mut spans)
                .visible
            );
            assert!(spans.is_empty(), "{selector}");
        }
    }

    #[test]
    fn multiple_capture_highlights_reject_invalid_entries_and_skip_absent_captures() {
        let rule = FilterSpec {
            regex: true,
            regex_highlight: RegexHighlight::from_group("1 3"),
            ..lit(r"x=(\d+)(?:(/)(\d*))?")
        };
        let line = b"x=12/34 x=56/ x=78";
        let mut spans = Vec::new();
        let matcher = set(vec![rule.clone()]);
        assert!(matcher.analyze(line, &mut spans).visible);
        let highlighted: Vec<_> = spans.iter().map(|s| &line[s.start..s.end]).collect();
        assert_eq!(highlighted, [b"12", b"34", b"56", b"78"]);

        for selector in ["1,4", "0 3", "1,missing", "1,,3", ",", "1,"] {
            let bad = FilterSpec {
                regex_highlight: RegexHighlight::from_group(selector),
                ..rule.clone()
            };
            assert!(!bad.validate_regex_highlight().unwrap(), "{selector}");
            assert!(set(vec![bad]).analyze(line, &mut spans).visible);
            assert!(spans.is_empty(), "{selector}");
        }
    }

    #[test]
    fn capture_highlight_uses_existing_overlap_priority() {
        let matcher = set(vec![
            FilterSpec {
                regex: true,
                regex_highlight: RegexHighlight::CaptureIndex(1),
                ..lit(r"x=(12)")
            },
            FilterSpec {
                mode: HighlightMode::Field,
                ..lit("123")
            },
        ]);
        let mut spans = Vec::new();
        matcher.analyze(b"x=123", &mut spans);
        assert_eq!(
            spans,
            vec![
                Span {
                    filter: 0,
                    start: 2,
                    end: 4
                },
                Span {
                    filter: 1,
                    start: 4,
                    end: 5
                },
            ]
        );
    }

    #[test]
    fn analyze_field_mode_yields_spans() {
        let m = set(vec![FilterSpec {
            mode: HighlightMode::Field,
            ..lit("Magic:")
        }]);
        let mut spans = Vec::new();
        let v = m.analyze(b"[AE] Magic: 42", &mut spans);
        assert!(v.visible);
        assert_eq!(v.line_filter, None);
        assert_eq!(
            spans,
            vec![Span {
                filter: 0,
                start: 5,
                end: 11
            }]
        );
    }

    #[test]
    fn analyze_line_mode_yields_no_spans() {
        let m = set(vec![lit("Magic:")]);
        let mut spans = Vec::new();
        let v = m.analyze(b"[AE] Magic: 42", &mut spans);
        assert!(v.visible);
        assert_eq!(v.line_filter, Some(0));
        assert!(spans.is_empty());
    }

    #[test]
    fn line_mode_priority_is_list_order() {
        let m = set(vec![lit("beta"), lit("alpha")]);
        let mut spans = Vec::new();
        let v = m.analyze(b"alpha beta", &mut spans);
        assert_eq!(v.line_filter, Some(0), "靠前的过滤器优先");
    }

    #[test]
    fn flatten_resolves_overlap_by_priority() {
        let mut s = vec![
            Span {
                filter: 1,
                start: 2,
                end: 8,
            },
            Span {
                filter: 0,
                start: 0,
                end: 5,
            },
        ];
        flatten_spans(&mut s);
        assert_eq!(
            s,
            vec![
                Span {
                    filter: 0,
                    start: 0,
                    end: 5
                },
                Span {
                    filter: 1,
                    start: 5,
                    end: 8
                },
            ]
        );
    }

    #[test]
    fn flatten_drops_fully_covered() {
        let mut s = vec![
            Span {
                filter: 0,
                start: 0,
                end: 10,
            },
            Span {
                filter: 1,
                start: 3,
                end: 6,
            },
        ];
        flatten_spans(&mut s);
        assert_eq!(
            s,
            vec![Span {
                filter: 0,
                start: 0,
                end: 10
            }]
        );
    }

    #[test]
    fn gb18030_pattern_matches_gb18030_bytes() {
        let (hay, _, _) = encoding_rs::GB18030.encode("曝光表 AEtable");
        let m = MatcherSet::new(vec![lit("曝光表")], Encoding::Gb18030).unwrap();
        assert!(m.is_visible(&hay));

        // 用 UTF-8 编的关键字去打 GB18030 的干草堆，必然不中
        let m = MatcherSet::new(vec![lit("曝光表")], Encoding::Utf8).unwrap();
        assert!(!m.is_visible(&hay));
    }

    #[test]
    fn big5_pattern_matches_big5_bytes() {
        let (hay, _, had_errors) = encoding_rs::BIG5.encode("繁體日誌 AEtable");
        assert!(!had_errors);

        let m = MatcherSet::new(vec![lit("繁體日誌")], Encoding::Big5).unwrap();
        assert!(m.is_visible(&hay));
    }
}
