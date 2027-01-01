//! Bounded, UI-independent chart data from a completed regex table snapshot.

use crate::regex_table::RecordTable;

pub(crate) const MAX_LINE_POINTS: usize = 2_000;
pub(crate) const MAX_BARS: usize = 100;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum ChartKind {
    #[default]
    Line,
    Bar,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) enum XChoice {
    #[default]
    Auto,
    SourceLine,
    Column(String),
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct ChartOptions {
    pub kind: ChartKind,
    pub x: XChoice,
    pub y: Option<String>,
}

#[derive(Clone, Copy)]
pub(crate) struct ChartColumns {
    pub x: Option<usize>,
    pub y: usize,
    pub filter_key: bool,
}

impl ChartOptions {
    pub(crate) fn columns(&self, columns: &[String]) -> Option<ChartColumns> {
        let find = |name: &str| columns.iter().position(|column| column == name);
        let y = self
            .y
            .as_deref()
            .and_then(find)
            .or_else(|| find("value"))
            .or_else(|| columns.iter().position(|column| column != "key"))
            .or_else(|| (!columns.is_empty()).then_some(0))?;
        let x = match &self.x {
            XChoice::Auto => find("key").filter(|&index| index != y),
            XChoice::SourceLine => None,
            XChoice::Column(name) => find(name),
        };
        Some(ChartColumns {
            x,
            y,
            filter_key: self.kind == ChartKind::Line && x == find("key") && x.is_some(),
        })
    }
}

#[derive(Debug, PartialEq)]
pub(crate) struct ChartPoint {
    pub line: u64,
    pub label: String,
    pub raw_value: String,
    pub value: f64,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct ChartData {
    pub points: Vec<ChartPoint>,
    pub valid: usize,
    pub skipped: usize,
    pub selected_key: Option<String>,
}

#[derive(Clone, Copy)]
struct Sample<'a> {
    label: &'a str,
    raw_value: &'a str,
    line: u64,
    value: f64,
}

impl From<Sample<'_>> for ChartPoint {
    fn from(sample: Sample<'_>) -> Self {
        Self {
            line: sample.line,
            label: sample.label.to_owned(),
            raw_value: sample.raw_value.to_owned(),
            value: sample.value,
        }
    }
}

/// Traverse a shared snapshot on a worker in original line order. No file IO;
/// returns None on cancellation and never retains more than the display limit.
pub(crate) fn prepare_chart(
    table: &RecordTable,
    columns: ChartColumns,
    kind: ChartKind,
    key_input: &str,
    cancelled: impl Fn() -> bool,
) -> Option<ChartData> {
    let records = || {
        table
            .rows
            .iter()
            .zip(table.source_lines.iter())
            .map(|(row, &line)| {
                let label = columns.x.and_then(|x| row.get(x)).map_or("", |s| s.trim());
                let value = row.get(columns.y).map_or("", |s| s.trim());
                (label, value, line + 1)
            })
    };
    let number = |value: &str| value.parse::<f64>().ok().filter(|value| value.is_finite());
    let mut result = ChartData::default();
    let mut samples = Vec::new();
    let limit = if kind == ChartKind::Line {
        MAX_LINE_POINTS
    } else {
        MAX_BARS
    };
    let key_input = key_input.trim();
    let mut key = (columns.filter_key && !key_input.is_empty()).then_some(key_input);
    // Resolve an automatic key before counting malformed values, including those
    // that occur before that key's first valid record.
    if columns.filter_key && key.is_none() {
        for (index, (label, value, _)) in records().enumerate() {
            if index % 4096 == 0 && cancelled() {
                return None;
            }
            if !label.is_empty() && number(value).is_some() {
                key = Some(label);
                break;
            }
        }
    }
    result.selected_key = key.map(str::to_owned);
    let sample = |(label, raw_value, line)| {
        let value = number(raw_value)?;
        if columns.x.is_some() && label == "" {
            return None;
        }
        Some(Sample {
            line,
            label,
            raw_value,
            value,
        })
    };
    for (index, record) in records().enumerate() {
        if index % 4096 == 0 && cancelled() {
            return None;
        }
        if key.is_some_and(|key| record.0 != key) {
            continue;
        }
        if let Some(point) = sample(record) {
            result.valid += 1;
            if samples.len() < limit {
                samples.push(point);
            }
        } else {
            result.skipped += 1;
        }
    }
    result.points = if result.valid <= limit {
        samples.into_iter().map(Into::into).collect()
    } else if kind == ChartKind::Line {
        let mut points = Vec::with_capacity(limit);
        let mut ordinal = 0;
        let mut bucket = None;
        let bucket_count = (limit - 2) / 2;
        for (index, record) in records().enumerate() {
            if index % 4096 == 0 && cancelled() {
                return None;
            }
            if key.is_some_and(|key| record.0 != key) {
                continue;
            }
            let Some(point) = sample(record) else {
                continue;
            };
            if ordinal == 0 {
                points.push(point.into());
            } else if ordinal == result.valid - 1 {
                if let Some(bucket) = bucket.take() {
                    push_extrema(&mut points, bucket);
                }
                points.push(point.into());
            } else {
                let group = ((ordinal - 1) as u128 * bucket_count as u128
                    / (result.valid - 2) as u128) as usize;
                match &mut bucket {
                    Some((id, min, max)) if *id == group => {
                        if point.value < min.value {
                            *min = point;
                        }
                        if point.value > max.value {
                            *max = point;
                        }
                    }
                    _ => {
                        if let Some(previous) = bucket.replace((group, point, point)) {
                            push_extrema(&mut points, previous);
                        }
                    }
                }
            }
            ordinal += 1;
        }
        points
    } else {
        // An over-limit bar chart is never a misleading partial comparison.
        Vec::new()
    };
    (!cancelled()).then_some(result)
}

fn push_extrema(points: &mut Vec<ChartPoint>, (_, min, max): (usize, Sample<'_>, Sample<'_>)) {
    if min.line == max.line {
        points.push(min.into());
    } else if min.line < max.line {
        points.extend([min.into(), max.into()]);
    } else {
        points.extend([max.into(), min.into()]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn table(rows: impl IntoIterator<Item = (u64, &'static str, String)>) -> RecordTable {
        let (lines, rows) = rows
            .into_iter()
            .map(|(line, key, value)| (line - 1, vec![key.into(), value]))
            .unzip();
        RecordTable {
            columns: vec!["key".into(), "value".into()],
            rows: Arc::new(rows),
            source_lines: Arc::new(lines),
            ..Default::default()
        }
    }

    #[test]
    fn regex_chart_selects_one_key_and_preserves_original_line_numbers() {
        let table = table([
            (5, "gain", "NaN".into()),
            (8, "gain", "2.5".into()),
            (9, "latency", "1".into()),
            (20, "gain", "inf".into()),
            (23, "gain", "".into()),
            (25, "gain", "-3e1".into()),
        ]);
        let columns = ChartOptions::default().columns(&table.columns).unwrap();
        let data = prepare_chart(&table, columns, ChartKind::Line, "", || false).unwrap();
        assert_eq!(data.selected_key.as_deref(), Some("gain"));
        assert_eq!(data.skipped, 3);
        assert_eq!(
            data.points
                .iter()
                .map(|p| (p.line, p.value))
                .collect::<Vec<_>>(),
            [(8, 2.5), (25, -30.)]
        );
        let other = prepare_chart(&table, columns, ChartKind::Line, "latency", || false).unwrap();
        assert_eq!(other.points[0].line, 9);
        assert_eq!(other.skipped, 0);
    }

    #[test]
    fn regex_chart_bars_keep_repeated_categories_and_reject_excess() {
        let fixture = |n| table((1..=n).map(|line| (line, "gain", line.to_string())));
        let options = ChartOptions {
            kind: ChartKind::Bar,
            ..Default::default()
        };
        let within = fixture(MAX_BARS as u64);
        let columns = options.columns(&within.columns).unwrap();
        let data = prepare_chart(&within, columns, options.kind, "", || false).unwrap();
        assert_eq!(data.points.len(), MAX_BARS);
        assert_eq!(
            (data.points[1].label.as_str(), data.points[1].line),
            ("gain", 2)
        );
        let over = prepare_chart(
            &fixture(MAX_BARS as u64 + 1),
            columns,
            options.kind,
            "",
            || false,
        )
        .unwrap();
        assert_eq!(over.valid, MAX_BARS + 1);
        assert!(over.points.is_empty());
    }

    #[test]
    fn regex_chart_sampling_preserves_endpoints_extremes_and_order() {
        let table = table((1..=12_000).map(|line| {
            (
                line,
                "gain",
                match line {
                    651 => "1000".into(),
                    652 => "-1000".into(),
                    _ => (line % 7).to_string(),
                },
            )
        }));
        let columns = ChartOptions::default().columns(&table.columns).unwrap();
        let data = prepare_chart(&table, columns, ChartKind::Line, "", || false).unwrap();
        assert_eq!(data.valid, 12_000);
        assert!(data.points.len() <= MAX_LINE_POINTS);
        assert_eq!(data.points.first().unwrap().line, 1);
        assert_eq!(data.points.last().unwrap().line, 12_000);
        assert!(data.points.iter().any(|point| point.line == 651));
        assert!(data.points.iter().any(|point| point.line == 652));
        assert!(data
            .points
            .windows(2)
            .all(|pair| pair[0].line < pair[1].line));
        assert!(prepare_chart(&table, columns, ChartKind::Line, "", || true).is_none());
    }

    #[test]
    fn regex_chart_accepts_arbitrary_columns_without_merging_or_filtering_x_labels() {
        let mut table = table([(4, "frame-2", "-1.0".into()), (9, "frame-2", "3".into())]);
        table.columns = vec!["frame".into(), "gain".into()];
        let options = ChartOptions {
            x: XChoice::Column("frame".into()),
            y: Some("gain".into()),
            ..Default::default()
        };
        let columns = options.columns(&table.columns).unwrap();
        let data = prepare_chart(&table, columns, options.kind, "ignored", || false).unwrap();
        assert_eq!(data.selected_key, None);
        assert_eq!(
            data.points
                .iter()
                .map(|p| (p.line, p.label.as_str(), p.value))
                .collect::<Vec<_>>(),
            [(4, "frame-2", -1.0), (9, "frame-2", 3.)]
        );
    }

    #[test]
    fn regex_chart_uses_range_and_original_lines_from_real_regex_extraction() {
        use crate::regex_table::{extract_source, parse_line_range};
        use logd_core::{Encoding, FileSource, LineIndex, Progress};

        let path =
            std::env::temp_dir().join(format!("logd-regex-chart-{}.log", std::process::id()));
        std::fs::write(&path, b"key=gain value=1\nheader\nkey=gain value=2.5\nkey=latency value=10\nkey=gain value=3\nkey=gain value=9\n").unwrap();
        let source = Arc::new(FileSource::open(&path).unwrap());
        let index = Arc::new(LineIndex::build_full(source.data(), &Progress::default()).unwrap());
        let range = parse_line_range("2-5", index.total_lines).unwrap();
        let table = extract_source(
            source,
            index,
            Encoding::Utf8,
            r"key=(?<key>\w+) value=(?<value>\S+)",
            range,
            usize::MAX,
            None,
        );
        std::fs::remove_file(path).unwrap();
        assert_eq!(table.columns, ["key", "value"]);
        assert_eq!(table.source_lines.as_slice(), &[2, 3, 4]);
        let columns = ChartOptions::default().columns(&table.columns).unwrap();
        let data = prepare_chart(&table, columns, ChartKind::Line, "", || false).unwrap();
        assert_eq!(
            data.points
                .iter()
                .map(|p| (p.line, p.value))
                .collect::<Vec<_>>(),
            [(3, 2.5), (5, 3.)]
        );
        assert_eq!(table.rows.len(), 3); // Graphing does not remove other keys from the table.
    }
}
