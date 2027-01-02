//! Shared layout values and colors derived from the active gpui-kit theme.

use gpui::{px, rems, rgb, App, Hsla, Rems, Rgba, SharedString, WindowAppearance};
use gpui_kit::component::{ActiveTheme as _, Theme, ThemeMode, ThemeRegistry};

use crate::settings::InterfaceTextScale;

const DARK_SURFACE_RGB: u32 = 0x171717;
pub const DEFAULT_LIGHT_THEME: &str = "Default Light";
pub const DEFAULT_DARK_THEME: &str = "Default Dark";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ThemePreferenceMode {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePreferenceMode {
    pub(crate) const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub(crate) fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.as_str() == value)
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub(crate) fn fixed(mode: ThemeMode) -> Self {
        match mode {
            ThemeMode::Light => Self::Light,
            ThemeMode::Dark => Self::Dark,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ThemePreference {
    pub(crate) mode: ThemePreferenceMode,
    pub(crate) light: SharedString,
    pub(crate) dark: SharedString,
}

impl Default for ThemePreference {
    fn default() -> Self {
        Self {
            mode: ThemePreferenceMode::System,
            light: DEFAULT_LIGHT_THEME.into(),
            dark: DEFAULT_DARK_THEME.into(),
        }
    }
}

impl ThemePreference {
    pub(crate) fn active_name(&self, appearance: WindowAppearance) -> &str {
        match self.mode {
            ThemePreferenceMode::Light => &self.light,
            ThemePreferenceMode::Dark => &self.dark,
            ThemePreferenceMode::System => match ThemeMode::from(appearance) {
                ThemeMode::Light => &self.light,
                ThemeMode::Dark => &self.dark,
            },
        }
    }

    pub(crate) fn set_theme(&mut self, mode: ThemeMode, name: SharedString) {
        match mode {
            ThemeMode::Light => self.light = name,
            ThemeMode::Dark => self.dark = name,
        }
    }
}

const BUILTIN_THEME_SETS: &[&str] = &[
    include_str!("../themes/adventure.json"),
    include_str!("../themes/alduin.json"),
    include_str!("../themes/asciinema.json"),
    include_str!("../themes/aurora.json"),
    include_str!("../themes/ayu.json"),
    include_str!("../themes/catppuccin.json"),
    include_str!("../themes/everforest.json"),
    include_str!("../themes/fahrenheit.json"),
    include_str!("../themes/flexoki.json"),
    include_str!("../themes/gruvbox.json"),
    include_str!("../themes/harper.json"),
    include_str!("../themes/hybrid.json"),
    include_str!("../themes/jellybeans.json"),
    include_str!("../themes/kibble.json"),
    include_str!("../themes/macos-classic.json"),
    include_str!("../themes/mellifluous.json"),
    include_str!("../themes/molokai.json"),
    include_str!("../themes/solarized.json"),
    include_str!("../themes/spaceduck.json"),
    include_str!("../themes/tokyonight.json"),
    include_str!("../themes/twilight.json"),
];

#[derive(Clone, Copy)]
pub struct Palette {
    pub background: Hsla,
    pub input_background: Hsla,
    pub foreground: Hsla,
    pub title_bar: Hsla,
    pub title_bar_border: Hsla,
    pub control_hover: Hsla,
    pub confirm: Hsla,
    pub danger: Hsla,
    pub danger_foreground: Hsla,
    pub caret: Hsla,
    pub selection: Hsla,
    pub muted: Hsla,
    pub gutter: Hsla,
    pub border: Hsla,
    pub status: Hsla,
    pub status_update: UpdateButtonColors,
    pub status_restart_update: UpdateButtonColors,
    pub scroll_track: Hsla,
    pub tab_bar: Hsla,
    pub tab: Hsla,
    pub tab_active: Hsla,
    pub tab_foreground: Hsla,
    pub tab_active_foreground: Hsla,
    pub tab_active_indicator: Hsla,
    pub search_foreground: Hsla,
    pub context_boundary: Hsla,
    pub fold_indicator: Hsla,
}

#[derive(Clone, Copy)]
pub struct UpdateButtonColors {
    pub background: Hsla,
    pub foreground: Hsla,
    pub hover: Hsla,
}

impl UpdateButtonColors {
    fn new(background: u32, foreground: u32, hover: u32) -> Self {
        Self {
            background: rgb(background).into(),
            foreground: rgb(foreground).into(),
            hover: rgb(hover).into(),
        }
    }
}

pub fn register_builtin_themes(cx: &mut App) {
    let registry = ThemeRegistry::global_mut(cx);
    for contents in BUILTIN_THEME_SETS {
        registry
            .load_themes_from_str(contents)
            .expect("gpui-kit built-in theme must be valid");
    }
}

pub fn available_themes(cx: &App) -> Vec<(SharedString, ThemeMode)> {
    ThemeRegistry::global(cx)
        .sorted_themes()
        .into_iter()
        .map(|theme| (theme.name.clone(), theme.mode))
        .collect()
}

pub(crate) fn named_theme_mode(name: &str, cx: &App) -> Option<ThemeMode> {
    ThemeRegistry::global(cx)
        .themes()
        .get(name)
        .map(|config| config.mode)
}

pub(crate) fn apply_named_theme(name: &str, scale: InterfaceTextScale, cx: &mut App) {
    let Some(config) = ThemeRegistry::global(cx).themes().get(name).cloned() else {
        return;
    };
    let mode = config.mode;
    Theme::global_mut(cx).apply_config(&config);
    Theme::change(mode, None, cx);
    apply_dark_surface(cx);
    apply_interface_text_scale(scale, cx);
}

/// Sets Kit typography on the UI thread from the unscaled theme config, never
/// from the previous percentage. Kit invalidates all windows, including overlays.
pub(crate) fn apply_interface_text_scale(scale: InterfaceTextScale, cx: &mut App) {
    Theme::update(cx, |theme| {
        let config = if theme.mode.is_dark() {
            &theme.dark_theme
        } else {
            &theme.light_theme
        };
        theme.font_size = px(config.font_size.unwrap_or(16.)) * scale.factor();
        theme.mono_font_size = px(config.mono_font_size.unwrap_or(13.)) * scale.factor();
    });
}

/// Converts legacy interface font sizes (specified at a 16px baseline) to Kit
/// typography units. The log viewport uses independent pixel metrics instead.
pub(crate) fn ui_text_size(baseline: f32) -> Rems {
    rems(baseline / 16.)
}

pub fn palette(cx: &App) -> Palette {
    let active = cx.theme();
    let dark_surface = dark_surface();
    let surface = if active.theme_name().as_ref() == DEFAULT_DARK_THEME {
        dark_surface
    } else {
        active.background
    };
    Palette {
        background: surface,
        input_background: if active.mode.is_dark() {
            surface
        } else {
            active.sidebar
        },
        foreground: active.foreground,
        title_bar: active.title_bar,
        title_bar_border: active.title_bar_border,
        control_hover: active.list_hover,
        // The stronger green stays legible on a light editor surface.
        confirm: if active.mode.is_dark() {
            active.green_light
        } else {
            active.green
        },
        danger: active.danger,
        danger_foreground: active.danger_foreground,
        caret: active.caret,
        selection: active.selection,
        muted: active.muted_foreground,
        gutter: if active.mode.is_dark() {
            surface
        } else {
            active.sidebar
        },
        border: active.border,
        status: active.status_bar,
        // The update action stays blue even in themes with a non-blue primary.
        status_update: if active.mode.is_dark() {
            UpdateButtonColors::new(0x1E3A8A, 0xBFDBFE, 0x1E40AF)
        } else {
            UpdateButtonColors::new(0xDBEAFE, 0x1E40AF, 0xBFDBFE)
        },
        status_restart_update: if active.mode.is_dark() {
            UpdateButtonColors::new(0x2563EB, 0xFFFFFF, 0x1D4ED8)
        } else {
            UpdateButtonColors::new(0x1D4ED8, 0xFFFFFF, 0x1E40AF)
        },
        scroll_track: active.scrollbar,
        tab_bar: active.tab_bar,
        tab: active.tab,
        tab_active: active.tab_active,
        tab_foreground: active.tab_foreground,
        tab_active_foreground: active.tab_active_foreground,
        tab_active_indicator: active.primary,
        search_foreground: active.yellow,
        context_boundary: active.blue,
        fold_indicator: active.danger,
    }
}

/// Keep gpui-kit Dock chrome on the same surface as the log workspace.
///
/// Dock renderers read these legacy theme tokens directly instead of going
/// through the application's palette, so changing only the root view leaves
/// split frames with the stock dark-theme background.
pub fn apply_dark_surface(cx: &mut App) {
    if cx.theme().theme_name().as_ref() != DEFAULT_DARK_THEME {
        return;
    }

    let surface = dark_surface();
    {
        let active = gpui_kit::component::Theme::global_mut(cx);
        active.background = surface;
        active.sidebar = surface;
        active.tab_bar = surface;
        active.tokens.background = surface.into();
        active.tokens.tab_bar = surface.into();
    }
    gpui_kit::component::Theme::sync_base(cx);
}

fn dark_surface() -> Hsla {
    Hsla::from(rgb(DARK_SURFACE_RGB))
}

/// 等宽字体。Consolas 在 Windows 上必然存在。
#[cfg(target_os = "macos")]
pub const MONO: &str = "Menlo";
#[cfg(not(target_os = "macos"))]
pub const MONO: &str = "Consolas";
pub const FONT_SIZE: f32 = 13.0;
pub const LINE_HEIGHT: f32 = 18.0;
/// 滚动条宽度
pub const SCROLLBAR_W: f32 = 12.0;
/// 滑块最短长度，5 亿行时按比例算出来几乎是 0，必须托底
pub const MIN_THUMB: f32 = 24.0;
/// 一次滚轮「行」步进多少行
pub const WHEEL_LINES: f32 = 3.0;

pub fn c(v: u32) -> Rgba {
    rgb(v)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use gpui_kit::component::ThemeSet;

    use super::BUILTIN_THEME_SETS;

    #[test]
    fn bundled_gpui_kit_themes_are_valid_and_unique() {
        let themes = BUILTIN_THEME_SETS
            .iter()
            .flat_map(|contents| {
                serde_json::from_str::<ThemeSet>(contents)
                    .expect("bundled theme must parse")
                    .themes
            })
            .collect::<Vec<_>>();
        let names = themes
            .iter()
            .map(|theme| theme.name.as_ref())
            .collect::<HashSet<_>>();

        assert_eq!(BUILTIN_THEME_SETS.len(), 21);
        assert_eq!(themes.len(), 36);
        assert_eq!(names.len(), themes.len());
    }
}
