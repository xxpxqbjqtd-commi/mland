//! v0.9.2 中英双语：**唯一的界面文案表**（设置窗 / 托盘 / 岛内静态文案 / MessageBox）。
//!
//! 设计（lead 已确认）：
//! - 单一 [`Entry`] 表：`key` 集合天然同源（zh/en 不会缺 key）；`en` 为空 → 回落 `zh`；
//!   未知 key → 返回 key 本身（`debug_assert!` 报缺 key，release 不 panic）。
//! - [`Lang`]：`zh-CN`（默认）/ `en-US`；JSON 值 `"zh-CN"` / `"en-US"`（[`Lang::as_str`] 规范值），
//!   解析大小写无关，接受 `zh` / `en` 简写；缺键/非法 → `Zh`（需求：非法回退中文）。
//! - [`t`] 取**全局当前语言**（启动 & 设置热切换写入，见 `main.rs`）；[`t_in`] 是纯函数（单测用）。
//! - 带占位符模板（MessageBox 正文等）用 [`fill`] 顺序替换 `{}`（`format!` 需要字面量格式串，
//!   不能直接用运行期 `&str`，故有这个小函数）。
//! - 内部诊断日志**不翻译**（保持中文）；本表只管用户可见静态文案。
//!
//! 单测守护：key 唯一 / zh·en 非空 / en 不含 CJK / `ALL_KEYS` 与表一致 / `parse` 默认与非法回退 /
//! en 缺失回落 zh / `fill` 替换。新增 key 必须同时加：常量 + `ALL_KEYS` + `TABLE` 行。

use std::sync::atomic::{AtomicU8, Ordering};

/// 界面语言。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lang {
    /// 简体中文（默认；缺键/非法值回退到这里）。
    #[default]
    Zh,
    /// English (US)。
    En,
}

impl Lang {
    /// 全部语言（顺序 = Choice 下标 = 0/1）。
    #[cfg(test)]
    pub const ALL: [Lang; 2] = [Lang::Zh, Lang::En];

    /// 持久化规范值（JSON `language` 字段）：`"zh-CN"` / `"en-US"`。
    pub fn as_str(self) -> &'static str {
        match self {
            Lang::Zh => "zh-CN",
            Lang::En => "en-US",
        }
    }

    /// Choice 下标（0 = zh-CN / 1 = en-US；与 `settings_content` 的语言选项顺序一致）。
    pub fn index(self) -> i32 {
        match self {
            Lang::Zh => 0,
            Lang::En => 1,
        }
    }

    /// Choice 下标 → 语言；越界/负数回落 `Zh`（壳只会给 0/1，这里兜底防手改）。
    pub fn from_index(value: i32) -> Lang {
        match value {
            1 => Lang::En,
            _ => Lang::Zh,
        }
    }

    /// 解析（大小写无关、去空白）：`zh-CN` / `zh` → Zh；`en-US` / `en` → En；
    /// 缺失/其它值 → `None`（调用方决定回退，settings 里回退 Zh）。
    pub fn parse_opt(value: Option<&str>) -> Option<Lang> {
        match value?.trim().to_ascii_lowercase().as_str() {
            "zh-cn" | "zh" => Some(Lang::Zh),
            "en-us" | "en" => Some(Lang::En),
            _ => None,
        }
    }

    /// 解析（缺键/非法 → `Zh`，需求：默认中文）。
    pub fn parse(value: Option<&str>) -> Lang {
        Lang::parse_opt(value).unwrap_or_default()
    }
}

// ---------------------------------------------------------------- key 常量

pub const K_WINDOW_TITLE: &str = "window.title";
pub const K_SEC_APPEARANCE: &str = "sec.appearance";
pub const K_SEC_HABITS: &str = "sec.habits";
pub const K_SEC_MEDIA: &str = "sec.media";
pub const K_SEC_NOTICE: &str = "sec.notice";
pub const K_SEC_SYSTEM: &str = "sec.system";
pub const K_GROUP_MATERIAL: &str = "group.material";
pub const K_GROUP_SIZE: &str = "group.size";
pub const K_GROUP_POSITION: &str = "group.position";
pub const K_GROUP_TEXT: &str = "group.text";
pub const K_GROUP_DISPLAY: &str = "group.display";
pub const K_GROUP_EXPAND: &str = "group.expand";
pub const K_GROUP_COLLAPSE: &str = "group.collapse";
pub const K_GROUP_TUCK: &str = "group.tuck";
pub const K_GROUP_LYRICS: &str = "group.lyrics";
pub const K_GROUP_MESSAGES: &str = "group.messages";
pub const K_GROUP_STARTUP: &str = "group.startup";
pub const K_GROUP_ABOUT: &str = "group.about";
pub const K_GROUP_GENERAL: &str = "group.general";
/// v0.11.0：外观分区新增「界面」组（界面主题）。
pub const K_GROUP_INTERFACE: &str = "group.interface";
pub const K_ROW_RADIUS: &str = "row.radius";
pub const K_ROW_BAND: &str = "row.band";
pub const K_ROW_CA: &str = "row.ca";
pub const K_ROW_TONE: &str = "row.tone";
pub const K_ROW_COLLAPSED_W: &str = "row.collapsed.w";
pub const K_ROW_COLLAPSED_H: &str = "row.collapsed.h";
pub const K_ROW_EXPANDED_W: &str = "row.expanded.w";
pub const K_ROW_EXPANDED_H: &str = "row.expanded.h";
pub const K_ROW_RESET: &str = "row.reset";
pub const K_ROW_FONT_FAMILY: &str = "row.font.family";
pub const K_ROW_FONT_SCALE: &str = "row.font.scale";
pub const K_ROW_FRAME_RATE: &str = "row.frame.rate";
pub const K_ROW_DISPLAY_REFRESH: &str = "row.display.refresh";
pub const K_ROW_EXPAND_MODE: &str = "row.expand.mode";
pub const K_ROW_HOVER_DELAY: &str = "row.hover.delay";
pub const K_ROW_AUTO_COLLAPSE: &str = "row.auto.collapse";
pub const K_ROW_TUCK_DELAY: &str = "row.tuck.delay";
pub const K_ROW_TUCK_NEVER: &str = "row.tuck.never";
pub const K_ROW_LYRIC_LINES: &str = "row.lyric.lines";
pub const K_ROW_LYRIC_OFFSET: &str = "row.lyric.offset";
pub const K_ROW_MESSAGE_ROWS: &str = "row.message.rows";
pub const K_ROW_AUTO_POP: &str = "row.auto.pop";
pub const K_ROW_POP_STAY: &str = "row.pop.stay";
pub const K_ROW_QQ_CHANNEL: &str = "row.qq.channel";
pub const K_ROW_WECHAT_CHANNEL: &str = "row.wechat.channel";
pub const K_ROW_CHANNEL_FALLBACK: &str = "row.channel.fallback";
pub const K_ROW_AUTOSTART: &str = "row.autostart";
pub const K_ROW_VERSION: &str = "row.version";
pub const K_ROW_LOG_FILE: &str = "row.log.file";
pub const K_ROW_EXPORT_LOGS: &str = "row.export.logs";
pub const K_ROW_EXPORT_SETTINGS: &str = "row.export.settings";
pub const K_ROW_IMPORT_SETTINGS: &str = "row.import.settings";
pub const K_ROW_UPDATE_STATUS: &str = "row.update.status";
pub const K_ROW_UPDATE_NOW: &str = "row.update.now";
pub const K_ROW_LANGUAGE: &str = "row.language";
  /// v0.11.0：设置窗界面主题（跟随系统 / 浅色 / 深色）。
  pub const K_ROW_UI_THEME: &str = "row.ui.theme";
  /// v0.19.0：主题图标（托盘图标底板：深色 / 浅色）。
  pub const K_ROW_ICON_THEME: &str = "row.icon.theme";
// v0.10.0 设置窗紧凑化：每行一条「次要小字描述」（11 DIP 灰字，双栏卡片内标签下方）。
// 文案预算：非 Info 行描述槽 = 卡片内宽 377 - 右侧控件宽 - 8（最窄是 4 选项「帧率」行 117 DIP），
// 由 `settings_content::text_fits_slots` 双语断言守护；英文按 ~6.2 DIP/字符、中文 ~11 DIP/字符。
pub const K_DESC_RADIUS: &str = "desc.radius";
pub const K_DESC_BAND: &str = "desc.band";
pub const K_DESC_CA: &str = "desc.ca";
pub const K_DESC_TONE: &str = "desc.tone";
pub const K_DESC_COLLAPSED_W: &str = "desc.collapsed.w";
pub const K_DESC_COLLAPSED_H: &str = "desc.collapsed.h";
pub const K_DESC_EXPANDED_W: &str = "desc.expanded.w";
pub const K_DESC_EXPANDED_H: &str = "desc.expanded.h";
pub const K_DESC_RESET: &str = "desc.reset";
pub const K_DESC_FONT_FAMILY: &str = "desc.font.family";
pub const K_DESC_FONT_SCALE: &str = "desc.font.scale";
pub const K_DESC_FRAME_RATE: &str = "desc.frame.rate";
pub const K_DESC_DISPLAY_REFRESH: &str = "desc.display.refresh";
pub const K_DESC_EXPAND_MODE: &str = "desc.expand.mode";
pub const K_DESC_HOVER_DELAY: &str = "desc.hover.delay";
pub const K_DESC_AUTO_COLLAPSE: &str = "desc.auto.collapse";
pub const K_DESC_TUCK_DELAY: &str = "desc.tuck.delay";
pub const K_DESC_TUCK_NEVER: &str = "desc.tuck.never";
pub const K_DESC_LYRIC_LINES: &str = "desc.lyric.lines";
pub const K_DESC_LYRIC_OFFSET: &str = "desc.lyric.offset";
pub const K_DESC_MESSAGE_ROWS: &str = "desc.message.rows";
pub const K_DESC_AUTO_POP: &str = "desc.auto.pop";
pub const K_DESC_POP_STAY: &str = "desc.pop.stay";
pub const K_DESC_QQ_CHANNEL: &str = "desc.qq.channel";
pub const K_DESC_WECHAT_CHANNEL: &str = "desc.wechat.channel";
pub const K_DESC_CHANNEL_FALLBACK: &str = "desc.channel.fallback";
pub const K_DESC_AUTOSTART: &str = "desc.autostart";
pub const K_DESC_VERSION: &str = "desc.version";
pub const K_DESC_LOG_FILE: &str = "desc.log.file";
pub const K_DESC_EXPORT_LOGS: &str = "desc.export.logs";
pub const K_DESC_EXPORT_SETTINGS: &str = "desc.export.settings";
pub const K_DESC_IMPORT_SETTINGS: &str = "desc.import.settings";
pub const K_DESC_UPDATE_STATUS: &str = "desc.update.status";
pub const K_DESC_UPDATE_NOW: &str = "desc.update.now";
pub const K_DESC_LANGUAGE: &str = "desc.language";
  /// v0.11.0：界面主题行描述。
  pub const K_DESC_UI_THEME: &str = "desc.ui.theme";
  /// v0.19.0：主题图标行描述。
  pub const K_DESC_ICON_THEME: &str = "desc.icon.theme";
pub const K_UNIT_PT: &str = "unit.pt";
pub const K_UNIT_PERCENT: &str = "unit.percent";
pub const K_UNIT_SEC: &str = "unit.sec";
pub const K_UNIT_ROWS: &str = "unit.rows";
pub const K_UNIT_MSGS: &str = "unit.msgs";
pub const K_VAL_NOW: &str = "val.now";
pub const K_INFO_HZ_30: &str = "info.hz.30";
pub const K_INFO_HZ_50: &str = "info.hz.50";
pub const K_INFO_HZ_60: &str = "info.hz.60";
pub const K_INFO_HZ_72: &str = "info.hz.72";
pub const K_INFO_HZ_75: &str = "info.hz.75";
pub const K_INFO_HZ_90: &str = "info.hz.90";
pub const K_INFO_HZ_100: &str = "info.hz.100";
pub const K_INFO_HZ_120: &str = "info.hz.120";
pub const K_INFO_HZ_144: &str = "info.hz.144";
pub const K_INFO_HZ_165: &str = "info.hz.165";
pub const K_INFO_HZ_180: &str = "info.hz.180";
pub const K_INFO_HZ_240: &str = "info.hz.240";
pub const K_INFO_HZ_360: &str = "info.hz.360";
pub const K_INFO_HZ_HIGH: &str = "info.hz.high";
pub const K_INFO_HZ_LOW: &str = "info.hz.low";
pub const K_TRAY_TOGGLE: &str = "tray.toggle";
pub const K_TRAY_DARK: &str = "tray.dark";
pub const K_TRAY_CLEAR: &str = "tray.clear";
pub const K_TRAY_SETTINGS: &str = "tray.settings";
pub const K_TRAY_QUIT: &str = "tray.quit";
pub const K_ISLAND_MSG_TITLE: &str = "island.msg.title";
pub const K_ISLAND_MSG_EMPTY: &str = "island.msg.empty";
pub const K_ISLAND_TODO_TITLE: &str = "island.todo.title";
pub const K_ISLAND_TODO_EMPTY: &str = "island.todo.empty";
pub const K_ISLAND_MEDIA_EMPTY: &str = "island.media.empty";
pub const K_ISLAND_ADD_TODO: &str = "island.add.todo";
pub const K_ISLAND_CLIP_TITLE: &str = "island.clip.title";
pub const K_ISLAND_CLIP_EMPTY: &str = "island.clip.empty";
pub const K_ISLAND_PLUGIN_TITLE: &str = "island.plugin.title";
pub const K_ISLAND_PLUGIN_EMPTY: &str = "island.plugin.empty";
pub const K_ISLAND_PLUGIN_EMPTY_MOUNTED: &str = "island.plugin.empty.mounted";
pub const K_ISLAND_CLEAR_CLIP: &str = "island.clip.clear";
pub const K_CLIP_LABEL_TEXT: &str = "clip.label.text";
pub const K_CLIP_LABEL_FILES: &str = "clip.label.files";
pub const K_CLIP_LABEL_DROP: &str = "clip.label.drop";
pub const K_CLIP_CHARS: &str = "clip.unit.chars";
pub const K_CLIP_ITEMS: &str = "clip.unit.items";
pub const K_TOAST_CLIP_COPIED: &str = "toast.clip.copied";
pub const K_TOAST_FILE_COPIED: &str = "toast.clip.file.copied";
pub const K_TOAST_FILE_STAGED: &str = "toast.clip.file.staged";
pub const K_TOAST_CLIP_CLEARED: &str = "toast.clip.cleared";
pub const K_TOAST_PLUGIN_CMD_FAILED: &str = "toast.plugin.cmd.failed";
pub const K_TOAST_CLIP_FAILED: &str = "toast.clip.failed";
pub const K_ISLAND_LYRICS_EMPTY: &str = "island.lyrics.empty";
pub const K_ISLAND_LYRICS_NO_TIMELINE: &str = "island.lyrics.no.timeline";
pub const K_ISLAND_MEDIA_NOW: &str = "island.media.now";
pub const K_ISLAND_MEDIA_BATTERY: &str = "island.media.battery";
pub const K_TIME_JUST_NOW: &str = "time.just.now";
pub const K_TIME_MIN_AGO: &str = "time.min.ago";
pub const K_TIME_HOUR_AGO: &str = "time.hour.ago";
pub const K_TIME_YESTERDAY: &str = "time.yesterday";
pub const K_TIME_DAY_AGO: &str = "time.day.ago";
pub const K_TOAST_RESET_CONFIRM: &str = "toast.reset.confirm";
pub const K_TOAST_RESET_DONE: &str = "toast.reset.done";
pub const K_TOAST_TODO_FULL: &str = "toast.todo.full";
pub const K_TOAST_SEEK_UNSUPPORTED: &str = "toast.seek.unsupported";
pub const K_CHANNEL_GENERIC: &str = "channel.generic";
pub const K_CHANNEL_GENERIC_WECHAT: &str = "channel.generic.wechat";
pub const K_TODO_TITLE: &str = "todo.title";
pub const K_TODO_PROMPT: &str = "todo.prompt";
pub const K_TODO_OK: &str = "todo.ok";
pub const K_TODO_CANCEL: &str = "todo.cancel";
pub const K_DLG_EXPORT_LOGS_FOLDER: &str = "dlg.export.logs.folder";
pub const K_DLG_EXPORT_SETTINGS: &str = "dlg.export.settings";
pub const K_DLG_IMPORT_SETTINGS: &str = "dlg.import.settings";
pub const K_NOUN_FOLDER: &str = "noun.folder";
pub const K_NOUN_FILE: &str = "noun.file";
pub const K_NOUN_SAVE_PATH: &str = "noun.save.path";
pub const K_FILTER_SETTINGS: &str = "filter.settings";
pub const K_ERR_COM_INIT: &str = "err.com.init";
pub const K_ERR_FOLDER_DIALOG_CREATE: &str = "err.folder.dialog.create";
pub const K_ERR_PICKER_OPTIONS_READ: &str = "err.picker.options.read";
pub const K_ERR_PICKER_OPTIONS_SET: &str = "err.picker.options.set";
pub const K_ERR_FOLDER_DIALOG_FAILED: &str = "err.folder.dialog.failed";
pub const K_ERR_FILE_DIALOG_CREATE: &str = "err.file.dialog.create";
pub const K_ERR_FILE_DIALOG_FAILED: &str = "err.file.dialog.failed";
pub const K_ERR_SAVE_DIALOG_CREATE: &str = "err.save.dialog.create";
pub const K_ERR_SAVE_DIALOG_FAILED: &str = "err.save.dialog.failed";
pub const K_ERR_READ_SELECTION: &str = "err.read.selection";
pub const K_ERR_READ_PATH: &str = "err.read.path";
pub const K_ERR_PATH_EMPTY: &str = "err.path.empty";
pub const K_ERR_PATH_NOT_UTF16: &str = "err.path.not.utf16";
pub const K_ERR_SETTINGS_EMPTY: &str = "err.settings.empty";
pub const K_ERR_FILE_VERSION_INVALID: &str = "err.file.version.invalid";
pub const K_ERR_FILE_VERSION_TOO_NEW: &str = "err.file.version.too.new";
pub const K_ERR_NOT_SETTINGS_EXPORT: &str = "err.not.settings.export";
pub const K_ERR_NO_KNOWN_FIELDS: &str = "err.no.known.fields";
pub const K_ERR_FILE_TOO_LARGE: &str = "err.file.too.large";
pub const K_ERR_NOT_UTF8: &str = "err.not.utf8";
pub const K_ERR_READ_FILE: &str = "err.read.file";
pub const K_ERR_READ_FILE_FAILED: &str = "err.read.file.failed";
pub const K_ERR_EXPORT_DIR_CREATE: &str = "err.export.dir.create";
pub const K_ERR_EXPORT_WRITE: &str = "err.export.write";
pub const K_ERR_LOGS_DIR_CREATE: &str = "err.logs.dir.create";
pub const K_ERR_LOGS_DIR_READ: &str = "err.logs.dir.read";
pub const K_ERR_LOGS_DIR_EMPTY: &str = "err.logs.dir.empty";
pub const K_ERR_LOGS_FILE_WRITE: &str = "err.logs.file.write";
pub const K_MB_EXPORT_LOGS_TITLE: &str = "mb.export.logs.title";
pub const K_MB_EXPORT_LOGS_OK: &str = "mb.export.logs.ok";
pub const K_MB_EXPORT_LOGS_FAIL_TITLE: &str = "mb.export.logs.fail.title";
pub const K_MB_EXPORT_LOGS_FAIL: &str = "mb.export.logs.fail";
pub const K_MB_EXPORT_SETTINGS_TITLE: &str = "mb.export.settings.title";
pub const K_MB_EXPORT_SETTINGS_OK: &str = "mb.export.settings.ok";
pub const K_MB_EXPORT_SETTINGS_FAIL_TITLE: &str = "mb.export.settings.fail.title";
pub const K_MB_EXPORT_SETTINGS_FAIL: &str = "mb.export.settings.fail";
pub const K_MB_IMPORT_SETTINGS_TITLE: &str = "mb.import.settings.title";
pub const K_MB_IMPORT_SETTINGS_OK: &str = "mb.import.settings.ok";
pub const K_MB_IMPORT_SETTINGS_FAIL_TITLE: &str = "mb.import.settings.fail.title";
pub const K_MB_IMPORT_SETTINGS_FAIL: &str = "mb.import.settings.fail";
// v0.13.0 本地推送 / 扩展接入（设置 → 通知 → 本地推送；离线推送/测试/失败弹窗）。
pub const K_GROUP_PUSH: &str = "group.push";
pub const K_ROW_PUSH_ENABLED: &str = "row.push.enabled";
pub const K_DESC_PUSH_ENABLED: &str = "desc.push.enabled";
pub const K_ROW_PUSH_ADDR: &str = "row.push.addr";
pub const K_DESC_PUSH_ADDR: &str = "desc.push.addr";
pub const K_ROW_PUSH_TEST: &str = "row.push.test";
pub const K_DESC_PUSH_TEST: &str = "desc.push.test";
pub const K_PUSH_DEFAULT_APP: &str = "push.default.app";
pub const K_PUSH_TEST_TITLE: &str = "push.test.title";
pub const K_PUSH_TEST_BODY: &str = "push.test.body";
pub const K_MB_PUSH_TEST_FAIL_TITLE: &str = "mb.push.test.fail.title";
pub const K_MB_PUSH_TEST_FAIL: &str = "mb.push.test.fail";
pub const K_UNKNOWN: &str = "unknown";

/// 全部 key（顺序 = [`TABLE`] 顺序；单测强制两边集合一致）。
#[cfg(test)]
pub const ALL_KEYS: &[&str] = &[
    K_WINDOW_TITLE,
    K_SEC_APPEARANCE,
    K_SEC_HABITS,
    K_SEC_MEDIA,
    K_SEC_NOTICE,
    K_SEC_SYSTEM,
    K_GROUP_MATERIAL,
    K_GROUP_SIZE,
    K_GROUP_POSITION,
    K_GROUP_TEXT,
    K_GROUP_DISPLAY,
    K_GROUP_EXPAND,
    K_GROUP_COLLAPSE,
    K_GROUP_TUCK,
    K_GROUP_LYRICS,
    K_GROUP_MESSAGES,
    K_GROUP_STARTUP,
    K_GROUP_ABOUT,
    K_GROUP_GENERAL,
    K_GROUP_INTERFACE,
    K_ROW_RADIUS,
    K_ROW_BAND,
    K_ROW_CA,
    K_ROW_TONE,
    K_ROW_COLLAPSED_W,
    K_ROW_COLLAPSED_H,
    K_ROW_EXPANDED_W,
    K_ROW_EXPANDED_H,
    K_ROW_RESET,
    K_ROW_FONT_FAMILY,
    K_ROW_FONT_SCALE,
    K_ROW_FRAME_RATE,
    K_ROW_DISPLAY_REFRESH,
    K_ROW_EXPAND_MODE,
    K_ROW_HOVER_DELAY,
    K_ROW_AUTO_COLLAPSE,
    K_ROW_TUCK_DELAY,
    K_ROW_TUCK_NEVER,
    K_ROW_LYRIC_LINES,
    K_ROW_LYRIC_OFFSET,
    K_ROW_MESSAGE_ROWS,
    K_ROW_AUTO_POP,
    K_ROW_POP_STAY,
    K_ROW_QQ_CHANNEL,
    K_ROW_WECHAT_CHANNEL,
    K_ROW_CHANNEL_FALLBACK,
    K_ROW_AUTOSTART,
    K_ROW_VERSION,
    K_ROW_LOG_FILE,
    K_ROW_EXPORT_LOGS,
    K_ROW_EXPORT_SETTINGS,
    K_ROW_IMPORT_SETTINGS,
      K_ROW_LANGUAGE,
      K_ROW_UI_THEME,
      K_ROW_ICON_THEME,
      K_DESC_RADIUS,
    K_DESC_BAND,
    K_DESC_CA,
    K_DESC_TONE,
    K_DESC_COLLAPSED_W,
    K_DESC_COLLAPSED_H,
    K_DESC_EXPANDED_W,
    K_DESC_EXPANDED_H,
    K_DESC_RESET,
    K_DESC_FONT_FAMILY,
    K_DESC_FONT_SCALE,
    K_DESC_FRAME_RATE,
    K_DESC_DISPLAY_REFRESH,
    K_DESC_EXPAND_MODE,
    K_DESC_HOVER_DELAY,
    K_DESC_AUTO_COLLAPSE,
    K_DESC_TUCK_DELAY,
    K_DESC_TUCK_NEVER,
    K_DESC_LYRIC_LINES,
    K_DESC_LYRIC_OFFSET,
    K_DESC_MESSAGE_ROWS,
    K_DESC_AUTO_POP,
    K_DESC_POP_STAY,
    K_DESC_QQ_CHANNEL,
    K_DESC_WECHAT_CHANNEL,
    K_DESC_CHANNEL_FALLBACK,
    K_DESC_AUTOSTART,
    K_DESC_VERSION,
    K_DESC_LOG_FILE,
    K_DESC_EXPORT_LOGS,
    K_DESC_EXPORT_SETTINGS,
    K_DESC_IMPORT_SETTINGS,
      K_DESC_LANGUAGE,
      K_DESC_UI_THEME,
      K_DESC_ICON_THEME,
      K_UNIT_PT,
    K_UNIT_PERCENT,
    K_UNIT_SEC,
    K_UNIT_ROWS,
    K_UNIT_MSGS,
    K_VAL_NOW,
    K_INFO_HZ_30,
    K_INFO_HZ_50,
    K_INFO_HZ_60,
    K_INFO_HZ_72,
    K_INFO_HZ_75,
    K_INFO_HZ_90,
    K_INFO_HZ_100,
    K_INFO_HZ_120,
    K_INFO_HZ_144,
    K_INFO_HZ_165,
    K_INFO_HZ_180,
    K_INFO_HZ_240,
    K_INFO_HZ_360,
    K_INFO_HZ_HIGH,
    K_INFO_HZ_LOW,
    K_TRAY_TOGGLE,
    K_TRAY_DARK,
    K_TRAY_CLEAR,
    K_TRAY_SETTINGS,
    K_TRAY_QUIT,
    K_ISLAND_MSG_TITLE,
    K_ISLAND_MSG_EMPTY,
    K_ISLAND_TODO_TITLE,
    K_ISLAND_TODO_EMPTY,
    K_ISLAND_MEDIA_EMPTY,
K_ISLAND_ADD_TODO,
K_ISLAND_CLIP_TITLE,
K_ISLAND_CLIP_EMPTY,
K_ISLAND_PLUGIN_TITLE,
K_ISLAND_PLUGIN_EMPTY,
K_ISLAND_PLUGIN_EMPTY_MOUNTED,
K_ISLAND_CLEAR_CLIP,
K_CLIP_LABEL_TEXT,
K_CLIP_LABEL_FILES,
K_CLIP_LABEL_DROP,
K_CLIP_CHARS,
K_CLIP_ITEMS,
K_TOAST_CLIP_COPIED,
K_TOAST_FILE_COPIED,
K_TOAST_FILE_STAGED,
K_TOAST_CLIP_CLEARED,
K_TOAST_PLUGIN_CMD_FAILED,
K_TOAST_CLIP_FAILED,
    K_ISLAND_LYRICS_EMPTY,
    K_ISLAND_LYRICS_NO_TIMELINE,
    K_ISLAND_MEDIA_NOW,
    K_ISLAND_MEDIA_BATTERY,
    K_TIME_JUST_NOW,
    K_TIME_MIN_AGO,
    K_TIME_HOUR_AGO,
    K_TIME_YESTERDAY,
    K_TIME_DAY_AGO,
    K_TOAST_RESET_CONFIRM,
    K_TOAST_RESET_DONE,
    K_TOAST_TODO_FULL,
    K_TOAST_SEEK_UNSUPPORTED,
    K_CHANNEL_GENERIC,
    K_CHANNEL_GENERIC_WECHAT,
    K_TODO_TITLE,
    K_TODO_PROMPT,
    K_TODO_OK,
    K_TODO_CANCEL,
    K_DLG_EXPORT_LOGS_FOLDER,
    K_DLG_EXPORT_SETTINGS,
    K_DLG_IMPORT_SETTINGS,
    K_NOUN_FOLDER,
    K_NOUN_FILE,
    K_NOUN_SAVE_PATH,
    K_FILTER_SETTINGS,
    K_ERR_COM_INIT,
    K_ERR_FOLDER_DIALOG_CREATE,
    K_ERR_PICKER_OPTIONS_READ,
    K_ERR_PICKER_OPTIONS_SET,
    K_ERR_FOLDER_DIALOG_FAILED,
    K_ERR_FILE_DIALOG_CREATE,
    K_ERR_FILE_DIALOG_FAILED,
    K_ERR_SAVE_DIALOG_CREATE,
    K_ERR_SAVE_DIALOG_FAILED,
    K_ERR_READ_SELECTION,
    K_ERR_READ_PATH,
    K_ERR_PATH_EMPTY,
    K_ERR_PATH_NOT_UTF16,
    K_ERR_SETTINGS_EMPTY,
    K_ERR_FILE_VERSION_INVALID,
    K_ERR_FILE_VERSION_TOO_NEW,
    K_ERR_NOT_SETTINGS_EXPORT,
    K_ERR_NO_KNOWN_FIELDS,
    K_ERR_FILE_TOO_LARGE,
    K_ERR_NOT_UTF8,
    K_ERR_READ_FILE,
    K_ERR_READ_FILE_FAILED,
    K_ERR_EXPORT_DIR_CREATE,
    K_ERR_EXPORT_WRITE,
    K_ERR_LOGS_DIR_CREATE,
    K_ERR_LOGS_DIR_READ,
    K_ERR_LOGS_DIR_EMPTY,
    K_ERR_LOGS_FILE_WRITE,
    K_MB_EXPORT_LOGS_TITLE,
    K_MB_EXPORT_LOGS_OK,
    K_MB_EXPORT_LOGS_FAIL_TITLE,
    K_MB_EXPORT_LOGS_FAIL,
    K_MB_EXPORT_SETTINGS_TITLE,
    K_MB_EXPORT_SETTINGS_OK,
    K_MB_EXPORT_SETTINGS_FAIL_TITLE,
    K_MB_EXPORT_SETTINGS_FAIL,
    K_MB_IMPORT_SETTINGS_TITLE,
    K_MB_IMPORT_SETTINGS_OK,
    K_MB_IMPORT_SETTINGS_FAIL_TITLE,
    K_MB_IMPORT_SETTINGS_FAIL,
    K_GROUP_PUSH,
    K_ROW_PUSH_ENABLED,
    K_DESC_PUSH_ENABLED,
    K_ROW_PUSH_ADDR,
    K_DESC_PUSH_ADDR,
    K_ROW_PUSH_TEST,
    K_DESC_PUSH_TEST,
    K_PUSH_DEFAULT_APP,
    K_PUSH_TEST_TITLE,
    K_PUSH_TEST_BODY,
    K_MB_PUSH_TEST_FAIL_TITLE,
    K_MB_PUSH_TEST_FAIL,
    K_ROW_UPDATE_STATUS,
    K_ROW_UPDATE_NOW,
    K_DESC_UPDATE_STATUS,
    K_DESC_UPDATE_NOW,
    K_UNKNOWN,
];

/// 一条文案：同 key 的 zh/en 只有一条记录。
struct Entry {
    key: &'static str,
    zh: &'static str,
    en: &'static str,
}

/// 文案总表。
static TABLE: &[Entry] = &[
    Entry { key: K_WINDOW_TITLE, zh: "MLand 设置", en: "MLand Settings" },
    Entry { key: K_SEC_APPEARANCE, zh: "外观", en: "Appearance" },
    Entry { key: K_SEC_HABITS, zh: "操作习惯", en: "Behavior" },
    Entry { key: K_SEC_MEDIA, zh: "音乐与媒体", en: "Music & Media" },
    Entry { key: K_SEC_NOTICE, zh: "通知", en: "Notifications" },
    Entry { key: K_SEC_SYSTEM, zh: "系统", en: "System" },
    Entry { key: K_GROUP_MATERIAL, zh: "材质参数", en: "Material" },
    Entry { key: K_GROUP_SIZE, zh: "尺寸", en: "Size" },
    Entry { key: K_GROUP_POSITION, zh: "位置", en: "Position" },
    Entry { key: K_GROUP_TEXT, zh: "文字", en: "Text" },
    Entry { key: K_GROUP_DISPLAY, zh: "显示", en: "Display" },
    Entry { key: K_GROUP_EXPAND, zh: "展开", en: "Expand" },
    Entry { key: K_GROUP_COLLAPSE, zh: "收起", en: "Collapse" },
    Entry { key: K_GROUP_TUCK, zh: "贴边", en: "Tuck" },
    Entry { key: K_GROUP_LYRICS, zh: "歌词", en: "Lyrics" },
    Entry { key: K_GROUP_MESSAGES, zh: "消息", en: "Messages" },
    Entry { key: K_GROUP_STARTUP, zh: "启动", en: "Startup" },
    Entry { key: K_GROUP_ABOUT, zh: "关于", en: "About" },
    Entry { key: K_GROUP_GENERAL, zh: "通用", en: "General" },
    Entry { key: K_GROUP_INTERFACE, zh: "界面", en: "Interface" },
    Entry { key: K_ROW_RADIUS, zh: "圆角（随高·>63仅展开）", en: "Corner (auto·>63)" },
    Entry { key: K_ROW_BAND, zh: "带宽（随高）", en: "Band (auto)" },
    Entry { key: K_ROW_CA, zh: "色散", en: "Dispersion" },
    Entry { key: K_ROW_TONE, zh: "色调（浅色桌面较淡）", en: "Tone (light bg)" },
    Entry { key: K_ROW_COLLAPSED_W, zh: "收起宽", en: "Collapsed W" },
    Entry { key: K_ROW_COLLAPSED_H, zh: "收起高", en: "Collapsed H" },
    Entry { key: K_ROW_EXPANDED_W, zh: "展开宽", en: "Expanded W" },
    Entry { key: K_ROW_EXPANDED_H, zh: "展开高", en: "Expanded H" },
    Entry { key: K_ROW_RESET, zh: "恢复默认位置", en: "Reset position" },
    Entry { key: K_ROW_FONT_FAMILY, zh: "字体族", en: "Font family" },
    Entry { key: K_ROW_FONT_SCALE, zh: "字号缩放", en: "Font scale" },
    Entry { key: K_ROW_FRAME_RATE, zh: "帧率", en: "Frame rate" },
    Entry { key: K_ROW_DISPLAY_REFRESH, zh: "显示器刷新率", en: "Display refresh" },
    Entry { key: K_ROW_EXPAND_MODE, zh: "展开方式", en: "Expand trigger" },
    Entry { key: K_ROW_HOVER_DELAY, zh: "悬停展开延迟", en: "Hover delay" },
    Entry { key: K_ROW_AUTO_COLLAPSE, zh: "展开后自动收起", en: "Auto collapse" },
    Entry { key: K_ROW_TUCK_DELAY, zh: "贴边等待", en: "Tuck delay" },
    Entry { key: K_ROW_TUCK_NEVER, zh: "永不贴边", en: "Never tuck" },
    Entry { key: K_ROW_LYRIC_LINES, zh: "歌词显示行数", en: "Lyric lines" },
    Entry { key: K_ROW_LYRIC_OFFSET, zh: "歌词偏移", en: "Lyric offset" },
    Entry { key: K_ROW_MESSAGE_ROWS, zh: "消息显示条数", en: "Message rows" },
    Entry { key: K_ROW_AUTO_POP, zh: "新消息自动弹出", en: "Auto popup" },
    Entry { key: K_ROW_POP_STAY, zh: "弹出停留", en: "Popup stay" },
    Entry { key: K_ROW_QQ_CHANNEL, zh: "QQ 独立消息通道", en: "QQ channel" },
    Entry { key: K_ROW_WECHAT_CHANNEL, zh: "微信通道（实验）", en: "WeChat (beta)" },
    Entry { key: K_ROW_CHANNEL_FALLBACK, zh: "通道轮询兜底", en: "Channel fallback" },
    Entry { key: K_ROW_AUTOSTART, zh: "开机自启", en: "Launch at login" },
    Entry { key: K_ROW_VERSION, zh: "版本", en: "Version" },
    Entry { key: K_ROW_LOG_FILE, zh: "日志文件", en: "Log file" },
    Entry { key: K_ROW_EXPORT_LOGS, zh: "导出日志", en: "Export logs" },
    Entry { key: K_ROW_EXPORT_SETTINGS, zh: "导出设置", en: "Export settings" },
    Entry { key: K_ROW_IMPORT_SETTINGS, zh: "导入设置", en: "Import settings" },
      Entry { key: K_ROW_LANGUAGE, zh: "语言", en: "Language" },
      Entry { key: K_ROW_UI_THEME, zh: "界面主题", en: "UI theme" },
      Entry { key: K_ROW_ICON_THEME, zh: "主题图标（深色/浅色）", en: "Icon theme (dark/light)" },
    Entry { key: K_DESC_RADIUS, zh: "岛面板圆角大小", en: "Island corner radius" },
    Entry { key: K_DESC_BAND, zh: "边缘高光带宽，随面板高度缩放", en: "Highlight band width" },
    Entry { key: K_DESC_CA, zh: "色散强度（边缘彩虹）", en: "Dispersion strength" },
    Entry { key: K_DESC_TONE, zh: "通透、深色或跟随系统", en: "Clear, dark, or system" },
    Entry { key: K_DESC_COLLAPSED_W, zh: "收起胶囊的宽度", en: "Collapsed capsule width" },
    Entry { key: K_DESC_COLLAPSED_H, zh: "收起胶囊的高度", en: "Collapsed capsule height" },
    Entry { key: K_DESC_EXPANDED_W, zh: "展开面板的宽度", en: "Expanded panel width" },
    Entry { key: K_DESC_EXPANDED_H, zh: "展开面板的高度", en: "Expanded panel height" },
    Entry { key: K_DESC_RESET, zh: "移回当前屏幕顶部正中", en: "Move to top center" },
    Entry { key: K_DESC_FONT_FAMILY, zh: "界面与岛内文字字体", en: "Font for UI and island" },
    Entry { key: K_DESC_FONT_SCALE, zh: "全岛文字缩放比例", en: "Text scale for island" },
    Entry { key: K_DESC_FRAME_RATE, zh: "动画/抓屏帧率上限", en: "Frame rate cap" },
    Entry { key: K_DESC_DISPLAY_REFRESH, zh: "当前显示器刷新率", en: "Current refresh rate" },
    Entry { key: K_DESC_EXPAND_MODE, zh: "点击或悬停展开", en: "Click or hover to open" },
    Entry { key: K_DESC_HOVER_DELAY, zh: "悬停多久后展开", en: "Delay before expanding" },
    Entry { key: K_DESC_AUTO_COLLAPSE, zh: "移出后自动收起时间", en: "Auto-collapse on leave" },
    Entry { key: K_DESC_TUCK_DELAY, zh: "贴边后多久收回", en: "Delay before tucking" },
    Entry { key: K_DESC_TUCK_NEVER, zh: "拖到顶边不收起", en: "Never tuck at the edge" },
    Entry { key: K_DESC_LYRIC_LINES, zh: "媒体页歌词行数", en: "Lyric lines shown" },
    Entry { key: K_DESC_LYRIC_OFFSET, zh: "歌词相对进度偏移", en: "Lyrics time offset" },
    Entry { key: K_DESC_MESSAGE_ROWS, zh: "消息页最多显示条数", en: "Messages shown at most" },
    Entry { key: K_DESC_AUTO_POP, zh: "新消息自动弹出", en: "Pop up new messages" },
    Entry { key: K_DESC_POP_STAY, zh: "弹出提示停留时长", en: "How long popups stay" },
    Entry { key: K_DESC_QQ_CHANNEL, zh: "QQ 消息独立通道", en: "Separate QQ channel" },
    Entry { key: K_DESC_WECHAT_CHANNEL, zh: "微信消息独立通道", en: "Separate WeChat channel" },
    Entry { key: K_DESC_CHANNEL_FALLBACK, zh: "通道失败时轮询兜底", en: "Poll when channels fail" },
    Entry { key: K_DESC_AUTOSTART, zh: "登录 Windows 时自动启动", en: "Start at Windows login" },
    Entry { key: K_DESC_VERSION, zh: "当前程序版本号", en: "Current app version" },
    Entry { key: K_DESC_LOG_FILE, zh: "诊断日志文件位置", en: "Diagnostic log path" },
    Entry { key: K_DESC_EXPORT_LOGS, zh: "打包日志与系统信息", en: "Bundle logs & system info" },
    Entry { key: K_DESC_EXPORT_SETTINGS, zh: "保存当前设置到文件", en: "Save settings to a file" },
    Entry { key: K_DESC_IMPORT_SETTINGS, zh: "从文件恢复设置", en: "Load settings from a file" },
      Entry { key: K_DESC_LANGUAGE, zh: "切换后立即生效", en: "Applies immediately" },
      Entry { key: K_DESC_UI_THEME, zh: "设置窗口的明暗主题", en: "Theme for this window" },
      Entry { key: K_DESC_ICON_THEME, zh: "托盘与桌面图标：深色黑底 / 浅色白底", en: "Tray & desktop icon: black / white" },
    Entry { key: K_UNIT_PT, zh: " pt", en: " pt" },
    Entry { key: K_UNIT_PERCENT, zh: " %", en: " %" },
    Entry { key: K_UNIT_SEC, zh: " s", en: " s" },
    Entry { key: K_UNIT_ROWS, zh: " 行", en: " rows" },
    Entry { key: K_UNIT_MSGS, zh: " 条", en: " msgs" },
    Entry { key: K_VAL_NOW, zh: "立即", en: "Now" },
    Entry { key: K_INFO_HZ_30, zh: "30 Hz（不支持 120 档）", en: "30 Hz (no 120 mode)" },
    Entry { key: K_INFO_HZ_50, zh: "50 Hz（不支持 120 档）", en: "50 Hz (no 120 mode)" },
    Entry { key: K_INFO_HZ_60, zh: "60 Hz（不支持 120 档）", en: "60 Hz (no 120 mode)" },
    Entry { key: K_INFO_HZ_72, zh: "72 Hz（不支持 120 档）", en: "72 Hz (no 120 mode)" },
    Entry { key: K_INFO_HZ_75, zh: "75 Hz（不支持 120 档）", en: "75 Hz (no 120 mode)" },
    Entry { key: K_INFO_HZ_90, zh: "90 Hz（不支持 120 档）", en: "90 Hz (no 120 mode)" },
    Entry { key: K_INFO_HZ_100, zh: "100 Hz（不支持 120 档）", en: "100 Hz (no 120 mode)" },
    Entry { key: K_INFO_HZ_120, zh: "120 Hz（120 档可用）", en: "120 Hz (120 mode available)" },
    Entry { key: K_INFO_HZ_144, zh: "144 Hz（120 档可用）", en: "144 Hz (120 mode available)" },
    Entry { key: K_INFO_HZ_165, zh: "165 Hz（120 档可用）", en: "165 Hz (120 mode available)" },
    Entry { key: K_INFO_HZ_180, zh: "180 Hz（120 档可用）", en: "180 Hz (120 mode available)" },
    Entry { key: K_INFO_HZ_240, zh: "240 Hz（120 档可用）", en: "240 Hz (120 mode available)" },
    Entry { key: K_INFO_HZ_360, zh: "360 Hz（120 档可用）", en: "360 Hz (120 mode available)" },
    Entry { key: K_INFO_HZ_HIGH, zh: "≥120 Hz（120 档可用）", en: "≥120 Hz (120 mode available)" },
    Entry { key: K_INFO_HZ_LOW, zh: "低于 120 Hz（不支持 120 档）", en: "Below 120 Hz (no 120 mode)" },
    Entry { key: K_TRAY_TOGGLE, zh: "展开 / 收起", en: "Expand / Collapse" },
    Entry { key: K_TRAY_DARK, zh: "深色玻璃", en: "Dark glass" },
    Entry { key: K_TRAY_CLEAR, zh: "通透玻璃", en: "Clear glass" },
    Entry { key: K_TRAY_SETTINGS, zh: "设置…", en: "Settings…" },
    Entry { key: K_TRAY_QUIT, zh: "退出", en: "Quit" },
    Entry { key: K_ISLAND_MSG_TITLE, zh: "消息", en: "Messages" },
    Entry { key: K_ISLAND_MSG_EMPTY, zh: "暂无消息", en: "No messages" },
    Entry { key: K_ISLAND_TODO_TITLE, zh: "待办", en: "Todo" },
    Entry { key: K_ISLAND_TODO_EMPTY, zh: "暂无待办", en: "No todos" },
    Entry { key: K_ISLAND_MEDIA_EMPTY, zh: "暂无播放", en: "Nothing playing" },
Entry { key: K_ISLAND_ADD_TODO, zh: "＋ 添加待办", en: "+ Add todo" },
Entry { key: K_ISLAND_CLIP_TITLE, zh: "剪贴板", en: "Clipboard" },
Entry { key: K_ISLAND_CLIP_EMPTY, zh: "暂无剪贴板记录", en: "No clipboard history" },
Entry { key: K_ISLAND_PLUGIN_TITLE, zh: "插件", en: "Plugins" },
Entry { key: K_ISLAND_PLUGIN_EMPTY, zh: "未挂载插件（设置 → 插件中心）", en: "No plugin mounted (Settings → Plugins)" },
Entry { key: K_ISLAND_PLUGIN_EMPTY_MOUNTED, zh: "插件暂无内容", en: "Nothing to show" },
Entry { key: K_ISLAND_CLEAR_CLIP, zh: "清空剪贴板", en: "Clear clipboard" },
Entry { key: K_CLIP_LABEL_TEXT, zh: "文本", en: "Text" },
Entry { key: K_CLIP_LABEL_FILES, zh: "文件", en: "Files" },
Entry { key: K_CLIP_LABEL_DROP, zh: "拖入", en: "Dropped" },
Entry { key: K_CLIP_CHARS, zh: "字符", en: "chars" },
Entry { key: K_CLIP_ITEMS, zh: "项", en: "items" },
Entry { key: K_TOAST_CLIP_COPIED, zh: "已复制到剪贴板", en: "Copied to clipboard" },
Entry { key: K_TOAST_FILE_COPIED, zh: "已复制文件到剪贴板", en: "Files copied to clipboard" },
Entry { key: K_TOAST_FILE_STAGED, zh: "已暂存文件", en: "Files added" },
Entry { key: K_TOAST_CLIP_CLEARED, zh: "已清空剪贴板历史", en: "Clipboard history cleared" },
Entry { key: K_TOAST_PLUGIN_CMD_FAILED, zh: "插件命令发送失败", en: "Plugin command failed" },
Entry { key: K_TOAST_CLIP_FAILED, zh: "复制失败", en: "Copy failed" },
    Entry { key: K_ISLAND_LYRICS_EMPTY, zh: "暂无歌词", en: "No lyrics" },
    Entry { key: K_ISLAND_LYRICS_NO_TIMELINE, zh: "暂无时间轴", en: "No timeline" },
    Entry { key: K_ISLAND_MEDIA_NOW, zh: "现在  {}", en: "Now  {}" },
    Entry { key: K_ISLAND_MEDIA_BATTERY, zh: "电源  {}", en: "Battery  {}" },
    Entry { key: K_TIME_JUST_NOW, zh: "刚刚", en: "Just now" },
    Entry { key: K_TIME_MIN_AGO, zh: "{} 分钟前", en: "{} min ago" },
    Entry { key: K_TIME_HOUR_AGO, zh: "{} 小时前", en: "{} hr ago" },
    Entry { key: K_TIME_YESTERDAY, zh: "昨天", en: "Yesterday" },
    Entry { key: K_TIME_DAY_AGO, zh: "{} 天前", en: "{} days ago" },
    Entry { key: K_TOAST_RESET_CONFIRM, zh: "再点一次确认", en: "Click again to confirm" },
    Entry { key: K_TOAST_RESET_DONE, zh: "已恢复默认位置", en: "Position reset" },
    Entry { key: K_TOAST_TODO_FULL, zh: "待办已达 50 条上限", en: "Todo limit reached (50)" },
    Entry { key: K_TOAST_SEEK_UNSUPPORTED, zh: "此播放器不支持拖动", en: "Seeking not supported" },
    Entry { key: K_CHANNEL_GENERIC, zh: "有新消息（应用窗口已最小化，点此打开）", en: "New message (app minimized, click to open)" },
    Entry { key: K_CHANNEL_GENERIC_WECHAT, zh: "你收到了一条消息。", en: "You have a new message." },
    Entry { key: K_TODO_TITLE, zh: "MLand 添加待办", en: "MLand Add todo" },
    Entry { key: K_TODO_PROMPT, zh: "请输入待办内容（Enter 确认 / Esc 取消）：", en: "Enter todo text (Enter to confirm / Esc to cancel):" },
    Entry { key: K_TODO_OK, zh: "确定", en: "OK" },
    Entry { key: K_TODO_CANCEL, zh: "取消", en: "Cancel" },
    Entry { key: K_DLG_EXPORT_LOGS_FOLDER, zh: "选择日志导出位置", en: "Choose log export folder" },
    Entry { key: K_DLG_EXPORT_SETTINGS, zh: "导出 MLand 设置", en: "Export MLand settings" },
    Entry { key: K_DLG_IMPORT_SETTINGS, zh: "导入 MLand 设置", en: "Import MLand settings" },
    Entry { key: K_NOUN_FOLDER, zh: "文件夹", en: "folder" },
    Entry { key: K_NOUN_FILE, zh: "文件", en: "file" },
    Entry { key: K_NOUN_SAVE_PATH, zh: "保存路径", en: "save path" },
    Entry { key: K_FILTER_SETTINGS, zh: "MLand 设置 (*.json)", en: "MLand settings (*.json)" },
    Entry { key: K_ERR_COM_INIT, zh: "COM 初始化失败（0x{}）", en: "COM init failed (0x{})" },
    Entry { key: K_ERR_FOLDER_DIALOG_CREATE, zh: "创建文件夹选择框失败（0x{}）", en: "Failed to create folder picker (0x{})" },
    Entry { key: K_ERR_PICKER_OPTIONS_READ, zh: "读取选择框选项失败（0x{}）", en: "Failed to read picker options (0x{})" },
    Entry { key: K_ERR_PICKER_OPTIONS_SET, zh: "设置选择框选项失败（0x{}）", en: "Failed to set picker options (0x{})" },
    Entry { key: K_ERR_FOLDER_DIALOG_FAILED, zh: "文件夹选择框失败（0x{}）", en: "Folder picker failed (0x{})" },
    Entry { key: K_ERR_FILE_DIALOG_CREATE, zh: "创建文件选择框失败（0x{}）", en: "Failed to create file picker (0x{})" },
    Entry { key: K_ERR_FILE_DIALOG_FAILED, zh: "文件选择框失败（0x{}）", en: "File picker failed (0x{})" },
    Entry { key: K_ERR_SAVE_DIALOG_CREATE, zh: "创建保存框失败（0x{}）", en: "Failed to create save dialog (0x{})" },
    Entry { key: K_ERR_SAVE_DIALOG_FAILED, zh: "保存框失败（0x{}）", en: "Save dialog failed (0x{})" },
    Entry { key: K_ERR_READ_SELECTION, zh: "读取选择的{}失败（0x{}）", en: "Failed to read selected {} (0x{})" },
    Entry { key: K_ERR_READ_PATH, zh: "读取{}路径失败（0x{}）", en: "Failed to read {} path (0x{})" },
    Entry { key: K_ERR_PATH_EMPTY, zh: "{}路径为空", en: "{} path is empty" },
    Entry { key: K_ERR_PATH_NOT_UTF16, zh: "{}路径不是合法 UTF-16", en: "{} path is not valid UTF-16" },
    Entry { key: K_ERR_SETTINGS_EMPTY, zh: "文件为空", en: "File is empty" },
    Entry { key: K_ERR_FILE_VERSION_INVALID, zh: "文件版本号非法：{}", en: "Invalid file version: {}" },
    Entry { key: K_ERR_FILE_VERSION_TOO_NEW, zh: "文件版本 {} 高于当前支持的版本 {}，请升级 MLand 后再导入", en: "File version {} is newer than supported version {}; please upgrade MLand before importing" },
    Entry { key: K_ERR_NOT_SETTINGS_EXPORT, zh: "不是 MLand 设置导出文件（缺少 settings 对象）", en: "Not an MLand settings export (missing settings object)" },
    Entry { key: K_ERR_NO_KNOWN_FIELDS, zh: "文件里没有可识别的 MLand 设置字段", en: "No recognizable MLand settings fields in the file" },
    Entry { key: K_ERR_FILE_TOO_LARGE, zh: "文件过大（{} 字节，上限 {} 字节）", en: "File too large ({} bytes, limit {} bytes)" },
    Entry { key: K_ERR_NOT_UTF8, zh: "文件不是合法 UTF-8 编码", en: "File is not valid UTF-8" },
    Entry { key: K_ERR_READ_FILE, zh: "无法读取文件 {}：{}", en: "Failed to read file {}: {}" },
    Entry { key: K_ERR_READ_FILE_FAILED, zh: "读取文件失败 {}：{}", en: "Failed to read file {}: {}" },
    Entry { key: K_ERR_EXPORT_DIR_CREATE, zh: "创建导出目录失败 {}：{}", en: "Failed to create export directory {}: {}" },
    Entry { key: K_ERR_EXPORT_WRITE, zh: "写入设置文件失败 {}：{}", en: "Failed to write settings file {}: {}" },
    Entry { key: K_ERR_LOGS_DIR_CREATE, zh: "无法创建导出目录 {}: {}", en: "Failed to create export directory {}: {}" },
    Entry { key: K_ERR_LOGS_DIR_READ, zh: "无法读取导出目录 {}: {}", en: "Failed to read export directory {}: {}" },
    Entry { key: K_ERR_LOGS_DIR_EMPTY, zh: "导出目录为空", en: "Export directory is empty" },
    Entry { key: K_ERR_LOGS_FILE_WRITE, zh: "无法写入 {}: {}", en: "Failed to write {}: {}" },
    Entry { key: K_MB_EXPORT_LOGS_TITLE, zh: "MLand — 导出日志", en: "MLand - Export logs" },
    Entry { key: K_MB_EXPORT_LOGS_OK, zh: "日志已导出到：\n{}\n\n文件数 {}\n\n是否打开文件夹？", en: "Logs exported to:\n{}\n\nFiles: {}\n\nOpen the folder?" },
    Entry { key: K_MB_EXPORT_LOGS_FAIL_TITLE, zh: "MLand — 导出日志失败", en: "MLand - Export logs failed" },
    Entry { key: K_MB_EXPORT_LOGS_FAIL, zh: "导出日志失败：\n{}", en: "Failed to export logs:\n{}" },
    Entry { key: K_MB_EXPORT_SETTINGS_TITLE, zh: "MLand — 导出设置", en: "MLand - Export settings" },
    Entry { key: K_MB_EXPORT_SETTINGS_OK, zh: "设置已导出到：\n{}\n\n共 {} 项设置（文件版本 {}）", en: "Settings exported to:\n{}\n\n{} settings (file version {})" },
    Entry { key: K_MB_EXPORT_SETTINGS_FAIL_TITLE, zh: "MLand — 导出设置失败", en: "MLand - Export settings failed" },
    Entry { key: K_MB_EXPORT_SETTINGS_FAIL, zh: "导出设置失败：\n{}", en: "Failed to export settings:\n{}" },
    Entry { key: K_MB_IMPORT_SETTINGS_TITLE, zh: "MLand — 导入设置", en: "MLand - Import settings" },
    Entry { key: K_MB_IMPORT_SETTINGS_OK, zh: "设置导入成功：\n已应用 {} 项设置\n\n来源：MLand {} / 文件版本 {}", en: "Settings imported:\n{} settings applied\n\nSource: MLand {} / file version {}" },
    Entry { key: K_MB_IMPORT_SETTINGS_FAIL_TITLE, zh: "MLand — 导入设置失败", en: "MLand - Import settings failed" },
    Entry { key: K_MB_IMPORT_SETTINGS_FAIL, zh: "导入设置失败：\n{}", en: "Failed to import settings:\n{}" },
    Entry { key: K_GROUP_PUSH, zh: "本地推送", en: "Local push" },
    Entry { key: K_ROW_PUSH_ENABLED, zh: "启用本地推送", en: "Enable local push" },
    Entry { key: K_DESC_PUSH_ENABLED, zh: "允许本机脚本/Agent 推送", en: "Let local scripts/agents push" },
    Entry { key: K_ROW_PUSH_ADDR, zh: "推送地址", en: "Push address" },
    Entry { key: K_DESC_PUSH_ADDR, zh: "仅本机回环可访问", en: "Loopback only (this PC)" },
    Entry { key: K_ROW_PUSH_TEST, zh: "发送测试通知", en: "Send test notification" },
    Entry { key: K_DESC_PUSH_TEST, zh: "推一条测试消息验证", en: "Push a test message" },
    Entry { key: K_PUSH_DEFAULT_APP, zh: "推送", en: "Push" },
    Entry { key: K_PUSH_TEST_TITLE, zh: "MLand 本地推送测试", en: "MLand local push test" },
    Entry { key: K_PUSH_TEST_BODY, zh: "本地推送已接通：这条消息来自设置窗的「发送测试通知」。", en: "Local push works: this message was sent from Settings → Send test notification." },
    Entry { key: K_MB_PUSH_TEST_FAIL_TITLE, zh: "MLand — 本地推送", en: "MLand - Local push" },
    Entry { key: K_MB_PUSH_TEST_FAIL, zh: "发送测试通知失败：\n{}\n\n请确认「本地推送」已开启，且 MLand 正在运行。", en: "Failed to send test notification:\n{}\n\nMake sure Local push is enabled and MLand is running." },
    Entry { key: K_ROW_UPDATE_STATUS, zh: "更新状态", en: "Update status" },
    Entry { key: K_ROW_UPDATE_NOW, zh: "检查更新", en: "Check for updates" },
    Entry { key: K_DESC_UPDATE_STATUS, zh: "检查并安装新版本", en: "Check for a new version" },
    Entry { key: K_DESC_UPDATE_NOW, zh: "下载、校验并安装新版本", en: "Download, verify and install" },
    Entry { key: K_UNKNOWN, zh: "未知", en: "Unknown" },
];

// ---------------------------------------------------------------- Choice / Action 选项组
//
// Choice 行与 Action 行的 options 需要 `&'static [&'static str]`（壳的 `Row.options` 类型），
// 不能由运行期 `t()` 现拼；因此选项组在这里以 zh/en **等长并列数组** 定义，settings_content
// 按当前语言取整片。单测守护：等长/非空/en 无 CJK/Action 的 key（第 3 项）中英一致。

/// 一组选项（Choice 或 Action 的 `[待命, 确认, key]`）。
pub struct OptionSet {
    pub zh: &'static [&'static str],
    pub en: &'static [&'static str],
}

impl OptionSet {
    /// 取指定语言的选项切片。
    pub fn get(&self, lang: Lang) -> &'static [&'static str] {
        match lang {
            Lang::Zh => self.zh,
            Lang::En => self.en,
        }
    }

    /// Action 行的动作 key（`options[2]`，中英一致；非 Action 组返回 None）。
    pub fn action_key(&self) -> Option<&'static str> {
        if self.zh.len() == 3 && self.zh[2].contains('-') {
            Some(self.zh[2])
        } else {
            None
        }
    }
}

/// 色调（顺序 = `ToneMode::index`：0 通透 / 1 深色 / 2 跟随系统）。
pub static TONE_OPTIONS: OptionSet = OptionSet {
    zh: &["通透", "深色", "跟随系统"],
    en: &["Clear", "Dark", "Auto"],
};

/// 字体族（顺序 = `fonts::FontFamily::ALL`：系统默认 / 微软雅黑 / 思源黑体）。
/// en 受 Choice 胶囊 56 设计 px 限制：`Source Han` 放不下 → 缩写 `Source`。
pub static FONT_OPTIONS: OptionSet = OptionSet {
    zh: &["系统默认", "微软雅黑", "思源黑体"],
    en: &["System", "YaHei", "Source"],
};

/// 帧率上限（30 / 60 / 120 / 无上限）。
pub static FRAME_RATE_OPTIONS: OptionSet = OptionSet {
    zh: &["30", "60", "120", "无上限"],
    en: &["30", "60", "120", "No cap"],
};

/// 展开方式（0 = 点击展开 / 1 = 悬停展开）。
pub static EXPAND_OPTIONS: OptionSet = OptionSet {
    zh: &["点击展开", "悬停展开"],
    en: &["Click", "Hover"],
};

/// 界面语言（0 = zh-CN / 1 = en-US；英文界面用 `ZH | EN` 代码，`English` 恰好卡满 56 px）。
pub static LANGUAGE_OPTIONS: OptionSet = OptionSet {
    zh: &["中文", "英文"],
    en: &["ZH", "EN"],
};

/// v0.11.0 界面主题（顺序 = `UiTheme::index`：0 跟随系统 / 1 浅色 / 2 深色）。
/// 中文「跟随系统」54 px（与色调行同词，已验证放得进 56 px 胶囊文字槽）；英文均 < 40 px。
  pub static UI_THEME_OPTIONS: OptionSet = OptionSet {
      zh: &["跟随系统", "浅色", "深色"],
      en: &["Auto", "Light", "Dark"],
  };

  /// v0.19.0 主题图标（顺序 = `IconTheme::index`：0 深色 / 1 浅色）。
  pub static ICON_THEME_OPTIONS: OptionSet = OptionSet {
      zh: &["深色", "浅色"],
      en: &["Dark", "Light"],
  };

/// 动作行「恢复默认位置」：`[待命文字, 确认文字, 动作 key]`。
pub static ACTION_RESET: OptionSet = OptionSet {
    zh: &["恢复", "再点一次确认", "reset-pos"],
    en: &["Reset", "Confirm again", "reset-pos"],
};

/// 动作行「导出日志」（单击动作）。
pub static ACTION_EXPORT_LOGS: OptionSet = OptionSet {
    zh: &["导出…", "请稍候…", "export-logs"],
    en: &["Export…", "Please wait…", "export-logs"],
};

/// 动作行「导出设置」（单击动作）。
pub static ACTION_EXPORT_SETTINGS: OptionSet = OptionSet {
    zh: &["导出…", "请稍候…", "export-settings"],
    en: &["Export…", "Please wait…", "export-settings"],
};

/// 动作行「导入设置」（单击动作）。
pub static ACTION_IMPORT_SETTINGS: OptionSet = OptionSet {
    zh: &["导入…", "请稍候…", "import-settings"],
    en: &["Import…", "Please wait…", "import-settings"],
};

/// 动作行「发送测试通知」（单击动作；v0.13.0 本地推送）。
pub static ACTION_PUSH_TEST: OptionSet = OptionSet {
    zh: &["发送测试", "请稍候…", "push-test"],
    en: &["Test push", "Please wait…", "push-test"],
};

/// 动作行「检查更新」（v0.27.0 应用内更新；单击动作）。
pub static ACTION_UPDATE_NOW: OptionSet = OptionSet {
    zh: &["检查", "请稍候…", "update-now"],
    en: &["Check", "Please wait…", "update-now"],
};

/// 全部选项组（单测遍历用）。
#[cfg(test)]
pub static ALL_OPTION_SETS: &[&OptionSet] = &[
    &TONE_OPTIONS,
    &FONT_OPTIONS,
    &FRAME_RATE_OPTIONS,
    &EXPAND_OPTIONS,
      &LANGUAGE_OPTIONS,
      &UI_THEME_OPTIONS,
      &ICON_THEME_OPTIONS,
      &ACTION_RESET,
    &ACTION_EXPORT_LOGS,
    &ACTION_EXPORT_SETTINGS,
    &ACTION_IMPORT_SETTINGS,
    &ACTION_PUSH_TEST,
    &ACTION_UPDATE_NOW,
];

/// 当前语言（启动 / 设置热切换时由 `main.rs` 写入）。
static CURRENT: AtomicU8 = AtomicU8::new(0);

pub fn lang() -> Lang {
    Lang::from_index(CURRENT.load(Ordering::Relaxed) as i32)
}

pub fn set_lang(l: Lang) {
    CURRENT.store(l.index() as u8, Ordering::Relaxed);
}

fn lookup(key: &str) -> Option<&'static Entry> {
    TABLE.iter().find(|e| e.key == key)
}

/// en 缺失时回落 zh 的唯一取值点（单测用合成 Entry 覆盖）。
fn pick(entry: &'static Entry, lang: Lang) -> &'static str {
    match lang {
        Lang::En if !entry.en.is_empty() => entry.en,
        _ => entry.zh,
    }
}

/// 指定语言的文案。未知 key → 返回 key 本身（debug 构建断言，便于开发期发现漏配）。
pub fn t_in(lang: Lang, key: &'static str) -> &'static str {
    match lookup(key) {
        Some(entry) => pick(entry, lang),
        None => {
            debug_assert!(false, "i18n: missing key `{key}`");
            key
        }
    }
}

/// 当前语言的文案。
pub fn t(key: &'static str) -> &'static str {
    t_in(lang(), key)
}

/// 顺序替换模板里的 `{}` 占位符（MessageBox 正文等）。
pub fn fill(template: &str, args: &[&str]) -> String {
    let mut out = String::with_capacity(template.len() + args.iter().map(|a| a.len()).sum::<usize>());
    let mut rest = template;
    let mut i = 0usize;
    while let Some(pos) = rest.find("{}") {
        out.push_str(&rest[..pos]);
        out.push_str(args.get(i).copied().unwrap_or(""));
        rest = &rest[pos + 2..];
        i += 1;
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CJK 字符（含中文标点 / 全角形式）：en 文案里不允许出现。
    fn is_cjk(c: char) -> bool {
        matches!(c as u32,
            0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFFEF)
    }

    #[test]
    fn table_is_well_formed() {
        assert!(!TABLE.is_empty());
        let mut seen = std::collections::BTreeSet::new();
        for e in TABLE {
            assert!(!e.key.is_empty(), "空 key");
            assert!(seen.insert(e.key), "重复 key: {}", e.key);
            assert!(!e.zh.is_empty(), "zh 为空: {}", e.key);
            assert!(!e.en.is_empty(), "en 为空（本版要求全量翻译）: {}", e.key);
        }
        assert_eq!(TABLE.len(), ALL_KEYS.len(), "ALL_KEYS 与 TABLE 条数不一致");
        for (i, key) in ALL_KEYS.iter().enumerate() {
            assert_eq!(TABLE[i].key, *key, "ALL_KEYS[{i}] 与 TABLE 顺序不一致");
        }
        let all: std::collections::BTreeSet<&str> = ALL_KEYS.iter().copied().collect();
        let table: std::collections::BTreeSet<&str> = TABLE.iter().map(|e| e.key).collect();
        assert_eq!(all, table, "ALL_KEYS 与 TABLE key 集合不一致");
    }

    #[test]
    fn en_text_has_no_cjk() {
        for e in TABLE {
            if let Some(c) = e.en.chars().find(|c| is_cjk(*c)) {
                panic!("en 文案含中文/全角字符 key={} char={:?} text={:?}", e.key, c, e.en);
            }
        }
    }

    #[test]
    fn zh_and_en_are_different_where_expected() {
        // 品牌名/数字单位等允许中英相同（pt/%/s），其余必须不同（防止复制粘贴漏翻）。
        let allowed_same = [
            K_UNIT_PT,
            K_UNIT_PERCENT,
            K_UNIT_SEC,
        ];
        for e in TABLE {
            if allowed_same.contains(&e.key) {
                continue;
            }
            assert_ne!(e.zh, e.en, "zh/en 相同（疑似漏翻）: {}", e.key);
        }
    }

    #[test]
    fn lang_parse_default_and_invalid_fallback() {
        assert_eq!(Lang::default(), Lang::Zh);
        for (raw, want) in [
            (Some("zh-CN"), Lang::Zh),
            (Some("zh-cn"), Lang::Zh),
            (Some("ZH"), Lang::Zh),
            (Some(" en-US "), Lang::En),
            (Some("en"), Lang::En),
            (None, Lang::Zh),
            (Some(""), Lang::Zh),
            (Some("fr-FR"), Lang::Zh),
            (Some("english"), Lang::Zh),
        ] {
            assert_eq!(Lang::parse(raw), want, "raw={raw:?}");
        }
        assert_eq!(Lang::parse_opt(Some("fr-FR")), None);
        assert_eq!(Lang::parse_opt(None), None);
        assert_eq!(Lang::parse_opt(Some("en-us")), Some(Lang::En));
    }

    #[test]
    fn lang_index_roundtrip() {
        for lang in Lang::ALL {
            assert_eq!(Lang::from_index(lang.index()), lang);
        }
        assert_eq!(Lang::ALL[0], Lang::Zh, "Choice 下标 0 = 中文");
        assert_eq!(Lang::ALL[1], Lang::En, "Choice 下标 1 = English");
        assert_eq!(Lang::from_index(9), Lang::Zh, "越界回落中文");
        assert_eq!(Lang::from_index(-1), Lang::Zh);
        assert_eq!(Lang::Zh.as_str(), "zh-CN");
        assert_eq!(Lang::En.as_str(), "en-US");
    }

    #[test]
    fn en_missing_falls_back_to_zh() {
        // 合成 Entry（不放进 TABLE）：en 为空 → 回落 zh。
        static EMPTY_EN: Entry = Entry { key: "test.empty.en", zh: "中文", en: "" };
        static FILLED: Entry = Entry { key: "test.filled", zh: "中文", en: "English" };
        assert_eq!(pick(&EMPTY_EN, Lang::En), "中文");
        assert_eq!(pick(&EMPTY_EN, Lang::Zh), "中文");
        assert_eq!(pick(&FILLED, Lang::En), "English");
        assert_eq!(pick(&FILLED, Lang::Zh), "中文");
    }

    #[test]
    fn t_in_returns_language_variant() {
        assert_eq!(t_in(Lang::Zh, K_WINDOW_TITLE), "MLand 设置");
        assert_eq!(t_in(Lang::En, K_WINDOW_TITLE), "MLand Settings");
        assert_eq!(t_in(Lang::Zh, K_TRAY_QUIT), "退出");
        assert_eq!(t_in(Lang::En, K_TRAY_QUIT), "Quit");
        // 未知 key：debug 构建会断言；这里只验证 release 语义（返回 key 本身）。
        // （单测跑在 debug 下，跳过断言路径。）
    }

    #[test]
    fn fill_replaces_placeholders_in_order() {
        assert_eq!(fill("a{}b{}c", &["1", "2"]), "a1b2c");
        assert_eq!(fill("{} and {}", &["x", "y"]), "x and y");
        assert_eq!(fill("no placeholders", &[]), "no placeholders");
        // 参数不足：空串兜底，不 panic。
        assert_eq!(fill("{} {}", &["x"]), "x ");
        // 真实模板：中英各 3 个占位符。
        let zh = fill(t_in(Lang::Zh, K_MB_IMPORT_SETTINGS_OK), &["6", "0.9.1", "1"]);
        assert!(zh.contains("已应用 6 项设置"), "{zh}");
        assert!(zh.contains("来源：MLand 0.9.1 / 文件版本 1"), "{zh}");
        let en = fill(t_in(Lang::En, K_MB_IMPORT_SETTINGS_OK), &["6", "0.9.1", "1"]);
        assert!(en.contains("6 settings applied"), "{en}");
        assert!(en.contains("Source: MLand 0.9.1 / file version 1"), "{en}");
        assert!(!zh.chars().any(|c| c == '{'), "占位符未替换: {zh}");
    }

    #[test]
    fn templates_placeholder_count_is_consistent_between_languages() {
        // 带 {} 的模板：中英占位符个数必须一致（否则 fill 会错位）。
        for e in TABLE {
            let zh_n = e.zh.matches("{}").count();
            let en_n = e.en.matches("{}").count();
            assert_eq!(zh_n, en_n, "占位符个数不一致 key={} zh={:?} en={:?}", e.key, e.zh, e.en);
        }
    }

    #[test]
    fn option_sets_are_well_formed() {
        for set in ALL_OPTION_SETS {
            assert_eq!(set.zh.len(), set.en.len(), "选项组中英数量不一致: {:?}", set.zh);
            assert!(!set.zh.is_empty());
            for txt in set.zh {
                assert!(!txt.is_empty());
            }
            for txt in set.en {
                assert!(!txt.is_empty());
                assert!(!txt.chars().any(is_cjk), "en 选项含中文: {txt:?}");
            }
        }
    }

    #[test]
    fn option_sets_expected_shapes() {
        assert_eq!(TONE_OPTIONS.zh.len(), 3, "色调三档");
        assert_eq!(FONT_OPTIONS.zh.len(), 3, "字体族三档");
        assert_eq!(FRAME_RATE_OPTIONS.zh.len(), 4, "帧率四档");
        assert_eq!(EXPAND_OPTIONS.zh.len(), 2, "展开方式两档");
        assert_eq!(LANGUAGE_OPTIONS.zh.len(), 2, "语言两档");
          assert_eq!(UI_THEME_OPTIONS.zh.len(), 3, "界面主题三档");
          assert_eq!(UI_THEME_OPTIONS.get(Lang::Zh), &["跟随系统", "浅色", "深色"]);
          assert_eq!(UI_THEME_OPTIONS.get(Lang::En), &["Auto", "Light", "Dark"]);
          assert_eq!(ICON_THEME_OPTIONS.zh.len(), 2, "主题图标两档");
          assert_eq!(ICON_THEME_OPTIONS.get(Lang::Zh), &["深色", "浅色"]);
          assert_eq!(ICON_THEME_OPTIONS.get(Lang::En), &["Dark", "Light"]);
        for set in [&ACTION_RESET, &ACTION_EXPORT_LOGS, &ACTION_EXPORT_SETTINGS, &ACTION_IMPORT_SETTINGS] {
            assert_eq!(set.zh.len(), 3, "Action 行必须 [待命, 确认, key] 三项");
            assert_eq!(set.zh[2], set.en[2], "动作 key 中英必须一致");
            assert_eq!(Some(set.zh[2]), set.action_key());
        }
        assert_eq!(ACTION_PUSH_TEST.zh, &["发送测试", "请稍候…", "push-test"]);
        assert_eq!(ACTION_PUSH_TEST.en, &["Test push", "Please wait…", "push-test"]);
        assert_eq!(ACTION_PUSH_TEST.action_key(), Some("push-test"));
        assert_eq!(TONE_OPTIONS.action_key(), None, "非 Action 组没有动作 key");
        // 语言选项在各自界面里的显示：中文界面「中文/英文」，英文界面「ZH/EN」。
        assert_eq!(LANGUAGE_OPTIONS.get(Lang::Zh), &["中文", "英文"]);
        assert_eq!(LANGUAGE_OPTIONS.get(Lang::En), &["ZH", "EN"]);
        assert_eq!(ACTION_RESET.get(Lang::En), &["Reset", "Confirm again", "reset-pos"]);
        assert_eq!(FRAME_RATE_OPTIONS.get(Lang::En)[3], "No cap");
        assert_eq!(FONT_OPTIONS.get(Lang::En)[2], "Source");
    }

    /// v0.9.2：设置窗内 MessageBox 的标题/正文模板两种语言都齐备
    /// （真实弹窗由 `settings_io::run_*_ui` / `log_export::run_export_ui` 现取这些 key）。
    #[test]
    fn message_box_templates_are_bilingual() {
        let cases: &[(&str, &[&str], &[&str])] = &[
            (
                K_MB_EXPORT_LOGS_OK,
                &["日志已导出到", "文件数", "是否打开文件夹"],
                &["Logs exported to", "Files:", "Open the folder"],
            ),
            (
                K_MB_EXPORT_LOGS_FAIL,
                &["导出日志失败"],
                &["Failed to export logs"],
            ),
            (
                K_MB_EXPORT_SETTINGS_OK,
                &["设置已导出到", "项设置", "文件版本"],
                &["Settings exported to", "settings", "file version"],
            ),
            (
                K_MB_EXPORT_SETTINGS_FAIL,
                &["导出设置失败"],
                &["Failed to export settings"],
            ),
            (
                K_MB_IMPORT_SETTINGS_OK,
                &["设置导入成功", "已应用", "来源"],
                &["Settings imported", "settings applied", "Source"],
            ),
            (
                K_MB_IMPORT_SETTINGS_FAIL,
                &["导入设置失败"],
                &["Failed to import settings"],
            ),
        ];
        for (key, zh_needles, en_needles) in cases {
            let zh = t_in(Lang::Zh, key);
            let en = t_in(Lang::En, key);
            for needle in *zh_needles {
                assert!(zh.contains(needle), "zh 模板缺 {needle:?}: key={key} text={zh:?}");
            }
            for needle in *en_needles {
                assert!(en.contains(needle), "en 模板缺 {needle:?}: key={key} text={en:?}");
            }
        }
        // 标题：中文「MLand — …」，英文「MLand - …」。
        for key in [
            K_MB_EXPORT_LOGS_TITLE,
            K_MB_EXPORT_LOGS_FAIL_TITLE,
            K_MB_EXPORT_SETTINGS_TITLE,
            K_MB_EXPORT_SETTINGS_FAIL_TITLE,
            K_MB_IMPORT_SETTINGS_TITLE,
            K_MB_IMPORT_SETTINGS_FAIL_TITLE,
        ] {
            assert!(t_in(Lang::Zh, key).starts_with("MLand — "), "zh 标题: {key}");
            assert!(t_in(Lang::En, key).starts_with("MLand - "), "en 标题: {key}");
        }
    }
}
