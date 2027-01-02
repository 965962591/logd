//! Non-modal desktop preferences, using the Kit's two-pane settings view.

use gpui::prelude::FluentBuilder as _;
use gpui::*;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::group_box::GroupBoxVariant;
use gpui_kit::component::kbd::Kbd;
use gpui_kit::component::link::Link;
use gpui_kit::component::setting::{
    SettingField, SettingGroup, SettingItem, SettingPage, Settings,
};
use gpui_kit::component::{
    h_flex, v_flex, Disableable as _, Icon, IconName, Sizable as _, ThemeMode,
};

use crate::app::{LogdApp, ShortcutEditError};
use crate::i18n::{text, Key, Language, LanguagePreference};
use crate::settings::InterfaceTextScale;
use crate::shortcuts::{Binding, Command};
use crate::theme::{self, ThemePreference, ThemePreferenceMode};
use crate::ui::title_bar;

const DEVELOPER: &str = "barry chen";
const GITHUB_REPOSITORY: &str = "https://github.com/965962591/logd";
const CONTACT_EMAIL: &str = "barrymchen@gmail.com";

pub(crate) struct SettingsWindow {
    app: WeakEntity<LogdApp>,
    main_window: AnyWindowHandle,
    title_language: Option<Language>,
    language_save_failed: bool,
    text_scale_save_failed: bool,
    theme_save_failed: bool,
    shortcut_focus: FocusHandle,
    recording: Option<Command>,
    shortcut_feedback: Option<(Command, ShortcutFeedback)>,
}

#[derive(Clone, Copy)]
enum ShortcutFeedback {
    Invalid,
    Conflict(Command),
    SaveFailed,
}

impl SettingsWindow {
    pub(crate) fn new(
        app: WeakEntity<LogdApp>,
        main_window: AnyWindowHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let shortcut_focus = cx.focus_handle();
        cx.on_blur(&shortcut_focus, window, |this, _, cx| {
            if this.recording.take().is_some() {
                this.shortcut_feedback = None;
                cx.notify();
            }
        })
        .detach();
        cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() && this.recording.is_some() {
                this.cancel_recording(window, cx);
            }
        })
        .detach();
        Self {
            app,
            main_window,
            title_language: None,
            language_save_failed: false,
            text_scale_save_failed: false,
            theme_save_failed: false,
            shortcut_focus,
            recording: None,
            shortcut_feedback: None,
        }
    }

    fn general_page(&self, app: &LogdApp, language: Language, cx: &Context<Self>) -> SettingPage {
        let owner = self.main_window;
        let preference = app.language_preference();
        let fuzzy_enabled = app.fuzzy_search_enabled();
        let text_scale = app.interface_text_scale();
        let language_app = self.app.clone();
        let fuzzy_app = self.app.clone();
        let scale_app = self.app.clone();
        let view = cx.weak_entity();
        let scale_view = view.clone();
        let language_options = LanguagePreference::ALL
            .into_iter()
            .map(|option| {
                (
                    option.as_str().into(),
                    text(option.label(), language).into(),
                )
            })
            .collect();
        let scale_options = InterfaceTextScale::ALL
            .into_iter()
            .map(|scale| (scale.as_str().into(), format!("{}%", scale.as_str()).into()))
            .collect();

        let options = SettingGroup::new()
            .item(
                SettingItem::new(
                    text(Key::Language, language),
                    SettingField::dropdown(
                        language_options,
                        move |_| preference.as_str().into(),
                        move |value, cx| {
                            let (Some(preference), Some(app)) =
                                (LanguagePreference::parse(&value), language_app.upgrade())
                            else {
                                return;
                            };
                            let failed = owner
                                .update(cx, |_, window, cx| {
                                    app.update(cx, |app, cx| {
                                        app.set_language_preference(preference, window, cx).is_err()
                                    })
                                })
                                .unwrap_or(true);
                            let _ = view.update(cx, |view, cx| {
                                if view.language_save_failed != failed {
                                    view.language_save_failed = failed;
                                    cx.notify();
                                }
                            });
                        },
                    ),
                )
                .description(text(Key::SettingsLanguageDescription, language)),
            )
            .item(
                SettingItem::new(
                    text(Key::SettingsInterfaceTextScale, language),
                    SettingField::dropdown(
                        scale_options,
                        move |_| text_scale.as_str().into(),
                        move |value, cx| {
                            let (Some(scale), Some(app)) =
                                (InterfaceTextScale::parse(&value), scale_app.upgrade())
                            else {
                                return;
                            };
                            let failed = app.update(cx, |app, cx| {
                                app.set_interface_text_scale(scale, cx).is_err()
                            });
                            let _ = scale_view.update(cx, |view, cx| {
                                view.text_scale_save_failed = failed;
                                cx.notify();
                            });
                        },
                    ),
                )
                .description(text(Key::SettingsInterfaceTextScaleDescription, language)),
            )
            .item(
                SettingItem::new(
                    text(Key::FuzzySearch, language),
                    SettingField::switch(
                        move |_| fuzzy_enabled,
                        move |enabled, cx| {
                            let _ = fuzzy_app
                                .update(cx, |app, cx| app.set_fuzzy_search_enabled(enabled, cx));
                        },
                    ),
                )
                .description(text(Key::SettingsFuzzyDescription, language)),
            );

        let mut page = SettingPage::new(text(Key::SettingsGeneral, language))
            .icon(Icon::new(IconName::Settings).with_size(px(14.)))
            .group(options);
        for (failed, message) in [
            (self.language_save_failed, Key::SettingsSaveFailed),
            (
                self.text_scale_save_failed,
                Key::SettingsInterfaceTextScaleSaveFailed,
            ),
        ] {
            if failed {
                page = page.group(SettingGroup::new().item(SettingItem::render(
                    move |_, _, cx| {
                        div()
                            .text_color(theme::palette(cx).danger)
                            .child(text(message, language))
                    },
                )));
            }
        }
        page
    }

    fn theme_edit<T: 'static>(
        &self,
        view: WeakEntity<Self>,
        edit: impl Fn(&mut ThemePreference, T) + 'static,
    ) -> impl Fn(T, &mut App) + 'static {
        let app = self.app.clone();
        move |value, cx| {
            let Ok(result) = app.update(cx, |app, cx| {
                app.edit_theme_preference(|preference| edit(preference, value), cx)
            }) else {
                return;
            };
            let failed = result.is_err();
            let _ = view.update(cx, |view, cx| {
                if view.theme_save_failed != failed {
                    view.theme_save_failed = failed;
                    cx.notify();
                }
            });
        }
    }

    fn appearance_page(
        &self,
        app: &LogdApp,
        language: Language,
        cx: &Context<Self>,
    ) -> SettingPage {
        let preference = app.theme_preference();
        let mode = preference.mode;
        let mode_options = ThemePreferenceMode::ALL
            .into_iter()
            .map(|option| {
                let label = match option {
                    ThemePreferenceMode::System => Key::FollowSystem,
                    ThemePreferenceMode::Light => Key::LightMode,
                    ThemePreferenceMode::Dark => Key::DarkMode,
                };
                (option.as_str().into(), text(label, language).into())
            })
            .collect();
        let mode = SettingItem::new(
            text(Key::Theme, language),
            SettingField::dropdown(
                mode_options,
                move |_| mode.as_str().into(),
                self.theme_edit(cx.weak_entity(), |preference, value: SharedString| {
                    if let Some(mode) = ThemePreferenceMode::parse(&value) {
                        preference.mode = mode;
                    }
                }),
            ),
        )
        .description(text(Key::SettingsThemeDescription, language));

        let themes = theme::available_themes(cx);
        let palette = |label, mode, selected: SharedString| {
            let options = themes
                .iter()
                .filter(|(_, candidate)| *candidate == mode)
                .map(|(name, _)| (name.clone(), name.clone()))
                .collect();
            SettingItem::new(
                text(label, language),
                SettingField::scrollable_dropdown(
                    options,
                    move |_| selected.clone(),
                    self.theme_edit(cx.weak_entity(), move |preference, value| {
                        preference.set_theme(mode, value)
                    }),
                ),
            )
        };
        let mut group = SettingGroup::new().items([
            mode,
            palette(Key::LightTheme, ThemeMode::Light, preference.light.clone()),
            palette(Key::DarkTheme, ThemeMode::Dark, preference.dark.clone()),
        ]);
        if self.theme_save_failed {
            group = group.item(SettingItem::render(move |_, _, cx| {
                div()
                    .text_color(theme::palette(cx).danger)
                    .child(text(Key::ThemeSaveFailed, language))
            }));
        }
        SettingPage::new(text(Key::SettingsAppearance, language))
            .icon(Icon::new(IconName::Palette).with_size(px(14.)))
            .group(group)
    }

    fn cancel_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.recording = None;
        self.shortcut_feedback = None;
        if self.shortcut_focus.is_focused(window) {
            window.blur(cx);
        }
        cx.notify();
    }

    fn edit_shortcut(
        &mut self,
        command: Command,
        binding: Option<Binding>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = self
            .app
            .update(cx, |app, cx| app.edit_shortcut(command, binding, cx));
        let feedback = match result {
            Ok(Ok(())) => {
                self.cancel_recording(window, cx);
                return;
            }
            Ok(Err(ShortcutEditError::Conflict(other))) => ShortcutFeedback::Conflict(other),
            _ => ShortcutFeedback::SaveFailed,
        };
        self.shortcut_feedback = Some((command, feedback));
        cx.notify();
    }

    fn record_shortcut(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(command) = self
            .recording
            .filter(|_| self.shortcut_focus.is_focused(window))
        else {
            return;
        };
        cx.stop_propagation();
        if event.is_held {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" => self.cancel_recording(window, cx),
            "backspace" | "delete" if !event.keystroke.modifiers.modified() => {
                self.edit_shortcut(command, None, window, cx);
            }
            "control" | "ctrl" | "shift" | "alt" | "platform" | "cmd" | "function" => {}
            _ => {
                if let Some(binding) = Binding::from_event(event) {
                    self.edit_shortcut(command, Some(binding), window, cx);
                } else {
                    self.shortcut_feedback = Some((command, ShortcutFeedback::Invalid));
                    cx.notify();
                }
            }
        }
    }

    fn shortcuts_page(&self, app: &LogdApp, language: Language, cx: &Context<Self>) -> SettingPage {
        let view = cx.weak_entity();
        let rows = Command::ALL.iter().map(|&command| {
            let binding = app.shortcut(command).cloned();
            let is_default = binding == command.default_binding();
            let recording = self.recording == Some(command);
            let focus = self.shortcut_focus.clone();
            let view = view.clone();
            let feedback = self
                .shortcut_feedback
                .filter(|(row, _)| *row == command)
                .map(|(_, error)| match error {
                    ShortcutFeedback::Invalid => text(Key::ShortcutInvalid, language).to_owned(),
                    ShortcutFeedback::SaveFailed => {
                        text(Key::ShortcutSaveFailed, language).to_owned()
                    }
                    ShortcutFeedback::Conflict(other) => text(Key::ShortcutConflict, language)
                        .replace("{command}", text(other.label(), language)),
                });
            SettingItem::render(move |_, _, cx| {
                let palette = theme::palette(cx);
                let label = text(command.label(), language);
                let change = view.clone();
                let reset = view.clone();
                let capture = view.clone();
                let id = command as usize;
                let change_label = text(Key::ShortcutChange, language);
                let reset_label = text(Key::ShortcutReset, language);
                let field = if recording {
                    div()
                        .child(text(Key::ShortcutPressKeys, language))
                        .into_any_element()
                } else if let Some(binding) = &binding {
                    Kbd::new(binding.keystroke())
                        .appearance(false)
                        .into_any_element()
                } else {
                    div()
                        .text_color(palette.muted)
                        .child(text(Key::ShortcutUnassigned, language))
                        .into_any_element()
                };
                div()
                    .id(("shortcut-row", id))
                    .when(recording, |row| {
                        row.track_focus(&focus)
                            .capture_key_down(move |event, window, cx| {
                                let _ = capture
                                    .update(cx, |view, cx| view.record_shortcut(event, window, cx));
                            })
                    })
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                h_flex()
                                    .w_full()
                                    .justify_between()
                                    .flex_wrap()
                                    .gap_2()
                                    .text_sm()
                                    .child(div().child(label))
                                    .child(
                                        h_flex()
                                            .gap_1()
                                            .items_center()
                                            .child(
                                                Button::new(("edit", id))
                                                    .outline()
                                                    .small()
                                                    .min_w(px(112.))
                                                    .when(recording, |button| button.primary())
                                                    .accessibility_label(format!(
                                                        "{change_label}: {label}"
                                                    ))
                                                    .tooltip(change_label)
                                                    .child(field)
                                                    .on_click(move |_, window, cx| {
                                                        let _ = change.update(cx, |view, cx| {
                                                            view.recording = Some(command);
                                                            view.shortcut_feedback = None;
                                                            window.focus(&view.shortcut_focus, cx);
                                                            cx.notify();
                                                        });
                                                    }),
                                            )
                                            .child(
                                                Button::new(("reset", id))
                                                    .ghost()
                                                    .small()
                                                    .child(
                                                        Icon::new(IconName::RotateCw)
                                                            .with_size(px(12.)),
                                                    )
                                                    .accessibility_label(format!(
                                                        "{reset_label}: {label}"
                                                    ))
                                                    .tooltip(reset_label)
                                                    .disabled(is_default)
                                                    .on_click(move |_, window, cx| {
                                                        let _ = reset.update(cx, |view, cx| {
                                                            view.cancel_recording(window, cx);
                                                            view.edit_shortcut(
                                                                command,
                                                                command.default_binding(),
                                                                window,
                                                                cx,
                                                            );
                                                        });
                                                    }),
                                            ),
                                    ),
                            )
                            .when_some(feedback.clone(), |card, message| {
                                card.child(
                                    div().text_sm().text_color(palette.danger).child(message),
                                )
                            }),
                    )
            })
        });
        SettingPage::new(text(Key::SettingsShortcuts, language))
            .icon(Icon::new(IconName::SquareTerminal).with_size(px(14.)))
            .description(text(Key::ShortcutHelp, language))
            .group(SettingGroup::new().items(rows))
    }

    fn about_page(&self, language: Language) -> SettingPage {
        let app = self.app.clone();
        SettingPage::new(text(Key::About, language))
            .icon(Icon::new(IconName::Info).with_size(px(14.)))
            .group(SettingGroup::new().title("logd").items([
                SettingItem::new(
                    text(Key::Version, language),
                    SettingField::render(|_, _, _| div().child(env!("CARGO_PKG_VERSION"))),
                ),
                SettingItem::new(
                    text(Key::Developer, language),
                    SettingField::render(|_, _, _| div().child(DEVELOPER)),
                ),
                SettingItem::new(
                    text(Key::GitHubRepository, language),
                    SettingField::render(|_, _, _| {
                        Link::new("settings-github")
                            .href(GITHUB_REPOSITORY)
                            .child("GitHub")
                    }),
                ),
                SettingItem::new(
                    text(Key::Email, language),
                    SettingField::render(|_, _, _| {
                        Link::new("settings-contact-email")
                            .href(format!("mailto:{CONTACT_EMAIL}"))
                            .child(CONTACT_EMAIL)
                    }),
                ),
            ]))
            .group(
                SettingGroup::new()
                    .title(text(Key::SettingsUpdates, language))
                    .item(SettingItem::render(move |_, _, cx| {
                        app.upgrade()
                            .map(|app| app.read(cx).settings_update_controls())
                            .unwrap_or_else(|| div().into_any_element())
                    })),
            )
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(app) = self.app.upgrade() else {
            return div().into_any_element();
        };
        let app = app.read(cx);
        let language = app.language();
        let sidebar_min = px(144.) * app.interface_text_scale().factor().max(1.);
        let title = text(Key::Settings, language);
        if self.title_language != Some(language) {
            self.title_language = Some(language);
            window.set_window_title(title);
        }
        let palette = theme::palette(cx);
        let header = title_bar::render(
            h_flex()
                .pl_3()
                .gap_2()
                .items_center()
                .h_full()
                .child(Icon::new(IconName::Settings).with_size(px(14.)))
                .child(title)
                .into_any_element(),
            div().into_any_element(),
            div().into_any_element(),
            window,
            language,
            cx,
            |window, _| window.remove_window(),
        );
        v_flex()
            .size_full()
            .bg(palette.background)
            .text_color(palette.foreground)
            .child(header)
            .child(
                div().flex_1().min_h_0().w_full().child(
                    Settings::new("logd-settings")
                        .searchable(false)
                        .sidebar_width(px(208.))
                        .sidebar_size_range(sidebar_min..px(240.))
                        .with_group_variant(GroupBoxVariant::Outline)
                        .pages([
                            self.general_page(app, language, cx),
                            self.appearance_page(app, language, cx),
                            self.shortcuts_page(app, language, cx),
                            self.about_page(language),
                        ]),
                ),
            )
            .into_any_element()
    }
}
