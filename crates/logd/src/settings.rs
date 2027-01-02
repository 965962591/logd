use std::io;
use std::path::PathBuf;

use gpui_kit::component::dock::{DockAreaState, DockPlacement};
use gpui_kit::component::ThemeMode;

use crate::i18n::LanguagePreference;
use crate::shortcuts::Shortcuts;
use crate::theme::{self, ThemePreference, ThemePreferenceMode};

const FILTER_PLACEMENT_KEY: &str = "filter_placement";
const FUZZY_SEARCH_KEY: &str = "fuzzy_search_enabled";
const LANGUAGE_KEY: &str = "language";
const INTERFACE_TEXT_SCALE_KEY: &str = "interface_text_scale";
const SETTINGS_FILE: &str = "settings.conf";
const DOCK_LAYOUT_FILE: &str = "dock-layout.json";
const RECENT_FILES_FILE: &str = "recent-files.json";
const SEARCH_HISTORY_FILE: &str = "search-history.json";
const FILTER_GROUP_ORDER_FILE: &str = "filter-group-order.json";
const THEME_FILE: &str = "theme.conf";
const SHORTCUTS_FILE: &str = "shortcuts.json";
const MAX_RECENT_FILES: usize = 10;
pub const MAX_SEARCH_HISTORY: usize = 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum InterfaceTextScale {
    Percent85,
    #[default]
    Percent100,
    Percent110,
    Percent120,
    Percent130,
}

impl InterfaceTextScale {
    pub(crate) const ALL: [Self; 5] = [
        Self::Percent85,
        Self::Percent100,
        Self::Percent110,
        Self::Percent120,
        Self::Percent130,
    ];

    pub(crate) fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|scale| scale.as_str() == value.trim())
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Percent85 => "85",
            Self::Percent100 => "100",
            Self::Percent110 => "110",
            Self::Percent120 => "120",
            Self::Percent130 => "130",
        }
    }

    pub(crate) fn factor(self) -> f32 {
        match self {
            Self::Percent85 => 0.85,
            Self::Percent100 => 1.0,
            Self::Percent110 => 1.1,
            Self::Percent120 => 1.2,
            Self::Percent130 => 1.3,
        }
    }
}

/// Reads the small desktop preference at startup; missing or invalid values use 100%.
pub(crate) fn load_interface_text_scale() -> InterfaceTextScale {
    read_cache_file(SETTINGS_FILE)
        .map(|contents| parse_interface_text_scale(&contents))
        .unwrap_or_default()
}

/// Persists only the preference key; errors leave the caller's UI state unchanged.
pub(crate) fn save_interface_text_scale(scale: InterfaceTextScale) -> io::Result<()> {
    save_setting(INTERFACE_TEXT_SCALE_KEY, scale.as_str())
}

fn parse_interface_text_scale(contents: &str) -> InterfaceTextScale {
    contents
        .lines()
        .filter_map(|line| line.split_once('='))
        .find(|(key, _)| key.trim() == INTERFACE_TEXT_SCALE_KEY)
        .and_then(|(_, value)| InterfaceTextScale::parse(value))
        .unwrap_or_default()
}

pub(crate) fn load_shortcuts() -> Shortcuts {
    cache_file_path(SHORTCUTS_FILE)
        .and_then(|path| std::fs::read_to_string(path).ok())
        .map(|contents| Shortcuts::from_json(&contents))
        .unwrap_or_default()
}

pub(crate) fn save_shortcuts(shortcuts: &Shortcuts) -> io::Result<()> {
    let path = cache_file_path(SHORTCUTS_FILE).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "executable cache directory not found",
        )
    })?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let contents = shortcuts.to_json().map_err(io::Error::other)?;
    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
    let result =
        std::fs::write(&temporary, contents).and_then(|()| std::fs::rename(&temporary, path));
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
}

pub fn load_filter_placement() -> DockPlacement {
    read_cache_file(SETTINGS_FILE)
        .and_then(|contents| parse_filter_placement(&contents))
        .unwrap_or(DockPlacement::Right)
}

pub fn load_fuzzy_search_enabled() -> bool {
    read_cache_file(SETTINGS_FILE)
        .and_then(|contents| parse_bool_setting(&contents, FUZZY_SEARCH_KEY))
        .unwrap_or(true)
}

pub fn save_fuzzy_search_enabled(enabled: bool) -> io::Result<()> {
    save_setting(FUZZY_SEARCH_KEY, if enabled { "true" } else { "false" })
}

pub(crate) fn load_language_preference() -> LanguagePreference {
    read_cache_file(SETTINGS_FILE)
        .map(|contents| parse_language_preference(&contents))
        .unwrap_or_default()
}

pub(crate) fn save_language_preference(value: LanguagePreference) -> io::Result<()> {
    save_setting(LANGUAGE_KEY, value.as_str())
}

fn parse_language_preference(contents: &str) -> LanguagePreference {
    contents
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once('=')?;
            if key.trim() == LANGUAGE_KEY {
                LanguagePreference::parse(value)
            } else {
                None
            }
        })
        .unwrap_or_default()
}

fn save_setting(key: &str, value: &str) -> io::Result<()> {
    let path = cache_file_path(SETTINGS_FILE).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "executable cache directory not found",
        )
    })?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let existing = match std::fs::read_to_string(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            read_cache_file(SETTINGS_FILE).unwrap_or_default()
        }
        Err(error) => return Err(error),
    };
    std::fs::write(path, upsert_setting(&existing, key, value))
}

fn upsert_setting(existing: &str, key: &str, value: &str) -> String {
    let setting = format!("{key}={value}");
    let mut lines = Vec::new();
    let mut replaced = false;
    for line in existing.lines() {
        if line
            .split_once('=')
            .is_some_and(|(saved_key, _)| saved_key.trim() == key)
        {
            if !replaced {
                lines.push(setting.clone());
                replaced = true;
            }
        } else {
            lines.push(line.to_string());
        }
    }
    if !replaced {
        lines.push(setting);
    }
    let mut contents = lines.join("\n");
    contents.push('\n');
    contents
}

pub fn load_dock_layout() -> Option<DockAreaState> {
    let contents = read_cache_file(DOCK_LAYOUT_FILE)?;
    serde_json::from_str(&contents).ok()
}

pub fn save_dock_layout(state: &DockAreaState) -> io::Result<()> {
    let path = dock_layout_path().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "executable cache directory not found",
        )
    })?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let contents = serde_json::to_string_pretty(state)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    std::fs::write(path, contents)
}

pub fn load_recent_files() -> Vec<PathBuf> {
    read_cache_file(RECENT_FILES_FILE)
        .map(|contents| parse_recent_files(&contents))
        .unwrap_or_default()
}

pub fn load_filter_group_order() -> Vec<String> {
    read_cache_file(FILTER_GROUP_ORDER_FILE)
        .map(|contents| parse_filter_group_order(&contents))
        .unwrap_or_default()
}

pub fn save_filter_group_order(groups: &[String]) -> io::Result<()> {
    let path = cache_file_path(FILTER_GROUP_ORDER_FILE).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "executable cache directory not found",
        )
    })?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let contents = serde_json::to_vec(groups)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    std::fs::write(path, contents)
}

fn parse_filter_group_order(contents: &str) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    serde_json::from_str::<Vec<String>>(contents)
        .unwrap_or_default()
        .into_iter()
        .map(|name| name.trim().to_owned())
        .filter(|name| seen.insert(name.clone()))
        .collect()
}

pub fn save_recent_files(paths: &[PathBuf]) -> io::Result<()> {
    let path = recent_files_path().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "executable cache directory not found",
        )
    })?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let contents = serde_json::to_string_pretty(paths)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    std::fs::write(path, contents)
}

pub fn load_search_history() -> Vec<String> {
    read_cache_file(SEARCH_HISTORY_FILE)
        .map(|contents| parse_search_history(&contents))
        .unwrap_or_default()
}

pub fn save_search_history(queries: &[String]) -> io::Result<()> {
    let path = cache_file_path(SEARCH_HISTORY_FILE).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "executable cache directory not found",
        )
    })?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let contents = serde_json::to_string_pretty(queries)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    std::fs::write(path, contents)
}

pub(crate) fn load_theme_preference(cx: &gpui::App) -> ThemePreference {
    read_cache_file(THEME_FILE)
        .map(|contents| parse_theme_preference(&contents, |name| theme::named_theme_mode(name, cx)))
        .unwrap_or_default()
}

pub(crate) fn save_theme_preference(preference: &ThemePreference) -> io::Result<()> {
    let path = cache_file_path(THEME_FILE).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "executable cache directory not found",
        )
    })?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, format_theme_preference(preference))
}

fn format_theme_preference(preference: &ThemePreference) -> String {
    format!(
        "mode={}\nlight_theme={}\ndark_theme={}\n",
        preference.mode.as_str(),
        preference.light,
        preference.dark
    )
}

fn dock_layout_path() -> Option<PathBuf> {
    cache_file_path(DOCK_LAYOUT_FILE)
}

fn recent_files_path() -> Option<PathBuf> {
    cache_file_path(RECENT_FILES_FILE)
}

fn cache_file_path(file_name: &str) -> Option<PathBuf> {
    logd_core::cache::application_cache_dir()
        .ok()
        .map(|path| path.join(file_name))
}

fn read_cache_file(file_name: &str) -> Option<String> {
    let path = cache_file_path(file_name)?;
    if let Ok(contents) = std::fs::read_to_string(&path) {
        return Some(contents);
    }

    let legacy_path = dirs::data_local_dir()?.join("logd").join(file_name);
    let contents = std::fs::read_to_string(legacy_path).ok()?;
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, &contents);
    Some(contents)
}

fn parse_filter_placement(contents: &str) -> Option<DockPlacement> {
    contents.lines().find_map(|line| {
        let (key, value) = line.split_once('=')?;
        if key.trim() != FILTER_PLACEMENT_KEY {
            return None;
        }
        match value.trim() {
            "left" => Some(DockPlacement::Left),
            "right" => Some(DockPlacement::Right),
            "bottom" => Some(DockPlacement::Bottom),
            _ => None,
        }
    })
}

fn parse_bool_setting(contents: &str, key: &str) -> Option<bool> {
    contents.lines().find_map(|line| {
        let (line_key, value) = line.split_once('=')?;
        if line_key.trim() != key {
            return None;
        }
        match value.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Some(true),
            "false" | "0" | "no" | "off" => Some(false),
            _ => None,
        }
    })
}

fn parse_theme_preference(
    contents: &str,
    mode_of: impl Fn(&str) -> Option<ThemeMode>,
) -> ThemePreference {
    let mut preference = ThemePreference::default();
    let trimmed = contents.trim();
    if trimmed.is_empty() {
        return preference;
    }

    if !trimmed.contains('=') {
        // Older versions stored a single theme name (or, historically, just light/dark).
        let name = match trimmed.to_ascii_lowercase().as_str() {
            "light" => theme::DEFAULT_LIGHT_THEME,
            "dark" => theme::DEFAULT_DARK_THEME,
            _ => trimmed,
        };
        if let Some(mode) = mode_of(name) {
            preference.mode = ThemePreferenceMode::fixed(mode);
            preference.set_theme(mode, name.to_owned().into());
        } else {
            preference.mode = ThemePreferenceMode::Dark;
        }
        return preference;
    }

    for (key, value) in contents.lines().filter_map(|line| line.split_once('=')) {
        let value = value.trim();
        match key.trim() {
            "mode" => {
                if let Some(mode) = ThemePreferenceMode::parse(value) {
                    preference.mode = mode;
                }
            }
            "light_theme" if mode_of(value) == Some(ThemeMode::Light) => {
                preference.light = value.to_owned().into();
            }
            "dark_theme" if mode_of(value) == Some(ThemeMode::Dark) => {
                preference.dark = value.to_owned().into();
            }
            _ => {}
        }
    }
    preference
}

fn parse_recent_files(contents: &str) -> Vec<PathBuf> {
    let mut paths = serde_json::from_str::<Vec<PathBuf>>(contents).unwrap_or_default();
    paths.retain(|path| !path.as_os_str().is_empty());
    let mut unique = Vec::with_capacity(paths.len().min(MAX_RECENT_FILES));
    for path in paths {
        if !unique.contains(&path) {
            unique.push(path);
            if unique.len() == MAX_RECENT_FILES {
                break;
            }
        }
    }
    unique
}

fn parse_search_history(contents: &str) -> Vec<String> {
    let queries = serde_json::from_str::<Vec<String>>(contents).unwrap_or_default();
    let mut unique = Vec::with_capacity(queries.len().min(MAX_SEARCH_HISTORY));
    for query in queries {
        let query = query.trim();
        if !query.is_empty() && !unique.iter().any(|item| item == query) {
            unique.push(query.to_string());
            if unique.len() == MAX_SEARCH_HISTORY {
                break;
            }
        }
    }
    unique
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interface_text_scale_defaults_to_100_for_missing_or_invalid_settings() {
        for contents in [
            "",
            "language=en-US\n",
            "interface_text_scale=95\n",
            "interface_text_scale=abc\n",
        ] {
            assert_eq!(
                parse_interface_text_scale(contents),
                InterfaceTextScale::Percent100
            );
        }
    }

    #[test]
    fn interface_text_scale_settings_round_trip_and_preserve_other_keys() {
        let original = "# settings\nlanguage=en-US\nfuzzy_search_enabled=off\nfuture_option=1\n";
        let mut contents = original.to_string();
        for (scale, value, factor) in [
            (InterfaceTextScale::Percent85, "85", 0.85),
            (InterfaceTextScale::Percent110, "110", 1.1),
            (InterfaceTextScale::Percent120, "120", 1.2),
            (InterfaceTextScale::Percent130, "130", 1.3),
            (InterfaceTextScale::Percent100, "100", 1.0),
        ] {
            contents = upsert_setting(&contents, INTERFACE_TEXT_SCALE_KEY, scale.as_str());
            assert_eq!(
                contents,
                format!("{original}interface_text_scale={value}\n")
            );
            assert_eq!(parse_interface_text_scale(&contents), scale);
            assert_eq!(scale.factor(), factor);
        }
    }

    #[test]
    fn group_order_keeps_ungrouped_and_ignores_duplicates() {
        assert_eq!(
            parse_filter_group_order(r#"["Camera", "", " 音频 ", "Camera", ""]"#),
            ["Camera", "", "音频"]
        );
        assert!(parse_filter_group_order("broken").is_empty());
    }

    #[test]
    fn parses_saved_filter_placement() {
        assert_eq!(
            parse_filter_placement("filter_placement=left\n"),
            Some(DockPlacement::Left)
        );
        assert_eq!(
            parse_filter_placement("future_setting=x\nfilter_placement=bottom\n"),
            Some(DockPlacement::Bottom)
        );
    }

    #[test]
    fn ignores_unknown_filter_placement() {
        assert_eq!(parse_filter_placement("filter_placement=center\n"), None);
        assert_eq!(parse_filter_placement("broken\n"), None);
    }

    #[test]
    fn parses_saved_fuzzy_search_setting() {
        assert_eq!(
            parse_bool_setting(
                "filter_placement=left\nfuzzy_search_enabled=true\n",
                FUZZY_SEARCH_KEY
            ),
            Some(true)
        );
        assert_eq!(
            parse_bool_setting("fuzzy_search_enabled=off\n", FUZZY_SEARCH_KEY),
            Some(false)
        );
        assert_eq!(
            parse_bool_setting("fuzzy_search_enabled=unknown\n", FUZZY_SEARCH_KEY),
            None
        );
    }

    #[test]
    fn language_setting_preserves_existing_preferences() {
        let old = "# settings\nfilter_placement=left\nfuzzy_search_enabled=off\nfuture_option=1\n";
        assert_eq!(parse_language_preference(old), LanguagePreference::System);
        assert_eq!(
            parse_language_preference("language=invalid\n"),
            LanguagePreference::System
        );
        let with_language = upsert_setting(old, LANGUAGE_KEY, LanguagePreference::EnUs.as_str());
        assert_eq!(with_language, format!("{old}language=en-US\n"));
        assert_eq!(
            parse_language_preference(&with_language),
            LanguagePreference::EnUs
        );

        let edited = upsert_setting(&with_language, FUZZY_SEARCH_KEY, "true");
        assert_eq!(parse_language_preference(&edited), LanguagePreference::EnUs);
        assert_eq!(parse_bool_setting(&edited, FUZZY_SEARCH_KEY), Some(true));
        let follow = upsert_setting(&format!("{edited}language=zh-CN\n"), LANGUAGE_KEY, "system");
        assert_eq!(
            parse_language_preference(&follow),
            LanguagePreference::System
        );
        assert_eq!(
            follow
                .lines()
                .filter(|line| line.starts_with("language="))
                .count(),
            1
        );
        assert!(follow.contains("filter_placement=left\n"));
        assert!(follow.contains("future_option=1\n"));
    }

    #[test]
    fn dock_layout_state_round_trips_as_json() {
        let mut state = DockAreaState::default();
        state.version = Some(2);
        state.center.panel_name = "logd.workspace".to_string();

        let json = serde_json::to_string(&state).unwrap();
        let restored: DockAreaState = serde_json::from_str(&json).unwrap();

        assert_eq!(restored, state);
    }

    #[test]
    fn recent_files_round_trip_and_are_normalized() {
        let paths = parse_recent_files(
            r#"["C:\\logs\\first.log", "", "C:\\logs\\first.log", "D:\\second.log"]"#,
        );
        assert_eq!(
            paths,
            vec![
                PathBuf::from(r"C:\logs\first.log"),
                PathBuf::from(r"D:\second.log")
            ]
        );
        let json = serde_json::to_string(&paths).unwrap();
        assert_eq!(parse_recent_files(&json), paths);
    }

    #[test]
    fn invalid_recent_files_json_is_ignored() {
        assert!(parse_recent_files("not json").is_empty());
    }

    #[test]
    fn search_history_is_trimmed_deduplicated_and_limited() {
        let queries = (0..=MAX_SEARCH_HISTORY)
            .map(|index| format!("query {index}"))
            .collect::<Vec<_>>();
        let mut json_queries = vec!["  first & second  ".to_string(), String::new()];
        json_queries.push("first & second".to_string());
        json_queries.extend(queries);

        let history = parse_search_history(&serde_json::to_string(&json_queries).unwrap());

        assert_eq!(history.first().map(String::as_str), Some("first & second"));
        assert_eq!(history.len(), MAX_SEARCH_HISTORY);
        assert_eq!(
            history
                .iter()
                .filter(|query| query.as_str() == "first & second")
                .count(),
            1
        );
    }

    #[test]
    fn invalid_search_history_json_is_ignored() {
        assert!(parse_search_history("not json").is_empty());
    }

    fn theme_mode(name: &str) -> Option<ThemeMode> {
        match name {
            "Default Light" | "Ayu Light" => Some(ThemeMode::Light),
            "Default Dark" | "Ayu Dark" => Some(ThemeMode::Dark),
            _ => None,
        }
    }

    #[test]
    fn theme_preference_migrates_legacy_names_without_changing_appearance() {
        use gpui::WindowAppearance::{Dark, Light};
        for (stored, fixed_mode, theme) in [
            ("light\n", ThemePreferenceMode::Light, "Default Light"),
            ("DARK", ThemePreferenceMode::Dark, "Default Dark"),
            ("Ayu Light", ThemePreferenceMode::Light, "Ayu Light"),
            ("Ayu Dark", ThemePreferenceMode::Dark, "Ayu Dark"),
            ("Removed Name", ThemePreferenceMode::Dark, "Default Dark"),
        ] {
            let preference = parse_theme_preference(stored, theme_mode);
            assert_eq!(preference.mode, fixed_mode);
            assert_eq!(preference.active_name(Dark), theme);
            assert_eq!(preference.active_name(Light), theme);
        }
        assert_eq!(
            parse_theme_preference(" \n", theme_mode).mode,
            ThemePreferenceMode::System
        );
    }

    #[test]
    fn theme_preference_round_trip_switches_between_separate_palettes() {
        use gpui::WindowAppearance::{Dark, Light, VibrantDark, VibrantLight};
        let mut preference = parse_theme_preference(
            "mode=system\nlight_theme=Ayu Light\ndark_theme=Ayu Dark\n",
            theme_mode,
        );
        for (appearance, expected) in [
            (Light, "Ayu Light"),
            (Dark, "Ayu Dark"),
            (VibrantLight, "Ayu Light"),
            (VibrantDark, "Ayu Dark"),
        ] {
            assert_eq!(preference.active_name(appearance), expected);
        }
        preference.mode = ThemePreferenceMode::Light;
        preference.set_theme(ThemeMode::Dark, "Default Dark".into());
        assert_eq!(preference.active_name(Dark), "Ayu Light");
        assert_eq!(
            parse_theme_preference(&format_theme_preference(&preference), theme_mode),
            preference
        );
        preference.mode = ThemePreferenceMode::System;
        assert_eq!(preference.active_name(Dark), "Default Dark");
        assert_eq!(preference.active_name(Light), "Ayu Light");
    }

    #[test]
    fn theme_preference_replaces_only_mismatched_or_missing_palettes() {
        let preference = parse_theme_preference(
            "mode=system\nlight_theme=Ayu Dark\ndark_theme=Ayu Dark\n",
            theme_mode,
        );
        assert_eq!(preference.light.as_ref(), "Default Light");
        assert_eq!(preference.dark.as_ref(), "Ayu Dark");
        let preference = parse_theme_preference("mode=invalid\nlight_theme=missing\n", theme_mode);
        assert_eq!(preference, ThemePreference::default());
    }
}
