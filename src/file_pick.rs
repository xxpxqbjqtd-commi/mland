//! v0.9.0：通用 Win32 文件/文件夹选择框 + MessageBox（COM `IFileOpenDialog` / `IFileSaveDialog`）。
//!
//! 从 v0.8.2 `log_export.rs` 抽出的公共实现（"不要重复造轮子"）：日志导出用**文件夹**选择，
//! 设置导入/导出用**文件**选择，三者共享同一套：
//! - COM apartment 处理（优先 STA；`RPC_E_CHANGED_MODE` 时沿用现有 apartment，不重复反初始化）；
//! - 「用户取消」判定（`HRESULT_FROM_WIN32(ERROR_CANCELLED)` → `Ok(None)`，调用方只记日志、不弹错）；
//! - MessageBox 包装。
//!
//! 线程约束：Shell 对话框在 STA 主线程弹（本项目的设置窗动作行就在主线程）。

use std::ffi::c_void;
use std::path::PathBuf;

use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_CANCELLED, HWND, RPC_E_CHANGED_MODE};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FileOpenDialog, FileSaveDialog, IFileOpenDialog, IFileSaveDialog, FOS_FILEMUSTEXIST,
    FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS,
    SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MESSAGEBOX_STYLE};

/// `HRESULT_FROM_WIN32(ERROR_CANCELLED)` = 0x800704C7（用户点「取消」）。
/// 不依赖 `HRESULT_FROM_WIN32` 宏（`windows` crate 未导出该函数），这里按同一公式常量计算。
const HRESULT_CANCELLED: i32 = ERROR_CANCELLED.0 as i32 | 0x8007_0000u32 as i32;

/// 是否是「用户取消」的 HRESULT。
pub(crate) fn is_cancelled(hr: windows::core::HRESULT) -> bool {
    hr.0 == HRESULT_CANCELLED
}

/// UTF-16 + NUL（PCWSTR 参数用）。
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// v0.9.2：用户可见错误原因按当前界面语言生成（`{0x…}` 由 `i18n::fill` 顺序替换）。
fn err_hex(key: &'static str, hr: u32) -> String {
    let hex = format!("{:08X}", hr);
    crate::i18n::fill(crate::i18n::t(key), &[&hex])
}

fn err_what_hex(key: &'static str, what: &str, hr: u32) -> String {
    let hex = format!("{:08X}", hr);
    crate::i18n::fill(crate::i18n::t(key), &[what, &hex])
}

fn err_what(key: &'static str, what: &str) -> String {
    crate::i18n::fill(crate::i18n::t(key), &[what])
}

/// 在正确的 COM apartment 里执行对话框逻辑。
///
/// `Ok`/`Err` 由闭包决定；无论哪种都会在「本函数初始化过 COM」时 `CoUninitialize`。
fn with_com<R>(f: impl FnOnce() -> Result<R, String>) -> Result<R, String> {
    unsafe {
        let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let we_initialized = hr.is_ok();
        if !we_initialized && hr != RPC_E_CHANGED_MODE {
            return Err(err_hex(crate::i18n::K_ERR_COM_INIT, hr.0 as u32));
        }
        if !we_initialized {
            crate::logline!(
                "file picker COM already initialized (RPC_E_CHANGED_MODE), continue hr=0x{:08X}",
                hr.0 as u32
            );
        }
        let result = f();
        if we_initialized {
            CoUninitialize();
        }
        result
    }
}

/// 弹 `IFileOpenDialog(FOS_PICKFOLDERS)` 选文件夹（v0.8.2 日志导出用，行为与日志文案不变）。
///
/// `Ok(None)` = 用户取消；`Err(_)` = COM/对话框失败（可读文本）。
pub(crate) fn pick_folder(owner: Option<HWND>) -> Result<Option<PathBuf>, String> {
    with_com(|| {
        let dialog: IFileOpenDialog = unsafe {
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
        }
        .map_err(|e| err_hex(crate::i18n::K_ERR_FOLDER_DIALOG_CREATE, e.code().0 as u32))?;
        unsafe {
            let options = dialog
                .GetOptions()
                .map_err(|e| err_hex(crate::i18n::K_ERR_PICKER_OPTIONS_READ, e.code().0 as u32))?;
            dialog
                .SetOptions(
                    options
                        | FOS_PICKFOLDERS
                        | FOS_FORCEFILESYSTEM
                        | FOS_PATHMUSTEXIST
                        | FOS_NOCHANGEDIR,
                )
                .map_err(|e| err_hex(crate::i18n::K_ERR_PICKER_OPTIONS_SET, e.code().0 as u32))?;
            let _ = dialog.SetTitle(&HSTRING::from(crate::i18n::t(
                crate::i18n::K_DLG_EXPORT_LOGS_FOLDER,
            )));
            match dialog.Show(owner) {
                Ok(()) => {}
                Err(e) if is_cancelled(e.code()) => {
                    crate::logline!("export logs folder picker cancelled");
                    return Ok(None);
                }
                Err(e) => {
                    return Err(err_hex(crate::i18n::K_ERR_FOLDER_DIALOG_FAILED, e.code().0 as u32));
                }
            }
            let path = result_path(&dialog, crate::i18n::t(crate::i18n::K_NOUN_FOLDER))?;
            Ok(Some(path))
        }
    })
}

/// 弹 `IFileOpenDialog` 选**文件**（v0.9.0 设置导入用）。
///
/// `filter_name` 文件类型名（如 "MLand 设置 (*.json)"），`filter_ext` 通配（如 "*.json"）。
pub(crate) fn pick_open_file(
    owner: Option<HWND>,
    title: &str,
    filter_name: &str,
    filter_ext: &str,
) -> Result<Option<PathBuf>, String> {
    with_com(|| {
        let dialog: IFileOpenDialog = unsafe {
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
        }
        .map_err(|e| err_hex(crate::i18n::K_ERR_FILE_DIALOG_CREATE, e.code().0 as u32))?;
        unsafe {
            let options = dialog
                .GetOptions()
                .map_err(|e| err_hex(crate::i18n::K_ERR_PICKER_OPTIONS_READ, e.code().0 as u32))?;
            dialog
                .SetOptions(
                    options
                        | FOS_FORCEFILESYSTEM
                        | FOS_PATHMUSTEXIST
                        | FOS_FILEMUSTEXIST
                        | FOS_NOCHANGEDIR,
                )
                .map_err(|e| err_hex(crate::i18n::K_ERR_PICKER_OPTIONS_SET, e.code().0 as u32))?;
            set_single_filter(&dialog, filter_name, filter_ext);
            let _ = dialog.SetTitle(&HSTRING::from(title));
            match dialog.Show(owner) {
                Ok(()) => {}
                Err(e) if is_cancelled(e.code()) => {
                    crate::logline!("file picker cancelled kind=open title=\"{title}\"");
                    return Ok(None);
                }
                Err(e) => {
                    return Err(err_hex(crate::i18n::K_ERR_FILE_DIALOG_FAILED, e.code().0 as u32));
                }
            }
            let path = result_path(&dialog, crate::i18n::t(crate::i18n::K_NOUN_FILE))?;
            Ok(Some(path))
        }
    })
}

/// 弹 `IFileSaveDialog` 选**保存路径**（v0.9.0 设置导出用）。
///
/// `default_name` 默认文件名（如 "settings.json"）；重名时由系统询问是否覆盖（`FOS_OVERWRITEPROMPT`）。
pub(crate) fn pick_save_file(
    owner: Option<HWND>,
    title: &str,
    default_name: &str,
    filter_name: &str,
    filter_ext: &str,
) -> Result<Option<PathBuf>, String> {
    with_com(|| {
        let dialog: IFileSaveDialog = unsafe {
            CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)
        }
        .map_err(|e| err_hex(crate::i18n::K_ERR_SAVE_DIALOG_CREATE, e.code().0 as u32))?;
        unsafe {
            let options = dialog
                .GetOptions()
                .map_err(|e| err_hex(crate::i18n::K_ERR_PICKER_OPTIONS_READ, e.code().0 as u32))?;
            dialog
                .SetOptions(
                    options
                        | FOS_OVERWRITEPROMPT
                        | FOS_FORCEFILESYSTEM
                        | FOS_PATHMUSTEXIST
                        | FOS_NOCHANGEDIR,
                )
                .map_err(|e| err_hex(crate::i18n::K_ERR_PICKER_OPTIONS_SET, e.code().0 as u32))?;
            set_single_filter(&dialog, filter_name, filter_ext);
            // 默认扩展名 = 通配里 `*.` 之后的部分（没有则用 json）。
            let ext = filter_ext
                .rsplit_once("*.")
                .map(|(_, e)| e)
                .filter(|e| !e.is_empty())
                .unwrap_or("json");
            let _ = dialog.SetDefaultExtension(&HSTRING::from(ext));
            let _ = dialog.SetFileName(&HSTRING::from(default_name));
            let _ = dialog.SetTitle(&HSTRING::from(title));
            match dialog.Show(owner) {
                Ok(()) => {}
                Err(e) if is_cancelled(e.code()) => {
                    crate::logline!("file picker cancelled kind=save title=\"{title}\"");
                    return Ok(None);
                }
                Err(e) => {
                    return Err(err_hex(crate::i18n::K_ERR_SAVE_DIALOG_FAILED, e.code().0 as u32));
                }
            }
            let path = result_path(&dialog, crate::i18n::t(crate::i18n::K_NOUN_SAVE_PATH))?;
            Ok(Some(path))
        }
    })
}

/// 给对话框装一个文件类型过滤项（`IFileDialog::SetFileTypes`，失败只忽略——不影响主流程）。
fn set_single_filter(dialog: &impl DialogFilter, filter_name: &str, filter_ext: &str) {
    let name = wide(filter_name);
    let spec = wide(filter_ext);
    let filters = [COMDLG_FILTERSPEC {
        pszName: PCWSTR::from_raw(name.as_ptr()),
        pszSpec: PCWSTR::from_raw(spec.as_ptr()),
    }];
    dialog.set_file_types(&filters);
}

/// `IFileOpenDialog` / `IFileSaveDialog` 都能 `SetFileTypes`（都 Deref 到 `IFileDialog`）；
/// 用一个小 trait 统一（避免两份几乎相同的调用代码）。
trait DialogFilter {
    fn set_file_types(&self, filters: &[COMDLG_FILTERSPEC]);
}

impl DialogFilter for IFileOpenDialog {
    fn set_file_types(&self, filters: &[COMDLG_FILTERSPEC]) {
        let _ = unsafe { self.SetFileTypes(filters) };
    }
}

impl DialogFilter for IFileSaveDialog {
    fn set_file_types(&self, filters: &[COMDLG_FILTERSPEC]) {
        let _ = unsafe { self.SetFileTypes(filters) };
    }
}

/// 取对话框选中项的**文件系统路径**（`SIGDN_FILESYSPATH`）；空/非法 UTF-16 → 可读 Err。
fn result_path<D: DialogResultItem>(dialog: &D, what: &str) -> Result<PathBuf, String> {
    unsafe {
        let item = dialog
            .get_result()
            .map_err(|e| err_what_hex(crate::i18n::K_ERR_READ_SELECTION, what, e.code().0 as u32))?;
        let name: PWSTR = item
            .GetDisplayName(SIGDN_FILESYSPATH)
            .map_err(|e| err_what_hex(crate::i18n::K_ERR_READ_PATH, what, e.code().0 as u32))?;
        if name.is_null() {
            return Err(err_what(crate::i18n::K_ERR_PATH_EMPTY, what));
        }
        let text = name
            .to_string()
            .map_err(|_| err_what(crate::i18n::K_ERR_PATH_NOT_UTF16, what))?;
        CoTaskMemFree(Some(name.0 as *const c_void));
        Ok(PathBuf::from(text))
    }
}

/// `IFileOpenDialog` / `IFileSaveDialog` 都能 `GetResult`（都 Deref 到 `IFileDialog`）。
trait DialogResultItem {
    fn get_result(&self) -> windows::core::Result<windows::Win32::UI::Shell::IShellItem>;
}

impl DialogResultItem for IFileOpenDialog {
    fn get_result(&self) -> windows::core::Result<windows::Win32::UI::Shell::IShellItem> {
        unsafe { self.GetResult() }
    }
}

impl DialogResultItem for IFileSaveDialog {
    fn get_result(&self) -> windows::core::Result<windows::Win32::UI::Shell::IShellItem> {
        unsafe { self.GetResult() }
    }
}

/// 弹 MessageBox（owner 可为 None；失败不影响主流程）。
pub(crate) fn message_box(
    owner: Option<HWND>,
    text: &str,
    caption: &str,
    style: MESSAGEBOX_STYLE,
) -> i32 {
    let text = HSTRING::from(text);
    let caption = HSTRING::from(caption);
    unsafe { MessageBoxW(owner, &text, &caption, style) }.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::E_ACCESSDENIED;

    /// 取消判定：`HRESULT_FROM_WIN32(ERROR_CANCELLED)` → true；其它错误 → false。
    #[test]
    fn cancelled_hresult_detection() {
        assert!(is_cancelled(windows::core::HRESULT(HRESULT_CANCELLED)));
        assert!(!is_cancelled(E_ACCESSDENIED));
        assert!(!is_cancelled(windows::core::HRESULT(0)));
    }

    /// 默认扩展名提取：`*.json` → `json`；异常输入兜底 json。
    #[test]
    fn filter_extension_is_extracted() {
        fn ext(filter_ext: &'static str) -> &'static str {
            filter_ext
                .rsplit_once("*.")
                .map(|(_, e)| e)
                .filter(|e| !e.is_empty())
                .unwrap_or("json")
        }
        // 与 pick_save_file 内部实现保持一致（这里直接断言同一规则）。
        assert_eq!(ext("*.json"), "json");
        assert_eq!(ext("*.txt"), "txt");
        assert_eq!(ext(""), "json");
        assert_eq!(ext("*."), "json");
    }
}
