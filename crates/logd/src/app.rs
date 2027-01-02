//! Desktop shell and application command routing.
//!
//! Configured filters can target one tab or all imported tabs. Current-file
//! changes can defer inactive-tab scans; all-files filters rescan every tab so
//! the multi-file results panel stays current. Title-bar searches are temporary
//! and scan every tab.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonGroup, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState};
use gpui_kit::component::combobox::{Combobox, ComboboxEvent, ComboboxState};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::dock::{
    panel_handle, DockArea, DockAreaState, DockEvent, DockLayout, DockPlacement, InsertTarget,
    PanelId,
};
use gpui_kit::component::input::{Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::scroll::{ScrollableElement, Scrollbar, ScrollbarMode};
use gpui_kit::component::tab::{Tab as UiTab, TabBar};
use gpui_kit::component::{
    h_flex, v_flex, ActiveTheme as _, Disableable as _, ElementExt as _, Icon, IconName,
    InteractiveElementExt as _, Placement, Selectable as _, Sizable, WindowExt as _,
};
use logd_core::{
    fuzzy_score, mine_log_templates, read_template_hits, Encoding, FieldCatalog, FileSource,
    FilterScope, FilterSpec, HighlightMode, LogTemplateReport, LogdFile, MatcherSet,
    Progress as ScanProgress, Query, RegexHighlight, RenderRow, TatFile, TemplateHit,
    TemplateHitCursor, TEMPLATE_HIT_PAGE_SIZE,
};

use crate::i18n::{text, Key, Language, LanguagePreference};
use crate::live_log::{LiveLogEvent, LiveLogService};
use crate::log_view::{filter_keyword, AddFilterFromSelection, Loaded, LogView, MarkAdded};
use crate::settings::InterfaceTextScale;
use crate::shortcuts::{Binding, Command, Shortcuts};
use crate::theme::{self, ThemePreference};
use crate::ui::dock::{
    logd_dock_area, register_logd_panels, FilterDragPreview, FilterGroupRename, FilterPanel,
    LogPanel, LogTemplatesPanel, MarkPanel, RegexTablePanel, SearchResultsPanel,
};
use crate::ui::{settings_window::SettingsWindow, title_bar};
use crate::updater::{UpdateEvent, UpdateStatus};

struct Tab {
    view: Entity<LogView>,
    title: String,
    path: PathBuf,
    field_catalog: Arc<FieldCatalog>,
    templates: Option<TemplateJob>,
    template_filtered: bool,
}

#[derive(Clone)]
pub(crate) enum TemplateState {
    Idle,
    Running(Arc<ScanProgress>),
    Done(Arc<LogTemplateReport>),
    Cancelled,
    Failed(Arc<str>),
}

struct TemplateJob {
    generation: u64,
    source: Arc<FileSource>,
    encoding: Encoding,
    filters: Vec<FilterSpec>,
    state: TemplateState,
    inspection: Option<TemplateInspection>,
}

#[derive(Clone)]
pub(crate) struct TemplateHitView {
    pub template: usize,
    pub first: u64,
    pub selected: usize,
    pub hits: Arc<Vec<TemplateHit>>,
    pub loading: bool,
    pub failed: bool,
}

struct TemplateInspection {
    view: TemplateHitView,
    pending: Option<Arc<ScanProgress>>,
}

impl Drop for TemplateInspection {
    fn drop(&mut self) {
        if let Some(progress) = &self.pending {
            progress.cancel();
        }
    }
}

#[derive(Clone, Copy)]
struct TemplateHitRequest {
    cursor: TemplateHitCursor,
    first: u64,
    backward: bool,
    select_last: bool,
}

impl TemplateJob {
    fn current_for(&self, view: &LogView) -> bool {
        let doc = view.doc();
        Arc::ptr_eq(&self.source, doc.source()) && self.encoding == doc.encoding()
    }
}

impl Drop for TemplateJob {
    fn drop(&mut self) {
        if let TemplateState::Running(progress) = &self.state {
            progress.cancel();
        }
    }
}

/// A line shown in the Mark dock. The path and file-line pair remains stable
/// when the log's filtered view changes.
pub(crate) struct MarkedLogLine {
    pub path: PathBuf,
    pub file_line: u64,
    pub row: Option<RenderRow>,
    pub matcher: Arc<MatcherSet>,
}

#[derive(Clone)]
struct SearchResultFile {
    tab_index: usize,
    path: PathBuf,
    full_path: String,
    view: Entity<LogView>,
    lines: Arc<Vec<u64>>,
    start: usize,
    expanded: bool,
}

// Increment when the registered panel tree changes so stale persisted layouts
// cannot restore panels that no longer exist.
const DOCK_LAYOUT_VERSION: usize = 7;
struct UpdateDialog {
    app: WeakEntity<LogdApp>,
    main_window: AnyWindowHandle,
    language: Language,
    sender: Sender<UpdateEvent>,
    receiver: Receiver<UpdateEvent>,
    status: UpdateStatus,
}

impl UpdateStatus {
    fn status_action(&self) -> Option<Key> {
        match self {
            Self::Available(_) | Self::Downloading { .. } | Self::DownloadFailed { .. } => {
                Some(Key::InstallUpdate)
            }
            Self::Ready { .. } | Self::Restarting => Some(Key::RestartUpdate),
            _ => None,
        }
    }
}

impl UpdateDialog {
    fn new(app: WeakEntity<LogdApp>, main_window: AnyWindowHandle, language: Language) -> Self {
        let (sender, receiver) = std::sync::mpsc::channel();
        Self {
            app,
            main_window,
            language,
            sender,
            receiver,
            status: UpdateStatus::Idle,
        }
    }

    fn check(&mut self, cx: &mut Context<Self>) {
        if !matches!(
            self.status,
            UpdateStatus::Idle | UpdateStatus::UpToDate | UpdateStatus::CheckFailed(_)
        ) {
            return;
        }
        self.status = UpdateStatus::Checking;
        crate::updater::check_for_update(self.sender.clone());
        Self::watch_events(cx);
    }

    fn download(&mut self, cx: &mut Context<Self>) {
        let release = match &self.status {
            UpdateStatus::Available(release) | UpdateStatus::DownloadFailed { release, .. } => {
                release.clone()
            }
            _ => return,
        };
        self.status = UpdateStatus::Downloading {
            release: release.clone(),
            downloaded: 0,
            total: release.size,
        };
        crate::updater::download_update(release, self.sender.clone());
        Self::watch_events(cx);
    }

    fn watch_events(cx: &mut Context<Self>) {
        cx.notify();
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(50))
                .await;
            let busy = this
                .update(cx, |state, cx| {
                    let mut changed = false;
                    while let Ok(event) = state.receiver.try_recv() {
                        state.status.apply(event);
                        changed = true;
                    }
                    if changed {
                        cx.notify();
                    }
                    state.status.is_busy()
                })
                .unwrap_or(false);
            if !busy {
                break;
            }
        })
        .detach();
    }

    fn start_install(&mut self, cx: &mut Context<Self>) -> bool {
        let UpdateStatus::Ready { staged, error } = &mut self.status else {
            return false;
        };
        match staged.install() {
            Ok(()) => self.status = UpdateStatus::Restarting,
            Err(failure) => *error = Some(failure.to_string()),
        }
        cx.notify();
        matches!(self.status, UpdateStatus::Restarting)
    }

    fn click(update: &Entity<Self>, window: &mut Window, cx: &mut App) {
        let state = update.read(cx);
        if matches!(state.status, UpdateStatus::Ready { .. }) {
            if let Some(app) = state.app.upgrade() {
                let main_window = state.main_window;
                if main_window.window_id() == window.window_handle().window_id() {
                    app.update(cx, |app, cx| app.request_update_restart(window, cx));
                } else {
                    // Keep restart confirmation on the main workspace, not the auxiliary window.
                    let _ = main_window.update(cx, |_, window, cx| {
                        window.activate_window();
                        app.update(cx, |app, cx| app.request_update_restart(window, cx));
                    });
                }
            }
        } else {
            update.update(cx, |this, cx| {
                if this.status.status_action().is_some() {
                    this.download(cx);
                } else {
                    this.check(cx);
                }
            });
        }
    }

    fn details(&self) -> String {
        let label = |key| text(key, self.language);
        match &self.status {
            UpdateStatus::Idle => label(Key::UpdateIdle).into(),
            UpdateStatus::Checking => label(Key::CheckingForUpdates).into(),
            UpdateStatus::Available(release) => {
                format!("{}: {}", label(Key::UpdateAvailable), release.version)
            }
            UpdateStatus::Downloading {
                release,
                downloaded,
                total,
            } => format!(
                "{} {} ({:.0}%, {} / {})",
                label(Key::DownloadingUpdate),
                release.version,
                self.status.progress().unwrap_or(0.),
                format_download_size(*downloaded),
                format_download_size(*total),
            ),
            UpdateStatus::Ready { error: None, .. } => label(Key::UpdateReady).into(),
            UpdateStatus::DownloadFailed { error, .. }
            | UpdateStatus::CheckFailed(error)
            | UpdateStatus::Ready {
                error: Some(error), ..
            } => format!("{}: {error}", label(Key::UpdateFailed)),
            UpdateStatus::UpToDate => label(Key::AlreadyUpToDate).into(),
            UpdateStatus::Restarting => label(Key::Restarting).into(),
        }
    }
}

impl Render for UpdateDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let update = cx.entity();
        let action = self.status.status_action().unwrap_or(Key::CheckForUpdates);
        v_flex()
            .w_full()
            .gap_2()
            .child(
                h_flex()
                    .w_full()
                    .gap_3()
                    .items_center()
                    .child(div().flex_1().min_w_0().child(self.details()))
                    .child(
                        Button::new("update-action")
                            .primary()
                            .flex_none()
                            .label(text(action, self.language))
                            .disabled(
                                self.status.is_busy()
                                    || matches!(self.status, UpdateStatus::Restarting),
                            )
                            .on_click(move |_, window, cx| Self::click(&update, window, cx)),
                    ),
            )
            .when_some(self.status.progress(), |content, value| {
                content.child(
                    Progress::new("update-dialog-progress")
                        .value(value)
                        .w_full(),
                )
            })
    }
}

#[derive(Clone, Copy)]
enum CloseAction {
    Close,
    RestartUpdate,
}

fn format_download_size(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    format!("{:.1} MB", bytes as f64 / MIB)
}

#[derive(Clone)]
struct TabDrag {
    index: usize,
    title: String,
}

impl Render for TabDrag {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::palette(cx);
        div()
            .px_3()
            .h(px(24.))
            .bg(palette.selection)
            .text_color(palette.foreground)
            .child(self.title.clone())
    }
}

#[derive(Clone)]
enum MenuCommand {
    Shortcut(Command),
    OpenRecent(PathBuf),
    ClearRecentFiles,
    ClearLiveLogHistory,
    SetEncoding(Encoding),
    CopySelection,
    ToggleFuzzySearch,
    DeleteFilter,
}

pub(crate) enum ShortcutEditError {
    Conflict(Command),
    SaveFailed,
}

pub struct LogdApp {
    tabs: Vec<Tab>,
    open_log_task: Option<Task<()>>,
    active: usize,
    filters: Vec<FilterSpec>,
    inactive_mark_matchers: RefCell<Vec<(Encoding, Arc<MatcherSet>)>>,
    search_query: String,
    search_keywords: Vec<String>,
    fuzzy_search_enabled: bool,
    title_menu_open: Option<Key>,
    show_only_filtered: bool,
    tat_path: Option<PathBuf>,
    saved_filters: Vec<FilterSpec>,
    saved_show_only_filtered: bool,
    filter_save_prompt_open: bool,
    recent_files: Vec<PathBuf>,
    search_history: Vec<String>,
    keyword: Entity<InputState>,
    search_history_select: Entity<ComboboxState<Vec<String>>>,
    search_expansion: title_bar::SearchExpansion,
    search_controls_focus: FocusHandle,
    search_suggestions: Vec<String>,
    search_suggestions_open: bool,
    search_suggestion_index: Option<usize>,
    search_navigation: Option<(PathBuf, u64)>,
    filter_text: Entity<InputState>,
    filter_capture_group: Entity<InputState>,
    filter_number_ordinals: Entity<InputState>,
    filter_highlight_numbers: bool,
    filter_regex: bool,
    filter_excluding: bool,
    filter_case_sensitive: bool,
    filter_editor_error: Option<String>,
    filter_description: Entity<InputState>,
    filter_group: Entity<InputState>,
    filter_fore: Entity<ColorPickerState>,
    filter_back: Entity<ColorPickerState>,
    filter_bold: bool,
    filter_font_size: Option<u16>,
    filter_scope: FilterScope,
    selected_filter: Option<usize>,
    editing_filter: Option<usize>,
    filter_copy: Option<FilterSpec>,
    filter_editor_open: bool,
    show_filter_match_position: bool,
    filter_group_order: Vec<String>,
    staged_filter_group_order: Option<Vec<String>>,
    dock_area: Entity<DockArea>,
    tab_scroll: ScrollHandle,
    log_panel: Entity<LogPanel>,
    filter_panel: Entity<FilterPanel>,
    mark_panel: Entity<MarkPanel>,
    search_results_panel: Entity<SearchResultsPanel>,
    regex_table_panel: Entity<RegexTablePanel>,
    log_templates_panel: Entity<LogTemplatesPanel>,
    template_generation: u64,
    regex_table_pattern: Entity<InputState>,
    regex_table_range: Entity<InputState>,
    last_layout_state: Option<DockAreaState>,
    save_layout_task: Option<Task<()>>,
    language: Language,
    language_preference: LanguagePreference,
    interface_text_scale: InterfaceTextScale,
    theme_preference: ThemePreference,
    shortcuts: Shortcuts,
    settings_opening: bool,
    settings_window: Option<(AnyWindowHandle, WeakEntity<SettingsWindow>)>,
    status: Option<String>,
    update: Entity<UpdateDialog>,
    focus: FocusHandle,
    live_log: Option<LiveLogService>,
    live_event_sender: Sender<LiveLogEvent>,
    live_events: Receiver<LiveLogEvent>,
}

impl LogdApp {
    fn new(
        initial: Vec<PathBuf>,
        theme_preference: ThemePreference,
        interface_text_scale: InterfaceTextScale,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let language_preference = crate::settings::load_language_preference();
        let language = language_preference.resolve();
        gpui_kit::component::set_locale(language.component_locale());
        let search_history = crate::settings::load_search_history();
        let fuzzy_search_enabled = crate::settings::load_fuzzy_search_enabled();
        let keyword = cx.new(|cx| {
            InputState::new(window, cx).placeholder(text(Key::SearchPlaceholder, language))
        });
        let search_history_select =
            cx.new(|cx| ComboboxState::new(search_history.clone(), Vec::new(), window, cx));
        let search_controls_focus = cx.focus_handle();
        let filter_text = cx.new(|cx| {
            InputState::new(window, cx).placeholder(text(Key::FilterTextPlaceholder, language))
        });
        let filter_capture_group = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(text(Key::FilterCaptureGroupPlaceholder, language))
        });
        let filter_number_ordinals = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(text(Key::FilterNumberOrdinalsPlaceholder, language))
        });
        let filter_description = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(text(Key::FilterDescriptionPlaceholder, language))
        });
        let filter_group = cx.new(|cx| {
            InputState::new(window, cx).placeholder(text(Key::FilterGroupPlaceholder, language))
        });
        let filter_fore = cx.new(|cx| ColorPickerState::new(window, cx));
        let filter_back = cx.new(|cx| ColorPickerState::new(window, cx));
        let regex_table_pattern = cx.new(|cx| {
            InputState::new(window, cx).placeholder(text(Key::RegexTablePlaceholder, language))
        });
        let regex_table_range = cx.new(|cx| {
            InputState::new(window, cx).placeholder(text(Key::RegexTableRangePlaceholder, language))
        });
        let (live_sender, live_events) = std::sync::mpsc::channel();

        let search_history_for_keyword = search_history_select.clone();
        cx.subscribe_in(
            &keyword,
            window,
            move |this, state, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::Change) {
                    let value = state.read(cx).value().to_string();
                    let selected = search_history_for_keyword.read(cx).selected_value();
                    if selected
                        .as_deref()
                        .is_some_and(|selected| selected != value)
                    {
                        search_history_for_keyword.update(cx, |state, cx| {
                            state.clear_selection(cx);
                        });
                    }
                    // Opening an empty input must let the user start typing.
                    // Here an edit has actually removed the keyword.
                    if value.is_empty() {
                        this.collapse_empty_search(window, cx);
                        return;
                    }
                    this.refresh_search_suggestions(&value, window, cx);
                }
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.search_suggestions_open = false;
                    let value = this
                        .search_suggestion_index
                        .and_then(|index| this.search_suggestions.get(index).cloned())
                        .unwrap_or_else(|| state.read(cx).value().to_string());
                    this.accept_search_value(value, window, cx);
                }
                if matches!(ev, InputEvent::Focus) {
                    let value = state.read(cx).value().to_string();
                    this.refresh_search_suggestions(&value, window, cx);
                }
                if matches!(ev, InputEvent::Blur) {
                    this.search_suggestions_open = false;
                    cx.notify();
                }
            },
        )
        .detach();
        cx.subscribe_in(
            &search_history_select,
            window,
            |this, _, ev: &ComboboxEvent<Vec<String>>, window, cx| match ev {
                ComboboxEvent::Change(values) => {
                    if let Some(value) = values.first() {
                        this.accept_search_value(value.clone(), window, cx);
                    }
                }
                ComboboxEvent::Confirm(_) => {
                    this.collapse_empty_search(window, cx);
                }
            },
        )
        .detach();
        cx.on_focus_out(&search_controls_focus, window, |this, _, window, cx| {
            this.collapse_empty_search(window, cx);
        })
        .detach();
        cx.subscribe(&filter_fore, |_, _, _: &ColorPickerEvent, cx| cx.notify())
            .detach();
        cx.subscribe(&filter_back, |_, _, _: &ColorPickerEvent, cx| cx.notify())
            .detach();
        for input in [&filter_text, &filter_capture_group, &filter_number_ordinals] {
            cx.subscribe_in(input, window, |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.commit_filter(window, cx);
                } else if matches!(ev, InputEvent::Change)
                    && this.filter_editor_error.take().is_some()
                {
                    cx.notify();
                }
            })
            .detach();
        }
        cx.subscribe_in(
            &regex_table_pattern,
            window,
            |this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.refresh_regex_table(cx);
                }
            },
        )
        .detach();
        cx.subscribe_in(
            &regex_table_range,
            window,
            |this, _, ev: &InputEvent, _, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.refresh_regex_table(cx);
                }
            },
        )
        .detach();

        let app = cx.weak_entity();
        let update = cx.new(|_| UpdateDialog::new(app.clone(), window.window_handle(), language));
        cx.observe(&update, |_, _, cx| cx.notify()).detach();
        if std::env::var_os("LOGD_NO_AUTOUPDATE").is_none() {
            update.update(cx, UpdateDialog::check);
        }
        let log_panel = cx.new(|cx| LogPanel::new(app.clone(), cx));
        let filter_panel = cx.new(|cx| FilterPanel::new(app.clone(), cx));
        let mark_panel = cx.new(|cx| MarkPanel::new(app.clone(), cx));
        let search_results_panel = cx.new(|cx| SearchResultsPanel::new(app.clone(), cx));
        let regex_table_panel = cx.new(|cx| RegexTablePanel::new(app.clone(), window, cx));
        let log_templates_panel = cx.new(|cx| LogTemplatesPanel::new(app.clone(), cx));
        register_logd_panels(
            &log_panel,
            &filter_panel,
            &mark_panel,
            &search_results_panel,
            &regex_table_panel,
            &log_templates_panel,
            cx,
        );

        let legacy_filter_placement = crate::settings::load_filter_placement();
        let (dock_area, skin) =
            logd_dock_area("logd.main", Some(DOCK_LAYOUT_VERSION), app, window, cx);
        // The View menu is the single visibility control; avoid a duplicate dock toggle button.
        skin.set_toggle_button_visible(false, cx);
        let restored = crate::settings::load_dock_layout()
            .filter(|state| state.version == Some(DOCK_LAYOUT_VERSION))
            .is_some_and(|state| {
                dock_area
                    .update(cx, |dock, cx| dock.load(state, window, cx))
                    .is_ok()
            });
        if !restored {
            Self::reset_default_dock_layout(
                &dock_area,
                &log_panel,
                &filter_panel,
                &mark_panel,
                &search_results_panel,
                &regex_table_panel,
                legacy_filter_placement,
                window,
                cx,
            );
        }
        dock_area.update(cx, |dock, cx| {
            for placement in [
                DockPlacement::Left,
                DockPlacement::Right,
                DockPlacement::Bottom,
            ] {
                if dock.has_dock(placement) {
                    dock.set_dock_collapsible(placement, true, window, cx);
                }
            }
            if log_templates_panel.read(cx).visible() {
                Self::place_log_templates_dock(dock, &log_templates_panel, false, window, cx);
            }
        });
        let last_layout_state = Some(dock_area.read(cx).dump(cx));

        cx.subscribe_in(
            &dock_area,
            window,
            |this, dock_area, event: &DockEvent, window, cx| {
                if matches!(event, DockEvent::LayoutChanged) {
                    this.schedule_layout_save(dock_area, window, cx);
                }
            },
        )
        .detach();
        cx.on_app_quit({
            let dock_area = dock_area.clone();
            move |_, cx| {
                let state = dock_area.read(cx).dump(cx);
                cx.background_executor().spawn(async move {
                    let _ = crate::settings::save_dock_layout(&state);
                })
            }
        })
        .detach();
        let close_app = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            close_app
                .update(cx, |app, cx| app.should_close_window(window, cx))
                .unwrap_or(true)
        });
        cx.observe_window_appearance(window, |this, window, cx| {
            this.sync_theme(window.appearance(), cx);
        })
        .detach();

        let mut this = Self {
            tabs: Vec::new(),
            open_log_task: None,
            active: 0,
            filters: Vec::new(),
            inactive_mark_matchers: RefCell::default(),
            search_query: String::new(),
            search_keywords: Vec::new(),
            fuzzy_search_enabled,
            title_menu_open: None,
            show_only_filtered: false,
            tat_path: None,
            saved_filters: Vec::new(),
            saved_show_only_filtered: false,
            filter_save_prompt_open: false,
            recent_files: crate::settings::load_recent_files(),
            search_history,
            keyword,
            search_history_select,
            search_expansion: title_bar::SearchExpansion::default(),
            search_controls_focus,
            search_suggestions: Vec::new(),
            search_suggestions_open: false,
            search_suggestion_index: None,
            search_navigation: None,
            filter_text,
            filter_capture_group,
            filter_number_ordinals,
            filter_highlight_numbers: false,
            filter_regex: false,
            filter_excluding: false,
            filter_case_sensitive: false,
            filter_editor_error: None,
            filter_description,
            filter_group,
            filter_fore,
            filter_back,
            filter_bold: false,
            filter_font_size: None,
            filter_scope: FilterScope::default(),
            selected_filter: None,
            editing_filter: None,
            filter_copy: None,
            filter_editor_open: false,
            show_filter_match_position: true,
            filter_group_order: crate::settings::load_filter_group_order(),
            staged_filter_group_order: None,
            dock_area,
            tab_scroll: ScrollHandle::new(),
            log_panel,
            filter_panel,
            mark_panel,
            search_results_panel,
            regex_table_panel,
            log_templates_panel,
            template_generation: 0,
            regex_table_pattern,
            regex_table_range,
            last_layout_state,
            save_layout_task: None,
            language,
            language_preference,
            interface_text_scale,
            theme_preference,
            shortcuts: crate::settings::load_shortcuts(),
            settings_opening: false,
            settings_window: None,
            status: None,
            update,
            focus: cx.focus_handle(),
            live_log: None,
            live_event_sender: live_sender,
            live_events,
        };
        // Give window-local shortcuts a dispatch path even before a log or
        // input has been focused, and restore it when that leaf disappears.
        window.focus(&this.focus, cx);
        cx.on_focus_lost(window, Self::restore_shortcut_focus)
            .detach();
        cx.observe_window_activation(window, Self::restore_shortcut_focus)
            .detach();
        this.start_live_event_poll(window, cx);
        for path in initial {
            this.open_path(&path, window, cx);
        }
        this
    }

    fn restore_shortcut_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.is_window_active()
            && window
                .focused(cx)
                .is_none_or(|focus| !focus.is_rendered(window))
        {
            window.focus(&self.focus, cx);
        }
    }

    fn start_live_event_poll(&self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, window| loop {
            window
                .background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let keep_running = this
                .update_in(window, |this, window, cx| {
                    let events = this.live_events.try_iter().collect::<Vec<_>>();
                    let had_events = !events.is_empty();
                    for event in events {
                        match event {
                            LiveLogEvent::DeviceReady { serial, path } => {
                                if !this.select_open_log(&path, cx) {
                                    this.finish_open_log(&path, LogView::load(&path), window, cx);
                                }
                                if let Some(tab) = this.tabs.iter_mut().find(|tab| tab.path == path)
                                {
                                    tab.title = format!("ADB {serial}");
                                }
                            }
                            LiveLogEvent::DeviceStopped => {}
                            LiveLogEvent::CaptureFinished => {
                                // ADB can exit by itself (device unplugged or
                                // authorization revoked). Clear the running
                                // state so the single toggle button returns to
                                // its start icon.
                                this.live_log.take();
                            }
                            LiveLogEvent::Error(error) => this.status = Some(error),
                        }
                    }
                    if had_events {
                        cx.notify();
                    }
                    true
                })
                .unwrap_or(false);
            if !keep_running {
                break;
            }
        })
        .detach();
    }

    pub(crate) fn start_live_capture(&mut self, cx: &mut Context<Self>) {
        if self.live_log.is_some() {
            return;
        }
        match LiveLogService::start(self.live_event_sender.clone()) {
            Ok(service) => {
                self.live_log = Some(service);
                self.status = Some("Starting ADB logcat capture...".into());
            }
            Err(error) => self.status = Some(error),
        }
        cx.notify();
    }

    pub(crate) fn stop_live_capture(&mut self, cx: &mut Context<Self>) {
        if let Some(service) = self.live_log.take() {
            service.stop();
        }
        self.status = Some("ADB logcat capture stopped".into());
        cx.notify();
    }

    pub(crate) fn toggle_live_capture(&mut self, cx: &mut Context<Self>) {
        if self.live_capture_running() {
            self.stop_live_capture(cx);
        } else {
            self.start_live_capture(cx);
        }
    }

    pub(crate) fn live_capture_running(&self) -> bool {
        self.live_log.is_some()
    }

    fn reset_default_dock_layout(
        dock_area: &Entity<DockArea>,
        workspace: &Entity<LogPanel>,
        filters: &Entity<FilterPanel>,
        marks: &Entity<MarkPanel>,
        search_results: &Entity<SearchResultsPanel>,
        regex_table: &Entity<RegexTablePanel>,
        filter_placement: DockPlacement,
        window: &mut Window,
        cx: &mut App,
    ) {
        dock_area.update(cx, |dock, cx| {
            for placement in [
                DockPlacement::Left,
                DockPlacement::Right,
                DockPlacement::Bottom,
            ] {
                dock.remove_dock(placement, window, cx);
            }
            let workspace = DockLayout::tabs().panel_view(panel_handle(workspace.clone()), cx);
            let filters = DockLayout::tabs().panel_view(panel_handle(filters.clone()), cx);
            let marks = DockLayout::tabs().panel_view(panel_handle(marks.clone()), cx);
            let search_results =
                DockLayout::tabs().panel_view(panel_handle(search_results.clone()), cx);
            let regex_table = DockLayout::tabs().panel_view(panel_handle(regex_table.clone()), cx);

            // An outer dock protects its last visible panel from being
            // dragged away. One split tree keeps these tool panels movable.
            let center = match filter_placement {
                DockPlacement::Left => DockLayout::h_split().child(filters, Some(px(360.))).child(
                    DockLayout::v_split().child(workspace, None).child(
                        DockLayout::v_split()
                            .child(search_results, Some(px(200.)))
                            .child(
                                DockLayout::v_split()
                                    .child(regex_table, Some(px(200.)))
                                    .child(marks, Some(px(200.))),
                                None,
                            ),
                        Some(px(520.)),
                    ),
                    None,
                ),
                DockPlacement::Bottom => DockLayout::v_split().child(workspace, None).child(
                    DockLayout::h_split()
                        .child(
                            DockLayout::v_split().child(search_results, None).child(
                                DockLayout::v_split()
                                    .child(regex_table, Some(px(200.)))
                                    .child(marks, Some(px(200.))),
                                None,
                            ),
                            None,
                        )
                        .child(filters, Some(px(360.))),
                    Some(px(240.)),
                ),
                DockPlacement::Right | DockPlacement::Center => DockLayout::h_split()
                    .child(
                        DockLayout::v_split().child(workspace, None).child(
                            DockLayout::v_split()
                                .child(search_results, Some(px(200.)))
                                .child(
                                    DockLayout::v_split()
                                        .child(regex_table, Some(px(200.)))
                                        .child(marks, Some(px(200.))),
                                    None,
                                ),
                            Some(px(520.)),
                        ),
                        None,
                    )
                    .child(filters, Some(px(360.))),
            };
            dock.set_center(center, window, cx);
        });
    }

    fn schedule_layout_save(
        &mut self,
        dock_area: &Entity<DockArea>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dock_area = dock_area.clone();
        self.save_layout_task = Some(cx.spawn_in(window, async move |this, window| {
            window
                .background_executor()
                .timer(Duration::from_millis(400))
                .await;
            _ = this.update_in(window, move |this, _, cx| {
                let state = dock_area.read(cx).dump(cx);
                if this.last_layout_state.as_ref() == Some(&state) {
                    return;
                }
                if crate::settings::save_dock_layout(&state).is_ok() {
                    this.last_layout_state = Some(state);
                }
            });
        }));
    }

    fn refresh_regex_table(&mut self, cx: &mut Context<Self>) {
        if !self.regex_table_panel.read(cx).visible() {
            return;
        }
        let Some(view) = self.active_view() else {
            self.regex_table_panel
                .update(cx, RegexTablePanel::clear_extraction);
            return;
        };
        let pattern = self.regex_table_pattern.read(cx).value().to_string();
        let range = self.regex_table_range.read(cx).value().to_string();
        let doc = view.read(cx).doc();
        let (source, index, encoding) = (doc.source().clone(), doc.index().clone(), doc.encoding());
        self.regex_table_panel.update(cx, |panel, cx| {
            panel.extract_source(source, index, encoding, pattern, range, cx)
        });
        cx.notify();
    }

    fn regex_source_changed(&mut self, cx: &mut Context<Self>) {
        let panel = self.regex_table_panel.read(cx);
        if !panel.visible()
            || (!panel.has_input() && self.regex_table_pattern.read(cx).value().trim().is_empty())
        {
            return;
        }
        if self
            .active_view()
            .is_some_and(|view| panel.has_current_source(view.read(cx).doc()))
        {
            return;
        }
        self.refresh_regex_table(cx);
    }

    pub fn language(&self) -> Language {
        self.language
    }

    pub fn open_path(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("tat"))
        {
            self.load_tat(path, window, cx);
        } else if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("logd"))
        {
            self.load_logd(path, window, cx);
        } else {
            self.open_log(path, window, cx);
        }
    }

    fn remember_file(&mut self, path: &Path) {
        self.recent_files.retain(|item| item != path);
        self.recent_files.insert(0, path.to_path_buf());
        self.recent_files.truncate(10);
        let _ = crate::settings::save_recent_files(&self.recent_files);
    }

    fn remember_search(&mut self, query: &str) {
        self.search_history.retain(|item| item != query);
        self.search_history.insert(0, query.to_string());
        self.search_history
            .truncate(crate::settings::MAX_SEARCH_HISTORY);
        let _ = crate::settings::save_search_history(&self.search_history);
    }

    fn clear_search_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_history.clear();
        let _ = crate::settings::save_search_history(&self.search_history);
        let value = self.keyword.read(cx).value().to_string();
        self.refresh_search_suggestions(&value, window, cx);
        self.search_history_select
            .update(cx, |state, cx| state.clear_selection(cx));
    }

    fn clear_recent_files(&mut self, cx: &mut Context<Self>) {
        self.recent_files.clear();
        let _ = crate::settings::save_recent_files(&self.recent_files);
        cx.notify();
    }

    fn clear_live_log_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Take ownership before dispatching the blocking join to a background
        // worker. This immediately puts the title-bar toggle back in its
        // stopped state and prevents new data from being written while files
        // are removed.
        let service = self.live_log.take();
        self.status = Some("Clearing realtime log history...".into());
        let task = cx.background_executor().spawn(async move {
            if let Some(service) = service {
                service.stop_and_wait();
            }
            crate::live_log::clear_history()
        });
        cx.spawn_in(window, async move |this, window| {
            let result = task.await;
            _ = window.update(|_window, cx| {
                _ = this.update(cx, |this, cx| {
                    match result {
                        Ok(count) => {
                            let active_path =
                                this.tabs.get(this.active).map(|tab| tab.path.clone());
                            this.tabs
                                .retain(|tab| !crate::live_log::is_history_log(&tab.path));
                            this.restore_active_path(active_path, cx);
                            this.status = Some(format!(
                                "Cleared {count} realtime log file{}",
                                if count == 1 { "" } else { "s" }
                            ));
                        }
                        Err(error) => this.status = Some(error),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    fn open_log(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if self.select_open_log(path, cx) {
            return;
        }
        let path = path.to_path_buf();
        let previous = self.open_log_task.take();
        self.open_log_task = Some(cx.spawn_in(window, async move |this, window| {
            // Preserve the order of paths from a single drop or open dialog.
            if let Some(previous) = previous {
                previous.await;
            }
            if this
                .update_in(window, |this, _, cx| this.select_open_log(&path, cx))
                .unwrap_or(true)
            {
                return;
            }
            let load_path = path.clone();
            let loaded = window
                .background_executor()
                .spawn(async move { LogView::load(&load_path) })
                .await;
            _ = this.update_in(window, |this, window, cx| {
                if !this.select_open_log(&path, cx) {
                    this.finish_open_log(&path, loaded, window, cx);
                }
            });
        }));
    }

    fn select_open_log(&mut self, path: &Path, cx: &mut Context<Self>) -> bool {
        let Some(index) = self.tabs.iter().position(|tab| tab.path == path) else {
            return false;
        };
        self.set_active(index, cx);
        self.remember_file(path);
        true
    }

    fn finish_open_log(
        &mut self,
        path: &Path,
        loaded: anyhow::Result<Loaded>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match loaded {
            Ok(loaded) => {
                let catalog_source = loaded.source.clone();
                let catalog_encoding = catalog_source.encoding();
                let view = cx.new(|cx| LogView::new(loaded, self.language, window, cx));
                self.observe_log_view(&view, window, cx);
                let tab_index = self.tabs.len();
                self.tabs.push(Tab {
                    view: view.clone(),
                    title: path
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path.display().to_string()),
                    path: path.to_path_buf(),
                    field_catalog: Arc::new(FieldCatalog::default()),
                    templates: None,
                    template_filtered: false,
                });
                self.active = tab_index;
                self.regex_source_changed(cx);
                self.notify_log_templates(cx);
                self.tab_scroll.scroll_to_item(tab_index);
                self.apply_filters_to_view(tab_index, &view, cx);
                self.apply_search_to_view(&view, cx);
                self.remember_file(path);
                self.status = None;
                self.build_field_catalog(
                    path.to_path_buf(),
                    catalog_source,
                    catalog_encoding,
                    window,
                    cx,
                );
            }
            Err(error) => {
                self.status = Some(format!("{}: {error:#}", text(Key::Open, self.language)))
            }
        }
        cx.notify();
    }

    fn build_field_catalog(
        &self,
        path: PathBuf,
        source: Arc<logd_core::FileSource>,
        encoding: Encoding,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let task = cx
            .background_executor()
            .spawn(async move { Arc::new(FieldCatalog::from_sample(source.data(), encoding)) });
        cx.spawn_in(window, async move |this, window| {
            let catalog = task.await;
            _ = window.update(|window, cx| {
                _ = this.update(cx, |this, cx| {
                    let Some(tab) = this.tabs.iter_mut().find(|tab| tab.path == path) else {
                        return;
                    };
                    tab.field_catalog = catalog;
                    let value = this.keyword.read(cx).value().to_string();
                    this.refresh_search_suggestions(&value, window, cx);
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn refresh_search_suggestions(
        &mut self,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        const LIMIT: usize = 16;
        // Keep the original expression intact so completion preserves spacing
        // around boolean operators. Individual matchers trim only the active
        // fragment where appropriate.
        let is_empty = value.trim().is_empty();
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        if is_empty {
            items.extend(self.search_history.iter().take(LIMIT).cloned());
        } else {
            // Every opened tab builds its own catalog in the background. Merge
            // their ranked results here so values from a non-active log remain
            // available; ranking within each file is preserved and ties stay
            // deterministic by tab order.
            let mut catalog_items = self
                .tabs
                .iter()
                .enumerate()
                .flat_map(|(tab_index, tab)| {
                    tab.field_catalog
                        .suggest(value, LIMIT)
                        .into_iter()
                        .enumerate()
                        .map(move |(rank, suggestion)| {
                            (rank, suggestion.score, tab_index, suggestion.expression)
                        })
                })
                .collect::<Vec<_>>();
            catalog_items.sort_by(|a, b| (a.0, a.1, a.2, &a.3).cmp(&(b.0, b.1, b.2, &b.3)));
            for (_, _, _, expression) in catalog_items {
                if items.len() >= LIMIT {
                    break;
                }
                if seen.insert(expression.clone()) {
                    items.push(expression);
                }
            }
            let mut history = self
                .search_history
                .iter()
                .filter_map(|item| fuzzy_score(value, item).map(|score| (score, item)))
                .collect::<Vec<_>>();
            history.sort_by_key(|(score, _)| *score);
            for (_, item) in history {
                if items.len() >= LIMIT {
                    break;
                }
                if seen.insert(item.clone()) {
                    items.push(item.clone());
                }
            }
        }
        self.search_suggestions = items.clone();
        self.search_suggestions_open = !is_empty && !items.is_empty();
        self.search_suggestion_index = None;
        self.search_history_select.update(cx, |state, cx| {
            state.set_items(items, window, cx);
        });
        cx.notify();
    }

    fn accept_search_value(&mut self, value: String, window: &mut Window, cx: &mut Context<Self>) {
        self.search_suggestion_index = None;
        self.keyword
            .update(cx, |state, cx| state.set_value(value.clone(), window, cx));
        if value.trim().is_empty() {
            self.collapse_empty_search(window, cx);
        } else if value.ends_with(':') || value.ends_with('=') {
            self.refresh_search_suggestions(&value, window, cx);
            window.focus(&self.keyword.read(cx).focus_handle(cx), cx);
        } else {
            self.search_suggestions_open = false;
            self.set_global_search(value, window, cx);
        }
    }

    fn move_search_suggestion(&mut self, down: bool, cx: &mut Context<Self>) {
        if self.search_suggestions.is_empty() {
            return;
        }
        self.search_suggestions_open = true;
        let last = self.search_suggestions.len() - 1;
        self.search_suggestion_index = Some(match (self.search_suggestion_index, down) {
            (None, true) => 0,
            (None, false) => last,
            (Some(index), true) => (index + 1).min(last),
            (Some(index), false) => index.saturating_sub(1),
        });
        cx.notify();
    }

    fn jump_search_match(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.search_query.is_empty() {
            return;
        }
        let files = self
            .tabs
            .iter()
            .enumerate()
            .filter_map(|(tab_index, tab)| {
                tab.view
                    .read(cx)
                    .search_matches()
                    .filter(|lines| !lines.is_empty())
                    .map(|lines| (tab_index, lines))
            })
            .collect::<Vec<_>>();
        let current = self.search_navigation.as_ref().and_then(|(path, line)| {
            self.tabs
                .iter()
                .position(|tab| &tab.path == path)
                .map(|tab_index| (tab_index, *line))
        });
        let Some((tab_index, file_line)) =
            adjacent_search_match(&files, current, self.active, forward)
        else {
            return;
        };
        self.goto_search_result(tab_index, file_line, cx);
    }

    fn filters_for_tab(&self, tab_index: usize) -> Vec<FilterSpec> {
        self.filters
            .iter()
            .cloned()
            .map(|mut filter| {
                if filter.scope == FilterScope::CurrentFile && tab_index != self.active {
                    filter.enabled = false;
                }
                filter
            })
            .collect()
    }

    fn apply_filters_to_view(&self, tab_index: usize, view: &Entity<LogView>, cx: &mut App) {
        let filters = self.filters_for_tab(tab_index);
        let only = self.show_only_filtered;
        view.update(cx, |view, cx| {
            view.apply_filters(filters, cx);
            view.set_show_only_filtered(only, cx);
        });
    }

    fn apply_search_to_view(&self, view: &Entity<LogView>, cx: &mut App) {
        let query = self.search_query.clone();
        let keywords = self.search_keywords.clone();
        let fuzzy = self.fuzzy_search_enabled;
        view.update(cx, |view, cx| view.apply_search(query, keywords, fuzzy, cx));
    }

    fn has_multi_file_filter_results(&self) -> bool {
        self.filters.iter().any(|filter| {
            filter.is_active() && !filter.excluding && filter.scope == FilterScope::AllFiles
        })
    }

    fn observe_log_view(
        &self,
        view: &Entity<LogView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.subscribe_in(
            view,
            window,
            |this, _, event: &AddFilterFromSelection, window, cx| {
                this.begin_add_filter_with_keyword(&event.0, window, cx);
            },
        )
        .detach();
        cx.subscribe_in(view, window, |this, _, _: &MarkAdded, window, cx| {
            this.show_mark_panel(true, window, cx);
        })
        .detach();
        cx.observe(view, |this, view, cx| {
            if let Some(tab) = this.tabs.iter_mut().find(|tab| tab.view == view) {
                if tab
                    .templates
                    .as_ref()
                    .is_some_and(|job| !job.current_for(view.read(cx)))
                {
                    tab.templates = None;
                    this.notify_log_templates(cx);
                }
            }
            if this.show_filter_match_position && this.active_view() == Some(&view) {
                view.update(cx, LogView::prepare_filter_match_position);
            }
            if this.active_view() == Some(&view) {
                this.regex_source_changed(cx);
            }
            this.search_results_panel.update(cx, |_, cx| cx.notify());
            this.notify_marks(cx);
            cx.notify();
        })
        .detach();
    }

    fn notify_search_results(&self, cx: &mut App) {
        self.search_results_panel.update(cx, |_, cx| cx.notify());
    }

    fn notify_marks(&self, cx: &mut App) {
        self.mark_panel.update(cx, |_, cx| cx.notify());
    }

    fn prompt_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(text(Key::Open, self.language).into()),
        });
        cx.spawn_in(window, async move |this, window| {
            let Some(paths) = paths.await.ok().and_then(Result::ok).flatten() else {
                return;
            };
            _ = window.update(|window, cx| {
                _ = this.update(cx, |this, cx| {
                    for path in paths {
                        this.open_path(&path, window, cx);
                    }
                });
            });
        })
        .detach();
    }

    fn prompt_import_filters(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(text(Key::ImportFilters, self.language).into()),
        });
        cx.spawn_in(window, async move |this, window| {
            let Some(paths) = paths.await.ok().and_then(Result::ok).flatten() else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            _ = window.update(|window, cx| {
                _ = this.update(cx, |this, cx| {
                    if path.extension().is_some_and(|ext| {
                        ext.eq_ignore_ascii_case("tat") || ext.eq_ignore_ascii_case("logd")
                    }) {
                        this.open_path(&path, window, cx);
                    } else {
                        this.status = Some(format!(
                            "{}: .logd / .tat",
                            text(Key::ImportFilters, this.language)
                        ));
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    fn refresh_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get(self.active) else {
            return;
        };
        let path = tab.path.clone();
        let previous = tab.view.downgrade();
        let load_path = path.clone();
        let task = cx
            .background_executor()
            .spawn(async move { LogView::load(&load_path) });
        cx.spawn_in(window, async move |this, window| {
            let loaded = task.await;
            _ = this.update_in(window, |this, window, cx| {
                let Some(index) = this.tabs.iter().position(|tab| tab.view == previous) else {
                    return;
                };
                this.finish_refresh_log(index, &path, loaded, window, cx);
            });
        })
        .detach();
    }

    fn finish_refresh_log(
        &mut self,
        index: usize,
        path: &Path,
        loaded: anyhow::Result<Loaded>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match loaded {
            Ok(loaded) => {
                let catalog_source = loaded.source.clone();
                let catalog_encoding = catalog_source.encoding();
                let view = cx.new(|cx| LogView::new(loaded, self.language, window, cx));
                self.observe_log_view(&view, window, cx);
                self.apply_filters_to_view(index, &view, cx);
                self.apply_search_to_view(&view, cx);
                self.tabs[index].view = view;
                if self.active == index {
                    self.regex_source_changed(cx);
                }
                self.tabs[index].templates = None;
                self.notify_log_templates(cx);
                self.tabs[index].field_catalog = Arc::new(FieldCatalog::default());
                self.build_field_catalog(
                    path.to_path_buf(),
                    catalog_source,
                    catalog_encoding,
                    window,
                    cx,
                );
                self.status = Some(format!(
                    "{}: {}",
                    text(Key::Refresh, self.language),
                    path.display()
                ));
            }
            Err(error) => {
                self.status = Some(format!("{}: {error:#}", text(Key::Refresh, self.language)))
            }
        }
        cx.notify();
    }

    fn set_active(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        if index != self.active {
            if let Some(view) = self.active_view() {
                view.update(cx, |view, _| view.cancel_filter_ordinal());
            }
        }
        self.active = index;
        self.regex_source_changed(cx);
        self.notify_log_templates(cx);
        self.tab_scroll.scroll_to_item(index);
        let view = self.tabs[index].view.clone();
        // Reapply even when the view is not dirty: a current-file filter
        // changes meaning when the active tab changes.
        if view.read(cx).is_dirty()
            || self
                .filters
                .iter()
                .any(|filter| filter.scope == FilterScope::CurrentFile)
        {
            self.apply_filters_to_view(index, &view, cx);
        }
        if self.show_filter_match_position {
            view.update(cx, LogView::prepare_filter_match_position);
        }
        cx.notify();
    }

    fn close_tab(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        let active_path = self.tabs.get(self.active).map(|tab| tab.path.clone());
        let removed_active = index == self.active;
        self.tabs.remove(index);
        self.notify_log_templates(cx);
        if self.tabs.is_empty() {
            self.active = 0;
        } else if removed_active {
            self.active = index.min(self.tabs.len() - 1);
        } else if let Some(path) = active_path.as_ref() {
            self.active = self
                .tabs
                .iter()
                .position(|tab| &tab.path == path)
                .unwrap_or_else(|| index.min(self.tabs.len() - 1));
        }
        if removed_active && !self.tabs.is_empty() {
            // Removing the active tab changes which file a current-file filter belongs to.
            let view = self.tabs[self.active].view.clone();
            self.apply_filters_to_view(self.active, &view, cx);
        }
        if removed_active {
            self.regex_source_changed(cx);
        }
        if !self.tabs.is_empty() {
            self.tab_scroll.scroll_to_item(self.active);
        }
        self.notify_marks(cx);
        self.notify_search_results(cx);
        cx.notify();
    }

    fn close_tabs_before(&mut self, index: usize, cx: &mut Context<Self>) {
        if index == 0 || index >= self.tabs.len() {
            return;
        }
        let active_path = self.tabs.get(self.active).map(|tab| tab.path.clone());
        self.tabs.drain(..index);
        self.restore_active_path(active_path, cx);
    }

    fn close_tabs_after(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len().saturating_sub(1) {
            return;
        }
        let active_path = self.tabs.get(self.active).map(|tab| tab.path.clone());
        self.tabs.truncate(index + 1);
        self.restore_active_path(active_path, cx);
    }

    fn close_all_tabs(&mut self, cx: &mut Context<Self>) {
        self.tabs.clear();
        self.active = 0;
        self.regex_source_changed(cx);
        self.notify_marks(cx);
        self.notify_log_templates(cx);
        self.notify_search_results(cx);
        cx.notify();
    }

    fn restore_active_path(&mut self, active_path: Option<PathBuf>, cx: &mut Context<Self>) {
        self.notify_marks(cx);
        if self.tabs.is_empty() {
            self.active = 0;
            self.regex_source_changed(cx);
            self.notify_search_results(cx);
            cx.notify();
            return;
        }
        let old_path = active_path;
        let next = old_path
            .as_ref()
            .and_then(|path| self.tabs.iter().position(|tab| &tab.path == path))
            .unwrap_or_else(|| self.active.min(self.tabs.len() - 1));
        let changed = self.active != next
            || old_path
                .as_ref()
                .is_some_and(|path| self.tabs.get(next).is_some_and(|tab| &tab.path != path));
        self.active = next;
        self.tab_scroll.scroll_to_item(self.active);
        if changed {
            let view = self.tabs[self.active].view.clone();
            self.apply_filters_to_view(self.active, &view, cx);
            self.regex_source_changed(cx);
        }
        self.notify_search_results(cx);
        cx.notify();
    }

    fn reorder_tab(&mut self, from: usize, target: usize, cx: &mut Context<Self>) {
        if from >= self.tabs.len() || target >= self.tabs.len() || from == target {
            return;
        }
        let active_path = self.tabs.get(self.active).map(|tab| tab.path.clone());
        let tab = self.tabs.remove(from);
        let insertion = if from < target { target - 1 } else { target };
        self.tabs.insert(insertion, tab);
        self.active = active_path
            .as_ref()
            .and_then(|path| self.tabs.iter().position(|tab| &tab.path == path))
            .unwrap_or(insertion);
        self.tab_scroll.scroll_to_item(self.active);
        self.notify_marks(cx);
        self.notify_search_results(cx);
        cx.notify();
    }

    fn active_view(&self) -> Option<&Entity<LogView>> {
        self.tabs.get(self.active).map(|tab| &tab.view)
    }

    fn goto_search_result(&mut self, tab_index: usize, file_line: u64, cx: &mut Context<Self>) {
        if tab_index >= self.tabs.len() {
            return;
        }
        if !self.search_query.is_empty() {
            self.search_navigation = Some((self.tabs[tab_index].path.clone(), file_line));
        }
        self.reveal_tab_line(tab_index, file_line, cx);
    }

    pub(crate) fn reveal_log_line(&mut self, path: &Path, file_line: u64, cx: &mut Context<Self>) {
        let Some(tab_index) = self.tabs.iter().position(|tab| tab.path == path) else {
            return;
        };
        if file_line >= self.tabs[tab_index].view.read(cx).doc().total_file_lines() {
            return;
        }
        self.reveal_tab_line(tab_index, file_line, cx);
    }

    fn reveal_tab_line(&mut self, tab_index: usize, file_line: u64, cx: &mut Context<Self>) {
        if self.active != tab_index {
            self.set_active(tab_index, cx);
        }
        let view = self.tabs[tab_index].view.clone();
        view.update(cx, |view, cx| view.reveal_search_result(file_line, cx));
    }

    fn filters_changed(&mut self, cx: &mut Context<Self>) {
        self.inactive_mark_matchers.get_mut().clear();
        let effective = self.template_filters();
        for tab in &mut self.tabs {
            if tab.template_filtered
                && tab
                    .templates
                    .as_ref()
                    .is_some_and(|job| job.filters != effective)
            {
                tab.templates = None;
            }
        }
        self.notify_log_templates(cx);
        let refresh_all = self.has_multi_file_filter_results()
            || self
                .tabs
                .iter()
                .any(|tab| tab.view.read(cx).has_multi_file_filter_results());
        for (index, tab) in self.tabs.iter().enumerate() {
            if index == self.active || refresh_all {
                self.apply_filters_to_view(index, &tab.view, cx);
            } else {
                tab.view.update(cx, |view, _| view.mark_dirty());
            }
        }
        self.notify_marks(cx);
        let has_search = !self.search_query.is_empty();
        self.search_results_panel.update(cx, |panel, cx| {
            if !has_search {
                panel.reset_scroll();
            }
            cx.notify();
        });
        cx.notify();
    }

    pub fn has_filters(&self) -> bool {
        !self.filters.is_empty()
    }

    pub fn all_filters_enabled(&self) -> bool {
        self.filters.iter().all(|filter| filter.enabled)
    }

    pub fn set_all_filters_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let mut changed = false;
        for filter in &mut self.filters {
            if filter.enabled != enabled {
                filter.enabled = enabled;
                changed = true;
            }
        }
        if changed {
            self.filters_changed(cx);
        }
    }

    fn set_global_search(&mut self, value: String, window: &mut Window, cx: &mut Context<Self>) {
        let value = value.trim().to_string();
        if !value.is_empty() {
            self.remember_search(&value);
            let history = self.search_history.clone();
            self.search_history_select.update(cx, |state, cx| {
                state.set_items(history, window, cx);
                state.clear_selection(cx);
            });
        }
        let expression = parse_search_expression(&value);
        self.search_query = expression.query;
        self.search_keywords = expression.keywords;
        self.search_navigation = None;

        // Search results are separate from the configured-filter scan. Updating
        // the title-bar query must not rebuild the matcher or invalidate the
        // filtered view.
        let search_views = self
            .tabs
            .iter()
            .map(|tab| tab.view.clone())
            .collect::<Vec<_>>();
        for view in search_views {
            self.apply_search_to_view(&view, cx);
        }
        let has_search = !self.search_query.is_empty();
        self.search_results_panel.update(cx, |panel, cx| {
            panel.reset_scroll();
            if has_search {
                panel.set_visible(true, cx);
            }
            cx.notify();
        });
        if has_search {
            let dock_area = self.dock_area.clone();
            self.schedule_layout_save(&dock_area, window, cx);
        }
        cx.notify();
    }

    pub(crate) fn set_fuzzy_search_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        if self.fuzzy_search_enabled == enabled {
            return;
        }
        self.fuzzy_search_enabled = enabled;
        self.notify_settings_window(cx);
        self.search_navigation = None;
        let _ = crate::settings::save_fuzzy_search_enabled(enabled);
        let search_views = self
            .tabs
            .iter()
            .map(|tab| tab.view.clone())
            .collect::<Vec<_>>();
        for view in search_views {
            self.apply_search_to_view(&view, cx);
        }
        self.search_results_panel.update(cx, |panel, cx| {
            panel.reset_scroll();
            cx.notify();
        });
        cx.notify();
    }

    pub(crate) fn begin_add_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter_editor_open = true;
        self.editing_filter = None;
        self.filter_copy = None;
        self.filter_regex = false;
        self.filter_excluding = false;
        self.filter_case_sensitive = false;
        self.filter_highlight_numbers = false;
        self.filter_editor_error = None;
        self.filter_capture_group
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.filter_number_ordinals
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.filter_text
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.filter_description
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.filter_group
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.filter_scope = FilterScope::default();
        self.filter_bold = false;
        self.filter_font_size = None;
        // New filters start with the editor's neutral/default colors. Colors
        // are opt-in and can be assigned from the editor when needed.
        self.filter_fore
            .update(cx, |picker, cx| picker.clear_value(window, cx));
        self.filter_back
            .update(cx, |picker, cx| picker.clear_value(window, cx));
        self.show_filter_panel(true, window, cx);
        window.focus(&self.filter_text.read(cx).focus_handle(cx), cx);
    }

    fn begin_add_filter_from_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(value) = self
            .active_view()
            .and_then(|view| view.read(cx).selected_text(cx))
        {
            self.begin_add_filter_with_keyword(&value, window, cx);
        }
    }

    fn begin_add_filter_with_keyword(
        &mut self,
        selection: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(value) = filter_keyword(selection) else {
            return;
        };
        if self
            .filters
            .iter()
            .any(|filter| filter.text.trim() == value)
        {
            let lang = self.language;
            window.open_alert_dialog(cx, move |alert, _, _| {
                alert
                    .title(text(Key::FilterAlreadyExists, lang))
                    .description(text(Key::FilterAlreadyExistsDetail, lang))
                    .footer(
                        DialogFooter::new().child(
                            Button::new("close-duplicate-filter")
                                .primary()
                                .label(text(Key::Close, lang))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        ),
                    )
            });
            return;
        }
        self.begin_add_filter(window, cx);
        let value = value.to_owned();
        self.filter_text
            .update(cx, |state, cx| state.set_value(value, window, cx));
    }

    fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_expansion.set_open(true, cx.reduce_motion());
        let focus = self.keyword.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
        self.keyword
            .update(cx, |state, cx| state.select_all(window, cx));
        cx.notify();
    }

    fn collapse_empty_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.keyword.read(cx).value();
        if !self.search_expansion.open || !value.trim().is_empty() {
            return;
        }
        self.search_expansion.set_open(false, cx.reduce_motion());
        self.search_suggestions_open = false;
        self.search_suggestion_index = None;
        if !value.is_empty() {
            self.keyword
                .update(cx, |state, cx| state.set_value("", window, cx));
        }
        // Don't hide an active query behind an empty search icon.
        if !self.search_query.is_empty() || !self.search_keywords.is_empty() {
            self.set_global_search(String::new(), window, cx);
        }
        if self.search_controls_focus.contains_focused(window, cx) {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    fn begin_edit_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self
            .selected_filter
            .filter(|index| *index < self.filters.len())
        else {
            return;
        };
        let filter = self.filters[index].clone();
        self.editing_filter = Some(index);
        self.filter_copy = None;
        self.populate_filter_editor(&filter, window, cx);
    }

    fn begin_filter_copy(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(filter) = self.filters.get(index).cloned() else {
            return;
        };
        self.editing_filter = None;
        self.populate_filter_editor(&filter, window, cx);
        // Keep settings not surfaced in the editor, without adding a live rule yet.
        self.filter_copy = Some(filter);
        cx.notify();
    }

    fn populate_filter_editor(
        &mut self,
        filter: &FilterSpec,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.filter_editor_open = true;
        self.filter_regex = filter.regex;
        self.filter_excluding = filter.excluding;
        self.filter_case_sensitive = filter.case_sensitive;
        self.filter_editor_error = None;
        self.filter_highlight_numbers =
            matches!(filter.regex_highlight, RegexHighlight::MatchNumbers(_));
        let selector = filter.regex_highlight.group();
        let (groups, numbers) = if self.filter_highlight_numbers {
            ("", selector.as_str())
        } else {
            (selector.as_str(), "")
        };
        self.filter_capture_group
            .update(cx, |state, cx| state.set_value(groups, window, cx));
        self.filter_number_ordinals
            .update(cx, |state, cx| state.set_value(numbers, window, cx));
        self.filter_text.update(cx, |state, cx| {
            state.set_value(filter.text.as_str(), window, cx)
        });
        self.filter_description.update(cx, |state, cx| {
            state.set_value(filter.description.as_str(), window, cx)
        });
        self.filter_group.update(cx, |state, cx| {
            state.set_value(filter.group.as_str(), window, cx)
        });
        self.filter_scope = filter.scope;
        self.filter_bold = filter.bold;
        self.filter_font_size = filter.font_size;
        set_picker_color(&self.filter_fore, filter.fore, window, cx);
        set_picker_color(&self.filter_back, filter.back, window, cx);
        window.focus(&self.filter_text.read(cx).focus_handle(cx), cx);
    }

    fn close_filter_editor(&mut self) {
        self.filter_editor_open = false;
        self.editing_filter = None;
        self.filter_copy = None;
        self.filter_editor_error = None;
    }

    fn commit_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.filter_editor_open {
            return;
        }
        let value = self.filter_text.read(cx).value().trim().to_string();
        if value.is_empty() {
            return;
        }
        let editing = self
            .editing_filter
            .filter(|&index| index < self.filters.len());
        let draft = FilterSpec {
            text: value,
            description: self.filter_description.read(cx).value().trim().to_string(),
            group: self.filter_group.read(cx).value().trim().to_string(),
            fore: self.filter_fore.read(cx).value().map(hsla_to_rgb),
            back: self.filter_back.read(cx).value().map(hsla_to_rgb),
            scope: self.filter_scope,
            bold: self.filter_bold,
            font_size: self.filter_font_size,
            regex: self.filter_regex,
            excluding: self.filter_excluding,
            case_sensitive: self.filter_case_sensitive,
            regex_highlight: if !self.filter_regex {
                RegexHighlight::default()
            } else if self.filter_highlight_numbers {
                RegexHighlight::from_numbers(&self.filter_number_ordinals.read(cx).value())
            } else {
                RegexHighlight::from_group(&self.filter_capture_group.read(cx).value())
            },
            ..editing
                .map(|index| &self.filters[index])
                .or(self.filter_copy.as_ref())
                .cloned()
                .unwrap_or_else(|| FilterSpec {
                    mode: HighlightMode::Field,
                    ..Default::default()
                })
        };
        if let Some(error) = filter_regex_error(&draft, self.language) {
            self.filter_editor_error = Some(error);
            cx.notify();
            return;
        }
        if editing.is_none_or(|index| self.filters[index].group.trim() != draft.group) {
            self.filter_panel
                .update(cx, |panel, cx| panel.reveal_group(&draft.group, cx));
        }
        if let Some(index) = editing {
            self.filters[index] = draft;
            self.selected_filter = Some(index);
        } else {
            self.filters.push(draft);
            self.selected_filter = Some(self.filters.len() - 1);
            self.show_filter_panel(true, window, cx);
        }
        self.close_filter_editor();
        self.filter_text
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.filter_description
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.filter_group
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.filters_changed(cx);
    }

    fn reorder_filter(
        &mut self,
        from: usize,
        before: Option<usize>,
        group: &str,
        cx: &mut Context<Self>,
    ) {
        let group = group.trim();
        let Some(order) = reordered_filter_indices(&self.filters, from, before, group) else {
            return;
        };
        if self.filters[from].group == group && order.iter().copied().eq(0..self.filters.len()) {
            return;
        }
        let selected = self
            .selected_filter
            .and_then(|index| order.iter().position(|old| *old == index));
        let editing = self
            .editing_filter
            .and_then(|index| order.iter().position(|old| *old == index));
        let mut filters = order
            .iter()
            .map(|index| self.filters[*index].clone())
            .collect::<Vec<_>>();
        let moved = order.iter().position(|index| *index == from).unwrap();
        filters[moved].group = group.to_string();
        self.filters = filters;
        self.selected_filter = selected;
        self.editing_filter = editing;
        self.filters_changed(cx);
    }

    fn filter_group_order(&self) -> &[String] {
        self.staged_filter_group_order
            .as_deref()
            .unwrap_or(&self.filter_group_order)
    }

    pub(crate) fn rename_filter_group(
        &mut self,
        old: &str,
        name: &str,
        cx: &mut Context<Self>,
    ) -> Result<bool, Key> {
        if !rename_filter_group_members(&mut self.filters, old, name)? {
            return Ok(false);
        }
        let order = self
            .staged_filter_group_order
            .get_or_insert_with(|| self.filter_group_order.clone());
        rename_filter_group_in_order(order, old, name.trim());
        // Group names are display metadata, not matcher input. Keep current hits and jobs.
        cx.notify();
        Ok(true)
    }

    fn reset_filter_group_rename(&mut self, cx: &mut Context<Self>) {
        self.staged_filter_group_order = None;
        self.filter_panel
            .update(cx, |panel, cx| panel.cancel_filter_group_rename(cx));
    }

    fn reorder_filter_group(
        &mut self,
        from: &str,
        target: &str,
        after: bool,
        cx: &mut Context<Self>,
    ) {
        let groups = filter_groups_in_display_order(&self.filters, self.filter_group_order());
        let Some(visible) = reordered_group_names(&groups, from, target, after) else {
            return;
        };
        // Only alter the presentation. Filter indices also decide overlapping highlight priority.
        let mut order = self.filter_group_order().to_vec();
        for (name, _) in &groups {
            if !order.contains(name) {
                order.push(name.clone());
            }
        }
        let mut replacements = visible.iter();
        for name in &mut order {
            if visible.contains(name) {
                *name = replacements
                    .next()
                    .expect("one replacement per visible group")
                    .clone();
            }
        }
        if self.staged_filter_group_order.is_some() {
            self.staged_filter_group_order = Some(order);
        } else {
            _ = crate::settings::save_filter_group_order(&order);
            self.filter_group_order = order;
        }
        cx.notify();
    }

    fn jump_filter_match(&mut self, index: usize, forward: bool, cx: &mut Context<Self>) {
        if index >= self.filters.len() {
            return;
        }
        if let Some(view) = self.active_view().cloned() {
            view.update(cx, |view, cx| view.jump_filter_match(index, forward, cx));
        }
    }

    fn toggle_filter_match_position(&mut self, cx: &mut Context<Self>) {
        self.show_filter_match_position = !self.show_filter_match_position;
        if let Some(view) = self.active_view().cloned() {
            view.update(cx, |view, cx| {
                if self.show_filter_match_position {
                    view.prepare_filter_match_position(cx);
                } else {
                    view.cancel_filter_ordinal();
                }
            });
        }
        cx.notify();
    }

    fn delete_selected_filter(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self
            .selected_filter
            .filter(|index| *index < self.filters.len())
        else {
            return;
        };
        self.filters.remove(index);
        self.selected_filter = (index < self.filters.len())
            .then_some(index)
            .or_else(|| self.filters.len().checked_sub(1));
        self.close_filter_editor();
        self.filters_changed(cx);
    }

    fn set_show_only(&mut self, only: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_only_filtered == only {
            return;
        }
        self.show_only_filtered = only;
        if let Some(view) = self.active_view().cloned() {
            let pointer_y = f32::from(window.mouse_position().y);
            view.update(cx, |view, cx| {
                view.set_show_only_filtered_at_pointer(only, pointer_y, cx)
            });
        }
        cx.notify();
    }

    fn set_encoding(&mut self, encoding: Encoding, window: &mut Window, cx: &mut Context<Self>) {
        let Some(view) = self.active_view().cloned() else {
            return;
        };
        if view.read(cx).doc().encoding() == encoding {
            return;
        }
        self.tabs[self.active].templates = None;
        self.notify_log_templates(cx);
        let filters = self.filters_for_tab(self.active);
        let search_query = self.search_query.clone();
        let search_keywords = self.search_keywords.clone();
        let fuzzy_search_enabled = self.fuzzy_search_enabled;
        let source = view.read(cx).doc().source().clone();
        let path = self.tabs[self.active].path.clone();
        view.update(cx, |view, cx| {
            view.set_encoding(
                encoding,
                filters,
                search_query,
                search_keywords,
                fuzzy_search_enabled,
                cx,
            )
        });
        self.tabs[self.active].field_catalog = Arc::new(FieldCatalog::default());
        self.build_field_catalog(path, source, encoding, window, cx);
        self.regex_source_changed(cx);
        cx.notify();
    }

    pub(crate) fn theme_preference(&self) -> &ThemePreference {
        &self.theme_preference
    }

    pub(crate) fn edit_theme_preference(
        &mut self,
        edit: impl FnOnce(&mut ThemePreference),
        cx: &mut Context<Self>,
    ) -> std::io::Result<()> {
        let mut preference = self.theme_preference.clone();
        edit(&mut preference);
        if preference != self.theme_preference {
            crate::settings::save_theme_preference(&preference)?;
            self.theme_preference = preference;
            self.sync_theme(cx.window_appearance(), cx);
            self.notify_settings_window(cx);
        }
        Ok(())
    }

    fn sync_theme(&self, appearance: WindowAppearance, cx: &mut App) {
        let theme_name = self.theme_preference.active_name(appearance);
        if cx.theme().theme_name().as_ref() != theme_name {
            theme::apply_named_theme(theme_name, self.interface_text_scale, cx);
            cx.refresh_windows();
        }
    }

    pub(crate) fn interface_text_scale(&self) -> InterfaceTextScale {
        self.interface_text_scale
    }

    /// Applies an allowed scale to both windows on the UI thread after saving
    /// the small preference file. No log viewport state is changed.
    pub(crate) fn set_interface_text_scale(
        &mut self,
        scale: InterfaceTextScale,
        cx: &mut Context<Self>,
    ) -> std::io::Result<()> {
        if self.interface_text_scale != scale {
            crate::settings::save_interface_text_scale(scale)?;
            self.interface_text_scale = scale;
            theme::apply_interface_text_scale(scale, cx);
            self.notify_settings_window(cx);
            cx.notify();
        }
        Ok(())
    }

    pub(crate) fn set_language_preference(
        &mut self,
        preference: LanguagePreference,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> std::io::Result<()> {
        if self.language_preference == preference {
            return Ok(());
        }
        crate::settings::save_language_preference(preference)?;
        self.language_preference = preference;
        let language = preference.resolve();
        if self.language != language {
            self.language = language;
            gpui_kit::component::set_locale(language.component_locale());
            self.update.update(cx, |update, cx| {
                update.language = language;
                cx.notify();
            });
            for tab in &self.tabs {
                tab.view
                    .update(cx, |view, cx| view.set_language(language, cx));
            }
            for (input, key) in [
                (&self.keyword, Key::SearchPlaceholder),
                (&self.filter_text, Key::FilterTextPlaceholder),
                (
                    &self.filter_capture_group,
                    Key::FilterCaptureGroupPlaceholder,
                ),
                (
                    &self.filter_number_ordinals,
                    Key::FilterNumberOrdinalsPlaceholder,
                ),
                (&self.filter_description, Key::FilterDescriptionPlaceholder),
                (&self.filter_group, Key::FilterGroupPlaceholder),
                (&self.regex_table_pattern, Key::RegexTablePlaceholder),
                (&self.regex_table_range, Key::RegexTableRangePlaceholder),
            ] {
                input.update(cx, |input, cx| {
                    input.set_placeholder(text(key, language), window, cx)
                });
            }
        }
        self.notify_settings_window(cx);
        cx.notify();
        Ok(())
    }

    pub(crate) fn language_preference(&self) -> LanguagePreference {
        self.language_preference
    }

    pub(crate) fn fuzzy_search_enabled(&self) -> bool {
        self.fuzzy_search_enabled
    }

    pub(crate) fn settings_update_controls(&self) -> AnyElement {
        self.update.clone().into_any_element()
    }

    fn load_tat(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        match TatFile::load(path) {
            Ok(tat) => {
                self.reset_filter_group_rename(cx);
                self.filters = tat.filters;
                self.show_only_filtered = tat.show_only_filtered;
                // `.tat` is a compatibility import. Subsequent saves use the
                // native `.logd` format and leave the source TAT untouched.
                self.tat_path = Some(path.with_extension("logd"));
                self.selected_filter = (!self.filters.is_empty()).then_some(0);
                self.status = Some(format!(
                    "{}: {}",
                    text(Key::Filters, self.language),
                    self.filters.len()
                ));
                self.filters_changed(cx);
                self.saved_filters = self.filters.clone();
                self.saved_show_only_filtered = self.show_only_filtered;
                if !self.filters.is_empty() {
                    self.show_filter_panel(true, window, cx);
                }
            }
            Err(error) => {
                self.status = Some(format!(".tat: {error:#}"));
                cx.notify();
            }
        }
    }

    fn load_logd(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        match LogdFile::load(path) {
            Ok(file) => {
                self.reset_filter_group_rename(cx);
                self.filters = file.filters;
                self.show_only_filtered = file.show_only_filtered;
                self.tat_path = Some(path.to_path_buf());
                self.selected_filter = (!self.filters.is_empty()).then_some(0);
                self.status = Some(format!(
                    "{}: {}",
                    text(Key::Filters, self.language),
                    self.filters.len()
                ));
                self.filters_changed(cx);
                self.saved_filters = self.filters.clone();
                self.saved_show_only_filtered = self.show_only_filtered;
                if !self.filters.is_empty() {
                    self.show_filter_panel(true, window, cx);
                }
            }
            Err(error) => {
                self.status = Some(format!(".logd: {error:#}"));
                cx.notify();
            }
        }
    }

    fn save_tat(
        &mut self,
        window: &mut Window,
        after_save: Option<CloseAction>,
        cx: &mut Context<Self>,
    ) {
        let path = self.tat_path.clone().or_else(|| {
            self.tabs
                .get(self.active)
                .map(|tab| tab.path.with_extension("logd"))
        });
        let Some(path) = path else {
            let directory = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            let target = cx.prompt_for_new_path(&directory, Some("filters.logd"));
            cx.spawn_in(window, async move |this, window| {
                let Some(path) = target.await.ok().and_then(Result::ok).flatten() else {
                    return;
                };
                _ = this.update_in(window, |this, window, cx| {
                    this.save_filters_then(path, after_save, window, cx);
                });
            })
            .detach();
            return;
        };
        self.save_filters_then(path, after_save, window, cx);
    }

    fn save_filters_then(
        &mut self,
        path: PathBuf,
        after_save: Option<CloseAction>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.save_filters_to(path, cx) {
            if let Some(action) = after_save {
                self.finish_close(action, window, cx);
            }
        }
    }

    fn save_filters_to(&mut self, path: PathBuf, cx: &mut Context<Self>) -> bool {
        if let Some(error) = self
            .filters
            .iter()
            .filter(|rule| rule.regex && !rule.regex_highlight.is_full_match())
            .find_map(|rule| {
                filter_regex_error(rule, self.language)
                    .map(|error| format!("{}: {error}", rule.text))
            })
        {
            self.status = Some(error);
            cx.notify();
            return false;
        }
        let saved = if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("tat"))
        {
            TatFile {
                show_only_filtered: self.show_only_filtered,
                filters: self.filters.clone(),
                ..Default::default()
            }
            .save(&path)
        } else {
            LogdFile {
                show_only_filtered: self.show_only_filtered,
                filters: self.filters.clone(),
                ..Default::default()
            }
            .save(&path)
        };
        self.status = Some(match &saved {
            Ok(()) => {
                self.tat_path = Some(path.clone());
                self.saved_filters = self.filters.clone();
                self.saved_show_only_filtered = self.show_only_filtered;
                if let Some(order) = self.staged_filter_group_order.take() {
                    _ = crate::settings::save_filter_group_order(&order);
                    self.filter_group_order = order;
                }
                format!(
                    "{}: {}",
                    text(Key::SaveFilter, self.language),
                    path.display()
                )
            }
            Err(error) => format!("{}: {error:#}", text(Key::SaveFilter, self.language)),
        });
        cx.notify();
        saved.is_ok()
    }

    fn has_unsaved_filters(&self) -> bool {
        self.filters != self.saved_filters
            || self.show_only_filtered != self.saved_show_only_filtered
    }

    fn should_close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.has_unsaved_filters()
            || matches!(self.update.read(cx).status, UpdateStatus::Restarting)
        {
            self.close_settings_window(cx);
            return true;
        }
        self.prompt_save_filters_before_close(CloseAction::Close, window, cx);
        false
    }

    fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.should_close_window(window, cx) {
            window.remove_window();
        }
    }

    fn request_update_restart(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_unsaved_filters() {
            self.prompt_save_filters_before_close(CloseAction::RestartUpdate, window, cx);
        } else {
            self.finish_close(CloseAction::RestartUpdate, window, cx);
        }
    }

    fn finish_close(&mut self, action: CloseAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            CloseAction::Close => {
                self.close_settings_window(cx);
                window.remove_window();
            }
            CloseAction::RestartUpdate => {
                if self.update.update(cx, UpdateDialog::start_install) {
                    cx.quit();
                }
            }
        }
    }

    fn prompt_save_filters_before_close(
        &mut self,
        action: CloseAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.filter_save_prompt_open {
            return;
        }
        self.filter_save_prompt_open = true;
        let language = self.language;
        let save_app = cx.entity();
        let discard_app = save_app.clone();
        let cancel_app = save_app.clone();
        let close_app = save_app.clone();
        window.open_alert_dialog(cx, move |alert, window, _| {
            let on_close_app = close_app.clone();
            alert
                .title(text(Key::UnsavedFilters, language))
                .description(text(Key::UnsavedFiltersDetail, language))
                .on_close(move |_, _, cx| {
                    on_close_app.update(cx, |this, _| {
                        this.filter_save_prompt_open = false;
                    });
                })
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cancel-filter-save")
                                .label(text(Key::Cancel, language))
                                .on_click(window.listener_for(
                                    &cancel_app,
                                    |this: &mut LogdApp, _, window, cx| {
                                        this.filter_save_prompt_open = false;
                                        window.close_dialog(cx);
                                    },
                                )),
                        )
                        .child(
                            Button::new("discard-filter-changes")
                                .label(text(Key::DontSave, language))
                                .on_click(window.listener_for(
                                    &discard_app,
                                    move |this: &mut LogdApp, _, window, cx| {
                                        this.filter_save_prompt_open = false;
                                        window.close_dialog(cx);
                                        this.finish_close(action, window, cx);
                                    },
                                )),
                        )
                        .child(
                            Button::new("save-filter-changes")
                                .primary()
                                .label(text(Key::SaveFilter, language))
                                .on_click(window.listener_for(
                                    &save_app,
                                    move |this: &mut LogdApp, _, window, cx| {
                                        this.filter_save_prompt_open = false;
                                        window.close_dialog(cx);
                                        this.save_tat(window, Some(action), cx);
                                    },
                                )),
                        ),
                )
        });
    }

    fn open_settings_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((handle, _)) = &self.settings_window {
            if handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
            {
                return;
            }
            self.settings_window = None;
        }
        if self.settings_opening {
            return;
        }
        self.settings_opening = true;
        let app = cx.weak_entity();
        let main_window = window.window_handle();
        let options = crate::platform::settings_window_options(
            text(Key::Settings, self.language),
            window,
            cx,
        );
        let opening = gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| SettingsWindow::new(app, main_window, window, cx))
        });
        cx.spawn(async move |this, cx| match opening.await {
            Ok((handle, view)) => {
                let retained = this
                    .update(cx, |this, _| {
                        if !std::mem::take(&mut this.settings_opening) {
                            return false;
                        }
                        this.settings_window = Some((handle, view.downgrade()));
                        true
                    })
                    .unwrap_or(false);
                if !retained {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
            }
            Err(error) => {
                let _ = this.update(cx, |this, _| this.settings_opening = false);
                eprintln!("Could not open settings window: {error}");
            }
        })
        .detach();
    }

    fn notify_settings_window(&self, cx: &mut App) {
        if let Some((_, view)) = &self.settings_window {
            let _ = view.update(cx, |_, cx| cx.notify());
        }
    }

    pub(crate) fn shortcut(&self, command: Command) -> Option<&Binding> {
        self.shortcuts.binding(command)
    }

    pub(crate) fn edit_shortcut(
        &mut self,
        command: Command,
        binding: Option<Binding>,
        cx: &mut Context<Self>,
    ) -> Result<(), ShortcutEditError> {
        if self.shortcut(command) == binding.as_ref() {
            return Ok(());
        }
        let mut shortcuts = self.shortcuts.clone();
        shortcuts
            .set(command, binding)
            .map_err(ShortcutEditError::Conflict)?;
        crate::settings::save_shortcuts(&shortcuts).map_err(|error| {
            eprintln!("Could not save shortcuts: {error}");
            ShortcutEditError::SaveFailed
        })?;
        self.shortcuts = shortcuts;
        self.title_menu_open = None;
        if self.tabs.is_empty() {
            self.log_panel.update(cx, |_, cx| cx.notify());
        }
        cx.notify();
        Ok(())
    }

    fn close_settings_window(&mut self, cx: &mut App) {
        self.settings_opening = false;
        if let Some((handle, _)) = self.settings_window.take() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }

    pub(crate) fn show_filter_panel(
        &mut self,
        show: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed = self.filter_panel.read(cx).visible() != show;
        if changed {
            self.filter_panel
                .update(cx, |panel, cx| panel.set_visible(show, cx));
        }
        let id = panel_handle(self.filter_panel.clone()).panel_id(cx);
        self.finish_tool_panel_visibility(id, show, changed, window, cx);
    }

    pub(crate) fn show_search_results(
        &mut self,
        show: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.search_results_panel
            .update(cx, |panel, cx| panel.set_visible(show, cx));
        self.normalize_hidden_dock_panels(window, cx);
        let dock_area = self.dock_area.clone();
        self.schedule_layout_save(&dock_area, window, cx);
        cx.notify();
    }

    pub(crate) fn show_mark_panel(
        &mut self,
        show: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let changed = self.mark_panel.read(cx).visible() != show;
        if changed {
            self.mark_panel
                .update(cx, |panel, cx| panel.set_visible(show, cx));
        }
        let id = panel_handle(self.mark_panel.clone()).panel_id(cx);
        self.finish_tool_panel_visibility(id, show, changed, window, cx);
    }

    fn finish_tool_panel_visibility(
        &mut self,
        panel: PanelId,
        show: bool,
        changed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if changed {
            self.normalize_hidden_dock_panels(window, cx);
            self.schedule_layout_save(&self.dock_area.clone(), window, cx);
            cx.notify();
        }
        if show {
            self.dock_area.update(cx, |dock, cx| {
                // A visible flag alone does not display an inactive tab or a
                // panel in a collapsed outer dock. Reveal it where it sits.
                let Some((placement, node)) = [
                    DockPlacement::Center,
                    DockPlacement::Left,
                    DockPlacement::Right,
                    DockPlacement::Bottom,
                ]
                .into_iter()
                .find_map(|placement| {
                    let node = dock.layout(placement)?.find_panel_node(panel)?;
                    Some((placement, node))
                }) else {
                    return;
                };
                if dock.zoomed_group().is_some_and(|zoomed| zoomed != node) {
                    dock.set_zoomed_out(window, cx);
                }
                if placement != DockPlacement::Center && !dock.is_dock_open(placement) {
                    dock.toggle_dock(placement, window, cx);
                }
                dock.select_panel(panel, window, cx);
            });
        }
    }

    pub(crate) fn marked_line_count(&self, cx: &App) -> usize {
        self.tabs
            .iter()
            .map(|tab| tab.view.read(cx).marked_lines().len())
            .sum()
    }

    pub(crate) fn marked_line_title(&self, path: &Path, file_line: u64, cx: &App) -> Option<&str> {
        self.tabs
            .iter()
            .find(|tab| tab.path == path && tab.view.read(cx).is_marked(file_line))
            .map(|tab| tab.title.as_str())
    }

    pub(crate) fn marked_line_previews(&self, cx: &App) -> Vec<MarkedLogLine> {
        let mut previews = Vec::new();
        for (index, tab) in self.tabs.iter().enumerate() {
            let view = tab.view.read(cx);
            let lines = view.marked_lines();
            if lines.len() == 0 {
                continue;
            }
            let matcher = self.mark_matcher_for_tab(index, view);
            previews.extend(lines.map(|file_line| MarkedLogLine {
                path: tab.path.clone(),
                file_line,
                row: view.marked_row(file_line, &matcher),
                matcher: matcher.clone(),
            }));
        }
        previews
    }

    fn mark_matcher_for_tab(&self, index: usize, view: &LogView) -> Arc<MatcherSet> {
        let matcher = view.doc().matcher();
        if index == self.active
            || (!view.is_dirty()
                && !matcher
                    .filters()
                    .iter()
                    .any(|filter| filter.is_active() && filter.scope == FilterScope::CurrentFile))
        {
            return matcher.clone();
        }
        // An inactive tab may retain filters from when it was active, or its
        // scan may be deferred. Match only marked rows using current all-file
        // rules, without replacing the tab's scan or navigation state.
        let encoding = view.doc().encoding();
        let mut cached = self.inactive_mark_matchers.borrow_mut();
        if let Some((_, matcher)) = cached.iter().find(|(enc, _)| *enc == encoding) {
            return matcher.clone();
        }
        let matcher = Arc::new(
            MatcherSet::new(self.filters_for_tab(index), encoding)
                .unwrap_or_else(|_| MatcherSet::empty()),
        );
        cached.push((encoding, matcher.clone()));
        matcher
    }

    pub(crate) fn unmark_lines(&mut self, lines: &[(PathBuf, u64)], cx: &mut Context<Self>) {
        for tab in &self.tabs {
            let file_lines = lines
                .iter()
                .filter(|(path, _)| path == &tab.path)
                .map(|(_, file_line)| *file_line)
                .collect::<Vec<_>>();
            if !file_lines.is_empty() {
                tab.view
                    .update(cx, |view, cx| view.unmark_lines(file_lines, cx));
            }
        }
        self.mark_panel
            .update(cx, |panel, cx| panel.prune_selection(lines, cx));
        cx.notify();
    }

    pub(crate) fn copy_marked_lines(&self, lines: &[(PathBuf, u64)], cx: &mut Context<Self>) {
        let output = self
            .tabs
            .iter()
            .flat_map(|tab| {
                let view = tab.view.read(cx);
                view.marked_lines().filter_map(move |file_line| {
                    lines
                        .iter()
                        .any(|(path, line)| path == &tab.path && *line == file_line)
                        .then(|| view.doc().line_text(file_line).unwrap_or_default())
                })
            })
            .collect::<Vec<_>>()
            .join("\n");
        if !output.is_empty() {
            cx.write_to_clipboard(output.into());
        }
    }

    pub(crate) fn copy_log_lines(&self, lines: &[(PathBuf, u64)], cx: &mut Context<Self>) {
        let output = lines
            .iter()
            .filter_map(|(path, file_line)| {
                let tab = self.tabs.iter().find(|tab| &tab.path == path)?;
                tab.view.read(cx).doc().line_text(*file_line)
            })
            .collect::<Vec<_>>()
            .join("\n");
        if !output.is_empty() {
            cx.write_to_clipboard(output.into());
        }
    }

    pub(crate) fn show_regex_table(
        &mut self,
        show: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.regex_table_panel
            .update(cx, |panel, cx| panel.set_visible(show, cx));
        if show {
            self.refresh_regex_table(cx);
        }
        self.normalize_hidden_dock_panels(window, cx);
        let dock_area = self.dock_area.clone();
        self.schedule_layout_save(&dock_area, window, cx);
        cx.notify();
    }

    pub(crate) fn add_regex_table_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.regex_table_pattern.read(cx).value().to_string();
        let next = self
            .regex_table_panel
            .update(cx, |panel, cx| panel.add_page(current, window, cx));
        self.regex_table_pattern
            .update(cx, |input, cx| input.set_value(next, window, cx));
        self.refresh_regex_table(cx);
    }

    pub(crate) fn show_log_templates(
        &mut self,
        show: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.log_templates_panel
            .update(cx, |panel, cx| panel.set_visible(show, cx));
        if show {
            self.dock_area.update(cx, |dock, cx| {
                Self::place_log_templates_dock(dock, &self.log_templates_panel, true, window, cx);
            });
        }
        self.normalize_hidden_dock_panels(window, cx);
        let dock_area = self.dock_area.clone();
        self.schedule_layout_save(&dock_area, window, cx);
        cx.notify();
    }

    // The last visible panel in an outer GPUI dock cannot be dragged. Place new
    // template panels in a separate center split; migrate only locked old layouts.
    fn place_log_templates_dock(
        dock: &mut DockArea,
        panel: &Entity<LogTemplatesPanel>,
        reveal: bool,
        window: &mut Window,
        cx: &mut Context<DockArea>,
    ) {
        let panel = panel_handle(panel.clone());
        let id = panel.panel_id(cx);
        let existing = [
            DockPlacement::Center,
            DockPlacement::Bottom,
            DockPlacement::Left,
            DockPlacement::Right,
        ]
        .into_iter()
        .find(|&placement| {
            dock.layout(placement)
                .is_some_and(|tree| tree.find_panel_node(id).is_some())
        });
        let locked_dock = existing.filter(|&position| {
            position != DockPlacement::Center
                && dock.layout(position).is_some_and(|tree| {
                    tree.panels()
                        .filter_map(|id| dock.panel(id))
                        .filter(|panel| panel.visible(cx))
                        .count()
                        <= 1
                })
        });
        if existing.is_none() && !reveal {
            return;
        }
        if existing.is_none() {
            dock.add_panel_view(panel, DockPlacement::Center, None, window, cx);
        }
        if existing.is_none() || locked_dock.is_some() {
            if let Some(root) = dock
                .layout(DockPlacement::Center)
                .map(|tree| tree.root().id())
            {
                dock.move_panel(
                    id,
                    InsertTarget::Split {
                        node: root,
                        placement: Placement::Bottom,
                        size: Some(px(280.)),
                    },
                    window,
                    cx,
                );
            }
            if let Some(old) = locked_dock {
                if dock
                    .layout(old)
                    .is_some_and(|tree| tree.panels().next().is_none())
                {
                    dock.remove_dock(old, window, cx);
                }
            }
        }
        if reveal {
            if let Some(position) = existing.filter(|&position| position != DockPlacement::Center) {
                if dock
                    .layout(position)
                    .is_some_and(|tree| tree.find_panel_node(id).is_some())
                    && !dock.is_dock_open(position)
                {
                    dock.toggle_dock(position, window, cx);
                }
            }
            dock.select_panel(id, window, cx);
        }
    }

    fn notify_log_templates(&self, cx: &mut App) {
        self.log_templates_panel.update(cx, |_, cx| cx.notify());
    }

    // The active tab is the current-file scope at launch; changing the active tab alone
    // does not change a previously captured analysis of another tab.
    fn template_filters(&self) -> Vec<FilterSpec> {
        self.filters
            .iter()
            .filter(|filter| filter.is_active())
            .cloned()
            .map(|mut filter| {
                filter.group.clear();
                filter.regex_highlight = RegexHighlight::default();
                filter
            })
            .collect()
    }

    pub(crate) fn log_template_state(
        &self,
        cx: &App,
    ) -> Option<(EntityId, u64, bool, TemplateState)> {
        let tab = self.tabs.get(self.active)?;
        let job = tab
            .templates
            .as_ref()
            .filter(|job| job.current_for(tab.view.read(cx)));
        Some(match job {
            Some(job) => (
                tab.view.entity_id(),
                job.generation,
                tab.template_filtered,
                job.state.clone(),
            ),
            None => (
                tab.view.entity_id(),
                0,
                tab.template_filtered,
                TemplateState::Idle,
            ),
        })
    }

    pub(crate) fn set_log_templates_filtered(&mut self, filtered: bool, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get_mut(self.active) {
            if tab.template_filtered != filtered {
                tab.template_filtered = filtered;
                tab.templates = None;
                self.notify_log_templates(cx);
            }
        }
    }

    /// Starts bounded, local analysis for the active source and its approved filters.
    pub(crate) fn start_log_templates(&mut self, cx: &mut Context<Self>) {
        let filters = if self
            .tabs
            .get(self.active)
            .is_some_and(|tab| tab.template_filtered)
        {
            self.template_filters()
        } else {
            Vec::new()
        };
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return;
        };
        let doc = tab.view.read(cx).doc();
        if tab.templates.as_ref().is_some_and(|job| {
            job.current_for(tab.view.read(cx)) && matches!(job.state, TemplateState::Running(_))
        }) {
            return;
        }
        let source = doc.source().clone();
        let encoding = doc.encoding();
        let view_id = tab.view.entity_id();
        self.template_generation += 1;
        let generation = self.template_generation;
        let progress = Arc::new(ScanProgress::default());
        tab.templates = Some(TemplateJob {
            generation,
            source: source.clone(),
            encoding,
            filters: filters.clone(),
            state: TemplateState::Running(progress.clone()),
            inspection: None,
        });
        self.notify_log_templates(cx);

        let worker = cx.background_executor().spawn(async move {
            match MatcherSet::new(filters, encoding) {
                Ok(matcher) => mine_log_templates(&source, encoding, &matcher, &progress)
                    .map_or(TemplateState::Cancelled, |report| {
                        TemplateState::Done(Arc::new(report))
                    }),
                Err(error) => TemplateState::Failed(format!("{error:#}").into()),
            }
        });
        cx.spawn(async move |this, cx| {
            let result = worker.await;
            _ = this.update(cx, |this, cx| {
                let Some(tab) = this
                    .tabs
                    .iter_mut()
                    .find(|tab| tab.view.entity_id() == view_id)
                else {
                    return;
                };
                let Some(job) = &mut tab.templates else {
                    return;
                };
                if job.generation == generation
                    && job.current_for(tab.view.read(cx))
                    && matches!(job.state, TemplateState::Running(_))
                {
                    job.state = result;
                    this.notify_log_templates(cx);
                }
            });
        })
        .detach();

        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(100))
                .await;
            let running = this
                .update(cx, |this, cx| {
                    let running = this
                        .tabs
                        .iter()
                        .find(|tab| tab.view.entity_id() == view_id)
                        .and_then(|tab| tab.templates.as_ref())
                        .is_some_and(|job| {
                            job.generation == generation
                                && matches!(job.state, TemplateState::Running(_))
                        });
                    if running
                        && this
                            .active_view()
                            .is_some_and(|view| view.entity_id() == view_id)
                        && this.log_templates_panel.read(cx).visible()
                    {
                        this.notify_log_templates(cx);
                    }
                    running
                })
                .unwrap_or(false);
            if !running {
                break;
            }
        })
        .detach();
    }

    pub(crate) fn cancel_log_templates(&mut self, cx: &mut Context<Self>) {
        if let Some(job) = self
            .tabs
            .get_mut(self.active)
            .and_then(|tab| tab.templates.as_mut())
        {
            if let TemplateState::Running(progress) = &job.state {
                progress.cancel();
                job.state = TemplateState::Cancelled;
                self.notify_log_templates(cx);
            }
        }
    }

    fn active_template_job(
        &mut self,
        identity: (EntityId, u64),
        cx: &App,
    ) -> Option<&mut TemplateJob> {
        let tab = self.tabs.get_mut(self.active)?;
        let job = tab.templates.as_mut()?;
        (tab.view.entity_id() == identity.0
            && job.generation == identity.1
            && job.current_for(tab.view.read(cx)))
        .then_some(job)
    }

    pub(crate) fn template_hit_view(&self, cx: &App) -> Option<TemplateHitView> {
        let tab = self.tabs.get(self.active)?;
        let job = tab.templates.as_ref()?;
        job.current_for(tab.view.read(cx)).then_some(())?;
        Some(job.inspection.as_ref()?.view.clone())
    }

    pub(crate) fn open_template_hits(
        &mut self,
        identity: (EntityId, u64),
        row: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(job) = self.active_template_job(identity, cx) else {
            return;
        };
        let TemplateState::Done(report) = &job.state else {
            return;
        };
        let Some(template) = report.templates.get(row) else {
            return;
        };
        let cursor = template.first_cursor();
        job.inspection = Some(TemplateInspection {
            view: TemplateHitView {
                template: row,
                first: 0,
                selected: 0,
                hits: Arc::default(),
                loading: false,
                failed: false,
            },
            pending: None,
        });
        self.load_template_hits(
            identity,
            TemplateHitRequest {
                cursor,
                first: 0,
                backward: false,
                select_last: false,
            },
            cx,
        );
    }

    pub(crate) fn close_template_hits(
        &mut self,
        identity: (EntityId, u64),
        cx: &mut Context<Self>,
    ) {
        if let Some(job) = self.active_template_job(identity, cx) {
            job.inspection = None;
            self.notify_log_templates(cx);
        }
    }

    pub(crate) fn cancel_template_hits(
        &mut self,
        identity: (EntityId, u64),
        cx: &mut Context<Self>,
    ) {
        let Some(job) = self.active_template_job(identity, cx) else {
            return;
        };
        let Some(inspection) = &mut job.inspection else {
            return;
        };
        if let Some(progress) = inspection.pending.take() {
            progress.cancel();
            inspection.view.loading = false;
        }
        if inspection.view.hits.is_empty() {
            job.inspection = None;
        }
        self.notify_log_templates(cx);
    }

    pub(crate) fn select_template_hit(
        &mut self,
        identity: (EntityId, u64),
        ordinal: u64,
        cx: &mut Context<Self>,
    ) {
        let Some(job) = self.active_template_job(identity, cx) else {
            return;
        };
        let Some(inspection) = &mut job.inspection else {
            return;
        };
        let page = &mut inspection.view;
        if page.loading {
            return;
        }
        let Some(index) = ordinal
            .checked_sub(page.first)
            .and_then(|i| usize::try_from(i).ok())
        else {
            return;
        };
        let Some(hit) = page.hits.get(index) else {
            return;
        };
        let line = hit.line;
        page.selected = index;
        self.goto_template_sample(identity.0, identity.1, line, cx);
        self.notify_log_templates(cx);
    }

    pub(crate) fn step_template_hit(
        &mut self,
        identity: (EntityId, u64),
        backwards: bool,
        by_page: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(job) = self.active_template_job(identity, cx) else {
            return;
        };
        let TemplateState::Done(report) = &job.state else {
            return;
        };
        let Some(inspection) = &job.inspection else {
            return;
        };
        let page = &inspection.view;
        if page.loading || page.hits.is_empty() {
            return;
        }
        let ordinal = page.first + page.selected as u64;
        let next = if backwards {
            ordinal.checked_sub(1)
        } else {
            Some(ordinal + 1)
        };
        let end = page.first + page.hits.len() as u64;
        if !by_page {
            if let Some(next) = next.filter(|&next| (page.first..end).contains(&next)) {
                self.select_template_hit(identity, next, cx);
                return;
            }
        }
        let request = if backwards && page.first > 0 {
            TemplateHitRequest {
                cursor: page.hits[0].before,
                first: page.first.saturating_sub(TEMPLATE_HIT_PAGE_SIZE as u64),
                backward: true,
                select_last: !by_page,
            }
        } else if !backwards && end < report.templates[page.template].count {
            TemplateHitRequest {
                cursor: page.hits.last().unwrap().after,
                first: end,
                backward: false,
                select_last: false,
            }
        } else {
            return;
        };
        self.load_template_hits(identity, request, cx);
    }

    fn load_template_hits(
        &mut self,
        identity: (EntityId, u64),
        request: TemplateHitRequest,
        cx: &mut Context<Self>,
    ) {
        let Some(job) = self.active_template_job(identity, cx) else {
            return;
        };
        let TemplateState::Done(report) = &job.state else {
            return;
        };
        let Some(inspection) = &mut job.inspection else {
            return;
        };
        if inspection.pending.is_some() {
            return;
        }
        let report = report.clone();
        let row = inspection.view.template;
        let source = job.source.clone();
        let filters = job.filters.clone();
        let encoding = job.encoding;
        let progress = Arc::new(ScanProgress::default());
        inspection.view.loading = true;
        inspection.view.failed = false;
        inspection.pending = Some(progress.clone());
        self.notify_log_templates(cx);

        let worker_progress = progress.clone();
        let worker = cx.background_executor().spawn(async move {
            let matcher = MatcherSet::new(filters, encoding).ok()?;
            let template = &report.templates[row];
            let hits = read_template_hits(
                &source,
                encoding,
                &matcher,
                template,
                request.cursor,
                request.backward,
                &worker_progress,
            )?;
            let expected = (template.count - request.first).min(TEMPLATE_HIT_PAGE_SIZE as u64);
            (hits.len() as u64 == expected && !hits.is_empty()).then_some(hits)
        });
        cx.spawn(async move |this, cx| {
            let hits = worker.await;
            _ = this.update(cx, |this, cx| {
                let Some(tab) = this
                    .tabs
                    .iter_mut()
                    .find(|tab| tab.view.entity_id() == identity.0)
                else {
                    return;
                };
                let Some(job) = &mut tab.templates else {
                    return;
                };
                if job.generation != identity.1 || !job.current_for(tab.view.read(cx)) {
                    return;
                }
                let Some(inspection) = &mut job.inspection else {
                    return;
                };
                if !inspection
                    .pending
                    .as_ref()
                    .is_some_and(|pending| Arc::ptr_eq(pending, &progress))
                {
                    return;
                }
                inspection.pending = None;
                let page = &mut inspection.view;
                page.loading = false;
                let target = if let Some(hits) = hits {
                    page.first = request.first;
                    page.selected = if request.select_last {
                        hits.len() - 1
                    } else {
                        0
                    };
                    let line = hits[page.selected].line;
                    page.hits = Arc::new(hits);
                    Some(line)
                } else {
                    page.failed = true;
                    None
                };
                if this
                    .active_view()
                    .is_some_and(|view| view.entity_id() == identity.0)
                {
                    if let Some(line) = target {
                        this.goto_template_sample(identity.0, identity.1, line, cx);
                    }
                    this.notify_log_templates(cx);
                }
            });
        })
        .detach();
    }

    fn template_sample_view(
        &self,
        id: EntityId,
        generation: u64,
        cx: &App,
    ) -> Option<&Entity<LogView>> {
        let tab = self.tabs.get(self.active)?;
        let job = tab.templates.as_ref()?;
        (tab.view.entity_id() == id
            && job.generation == generation
            && job.current_for(tab.view.read(cx))
            && matches!(job.state, TemplateState::Done(_)))
        .then_some(&tab.view)
    }

    pub(crate) fn read_template_sample(
        &self,
        id: EntityId,
        generation: u64,
        line: u64,
        cx: &App,
    ) -> Option<String> {
        self.template_sample_view(id, generation, cx)?
            .read(cx)
            .doc()
            .line_text(line)
    }

    pub(crate) fn goto_template_sample(
        &mut self,
        id: EntityId,
        generation: u64,
        line: u64,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = self.template_sample_view(id, generation, cx).cloned() {
            view.update(cx, |view, cx| view.reveal_search_result(line, cx));
        }
    }

    pub(crate) fn remove_regex_table_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.regex_table_pattern.read(cx).value().to_string();
        let next = self.regex_table_panel.update(cx, |panel, cx| {
            panel.remove_active_page(current, window, cx)
        });
        self.regex_table_pattern
            .update(cx, |input, cx| input.set_value(next, window, cx));
        self.refresh_regex_table(cx);
    }

    pub(crate) fn export_regex_table_csv(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.regex_table_panel
            .update(cx, |panel, cx| panel.export_csv(window, cx));
    }

    pub(crate) fn search_results_title_summary(&self, cx: &App) -> String {
        let has_search = !self.search_query.is_empty();
        let has_filter_results = self.has_multi_file_filter_results();
        let mut total_matches = 0usize;
        let mut matched_files = 0usize;

        for tab in &self.tabs {
            let view = tab.view.read(cx);
            let lines = if has_search {
                view.search_matches()
            } else if has_filter_results {
                view.multi_file_filter_matches()
            } else {
                None
            };
            if let Some(lines) = lines.filter(|lines| !lines.is_empty()) {
                total_matches = total_matches.saturating_add(lines.len());
                matched_files += 1;
            }
        }

        format!(
            "{} {}  |  {} {}",
            group(total_matches as u64),
            text(Key::Matches, self.language),
            group(matched_files as u64),
            text(Key::Files, self.language)
        )
    }

    fn search_results_progress(&self, cx: &App) -> Option<f32> {
        let has_search = !self.search_query.is_empty();
        let has_filter_results = self.has_multi_file_filter_results();
        if (!has_search && !has_filter_results) || self.tabs.is_empty() {
            return None;
        }

        let mut pending = false;
        let completed = self
            .tabs
            .iter()
            .map(|tab| {
                let view = tab.view.read(cx);
                let result_progress = if has_search {
                    view.search_scanning_progress()
                } else {
                    view.scanning_progress()
                };
                let indexing_progress = view.indexing_progress();
                pending |= result_progress.is_some() || indexing_progress.is_some();
                match (result_progress, indexing_progress) {
                    (Some(result), Some(indexing)) => result.min(indexing),
                    (Some(result), None) => result,
                    (None, Some(indexing)) => indexing,
                    (None, None) => 1.0,
                }
            })
            .sum::<f32>();

        pending.then(|| completed / self.tabs.len() as f32)
    }

    fn dispatch(&mut self, command: MenuCommand, window: &mut Window, cx: &mut Context<Self>) {
        if self.title_menu_open.take().is_some() {
            cx.notify();
        }
        match command {
            MenuCommand::Shortcut(command) => self.dispatch_shortcut(command, window, cx),
            MenuCommand::OpenRecent(path) => self.open_path(&path, window, cx),
            MenuCommand::ClearRecentFiles => self.clear_recent_files(cx),
            MenuCommand::ClearLiveLogHistory => self.clear_live_log_history(window, cx),
            MenuCommand::SetEncoding(encoding) => self.set_encoding(encoding, window, cx),
            MenuCommand::CopySelection => {
                if let Some(view) = self.active_view().cloned() {
                    view.update(cx, |view, cx| view.copy_selection(cx));
                }
            }
            MenuCommand::ToggleFuzzySearch => {
                self.set_fuzzy_search_enabled(!self.fuzzy_search_enabled, cx)
            }
            MenuCommand::DeleteFilter => self.delete_selected_filter(cx),
        }
    }

    fn shortcut_enabled(&self, command: Command, cx: &App) -> bool {
        match command {
            Command::Refresh
            | Command::SaveEditedCopy
            | Command::AddSelectionToFilters
            | Command::CloseTab => self.active_view().is_some(),
            Command::NextTab | Command::PreviousTab => self.tabs.len() > 1,
            Command::EditFilter => self.selected_filter.is_some(),
            Command::Export => self
                .active_view()
                .is_some_and(|view| view.read(cx).can_export()),
            _ => true,
        }
    }

    fn dispatch_shortcut(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        if !self.shortcut_enabled(command, cx) {
            return;
        }
        match command {
            Command::Open => self.prompt_open(window, cx),
            Command::ImportFilters => self.prompt_import_filters(window, cx),
            Command::Search => self.focus_search(window, cx),
            Command::Refresh => self.refresh_active(window, cx),
            Command::Export => {
                if let Some(view) = self.active_view().cloned() {
                    view.update(cx, |view, cx| view.export_filtered(window, cx));
                }
            }
            Command::SaveEditedCopy => {
                if let Some(view) = self.active_view().cloned() {
                    view.update(cx, |view, cx| view.save_edited_copy(window, cx));
                }
            }
            Command::NextTab => self.set_active((self.active + 1) % self.tabs.len(), cx),
            Command::PreviousTab => {
                self.set_active((self.active + self.tabs.len() - 1) % self.tabs.len(), cx)
            }
            Command::CloseTab => self.close_tab(self.active, cx),
            Command::AddFilter => self.begin_add_filter(window, cx),
            Command::AddSelectionToFilters => self.begin_add_filter_from_selection(window, cx),
            Command::EditFilter => self.begin_edit_filter(window, cx),
            Command::SaveFilters => self.save_tat(window, None, cx),
            Command::ToggleFilters => {
                let visible = self.filter_panel.read(cx).visible();
                self.show_filter_panel(!visible, window, cx);
            }
            Command::ToggleSearchResults => {
                let visible = self.search_results_panel.read(cx).visible();
                self.show_search_results(!visible, window, cx);
            }
            Command::ToggleLogTemplates => {
                let visible = self.log_templates_panel.read(cx).visible();
                self.show_log_templates(!visible, window, cx);
            }
            Command::ToggleFilteredOnly => self.set_show_only(!self.show_only_filtered, window, cx),
            Command::Settings => self.open_settings_window(window, cx),
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !window.is_window_active() {
            return;
        }
        let Some(command) =
            Binding::from_event(event).and_then(|binding| self.shortcuts.command_for(&binding))
        else {
            return;
        };
        if self.shortcut_enabled(command, cx) {
            cx.stop_propagation();
            if !event.is_held {
                self.dispatch(MenuCommand::Shortcut(command), window, cx);
            }
        }
    }

    fn shortcut_menu_item(
        app: &Entity<Self>,
        command: Command,
        label: &'static str,
        binding: Option<Keystroke>,
        enabled: bool,
        checked: bool,
        window: &mut Window,
    ) -> PopupMenuItem {
        let item = match binding {
            Some(stroke) => PopupMenuItem::element(move |_, _| {
                h_flex()
                    .flex_1()
                    .justify_between()
                    .items_center()
                    .gap_6()
                    .child(label)
                    .child(Kbd::new(stroke.clone()).appearance(false))
            })
            .accessibility_label(label),
            None => PopupMenuItem::new(label),
        };
        item.checked(checked)
            .disabled(!enabled)
            .on_click(window.listener_for(app, move |this, _, window, cx| {
                this.dispatch(MenuCommand::Shortcut(command), window, cx);
            }))
    }

    fn title_menu(
        &self,
        command_group: Key,
        button: Button,
        builder: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = match command_group {
            Key::File => "menu-file",
            Key::View => "menu-view",
            Key::Encoding => "menu-encoding",
            _ => "menu-filters",
        };
        let app = cx.entity();
        let open_app = app.clone();
        let open = self.title_menu_open == Some(command_group);
        title_bar::popup_menu(
            id,
            button,
            open,
            move |is_open, _window, cx| {
                open_app.update(cx, |this, cx| {
                    if *is_open {
                        this.title_menu_open = Some(command_group);
                    } else if this.title_menu_open == Some(command_group) {
                        this.title_menu_open = None;
                    }
                    cx.notify();
                });
            },
            builder,
            window,
            cx,
        )
    }

    fn menu_button(
        &self,
        command_group: Key,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let app = cx.entity();
        let lang = self.language;
        let recent = self.recent_files.clone();
        let selected = self.selected_filter.is_some();
        let has_view = self.active_view().is_some();
        let filters_visible = self.filter_panel.read(cx).visible();
        let search_results_visible = self.search_results_panel.read(cx).visible();
        let templates_visible = self.log_templates_panel.read(cx).visible();
        let show_only_filtered = self.show_only_filtered;
        // GPUI builds this popup during LogdApp::render. Snapshot the metadata
        // up front rather than reborrowing the app entity from the menu builder.
        let shortcut_items: BTreeMap<_, _> = if self.title_menu_open == Some(command_group) {
            Command::ALL
                .iter()
                .map(|&command| {
                    (
                        command,
                        (
                            self.shortcut(command).map(Binding::keystroke),
                            self.shortcut_enabled(command, cx),
                        ),
                    )
                })
                .collect()
        } else {
            BTreeMap::new()
        };
        let item_app = app.clone();
        let shortcut_item = move |command: Command, checked, window: &mut Window| {
            let (binding, enabled) = &shortcut_items[&command];
            Self::shortcut_menu_item(
                &item_app,
                command,
                text(command.label(), lang),
                binding.clone(),
                *enabled,
                checked,
                window,
            )
        };
        let active_encoding = self
            .active_view()
            .map(|view| view.read(cx).doc().encoding());
        let id = match command_group {
            Key::File => "menu-file",
            Key::View => "menu-view",
            Key::Encoding => "menu-encoding",
            _ => "menu-filters",
        };
        let button = Button::new(id)
            .xsmall()
            .ghost()
            .text_color(palette.foreground)
            .label(text(command_group, lang));

        match command_group {
            Key::File => self.title_menu(
                command_group,
                button,
                move |menu, window, cx| {
                    let clear_live_log_app = app.clone();
                    let item = |command, window: &mut Window| shortcut_item(command, false, window);
                    let menu = menu
                        .item(item(Command::Open, window))
                        .item(item(Command::Refresh, window))
                        .item(item(Command::Export, window))
                        .item(item(Command::SaveEditedCopy, window))
                        .item(item(Command::CloseTab, window))
                        .separator()
                        .item(item(Command::Settings, window))
                        .separator()
                        .item(
                            PopupMenuItem::new(text(Key::ClearLiveLogHistory, lang)).on_click(
                                window.listener_for(&clear_live_log_app, |this, _, window, cx| {
                                    this.dispatch(MenuCommand::ClearLiveLogHistory, window, cx)
                                }),
                            ),
                        );
                    let submenu_recent = recent.clone();
                    let submenu_app = app.clone();
                    let clear_recent_app = app.clone();
                    menu.submenu(
                        text(Key::RecentFiles, lang),
                        window,
                        cx,
                        move |menu, window, _| {
                            let menu = if submenu_recent.is_empty() {
                                menu.item(
                                    PopupMenuItem::new(text(Key::NoRecentFiles, lang))
                                        .disabled(true),
                                )
                            } else {
                                submenu_recent.iter().enumerate().fold(
                                    menu.max_w(px(480.)),
                                    |menu, (index, path)| {
                                        let target = path.clone();
                                        let target_app = submenu_app.clone();
                                        let full_path = path.display().to_string();
                                        menu.item(
                                            PopupMenuItem::element(move |_, _| {
                                                let label = full_path.clone();
                                                let tooltip = full_path.clone();
                                                div()
                                                    .id(("recent-file-label", index))
                                                    .w(px(440.))
                                                    .overflow_hidden()
                                                    .text_ellipsis_middle()
                                                    .child(label)
                                                    .tooltip(move |window, cx| {
                                                        gpui_kit::component::tooltip::Tooltip::new(
                                                            tooltip.clone(),
                                                        )
                                                        .build(window, cx)
                                                    })
                                            })
                                            .on_click(window.listener_for(
                                                &target_app,
                                                move |this, _, window, cx| {
                                                    this.dispatch(
                                                        MenuCommand::OpenRecent(target.clone()),
                                                        window,
                                                        cx,
                                                    )
                                                },
                                            )),
                                        )
                                    },
                                )
                            };
                            let has_recent_files = !submenu_recent.is_empty();
                            let clear_recent_app = clear_recent_app.clone();
                            menu.separator().item(
                                PopupMenuItem::new(text(Key::ClearRecentFiles, lang))
                                    .disabled(!has_recent_files)
                                    .on_click(window.listener_for(
                                        &clear_recent_app,
                                        |this, _, window, cx| {
                                            this.dispatch(MenuCommand::ClearRecentFiles, window, cx)
                                        },
                                    )),
                            )
                        },
                    )
                },
                window,
                cx,
            ),
            Key::View => self.title_menu(
                command_group,
                button,
                move |menu, window, _| {
                    let item = &shortcut_item;
                    menu.item(item(Command::Search, false, window))
                        .item(item(Command::ToggleFilters, filters_visible, window))
                        .item(item(
                            Command::ToggleSearchResults,
                            search_results_visible,
                            window,
                        ))
                        .item(item(Command::ToggleLogTemplates, templates_visible, window))
                        .item(item(
                            Command::ToggleFilteredOnly,
                            show_only_filtered,
                            window,
                        ))
                        .separator()
                        .item(item(Command::NextTab, false, window))
                        .item(item(Command::PreviousTab, false, window))
                        .item(
                            PopupMenuItem::new(text(Key::Copy, lang))
                                .disabled(!has_view)
                                .on_click(window.listener_for(&app, |this, _, window, cx| {
                                    this.dispatch(MenuCommand::CopySelection, window, cx)
                                })),
                        )
                },
                window,
                cx,
            ),
            Key::Encoding => self.title_menu(
                command_group,
                button,
                move |menu, window, _| {
                    Encoding::ALL
                        .iter()
                        .copied()
                        .fold(menu.scrollable(true), |menu, encoding| {
                            let encoding_app = app.clone();
                            menu.item(
                                PopupMenuItem::new(encoding.label())
                                    .checked(active_encoding == Some(encoding))
                                    .disabled(!has_view)
                                    .on_click(window.listener_for(
                                        &encoding_app,
                                        move |this, _, window, cx| {
                                            this.dispatch(
                                                MenuCommand::SetEncoding(encoding),
                                                window,
                                                cx,
                                            )
                                        },
                                    )),
                            )
                        })
                },
                window,
                cx,
            ),
            _ => self.title_menu(
                command_group,
                button,
                move |menu, window, _| {
                    let item = |command, window: &mut Window| shortcut_item(command, false, window);
                    menu.item(item(Command::ImportFilters, window))
                        .item(item(Command::AddFilter, window))
                        .item(item(Command::AddSelectionToFilters, window))
                        .item(item(Command::EditFilter, window))
                        .item(
                            PopupMenuItem::new(text(Key::DeleteFilter, lang))
                                .disabled(!selected)
                                .on_click(window.listener_for(&app, |this, _, window, cx| {
                                    this.dispatch(MenuCommand::DeleteFilter, window, cx)
                                })),
                        )
                        .item(item(Command::SaveFilters, window))
                },
                window,
                cx,
            ),
        }
    }

    fn settings_button(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let app = cx.entity();
        Button::new("menu-settings")
            .xsmall()
            .ghost()
            .text_color(theme::palette(cx).foreground)
            .label(text(Key::Settings, self.language))
            .on_click(window.listener_for(&app, |this, _, window, cx| {
                cx.stop_propagation();
                this.dispatch(MenuCommand::Shortcut(Command::Settings), window, cx);
            }))
            .into_any_element()
    }

    fn render_title_bar(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let app = cx.entity();
        let filters_open = self.filter_panel.read(cx).visible();
        let mark_panel_open = self.mark_panel.read(cx).visible();
        let search_results_open = self.search_results_panel.read(cx).visible();
        let regex_table_open = self.regex_table_panel.read(cx).visible();
        let lang = self.language;
        let filter_toggle_app = app.clone();
        let search_results_toggle_app = app.clone();
        let regex_table_toggle_app = app.clone();
        let show_only_app = app.clone();
        let capture_running = self.live_capture_running();
        let capture_app = app.clone();
        let mark_toggle_app = app.clone();
        let left = h_flex()
            .h_full()
            .items_center()
            .gap_1()
            .pl_2()
            .child(self.menu_button(Key::File, window, cx))
            .child(self.menu_button(Key::View, window, cx))
            .child(self.menu_button(Key::Encoding, window, cx))
            .child(self.menu_button(Key::Filters, window, cx))
            .child(self.settings_button(window, cx))
            .into_any_element();
        let right = h_flex()
            .h_full()
            .flex_none()
            .items_center()
            .gap_1()
            .pl_1()
            .child(title_bar::capture_toggle(
                capture_running,
                text(
                    if capture_running {
                        Key::StopLiveCapture
                    } else {
                        Key::StartLiveCapture
                    },
                    lang,
                ),
                palette,
                move |_, _, cx| {
                    capture_app.update(cx, |app, cx| app.toggle_live_capture(cx));
                },
            ))
            .child(title_bar::mark_toggle(
                mark_panel_open,
                text(
                    if mark_panel_open {
                        Key::HideMarks
                    } else {
                        Key::ShowMarks
                    },
                    lang,
                ),
                palette,
                move |_, window, cx| {
                    mark_toggle_app.update(cx, |app, cx| {
                        app.show_mark_panel(!mark_panel_open, window, cx)
                    });
                },
            ))
            .child(title_bar::show_only_toggle(
                self.show_only_filtered,
                lang,
                palette,
                move |window, cx| {
                    show_only_app.update(cx, |app, cx| {
                        app.set_show_only(!app.show_only_filtered, window, cx)
                    });
                },
            ))
            .child(title_bar::regex_table_toggle(
                regex_table_open,
                text(
                    if regex_table_open {
                        Key::HideRegexTable
                    } else {
                        Key::ShowRegexTable
                    },
                    lang,
                ),
                palette,
                move |_, window, cx| {
                    regex_table_toggle_app.update(cx, |app, cx| {
                        app.show_regex_table(!regex_table_open, window, cx)
                    });
                },
            ))
            .child(title_bar::panel_toggle(
                "title-toggle-filters",
                IconName::PanelLeft,
                IconName::PanelLeftOpen,
                filters_open,
                false,
                text(
                    if filters_open {
                        Key::HideFilters
                    } else {
                        Key::ShowFilters
                    },
                    lang,
                ),
                move |_, window, cx| {
                    filter_toggle_app.update(cx, |app, cx| {
                        app.show_filter_panel(!filters_open, window, cx)
                    });
                },
            ))
            .child(title_bar::panel_toggle(
                "title-toggle-search-results",
                IconName::PanelBottom,
                IconName::PanelBottomOpen,
                search_results_open,
                false,
                text(
                    if search_results_open {
                        Key::HideSearchResults
                    } else {
                        Key::ShowSearchResults
                    },
                    lang,
                ),
                move |_, window, cx| {
                    search_results_toggle_app.update(cx, |app, cx| {
                        app.show_search_results(!search_results_open, window, cx)
                    });
                },
            ))
            .into_any_element();
        let input = self
            .search_expansion
            .open
            .then(|| self.render_search_input(window, cx));
        let open_search = window.listener_for(&app, |this, _, window, cx| {
            this.focus_search(window, cx);
        });
        let search = self
            .search_expansion
            .render(input, window, cx, lang, open_search)
            .into_any_element();
        let close_app = cx.weak_entity();
        title_bar::render(left, search, right, window, lang, cx, move |window, cx| {
            close_app
                .update(cx, |app, cx| app.request_close(window, cx))
                .ok();
        })
        .into_any_element()
    }

    fn render_search_input(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let app = cx.entity();
        let palette = theme::palette(cx);
        let lang = self.language;
        let has_search_history = !self.search_history.is_empty();
        let search_history_select = self.search_history_select.clone();
        let search_suggestions = self.search_suggestions.clone();
        let search_suggestion_index = self.search_suggestion_index;
        let keyword = self.keyword.clone();
        let clear_app = app.clone();
        let search_input_app = app.clone();
        let fuzzy_toggle_app = app.clone();
        let fuzzy_search_enabled = self.fuzzy_search_enabled;
        let search_history_combo = Combobox::new(&search_history_select)
            .small()
            .w_full()
            .h_full()
            .appearance(false)
            .menu_max_h(px(320.))
            .render_trigger(move |_, window, _| {
                let fuzzy_toggle_app = fuzzy_toggle_app.clone();
                h_flex()
                    .w_full()
                    .h_full()
                    .min_w_0()
                    .items_center()
                    .child(title_bar::fuzzy_search_toggle(
                        fuzzy_search_enabled,
                        text(Key::FuzzySearch, lang),
                        palette,
                        move |_, window, cx| {
                            fuzzy_toggle_app.update(cx, |this, cx| {
                                this.dispatch(MenuCommand::ToggleFuzzySearch, window, cx)
                            });
                        },
                    ))
                    .child(
                        div()
                            .id("search-keyword-input")
                            .min_w_0()
                            .flex_1()
                            .h_full()
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .on_action(window.listener_for(
                                &search_input_app,
                                |this, _: &MoveDown, _, cx| {
                                    cx.stop_propagation();
                                    if this.search_suggestions_open {
                                        this.move_search_suggestion(true, cx);
                                    } else {
                                        this.jump_search_match(true, cx);
                                    }
                                },
                            ))
                            .on_action(window.listener_for(
                                &search_input_app,
                                |this, _: &MoveUp, _, cx| {
                                    cx.stop_propagation();
                                    if this.search_suggestions_open {
                                        this.move_search_suggestion(false, cx);
                                    } else {
                                        this.jump_search_match(false, cx);
                                    }
                                },
                            ))
                            .on_action(window.listener_for(
                                &search_input_app,
                                |this, _: &Escape, window, cx| {
                                    cx.stop_propagation();
                                    this.search_suggestions_open = false;
                                    this.search_suggestion_index = None;
                                    this.collapse_empty_search(window, cx);
                                    cx.notify();
                                },
                            ))
                            // Keep Enter in the text input; otherwise the enclosing
                            // combobox treats it as a request to open history.
                            .on_action(|_: &Enter, _, cx| cx.stop_propagation())
                            .child(Input::new(&keyword).small().appearance(false)),
                    )
                    .child(control_tooltip(
                        "search-history-tooltip",
                        text(Key::SearchHistory, lang),
                        Icon::new(IconName::ChevronDown).xsmall(),
                    ))
            })
            .empty(move |_, _| {
                h_flex()
                    .justify_center()
                    .py_6()
                    .child(text(Key::NoSearchHistory, lang))
            })
            .footer(move |window, _| {
                h_flex().justify_end().child(
                    Button::new("clear-search-history")
                        .small()
                        .ghost()
                        .label(text(Key::ClearSearchHistory, lang))
                        .disabled(!has_search_history)
                        .on_click(window.listener_for(&clear_app, |this, _, window, cx| {
                            this.clear_search_history(window, cx)
                        })),
                )
            });
        let suggestion_rows = search_suggestions
            .into_iter()
            .enumerate()
            .map(|(index, value)| {
                let suggestion_app = app.clone();
                let accepted = value.clone();
                h_flex()
                    .id(("search-suggestion", index))
                    .w_full()
                    .min_h(px(28.))
                    .px_2()
                    .items_center()
                    .text_size(theme::ui_text_size(12.))
                    .cursor_pointer()
                    .when(search_suggestion_index == Some(index), |row| {
                        row.bg(palette.selection)
                    })
                    .hover(|style| style.bg(palette.control_hover))
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(
                        window.listener_for(&suggestion_app, move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.accept_search_value(accepted.clone(), window, cx);
                        }),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(value),
                    )
            })
            .collect::<Vec<_>>();
        let suggestions_popup = v_flex()
            .id("search-suggestions")
            .absolute()
            .top(px(33.))
            .left_0()
            .right_0()
            .max_h(px(320.))
            .overflow_y_scroll()
            .bg(palette.background)
            .border_1()
            .border_color(palette.border)
            .rounded(px(6.))
            .shadow_md()
            .on_scroll(|_, _, cx| {
                // This popup is rendered through `deferred`, so it is not
                // guaranteed to bubble through the title-bar container.
                cx.stop_propagation();
            })
            .children(suggestion_rows);
        h_flex()
            .id("title-search-input")
            .track_focus(&self.search_controls_focus)
            .relative()
            .w_full()
            .h_full()
            .min_w_0()
            .on_mouse_down_out(window.listener_for(&app, |this, _, window, cx| {
                // The history list is a deferred popup outside the input's
                // bounds. Let its own dismissal or selection handle the click.
                let history = this.search_history_select.read(cx).focus_handle(cx);
                if !history.contains_focused(window, cx) {
                    this.collapse_empty_search(window, cx);
                }
            }))
            // The title-bar search overlay sits above the log view. Stop wheel
            // bubbling at this boundary after the popup's own scroll handler has
            // consumed it, so the log viewport never scrolls underneath.
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .bg(palette.input_background)
            .border_1()
            .border_color(palette.border)
            .rounded(px(8.))
            .text_color(palette.foreground)
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .h_full()
                    .child(search_history_combo),
            )
            .when(self.search_suggestions_open, |center| {
                center.child(deferred(suggestions_popup))
            })
            .into_any_element()
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = theme::palette(cx);
        let app = cx.entity();
        let lang = self.language;
        let tab_scroll = self.tab_scroll.clone();
        let tab_entity_id = cx.entity_id();
        let tabs = h_flex()
            .id("tab-strip")
            .w_full()
            .h(px(24.))
            .flex_none()
            .bg(palette.tab_bar)
            .border_b_1()
            .border_color(palette.border)
            .text_size(theme::ui_text_size(12.))
            .overflow_x_scroll()
            .track_scroll(&self.tab_scroll)
            .on_scroll(move |event, window, cx| {
                if !event.modifiers.shift {
                    return;
                }

                let delta = event.delta.pixel_delta(window.line_height());
                let horizontal_delta = if delta.x != px(0.) { delta.x } else { delta.y };
                let max_offset = tab_scroll.max_offset().x;
                if horizontal_delta == px(0.) || max_offset == px(0.) {
                    return;
                }

                let mut offset = tab_scroll.offset();
                offset.x = (offset.x + horizontal_delta).clamp(-max_offset, px(0.));
                tab_scroll.set_offset(offset);
                cx.notify(tab_entity_id);
                cx.stop_propagation();
            })
            .children(self.tabs.iter().enumerate().map(|(index, tab)| {
                let active = index == self.active;
                let drag = TabDrag {
                    index,
                    title: tab.title.clone(),
                };
                let drop_app = app.clone();
                let close_app = app.clone();
                let context_app = app.clone();
                h_flex()
                    .id(("tab", index))
                    .relative()
                    .flex_none()
                    .h_full()
                    .px_3()
                    .gap_2()
                    .items_center()
                    .border_r_1()
                    .border_color(palette.border)
                    .bg(if active {
                        palette.tab_active
                    } else {
                        palette.tab
                    })
                    .text_color(if active {
                        palette.tab_active_foreground
                    } else {
                        palette.tab_foreground
                    })
                    .when(active, |tab| {
                        tab.child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .bottom_0()
                                .h(px(2.))
                                .bg(palette.tab_active_indicator),
                        )
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.set_active(index, cx)))
                    .on_drag(drag, move |drag, _, _, cx| cx.new(|_| drag.clone()))
                    .on_drop(cx.listener(move |this, drag: &TabDrag, _, cx| {
                        this.reorder_tab(drag.index, index, cx);
                    }))
                    .child(tab.title.clone())
                    .child(
                        div()
                            .id(("close", index))
                            .px_1()
                            .child("x")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.close_tab(index, cx)
                            })),
                    )
                    .context_menu(move |menu, window, _| {
                        let close_app = close_app.clone();
                        let before_app = context_app.clone();
                        let after_app = context_app.clone();
                        let all_app = drop_app.clone();
                        menu.item(PopupMenuItem::new(text(Key::CloseTab, lang)).on_click(
                            window.listener_for(&close_app, move |this, _, _, cx| {
                                this.close_tab(index, cx);
                            }),
                        ))
                        .item(
                            PopupMenuItem::new(text(Key::CloseTabsBefore, lang)).on_click(
                                window.listener_for(&before_app, move |this, _, _, cx| {
                                    this.close_tabs_before(index, cx);
                                }),
                            ),
                        )
                        .item(
                            PopupMenuItem::new(text(Key::CloseTabsAfter, lang)).on_click(
                                window.listener_for(&after_app, move |this, _, _, cx| {
                                    this.close_tabs_after(index, cx);
                                }),
                            ),
                        )
                        .item(
                            PopupMenuItem::new(text(Key::CloseAllTabs, lang)).on_click(
                                window.listener_for(&all_app, move |this, _, _, cx| {
                                    this.close_all_tabs(cx);
                                }),
                            ),
                        )
                    })
            }));

        let scrollbar_width = Scrollbar::width();

        // Keep the scrollbar in its own strip below the tab labels. Using the
        // component's standard width preserves its hover and active expansion.
        v_flex()
            .id("tab-strip-frame")
            .w_full()
            .h(px(24.) + scrollbar_width)
            .flex_none()
            .relative()
            .bg(palette.tab_bar)
            .child(tabs)
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(scrollbar_width)
                    .child(
                        Scrollbar::horizontal(&self.tab_scroll)
                            .id("tab-scrollbar")
                            .mode(ScrollbarMode::Always)
                            .viewport_from_layout()
                            .styles(|styles| {
                                styles
                                    .track(|track| track.bg(palette.scroll_track))
                                    .track_hover(|track| track.bg(palette.scroll_track))
                                    .track_active(|track| track.bg(palette.scroll_track))
                            }),
                    ),
            )
            .into_any_element()
    }

    pub(crate) fn render_workspace(&self, app: &Entity<Self>, cx: &App) -> AnyElement {
        if let Some(view) = self.active_view() {
            return view.clone().into_any_element();
        }
        let palette = theme::palette(cx);
        let actions = [
            (Command::Open, IconName::FileText),
            (Command::ImportFilters, IconName::FolderOpen),
            (Command::Search, IconName::Search),
            (Command::ToggleFilters, IconName::PanelLeft),
            (Command::Settings, IconName::Settings),
        ];
        div()
            .id("workspace-shortcuts")
            .size_full()
            .bg(palette.background)
            .overflow_y_scroll()
            .child(
                div()
                    .w_full()
                    .min_h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        v_flex()
                            .w(px(340.))
                            .max_w_full()
                            .px_3()
                            .py_0p5()
                            .gap_0p5()
                            .children(actions.into_iter().map(|(command, icon)| {
                                let app = app.downgrade();
                                let label = text(command.label(), self.language);
                                let kbd = self
                                    .shortcut(command)
                                    .map(|binding| Kbd::new(binding.keystroke()));
                                Button::new(("workspace-shortcut", command as usize))
                                    .ghost()
                                    .small()
                                    .h(px(24.))
                                    .w_full()
                                    .px_2()
                                    .accessibility_label(label)
                                    .child(
                                        h_flex()
                                            .w_full()
                                            .gap_3()
                                            .items_center()
                                            .child(Icon::new(icon).small())
                                            .child(div().flex_1().text_left().child(label))
                                            .children(kbd),
                                    )
                                    .on_click(move |_, window, cx| {
                                        let _ = app.update(cx, |app, cx| {
                                            app.dispatch(
                                                MenuCommand::Shortcut(command),
                                                window,
                                                cx,
                                            );
                                        });
                                    })
                            })),
                    ),
            )
            .into_any_element()
    }

    pub fn render_regex_table(
        app: &Entity<Self>,
        panel: &mut RegexTablePanel,
        window: &mut Window,
        cx: &mut Context<RegexTablePanel>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let (pattern, input, range_input, table, table_key, language) = {
            let state = app.read(cx);
            let pattern = state.regex_table_pattern.read(cx).value().to_string();
            let table = panel.current_table(&pattern);
            let table_key = panel.table_key(&pattern);
            (
                pattern,
                state.regex_table_pattern.clone(),
                state.regex_table_range.clone(),
                table,
                table_key,
                state.language,
            )
        };
        let tabs = panel.page_tabs();
        let active_page = tabs
            .iter()
            .position(|(_, selected)| *selected)
            .unwrap_or_default();
        let tab_panel = cx.entity().downgrade();
        let tab_app = app.clone();
        let tab_bar = TabBar::new("regex-table-pages")
            .small()
            .selected_index(active_page)
            .children(tabs.iter().map(|(id, _)| {
                UiTab::new().label(format!("{} {id}", text(Key::RegexViewTable, language)))
            }))
            .on_click(move |index, window, cx| {
                let current = tab_app
                    .read(cx)
                    .regex_table_pattern
                    .read(cx)
                    .value()
                    .to_string();
                let next = tab_panel
                    .update(cx, |panel, cx| panel.select_page(*index, current, cx))
                    .ok()
                    .flatten();
                if let Some(next) = next {
                    tab_app.update(cx, |app, cx| {
                        app.regex_table_pattern
                            .update(cx, |input, cx| input.set_value(next, window, cx));
                        app.refresh_regex_table(cx);
                    });
                }
            });
        let toolbar = h_flex()
            .w_full()
            .items_center()
            .child(div().flex_1().min_w_0().child(tab_bar))
            .child(panel.chart_switch(language, cx));
        let content = v_flex()
            .size_full()
            .bg(palette.background)
            .text_color(palette.foreground)
            .text_size(theme::ui_text_size(12.))
            .p_2()
            .gap_2()
            .child(toolbar)
            .child(Input::new(&input).small())
            .child(Input::new(&range_input).small());
        if let Some(message) = panel.input_message() {
            let color = if message == Key::RegexRangeInvalid {
                cx.theme().danger
            } else {
                palette.muted.into()
            };
            return content
                .child(div().text_color(color).child(text(message, language)))
                .into_any_element();
        }
        if let Some(error) = table.error.clone() {
            return content
                .child(div().text_color(palette.search_foreground).child(error))
                .into_any_element();
        }
        if table.columns.is_empty() || table.matched == 0 {
            let message = if panel.is_running(&pattern) {
                Key::RegexTableParsing
            } else if pattern.trim().is_empty() {
                if panel.chart_open() {
                    Key::RegexChartNeedsRegex
                } else {
                    Key::RegexTablePrompt
                }
            } else {
                Key::RegexTableNoMatches
            };
            return content
                .child(
                    div()
                        .text_color(palette.muted)
                        .child(text(message, language)),
                )
                .into_any_element();
        }
        if panel.chart_open() {
            return if table.source_lines.is_empty() {
                content
                    .child(
                        div()
                            .text_color(palette.muted)
                            .child(text(Key::RegexChartNeedsRegex, language)),
                    )
                    .into_any_element()
            } else {
                content
                    .child(panel.render_chart(language, cx))
                    .into_any_element()
            };
        }
        panel.sync_virtual_table(table_key, &table, window, cx);
        content
            .child(div().flex_1().min_h_0().child(panel.data_table()))
            .into_any_element()
    }

    /// gpui-component keeps hidden split children in their original index so
    /// their state can be restored. Its resize handles, however, are indexed
    /// by the original child position. If a middle child is hidden, the next
    /// visible child then owns a handle for the hidden slot and the remaining
    /// visible panels can no longer be resized against each other. Rebuild the
    /// current Dock state with hidden children trailing each StackPanel and
    /// keep the matching size entries together.
    fn normalize_hidden_dock_panels(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.dock_area.read(cx).dump(cx);
        let Ok(mut value) = serde_json::to_value(&state) else {
            return;
        };
        let mut changed = false;
        if let Some(center) = value.get_mut("center") {
            changed |= normalize_hidden_stack_children(center);
        }
        for dock_key in ["left_dock", "right_dock", "bottom_dock"] {
            if let Some(panel) = value
                .get_mut(dock_key)
                .and_then(|dock| dock.get_mut("panel"))
            {
                changed |= normalize_hidden_stack_children(panel);
            }
        }
        if !changed {
            return;
        }
        let Ok(normalized) = serde_json::from_value::<DockAreaState>(value) else {
            return;
        };
        if self
            .dock_area
            .update(cx, |dock, cx| dock.load(normalized, window, cx))
            .is_ok()
        {
            // Leave `last_layout_state` untouched. The caller schedules a
            // debounced save after visibility changes; seeing this normalized
            // tree as a difference ensures the repaired ordering is persisted.
        }
    }

    pub fn render_filters(
        app: &Entity<Self>,
        columns: u16,
        collapsed_groups: HashSet<String>,
        drag_preview: Option<FilterDragPreview>,
        group_rename: Option<&FilterGroupRename>,
        window: &mut Window,
        cx: &mut Context<FilterPanel>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let (
            filters,
            selected,
            editor_open,
            editor_text,
            editor_capture_group,
            editor_number_ordinals,
            editor_highlight_numbers,
            editor_regex,
            editor_excluding,
            editor_case_sensitive,
            editor_error,
            editor_description,
            editor_group,
            filter_fore,
            filter_back,
            filter_scope,
            filter_bold,
            filter_font_size,
            filter_counts,
            filter_counts_pending,
            show_filter_match_position,
            filter_match_position,
            lang,
        ) = {
            let state = app.read(cx);
            let active_view = state.active_view();
            let filter_counts = active_view.and_then(|view| view.read(cx).filter_match_counts());
            (
                state.filters.clone(),
                state.selected_filter,
                state.filter_editor_open,
                state.filter_text.clone(),
                state.filter_capture_group.clone(),
                state.filter_number_ordinals.clone(),
                state.filter_highlight_numbers,
                state.filter_regex,
                state.filter_excluding,
                state.filter_case_sensitive,
                state.filter_editor_error.clone(),
                state.filter_description.clone(),
                state.filter_group.clone(),
                state.filter_fore.clone(),
                state.filter_back.clone(),
                state.filter_scope,
                state.filter_bold,
                state.filter_font_size,
                filter_counts.clone(),
                active_view.is_some() && filter_counts.is_none(),
                state.show_filter_match_position,
                active_view.and_then(|view| view.read(cx).filter_match_position()),
                state.language,
            )
        };

        let groups = filter_groups_in_display_order(&filters, app.read(cx).filter_group_order());
        let can_reorder_groups = groups.len() > 1;
        let cancel_app = app.clone();
        let reset_fore_app = app.clone();
        let reset_back_app = app.clone();
        let filter_panel = cx.entity().downgrade();
        let width_filter_panel = filter_panel.clone();
        let move_filter_panel = filter_panel.clone();
        let move_group_panel = filter_panel.clone();
        let drop_filter_panel = filter_panel.clone();
        let drop_group_panel = filter_panel.clone();
        let cancel_filter_panel = filter_panel.clone();
        let drop_filter_app = app.clone();
        let drop_group_app = app.clone();
        let move_filter_app = app.clone();

        v_flex()
            .size_full()
            .bg(palette.background)
            .text_color(palette.foreground)
            .text_size(theme::ui_text_size(12.))
            .when(editor_open, |column| {
                column.child(
                    v_flex()
                        .id("filter-editor")
                        .min_h_0()
                        .p_2()
                        .gap_2()
                        .border_b_1()
                        .border_color(palette.border)
                        .child(Input::new(&editor_text).small())
                        .child(
                            Checkbox::new("filter-editor-regex")
                                .xsmall()
                                .checked(editor_regex)
                                .label(text(Key::FilterRegex, lang))
                                .on_click(window.listener_for(app, |this, checked, _, cx| {
                                    this.filter_regex = *checked;
                                    this.filter_editor_error = None;
                                    cx.notify();
                                })),
                        )
                        .when(editor_regex, |form| {
                            let selector = if editor_highlight_numbers {
                                &editor_number_ordinals
                            } else {
                                &editor_capture_group
                            };
                            form.child(
                                v_flex()
                                    .gap_1()
                                    .child(text(Key::FilterHighlightRange, lang))
                                    .child(h_flex().gap_1().flex_wrap().children(
                                        [(false, Key::FilterHighlightCapture), (true, Key::FilterHighlightNumbers)]
                                            .into_iter()
                                            .map(|(numbers, label)| {
                                                Button::new(("filter-highlight-target", usize::from(numbers)))
                                                    .xsmall()
                                                    .outline()
                                                    .label(text(label, lang))
                                                    .selected(numbers == editor_highlight_numbers)
                                                    .on_click(window.listener_for(app, move |this, _, _, cx| {
                                                        this.filter_highlight_numbers = numbers;
                                                        this.filter_editor_error = None;
                                                        cx.notify();
                                                    }))
                                            }),
                                    ))
                                    .child(Input::new(selector).small()),
                            )
                        })
                        .when_some(editor_error, |form, error| {
                            form.child(div().text_color(palette.danger).child(error))
                        })
                        .child(Input::new(&editor_description).small())
                        .child(Input::new(&editor_group).small())
                        .when(groups.iter().any(|(name, _)| !name.is_empty()), |form| {
                            form.child(
                                v_flex().gap_1()
                                    .child(div().text_color(palette.muted).child(text(Key::FilterExistingGroups, lang)))
                                    .child(h_flex().flex_wrap().gap_1().children(
                                        groups.iter().filter(|(name, _)| !name.is_empty()).map(|(name, _)| {
                                            let name: SharedString = name.clone().into();
                                            Button::new(SharedString::from(format!("filter-group-suggestion:{name}")))
                                                .xsmall()
                                                .outline()
                                                .max_w_full()
                                                .label(name.clone())
                                                .on_click(window.listener_for(app, move |this, _, window, cx| {
                                                    this.filter_group.update(cx, |input, cx| {
                                                        input.set_value(name.clone(), window, cx);
                                                    });
                                                }))
                                        }),
                                    )),
                            )
                        })
                        .child(
                            h_flex()
                                .id("filter-editor-tools")
                                .min_w_0()
                                .overflow_x_scroll()
                                .gap_1()
                                .child(
                                    filter_editor_tool(
                                        "filter-scope",
                                        format!(
                                            "{}: {}",
                                            text(Key::FilterScope, lang),
                                            filter_scope_label(filter_scope, lang)
                                        ),
                                        filter_scope == FilterScope::AllFiles,
                                    )
                                        .icon(IconName::Globe)
                                        .on_click(window.listener_for(app, |this, _, _, cx| {
                                            this.filter_scope = match this.filter_scope {
                                                FilterScope::AllFiles => FilterScope::CurrentFile,
                                                FilterScope::CurrentFile => FilterScope::AllFiles,
                                            };
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    filter_editor_tool(
                                        "filter-editor-excluding",
                                        text(Key::FilterExcluding, lang),
                                        editor_excluding,
                                    )
                                    .icon(IconName::Minus)
                                    .on_click(window.listener_for(app, |this, _, _, cx| {
                                        this.filter_excluding = !this.filter_excluding;
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    filter_editor_tool(
                                        "filter-editor-case-sensitive",
                                        text(Key::FilterCaseSensitive, lang),
                                        editor_case_sensitive,
                                    )
                                    .icon(IconName::CaseSensitive)
                                    .on_click(window.listener_for(app, |this, _, _, cx| {
                                        this.filter_case_sensitive = !this.filter_case_sensitive;
                                        this.filter_editor_error = None;
                                        cx.notify();
                                    })),
                                )
                                .child(
                                    filter_editor_tool("filter-bold", text(Key::FilterBold, lang), filter_bold)
                                        .label("B")
                                        .on_click(window.listener_for(app, |this, _, _, cx| {
                                            this.filter_bold = !this.filter_bold;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    filter_editor_tool(
                                        "filter-font-size",
                                        text(Key::FilterFontSize, lang),
                                        filter_font_size.is_some(),
                                    )
                                    .label(filter_font_size.map_or_else(
                                        || "A".to_string(),
                                        |size| size.to_string(),
                                    ))
                                    .on_click(window.listener_for(app, |this, _, _, cx| {
                                        this.filter_font_size = next_filter_font_size(this.filter_font_size);
                                        cx.notify();
                                    })),
                                ),
                        )
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap_2()
                                .items_center()
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .items_center()
                                        .child(
                                            ColorPicker::new(&filter_fore)
                                                // The component's default featured colors are
                                                // repeated in its full palette and reuse the same
                                                // accessibility IDs in debug builds.
                                                .featured_colors(Vec::new())
                                                .small()
                                                .label(text(Key::ForegroundColor, lang))
                                                .accessibility_label(text(
                                                    Key::ForegroundColor,
                                                    lang,
                                                )),
                                        )
                                        .child(control_tooltip(
                                            "filter-reset-fore-tooltip",
                                            text(Key::ResetForegroundColor, lang),
                                            ButtonGroup::new("filter-reset-fore-group")
                                                .compact()
                                                .xsmall()
                                                .outline()
                                                .child(
                                                    Button::new("filter-reset-fore")
                                                        .icon(IconName::Undo2)
                                                        .accessibility_label(text(
                                                            Key::ResetForegroundColor,
                                                            lang,
                                                        ))
                                                        .on_click(window.listener_for(
                                                            &reset_fore_app,
                                                            |this, _, window, cx| {
                                                                this.filter_fore.update(
                                                                    cx,
                                                                    |picker, cx| {
                                                                        picker
                                                                            .clear_value(window, cx)
                                                                    },
                                                                );
                                                            },
                                                        )),
                                                ),
                                        )),
                                )
                                .child(
                                    h_flex()
                                        .gap_1()
                                        .items_center()
                                        .child(
                                            ColorPicker::new(&filter_back)
                                                .featured_colors(Vec::new())
                                                .small()
                                                .label(text(Key::BackgroundColor, lang))
                                                .accessibility_label(text(
                                                    Key::BackgroundColor,
                                                    lang,
                                                )),
                                        )
                                        .child(control_tooltip(
                                            "filter-reset-back-tooltip",
                                            text(Key::ResetBackgroundColor, lang),
                                            ButtonGroup::new("filter-reset-back-group")
                                                .compact()
                                                .xsmall()
                                                .outline()
                                                .child(
                                                    Button::new("filter-reset-back")
                                                        .icon(IconName::Undo2)
                                                        .accessibility_label(text(
                                                            Key::ResetBackgroundColor,
                                                            lang,
                                                        ))
                                                        .on_click(window.listener_for(
                                                            &reset_back_app,
                                                            |this, _, window, cx| {
                                                                this.filter_back.update(
                                                                    cx,
                                                                    |picker, cx| {
                                                                        picker
                                                                            .clear_value(window, cx)
                                                                    },
                                                                );
                                                            },
                                                        )),
                                                ),
                                        )),
                                ),
                        )
                        .child(
                            h_flex()
                                .justify_end()
                                .gap_2()
                                .child(control_tooltip(
                                    "filter-editor-cancel-tooltip",
                                    text(Key::Cancel, lang),
                                    ButtonGroup::new("filter-editor-cancel-group")
                                        .compact()
                                        .xsmall()
                                        .outline()
                                        .child(
                                            Button::new("filter-editor-cancel")
                                                .icon(IconName::Close)
                                                .accessibility_label(text(Key::Cancel, lang))
                                                .on_click(window.listener_for(
                                                    &cancel_app,
                                                    |this, _, _, cx| {
                                                        this.close_filter_editor();
                                                        cx.notify();
                                                    },
                                                )),
                                        ),
                                ))
                                .child(control_tooltip(
                                    "filter-editor-save-tooltip",
                                    text(Key::SaveFilter, lang),
                                    ButtonGroup::new("filter-editor-save-group")
                                        .compact()
                                        .xsmall()
                                        .outline()
                                        .child(
                                            Button::new("filter-editor-save")
                                                .success()
                                                .border_color(palette.confirm)
                                                .icon(Icon::new(IconName::Check).text_color(palette.confirm))
                                                .accessibility_label(text(Key::SaveFilter, lang))
                                                .on_click(window.listener_for(
                                                    app,
                                                    |this, _, window, cx| {
                                                        this.commit_filter(window, cx)
                                                    },
                                                )),
                                        ),
                                )),
                        )
                        .overflow_y_scrollbar(),
                )
            })
            .child(
                div()
                    .id("filter-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .on_prepaint(move |bounds, _, cx| {
                        width_filter_panel
                            .update(cx, |panel, cx| {
                                panel.observe_content_width(bounds.size.width, cx)
                            })
                            .ok();
                    })
                    .on_drag_move::<DraggedFilter>(move |event, _, cx| {
                        let from = event.drag(cx).index;
                        let position = event.event.position;
                        move_filter_panel.update(cx, |panel, cx| {
                            let preview = event.bounds.contains(&position).then(|| {
                                filter_drop_target(&move_filter_app.read(cx).filters, &panel.row_bounds,
                                    &panel.group_bounds, from, position)
                            }).flatten();
                            panel.set_drag_preview(preview, cx);
                        }).ok();
                    })
                    .on_drag_move::<DraggedFilterGroup>(move |event, _, cx| {
                        let from = event.drag(cx).name.clone();
                        let position = event.event.position;
                        move_group_panel.update(cx, |panel, cx| {
                            let preview = event.bounds.contains(&position)
                                .then(|| filter_group_drop_target(&panel.group_bounds, &from, position.y))
                                .flatten()
                                .map(|(target, after)| FilterDragPreview::Group { from, target: target.to_owned(), after });
                            panel.set_drag_preview(preview, cx);
                        }).ok();
                    })
                    .on_drop(move |dragged: &DraggedFilter, window, cx| {
                        let from = dragged.index;
                        let position = window.mouse_position();
                        let preview = drop_filter_panel.update(cx, |panel, cx| {
                            // Recheck the final pointer position against the unchanged layout.
                            let preview = filter_drop_target(&drop_filter_app.read(cx).filters,
                                &panel.row_bounds, &panel.group_bounds, from, position);
                            panel.set_drag_preview(None, cx);
                            preview
                        }).ok().flatten();
                        if let Some(FilterDragPreview::Filter { from, before, group }) = preview {
                            drop_filter_app.update(cx, |app, cx| app.reorder_filter(from, before, &group, cx));
                        }
                    })
                    .on_drop(move |dragged: &DraggedFilterGroup, window, cx| {
                        let y = window.mouse_position().y;
                        let target = drop_group_panel.update(cx, |panel, cx| {
                            let target = filter_group_drop_target(&panel.group_bounds, &dragged.name, y)
                                .map(|(target, after)| (target.to_owned(), after));
                            panel.set_drag_preview(None, cx);
                            target
                        }).ok().flatten();
                        if let Some((target, after)) = target {
                            drop_group_app.update(cx, |app, cx| app.reorder_filter_group(&dragged.name, &target, after, cx));
                        }
                    })
                    .on_mouse_up_out(MouseButton::Left, move |_, _, cx| {
                        cancel_filter_panel.update(cx, |panel, cx| panel.set_drag_preview(None, cx)).ok();
                    })
                    .children(groups.into_iter().map(
                        |(group_name, indices)| {
                            let collapsed = collapsed_groups.contains(&group_name);
                            let editor = group_rename.filter(|draft| draft.group == group_name);
                            let can_drag = can_reorder_groups && editor.is_none();
                            let label = if group_name.is_empty() {
                                text(Key::Ungrouped, lang).to_string()
                            } else {
                                group_name.clone()
                            };
                            let toggle_group = group_name.clone();
                            let bounds_group = group_name.clone();
                            let group_drag = DraggedFilterGroup {
                                name: group_name.clone(),
                                label: label.clone().into(),
                            };
                            let toggle_panel = filter_panel.clone();
                            let bounds_panel = filter_panel.clone();
                            let row_panel = filter_panel.clone();
                            let (dragged_row, insert_before) = match &drag_preview {
                                Some(FilterDragPreview::Filter { from, before, .. }) => (Some(*from), *before),
                                _ => (None, None),
                            };
                            let preview_group = matches!(&drag_preview, Some(FilterDragPreview::Group { from, .. }) if from == &group_name);
                            let insertion = match &drag_preview {
                                Some(FilterDragPreview::Group { target, after, .. }) if target == &group_name => Some(*after),
                                Some(FilterDragPreview::Filter { before: None, group, .. }) if group == &group_name => Some(true),
                                _ => None,
                            };
                            let header = h_flex()
                                .id(SharedString::from(format!("filter-group:{group_name}")))
                                .w_full()
                                .px_2()
                                .gap_1()
                                .items_center()
                                .border_b_1()
                                .border_color(palette.border)
                                .when(preview_group, |header| header.bg(palette.selection))
                                .when(can_drag, |header| {
                                    header.cursor_grab().child(control_tooltip("filter-group-grip", text(Key::DragFilterGroup, lang), filter_group_grip(palette.muted)))
                                })
                                .child(
                                    Icon::new(if collapsed {
                                        IconName::ChevronRight
                                    } else {
                                        IconName::ChevronDown
                                    })
                                    .xsmall(),
                                )
                                .when_some(editor, |header, editor| header.py_1().child(editor.render(lang, cx)))
                                .when(editor.is_none(), |header| {
                                    header
                                        .h(px(30.))
                                        .role(Role::Button)
                                        .aria_label(label.clone())
                                        .when(!can_drag, |header| header.cursor_pointer())
                                        .child(div().font_weight(FontWeight::SEMIBOLD).child(label))
                                        .on_click(move |_, _, cx| {
                                            toggle_panel
                                                .update(cx, |panel, cx| panel.toggle_group(toggle_group.clone(), cx))
                                                .ok();
                                        })
                                })
                                .child(
                                    div()
                                        .ml_auto()
                                        .text_size(theme::ui_text_size(10.))
                                        .text_color(palette.muted)
                                        .child(indices.len().to_string()),
                                )
                                .when(can_drag, |header| {
                                    header.on_drag(group_drag, move |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                                });
                            let header = if editor.is_some() {
                                header.on_mouse_down_out(cx.listener(|panel, _, _, cx| {
                                    panel.cancel_filter_group_rename(cx);
                                })).into_any_element()
                            } else if !group_name.is_empty() {
                                let rename_panel = filter_panel.clone();
                                header.context_menu(move |menu, _, _| {
                                    let rename_panel = rename_panel.clone();
                                    let group = group_name.clone();
                                    menu.item(PopupMenuItem::new(text(Key::RenameFilterGroup, lang)).on_click(move |_, window, cx| {
                                        let rename_panel = rename_panel.clone();
                                        let group = group.clone();
                                        // Focus the input once the context menu has dismissed.
                                        window.defer(cx, move |window, cx| {
                                            rename_panel.update(cx, |panel, cx| panel.begin_filter_group_rename(group, window, cx)).ok();
                                        });
                                    }))
                                }).into_any_element()
                            } else {
                                header.into_any_element()
                            };
                            v_flex()
                                .w_full()
                                .relative()
                                .on_prepaint(move |bounds, _, cx| {
                                    bounds_panel.update(cx, |panel, _| panel.group_bounds.push((bounds_group.clone(), bounds))).ok();
                                })
                                .child(header)
                                .when(!collapsed, |section| {
                                    section.child(
                                        div()
                                            .grid()
                                            .grid_cols(columns)
                                            .content_start()
                                            .items_start()
                                            .children(indices.into_iter().map(|index| {
                                                render_filter_row(
                                                    app,
                                                    &row_panel,
                                                    &filters[index],
                                                    index,
                                                    dragged_row == Some(index),
                                                    insert_before == Some(index),
                                                    selected,
                                                    filter_counts.as_deref().and_then(|counts| {
                                                        counts.get(index).copied()
                                                    }),
                                                    filter_counts_pending,
                                                    show_filter_match_position.then(|| {
                                                        filter_match_position.filter(|&(active_filter, _)| active_filter == index)
                                                            .map_or("–".to_string(), |(_, ordinal)| {
                                                                ordinal.map_or("…".to_string(), group)
                                                            })
                                                    }),
                                                    lang,
                                                    palette,
                                                    window,
                                                )
                                            })),
                                    )
                                })
                                .when_some(insertion, |section, after| {
                                    section.child(div().absolute().left_0().right_0().h(px(2.))
                                        .bg(palette.tab_active_indicator)
                                        .when(after, |line| line.bottom_0())
                                        .when(!after, |line| line.top_0()))
                                })
                        },
                    ))
                    .when(filters.is_empty(), |list| {
                        list.child(
                            div()
                                .p_3()
                                .text_color(palette.muted)
                                .child(text(Key::NoFilters, lang)),
                        )
                    }),
            )
            .into_any_element()
    }

    pub fn render_search_results(
        app: &Entity<Self>,
        vertical_scroll: &UniformListScrollHandle,
        collapsed_files: &HashSet<PathBuf>,
        selected_line: Option<(PathBuf, u64)>,
        remembered_content_width: f32,
        panel_handle: WeakEntity<SearchResultsPanel>,
        _window: &mut Window,
        cx: &mut Context<SearchResultsPanel>,
    ) -> AnyElement {
        let palette = theme::palette(cx);
        let (has_results, files, total_matches, tree_rows, scanning, lang) = {
            let state = app.read(cx);
            let has_search = !state.search_query.is_empty();
            let has_filter_results = state.has_multi_file_filter_results();
            let has_results = has_search || has_filter_results;
            let mut files = Vec::new();
            let mut total_matches = 0usize;
            let mut tree_rows = 0usize;
            let mut scanning = 0usize;
            for (tab_index, tab) in state.tabs.iter().enumerate() {
                let view = tab.view.read(cx);
                let result_scanning = if has_search {
                    view.search_scanning_progress().is_some()
                } else {
                    has_filter_results && view.scanning_progress().is_some()
                };
                if has_results && (result_scanning || view.indexing_progress().is_some()) {
                    scanning += 1;
                }
                let lines = if has_search {
                    view.search_matches()
                } else if has_filter_results {
                    view.multi_file_filter_matches()
                } else {
                    None
                };
                let Some(lines) = lines else {
                    continue;
                };
                if lines.is_empty() {
                    continue;
                }
                let expanded = !collapsed_files.contains(&tab.path);
                let start = tree_rows;
                tree_rows =
                    tree_rows.saturating_add(search_tree_file_row_count(lines.len(), expanded));
                total_matches = total_matches.saturating_add(lines.len());
                files.push(SearchResultFile {
                    tab_index,
                    path: tab.path.clone(),
                    full_path: tab.path.display().to_string(),
                    view: tab.view.clone(),
                    lines,
                    start,
                    expanded,
                });
            }
            (
                has_results,
                Arc::new(files),
                total_matches,
                tree_rows,
                scanning,
                state.language,
            )
        };

        let panel = v_flex()
            .size_full()
            .min_h_0()
            .bg(palette.background)
            .text_color(palette.foreground)
            .text_size(theme::ui_text_size(12.));

        if !has_results {
            return panel
                .child(
                    div()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .text_color(palette.muted)
                        .child(text(Key::SearchResultsPrompt, lang)),
                )
                .into_any_element();
        }
        if total_matches == 0 {
            let message = if scanning > 0 {
                text(Key::SearchInProgress, lang)
            } else {
                text(Key::NoSearchResults, lang)
            };
            return panel
                .child(
                    div()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .text_color(palette.muted)
                        .child(message),
                )
                .into_any_element();
        }

        let row_app = app.clone();
        let row_panel = panel_handle.clone();
        let path_width = files
            .iter()
            .map(|file| estimated_search_text_width(&file.full_path) + 150.0)
            .fold(0.0, f32::max);
        let content_width = remembered_content_width.max(path_width).max(720.0);
        let observed_content_width = content_width;
        let rows = uniform_list(
            "multi-file-search-results",
            tree_rows,
            move |range, _window, cx| {
                let mut elements = Vec::with_capacity(range.len());
                let mut widest = observed_content_width;
                for result_index in range {
                    let file_index = files
                        .partition_point(|file| file.start <= result_index)
                        .saturating_sub(1);
                    let file = &files[file_index];
                    if result_index == file.start {
                        let target_panel = row_panel.clone();
                        let path = file.path.clone();
                        let expanded = file.expanded;
                        let match_count = file.lines.len();
                        let count = search_file_match_count(match_count, lang);
                        elements.push(
                            h_flex()
                                .id(("search-result-file", result_index))
                                .h(px(24.))
                                .w(px(content_width))
                                .flex_none()
                                .px_2()
                                .gap_1()
                                .items_center()
                                .whitespace_nowrap()
                                .bg(palette.gutter)
                                .border_b_1()
                                .border_color(palette.border)
                                .hover(|row| row.bg(palette.control_hover))
                                .on_click(move |_, _, cx| {
                                    target_panel
                                        .update(cx, |panel, cx| {
                                            panel.toggle_file(path.clone(), result_index, cx)
                                        })
                                        .ok();
                                })
                                .child(
                                    Icon::new(if expanded {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    })
                                    .xsmall()
                                    .text_color(palette.muted),
                                )
                                .child(
                                    Icon::new(IconName::FileText)
                                        .xsmall()
                                        .text_color(palette.muted),
                                )
                                .child(file.full_path.clone())
                                .child(div().text_color(palette.muted).child(count)),
                        );
                        continue;
                    }

                    let line_index = result_index - file.start - 1;
                    let Some(&file_line) = file.lines.get(line_index) else {
                        continue;
                    };
                    let line_text = file
                        .view
                        .read(cx)
                        .doc()
                        .line_text(file_line)
                        .unwrap_or_default();
                    widest = widest.max(estimated_search_text_width(&line_text) + 142.0);
                    let target_app = row_app.clone();
                    let target_panel = row_panel.clone();
                    let tab_index = file.tab_index;
                    let path = file.path.clone();
                    let is_selected = selected_line
                        .as_ref()
                        .is_some_and(|selected| selected == &(path.clone(), file_line));
                    elements.push(
                        h_flex()
                            .id(("search-result", result_index))
                            .h(px(24.))
                            .w(px(content_width))
                            .flex_none()
                            .items_center()
                            .border_b_1()
                            .border_color(palette.border)
                            .when(is_selected, |row| row.bg(palette.selection))
                            .when(!is_selected, |row| {
                                row.hover(|row| row.bg(palette.control_hover))
                            })
                            .on_click(move |_, window, cx| {
                                target_panel
                                    .update(cx, |panel, cx| {
                                        panel.select_line(path.clone(), file_line, window, cx)
                                    })
                                    .ok();
                                target_app.update(cx, |app, cx| {
                                    app.goto_search_result(tab_index, file_line, cx)
                                });
                            })
                            .child(
                                div()
                                    .w(px(34.))
                                    .h_full()
                                    .flex_none()
                                    .border_r_1()
                                    .border_color(palette.border),
                            )
                            .child(
                                div()
                                    .w(px(98.))
                                    .flex_none()
                                    .px_2()
                                    .text_right()
                                    .text_color(palette.muted)
                                    .child(search_line_label(file_line + 1, lang)),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .px_2()
                                    .whitespace_nowrap()
                                    .child(line_text),
                            ),
                    );
                }
                if widest > observed_content_width {
                    row_panel
                        .update(cx, |panel, cx| panel.observe_content_width(widest, cx))
                        .ok();
                }
                elements
            },
        )
        .size_full()
        .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
        .track_scroll(vertical_scroll);

        let scrollbar_width = Scrollbar::width();

        panel
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .left_0()
                            .right(scrollbar_width)
                            .bottom(scrollbar_width)
                            .child(rows),
                    )
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .right_0()
                            .bottom(scrollbar_width)
                            .w(scrollbar_width)
                            .child(
                                Scrollbar::vertical(vertical_scroll)
                                    .id("search-results-vscrollbar")
                                    .mode(ScrollbarMode::Always)
                                    .viewport_from_layout(),
                            ),
                    )
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .right(scrollbar_width)
                            .bottom_0()
                            .h(scrollbar_width)
                            .child(
                                Scrollbar::horizontal(vertical_scroll)
                                    .id("search-results-hscrollbar")
                                    .mode(ScrollbarMode::Always)
                                    .viewport_from_layout(),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_status(&self, cx: &App) -> AnyElement {
        let palette = theme::palette(cx);
        let search_progress = self.search_results_progress(cx);
        let regex_pattern = self.regex_table_pattern.read(cx).value();
        let regex_progress = self.regex_table_panel.read(cx).progress(&regex_pattern);
        let mut bar = h_flex()
            .h_full()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .gap_4();
        if let Some(view) = self.active_view() {
            let view = view.read(cx);
            let doc = view.doc();
            let suffix = if doc.index_complete() { "" } else { "+" };
            bar = bar
                .child(format!(
                    "{}{} {}",
                    group(doc.total_file_lines()),
                    suffix,
                    text(Key::Lines, self.language)
                ))
                .child(format!(
                    "{} {}",
                    text(Key::Line, self.language),
                    group(doc.top_file_line().map(|line| line + 1).unwrap_or(0))
                ))
                .child(doc.encoding().label().to_string());
            if let Some(count) = doc.match_count() {
                bar = bar.child(format!(
                    "{} {}",
                    text(Key::Matches, self.language),
                    group(count as u64)
                ));
            }
            if let Some(progress) = view.indexing_progress() {
                bar = bar.child(format!(
                    "{} {:.0}%",
                    text(Key::Indexing, self.language),
                    progress * 100.
                ));
            }
            if let Some(progress) = view.scanning_progress() {
                bar = bar.child(format!(
                    "{} {:.0}%",
                    text(Key::Filtering, self.language),
                    progress * 100.
                ));
            }
            if view.from_cache() {
                bar = bar.child(text(Key::Cache, self.language));
            }
            if let Some(error) = view.error() {
                bar = bar.child(error.to_string());
            }
        } else {
            bar = bar.child(text(Key::Ready, self.language));
        }
        if let Some(status) = &self.status {
            bar = bar.child(status.clone());
        }
        if let Some(progress) = search_progress {
            let label = format!(
                "{} {:.0}%",
                text(Key::SearchInProgress, self.language),
                progress * 100.
            );
            bar = bar.child(
                h_flex().flex_none().gap_2().child(label.clone()).child(
                    Progress::new("status-search-results-progress")
                        .value(progress * 100.)
                        .accessibility_label(label)
                        .xsmall()
                        .w(px(96.)),
                ),
            );
        }
        if let Some(progress) = regex_progress {
            let label = format!(
                "{} {:.0}%",
                text(Key::RegexTable, self.language),
                progress * 100.
            );
            bar = bar.child(
                h_flex().flex_none().gap_2().child(label.clone()).child(
                    Progress::new("status-regex-table-progress")
                        .value(progress * 100.)
                        .accessibility_label(label)
                        .xsmall()
                        .w(px(96.)),
                ),
            );
        }
        let update = self.update.read(cx);
        h_flex()
            .h(px(22.))
            .w_full()
            .px_2()
            .gap_2()
            .bg(palette.status)
            .text_color(palette.foreground)
            .text_size(theme::ui_text_size(11.))
            .child(bar)
            .when_some(update.status.status_action(), |bar, action| {
                let details = update.details();
                let update_entity = self.update.clone();
                let colors = if action == Key::RestartUpdate {
                    palette.status_restart_update
                } else {
                    palette.status_update
                };
                bar.child(
                    h_flex()
                        .flex_none()
                        .gap_1()
                        .when_some(update.status.progress(), |actions, value| {
                            actions.child(
                                Progress::new("status-update-progress")
                                    .value(value)
                                    .accessibility_label(details.clone())
                                    .xsmall()
                                    .w(px(64.)),
                            )
                        })
                        .child(
                            Button::new("status-update-action")
                                .xsmall()
                                .custom(
                                    ButtonCustomVariant::new(cx)
                                        .foreground(colors.foreground)
                                        .hover(colors.hover)
                                        .active(colors.hover),
                                )
                                .rounded(px(6.))
                                .h(px(20.))
                                .px_2()
                                .bg(colors.background)
                                .text_color(colors.foreground)
                                .label(text(action, self.language))
                                .tooltip(details)
                                .disabled(
                                    update.status.is_busy()
                                        || matches!(update.status, UpdateStatus::Restarting),
                                )
                                .on_click(move |_, window, cx| {
                                    UpdateDialog::click(&update_entity, window, cx)
                                }),
                        ),
                )
            })
            .into_any_element()
    }
}

impl Render for LogdApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::palette(cx);
        let title = self.render_title_bar(window, cx);
        let tabs = self.render_tabs(cx);
        let status = self.render_status(cx);
        v_flex()
            .id("root")
            .key_context("Logd")
            .track_focus(&self.focus)
            .size_full()
            .bg(palette.background)
            // Run application commands before the log row's raw key handler
            // can discard a text selection, but after GPUI's editor bindings.
            .capture_key_down(cx.listener(Self::on_key))
            .child(title)
            .when(!self.tabs.is_empty(), |root| root.child(tabs))
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .child(self.dock_area.clone()),
            )
            .child(status)
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                for path in paths.paths() {
                    this.open_path(path, window, cx);
                }
            }))
    }
}

fn filter_editor_tool(id: &'static str, label: impl Into<SharedString>, selected: bool) -> Button {
    let label = label.into();
    Button::new(id)
        .xsmall()
        .outline()
        .flex_shrink_0()
        .selected(selected)
        .when(selected, |button| button.primary())
        .accessibility_label(label.clone())
        .tooltip(label)
}

fn control_tooltip(
    id: impl Into<ElementId>,
    tooltip: impl Into<SharedString>,
    child: impl IntoElement,
) -> Stateful<Div> {
    let tooltip = tooltip.into();
    div()
        .id(id)
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
        })
        .child(child)
}

#[derive(Clone)]
struct DraggedFilter {
    index: usize,
}

impl Render for DraggedFilter {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

#[derive(Clone)]
struct DraggedFilterGroup {
    name: String,
    label: SharedString,
}

impl Render for DraggedFilterGroup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = theme::palette(cx);
        h_flex()
            .items_center()
            .gap_2()
            .px_2()
            .h(px(30.))
            .max_w(px(240.))
            .rounded_md()
            .border_1()
            .border_color(palette.border)
            .bg(palette.background)
            .text_color(palette.foreground)
            .text_size(theme::ui_text_size(12.))
            .child(filter_group_grip(palette.muted))
            .child(
                div()
                    .min_w_0()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(self.label.clone()),
            )
    }
}

fn filter_group_grip(color: Hsla) -> impl IntoElement {
    h_flex().gap(px(2.)).children((0..2).map(move |_| {
        v_flex()
            .gap(px(2.))
            .children((0..3).map(move |_| div().size(px(2.)).rounded_full().bg(color)))
    }))
}

fn filter_group_drop_target<'a>(
    groups: &'a [(String, Bounds<Pixels>)],
    from: &str,
    y: Pixels,
) -> Option<(&'a str, bool)> {
    // The sections keep their committed positions during group drag. Moving them
    // under the pointer would switch hit boxes mid-gesture and make the order jitter.
    let (target, after) = groups
        .iter()
        .find(|(_, bounds)| y < bounds.bottom())
        .map(|(name, bounds)| (name.as_str(), y >= bounds.center().y))
        .or_else(|| groups.last().map(|(name, _)| (name.as_str(), true)))?;
    (target != from).then_some((target, after))
}

fn filter_regex_error(rule: &FilterSpec, lang: Language) -> Option<String> {
    match rule.validate_regex_highlight() {
        Ok(true) => None,
        Ok(false) if matches!(rule.regex_highlight, RegexHighlight::MatchNumbers(_)) => {
            Some(text(Key::FilterNumberOrdinalsInvalid, lang).to_string())
        }
        Ok(false) => {
            let count = rule.regex_capture_count().unwrap_or(0) as u64;
            Some(format!(
                "{} ({})",
                text(Key::FilterCaptureGroupMissing, lang),
                crate::i18n::text_args(Key::FilterCaptureGroupCount, lang, [("count", count)])
            ))
        }
        Err(error) => Some(format!("{}: {error}", text(Key::FilterRegexInvalid, lang))),
    }
}

fn filter_groups(filters: &[FilterSpec]) -> Vec<(String, Vec<usize>)> {
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (index, filter) in filters.iter().enumerate() {
        let group = filter.group.trim();
        if let Some((_, indices)) = groups.iter_mut().find(|(name, _)| name == group) {
            indices.push(index);
        } else {
            groups.push((group.to_string(), vec![index]));
        }
    }
    groups
}

fn rename_filter_group_members(
    filters: &mut [FilterSpec],
    old: &str,
    name: &str,
) -> Result<bool, Key> {
    let name = name.trim();
    if old.is_empty() || name == old || !filters.iter().any(|filter| filter.group.trim() == old) {
        return Ok(false);
    }
    if name.is_empty() {
        return Err(Key::FilterGroupNameEmpty);
    }
    if filters.iter().any(|filter| filter.group.trim() == name) {
        return Err(Key::FilterGroupNameExists);
    }
    for filter in filters
        .iter_mut()
        .filter(|filter| filter.group.trim() == old)
    {
        filter.group = name.to_string();
    }
    Ok(true)
}

fn rename_filter_group_in_order(order: &mut Vec<String>, old: &str, name: &str) {
    // The destination may be an old, absent group with a cached position.
    order.retain(|group| group != name);
    if let Some(group) = order.iter_mut().find(|group| group.as_str() == old) {
        *group = name.to_string();
    }
}

fn filter_groups_in_display_order(
    filters: &[FilterSpec],
    display_order: &[String],
) -> Vec<(String, Vec<usize>)> {
    // The drag marker overlays this layout. Moving rows on hover would feed the
    // new row bounds back into hit testing and make a stationary cursor flicker.
    let mut groups = filter_groups(filters);
    let rank: std::collections::HashMap<_, _> = display_order
        .iter()
        .enumerate()
        .map(|(index, name)| (name.as_str(), index))
        .collect();
    groups.sort_by_key(|(name, _)| rank.get(name.as_str()).copied().unwrap_or(usize::MAX));
    groups
}

fn filter_drop_target(
    filters: &[FilterSpec],
    rows: &[(usize, Bounds<Pixels>)],
    groups: &[(String, Bounds<Pixels>)],
    from: usize,
    position: Point<Pixels>,
) -> Option<FilterDragPreview> {
    filters.get(from)?;
    if let Some(&(target, bounds)) = rows.iter().find(|(_, bounds)| bounds.contains(&position)) {
        if target == from {
            return None;
        }
        let before = if position.y < bounds.center().y {
            Some(target)
        } else {
            next_filter_in_group(filters, target, from)
        };
        return Some(FilterDragPreview::Filter {
            from,
            before,
            group: filters.get(target)?.group.trim().to_owned(),
        });
    }
    // A group header, a collapsed group, or the blank area below the list
    // targets the end of that group. The caller clamps to the list viewport.
    let (group, _) = groups
        .iter()
        .find(|(_, bounds)| bounds.contains(&position))
        .or_else(|| {
            groups
                .last()
                .filter(|(_, bounds)| position.y >= bounds.bottom())
        })?;
    Some(FilterDragPreview::Filter {
        from,
        before: None,
        group: group.clone(),
    })
}

fn reordered_filter_indices(
    filters: &[FilterSpec],
    from: usize,
    before: Option<usize>,
    group: &str,
) -> Option<Vec<usize>> {
    filters.get(from)?;
    let group = group.trim();
    if let Some(target) = before {
        if filters.get(target)?.group.trim() != group {
            return None;
        }
        if target == from {
            return None;
        }
    }
    let mut groups = filter_groups(filters);
    let source = groups
        .iter()
        .position(|(_, indices)| indices.contains(&from))?;
    groups[source].1.retain(|index| *index != from);
    if groups[source].1.is_empty() {
        groups.remove(source);
    }
    let destination = match groups.iter().position(|(name, _)| name == group) {
        Some(index) => index,
        None => {
            groups.push((group.to_string(), Vec::new()));
            groups.len() - 1
        }
    };
    let insert = match before {
        Some(target) => groups[destination]
            .1
            .iter()
            .position(|index| *index == target)?,
        None => groups[destination].1.len(),
    };
    groups[destination].1.insert(insert, from);
    Some(
        groups
            .into_iter()
            .flat_map(|(_, indices)| indices)
            .collect(),
    )
}

fn next_filter_in_group(filters: &[FilterSpec], target: usize, from: usize) -> Option<usize> {
    let group = filters.get(target)?.group.trim();
    filters
        .iter()
        .enumerate()
        .skip(target + 1)
        .find(|(index, filter)| *index != from && filter.group.trim() == group)
        .map(|(index, _)| index)
}

fn reordered_group_names(
    groups: &[(String, Vec<usize>)],
    from: &str,
    target: &str,
    after: bool,
) -> Option<Vec<String>> {
    if from == target {
        return None;
    }
    let mut names: Vec<_> = groups.iter().map(|(name, _)| name.clone()).collect();
    let from_index = names.iter().position(|name| name == from)?;
    let moved = names.remove(from_index);
    let insert = names.iter().position(|name| name == target)? + usize::from(after);
    if insert == from_index {
        return None;
    }
    names.insert(insert, moved);
    Some(names)
}

fn render_filter_row(
    app: &Entity<LogdApp>,
    panel: &WeakEntity<FilterPanel>,
    filter: &FilterSpec,
    index: usize,
    dragged: bool,
    insert_before: bool,
    selected: Option<usize>,
    match_count: Option<u64>,
    match_count_pending: bool,
    match_position: Option<String>,
    lang: Language,
    palette: theme::Palette,
    window: &mut Window,
) -> AnyElement {
    let row_app = app.clone();
    let double_app = app.clone();
    let enable_app = app.clone();
    let mode_app = app.clone();
    let scope_app = app.clone();
    let previous_app = app.clone();
    let next_app = app.clone();
    let count_app = app.clone();
    let context_app = app.clone();
    let bounds_panel = panel.clone();
    let can_navigate = filter.is_active() && match_count.is_none_or(|count| count > 0);
    let spans_only = filter.regex && !filter.regex_highlight.is_full_match();
    h_flex()
        .id(("filter-row", index))
        .relative()
        .w_full()
        .min_w_0()
        .max_w_full()
        .h(px(40.))
        .max_h(px(40.))
        .on_prepaint(move |bounds, _, cx| {
            bounds_panel
                .update(cx, |panel, _| panel.row_bounds.push((index, bounds)))
                .ok();
        })
        .px_2()
        .gap_2()
        .items_center()
        .when(selected == Some(index) || dragged, |row| {
            row.bg(palette.selection)
        })
        .when(insert_before, |row| {
            row.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top_0()
                    .h(px(2.))
                    .bg(palette.tab_active_indicator),
            )
        })
        .on_click(window.listener_for(&row_app, move |this, _, _, cx| {
            this.selected_filter = Some(index);
            cx.notify();
        }))
        .on_double_click(
            window.listener_for(&double_app, move |this, _, window, cx| {
                this.selected_filter = Some(index);
                this.begin_edit_filter(window, cx);
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            window.listener_for(&row_app, move |this, _, _, cx| {
                this.selected_filter = Some(index);
                cx.notify();
            }),
        )
        .on_drag(DraggedFilter { index }, move |dragged, _, _, cx| {
            cx.new(|_| dragged.clone())
        })
        .child(control_tooltip(
            ("filter-enabled-tooltip", index),
            text(Key::FilterEnabled, lang),
            Checkbox::new(("filter-enabled", index))
                .xsmall()
                .checked(filter.enabled)
                .accessibility_label(text(Key::FilterEnabled, lang))
                .on_click(
                    window.listener_for(&enable_app, move |this, checked, _, cx| {
                        this.filters[index].enabled = *checked;
                        this.filters_changed(cx);
                    }),
                ),
        ))
        .child(
            h_flex()
                .child(control_tooltip(
                    ("filter-mode-tooltip", index),
                    if spans_only {
                        format!(
                            "{}: {}",
                            text(
                                if matches!(filter.regex_highlight, RegexHighlight::MatchNumbers(_))
                                {
                                    Key::FilterHighlightNumbers
                                } else {
                                    Key::FilterHighlightCapture
                                },
                                lang,
                            ),
                            filter.regex_highlight.group()
                        )
                    } else {
                        text(Key::FilterHighlightLine, lang).to_owned()
                    },
                    ButtonGroup::new(("filter-mode-group", index))
                        .compact()
                        .xsmall()
                        .outline()
                        .child(
                            Button::new(("filter-mode", index))
                                .icon(IconName::GalleryVerticalEnd)
                                .disabled(spans_only)
                                .selected(!spans_only && filter.mode == HighlightMode::Line)
                                .when(
                                    !spans_only && filter.mode == HighlightMode::Line,
                                    |button| button.primary(),
                                )
                                .accessibility_label(text(Key::FilterHighlightLine, lang))
                                .on_click(window.listener_for(&mode_app, move |this, _, _, cx| {
                                    this.filters[index].mode = match this.filters[index].mode {
                                        HighlightMode::Field => HighlightMode::Line,
                                        HighlightMode::Line => HighlightMode::Field,
                                    };
                                    this.filters_changed(cx);
                                })),
                        ),
                ))
                .child(control_tooltip(
                    ("filter-scope-tooltip", index),
                    format!(
                        "{}: {}",
                        text(Key::FilterScope, lang),
                        filter_scope_label(filter.scope, lang)
                    ),
                    ButtonGroup::new(("filter-scope-group", index))
                        .compact()
                        .xsmall()
                        .outline()
                        .child(
                            Button::new(("filter-scope", index))
                                .icon(IconName::Globe)
                                .selected(filter.scope == FilterScope::AllFiles)
                                .when(filter.scope == FilterScope::AllFiles, |button| {
                                    button.primary()
                                })
                                .accessibility_label(format!(
                                    "{}: {}",
                                    text(Key::FilterScope, lang),
                                    filter_scope_label(filter.scope, lang)
                                ))
                                .on_click(window.listener_for(
                                    &scope_app,
                                    move |this, _, _, cx| {
                                        this.filters[index].scope = match this.filters[index].scope
                                        {
                                            FilterScope::AllFiles => FilterScope::CurrentFile,
                                            FilterScope::CurrentFile => FilterScope::AllFiles,
                                        };
                                        this.filters_changed(cx);
                                    },
                                )),
                        ),
                )),
        )
        .child(
            v_flex()
                .min_w_0()
                .flex_1()
                .child(
                    div()
                        .min_w_0()
                        .max_w_full()
                        .self_start()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .px_1()
                        .when_some(filter.fore, |preview, color| {
                            preview.text_color(theme::c(color))
                        })
                        .when_some(filter.back, |preview, color| preview.bg(theme::c(color)))
                        .when(filter.bold, |preview| preview.font_weight(FontWeight::BOLD))
                        .when(filter.italic, |preview| preview.italic())
                        .child(filter.text.clone()),
                )
                .when(!filter.description.is_empty(), |item| {
                    item.child(
                        div()
                            .max_w_full()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(theme::ui_text_size(10.))
                            .text_color(palette.muted)
                            .child(filter.description.clone()),
                    )
                }),
        )
        .child(
            control_tooltip(
                ("filter-previous-match-tooltip", index),
                text(Key::PreviousFilterMatch, lang),
                Button::new(("filter-previous-match", index))
                    .icon(IconName::ArrowUp)
                    .xsmall()
                    .ghost()
                    .disabled(!can_navigate)
                    .accessibility_label(text(Key::PreviousFilterMatch, lang))
                    .on_click(window.listener_for(&previous_app, move |this, _, _, cx| {
                        this.jump_filter_match(index, false, cx);
                    })),
            )
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation()),
        )
        .child(
            control_tooltip(
                ("filter-next-match-tooltip", index),
                text(Key::NextFilterMatch, lang),
                Button::new(("filter-next-match", index))
                    .icon(IconName::ArrowDown)
                    .xsmall()
                    .ghost()
                    .disabled(!can_navigate)
                    .accessibility_label(text(Key::NextFilterMatch, lang))
                    .on_click(window.listener_for(&next_app, move |this, _, _, cx| {
                        this.jump_filter_match(index, true, cx);
                    })),
            )
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(|_, _, cx| cx.stop_propagation()),
        )
        .child(
            div()
                .id(("filter-match-count-control", index))
                .flex_none()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    Button::new(("filter-match-count", index))
                        .ghost()
                        .xsmall()
                        .text_size(theme::ui_text_size(10.))
                        .text_color(palette.muted)
                        .label(match (match_count, match_position) {
                            (Some(count), Some(position)) => format!("{position}/{}", group(count)),
                            (Some(count), None) => group(count),
                            (None, _) if match_count_pending => "…".to_string(),
                            (None, _) => "–".to_string(),
                        })
                        .tooltip(text(Key::FilterMatchCount, lang))
                        .on_click(window.listener_for(&count_app, |this, _, _, cx| {
                            cx.stop_propagation();
                            this.toggle_filter_match_position(cx);
                        })),
                ),
        )
        .context_menu(move |menu, window, _| {
            let edit_app = context_app.clone();
            let copy_app = context_app.clone();
            let delete_app = context_app.clone();
            menu.item(PopupMenuItem::new(text(Key::EditFilter, lang)).on_click(
                window.listener_for(&edit_app, move |this, _, window, cx| {
                    this.selected_filter = Some(index);
                    this.begin_edit_filter(window, cx);
                }),
            ))
            .item(
                PopupMenuItem::new(text(Key::DuplicateFilter, lang)).on_click(window.listener_for(
                    &copy_app,
                    move |this, _, window, cx| {
                        this.begin_filter_copy(index, window, cx);
                    },
                )),
            )
            .item(
                PopupMenuItem::new(text(Key::DeleteFilter, lang)).on_click(window.listener_for(
                    &delete_app,
                    move |this, _, _, cx| {
                        this.selected_filter = Some(index);
                        this.delete_selected_filter(cx);
                    },
                )),
            )
        })
        .into_any_element()
}

fn set_picker_color(
    picker: &Entity<ColorPickerState>,
    color: Option<u32>,
    window: &mut Window,
    cx: &mut App,
) {
    picker.update(cx, |picker, cx| match color {
        Some(color) => picker.set_value(theme::c(color), window, cx),
        None => picker.clear_value(window, cx),
    });
}

fn hsla_to_rgb(color: Hsla) -> u32 {
    u32::from(color.to_rgb()) >> 8
}

fn estimated_search_text_width(value: &str) -> f32 {
    value
        .chars()
        .map(|ch| if ch.is_ascii() { 0.62 } else { 1.0 })
        .sum::<f32>()
        * 12.0
}

fn search_tree_file_row_count(matches: usize, expanded: bool) -> usize {
    1usize.saturating_add(if expanded { matches } else { 0 })
}

fn adjacent_search_match(
    files: &[(usize, Arc<Vec<u64>>)],
    current: Option<(usize, u64)>,
    active_tab: usize,
    forward: bool,
) -> Option<(usize, u64)> {
    if files.is_empty() {
        return None;
    }
    let anchor_tab = current.map_or(active_tab, |(tab_index, _)| tab_index);
    let start = if forward {
        files
            .iter()
            .position(|(tab_index, _)| *tab_index >= anchor_tab)
            .unwrap_or(0)
    } else {
        files
            .iter()
            .rposition(|(tab_index, _)| *tab_index <= anchor_tab)
            .unwrap_or(files.len() - 1)
    };

    for offset in 0..files.len() {
        let index = if forward {
            (start + offset) % files.len()
        } else {
            (start + files.len() - offset) % files.len()
        };
        let (tab_index, lines) = &files[index];
        if let Some((current_tab, current_line)) = current.filter(|_| offset == 0) {
            if *tab_index == current_tab {
                let line = if forward {
                    lines.get(lines.partition_point(|line| *line <= current_line))
                } else {
                    lines
                        .partition_point(|line| *line < current_line)
                        .checked_sub(1)
                        .and_then(|index| lines.get(index))
                };
                if let Some(line) = line {
                    return Some((*tab_index, *line));
                }
                continue;
            }
        }
        let line = if forward { lines.first() } else { lines.last() };
        if let Some(line) = line {
            return Some((*tab_index, *line));
        }
    }

    let (tab_index, lines) = &files[start];
    lines
        .first()
        .filter(|_| forward)
        .or_else(|| lines.last().filter(|_| !forward))
        .map(|line| (*tab_index, *line))
}

fn search_file_match_count(count: usize, lang: Language) -> String {
    match lang {
        Language::ZhCn => format!("（匹配 {} 次）", group(count as u64)),
        Language::EnUs => format!("({} matches)", group(count as u64)),
    }
}

fn search_line_label(line: u64, lang: Language) -> String {
    match lang {
        Language::ZhCn => format!("行 {}:", group(line)),
        Language::EnUs => format!("Ln {}:", group(line)),
    }
}

fn group(number: u64) -> String {
    let source = number.to_string();
    let mut output = String::with_capacity(source.len() + source.len() / 3);
    for (index, ch) in source.chars().enumerate() {
        if index > 0 && (source.len() - index) % 3 == 0 {
            output.push(',');
        }
        output.push(ch);
    }
    output
}

#[derive(Debug, PartialEq, Eq)]
struct SearchExpression {
    keywords: Vec<String>,
    query: String,
}

fn parse_search_expression(value: &str) -> SearchExpression {
    let groups = value
        .split('|')
        .map(|group| {
            group
                .split('&')
                .map(str::trim)
                .filter(|keyword| !keyword.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .filter(|group| !group.is_empty())
        .collect::<Vec<_>>();
    let mut keywords = Vec::new();
    let query = groups
        .iter()
        .map(|group| {
            let terms = group
                .iter()
                .map(|keyword| {
                    parse_time_shorthand(keyword).unwrap_or_else(|| {
                        if is_structured_search_term(keyword) {
                            keyword.clone()
                        } else {
                            keywords.push(keyword.clone());
                            quote_query_literal(keyword)
                        }
                    })
                })
                .collect::<Vec<_>>()
                .join(" and ");
            if group.len() > 1 {
                format!("({terms})")
            } else {
                terms
            }
        })
        .collect::<Vec<_>>()
        .join(" or ");
    SearchExpression { keywords, query }
}

fn is_structured_search_term(value: &str) -> bool {
    let lower = value.trim_start().to_ascii_lowercase();
    let has_field_prefix = [
        "level=",
        "level!=",
        "lvl=",
        "priority=",
        "pid=",
        "pid!=",
        "pid>",
        "pid<",
        "tid=",
        "tid!=",
        "tid>",
        "tid<",
        "tag:",
        "tag=",
        "tag!=",
        "tag~",
        "tag!~",
        "msg:",
        "msg=",
        "msg!=",
        "msg~",
        "msg!~",
        "message:",
        "text:",
        "is:",
    ]
    .iter()
    .any(|prefix| lower.starts_with(prefix));
    has_field_prefix && Query::parse(value, Default::default()).is_ok()
}

fn parse_time_shorthand(value: &str) -> Option<String> {
    let prefix = value.get(..2)?;
    if !prefix.eq_ignore_ascii_case("t:") {
        return None;
    }
    let parts = value.get(2..)?.split_whitespace().collect::<Vec<_>>();
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }

    for start_len in [2, 1] {
        if start_len > parts.len() {
            continue;
        }
        let start = parts[..start_len].join(" ");
        if logd_core::query::parse_time_value(&start, None).is_none() {
            continue;
        }
        if start_len == parts.len() {
            return Some(format!("time>={}", quote_query_literal(&start)));
        }

        let end_parts = &parts[start_len..];
        if end_parts.len() > 2 {
            continue;
        }
        let end = end_parts.join(" ");
        if logd_core::query::parse_time_value(&end, None).is_some() {
            return Some(format!(
                "(time>={} and time<={})",
                quote_query_literal(&start),
                quote_query_literal(&end)
            ));
        }
    }
    None
}

fn quote_query_literal(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn normalize_hidden_stack_children(value: &mut serde_json::Value) -> bool {
    let mut changed = false;
    if let Some(children) = value.get_mut("children").and_then(|v| v.as_array_mut()) {
        for child in children.iter_mut() {
            changed |= normalize_hidden_stack_children(child);
        }
    }

    let is_stack = value
        .get("info")
        .and_then(|info| info.get("stack"))
        .is_some();
    if !is_stack {
        return changed;
    }

    let Some(children_snapshot) = value.get("children").and_then(|v| v.as_array()).cloned() else {
        return changed;
    };
    let Some(sizes_snapshot) = value
        .get("info")
        .and_then(|info| info.get("stack"))
        .and_then(|stack| stack.get("sizes"))
        .and_then(|sizes| sizes.as_array())
        .cloned()
    else {
        return changed;
    };
    if children_snapshot.len() <= 1 || sizes_snapshot.len() != children_snapshot.len() {
        return changed;
    }

    let mut visible = Vec::with_capacity(children_snapshot.len());
    let mut hidden = Vec::with_capacity(children_snapshot.len());
    for (index, child) in children_snapshot.into_iter().enumerate() {
        let size = sizes_snapshot
            .get(index)
            .cloned()
            .unwrap_or_else(|| serde_json::json!(0));
        if panel_state_visible(&child) {
            visible.push((child, size));
        } else {
            hidden.push((child, size));
        }
    }
    if hidden.is_empty() || visible.is_empty() {
        return changed;
    }

    let mut ordered = visible;
    ordered.extend(hidden);
    let children = ordered.iter().map(|(child, _)| child.clone()).collect();
    let sizes = ordered.into_iter().map(|(_, size)| size).collect();
    if let Some(target) = value.get_mut("children").and_then(|v| v.as_array_mut()) {
        *target = children;
    }
    if let Some(target) = value
        .get_mut("info")
        .and_then(|info| info.get_mut("stack"))
        .and_then(|stack| stack.get_mut("sizes"))
        .and_then(|sizes| sizes.as_array_mut())
    {
        *target = sizes;
    }
    true
}

fn panel_state_visible(value: &serde_json::Value) -> bool {
    if let Some(panel) = value.get("info").and_then(|info| info.get("panel")) {
        return panel
            .get("visible")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);
    }
    value
        .get("children")
        .and_then(|children| children.as_array())
        .is_some_and(|children| children.iter().any(panel_state_visible))
}

fn filter_scope_label(scope: FilterScope, lang: Language) -> &'static str {
    text(
        match scope {
            FilterScope::CurrentFile => Key::FilterCurrentFile,
            FilterScope::AllFiles => Key::FilterAllFiles,
        },
        lang,
    )
}

fn next_filter_font_size(size: Option<u16>) -> Option<u16> {
    match size {
        None => Some(12),
        Some(12) => Some(14),
        Some(14) => Some(16),
        Some(16) => Some(18),
        Some(18) => None,
        Some(_) => Some(12),
    }
}

pub fn run(initial: Vec<PathBuf>) {
    let app = gpui_kit::application().with_assets(gpui_kit::assets::Assets);
    app.run(move |cx| {
        cx.set_app_identity("com.github.965962591.logd", "logd");
        gpui_kit::init(cx);
        crate::theme::register_builtin_themes(cx);
        let theme_preference = crate::settings::load_theme_preference(cx);
        let interface_text_scale = crate::settings::load_interface_text_scale();
        theme::apply_named_theme(
            theme_preference.active_name(cx.window_appearance()),
            interface_text_scale,
            cx,
        );
        let initial = initial.clone();
        let options = crate::platform::window_options(cx);
        gpui_kit::open_window(options, cx, move |window, cx| {
            let view = cx.new(|cx| {
                LogdApp::new(initial, theme_preference, interface_text_scale, window, cx)
            });
            // Keep the release executable's first client area identical to dev builds.
            // Some Windows packaging/runtime combinations adjust the requested bounds
            // while creating the native window; resize after the platform window exists.
            window.resize(crate::platform::initial_window_size());
            view
        })
        .detach_and_log_err(cx);
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use logd_core::{FilterSpec, LogdFile, RegexHighlight, TatFile};

    use crate::i18n::{text, Key, Language};
    use crate::ui::dock::FilterDragPreview;

    use super::{
        adjacent_search_match, filter_drop_target, filter_group_drop_target, filter_groups,
        filter_groups_in_display_order, filter_regex_error, group, next_filter_in_group,
        parse_search_expression, rename_filter_group_in_order, rename_filter_group_members,
        reordered_filter_indices, reordered_group_names, search_tree_file_row_count,
        SearchExpression,
    };

    #[test]
    fn number_ordinals_show_a_mode_specific_editor_error() {
        let mut rule = FilterSpec {
            regex: true,
            text: r"x=\d+/\d+/\d+".into(),
            regex_highlight: RegexHighlight::from_numbers("1 3"),
            ..Default::default()
        };
        for lang in [Language::ZhCn, Language::EnUs] {
            assert!(filter_regex_error(&rule, lang).is_none());
            rule.regex_highlight = RegexHighlight::from_numbers("0,3");
            assert_eq!(
                filter_regex_error(&rule, lang).as_deref(),
                Some(text(Key::FilterNumberOrdinalsInvalid, lang))
            );
            rule.regex_highlight = RegexHighlight::from_numbers("1,3");
        }
    }

    #[test]
    fn filter_group_rename_changes_only_the_group_of_every_member() {
        let mut filters = vec![
            FilterSpec {
                text: "first".into(),
                group: "Camera".into(),
                ..Default::default()
            },
            FilterSpec {
                text: "second".into(),
                group: "Audio".into(),
                ..Default::default()
            },
            FilterSpec {
                text: "third".into(),
                group: " Camera ".into(),
                ..Default::default()
            },
            FilterSpec::default(),
        ];
        let mut expected = filters.clone();
        expected[0].group = "主摄".into();
        expected[2].group = "主摄".into();
        assert!(matches!(
            rename_filter_group_members(&mut filters, "Camera", " 主摄 "),
            Ok(true)
        ));
        assert_eq!(filters, expected);
    }

    #[test]
    fn filter_group_rename_rejection_and_no_op_leave_members_unchanged() {
        let source = vec![
            FilterSpec {
                group: "Camera".into(),
                ..Default::default()
            },
            FilterSpec {
                group: " Audio ".into(),
                ..Default::default()
            },
            FilterSpec::default(),
        ];
        let mut filters = source.clone();
        for (old, name, expected) in [
            ("Camera", "  ", Err(Key::FilterGroupNameEmpty)),
            ("Camera", " Audio ", Err(Key::FilterGroupNameExists)),
            ("Camera", " Camera ", Ok(false)),
            ("", "Unnamed", Ok(false)),
            ("Missing", "New", Ok(false)),
        ] {
            assert!(
                rename_filter_group_members(&mut filters, old, name) == expected,
                "{old:?} → {name:?}"
            );
            assert_eq!(filters, source);
        }
    }

    #[test]
    fn filter_group_rename_round_trips_through_both_filter_formats() {
        let mut logd = LogdFile {
            filters: vec![FilterSpec {
                text: "preview".into(),
                group: "Camera".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert!(matches!(
            rename_filter_group_members(&mut logd.filters, "Camera", "主摄 & RAW"),
            Ok(true)
        ));
        let tat = TatFile::from(logd.clone());
        assert_eq!(
            LogdFile::parse(logd.to_json().as_bytes()).unwrap().filters,
            logd.filters
        );
        assert_eq!(
            TatFile::parse(tat.to_xml().as_bytes()).unwrap().filters[0].group,
            "主摄 & RAW"
        );
    }

    #[test]
    fn filter_group_rename_keeps_the_display_slot_despite_a_stale_destination() {
        let mut filters = vec![
            FilterSpec {
                group: "Camera".into(),
                ..Default::default()
            },
            FilterSpec {
                group: "Audio".into(),
                ..Default::default()
            },
            FilterSpec {
                group: "Network".into(),
                ..Default::default()
            },
        ];
        let mut order = vec!["Front".into(), "Network".into(), "Camera".into()];
        assert!(matches!(
            rename_filter_group_members(&mut filters, "Camera", "Front"),
            Ok(true)
        ));
        rename_filter_group_in_order(&mut order, "Camera", "Front");
        assert_eq!(order, ["Network", "Front"]);
        assert!(matches!(
            rename_filter_group_members(&mut filters, "Audio", "Video"),
            Ok(true)
        ));
        rename_filter_group_in_order(&mut order, "Audio", "Video");
        let groups = filter_groups_in_display_order(&filters, &order);
        assert_eq!(
            groups,
            vec![
                ("Network".into(), vec![2]),
                ("Front".into(), vec![0]),
                ("Video".into(), vec![1])
            ]
        );
    }

    #[test]
    fn filter_groups_follow_first_occurrence_and_keep_filter_order() {
        let filters = vec![
            FilterSpec {
                group: "Camera".into(),
                ..Default::default()
            },
            FilterSpec::default(),
            FilterSpec {
                group: "Camera".into(),
                ..Default::default()
            },
            FilterSpec {
                group: "Audio".into(),
                ..Default::default()
            },
        ];

        assert_eq!(
            filter_groups(&filters),
            vec![
                ("Camera".into(), vec![0, 2]),
                (String::new(), vec![1]),
                ("Audio".into(), vec![3]),
            ]
        );
    }

    #[test]
    fn group_reorder_moves_only_display_order_and_keeps_each_group_intact() {
        let filters = ["Camera", "Audio", "Camera", "Network", "Audio"].map(|group| FilterSpec {
            group: group.into(),
            ..Default::default()
        });
        let groups = filter_groups(&filters);
        let order = reordered_group_names(&groups, "Camera", "Network", true).unwrap();
        assert_eq!(order, ["Audio", "Network", "Camera"]);
        assert_eq!(
            filter_groups_in_display_order(&filters, &order),
            vec![
                ("Audio".into(), vec![1, 4]),
                ("Network".into(), vec![3]),
                ("Camera".into(), vec![0, 2])
            ]
        );
        assert_eq!(
            reordered_group_names(&groups, "Camera", "Network", false).unwrap(),
            ["Audio", "Camera", "Network"]
        );
        assert_eq!(reordered_group_names(&groups, "Audio", "Audio", true), None);
        assert_eq!(
            reordered_group_names(&groups, "Audio", "Camera", true),
            None
        );
        assert_eq!(
            reordered_group_names(&groups, "Camera", "Missing", true),
            None
        );
    }

    #[test]
    fn filter_reorder_handles_group_edges_and_interleaved_groups() {
        let filters = ["Camera", "Camera", "Audio", "Camera"].map(|group| FilterSpec {
            group: group.into(),
            ..Default::default()
        });
        assert_eq!(
            reordered_filter_indices(&filters, 0, Some(3), "Camera"),
            Some(vec![1, 0, 3, 2])
        );
        assert_eq!(
            reordered_filter_indices(&filters, 3, Some(0), "Camera"),
            Some(vec![3, 0, 1, 2])
        );
        assert_eq!(
            reordered_filter_indices(&filters, 1, None, "Camera"),
            Some(vec![0, 3, 1, 2])
        );
        assert_eq!(
            reordered_filter_indices(&filters, 2, None, "Audio"),
            Some(vec![0, 1, 3, 2])
        );
        assert_eq!(
            reordered_filter_indices(&filters, 2, None, "Camera"),
            Some(vec![0, 1, 3, 2])
        );
        assert_eq!(next_filter_in_group(&filters, 1, 0), Some(3));
        assert_eq!(next_filter_in_group(&filters, 3, 0), None);
        assert_eq!(
            reordered_filter_indices(&filters, 0, next_filter_in_group(&filters, 3, 0), "Camera"),
            Some(vec![1, 3, 0, 2])
        );
        assert_eq!(
            reordered_filter_indices(&filters, 0, Some(0), "Camera"),
            None
        );
    }

    #[test]
    fn row_drag_keeps_hit_targets_in_place_until_drop() {
        use gpui::{point, px, size, Bounds};
        let bounds = |top, height| Bounds::new(point(px(0.), px(top)), size(px(200.), px(height)));
        let filters = ["Camera", "Camera", "Audio", "Audio"].map(|group| FilterSpec {
            group: group.into(),
            ..Default::default()
        });
        let groups = [
            ("Camera".into(), bounds(0., 110.)),
            ("Audio".into(), bounds(110., 110.)),
        ];
        let rows = [
            (0, bounds(30., 40.)),
            (1, bounds(70., 40.)),
            (2, bounds(140., 40.)),
            (3, bounds(180., 40.)),
        ];
        let order = ["Camera".into(), "Audio".into()];
        let target = |y| filter_drop_target(&filters, &rows, &groups, 0, point(px(20.), px(y)));
        for _ in 0..3 {
            assert_eq!(
                target(145.),
                Some(FilterDragPreview::Filter {
                    from: 0,
                    before: Some(2),
                    group: "Audio".into()
                })
            );
            assert_eq!(
                filter_groups_in_display_order(&filters, &order),
                vec![("Camera".into(), vec![0, 1]), ("Audio".into(), vec![2, 3])]
            );
        }
        assert_eq!(
            target(175.),
            Some(FilterDragPreview::Filter {
                from: 0,
                before: Some(3),
                group: "Audio".into()
            })
        );
        assert_eq!(target(45.), None);
    }

    #[test]
    fn row_drop_into_collapsed_group_or_at_list_end_appends_to_that_group() {
        use gpui::{point, px, size, Bounds};
        let bounds = |top, height| Bounds::new(point(px(0.), px(top)), size(px(200.), px(height)));
        let filters = ["Camera", "Audio"].map(|group| FilterSpec {
            group: group.into(),
            ..Default::default()
        });
        let groups = [
            ("Camera".into(), bounds(0., 70.)),
            ("Audio".into(), bounds(70., 30.)),
        ];
        let rows = [(0, bounds(30., 40.))];
        for y in [85., 120.] {
            assert_eq!(
                filter_drop_target(&filters, &rows, &groups, 0, point(px(20.), px(y))),
                Some(FilterDragPreview::Filter {
                    from: 0,
                    before: None,
                    group: "Audio".into()
                })
            );
        }
    }

    #[test]
    fn group_drop_uses_both_halves_supports_list_end_and_ignores_source() {
        use gpui::{point, px, size, Bounds};
        let bounds = |top, height| Bounds::new(point(px(0.), px(top)), size(px(220.), px(height)));
        let groups = [
            ("Camera".into(), bounds(10., 90.)),
            ("Audio".into(), bounds(100., 30.)),
            (String::new(), bounds(130., 30.)),
        ];
        assert_eq!(
            filter_group_drop_target(&groups, "Audio", px(30.)),
            Some(("Camera", false))
        );
        assert_eq!(
            filter_group_drop_target(&groups, "Audio", px(80.)),
            Some(("Camera", true))
        );
        assert_eq!(filter_group_drop_target(&groups, "Audio", px(101.)), None);
        assert_eq!(
            filter_group_drop_target(&groups, "Camera", px(180.)),
            Some(("", true))
        );
    }

    #[test]
    fn groups_thousands() {
        assert_eq!(group(0), "0");
        assert_eq!(group(999), "999");
        assert_eq!(group(1000), "1,000");
        assert_eq!(group(500_000_000), "500,000,000");
    }

    #[test]
    fn parses_and_or_search_expression() {
        assert_eq!(
            parse_search_expression("  first & second | third||  "),
            SearchExpression {
                keywords: vec!["first".into(), "second".into(), "third".into()],
                query: "(\"first\" and \"second\") or \"third\"".into(),
            }
        );
        assert_eq!(
            parse_search_expression(" | "),
            SearchExpression {
                keywords: Vec::new(),
                query: String::new(),
            }
        );
    }

    #[test]
    fn parses_time_range_search_expression() {
        assert_eq!(
            parse_search_expression("t:05-09 21:41:07:788638188 05-09 21:41:08:001129178"),
            SearchExpression {
                keywords: Vec::new(),
                query: concat!(
                    "(time>=\"05-09 21:41:07:788638188\" and ",
                    "time<=\"05-09 21:41:08:001129178\")"
                )
                .into(),
            }
        );
    }

    #[test]
    fn parses_dot_millisecond_time_range_search_expression() {
        assert_eq!(
            parse_search_expression("t:06-17 04:18:19.809 06-17 04:28:39.571"),
            SearchExpression {
                keywords: Vec::new(),
                query: concat!(
                    "(time>=\"06-17 04:18:19.809\" and ",
                    "time<=\"06-17 04:28:39.571\")"
                )
                .into(),
            }
        );
    }

    #[test]
    fn parses_open_ended_time_search_expression() {
        assert_eq!(
            parse_search_expression("t:05-09 21:41:08:001129178"),
            SearchExpression {
                keywords: Vec::new(),
                query: "time>=\"05-09 21:41:08:001129178\"".into(),
            }
        );
    }

    #[test]
    fn combines_time_and_text_search_terms() {
        assert_eq!(
            parse_search_expression("error & t:05-09 21:41:08:001129178"),
            SearchExpression {
                keywords: vec!["error".into()],
                query: "(\"error\" and time>=\"05-09 21:41:08:001129178\")".into(),
            }
        );
    }

    #[test]
    fn search_expression_quotes_literal_query_syntax() {
        assert_eq!(
            parse_search_expression(r#"say "hi" & C:\logs"#).query,
            r#"("say \"hi\"" and "C:\\logs")"#
        );
    }

    #[test]
    fn search_expression_preserves_field_completion_syntax() {
        assert_eq!(
            parse_search_expression("tag:AeAlgo & level=W"),
            SearchExpression {
                keywords: Vec::new(),
                query: "(tag:AeAlgo and level=W)".into(),
            }
        );
    }

    #[test]
    fn collapsed_search_file_keeps_only_its_header_row() {
        assert_eq!(search_tree_file_row_count(1_314, true), 1_315);
        assert_eq!(search_tree_file_row_count(1_314, false), 1);
    }

    #[test]
    fn search_navigation_starts_in_active_file_and_crosses_files() {
        let files = vec![
            (0, Arc::new(vec![2, 5])),
            (2, Arc::new(vec![3, 8])),
            (4, Arc::new(vec![1])),
        ];

        assert_eq!(adjacent_search_match(&files, None, 2, true), Some((2, 3)));
        assert_eq!(
            adjacent_search_match(&files, Some((2, 8)), 2, true),
            Some((4, 1))
        );
        assert_eq!(
            adjacent_search_match(&files, Some((2, 3)), 2, false),
            Some((0, 5))
        );
    }

    #[test]
    fn search_navigation_wraps_at_both_ends() {
        let files = vec![(0, Arc::new(vec![2, 5])), (2, Arc::new(vec![3]))];

        assert_eq!(
            adjacent_search_match(&files, Some((2, 3)), 2, true),
            Some((0, 2))
        );
        assert_eq!(
            adjacent_search_match(&files, Some((0, 2)), 0, false),
            Some((2, 3))
        );
        assert_eq!(
            adjacent_search_match(&[(1, Arc::new(vec![7]))], Some((1, 7)), 1, true),
            Some((1, 7))
        );
    }
}
