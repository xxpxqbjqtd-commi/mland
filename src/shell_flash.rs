//! v0.6.13 Shell hook 通道：任务栏闪动（`HSHELL_FLASH`）→ `FlashEvent`。
//!
//! 参考 fly-island `win32/shell_hook.rs` + `wechat_reminders/source.rs`：
//! - `RegisterWindowMessageW("SHELLHOOK")` 取 shell 通知消息 id；
//! - 必须用**隐藏的顶层窗口**（`WS_POPUP`，不是 HWND_MESSAGE）才能收到 shell hook；
//! - 收到后按 `WPARAM`（事件）与 `LPARAM`（目标窗口）过滤，`HSHELL_FLASH = HSHELL_REDRAW | 0x8000`；
//! - hwnd → pid → exe → `FlashApp`，每 app **1s 去抖**；目标 app 已在前台则忽略闪动；
//! - 独立线程消息循环，`mpsc` 给主线程，不阻塞 UI；停止时 `DeregisterShellHookWindow` + 关窗。
//!
//! 纯逻辑（exe 归类、去抖、事件判定）都有单测。

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::w;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DeregisterShellHookWindow, DestroyWindow, DispatchMessageW,
    GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, PostThreadMessageW,
    RegisterClassExW, RegisterShellHookWindow, RegisterWindowMessageW, TranslateMessage, MSG,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_QUIT, WNDCLASSEXW, WS_POPUP,
};

/// `HSHELL_FLASH`（`HSHELL_REDRAW | 0x8000`；windows crate 未导出该组合值）。
pub const HSHELL_FLASH: u32 = 0x8006;
/// 去抖窗口：同一 app 1s 内只产生一次事件。
pub const K_FLASH_DEBOUNCE_MS: u64 = 1_000;

/// 闪动归属的应用。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlashApp {
    QQ,
    WeChat,
}

impl FlashApp {
    pub fn as_str(self) -> &'static str {
        match self {
            FlashApp::QQ => "QQ",
            FlashApp::WeChat => "WeChat",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct FlashEvent {
    pub app: FlashApp,
    pub hwnd: u32,
    pub at: Instant,
}

/// 把 exe 文件名归到 `FlashApp`（大小写不敏感；未知返回 None）。
pub fn classify_exe(exe_name: &str) -> Option<FlashApp> {
    let name = exe_name
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(exe_name)
        .trim();
    if name.eq_ignore_ascii_case("QQ.exe") {
        Some(FlashApp::QQ)
    } else if name.eq_ignore_ascii_case("Weixin.exe") || name.eq_ignore_ascii_case("WeChat.exe")
    {
        Some(FlashApp::WeChat)
    } else {
        None
    }
}

/// 1s 去抖：`last` 为 None 或距上次 ≥1s 时允许发事件。
pub fn debounce_ok(last: Option<Instant>, now: Instant, gap: Duration) -> bool {
    match last {
        None => true,
        Some(t) => now.duration_since(t) >= gap,
    }
}

/// shell hook 事件是否值得处理：`HSHELL_FLASH` 或 `HSHELL_REDRAW`。
pub fn is_interest_kind(kind: u32) -> bool {
    kind == HSHELL_FLASH || kind == windows::Win32::UI::WindowsAndMessaging::HSHELL_REDRAW
}

fn exe_name_of_window(hwnd: HWND) -> Option<String> {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 512];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(process);
        if ok.is_err() {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        Some(path.rsplit(['\\', '/']).next().unwrap_or(&path).to_string())
    }
}

/// 全局事件发送器（WndProc 是自由函数，只能通过静态表拿 Sender）。
static EVENT_TX: OnceLock<Mutex<Option<Sender<FlashEvent>>>> = OnceLock::new();
/// 每 app 最近一次事件时间（WndProc 内去抖）。
fn last_event_slot() -> &'static Mutex<[Option<Instant>; 2]> {
    static LAST: OnceLock<Mutex<[Option<Instant>; 2]>> = OnceLock::new();
    LAST.get_or_init(|| Mutex::new([None, None]))
}



unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let shell_msg = SHELL_MSG.with(|m| *m.borrow());
    if msg != 0 && msg == shell_msg {
        let kind = wparam.0 as u32;
        if !is_interest_kind(kind) {
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }
        if kind == HSHELL_FLASH {
            let target = HWND(lparam.0 as *mut _);
            if let Some(exe) = exe_name_of_window(target) {
                if let Some(app) = classify_exe(&exe) {
                    // 目标应用已在前台 → 忽略（fly-island 同款）。
                    let fg = unsafe { GetForegroundWindow() };
                    let already_fg = fg == target;
                    if !already_fg {
                        let idx = match app {
                            FlashApp::QQ => 0,
                            FlashApp::WeChat => 1,
                        };
                        let now = Instant::now();
                        let allowed = {
                            let mut last = last_event_slot()
                                .lock()
                                .unwrap_or_else(|p| p.into_inner());
                            let ok = debounce_ok(
                                last[idx],
                                now,
                                Duration::from_millis(K_FLASH_DEBOUNCE_MS),
                            );
                            if ok {
                                last[idx] = Some(now);
                            }
                            ok
                        };
                        if allowed {
                            let tx = EVENT_TX
                                .get_or_init(|| Mutex::new(None))
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .clone();
                            if let Some(tx) = tx {
                                let _ = tx.send(FlashEvent {
                                    app,
                                    hwnd: target.0 as usize as u32,
                                    at: now,
                                });
                            }
                        }
                    }
                }
            }
        }
        // 其它 shell 事件（REDRAW/ACTIVATED 等）暂不处理，交回 DefWindowProc。
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

thread_local! {
    /// `RegisterWindowMessageW("SHELLHOOK")` 的结果（每线程独立；窗口注册线程使用）。
    static SHELL_MSG: std::cell::RefCell<u32> = const { std::cell::RefCell::new(0) };
}

/// Shell hook 监听器（持有后台线程；Drop/stop 时清理窗口）。
pub struct ShellFlash {
    rx: Receiver<FlashEvent>,
    thread_id: u32,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ShellFlash {
    /// 启动隐藏窗口 + 消息循环（失败只返回 Err，调用方降级即可）。
    pub fn start() -> Result<Self, String> {
        let (tx, rx) = mpsc::channel::<FlashEvent>();
        {
            let mut slot = EVENT_TX.get_or_init(|| Mutex::new(None)).lock().map_err(|_| "event tx poisoned".to_string())?;
            *slot = Some(tx);
        }
        let (ready_tx, ready_rx) = mpsc::channel::<Result<u32, String>>();
        let thread = std::thread::Builder::new()
            .name("mland-shell-flash".to_string())
            .spawn(move || run_message_loop(ready_tx))
            .map_err(|e| format!("spawn shell-flash thread: {e}"))?;
        match ready_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok(thread_id)) => Ok(Self {
                rx,
                thread_id,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err("shell-flash thread init timeout".to_string()),
        }
    }

    /// 非阻塞取事件。
    pub fn try_recv(&self) -> Option<FlashEvent> {
        self.rx.try_recv().ok()
    }

    pub fn stop(&mut self) {
        if self.thread_id != 0 {
            unsafe {
                let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        if let Some(slot) = EVENT_TX.get() {
            if let Ok(mut s) = slot.lock() {
                *s = None;
            }
        }
    }
}

impl Drop for ShellFlash {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run_message_loop(ready_tx: Sender<Result<u32, String>>) {
    unsafe {
        let shell_msg = RegisterWindowMessageW(w!("SHELLHOOK"));
        if shell_msg == 0 {
            let _ = ready_tx.send(Err(format!(
                "RegisterWindowMessageW(SHELLHOOK) failed: {}",
                GetLastError().0
            )));
            return;
        }
        SHELL_MSG.with(|m| *m.borrow_mut() = shell_msg);
        let Ok(hinstance) = GetModuleHandleW(None) else {
            let _ = ready_tx.send(Err("GetModuleHandleW failed".to_string()));
            return;
        };
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: w!("MLandShellFlash"),
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            let err = GetLastError();
            // 已注册过（重复启动）也允许继续尝试创建窗口。
            if err.0 != 1410 {
                let _ = ready_tx.send(Err(format!("RegisterClassExW failed: {}", err.0)));
                return;
            }
        }
        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("MLandShellFlash"),
            w!(""),
            WINDOW_STYLE(WS_POPUP.0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance.into()),
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                let _ = ready_tx.send(Err(format!("CreateWindowExW failed: {e}")));
                return;
            }
        };
        if !RegisterShellHookWindow(hwnd).as_bool() {
            let _ = ready_tx.send(Err("RegisterShellHookWindow failed".to_string()));
            let _ = DestroyWindow(hwnd);
            return;
        }
        let tid = windows::Win32::System::Threading::GetCurrentThreadId();
        let _ = ready_tx.send(Ok(tid));
        let mut msg = MSG::default();
        loop {
            let r = GetMessageW(&mut msg, None, 0, 0);
            if r.0 <= 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = DeregisterShellHookWindow(hwnd);
        let _ = DestroyWindow(hwnd);
    }
}

// ------------------------------------------------------------------ 单测

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_exe_maps_qq_and_wechat() {
        assert_eq!(classify_exe("QQ.exe"), Some(FlashApp::QQ));
        assert_eq!(classify_exe(r"D:\Tencent\QQ\QQ.exe"), Some(FlashApp::QQ));
        assert_eq!(classify_exe("qq.EXE"), Some(FlashApp::QQ));
        assert_eq!(classify_exe("Weixin.exe"), Some(FlashApp::WeChat));
        assert_eq!(classify_exe("WeChat.exe"), Some(FlashApp::WeChat));
        assert_eq!(classify_exe("chrome.exe"), None);
    }

    #[test]
    fn debounce_one_second_window() {
        let now = Instant::now();
        let gap = Duration::from_millis(K_FLASH_DEBOUNCE_MS);
        assert!(debounce_ok(None, now, gap));
        assert!(!debounce_ok(Some(now), now + Duration::from_millis(999), gap));
        assert!(debounce_ok(Some(now), now + Duration::from_millis(1_000), gap));
    }

    #[test]
    fn interest_kinds() {
        assert!(is_interest_kind(HSHELL_FLASH));
        assert!(is_interest_kind(windows::Win32::UI::WindowsAndMessaging::HSHELL_REDRAW));
        assert!(!is_interest_kind(windows::Win32::UI::WindowsAndMessaging::HSHELL_WINDOWACTIVATED));
    }

    #[test]
    fn flash_const_matches_redraw_high_bit() {
        assert_eq!(
            HSHELL_FLASH,
            windows::Win32::UI::WindowsAndMessaging::HSHELL_REDRAW | 0x8000
        );
    }
}
