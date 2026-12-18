//! Presentation for the per-tab template analysis owned by LogdApp.

use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_kit::component::button::Button;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::scroll::{Scrollbar, ScrollbarMode};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex, Disableable as _, Sizable as _};
use logd_core::LogTemplateReport;
use std::sync::Arc;

use super::{close_tool_panel_button, visibility_state, LOG_TEMPLATES_PANEL};
use crate::app::{LogdApp, TemplateState};
use crate::i18n::{text, text_args, Key, Language};
use crate::theme;
use gpui_kit::component::dock::{BasePanel, Panel, PanelControl, PanelEvent, PanelState};

pub struct LogTemplatesPanel {
    app: WeakEntity<LogdApp>,
    focus: FocusHandle,
    visible: bool,
    identity: Option<(EntityId, u64)>,
    selected: Option<usize>,
    scroll: UniformListScrollHandle,
}

impl LogTemplatesPanel {
    pub fn new(app: WeakEntity<LogdApp>, cx: &mut Context<Self>) -> Self {
        Self {
            app,
            focus: cx.focus_handle(),
            visible: false,
            identity: None,
            selected: None,
            scroll: UniformListScrollHandle::new(),
        }
    }

    pub fn visible(&self) -> bool {
        self.visible
    }

    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible != visible {
            self.visible = visible;
            cx.notify();
        }
    }

    fn language(&self, cx: &App) -> Language {
        self.app
            .upgrade()
            .map_or(Language::EnUs, |app| app.read(cx).language())
    }

    fn render_table(
        &self,
        report: Arc<LogTemplateReport>,
        lang: Language,
        palette: theme::Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = self.selected;
        let identity = self.identity;
        let panel = cx.entity().downgrade();
        let scroll = self.scroll.clone();
        let list = uniform_list(
            "log-template-rows",
            report.templates.len(),
            move |range, _, _| {
                range
                    .map(|i| {
                        let row = &report.templates[i];
                        let share = row.count as f64 * 100.0 / report.analyzed_lines as f64;
                        let share = if share < 0.01 {
                            "<0.01%".to_owned()
                        } else {
                            format!("{share:.2}%")
                        };
                        let panel = panel.clone();
                        h_flex()
                            .id(("log-template-row", i))
                            .role(Role::Button)
                            .aria_label(row.template.clone())
                            .h(px(24.))
                            .w_full()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .border_b_1()
                            .border_color(palette.border)
                            .hover(|style| style.bg(palette.control_hover))
                            .when(selected == Some(i), |this| this.bg(palette.selection))
                            .child(cell(
                                row.tag
                                    .as_deref()
                                    .unwrap_or(text(Key::TemplateNoTag, lang))
                                    .to_owned(),
                                106.,
                            ))
                            .child(
                                pattern_cell(row.template.clone())
                                    .id("template-text")
                                    .tooltip({
                                        let full = row.template.clone();
                                        move |window, cx| {
                                            Tooltip::new(full.clone())
                                                .max_w(px(560.))
                                                .build(window, cx)
                                        }
                                    }),
                            )
                            .child(cell(row.count.to_string(), 55.))
                            .child(cell(share, 60.))
                            .child(cell((row.first_line + 1).to_string(), 68.))
                            .child(cell((row.last_line + 1).to_string(), 68.))
                            .on_click(move |_, _, cx| {
                                _ = panel.update(cx, |panel, cx| {
                                    if panel.identity == identity {
                                        panel.selected = Some(i);
                                        cx.notify();
                                    }
                                });
                            })
                    })
                    .collect::<Vec<_>>()
            },
        )
        .size_full()
        .track_scroll(&scroll);

        v_flex()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(
                h_flex()
                    .h(px(25.))
                    .gap_2()
                    .pl_2()
                    .pr(px(8.) + Scrollbar::width())
                    .border_b_1()
                    .border_color(palette.border)
                    .text_color(palette.muted)
                    .child(cell(text(Key::TemplateTag, lang), 106.))
                    .child(pattern_cell(text(Key::TemplatePattern, lang)))
                    .child(cell(text(Key::TemplateCount, lang), 55.))
                    .child(cell(text(Key::TemplateShare, lang), 60.))
                    .child(cell(text(Key::TemplateFirst, lang), 68.))
                    .child(cell(text(Key::TemplateLast, lang), 68.)),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left_0()
                            .right(Scrollbar::width())
                            .child(list),
                    )
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .right_0()
                            .w(Scrollbar::width())
                            .child(
                                Scrollbar::vertical(&scroll)
                                    .id("log-template-scroll")
                                    .mode(ScrollbarMode::Always)
                                    .viewport_from_layout(),
                            ),
                    ),
            )
    }
}

fn cell(value: impl Into<SharedString>, width: f32) -> Div {
    div()
        .flex_none()
        .w(px(width))
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .child(value.into())
}

fn pattern_cell(value: impl Into<SharedString>) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
        .child(value.into())
}

fn status(id: &'static str, value: impl Into<SharedString>, color: Hsla) -> Stateful<Div> {
    let value = value.into();
    div()
        .id(id)
        .role(Role::Label)
        .aria_label(value.clone())
        .px_2()
        .text_color(color)
        .child(value)
}

impl BasePanel for LogTemplatesPanel {
    fn panel_name(&self) -> &'static str {
        LOG_TEMPLATES_PANEL
    }
    fn visible(&self, _: &App) -> bool {
        self.visible
    }
    fn closable(&self, _: &App) -> bool {
        false
    }
    fn dump(&self, _: &App) -> PanelState {
        visibility_state(LOG_TEMPLATES_PANEL, self.visible)
    }
}

impl Panel for LogTemplatesPanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        text(Key::LogTemplates, self.language(cx))
    }
    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Toolbar)
    }
    fn toolbar_buttons(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<Vec<Button>> {
        Some(vec![close_tool_panel_button(
            "close-log-templates",
            LOG_TEMPLATES_PANEL,
            self.app.clone(),
            self.language(cx),
        )])
    }
}

impl EventEmitter<PanelEvent> for LogTemplatesPanel {}
impl Focusable for LogTemplatesPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for LogTemplatesPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let lang = self.language(cx);
        let palette = theme::palette(cx);
        let state = self
            .app
            .upgrade()
            .and_then(|app| app.read(cx).log_template_state(cx));
        let identity = state
            .as_ref()
            .map(|(tab, generation, _, _)| (*tab, *generation));
        if self.identity != identity {
            self.identity = identity;
            self.selected = None;
            self.scroll = UniformListScrollHandle::new();
        }
        let filtered = state.as_ref().is_some_and(|(_, _, filtered, _)| *filtered);
        let state = state.map(|(_, _, _, state)| state);
        let running = matches!(&state, Some(TemplateState::Running(_)));
        let app = self.app.clone();
        let filter_app = self.app.clone();
        let controls = h_flex()
            .px_2()
            .py_1()
            .gap_2()
            .child(
                Button::new("run-log-template-analysis")
                    .small()
                    .label(text(
                        if running {
                            Key::Cancel
                        } else {
                            Key::TemplateStart
                        },
                        lang,
                    ))
                    .disabled(state.is_none())
                    .on_click(move |_, _, cx| {
                        _ = app.update(cx, |app, cx| {
                            if running {
                                app.cancel_log_templates(cx);
                            } else {
                                app.start_log_templates(cx);
                            }
                        });
                    }),
            )
            .child(
                Checkbox::new("log-template-filter-scope")
                    .small()
                    .checked(filtered)
                    .label(text(Key::TemplateOnlyFilters, lang))
                    .disabled(state.is_none() || running)
                    .on_click(move |filtered, _, cx| {
                        _ = filter_app
                            .update(cx, |app, cx| app.set_log_templates_filtered(*filtered, cx));
                    }),
            );
        let mut root = v_flex()
            .size_full()
            .min_h_0()
            .track_focus(&self.focus)
            .bg(palette.background)
            .text_color(palette.foreground)
            .text_sm()
            .child(controls);
        let message = match state {
            None => text(Key::TemplateNeedFile, lang).to_owned(),
            Some(TemplateState::Idle) => text(Key::TemplateIdle, lang).to_owned(),
            Some(TemplateState::Cancelled) => text(Key::TemplateCancelled, lang).to_owned(),
            Some(TemplateState::Failed(error)) => {
                return root.child(
                    v_flex()
                        .px_2()
                        .text_color(palette.danger)
                        .child(text(Key::TemplateFailed, lang))
                        .child(error.to_string()),
                );
            }
            Some(TemplateState::Running(progress)) => {
                let (bytes, total) = (progress.done(), progress.total());
                text_args(
                    Key::TemplateRunning,
                    lang,
                    [
                        ("bytes", bytes),
                        ("total", total),
                        ("percent", bytes.saturating_mul(100) / total.max(1)),
                    ],
                )
            }
            Some(TemplateState::Done(report)) => {
                let coverage = text_args(
                    Key::TemplateCoverage,
                    lang,
                    [
                        ("lines", report.scanned_lines),
                        ("bytes", report.scanned_bytes),
                        ("count", report.analyzed_lines),
                        ("truncated", report.truncated_lines),
                    ],
                );
                root = root.child(status("log-template-coverage", coverage, palette.muted));
                if let Some(count) = report.guaranteed_min_count {
                    root = root.child(status(
                        "log-template-frequency-floor",
                        text_args(Key::TemplateFrequencyFloor, lang, [("count", count)]),
                        palette.muted,
                    ));
                }
                if report.templates.is_empty() {
                    let empty = if report.analyzed_lines == 0 {
                        Key::TemplateNoMatches
                    } else {
                        Key::TemplateNoRepeats
                    };
                    return root.child(status(
                        "log-template-empty",
                        text(empty, lang),
                        palette.muted,
                    ));
                }
                if !report.templates.is_empty() {
                    let sample = self.selected.and_then(|i| report.templates.get(i));
                    root = root.child(self.render_table(report.clone(), lang, palette, cx));
                    if let (Some(sample), Some((id, generation)), Some(app)) =
                        (sample, identity, self.app.upgrade())
                    {
                        let source = app.read(cx);
                        let samples = sample
                            .samples
                            .iter()
                            .filter_map(|&line| {
                                let original =
                                    source.read_template_sample(id, generation, line, cx)?;
                                let app = self.app.clone();
                                Some(
                                    h_flex()
                                        .id(("log-template-sample", line as usize))
                                        .role(Role::Button)
                                        .aria_label(original.clone())
                                        .h(px(20.))
                                        .px_2()
                                        .gap_2()
                                        .hover(|s| s.bg(palette.control_hover))
                                        .child(cell((line + 1).to_string(), 64.))
                                        .child(pattern_cell(original))
                                        .on_click(move |event, _, cx| {
                                            if event.click_count() >= 2 || event.is_keyboard() {
                                                _ = app.update(cx, |app, cx| {
                                                    app.goto_template_sample(
                                                        id, generation, line, cx,
                                                    )
                                                });
                                            }
                                        }),
                                )
                            })
                            .collect::<Vec<_>>();
                        root = root.child(
                            v_flex()
                                .border_t_1()
                                .border_color(palette.border)
                                .child(status(
                                    "log-template-sample-hint",
                                    text(Key::TemplateSampleHint, lang),
                                    palette.muted,
                                ))
                                .children(samples),
                        );
                    }
                }
                return root;
            }
        };
        root.child(status("log-template-status", message, palette.muted))
    }
}
