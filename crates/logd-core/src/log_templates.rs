//! Full-file, bounded-memory mining of frequent numeric log patterns.

use std::collections::HashMap;

use memchr::{memchr, memrchr};

use crate::{logline, Encoding, FileSource, MatcherSet, Progress};

const WILD: &str = "<*>";
const SCAN_CHUNK: usize = 64 * 1024;
const MAX_CANDIDATES: usize = 4096;
const MAX_LINE_BYTES: usize = 16 * 1024;
const MAX_PREVIEW_BYTES: usize = 1024;
pub const TEMPLATE_HIT_PAGE_SIZE: usize = 64;

#[derive(Debug, PartialEq, Eq)]
pub struct LogTemplate {
    pub tag: Option<String>,
    pub template: String,
    pub count: u64,
    /// Zero-based original file coordinates, not filtered-view positions.
    pub first_line: u64,
    pub last_line: u64,
    pub samples: Vec<u64>,
    first_cursor: TemplateHitCursor,
}

impl LogTemplate {
    pub fn first_cursor(&self) -> TemplateHitCursor {
        self.first_cursor
    }
}

/// Boundary of a physical line in the report's source snapshot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TemplateHitCursor {
    line: u64,
    byte: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub struct TemplateHit {
    pub line: u64,
    pub preview: String,
    /// Start of this line; a backward scan starts just before it.
    pub before: TemplateHitCursor,
    /// Start of the following line; a forward scan includes it.
    pub after: TemplateHitCursor,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct LogTemplateReport {
    pub templates: Vec<LogTemplate>,
    pub scanned_bytes: u64,
    pub scanned_lines: u64,
    pub analyzed_lines: u64,
    pub truncated_lines: u64,
    /// If set, smaller counts are exact when shown, but some such patterns may be omitted.
    pub guaranteed_min_count: Option<u64>,
}

#[derive(Default)]
struct Hits {
    count: u64,
    samples: [u64; 3],
    first_cursor: TemplateHitCursor,
}

impl Hits {
    fn record(&mut self, cursor: TemplateHitCursor) {
        if self.count == 0 {
            self.first_cursor = cursor;
        }
        let slot = self.count.min(2) as usize;
        self.samples[slot] = cursor.line;
        self.count += 1;
    }

    fn row(self, key: &str) -> Option<LogTemplate> {
        if self.count < 2 {
            return None;
        }
        let (tag, template) = key.split_once('\0')?;
        let samples = &self.samples[..self.count.min(3) as usize];
        Some(LogTemplate {
            tag: (!tag.is_empty()).then(|| tag.to_owned()),
            template: template.to_owned(),
            count: self.count,
            first_line: samples[0],
            last_line: *samples.last()?,
            samples: samples.to_vec(),
            first_cursor: self.first_cursor,
        })
    }
}

struct Candidate {
    votes: u64,
    hits: Hits,
}

/// Matches the recorder's M-prefixed hex sequence before normal logcat threadtime.
/// Only strip it if the remaining bytes actually parse as a logcat header.
fn logcat_slice(line: &[u8]) -> Option<(logline::LogLine, &[u8])> {
    if let Some(parsed) = logline::parse(line) {
        return Some((parsed, line));
    }
    if !matches!(line.first(), Some(b'M' | b'm')) {
        return None;
    }
    let end = line.iter().take(18).position(u8::is_ascii_whitespace)?;
    if !(7..=17).contains(&end) || !line[1..end].iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let payload = line[end..].trim_ascii_start();
    logline::parse(payload).map(|parsed| (parsed, payload))
}

fn protected_value(key: &str) -> bool {
    [
        "error",
        "err",
        "errno",
        "error_code",
        "errorcode",
        "error_type",
        "status_code",
        "exit_code",
    ]
    .iter()
    .any(|name| key.eq_ignore_ascii_case(name))
}

fn variable_boundary(prev: Option<u8>) -> bool {
    prev.is_none_or(|b| b.is_ascii() && !b.is_ascii_alphanumeric())
}

fn digits(bytes: &[u8], mut end: usize, test: fn(&u8) -> bool) -> usize {
    while bytes.get(end).is_some_and(test) {
        end += 1;
    }
    end
}

fn bare_hex_end(bytes: &[u8], start: usize) -> Option<usize> {
    let end = digits(bytes, start, u8::is_ascii_hexdigit);
    let value = &bytes[start..end];
    (value.len() >= 6
        && value.iter().any(u8::is_ascii_digit)
        && value.iter().any(u8::is_ascii_alphabetic)
        && variable_boundary(bytes.get(end).copied()))
    .then_some(end)
}

fn number_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    if matches!(bytes.get(i), Some(b'+' | b'-')) {
        i += 1;
    }
    if bytes.get(i) == Some(&b'0') && matches!(bytes.get(i + 1), Some(b'x' | b'X')) {
        let end = digits(bytes, i + 2, u8::is_ascii_hexdigit);
        return (end > i + 2 && variable_boundary(bytes.get(end).copied())).then_some(end);
    }
    if bytes.get(i).is_some_and(u8::is_ascii_digit) {
        if let Some(end) = bare_hex_end(bytes, i) {
            // Keep scientific notation on the decimal path so 100e12 and 1e2 agree.
            if !bytes[i..end]
                .iter()
                .position(|b| matches!(b, b'e' | b'E'))
                .is_some_and(|j| {
                    j != 0
                        && bytes[i..i + j].iter().all(u8::is_ascii_digit)
                        && !bytes[i + j + 1..end].is_empty()
                        && bytes[i + j + 1..end].iter().all(u8::is_ascii_digit)
                })
            {
                return Some(end);
            }
        }
    }
    let int = digits(bytes, i, u8::is_ascii_digit);
    let mut end = int;
    if bytes.get(end) == Some(&b'.') && bytes.get(end + 1).is_some_and(u8::is_ascii_digit) {
        end = digits(bytes, end + 1, u8::is_ascii_digit);
    }
    if end == i {
        return None;
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let exp = end + 1 + usize::from(matches!(bytes.get(end + 1), Some(b'+' | b'-')));
        let exp_end = digits(bytes, exp, u8::is_ascii_digit);
        if exp_end > exp {
            end = exp_end;
        }
    }
    if variable_boundary(bytes.get(end).copied()) {
        return Some(end);
    }
    let mut unit_end = end;
    while bytes.get(unit_end).is_some_and(u8::is_ascii_alphabetic) {
        unit_end += 1;
    }
    (variable_boundary(bytes.get(unit_end).copied())
        && matches!(
            &bytes[end..unit_end],
            b"ns"
                | b"us"
                | b"ms"
                | b"s"
                | b"Hz"
                | b"kHz"
                | b"MHz"
                | b"fps"
                | b"B"
                | b"KB"
                | b"MB"
                | b"GB"
                | b"KiB"
                | b"MiB"
                | b"GiB"
                | b"px"
                | b"x"
        ))
    .then_some(end)
}

fn normalize_word(word: &str, literal: bool, out: &mut String) {
    if literal || !word.bytes().any(|b| b.is_ascii_digit()) {
        out.push_str(word);
        return;
    }
    let bytes = word.as_bytes();
    let mut i = 0;
    let mut written = 0;
    while i < bytes.len() {
        let prev = i.checked_sub(1).map(|j| bytes[j]);
        let current = bytes[i];
        let number = if !variable_boundary(prev) {
            None
        } else if current.is_ascii_digit() || matches!(current, b'+' | b'-' | b'.') {
            number_end(bytes, i)
        } else if prev == Some(b'=') && current.is_ascii_hexdigit() {
            bare_hex_end(bytes, i)
        } else {
            None
        };
        if let Some(end) = number {
            out.push_str(&word[written..i]);
            out.push_str(WILD);
            i = end;
            written = end;
        } else {
            i += 1;
        }
    }
    out.push_str(&word[written..]);
}

fn signature(raw: &[u8], encoding: Encoding, clipped: bool, out: &mut String) -> bool {
    let (tag, message) = match logcat_slice(raw) {
        Some((header, payload)) => (header.tag_bytes(payload), header.message_bytes(payload)),
        None => (&[][..], raw),
    };
    let text = encoding.decode_bytes(message);
    let mut words = text.split_whitespace();
    let Some(first) = words.next() else {
        return false;
    };
    out.clear();
    let tag = encoding.decode_bytes(tag);
    if tag.contains('\0') {
        out.push_str(&tag.replace('\0', "\u{fffd}"));
    } else {
        out.push_str(&tag);
    }
    out.push('\0');
    let mut protect_next = false;
    for (index, word) in std::iter::once(first).chain(words).enumerate() {
        if index != 0 {
            out.push(' ');
        }
        let pair = word.split_once(['=', ':']);
        let protected =
            pair.is_some_and(|(key, _)| protected_value(key.trim_start_matches(['[', '(', '{'])));
        normalize_word(word, protect_next || protected, out);
        protect_next = pair.is_some_and(|(_, value)| protected && value.is_empty())
            || (protected_value(word) || (protect_next && matches!(word, "=" | ":")));
    }
    if clipped {
        out.push_str(" …");
    }
    true
}

fn line_signature(raw: &[u8], encoding: Encoding, matcher: &MatcherSet, key: &mut String) -> bool {
    if raw.is_empty() || (!matcher.is_noop() && !matcher.is_visible(raw)) {
        return false;
    }
    let clipped = raw.len() > MAX_LINE_BYTES;
    signature(
        &raw[..raw.len().min(MAX_LINE_BYTES)],
        encoding,
        clipped,
        key,
    )
}

fn forward_line(data: &[u8], start: usize, progress: &Progress) -> Option<(usize, usize)> {
    let mut cursor = start;
    while cursor < data.len() && !progress.is_cancelled() {
        let until = (cursor + SCAN_CHUNK).min(data.len());
        if let Some(relative) = memchr(b'\n', &data[cursor..until]) {
            let end = cursor + relative;
            return Some((end, end + 1));
        }
        cursor = until;
        if cursor == data.len() {
            return Some((cursor, cursor));
        }
    }
    None
}

fn backward_line(
    data: &[u8],
    bom: usize,
    boundary: usize,
    progress: &Progress,
) -> Option<(usize, usize)> {
    if boundary <= bom || boundary > data.len() {
        return None;
    }
    let end = boundary - usize::from(data[boundary - 1] == b'\n');
    let mut cursor = end;
    while cursor > bom && !progress.is_cancelled() {
        let lower = cursor.saturating_sub(SCAN_CHUNK).max(bom);
        if let Some(relative) = memrchr(b'\n', &data[lower..cursor]) {
            return Some((lower + relative + 1, end));
        }
        cursor = lower;
    }
    (cursor == bom).then_some((bom, end))
}

/// Read one page of exact hits, reusing the mining rules and the same effective filters.
/// No index or retained list of all hit positions is needed for forward/backward paging.
pub fn read_template_hits(
    source: &FileSource,
    encoding: Encoding,
    matcher: &MatcherSet,
    template: &LogTemplate,
    cursor: TemplateHitCursor,
    backward: bool,
    progress: &Progress,
) -> Option<Vec<TemplateHit>> {
    read_hits(
        source.data(),
        source.bom_len(),
        encoding,
        matcher,
        template,
        cursor,
        backward,
        progress,
    )
}

fn read_hits(
    data: &[u8],
    bom: usize,
    encoding: Encoding,
    matcher: &MatcherSet,
    template: &LogTemplate,
    mut cursor: TemplateHitCursor,
    backward: bool,
    progress: &Progress,
) -> Option<Vec<TemplateHit>> {
    let mut key = String::new();
    let mut hits = Vec::with_capacity(TEMPLATE_HIT_PAGE_SIZE);
    while !progress.is_cancelled() && hits.len() < TEMPLATE_HIT_PAGE_SIZE {
        let (line, start, end, next) = if backward {
            let Some(line) = cursor.line.checked_sub(1) else {
                break;
            };
            if line < template.first_line {
                break;
            }
            let (start, end) = backward_line(data, bom, cursor.byte, progress)?;
            (line, start, end, cursor.byte)
        } else {
            if cursor.line > template.last_line || cursor.byte >= data.len() {
                break;
            }
            let (end, next) = forward_line(data, cursor.byte, progress)?;
            (cursor.line, cursor.byte, end, next)
        };
        let before = TemplateHitCursor { line, byte: start };
        let after = TemplateHitCursor {
            line: line + 1,
            byte: next,
        };
        cursor = if backward { before } else { after };
        let raw = &data[start..end];
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        if line_signature(raw, encoding, matcher, &mut key)
            && key.split_once('\0')
                == Some((
                    template.tag.as_deref().unwrap_or_default(),
                    template.template.as_str(),
                ))
        {
            let mut preview = encoding
                .decode_bytes(&raw[..raw.len().min(MAX_PREVIEW_BYTES)])
                .into_owned();
            if raw.len() > MAX_PREVIEW_BYTES {
                preview.push_str(" …");
            }
            hits.push(TemplateHit {
                line,
                preview,
                before,
                after,
            });
        }
    }
    if backward {
        hits.reverse();
    }
    (!progress.is_cancelled()).then_some(hits)
}

#[derive(Default)]
struct Coverage {
    lines: u64,
    analyzed: u64,
    truncated: u64,
}

/// Read each physical row, including the last row without a newline. Check cancellation
/// between chunks too, so a huge line never monopolizes a worker or gets copied in full.
fn scan(
    data: &[u8],
    bom: usize,
    encoding: Encoding,
    matcher: &MatcherSet,
    progress: &Progress,
    mut visit: impl FnMut(&str, TemplateHitCursor),
) -> Option<Coverage> {
    let mut coverage = Coverage::default();
    let mut cursor = bom.min(data.len());
    let mut pending = cursor;
    let mut key = String::new();
    while cursor < data.len() {
        if progress.is_cancelled() {
            return None;
        }
        let start = cursor;
        let (end, next) = forward_line(data, start, progress)?;
        cursor = next;
        pending += cursor - start;
        if pending >= SCAN_CHUNK {
            progress.add(pending as u64);
            pending = 0;
        }
        let row = coverage.lines;
        coverage.lines += 1;
        let raw = &data[start..end];
        let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
        if line_signature(raw, encoding, matcher, &mut key) {
            coverage.analyzed += 1;
            coverage.truncated += u64::from(raw.len() > MAX_LINE_BYTES);
            visit(
                &key,
                TemplateHitCursor {
                    line: row,
                    byte: start,
                },
            );
        }
    }
    progress.add(pending as u64);
    (!progress.is_cancelled()).then_some(coverage)
}

/// Mines the entire active source on a worker, with at most MAX_CANDIDATES live keys.
/// Returns None on cancellation. Candidate counts and row references in the report are exact
/// for the displayed canonical patterns, not estimated by the heavy-hitter counter.
pub fn mine_log_templates(
    source: &FileSource,
    encoding: Encoding,
    matcher: &MatcherSet,
    progress: &Progress,
) -> Option<LogTemplateReport> {
    mine(
        source.data(),
        source.bom_len(),
        encoding,
        matcher,
        progress,
        MAX_CANDIDATES,
    )
}

fn mine(
    data: &[u8],
    bom: usize,
    encoding: Encoding,
    matcher: &MatcherSet,
    progress: &Progress,
    capacity: usize,
) -> Option<LogTemplateReport> {
    let mut candidates: HashMap<Box<str>, Candidate> = HashMap::new();
    let mut reductions = 0u64;
    progress.set_total((data.len() as u64).saturating_mul(2));
    let coverage = scan(data, bom, encoding, matcher, progress, |key, line| {
        if let Some(candidate) = candidates.get_mut(key) {
            candidate.votes += 1;
            candidate.hits.record(line);
        } else if candidates.len() < capacity {
            let mut hits = Hits::default();
            hits.record(line);
            candidates.insert(key.into(), Candidate { votes: 1, hits });
        } else {
            // Misra–Gries: bounded distinct keys, without stopping at the first flood of noise.
            reductions += 1;
            candidates.retain(|_, candidate| {
                candidate.votes -= 1;
                candidate.votes != 0
            });
        }
    })?;
    if reductions != 0 && !candidates.is_empty() {
        for candidate in candidates.values_mut() {
            candidate.hits = Hits::default();
        }
        scan(data, bom, encoding, matcher, progress, |key, line| {
            if let Some(candidate) = candidates.get_mut(key) {
                candidate.hits.record(line);
            }
        })?;
    } else {
        progress.set_total(data.len() as u64);
    }
    let mut templates: Vec<_> = candidates
        .into_iter()
        .filter_map(|(key, candidate)| candidate.hits.row(&key))
        .collect();
    templates.sort_unstable_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.tag.cmp(&b.tag))
            .then_with(|| a.template.cmp(&b.template))
            .then_with(|| a.first_line.cmp(&b.first_line))
    });
    (!progress.is_cancelled()).then_some(LogTemplateReport {
        templates,
        scanned_bytes: data.len() as u64,
        scanned_lines: coverage.lines,
        analyzed_lines: coverage.analyzed,
        truncated_lines: coverage.truncated,
        guaranteed_min_count: (reductions != 0).then_some(reductions + 1),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FilterSpec;

    const AE: &[u8] = include_bytes!("../tests/fixtures/log_templates/ae.log.fixture");
    const SEQUENCED: &[u8] =
        include_bytes!("../tests/fixtures/log_templates/sequenced.log.fixture");

    fn run(data: &[u8], capacity: usize, filters: Vec<FilterSpec>) -> LogTemplateReport {
        let matcher = MatcherSet::new(filters, Encoding::Utf8).unwrap();
        mine(
            data,
            0,
            Encoding::Utf8,
            &matcher,
            &Progress::default(),
            capacity,
        )
        .unwrap()
    }

    #[test]
    fn ae_repeat_patterns_keep_tags_status_and_errors_separate() {
        let result = run(AE, MAX_CANDIDATES, vec![]);
        assert_eq!(result, run(AE, MAX_CANDIDATES, vec![]));
        assert_eq!(result.analyzed_lines, 9);
        assert_eq!(result.templates.len(), 2);
        let ae = result
            .templates
            .iter()
            .find(|row| row.tag.as_deref() == Some("AeAlgo"))
            .unwrap();
        assert_eq!(
            ae.template,
            "ae_update frame=<*> exp=<*> gain=<*> state=CONVERGED"
        );
        assert_eq!(
            (ae.first_line, ae.last_line, ae.samples.as_slice()),
            (0, 1, &[0, 1][..])
        );
        assert!(result
            .templates
            .iter()
            .any(|row| row.tag.is_none() && row.template == "plain buffered value <*> items"));
    }

    #[test]
    fn recognizes_recorder_prefix_and_masks_vendor_numeric_values() {
        let result = run(SEQUENCED, MAX_CANDIDATES, vec![]);
        assert_eq!(
            (
                result.scanned_lines,
                result.analyzed_lines,
                result.templates.len()
            ),
            (9, 9, 3)
        );
        let row = &result.templates[0];
        assert_eq!(row.tag.as_deref(), Some("MI-SF"));
        assert_eq!(
            row.template,
            "updateScene: module = <*> (fps_switch_reason), value = <*>, pkg = reason, Vrr = <*>"
        );
        assert_eq!((row.count, row.first_line, row.last_line), (3, 0, 8));
        assert!(result
            .templates
            .iter()
            .any(|row| row.tag.as_deref() == Some("mali_gralloc")
                && row.template == "register: id=<*>, handle=<*>, importpid=<*>"));
        assert!(result
            .templates
            .iter()
            .any(|row| row.tag.as_deref() == Some("SurfaceFlinger")
                && row.template == "latency=<*>ms Task#<*> Camera2 refresh=<*>Hz"));
    }

    #[test]
    fn low_frequency_noise_cannot_end_the_scan_and_retained_counts_are_exact() {
        let mut input = String::from("late_event id=1\n");
        for i in 0..10_000 {
            input.push_str(&format!("unique{i}\n"));
        }
        for i in 0..7000 {
            input.push_str(&format!("late_event id={i}\n"));
        }
        let result = run(input.as_bytes(), MAX_CANDIDATES, vec![]);
        assert_eq!(result.scanned_bytes, input.len() as u64);
        assert_eq!(result.analyzed_lines, 17_001);
        assert_eq!(result.templates.len(), 1);
        assert!(result.guaranteed_min_count.is_some());
        let row = &result.templates[0];
        assert_eq!(
            (row.count, row.samples.as_slice()),
            (7001, &[0, 10_001, 17_000][..])
        );
    }

    #[test]
    fn optional_filters_keep_original_line_numbers() {
        let filters = vec![
            FilterSpec {
                text: "AeAlgo".into(),
                enabled: true,
                ..Default::default()
            },
            FilterSpec {
                text: "SEARCHING".into(),
                enabled: true,
                excluding: true,
                ..Default::default()
            },
        ];
        let result = run(AE, MAX_CANDIDATES, filters);
        assert_eq!((result.scanned_lines, result.analyzed_lines), (9, 5));
        assert_eq!(result.templates[0].samples, [0, 1]);
    }

    #[test]
    fn hit_pages_preserve_scope_tag_and_physical_rows_in_both_directions() {
        let mut input = String::from("\u{feff}");
        let mut expected = Vec::new();
        let mut line = 0;
        for i in 0..131 {
            expected.push(line);
            input.push_str(&format!(
                "M5C6DFE 12-17 18:46:56.829 958 2616 D MI-SF : frame={i} value={i}.5"
            ));
            line += 1;
            if i < 130 {
                input.push_str(
                    "\r\nM5C6DFE 12-17 18:46:56.829 958 2616 D OtherTag : frame=10 value=1.5\r\n",
                );
                input.push_str(
                    "M5C6DFE 12-17 18:46:56.829 9999 2616 D MI-SF : frame=10 value=1.5\r\n",
                );
                input.push_str("\r\n");
                line += 3;
                if i == 63 {
                    input.push_str(&"x".repeat(SCAN_CHUNK + 10));
                    input.push('\n');
                    line += 1;
                }
            }
        }
        let data = input.as_bytes();
        let filters = vec![FilterSpec {
            text: "9999".into(),
            enabled: true,
            excluding: true,
            ..Default::default()
        }];
        let matcher = MatcherSet::new(filters, Encoding::Utf8).unwrap();
        let report = mine(
            data,
            3,
            Encoding::Utf8,
            &matcher,
            &Progress::default(),
            MAX_CANDIDATES,
        )
        .unwrap();
        let template = report
            .templates
            .iter()
            .find(|row| row.tag.as_deref() == Some("MI-SF"))
            .unwrap();
        assert_eq!(template.count, 131);
        let page = |cursor, backward| {
            read_hits(
                data,
                3,
                Encoding::Utf8,
                &matcher,
                template,
                cursor,
                backward,
                &Progress::default(),
            )
            .unwrap()
        };
        let first = page(template.first_cursor(), false);
        let second = page(first.last().unwrap().after, false);
        let last = page(second.last().unwrap().after, false);
        assert_eq!(first.len(), 64);
        assert_eq!(second.len(), 64);
        assert_eq!(last.len(), 3);
        assert_eq!(
            first
                .iter()
                .chain(&second)
                .chain(&last)
                .map(|hit| hit.line)
                .collect::<Vec<_>>(),
            expected
        );
        assert!(first[0].preview.starts_with("M5C6DFE"));
        assert!(last[2].preview.ends_with("frame=130 value=130.5"));
        assert_eq!(page(last[0].before, true), second);
        assert_eq!(page(second[0].before, true), first);
        assert!(page(first[0].before, true).is_empty());
        assert!(page(last[2].after, false).is_empty());
    }

    #[test]
    fn hit_previews_are_bounded_and_reads_can_be_cancelled() {
        let long = "x".repeat(MAX_LINE_BYTES + 1);
        let input = format!("frame=1 {long}\nframe=2 {long}");
        let report = run(input.as_bytes(), MAX_CANDIDATES, vec![]);
        let template = &report.templates[0];
        let matcher = MatcherSet::empty();
        let progress = Progress::default();
        let page = read_hits(
            input.as_bytes(),
            0,
            Encoding::Utf8,
            &matcher,
            template,
            template.first_cursor(),
            false,
            &progress,
        )
        .unwrap();
        assert_eq!(page.len(), 2);
        assert!(page[1].preview.starts_with("frame=2 "));
        assert!(page[1].preview.ends_with(" …"));
        assert!(page[1].preview.len() < MAX_PREVIEW_BYTES + 8);
        progress.cancel();
        assert!(read_hits(
            input.as_bytes(),
            0,
            Encoding::Utf8,
            &matcher,
            template,
            template.first_cursor(),
            false,
            &progress
        )
        .is_none());
    }

    #[test]
    fn no_end_newline_and_oversized_line_prefix_are_analyzed() {
        let oversize = "x".repeat(MAX_LINE_BYTES + 1);
        let data = format!("event 1\r\n{oversize}\nevent 2");
        let result = run(data.as_bytes(), MAX_CANDIDATES, vec![]);
        assert_eq!(
            (
                result.scanned_lines,
                result.analyzed_lines,
                result.truncated_lines
            ),
            (3, 3, 1)
        );
        assert_eq!(result.templates[0].samples, [0, 2]);
    }

    #[test]
    fn numbers_are_masked_without_generalizing_event_identifiers_or_error_codes() {
        let result = run(b"event x=-1.25 y=1.2e-4 Camera2 errno = 17\nevent x=2 y=3E2 Camera2 errno = 17\nevent x=2 y=3E2 Camera3 errno = 17\nevent x=2 y=3E2 Camera2 errno = 18\nevent x=SEARCHING y=3E2 Camera2 errno = 17", MAX_CANDIDATES, vec![]);
        assert_eq!(result.templates.len(), 1);
        assert_eq!(
            result.templates[0].template,
            "event x=<*> y=<*> Camera2 errno = 17"
        );
        assert_eq!(result.templates[0].count, 2);
    }

    #[test]
    fn cancelled_analysis_cannot_publish_results() {
        let progress = Progress::default();
        progress.cancel();
        let matcher = MatcherSet::new(vec![], Encoding::Utf8).unwrap();
        assert!(mine(AE, 0, Encoding::Utf8, &matcher, &progress, MAX_CANDIDATES).is_none());
    }
}
