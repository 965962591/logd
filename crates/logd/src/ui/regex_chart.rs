//! Chart controls and rendering for a regex table page.

use super::RegexTablePanel;
use crate::i18n::{text, text_args, Key, Language};
use crate::regex_chart::{prepare_chart, ChartData, ChartKind, ChartOptions, XChoice, MAX_BARS};
use crate::theme;
use gpui::*;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::chart::{BarChart, LineChart};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex, ActiveTheme as _, Selectable as _, Sizable as _};
use std::{
    hash::{Hash, Hasher},
    sync::Arc,
    time::Duration,
};

pub(super) struct RegexChartView {
    open: bool,
    options: ChartOptions,
    key_input: Entity<InputState>,
    revision: u64,
    pending: Option<Arc<logd_core::Progress>>,
    data: Option<PlotData>,
}

impl RegexChartView {
    pub(super) fn new(id: u64, window: &mut Window, cx: &mut Context<RegexTablePanel>) -> Self {
        let key_input = cx.new(|cx| InputState::new(window, cx));
        cx.subscribe_in(&key_input, window, move |panel, _, event, _, cx| {
            if matches!(event, InputEvent::Change) && panel.active().id == id {
                panel.active_mut().chart.invalidate();
                panel.refresh_chart(cx);
                cx.notify();
            }
        })
        .detach();
        Self {
            open: false,
            options: ChartOptions::default(),
            key_input,
            revision: 0,
            pending: None,
            data: None,
        }
    }

    pub(super) fn invalidate(&mut self) {
        if let Some(progress) = self.pending.take() {
            progress.cancel();
        }
        self.revision = self.revision.wrapping_add(1);
        self.data = None;
    }
}

impl Drop for RegexChartView {
    fn drop(&mut self) {
        if let Some(progress) = &self.pending {
            progress.cancel();
        }
    }
}

impl RegexTablePanel {
    pub(crate) fn chart_open(&self) -> bool {
        self.active().chart.open
    }

    pub(crate) fn chart_switch(
        &self,
        language: Language,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let page = self.active();
        let id = page.id;
        h_flex()
            .gap_1()
            .child(
                Button::new(("regex-table-view", id))
                    .small()
                    .ghost()
                    .label(text(Key::RegexViewTable, language))
                    .selected(!page.chart.open)
                    .on_click(
                        cx.listener(move |panel, _, _, cx| panel.set_chart_open(id, false, cx)),
                    ),
            )
            .child(
                Button::new(("regex-chart-view", id))
                    .small()
                    .ghost()
                    .label(text(Key::RegexViewChart, language))
                    .selected(page.chart.open)
                    .on_click(
                        cx.listener(move |panel, _, _, cx| panel.set_chart_open(id, true, cx)),
                    ),
            )
    }

    fn set_chart_open(&mut self, id: u64, open: bool, cx: &mut Context<Self>) {
        let page = self.active_mut();
        if page.id != id || page.chart.open == open {
            return;
        }
        page.chart.open = open;
        if open {
            self.refresh_chart(cx);
        } else if page.chart.pending.is_some() {
            page.chart.invalidate();
        }
        cx.notify();
    }

    fn update_chart_options(
        &mut self,
        id: u64,
        generation: u64,
        change: impl FnOnce(&mut ChartOptions),
        cx: &mut Context<Self>,
    ) {
        let page = self.active_mut();
        if page.id != id || page.generation != generation || !page.chart.open {
            return;
        }
        let previous = page.chart.options.clone();
        change(&mut page.chart.options);
        if previous != page.chart.options {
            page.chart.invalidate();
            self.refresh_chart(cx);
            cx.notify();
        }
    }

    /// Launch at most one conversion for this page revision; reuse the table's
    /// Arc-backed rows and never open a file. Stale or cancelled work cannot publish.
    pub(super) fn refresh_chart(&mut self, cx: &mut Context<Self>) {
        if !self.visible() {
            return;
        }
        let page = self.active_mut();
        let chart = &mut page.chart;
        if !chart.open
            || chart.pending.is_some()
            || chart.data.is_some()
            || page.table.source_lines.is_empty()
            || page.running
        {
            return;
        }
        let Some(columns) = chart.options.columns(&page.table.columns) else {
            return;
        };
        let id = page.id;
        let revision = chart.revision;
        let kind = chart.options.kind;
        let key_input = chart.key_input.read(cx).value().to_string();
        let table = page.table.clone();
        let progress = Arc::new(logd_core::Progress::default());
        chart.pending = Some(progress.clone());
        let executor = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            executor.timer(Duration::from_millis(120)).await;
            if progress.is_cancelled() {
                return;
            }
            let result = executor
                .spawn(async move {
                    prepare_chart(&table, columns, kind, &key_input, || {
                        progress.is_cancelled()
                    })
                    .map(PlotData::from)
                })
                .await;
            let _ = this.update(cx, |panel, cx| {
                let Some(page) = panel.pages.iter_mut().find(|page| page.id == id) else {
                    return;
                };
                if page.chart.revision == revision {
                    page.chart.pending = None;
                    page.chart.data = result;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn render_chart(&self, language: Language, cx: &mut Context<Self>) -> AnyElement {
        let page = self.active();
        let id = page.id;
        let generation = page.generation;
        let chart = &page.chart;
        let palette = theme::palette(cx);
        let muted = palette.muted;
        let Some(columns) = chart.options.columns(&page.table.columns) else {
            return div()
                .text_color(muted)
                .child(text(Key::RegexChartNeedsValue, language))
                .into_any_element();
        };
        let line_label = text(Key::RegexChartSourceLine, language);
        let names: Vec<SharedString> = page
            .table
            .columns
            .iter()
            .map(|name| {
                page.header_inputs
                    .get(name)
                    .map(|input| input.read(cx).value().clone())
                    .filter(|label| !label.trim().is_empty())
                    .unwrap_or_else(|| SharedString::from(name.clone()))
            })
            .collect();
        let x_label = columns
            .x
            .map(|x| names[x].clone())
            .unwrap_or_else(|| line_label.into());
        let y_label = names[columns.y].clone();
        let mut x_items = vec![
            (text(Key::RegexChartAuto, language).into(), XChoice::Auto),
            (line_label.into(), XChoice::SourceLine),
        ];
        x_items.extend(
            page.table
                .columns
                .iter()
                .zip(&names)
                .map(|(name, label)| (label.clone(), XChoice::Column(name.clone()))),
        );
        let y_items = page
            .table
            .columns
            .iter()
            .zip(names)
            .map(|(name, label)| (label, name.clone()))
            .collect();
        let kind = chart.options.kind;
        let controls = h_flex()
            .flex_wrap()
            .gap_1()
            .child(chart_menu(
                ("regex-chart-kind", id),
                chart_kind_label(kind, language),
                [ChartKind::Line, ChartKind::Bar]
                    .into_iter()
                    .map(|kind| (chart_kind_label(kind, language).into(), kind))
                    .collect(),
                cx.weak_entity(),
                generation,
                |options, kind| options.kind = kind,
            ))
            .child(chart_menu(
                ("regex-chart-x", id),
                format!("X: {x_label}"),
                x_items,
                cx.weak_entity(),
                generation,
                |options, x| options.x = x,
            ))
            .child(chart_menu(
                ("regex-chart-y", id),
                format!("Y: {y_label}"),
                y_items,
                cx.weak_entity(),
                generation,
                |options, y| options.y = Some(y),
            ));
        let mut layout = v_flex().w_full().min_h_full().gap_1().child(controls);
        if columns.filter_key {
            layout = layout.child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        div()
                            .text_color(muted)
                            .child(text(Key::RegexChartKeyFilter, language)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(100.))
                            .child(Input::new(&chart.key_input).small()),
                    ),
            );
        }
        if let Some(data) = &chart.data {
            let status = if kind == ChartKind::Bar && data.valid > MAX_BARS {
                text_args(
                    Key::RegexChartTooManyBars,
                    language,
                    [("total", data.valid as u64), ("limit", MAX_BARS as u64)],
                )
            } else if data.points.is_empty() {
                text(Key::RegexChartEmpty, language).to_owned()
            } else {
                text_args(
                    Key::RegexChartDrawn,
                    language,
                    [
                        ("drawn", data.points.len() as u64),
                        ("total", data.valid as u64),
                    ],
                )
            };
            let stats = h_flex().flex_wrap().gap_2().text_color(muted).child(status);
            let stats = if data.skipped > 0 {
                stats.child(text_args(
                    Key::RegexChartSkipped,
                    language,
                    [("count", data.skipped as u64)],
                ))
            } else {
                stats
            };
            let stats = if let Some(key) = &data.selected_key {
                stats.child(
                    div()
                        .max_w_full()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(key.clone()),
                )
            } else {
                stats
            };
            layout = layout.child(stats);
            if !data.points.is_empty() {
                layout = layout.child(
                    div().relative().flex_1().min_h(px(128.)).w_full().child(
                        // Plot fills its parent. Give it a definite height even
                        // when the surrounding scroll content is auto-sized.
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .child(data.render(kind, id, y_label, language, cx)),
                    ),
                );
            }
        } else {
            layout = layout.child(
                div()
                    .text_color(muted)
                    .child(text(Key::RegexChartPreparing, language)),
            );
        }
        div()
            .id(("regex-chart-scroll", id))
            .flex_1()
            .min_h_0()
            .overflow_y_scrollbar()
            .child(layout)
            .into_any_element()
    }
}

fn chart_kind_label(kind: ChartKind, language: Language) -> &'static str {
    text(
        match kind {
            ChartKind::Line => Key::RegexChartLine,
            ChartKind::Bar => Key::RegexChartBar,
        },
        language,
    )
}

fn chart_menu<T: Clone + 'static>(
    id: (&'static str, u64),
    label: impl Into<SharedString>,
    items: Vec<(SharedString, T)>,
    panel: WeakEntity<RegexTablePanel>,
    generation: u64,
    change: impl Fn(&mut ChartOptions, T) + Copy + 'static,
) -> impl IntoElement {
    Button::new(id)
        .small()
        .outline()
        .max_w(px(144.))
        .label(label)
        .dropdown_menu(move |menu, _, _| {
            items.iter().fold(menu, |menu, (label, value)| {
                let panel = panel.clone();
                let value = value.clone();
                menu.item(PopupMenuItem::new(label.clone()).on_click(move |_, _, cx| {
                    let value = value.clone();
                    let _ = panel.update(cx, |panel, cx| {
                        panel.update_chart_options(
                            id.1,
                            generation,
                            |options| change(options, value),
                            cx,
                        )
                    });
                }))
            })
        })
}

// The category display text need not be unique. Give each mark its own
// identity so repeated keys never collapse onto the same chart position.
#[derive(Clone)]
struct Category {
    line: u64,
    label: SharedString,
}

impl PartialEq for Category {
    fn eq(&self, other: &Self) -> bool {
        self.line == other.line
    }
}
impl Eq for Category {}
impl Hash for Category {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.line.hash(state);
    }
}
impl From<Category> for SharedString {
    fn from(category: Category) -> Self {
        category.label
    }
}

#[derive(Clone)]
struct PlotPoint {
    category: Category,
    original_label: SharedString,
    raw_value: SharedString,
    value: f64,
}

struct PlotData {
    points: Vec<PlotPoint>,
    valid: usize,
    skipped: usize,
    selected_key: Option<SharedString>,
}

impl From<ChartData> for PlotData {
    fn from(data: ChartData) -> Self {
        let single_key = data.selected_key.is_some();
        Self {
            points: data
                .points
                .into_iter()
                .map(|point| {
                    let label = if single_key || point.label.is_empty() {
                        point.line.to_string().into()
                    } else {
                        point.label.clone().into()
                    };
                    PlotPoint {
                        category: Category {
                            line: point.line,
                            label,
                        },
                        original_label: point.label.into(),
                        raw_value: point.raw_value.into(),
                        value: point.value,
                    }
                })
                .collect(),
            valid: data.valid,
            skipped: data.skipped,
            selected_key: data.selected_key.map(Into::into),
        }
    }
}

impl PlotData {
    fn render(
        &self,
        kind: ChartKind,
        page: u64,
        name: SharedString,
        language: Language,
        cx: &App,
    ) -> AnyElement {
        let color = cx.theme().chart_1;
        let title = move |point: &PlotPoint| -> SharedString {
            let line = text_args(
                Key::RegexChartLineAt,
                language,
                [("line", point.category.line)],
            );
            if point.original_label.is_empty() {
                line.into()
            } else {
                format!("{} · {line}", point.original_label).into()
            }
        };
        match kind {
            ChartKind::Line => {
                let mut chart = LineChart::new(self.points.iter().cloned())
                    .id(("regex-line", page))
                    .appear(false)
                    .x(|p| p.category.clone())
                    .y(|p| p.value)
                    .stroke(color)
                    .y_axis(true)
                    .x_tick_count(6)
                    .name(name)
                    .tooltip_title(title)
                    .tooltip_value(|p, _| p.raw_value.clone());
                if self.points.len() <= 32 {
                    chart = chart.dot();
                }
                chart.into_any_element()
            }
            ChartKind::Bar => BarChart::new(self.points.iter().cloned())
                .id(("regex-bar", page))
                .appear(false)
                .band(|p| p.category.clone())
                .value(|p| p.value)
                .fill(move |_, _, _, _| color)
                .value_axis(true)
                .grid(true)
                .band_tick_count(6)
                .name(name)
                .tooltip_title(title)
                .tooltip_value(|p, _| p.raw_value.clone())
                .into_any_element(),
        }
    }
}
