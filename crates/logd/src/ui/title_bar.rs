//! VS Code-style client title bar.

use std::rc::Rc;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::PopupMenu;
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{
    h_flex, Disableable as _, Icon, IconName, InteractiveElementExt as _, Sizable as _,
};

use crate::i18n::{text, Key, Language};
use crate::theme;

const HEIGHT: f32 = 34.0;
const CONTROL_WIDTH: f32 = 46.0;
const WINDOW_CONTROLS_WIDTH: f32 = CONTROL_WIDTH * 3.0;
const TITLE_DRAG_MIN_WIDTH: Pixels = px(16.);
const SEARCH_MIN_WIDTH: f32 = 300.0;
const SEARCH_BUTTON_SIZE: Pixels = px(28.);
const SEARCH_TRANSITION: Duration = Duration::from_millis(180);
const SEARCH_WIDTH_RATIO: f32 = 0.4;
const APP_ICON_BYTES: &[u8] =
    include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../public/2.png"));
const REGEX_TABLE_SVG: &[u8] =
    include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../public/re.svg"));
const FUZZY_SEARCH_SVG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../public/search.svg"
));
const SEARCH_ENABLE_SVG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../public/search_enable.svg"
));
const CAPTURE_START_SVG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../public/capture-start.svg"
));
const CAPTURE_STOP_SVG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../public/capture-stop.svg"
));
const MARK_SVG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../public/mark.svg"
));
const MARK_FILLED_SVG: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../public/mark-filled.svg"
));

static APP_ICON: LazyLock<Arc<Image>> =
    LazyLock::new(|| Arc::new(Image::from_bytes(ImageFormat::Png, APP_ICON_BYTES.to_vec())));
static SEARCH_ENABLE_ICON: LazyLock<Arc<Image>> = LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Svg,
        SEARCH_ENABLE_SVG.to_vec(),
    ))
});

#[derive(Default)]
pub(crate) struct SearchExpansion {
    pub(crate) open: bool,
    transition: Option<(f32, Instant)>,
}

impl SearchExpansion {
    fn amount(&self, now: Instant, reduce_motion: bool) -> f32 {
        let target = if self.open { 1. } else { 0. };
        if let Some((from, start)) = self.transition.filter(|_| !reduce_motion) {
            let t = now.duration_since(start).as_secs_f32() / SEARCH_TRANSITION.as_secs_f32();
            if t < 1. {
                let eased = 1. - (1. - t).powi(3);
                return from + (target - from) * eased;
            }
        }
        target
    }

    pub(crate) fn set_open(&mut self, open: bool, reduce_motion: bool) {
        if self.open != open {
            let now = Instant::now();
            self.transition = (!reduce_motion).then(|| (self.amount(now, false), now));
            self.open = open;
        }
    }

    pub(crate) fn render(
        &self,
        input: Option<AnyElement>,
        window: &mut Window,
        cx: &App,
        lang: Language,
        on_open: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> impl IntoElement {
        let amount = self.amount(Instant::now(), cx.reduce_motion());
        if (self.open && amount < 1.) || (!self.open && amount > 0.) {
            window.request_animation_frame();
        }
        let palette = theme::palette(cx);
        let button_label = text(Key::OpenSearch, lang);
        let target_width =
            (window.viewport_size().width * SEARCH_WIDTH_RATIO).max(px(SEARCH_MIN_WIDTH));
        let width = SEARCH_BUTTON_SIZE + (target_width - SEARCH_BUTTON_SIZE) * amount;
        h_flex()
            .w(width)
            .min_w(SEARCH_BUTTON_SIZE)
            .max_w(relative(1.))
            .h(SEARCH_BUTTON_SIZE)
            .justify_end()
            .occlude()
            .map(|bar| match input {
                Some(input) => bar.child(input),
                None => bar
                    .when(amount > 0., |bar| {
                        bar.bg(palette.input_background).rounded(px(8.))
                    })
                    .child(
                        Button::new("title-open-search")
                            .small()
                            .ghost()
                            .icon(IconName::Search)
                            .text_color(palette.foreground)
                            .w(SEARCH_BUTTON_SIZE)
                            .h_full()
                            .accessibility_label(button_label)
                            .tooltip(button_label)
                            .on_click(move |event, window, cx| {
                                cx.stop_propagation();
                                on_open(event, window, cx);
                            }),
                    ),
            })
    }
}

struct TitleMenuState {
    menu: Option<Entity<PopupMenu>>,
    dismiss_subscription: Option<Subscription>,
}

/// Add a click-open dropdown to a title-bar menu button. The popup menu
/// entity is retained across renders so submenu selection and keyboard focus
/// are not reset by app notifications.
pub fn popup_menu(
    id: &'static str,
    trigger: Button,
    open: bool,
    on_open_change: impl Fn(&bool, &mut Window, &mut App) + 'static,
    builder: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let open_callback = Rc::new(on_open_change);
    let state_id: ElementId = format!("title-menu-state:{id}").into();
    let popover_id: ElementId = format!("title-menu:{id}").into();
    let state = window.use_keyed_state(state_id.clone(), cx, |_, _| TitleMenuState {
        menu: None,
        dismiss_subscription: None,
    });
    // Build the menu only when it is opened. Menu items can depend on current
    // application state (for example, whether a log view exists); eagerly
    // constructing them while the app is still empty leaves stale disabled
    // items on the first hover.
    if !open {
        state.update(cx, |state, _| {
            state.menu = None;
            state.dismiss_subscription = None;
        });
    } else if state.read(cx).menu.is_none() {
        let menu = PopupMenu::build(window, cx, builder);
        let dismiss_callback = open_callback.clone();
        let menu_state = state.clone();
        let subscription = window.subscribe(&menu, cx, move |_, _: &DismissEvent, window, cx| {
            menu_state.update(cx, |state, _| {
                state.menu = None;
                state.dismiss_subscription = None;
            });
            dismiss_callback(&false, window, cx);
        });
        state.update(cx, |state, _| {
            state.menu = Some(menu);
            state.dismiss_subscription = Some(subscription);
        });
    }

    let menu = state.read(cx).menu.clone();

    let menu_state = state.clone();
    let mut popover = Popover::new(popover_id)
        .trigger(trigger)
        .open(open)
        .appearance(false)
        // PopupMenu owns outside-click handling. Its submenus are rendered
        // in a deferred layer, so Popover must not treat them as outside
        // content and dismiss the menu before their click reaches the item.
        .overlay_closable(false)
        .on_open_change(move |is_open, window, cx| {
            if !*is_open {
                menu_state.update(cx, |state, _| {
                    state.menu = None;
                    state.dismiss_subscription = None;
                });
            }
            open_callback(is_open, window, cx);
        });
    if let Some(menu) = menu {
        popover = popover
            .track_focus(&menu.focus_handle(cx))
            .content(move |_, _, _| menu.clone());
    }
    popover.into_any_element()
}

pub fn app_icon() -> impl IntoElement {
    img(APP_ICON.clone()).size(px(20.)).flex_none()
}

pub fn panel_toggle(
    id: &'static str,
    open_icon: IconName,
    closed_icon: IconName,
    open: bool,
    disabled: bool,
    tooltip: impl Into<SharedString>,
    action: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    Button::new(id)
        .icon(if open { open_icon } else { closed_icon })
        .small()
        .ghost()
        .toggled(open)
        .disabled(disabled)
        .tab_stop(false)
        .tooltip(tooltip)
        .on_click(move |event, window, cx| {
            // Panel buttons live inside the title bar, whose double-click
            // handler is reserved for maximizing the window.
            cx.stop_propagation();
            action(event, window, cx);
        })
}

pub fn regex_table_toggle(
    open: bool,
    tooltip: impl Into<SharedString>,
    palette: theme::Palette,
    action: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    Button::new("title-toggle-regex-table")
        .children(vec![
            inline_icon(REGEX_TABLE_SVG, palette).into_any_element()
        ])
        .small()
        .ghost()
        .toggled(open)
        .tab_stop(false)
        .tooltip(tooltip)
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            action(event, window, cx);
        })
}

pub fn fuzzy_search_toggle(
    enabled: bool,
    tooltip: impl Into<SharedString>,
    palette: theme::Palette,
    action: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let icon = if enabled {
        img(SEARCH_ENABLE_ICON.clone())
            .size(px(14.))
            .flex_none()
            .into_any_element()
    } else {
        inline_icon(FUZZY_SEARCH_SVG, palette).into_any_element()
    };
    Button::new("title-toggle-fuzzy-search")
        .children(vec![icon])
        .small()
        .ghost()
        .toggled(enabled)
        .tab_stop(false)
        .tooltip(tooltip)
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            action(event, window, cx);
        })
}

pub fn capture_toggle(
    running: bool,
    tooltip: impl Into<SharedString>,
    palette: theme::Palette,
    action: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let icon = if running {
        CAPTURE_STOP_SVG
    } else {
        CAPTURE_START_SVG
    };
    Button::new("title-toggle-live-capture")
        .children(vec![inline_icon(icon, palette).into_any_element()])
        .small()
        .ghost()
        .tab_stop(false)
        .tooltip(tooltip)
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            action(event, window, cx);
        })
}

pub fn mark_toggle(
    open: bool,
    tooltip: impl Into<SharedString>,
    palette: theme::Palette,
    action: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let icon = if open { MARK_FILLED_SVG } else { MARK_SVG };
    Button::new("title-toggle-marks")
        .children(vec![inline_icon(icon, palette).into_any_element()])
        .small()
        .ghost()
        .toggled(open)
        .tab_stop(false)
        .tooltip(tooltip)
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            action(event, window, cx);
        })
}

// Map-shaped mode icons for the log display, inlined so the title bar needs
// no extra icon asset. The outline `map` selects "show all", the filled
// `map` selects "show only filtered"; `currentColor` is tinted by the button.
const SHOW_ALL_SVG: &[u8] = br#"<svg width="16" height="16" viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg" fill="currentColor"><path d="M5.235 2.076C5.38271 1.98368 5.56781 1.97489 5.72361 2.05279L10.4728 4.42738L14.235 2.076C14.3891 1.97967 14.5834 1.97457 14.7424 2.06268C14.9014 2.15079 15 2.31824 15 2.5V11C15 11.1724 14.9112 11.3326 14.765 11.424L10.765 13.924C10.6173 14.0163 10.4322 14.0251 10.2764 13.9472L5.52721 11.5726L1.765 13.924C1.61087 14.0203 1.41659 14.0254 1.25762 13.9373C1.09864 13.8492 1 13.6818 1 13.5V5C1 4.82761 1.08881 4.66737 1.235 4.576L5.235 2.076ZM6 10.691L10 12.691V5.30902L6 3.30902V10.691ZM5 3.40212L2 5.27712V12.5979L5 10.7229V3.40212ZM11 5.27712V12.5979L14 10.7229V3.40212L11 5.27712Z"/></svg>"#;
const SHOW_ONLY_FILTERED_SVG: &[u8] = br#"<svg width="16" height="16" viewBox="0 0 16 16" xmlns="http://www.w3.org/2000/svg" fill="currentColor"><path d="M5 2.22288L1.235 4.576C1.08881 4.66737 1 4.82761 1 5V13.5C1 13.6818 1.09864 13.8492 1.25762 13.9373C1.41659 14.0254 1.61087 14.0203 1.765 13.924L5 11.9021V2.22288ZM6 11.809L10 13.809V4.19098L6 2.19098V11.809ZM14.765 11.424L11 13.7771V4.09788L14.235 2.076C14.3891 1.97967 14.5834 1.97457 14.7424 2.06268C14.9014 2.15079 15 2.31824 15 2.5V11C15 11.1724 14.9112 11.3326 14.765 11.424Z"/></svg>"#;

fn inline_icon(data: &'static [u8], palette: theme::Palette) -> Svg {
    // GPUI only paints SVG elements that carry an explicit text color (it is
    // also the tint used for `fill="currentColor"`), so set one here.
    svg()
        .data(data)
        .size(px(14.))
        .flex_none()
        .text_color(palette.foreground)
}

/// Toggle between showing all log lines and only the lines matching the
/// active filters. One button whose icon switches between the outline `map`
/// ("show all") and the filled `map` ("show only filtered"); clicking flips
/// the mode, mirroring the View menu's checked items and the `Shift+L`
/// shortcut.
pub fn show_only_toggle(
    only: bool,
    lang: Language,
    palette: theme::Palette,
    on_toggle: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let data = if only {
        SHOW_ONLY_FILTERED_SVG
    } else {
        SHOW_ALL_SVG
    };
    // Reveal the mode the click will activate.
    let target = if only {
        Key::ShowAll
    } else {
        Key::ShowOnlyFiltered
    };
    Button::new("title-show-mode")
        .children(vec![inline_icon(data, palette).into_any_element()])
        .small()
        .ghost()
        .toggled(only)
        .tab_stop(false)
        .tooltip(text(target, lang))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            on_toggle(window, cx);
        })
}

pub fn render(
    left: AnyElement,
    search: AnyElement,
    right: AnyElement,
    window: &mut Window,
    lang: Language,
    cx: &App,
    on_close: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let maximized = window.is_maximized();
    let palette = theme::palette(cx);

    h_flex()
        .id("app-title-bar")
        .relative()
        .flex_none()
        .w_full()
        .h(px(HEIGHT))
        .pr(px(WINDOW_CONTROLS_WIDTH))
        .items_center()
        .bg(palette.title_bar)
        .border_b_1()
        .border_color(palette.title_bar_border)
        .text_color(palette.foreground)
        // Windows toggles maximize/restore natively for HTCAPTION. GPUI's
        // zoom_window implementation on Windows only maximizes, so keep the
        // application-level handler for the other platforms.
        .when(!cfg!(windows), |el| {
            el.on_double_click(|_, window, _| window.zoom_window())
        })
        .child(div().h_full().min_w_0().overflow_hidden().child(left))
        // Only the space between the menus and the ADB controls is shared by
        // the search and the drag region. Growing the search takes space from
        // its left, without covering menus or moving any right-side controls.
        .child(
            h_flex()
                .h_full()
                .flex_1()
                .min_w(SEARCH_BUTTON_SIZE + TITLE_DRAG_MIN_WIDTH)
                .items_center()
                .child(
                    div()
                        .id("title-drag")
                        .h_full()
                        .flex_1()
                        .min_w(TITLE_DRAG_MIN_WIDTH)
                        .window_control_area(WindowControlArea::Drag),
                )
                .child(search),
        )
        .child(right)
        // Keep native window controls out of the flex flow. They remain
        // anchored to the window edge when the title bar is space-constrained.
        .child(
            h_flex()
                .id("window-controls")
                .absolute()
                .top_0()
                .right_0()
                .h_full()
                .flex_none()
                .child(control(
                    "window-minimize",
                    IconName::WindowMinimize,
                    text(Key::Minimize, lang),
                    false,
                    false,
                    palette,
                    |window, _| window.minimize_window(),
                ))
                .child(control(
                    "window-maximize",
                    if maximized {
                        IconName::WindowRestore
                    } else {
                        IconName::WindowMaximize
                    },
                    text(
                        if maximized {
                            Key::Restore
                        } else {
                            Key::Maximize
                        },
                        lang,
                    ),
                    false,
                    cfg!(windows),
                    palette,
                    |window, _| window.zoom_window(),
                ))
                .child(control(
                    "window-close",
                    IconName::WindowClose,
                    text(Key::Close, lang),
                    true,
                    false,
                    palette,
                    on_close,
                )),
        )
}

fn control(
    id: &'static str,
    icon: IconName,
    tooltip: &'static str,
    danger: bool,
    native_control: bool,
    palette: theme::Palette,
    action: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .flex()
        .flex_none()
        .w(px(CONTROL_WIDTH))
        .h_full()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .window_control_area(if danger {
            WindowControlArea::Close
        } else if id == "window-minimize" {
            WindowControlArea::Min
        } else {
            WindowControlArea::Max
        })
        .when(danger, |el| {
            el.hover(|s| s.bg(palette.danger).text_color(palette.danger_foreground))
        })
        .when(!danger, |el| el.hover(|s| s.bg(palette.control_hover)))
        .when(!native_control, |el| {
            el.on_mouse_down(MouseButton::Left, |_, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
            })
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                action(window, cx);
            })
        })
        .tooltip(move |window, cx| {
            gpui_kit::component::tooltip::Tooltip::new(tooltip).build(window, cx)
        })
        .child(Icon::new(icon).small())
}
