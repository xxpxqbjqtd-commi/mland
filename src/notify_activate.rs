//! v0.6.10 点击消息行 → 跳转到来源应用（窗口匹配优先；绝不为了"看起来跳了"启动新实例）。
//!
//! # 策略顺序（v0.6.10 重排，修复 DSH/QQ 两个真实 bug）
//! 1. **Toast 历史里有非空 launch** → `IApplicationActivationManager::ActivateApplication(aumid, launch)`
//!    （1.2s 上限，worker 线程 + `recv_timeout`）。只有能精确到对话时才走这里；
//!    QQ/DSH 的通知历史为空/launch 为空 → 不会用空参数去激活（v0.6.9 的 bug 之一）。
//! 2. **窗口匹配优先**（应用已在运行时的主路径）：`EnumWindows` 全部顶层窗（含隐藏/最小化），
//!    按 **窗口 AUMID / exe stem / 显示名 / 标题** 归一化打分（≥50），命中即
//!    `ShowWindow(SW_SHOW/SW_RESTORE)` + `AttachThreadInput` + `SetForegroundWindow` 前置并校验；
//!    **绝不启动新实例**（QQ 已登录主窗被隐藏时也不会打开登录器）。
//! 3. **仅当没有任何匹配窗口**才 `shell:AppsFolder\<aumid>` 启动，并 **600~800ms 内验证**
//!    （新窗口 / 前台变化 / 新进程）；验证不到 → 记 `apps-folder fake-success` 并继续/失败
//!    （v0.6.9 的另一个 bug：ShellExecute 返回 >32 就当成成功，DSH 实际什么都没发生）。
//! 4. 全失败 → 返回 `ok=false`（main 保持岛展开 + 日志）。
//!
//! # 诚实降级
//! - QQ 这类拿不到 launch 参数/URI 的通知：**只能**把已登录 QQ 主窗前置（日志
//!   `window-foreground evidence=exe-stem`），无法直达具体群聊（系统 API 无此能力）。
//! - 不模拟键鼠点击其它应用窗口；只调用激活 API / 窗口前置 API。
//!
//! # 线程 / 防连点
//! 每次点击一个独立线程（激活可能阻塞，绝不卡 UI）；`JumpController` 忙标记防连点；
//! 成功/失败/超时都会清忙标记。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use windows::core::{BOOL, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, PROPERTYKEY, RECT, WPARAM};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::{
    ApplicationActivationManager, IApplicationActivationManager, ShellExecuteW,
    NOTIFYICONIDENTIFIER, Shell_NotifyIconGetRect, AO_NONE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, EnumWindows, GetClassNameW, GetForegroundWindow, GetSystemMetrics, GetWindow,
    GetWindowLongPtrW, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, SendMessageTimeoutW, SetForegroundWindow, ShowWindow,
    SwitchToThisWindow, GWL_EXSTYLE, GW_OWNER, SEND_MESSAGE_TIMEOUT_FLAGS, SMTO_ABORTIFHUNG,
    SMTO_BLOCK, SMTO_ERRORONEXIT, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, SC_RESTORE, SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER, SW_RESTORE,
    SW_SHOW, SW_SHOWNORMAL, WM_APP, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_SYSCOMMAND, WS_EX_TOOLWINDOW,
};

/// `PKEY_AppUserModel_ID` = {9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}, pid=5。
const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: windows::core::GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};

/// 窗口匹配最低分（低于此分视为"没找到"）。
pub const K_WINDOW_MATCH_MIN_SCORE: i32 = 50;
/// apps-folder 启动后的**主验证窗口**（ms，lead 要求 600~800ms 内先判一次）。
pub const K_APPS_FOLDER_VERIFY_MS: u64 = 800;
/// apps-folder 冷启动宽限（ms）：UWP/打包应用从 ShellExecute 到窗口可见可能 >800ms
/// （实测画图约 2100ms）→ 主验证没证据时继续轮询到该上限，避免把真实启动误判成 fake-success。
pub const K_APPS_FOLDER_VERIFY_GRACE_MS: u64 = 2_500;
/// ActivateApplication 的最长等待（ms）；超时即放弃（继续窗口匹配，不让 UI 挂 8s）。
pub const K_ACTIVATE_TIMEOUT_MS: u64 = 1_200;

/// 一次点击跳转请求（UI 线程组装，线程内只读）。
#[derive(Clone, Debug)]
pub struct JumpRequest {
    pub aumid: String,
    pub app: String,
    pub title: String,
    pub body: String,
    pub notify_id: u32,
}

/// 跳转结果（后台线程 → UI 线程）。
#[derive(Clone, Debug)]
pub struct JumpResult {
    /// true = 已按某级策略激活/带到前台（UI 收起岛）；false = 全部失败（UI 保持展开）。
    pub ok: bool,
    /// 命中的策略名（失败时是最后尝试的策略名）。
    pub strategy: &'static str,
    /// 命中证据（如 `window-aumid` / `exe-stem` / `display-name` / `title` / `new-window`），日志用。
    pub evidence: String,
    /// 失败原因（成功时为空串）。
    pub reason: String,
    /// v0.6.11：部分成功（QQ 主窗已前置、UIA 未点到会话）—— 也收起岛，但日志标注 partial=1。
    pub partial: bool,
    pub elapsed_ms: u64,
}

/// 后台跳转控制器（忙标记 + 结果 channel；UI 线程非阻塞）。
pub struct JumpController {
    tx: Sender<JumpResult>,
    rx: Receiver<JumpResult>,
    busy: Arc<AtomicBool>,
}

impl Default for JumpController {
    fn default() -> Self {
        Self::new()
    }
}

impl JumpController {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            busy: Arc::new(AtomicBool::new(false)),
        }
    }

    /// 发起一次跳转（非阻塞）。返回 false = 上一次还在跑（重复点击被忽略，日志由调用方打）。
    pub fn spawn(&self, req: JumpRequest) -> bool {
        if self
            .busy
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return false;
        }
        let tx = self.tx.clone();
        let busy = self.busy.clone();
        let spawned = thread::Builder::new()
            .name("mland-notify-jump".to_string())
            .spawn(move || {
                // 无论成功/失败/panic（unwind）都清忙标记，避免永久锁死。
                let _guard = BusyGuard(busy.clone());
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
                let t0 = Instant::now();
                let mut res = run_strategies(&req);
                res.elapsed_ms = t0.elapsed().as_millis() as u64;
                // 先清忙标记再发结果：UI 收到结果时已可接受下一次点击（无竞态）。
                busy.store(false, Ordering::SeqCst);
                let _ = tx.send(res);
            });
        if let Err(e) = spawned {
            crate::logline!("notice jump spawn failed: {e}");
            self.busy.store(false, Ordering::SeqCst);
            return false;
        }
        true
    }

    /// 非阻塞取结果（UI 每帧调用；`None` = 还在跑/没点击）。
    pub fn try_take(&self) -> Option<JumpResult> {
        self.rx.try_recv().ok()
    }
}

struct BusyGuard(Arc<AtomicBool>);
impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

// ------------------------------------------------------------------ 窗口信息

/// 一个顶层窗口（枚举时的快照；用于匹配/前置/apps-folder 验证）。
#[derive(Clone, Debug)]
pub(crate) struct WinInfo {
    hwnd: HWND,
    pid: u32,
    exe_file: String,
    class: String,
    title: String,
    visible: bool,
    iconic: bool,
    rect: (i32, i32, i32, i32), // x, y, w, h
    owner: HWND,
    tool: bool,
    /// 窗口级 AUMID（`SHGetPropertyStoreForWindow` + `PKEY_AppUserModel_ID`；Electron 一般为空）。
    aumid: String,
}

impl WinInfo {
    fn area(&self) -> i64 {
        (self.rect.2.max(0) as i64) * (self.rect.3.max(0) as i64)
    }
}

fn virtual_screen() -> (i32, i32, i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let wins = unsafe { &mut *(lparam.0 as *mut Vec<WinInfo>) };
    unsafe {
        if hwnd.0.is_null() {
            return BOOL(1);
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return BOOL(1);
        }
        let mut buf = [0u16; 512];
        let n = GetWindowTextW(hwnd, &mut buf);
        let title = if n > 0 {
            String::from_utf16_lossy(&buf[..n as usize])
        } else {
            String::new()
        };
        let mut cbuf = [0u16; 256];
        let cn = GetClassNameW(hwnd, &mut cbuf);
        let class = if cn > 0 {
            String::from_utf16_lossy(&cbuf[..cn as usize])
        } else {
            String::new()
        };
        let mut r = RECT::default();
        let _ = GetWindowRect(hwnd, &mut r);
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        wins.push(WinInfo {
            hwnd,
            pid,
            exe_file: process_exe_file(pid),
            class,
            title,
            visible: IsWindowVisible(hwnd).as_bool(),
            iconic: IsIconic(hwnd).as_bool(),
            rect: (r.left, r.top, r.right - r.left, r.bottom - r.top),
            owner: GetWindow(hwnd, GW_OWNER).unwrap_or_default(),
            tool: ex & WS_EX_TOOLWINDOW.0 != 0,
            aumid: window_aumid(hwnd),
        });
    }
    BOOL(1)
}

/// 枚举全部顶层窗口（含隐藏/最小化；不预过滤，过滤在 [`window_is_candidate`]）。
fn collect_windows() -> Vec<WinInfo> {
    let mut wins: Vec<WinInfo> = Vec::new();
    let ptr = &mut wins as *mut Vec<WinInfo> as isize;
    let _ = unsafe { EnumWindows(Some(enum_windows_cb), LPARAM(ptr)) };
    wins
}

fn window_aumid(hwnd: HWND) -> String {
    let store: windows::core::Result<IPropertyStore> =
        unsafe { SHGetPropertyStoreForWindow(hwnd) };
    let Ok(store) = store else { return String::new() };
    let v: windows::core::Result<
        windows::Win32::System::Com::StructuredStorage::PROPVARIANT,
    > = unsafe { store.GetValue(&PKEY_APP_USER_MODEL_ID) };
    let Ok(pv) = v else { return String::new() };
    match unsafe { PropVariantToStringAlloc(&pv) } {
        Ok(pw) => {
            let s = unsafe { pw.to_string() }.unwrap_or_default();
            unsafe { CoTaskMemFree(Some(pw.0 as *const core::ffi::c_void)) };
            s
        }
        Err(_) => String::new(),
    }
}

fn process_exe_file(pid: u32) -> String {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return String::new();
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR::from_raw(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || len == 0 {
            return String::new();
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit(|c| c == '\\' || c == '/')
            .next()
            .unwrap_or("")
            .to_string()
    }
}

// ------------------------------------------------------------------ 纯函数（匹配/打分，可单测）

/// 名称归一化：小写 + 只保留字母数字（去空格/点/横线/下划线；保留中文）。
pub(crate) fn normalize_name(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// AUMID 的已知"通知/应用后缀"（Electron 通知 AUMID 常见 `.Notify`；打包应用 `.App` 等）。
const KNOWN_SUFFIXES: [&str; 5] = [".Notify", ".App", ".Desktop", ".AppNotify", ".AppDesktop"];

/// 去掉已知后缀（大小写不敏感；循环直到稳定）。
pub(crate) fn strip_known_suffix(s: &str) -> &str {
    let mut cur = s;
    loop {
        let mut hit = false;
        for suf in KNOWN_SUFFIXES {
            if cur.len() > suf.len() && cur.to_lowercase().ends_with(&suf.to_lowercase()) {
                cur = &cur[..cur.len() - suf.len()];
                hit = true;
                break;
            }
        }
        if !hit {
            return cur;
        }
    }
}

/// AUMID 的"应用身份"（打包/非打包统一的匹配键）：去后缀再归一化。
///
/// 例：`DeepSeekHarness.Notify` → `deepseekharness`；`QQ` → `qq`。
pub(crate) fn aumid_identity(aumid: &str) -> String {
    normalize_name(strip_known_suffix(aumid.trim()))
}

/// AUMID 的"App 段"（`Pkg_family!AppId` → `appid`；否则同 [`aumid_identity`]）。
pub(crate) fn aumid_app_token(aumid: &str) -> String {
    let s = aumid.trim();
    let s = s.rsplit('!').next().unwrap_or(s);
    normalize_name(strip_known_suffix(s))
}

/// exe 文件名 → 归一化 stem：`D:\DSH\DeepSeek Harness.exe` → `deepseekharness`。
pub(crate) fn exe_stem_norm(exe_file: &str) -> String {
    let base = exe_file
        .rsplit(|c| c == '\\' || c == '/')
        .next()
        .unwrap_or(exe_file);
    let lower = base.to_ascii_lowercase();
    normalize_name(lower.strip_suffix(".exe").unwrap_or(&lower))
}

/// 窗口是否可能作为候选（过滤 tool/owner/tiny/离屏/IME/空标题）。
fn window_is_candidate(w: &WinInfo, self_pid: u32) -> bool {
    if w.pid == 0 || w.pid == self_pid {
        return false;
    }
    if w.tool || !w.owner.0.is_null() {
        return false;
    }
    let cls = w.class.to_ascii_uppercase();
    if cls.contains("MSCTFIME") || cls == "IME" {
        return false;
    }
    // 最小化窗口的 GetWindowRect 常是 (-32000,-32000,...)：尺寸/离屏检查会误杀，
    // 但最小化主窗正是我们要 SW_RESTORE 的目标 → 只对非最小化窗口做尺寸/离屏过滤。
    if !w.iconic {
        if w.rect.2 < 120 || w.rect.3 < 80 {
            return false;
        }
        // 完全在虚拟屏幕外（QQ 有一个 320x1440、y=-1440 的离屏窗）。
        let (vx, vy, vw, vh) = virtual_screen();
        let (x, y, cw, ch) = w.rect;
        let intersects = x < vx + vw && x + cw > vx && y < vy + vh && y + ch > vy;
        if !intersects {
            return false;
        }
    }
    // 空标题的隐藏 Electron 辅助窗不参与（UWP 窗口 AUMID 命中例外，见 score_window）。
    if w.title.trim().is_empty() && w.aumid.trim().is_empty() {
        return false;
    }
    true
}

/// 窗口与目标通知的匹配分（0 = 不匹配；越高越可信）。纯函数，可单测。
///
/// 分级（取最大）：
/// - 窗口 AUMID == 通知 AUMID（均归一化/剥后缀）→ 100（UWP / Steam 这类有窗口 AUMID 的应用）
/// - 进程 exe stem == 通知 AUMID 的 App 段 → 90（DSH：deepseekharness；QQ：qq）
/// - 进程 exe stem == 显示名 → 80
/// - exe stem 与显示名互相包含 → 70
/// - 窗口标题包含显示名（≥2 字）→ 60
/// - 显示名包含标题（≥2 字且差≤4）→ 50
/// - App 段与 exe stem 互相包含（≥3 字）→ 40
pub(crate) fn score_window(w: &WinInfo, req: &JumpRequest) -> i32 {
    let target_id = aumid_identity(&req.aumid);
    let target_app = aumid_app_token(&req.aumid);
    let display = normalize_name(&req.app);
    let win_id = aumid_identity(&w.aumid);
    let exe = exe_stem_norm(&w.exe_file);
    let title = normalize_name(&w.title);

    let mut score = 0;
    if !target_id.is_empty() && !win_id.is_empty() && win_id == target_id {
        score = score.max(100);
    }
    if !target_app.is_empty() && !exe.is_empty() && exe == target_app {
        score = score.max(90);
    }
    if !display.is_empty() && !exe.is_empty() && exe == display {
        score = score.max(80);
    }
    if !display.is_empty()
        && !exe.is_empty()
        && (exe.contains(&display) || display.contains(&exe))
        && display.len().min(exe.len()) >= 3
    {
        score = score.max(70);
    }
    if display.len() >= 2 && title.contains(&display) {
        score = score.max(60);
    }
    if title.len() >= 2
        && display.len() >= 2
        && display.contains(&title)
        && display.len().saturating_sub(title.len()) <= 4
    {
        score = score.max(50);
    }
    if target_app.len() >= 3 && exe.len() >= 3 && (exe.contains(&target_app) || target_app.contains(&exe)) {
        score = score.max(40);
    }
    score
}

/// 命中证据标签（日志用）。
pub(crate) fn window_evidence(w: &WinInfo, req: &JumpRequest) -> &'static str {
    let target_id = aumid_identity(&req.aumid);
    let target_app = aumid_app_token(&req.aumid);
    let display = normalize_name(&req.app);
    let win_id = aumid_identity(&w.aumid);
    let exe = exe_stem_norm(&w.exe_file);
    let title = normalize_name(&w.title);
    if !target_id.is_empty() && win_id == target_id {
        return "window-aumid";
    }
    if !target_app.is_empty() && !exe.is_empty() && exe == target_app {
        return "exe-stem";
    }
    if !display.is_empty() && !exe.is_empty() && exe == display {
        return "display-name";
    }
    if !display.is_empty() && !exe.is_empty() && (exe.contains(&display) || display.contains(&exe)) {
        return "exe-contains-display";
    }
    if display.len() >= 2 && title.contains(&display) {
        return "title";
    }
    if title.len() >= 2 && display.contains(&title) {
        return "title-partial";
    }
    "partial"
}

/// 纯选择逻辑（单测用：不碰系统 API）。
pub(crate) fn pick_best_window(
    wins: &[WinInfo],
    req: &JumpRequest,
    self_pid: u32,
) -> Option<(WinInfo, i32, &'static str)> {
    let mut best: Option<(WinInfo, i32, &'static str)> = None;
    for w in wins {
        if !window_is_candidate(w, self_pid) {
            continue;
        }
        let score = score_window(w, req);
        if score < K_WINDOW_MATCH_MIN_SCORE {
            continue;
        }
        let better = match &best {
            None => true,
            Some((bw, bs, _)) => {
                (score, w.area(), w.visible as i32, !w.iconic as i32)
                    > (*bs, bw.area(), bw.visible as i32, !bw.iconic as i32)
            }
        };
        if better {
            best = Some((w.clone(), score, window_evidence(w, req)));
        }
    }
    best
}

/// apps-folder 启动验证：after 相对 before 是否出现了"匹配目标"的证据。
///
/// 返回 `Some("new-window")` / `Some("foreground")` / `Some("new-process")` / `None`（=假成功）。
pub(crate) fn verify_launch(
    before: &[WinInfo],
    after: &[WinInfo],
    foreground_before: HWND,
    foreground_now: HWND,
    req: &JumpRequest,
    self_pid: u32,
) -> Option<&'static str> {
    let before_hwnds: std::collections::HashSet<isize> =
        before.iter().map(|w| w.hwnd.0 as isize).collect();
    let before_pids: std::collections::HashSet<u32> = before.iter().map(|w| w.pid).collect();
    let mut matched: Vec<&WinInfo> = after
        .iter()
        .filter(|w| window_is_candidate(w, self_pid) && score_window(w, req) >= K_WINDOW_MATCH_MIN_SCORE)
        .collect();
    if matched.is_empty() {
        return None;
    }
    matched.sort_by_key(|w| std::cmp::Reverse(w.area()));
    if matched
        .iter()
        .any(|w| w.visible && !before_hwnds.contains(&(w.hwnd.0 as isize)))
    {
        return Some("new-window");
    }
    if foreground_now != foreground_before && matched.iter().any(|w| w.hwnd == foreground_now) {
        return Some("foreground");
    }
    if matched.iter().any(|w| !before_pids.contains(&w.pid)) {
        return Some("new-process");
    }
    // 通用兜底：目标窗口标题/AUMID 与通知文本对不上时（如画图 mspaint），
    // 只要 ShellExecute 后出现了**新进程的新可见窗口**或前台切到新进程，也算"真启动了"。
    if after.iter().any(|w| {
        window_is_candidate(w, self_pid)
            && w.visible
            && !before_hwnds.contains(&(w.hwnd.0 as isize))
            && !before_pids.contains(&w.pid)
    }) {
        return Some("new-window-generic");
    }
    if foreground_now != foreground_before && !foreground_now.0.is_null() {
        let mut fg_pid: u32 = 0;
        unsafe {
            GetWindowThreadProcessId(foreground_now, Some(&mut fg_pid));
        }
        if fg_pid != 0 && !before_pids.contains(&fg_pid) {
            return Some("foreground-new-process");
        }
    }
    None
}

// ------------------------------------------------------------------ 策略链

/// 只有**非空 launch** 才允许 ActivateApplication（v0.6.9 bug 回归：空参数会激活失败/假成功）。
pub(crate) fn should_try_activate(launch: &str) -> bool {
    !launch.trim().is_empty()
}

#[allow(unused_assignments)] // last_reason 只在全部策略失败时读取（分支赋值是刻意的）
fn run_strategies(req: &JumpRequest) -> JumpResult {
    crate::logline!(
        "notify jump start aumid='{}' app='{}' title='{}' notify_id={}",
        req.aumid,
        req.app,
        truncate(&req.title, 60),
        req.notify_id
    );
    let t0 = Instant::now();
    let self_pid = std::process::id();
    let mut last_reason = String::from("no-strategy");

    // ---- 策略 1：toast 历史里有**非空 launch** → ActivateApplication（能精确到对话时优先）
    if !req.aumid.is_empty() {
        match toast_launch_for(req) {
            Ok(Some((launch, activation))) if should_try_activate(&launch) => {
                crate::logline!(
                    "notify jump strategy=toast-history matched=1 launch_len={} activation={:?}",
                    launch.len(),
                    activation
                );
                if looks_like_protocol_uri(&launch) && shell_open(&launch) {
                    crate::logline!(
                        "notify jump strategy=toast-launch-uri ok=1 launch='{}'",
                        truncate(&launch, 80)
                    );
                    return ok("toast-launch-uri", "launch-uri", t0);
                }
                match activate_application_timed(&req.aumid, &launch) {
                    Ok(pid) => {
                        crate::logline!(
                            "notify jump strategy=toast-history ok=1 pid={pid} launch_len={}",
                            launch.len()
                        );
                        return ok("toast-history", "launch", t0);
                    }
                    Err(e) => {
                        last_reason = format!("toast-history: {e}");
                        crate::logline!("notify jump strategy=toast-history ok=0 reason='{e}'");
                    }
                }
            }
            Ok(Some((_, _))) | Ok(None) => {
                // 命中历史但 launch 为空 / 历史为空：**不**用空参数去 ActivateApplication（v0.6.9 bug）。
                last_reason = "toast-history: empty-launch".to_string();
                crate::logline!(
                    "notify jump strategy=toast-history skip reason=empty-launch aumid='{}' title='{}'",
                    req.aumid,
                    truncate(&req.title, 60)
                );
            }
            Err(e) => {
                last_reason = format!("toast-history: {e}");
                crate::logline!("notify jump strategy=toast-history skip reason='{e}'");
            }
        }
    }

    // ---- v0.6.11：QQ 专属流程（UIA 打开对应群聊/联系人；托盘唤回 + 窗口恢复 + 搜索兜底）
    if is_qq_target(req) {
        return run_qq_strategies(req, t0);
    }
    // ---- 策略 2：窗口匹配优先（应用已在运行时的主路径；绝不启动新实例）
    let bg_before = collect_windows();
    if let Some((w, score, evidence)) = pick_best_window(&bg_before, req, self_pid) {
        crate::logline!(
            "notify jump window-match score={score} evidence={evidence} hwnd=0x{:X} pid={} visible={} iconic={} title='{}'",
            w.hwnd.0 as usize,
            w.pid,
            w.visible as i32,
            w.iconic as i32,
            truncate(&w.title, 60)
        );
        let (fg_ok, fg_before, fg_after) = bring_to_foreground(w.hwnd);
        if fg_ok {
            crate::logline!(
                "notify jump strategy=window-foreground ok=1 evidence={evidence} score={score} hwnd=0x{:X} pid={} foreground_before='{}' foreground_after='{}'",
                w.hwnd.0 as usize,
                w.pid,
                truncate(&fg_before, 60),
                truncate(&fg_after, 60)
            );
            return ok("window-foreground", evidence, t0);
        }
        last_reason = format!("window-foreground: foreground-refused score={score}");
        crate::logline!(
            "notify jump strategy=window-foreground ok=0 reason='foreground-refused' score={score} hwnd=0x{:X}",
            w.hwnd.0 as usize
        );
        // 找到窗口但前置失败：不再走 apps-folder（那会启动新实例，违背"窗口优先"）。
        return JumpResult {
            ok: false,
            strategy: "window-foreground",
            evidence: evidence.to_string(),
            reason: last_reason,
            partial: false,
            elapsed_ms: t0.elapsed().as_millis() as u64,
        };
    }
    crate::logline!("notify jump window-match none (aumid='{}' app='{}')", req.aumid, req.app);

    // ---- 策略 3：仅当没有任何匹配窗口 → apps-folder 启动 + 验证
    if !req.aumid.is_empty() {
        let target = format!("shell:AppsFolder\\{}", req.aumid);
        let fg_before = unsafe { GetForegroundWindow() };
        let hinst = shell_open_hinst(&target);
        if hinst > 32 {
            let primary_deadline = Instant::now() + Duration::from_millis(K_APPS_FOLDER_VERIFY_MS);
            let grace_deadline = Instant::now() + Duration::from_millis(K_APPS_FOLDER_VERIFY_GRACE_MS);
            let mut logged_grace = false;
            loop {
                let after = collect_windows();
                let fg = unsafe { GetForegroundWindow() };
                if let Some(evidence) =
                    verify_launch(&bg_before, &after, fg_before, fg, req, self_pid)
                {
                    crate::logline!(
                        "notify jump strategy=apps-folder ok=1 verified={evidence} hinst=0x{hinst:X} verify_ms={}",
                        t0.elapsed().as_millis()
                    );
                    return ok("apps-folder", evidence, t0);
                }
                let now = Instant::now();
                if now >= grace_deadline {
                    break;
                }
                if now >= primary_deadline && !logged_grace {
                    logged_grace = true;
                    crate::logline!(
                        "notify jump apps-folder verify_primary_timeout ({}ms 内无证据，继续宽限到 {}ms)",
                        K_APPS_FOLDER_VERIFY_MS,
                        K_APPS_FOLDER_VERIFY_GRACE_MS
                    );
                }
                thread::sleep(Duration::from_millis(100));
            }
            last_reason = "apps-folder: fake-success".to_string();
            crate::logline!(
                "notify jump strategy=apps-folder fake-success hinst=0x{hinst:X} verified=0 verify_ms={} (>{}ms 仍无新窗口/前台/进程)",
                t0.elapsed().as_millis(),
                K_APPS_FOLDER_VERIFY_GRACE_MS
            );
        } else {
            last_reason = format!("apps-folder: hinst=0x{hinst:X}");
            crate::logline!("notify jump strategy=apps-folder ok=0 hinst=0x{hinst:X}");
        }
    }

    crate::logline!(
        "notify jump failed strategy=failed reason='{}' elapsed_ms={}",
        last_reason,
        t0.elapsed().as_millis()
    );
    JumpResult {
        ok: false,
        strategy: "failed",
        evidence: String::new(),
        reason: last_reason,
        partial: false,
        elapsed_ms: t0.elapsed().as_millis() as u64,
    }
}

fn ok(strategy: &'static str, evidence: &str, t0: Instant) -> JumpResult {
    JumpResult {
        ok: true,
        strategy,
        evidence: evidence.to_string(),
        reason: String::new(),
        partial: false,
        elapsed_ms: t0.elapsed().as_millis() as u64,
    }
}

/// v0.6.11：部分成功（QQ 主窗带到前台、但 UIA 没点到会话）—— ok=true（收起岛）且 partial=true。
fn ok_partial(strategy: &'static str, evidence: &str, t0: Instant) -> JumpResult {
    JumpResult {
        ok: true,
        strategy,
        evidence: evidence.to_string(),
        reason: String::new(),
        partial: true,
        elapsed_ms: t0.elapsed().as_millis() as u64,
    }
}

// ------------------------------------------------------------------ QQ 会话跳转（UIA，v0.6.11）

/// QQ 跳转总预算（含托盘唤回/消息页/找行/点击/验证/搜索兜底）。
pub const K_QQ_TOTAL_MS: u64 = 5_000;

fn is_qq_target(req: &JumpRequest) -> bool {
    normalize_name(&req.app) == "qq"
        || aumid_identity(&req.aumid) == "qq"
        || aumid_app_token(&req.aumid) == "qq"
}

fn qq_window_class_ok(class: &str) -> bool {
    class == "Chrome_WidgetWin_1" || class == "TXGuiFoundation"
}

/// v0.6.16：主窗标题必须是 `QQ`（排除标题=群名的会话窗/聊天窗）。
pub(crate) fn is_qq_main_title(title: &str) -> bool {
    title.trim() == "QQ"
}

/// v0.6.16：窄版主窗（宽≥300）也接受为可交互；隐藏/最小化仍走 tray/SC_RESTORE。
pub(crate) fn qq_main_interactive(
    visible: bool,
    iconic: bool,
    w: i32,
    h: i32,
    onscreen: bool,
) -> bool {
    visible && !iconic && w >= 300 && h >= 300 && onscreen
}

fn qq_is_interactive(w: &WinInfo) -> bool {
    if !qq_window_class_ok(&w.class) || w.tool || !w.owner.0.is_null() {
        return false;
    }
    let onscreen = rect_intersects_screen(w.rect);
    qq_main_interactive(w.visible, w.iconic, w.rect.2, w.rect.3, onscreen)
}

/// v0.6.14 纯函数：候选窗是否允许 —— 完全离屏且不可见的预加载窗排除。
pub(crate) fn qq_candidate_allowed(onscreen: bool, visible: bool) -> bool {
    onscreen || visible
}

/// v0.6.14 纯函数：选窗排序键（完全在屏内 > 前台 > 可见 > 面积）。
pub(crate) fn qq_pick_key(
    fully_inside: bool,
    foreground: bool,
    visible: bool,
    area: i64,
) -> (i32, i32, i32, i64) {
    (
        fully_inside as i32,
        foreground as i32,
        visible as i32,
        area,
    )
}

/// v0.6.14 纯函数：完全离屏窗口的移回目标（工作区居中，保持大小并 clamp）。
pub(crate) fn move_target_rect(
    rect: (i32, i32, i32, i32),
    work: (i32, i32, i32, i32),
) -> (i32, i32, i32, i32) {
    let (wx, wy, ww, wh) = work;
    let (_, _, cw, ch) = rect;
    let width = cw.clamp(300, ww.max(300));
    let height = ch.clamp(200, wh.max(200));
    (wx + (ww - width) / 2, wy + (wh - height) / 2, width, height)
}

/// 矩形与虚拟屏是否有交集。
fn rect_intersects_screen(rect: (i32, i32, i32, i32)) -> bool {
    let (vx, vy, vw, vh) = virtual_screen();
    let (x, y, w, h) = rect;
    w > 0 && h > 0 && x < vx + vw && x + w > vx && y < vy + vh && y + h > vy
}

/// 矩形是否完全在虚拟屏外（与屏幕无交集）——只有这种窗口才允许移回。
fn qq_fully_offscreen(w: &WinInfo) -> bool {
    !rect_intersects_screen(w.rect)
}

/// 窗口所在显示器的工作区（取不到回退虚拟屏）。
fn work_area_for(hwnd: HWND) -> (i32, i32, i32, i32) {
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !monitor.is_invalid() && GetMonitorInfoW(monitor, &mut info).as_bool() {
            let r = info.rcWork;
            return (r.left, r.top, r.right - r.left, r.bottom - r.top);
        }
    }
    virtual_screen()
}

/// 矩形是否完全落在工作区内。
fn rect_fully_inside(rect: (i32, i32, i32, i32), work: (i32, i32, i32, i32)) -> bool {
    let (x, y, w, h) = rect;
    let (wx, wy, ww, wh) = work;
    w > 0 && h > 0 && x >= wx && y >= wy && x + w <= wx + ww && y + h <= wy + wh
}

/// 找 QQ 主窗：exe=QQ.exe、class 为 Chromium 顶层窗、无 owner、非 tool；
/// v0.6.14 选窗规则（lead 确认）：**完全在屏内 > 前台 > 可见 > 面积**；
/// 完全离屏且不可见的预加载窗直接排除；每候选打日志 + 选中日志。
fn find_qq_main_window() -> Option<WinInfo> {
    find_qq_main_window_impl(true)
}

/// 轮询/等待专用：不打印每个候选（避免 25ms 轮询把日志刷爆）。
fn find_qq_main_window_quiet() -> Option<WinInfo> {
    find_qq_main_window_impl(false)
}

fn find_qq_main_window_impl(verbose: bool) -> Option<WinInfo> {
    let fg = unsafe { GetForegroundWindow() };
    let wins = collect_windows();
    let mut allowed: Vec<WinInfo> = Vec::new();
    for w in wins {
        if exe_stem_norm(&w.exe_file) != "qq" || !qq_window_class_ok(&w.class) || w.tool {
            continue;
        }
        if !w.owner.0.is_null() {
            continue;
        }
        // v0.6.16：标题必须是 QQ（排除会话窗/聊天窗）
        if !is_qq_main_title(&w.title) {
            continue;
        }
        if !w.iconic && (w.rect.2 < 300 || w.rect.3 < 200) {
            continue;
        }
        let onscreen = rect_intersects_screen(w.rect);
        // 完全离屏且不可见 = QQ 预加载隐藏窗：直接排除。
        if !qq_candidate_allowed(onscreen, w.visible) {
            continue;
        }
        allowed.push(w);
    }
    // v0.6.14：只要有可见窗口，就绝不选隐藏窗（隐藏预加载窗可能完全在屏内但不可交互）。
    let any_visible = allowed.iter().any(|w| w.visible);
    if any_visible {
        allowed.retain(|w| w.visible);
    }
    let mut best: Option<(i32, i32, i64, WinInfo)> = None;
    let mut candidate_count = 0usize;
    for w in allowed {
        candidate_count += 1;
        let fully = rect_fully_inside(w.rect, work_area_for(w.hwnd)) as i32;
        let is_fg = (w.hwnd == fg) as i32;
        let key = qq_pick_key(fully != 0, is_fg != 0, w.visible, w.area());
        let (kf, kfg, _kvis, karea) = key;
        if verbose {
            crate::logline!(
                "qq window cand hwnd=0x{:X} rect=({},{},{},{}) visible={} iconic={} onscreen={} fully={} fg={} area={}",
                w.hwnd.0 as usize,
                w.rect.0,
                w.rect.1,
                w.rect.2,
                w.rect.3,
                w.visible as i32,
                w.iconic as i32,
                rect_intersects_screen(w.rect) as i32,
                fully,
                is_fg,
                w.area()
            );
        }
        // 兜底名单已过滤为「有可见则仅可见」，这里排序：完全在屏内 > 前台 > 面积。
        let better = match &best {
            None => true,
            Some((bf, bfg, barea, _)) => {
                kf > *bf || (kf == *bf && kfg > *bfg) || (kf == *bf && kfg == *bfg && karea > *barea)
            }
        };
        if better {
            best = Some((kf, kfg, karea, w));
        }
    }
    let picked = best.map(|(_, _, _, w)| w);
    if verbose {
        if let Some(w) = &picked {
            crate::logline!(
                "qq main-window accept hwnd=0x{:X} rect=({},{},{},{}) visible={} iconic={} onscreen={} narrow={} candidates={candidate_count}",
                w.hwnd.0 as usize,
                w.rect.0,
                w.rect.1,
                w.rect.2,
                w.rect.3,
                w.visible as i32,
                w.iconic as i32,
                rect_intersects_screen(w.rect) as i32,
                ((w.rect.2) < 700) as i32
            );
        } else {
            crate::logline!("qq main-window none");
        }
    }
    picked
}
fn find_qq_tray_host(pid: u32) -> Option<HWND> {
    let mut hosts: Vec<HWND> = collect_windows()
        .into_iter()
        .filter(|w| w.pid == pid && w.class == "Electron_NotifyIconHostWindow")
        .map(|w| w.hwnd)
        .collect();
    hosts.sort_by_key(|h| h.0 as isize);
    hosts.dedup_by_key(|h| h.0 as isize);
    if hosts.len() == 1 {
        Some(hosts[0])
    } else {
        None
    }
}

fn qq_tray_icon_ids(host: HWND) -> Vec<u32> {
    let mut ids = Vec::new();
    for id in 2u32..=256 {
        let ident = NOTIFYICONIDENTIFIER {
            cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: host,
            uID: id,
            guidItem: windows::core::GUID::zeroed(),
        };
        if unsafe { Shell_NotifyIconGetRect(&ident) }.is_ok() {
            ids.push(id);
        }
    }
    ids
}

fn send_qq_tray_click(host: HWND, icon_id: u32) -> bool {
    let flags = SEND_MESSAGE_TIMEOUT_FLAGS(SMTO_ABORTIFHUNG.0 | SMTO_BLOCK.0 | SMTO_ERRORONEXIT.0);
    for m in [WM_LBUTTONDOWN, WM_LBUTTONUP, WM_LBUTTONDBLCLK, WM_LBUTTONUP] {
        let r = unsafe {
            SendMessageTimeoutW(
                host,
                WM_APP + 1,
                WPARAM(icon_id as usize),
                LPARAM(m as isize),
                flags,
                250,
                None,
            )
        };
        if r.0 == 0 {
            return false;
        }
    }
    true
}

/// QQ 最小化恢复：只发 `WM_SYSCOMMAND / SC_RESTORE`（最小化窗 renderer 还活着，安全）。
/// **不用 ShowWindow(SW_SHOW) 去"挖出"隐藏 webview 窗口**——Electron 会停在空白/骨架。
fn restore_minimized_qq(w: &WinInfo) -> bool {
    let flags = SEND_MESSAGE_TIMEOUT_FLAGS(SMTO_ABORTIFHUNG.0 | SMTO_BLOCK.0 | SMTO_ERRORONEXIT.0);
    let r = unsafe {
        SendMessageTimeoutW(
            w.hwnd,
            WM_SYSCOMMAND,
            WPARAM(SC_RESTORE as usize),
            LPARAM(0),
            flags,
            1_000,
            None,
        )
    };
    r.0 != 0
}

/// 托盘双击唤回（Electron notify icon host）：让 QQ **自己**恢复窗口，渲染才正常。
fn try_qq_tray_wake(pid: u32) -> Result<(), String> {
    let host = find_qq_tray_host(pid).ok_or("no unique Electron_NotifyIconHostWindow")?;
    let ids = qq_tray_icon_ids(host);
    let icon = crate::uia_click::tray_icon_choice(&ids)?;
    let sent = send_qq_tray_click(host, icon);
    crate::logline!(
        "notify jump qq tray wake icon_id={icon} sent={sent} host=0x{:X}",
        host.0 as usize
    );
    if sent {
        Ok(())
    } else {
        Err("tray send failed".to_string())
    }
}

fn wait_qq_interactive(_window: HWND, timeout: Duration) -> Option<WinInfo> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(w) = find_qq_main_window_quiet() {
            if qq_is_interactive(&w) {
                return Some(w);
            }
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn qq_content(window: HWND) -> Option<crate::uia_click::ContentReport> {
    crate::uia_click::content_report(window).ok()
}

/// v0.6.14：仅当窗口**完全离屏**才移回（部分离屏但可见时不动，避免打断用户布局）；
/// 目标 = 窗口所在显示器工作区居中、保持大小并 clamp 到工作区；移动后 200ms 复查 UIA，
/// 变空白 → 失败（返回 ok=false，不继续点击）。返回 (ok, rect_before, rect_after)。
fn move_qq_fully_offscreen_verified(
    w: &WinInfo,
) -> (bool, (i32, i32, i32, i32), (i32, i32, i32, i32)) {
    let before = w.rect;
    let (nx, ny, width, height) = move_target_rect(w.rect, work_area_for(w.hwnd));
    let _ = unsafe {
        SetWindowPos(
            w.hwnd,
            None,
            nx,
            ny,
            width,
            height,
            SWP_NOACTIVATE | SWP_NOZORDER,
        )
    };
    std::thread::sleep(Duration::from_millis(200));
    let after = unsafe {
        let mut r = RECT::default();
        let _ = GetWindowRect(w.hwnd, &mut r);
        (r.left, r.top, r.right - r.left, r.bottom - r.top)
    };
    let ok = match qq_content(w.hwnd) {
        Some(r) if !r.looks_blank() => true,
        _ => false,
    };
    (ok, before, after)
}

/// v0.6.11：QQ 主窗恢复方式决策（纯函数）——
/// 最小化 → 只发 SC_RESTORE（renderer 还活着，安全）；不可见/隐藏/离屏 → 只走托盘唤回；
/// 已可见可交互 → 直接前置。**任何情况都不 ShowWindow(SW_SHOW) 挖隐藏 webview。**
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QqWake {
    Foreground,
    RestoreMinimized,
    TrayOnly,
}

pub(crate) fn qq_wake_decision(iconic: bool, interactive: bool) -> QqWake {
    if iconic {
        QqWake::RestoreMinimized
    } else if interactive {
        QqWake::Foreground
    } else {
        QqWake::TrayOnly
    }
}
fn qq_failed(strategy: &'static str, reason: String, t0: Instant) -> JumpResult {
    crate::logline!("notify jump qq failed strategy={strategy} reason='{reason}'");
    JumpResult {
        ok: false,
        strategy,
        evidence: "qq-window".to_string(),
        reason,
        partial: false,
        elapsed_ms: t0.elapsed().as_millis() as u64,
    }
}

fn run_qq_strategies(req: &JumpRequest, t0: Instant) -> JumpResult {
    let deadline = Instant::now() + Duration::from_millis(K_QQ_TOTAL_MS);
    let t_flow = Instant::now();
    crate::logline!(
        "notify jump qq flow start aumid='{}' app='{}' title='{}'",
        req.aumid,
        req.app,
        truncate(&req.title, 60)
    );
    let mut wake = "visible";
    let t_pick = Instant::now();
    let mut main = find_qq_main_window();
    let mut pick_ms = t_pick.elapsed().as_millis() as u64;
    if main.is_none() {
        let target = if req.aumid.is_empty() {
            "shell:AppsFolder\\QQ".to_string()
        } else {
            format!("shell:AppsFolder\\{}", req.aumid)
        };
        let hinst = shell_open_hinst(&target);
        crate::logline!("notify jump qq launch hinst=0x{hinst:X} (app not running)");
        let wait = Instant::now() + Duration::from_millis(2_000);
        while Instant::now() < wait && main.is_none() {
            std::thread::sleep(Duration::from_millis(100));
            main = find_qq_main_window();
        }
        wake = "launch";
    }
    let Some(mut win) = main else {
        return qq_failed("qq-window", "qq main window not found".to_string(), t0);
    };
    // ---- 分层恢复：最小化 → SC_RESTORE（安全）；隐藏/离屏 → **只**托盘唤回（不 ShowWindow）
    let decision = qq_wake_decision(win.iconic, qq_is_interactive(&win));
    crate::logline!("notify jump qq wake decision={decision:?}");
    if decision == QqWake::RestoreMinimized {
        let sent = restore_minimized_qq(&win);
        crate::logline!(
            "notify jump qq restore-minimized sent={sent} hwnd=0x{:X}",
            win.hwnd.0 as usize
        );
        if !sent {
            return qq_failed("qq-wake", "restore-minimized send failed".to_string(), t0);
        }
        match wait_qq_interactive(win.hwnd, Duration::from_millis(2_000)) {
            Some(w) => {
                win = w;
                wake = "minimized-restore";
            }
            None => {
                return qq_failed("qq-wake", "minimized-restore timeout".to_string(), t0);
            }
        }
    } else if decision == QqWake::TrayOnly {
        if let Err(e) = try_qq_tray_wake(win.pid) {
            // 托盘不可用：不强显（避免空白 webview），直接失败让用户手动点托盘。
            return qq_failed("qq-wake", format!("tray-unavailable: {e}"), t0);
        }
        match wait_qq_interactive(win.hwnd, Duration::from_millis(2_000)) {
            Some(w) => {
                win = w;
                wake = "tray";
            }
            None => {
                return qq_failed("qq-wake", "tray-wake timeout".to_string(), t0);
            }
        }
    }

    // v0.6.14：唤醒后重新选窗（QQ 可能恢复了另一个窗口，且避免继续操作离屏预加载窗）
    if let Some(w) = find_qq_main_window() {
        win = w;
        pick_ms = t_pick.elapsed().as_millis() as u64;
    }

    // ---- 空白检测：可见但 webview 空白 → 托盘再唤一次；仍空白 → 失败（不点 UIA）
    let mut report = qq_content(win.hwnd);
    if report.as_ref().map(|r| r.looks_blank()).unwrap_or(true) {
        crate::logline!("notify jump qq blank-after-wake retry tray");
        if try_qq_tray_wake(win.pid).is_ok() {
            std::thread::sleep(Duration::from_millis(1_500));
            if let Some(w) = find_qq_main_window() {
                if qq_is_interactive(&w) {
                    win = w;
                }
            }
            report = qq_content(win.hwnd);
        }
        if report.as_ref().map(|r| r.looks_blank()).unwrap_or(true) {
            crate::logline!("notify jump qq blank-after-wake (no list/nav/search in UIA)");
            return qq_failed("qq-blank", "blank-after-wake".to_string(), t0);
        }
    }

    // ---- 内容正常但窗口**完全离屏**才移回（部分离屏但可见不动；200ms 后复查防空白）
    let mut move_ms = 0u64;
    if qq_fully_offscreen(&win) {
        let t_move = Instant::now();
        let (ok, before, after) = move_qq_fully_offscreen_verified(&win);
        move_ms = t_move.elapsed().as_millis() as u64;
        crate::logline!(
            "notify jump qq move-onscreen ok={} hwnd=0x{:X} rect_before=({},{},{},{}) rect_after=({},{},{},{}) move_ms={move_ms}",
            ok as i32,
            win.hwnd.0 as usize,
            before.0,
            before.1,
            before.2,
            before.3,
            after.0,
            after.1,
            after.2,
            after.3
        );
        if !ok {
            return qq_failed("qq-blank", "blank-after-move".to_string(), t0);
        }
        if let Some(w) = find_qq_main_window() {
            win = w;
        }
        if qq_content(win.hwnd)
            .map(|r| r.looks_blank())
            .unwrap_or(true)
        {
            return qq_failed("qq-blank", "blank-after-move".to_string(), t0);
        }
    }

    // ---- 前置（QQ 专用：不 ShowWindow，避免把隐藏 webview 挖成空白）
    let (fg_ok, fg_before, fg_after) = bring_to_foreground_no_show(win.hwnd);
    crate::logline!(
        "notify jump qq window-foreground ok={} wake={wake} hwnd=0x{:X} pid={} foreground_before='{}' foreground_after='{}'",
        fg_ok as i32,
        win.hwnd.0 as usize,
        win.pid,
        truncate(&fg_before, 60),
        truncate(&fg_after, 60)
    );
    let wake_ms = t_flow.elapsed().as_millis() as u64;
    if !fg_ok {
        return qq_failed("qq-window", "qq window foreground refused".to_string(), t0);
    }
    // 前置后再确认内容没丢（避免点到空白窗口）
    if qq_content(win.hwnd)
        .map(|r| r.looks_blank())
        .unwrap_or(true)
    {
        crate::logline!("notify jump qq blank-after-foreground");
        return qq_failed("qq-blank", "blank-after-foreground".to_string(), t0);
    }
    if Instant::now() >= deadline {
        crate::logline!("notify jump qq uia skip reason='deadline exceeded before uia'");
        return ok_partial("window-only", "qq-window", t0);
    }
    match crate::uia_click::open_qq_conversation(win.hwnd, &req.title, deadline) {
        Ok(ev) => {
            crate::logline!(
                "notify jump qq uia ok=1 row='{}' match={} click=({},{}) clickable={} candidates={} verified_by={} used_search={} window_title='{}'",
                truncate(&ev.row_name, 60),
                ev.match_kind,
                ev.click.point.x,
                ev.click.point.y,
                ev.click.used_clickable as i32,
                ev.click.candidates,
                ev.verified_by,
                ev.used_search as i32,
                truncate(&ev.window_title, 60)
            );
            crate::logline!(
                "notify jump qq stages pick={pick_ms} wake={wake_ms} move={move_ms} page={} row={} click={} verify={} total={} verify_mode={}",
                ev.page_ms,
                ev.row_ms,
                ev.click_ms,
                ev.verify_ms,
                t_flow.elapsed().as_millis(),
                ev.click.verify
            );
            // v0.6.12：dismiss 异步执行，不阻塞跳转/收起计时
            let dismiss_id = req.notify_id;
            std::thread::spawn(move || match crate::notifications::dismiss_notification(dismiss_id) {
                Ok(()) => crate::logline!("notify jump qq dismiss ok=1 id={dismiss_id}"),
                Err(e) => crate::logline!(
                    "notify jump qq dismiss ok=0 id={dismiss_id} reason='{e}'"
                ),
            });
            ok("qq-uia-conversation", ev.match_kind, t0)
        }
        Err(e) => {
            crate::logline!(
                "notify jump qq conversation fallback=window-only reason='{}'",
                e
            );
            ok_partial("window-only", "qq-window", t0)
        }
    }
}
/// v0.6.18：通道「通用降级消息」点击 → 只把应用窗口唤出（不打开具体会话）。
/// QQ：最小化 SC_RESTORE；托盘隐藏走 tray wake（不 ShowWindow 挖隐藏 webview）。
/// 微信：找 Qt 主窗 → SW_RESTORE → 前台。
#[allow(dead_code)] // v0.7.1：main.rs 点击接线（v0.7.0 发布后合并）
pub fn wake_app_window(app: &str) -> Result<(), String> {
    let t0 = Instant::now();
    let is_qq = app.eq_ignore_ascii_case("QQ");
    if is_qq {
        let Some(win) = find_qq_main_window() else {
            crate::logline!("channel generic wake app=QQ ok=0 reason=no-window");
            return Err("QQ main window not found".to_string());
        };
        if win.iconic {
            unsafe {
                let _ = ShowWindow(win.hwnd, SW_RESTORE);
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        let mut cur = find_qq_main_window().unwrap_or(win);
        if !cur.visible {
            crate::logline!("channel generic wake app=QQ action=tray-wake pid={}", cur.pid);
            try_qq_tray_wake(cur.pid)?;
            let deadline = Instant::now() + Duration::from_millis(1500);
            while Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(100));
                if let Some(w) = find_qq_main_window() {
                    let vis = w.visible;
                    cur = w;
                    if vis {
                        break;
                    }
                }
            }
        }
        let (fg_ok, fg_before, fg_after) = bring_to_foreground_no_show(cur.hwnd);
        let visible_after = find_qq_main_window().map(|w| w.visible).unwrap_or(false);
        crate::logline!(
            "channel generic wake app=QQ ok={} fg_ok={} hwnd=0x{:X} visible_after={} fg_before='{}' fg_after='{}' elapsed_ms={}",
            (visible_after || fg_ok) as i32,
            fg_ok as i32,
            cur.hwnd.0 as usize,
            visible_after as i32,
            truncate(&fg_before, 40),
            truncate(&fg_after, 40),
            t0.elapsed().as_millis() as u64
        );
        if visible_after || fg_ok {
            Ok(())
        } else {
            Err("QQ window not shown".to_string())
        }
    } else {
        // 微信：Qt 主窗（class Qt51514QWindowIcon / WeChatMainWndForPC，标题含“微信”）
        struct Ctx {
            out: Option<HWND>,
        }
        unsafe extern "system" fn cb(hwnd: HWND, l: LPARAM) -> windows::core::BOOL {
            let ctx = &mut *(l.0 as *mut Ctx);
            unsafe {
                let mut class = [0u16; 128];
                let n = GetClassNameW(hwnd, &mut class);
                let class = String::from_utf16_lossy(&class[..n.max(0) as usize]);
                if class == "Qt51514QWindowIcon" || class == "WeChatMainWndForPC" {
                    let mut title = [0u16; 128];
                    let tn = GetWindowTextW(hwnd, &mut title);
                    let title = String::from_utf16_lossy(&title[..tn.max(0) as usize]);
                    if title.contains("微信") {
                        let mut r = windows::Win32::Foundation::RECT::default();
                        let _ = GetWindowRect(hwnd, &mut r);
                        let area = (r.right - r.left).max(0) as i64
                            * (r.bottom - r.top).max(0) as i64;
                        if area >= 100_000 && (ctx.out.is_none() || area > 100_000) {
                            ctx.out = Some(hwnd);
                        }
                    }
                }
            }
            true.into()
        }
        let mut ctx = Ctx { out: None };
        unsafe {
            let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut _ as isize));
        }
        let Some(hwnd) = ctx.out else {
            crate::logline!("channel generic wake app=微信 ok=0 reason=no-window");
            return Err("WeChat main window not found".to_string());
        };
        let was_visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
        if unsafe { IsIconic(hwnd) }.as_bool() {
            unsafe {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
        } else if !was_visible {
            unsafe {
                let _ = ShowWindow(hwnd, SW_RESTORE);
            }
        }
        std::thread::sleep(Duration::from_millis(150));
        let mut fg_ok = bring_to_foreground(hwnd).0;
        if !fg_ok {
            unsafe {
                SwitchToThisWindow(hwnd, true);
            }
            std::thread::sleep(Duration::from_millis(120));
            fg_ok = bring_to_foreground(hwnd).0;
        }
        let visible_after = unsafe { IsWindowVisible(hwnd) }.as_bool();
        let fg_after = foreground_title();
        crate::logline!(
            "channel generic wake app=微信 ok={} fg_ok={} hwnd=0x{:X} was_visible={} visible_after={} fg_after='{}' elapsed_ms={}",
            (visible_after || fg_ok) as i32,
            fg_ok as i32,
            hwnd.0 as usize,
            was_visible as i32,
            visible_after as i32,
            truncate(&fg_after, 40),
            t0.elapsed().as_millis() as u64
        );
        if visible_after || fg_ok {
            Ok(())
        } else {
            Err("WeChat window not shown".to_string())
        }
    }
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut out: String = s.chars().take(n).collect();
    out.push('…');
    out
}

// ---- 策略 1 实现

/// 读该 AUMID 的 toast 历史，按 title/body 匹配，返回 `(launch, activationType)`。
fn toast_launch_for(req: &JumpRequest) -> Result<Option<(String, Option<String>)>, String> {
    use windows::UI::Notifications::ToastNotificationManager;
    let history =
        ToastNotificationManager::History().map_err(|e| format!("History hr={:?}", e.code()))?;
    let list = history
        .GetHistoryWithId(&HSTRING::from(&req.aumid))
        .map_err(|e| format!("GetHistoryWithId hr={:?}", e.code()))?;
    let count = list.Size().map_err(|e| format!("Size hr={:?}", e.code()))?;
    if count == 0 {
        return Err("empty-history".to_string());
    }
    let mut best: Option<(i32, String, Option<String>)> = None;
    for i in 0..count {
        let Ok(t) = list.GetAt(i) else { continue };
        let Ok(doc) = t.Content() else { continue };
        let Ok(xml) = doc.GetXml() else { continue };
        let xml = xml.to_string_lossy();
        let texts = xml_texts(&xml);
        let score = toast_match_score(&texts, &req.title, &req.body);
        if score <= 0 {
            continue;
        }
        let act = parse_toast_activation(&xml);
        if best.as_ref().map_or(true, |b| score > b.0) {
            best = Some((score, act.launch.unwrap_or_default(), act.activation_type));
        }
    }
    Ok(best.map(|(_, launch, act)| (launch, act)))
}

/// ActivateApplication（最长等 [`K_ACTIVATE_TIMEOUT_MS`]；超时后放弃并继续窗口匹配）。
fn activate_application_timed(aumid: &str, launch_args: &str) -> Result<u32, String> {
    let (tx, rx) = mpsc::channel();
    let aumid = aumid.to_string();
    let args = launch_args.to_string();
    thread::Builder::new()
        .name("mland-notify-activate".to_string())
        .spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            let r = activate_application(&aumid, &args);
            let _ = tx.send(r);
        })
        .map_err(|e| format!("spawn activate worker: {e}"))?;
    match rx.recv_timeout(Duration::from_millis(K_ACTIVATE_TIMEOUT_MS)) {
        Ok(r) => r,
        Err(mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "ActivateApplication timeout(>{}ms)",
            K_ACTIVATE_TIMEOUT_MS
        )),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err("activate worker died".to_string()),
    }
}

fn activate_application(aumid: &str, launch_args: &str) -> Result<u32, String> {
    unsafe {
        let aam: IApplicationActivationManager =
            CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)
                .map_err(|e| format!("CoCreateInstance hr={:?}", e.code()))?;
        aam.ActivateApplication(
            &HSTRING::from(aumid),
            &HSTRING::from(launch_args),
            AO_NONE,
        )
        .map_err(|e| format!("ActivateApplication hr={:?}", e.code()))
    }
}

fn shell_open_hinst(target: &str) -> isize {
    let h = unsafe {
        ShellExecuteW(
            None,
            &HSTRING::from("open"),
            &HSTRING::from(target),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    h.0 as isize
}

fn shell_open(target: &str) -> bool {
    shell_open_hinst(target) > 32
}

// ---- 前置实现

/// 把窗口带到前台；返回 `(是否最终在前台, 调用前前台标题, 调用后前台标题)`。
///
/// 隐藏窗口用 `SW_SHOW`，最小化用 `SW_RESTORE`；`AttachThreadInput` 到当前前台线程以绕过
/// Win10/11 前台锁（实测单独 SetForegroundWindow 对隐藏 QQ 主窗会失败）。
fn bring_to_foreground(hwnd: HWND) -> (bool, String, String) {
    let before = foreground_title();
    unsafe {
        let fg = GetForegroundWindow();
        let fg_thread = if fg.0.is_null() {
            0
        } else {
            GetWindowThreadProcessId(fg, None)
        };
        let cur_thread = GetCurrentThreadId();
        let attached = fg_thread != 0 && fg_thread != cur_thread;
        if attached {
            let _ = AttachThreadInput(cur_thread, fg_thread, true);
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = ShowWindow(hwnd, SW_RESTORE);
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if attached {
            let _ = AttachThreadInput(cur_thread, fg_thread, false);
        }
        if GetForegroundWindow() != hwnd {
            SwitchToThisWindow(hwnd, true);
        }
    }
    let after = foreground_title();
    (unsafe { GetForegroundWindow() } == hwnd, before, after)
}

/// v0.6.11：QQ 专用前置——**不** ShowWindow（避免把隐藏 webview 挖成空白）。
/// 只对已确认"可见且内容正常"的窗口做 AttachThreadInput + BringWindowToTop + SetForegroundWindow；
/// 失败就失败（保持岛展开），绝不强显。
fn bring_to_foreground_no_show(hwnd: HWND) -> (bool, String, String) {
    let before = foreground_title();
    unsafe {
        if GetForegroundWindow() == hwnd {
            return (true, before.clone(), before);
        }
        let fg = GetForegroundWindow();
        let fg_thread = if fg.0.is_null() {
            0
        } else {
            GetWindowThreadProcessId(fg, None)
        };
        let cur_thread = GetCurrentThreadId();
        let attached = fg_thread != 0 && fg_thread != cur_thread;
        if attached {
            let _ = AttachThreadInput(cur_thread, fg_thread, true);
        }
        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        if attached {
            let _ = AttachThreadInput(cur_thread, fg_thread, false);
        }
        if GetForegroundWindow() != hwnd {
            // 前台锁被其它应用占着时再试一次（只激活已有可见窗口，不 ShowWindow）。
            SwitchToThisWindow(hwnd, true);
        }
    }
    let after = foreground_title();
    (unsafe { GetForegroundWindow() } == hwnd, before, after)
}

/// 当前前台窗口标题（空 = 无前台/桌面）。日志用。
fn foreground_title() -> String {
    unsafe {
        let h = GetForegroundWindow();
        if h.0.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 512];
        let n = GetWindowTextW(h, &mut buf);
        if n <= 0 {
            String::new()
        } else {
            String::from_utf16_lossy(&buf[..n as usize])
        }
    }
}

// ------------------------------------------------------------------ toast XML 解析（策略 1 用）

/// toast XML 的激活信息（`<toast launch="..." activationType="...">`）。
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ToastActivation {
    pub launch: Option<String>,
    pub activation_type: Option<String>,
}

/// 解析 toast XML 里 `<toast>` 标签的 `launch` / `activationType` 属性（XML 实体反转义）。
pub fn parse_toast_activation(xml: &str) -> ToastActivation {
    let Some(start) = find_ci(xml, "<toast") else {
        return ToastActivation::default();
    };
    let rest = &xml[start + "<toast".len()..];
    let end = rest.find('>').unwrap_or(rest.len());
    let tag = &rest[..end];
    ToastActivation {
        launch: xml_attr(tag, "launch"),
        activation_type: xml_attr(tag, "activationType"),
    }
}

/// 提取 toast XML 的全部 `<text>` 内容（反转义；空串丢弃）。
pub fn xml_texts(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = find_ci(rest, "<text") {
        let after = &rest[start..];
        let Some(gt) = after.find('>') else { break };
        let content_start = gt + 1;
        let Some(close) = find_ci(&after[content_start..], "</text>") else {
            break;
        };
        let raw = &after[content_start..content_start + close];
        let text = xml_unescape(raw).trim().to_string();
        if !text.is_empty() {
            out.push(text);
        }
        rest = &after[content_start + close + "</text>".len()..];
    }
    out
}

/// toast 与目标通知的匹配分：标题精确 3 / 标题包含 2 / 正文包含 1 / 不匹配 0。
pub fn toast_match_score(texts: &[String], title: &str, body: &str) -> i32 {
    let title = title.trim();
    let body = body.trim();
    if title.is_empty() && body.is_empty() {
        return 0;
    }
    let mut best = 0;
    for t in texts {
        let t = t.trim();
        if !title.is_empty() {
            if t == title {
                best = best.max(3);
            } else if t.contains(title) {
                best = best.max(2);
            }
        }
        if !body.is_empty() && t.contains(body) {
            best = best.max(1);
        }
    }
    best
}

/// launch 是否像 URI / 深链（`weixin://`、`ms-settings:`、`https://` 是；`C:\path`、`chatid=1` 不是）。
pub fn looks_like_protocol_uri(s: &str) -> bool {
    let s = s.trim();
    let Some(colon) = s.find(':') else { return false };
    let scheme = &s[..colon];
    scheme.len() >= 2
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

fn find_ci(haystack: &str, needle: &str) -> Option<usize> {
    let h = haystack.to_ascii_lowercase();
    let n = needle.to_ascii_lowercase();
    h.find(&n)
}

fn xml_attr(region: &str, key: &str) -> Option<String> {
    let mut rest = region;
    loop {
        let idx = rest.find(key)?;
        let before = &rest[..idx];
        let boundary = before
            .chars()
            .next_back()
            .map_or(true, |c| c.is_whitespace() || c == '<');
        let after = &rest[idx + key.len()..];
        if boundary {
            let t = after.trim_start();
            if let Some(r) = t.strip_prefix('=') {
                let r = r.trim_start();
                let quote = r.chars().next()?;
                if quote == '"' || quote == '\'' {
                    let r = &r[1..];
                    if let Some(end) = r.find(quote) {
                        return Some(xml_unescape(&r[..end]));
                    }
                }
            }
        }
        rest = after;
    }
}

fn xml_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(idx) = rest.find('&') {
        out.push_str(&rest[..idx]);
        let after = &rest[idx..];
        if let Some(end) = after.find(';') {
            let entity = &after[1..end];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ => {
                    let num = entity
                        .strip_prefix("#x")
                        .or_else(|| entity.strip_prefix("#X"))
                        .and_then(|h| u32::from_str_radix(h, 16).ok())
                        .or_else(|| entity.strip_prefix('#').and_then(|d| d.parse::<u32>().ok()));
                    num.and_then(char::from_u32)
                }
            };
            if let Some(c) = decoded {
                out.push(c);
                rest = &after[end + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

// ------------------------------------------------------------------ 单测

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;
    use windows::Win32::Foundation::HWND;

    fn win(
        hwnd: isize,
        pid: u32,
        exe: &str,
        title: &str,
        aumid: &str,
        visible: bool,
        iconic: bool,
        w: i32,
        h: i32,
        tool: bool,
        owner: isize,
    ) -> WinInfo {
        WinInfo {
            hwnd: HWND(hwnd as *mut core::ffi::c_void),
            pid,
            exe_file: exe.to_string(),
            class: "Chrome_WidgetWin_1".to_string(),
            title: title.to_string(),
            visible,
            iconic,
            rect: (0, 0, w, h),
            owner: HWND(owner as *mut core::ffi::c_void),
            tool,
            aumid: aumid.to_string(),
        }
    }

    fn dsh_req() -> JumpRequest {
        JumpRequest {
            aumid: "DeepSeekHarness.Notify".into(),
            app: "DeepSeek Harness".into(),
            title: "任务完成".into(),
            body: "当前任务已完成".into(),
            notify_id: 1,
        }
    }

    fn qq_req() -> JumpRequest {
        JumpRequest {
            aumid: "QQ".into(),
            app: "QQ".into(),
            title: "占戈土也兵邦🍟群".into(),
            body: "在吗".into(),
            notify_id: 2,
        }
    }

    const DSH_WINDOW_TITLE: &str = "Liquid glass WebUI real-time rendering demo — DeepSeek Harness";

    // ---- 归一化 / 后缀

    #[test]
    fn aumid_suffix_and_identity() {
        assert_eq!(aumid_identity("DeepSeekHarness.Notify"), "deepseekharness");
        assert_eq!(aumid_identity("DeepSeekHarness.App"), "deepseekharness");
        assert_eq!(aumid_identity("deepseekharness.notify"), "deepseekharness");
        assert_eq!(aumid_identity("QQ"), "qq");
        assert_eq!(
            aumid_identity("microsoft.windowscommunicationsapps_8wekyb3d8bbwe!App"),
            "microsoftwindowscommunicationsapps8wekyb3d8bbweapp"
        );
        assert_eq!(aumid_app_token("Microsoft.Windows.Calculator_8wekyb3d8bbwe!App"), "app");
        assert_eq!(aumid_app_token("DeepSeekHarness.Notify"), "deepseekharness");
        assert_eq!(strip_known_suffix("X.Notify"), "X");
        assert_eq!(strip_known_suffix("X.Notify.Notify"), "X");
    }

    #[test]
    fn exe_stem_normalization() {
        assert_eq!(exe_stem_norm(r"D:\DSH\DeepSeek Harness.exe"), "deepseekharness");
        assert_eq!(exe_stem_norm(r"D:\Tencent\QQ\QQ.exe"), "qq");
        assert_eq!(exe_stem_norm(r"C:\Windows\System32\ApplicationFrameHost.exe"), "applicationframehost");
        assert_eq!(exe_stem_norm(""), "");
    }

    // ---- 窗口打分真值表（用本机真实窗口数据）

    #[test]
    fn score_dsh_window_by_exe_stem() {
        let w = win(1, 33932, r"D:\DSH\DeepSeek Harness.exe", DSH_WINDOW_TITLE, "", true, false, 2575, 1455, false, 0);
        assert_eq!(score_window(&w, &dsh_req()), 90, "exe stem == aumid 去 .Notify");
        assert_eq!(window_evidence(&w, &dsh_req()), "exe-stem");
    }

    #[test]
    fn score_qq_hidden_main_windows_by_exe_stem_and_tie_break() {
        let big = win(0xEF09B0, 12376, r"D:\Tencent\QQ\QQ.exe", "QQ", "", false, false, 800, 600, false, 0);
        let small = win(0x5E0C28, 12376, r"D:\Tencent\QQ\QQ.exe", "QQ", "", false, false, 544, 591, false, 0);
        let tray = win(0xF00A40, 12376, r"D:\Tencent\QQ\QQ.exe", "QQ", "", false, false, 47, 37, false, 0);
        let offscreen = win(0x5D0A54, 12376, r"D:\Tencent\QQ\QQ.exe", "QQ", "", false, false, 320, 1440, false, 0);
        assert_eq!(score_window(&big, &qq_req()), 90);
        assert_eq!(window_evidence(&big, &qq_req()), "exe-stem");
        let wins = vec![small.clone(), tray.clone(), offscreen, big.clone()];
        let picked = pick_best_window(&wins, &qq_req(), 999).expect("必须命中");
        assert_eq!(picked.0.hwnd, big.hwnd, "同分按面积选 800×600");
        // tray 47×37 被过滤；off 屏窗被过滤。
        assert!(pick_best_window(&[small, tray], &qq_req(), 999).is_some());
    }

    #[test]
    fn score_uwp_window_by_window_aumid() {
        // UWP：ApplicationFrameHost 窗口，但窗口 AUMID = 包 AUMID。
        let w = win(
            0xB1087C,
            7992,
            r"C:\Windows\System32\ApplicationFrameHost.exe",
            "计算器",
            "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
            true,
            false,
            2575,
            1455,
            false,
            0,
        );
        let req = JumpRequest {
            aumid: "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App".into(),
            app: "计算器".into(),
            title: "x".into(),
            body: String::new(),
            notify_id: 3,
        };
        assert_eq!(score_window(&w, &req), 100);
        assert_eq!(window_evidence(&w, &req), "window-aumid");
    }

    #[test]
    fn score_steam_and_title_paths() {
        let steam = win(0xA40C4C, 19888, r"D:\steam1\bin\cef\cef.win64\steamwebhelper.exe", "Steam", "Valve.Steam.Client", true, false, 800, 600, false, 0);
        let req = JumpRequest {
            aumid: "Valve.Steam.Client".into(),
            app: "Steam".into(),
            title: "t".into(),
            body: String::new(),
            notify_id: 4,
        };
        assert_eq!(score_window(&steam, &req), 100);
        // 只有标题匹配（显示名包含在标题里）。
        let edge = win(1, 42, "msedge.exe", "DeepSeek Harness — Edge", "", true, false, 1200, 800, false, 0);
        let req2 = dsh_req();
        assert_eq!(score_window(&edge, &req2), 60);
        assert_eq!(window_evidence(&edge, &req2), "title");
    }

    // ---- 过滤

    #[test]
    fn filters_reject_bad_windows() {
        let self_pid = 100;
        let good = win(1, 200, "QQ.exe", "QQ", "", false, false, 800, 600, false, 0);
        assert!(window_is_candidate(&good, self_pid));
        let mut tool = good.clone();
        tool.tool = true;
        assert!(!window_is_candidate(&tool, self_pid));
        let mut owner = good.clone();
        owner.owner = HWND(1 as *mut core::ffi::c_void);
        assert!(!window_is_candidate(&owner, self_pid));
        let mut tiny = good.clone();
        tiny.rect = (0, 0, 47, 37);
        assert!(!window_is_candidate(&tiny, self_pid));
        let mut selfw = good.clone();
        selfw.pid = self_pid;
        assert!(!window_is_candidate(&selfw, self_pid));
        let mut ime = good.clone();
        ime.class = "MSCTFIME UI".into();
        assert!(!window_is_candidate(&ime, self_pid));
        let empty = win(1, 200, "QQ.exe", "", "", false, false, 800, 600, false, 0);
        assert!(!window_is_candidate(&empty, self_pid), "空标题无 AUMID 的辅助窗不参与");
        // v0.6.10：最小化主窗（GetWindowRect 常为 -32000,-32000）必须仍是候选，否则跳不了。
        let mut minimized = good.clone();
        minimized.visible = false;
        minimized.iconic = true;
        minimized.rect = (-32000, -32000, 160, 28);
        assert!(window_is_candidate(&minimized, self_pid), "最小化主窗必须可匹配");
        assert_eq!(score_window(&minimized, &qq_req()), 90);
    }

    // ---- apps-folder 假成功检测

    #[test]
    fn verify_launch_detects_fake_success() {
        let req = dsh_req();
        let before = vec![win(0xDD07AE, 33932, r"D:\DSH\DeepSeek Harness.exe", DSH_WINDOW_TITLE, "", true, false, 2575, 1455, false, 0)];
        // 前后窗口完全一样、前台没变 → 假成功
        let after = before.clone();
        let fg_before = HWND(0xDD07AE as *mut core::ffi::c_void);
        assert_eq!(verify_launch(&before, &after, fg_before, fg_before, &req, 999), None);
        // 新出现匹配窗口 → 成功
        let mut after2 = before.clone();
        let mut neww = before[0].clone();
        neww.hwnd = HWND(0x1234 as *mut core::ffi::c_void);
        after2.push(neww);
        assert_eq!(
            verify_launch(&before, &after2, HWND(0 as *mut core::ffi::c_void), HWND(0x1234 as *mut core::ffi::c_void), &req, 999),
            Some("new-window")
        );
        // 前台变成匹配窗口 → 成功
        assert_eq!(
            verify_launch(&before, &before, HWND(0 as *mut core::ffi::c_void), HWND(0xDD07AE as *mut core::ffi::c_void), &req, 999),
            Some("foreground")
        );
        // 新进程的匹配窗口（窗口本身已在 before，但 pid 新）→ 成功（new-process）
        let mut before3 = before.clone();
        before3[0].pid = 11111;
        let after3 = before.clone();
        assert_eq!(
            verify_launch(&before3, &after3, HWND(0 as *mut core::ffi::c_void), HWND(0 as *mut core::ffi::c_void), &req, 999),
            Some("new-process")
        );
        // 通用兜底：标题/AUMID 对不上（如画图 mspaint），但出现了新进程的新可见窗口 → 也算真启动。
        let mut after4 = before.clone();
        let mut generic = before[0].clone();
        generic.hwnd = HWND(0x5555 as *mut core::ffi::c_void);
        generic.pid = 33333;
        generic.exe_file = "mspaint.exe".into();
        generic.title = "无标题 - 画图".into();
        after4.push(generic);
        assert_eq!(
            verify_launch(&before, &after4, HWND(0 as *mut core::ffi::c_void), HWND(0 as *mut core::ffi::c_void), &req, 999),
            Some("new-window-generic")
        );
    }

    // ---- 策略顺序：空 launch 不激活

    #[test]
    fn empty_launch_is_not_used_for_activation() {
        // 通过纯逻辑验证：只有非空 launch 才允许 ActivateApplication（v0.6.9 bug 回归）。
        let empty = "";
        let nonempty = "chatid=1";
        assert!(!should_try_activate(empty));
        assert!(should_try_activate(nonempty));
        assert!(!should_try_activate("   "));
    }

    // ---- 既有 toast 解析单测（保留）

    const XML_FOREGROUND: &str = r#"<toast launch="chatid=abc&amp;contact=123" activationType="foreground"><visual><binding template="ToastGeneric"><text>张三</text><text>在吗？</text></binding></visual></toast>"#;
    const XML_NO_LAUNCH: &str = r#"<toast><visual><binding template="ToastGeneric"><text>任务完成</text><text>当前任务已完成</text></binding></visual></toast>"#;

    #[test]
    fn parse_launch_and_activation_type() {
        let a = parse_toast_activation(XML_FOREGROUND);
        assert_eq!(a.launch.as_deref(), Some("chatid=abc&contact=123"));
        assert_eq!(a.activation_type.as_deref(), Some("foreground"));
        let a = parse_toast_activation(XML_NO_LAUNCH);
        assert_eq!(a.launch, None);
        assert_eq!(a.activation_type, None);
        let a = parse_toast_activation("<toast activationType='protocol' launch='ms-settings:'>");
        assert_eq!(a.launch.as_deref(), Some("ms-settings:"));
        assert_eq!(a.activation_type.as_deref(), Some("protocol"));
        assert_eq!(parse_toast_activation("<foo launch=\"x\"/>"), ToastActivation::default());
    }

    #[test]
    fn xml_texts_and_match_score() {
        assert_eq!(xml_texts(XML_FOREGROUND), vec!["张三", "在吗？"]);
        let texts = xml_texts(XML_FOREGROUND);
        assert_eq!(toast_match_score(&texts, "张三", "在吗？"), 3);
        assert_eq!(toast_match_score(&texts, "张", ""), 2);
        assert_eq!(toast_match_score(&texts, "", "在吗"), 1);
        assert_eq!(toast_match_score(&texts, "王五", "不存在"), 0);
    }

    #[test]
    fn protocol_uri_detection() {
        assert!(looks_like_protocol_uri("weixin://dl/chat"));
        assert!(looks_like_protocol_uri("ms-settings:notifications"));
        assert!(looks_like_protocol_uri("https://example.com"));
        assert!(!looks_like_protocol_uri(r"C:\Windows\notepad.exe"));
        assert!(!looks_like_protocol_uri("chatid=1"));
        assert!(!looks_like_protocol_uri(""));
        assert!(!looks_like_protocol_uri("a:"));
    }

    // ---- 控制器

    #[test]
    fn qq_main_title_and_narrow_interactive() {
        assert!(is_qq_main_title("QQ"));
        assert!(is_qq_main_title(" QQ "));
        assert!(!is_qq_main_title("耳机音响hifi交流群"));
        assert!(!is_qq_main_title(""));
        // 窄版 480×1164 可见且与屏幕相交 → 接受
        assert!(qq_main_interactive(true, false, 480, 1164, true));
        // 门槛：宽/高 <300、隐藏、最小化、无交集 → 拒绝
        assert!(!qq_main_interactive(true, false, 299, 1164, true));
        assert!(!qq_main_interactive(true, false, 480, 299, true));
        assert!(!qq_main_interactive(false, false, 480, 1164, true));
        assert!(!qq_main_interactive(true, true, 480, 1164, true));
        assert!(!qq_main_interactive(true, false, 480, 1164, false));
    }

    #[test]
    fn qq_window_selection_rules() {
        // 完全离屏且不可见 → 排除；可见/有交集 → 允许。
        assert!(!qq_candidate_allowed(false, false));
        assert!(qq_candidate_allowed(true, false));
        assert!(qq_candidate_allowed(true, true));
        assert!(qq_candidate_allowed(false, true));
        // 排序：完全在屏内 > 前台 > 可见 > 面积。
        let a = qq_pick_key(true, false, false, 100);
        let b = qq_pick_key(false, true, true, 9_000);
        assert!(a > b, "完全在屏内优先于前台/可见/面积");
        let fg = qq_pick_key(true, true, false, 10);
        let vis = qq_pick_key(true, false, true, 9_000);
        assert!(fg > vis, "前台优先于可见");
        let big = qq_pick_key(false, false, true, 9_000);
        let small = qq_pick_key(false, false, true, 100);
        assert!(big > small, "同档面积大优先");
    }

    #[test]
    fn move_target_centers_and_clamps() {
        let work = (0, 0, 3840, 2160);
        let rect = (0, -1440, 344, 1440);
        let (x, y, w, h) = move_target_rect(rect, work);
        assert_eq!((w, h), (344, 1440));
        assert_eq!(x, (3840 - 344) / 2);
        assert_eq!(y, (2160 - 1440) / 2);
        // 超出工作区的尺寸被 clamp。
        let huge = (0, 0, 6000, 5000);
        let (_, _, w2, h2) = move_target_rect(huge, work);
        assert_eq!((w2, h2), (3840, 2160));
    }

    #[test]
    fn qq_wake_decision_matrix() {
        assert_eq!(qq_wake_decision(true, false), QqWake::RestoreMinimized);
        assert_eq!(qq_wake_decision(true, true), QqWake::RestoreMinimized);
        assert_eq!(qq_wake_decision(false, true), QqWake::Foreground);
        assert_eq!(qq_wake_decision(false, false), QqWake::TrayOnly);
    }

    #[test]
    fn jump_controller_busy_and_results() {
        let ctl = JumpController::new();
        let req = JumpRequest {
            aumid: "No.Such.App_0000000000000!App".to_string(),
            app: "NoSuchAppV0610".to_string(),
            title: "t".to_string(),
            body: "b".to_string(),
            notify_id: 1,
        };
        ctl.busy.store(true, Ordering::SeqCst);
        assert!(!ctl.spawn(req.clone()), "忙时应拒绝重复点击");
        ctl.busy.store(false, Ordering::SeqCst);

        assert!(ctl.spawn(req.clone()), "空闲时应接受点击");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        let mut got = None;
        while std::time::Instant::now() < deadline && got.is_none() {
            got = ctl.try_take();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let res = got.expect("失败也必须在 8s 内回传结果（不锁死）");
        assert!(!res.ok, "无效 AUMID 应失败");
        assert!(!res.strategy.is_empty());
        assert!(!ctl.busy.load(Ordering::SeqCst), "结果回传前必须清忙标记");
        assert!(ctl.spawn(req), "上次结束后忙标记必须清掉");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while std::time::Instant::now() < deadline {
            if ctl.try_take().is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}
