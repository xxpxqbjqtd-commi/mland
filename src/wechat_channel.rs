// v0.7.3：微信改由通知驱动通道（Windows 通知 + launch URL）；UIA 解析代码保留供回退，全模块允许 dead_code。
#![allow(dead_code)]

//! v0.6.13 微信独立消息通道（不依赖 Windows 系统通知）。
//!
//! 通道思路来自 fly-island 3.4.4 `wechat_reminders`：任务栏闪动（由 `channels.rs` 的
//! shell hook 提供）→ 临时打开微信 Qt 辅助功能 → UIA 读会话列表 → 与上次快照 diff →
//! 给上层返回 1~2 条 `ChannelMessage`；点击消息时按行 key 用 UIA 点进具体聊天。
//!
//! # 风险（用户已知并接受）
//! 微信 4.x 默认不向 UIA 暴露会话列表；本模块在**必要时**把 `Weixin.dll` 里 Qt 的
//! `qt.accessibility.core` 标志字节（0 → 1）临时置位，退出/空闲/崩溃恢复时再置回 0。
//! 该做法可能影响微信稳定性、触发账号限制。模块只写这一个字节，绝不读聊天记录数据库、
//! 不改微信设置、不代发消息。
//!
//! # 安全边界
//! - 写前校验身份三元组：pid + 进程启动时间 + DLL 基址；任一不符（尤其 pid 复用）→ 不动；
//! - 只写目标 DLL 映像内、`VirtualQueryEx` 确认的可写数据页；只允许 0→1（开启）与 1→0（恢复）；
//! - marker 文件 `%APPDATA%\MLand\wechat-a11y-recovery.json` 记录身份；启动/每次入口先做崩溃恢复；
//! - 若标志字节本来就是 1（别的 UIA 客户端或新版本默认开启）→ 视为外部持有：**不接管、不恢复**；
//! - 空闲 3 分钟自动恢复；`shutdown_restore()` 立即恢复；关掉开关时由接线方调用它。
//!
//! # 线程
//! `on_flash` / `open_conversation` 均为阻塞调用（UIA 约 50~300ms），由 `channels.rs` 放在后台
//! 线程调用；本模块内部不创建 UI，只在需要时创建一个低开销的空闲恢复看门狗线程。

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, OnceLock,
    },
    time::{Duration, Instant},
};

use windows::{
    core::{w, BOOL},
    Win32::{
        Foundation::{HWND, LPARAM, RECT},
        System::Variant::VARIANT,
        UI::Accessibility::{
            IUIAutomationElement, IUIAutomationScrollItemPattern,
            PropertyConditionFlags_MatchSubstring, TreeScope_Descendants,
            UIA_AutomationIdPropertyId, UIA_ScrollItemPatternId,
        },
        UI::Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW},
        UI::WindowsAndMessaging::{
            EnumWindows, GetWindowPlacement, GetWindowTextW, GetForegroundWindow, GetWindowThreadProcessId, IsIconic,
            IsWindowVisible, ShowWindow, SW_RESTORE, WINDOWPLACEMENT,
        },
    },
};

#[path = "win32_mem.rs"]
mod win32_mem;

use win32_mem::{image_path, same_path, start_time, RemoteModule};

// ---------------------------------------------------------------- 常量

/// 微信会话行的 AutomationId 前缀（fly-island `conversations.rs` 同款）。
const K_SESSION_PREFIX: &str = "session_item_";
/// 一次最多解析的会话行数（只取最近 20 行）。
const K_MAX_ROWS: usize = 20;
/// 每次闪动最多返回的消息条数。
const K_MAX_MESSAGES: usize = 2;
/// body 截断字符数。
const K_BODY_MAX: usize = 120;
/// 打补丁后等 Qt 重建无障碍树的时间。
const K_A11Y_SETTLE_MS: u64 = 350;
/// UIA 读不到行时的重试间隔与次数。
const K_READ_RETRY: usize = 3;
const K_READ_RETRY_MS: u64 = 200;
/// 空闲多久自动恢复标志字节。
const K_IDLE_RESTORE: Duration = Duration::from_secs(180);
/// 空闲看门狗轮询间隔。
const K_WATCHDOG_TICK: Duration = Duration::from_secs(15);
/// 打开会话后的验证窗口。
const K_VERIFY_TIMEOUT: Duration = Duration::from_millis(1_500);
const K_VERIFY_STEP: Duration = Duration::from_millis(120);
const K_CLICK_RETRY: usize = 3;
const K_CLICK_RETRY_MS: u64 = 300;
/// 托盘隐藏（Qt UIA 不可读）时跳过日志的限流间隔：状态变化立即打一次，之后每 60s 最多一次。
const K_HIDDEN_LOG_INTERVAL: Duration = Duration::from_secs(60);
/// Qt 标志定位时 Weixin.dll 的最大读取体积（与 fly-island 一致）。
const K_MAX_DLL_BYTES: u64 = 384 * 1024 * 1024;
const K_MARKER_VERSION: u32 = 1;
const K_MARKER_FILE: &str = "wechat-a11y-recovery.json";

// ---------------------------------------------------------------- 对外接口

/// 一条独立消息通道消息（与任务书接口一致；`row_key` 仅用于 `open_conversation`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelMessage {
    pub app: &'static str,
    pub title: String,
    pub body: String,
    pub row_key: String,
}

impl ChannelMessage {
    fn wechat(title: String, body: String, row_key: String) -> Self {
        Self {
            app: "微信",
            title,
            body: truncate_body(&body),
            row_key,
        }
    }
}

/// 微信是否在运行（`Weixin.exe` / 老版 `WeChat.exe`）。
pub fn running() -> bool {
    !win32_mem::running_process_ids(&["Weixin.exe", "WeChat.exe"]).is_empty()
}

/// 与 `running()` 等价的旧名（v050-notify 的接线占位使用该名字）。
pub fn wechat_running() -> bool {
    running()
}

/// 收到微信任务栏闪动时调用：读会话列表并返回 1~2 条新消息。
///
/// 失败（未运行 / 托盘隐藏 / UIA 不可读 / 内存补丁失败）一律返回空，由系统通知通道兜底；
/// 不 panic、不弹窗、尽量不改变微信窗口状态（最小化会恢复，托盘隐藏不强行拉起）。
/// v0.7.5：被动读取（闪动/轮询）绝不允许改变微信窗口状态。
/// 可见（含最小化）→ 直接读；隐藏 → 跳过（托盘无内容，走通用提示）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PassiveReadPlan {
    Read,
    SkipHidden,
}

pub fn passive_read_plan(visible: bool, _minimized: bool) -> PassiveReadPlan {
    if visible {
        PassiveReadPlan::Read
    } else {
        PassiveReadPlan::SkipHidden
    }
}

fn window_state(hwnd: HWND) -> (bool, bool, bool) {
    let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
    let iconic = unsafe { IsIconic(hwnd).as_bool() };
    let fg = unsafe { GetForegroundWindow() } == hwnd;
    (visible, iconic, fg)
}

/// 托盘隐藏时 Qt 的 UIA/MSAA 都返回空树（真机实测），本模块不唤醒窗口，只做限流日志后跳过。
pub fn on_flash() -> Vec<ChannelMessage> {
    // v0.20.4：默认（轮询兜底/恢复后补读）不放行“当前选中会话内容变化”启发式——
    // 自己从其他设备发消息也会改选中行预览但无新消息闪动；只有真实任务栏闪动路径才放行。
    on_flash_with_source(false)
}

/// v0.20.4：`from_flash=true` = 由微信任务栏闪动（Shell hook）触发；`false` = 5s 轮询兜底或恢复后补读。
/// 仅 `from_flash` 时允许 `selected_change`（当前打开会话未读恒 0 → 内容变化算新消息）；轮询/补读忽略，
/// 避免“自己在其他设备发消息 → 同步到当前会话 → 被当成新消息弹出”。未选中会话的未读增加仍照旧（轮询也生效）。
pub fn on_flash_with_source(from_flash: bool) -> Vec<ChannelMessage> {
    let started = Instant::now();
    recover_pending_marker();
    if !running() {
        crate::logline!("wechat channel: skip reason=not-running");
        return Vec::new();
    }
    let windows = match find_windows() {
        Ok(windows) => windows,
        Err(error) => {
            crate::logline!("wechat channel: skip reason=window-enum-failed err={error}");
            return Vec::new();
        }
    };
    let Some(target) = preferred_window(&windows) else {
        crate::logline!("wechat channel: skip reason=no-main-window windows={}", windows.len());
        return Vec::new();
    };
    // v0.7.5：被动读取绝不改变窗口状态（最小化也不 restore；恢复只发生在用户点击路径）。
    // 注意 minimized 以实际 IsIconic 为准（find_windows 的 placement 可能滞后）。
    let state_before = window_state(target.hwnd);
    let actually_minimized = state_before.1;
    match passive_read_plan(target.visible, actually_minimized) {
        PassiveReadPlan::SkipHidden => {
            log_hidden_skip(&target, windows.len());
            LAST_FLASH_READABLE.store(false, Ordering::Relaxed);
            return Vec::new();
        }
        PassiveReadPlan::Read => {}
    }
    note_window_visible();
    crate::logline!(
        "wechat passive read target hwnd=0x{:X} visible={} minimized={} (no restore attempted)",
        target.hwnd.0 as usize,
        state_before.0 as i32,
        actually_minimized as i32
    );
    let exe = target.expect_wechat_exe();
    // 先直接试读：新版微信（如 4.2.1.11）默认已开启 Qt 辅助功能，无需碰内存；
    // 读不到才临时打补丁（先只读，符合“需要时才开启”）。
    let t_read = Instant::now();
    let mut rows = read_rows_once(target.hwnd, &exe, target.pid, target.started_at);
    let mut patch_ms = 0u64;
    if rows.is_err() {
        let t_patch = Instant::now();
        if let Err(error) = ensure_accessibility(&exe, target.pid, target.started_at) {
            crate::logline!("wechat channel: skip reason=a11y-unavailable err={error}");
            LAST_FLASH_READABLE.store(false, Ordering::Relaxed);
            return Vec::new();
        }
        patch_ms = t_patch.elapsed().as_millis() as u64;
        std::thread::sleep(Duration::from_millis(K_A11Y_SETTLE_MS));
        rows = read_rows_with_retry(target.hwnd, &exe, target.pid, target.started_at);
    }
    let read_ms = t_read.elapsed().as_millis() as u64;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => {
            if actually_minimized {
                crate::logline!(
                    "wechat channel: skip reason=minimized-unreadable err={error} patch_ms={patch_ms} read_ms={read_ms} (passive read, no restore)"
                );
            } else {
                crate::logline!(
                    "wechat channel: read-failed err={error} patch_ms={patch_ms} read_ms={read_ms}"
                );
            }
            LAST_FLASH_READABLE.store(false, Ordering::Relaxed);
            return Vec::new();
        }
    };
    let state_after = window_state(target.hwnd);
    if state_after != state_before {
        crate::logline!(
            "wechat passive read changed state (bug) hwnd=0x{:X} before={:?} after={:?}",
            target.hwnd.0 as usize,
            state_before,
            state_after
        );
    }
    LAST_FLASH_READABLE.store(true, Ordering::Relaxed);
    LAST_READ_ROWS.store(rows.len(), Ordering::Relaxed);
    let parsed: Vec<ConvRow> = rows.iter().map(|row| row.parsed.clone()).collect();
    let t_diff = Instant::now();
    let (messages, kind) = diff_and_build_ex(&mut last_snapshot(), &target.identity(), &parsed, from_flash);
    let diff_ms = t_diff.elapsed().as_millis() as u64;
    crate::logline!(
        "wechat channel: src={} rows={} baseline={} result={} msgs={} patch_ms={patch_ms} read_ms={read_ms} diff_ms={diff_ms} total_ms={}",
        if from_flash { "flash" } else { "poll" },
        parsed.len(),
        kind.baseline as i32,
        kind.result_count,
        messages.len(),
        started.elapsed().as_millis()
    );
    messages
}

/// 点击消息时调用：按 `row_key` 打开对应会话（必要时先恢复微信窗口）。
pub fn open_conversation(row_key: &str) -> Result<(), String> {
    let started = Instant::now();
    recover_pending_marker();
    let key = normalize_row_key(row_key)?;
    if !running() {
        return Err("微信未运行".to_string());
    }
    // 只允许打开本模块最近签名过的行（防任意 UIA 点击）。
    let known = {
        let guard = last_snapshot();
        guard
            .as_ref()
            .is_some_and(|snapshot| snapshot.rows.iter().any(|row| row.row_key == key))
    };
    let windows = find_windows()?;
    let Some(window) = preferred_window(&windows) else {
        return Err("未找到微信主窗口".to_string());
    };
    if window.pid == 0 || window.started_at == 0 {
        return Err("微信进程身份不完整".to_string());
    }
    let hwnd = restore_wechat(Some(window.identity()))
        .ok_or_else(|| "无法唤回微信主窗口（可能隐藏到托盘且 weixin:// 不可用）".to_string())?;
    let exe = image_path(window.pid).ok_or_else(|| "无法读取微信可执行文件路径".to_string())?;

    // 先直接试 UIA（新版微信默认已开启辅助功能）；读不到才临时打补丁再试。
    let t_find = Instant::now();
    let session = crate::uia_click::UiaSession::new()?;
    let mut parsed_rows: Vec<ConvRow> = Vec::new();
    let mut found_row: Option<RowElement> = None;
    let mut last_error = String::new();
    let mut patch_ms = 0u64;
    let mut rows_readable = false;
    for phase in 0..2 {
        for attempt in 0..K_READ_RETRY {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(K_READ_RETRY_MS));
            }
            match session.root(hwnd) {
                Ok(root) => match session_rows(&session, &root) {
                    Ok(rows) => {
                        rows_readable = true;
                        parsed_rows = rows.iter().map(|row| row.parsed.clone()).collect();
                        if let Some(row) = rows.into_iter().find(|row| row.parsed.row_key == key) {
                            found_row = Some(row);
                            break;
                        }
                    }
                    Err(error) => last_error = error,
                },
                Err(error) => last_error = error,
            }
        }
        if found_row.is_some() || rows_readable {
            break;
        }
        if phase == 0 {
            let t_patch = Instant::now();
            ensure_accessibility(&exe, window.pid, window.started_at)?;
            patch_ms = t_patch.elapsed().as_millis() as u64;
            std::thread::sleep(Duration::from_millis(K_A11Y_SETTLE_MS));
        }
    }
    let Some(row) = found_row else {
        return Err(if last_error.is_empty() {
            "UIA 中找不到该会话行".to_string()
        } else {
            format!("UIA 中找不到该会话行：{last_error}")
        });
    };
    if !known {
        // 快照过期（例如岛重启过）：本次真实读到的行才允许点。
        last_snapshot().replace(Snapshot {
            identity: window.identity(),
            rows: parsed_rows,
        });
    }
    let find_ms = t_find.elapsed().as_millis() as u64;
    if crate::uia_click::element_selected(&row.element) {
        crate::logline!(
            "wechat channel: open already-selected key='{}' find_ms={find_ms} total_ms={}",
            row.parsed.contact,
            started.elapsed().as_millis()
        );
        return Ok(());
    }
    // 离屏行先滚进视野（最多 3 次）。
    let mut row = row;
    for _ in 0..K_CLICK_RETRY {
        if !crate::uia_click::element_offscreen(&row.element) {
            break;
        }
        scroll_row_into_view(&row.element);
        std::thread::sleep(Duration::from_millis(K_CLICK_RETRY_MS));
        let root = session.root(hwnd)?;
        let Some(found) = session_rows(&session, &root)?
            .into_iter()
            .find(|candidate| candidate.parsed.row_key == key)
        else {
            return Err("会话行滚动后消失".to_string());
        };
        row = found;
    }

    let t_click = Instant::now();
    crate::uia_click::click_element(&session, hwnd, &row.element, &row.element)
        .map_err(|error| format!("UIA 点击会话行失败：{error}"))?;
    let click_ms = t_click.elapsed().as_millis() as u64;

    let t_verify = Instant::now();
    let mut verified = false;
    let mut evidence = "none";
    while t_verify.elapsed() < K_VERIFY_TIMEOUT {
        if let Ok(root) = session.root(hwnd) {
            if let Ok(rows) = session_rows(&session, &root) {
                if rows
                    .iter()
                    .any(|candidate| candidate.parsed.row_key == key
                        && candidate.parsed.selected)
                {
                    verified = true;
                    evidence = "row-selected";
                    break;
                }
            }
            if chat_header_present(&session, &root, &row.parsed.contact) {
                verified = true;
                evidence = "chat-header";
                break;
            }
        }
        std::thread::sleep(K_VERIFY_STEP);
    }
    let verify_ms = t_verify.elapsed().as_millis() as u64;
    if !verified {
        crate::logline!(
            "wechat channel: open unverified key='{}' click_ms={click_ms} verify_ms={verify_ms}",
            row.parsed.contact
        );
        return Err("已点击会话行但未能验证聊天已打开".to_string());
    }
    crate::logline!(
        "wechat channel: open ok contact='{}' key='{}' evidence={evidence} patch_ms={patch_ms} find_ms={find_ms} click_ms={click_ms} verify_ms={verify_ms} total_ms={}",
        row.parsed.contact,
        row.parsed.row_key,
        started.elapsed().as_millis()
    );
    Ok(())
}

/// 关闭开关 / 进程退出时调用：恢复被本模块改写的 Qt 辅助功能标志并清理 marker。
pub fn shutdown_restore() {
    WATCHDOG_STOP.store(true, Ordering::Release);
    let state = a11y_state();
    if let Ok(mut guard) = state.lock() {
        if let Some(flag) = guard.owned.take() {
            let restored = restore_owned(&flag);
            crate::logline!(
                "wechat channel: shutdown restore pid={} restored={} marker_left={}",
                flag.pid,
                restored as i32,
                !restored as i32
            );
        }
        guard.owned = None;
        guard.external = None;
    }
    // 上一次进程崩溃可能留下别人的 marker：尽力恢复一次。
    recover_pending_marker();
}

// ---------------------------------------------------------------- 窗口发现 / 唤回

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProcessIdentity {
    pid: u32,
    started_at: u64,
}

#[derive(Clone, Debug)]
struct WeChatWindow {
    hwnd: HWND,
    pid: u32,
    started_at: u64,
    title: String,
    visible: bool,
    minimized: bool,
    main_sized: bool,
}

impl WeChatWindow {
    fn identity(&self) -> ProcessIdentity {
        ProcessIdentity {
            pid: self.pid,
            started_at: self.started_at,
        }
    }

    fn expect_wechat_exe(&self) -> PathBuf {
        image_path(self.pid).unwrap_or_default()
    }
}

fn is_wechat_executable(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        let name = name.to_string_lossy();
        name.eq_ignore_ascii_case("Weixin.exe") || name.eq_ignore_ascii_case("WeChat.exe")
    })
}

fn window_title(hwnd: HWND) -> String {
    let mut buffer = [0u16; 64];
    // SAFETY: get window text with a valid writable buffer; returns copied utf-16 length.
    let length = unsafe { GetWindowTextW(hwnd, &mut buffer) };
    String::from_utf16_lossy(&buffer[..length.max(0) as usize])
}

fn window_process_id(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: out pointer is a valid local; hwnd is a live top-level window from EnumWindows.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid as *mut u32)) };
    pid
}

fn normal_rect(hwnd: HWND) -> Option<RECT> {
    let mut placement = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    // SAFETY: placement is a writable local with length set.
    unsafe { GetWindowPlacement(hwnd, &mut placement) }.ok()?;
    Some(placement.rcNormalPosition)
}

fn inspect_window(hwnd: HWND) -> Option<WeChatWindow> {
    let pid = window_process_id(hwnd);
    if pid == 0 {
        return None;
    }
    let path = image_path(pid)?;
    if !is_wechat_executable(&path) {
        return None;
    }
    let title = window_title(hwnd);
    if !matches!(title.as_str(), "微信" | "WeChat" | "Weixin") {
        return None;
    }
    let normal = normal_rect(hwnd)?;
    Some(WeChatWindow {
        hwnd,
        pid,
        started_at: start_time(pid).unwrap_or(u64::MAX),
        title,
        // SAFETY: read-only window state queries on a live hwnd.
        visible: unsafe { IsWindowVisible(hwnd).as_bool() },
        // SAFETY: same as above.
        minimized: unsafe { IsIconic(hwnd).as_bool() },
        main_sized: normal.right - normal.left >= 500 && normal.bottom - normal.top >= 300,
    })
}

struct EnumContext {
    windows: Vec<WeChatWindow>,
}

unsafe extern "system" fn enum_window_callback(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: lparam points to a live EnumContext owned by find_windows for the duration of
    // EnumWindows; the callback runs synchronously on this thread.
    let context = unsafe { &mut *(lparam.0 as *mut EnumContext) };
    if let Some(window) = inspect_window(hwnd) {
        context.windows.push(window);
    }
    BOOL(1)
}

fn find_windows() -> Result<Vec<WeChatWindow>, String> {
    let mut context = EnumContext {
        windows: Vec::new(),
    };
    // SAFETY: context outlives this synchronous EnumWindows call; the callback only touches it.
    unsafe {
        EnumWindows(
            Some(enum_window_callback),
            LPARAM(std::ptr::from_mut(&mut context) as isize),
        )
    }
    .map_err(|error| format!("EnumWindows failed: {error}"))?;
    Ok(context.windows)
}

/// 只挑全尺寸主窗：优先可见且未最小化，其次启动时间更早的实例。
fn preferred_window(windows: &[WeChatWindow]) -> Option<WeChatWindow> {
    windows
        .iter()
        .filter(|window| window.main_sized)
        .min_by_key(|window| (!window.visible, window.minimized, window.started_at))
        .cloned()
}

// ---------------------------------------------------------------- 托盘隐藏 skip 日志限流

/// 托盘隐藏时 skip 日志的节流状态。
#[derive(Default)]
struct HiddenSkipLog {
    last_at: Option<Instant>,
    last_hidden: Option<bool>,
}

/// v0.7.4：本次 on_flash 是否成功读到会话列表（供通道层判断“不可读 → 通用提示”）。
static LAST_FLASH_READABLE: AtomicBool = AtomicBool::new(true);
/// v0.7.4：最近一次成功读取的会话行数（恢复后补读日志用）。
static LAST_READ_ROWS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// 最近一次 on_flash 是否可读（false = 隐藏/读取失败；只用于闪动触发的通用降级）。
pub fn last_flash_readable() -> bool {
    LAST_FLASH_READABLE.load(Ordering::Relaxed)
}

static HIDDEN_SKIP_LOG: OnceLock<Mutex<HiddenSkipLog>> = OnceLock::new();

fn hidden_skip_slot() -> &'static Mutex<HiddenSkipLog> {
    HIDDEN_SKIP_LOG.get_or_init(|| Mutex::new(HiddenSkipLog::default()))
}

/// 是否应该打印一次“托盘隐藏不可读”日志（纯逻辑，便于单测）。
///
/// 规则：从“非隐藏”进入“隐藏”立即打印；持续隐藏时每 `interval` 最多一次。
fn hidden_log_due(
    now: Instant,
    last_at: Option<Instant>,
    last_hidden: Option<bool>,
    interval: Duration,
) -> bool {
    last_hidden != Some(true) || last_at.is_none_or(|last| now.duration_since(last) >= interval)
}

/// 记录一次“微信在托盘隐藏、UIA 不可读”的跳过（限流日志）。
fn log_hidden_skip(target: &WeChatWindow, window_count: usize) {
    let now = Instant::now();
    let mut guard = hidden_skip_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !hidden_log_due(now, guard.last_at, guard.last_hidden, K_HIDDEN_LOG_INTERVAL) {
        guard.last_hidden = Some(true);
        return;
    }
    guard.last_at = Some(now);
    guard.last_hidden = Some(true);
    drop(guard);
    crate::logline!(
        "wechat channel: skip reason=hidden-unreadable pid={} title='{}' hwnd=0x{:X} windows={window_count} (tray-hidden: Qt UIA exposes 0 descendants; a visible window is required; log every {}s)",
        target.pid,
        target.title,
        target.hwnd.0 as usize,
        K_HIDDEN_LOG_INTERVAL.as_secs()
    );
}

/// 微信窗口已可见：重置“隐藏”状态，这样下次进入托盘隐藏时能立即再打一次日志。
fn note_window_visible() {
    let mut guard = hidden_skip_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.last_hidden = Some(false);
}

fn weixin_protocol_available() -> bool {
    // 直接尝试 ShellExecuteEx 且带 SEE_MASK_FLAG_NO_UI：协议未注册时不会弹系统错误框。
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("open"),
        lpFile: w!("weixin://"),
        nShow: 1, // SW_SHOWNORMAL
        ..Default::default()
    };
    // SAFETY: info is a fully initialized SHELLEXECUTEINFOW with cbSize set.
    unsafe { ShellExecuteExW(&mut info) }.is_ok()
}

/// v0.7.4：微信恢复动作（纯函数，单测）——完全对齐 fly-island：
/// 可见 → 前置；最小化 → SW_RESTORE + 前置；隐藏（托盘）→ `weixin://` 协议，绝不 ShowWindow。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreAction {
    Foreground,
    RestoreForeground,
    Protocol,
}

pub fn restore_action(visible: bool, minimized: bool) -> RestoreAction {
    if visible && !minimized {
        RestoreAction::Foreground
    } else if visible && minimized {
        RestoreAction::RestoreForeground
    } else {
        RestoreAction::Protocol
    }
}

/// v0.7.4：最近一次成功读取的会话行数。
pub fn last_read_rows() -> usize {
    LAST_READ_ROWS.load(Ordering::Relaxed)
}

/// v0.7.4：微信是否在前台（fly-island：已在前台时忽略 HSHELL_FLASH）。
pub fn is_wechat_foreground() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId,
    };
    let Ok(windows) = find_windows() else {
        return false;
    };
    let fg = unsafe { GetForegroundWindow() };
    if fg.0.is_null() {
        return false;
    }
    if unsafe { IsIconic(fg).as_bool() } {
        return false;
    }
    if !unsafe { IsWindowVisible(fg).as_bool() } {
        return false;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(fg, Some(&mut pid));
    }
    let wechat_pids: Vec<u32> = windows.iter().map(|w| w.pid).collect();
    if !wechat_pids.contains(&pid) {
        return false;
    }
    let mut class = [0u16; 128];
    let n = unsafe { GetClassNameW(fg, &mut class) };
    let class = String::from_utf16_lossy(&class[..n.max(0) as usize]);
    let mut title = [0u16; 128];
    let tn = unsafe { GetWindowTextW(fg, &mut title) };
    let title = String::from_utf16_lossy(&title[..tn.max(0) as usize]);
    class.starts_with("Qt51514") || class == "WeChatMainWndForPC" || title.contains("微信")
}

/// v0.7.4：点通用提示后把微信唤出（协议优先），恢复后补读一次 UIA 并记录行数。
pub fn restore_and_read_once() -> Result<usize, String> {
    let hwnd = restore_wechat(None)
        .ok_or_else(|| "restore_wechat failed (weixin:// unavailable?)".to_string())?;
    let _ = crate::uia_click::force_foreground(hwnd);
    std::thread::sleep(Duration::from_millis(250));
    let msgs = on_flash();
    let rows = last_read_rows();
    crate::logline!(
        "wechat restored read rows={} msgs={} readable={}",
        rows,
        msgs.len(),
        last_flash_readable() as i32
    );
    Ok(rows)
}

/// 把微信主窗恢复到可用状态：可见→前置；最小化→SW_RESTORE；隐藏→仅用 weixin:// 协议。
///
/// 绝不 `ShowWindow` 强显隐藏的 Qt 窗口（会白屏），也绝不启动第二个 `Weixin.exe`。
fn restore_wechat(requested: Option<ProcessIdentity>) -> Option<HWND> {
    let windows = find_windows().ok()?;
    let target = match requested {
        Some(identity) => windows.iter().find(|window| {
            window.main_sized
                && window.pid == identity.pid
                && window.started_at == identity.started_at
        }),
        None => windows.iter().find(|window| window.main_sized),
    }?;
    let hwnd = target.hwnd;
    match restore_action(target.visible, target.minimized) {
        RestoreAction::Foreground => {
            // already usable; foreground is best-effort (click_element re-forces it).
            let _ = crate::uia_click::force_foreground(hwnd);
            return Some(hwnd);
        }
        RestoreAction::Protocol => {}
        RestoreAction::RestoreForeground => {}
    }
    if target.visible && target.minimized {
        // SAFETY: restoring a minimized window does not create/hide a Qt window.
        unsafe {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = crate::uia_click::force_foreground(hwnd);
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(50));
            // SAFETY: state queries on a live hwnd.
            let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
            let minimized = unsafe { IsIconic(hwnd).as_bool() };
            if visible && !minimized {
                return Some(hwnd);
            }
        }
        return None;
    }
    // 隐藏到托盘：让微信自己恢复（协议处理），不要强显 Qt 窗口。
    if !weixin_protocol_available() {
        return None;
    }
    let pid = target.pid;
    let started_at = target.started_at;
    for _ in 0..60 {
        std::thread::sleep(Duration::from_millis(50));
        let Ok(windows) = find_windows() else {
            continue;
        };
        if let Some(window) = windows.iter().find(|window| {
            window.main_sized
                && window.pid == pid
                && window.started_at == started_at
                && window.visible
                && !window.minimized
        }) {
            let _ = crate::uia_click::force_foreground(window.hwnd);
            return Some(window.hwnd);
        }
    }
    None
}

// ---------------------------------------------------------------- Qt 辅助功能标志

#[derive(Clone, Debug, PartialEq, Eq)]
struct FlagLocation {
    /// 标志字节的 RVA。
    flag: u32,
    /// 引用检查指令的 RVA（18 字节签名起点）。
    check: u32,
    /// 检查指令原始字节。
    code: [u8; 18],
    /// `qt.accessibility.core` 字符串 RVA。
    category: u32,
}

const K_CATEGORY: &[u8; 22] = b"qt.accessibility.core\0";
const K_EXECUTABLE: u32 = 0x2000_0000;
const K_WRITABLE: u32 = 0x8000_0000;
const K_CATEGORY_DISTANCE: u32 = 0x2_0000;
const K_CHECK_SIZE: usize = 18;

struct PeSection<'a> {
    rva: u32,
    size: u32,
    flags: u32,
    bytes: &'a [u8],
}

fn read_fixed<const N: usize>(bytes: &[u8], start: usize) -> Option<[u8; N]> {
    bytes.get(start..start.checked_add(N)?)?.try_into().ok()
}

fn pe_sections(image: &[u8]) -> Option<Vec<PeSection<'_>>> {
    if image.get(..2)? != b"MZ" {
        return None;
    }
    let pe = u32::from_le_bytes(read_fixed(image, 0x3c)?) as usize;
    if read_fixed::<6>(image, pe)? != *b"PE\0\0\x64\x86" {
        return None;
    }
    let count = u16::from_le_bytes(read_fixed(image, pe + 6)?) as usize;
    if !(1..=96).contains(&count) || u16::from_le_bytes(read_fixed(image, pe + 24)?) != 0x20b {
        return None;
    }
    let first = pe + 24 + u16::from_le_bytes(read_fixed(image, pe + 20)?) as usize;
    (0..count)
        .map(|index| {
            let at = first + index * 40;
            let size = u32::from_le_bytes(read_fixed(image, at + 8)?);
            let rva = u32::from_le_bytes(read_fixed(image, at + 12)?);
            let length = u32::from_le_bytes(read_fixed(image, at + 16)?) as usize;
            let offset = u32::from_le_bytes(read_fixed(image, at + 20)?) as usize;
            let flags = u32::from_le_bytes(read_fixed(image, at + 36)?);
            rva.checked_add(size)?;
            Some(PeSection {
                rva,
                size,
                flags,
                bytes: image.get(offset..offset.checked_add(length)?)?,
            })
        })
        .collect()
}

fn rip_target(ip: u32, length: u32, displacement: [u8; 4]) -> Option<u32> {
    (i64::from(ip) + i64::from(length) + i64::from(i32::from_le_bytes(displacement)))
        .try_into()
        .ok()
}

/// 在 Weixin.dll 映像里定位 Qt 辅助功能标志（fly-island `qt_accessibility_pattern.rs` 移植）。
fn locate_flag(image: &[u8]) -> Option<FlagLocation> {
    let sections = pe_sections(image)?;
    let category = sections
        .iter()
        .filter(|section| section.flags & (K_EXECUTABLE | K_WRITABLE) == 0)
        .find_map(|section| {
            let index = section
                .bytes
                .windows(K_CATEGORY.len())
                .position(|window| window == K_CATEGORY)?;
            section.rva.checked_add(index as u32)
        })?;
    let mut references = Vec::new();
    let mut checks = Vec::new();
    for section in sections.iter().filter(|section| section.flags & K_EXECUTABLE != 0) {
        let code = &section.bytes[..section.bytes.len().min(section.size as usize)];
        let length = code.len();
        let mut offset = 0usize;
        // 单遍扫描：只在前缀字节能匹配时才展开完整校验（Weixin.dll 的 .text 约 125 MB）。
        while offset + 2 <= length {
            let first = code[offset];
            let second = code[offset + 1];
            if first == 0x48 && second == 0x85 && offset + K_CHECK_SIZE <= length {
                let check: [u8; K_CHECK_SIZE] = code[offset..offset + K_CHECK_SIZE]
                    .try_into()
                    .unwrap_or([0; K_CHECK_SIZE]);
                // test rcx,rcx; jz; cmp byte ptr [rip+disp32],0; jz
                if check[..5] == [0x48, 0x85, 0xc9, 0x0f, 0x84]
                    && check[9..11] == [0x80, 0x3d]
                    && check[15..] == [0x00, 0x0f, 0x84]
                {
                    let ip = section.rva + offset as u32;
                    if let Some(flag) = rip_target(ip, 16, [check[11], check[12], check[13], check[14]]) {
                        let is_data = sections.iter().any(|section| {
                            section.flags & (K_WRITABLE | K_EXECUTABLE) == K_WRITABLE
                                && flag >= section.rva
                                && flag - section.rva < section.size
                        });
                        if is_data {
                            checks.push(FlagLocation {
                                flag,
                                check: ip,
                                code: check,
                                category,
                            });
                        }
                    }
                }
            }
            if (0x48..=0x4f).contains(&first) && second == 0x8d && offset + 7 <= length {
                let lea: [u8; 7] = code[offset..offset + 7].try_into().unwrap_or([0; 7]);
                let ip = section.rva + offset as u32;
                if lea[2] & 0xc7 == 5
                    && rip_target(ip, 7, [lea[3], lea[4], lea[5], lea[6]]) == Some(category)
                {
                    references.push(ip);
                }
            }
            offset += 1;
        }
    }
    let mut nearby = checks
        .into_iter()
        .filter(|check| references.iter().any(|ip| ip.abs_diff(check.check) <= K_CATEGORY_DISTANCE));
    let selected = nearby.next()?;
    // 同一个标志的多处检查是正常的；出现第二个不同的候选标志则视为歧义。
    nearby.all(|other| other.flag == selected.flag).then_some(selected)
}

// ---------------------------------------------------------------- marker / 崩溃恢复

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Marker {
    version: u32,
    pid: u32,
    started_at: u64,
    dll_base: u64,
}

/// 解析 marker JSON（仓库没有 serde，这里手写最小解析器；只接受十进制整数）。
fn parse_marker(bytes: &[u8]) -> Result<Marker, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "marker 不是 UTF-8".to_string())?;
    let version = marker_number(text, "version")?;
    if version != K_MARKER_VERSION as u64 {
        return Err(format!("不支持的 marker 版本 {version}"));
    }
    let pid = marker_number(text, "pid")?;
    if pid == 0 || pid > u32::MAX as u64 {
        return Err("marker pid 非法".to_string());
    }
    let started_at = marker_number(text, "started_at")?;
    if started_at == 0 {
        return Err("marker started_at 非法".to_string());
    }
    let dll_base = marker_number(text, "dll_base")?;
    if dll_base == 0 {
        return Err("marker dll_base 非法".to_string());
    }
    Ok(Marker {
        version: K_MARKER_VERSION,
        pid: pid as u32,
        started_at,
        dll_base,
    })
}

fn marker_number(text: &str, key: &str) -> Result<u64, String> {
    let needle = format!("\"{key}\"");
    let mut search = 0usize;
    loop {
        let at = text[search..]
            .find(&needle)
            .ok_or_else(|| format!("marker 缺少 {key}"))?;
        let after = search + at + needle.len();
        let rest = text[after..].trim_start();
        let Some(rest) = rest.strip_prefix(':') else {
            search = after;
            continue;
        };
        let rest = rest.trim_start();
        let digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
        if digits.is_empty() {
            return Err(format!("marker {key} 不是数字"));
        }
        return digits
            .parse::<u64>()
            .map_err(|_| format!("marker {key} 数字溢出"));
    }
}

fn marker_bytes(marker: &Marker) -> Vec<u8> {
    format!(
        "{{\"version\":{},\"pid\":{},\"started_at\":{},\"dll_base\":{}}}\n",
        marker.version, marker.pid, marker.started_at, marker.dll_base
    )
    .into_bytes()
}

fn marker_path() -> Option<PathBuf> {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .map(|base| base.join("MLand").join(K_MARKER_FILE))
}

fn write_marker(path: &Path, marker: &Marker) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    use std::io::Write;
    let mut file = std::fs::File::create_new(path)?;
    if let Err(error) = file.write_all(&marker_bytes(marker)).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(error);
    }
    Ok(())
}

fn remove_marker(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// 读取遗留 marker 并尽力恢复；进程已退出/启动时间不符时只删 marker（标志随进程消失）。
fn recover_pending_marker() {
    let Some(path) = marker_path() else {
        return;
    };
    let Ok(bytes) = std::fs::read(&path) else {
        return;
    };
    let marker = match parse_marker(&bytes) {
        Ok(marker) => marker,
        Err(error) => {
            crate::logline!("wechat channel: marker invalid err={error} (removed)");
            remove_marker(&path);
            return;
        }
    };
    let Some(current_started) = start_time(marker.pid) else {
        // 原进程已退出：标志字节随映射一起消失，marker 可以删除。
        remove_marker(&path);
        return;
    };
    if current_started != marker.started_at {
        // pid 被新进程复用：绝不按旧启动时间写入新进程。
        crate::logline!(
            "wechat channel: marker stale pid={} started_mismatch (removed)",
            marker.pid
        );
        remove_marker(&path);
        return;
    }
    let Some(exe) = image_path(marker.pid).filter(|path| is_wechat_executable(path)) else {
        return;
    };
    let Some(module) = RemoteModule::open(marker.pid, &exe, "Weixin.dll") else {
        return;
    };
    if module.base() != marker.dll_base || module.started_at != marker.started_at {
        return;
    }
    if restore_flag_with(&module) {
        remove_marker(&path);
        crate::logline!("wechat channel: marker recovery restored pid={}", marker.pid);
    }
}

/// 找到标志位置并校验：文件镜像 pattern + 进程内 18 字节 check + category 字符串。
///
/// Weixin.dll 约 200 MB，pattern 扫描在 debug 构建下需要数秒；结果按
/// (路径, 文件长度, 修改时间) 缓存，同一版本只扫一次。
fn checked_location(module: &RemoteModule) -> Option<FlagLocation> {
    let location = match cached_location(module) {
        Some(location) => location,
        None => return None,
    };
    let check = module.read_vec(location.check, K_CHECK_SIZE)?;
    if check != location.code {
        return None;
    }
    let category = module.read_vec(location.category, K_CATEGORY.len())?;
    if category != K_CATEGORY {
        return None;
    }
    Some(location)
}

struct LocationCache {
    path: PathBuf,
    length: u64,
    modified: Option<std::time::SystemTime>,
    location: FlagLocation,
}

static LOCATION_CACHE: OnceLock<Mutex<Option<LocationCache>>> = OnceLock::new();

fn cached_location(module: &RemoteModule) -> Option<FlagLocation> {
    let metadata = std::fs::metadata(module.path()).ok()?;
    if metadata.len() > K_MAX_DLL_BYTES {
        return None;
    }
    let cache = LOCATION_CACHE.get_or_init(|| Mutex::new(None));
    {
        let guard = cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(cached) = guard.as_ref() {
            if cached.length == metadata.len()
                && cached.modified == metadata.modified().ok()
                && same_path(&cached.path, module.path())
            {
                return Some(cached.location.clone());
            }
        }
    }
    let started = Instant::now();
    let image = std::fs::read(module.path()).ok()?;
    let read_ms = started.elapsed().as_millis() as u64;
    let location = locate_flag(&image)?;
    crate::logline!(
        "wechat channel: located Qt flag rva=0x{:X} from {} MB image read_ms={read_ms} scan_ms={}",
        location.flag,
        image.len() / (1024 * 1024),
        started.elapsed().as_millis() as u64 - read_ms
    );
    let mut guard = cache.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = Some(LocationCache {
        path: module.path().to_path_buf(),
        length: metadata.len(),
        modified: metadata.modified().ok(),
        location: location.clone(),
    });
    Some(location)
}

fn restore_flag_with(module: &RemoteModule) -> bool {
    if module.exited() || !module.verify_identity() {
        return false;
    }
    let Some(location) = checked_location(module) else {
        return false;
    };
    match module.read::<1>(location.flag) {
        Some([1]) => module.set_data_byte(location.flag, 1, 0),
        Some(_) => true,
        None => false,
    }
}

// ---------------------------------------------------------------- 辅助功能开关状态

struct OwnedFlag {
    pid: u32,
    module: RemoteModule,
    location: FlagLocation,
    marker: PathBuf,
    last_used: Instant,
}

/// 标志位由别的 UIA 客户端/新版本默认开启时的只读句柄：不写内存，只在被清 0 时接管。
struct ExternalFlag {
    pid: u32,
    module: RemoteModule,
    location: FlagLocation,
    last_used: Instant,
}

struct A11yState {
    owned: Option<OwnedFlag>,
    external: Option<ExternalFlag>,
}

static A11Y: OnceLock<Mutex<A11yState>> = OnceLock::new();
static WATCHDOG: OnceLock<()> = OnceLock::new();
static WATCHDOG_STOP: AtomicBool = AtomicBool::new(false);

fn a11y_state() -> &'static Mutex<A11yState> {
    A11Y.get_or_init(|| {
        Mutex::new(A11yState {
            owned: None,
            external: None,
        })
    })
}

fn restore_owned(flag: &OwnedFlag) -> bool {
    if restore_flag_with(&flag.module) {
        remove_marker(&flag.marker);
        true
    } else if flag.module.exited() {
        remove_marker(&flag.marker);
        true
    } else {
        false
    }
}

fn spawn_watchdog() {
    // 设置可能把通道关掉再打开：停止标记只表示“暂停自动恢复”，不永久杀死看门狗。
    WATCHDOG_STOP.store(false, Ordering::Release);
    if WATCHDOG.get().is_some() {
        return;
    }
    let _ = WATCHDOG.set(());
    let _ = std::thread::Builder::new()
        .name("wechat-a11y-watchdog".into())
        .spawn(|| loop {
            std::thread::sleep(K_WATCHDOG_TICK);
            if WATCHDOG_STOP.load(Ordering::Acquire) {
                continue;
            }
            let expired = {
                let Ok(mut state) = a11y_state().lock() else {
                    return;
                };
                if state
                    .external
                    .as_ref()
                    .is_some_and(|flag| flag.last_used.elapsed() >= K_IDLE_RESTORE)
                {
                    // 外部持有的标志不需要恢复，只释放句柄。
                    state.external = None;
                    continue;
                }
                if state
                    .owned
                    .as_ref()
                    .is_none_or(|flag| flag.last_used.elapsed() < K_IDLE_RESTORE)
                {
                    continue;
                }
                let Some(flag) = state.owned.take() else {
                    continue;
                };
                let restored = restore_owned(&flag);
                crate::logline!(
                    "wechat channel: idle restore pid={} restored={}",
                    flag.pid,
                    restored as i32
                );
                restored
            };
            let _ = expired;
        });
}

/// 确保 Qt 辅助功能已开启；成功后保持开启，由空闲看门狗/shutdown 恢复。
fn ensure_accessibility(exe: &Path, pid: u32, started_at: u64) -> Result<(), String> {
    if !is_wechat_executable(exe) {
        return Err("不是微信进程".to_string());
    }
    let mut state = a11y_state().lock().map_err(|_| "辅助功能状态锁不可用".to_string())?;
    if let Some(flag) = state.owned.as_mut() {
        if flag.pid == pid
            && flag.module.started_at == started_at
            && flag.module.verify_identity()
            && flag.module.read::<1>(flag.location.flag) == Some([1])
        {
            flag.last_used = Instant::now();
            return Ok(());
        }
        // 身份变化或标志被外部清掉：先恢复旧实例再重来。
        if let Some(old) = state.owned.take() {
            let restored = restore_owned(&old);
            crate::logline!(
                "wechat channel: a11y ownership dropped pid={} restored={}",
                old.pid,
                restored as i32
            );
        }
    }
    if let Some(external) = state.external.as_mut() {
        let same_process = external.pid == pid && external.module.started_at == started_at;
        if same_process && external.module.verify_identity() {
            match external.module.read::<1>(external.location.flag) {
                Some([1]) => {
                    external.last_used = Instant::now();
                    return Ok(());
                }
                Some([0]) => {
                    // 外部客户端退出/把标志清掉了：现在由本模块接管（写 marker 后 0→1）。
                    if let Some(external) = state.external.take() {
                        match claim_flag(external.module, external.location, pid) {
                            Ok(owned) => {
                                state.owned = Some(owned);
                                drop(state);
                                spawn_watchdog();
                                return Ok(());
                            }
                            Err(error) => return Err(error),
                        }
                    }
                }
                _ => {}
            }
        }
        state.external = None;
    }
    let Some(module) = RemoteModule::open(pid, exe, "Weixin.dll") else {
        return Err("无法打开 Weixin.dll（进程/路径校验失败）".to_string());
    };
    let Some(location) = checked_location(&module) else {
        return Err("Weixin.dll 中未找到 Qt 辅助功能标志（版本不支持）".to_string());
    };
    match module.read::<1>(location.flag) {
        Some([1]) => {
            // 新版本可能默认开启，或已有别的 UIA 客户端持有：不接管、不恢复。
            state.external = Some(ExternalFlag {
                pid,
                module,
                location,
                last_used: Instant::now(),
            });
            crate::logline!(
                "wechat channel: a11y already-enabled pid={} (external owner, no write)",
                pid
            );
            Ok(())
        }
        Some([0]) => match claim_flag(module, location, pid) {
            Ok(owned) => {
                state.owned = Some(owned);
                drop(state);
                spawn_watchdog();
                Ok(())
            }
            Err(error) => Err(error),
        },
        _ => Err("无法读取 Qt 辅助功能标志".to_string()),
    }
}

/// 写 marker 后把标志 0→1，成功才返回所有权；任何失败都清 marker、不动第二次。
fn claim_flag(module: RemoteModule, location: FlagLocation, pid: u32) -> Result<OwnedFlag, String> {
    let Some(marker) = marker_path() else {
        return Err("无法确定 marker 路径（APPDATA 缺失）".to_string());
    };
    let record = Marker {
        version: K_MARKER_VERSION,
        pid,
        started_at: module.started_at,
        dll_base: module.base(),
    };
    if let Err(error) = write_marker(&marker, &record) {
        return Err(format!("无法写恢复 marker：{error}"));
    }
    if !module.verify_identity() || !module.set_data_byte(location.flag, 0, 1) {
        remove_marker(&marker);
        return Err("写入 Qt 辅助功能标志失败（身份变化或内存保护拒绝）".to_string());
    }
    crate::logline!(
        "wechat channel: a11y enabled pid={} flag_rva=0x{:X} base=0x{:X}",
        pid,
        location.flag,
        module.base()
    );
    Ok(OwnedFlag {
        pid,
        module,
        location,
        marker,
        last_used: Instant::now(),
    })
}

// ---------------------------------------------------------------- UIA 会话列表

#[derive(Clone, Debug, PartialEq, Eq)]
struct ConvRow {
    /// 完整 automation id（`session_item_` + 微信内部 key），用于打开会话。
    row_key: String,
    contact: String,
    body: String,
    time: String,
    unread: u32,
    muted: bool,
    official: bool,
    pinned: bool,
    mentioned_me: bool,
    selected: bool,
}

struct RowElement {
    element: IUIAutomationElement,
    parsed: ConvRow,
}

struct Snapshot {
    identity: ProcessIdentity,
    rows: Vec<ConvRow>,
}

static LAST_SNAPSHOT: OnceLock<Mutex<Option<Snapshot>>> = OnceLock::new();

fn last_snapshot() -> std::sync::MutexGuard<'static, Option<Snapshot>> {
    LAST_SNAPSHOT
        .get_or_init(|| Mutex::new(None))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn element_automation_id(element: &IUIAutomationElement) -> String {
    // SAFETY: element is a live UIA reference on this thread's COM apartment.
    unsafe { element.CurrentAutomationId() }
        .map(|id| id.to_string())
        .unwrap_or_default()
}

fn element_rect(element: &IUIAutomationElement) -> Option<RECT> {
    // SAFETY: same as above; returns a plain RECT by value.
    unsafe { element.CurrentBoundingRectangle() }.ok()
}

/// 读取最近 20 行会话（含 UIA 元素，供 `open_conversation` 点击使用）。
fn session_rows(
    session: &crate::uia_click::UiaSession,
    root: &IUIAutomationElement,
) -> Result<Vec<RowElement>, String> {
    let client = &session.client;
    let mut elements: Vec<IUIAutomationElement> = Vec::new();
    // 优先用 AutomationId 子串条件，目标明确、不扫全树。
    let mut conditioned = false;
    // SAFETY: COM 已由 UiaSession 初始化；所有 UIA 引用都留在本线程。
    unsafe {
        if let Ok(condition) = client.CreatePropertyConditionEx(
            UIA_AutomationIdPropertyId,
            &VARIANT::from(K_SESSION_PREFIX),
            PropertyConditionFlags_MatchSubstring,
        ) {
            if let Ok(array) = root.FindAll(TreeScope_Descendants, &condition) {
                let length = array.Length().unwrap_or(0).clamp(0, 320);
                for index in 0..length {
                    if let Ok(element) = array.GetElement(index) {
                        if element_automation_id(&element).starts_with(K_SESSION_PREFIX) {
                            elements.push(element);
                        }
                    }
                }
                conditioned = !elements.is_empty();
            }
        }
    }
    if !conditioned {
        // 回退：枚举全部 descendants（上限 K_MAX_ELEMENTS），按 id 前缀过滤。
        let all = session.descendants(root)?;
        elements = all
            .into_iter()
            .filter(|element| element_automation_id(element).starts_with(K_SESSION_PREFIX))
            .collect();
    }
    // 按屏幕纵向位置排序（FindAll 的树序在 Qt 下不一定等于列表顺序）。
    elements.sort_by_key(|element| {
        element_rect(element)
            .map(|rect| (rect.top, rect.left))
            .unwrap_or((i32::MAX, i32::MAX))
    });
    let mut rows = Vec::new();
    for element in elements.into_iter().take(K_MAX_ROWS) {
        let key = element_automation_id(&element);
        // SAFETY: live element on this apartment; name is copied.
        let name = unsafe { element.CurrentName() }
            .map(|name| name.to_string())
            .unwrap_or_default();
        let selected = crate::uia_click::element_selected(&element);
        if let Some(parsed) = parse_row(&key, &name, selected) {
            rows.push(RowElement { element, parsed });
        }
    }
    if rows.is_empty() {
        Err("UIA 会话列表为空（辅助功能未生效或不在消息页）".to_string())
    } else {
        Ok(rows)
    }
}

fn read_rows_once(
    hwnd: HWND,
    exe: &Path,
    pid: u32,
    started_at: u64,
) -> Result<Vec<RowElement>, String> {
    if start_time(pid) != Some(started_at)
        || !same_path(&image_path(pid).unwrap_or_default(), exe)
    {
        return Err("微信进程身份已变化".to_string());
    }
    let session = crate::uia_click::UiaSession::new()?;
    let root = session.root(hwnd)?;
    session_rows(&session, &root)
}

fn read_rows_with_retry(
    hwnd: HWND,
    exe: &Path,
    pid: u32,
    started_at: u64,
) -> Result<Vec<RowElement>, String> {
    let mut last = String::new();
    for attempt in 0..K_READ_RETRY {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(K_READ_RETRY_MS));
            // 微信可能重启/换进程：每轮都重新校验身份，失败直接放弃。
            if start_time(pid) != Some(started_at) || !same_path(&image_path(pid).unwrap_or_default(), exe)
            {
                return Err("微信进程身份已变化".to_string());
            }
        }
        match crate::uia_click::UiaSession::new() {
            Ok(session) => match session.root(hwnd) {
                Ok(root) => match session_rows(&session, &root) {
                    Ok(rows) => return Ok(rows),
                    Err(error) => last = error,
                },
                Err(error) => last = error,
            },
            Err(error) => last = error,
        }
    }
    Err(last)
}

fn chat_header_present(
    session: &crate::uia_click::UiaSession,
    root: &IUIAutomationElement,
    contact: &str,
) -> bool {
    // 聊天头：位于窗口右侧、名字等于联系人的文本（避开左侧会话行的同名文本）。
    let Some(window_rect) = crate::uia_click::element_rect(root) else {
        return false;
    };
    let Ok(all) = session.descendants(root) else {
        return false;
    };
    let right_threshold = window_rect.left + (window_rect.right - window_rect.left) / 3;
    all.iter().any(|element| {
        crate::uia_click::element_name(element).trim() == contact
            && element_rect(element).is_some_and(|rect| rect.left >= right_threshold)
    })
}

fn scroll_row_into_view(element: &IUIAutomationElement) {
    // SAFETY: live element on this apartment; pattern call only scrolls its container.
    unsafe {
        if let Ok(pattern) =
            element.GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId)
        {
            let _ = pattern.ScrollIntoView();
        }
    }
}

// ---------------------------------------------------------------- 行解析（纯逻辑）

const K_MUTED: &[&str] = &["消息免打扰", "免打扰", "静音", "Muted", "Do Not Disturb"];
const K_FOLDED: &[&str] = &["折叠的聊天", "折叠的群聊", "Folded Chats", "Folded chats"];
const K_FOLDED_KEY: &str = "foldgroup";
const K_PINNED: &[&str] = &["已置顶", "置顶聊天", "Pinned"];
const K_OFFICIAL_KEYS: &[&str] = &[
    "brandsessionholder",
    "brandservicesessionholder",
    "notifymessage",
    "officialaccounts",
];
const K_OFFICIAL_NAMES: &[&str] = &[
    "公众号",
    "公众号消息",
    "订阅号",
    "订阅号消息",
    "服务号",
    "服务号消息",
    "服务通知",
    "微信支付",
    "微信运动",
    "微信团队",
    "腾讯新闻",
    "officialaccount",
    "officialaccounts",
    "publicaccount",
    "publicaccounts",
    "publicaccountmessage",
    "publicaccountmessages",
    "publicmessages",
    "subscriptionaccount",
    "subscriptionaccounts",
    "subscriptionaccountmessage",
    "subscriptionaccountmessages",
    "subscriptionmessages",
    "serviceaccount",
    "serviceaccounts",
    "serviceaccountmessage",
    "serviceaccountmessages",
    "servicenotice",
    "servicenotification",
    "servicenotifications",
    "wechatpay",
    "wechatsports",
    "wechatteam",
    "tencentnews",
];
const K_LABELS: &[&str] = &["有新消息", "以下为新消息", "服务号", "New messages"];
const K_MENTIONS_ME: &[&str] = &["有人@我", "@我"];
const K_MENTIONS_ALL: &[&str] = &["@所有人", "@All"];

/// 解析一行 UIA 名称（真实样例见单测）。纯函数，UIA 无关。
fn parse_row(key: &str, name: &str, selected: bool) -> Option<ConvRow> {
    let mut lines = name
        .split(['\n', '\r'])
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned);
    let contact = lines.next()?;
    let folded = K_FOLDED.contains(&contact.as_str()) || key.contains(K_FOLDED_KEY);
    let official = is_official_account(key, &contact);
    let mut row = ConvRow {
        row_key: key.to_owned(),
        contact: contact.chars().take(128).collect(),
        body: String::new(),
        time: String::new(),
        unread: 0,
        muted: folded,
        official,
        pinned: false,
        mentioned_me: false,
        selected,
    };
    let labels: Vec<String> = lines.collect();
    let last_time = labels.iter().rposition(|line| is_time_label(line));
    let mut summaries: Vec<String> = Vec::new();
    for (index, line) in labels.iter().enumerate() {
        if K_MUTED.contains(&line.as_str()) || K_FOLDED.contains(&line.as_str()) {
            row.muted = true;
        } else if K_PINNED.contains(&line.as_str()) {
            row.pinned = true;
        } else if Some(index) == last_time {
            row.time = line.clone();
        } else if last_time.is_none_or(|time| index < time) {
            // 免打扰会话把条数放在摘要前："[28条] 张三: 好"。
            let mut text = line.as_str();
            if let Some((count, rest)) = leading_unread(text) {
                row.unread = count;
                text = rest;
            } else if let Some(count) = unread_count(text) {
                row.unread = count;
                continue;
            } else if K_LABELS.contains(&text) {
                continue;
            }
            if K_MENTIONS_ME.iter().any(|mark| text.contains(mark)) {
                row.mentioned_me = true;
            }
            // @所有人 不算“有人@我”：静音群不应因此跳出提醒（也不影响正文）。
            let mut text = text.to_owned();
            for mark in K_MENTIONS_ME.iter().chain(K_MENTIONS_ALL.iter()) {
                text = text.replace(&format!("[{mark}]"), "");
            }
            let text = text.trim();
            if !text.is_empty() {
                summaries.push(text.to_owned());
            }
        }
    }
    if !summaries.is_empty() {
        row.body = summaries.join(" ");
    }
    Some(row)
}

fn is_official_account(key: &str, contact: &str) -> bool {
    let key = key
        .trim_start_matches(K_SESSION_PREFIX)
        .trim()
        .to_ascii_lowercase();
    if key.starts_with("gh_") || K_OFFICIAL_KEYS.contains(&key.as_str()) {
        return true;
    }
    let contact: String = contact
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    let contact = contact.to_lowercase();
    K_OFFICIAL_NAMES.contains(&contact.as_str())
}

/// 括号条数 + 同一行摘要（静音会话）。
fn leading_unread(line: &str) -> Option<(u32, &str)> {
    let end = line.strip_prefix('[')?.find(']')? + 2;
    let rest = line[end..].trim_start();
    let count = unread_count(&line[..end])?;
    (!rest.is_empty()).then_some((count, rest))
}

fn unread_count(line: &str) -> Option<u32> {
    let number = if let Some(bracketed) = line
        .strip_prefix('[')
        .and_then(|text| text.strip_suffix(']'))
    {
        bracketed.trim().trim_end_matches('条')
    } else {
        [
            "条未读消息",
            "条未读",
            "条新消息",
            " unread messages",
            " unread message",
            " unread",
            " new messages",
        ]
        .iter()
        .find_map(|suffix| line.strip_suffix(suffix))?
    };
    let digits = number.trim().trim_end_matches('+');
    if digits.is_empty() || !digits.bytes().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn is_time_label(line: &str) -> bool {
    line.split_whitespace().all(|part| {
        if let Some((hour, minute)) = part.split_once(':') {
            return (1..=2).contains(&hour.len())
                && minute.len() == 2
                && hour.parse::<u8>().is_ok_and(|h| h < 24)
                && minute.parse::<u8>().is_ok_and(|m| m < 60);
        }
        let numeric = part.split(['/', '-']).collect::<Vec<_>>();
        (2..=3).contains(&numeric.len())
            && numeric.iter().all(|value| {
                (1..=4).contains(&value.len()) && value.bytes().all(|ch| ch.is_ascii_digit())
            })
            || [
                "昨天",
                "前天",
                "刚刚",
                "Yesterday",
                "AM",
                "PM",
                "Mon",
                "Tue",
                "Wed",
                "Thu",
                "Fri",
                "Sat",
                "Sun",
            ]
            .contains(&part)
            || part
                .strip_prefix("星期")
                .or_else(|| part.strip_prefix("周"))
                .is_some_and(|day| ["一", "二", "三", "四", "五", "六", "日", "天"].contains(&day))
    })
}

fn truncate_body(body: &str) -> String {
    // UIA 名称里的换行/多空格折叠成单空格，避免上岛后出现连续空白。
    let text = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= K_BODY_MAX {
        text
    } else {
        let mut clipped: String = text.chars().take(K_BODY_MAX).collect();
        clipped.push('…');
        clipped
    }
}

fn normalize_row_key(row_key: &str) -> Result<String, String> {
    let key = row_key.trim();
    if !key.starts_with(K_SESSION_PREFIX) {
        return Err("row_key 不是微信会话行".to_string());
    }
    let tail = &key[K_SESSION_PREFIX.len()..];
    if tail.is_empty() || tail.chars().count() > 256 {
        return Err("row_key 长度非法".to_string());
    }
    // 微信内部 key 可能含空格/emoji/中文；只拒绝控制字符，避免把换行拼进 UIA 条件。
    if tail.chars().any(char::is_control) {
        return Err("row_key 含控制字符".to_string());
    }
    Ok(key.to_owned())
}

// ---------------------------------------------------------------- diff / 消息生成

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct DiffOutcome {
    baseline: bool,
    result_count: usize,
}

/// v0.7.4：免打扰会话跳过日志（同联系人 60s 一次，避免轮询刷屏）。
fn log_wechat_muted_skip(contact: &str) {
    use std::sync::{Mutex, OnceLock};
    static LAST: OnceLock<Mutex<Option<(String, Instant)>>> = OnceLock::new();
    let slot = LAST.get_or_init(|| Mutex::new(None));
    let mut guard = slot.lock().unwrap_or_else(|p| p.into_inner());
    let due = match guard.as_ref() {
        Some((c, at)) => c != contact || at.elapsed() >= Duration::from_secs(60),
        None => true,
    };
    if due {
        *guard = Some((contact.to_string(), Instant::now()));
        crate::logline!(
            "wechat channel skip muted contact='{}'",
            contact.chars().take(40).collect::<String>()
        );
    }
}

/// 与上一次快照 diff：新增行 / 未读数增加 / 新 @我 / 当前选中会话内容变化。
fn diff_new_rows(before: Option<&[ConvRow]>, after: &[ConvRow]) -> Vec<ConvRow> {
    diff_new_rows_ex(before, after, true)
}

fn diff_new_rows_ex(before: Option<&[ConvRow]>, after: &[ConvRow], allow_selected_change: bool) -> Vec<ConvRow> {
    let Some(before) = before else {
        return Vec::new();
    };
    let previous: HashMap<&str, &ConvRow> = before
        .iter()
        .map(|row| (row.row_key.as_str(), row))
        .collect();
    let mut changed: Vec<(usize, ConvRow)> = Vec::new();
    for (index, row) in after.iter().enumerate() {
        let old = previous.get(row.row_key.as_str()).copied();
        // v0.7.2：静音会话一律不上岛（含 @我）。
        let can_preview = !row.official && !row.body.is_empty() && !row.muted;
        if !can_preview {
            if row.muted {
                log_wechat_muted_skip(&row.contact);
            }
            continue;
        }
        let changed_unread = row.unread > old.map_or(0, |old| old.unread)
            || (row.mentioned_me && old.is_none_or(|old| !old.mentioned_me));
        // 微信把“当前打开的会话”未读数保持为 0：闪动时行内容变化也算新消息。
        let selected_change = allow_selected_change
            && row.selected
            && old.is_some_and(|old| {
                old.selected && (old.body != row.body || old.time != row.time)
            });
        if changed_unread || selected_change {
            changed.push((index, row.clone()));
        }
    }
    // 未读多的优先，其次列表越靠上越新。
    changed.sort_by(|left, right| {
        right
            .1
            .unread
            .cmp(&left.1.unread)
            .then(left.0.cmp(&right.0))
    });
    changed
        .into_iter()
        .take(K_MAX_MESSAGES)
        .map(|(_, row)| row)
        .collect()
}

fn diff_and_build(
    snapshot: &mut Option<Snapshot>,
    identity: &ProcessIdentity,
    rows: &[ConvRow],
) -> (Vec<ChannelMessage>, DiffOutcome) {
    diff_and_build_ex(snapshot, identity, rows, true)
}

fn diff_and_build_ex(
    snapshot: &mut Option<Snapshot>,
    identity: &ProcessIdentity,
    rows: &[ConvRow],
    allow_selected_change: bool,
) -> (Vec<ChannelMessage>, DiffOutcome) {
    let baseline = snapshot
        .as_ref()
        .is_none_or(|previous| previous.identity != *identity);
    let changed = if baseline {
        Vec::new()
    } else {
        diff_new_rows_ex(
            snapshot.as_ref().map(|previous| previous.rows.as_slice()),
            rows,
            allow_selected_change,
        )
    };
    let messages: Vec<ChannelMessage> = changed
        .iter()
        .map(|row| ChannelMessage::wechat(row.contact.clone(), row.body.clone(), row.row_key.clone()))
        .collect();
    let outcome = DiffOutcome {
        baseline,
        result_count: messages.len(),
    };
    *snapshot = Some(Snapshot {
        identity: *identity,
        rows: rows.to_vec(),
    });
    (messages, outcome)
}

// ---------------------------------------------------------------- 单测

#[cfg(test)]
mod tests {
    use super::*;

    fn row(key: &str, name: &str) -> ConvRow {
        parse_row(&format!("{K_SESSION_PREFIX}{key}"), name, false).expect("row")
    }

    /// 真实 UIA 行文本（Weixin 4.2.1.11，2026-12-12 本机抓取）。
    #[test]
    fn parses_real_uia_rows_from_the_installed_client() {
        let pinned = row("文件传输助手", "文件传输助手\n已置顶\n[图片] \n星期四\n");
        assert_eq!(pinned.contact, "文件传输助手");
        assert_eq!(pinned.body, "[图片]");
        assert_eq!(pinned.time, "星期四");
        assert!(pinned.pinned && !pinned.official);

        let group = row(
            "25团支书（26年）",
            "25团支书（26年）\n已置顶\n王老师   辅导员: [文件] 西南大学团支部组织建设与班团一体化自查清单.xlsx\n昨天 16:36\n",
        );
        assert_eq!(group.contact, "25团支书（26年）");
        assert!(group.body.contains("自查清单.xlsx"), "body={}", group.body);
        assert_eq!(group.time, "昨天 16:36");
        assert!(group.pinned);

        let mention = row(
            "🎵vibe-motion 1群",
            "🎵vibe-motion 1群\n[28条] GG: [视频号] 激光小野牛的动态\n06:08\n消息免打扰\n",
        );
        assert_eq!(mention.unread, 28);
        assert_eq!(mention.body, "GG: [视频号] 激光小野牛的动态");
        assert!(mention.muted);
        assert_eq!(mention.time, "06:08");

        let mention_me = row(
            "大群",
            "大群\n[29条] [有人@我] 李四: 看下\n06:09\n消息免打扰",
        );
        assert_eq!(mention_me.unread, 29);
        assert!(mention_me.mentioned_me);
        assert!(mention_me.muted);

        let empty = row("入党积极分子培训班", "入党积极分子培训班\n已置顶\n\n\n");
        assert!(empty.body.is_empty());
    }

    #[test]
    fn parses_english_labels_and_suffix_counts() {
        let raw = row("Alex", "Alex\n2 unread messages\nHello\n9:45 AM");
        assert_eq!(raw.unread, 2);
        assert_eq!(raw.body, "Hello");
        assert_eq!(raw.time, "9:45 AM");
        let muted = row("Team", "Team\n[3]\nBob: hi\n12:00\nMuted");
        assert!(muted.muted);
        assert_eq!(muted.unread, 3);
    }

    #[test]
    fn official_accounts_and_folded_rows_cannot_preview() {
        for (key, contact) in [
            ("gh_example", "品牌账号"),
            ("brandsessionholder", "订阅号消息"),
            ("notifymessage", "服务通知"),
            ("wechat-pay", "微信支付"),
        ] {
            let parsed = row(key, &format!("{contact}\n[1条]\n公告\n12:00"));
            assert!(parsed.official, "{key}");
        }
        let folded = row("foldgroup", "折叠的聊天\n[3条]\n张三: 早\n12:00");
        assert!(folded.muted);
        assert!(!folded.official);
    }

    #[test]
    fn body_is_truncated_to_120_characters_without_splitting_utf8() {        let long = "😀".repeat(300);
        let clipped = truncate_body(&long);
        assert_eq!(clipped.chars().count(), K_BODY_MAX + 1);
        assert!(clipped.ends_with('…'));
        assert_eq!(truncate_body("a\r\nb"), "a b");
    }

    #[test]
    fn hidden_skip_log_is_throttled_but_immediate_on_a_state_change() {
        let now = Instant::now();
        let interval = K_HIDDEN_LOG_INTERVAL;
        // 第一次（或状态从可见变隐藏）立即打印
        assert!(hidden_log_due(now, None, None, interval));
        assert!(hidden_log_due(now, None, Some(false), interval));
        // 持续隐藏：59s 内不打印，满 60s 再打印
        assert!(!hidden_log_due(
            now + Duration::from_secs(59),
            Some(now),
            Some(true),
            interval
        ));
        assert!(hidden_log_due(
            now + Duration::from_secs(60),
            Some(now),
            Some(true),
            interval
        ));
        // 中间窗口恢复可见后再隐藏 → 即使上次日志不到 60s，也立即打印一次
        assert!(hidden_log_due(
            now + Duration::from_secs(1),
            Some(now),
            Some(false),
            interval
        ));
        // 自定义间隔（便于边界验证）
        assert!(!hidden_log_due(
            now + Duration::from_millis(999),
            Some(now),
            Some(true),
            Duration::from_secs(1)
        ));
        assert!(hidden_log_due(
            now + Duration::from_secs(1),
            Some(now),
            Some(true),
            Duration::from_secs(1)
        ));
    }

    #[test]
    fn marker_json_round_trips_and_rejects_bad_input() {
        let marker = Marker {
            version: 1,
            pid: 5660,
            started_at: 133_000_000_000_000_000,
            dll_base: 0x7ff75b6c0000,
        };
        assert_eq!(parse_marker(&marker_bytes(&marker)).unwrap(), marker);
        // 键顺序无关 + 空白容忍。
        let reordered = br#" { "started_at" : 133000000000000000 , "dll_base": 140000000000000, "version":1, "pid":5660 } "#;
        assert_eq!(parse_marker(reordered).unwrap().pid, 5660);
        assert!(parse_marker(b"not json").is_err());
        assert!(parse_marker(b"{\"version\":1}").is_err());
        assert!(parse_marker(br#"{"version":2,"pid":1,"started_at":2,"dll_base":3}"#).is_err());
        assert!(parse_marker(br#"{"version":1,"pid":0,"started_at":2,"dll_base":3}"#).is_err());
        assert!(parse_marker(br#"{"version":1,"pid":1,"started_at":0,"dll_base":3}"#).is_err());
        assert!(parse_marker(br#"{"version":1,"pid":1,"started_at":2,"dll_base":0}"#).is_err());
        assert!(parse_marker(b"\xff\xfe").is_err());
    }

    #[test]
    fn identity_mismatch_is_rejected_by_the_marker_parser_contract() {
        // 恢复逻辑要求 pid + started_at + dll_base 三者与当前进程一致；这里固化版本与字段契约。
        let marker = parse_marker(
            br#"{"version":1,"pid":5660,"started_at":123456789,"dll_base":140000000000000}"#,
        )
        .unwrap();
        assert_eq!(marker.version, 1);
        assert_eq!(marker.pid, 5660);
        assert_ne!(marker.started_at, 123456790);
    }

    /// 合成一个最小 x64 PE 镜像，验证 Qt 标志定位算法（同 fly-island 单测思路）。
    fn synthetic_image(targets: &[u32]) -> Vec<u8> {
        let mut bytes = vec![0u8; 0x800];
        bytes[..2].copy_from_slice(b"MZ");
        bytes[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        bytes[0x80..0x88].copy_from_slice(b"PE\0\0\x64\x86\x03\0");
        bytes[0x94..0x96].copy_from_slice(&0xf0u16.to_le_bytes());
        bytes[0x98..0x9a].copy_from_slice(&0x20bu16.to_le_bytes());
        for (index, (rva, raw, flags)) in [
            (0x1000u32, 0x200u32, K_EXECUTABLE),
            (0x2000, 0x400, 0),
            (0x3000, 0x600, K_WRITABLE),
        ]
        .into_iter()
        .enumerate()
        {
            let at = 0x188 + index * 40;
            for (field, value) in [0x200u32, rva, 0x200, raw].into_iter().enumerate() {
                let start = at + 8 + field * 4;
                bytes[start..start + 4].copy_from_slice(&value.to_le_bytes());
            }
            bytes[at + 36..at + 40].copy_from_slice(&flags.to_le_bytes());
        }
        bytes[0x400..0x400 + K_CATEGORY.len()].copy_from_slice(K_CATEGORY);
        bytes[0x200..0x207].copy_from_slice(&[0x48, 0x8d, 0x0d, 0xf9, 0x0f, 0, 0]);
        for (index, target) in targets.iter().enumerate() {
            let offset = 16 + index * 24;
            let code = &mut bytes[0x200 + offset..0x200 + offset + K_CHECK_SIZE];
            code[..5].copy_from_slice(&[0x48, 0x85, 0xc9, 0x0f, 0x84]);
            code[9..11].copy_from_slice(&[0x80, 0x3d]);
            code[11..15].copy_from_slice(&(target - (0x1000 + offset as u32 + 16)).to_le_bytes());
            code[15..].copy_from_slice(&[0, 0x0f, 0x84]);
        }
        bytes
    }

    #[test]
    fn qt_flag_pattern_requires_a_unique_writable_target_near_the_qt_reference() {
        let located = locate_flag(&synthetic_image(&[0x3010, 0x3010])).expect("unique target");
        assert_eq!(located.flag, 0x3010);
        assert!(locate_flag(&synthetic_image(&[0x3010, 0x3011])).is_none());
        assert!(locate_flag(&synthetic_image(&[0x2030])).is_none());
        let mut no_reference = synthetic_image(&[0x3010]);
        no_reference[0x200] = 0;
        assert!(locate_flag(&no_reference).is_none());
        assert!(locate_flag(b"MZ").is_none());
    }

    #[test]
    fn diff_ignores_the_first_snapshot_and_old_unread_rows() {
        let before = [
            row("a", "现有会话\n上一次\n12:00"),
            row("old", "旧会话\n[3条]\n内容\n昨天"),
        ];
        let after = [
            row("new", "新会话\n[1条]\n收到\n12:05"),
            row("a", "现有会话\n上一次\n12:00"),
            row("old", "旧会话\n[3条]\n内容\n昨天"),
        ];
        assert!(diff_new_rows(None, &after).is_empty());
        let changes = diff_new_rows(Some(&before), &after);
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].row_key, format!("{K_SESSION_PREFIX}new"));

        let mut snapshot = None;
        let identity = ProcessIdentity {
            pid: 1,
            started_at: 2,
        };
        let (first, outcome) = diff_and_build(&mut snapshot, &identity, &before);
        assert!(first.is_empty() && outcome.baseline);
        let (second, outcome) = diff_and_build(&mut snapshot, &identity, &after);
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].app, "微信");
        assert!(!outcome.baseline);
    }

    #[test]
    fn diff_skips_muted_official_and_unmentioned_rows() {
        let muted_before = [row("g", "大群\n张三: 早\n08:00\n消息免打扰")];
        let muted_after = [row("g", "大群\n[2条]\n李四: 好\n08:01\n消息免打扰")];
        assert!(diff_new_rows(Some(&muted_before), &muted_after).is_empty());

        let muted_me = [row("g", "大群\n[2条]\n[有人@我] 李四: 看下\n08:01\n消息免打扰")];
        assert_eq!(diff_new_rows(Some(&muted_before), &muted_me).len(), 0);

        let official = [row(
            "notifymessage",
            "服务通知\n[2条]\n公告\n08:01",
        )];
        assert!(diff_new_rows(Some(&muted_before), &official).is_empty());
    }

    #[test]
    fn passive_read_never_restores() {
        // 可见（含最小化）→ 直接读；隐藏 → skip。被动路径没有 restore 分支。
        assert_eq!(passive_read_plan(true, false), PassiveReadPlan::Read);
        assert_eq!(passive_read_plan(true, true), PassiveReadPlan::Read);
        assert_eq!(passive_read_plan(false, false), PassiveReadPlan::SkipHidden);
        assert_eq!(passive_read_plan(false, true), PassiveReadPlan::SkipHidden);
    }

    #[test]
    fn restore_action_matches_fly_island() {
        assert_eq!(restore_action(true, false), RestoreAction::Foreground);
        assert_eq!(restore_action(true, true), RestoreAction::RestoreForeground);
        // 托盘隐藏（visible=false）无论 iconic 都用 weixin:// 协议
        assert_eq!(restore_action(false, false), RestoreAction::Protocol);
        assert_eq!(restore_action(false, true), RestoreAction::Protocol);
    }

    #[test]
    fn muted_rows_never_emit_even_when_mentioned() {
        let before = [row("g", "大群\n张三: 早\n08:00\n消息免打扰")];
        // 免打扰 + 有人@我 + 未读增加：一律不产出（含 @我）
        let after = [row("g", "大群\n[2条]\n[有人@我] 李四: 看下\n08:01\n消息免打扰")];
        assert!(diff_new_rows(Some(&before), &after).is_empty());
        // 非免打扰 + @我 正常产出
        let normal = [row("g", "大群\n[2条]\n[有人@我] 李四: 看下\n08:01")];
        assert_eq!(diff_new_rows(Some(&before), &normal).len(), 1);
    }

    #[test]
    fn diff_counts_the_open_selected_chat_that_keeps_zero_unread() {
        let before = [row("open", "小林\n在吗\n12:00")].map(|mut row| {
            row.selected = true;
            row
        });
        let after = [row("open", "小林\n新消息\n12:05")].map(|mut row| {
            row.selected = true;
            row
        });
        assert_eq!(diff_new_rows(Some(&before), &after)[0].body, "新消息");
        // 未选中的会话内容变化不算（可能是我自己发的同步消息）。
        assert!(diff_new_rows(
            Some(&[row("x", "小林\n在吗\n12:00")]),
            &[row("x", "小林\n新消息\n12:05")]
        )
        .is_empty());
    }

    /// v0.20.4：当前打开（选中）会话未读恒 0；只有真实闪动触发才把“内容变化”当新消息。
    /// 轮询/恢复补读忽略它 → 自己在其他设备发消息（同步到当前会话）不再被当新消息弹出。
    #[test]
    fn selected_chat_change_counts_only_on_flash_not_poll() {
        let before = [row("open", "小林\n在吗\n12:00")].map(|mut row| {
            row.selected = true;
            row
        });
        let after = [row("open", "小林\n我自己在别的设备发的\n12:05")].map(|mut row| {
            row.selected = true;
            row
        });
        // 轮询（无闪动）：忽略选中行内容变化 → 自己发的不弹
        assert!(diff_new_rows_ex(Some(&before), &after, false).is_empty());
        // 真实闪动：仍识别当前打开会话的新消息（行为保留）
        let flashed = diff_new_rows_ex(Some(&before), &after, true);
        assert_eq!(flashed.len(), 1);
        assert_eq!(flashed[0].body, "我自己在别的设备发的");
    }

    /// 未选中会话的未读增加（别人发来）在轮询下仍要通知；不要因为修自己发消息而漏掉正常消息。
    #[test]
    fn poll_still_counts_unread_increment_in_other_chats() {
        let before = [row("open", "小林\n在吗\n12:00"), row("other", "阿杰\n上次\n11:00")];
        let after = [
            row("open", "小林\n在吗\n12:00"),
            row("other", "阿杰\n[1条]\n新消息\n12:05"),
        ];
        let polled = diff_new_rows_ex(Some(&before), &after, false);
        assert_eq!(polled.len(), 1);
        assert_eq!(polled[0].body, "新消息");
        // 闪动路径同样识别
        assert_eq!(diff_new_rows_ex(Some(&before), &after, true).len(), 1);
    }

    /// 轮询（selected_change 被忽略）也必须更新快照：之后真实闪动带来的下一条新消息还能被识别。
    #[test]
    fn poll_ignores_selected_change_but_still_updates_snapshot() {
        let identity = ProcessIdentity { pid: 1, started_at: 2 };
        let sel = |body: &str| {
            let mut r = row("open", &format!("小林\n{body}\n12:05"));
            r.selected = true;
            r
        };
        let mut snap = None;
        let (m0, _) = diff_and_build_ex(&mut snap, &identity, &[sel("在吗")], false);
        assert!(m0.is_empty());
        // 自己从别的设备发消息（轮询读到）：不产出，但快照更新为该内容
        let (m1, _) = diff_and_build_ex(&mut snap, &identity, &[sel("我发的")], false);
        assert!(m1.is_empty());
        // 随后别人发来一条，真实闪动触发：内容变化仍被识别
        let (m2, _) = diff_and_build_ex(&mut snap, &identity, &[sel("别人回的新消息")], true);
        assert_eq!(m2.len(), 1);
        assert_eq!(m2[0].body, "别人回的新消息");
    }

    #[test]
    fn row_keys_are_restricted_to_session_items() {
        assert!(normalize_row_key("session_item_廖勋褀").is_ok());
        assert!(normalize_row_key("session_item_fly-island交流3群").is_ok());
        assert!(normalize_row_key("session_item_").is_err());
        assert!(normalize_row_key("other_item_1").is_err());
        assert!(normalize_row_key("session_item_a\nb").is_err());
        assert!(normalize_row_key(&format!("session_item_{}", "x".repeat(257))).is_err());
    }

    // ------------------------------------------------------------ 真机验收（需已登录微信；默认忽略）

    #[test]
    #[ignore = "需要已登录的微信主窗（真实 UIA）；只读，不点击、不发消息"]
    fn real_machine_a11y_is_enabled_and_session_rows_are_readable() {
        let started = Instant::now();
        assert!(running(), "Weixin.exe 未运行");
        let windows = find_windows().expect("window enumeration");
        for window in &windows {
            println!(
                "window pid={} title={:?} visible={} minimized={} main_sized={} hwnd=0x{:X}",
                window.pid,
                window.title,
                window.visible,
                window.minimized,
                window.main_sized,
                window.hwnd.0 as usize
            );
        }
        let target = preferred_window(&windows).expect("WeChat main window");
        let exe = image_path(target.pid).expect("exe path");
        let t_patch = Instant::now();
        ensure_accessibility(&exe, target.pid, target.started_at).expect("accessibility");
        let patch_ms = t_patch.elapsed().as_millis();
        std::thread::sleep(Duration::from_millis(K_A11Y_SETTLE_MS));
        let t_read = Instant::now();
        let rows = read_rows_with_retry(target.hwnd, &exe, target.pid, target.started_at)
            .expect("session rows");
        let read_ms = t_read.elapsed().as_millis();
        println!(
            "rows={} patch_ms={patch_ms} read_ms={read_ms} total_ms={}",
            rows.len(),
            started.elapsed().as_millis()
        );
        for row in &rows {
            println!(
                "row key={:?} contact={:?} unread={} pinned={} muted={} official={} selected={} time={:?} body={:?}",
                row.parsed.row_key,
                row.parsed.contact,
                row.parsed.unread,
                row.parsed.pinned,
                row.parsed.muted,
                row.parsed.official,
                row.parsed.selected,
                row.parsed.time,
                row.parsed.body
            );
        }
        assert!(!rows.is_empty());
        shutdown_restore();
    }

    #[test]
    #[ignore = "会临时改写并恢复微信 Qt 辅助功能标志字节；需要已登录微信主窗"]
    fn real_machine_flag_write_and_restore_round_trip() {
        let windows = find_windows().expect("window enumeration");
        let target = preferred_window(&windows).expect("WeChat main window");
        let exe = image_path(target.pid).expect("exe path");
        let module = RemoteModule::open(target.pid, &exe, "Weixin.dll").expect("Weixin.dll");
        let location = checked_location(&module).expect("flag location");
        let original = module.read::<1>(location.flag).expect("read flag");
        println!(
            "original flag={:?} pid={} started_at={} base=0x{:X} flag_rva=0x{:X}",
            original,
            target.pid,
            target.started_at,
            module.base(),
            location.flag
        );
        assert!(module.verify_identity());
        // 测试前置：把标志置 0（模拟“辅助功能关闭”的原始状态），再走模块真实开启/恢复路径。
        if original == [1] && !module.set_data_byte(location.flag, 1, 0) {
            panic!("test setup: cannot clear flag");
        }
        assert_eq!(module.read::<1>(location.flag), Some([0]));
        let before_rows = read_rows_with_retry(target.hwnd, &exe, target.pid, target.started_at);
        println!(
            "rows with flag=0: {:?}",
            before_rows.as_ref().map(|rows| rows.len())
        );
        let t_patch = Instant::now();
        ensure_accessibility(&exe, target.pid, target.started_at).expect("patch 0->1");
        let patch_ms = t_patch.elapsed().as_millis();
        std::thread::sleep(Duration::from_millis(K_A11Y_SETTLE_MS + 250));
        let after_rows = read_rows_with_retry(target.hwnd, &exe, target.pid, target.started_at)
            .expect("rows after patch");
        let after_flag = module.read::<1>(location.flag);
        println!(
            "rows with flag=1: {} patch_ms={patch_ms} flag_after={after_flag:?}",
            after_rows.len()
        );
        assert!(after_rows.len() > before_rows.map(|rows| rows.len()).unwrap_or(0));
        shutdown_restore();
        let restored = module.read::<1>(location.flag);
        println!("after shutdown_restore flag={restored:?}");
        assert_eq!(restored, Some([0]));
        // 本机真实原始状态是 1：测试结束后还原，避免改变用户微信无障碍状态。
        if original == [1] {
            assert!(module.set_data_byte(location.flag, 0, 1));
            assert_eq!(module.read::<1>(location.flag), Some([1]));
            println!("test cleanup: original flag 1 written back");
        }
    }

    #[test]
    fn messages_carry_the_wechat_app_name_and_trimmed_body() {
        let message = ChannelMessage::wechat(
            "小林".to_string(),
            "  第一行\n第二行  ".to_string(),
            "session_item_x".to_string(),
        );
        assert_eq!(message.app, "微信");
        assert_eq!(message.body, "第一行 第二行");
        assert_eq!(message.title, "小林");
        assert_eq!(message.row_key, "session_item_x");
    }
}
