//! 托盘：Shell_NotifyIcon + 右键菜单（展开/收起、深色/通透玻璃、设置、退出）。
//!
//! 菜单命令 id：1 = 展开/收起，2 = 深色玻璃，3 = 通透玻璃，4 = 退出。
//!
//! v0.9.2：菜单文案按当前界面语言现取（[`menu_plan`]）；菜单每次右键**重建**，所以切语言后
//! 下一次右键即更新（无需额外通知）。

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
  use windows::Win32::UI::Shell::{
      Shell_NotifyIconW, NOTIFYICONDATAW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
      NIM_MODIFY, NOTIFY_ICON_DATA_FLAGS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, GetSystemMetrics, LoadIconW, LoadImageW,
    SetForegroundWindow, TrackPopupMenu, HICON, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR,
    MF_SEPARATOR, MF_STRING, SM_CXSMICON, SM_CYSMICON, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, TPM_TOPALIGN,
    TRACK_POPUP_MENU_FLAGS,
};

pub const CMD_TOGGLE: i32 = 1;
pub const CMD_TONE_DARK: i32 = 2;
pub const CMD_TONE_CLEAR: i32 = 3;
pub const CMD_SETTINGS: i32 = 4;
pub const CMD_QUIT: i32 = 5;

/// 托盘菜单项：`id == 0` 表示分隔符（`text` 为空）。
pub type MenuItem = (i32, &'static str);

/// 托盘菜单内容（纯函数，单测覆盖）：5 个命令项 + 2 个分隔符，顺序固定。
///
/// 文案来自 `src/i18n.rs` 的托盘 key；**每次弹出时**按当前语言现取（切语言热更新）。
pub fn menu_plan(lang: crate::i18n::Lang) -> Vec<MenuItem> {
    use crate::i18n as t;
    vec![
        (CMD_TOGGLE, t::t_in(lang, t::K_TRAY_TOGGLE)),
        (CMD_TONE_DARK, t::t_in(lang, t::K_TRAY_DARK)),
        (CMD_TONE_CLEAR, t::t_in(lang, t::K_TRAY_CLEAR)),
        (0, ""),
        (CMD_SETTINGS, t::t_in(lang, t::K_TRAY_SETTINGS)),
        (0, ""),
        (CMD_QUIT, t::t_in(lang, t::K_TRAY_QUIT)),
    ]
}

pub struct Tray {
    data: NOTIFYICONDATAW,
    added: bool,
}

  /// 托盘图标（v0.19.0 起 **主题图标（深色/浅色）**可选；两套图标都内嵌；v0.20.0–v0.20.3 未改托盘，只改展开动画；v0.20.4 微信通道过滤自己发的消息；v0.20.5 微信不可读文案改“你收到了一条消息。”；v0.21.0 插件原生挂载到功能区第 5 槽；v0.22.0 多插件槽/自由排序/…菜单/PNG 图标）：
  /// - 深色（默认，`iconTheme=dark`）：资源 ID 1 = `app.ico` —— 黑底 + 中空液态玻璃环（v0.18.9）；
  /// - 浅色（`iconTheme=light`）：资源 ID 2 = `app-light.ico` —— 白底 + 中空液态玻璃环（v0.18.8）。
  /// 按当前设置选一套；找不到再回退另一套，最后才 IDI_APPLICATION。`set_icon_theme()` 可运行时热切换（NIM_MODIFY）。
  /// （v0.18.1：从 IDI_APPLICATION 白纸默认图标改为读嵌入 app.ico；…；v0.18.8：白底无脏条纹；v0.18.9：底板改黑；v0.19.0：深/浅两套可切换。）
  /// 用 `LoadImageW(hInstance, MAKEINTRESOURCE(id), IMAGE_ICON, SM_CXSMICON, SM_CYSMICON)` 按当前 DPI
  /// 的小图标尺寸取 ICO 里最合适的一帧（16/20/24/32/40/48/64/128/256 都有）；失败才回退 IDI_APPLICATION。
  fn load_app_icon(light: bool) -> HICON {
      unsafe {
          let cx = GetSystemMetrics(SM_CXSMICON);
          let cy = GetSystemMetrics(SM_CYSMICON);
          // v0.19.0：按「主题图标」设置选择内嵌资源；另一套作兜底。
          // 深色 = app.ico（ID 1，黑底 v0.18.9）；浅色 = app-light.ico（ID 2，白底 v0.18.8）。
          let candidates: [(u16, &str); 2] = if light {
              [(2, "app-light.ico (resource id=2; light tile)"), (1, "app.ico (resource id=1; dark tile)")]
          } else {
              [(1, "app.ico (resource id=1; dark tile)"), (2, "app-light.ico (resource id=2; light tile)")]
          };
          if let Ok(hmodule) = GetModuleHandleW(PCWSTR::null()) {
              let hinst = HINSTANCE(hmodule.0);
              for (id, name) in candidates {
                if let Ok(handle) = LoadImageW(
                    Some(hinst),
                    PCWSTR::from_raw(id as usize as *const u16),
                    IMAGE_ICON,
                    cx,
                    cy,
                    LR_DEFAULTCOLOR,
                ) {
                    crate::logline!("tray icon source=embedded {} size={}x{}", name, cx, cy);
                    return HICON(handle.0);
                }
                if let Ok(icon) = LoadIconW(Some(hinst), PCWSTR::from_raw(id as usize as *const u16)) {
                    crate::logline!("tray icon source=embedded {} (LoadIcon fallback)", name);
                    return icon;
                }
            }
        }
        crate::logline!("tray icon source=IDI_APPLICATION fallback (embedded icon load failed)");
        LoadIconW(None, IDI_APPLICATION).unwrap_or(HICON(std::ptr::null_mut()))
    }
}

impl Tray {
    pub fn new(hwnd: HWND, callback_msg: u32) -> Tray {
        let mut data = unsafe { std::mem::zeroed::<NOTIFYICONDATAW>() };
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = hwnd;
        data.uID = 1;
        data.uFlags = NOTIFY_ICON_DATA_FLAGS(NIF_ICON.0 | NIF_MESSAGE.0 | NIF_TIP.0);
        data.uCallbackMessage = callback_msg;
            data.hIcon = load_app_icon(false);
        let tip = "MLand";
        for (i, c) in tip.encode_utf16().enumerate() {
            if i < data.szTip.len() - 1 {
                data.szTip[i] = c;
            }
        }
        Tray { data, added: false }
    }

      pub fn add(&mut self) {
        self.added = unsafe { Shell_NotifyIconW(NIM_ADD, &self.data) }.as_bool();
        let err = unsafe { windows::Win32::Foundation::GetLastError() };
        crate::logline!(
            "tray icon added={} err={} tooltip=\"MLand\" menu=\"展开 / 收起|深色玻璃|通透玻璃|设置…|退出\"",
            self.added,
            err.0
        );
      }

      /// v0.19.0：热切换托盘图标（深色 = 黑底 / 浅色 = 白底）。若托盘已添加则 `NIM_MODIFY` 立即生效。
      pub fn set_icon_theme(&mut self, light: bool) {
          let icon = load_app_icon(light);
          if icon.0.is_null() {
              crate::logline!("tray icon theme={} skipped (no HICON)", if light { "light" } else { "dark" });
              return;
          }
          self.data.hIcon = icon;
          let modified = if self.added {
              unsafe { Shell_NotifyIconW(NIM_MODIFY, &self.data) }.as_bool()
          } else {
              false
          };
          crate::logline!(
              "tray icon theme={} prepared=1 modified={} added={}",
              if light { "light" } else { "dark" },
              modified as i32,
              self.added as i32
          );
      }

    /// 图标是否已在通知区（重试用）。
    pub fn is_added(&self) -> bool {
        self.added
    }

    pub fn delete(&mut self) {
        if self.added {
            let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &self.data) };
            self.added = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::{self, Lang};

    /// 菜单计划 → (命令项 id 列表, 分隔符个数)。
    fn shape(plan: &[MenuItem]) -> (Vec<i32>, usize) {
        let cmds: Vec<i32> = plan.iter().filter(|(id, _)| *id != 0).map(|(id, _)| *id).collect();
        let seps = plan.iter().filter(|(id, _)| *id == 0).count();
        (cmds, seps)
    }

    #[test]
    fn menu_plan_has_five_commands_and_two_separators() {
        for lang in Lang::ALL {
            let plan = menu_plan(lang);
            assert_eq!(
                shape(&plan),
                (vec![CMD_TOGGLE, CMD_TONE_DARK, CMD_TONE_CLEAR, CMD_SETTINGS, CMD_QUIT], 2),
                "托盘 5 项 + 2 分隔符，顺序固定 lang={:?}",
                lang
            );
        }
    }

    #[test]
    fn menu_plan_is_bilingual_and_keys_unique() {
        let zh = menu_plan(Lang::Zh);
        let en = menu_plan(Lang::En);
        let zh_cmds: Vec<&str> = zh.iter().filter(|(id, _)| *id != 0).map(|(_, t)| *t).collect();
        let en_texts: Vec<&str> = en.iter().map(|(_, t)| *t).collect();
        assert_eq!(
            zh_cmds,
            vec!["展开 / 收起", "深色玻璃", "通透玻璃", "设置…", "退出"],
            "zh 菜单文案（v0.9.1 逐字节一致）"
        );
        assert_eq!(
            en_texts,
            vec!["Expand / Collapse", "Dark glass", "Clear glass", "", "Settings…", "", "Quit"],
            "en 菜单文案"
        );
        let en_cmds: Vec<&str> = en.iter().filter(|(id, _)| *id != 0).map(|(_, t)| *t).collect();
        assert_eq!(
            en_cmds,
            vec!["Expand / Collapse", "Dark glass", "Clear glass", "Settings…", "Quit"]
        );
        for text in &en_texts {
            assert!(
                !text.chars().any(|c| matches!(c as u32, 0x2E80..=0x9FFF | 0xFF00..=0xFFEF)),
                "en 菜单含中文: {text:?}"
            );
        }
        // 文案与 i18n 表同源（防两处漂移）。
        assert_eq!(zh[0].1, i18n::t_in(Lang::Zh, i18n::K_TRAY_TOGGLE));
        assert_eq!(en[0].1, i18n::t_in(Lang::En, i18n::K_TRAY_TOGGLE));
        assert_eq!(en[6].1, i18n::t_in(Lang::En, i18n::K_TRAY_QUIT));
    }
}

/// 弹出托盘菜单并返回选中的命令 id。
/// v0.22.0：在指定屏幕坐标弹出通用文本菜单，返回选中项下标（0-based）。
/// 用于功能区「…」溢出菜单（隐藏 tab 列表）；与托盘菜单同为 Win32 原生菜单。
pub fn show_items_menu(hwnd: HWND, x: i32, y: i32, items: &[String]) -> Option<usize> {
    if items.is_empty() {
        return None;
    }
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        for (i, text) in items.iter().enumerate() {
            let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
            let _ = AppendMenuW(
                menu,
                MF_STRING,
                i + 1,
                windows::core::PCWSTR::from_raw(wide.as_ptr()),
            );
        }
        let _ = SetForegroundWindow(hwnd);
        let flags = TRACK_POPUP_MENU_FLAGS(
            TPM_RETURNCMD.0 | TPM_RIGHTBUTTON.0 | TPM_LEFTALIGN.0 | TPM_TOPALIGN.0,
        );
        let cmd = TrackPopupMenu(menu, flags, x, y, None, hwnd, None);
        let _ = DestroyMenu(menu);
        let id = cmd.0;
        if id <= 0 || (id as usize) > items.len() {
            None
        } else {
            Some((id as usize) - 1)
        }
    }
}

/// 弹出托盘菜单并返回选中的命令 id。
pub fn show_menu(hwnd: HWND) -> Option<i32> {
    unsafe {
        let mut pt = windows::Win32::Foundation::POINT::default();
        let _ = GetCursorPos(&mut pt);
        let menu = CreatePopupMenu().ok()?;
        for (id, text) in menu_plan(crate::i18n::lang()) {
            if id == 0 {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, windows::core::PCWSTR::null());
            } else {
                let wide: Vec<u16> =
                    text.encode_utf16().chain(std::iter::once(0)).collect();
                let _ = AppendMenuW(
                    menu,
                    MF_STRING,
                    id as usize,
                    windows::core::PCWSTR::from_raw(wide.as_ptr()),
                );
            }
        }
        let _ = SetForegroundWindow(hwnd);
        let flags = TRACK_POPUP_MENU_FLAGS(TPM_RETURNCMD.0 | TPM_RIGHTBUTTON.0);
        let cmd = TrackPopupMenu(menu, flags, pt.x, pt.y, None, hwnd, None);
        let _ = DestroyMenu(menu);
        let id = cmd.0;
        if id == 0 {
            None
        } else {
            Some(id)
        }
    }
}
