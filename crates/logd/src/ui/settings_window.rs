//! Non-modal desktop preferences, using the Kit's two-pane settings view.

use gpui::*;
use gpui_kit::component::group_box::GroupBoxVariant;
use gpui_kit::component::link::Link;
use gpui_kit::component::setting::{
    SettingField, SettingGroup, SettingItem, SettingPage, Settings,
};
use gpui_kit::component::{h_flex, v_flex, Icon, IconName, Sizable as _, ThemeMode};

use crate::app::LogdApp;
use crate::i18n::{text, Key, Language, LanguagePreference};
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
    theme_save_failed: bool,
}

impl SettingsWindow {
    pub(crate) fn new(app: WeakEntity<LogdApp>, main_window: AnyWindowHandle) -> Self {
        Self {
            app,
            main_window,
            title_language: None,
            language_save_failed: false,
            theme_save_failed: false,
        }
    }

    fn general_page(&self, app: &LogdApp, language: Language, cx: &Context<Self>) -> SettingPage {
        let owner = self.main_window;
        let preference = app.language_preference();
        let fuzzy_enabled = app.fuzzy_search_enabled();
        let language_app = self.app.clone();
        let fuzzy_app = self.app.clone();
        let view = cx.weak_entity();
        let language_options = LanguagePreference::ALL
            .into_iter()
            .map(|option| {
                (
                    option.as_str().into(),
                    text(option.label(), language).into(),
                )
            })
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

        let page = SettingPage::new(text(Key::SettingsGeneral, language))
            .icon(IconName::Settings)
            .group(options);
        if self.language_save_failed {
            page.group(
                SettingGroup::new().item(SettingItem::render(move |_, _, cx| {
                    div()
                        .text_color(theme::palette(cx).danger)
                        .child(text(Key::SettingsSaveFailed, language))
                })),
            )
        } else {
            page
        }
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
            .icon(IconName::Palette)
            .group(group)
    }

    fn about_page(&self, language: Language) -> SettingPage {
        let app = self.app.clone();
        SettingPage::new(text(Key::About, language))
            .icon(IconName::Info)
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
                .child(Icon::new(IconName::Settings).small())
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
                        .sidebar_width(px(190.))
                        .sidebar_size_range(px(144.)..px(240.))
                        .with_group_variant(GroupBoxVariant::Outline)
                        .pages([
                            self.general_page(app, language, cx),
                            self.appearance_page(app, language, cx),
                            self.about_page(language),
                        ]),
                ),
            )
            .into_any_element()
    }
}
