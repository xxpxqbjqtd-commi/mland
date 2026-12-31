//! v0.7.3：通知驱动通道（QQ + 微信）。
//!
//! - 独立后台线程轮询 `UserNotificationListener`（不受 auto-pop/岛可见门控）；
//! - 按 AUMID 识别 QQ（`QQ`）/ 微信（`WeChat`/`Weixin`/含“微信”），其余应用仍走主通知 worker；
//! - 新 id 才读 `wpndatabase.db` 副本（winsqlite3 动态绑定），按 handler（QQ/WeChat/Weixin）取 payload；
//! - launch allowlist：`ntqq-notification://`、`weixin://`（其余 scheme/本地路径一律拒绝）；
//! - 点击：ShellExecute launch URL → 等 ≤2.5s 匹配窗口 → 前置；失败回退 UIA（QQ true-double / 微信唤醒主窗）；
//! - 免打扰会话不产生通知 → 自然不上岛（新语义）。

use std::collections::{HashMap, HashSet};
use std::ffi::{c_char, c_int, c_void, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowTextW, IsWindowVisible, SetForegroundWindow,
    SwitchToThisWindow, SW_SHOWNORMAL,
};

use crate::notifications::{classify_notification_aumid, NotifyApp};

/// 一条通知驱动通道消息。
#[derive(Clone, Debug)]
pub struct NotifyChannelMsg {
    pub id: u32,
    pub app: NotifyApp,
    pub title: String,
    pub body: String,
    pub launch_url: Option<String>,
}

/// 通知驱动通道（独立线程；Drop 时停）。
pub struct NotifyChannel {
    rx: Receiver<NotifyChannelMsg>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl NotifyChannel {
    pub fn start() -> Self {
        let (tx, rx) = mpsc::channel::<NotifyChannelMsg>();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let handle = thread::Builder::new()
            .name("mland-notify-channel".to_string())
            .spawn(move || poll_loop(tx, stop2))
            .ok();
        Self { rx, stop, handle }
    }

    pub fn try_take(&self) -> Option<NotifyChannelMsg> {
        self.rx.try_recv().ok()
    }
}

impl Drop for NotifyChannel {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

const K_POLL_MS: u64 = 600;
const K_LOG_REPEAT_MS: u64 = 60_000;

fn poll_loop(tx: Sender<NotifyChannelMsg>, stop: Arc<AtomicBool>) {
    let mut seen: HashSet<u32> = HashSet::new();
    let mut baseline_done = false;
    let mut logged_aumids = false;
    let mut logged_handlers = false;
    let mut last_err: Option<Instant> = None;
    let mut last_none_hint: Option<Instant> = None;
    while !stop.load(Ordering::SeqCst) {
        match crate::notifications::notify_items_once() {
            Ok(items) => {
                // 微信通知诊断：完全看不到微信通知时每 60s 提示一次（用户已知且接受）。
                let has_wechat_now = items.iter().any(|i| {
                    classify_notification_aumid(&i.aumid) == Some(NotifyApp::WeChat)
                });
                if !has_wechat_now
                    && last_none_hint.map_or(true, |t| t.elapsed() >= Duration::from_millis(K_LOG_REPEAT_MS))
                {
                    last_none_hint = Some(Instant::now());
                    crate::logline!(
                        "notify channel wechat: no windows notifications (wechat uses its own notification UI; UIA channel is used instead)"
                    );
                }
                // 一次性诊断：所有非 DSH 的 AUMID（含未知应用），便于确认微信实际 AUMID。
                if !logged_aumids {
                    let mut others: Vec<String> = items
                        .iter()
                        .filter(|i| !looks_like_dsh(&i.aumid))
                        .map(|i| {
                            format!(
                                "{}[{}]",
                                i.aumid,
                                app_name_opt(classify_notification_aumid(&i.aumid))
                            )
                        })
                        .collect();
                    others.sort();
                    others.dedup();
                    crate::logline!("notify channel aumids (non-DSH)={:?}", others);
                    logged_aumids = true;
                }
                if !logged_handlers {
                    let handlers = db_handlers();
                    let qq_handler = handlers.iter().any(|h| h.eq_ignore_ascii_case("QQ"));
                    let wechat_handlers: Vec<String> = handlers
                        .iter()
                        .filter(|h| {
                            let h = h.to_ascii_lowercase();
                            h.contains("wechat") || h.contains("weixin")
                        })
                        .cloned()
                        .collect();
                    crate::logline!(
                        "notify channel handler diagnostics handlers_total={} qq_handler={} wechat_handlers={:?}",
                        handlers.len(),
                        qq_handler as i32,
                        wechat_handlers
                    );
                    if wechat_handlers.is_empty() {
                        crate::logline!(
                            "notify channel wechat: no notification handler found (wechat will not use notification channel until it registers a handler)"
                        );
                    }
                    logged_handlers = true;
                }
                let classified: Vec<_> = items
                    .into_iter()
                    .filter_map(|it| classify_notification_aumid(&it.aumid).map(|app| (it, app)))
                    .collect();
                if !baseline_done {
                    for (it, _) in &classified {
                        seen.insert(it.id);
                    }
                    baseline_done = true;
                    crate::logline!(
                        "notify channel baseline n={} (existing qq/wechat notifications ignored)",
                        classified.len()
                    );
                } else {
                    let new_items: Vec<_> = classified
                        .into_iter()
                        .filter(|(it, _)| !seen.contains(&it.id))
                        .collect();
                    if !new_items.is_empty() {
                        for (it, _) in &new_items {
                            seen.insert(it.id);
                        }
                        let ids: Vec<u32> = new_items.iter().map(|(it, _)| it.id).collect();
                        let payloads = query_payloads(&ids);
                        for (it, app) in new_items {
                            let payload = payloads.get(&it.id);
                            let (title, body, launch_url) = match payload {
                                Some((_, p)) => (
                                    if p.title.is_empty() {
                                        it.title.clone()
                                    } else {
                                        p.title.clone()
                                    },
                                    if p.body.is_empty() {
                                        it.body.clone()
                                    } else {
                                        p.body.clone()
                                    },
                                    p.launch.clone(),
                                ),
                                None => (it.title.clone(), it.body.clone(), None),
                            };
                            crate::logline!(
                                "notify channel new app={} id={} aumid='{}' title='{}' launch_url={}",
                                app_name(app),
                                it.id,
                                truncate(&it.aumid, 40),
                                truncate(&title, 40),
                                launch_url.is_some() as i32
                            );
                            let _ = tx.send(NotifyChannelMsg {
                                id: it.id,
                                app,
                                title,
                                body,
                                launch_url,
                            });
                        }
                    }
                }

            }
            Err(e) => {
                if last_err.map_or(true, |t| t.elapsed() >= Duration::from_millis(K_LOG_REPEAT_MS)) {
                    last_err = Some(Instant::now());
                    crate::logline!("notify channel poll error: {}", truncate(&e, 100));
                }
            }
        }
        thread::sleep(Duration::from_millis(K_POLL_MS));
    }
    crate::logline!("notify channel worker stopped");
}

fn looks_like_dsh(aumid: &str) -> bool {
    let a = aumid.to_ascii_lowercase();
    a.contains("deepseek") || a.starts_with("dsh") || a.contains(".dsh")
}

fn app_name_opt(app: Option<NotifyApp>) -> &'static str {
    match app {
        Some(NotifyApp::Qq) => "QQ",
        Some(NotifyApp::WeChat) => "WeChat",
        None => "unknown",
    }
}

pub fn app_name(app: NotifyApp) -> &'static str {
    match app {
        NotifyApp::Qq => "QQ",
        NotifyApp::WeChat => "微信",
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        s.chars().take(n).collect::<String>()
    }
}

// ------------------------------------------------------------------ toast payload 解析

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToastPayload {
    pub launch: Option<String>,
    pub title: String,
    pub body: String,
}

pub fn parse_toast_payload(xml: &str) -> Option<ToastPayload> {
    let launch = extract_attr(xml, "launch");
    let mut texts: Vec<String> = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<text>") {
        let begin = start + "<text>".len();
        let Some(rel_end) = rest[begin..].find("</text>") else {
            break;
        };
        let end = rel_end + begin;
        let t = unescape_xml(rest[begin..end].trim());
        if !t.is_empty() {
            texts.push(t);
        }
        rest = &rest[end + "</text>".len()..];
    }
    if launch.is_none() && texts.is_empty() {
        return None;
    }
    let title = texts.first().cloned().unwrap_or_default();
    let body = texts.iter().skip(1).cloned().collect::<Vec<_>>().join(" ");
    Some(ToastPayload { launch, title, body })
}

fn extract_attr(xml: &str, name: &str) -> Option<String> {
    let pat = format!("{name}=\"");
    let start = xml.find(&pat)? + pat.len();
    let end = xml[start..].find('"')? + start;
    Some(unescape_xml(&xml[start..end]))
}

fn unescape_xml(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// 通用 scheme allowlist：只允许 QQ / 微信的应用 scheme（禁止 http/file/任意 scheme）。
pub fn scheme_allowed(url: &str) -> bool {
    let u = url.trim().to_ascii_lowercase();
    u.starts_with("ntqq-notification://") || u.starts_with("weixin://")
}

/// 按 app 更严格的 allowlist（QQ 只 ntqq，微信只 weixin）。
pub fn scheme_allowed_for(app: NotifyApp, url: &str) -> bool {
    let u = url.trim().to_ascii_lowercase();
    match app {
        NotifyApp::Qq => u.starts_with("ntqq-notification://"),
        NotifyApp::WeChat => u.starts_with("weixin://"),
    }
}

// ------------------------------------------------------------------ winsqlite3 动态绑定

struct SqlApi {
    open_v2: unsafe extern "C" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int,
    close: unsafe extern "C" fn(*mut c_void) -> c_int,
    prepare_v2:
        unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut *mut c_void, *mut *const c_char) -> c_int,
    step: unsafe extern "C" fn(*mut c_void) -> c_int,
    finalize: unsafe extern "C" fn(*mut c_void) -> c_int,
    column_int64: unsafe extern "C" fn(*mut c_void, c_int) -> i64,
    column_text: unsafe extern "C" fn(*mut c_void, c_int) -> *const u8,
    column_bytes: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
}

fn sql_api() -> Option<&'static SqlApi> {
    static API: OnceLock<Option<SqlApi>> = OnceLock::new();
    API.get_or_init(|| unsafe { load_sql_api() }).as_ref()
}

unsafe fn load_sql_api() -> Option<SqlApi> {
    let module = LoadLibraryW(&HSTRING::from("winsqlite3.dll")).ok()?;
    unsafe fn sym(module: windows::Win32::Foundation::HMODULE, name: &str) -> Option<*const c_void> {
        let c = CString::new(name).ok()?;
        GetProcAddress(module, windows::core::PCSTR(c.as_ptr() as *const u8))
            .map(|f| f as *const c_void)
    }
    Some(SqlApi {
        open_v2: std::mem::transmute(sym(module, "sqlite3_open_v2")?),
        close: std::mem::transmute(sym(module, "sqlite3_close")?),
        prepare_v2: std::mem::transmute(sym(module, "sqlite3_prepare_v2")?),
        step: std::mem::transmute(sym(module, "sqlite3_step")?),
        finalize: std::mem::transmute(sym(module, "sqlite3_finalize")?),
        column_int64: std::mem::transmute(sym(module, "sqlite3_column_int64")?),
        column_text: std::mem::transmute(sym(module, "sqlite3_column_text")?),
        column_bytes: std::mem::transmute(sym(module, "sqlite3_column_bytes")?),
    })
}

/// 读 wpndatabase 副本，返回 id → (handler, payload)。只取 QQ/WeChat/Weixin handler。
pub fn query_payloads(ids: &[u32]) -> HashMap<u32, (String, ToastPayload)> {
    let mut out = HashMap::new();
    if ids.is_empty() {
        return out;
    }
    let Some(api) = sql_api() else {
        return out;
    };
    let Some(db_path) = copy_db() else {
        return out;
    };
    unsafe {
        let path_c = match CString::new(db_path.to_string_lossy().as_bytes()) {
            Ok(c) => c,
            Err(_) => return out,
        };
        let mut db: *mut c_void = std::ptr::null_mut();
        if (api.open_v2)(path_c.as_ptr(), &mut db, 1, std::ptr::null()) != 0 || db.is_null() {
            if !db.is_null() {
                let _ = (api.close)(db);
            }
            return out;
        }
        let sql = b"select n.Id, h.PrimaryId, n.Payload from Notification n join NotificationHandler h on h.RecordId = n.HandlerId order by n.ArrivalTime desc limit 100\0";
        let mut stmt: *mut c_void = std::ptr::null_mut();
        if (api.prepare_v2)(db, sql.as_ptr() as *const c_char, -1, &mut stmt, std::ptr::null_mut()) != 0 {
            let _ = (api.close)(db);
            return out;
        }
        loop {
            let rc = (api.step)(stmt);
            if rc != 100 {
                break;
            }
            let id = (api.column_int64)(stmt, 0) as u32;
            if !ids.contains(&id) {
                continue;
            }
            let handler_ptr = (api.column_text)(stmt, 1);
            if handler_ptr.is_null() {
                continue;
            }
            let handler_len = (api.column_bytes)(stmt, 1).max(0) as usize;
            let handler = std::slice::from_raw_parts(handler_ptr, handler_len);
            let handler = String::from_utf8_lossy(handler).to_string();
            let hl = handler.to_ascii_lowercase();
            if !(hl == "qq" || hl.contains("wechat") || hl.contains("weixin")) {
                continue;
            }
            let ptr = (api.column_text)(stmt, 2);
            if ptr.is_null() {
                continue;
            }
            let len = (api.column_bytes)(stmt, 2).max(0) as usize;
            let bytes = std::slice::from_raw_parts(ptr, len);
            if let Ok(xml) = std::str::from_utf8(bytes) {
                if let Some(p) = parse_toast_payload(xml) {
                    out.insert(id, (handler, p));
                }
            }
        }
        let _ = (api.finalize)(stmt);
        let _ = (api.close)(db);
    }
    out
}

/// 诊断：读取 wpndatabase 里已注册的通知 handler 列表（PrimaryId）。
pub fn db_handlers() -> Vec<String> {
    let mut out = Vec::new();
    let Some(api) = sql_api() else {
        return out;
    };
    let Some(db_path) = copy_db() else {
        return out;
    };
    unsafe {
        let Ok(path_c) = CString::new(db_path.to_string_lossy().as_bytes()) else {
            return out;
        };
        let mut db: *mut c_void = std::ptr::null_mut();
        if (api.open_v2)(path_c.as_ptr(), &mut db, 1, std::ptr::null()) != 0 || db.is_null() {
            if !db.is_null() {
                let _ = (api.close)(db);
            }
            return out;
        }
        let sql = b"select distinct PrimaryId from NotificationHandler\0";
        let mut stmt: *mut c_void = std::ptr::null_mut();
        if (api.prepare_v2)(db, sql.as_ptr() as *const c_char, -1, &mut stmt, std::ptr::null_mut()) != 0 {
            let _ = (api.close)(db);
            return out;
        }
        loop {
            if (api.step)(stmt) != 100 {
                break;
            }
            let ptr = (api.column_text)(stmt, 0);
            if ptr.is_null() {
                continue;
            }
            let len = (api.column_bytes)(stmt, 0).max(0) as usize;
            let bytes = std::slice::from_raw_parts(ptr, len);
            out.push(String::from_utf8_lossy(bytes).to_string());
        }
        let _ = (api.finalize)(stmt);
        let _ = (api.close)(db);
    }
    out.sort();
    out.dedup();
    out
}

fn copy_db() -> Option<std::path::PathBuf> {
    let src_dir = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
        .join("Microsoft")
        .join("Windows")
        .join("Notifications");
    let src = src_dir.join("wpndatabase.db");
    if !src.exists() {
        return None;
    }
    let dir = std::env::temp_dir()
        .join("mland-wpn")
        .join(std::process::id().to_string());
    std::fs::create_dir_all(&dir).ok()?;
    std::fs::copy(&src, dir.join("wpndatabase.db")).ok()?;
    for name in ["wpndatabase.db-wal", "wpndatabase.db-shm"] {
        let s = src_dir.join(name);
        if s.exists() {
            let _ = std::fs::copy(&s, dir.join(name));
        }
    }
    Some(dir.join("wpndatabase.db"))
}

// ------------------------------------------------------------------ 点击 launch URL / 回退

/// ShellExecute launch URL 并等待 ≤2.5s 匹配窗口；成功返回窗口句柄。
pub fn open_launch_url(url: &str, expected_title: &str, app: NotifyApp) -> Result<u64, String> {
    if !scheme_allowed_for(app, url) {
        return Err("scheme not allowed for app".to_string());
    }
    let url_w = HSTRING::from(url);
    let op = HSTRING::from("open");
    let ret = unsafe {
        ShellExecuteW(
            None,
            &op,
            &url_w,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if ret.0 as isize <= 32 {
        return Err(format!("ShellExecuteW ret={}", ret.0 as isize));
    }
    let deadline = Instant::now() + Duration::from_millis(2500);
    while Instant::now() < deadline {
        if let Some(hwnd) = find_target_window(app, expected_title) {
            unsafe {
                let _ = SetForegroundWindow(hwnd);
                SwitchToThisWindow(hwnd, true);
            }
            return Ok(hwnd.0 as usize as u64);
        }
        thread::sleep(Duration::from_millis(80));
    }
    Err(format!("timeout waiting window title='{expected_title}'"))
}

fn find_target_window(app: NotifyApp, expected: &str) -> Option<HWND> {
    struct Ctx<'a> {
        app: NotifyApp,
        expected: &'a str,
        out: Option<HWND>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, l: windows::Win32::Foundation::LPARAM) -> windows::core::BOOL {
        let ctx = &mut *(l.0 as *mut Ctx);
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                return true.into();
            }
            let mut class = [0u16; 128];
            let n = GetClassNameW(hwnd, &mut class);
            let class = String::from_utf16_lossy(&class[..n.max(0) as usize]);
            let class_ok = match ctx.app {
                NotifyApp::Qq => class == "Chrome_WidgetWin_1" || class == "TXGuiFoundation",
                NotifyApp::WeChat => {
                    class == "Qt51514QWindowIcon" || class == "WeChatMainWndForPC"
                }
            };
            if !class_ok {
                return true.into();
            }
            let mut title = [0u16; 512];
            let tn = GetWindowTextW(hwnd, &mut title);
            let title = String::from_utf16_lossy(&title[..tn.max(0) as usize]);
            if !title.is_empty()
                && title_matches_notification(&title, ctx.expected)
                || (ctx.app == NotifyApp::WeChat && title.trim() == "微信")
            {
                ctx.out = Some(hwnd);
            }
            true.into()
        }
    }
    let mut ctx = Ctx {
        app,
        expected,
        out: None,
    };
    unsafe {
        let _ = EnumWindows(Some(cb), windows::Win32::Foundation::LPARAM(&mut ctx as *mut _ as isize));
    }
    ctx.out
}

/// 通知标题 → 窗口标题匹配（QQ 截断 `xxx…等2个会话`、微信联系人名）。
pub fn title_matches_notification(window_title: &str, expected: &str) -> bool {
    let e = expected.trim();
    if e.is_empty() {
        return false;
    }
    if window_title.contains(e) {
        return true;
    }
    let primary = window_title
        .split('…')
        .next()
        .unwrap_or(window_title)
        .trim()
        .trim_end_matches("...")
        .trim();
    primary.chars().count() >= 4 && (e.starts_with(primary) || primary.starts_with(e))
}

/// 点击通知：优先 launch URL；失败回退现有 UIA（QQ true-double / 微信唤醒主窗）。
pub fn jump_via_launch_or_uia(
    req: crate::notify_activate::JumpRequest,
    url: String,
    notify_id: u32,
    app: NotifyApp,
) {
    let t0 = Instant::now();
    match open_launch_url(&url, &req.title, app) {
        Ok(hwnd) => {
            crate::logline!(
                "notify channel jump via=launch-url app={} opened_window=0x{:X} title='{}' elapsed_ms={}",
                app_name(app),
                hwnd,
                truncate(&req.title, 40),
                t0.elapsed().as_millis() as u64
            );
            if notify_id != 0 {
                match crate::notifications::dismiss_notification(notify_id) {
                    Ok(()) => crate::logline!("notify channel dismiss id={} ok=1", notify_id),
                    Err(e) => crate::logline!(
                        "notify channel dismiss id={} ok=0 reason='{}'",
                        notify_id,
                        truncate(&e, 60)
                    ),
                }
            }
        }
        Err(e) => {
            crate::logline!(
                "notify channel launch-url failed app={} reason='{}' -> fallback uia",
                app_name(app),
                truncate(&e, 80)
            );
            if app == NotifyApp::WeChat {
                match crate::notify_activate::wake_app_window("微信") {
                    Ok(()) => crate::logline!(
                        "notify channel fallback wechat wake ok=1 elapsed_ms={}",
                        t0.elapsed().as_millis() as u64
                    ),
                    Err(e) => crate::logline!("notify channel fallback wechat wake failed: {}", truncate(&e, 60)),
                }
                return;
            }
            let ctl = crate::notify_activate::JumpController::new();
            if !ctl.spawn(req) {
                crate::logline!("notify channel fallback uia spawn busy");
                return;
            }
            let deadline = Instant::now() + Duration::from_secs(8);
            while Instant::now() < deadline {
                if let Some(res) = ctl.try_take() {
                    crate::logline!(
                        "notify channel fallback uia ok={} strategy={} partial={} elapsed_ms={}",
                        res.ok as i32,
                        res.strategy,
                        res.partial as i32,
                        res.elapsed_ms
                    );
                    return;
                }
                thread::sleep(Duration::from_millis(50));
            }
            crate::logline!("notify channel fallback uia timeout");
        }
    }
}

// ------------------------------------------------------------------ 单测

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_aumids() {
        assert_eq!(classify_notification_aumid("QQ"), Some(NotifyApp::Qq));
        assert_eq!(classify_notification_aumid("qq"), Some(NotifyApp::Qq));
        assert_eq!(classify_notification_aumid("WeChat"), Some(NotifyApp::WeChat));
        assert_eq!(
            classify_notification_aumid("Weixin.exe"),
            Some(NotifyApp::WeChat)
        );
        assert_eq!(
            classify_notification_aumid("wechat_windows"),
            Some(NotifyApp::WeChat)
        );
        assert_eq!(classify_notification_aumid("DeepSeekHarness.Notify"), None);
        assert_eq!(classify_notification_aumid("dsh.app"), None);
        assert_eq!(classify_notification_aumid("DingTalk.exe"), None);
        assert_eq!(classify_notification_aumid(""), None);
    }

    #[test]
    fn parse_launch_and_texts() {
        let xml = r#"<toast launch="ntqq-notification://externalCommand?subcmd=openExternalWindow;peerUid=1;peerName=%E7%BE%A4A" activationType="protocol"><visual><binding template="ToastGeneric"><text>群A</text><text>[有人@我] 张三：你好 &amp; 再见</text></binding></visual></toast>"#;
        let p = parse_toast_payload(xml).expect("payload");
        assert_eq!(p.title, "群A");
        assert!(p.body.contains("你好 & 再见"));
        assert!(p.launch.as_deref().unwrap_or("").starts_with("ntqq-notification://"));
    }

    #[test]
    fn scheme_allowlist_qscheme_and_reject_others() {
        assert!(scheme_allowed("ntqq-notification://x"));
        assert!(scheme_allowed("weixin://dl/chat?x=1"));
        assert!(!scheme_allowed("http://x"));
        assert!(!scheme_allowed("file:///C:/x"));
        assert!(!scheme_allowed("https://x"));
        assert!(!scheme_allowed(""));
        assert!(!scheme_allowed("ntqq-notification:evil"));
        assert!(scheme_allowed_for(NotifyApp::Qq, "ntqq-notification://x"));
        assert!(!scheme_allowed_for(NotifyApp::Qq, "weixin://x"));
        assert!(scheme_allowed_for(NotifyApp::WeChat, "weixin://x"));
        assert!(!scheme_allowed_for(NotifyApp::WeChat, "ntqq-notification://x"));
    }

    #[test]
    fn notification_title_matches_truncated_window() {
        assert!(title_matches_notification("陈致逸老师粉…等2个会话", "陈致逸老师粉丝二群"));
        assert!(title_matches_notification("陈致逸老师粉丝二群", "陈致逸老师粉丝二群"));
        assert!(!title_matches_notification("QQ", "陈致逸老师粉丝二群"));
        assert!(!title_matches_notification("", ""));
        assert!(title_matches_notification("微信", "文件传输助手") == false);
    }

    #[test]
    fn parse_missing_text_or_launch() {
        assert!(parse_toast_payload("<toast></toast>").is_none());
        let p = parse_toast_payload(r#"<toast launch="weixin://x"><visual><binding><text>t</text></binding></visual></toast>"#)
            .unwrap();
        assert_eq!(p.title, "t");
        assert_eq!(p.body, "");
    }
}
