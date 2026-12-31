//! v0.9.1「色调跟随系统」：Windows 应用模式（浅色/深色）检测。
//!
//! 单一数据源：`HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize`
//! 的 `AppsUseLightTheme`（REG_DWORD：**1 = 浅色 / 0 = 深色**，与 Windows 设置
//! 「个性化 → 颜色 → 选择默认应用模式」一致）。
//!
//! 设计要点：
//! - **只读**：不写注册表、不改系统主题；
//! - 读取失败（键/值不存在、类型不对、未知 DWORD）由调用方走 [`light_or_fallback`]
//!   保守回落「浅色 → 通透」，与产品默认（通透）一致；
//! - `WM_SETTINGCHANGE` 到来时重新调用 [`system_uses_light_theme`]（幂等、开销 µs 级）；
//! - 纯映射函数 [`dword_to_light`] / [`light_or_fallback`] 单测覆盖，不依赖真实注册表。

use windows::core::PCWSTR;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

/// 个性化注册表子键（HKCU 下）。
pub const PERSONALIZE_KEY: &str =
    "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";
/// 值名：1 = 应用使用浅色主题，0 = 深色。
pub const APPS_USE_LIGHT_THEME: &str = "AppsUseLightTheme";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 读 `AppsUseLightTheme` 的 REG_DWORD；键/值不存在、类型不对、读取失败 → `None`。
pub fn read_apps_use_light_theme_dword() -> Option<u32> {
    let sub = wide(PERSONALIZE_KEY);
    let name = wide(APPS_USE_LIGHT_THEME);
    let mut value: u32 = 0;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR::from_raw(sub.as_ptr()),
            PCWSTR::from_raw(name.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut core::ffi::c_void),
            Some(&mut size),
        )
    };
    if status != ERROR_SUCCESS || size != std::mem::size_of::<u32>() as u32 {
        return None;
    }
    Some(value)
}

/// REG_DWORD → 浅色标记：1 = 浅色（`true`）、0 = 深色（`false`）、其它（含未来新值）→ `None`。
///
/// 未知值按读取失败处理（保守回落通透），避免把不认识的值误当深色。
pub fn dword_to_light(value: u32) -> Option<bool> {
    match value {
        1 => Some(true),
        0 => Some(false),
        _ => None,
    }
}

/// 读取系统「应用模式」是否浅色：`Ok(true)` = 浅色，`Ok(false)` = 深色。
///
/// `Err` 带可读原因，供日志 `system theme read failed: ...` 使用。
pub fn system_uses_light_theme() -> Result<bool, String> {
    let Some(value) = read_apps_use_light_theme_dword() else {
        return Err(format!(
            "registry {PERSONALIZE_KEY}\\{APPS_USE_LIGHT_THEME} unavailable or not REG_DWORD"
        ));
    };
    dword_to_light(value)
        .ok_or_else(|| format!("{APPS_USE_LIGHT_THEME} unexpected value={value}"))
}

/// 读取失败保守回落：失败 → `true`（浅色 → 通透，与产品默认一致）。
///
/// 纯函数，单测覆盖「读取失败 → 通透」这条验收要求。
pub fn light_or_fallback(result: Result<bool, String>) -> bool {
    result.unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// REG_DWORD 映射：1=浅色 / 0=深色 / 其它与缺失=未知。
    #[test]
    fn dword_maps_to_light_dark_only_for_0_and_1() {
        assert_eq!(dword_to_light(1), Some(true), "1 = 浅色");
        assert_eq!(dword_to_light(0), Some(false), "0 = 深色");
        assert_eq!(dword_to_light(2), None, "未知值不当深色");
        assert_eq!(dword_to_light(u32::MAX), None);
    }

    /// 读取失败 → 保守回落浅色（→ 通透），这是验收要求的兜底语义。
    #[test]
    fn read_failure_falls_back_to_light() {
        assert!(light_or_fallback(Err("key missing".to_string())), "失败 → 浅色");
        assert!(light_or_fallback(Ok(true)), "成功保持浅色");
        assert!(!light_or_fallback(Ok(false)), "成功保持深色");
    }

    /// 注册表读取入口不 panic：本机正常情况下返回 Some(0|1)；异常环境返回 None 也算通过
    /// （失败路径由调用方回落通透，见上一测试）。
    #[test]
    fn registry_read_never_panics_and_maps_known_values() {
        if let Some(value) = read_apps_use_light_theme_dword() {
            assert!(matches!(value, 0 | 1), "本机 AppsUseLightTheme 应为 0/1，实际 {value}");
        }
    }
}
