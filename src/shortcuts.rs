//! v0.19.0：主题图标（深色/浅色）—— 让桌面 / 开始菜单的 MLand.lnk 也使用当前选定的一套图标。
//!
//! 两套图标：
//! - 深色（默认）：`app-dark.ico`（黑底玻璃环，= exe 资源 ID 1 / app.ico）
//! - 浅色：`app-light.ico`（白底玻璃环，= exe 资源 ID 2）
//!
//! 安装目录随 exe 一起带 `app-dark.ico` / `app-light.ico`；本模块通过 Shell 的 `IShellLinkW`
//! 把已有快捷方式（桌面、开始菜单；存在才改）的 IconLocation 指向当前这套，并 `SHChangeNotify`
//! 刷新图标缓存。若 ico 文件不存在则退回 exe 的图标索引（深色 0 / 浅色 1）。
//! 不创建/删除快捷方式，也不改目标路径。

#![cfg(windows)]

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::core::{Interface, PCWSTR};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READWRITE,
};
use windows::Win32::UI::Shell::{
    IShellLinkW, SHChangeNotify, SHGetPathFromIDListW, ShellLink, SHCNE_ASSOCCHANGED,
    SHCNE_UPDATEITEM, SHCNF_IDLIST, SHCNF_PATHW,
};

fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

enum UpdateResult {
    Updated,
    /// 快捷方式目标不是当前运行的 exe（例如回归测试用的临时副本）：不碰它，避免劫持真实桌面图标。
    SkippedTargetDiffers,
    Failed,
}

/// 当前主题应使用的图标（文件为主；缺失时回退 exe 的图标索引）。
fn icon_target(exe_dir: &Path, light: bool) -> (PathBuf, i32) {
    let name = if light { "app-light.ico" } else { "app-dark.ico" };
    let p = exe_dir.join(name);
    if p.is_file() {
        (p, 0)
    } else {
        let exe = exe_dir.join("mland.exe");
        (exe, if light { 1 } else { 0 })
    }
}

/// 可能要更新图标的快捷方式（存在才改；不新建）。
fn shortcut_candidates() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Ok(profile) = std::env::var("USERPROFILE") {
        v.push(PathBuf::from(profile).join("Desktop").join("MLand.lnk"));
    }
    if let Ok(public) = std::env::var("PUBLIC") {
        v.push(PathBuf::from(public).join("Desktop").join("MLand.lnk"));
    }
    if let Ok(appdata) = std::env::var("APPDATA") {
        let base = PathBuf::from(appdata);
        v.push(
            base.join("Microsoft")
                .join("Windows")
                .join("Start Menu")
                .join("Programs")
                .join("MLand")
                .join("MLand.lnk"),
        );
        // 若用户把 MLand 固定到了任务栏，也同步其快捷方式图标。
        v.push(
            base.join("Microsoft")
                .join("Internet Explorer")
                .join("Quick Launch")
                .join("User Pinned")
                .join("TaskBar")
                .join("MLand.lnk"),
        );
    }
    v
}

/// 快捷方式当前目标是否就是正在运行的这个 exe（大小写无关；尽量 canonicalize）。
unsafe fn target_is_current_exe(link: &IShellLinkW, exe: &Path) -> bool {
    let Ok(pidl) = link.GetIDList() else {
        return false;
    };
    let mut buf = [0u16; 260];
    let ok = SHGetPathFromIDListW(pidl as *const _, &mut buf).as_bool();
    CoTaskMemFree(Some(pidl as *const core::ffi::c_void));
    if !ok {
        return false;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    if len == 0 {
        return false;
    }
    let target = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
    let target_c = std::fs::canonicalize(&target).unwrap_or(target);
    let exe_c = std::fs::canonicalize(exe).unwrap_or_else(|_| exe.to_path_buf());
    target_c
        .to_string_lossy()
        .eq_ignore_ascii_case(&exe_c.to_string_lossy())
}

/// 把单个 .lnk 的图标位置改成 `icon_path` 的 `index` 号图标。
unsafe fn update_one(lnk: &Path, icon_path: &Path, index: i32, exe: &Path) -> UpdateResult {
    let link: IShellLinkW = match CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) {
        Ok(l) => l,
        Err(_) => return UpdateResult::Failed,
    };
    let pf: IPersistFile = match link.cast() {
        Ok(p) => p,
        Err(_) => return UpdateResult::Failed,
    };
    let lnk_w = wide(lnk.as_os_str());
    let lnk_pc = PCWSTR(lnk_w.as_ptr());
    if pf.Load(lnk_pc, STGM_READWRITE).is_err() {
        return UpdateResult::Failed;
    }
    // v0.19.0：只更新指向「当前 exe」的快捷方式。回归测试（S5-panic）会用临时目录副本运行 mland.exe；
    // 若不做目标校验，它会通过这里把真实桌面 MLand.lnk 的图标改成临时副本（随后目录被删 → 图标失效）。
    if !target_is_current_exe(&link, exe) {
        return UpdateResult::SkippedTargetDiffers;
    }
    let icon_w = wide(icon_path.as_os_str());
    if link
        .SetIconLocation(PCWSTR(icon_w.as_ptr()), index)
        .is_err()
    {
        return UpdateResult::Failed;
    }
    if pf.Save(lnk_pc, true).is_err() {
        return UpdateResult::Failed;
    }
    // 让 Shell 立即刷新该快捷方式（桌面/开始菜单图标）。
    SHChangeNotify(
        SHCNE_UPDATEITEM,
        SHCNF_PATHW,
        Some(lnk_w.as_ptr() as *const core::ffi::c_void),
        None,
    );
    UpdateResult::Updated
}

/// 同步桌面/开始菜单快捷方式的图标到当前「主题图标」设置。
/// 返回 `(已更新数, 失败数)`；日志会逐个打印结果。
pub fn sync_for_theme(light: bool) -> (usize, usize) {
    let exe = match std::env::current_exe() {
        Ok(e) => e,
        Err(e) => {
            crate::logline!("shortcut icon sync skipped: current_exe failed err={e}");
            return (0, 0);
        }
    };
    let exe_dir = exe.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
    let (icon_path, index) = icon_target(&exe_dir, light);
    let theme = if light { "light" } else { "dark" };
    let mut updated = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let we_initialized = hr.is_ok();
        for lnk in shortcut_candidates() {
            if !lnk.is_file() {
                continue;
            }
            match update_one(&lnk, &icon_path, index, &exe) {
                UpdateResult::Updated => {
                    updated += 1;
                    crate::logline!(
                        "shortcut icon updated theme={} lnk=\"{}\" icon=\"{},{}\"",
                        theme,
                        lnk.display(),
                        icon_path.display(),
                        index
                    );
                }
                UpdateResult::SkippedTargetDiffers => {
                    skipped += 1;
                    crate::logline!(
                        "shortcut icon skipped theme={} lnk=\"{}\" (target is not current exe)",
                        theme,
                        lnk.display()
                    );
                }
                UpdateResult::Failed => {
                    failed += 1;
                    crate::logline!(
                        "shortcut icon update failed theme={} lnk=\"{}\" icon=\"{},{}\"",
                        theme,
                        lnk.display(),
                        icon_path.display(),
                        index
                    );
                }
            }
        }
        if updated > 0 {
            // 清一下 Shell 的图标缓存，确保桌面/开始菜单立即重画。
            SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
        }
        if we_initialized {
            CoUninitialize();
        }
    }
    crate::logline!(
        "shortcut icon sync theme={} icon=\"{},{}\" skipped={} updated={} failed={}",
        theme,
        icon_path.display(),
        index,
        skipped,
        updated,
        failed
    );
    (updated, failed)
}
