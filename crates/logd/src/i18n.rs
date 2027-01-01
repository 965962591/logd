//! Minimal localisation for the desktop shell.
//!
//! The application deliberately keeps translations in code so the binary has
//! no runtime network or resource lookup requirement. The TOML files in
//! `locales/` mirror this table for translators and packaging tools.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    ZhCn,
    EnUs,
}

impl Language {
    pub fn from_env() -> Self {
        Self::from_environment(
            std::env::var("LOGD_LANG").ok().as_deref(),
            std::env::var("LANG").ok().as_deref(),
        )
    }

    fn from_environment(logd_lang: Option<&str>, lang: Option<&str>) -> Self {
        let language = |locale: &str| {
            let prefix = locale.trim().split(['-', '_', '.', '@']).next()?;
            if prefix.eq_ignore_ascii_case("en") {
                Some(Self::EnUs)
            } else if prefix.eq_ignore_ascii_case("zh") {
                Some(Self::ZhCn)
            } else {
                None
            }
        };
        logd_lang
            .and_then(language)
            .or_else(|| lang.and_then(language))
            .unwrap_or(Self::ZhCn)
    }

    pub(crate) fn component_locale(self) -> &'static str {
        match self {
            Self::ZhCn => "zh-CN",
            Self::EnUs => "en",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LanguagePreference {
    #[default]
    System,
    ZhCn,
    EnUs,
}

impl LanguagePreference {
    pub(crate) const ALL: [Self; 3] = [Self::System, Self::ZhCn, Self::EnUs];

    pub(crate) fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|preference| preference.as_str().eq_ignore_ascii_case(value.trim()))
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::ZhCn => "zh-CN",
            Self::EnUs => "en-US",
        }
    }

    pub(crate) fn label(self) -> Key {
        match self {
            Self::System => Key::FollowSystem,
            Self::ZhCn => Key::Chinese,
            Self::EnUs => Key::English,
        }
    }

    pub(crate) fn resolve(self) -> Language {
        self.resolve_with(Language::from_env)
    }

    fn resolve_with(self, system: impl FnOnce() -> Language) -> Language {
        match self {
            Self::System => system(),
            Self::ZhCn => Language::ZhCn,
            Self::EnUs => Language::EnUs,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Key {
    File,
    Open,
    Refresh,
    Export,
    RecentFiles,
    View,
    ShowAll,
    ShowOnlyFiltered,
    StartLiveCapture,
    StopLiveCapture,
    ShowFilters,
    HideFilters,
    Filters,
    About,
    Settings,
    SettingsGeneral,
    SettingsAppearance,
    SettingsShortcuts,
    ShortcutHelp,
    ShortcutPressKeys,
    ShortcutUnassigned,
    ShortcutChange,
    ShortcutReset,
    ShortcutInvalid,
    ShortcutConflict,
    ShortcutSaveFailed,
    OpenLog,
    EditFilterShortcut,
    SelectionToFilterShortcut,
    ToggleFilters,
    ToggleSearchResults,
    NextTab,
    PreviousTab,
    FollowSystem,
    SettingsLanguageDescription,
    SettingsFuzzyDescription,
    SettingsThemeDescription,
    ThemeSaveFailed,
    SettingsUpdates,
    SettingsSaveFailed,
    Developer,
    Version,
    GitHubRepository,
    Email,
    CheckForUpdates,
    InstallUpdate,
    RestartUpdate,
    UpdateIdle,
    CheckingForUpdates,
    UpdateAvailable,
    DownloadingUpdate,
    UpdateReady,
    AlreadyUpToDate,
    UpdateFailed,
    Restarting,
    AddFilter,
    AddSelectionToFilters,
    FilterAlreadyExists,
    FilterAlreadyExistsDetail,
    EditFilter,
    DuplicateFilter,
    DeleteFilter,
    SaveFilter,
    SaveEditedCopy,
    UnsavedFilters,
    UnsavedFiltersDetail,
    DontSave,
    ImportFilters,
    FuzzySearch,
    OpenSearch,
    SearchPlaceholder,
    SearchHistory,
    NoSearchHistory,
    ClearSearchHistory,
    ClearRecentFiles,
    ClearLiveLogHistory,
    FilterTextPlaceholder,
    FilterDescriptionPlaceholder,
    FilterGroupPlaceholder,
    FilterExistingGroups,
    Ungrouped,
    RenameFilterGroup,
    FilterGroupNameEmpty,
    FilterGroupNameExists,
    DragFilterGroup,
    ForegroundColor,
    BackgroundColor,
    ResetForegroundColor,
    ResetBackgroundColor,
    FilterScope,
    FilterCurrentFile,
    FilterAllFiles,
    FilterEnabled,
    SelectAll,
    FilterExcluding,
    FilterHighlightLine,
    FilterHighlightRange,
    FilterHighlightCapture,
    FilterHighlightNumbers,
    FilterNumberOrdinalsPlaceholder,
    FilterNumberOrdinalsInvalid,
    FilterCaptureGroupPlaceholder,
    FilterCaptureGroupMissing,
    FilterCaptureGroupCount,
    FilterRegexInvalid,
    FilterBold,
    FilterFontSize,
    FilterRegex,
    FilterCaseSensitive,
    FilterMatchCount,
    PreviousFilterMatch,
    NextFilterMatch,
    FilterPanel,
    SearchResults,
    ShowSearchResults,
    HideSearchResults,
    RegexTable,
    LogTemplates,
    TemplateStart,
    TemplateNeedFile,
    TemplateIdle,
    TemplateRunning,
    TemplateCancelled,
    TemplateFailed,
    TemplateNoMatches,
    TemplateCoverage,
    TemplateOnlyFilters,
    TemplateFrequencyFloor,
    TemplateNoRepeats,
    TemplateViewHits,
    TemplateBack,
    TemplatePreviousHit,
    TemplateNextHit,
    TemplatePreviousPage,
    TemplateNextPage,
    TemplateHitPosition,
    TemplateHitsLoading,
    TemplateHitsFailed,
    TemplateTag,
    TemplatePattern,
    TemplateCount,
    TemplateShare,
    TemplateFirst,
    TemplateLast,
    TemplateSampleHint,
    TemplateNoTag,
    ShowRegexTable,
    HideRegexTable,
    Marks,
    ShowMarks,
    HideMarks,
    ToggleMark,
    Unmark,
    NoMarkedLines,
    RegexTablePlaceholder,
    RegexTableRangePlaceholder,
    RegexViewTable,
    RegexViewChart,
    RegexRangeInvalid,
    RegexTableWaitingForIndex,
    RegexTableParsing,
    RegexTablePrompt,
    RegexTableNoMatches,
    RegexChartNeedsRegex,
    RegexChartNeedsValue,
    RegexChartLine,
    RegexChartBar,
    RegexChartAuto,
    RegexChartSourceLine,
    RegexChartLineAt,
    RegexChartKeyFilter,
    RegexChartPreparing,
    RegexChartEmpty,
    RegexChartDrawn,
    RegexChartSkipped,
    RegexChartTooManyBars,
    SearchResultsPrompt,
    NoSearchResults,
    SearchInProgress,
    Files,
    NoFilters,
    Ready,
    Language,
    Chinese,
    English,
    Theme,
    LightMode,
    DarkMode,
    LightTheme,
    DarkTheme,
    Encoding,
    Close,
    Minimize,
    Maximize,
    Restore,
    Copy,
    ExpandSelectedResultContext,
    CollapseResultContext,
    FoldLogRows,
    UnfoldLogRows,
    RefoldLogRows,
    CancelLogFold,
    Cancel,
    NoRecentFiles,
    Lines,
    Line,
    Matches,
    Indexing,
    Filtering,
    Cache,
    CloseTab,
    CloseTabsBefore,
    CloseTabsAfter,
    CloseAllTabs,
}

pub fn text_args(
    key: Key,
    lang: Language,
    args: impl IntoIterator<Item = (&'static str, u64)>,
) -> String {
    args.into_iter()
        .fold(text(key, lang).to_owned(), |message, (name, value)| {
            message.replace(&format!("{{{name}}}"), &value.to_string())
        })
}

pub fn text(key: Key, lang: Language) -> &'static str {
    match (key, lang) {
        (Key::File, Language::ZhCn) => "文件",
        (Key::File, Language::EnUs) => "File",
        (Key::Open, Language::ZhCn) => "打开",
        (Key::Open, Language::EnUs) => "Open",
        (Key::Refresh, Language::ZhCn) => "刷新",
        (Key::Refresh, Language::EnUs) => "Refresh",
        (Key::Export, Language::ZhCn) => "导出",
        (Key::Export, Language::EnUs) => "Export",
        (Key::RecentFiles, Language::ZhCn) => "最近文件",
        (Key::RecentFiles, Language::EnUs) => "Recent Files",
        (Key::View, Language::ZhCn) => "视图",
        (Key::View, Language::EnUs) => "View",
        (Key::ShowAll, Language::ZhCn) => "显示全部",
        (Key::ShowAll, Language::EnUs) => "Show All",
        (Key::ShowOnlyFiltered, Language::ZhCn) => "仅显示过滤",
        (Key::ShowOnlyFiltered, Language::EnUs) => "Show Only Filtered",
        (Key::StartLiveCapture, Language::ZhCn) => "开始 ADB 实时日志采集",
        (Key::StartLiveCapture, Language::EnUs) => "Start ADB logcat capture",
        (Key::StopLiveCapture, Language::ZhCn) => "停止 ADB 实时日志采集",
        (Key::StopLiveCapture, Language::EnUs) => "Stop ADB logcat capture",
        (Key::ShowFilters, Language::ZhCn) => "显示过滤器",
        (Key::ShowFilters, Language::EnUs) => "Show Filters",
        (Key::HideFilters, Language::ZhCn) => "隐藏过滤器",
        (Key::HideFilters, Language::EnUs) => "Hide Filters",
        (Key::Filters, Language::ZhCn) => "过滤器",
        (Key::Filters, Language::EnUs) => "Filters",
        (Key::About, Language::ZhCn) => "关于",
        (Key::About, Language::EnUs) => "About",
        (Key::Settings, Language::ZhCn) => "设置",
        (Key::Settings, Language::EnUs) => "Settings",
        (Key::SettingsGeneral, Language::ZhCn) => "通用",
        (Key::SettingsGeneral, Language::EnUs) => "General",
        (Key::SettingsAppearance, Language::ZhCn) => "外观",
        (Key::SettingsAppearance, Language::EnUs) => "Appearance",
        (Key::SettingsShortcuts, Language::ZhCn) => "快捷键",
        (Key::SettingsShortcuts, Language::EnUs) => "Keyboard Shortcuts",
        (Key::ShortcutHelp, Language::ZhCn) => "点击键位开始录制，Esc 取消，Backspace 清除。快捷键仅在主窗口生效。",
        (Key::ShortcutHelp, Language::EnUs) => "Click a key binding to record. Esc cancels; Backspace clears. Shortcuts only work in the focused main window.",
        (Key::ShortcutPressKeys, Language::ZhCn) => "请按键…",
        (Key::ShortcutPressKeys, Language::EnUs) => "Press keys…",
        (Key::ShortcutUnassigned, Language::ZhCn) => "未绑定",
        (Key::ShortcutUnassigned, Language::EnUs) => "Unassigned",
        (Key::ShortcutChange, Language::ZhCn) => "录制快捷键",
        (Key::ShortcutChange, Language::EnUs) => "Record shortcut",
        (Key::ShortcutReset, Language::ZhCn) => "恢复默认",
        (Key::ShortcutReset, Language::EnUs) => "Restore Default",
        (Key::ShortcutInvalid, Language::ZhCn) => "此按键不可绑定。请使用 Ctrl／⌘ 组合键或 F1–F12；基础编辑键保持原样。",
        (Key::ShortcutInvalid, Language::EnUs) => "This key is reserved. Use a Ctrl/⌘ combination or F1–F12; basic editing keys cannot be reassigned.",
        (Key::ShortcutConflict, Language::ZhCn) => "此快捷键已分配给「{command}」，原绑定未更改。",
        (Key::ShortcutConflict, Language::EnUs) => "This shortcut is assigned to “{command}”. No bindings were changed.",
        (Key::ShortcutSaveFailed, Language::ZhCn) => "无法保存快捷键。请确认程序目录可写。",
        (Key::ShortcutSaveFailed, Language::EnUs) => "Could not save shortcuts. Check that the app folder is writable.",
        (Key::OpenLog, Language::ZhCn) => "打开日志",
        (Key::OpenLog, Language::EnUs) => "Open Log",
        (Key::EditFilterShortcut, Language::ZhCn) => "编辑过滤器",
        (Key::EditFilterShortcut, Language::EnUs) => "Edit Filter",
        (Key::SelectionToFilterShortcut, Language::ZhCn) => "将选中内容添加到过滤器",
        (Key::SelectionToFilterShortcut, Language::EnUs) => "Add Selection to Filters",
        (Key::ToggleFilters, Language::ZhCn) => "显示／隐藏过滤器",
        (Key::ToggleFilters, Language::EnUs) => "Toggle Filters",
        (Key::ToggleSearchResults, Language::ZhCn) => "显示／隐藏搜索结果",
        (Key::ToggleSearchResults, Language::EnUs) => "Toggle Search Results",
        (Key::NextTab, Language::ZhCn) => "下一个标签页",
        (Key::NextTab, Language::EnUs) => "Next Tab",
        (Key::PreviousTab, Language::ZhCn) => "上一个标签页",
        (Key::PreviousTab, Language::EnUs) => "Previous Tab",
        (Key::FollowSystem, Language::ZhCn) => "跟随系统",
        (Key::FollowSystem, Language::EnUs) => "Follow system",
        (Key::SettingsLanguageDescription, Language::ZhCn) => "选择界面的显示语言，切换后立即生效。",
        (Key::SettingsLanguageDescription, Language::EnUs) => "Switch the interface language instantly.",
        (Key::SettingsFuzzyDescription, Language::ZhCn) => "搜索关键字时也匹配相近的文本。",
        (Key::SettingsFuzzyDescription, Language::EnUs) => "Match similar text in keyword searches.",
        (Key::SettingsThemeDescription, Language::ZhCn) => "跟随系统切换深浅色，也可固定使用一种模式。",
        (Key::SettingsThemeDescription, Language::EnUs) => "Follow the system or keep the app light or dark.",
        (Key::ThemeSaveFailed, Language::ZhCn) => "无法保存主题设置，请检查程序目录是否可写。",
        (Key::ThemeSaveFailed, Language::EnUs) => "Could not save the theme settings. Check that the app folder is writable.",
        (Key::SettingsUpdates, Language::ZhCn) => "软件更新",
        (Key::SettingsUpdates, Language::EnUs) => "Software Update",
        (Key::SettingsSaveFailed, Language::ZhCn) => "无法保存语言设置，请检查程序目录是否可写。",
        (Key::SettingsSaveFailed, Language::EnUs) => "Could not save the language setting. Check that the app folder is writable.",
        (Key::Developer, Language::ZhCn) => "开发者",
        (Key::Developer, Language::EnUs) => "Developer",
        (Key::Version, Language::ZhCn) => "版本",
        (Key::Version, Language::EnUs) => "Version",
        (Key::GitHubRepository, Language::ZhCn) => "GitHub 仓库",
        (Key::GitHubRepository, Language::EnUs) => "GitHub Repository",
        (Key::Email, Language::ZhCn) => "邮箱",
        (Key::Email, Language::EnUs) => "Email",
        (Key::CheckForUpdates, Language::ZhCn) => "检查更新",
        (Key::CheckForUpdates, Language::EnUs) => "Check for Updates",
        (Key::InstallUpdate, Language::ZhCn) => "更新",
        (Key::InstallUpdate, Language::EnUs) => "Update",
        (Key::RestartUpdate, Language::ZhCn) => "重启更新",
        (Key::RestartUpdate, Language::EnUs) => "Restart to Update",
        (Key::UpdateIdle, Language::ZhCn) => "可手动检查是否有新版本",
        (Key::UpdateIdle, Language::EnUs) => "Check manually for a new version",
        (Key::CheckingForUpdates, Language::ZhCn) => "正在检查更新...",
        (Key::CheckingForUpdates, Language::EnUs) => "Checking for updates...",
        (Key::UpdateAvailable, Language::ZhCn) => "发现新版本",
        (Key::UpdateAvailable, Language::EnUs) => "New version available",
        (Key::DownloadingUpdate, Language::ZhCn) => "正在下载",
        (Key::DownloadingUpdate, Language::EnUs) => "Downloading",
        (Key::UpdateReady, Language::ZhCn) => "下载完成，重启后安装更新。",
        (Key::UpdateReady, Language::EnUs) => "Download complete. Restart to install the update.",
        (Key::AlreadyUpToDate, Language::ZhCn) => "当前已是最新版本",
        (Key::AlreadyUpToDate, Language::EnUs) => "You are up to date",
        (Key::UpdateFailed, Language::ZhCn) => "更新失败",
        (Key::UpdateFailed, Language::EnUs) => "Update failed",
        (Key::Restarting, Language::ZhCn) => "下载完成，正在重启...",
        (Key::Restarting, Language::EnUs) => "Download complete. Restarting...",
        (Key::AddFilter, Language::ZhCn) => "新增过滤器",
        (Key::AddFilter, Language::EnUs) => "Add Filter",
        (Key::AddSelectionToFilters, Language::ZhCn) => "添加到过滤器",
        (Key::AddSelectionToFilters, Language::EnUs) => "Add to Filters",
        (Key::FilterAlreadyExists, Language::ZhCn) => "过滤器已存在",
        (Key::FilterAlreadyExists, Language::EnUs) => "Filter already exists",
        (Key::FilterAlreadyExistsDetail, Language::ZhCn) => {
            "已有使用相同关键词的过滤器，未重复添加。"
        }
        (Key::FilterAlreadyExistsDetail, Language::EnUs) => {
            "A filter already uses this keyword. No duplicate was added."
        }
        (Key::EditFilter, Language::ZhCn) => "编辑",
        (Key::EditFilter, Language::EnUs) => "Edit",
        (Key::DuplicateFilter, Language::ZhCn) => "创建副本",
        (Key::DuplicateFilter, Language::EnUs) => "Duplicate filter",
        (Key::DeleteFilter, Language::ZhCn) => "删除",
        (Key::DeleteFilter, Language::EnUs) => "Delete",
        (Key::SaveFilter, Language::ZhCn) => "保存过滤器",
        (Key::SaveFilter, Language::EnUs) => "Save Filters",
        (Key::SaveEditedCopy, Language::ZhCn) => "保存编辑副本",
        (Key::SaveEditedCopy, Language::EnUs) => "Save Edited Copy",
        (Key::UnsavedFilters, Language::ZhCn) => "过滤器尚未保存",
        (Key::UnsavedFilters, Language::EnUs) => "Unsaved filters",
        (Key::UnsavedFiltersDetail, Language::ZhCn) => "是否在关闭程序前保存过滤器修改？",
        (Key::UnsavedFiltersDetail, Language::EnUs) => "Save filter changes before closing?",
        (Key::DontSave, Language::ZhCn) => "不保存",
        (Key::DontSave, Language::EnUs) => "Don't Save",
        (Key::ImportFilters, Language::ZhCn) => "导入 .logd / .tat 过滤器",
        (Key::ImportFilters, Language::EnUs) => "Import .logd / .tat Filters",
        (Key::FuzzySearch, Language::ZhCn) => "模糊搜索",
        (Key::FuzzySearch, Language::EnUs) => "Fuzzy Search",
        (Key::OpenSearch, Language::ZhCn) => "搜索日志",
        (Key::OpenSearch, Language::EnUs) => "Search logs",
        (Key::SearchPlaceholder, Language::ZhCn) => "& 同时满足，| 任一满足",
        (Key::SearchPlaceholder, Language::EnUs) => "& means AND, | means OR",
        (Key::SearchHistory, Language::ZhCn) => "搜索历史",
        (Key::SearchHistory, Language::EnUs) => "Search history",
        (Key::NoSearchHistory, Language::ZhCn) => "暂无搜索历史",
        (Key::NoSearchHistory, Language::EnUs) => "No search history",
        (Key::ClearSearchHistory, Language::ZhCn) => "清空搜索历史",
        (Key::ClearSearchHistory, Language::EnUs) => "Clear search history",
        (Key::ClearRecentFiles, Language::ZhCn) => "清空最近文件",
        (Key::ClearRecentFiles, Language::EnUs) => "Clear recent files",
        (Key::ClearLiveLogHistory, Language::ZhCn) => "清除历史实时 Log",
        (Key::ClearLiveLogHistory, Language::EnUs) => "Clear Live Log History",
        (Key::FilterTextPlaceholder, Language::ZhCn) => "过滤关键字（必填）",
        (Key::FilterTextPlaceholder, Language::EnUs) => "Filter keyword (required)",
        (Key::FilterDescriptionPlaceholder, Language::ZhCn) => "描述（可选）",
        (Key::FilterDescriptionPlaceholder, Language::EnUs) => "Description (optional)",
        (Key::FilterGroupPlaceholder, Language::ZhCn) => "分组（可选）",
        (Key::FilterGroupPlaceholder, Language::EnUs) => "Group (optional)",
        (Key::FilterExistingGroups, Language::ZhCn) => "已有分组（点击选用）",
        (Key::FilterExistingGroups, Language::EnUs) => "Existing groups (click to use)",
        (Key::Ungrouped, Language::ZhCn) => "未分组",
        (Key::Ungrouped, Language::EnUs) => "Ungrouped",
        (Key::RenameFilterGroup, Language::ZhCn) => "编辑分组名",
        (Key::RenameFilterGroup, Language::EnUs) => "Rename group",
        (Key::FilterGroupNameEmpty, Language::ZhCn) => "分组名不能为空",
        (Key::FilterGroupNameEmpty, Language::EnUs) => "Group name cannot be empty",
        (Key::FilterGroupNameExists, Language::ZhCn) => "分组名已存在",
        (Key::FilterGroupNameExists, Language::EnUs) => "Group name already exists",
        (Key::DragFilterGroup, Language::ZhCn) => "拖动调整分组显示顺序",
        (Key::DragFilterGroup, Language::EnUs) => "Drag to change the group display order",
        (Key::ForegroundColor, Language::ZhCn) => "字体颜色",
        (Key::ForegroundColor, Language::EnUs) => "Text color",
        (Key::BackgroundColor, Language::ZhCn) => "背景颜色",
        (Key::BackgroundColor, Language::EnUs) => "Background color",
        (Key::ResetForegroundColor, Language::ZhCn) => "重置字体颜色",
        (Key::ResetForegroundColor, Language::EnUs) => "Reset text color",
        (Key::ResetBackgroundColor, Language::ZhCn) => "重置背景颜色",
        (Key::ResetBackgroundColor, Language::EnUs) => "Reset background color",
        (Key::FilterScope, Language::ZhCn) => "搜索范围",
        (Key::FilterScope, Language::EnUs) => "Search scope",
        (Key::FilterCurrentFile, Language::ZhCn) => "当前文件",
        (Key::FilterCurrentFile, Language::EnUs) => "Current file",
        (Key::FilterAllFiles, Language::ZhCn) => "所有文件",
        (Key::FilterAllFiles, Language::EnUs) => "All files",
        (Key::FilterEnabled, Language::ZhCn) => "启用过滤器",
        (Key::FilterEnabled, Language::EnUs) => "Enable filter",
        (Key::SelectAll, Language::ZhCn) => "全选",
        (Key::SelectAll, Language::EnUs) => "Select all",
        (Key::FilterExcluding, Language::ZhCn) => "排除匹配项",
        (Key::FilterExcluding, Language::EnUs) => "Exclude matches",
        (Key::FilterHighlightLine, Language::ZhCn) => "整行高亮",
        (Key::FilterHighlightLine, Language::EnUs) => "Highlight whole line",
        (Key::FilterHighlightRange, Language::ZhCn) => "高亮范围",
        (Key::FilterHighlightRange, Language::EnUs) => "Highlight range",
        (Key::FilterHighlightCapture, Language::ZhCn) => "捕获组",
        (Key::FilterHighlightCapture, Language::EnUs) => "Capture groups",
        (Key::FilterHighlightNumbers, Language::ZhCn) => "匹配内数值",
        (Key::FilterHighlightNumbers, Language::EnUs) => "Numbers within match",
        (Key::FilterNumberOrdinalsPlaceholder, Language::ZhCn) => "数值序号，如 1,3 或 1 3（无需括号）",
        (Key::FilterNumberOrdinalsPlaceholder, Language::EnUs) => "Number positions, e.g. 1,3 or 1 3",
        (Key::FilterNumberOrdinalsInvalid, Language::ZhCn) => "请输入从 1 开始的数值序号，用逗号或空格分隔，例如 1,3。",
        (Key::FilterNumberOrdinalsInvalid, Language::EnUs) => "Enter positive number positions separated by commas or spaces, e.g. 1,3.",
        (Key::FilterCaptureGroupPlaceholder, Language::ZhCn) => "捕获组，如 1,3 或 1 3（留空：默认）",
        (Key::FilterCaptureGroupPlaceholder, Language::EnUs) => "Groups, e.g. 1,3 or 1 3 (blank: default)",
        (Key::FilterCaptureGroupMissing, Language::ZhCn) => "捕获组不存在或列表格式有误。请填写从 1 开始的编号或组名，用逗号或空格分隔。",
        (Key::FilterCaptureGroupMissing, Language::EnUs) => "Unknown group or invalid list. Use group numbers (starting at 1) or names, separated by commas or spaces.",
        (Key::FilterCaptureGroupCount, Language::ZhCn) => "当前正则有 {count} 个捕获组",
        (Key::FilterCaptureGroupCount, Language::EnUs) => "The current regex has {count} capture groups",
        (Key::FilterRegexInvalid, Language::ZhCn) => "正则表达式无效",
        (Key::FilterRegexInvalid, Language::EnUs) => "Invalid regular expression",
        (Key::FilterBold, Language::ZhCn) => "加粗",
        (Key::FilterBold, Language::EnUs) => "Bold",
        (Key::FilterFontSize, Language::ZhCn) => "字体大小",
        (Key::FilterFontSize, Language::EnUs) => "Font size",
        (Key::FilterRegex, Language::ZhCn) => "使用正则表达式",
        (Key::FilterRegex, Language::EnUs) => "Use regular expression",
        (Key::FilterCaseSensitive, Language::ZhCn) => "区分大小写",
        (Key::FilterCaseSensitive, Language::EnUs) => "Match case",
        (Key::FilterMatchCount, Language::ZhCn) => {
            "当前文件命中行数。点击切换总数或当前序号 / 总数。"
        }
        (Key::FilterMatchCount, Language::EnUs) => {
            "Matching lines in the current file. Click to toggle total or current / total."
        }
        (Key::PreviousFilterMatch, Language::ZhCn) => "上一个匹配日志",
        (Key::PreviousFilterMatch, Language::EnUs) => "Previous matching log",
        (Key::NextFilterMatch, Language::ZhCn) => "下一个匹配日志",
        (Key::NextFilterMatch, Language::EnUs) => "Next matching log",
        (Key::FilterPanel, Language::ZhCn) => "过滤器",
        (Key::FilterPanel, Language::EnUs) => "Filter Panel",
        (Key::SearchResults, Language::ZhCn) => "搜索结果",
        (Key::SearchResults, Language::EnUs) => "Search Results",
        (Key::ShowSearchResults, Language::ZhCn) => "显示多文件搜索结果",
        (Key::ShowSearchResults, Language::EnUs) => "Show Search Results",
        (Key::HideSearchResults, Language::ZhCn) => "隐藏多文件搜索结果",
        (Key::HideSearchResults, Language::EnUs) => "Hide Search Results",
        (Key::RegexTable, Language::ZhCn) => "正则表格",
        (Key::RegexTable, Language::EnUs) => "Regex Table",
        (Key::LogTemplates, Language::ZhCn) => "日志模板",
        (Key::LogTemplates, Language::EnUs) => "Log Templates",
        (Key::TemplateStart, Language::ZhCn) => "开始分析",
        (Key::TemplateStart, Language::EnUs) => "Start Analysis",
        (Key::TemplateNeedFile, Language::ZhCn) => "请先打开日志文件。",
        (Key::TemplateNeedFile, Language::EnUs) => "Open a log file first.",
        (Key::TemplateIdle, Language::ZhCn) => "扫描当前文件，只显示重复出现的模板。",
        (Key::TemplateIdle, Language::EnUs) => "Scan the current file for recurring templates.",
        (Key::TemplateRunning, Language::ZhCn) => "全文件分析中：{percent}%（累计读取 {bytes} / {total} 字节）",
        (Key::TemplateRunning, Language::EnUs) => "Analyzing full file: {percent}% ({bytes} / {total} bytes read)",
        (Key::TemplateCancelled, Language::ZhCn) => "已取消日志模板分析。",
        (Key::TemplateCancelled, Language::EnUs) => "Log template analysis cancelled.",
        (Key::TemplateFailed, Language::ZhCn) => "日志模板分析失败。",
        (Key::TemplateFailed, Language::EnUs) => "Log template analysis failed.",
        (Key::TemplateNoMatches, Language::ZhCn) => "未找到可分析的日志。",
        (Key::TemplateNoMatches, Language::EnUs) => "No analyzable log entries.",
        (Key::TemplateCoverage, Language::ZhCn) => {
            "已扫描全文件：{lines} 行（{bytes} 字节），分析 {count} 行；{truncated} 条超长行按前缀分析。"
        }
        (Key::TemplateCoverage, Language::EnUs) => {
            "Scanned full file: {lines} lines ({bytes} bytes); analyzed {count}, including {truncated} long lines by prefix."
        }
        (Key::TemplateOnlyFilters, Language::ZhCn) => "仅分析过滤命中",
        (Key::TemplateOnlyFilters, Language::EnUs) => "Use enabled filters",
        (Key::TemplateFrequencyFloor, Language::ZhCn) => "次数已按全文件复核；出现少于 {count} 次的模板可能未列出。",
        (Key::TemplateFrequencyFloor, Language::EnUs) => "Counts verified across the file; templates occurring fewer than {count} times may be omitted.",
        (Key::TemplateNoRepeats, Language::ZhCn) => "没有保留可显示的重复模板。",
        (Key::TemplateNoRepeats, Language::EnUs) => "No recurring templates to show.",
        (Key::TemplateViewHits, Language::ZhCn) => "查看全部命中",
        (Key::TemplateViewHits, Language::EnUs) => "View All Matches",
        (Key::TemplateBack, Language::ZhCn) => "返回模板",
        (Key::TemplateBack, Language::EnUs) => "Back to Templates",
        (Key::TemplatePreviousHit, Language::ZhCn) => "上一条",
        (Key::TemplatePreviousHit, Language::EnUs) => "Previous Match",
        (Key::TemplateNextHit, Language::ZhCn) => "下一条",
        (Key::TemplateNextHit, Language::EnUs) => "Next Match",
        (Key::TemplatePreviousPage, Language::ZhCn) => "上一页",
        (Key::TemplatePreviousPage, Language::EnUs) => "Previous Page",
        (Key::TemplateNextPage, Language::ZhCn) => "下一页",
        (Key::TemplateNextPage, Language::EnUs) => "Next Page",
        (Key::TemplateHitPosition, Language::ZhCn) => "第 {position} / {total} 条命中（本页 {first}–{last}）",
        (Key::TemplateHitPosition, Language::EnUs) => "Match {position} of {total} (page: {first}–{last})",
        (Key::TemplateHitsLoading, Language::ZhCn) => "正在读取本页命中…",
        (Key::TemplateHitsLoading, Language::EnUs) => "Loading this page of matches…",
        (Key::TemplateHitsFailed, Language::ZhCn) => "无法读取本页命中；请重试。如文件已更新，请重新分析。",
        (Key::TemplateHitsFailed, Language::EnUs) => "Could not read this page. Retry, or analyze again if the file changed.",
        (Key::TemplateTag, Language::ZhCn) => "标签",
        (Key::TemplateTag, Language::EnUs) => "Tag",
        (Key::TemplatePattern, Language::ZhCn) => "模板",
        (Key::TemplatePattern, Language::EnUs) => "Template",
        (Key::TemplateCount, Language::ZhCn) => "次数",
        (Key::TemplateCount, Language::EnUs) => "Count",
        (Key::TemplateShare, Language::ZhCn) => "占比",
        (Key::TemplateShare, Language::EnUs) => "Share",
        (Key::TemplateFirst, Language::ZhCn) => "首次行号",
        (Key::TemplateFirst, Language::EnUs) => "First line",
        (Key::TemplateLast, Language::ZhCn) => "末次行号",
        (Key::TemplateLast, Language::EnUs) => "Last line",
        (Key::TemplateSampleHint, Language::ZhCn) => "样例（双击跳转原文）",
        (Key::TemplateSampleHint, Language::EnUs) => {
            "Samples (double-click to jump to the original line)"
        }
        (Key::TemplateNoTag, Language::ZhCn) => "—",
        (Key::TemplateNoTag, Language::EnUs) => "—",
        (Key::ShowRegexTable, Language::ZhCn) => "显示正则表格",
        (Key::ShowRegexTable, Language::EnUs) => "Show Regex Table",
        (Key::HideRegexTable, Language::ZhCn) => "隐藏正则表格",
        (Key::HideRegexTable, Language::EnUs) => "Hide Regex Table",
        (Key::Marks, Language::ZhCn) => "标记",
        (Key::Marks, Language::EnUs) => "Marks",
        (Key::ShowMarks, Language::ZhCn) => "显示标记",
        (Key::ShowMarks, Language::EnUs) => "Show Marks",
        (Key::HideMarks, Language::ZhCn) => "隐藏标记",
        (Key::HideMarks, Language::EnUs) => "Hide Marks",
        (Key::ToggleMark, Language::ZhCn) => "切换标记",
        (Key::ToggleMark, Language::EnUs) => "Toggle mark",
        (Key::Unmark, Language::ZhCn) => "取消标记",
        (Key::Unmark, Language::EnUs) => "Unmark",
        (Key::NoMarkedLines, Language::ZhCn) => "尚未标记日志行",
        (Key::NoMarkedLines, Language::EnUs) => "No marked log lines",
        (Key::RegexTablePlaceholder, Language::ZhCn) => "正则表达式（命名捕获组作为列）",
        (Key::RegexTablePlaceholder, Language::EnUs) => {
            "Regex (named capture groups become columns)"
        }
        (Key::RegexTableRangePlaceholder, Language::ZhCn) => "行范围，例如 1-100（留空为全部）",
        (Key::RegexTableRangePlaceholder, Language::EnUs) => {
            "Line range, e.g. 1-100 (all lines when empty)"
        }
        (Key::RegexViewTable, Language::ZhCn) => "表格",
        (Key::RegexViewTable, Language::EnUs) => "Table",
        (Key::RegexViewChart, Language::ZhCn) => "图表",
        (Key::RegexViewChart, Language::EnUs) => "Chart",
        (Key::RegexRangeInvalid, Language::ZhCn) => "行号范围无效。请输入 1-100 这样的范围，起始行须在文件内；留空表示全部。",
        (Key::RegexRangeInvalid, Language::EnUs) => "Invalid line range. Use a range like 1-100 with the first line inside the file, or leave it blank for all lines.",
        (Key::RegexTableWaitingForIndex, Language::ZhCn) => "正在建立完整行索引…",
        (Key::RegexTableWaitingForIndex, Language::EnUs) => "Building the full line index…",
        (Key::RegexTableParsing, Language::ZhCn) => "正在提取表格…",
        (Key::RegexTableParsing, Language::EnUs) => "Extracting table…",
        (Key::RegexTablePrompt, Language::ZhCn) => "请输入正则，或打开 JSON / NDJSON 自动提取列。",
        (Key::RegexTablePrompt, Language::EnUs) => "Enter a regex, or open JSON / NDJSON to infer columns.",
        (Key::RegexTableNoMatches, Language::ZhCn) => "当前范围内没有匹配记录。",
        (Key::RegexTableNoMatches, Language::EnUs) => "No matching records in the current range.",
        (Key::RegexChartNeedsRegex, Language::ZhCn) => "绘图需要有原始行号的正则匹配结果。请输入正则提取列。",
        (Key::RegexChartNeedsRegex, Language::EnUs) => "Charts need regex matches with original line numbers. Enter a regex to extract columns.",
        (Key::RegexChartNeedsValue, Language::ZhCn) => "没有可选的值列。请用正则捕获数值列。",
        (Key::RegexChartNeedsValue, Language::EnUs) => "No value column to select. Capture a numeric column with your regex.",
        (Key::RegexChartLine, Language::ZhCn) => "折线图",
        (Key::RegexChartLine, Language::EnUs) => "Line chart",
        (Key::RegexChartBar, Language::ZhCn) => "柱状图",
        (Key::RegexChartBar, Language::EnUs) => "Bar chart",
        (Key::RegexChartAuto, Language::ZhCn) => "自动",
        (Key::RegexChartAuto, Language::EnUs) => "Auto",
        (Key::RegexChartSourceLine, Language::ZhCn) => "原始行号",
        (Key::RegexChartSourceLine, Language::EnUs) => "Source line",
        (Key::RegexChartLineAt, Language::ZhCn) => "原始第 {line} 行",
        (Key::RegexChartLineAt, Language::EnUs) => "Source line {line}",
        (Key::RegexChartKeyFilter, Language::ZhCn) => "Key（留空用首个有效 Key）",
        (Key::RegexChartKeyFilter, Language::EnUs) => "Key (blank: first valid key)",
        (Key::RegexChartPreparing, Language::ZhCn) => "正在准备图表…",
        (Key::RegexChartPreparing, Language::EnUs) => "Preparing chart…",
        (Key::RegexChartEmpty, Language::ZhCn) => "当前选列或 Key 没有可绘制的有效数值。",
        (Key::RegexChartEmpty, Language::EnUs) => "No valid numeric values for the selected columns or key.",
        (Key::RegexChartDrawn, Language::ZhCn) => "已绘制 {drawn} / {total} 个有效点",
        (Key::RegexChartDrawn, Language::EnUs) => "Showing {drawn} / {total} valid points",
        (Key::RegexChartSkipped, Language::ZhCn) => "已跳过 {count} 条无效记录",
        (Key::RegexChartSkipped, Language::EnUs) => "Skipped {count} invalid records",
        (Key::RegexChartTooManyBars, Language::ZhCn) => "共 {total} 根柱，超出 {limit} 根上限。请缩小行号范围。",
        (Key::RegexChartTooManyBars, Language::EnUs) => "{total} bars exceed the limit of {limit}. Narrow the line range.",
        (Key::SearchResultsPrompt, Language::ZhCn) => "在标题栏输入关键字并按回车搜索",
        (Key::SearchResultsPrompt, Language::EnUs) => {
            "Enter keywords in the title bar and press Enter"
        }
        (Key::NoSearchResults, Language::ZhCn) => "没有找到匹配结果",
        (Key::NoSearchResults, Language::EnUs) => "No matches found",
        (Key::SearchInProgress, Language::ZhCn) => "搜索中",
        (Key::SearchInProgress, Language::EnUs) => "Searching",
        (Key::Files, Language::ZhCn) => "文件",
        (Key::Files, Language::EnUs) => "Files",
        (Key::NoFilters, Language::ZhCn) => "还没有过滤器。标题栏搜索可临时搜索所有已导入文件。",
        (Key::NoFilters, Language::EnUs) => {
            "No filters. The title-bar search temporarily searches all files."
        }
        (Key::Ready, Language::ZhCn) => "就绪",
        (Key::Ready, Language::EnUs) => "Ready",
        (Key::Language, Language::ZhCn) => "语言",
        (Key::Language, Language::EnUs) => "Language",
        (Key::Chinese, _) => "简体中文",
        (Key::English, _) => "English",
        (Key::Theme, Language::ZhCn) => "主题模式",
        (Key::Theme, Language::EnUs) => "Theme mode",
        (Key::LightMode, Language::ZhCn) => "浅色",
        (Key::LightMode, Language::EnUs) => "Light",
        (Key::DarkMode, Language::ZhCn) => "深色",
        (Key::DarkMode, Language::EnUs) => "Dark",
        (Key::LightTheme, Language::ZhCn) => "浅色主题",
        (Key::LightTheme, Language::EnUs) => "Light theme",
        (Key::DarkTheme, Language::ZhCn) => "深色主题",
        (Key::DarkTheme, Language::EnUs) => "Dark theme",
        (Key::Encoding, Language::ZhCn) => "编码",
        (Key::Encoding, Language::EnUs) => "Encoding",
        (Key::Close, Language::ZhCn) => "关闭",
        (Key::Close, Language::EnUs) => "Close",
        (Key::Minimize, Language::ZhCn) => "最小化",
        (Key::Minimize, Language::EnUs) => "Minimize",
        (Key::Maximize, Language::ZhCn) => "最大化",
        (Key::Maximize, Language::EnUs) => "Maximize",
        (Key::Restore, Language::ZhCn) => "还原",
        (Key::Restore, Language::EnUs) => "Restore",
        (Key::Copy, Language::ZhCn) => "复制",
        (Key::Copy, Language::EnUs) => "Copy",
        (Key::ExpandSelectedResultContext, Language::ZhCn) => "展开两条选中结果之间的日志",
        (Key::ExpandSelectedResultContext, Language::EnUs) => "Show logs between selected results",
        (Key::CollapseResultContext, Language::ZhCn) => "收起已展开的日志区间",
        (Key::CollapseResultContext, Language::EnUs) => "Hide revealed log context",
        (Key::FoldLogRows, Language::ZhCn) => "折叠所选日志",
        (Key::FoldLogRows, Language::EnUs) => "Fold selected log rows",
        (Key::UnfoldLogRows, Language::ZhCn) => "展开日志",
        (Key::UnfoldLogRows, Language::EnUs) => "Unfold log rows",
        (Key::RefoldLogRows, Language::ZhCn) => "折叠日志",
        (Key::RefoldLogRows, Language::EnUs) => "Fold log rows",
        (Key::CancelLogFold, Language::ZhCn) => "取消折叠",
        (Key::CancelLogFold, Language::EnUs) => "Remove fold",
        (Key::Cancel, Language::ZhCn) => "取消",
        (Key::Cancel, Language::EnUs) => "Cancel",
        (Key::NoRecentFiles, Language::ZhCn) => "没有最近文件",
        (Key::NoRecentFiles, Language::EnUs) => "No recent files",
        (Key::Lines, Language::ZhCn) => "行",
        (Key::Lines, Language::EnUs) => "lines",
        (Key::Line, Language::ZhCn) => "第",
        (Key::Line, Language::EnUs) => "Ln",
        (Key::Matches, Language::ZhCn) => "命中",
        (Key::Matches, Language::EnUs) => "matches",
        (Key::Indexing, Language::ZhCn) => "建索引",
        (Key::Indexing, Language::EnUs) => "Index",
        (Key::Filtering, Language::ZhCn) => "筛选",
        (Key::Filtering, Language::EnUs) => "Filter",
        (Key::Cache, Language::ZhCn) => "索引缓存",
        (Key::Cache, Language::EnUs) => "cache",
        (Key::CloseTab, Language::ZhCn) => "关闭当前标签页",
        (Key::CloseTab, Language::EnUs) => "Close Current Tab",
        (Key::CloseTabsBefore, Language::ZhCn) => "关闭前面的标签页",
        (Key::CloseTabsBefore, Language::EnUs) => "Close Tabs to the Left",
        (Key::CloseTabsAfter, Language::ZhCn) => "关闭后面的标签页",
        (Key::CloseTabsAfter, Language::EnUs) => "Close Tabs to the Right",
        (Key::CloseAllTabs, Language::ZhCn) => "关闭所有标签页",
        (Key::CloseAllTabs, Language::EnUs) => "Close All Tabs",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn i18n_regex_chart_messages_match_both_locales() {
        for (lang, resource) in [
            (Language::ZhCn, include_str!("../locales/zh-CN.toml")),
            (Language::EnUs, include_str!("../locales/en-US.toml")),
        ] {
            for (key, id) in [
                (Key::RegexViewTable, "regex_view_table"),
                (Key::RegexViewChart, "regex_view_chart"),
                (Key::RegexRangeInvalid, "regex_range_invalid"),
                (
                    Key::RegexTableWaitingForIndex,
                    "regex_table_waiting_for_index",
                ),
                (Key::RegexTableParsing, "regex_table_parsing"),
                (Key::RegexTablePrompt, "regex_table_prompt"),
                (Key::RegexTableNoMatches, "regex_table_no_matches"),
                (Key::RegexChartNeedsRegex, "regex_chart_needs_regex"),
                (Key::RegexChartNeedsValue, "regex_chart_needs_value"),
                (Key::RegexChartLine, "regex_chart_line"),
                (Key::RegexChartBar, "regex_chart_bar"),
                (Key::RegexChartAuto, "regex_chart_auto"),
                (Key::RegexChartSourceLine, "regex_chart_source_line"),
                (Key::RegexChartLineAt, "regex_chart_line_at"),
                (Key::RegexChartKeyFilter, "regex_chart_key_filter"),
                (Key::RegexChartPreparing, "regex_chart_preparing"),
                (Key::RegexChartEmpty, "regex_chart_empty"),
                (Key::RegexChartDrawn, "regex_chart_drawn"),
                (Key::RegexChartSkipped, "regex_chart_skipped"),
                (Key::RegexChartTooManyBars, "regex_chart_too_many_bars"),
            ] {
                let entry = format!("{id} = {:?}", text(key, lang));
                assert!(resource.lines().any(|line| line == entry), "{entry}");
            }
        }
    }

    #[test]
    fn i18n_filter_group_rename_messages_match_both_locales() {
        for (lang, resource) in [
            (Language::ZhCn, include_str!("../locales/zh-CN.toml")),
            (Language::EnUs, include_str!("../locales/en-US.toml")),
        ] {
            for (key, id) in [
                (Key::RenameFilterGroup, "rename_filter_group"),
                (Key::FilterGroupNameEmpty, "filter_group_name_empty"),
                (Key::FilterGroupNameExists, "filter_group_name_exists"),
            ] {
                let entry = format!("{id} = {:?}", text(key, lang));
                assert!(resource.lines().any(|line| line == entry), "{entry}");
            }
        }
    }

    #[test]
    fn i18n_uses_explicit_language_before_environment() {
        assert_eq!(
            LanguagePreference::EnUs.resolve_with(|| Language::ZhCn),
            Language::EnUs
        );
        assert_eq!(
            LanguagePreference::ZhCn.resolve_with(|| Language::EnUs),
            Language::ZhCn
        );
        assert_eq!(
            LanguagePreference::System.resolve_with(|| Language::EnUs),
            Language::EnUs
        );
        assert_eq!(
            Language::from_environment(Some("ZH-cn"), Some("en_US.UTF-8")),
            Language::ZhCn
        );
        assert_eq!(
            Language::from_environment(Some("fr-FR"), Some("en_US.UTF-8")),
            Language::EnUs
        );
        assert_eq!(Language::from_environment(None, Some("C")), Language::ZhCn);
    }
}
