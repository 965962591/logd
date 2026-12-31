//! One window-local shortcut map shared by dispatch, menus and settings.

use std::collections::BTreeMap;

use gpui::{KeyDownEvent, Keystroke, Modifiers};
use serde::{Deserialize, Serialize};

use crate::i18n::Key;

macro_rules! commands {
    ($( $command:ident => ($id:literal, $label:ident, $default:expr) ),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
        pub(crate) enum Command { $( $command ),+ }

        impl Command {
            pub(crate) const ALL: &'static [Self] = &[$(Self::$command),+];

            pub(crate) fn id(self) -> &'static str {
                match self { $( Self::$command => $id ),+ }
            }

            pub(crate) fn label(self) -> Key {
                match self { $( Self::$command => Key::$label ),+ }
            }

            pub(crate) fn default_binding(self) -> Option<Binding> {
                match self { $( Self::$command => $default ),+ }
            }
        }
    };
}

commands! {
    Open => ("open-log", OpenLog, primary("o", false)),
    ImportFilters => ("import-filters", ImportFilters, primary("o", true)),
    Search => ("search-log", OpenSearch, primary("f", false)),
    Refresh => ("refresh-log", Refresh, primary("r", false)),
    SaveEditedCopy => ("save-edited-copy", SaveEditedCopy, primary("s", true)),
    Export => ("export-filtered-log", Export, None),
    NextTab => ("next-tab", NextTab, tab(false)),
    PreviousTab => ("previous-tab", PreviousTab, tab(true)),
    CloseTab => ("close-tab", CloseTab, primary("w", false)),
    AddFilter => ("add-filter", AddFilter, primary("n", false)),
    AddSelectionToFilters => ("add-selection-to-filters", SelectionToFilterShortcut, primary("f", true)),
    EditFilter => ("edit-filter", EditFilterShortcut, primary("e", false)),
    SaveFilters => ("save-filters", SaveFilter, primary("s", false)),
    ToggleFilters => ("toggle-filters", ToggleFilters, primary("b", false)),
    ToggleSearchResults => ("toggle-search-results", ToggleSearchResults, primary("b", true)),
    ToggleLogTemplates => ("toggle-log-templates", LogTemplates, None),
    ToggleFilteredOnly => ("toggle-filtered-only", ShowOnlyFiltered, primary("l", true)),
    Settings => ("open-settings", Settings, primary(",", false)),
}

fn primary(key: &str, shift: bool) -> Option<Binding> {
    Some(Binding {
        key: key.into(),
        modifiers: Modifiers {
            control: !cfg!(target_os = "macos"),
            platform: cfg!(target_os = "macos"),
            shift,
            ..Default::default()
        },
    })
}

fn tab(shift: bool) -> Option<Binding> {
    // Cmd+Tab is reserved by macOS for switching applications.
    Some(Binding {
        key: "tab".into(),
        modifiers: Modifiers {
            control: true,
            shift,
            ..Default::default()
        },
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Binding {
    key: String,
    #[serde(flatten)]
    modifiers: Modifiers,
}

impl Binding {
    pub(crate) fn from_event(event: &KeyDownEvent) -> Option<Self> {
        if event.prefer_character_input {
            return None;
        }
        Self {
            key: event.keystroke.key.to_ascii_lowercase(),
            modifiers: event.keystroke.modifiers,
        }
        .validated()
    }

    pub(crate) fn keystroke(&self) -> Keystroke {
        Keystroke {
            key: self.key.clone(),
            modifiers: self.modifiers,
            key_char: None,
        }
    }

    fn validated(self) -> Option<Self> {
        let mods = self.modifiers;
        let key = self.key.as_str();
        let function_key = matches!(
            key,
            "f1" | "f2" | "f3" | "f4" | "f5" | "f6" | "f7" | "f8" | "f9" | "f10" | "f11" | "f12"
        );
        let bare = !mods.control && !mods.alt && !mods.platform;
        let primary = crate::platform::primary_modifier(&mods)
            && if cfg!(target_os = "macos") {
                !mods.control
            } else {
                !mods.platform
            };
        let allowed = if key == "tab" {
            mods.control && !mods.alt && !mods.platform
        } else if function_key {
            bare || primary
        } else {
            // Keep typing, selection/editing and system keys out of the application map.
            primary
                && key.len() == 1
                && key.as_bytes()[0].is_ascii_graphic()
                && !matches!(key, "a" | "c" | "v" | "x" | "y" | "z")
                && !(cfg!(target_os = "macos") && matches!(key, "h" | "m" | "q"))
        };
        (allowed && !mods.function).then_some(self)
    }
}

#[derive(Clone)]
pub(crate) struct Shortcuts(BTreeMap<Command, Binding>);

impl Default for Shortcuts {
    fn default() -> Self {
        Self(
            Command::ALL
                .iter()
                .filter_map(|cmd| Some((*cmd, cmd.default_binding()?)))
                .collect(),
        )
    }
}

impl Shortcuts {
    pub(crate) fn binding(&self, command: Command) -> Option<&Binding> {
        self.0.get(&command)
    }

    pub(crate) fn command_for(&self, binding: &Binding) -> Option<Command> {
        self.0
            .iter()
            .find_map(|(cmd, value)| (binding == value).then_some(*cmd))
    }

    pub(crate) fn set(
        &mut self,
        command: Command,
        binding: Option<Binding>,
    ) -> Result<(), Command> {
        if let Some(binding) = binding {
            if let Some(other) = self.command_for(&binding).filter(|other| *other != command) {
                return Err(other);
            }
            self.0.insert(command, binding);
        } else {
            self.0.remove(&command);
        }
        Ok(())
    }

    pub(crate) fn from_json(contents: &str) -> Self {
        let Ok(values) = serde_json::from_str::<BTreeMap<String, serde_json::Value>>(contents)
        else {
            return Self::default();
        };
        let mut keys = Self::default();
        let mut custom = BTreeMap::new();
        for &cmd in Command::ALL {
            if let Some(value) = values.get(cmd.id()) {
                if value.is_null() {
                    keys.0.remove(&cmd);
                } else if let Ok(binding) = serde_json::from_value::<Binding>(value.clone()) {
                    if let Some(binding) = binding.validated() {
                        custom.insert(cmd, binding);
                        keys.0.remove(&cmd);
                    }
                }
            }
        }

        // Apply overrides together so swapped defaults round-trip. If an edited
        // file has conflicts, prefer inherited bindings; keep the first custom
        // owner otherwise. Rejected entries remain unbound rather than stealing a key.
        for (cmd, binding) in custom {
            let _ = keys.set(cmd, Some(binding));
        }
        keys
    }

    pub(crate) fn to_json(&self) -> serde_json::Result<String> {
        let overrides: BTreeMap<_, _> = Command::ALL
            .iter()
            .filter_map(|&cmd| {
                let binding = self.binding(cmd);
                (binding != cmd.default_binding().as_ref()).then_some((cmd.id(), binding))
            })
            .collect();
        serde_json::to_string_pretty(&overrides)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_defaults_are_valid_and_unique() {
        let shortcuts = Shortcuts::default();
        for (&command, binding) in &shortcuts.0 {
            assert!(binding.clone().validated().is_some(), "{command:?}");
            assert_eq!(shortcuts.command_for(binding), Some(command));
        }
        assert_eq!(shortcuts.to_json().unwrap(), "{}");
        assert_eq!(
            shortcuts.command_for(&primary("f", true).unwrap()),
            Some(Command::AddSelectionToFilters)
        );
    }

    #[test]
    fn conflict_does_not_overwrite_either_binding() {
        let mut shortcuts = Shortcuts::default();
        assert_eq!(
            shortcuts.set(Command::Open, primary("r", false)),
            Err(Command::Refresh)
        );
        assert_eq!(
            shortcuts.binding(Command::Open),
            primary("o", false).as_ref()
        );
        assert_eq!(
            shortcuts.binding(Command::Refresh),
            primary("r", false).as_ref()
        );
    }

    #[test]
    fn overrides_and_explicit_clear_round_trip_including_swapped_defaults() {
        let mut keys = Shortcuts::default();
        keys.set(Command::Open, None).unwrap();
        keys.set(Command::Refresh, primary("o", false)).unwrap();
        keys.set(Command::Open, primary("r", false)).unwrap();
        keys.set(Command::Search, None).unwrap();
        let json = keys.to_json().unwrap();
        assert!(json.contains(r#""search-log": null"#));
        assert_eq!(Shortcuts::from_json(&json).0, keys.0);
        keys.set(Command::Search, Command::Search.default_binding())
            .unwrap();
        assert!(!keys.to_json().unwrap().contains("search-log"));
    }

    #[test]
    fn ignores_character_input_and_reserves_editing_and_navigation() {
        for key in [
            "a",
            "c",
            "v",
            "x",
            "y",
            "z",
            "escape",
            "backspace",
            "left",
            "enter",
            "space",
        ] {
            assert!(primary(key, false).unwrap().validated().is_none(), "{key}");
        }
        let mut event = KeyDownEvent {
            keystroke: primary("f", false).unwrap().keystroke(),
            is_held: false,
            prefer_character_input: true,
        };
        assert!(Binding::from_event(&event).is_none());
        event.prefer_character_input = false;
        event.keystroke.key_char = Some("f".into());
        assert_eq!(Binding::from_event(&event), primary("f", false));
        event.keystroke.modifiers = Modifiers::default();
        assert!(Binding::from_event(&event).is_none());
    }

    #[test]
    fn malformed_entries_do_not_change_defaults_or_steal_keys() {
        let json = serde_json::json!({
            "open-log": {},
            "refresh-log": primary("o", false),
            "search-log": primary("v", false),
            "unknown-command": null,
        });
        let keys = Shortcuts::from_json(&json.to_string());
        assert_eq!(
            keys.binding(Command::Open),
            Command::Open.default_binding().as_ref()
        );
        assert!(keys.binding(Command::Refresh).is_none());
        assert_eq!(
            keys.binding(Command::Search),
            Command::Search.default_binding().as_ref()
        );
        assert_eq!(Shortcuts::from_json("broken").0, Shortcuts::default().0);
    }
}
