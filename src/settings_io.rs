//! v0.9.0 设置个性化（第一批 B）：**设置导出 / 导入**（JSON）。
//!
//! 导出文件格式（UTF-8，字段与 `settings.json` 完全一致，外层带版本信封）：
//!
//! ```json
//! {
//!   "mlandSettingsVersion": 1,
//!   "appVersion": "0.8.2",
//!   "exportedAt": "2026-12-13T16:40:00+08:00",
//!   "settings": {
//!     "collapsedW": 340,
//!     … 全量字段（= `settings::KNOWN_KEY_COUNT` 29 键，含 fontFamily / 3 个通道开关 / pushEnabled / language / uiTheme）…
//!   }
//! }
//! ```
//!
//! 导入规则（lead 确认口径）：
//! - **严格校验信封**：必须是 UTF-8、≤1 MiB、含 `settings` 对象、`mlandSettingsVersion` ≤ 当前版本；
//!   文件版本更高 → 拒绝并提示升级；
//! - **字段宽松回退**：`settings` 内未知字段忽略；缺键 / 非法值 → 该字段回退默认；
//!   数值越界 → 复用 `Settings::clamp()` 夹取（`settings::parse_lenient`）；
//! - 应用路径 = 与设置窗改动完全相同的 `apply_settings_from_ui`（clamp + 落盘 + 热生效）；
//! - 导入成功后经 `settings_ui::request_content_refresh()`（PostMessage 延迟）刷新设置窗行值；
//! - 取消选择框 → **静默**（只记日志，不弹任何框）；失败 → MessageBox 显示可读原因。
//!
//! 导出内容只有 UI 参数（尺寸/材质/字体/行为开关），不含账号、路径、通知内容等隐私数据。

use std::path::Path;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
use windows::Win32::UI::WindowsAndMessaging::{
    MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND, MESSAGEBOX_STYLE,
};

/// 导出文件格式版本（信封里的 `mlandSettingsVersion`）。字段增删/语义变化时 +1。
pub(crate) const SETTINGS_FILE_VERSION: u32 = 1;
/// 导入文件大小上限：设置 JSON 只有几百字节，1 MiB 足够并防误选大文件。
const MAX_IMPORT_BYTES: u64 = 1 << 20;
/// 默认导出文件名。
const DEFAULT_EXPORT_NAME: &str = "settings.json";
/// 文件类型过滤（中文名 + 通配）。
const FILTER_EXT: &str = "*.json";

/// v0.9.2：文件类型过滤名按当前界面语言现取（中英表 `K_FILTER_SETTINGS`）。
fn filter_name() -> &'static str {
    crate::i18n::t(crate::i18n::K_FILTER_SETTINGS)
}

/// 两参占位模板（`{}` 顺序替换）。
fn fill2(key: &'static str, a: &str, b: &str) -> String {
    crate::i18n::fill(crate::i18n::t(key), &[a, b])
}

// ---------------------------------------------------------------- 导出（纯函数 + 文件）

/// 导出文件文本（UTF-8；`exportedAt` 为本地时间 ISO-8601 带时区偏移）。
///
/// 纯函数（时间除外），单测直接断言内容/往返。
pub(crate) fn render_export(s: &crate::settings::Settings) -> String {
    // 内层 settings 对象 = settings.json 逐字段渲染，再整体缩进 2 格嵌进信封。
    let body = crate::settings::render(s);
    let indented = body
        .lines()
        .enumerate()
        // 首行是内层 `{`：紧跟在 `"settings": ` 后面，不再缩进；其余行整体缩进 2 格。
        .map(|(i, line)| if i == 0 { line.to_string() } else { format!("  {line}") })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "{{\n  \"mlandSettingsVersion\": {},\n  \"appVersion\": \"{}\",\n  \"exportedAt\": \"{}\",\n  \"settings\": {}\n}}\n",
        SETTINGS_FILE_VERSION,
        crate::text::APP_VERSION,
        exported_at_now(),
        indented
    )
}

/// 导出写盘（目录不存在则创建；`path` 是完整文件路径）。
pub(crate) fn export_to(
    path: &Path,
    s: &crate::settings::Settings,
) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|e| fill2(crate::i18n::K_ERR_EXPORT_DIR_CREATE, &parent.display().to_string(), &e.to_string()))?;
        }
    }
    let text = render_export(s);
    std::fs::write(path, text)
        .map_err(|e| fill2(crate::i18n::K_ERR_EXPORT_WRITE, &path.display().to_string(), &e.to_string()))
}

/// 导出设置条数（成功提示用）。
pub(crate) fn exported_key_count() -> usize {
    crate::settings::KNOWN_KEY_COUNT
}

// ---------------------------------------------------------------- 导入（解析 + 校验）

/// 导入结果（UI/验收钩子共用）。
#[derive(Debug)]
pub(crate) struct ImportOutcome {
    /// 解析并 clamp 后的设置（尚未应用）。
    pub settings: crate::settings::Settings,
    /// 识别到的已知设置字段数（成功提示「已应用 N 项设置」）。
    pub keys: usize,
    /// 导出方 app 版本（信封 `appVersion`；缺失为空串）。
    pub app_version: String,
    /// 信封格式版本（缺失按 1）。
    pub file_version: u32,
    /// 导出时间（信封 `exportedAt`；缺失为空串）。
    pub exported_at: String,
    /// v0.13.0：导入文件里没有 `pushEnabled`（v0.12.x 及更早导出）→ 应用时保留当前本地推送开关，
    /// 避免导入旧设置时静默重新开启回环监听（见 `run_import_ui` / `--test-import-settings`）。
    pub missing_push_enabled: bool,
}

/// 从文本解析导入文件（纯函数；不碰文件系统）。
pub(crate) fn import_from_text(text: &str) -> Result<ImportOutcome, String> {
    // 允许带 UTF-8 BOM（记事本另存常见）。
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    if text.trim().is_empty() {
        return Err(crate::i18n::t(crate::i18n::K_ERR_SETTINGS_EMPTY).to_string());
    }
    let file_version = match crate::settings::json_int(text, "mlandSettingsVersion") {
        Some(v) if v < 0 => {
            return Err(fill2(
                crate::i18n::K_ERR_FILE_VERSION_INVALID,
                &v.to_string(),
                "",
            ))
        }
        Some(v) if v as u32 > SETTINGS_FILE_VERSION => {
            return Err(fill2(
                crate::i18n::K_ERR_FILE_VERSION_TOO_NEW,
                &v.to_string(),
                &SETTINGS_FILE_VERSION.to_string(),
            ));
        }
        Some(v) => v as u32,
        None => SETTINGS_FILE_VERSION,
    };
    let Some(body) = extract_settings_object(text) else {
        return Err(crate::i18n::t(crate::i18n::K_ERR_NOT_SETTINGS_EXPORT).to_string());
    };
    let app_version = crate::settings::json_string(text, "appVersion").unwrap_or_default();
    let exported_at = crate::settings::json_string(text, "exportedAt").unwrap_or_default();
    let (settings, keys) = crate::settings::parse_lenient(body);
    if keys == 0 {
        return Err(crate::i18n::t(crate::i18n::K_ERR_NO_KNOWN_FIELDS).to_string());
    }
    let missing_push_enabled = crate::settings::json_bool(body, "pushEnabled").is_none();
    Ok(ImportOutcome {
        settings,
        keys,
        app_version,
        file_version,
        exported_at,
        missing_push_enabled,
    })
}

/// 读文件 + 大小/编码校验 + [`import_from_text`]。
pub(crate) fn import_from(path: &Path) -> Result<ImportOutcome, String> {
    let meta = std::fs::metadata(path)
        .map_err(|e| fill2(crate::i18n::K_ERR_READ_FILE, &path.display().to_string(), &e.to_string()))?;
    if meta.len() > MAX_IMPORT_BYTES {
        return Err(fill2(
            crate::i18n::K_ERR_FILE_TOO_LARGE,
            &meta.len().to_string(),
            &MAX_IMPORT_BYTES.to_string(),
        ));
    }
    let bytes = std::fs::read(path)
        .map_err(|e| fill2(crate::i18n::K_ERR_READ_FILE_FAILED, &path.display().to_string(), &e.to_string()))?;
    let text = String::from_utf8(bytes)
        .map_err(|_| crate::i18n::t(crate::i18n::K_ERR_NOT_UTF8).to_string())?;
    import_from_text(&text)
}

/// 从信封文本里取出 `"settings": {…}` 的对象原文（括号配对；字符串内的括号不计数）。
///
/// 返回的切片包含外层 `{`/`}`。找不到 `settings` 键/不是对象/括号不闭合 → None。
fn extract_settings_object(text: &str) -> Option<&str> {
    let needle = "\"settings\"";
    let idx = text.find(needle)? + needle.len();
    let rest = text[idx..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    if !rest.starts_with('{') {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&rest[..i + 1]);
                }
            }
            _ => {}
        }
    }
    None
}

/// 本地时间 ISO-8601（带数字时区偏移，如 `2026-12-13T16:40:00+08:00`）。
///
/// 用 `GetLocalTime` + `GetTimeZoneInformation`：`Bias` 语义是 UTC − 本地（分钟），
/// 所以本地相对 UTC 的偏移 = −(Bias + 夏令时 Bias)。返回 `*:MM` 以外的任何异常都退化为 `+00:00`。
fn exported_at_now() -> String {
    let st = unsafe { GetLocalTime() };
    let mut tz = TIME_ZONE_INFORMATION::default();
    let id = unsafe { GetTimeZoneInformation(&mut tz) };
    // TIME_ZONE_ID_DAYLIGHT = 2（Windows SDK 定义；这里按文档值比较，避免多开 feature）。
    let daylight = id == 2;
    let bias_min = if daylight {
        tz.Bias + tz.DaylightBias
    } else {
        tz.Bias
    };
    let offset_min = -bias_min;
    let sign = if offset_min >= 0 { '+' } else { '-' };
    let abs = offset_min.unsigned_abs();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{}{:02}:{:02}",
        st.wYear,
        st.wMonth,
        st.wDay,
        st.wHour,
        st.wMinute,
        st.wSecond,
        sign,
        abs / 60,
        abs % 60
    )
}

// ---------------------------------------------------------------- UI 流程（设置窗动作行）

/// 「导出设置」动作行完整流程：保存框 → 写 JSON → MessageBox（成功含条数 / 失败含原因）。
/// 用户取消保存框 → 只记日志、**不弹错误**。
pub(crate) fn run_export_ui(owner: Option<HWND>) {
    use crate::i18n as t;
    let picked = crate::file_pick::pick_save_file(
        owner,
        t::t(t::K_DLG_EXPORT_SETTINGS),
        DEFAULT_EXPORT_NAME,
        filter_name(),
        FILTER_EXT,
    );
    match picked {
        Ok(None) => crate::logline!("export settings cancelled"),
        Ok(Some(path)) => {
            let s = crate::app_settings();
            match export_to(&path, &s) {
                Ok(()) => {
                    let keys = exported_key_count();
                    crate::logline!(
                        "export settings ui done path={} keys={} version={}",
                        path.display(),
                        keys,
                        SETTINGS_FILE_VERSION
                    );
                    let text = t::fill(
                        t::t(t::K_MB_EXPORT_SETTINGS_OK),
                        &[
                            &path.display().to_string(),
                            &keys.to_string(),
                            &SETTINGS_FILE_VERSION.to_string(),
                        ],
                    );
                    let style =
                        MESSAGEBOX_STYLE(MB_OK.0 | MB_ICONINFORMATION.0 | MB_SETFOREGROUND.0);
                    let _ = crate::file_pick::message_box(
                        owner,
                        &text,
                        t::t(t::K_MB_EXPORT_SETTINGS_TITLE),
                        style,
                    );
                }
                Err(e) => {
                    crate::logline!("export settings failed path={}: {e}", path.display());
                    show_error(
                        owner,
                        t::t(t::K_MB_EXPORT_SETTINGS_FAIL_TITLE),
                        &t::fill(t::t(t::K_MB_EXPORT_SETTINGS_FAIL), &[&e]),
                    );
                }
            }
        }
        Err(e) => {
            crate::logline!("export settings picker failed: {e}");
            show_error(
                owner,
                t::t(t::K_MB_EXPORT_SETTINGS_FAIL_TITLE),
                &t::fill(t::t(t::K_MB_EXPORT_SETTINGS_FAIL), &[&e]),
            );
        }
    }
}

/// 「导入设置」动作行完整流程：打开框 → 解析校验 → 热应用 + 落盘 → 刷新设置窗行 →
/// MessageBox（成功含版本/条数 / 失败含原因）。用户取消打开框 → 静默。
pub(crate) fn run_import_ui(owner: Option<HWND>) {
    use crate::i18n as t;
    let picked = crate::file_pick::pick_open_file(
        owner,
        t::t(t::K_DLG_IMPORT_SETTINGS),
        filter_name(),
        FILTER_EXT,
    );
    match picked {
        Ok(None) => crate::logline!("import settings cancelled"),
        Ok(Some(path)) => match import_from(&path) {
            Ok(outcome) => {
                let keys = outcome.keys;
                let app_version = if outcome.app_version.is_empty() {
                    t::t(t::K_UNKNOWN).to_string()
                } else {
                    outcome.app_version.clone()
                };
                let file_version = outcome.file_version;
                // v0.13.0：旧版导出没有 pushEnabled → 保留当前本地推送开关（不静默打开回环端口）。
                let mut imported = outcome.settings;
                if outcome.missing_push_enabled {
                    imported.push_enabled = crate::app_settings().push_enabled;
                    crate::logline!(
                        "import settings: pushEnabled missing (old export) -> keep current={}",
                        imported.push_enabled as i32
                    );
                }
                // 与设置窗改动完全相同的热生效路径（clamp + 存盘 + 岛/字号/字体/自启等）。
                crate::apply_settings_from_ui(imported);
                // 设置窗开着的场合：延迟重装行数据，让右侧值立刻变成导入后的值。
                crate::settings_ui::request_content_refresh();
                crate::logline!(
                    "import settings ui ok path={} keys={} appVersion={} fileVersion={} exportedAt=\"{}\"",
                    path.display(),
                    keys,
                    app_version,
                    file_version,
                    outcome.exported_at
                );
                let text = t::fill(
                    t::t(t::K_MB_IMPORT_SETTINGS_OK),
                    &[&keys.to_string(), &app_version, &file_version.to_string()],
                );
                let style =
                    MESSAGEBOX_STYLE(MB_OK.0 | MB_ICONINFORMATION.0 | MB_SETFOREGROUND.0);
                let _ = crate::file_pick::message_box(
                    owner,
                    &text,
                    t::t(t::K_MB_IMPORT_SETTINGS_TITLE),
                    style,
                );
            }
            Err(e) => {
                crate::logline!("import settings failed path={}: {e}", path.display());
                show_error(
                    owner,
                    t::t(t::K_MB_IMPORT_SETTINGS_FAIL_TITLE),
                    &t::fill(t::t(t::K_MB_IMPORT_SETTINGS_FAIL), &[&e]),
                );
            }
        },
        Err(e) => {
            crate::logline!("import settings picker failed: {e}");
            show_error(
                owner,
                t::t(t::K_MB_IMPORT_SETTINGS_FAIL_TITLE),
                &t::fill(t::t(t::K_MB_IMPORT_SETTINGS_FAIL), &[&e]),
            );
        }
    }
}

/// 统一错误 MessageBox（失败不 panic、不阻断设置窗）。
fn show_error(owner: Option<HWND>, caption: &str, text: &str) {
    let style = MESSAGEBOX_STYLE(MB_OK.0 | MB_ICONERROR.0 | MB_SETFOREGROUND.0);
    let _ = crate::file_pick::message_box(owner, text, caption, style);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{render, Settings, KNOWN_KEY_COUNT};

    /// 造一份非默认设置（覆盖全部字段，方便断言往返）。
    fn custom_settings() -> Settings {
        let mut s = Settings::default();
        s.collapsed_w = 400;
        s.collapsed_h = 44;
        s.expanded_w = 700;
        s.expanded_h = 380;
        s.radius = 66.0;
        s.band = 50.0;
        s.ca = 9.0;
        s.tone_mode = crate::settings::ToneMode::Dark;
        s.font_scale = 1.2;
        s.font_family = crate::fonts::FontFamily::Yahei;
        s.autostart = true;
        s.tuck_delay_secs = 8;
        s.tuck_never = true;
        s.expand_mode = crate::settings::ExpandMode::Click;
        s.hover_expand_secs = 7;
        s.auto_collapse_secs = 9;
        s.messages_rows = 5;
        s.auto_pop_notifications = false;
        s.auto_pop_secs = 3;
        s.lyrics_lines = 7;
        s.lyrics_offset_secs = -1.5;
        s.frame_rate_cap = 120;
        s.qq_channel_enabled = false;
        s.wechat_channel_enabled = false;
        s.channel_poll_fallback = false;
        s.ui_theme = crate::settings::UiTheme::Dark;
        s.clamp();
        s
    }

    /// 导出信封：版本/字段/时间格式正确，`settings` 含全量字段。
    #[test]
    fn export_envelope_contains_version_and_all_fields() {
        let text = render_export(&custom_settings());
        assert!(text.contains("\"mlandSettingsVersion\": 1"), "{text}");
        assert!(
            text.contains(&format!("\"appVersion\": \"{}\"", crate::text::APP_VERSION)),
            "appVersion 必须是当前版本: {text}"
        );
        assert!(text.contains("\"settings\": {"), "settings 对象: {text}");
        // 全量字段：内层 settings 对象渲染出的键数 == KNOWN_KEY_COUNT。
        let body = extract_settings_object(&text).expect("settings 对象存在");
        assert_eq!(
            body.matches("\":").count(),
            KNOWN_KEY_COUNT,
            "settings 字段数: {body}"
        );
        for key in [
            "\"fontFamily\"",
            "\"qqChannelEnabled\"",
            "\"wechatChannelEnabled\"",
            "\"channelPollFallback\"",
            "\"uiTheme\"",
        ] {
            assert!(body.contains(key), "缺字段 {key}: {body}");
        }
        // exportedAt 是带时区偏移的 ISO-8601（yyyy-MM-ddTHH:mm:ss±HH:MM）。
        let ts = crate::settings::json_string(&text, "exportedAt").expect("exportedAt");
        assert_eq!(ts.len(), 25, "ISO 长度: {ts}");
        assert_eq!(&ts[4..5], "-");
        assert_eq!(&ts[7..8], "-");
        assert_eq!(&ts[10..11], "T");
        assert_eq!(&ts[13..14], ":");
        assert_eq!(&ts[16..17], ":");
        assert!(ts[19..].starts_with('+') || ts[19..].starts_with('-'), "时区偏移: {ts}");
        assert_eq!(&ts[22..23], ":");
    }

    /// 导出 → 导入往返：所有字段逐字节一致。
    #[test]
    fn export_import_roundtrip_restores_all_fields() {
        let want = custom_settings();
        let text = render_export(&want);
        let outcome = import_from_text(&text).expect("roundtrip import");
        assert_eq!(outcome.keys, KNOWN_KEY_COUNT, "识别全部字段");
        assert_eq!(outcome.file_version, SETTINGS_FILE_VERSION);
        assert_eq!(outcome.app_version, crate::text::APP_VERSION);
        assert!(!outcome.exported_at.is_empty());
        assert_eq!(render(&outcome.settings), render(&want), "字段往返必须一致");
    }

    /// 缺少 `settings` 对象 / 空文件 / 纯垃圾 → 可读错误（不 panic）。
    #[test]
    fn import_rejects_malformed_files() {
        let err = import_from_text("").expect_err("空文件");
        assert!(err.contains("为空"), "{err}");
        let err = import_from_text("not a json at all").expect_err("垃圾文本");
        assert!(err.contains("settings"), "{err}");
        let err = import_from_text("{\"mlandSettingsVersion\": 1}").expect_err("缺 settings 对象");
        assert!(err.contains("settings"), "{err}");
        // settings 存在但不是对象。
        let err = import_from_text("{\"settings\": 42}").expect_err("settings 不是对象");
        assert!(err.contains("settings"), "{err}");
        // settings 对象里 0 个可识别字段。
        let err = import_from_text("{\"settings\": {\"unknownKey\": 1}}").expect_err("0 个已知字段");
        assert!(err.contains("没有可识别"), "{err}");
    }

    /// 文件版本高于当前 → 拒绝并提示升级；缺版本键 → 按当前版本接受。
    #[test]
    fn import_rejects_newer_file_version() {
        let text = render_export(&Settings::default())
            .replace("\"mlandSettingsVersion\": 1", "\"mlandSettingsVersion\": 99");
        let err = import_from_text(&text).expect_err("版本 99 必须拒绝");
        assert!(err.contains("99"), "{err}");
        assert!(err.contains("升级"), "{err}");

        let text = render_export(&Settings::default()).replace(
            "  \"mlandSettingsVersion\": 1,\n",
            "",
        );
        let outcome = import_from_text(&text).expect("缺版本键按当前版本接受");
        assert_eq!(outcome.file_version, SETTINGS_FILE_VERSION);
        assert_eq!(outcome.keys, KNOWN_KEY_COUNT);
    }

    /// 缺字段 → 该字段默认；非法值 → 该字段默认；越界 → clamp（其它字段保持文件值）。
    #[test]
    fn import_lenient_missing_invalid_and_out_of_range() {
        let want = custom_settings();
        let text = render_export(&want)
            // 缺 collapsedW（文件里是 400）→ 默认 340
            .replace("    \"collapsedW\": 400,\n", "")
            // 非法 radius（文件里是 66.00）→ 默认 55
            .replace("\"radius\": 66.00", "\"radius\": \"oops\"")
            // 越界 messagesRows（文件里是 5）→ clamp 到 5 不变；把 band 改 999 → clamp 100
            .replace("\"band\": 50.00", "\"band\": 999.00");
        let outcome = import_from_text(&text).expect("容错导入");
        assert_eq!(outcome.settings.collapsed_w, 340, "缺键 → 默认");
        assert_eq!(outcome.settings.radius, 55.0, "非法值 → 默认");
        assert_eq!(outcome.settings.band, 100.0, "越界 → clamp 上限");
        assert_eq!(outcome.keys, KNOWN_KEY_COUNT - 2, "两个非法/缺失键不计入");
        assert_eq!(outcome.settings.expanded_w, want.expanded_w, "其它字段正常");
    }

    /// 未知字段忽略；UTF-8 BOM 可接受。
    #[test]
    fn import_ignores_unknown_fields_and_accepts_bom() {
        let mut text = render_export(&custom_settings());
        text = text.replace(
            "\"collapsedW\": 400,",
            "\"collapsedW\": 400, \"totallyUnknown\": [1,2,3],",
        );
        let outcome = import_from_text(&text).expect("未知字段忽略");
        assert_eq!(outcome.keys, KNOWN_KEY_COUNT);

        let with_bom = format!("\u{feff}{text}");
        let outcome = import_from_text(&with_bom).expect("BOM 可接受");
        assert_eq!(outcome.keys, KNOWN_KEY_COUNT);
    }

    /// `exportedAt` 格式：本地时间 ISO-8601 + 数字时区偏移。
    #[test]
    fn exported_at_is_iso8601_with_offset() {
        let ts = exported_at_now();
        assert_eq!(ts.len(), 25, "{ts}");
        assert_eq!(&ts[10..11], "T");
        let (sign, rest) = ts[19..].split_at(1);
        assert!(sign == "+" || sign == "-", "{ts}");
        assert_eq!(rest.len(), 5, "{ts}");
        assert_eq!(&rest[2..3], ":", "{ts}");
        let hh: u32 = rest[..2].parse().expect("offset hh");
        let mm: u32 = rest[3..].parse().expect("offset mm");
        assert!(hh <= 14 && mm < 60, "时区偏移合理: {ts}");
    }

    /// 文件大小上限：超过 1 MiB 直接拒绝（不读入内存）。
    #[test]
    fn import_rejects_oversized_file() {
        let dir = std::env::temp_dir().join(format!(
            "mland-settings-io-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("big.json");
        let big = format!("{{\"settings\": {{}}{}", " ".repeat((MAX_IMPORT_BYTES as usize) + 16));
        std::fs::write(&path, big).expect("write big");
        let err = import_from(&path).expect_err("超大文件必须拒绝");
        assert!(err.contains("文件过大"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 文件 IO 往返：export_to → import_from。
    #[test]
    fn export_to_and_import_from_file_roundtrip() {
        let dir = std::env::temp_dir().join(format!(
            "mland-settings-io-roundtrip-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("subdir").join("settings.json");
        let want = custom_settings();
        export_to(&path, &want).expect("export_to");
        let outcome = import_from(&path).expect("import_from");
        assert_eq!(render(&outcome.settings), render(&want));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// settings 对象里带未知嵌套字段/字符串括号时括号配对仍正确。
    #[test]
    fn extract_settings_object_handles_nested_and_strings() {
        let text = "{\"a\":1,\"settings\":{\"x\":\"a}b{c\",\"n\":{\"k\":1}},\"z\":9}";
        let body = extract_settings_object(text).expect("对象");
        assert_eq!(body, "{\"x\":\"a}b{c\",\"n\":{\"k\":1}}");
        assert!(extract_settings_object("{\"settings\": [1,2]}").is_none());
        // settings 对象自身不闭合 → None（外层信封是否闭合不影响取对象）。
        assert!(extract_settings_object("{\"settings\": {\"a\":1").is_none(), "括号不闭合");
        assert!(extract_settings_object("{\"other\": 1}").is_none());
    }

    /// v0.13.0：旧版导出（无 pushEnabled）→ `missing_push_enabled=true`（应用时保留当前开关，不静默开回环端口）；
    /// 新导出（含 pushEnabled）→ false。识别键数对应 N-1 / N。
    #[test]
    fn old_export_without_push_enabled_is_flagged() {
        let s = custom_settings();
        let inner = render(&s)
            .replace("  \"pushEnabled\": true,\n", "")
            .replace("  \"pushEnabled\": false,\n", "");
        assert!(!inner.contains("pushEnabled"), "fixture 必须去掉 pushEnabled: {inner}");
        let text = format!(
            "{{\"mlandSettingsVersion\": 1, \"appVersion\": \"0.12.5\", \"settings\": {inner}}}"
        );
        let outcome = import_from_text(&text).expect("import old export");
        assert!(outcome.missing_push_enabled, "旧导出无 pushEnabled 必须标记");
        assert_eq!(outcome.keys, KNOWN_KEY_COUNT - 1);
        let full = render_export(&s);
        let outcome = import_from_text(&full).expect("import new export");
        assert!(!outcome.missing_push_enabled);
        assert_eq!(outcome.keys, KNOWN_KEY_COUNT);
    }
}
