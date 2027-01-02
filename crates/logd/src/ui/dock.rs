//! Dock panel adapters. Business state remains owned by `LogdApp`.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Weak},
};

use gpui::prelude::FluentBuilder as _;
use gpui::InteractiveElement as _;
use gpui::StatefulInteractiveElement as _;
use gpui::*;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::dock::{
    panel_handle, register_panel, BasePanel, BasePanelView, DockArea, DockAreaRenderer,
    DockContext, DockSkin, DropIndicator, NodeId, Panel, PanelControl, PanelEvent, PanelHandle,
    PanelInfo, PanelState, TabGroupContext, TabGroupRenderer,
};
use gpui_kit::component::input::{Enter, Escape, Input, InputEvent, InputState};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::table::{Column, DataTable, TableDelegate, TableEvent, TableState};
use gpui_kit::component::{
    h_flex, v_flex, ElementExt as _, Icon, IconName, InteractiveElementExt as _, Sizable as _,
};

use crate::app::{LogdApp, MarkedLogLine};
use crate::i18n::{text, Key, Language};
use crate::log_view::LogRowStyle;
use crate::regex_table::{extract_source, parse_line_range, RecordTable};
use crate::theme;

#[path = "log_templates.rs"]
mod log_templates;
pub use log_templates::LogTemplatesPanel;
#[path = "dock_proportions.rs"]
mod proportions;
#[path = "regex_chart.rs"]
mod regex_chart_view;
use regex_chart_view::RegexChartView;

pub const WORKSPACE_PANEL: &str = "logd.workspace";
pub const FILTER_PANEL: &str = "logd.filters";
pub const SEARCH_RESULTS_PANEL: &str = "logd.search-results";
pub const REGEX_TABLE_PANEL: &str = "logd.regex-table";
pub const LOG_TEMPLATES_PANEL: &str = "logd.log-templates";
pub const MARK_PANEL: &str = "logd.marks";
const FILTER_COLUMN_WIDTH: f32 = 360.;
const EXPORT_ICON: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../public/export.svg"
));

/// Builds the normal component dock, except that the central log workspace
/// does not draw redundant single-panel chrome above its content.
pub fn logd_dock_area(
    id: impl Into<SharedString>,
    version: Option<usize>,
    app: WeakEntity<LogdApp>,
    window: &mut Window,
    cx: &mut App,
) -> (Entity<DockArea>, Rc<DockSkin>) {
    let mut component_skin = None;
    let area = cx.new(|cx| {
        let skin = DockSkin::new(cx);
        component_skin = Some(skin.clone());
        DockArea::new(id, version, window, cx).with_renderer(Rc::new(LogdDockSkin {
            inner: skin,
            app,
            proportions: Rc::new(proportions::DockProportions::new(cx.weak_entity())),
        }))
    });
    (
        area,
        component_skin.expect("DockSkin::new ran inside the dock constructor"),
    )
}

struct LogdDockSkin {
    inner: Rc<DockSkin>,
    app: WeakEntity<LogdApp>,
    proportions: Rc<proportions::DockProportions>,
}

impl DockAreaRenderer for LogdDockSkin {
    fn frame(&self, window: &mut Window, cx: &mut App) -> Stateful<Div> {
        let proportions = self.proportions.clone();
        self.inner
            .frame(window, cx)
            .on_prepaint(move |bounds, window, cx| {
                proportions.measure_area(bounds.size, window, cx);
            })
    }

    fn split_frame(
        &self,
        node: NodeId,
        axis: Axis,
        window: &mut Window,
        cx: &mut App,
    ) -> Stateful<Div> {
        let proportions = self.proportions.clone();
        self.inner
            .split_frame(node, axis, window, cx)
            .on_prepaint(move |bounds, window, cx| {
                proportions.measure_split(node, bounds.size.along(axis), window, cx);
            })
    }

    fn center_frame(&self, window: &mut Window, cx: &mut App) -> Stateful<Div> {
        self.inner.center_frame(window, cx)
    }

    fn render_dock(
        &self,
        dock: &DockContext,
        content: AnyElement,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        self.inner.render_dock(dock, content, window, cx)
    }

    fn build_placeholder(
        &self,
        state: &PanelState,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Arc<dyn BasePanelView>> {
        self.inner.build_placeholder(state, window, cx)
    }

    fn tab_group_renderer(&self) -> Rc<dyn TabGroupRenderer> {
        Rc::new(LogdTabGroupSkin {
            inner: self.inner.tab_group_renderer(),
            app: self.app.clone(),
        })
    }
}

struct LogdTabGroupSkin {
    inner: Rc<dyn TabGroupRenderer>,
    app: WeakEntity<LogdApp>,
}

const DRAG_PREVIEW_SIZE: Size<Pixels> = size(px(96.), px(30.));

struct LogdPanelDragPreview {
    panel: Arc<dyn BasePanelView>,
}

impl Render for LogdPanelDragPreview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::palette(cx);
        div()
            .id("logd-dock-drag-preview")
            .cursor_grab()
            .h(DRAG_PREVIEW_SIZE.height)
            .w(DRAG_PREVIEW_SIZE.width)
            .px_3()
            .flex()
            .items_center()
            .overflow_hidden()
            .whitespace_nowrap()
            .border_1()
            .border_color(palette.border)
            .rounded_sm()
            .text_color(palette.tab_foreground)
            .bg(palette.tab_active)
            .opacity(0.75)
            .child(panel_title(&self.panel, window, cx))
    }
}

fn panel_title(panel: &Arc<dyn BasePanelView>, window: &mut Window, cx: &mut App) -> AnyElement {
    PanelHandle::of(panel)
        .map(|handle| handle.title(window, cx))
        .unwrap_or_else(|| SharedString::from(panel.panel_name(cx)).into_any_element())
}

fn close_tool_panel_button(
    id: &'static str,
    panel_name: &'static str,
    app: WeakEntity<LogdApp>,
    language: Language,
) -> Button {
    Button::new(id)
        .icon(IconName::Close)
        .accessibility_label(text(Key::Close, language))
        .tooltip(text(Key::Close, language))
        .on_click(move |_, window, cx| {
            app.update(cx, |app, cx| match panel_name {
                FILTER_PANEL => app.show_filter_panel(false, window, cx),
                MARK_PANEL => app.show_mark_panel(false, window, cx),
                SEARCH_RESULTS_PANEL => app.show_search_results(false, window, cx),
                REGEX_TABLE_PANEL => app.show_regex_table(false, window, cx),
                LOG_TEMPLATES_PANEL => app.show_log_templates(false, window, cx),
                _ => {}
            })
            .ok();
        })
}

impl LogdTabGroupSkin {
    fn render_tool_panel_title(
        &self,
        group: &TabGroupContext,
        ix: usize,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let panel = &group.panels()[ix];
        let Some(handle) = PanelHandle::of(panel) else {
            return self.inner.render_tab_bar(group, window, cx);
        };
        let language = self
            .app
            .upgrade()
            .map(|app| app.read(cx).language())
            .unwrap_or(Language::EnUs);
        let zoomed = group.is_zoomed();
        let title = handle.title(window, cx);
        let title_suffix = handle.title_suffix(window, cx);
        let toolbar_buttons = handle.toolbar_buttons(window, cx);
        let drag = group
            .is_draggable()
            .then(|| group.drag_panel(ix, cx))
            .flatten();

        h_flex()
            .justify_between()
            .h(px(30.))
            .py_2()
            .pl_3()
            .pr_2()
            .child(
                div()
                    .id("logd-tool-panel-tab")
                    .flex_1()
                    .min_w_16()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .child(title)
                    .when_some(drag, |this, drag| {
                        this.on_drag(drag, {
                            let panel = panel.clone();
                            move |drag, offset, _, cx| {
                                cx.stop_propagation();
                                drag.set_drag_offset(offset);
                                drag.set_preview_size(DRAG_PREVIEW_SIZE);
                                cx.new(|_| LogdPanelDragPreview {
                                    panel: panel.clone(),
                                })
                            }
                        })
                    }),
            )
            .children(title_suffix)
            .when(!group.is_collapsed(), |this| {
                this.child(
                    h_flex()
                        .flex_shrink_0()
                        .ml_1()
                        .gap_1()
                        .child(
                            Button::new(if zoomed {
                                "restore-tool-panel"
                            } else {
                                "maximize-tool-panel"
                            })
                            .icon(if zoomed {
                                IconName::Minimize
                            } else {
                                IconName::Maximize
                            })
                            .xsmall()
                            .ghost()
                            .tab_stop(false)
                            .accessibility_label(text(
                                if zoomed { Key::Restore } else { Key::Maximize },
                                language,
                            ))
                            .tooltip(text(
                                if zoomed { Key::Restore } else { Key::Maximize },
                                language,
                            ))
                            .on_click({
                                let group = group.clone();
                                move |_, window, cx| group.toggle_zoom(window, cx)
                            }),
                        )
                        .when_some(toolbar_buttons, |this, buttons| {
                            this.children(
                                buttons
                                    .into_iter()
                                    .map(|button| button.xsmall().ghost().tab_stop(false)),
                            )
                        }),
                )
            })
            .into_any_element()
    }
}

impl TabGroupRenderer for LogdTabGroupSkin {
    fn frame(&self, group: &TabGroupContext, window: &mut Window, cx: &mut App) -> Stateful<Div> {
        self.inner.frame(group, window, cx)
    }

    fn content_frame(
        &self,
        group: &TabGroupContext,
        window: &mut Window,
        cx: &mut App,
    ) -> Stateful<Div> {
        self.inner.content_frame(group, window, cx)
    }

    fn render_tab_bar(
        &self,
        group: &TabGroupContext,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let visible_panels = group
            .panels()
            .iter()
            .enumerate()
            .filter(|(_, panel)| panel.visible(cx))
            .map(|(ix, _)| ix)
            .collect::<Vec<_>>();
        match visible_panels.as_slice() {
            [ix] if group.panels()[*ix].panel_name(cx) == WORKSPACE_PANEL => {
                Empty.into_any_element()
            }
            [ix] if matches!(
                group.panels()[*ix].panel_name(cx),
                FILTER_PANEL
                    | MARK_PANEL
                    | SEARCH_RESULTS_PANEL
                    | REGEX_TABLE_PANEL
                    | LOG_TEMPLATES_PANEL
            ) =>
            {
                self.render_tool_panel_title(group, *ix, window, cx)
            }
            _ => self.inner.render_tab_bar(group, window, cx),
        }
    }

    fn render_active_panel(
        &self,
        panel: AnyView,
        group: &TabGroupContext,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        self.inner.render_active_panel(panel, group, window, cx)
    }

    fn render_drop_indicator(
        &self,
        indicator: DropIndicator,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        self.inner.render_drop_indicator(indicator, window, cx)
    }

    fn render_empty(
        &self,
        group: &TabGroupContext,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        self.inner.render_empty(group, window, cx)
    }
}

pub fn register_logd_panels(
    workspace: &Entity<LogPanel>,
    filters: &Entity<FilterPanel>,
    marks: &Entity<MarkPanel>,
    search_results: &Entity<SearchResultsPanel>,
    regex_table: &Entity<RegexTablePanel>,
    log_templates: &Entity<LogTemplatesPanel>,
    cx: &mut App,
) {
    register_panel(cx, WORKSPACE_PANEL, {
        let workspace = workspace.clone();
        move |_, _, _| panel_handle(workspace.clone())
    });
    register_panel(cx, FILTER_PANEL, {
        let filters = filters.clone();
        move |context, _, cx| {
            if let Some(visible) = restored_visibility(context.info()) {
                filters.update(cx, |panel, cx| panel.set_visible(visible, cx));
            }
            panel_handle(filters.clone())
        }
    });
    register_panel(cx, MARK_PANEL, {
        let marks = marks.clone();
        move |context, _, cx| {
            if let Some(visible) = restored_visibility(context.info()) {
                marks.update(cx, |panel, cx| panel.set_visible(visible, cx));
            }
            panel_handle(marks.clone())
        }
    });
    register_panel(cx, SEARCH_RESULTS_PANEL, {
        let search_results = search_results.clone();
        move |context, _, cx| {
            if let Some(visible) = restored_visibility(context.info()) {
                search_results.update(cx, |panel, cx| panel.set_visible(visible, cx));
            }
            panel_handle(search_results.clone())
        }
    });
    register_panel(cx, REGEX_TABLE_PANEL, {
        let regex_table = regex_table.clone();
        move |context, _, cx| {
            if let Some(visible) = restored_visibility(context.info()) {
                regex_table.update(cx, |panel, cx| panel.set_visible(visible, cx));
            }
            panel_handle(regex_table.clone())
        }
    });
    register_panel(cx, LOG_TEMPLATES_PANEL, {
        let log_templates = log_templates.clone();
        move |context, _, cx| {
            if let Some(visible) = restored_visibility(context.info()) {
                log_templates.update(cx, |panel, cx| panel.set_visible(visible, cx));
            }
            panel_handle(log_templates.clone())
        }
    });
}

fn visibility_state(panel_name: &'static str, visible: bool) -> PanelState {
    let mut state = PanelState::new(panel_name);
    state.info = PanelInfo::panel(serde_json::json!({ "visible": visible }));
    state
}

fn restored_visibility(info: &PanelInfo) -> Option<bool> {
    let PanelInfo::Panel(value) = info else {
        return None;
    };
    value.get("visible").and_then(serde_json::Value::as_bool)
}

pub struct LogPanel {
    app: WeakEntity<LogdApp>,
    focus: FocusHandle,
}

impl LogPanel {
    pub fn new(app: WeakEntity<LogdApp>, cx: &mut Context<Self>) -> Self {
        Self {
            app,
            focus: cx.focus_handle(),
        }
    }
}

impl BasePanel for LogPanel {
    fn panel_name(&self) -> &'static str {
        WORKSPACE_PANEL
    }

    fn closable(&self, _: &App) -> bool {
        false
    }
}

impl Panel for LogPanel {
    fn title(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        "logd"
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        None
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }
}

impl EventEmitter<PanelEvent> for LogPanel {}

impl Focusable for LogPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for LogPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.app
            .upgrade()
            .map(|app| app.read(cx).render_workspace(&app, cx))
            .unwrap_or_else(|| div().into_any_element())
    }
}

pub struct FilterPanel {
    app: WeakEntity<LogdApp>,
    focus: FocusHandle,
    visible: bool,
    columns: u16,
    collapsed_groups: HashSet<String>,
    group_rename: Option<FilterGroupRename>,
    pub(crate) drag_preview: Option<FilterDragPreview>,
    pub(crate) group_bounds: Vec<(String, Bounds<Pixels>)>,
    pub(crate) row_bounds: Vec<(usize, Bounds<Pixels>)>,
}

pub(crate) struct FilterGroupRename {
    pub(crate) group: String,
    input: Entity<InputState>,
    error: Option<Key>,
}

impl FilterGroupRename {
    pub(crate) fn render(&self, lang: Language, cx: &Context<FilterPanel>) -> impl IntoElement {
        let danger = theme::palette(cx).danger;
        v_flex()
            .min_w_0()
            .flex_1()
            .gap_1()
            .on_action(cx.listener(|panel, _: &Escape, window, cx| {
                cx.stop_propagation();
                panel.cancel_filter_group_rename(cx);
                window.focus(&panel.focus, cx);
            }))
            .on_action(|_: &Enter, _, cx| cx.stop_propagation())
            .child(Input::new(&self.input).small())
            .when_some(self.error, |editor, error| {
                editor.child(
                    div()
                        .text_size(theme::ui_text_size(11.))
                        .text_color(danger)
                        .child(text(error, lang)),
                )
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FilterDragPreview {
    Group {
        from: String,
        target: String,
        after: bool,
    },
    Filter {
        from: usize,
        before: Option<usize>,
        group: String,
    },
}

fn filter_column_count(width: f32) -> u16 {
    (width / FILTER_COLUMN_WIDTH).floor().max(1.) as u16
}

impl FilterPanel {
    pub fn new(app: WeakEntity<LogdApp>, cx: &mut Context<Self>) -> Self {
        if let Some(app) = app.upgrade() {
            cx.observe(&app, |_, _, cx| cx.notify()).detach();
        }
        Self {
            app,
            focus: cx.focus_handle(),
            visible: true,
            columns: 1,
            collapsed_groups: HashSet::new(),
            group_rename: None,
            drag_preview: None,
            group_bounds: Vec::new(),
            row_bounds: Vec::new(),
        }
    }

    pub fn visible(&self) -> bool {
        self.visible
    }

    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.visible != visible {
            self.visible = visible;
            if !visible {
                self.cancel_filter_group_rename(cx);
            }
            cx.notify();
        }
    }

    pub(crate) fn observe_content_width(&mut self, width: Pixels, cx: &mut Context<Self>) {
        let columns = filter_column_count(width.as_f32());
        if self.columns != columns {
            self.columns = columns;
            cx.notify();
        }
    }

    pub(crate) fn toggle_group(&mut self, group: String, cx: &mut Context<Self>) {
        if !self.collapsed_groups.insert(group.clone()) {
            self.collapsed_groups.remove(&group);
        }
        cx.notify();
    }

    pub(crate) fn begin_filter_group_rename(
        &mut self,
        group: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = cx.new(|cx| InputState::new(window, cx).default_value(group.clone()));
        cx.subscribe_in(
            &input,
            window,
            |panel, input, event: &InputEvent, window, cx| {
                let Some(draft) = panel
                    .group_rename
                    .as_mut()
                    .filter(|draft| draft.input == *input)
                else {
                    return;
                };
                match event {
                    InputEvent::PressEnter { .. } => panel.commit_filter_group_rename(window, cx),
                    InputEvent::Blur => panel.cancel_filter_group_rename(cx),
                    InputEvent::Change if draft.error.take().is_some() => cx.notify(),
                    _ => {}
                }
            },
        )
        .detach();
        self.group_rename = Some(FilterGroupRename {
            group,
            input: input.clone(),
            error: None,
        });
        window.focus(&input.read(cx).focus_handle(cx), cx);
        input.update(cx, |input, cx| input.select_all(window, cx));
        cx.notify();
    }

    pub(crate) fn cancel_filter_group_rename(&mut self, cx: &mut Context<Self>) {
        if self.group_rename.take().is_some() {
            cx.notify();
        }
    }

    fn commit_filter_group_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(draft), Some(app)) = (self.group_rename.as_mut(), self.app.upgrade()) else {
            return;
        };
        let value = draft.input.read(cx).value();
        let name = value.trim();
        match app.update(cx, |app, cx| {
            app.rename_filter_group(&draft.group, name, cx)
        }) {
            Ok(changed) => {
                if changed {
                    let was_collapsed = self.collapsed_groups.remove(&draft.group);
                    self.collapsed_groups.remove(name);
                    if was_collapsed {
                        self.collapsed_groups.insert(name.to_owned());
                    }
                }
                self.cancel_filter_group_rename(cx);
                window.focus(&self.focus, cx);
            }
            Err(error) => {
                draft.error = Some(error);
                cx.notify();
            }
        }
    }

    /// On the UI thread, expand the destination group for a saved rule.
    pub(crate) fn reveal_group(&mut self, group: &str, cx: &mut Context<Self>) {
        if self.collapsed_groups.remove(group) {
            cx.notify();
        }
    }

    pub(crate) fn set_drag_preview(
        &mut self,
        preview: Option<FilterDragPreview>,
        cx: &mut Context<Self>,
    ) {
        if self.drag_preview != preview {
            self.drag_preview = preview;
            cx.notify();
        }
    }
}

impl BasePanel for FilterPanel {
    fn panel_name(&self) -> &'static str {
        FILTER_PANEL
    }

    fn visible(&self, _: &App) -> bool {
        self.visible
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn dump(&self, _: &App) -> PanelState {
        visibility_state(FILTER_PANEL, self.visible)
    }
}

impl Panel for FilterPanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.app
            .upgrade()
            .map(|app| text(Key::FilterPanel, app.read(cx).language()).to_string())
            .unwrap_or_else(|| "Filters".to_string())
    }

    fn title_suffix(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let language = self
            .app
            .upgrade()
            .map(|app| app.read(cx).language())
            .unwrap_or(Language::EnUs);
        let (has_filters, all_filters_enabled) = self
            .app
            .upgrade()
            .map(|app| {
                let state = app.read(cx);
                (state.has_filters(), state.all_filters_enabled())
            })
            .unwrap_or((false, false));
        let select_all_app = self.app.clone();
        let add_filter_app = self.app.clone();
        Some(
            h_flex()
                .items_center()
                .gap_1()
                .when(has_filters, |controls| {
                    controls.child(
                        Checkbox::new("filter-select-all")
                            .small()
                            .checked(all_filters_enabled)
                            .tab_stop(false)
                            .accessibility_label(text(Key::SelectAll, language))
                            .tooltip(text(Key::SelectAll, language))
                            .on_click(move |checked, _, cx| {
                                select_all_app
                                    .update(cx, |app, cx| app.set_all_filters_enabled(*checked, cx))
                                    .ok();
                            }),
                    )
                })
                .child(
                    Button::new("filter-add")
                        .icon(IconName::Plus)
                        .xsmall()
                        .ghost()
                        .tab_stop(false)
                        .accessibility_label(text(Key::AddFilter, language))
                        .tooltip(text(Key::AddFilter, language))
                        .on_click(move |_, window, cx| {
                            add_filter_app
                                .update(cx, |app, cx| app.begin_add_filter(window, cx))
                                .ok();
                        }),
                ),
        )
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }

    fn toolbar_buttons(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Vec<Button>> {
        let language = self
            .app
            .upgrade()
            .map(|app| app.read(cx).language())
            .unwrap_or(Language::EnUs);
        Some(vec![close_tool_panel_button(
            "close-filter-panel",
            FILTER_PANEL,
            self.app.clone(),
            language,
        )])
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Toolbar)
    }
}

impl EventEmitter<PanelEvent> for FilterPanel {}

impl Focusable for FilterPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for FilterPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !cx.has_active_drag() {
            self.drag_preview = None;
        }
        self.group_bounds.clear();
        self.row_bounds.clear();
        self.app
            .upgrade()
            .map(|app| {
                LogdApp::render_filters(
                    &app,
                    self.columns,
                    self.collapsed_groups.clone(),
                    self.drag_preview.clone(),
                    self.group_rename.as_ref(),
                    window,
                    cx,
                )
            })
            .unwrap_or_else(|| div().into_any_element())
    }
}

/// User-selected log lines. Selection belongs to the panel so Ctrl/Shift
/// interactions remain intact while individual LogViews redraw.
pub struct MarkPanel {
    app: WeakEntity<LogdApp>,
    focus: FocusHandle,
    visible: bool,
    selected: BTreeSet<(PathBuf, u64)>,
    selection_anchor: Option<(PathBuf, u64)>,
    current_line: Option<(PathBuf, u64)>,
}

impl MarkPanel {
    pub fn new(app: WeakEntity<LogdApp>, cx: &mut Context<Self>) -> Self {
        if let Some(app) = app.upgrade() {
            cx.observe(&app, |_, _, cx| cx.notify()).detach();
        }
        Self {
            app,
            focus: cx.focus_handle(),
            visible: true,
            selected: BTreeSet::new(),
            selection_anchor: None,
            current_line: None,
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

    fn select(
        &mut self,
        key: (PathBuf, u64),
        index: usize,
        keys: &[(PathBuf, u64)],
        additive: bool,
        extend: bool,
        cx: &mut Context<Self>,
    ) {
        self.current_line = Some(key.clone());
        if extend {
            let anchor = self.selection_anchor.clone().unwrap_or_else(|| key.clone());
            let anchor_index = keys
                .iter()
                .position(|candidate| *candidate == anchor)
                .unwrap_or(index);
            if !additive {
                self.selected.clear();
            }
            for candidate in &keys[anchor_index.min(index)..=anchor_index.max(index)] {
                self.selected.insert(candidate.clone());
            }
        } else if additive {
            if !self.selected.insert(key.clone()) {
                self.selected.remove(&key);
            }
            self.selection_anchor = Some(key);
        } else {
            self.selected.clear();
            self.selected.insert(key.clone());
            self.selection_anchor = Some(key);
        }
        cx.notify();
    }

    fn select_all(&mut self, keys: &[(PathBuf, u64)], cx: &mut Context<Self>) {
        self.selected = keys.iter().cloned().collect();
        self.selection_anchor = keys.first().cloned();
        if self
            .current_line
            .as_ref()
            .is_none_or(|current| !self.selected.contains(current))
        {
            self.current_line = keys.first().cloned();
        }
        cx.notify();
    }

    fn selected_lines(&self) -> Vec<(PathBuf, u64)> {
        self.selected.iter().cloned().collect()
    }

    fn selected_lines_for_context(
        &mut self,
        key: (PathBuf, u64),
        cx: &mut Context<Self>,
    ) -> Vec<(PathBuf, u64)> {
        self.current_line = Some(key.clone());
        if !self.selected.contains(&key) {
            self.selected.clear();
            self.selected.insert(key.clone());
            self.selection_anchor = Some(key);
            cx.notify();
        }
        self.selected_lines()
    }

    pub(crate) fn prune_selection(&mut self, removed: &[(PathBuf, u64)], cx: &mut Context<Self>) {
        self.selected.retain(|selected| !removed.contains(selected));
        if self
            .selection_anchor
            .as_ref()
            .is_some_and(|anchor| removed.contains(anchor))
        {
            self.selection_anchor = None;
        }
        if self
            .current_line
            .as_ref()
            .is_some_and(|current| removed.contains(current))
        {
            self.current_line = self.selected.iter().next().cloned();
        }
        cx.notify();
    }

    fn on_key(
        &mut self,
        event: &KeyDownEvent,
        keys: &[(PathBuf, u64)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.focus.is_focused(window)
            || !crate::platform::primary_modifier(&event.keystroke.modifiers)
        {
            return;
        }
        match event.keystroke.key.as_str() {
            "a" => {
                self.select_all(keys, cx);
                cx.stop_propagation();
            }
            "c" if !self.selected.is_empty() => {
                let selected = self.selected_lines();
                if let Some(app) = self.app.upgrade() {
                    app.update(cx, |app, cx| app.copy_marked_lines(&selected, cx));
                }
                cx.stop_propagation();
            }
            _ => {}
        }
    }

    fn render_mark_row(
        &self,
        mark: &MarkedLogLine,
        index: usize,
        keys: Arc<Vec<(PathBuf, u64)>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let language = self
            .app
            .upgrade()
            .map(|app| app.read(cx).language())
            .unwrap_or(Language::EnUs);
        let key = (mark.path.clone(), mark.file_line);
        let selected = self.selected.contains(&key);
        let app = self.app.clone();
        let arrow_app = self.app.clone();
        let reveal_app = self.app.clone();
        let remove_panel = cx.entity().downgrade();
        let select_key = key.clone();
        let right_key = key.clone();
        let left_keys = keys.clone();
        let context_key = key.clone();
        let (path, file_line) = key.clone();
        let style = mark
            .row
            .as_ref()
            .map(|row| LogRowStyle::new(row, mark.matcher.filters()));
        let background = style.as_ref().and_then(LogRowStyle::background);
        let content = div()
            .flex_none()
            .min_w(px(12.))
            .min_h(px(16.))
            .whitespace_nowrap()
            .when_some(style, |el, style| {
                style
                    .apply_text(el)
                    .child(style.styled_text(palette.search_foreground))
            });
        h_flex()
            .id(("mark-row", index))
            .min_h(px(24.))
            .w_auto()
            .min_w_full()
            .px_2()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(palette.border)
            .when_some(background, |row, color| row.bg(color))
            .when(selected && background.is_none(), |row| {
                row.bg(palette.selection)
            })
            .when(selected && background.is_some(), |row| {
                row.border_color(palette.tab_active_indicator)
            })
            .when(!selected && background.is_none(), |row| {
                row.hover(|row| row.bg(palette.control_hover))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    this.select(
                        select_key.clone(),
                        index,
                        left_keys.as_slice(),
                        crate::platform::primary_modifier(&event.modifiers),
                        event.modifiers.shift,
                        cx,
                    );
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _, window, cx| {
                    window.focus(&this.focus, cx);
                    this.selected_lines_for_context(right_key.clone(), cx);
                }),
            )
            .child(
                div()
                    .id(("unmark-arrow", index))
                    .flex()
                    .flex_none()
                    .w(px(16.))
                    .h_full()
                    .items_center()
                    .justify_center()
                    .text_color(palette.tab_active_indicator)
                    .tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(text(Key::Unmark, language))
                            .build(window, cx)
                    })
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        cx.stop_propagation();
                        arrow_app
                            .update(cx, |app, cx| app.unmark_lines(&[key.clone()], cx))
                            .ok();
                    })
                    .child(Icon::new(IconName::ArrowRight).xsmall()),
            )
            .child(
                div()
                    .id(("mark-source", index))
                    .flex_none()
                    .min_w(px(52.))
                    .text_right()
                    .text_color(palette.muted)
                    .whitespace_nowrap()
                    .child((mark.file_line + 1).to_string()),
            )
            .child(
                content
                    .id(("mark-log-text", index))
                    .on_double_click(move |_, _, cx| {
                        reveal_app
                            .update(cx, |app, cx| app.reveal_log_line(&path, file_line, cx))
                            .ok();
                    }),
            )
            .context_menu(move |menu, _window, cx| {
                let remove_app = app.clone();
                let copy_app = app.clone();
                let selected = remove_panel
                    .update(cx, |panel, cx| {
                        panel.selected_lines_for_context(context_key.clone(), cx)
                    })
                    .unwrap_or_default();
                let copy_selected = selected.clone();
                menu.item(PopupMenuItem::new(text(Key::Copy, language)).on_click(
                    move |_, _, cx| {
                        copy_app
                            .update(cx, |app, cx| app.copy_marked_lines(&copy_selected, cx))
                            .ok();
                    },
                ))
                .item(
                    PopupMenuItem::new(text(Key::Unmark, language)).on_click(move |_, _, cx| {
                        remove_app
                            .update(cx, |app, cx| app.unmark_lines(&selected, cx))
                            .ok();
                    }),
                )
            })
            .into_any_element()
    }
}

impl BasePanel for MarkPanel {
    fn panel_name(&self) -> &'static str {
        MARK_PANEL
    }

    fn visible(&self, _: &App) -> bool {
        self.visible
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn dump(&self, _: &App) -> PanelState {
        visibility_state(MARK_PANEL, self.visible)
    }
}

impl Panel for MarkPanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(app) = self.app.upgrade() else {
            return text(Key::Marks, Language::EnUs).to_string();
        };
        let app = app.read(cx);
        let base = text(Key::Marks, app.language());
        self.current_line
            .as_ref()
            .and_then(|(path, file_line)| {
                app.marked_line_title(path, *file_line, cx)
                    .map(|title| format!("{base} - {title}"))
            })
            .unwrap_or_else(|| base.to_string())
    }

    fn title_suffix(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let count = self
            .app
            .upgrade()
            .map(|app| app.read(cx).marked_line_count(cx))
            .unwrap_or_default();
        Some(
            div()
                .text_size(theme::ui_text_size(12.))
                .text_color(theme::palette(cx).muted)
                .child(count.to_string()),
        )
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }

    fn toolbar_buttons(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<Vec<Button>> {
        let language = self
            .app
            .upgrade()
            .map(|app| app.read(cx).language())
            .unwrap_or(Language::EnUs);
        Some(vec![close_tool_panel_button(
            "close-mark-panel",
            MARK_PANEL,
            self.app.clone(),
            language,
        )])
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Toolbar)
    }
}

impl EventEmitter<PanelEvent> for MarkPanel {}

impl Focusable for MarkPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for MarkPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::palette(cx);
        let marks = self
            .app
            .upgrade()
            .map(|app| app.read(cx).marked_line_previews(cx))
            .unwrap_or_default();
        let keys = Arc::new(
            marks
                .iter()
                .map(|mark| (mark.path.clone(), mark.file_line))
                .collect::<Vec<_>>(),
        );
        let rows = marks
            .iter()
            .enumerate()
            .map(|(index, mark)| self.render_mark_row(mark, index, keys.clone(), window, cx))
            .collect::<Vec<_>>();
        let empty_label = self
            .app
            .upgrade()
            .map(|app| text(Key::NoMarkedLines, app.read(cx).language()))
            .unwrap_or_else(|| text(Key::NoMarkedLines, Language::EnUs));

        v_flex()
            .id("mark-panel")
            .track_focus(&self.focus)
            .size_full()
            .min_h_0()
            .bg(palette.background)
            .text_color(palette.foreground)
            .text_size(theme::ui_text_size(12.))
            .on_key_down(cx.listener(move |this, event, window, cx| {
                this.on_key(event, keys.as_slice(), window, cx)
            }))
            .when(marks.is_empty(), |panel| {
                panel.child(
                    div()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .text_color(palette.muted)
                        .child(empty_label),
                )
            })
            .when(!marks.is_empty(), |panel| {
                panel.child(
                    div()
                        .id("mark-list")
                        .flex_1()
                        .min_h_0()
                        .overflow_scrollbar()
                        .children(rows),
                )
            })
    }
}

pub struct SearchResultsPanel {
    app: WeakEntity<LogdApp>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    collapsed_files: HashSet<PathBuf>,
    selected_line: Option<(PathBuf, u64)>,
    content_width: f32,
    visible: bool,
}

pub struct RegexTablePanel {
    app: WeakEntity<LogdApp>,
    focus: FocusHandle,
    visible: bool,
    pages: Vec<RegexTablePage>,
    active_page: usize,
    next_page_id: u64,
}

struct RegexTablePage {
    id: u64,
    pattern: String,
    header_inputs: HashMap<String, Entity<InputState>>,
    table: RecordTable,
    table_pattern: String,
    input: Option<RegexInput>,
    input_message: Option<Key>,
    running: bool,
    progress: Option<Arc<logd_core::Progress>>,
    generation: u64,
    table_revision: u64,
    rendered_table_key: String,
    table_state: Entity<TableState<RegexTableDelegate>>,
    chart: RegexChartView,
}

struct RegexInput {
    source: Weak<logd_core::FileSource>,
    index: Weak<logd_core::LineIndex>,
    encoding: logd_core::Encoding,
    range: String,
}

impl RegexInput {
    fn matches_source(&self, doc: &logd_core::Document, uses_regex: bool) -> bool {
        self.matches(doc.source(), doc.index(), doc.encoding(), uses_regex)
    }

    fn matches(
        &self,
        source: &Arc<logd_core::FileSource>,
        index: &Arc<logd_core::LineIndex>,
        encoding: logd_core::Encoding,
        uses_regex: bool,
    ) -> bool {
        self.source.as_ptr() == Arc::as_ptr(source)
            && (!uses_regex || self.index.as_ptr() == Arc::as_ptr(index))
            && self.encoding == encoding
    }
}

impl RegexTablePage {
    fn invalidate_extraction(&mut self, cx: &mut Context<RegexTablePanel>) {
        if let Some(progress) = self.progress.take() {
            progress.cancel();
        }
        self.generation = self.generation.wrapping_add(1);
        self.table_revision = self.table_revision.wrapping_add(1);
        self.table = RecordTable::default();
        self.table_state.update(cx, |state, cx| {
            let delegate = state.delegate_mut();
            delegate.rows = Arc::default();
            delegate.columns.clear();
            delegate.headers.clear();
            state.refresh(cx);
        });
        self.running = false;
        self.input_message = None;
        self.chart.invalidate();
    }
}

impl Drop for RegexTablePage {
    fn drop(&mut self) {
        if let Some(progress) = &self.progress {
            progress.cancel();
        }
    }
}

pub(crate) struct RegexTableDelegate {
    columns: Vec<Column>,
    rows: Arc<Vec<Vec<String>>>,
    headers: Vec<Entity<InputState>>,
}

impl Default for RegexTableDelegate {
    fn default() -> Self {
        Self {
            columns: Vec::new(),
            rows: Arc::new(Vec::new()),
            headers: Vec::new(),
        }
    }
}

impl TableDelegate for RegexTableDelegate {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        self.columns[col_ix].clone()
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        self.headers
            .get(col_ix)
            .map(|input| {
                Input::new(input)
                    .small()
                    .appearance(false)
                    .into_any_element()
            })
            .unwrap_or_else(|| div().into_any_element())
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div().size_full().overflow_hidden().text_ellipsis().child(
            self.rows
                .get(row_ix)
                .and_then(|row| row.get(col_ix))
                .cloned()
                .unwrap_or_default(),
        )
    }

    fn cell_text(&self, row_ix: usize, col_ix: usize, _: &App) -> String {
        self.rows
            .get(row_ix)
            .and_then(|row| row.get(col_ix))
            .cloned()
            .unwrap_or_default()
    }
}

impl RegexTablePanel {
    pub fn new(app: WeakEntity<LogdApp>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        if let Some(app_entity) = app.upgrade() {
            cx.observe(&app_entity, |_, _, cx| cx.notify()).detach();
        }
        Self {
            app,
            focus: cx.focus_handle(),
            visible: true,
            pages: vec![new_regex_page(1, window, cx)],
            active_page: 0,
            next_page_id: 2,
        }
    }

    fn active(&self) -> &RegexTablePage {
        &self.pages[self.active_page]
    }

    fn active_mut(&mut self) -> &mut RegexTablePage {
        &mut self.pages[self.active_page]
    }

    pub(crate) fn page_tabs(&self) -> Vec<(u64, bool)> {
        self.pages
            .iter()
            .enumerate()
            .map(|(index, page)| (page.id, index == self.active_page))
            .collect()
    }

    pub(crate) fn select_page(
        &mut self,
        index: usize,
        current_pattern: String,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        if index >= self.pages.len() {
            return None;
        }
        self.active_mut().pattern = current_pattern;
        self.active_page = index;
        cx.notify();
        Some(self.active().pattern.clone())
    }

    pub(crate) fn add_page(
        &mut self,
        current_pattern: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        self.active_mut().pattern = current_pattern;
        let id = self.next_page_id;
        self.next_page_id = self.next_page_id.wrapping_add(1);
        self.pages.push(new_regex_page(id, window, cx));
        self.active_page = self.pages.len() - 1;
        cx.notify();
        String::new()
    }

    pub(crate) fn remove_active_page(
        &mut self,
        current_pattern: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> String {
        self.active_mut().pattern = current_pattern;
        self.pages.remove(self.active_page);
        if self.pages.is_empty() {
            let id = self.next_page_id;
            self.next_page_id = self.next_page_id.wrapping_add(1);
            self.pages.push(new_regex_page(id, window, cx));
        }
        self.active_page = self.active_page.min(self.pages.len() - 1);
        cx.notify();
        self.active().pattern.clone()
    }

    pub(crate) fn extract_source(
        &mut self,
        source: Arc<logd_core::FileSource>,
        index: Arc<logd_core::LineIndex>,
        encoding: logd_core::Encoding,
        pattern: String,
        range: String,
        cx: &mut Context<Self>,
    ) {
        let uses_regex = !pattern.trim().is_empty();
        let page = self.active_mut();
        if page.table_pattern == pattern
            && page.input.as_ref().is_some_and(|input| {
                input.matches(&source, &index, encoding, uses_regex) && input.range == range
            })
        {
            self.refresh_chart(cx);
            return;
        }
        page.invalidate_extraction(cx);
        page.pattern = pattern.clone();
        let generation = page.generation;
        let page_id = page.id;
        page.table_pattern = pattern.clone();
        let total_lines = if !uses_regex || !index.complete {
            u64::MAX
        } else {
            index.total_lines
        };
        let line_range = parse_line_range(&range, total_lines);
        page.input = Some(RegexInput {
            source: Arc::downgrade(&source),
            index: Arc::downgrade(&index),
            encoding,
            range,
        });
        let Ok(line_range) = line_range else {
            page.input_message = Some(Key::RegexRangeInvalid);
            cx.notify();
            return;
        };
        if uses_regex && !index.complete {
            page.input_message = Some(Key::RegexTableWaitingForIndex);
            cx.notify();
            return;
        }
        page.running = true;
        let progress_total = line_range
            .as_ref()
            .map(|range| range.end.saturating_sub(range.start))
            .unwrap_or(index.total_lines)
            .max(1);
        let progress = Arc::new(logd_core::Progress::new(progress_total));
        page.progress = Some(progress.clone());
        cx.notify();

        let weak = cx.entity().downgrade();
        let app = self.app.clone();
        let executor = cx.background_executor().clone();
        let poll_panel = weak.clone();
        let poll_app = app.clone();
        let poll_executor = executor.clone();
        cx.spawn(async move |_, cx| loop {
            poll_executor
                .timer(std::time::Duration::from_millis(33))
                .await;
            let running = poll_panel
                .update(cx, |panel, _| {
                    panel
                        .pages
                        .iter()
                        .find(|page| page.id == page_id)
                        .is_some_and(|page| page.generation == generation && page.running)
                })
                .unwrap_or(false);
            if let Some(app) = poll_app.upgrade() {
                app.update(cx, |_, cx| cx.notify());
            }
            if !running {
                break;
            }
        })
        .detach();
        cx.spawn(async move |_, cx| {
            executor.timer(std::time::Duration::from_millis(300)).await;
            if progress.is_cancelled() {
                return;
            }
            let table = executor
                .spawn(async move {
                    extract_source(
                        source,
                        index,
                        encoding,
                        &pattern,
                        line_range,
                        usize::MAX,
                        Some(&progress),
                    )
                })
                .await;
            weak.update(cx, |panel, cx| {
                let Some(page) = panel.pages.iter_mut().find(|page| page.id == page_id) else {
                    return;
                };
                if page.generation != generation {
                    return;
                }
                page.table = table;
                page.running = false;
                page.progress = None;
                page.table_revision = page.table_revision.wrapping_add(1);
                if panel.active().id == page_id {
                    panel.refresh_chart(cx);
                }
                cx.notify();
            })
            .ok();
            if let Some(app) = app.upgrade() {
                app.update(cx, |_, cx| cx.notify());
            }
        })
        .detach();
    }

    pub(crate) fn clear_extraction(&mut self, cx: &mut Context<Self>) {
        let page = self.active_mut();
        if page.input.take().is_none() {
            return;
        }
        page.invalidate_extraction(cx);
        cx.notify();
    }

    pub(crate) fn input_message(&self) -> Option<Key> {
        self.active().input_message
    }

    pub(crate) fn has_input(&self) -> bool {
        self.active().input.is_some()
    }

    pub(crate) fn has_current_source(&self, doc: &logd_core::Document) -> bool {
        let page = self.active();
        page.input
            .as_ref()
            .is_some_and(|input| input.matches_source(doc, !page.table_pattern.trim().is_empty()))
    }

    pub(crate) fn table_key(&self, pattern: &str) -> String {
        format!("regex:{pattern}:{}", self.active().table_revision)
    }

    pub(crate) fn current_table(&self, pattern: &str) -> RecordTable {
        let page = self.active();
        if page.table_pattern == pattern {
            page.table.clone()
        } else {
            RecordTable::default()
        }
    }

    pub(crate) fn is_running(&self, pattern: &str) -> bool {
        let page = self.active();
        page.running && page.table_pattern == pattern
    }

    pub(crate) fn progress(&self, pattern: &str) -> Option<f32> {
        let page = self.active();
        if page.running && page.table_pattern == pattern {
            page.progress.as_ref().map(|progress| progress.fraction())
        } else {
            None
        }
    }

    fn result_rows(&self) -> usize {
        self.active().table.rows.len()
    }

    pub(crate) fn sync_virtual_table(
        &mut self,
        key: String,
        table: &RecordTable,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active().rendered_table_key == key {
            return;
        }
        let page = self.active_mut();
        page.table = table.clone();
        for column in &table.columns {
            if page.header_inputs.contains_key(column) {
                continue;
            }
            let input = cx.new(|cx| InputState::new(window, cx).default_value(column.clone()));
            // The InputState owns the edited header. Do not subscribe back to
            // the parent panel: doing so re-enters DataTable header rendering.
            page.header_inputs.insert(column.clone(), input);
        }
        let columns = table
            .columns
            .iter()
            .map(|column| Column::new(column.clone(), column.clone()).width(180.))
            .collect();
        let headers = table
            .columns
            .iter()
            .filter_map(|column| page.header_inputs.get(column).cloned())
            .collect();
        let rows = table.rows.clone();
        page.table_state.update(cx, |state, cx| {
            let delegate = state.delegate_mut();
            delegate.columns = columns;
            delegate.headers = headers;
            delegate.rows = rows;
            state.refresh(cx);
            cx.notify();
        });
        page.rendered_table_key = key;
    }

    pub(crate) fn data_table(&self) -> DataTable<RegexTableDelegate> {
        DataTable::new(&self.active().table_state)
            .bordered(false)
            .scrollbar_visible(true, true)
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !crate::platform::primary_modifier(&event.keystroke.modifiers)
            || event.keystroke.key != "c"
        {
            return;
        }
        let table_state = self.active().table_state.clone();
        let table_focused = table_state.read(cx).focus_handle(cx).is_focused(window);
        if !table_focused {
            return;
        }
        let value = table_state
            .read(cx)
            .selected_cell()
            .and_then(|(row, column)| self.active().table.rows.get(row)?.get(column))
            .cloned();
        if let Some(value) = value {
            cx.write_to_clipboard(value.into());
            cx.stop_propagation();
        }
    }

    pub(crate) fn export_csv(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let page = self.active();
        if page.table.rows.is_empty() {
            return;
        }
        let headers = page
            .table
            .columns
            .iter()
            .map(|column| {
                page.header_inputs
                    .get(column)
                    .map(|input| input.read(cx).value().to_string())
                    .unwrap_or_else(|| column.clone())
            })
            .collect::<Vec<_>>();
        let rows = page.table.rows.clone();
        let page_id = page.id;
        let target = cx.prompt_for_new_path(
            std::path::Path::new("."),
            Some(&format!("regex-table-{page_id}.csv")),
        );
        let executor = cx.background_executor().clone();
        cx.spawn_in(window, async move |_, _| {
            let Some(target) = target.await.ok().and_then(Result::ok).flatten() else {
                return;
            };
            let _ = executor
                .spawn(async move { write_regex_csv(target, headers, rows) })
                .await;
        })
        .detach();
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
}

fn new_regex_page(
    id: u64,
    window: &mut Window,
    cx: &mut Context<RegexTablePanel>,
) -> RegexTablePage {
    let table_state = cx.new(|cx| {
        TableState::new(RegexTableDelegate::default(), window, cx)
            .col_selectable(false)
            .row_selectable(false)
            .cell_selectable(true)
            .row_header(false)
            .col_movable(false)
            .sortable(false)
    });
    cx.subscribe_in(
        &table_state,
        window,
        move |panel, table, event: &TableEvent, window, cx| {
            if let TableEvent::SelectCell(row, _) = event {
                window.focus(&table.read(cx).focus_handle(cx), cx);
                let target = panel
                    .pages
                    .iter()
                    .find(|page| page.id == id)
                    .and_then(|page| {
                        Some((
                            page.table.source_path.clone()?,
                            *page.table.source_lines.get(*row)?,
                        ))
                    });
                if let Some((path, file_line)) = target {
                    if let Some(app) = panel.app.upgrade() {
                        app.update(cx, |app, cx| app.reveal_log_line(&path, file_line, cx));
                    }
                }
            }
        },
    )
    .detach();
    RegexTablePage {
        id,
        pattern: String::new(),
        header_inputs: HashMap::new(),
        table: RecordTable::default(),
        table_pattern: String::new(),
        input: None,
        input_message: None,
        running: false,
        progress: None,
        generation: 0,
        table_revision: 0,
        rendered_table_key: String::new(),
        table_state,
        chart: RegexChartView::new(id, window, cx),
    }
}

fn write_regex_csv(
    path: PathBuf,
    headers: Vec<String>,
    rows: Arc<Vec<Vec<String>>>,
) -> anyhow::Result<()> {
    use std::io::{BufWriter, Write as _};
    let mut writer = BufWriter::new(std::fs::File::create(path)?);
    writeln!(
        writer,
        "{}",
        headers
            .iter()
            .map(|value| csv_field(value))
            .collect::<Vec<_>>()
            .join(",")
    )?;
    for row in rows.iter() {
        writeln!(
            writer,
            "{}",
            row.iter()
                .map(|value| csv_field(value))
                .collect::<Vec<_>>()
                .join(",")
        )?;
    }
    writer.flush()?;
    Ok(())
}

fn csv_field(value: &str) -> String {
    if value.contains([',', '"', '\r', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

#[cfg(test)]
mod regex_table_csv_tests {
    use super::csv_field;

    #[test]
    fn csv_fields_escape_commas_quotes_and_newlines() {
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("a\"b"), "\"a\"\"b\"");
        assert_eq!(csv_field("a\nb"), "\"a\nb\"");
    }
}

impl BasePanel for RegexTablePanel {
    fn panel_name(&self) -> &'static str {
        REGEX_TABLE_PANEL
    }
    fn visible(&self, _: &App) -> bool {
        self.visible
    }
    fn closable(&self, _: &App) -> bool {
        false
    }
    fn dump(&self, _: &App) -> PanelState {
        visibility_state(REGEX_TABLE_PANEL, self.visible)
    }
}
impl Panel for RegexTablePanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.app
            .upgrade()
            .map(|app| text(Key::RegexTable, app.read(cx).language()).to_string())
            .unwrap_or_else(|| "Regex Table".into())
    }
    fn title_suffix(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let language = self
            .app
            .upgrade()
            .map(|app| app.read(cx).language())
            .unwrap_or(Language::EnUs);
        let add_tip = if language == Language::ZhCn {
            "新建正则表格标签"
        } else {
            "New regex table tab"
        };
        let remove_tip = if language == Language::ZhCn {
            "删除当前正则表格标签"
        } else {
            "Delete current regex table tab"
        };
        let export_tip = if language == Language::ZhCn {
            "导出当前表格为 CSV"
        } else {
            "Export current table as CSV"
        };
        let result_rows = format!("{} {}", self.result_rows(), text(Key::Lines, language));
        let add_app = self.app.clone();
        let remove_app = self.app.clone();
        let export_app = self.app.clone();
        Some(
            h_flex()
                .gap_1()
                .text_color(theme::palette(cx).muted)
                .child(div().mr_2().child(result_rows))
                .child(
                    Button::new("regex-table-add-page")
                        .icon(IconName::Plus)
                        .xsmall()
                        .ghost()
                        .tab_stop(false)
                        .accessibility_label(add_tip)
                        .tooltip(add_tip)
                        .on_click(move |_, window, cx| {
                            if let Some(app) = add_app.upgrade() {
                                app.update(cx, |app, cx| app.add_regex_table_page(window, cx));
                            }
                        }),
                )
                .child(
                    Button::new("regex-table-remove-page")
                        .icon(IconName::Minus)
                        .xsmall()
                        .ghost()
                        .tab_stop(false)
                        .accessibility_label(remove_tip)
                        .tooltip(remove_tip)
                        .on_click(move |_, window, cx| {
                            if let Some(app) = remove_app.upgrade() {
                                app.update(cx, |app, cx| app.remove_regex_table_page(window, cx));
                            }
                        }),
                )
                .child(
                    Button::new("regex-table-export-csv")
                        .children(vec![svg()
                            .data(EXPORT_ICON)
                            .size(px(16.))
                            .flex_none()
                            .text_color(theme::palette(cx).foreground)
                            .into_any_element()])
                        .xsmall()
                        .ghost()
                        .tab_stop(false)
                        .accessibility_label(export_tip)
                        .tooltip(export_tip)
                        .on_click(move |_, window, cx| {
                            if let Some(app) = export_app.upgrade() {
                                app.update(cx, |app, cx| app.export_regex_table_csv(window, cx));
                            }
                        }),
                ),
        )
    }
    fn inner_padding(&self, _: &App) -> bool {
        false
    }
    fn toolbar_buttons(&mut self, _: &mut Window, cx: &mut Context<Self>) -> Option<Vec<Button>> {
        let language = self
            .app
            .upgrade()
            .map(|app| app.read(cx).language())
            .unwrap_or(Language::EnUs);
        Some(vec![close_tool_panel_button(
            "close-regex-table-panel",
            REGEX_TABLE_PANEL,
            self.app.clone(),
            language,
        )])
    }
    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Toolbar)
    }
}
impl EventEmitter<PanelEvent> for RegexTablePanel {}
impl Focusable for RegexTablePanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
impl Render for RegexTablePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = self
            .app
            .upgrade()
            .map(|app| LogdApp::render_regex_table(&app, self, window, cx))
            .unwrap_or_else(|| div().into_any_element());
        div()
            .id("regex-table-panel-content")
            .size_full()
            .on_key_down(cx.listener(Self::on_key))
            .child(content)
    }
}

impl SearchResultsPanel {
    pub fn new(app: WeakEntity<LogdApp>, cx: &mut Context<Self>) -> Self {
        Self {
            app,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            collapsed_files: HashSet::new(),
            selected_line: None,
            content_width: 720.0,
            visible: true,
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

    pub fn reset_scroll(&mut self) {
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.scroll
            .0
            .borrow()
            .base_handle
            .set_offset(point(px(0.), px(0.)));
        self.collapsed_files.clear();
        self.selected_line = None;
        self.content_width = 720.0;
    }

    pub(crate) fn select_line(
        &mut self,
        path: PathBuf,
        file_line: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus, cx);
        self.selected_line = Some((path, file_line));
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.focus.is_focused(window)
            || !crate::platform::primary_modifier(&event.keystroke.modifiers)
            || event.keystroke.key != "c"
        {
            return;
        }
        let Some(selected) = self.selected_line.clone() else {
            return;
        };
        if let Some(app) = self.app.upgrade() {
            app.update(cx, |app, cx| app.copy_log_lines(&[selected], cx));
        }
        cx.stop_propagation();
    }

    pub(crate) fn toggle_file(&mut self, path: PathBuf, row: usize, cx: &mut Context<Self>) {
        if !self.collapsed_files.remove(&path) {
            self.collapsed_files.insert(path);
        }
        self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        cx.notify();
    }

    pub(crate) fn observe_content_width(&mut self, width: f32, cx: &mut Context<Self>) {
        if width > self.content_width {
            self.content_width = width;
            cx.notify();
        }
    }
}

impl BasePanel for SearchResultsPanel {
    fn panel_name(&self) -> &'static str {
        SEARCH_RESULTS_PANEL
    }

    fn visible(&self, _: &App) -> bool {
        self.visible
    }

    fn closable(&self, _: &App) -> bool {
        false
    }

    fn dump(&self, _: &App) -> PanelState {
        visibility_state(SEARCH_RESULTS_PANEL, self.visible)
    }
}

impl Panel for SearchResultsPanel {
    fn title(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.app
            .upgrade()
            .map(|app| text(Key::SearchResults, app.read(cx).language()).to_string())
            .unwrap_or_else(|| "Search Results".to_string())
    }

    fn title_suffix(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let palette = theme::palette(cx);
        let summary = self
            .app
            .upgrade()
            .map(|app| app.read(cx).search_results_title_summary(cx))
            .unwrap_or_else(|| "0 Matches  |  0 Files".to_string());

        Some(
            h_flex()
                .flex_shrink_0()
                .text_size(theme::ui_text_size(12.))
                .text_color(palette.muted)
                .child(summary),
        )
    }

    fn inner_padding(&self, _: &App) -> bool {
        false
    }

    fn toolbar_buttons(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Vec<Button>> {
        let language = self
            .app
            .upgrade()
            .map(|app| app.read(cx).language())
            .unwrap_or(Language::EnUs);
        Some(vec![close_tool_panel_button(
            "close-search-results-panel",
            SEARCH_RESULTS_PANEL,
            self.app.clone(),
            language,
        )])
    }

    fn zoom_control(&self, _: &App) -> Option<PanelControl> {
        Some(PanelControl::Toolbar)
    }
}

impl EventEmitter<PanelEvent> for SearchResultsPanel {}

impl Focusable for SearchResultsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for SearchResultsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let panel = cx.entity().downgrade();
        let content = self
            .app
            .upgrade()
            .map(|app| {
                LogdApp::render_search_results(
                    &app,
                    &self.scroll,
                    &self.collapsed_files,
                    self.selected_line.clone(),
                    self.content_width,
                    panel,
                    window,
                    cx,
                )
            })
            .unwrap_or_else(|| div().into_any_element());
        div()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .child(content)
    }
}

#[cfg(test)]
mod tests {
    use super::{filter_column_count, restored_visibility, visibility_state, FILTER_PANEL};
    use gpui_kit::component::dock::PanelState;

    #[test]
    fn panel_visibility_round_trips_through_json() {
        for visible in [false, true] {
            let state = visibility_state(FILTER_PANEL, visible);
            let json = serde_json::to_string(&state).unwrap();
            let restored: PanelState = serde_json::from_str(&json).unwrap();

            assert_eq!(restored.panel_name, FILTER_PANEL);
            assert_eq!(restored_visibility(&restored.info), Some(visible));
        }
    }

    #[test]
    fn filter_columns_follow_available_width() {
        assert_eq!(filter_column_count(359.), 1);
        assert_eq!(filter_column_count(720.), 2);
        assert_eq!(filter_column_count(960.), 2);
        assert_eq!(filter_column_count(1_080.), 3);
    }
}
