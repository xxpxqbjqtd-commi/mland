//! 通知监听（v0.5 新增）：WinRT `UserNotificationListener` → 灵动岛「消息」tab 数据源。
//!
//! # 探针结论（真机实测，详见 `verify/v050-notify/PROBE.md`）
//! - 本机 Windows 11 26H2（build 26320）：**未打包 Win32 进程、Medium 完整性、无 package identity
//!   也能用**：`Current()` OK、`RequestAccessAsync()` → `Allowed(1)`、`GetNotificationsAsync(Toast)`
//!   返回真实通知（20–36 条实测）；`AppInfo` 与标题/正文都可读。
//! - **低完整性（Low IL）进程一律 `Denied`**：DSH 沙箱把 `default-workspace` 里的文件标成
//!   `Mandatory Label\Low Mandatory Level`，因此 `cargo` 在工程目录里产出的 exe 直接启动时进程是
//!   Low IL → `GetAccessStatus()=Denied`、`GetNotificationsAsync` 报 `E_ACCESSDENIED`。
//!   **这不是 bug**：真机测试必须把 exe 拷到工作区外（如 `%LOCALAPPDATA%\MLand\`、`C:\Windows\Temp\`）
//!   或让 `CARGO_TARGET_DIR` 指向工作区外，否则永远拿不到通知权限。
//! - `NotificationChanged` 事件对未打包进程不可用（订阅失败 `HRESULT(0x80070490)`）→ **只能轮询**。
//! - `UserNotification.Visual` 属性不存在；文本走 `n.Notification()?.Visual()?.Bindings()`
//!   → `GetTextElements()`（`[0]`=标题，`[1..]`=正文）。没有 `NotificationReader`，也不需要手写 XML。
//! - `GetNotificationsAsync` 单次 ≈20ms 固定 + 2.5ms/条（20 条 ≈70ms）；worker 500ms 轮询时，
//!   实测新 toast **0.27–0.44s** 内可读到。
//! - 列表 = "操作中心当前内容"，用户清除后消失 → 增量必须按通知 `Id` 记住已见集合。
//!
//! # 线程模型（轮询间隔门控，v0.6.8）
//! - **worker 线程**（`mland-notify`）：懒初始化 `Current()` + `RequestAccessAsync()`（**只请求一次**），
//!   失败按 2/4/8/16s 指数退避；启动时做**一次**基线（建"已见 Id"集合 + 用最新 5 条填缓存，不向 UI
//!   投旧通知），之后按 [`NotificationController::set_poll_interval_ms`] 给的间隔轮询：
//!   - `Some(500)`：「消息」tab 可见（前台，v0.6.7 原行为）；
//!   - `Some(2000)`：v0.6.8 自动弹出开启 + 岛收起且可见（后台检测）；
//!   - `None`：暂停（worker 阻塞在 `Condvar` 上，**CPU ≈ 0**；默认）。
//!
//!   间隔变化会立刻唤醒 worker（`Some` → 立即轮询一次；`None` → 立刻停）；新通知按 Id 去重
//!   **之后**才解析文本/构造 [`Notice`]（不重复解析历史通知）。
//! - **UI 线程**：只调 [`NotificationController::try_take`]（纯 `try_recv`，非阻塞）、
//!   [`NotificationController::recent`]（读缓存快照）、
//!   [`NotificationController::set_poll_interval_ms`]（写一个 `Option<u64>` + 唤醒 worker），
//!   绝不做 WinRT 调用。
//!
//! # 失败策略
//! 无权限 / 未授权 / 调用失败 → 返回空（`try_take` → `None`、`recent` → 空）+ **限频日志**
//! （状态变化才打，同一错误 ≥60s 一次）+ 退避重试；worker 永不 panic、绝不阻塞 UI。

#![allow(dead_code)]

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows::Foundation::DateTime;
use windows::UI::Notifications::Management::{
    UserNotificationListener, UserNotificationListenerAccessStatus,
};
use windows::UI::Notifications::{
    NotificationBinding, NotificationKinds, UserNotification,
};

// ------------------------------------------------------------------ 常量

/// 轮询间隔（ms）。500ms：实测新通知 ≤0.6s 内可读到（验收要求 1s 内）。
const K_POLL_MS: u64 = 500;
/// 缓存最近通知条数（超出丢最旧）。
const K_RECENT_MAX: usize = 5;
/// 初始化失败退避：2s、4s、8s、16s（封顶 16s）。
const K_INIT_BACKOFF_BASE_MS: u64 = 2_000;
const K_INIT_BACKOFF_MAX_MS: u64 = 16_000;
/// 单次 `GetNotificationsAsync` 等待上限（超时按这轮失败处理，下轮再试）。
const K_POLL_TIMEOUT_MS: u64 = 2_000;
/// 同一错误/状态日志的最小间隔（限频）。
const K_LOG_REPEAT_MS: u64 = 60_000;
/// 1601-01-01（WinRT `DateTime` 基准）→ 1970-01-01 相差的 100ns 数。
const K_1601_TO_1970_100NS: i64 = 116_444_736_000_000_000;

/// 轮询间隔门控共享状态：`(Option<间隔ms>, Condvar)`。`set_poll_interval_ms` 写 + 唤醒 worker。
/// `None` = 暂停（worker 阻塞等），`Some(ms)` = 每 ms 轮询一次（变化立即唤醒并轮询一次）。
type PollGate = Arc<(Mutex<Option<u64>>, Condvar)>;

// ------------------------------------------------------------------ 异步等待（超时 + Cancel）

/// 等待 WinRT 异步操作的结果：**任何情况都不会无限阻塞**。
///
/// 为什么用宏而不是函数：`windows 0.61` 把 `IAsyncOperation` 移到了 `windows-future` crate，
/// `windows::Foundation` 里既没有 `IAsyncOperation` 也没有 `AsyncStatus`（要命名类型就得改依赖）。
/// 宏在调用点对推断出来的具体类型调 `Status()/GetResults()/Cancel()`，不需要写类型名。
/// 轮询 + 1ms 睡眠，不阻塞在 `.get()` 上（后者无超时，`media.rs` 有过卡死 UI 的教训）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpWaitErr {
    Timeout,
    Canceled,
    Failed,
}

macro_rules! wait_op {
    ($op:expr, $timeout_ms:expr) => {{
        let op = $op;
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_millis(($timeout_ms) as u64);
        loop {
            // 0=Started 1=Completed 2=Canceled 3=Error
            let status = op.Status().map(|s| s.0).unwrap_or(3);
            if status == 1 {
                break op.GetResults().map_err(|_| OpWaitErr::Failed);
            }
            if status == 2 {
                break Err(OpWaitErr::Canceled);
            }
            if status == 3 {
                break Err(OpWaitErr::Failed);
            }
            if std::time::Instant::now() >= deadline {
                let _ = op.Cancel();
                break Err(OpWaitErr::Timeout);
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }};
}

// ------------------------------------------------------------------ 数据

/// 一条通知（面板「消息」tab 展示用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    /// 应用显示名（`AppInfo.DisplayInfo.DisplayName`；空则回退 AUMID 最后一段）。
    pub app: String,
    /// v0.6.9：应用 AUMID（`AppInfo.AppUserModelId`，点击跳转的激活主键）。
    pub aumid: String,
    /// 标题：通知 binding 的第 1 个 text 元素。
    pub title: String,
    /// 正文：第 2 个及之后的 text 元素，用空格连接（可能为空）。
    pub body: String,
    /// v0.6.9：系统通知 Id（`UserNotification.Id`，日志/去重用；激活匹配用文本+时间）。
    pub notify_id: u32,
    /// 通知到达时间（Unix 毫秒；读不到时用读取时刻代替）。
    pub time_ms: u64,
    /// v0.6.13：独立消息通道来源的行 key（`Some` = 通道消息；`None` = 系统通知）。仅内存字段。
    pub channel_row_key: Option<String>,
    /// v0.7.2：QQ 通知 payload 里的 launch URL（`ntqq-notification://…`；点击时直达会话）。
    pub launch_url: Option<String>,
}

/// v0.13.0：把 `NotificationController::recent()` 的系统历史**合并**进已到列表。
///
/// 旧实现是 `self.notices = recent` 整表替换：冷启动后先到的推送/通道消息会在首次进入消息 tab
/// （或自动弹出触发回填）时被系统历史覆盖丢失。现在：
/// - 已有行（推送 `aumid=mland.push` / 通道消息 / 先到的系统通知）**保留**；
/// - `recent` 里的系统通知按 `notify_id`（非 0）或 `aumid+title ±10s` 去重后追加；
/// - 推送行不参与去重匹配（推送可自定义 app/title，不应吞掉真实系统通知）；
/// - 结果按 `time_ms` 降序、截断到 `max` 条。
pub fn merge_recent_into(mut existing: Vec<Notice>, recent: Vec<Notice>, max: usize) -> Vec<Notice> {
    if existing.is_empty() {
        let mut out = recent;
        out.sort_by(|a, b| b.time_ms.cmp(&a.time_ms));
        out.truncate(max);
        return out;
    }
    for r in recent {
        let dup = existing.iter().any(|n| {
            if crate::push::is_push_notice(n) {
                return false;
            }
            (n.notify_id != 0 && n.notify_id == r.notify_id)
                || (n.aumid == r.aumid
                    && n.title == r.title
                    && crate::channels::within_dedupe_window(n.time_ms, r.time_ms))
        });
        if !dup {
            existing.push(r);
        }
    }
    existing.sort_by(|a, b| b.time_ms.cmp(&a.time_ms));
    existing.truncate(max);
    existing
}

/// v0.6.11：移除一条系统通知（QQ 会话跳转成功后 best-effort 调用；失败不影响跳转结果）。
pub fn dismiss_notification(id: u32) -> Result<(), String> {
    use windows::UI::Notifications::Management::UserNotificationListener;
    let listener = UserNotificationListener::Current()
        .map_err(|e| format!("listener hr={:?}", e.code()))?;
    listener
        .RemoveNotification(id)
        .map_err(|e| format!("RemoveNotification hr={:?}", e.code()))
}
/// 通知控制器（worker 线程 + 最近缓存）。
///
/// UI 线程只调 [`Self::try_take`] / [`Self::recent`]，两者都不碰 WinRT、不阻塞。
pub struct NotificationController {
    /// worker → UI 的新通知批次。
    new_notices: Receiver<Vec<Notice>>,
    /// 最近通知缓存（最新在前，最多 [`K_RECENT_MAX`] 条）：worker 写、UI 只读。
    cache: Arc<Mutex<VecDeque<Notice>>>,
    /// 轮询间隔门控（`None` = worker 停轮询，CPU ≈ 0；`Some(ms)` = 按该间隔轮询）。UI 写、worker 等。
    poll: PollGate,
    /// 通知 worker 退出（controller 析构时置 true 并唤醒 worker）。
    shutdown: Arc<AtomicBool>,
}

impl Default for NotificationController {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for NotificationController {
    fn drop(&mut self) {
        // 持锁置位 + notify：避免 worker 在"检查完 shutdown、还没 wait"的窗口里永远睡下去。
        let (lock, cv) = &*self.poll;
        let _guard = match lock.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        self.shutdown.store(true, Ordering::Relaxed);
        cv.notify_all();
    }
}

impl NotificationController {
    /// 创建控制器并启动后台 worker（立即返回，不阻塞；**默认暂停轮询**）。
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<Vec<Notice>>();
        let cache = Arc::new(Mutex::new(VecDeque::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        // 默认暂停：UI 每帧按「消息页可见 / 自动弹出后台」决策后调 set_poll_interval_ms。
        let poll: PollGate = Arc::new((Mutex::new(None), Condvar::new()));
        let worker_cache = cache.clone();
        let worker_poll = poll.clone();
        let worker_shutdown = shutdown.clone();
        let spawned = thread::Builder::new()
            .name("mland-notify".to_string())
            .spawn(move || worker_main(tx, worker_cache, worker_poll, worker_shutdown));
        if let Err(e) = spawned {
            // 线程都起不来（极端情况）→ 退化为"永远空列表"，不崩。
            crate::logline!("notify worker spawn failed: {e}");
        }
        Self {
            new_notices: rx,
            cache,
            poll,
            shutdown,
        }
    }

    /// 非阻塞取**新**通知（增量；自上次调用以来新到的）。
    ///
    /// - 有新通知 → `Some(批量)`（按到达顺序）
    /// - 没有新通知 / worker 不可用（无权限、未启动、已退出）→ `None`
    ///
    /// 纯 `try_recv`，UI 线程调用零阻塞。
    pub fn try_take(&mut self) -> Option<Vec<Notice>> {
        let mut out: Vec<Notice> = Vec::new();
        loop {
            match self.new_notices.try_recv() {
                Ok(batch) => out.extend(batch),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
        if out.is_empty() {
            None
        } else {
            Some(out)
        }
    }

    /// 最近通知缓存快照（最新在前，最多 [`K_RECENT_MAX`] 条）；非阻塞。
    ///
    /// 「消息」tab 首次展开/回填用。锁只覆盖一次 `VecDeque` 拷贝（微秒级，不碰 WinRT/IO）。
    pub fn recent(&self) -> Vec<Notice> {
        match self.cache.lock() {
            Ok(guard) => guard.iter().cloned().collect(),
            Err(poisoned) => poisoned.into_inner().iter().cloned().collect(),
        }
    }

    /// 轮询间隔门控：`None` = 暂停（CPU ≈ 0）；`Some(ms)` = 每 ms 拉一次。
    ///
    /// - `Some(500)`：「消息」tab 可见（前台，v0.6.7 原行为）；
    /// - `Some(2000)`：v0.6.8 自动弹出开启 + 岛收起且可见（后台检测）；
    /// - `None`：其余情况（默认，worker 阻塞等）。
    ///
    /// 非阻塞、幂等；状态变化时唤醒 worker：
    /// - `None → Some`：worker 立刻醒并**立即轮询一次**（不等下个周期）；
    /// - `Some → None`：worker 立刻停止轮询、阻塞在 `Condvar` 上；
    /// - `Some(a) → Some(b)`：立刻按新间隔重启一个周期（先立即拉一次）。
    pub fn set_poll_interval_ms(&self, interval: Option<u64>) {
        let interval = interval.map(|ms| ms.max(50)); // 防御：0/极小值变成忙轮询
        let (lock, cv) = &*self.poll;
        let mut guard = match lock.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if *guard == interval {
            return;
        }
        *guard = interval;
        // 任何变化都唤醒：切 Some → 立即轮询；切 None → 立刻停；改间隔 → 按新档重启。
        drop(guard);
        cv.notify_all();
    }

    /// 兼容 v0.5 API：`true` = 「消息」tab 可见（500ms 前台轮询）；`false` = 暂停。
    ///
    /// 等价于 [`Self::set_poll_interval_ms`]`(Some(500))` / `(None)`。
    pub fn set_foreground(&self, on: bool) {
        self.set_poll_interval_ms(if on { Some(K_POLL_MS) } else { None });
    }
}

// ------------------------------------------------------------------ 纯函数（可单测）

/// 应用显示名：DisplayName 优先，空则回退 AUMID 最后一段，再空则 `"通知"`。
fn app_name_from(display_name: &str, aumid: &str) -> String {
    let display = display_name.trim();
    if !display.is_empty() {
        return display.to_string();
    }
    let tail = aumid
        .rsplit(|c| c == '\\' || c == '/' || c == '!')
        .next()
        .unwrap_or("")
        .trim();
    if !tail.is_empty() {
        tail.to_string()
    } else {
        "通知".to_string()
    }
}

/// 用 DisplayName/AUMID + 文本元素构造 [`Notice`]（纯函数，可单测）。
///
/// `texts[0]` = 标题；`texts[1..]` 去空后空格连接 = 正文；全空 → `None`（该条不展示）。
fn build_notice(
    display_name: &str,
    aumid: &str,
    notify_id: u32,
    texts: &[String],
    time_ms: u64,
) -> Option<Notice> {
    let title = texts
        .first()
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let body = texts
        .iter()
        .skip(1)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if title.is_empty() && body.is_empty() {
        return None;
    }
    Some(Notice {
        app: app_name_from(display_name, aumid),
        aumid: aumid.to_string(),
        title,
        body,
        notify_id,
        time_ms,
        channel_row_key: None,
        launch_url: None,
    })
}

/// WinRT `DateTime`（1601-01-01 起 100ns）→ Unix 毫秒（早于 1970 按 0 处理）。
fn datetime_to_unix_ms(dt: DateTime) -> u64 {
    let delta = dt.UniversalTime.saturating_sub(K_1601_TO_1970_100NS);
    if delta <= 0 {
        0
    } else {
        (delta / 10_000) as u64
    }
}

/// 当前 Unix 毫秒（`CreationTime` 读不到时的兜底）。
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 把 `ids` 中没见过的挑出来（原地更新 `seen`）——增量去重的核心（纯函数，可单测）。
fn collect_new_ids(seen: &mut HashSet<u32>, ids: &[u32]) -> Vec<u32> {
    let mut out = Vec::new();
    for &id in ids {
        if seen.insert(id) {
            out.push(id);
        }
    }
    out
}

/// 最近缓存：最新在前，超出 [`K_RECENT_MAX`] 丢最旧（纯函数，可单测）。
fn push_recent(cache: &mut VecDeque<Notice>, notice: Notice) {
    cache.push_front(notice);
    while cache.len() > K_RECENT_MAX {
        cache.pop_back();
    }
}

// ------------------------------------------------------------------ WinRT 读取

/// 初始化 listener：`Current()` + **只请求一次** `RequestAccessAsync()`。
///
/// `requested` 由 worker 持有：第一次调用后置 true，之后只查 `GetAccessStatus()`，
/// 不再重复请求授权（避免反复弹窗/刷状态）。
fn init_listener(requested: &mut bool) -> Result<UserNotificationListener, InitError> {
    let listener = UserNotificationListener::Current()
        .map_err(|e| InitError::Failed(format!("Current hr={:?} {}", e.code(), e.message())))?;
    if !*requested {
        *requested = true;
        let op = listener
            .RequestAccessAsync()
            .map_err(|e| InitError::Failed(format!("RequestAccessAsync hr={:?}", e.code())))?;
        let status = wait_op!(op, 3_000)
            .map_err(|e| InitError::Failed(format!("RequestAccessAsync wait {e:?}")))?;
        if status != UserNotificationListenerAccessStatus::Allowed {
            return Err(InitError::NotAllowed(status.0));
        }
        return Ok(listener);
    }
    match listener.GetAccessStatus() {
        Ok(s) if s == UserNotificationListenerAccessStatus::Allowed => Ok(listener),
        Ok(s) => Err(InitError::NotAllowed(s.0)),
        Err(e) => Err(InitError::Failed(format!("GetAccessStatus hr={:?}", e.code()))),
    }
}

/// listener 初始化失败原因。
enum InitError {
    /// 未授权：`UserNotificationListenerAccessStatus` 的原始 i32（0=Unspecified, 2=Denied）。
    NotAllowed(i32),
    Failed(String),
}

/// 拉一次通知列表（只做 WinRT 调用，纯数据）。
fn fetch_list(listener: &UserNotificationListener) -> Result<Vec<UserNotification>, String> {
    let op = listener
        .GetNotificationsAsync(NotificationKinds::Toast)
        .map_err(|e| format!("GetNotificationsAsync hr={:?}", e.code()))?;
    let list = wait_op!(op, K_POLL_TIMEOUT_MS).map_err(|e| format!("wait {e:?}"))?;
    let count = list.Size().unwrap_or(0);
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        if let Ok(n) = list.GetAt(i) {
            out.push(n);
        }
    }
    Ok(out)
}

/// 从一条 `UserNotification` 里取文本元素：优先 `ToastGeneric` binding，否则第一个。
fn notification_texts(n: &UserNotification) -> Vec<String> {
    let mut texts = Vec::new();
    let Ok(notif) = n.Notification() else {
        return texts;
    };
    let Ok(visual) = notif.Visual() else {
        return texts;
    };
    let Ok(bindings) = visual.Bindings() else {
        return texts;
    };
    let Ok(count) = bindings.Size() else {
        return texts;
    };
    let mut chosen: Option<NotificationBinding> = None;
    for i in 0..count {
        let Ok(binding) = bindings.GetAt(i) else {
            continue;
        };
        let is_generic = binding
            .Template()
            .map(|t| t.to_string_lossy() == "ToastGeneric")
            .unwrap_or(false);
        if is_generic {
            chosen = Some(binding);
            break;
        }
        if chosen.is_none() {
            chosen = Some(binding);
        }
    }
    let Some(binding) = chosen else {
        return texts;
    };
    let Ok(elements) = binding.GetTextElements() else {
        return texts;
    };
    let Ok(count) = elements.Size() else {
        return texts;
    };
    for i in 0..count {
        if let Ok(el) = elements.GetAt(i) {
            if let Ok(text) = el.Text() {
                texts.push(text.to_string_lossy());
            }
        }
    }
    texts
}

/// v0.7.3：通知驱动通道识别的应用类型（QQ / 微信，其它应用仍走主通知 worker）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotifyApp {
    Qq,
    WeChat,
}

/// AUMID → 通知驱动通道应用。排除 DSH 自身，避免误识别；其余未知应用返回 None。
pub fn classify_notification_aumid(aumid: &str) -> Option<NotifyApp> {
    let a = aumid.trim().to_ascii_lowercase();
    if a.is_empty() || a.contains("deepseek") || a.starts_with("dsh") || a.contains(".dsh") {
        return None;
    }
    if a == "qq" {
        return Some(NotifyApp::Qq);
    }
    if a.contains("wechat") || a.contains("weixin") || aumid.contains("微信") {
        return Some(NotifyApp::WeChat);
    }
    None
}

/// v0.7.3：独立通知轮询的一轮结果（不跳过 QQ/微信，由 `qq_notify` 分类使用）。
#[derive(Clone, Debug)]
pub struct NotifyItem {
    pub id: u32,
    pub aumid: String,
    pub title: String,
    pub body: String,
}

/// v0.7.3：独立拉一轮通知（供通知驱动通道线程；不受 auto-pop 门控影响）。
/// 返回全部可用通知（含 aumid），调用方按 [`classify_notification_aumid`] 过滤。
pub fn notify_items_once() -> Result<Vec<NotifyItem>, String> {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_MULTITHREADED,
        );
    }
    let mut requested = false;
    let listener = init_listener(&mut requested).map_err(|e| match e {
        InitError::NotAllowed(v) => format!("not-allowed({v})"),
        InitError::Failed(s) => format!("failed({s})"),
    })?;
    let list = fetch_list(&listener)?;
    let mut out = Vec::new();
    for n in &list {
        let Ok(app) = n.AppInfo() else { continue };
        let aumid = app
            .AppUserModelId()
            .map(|s| s.to_string_lossy())
            .unwrap_or_default();
        if aumid.is_empty() {
            continue;
        }
        let id = n.Id().unwrap_or(0);
        if id == 0 {
            continue;
        }
        let texts = notification_texts(n);
        if texts.is_empty() {
            continue;
        }
        out.push(NotifyItem {
            id,
            aumid,
            title: texts[0].clone(),
            body: texts[1..].join(" "),
        });
    }
    Ok(out)
}

/// 一条 `UserNotification` → [`Notice`]（任何字段读不到都降级，不失败整条列表）。
fn notice_from_user_notification(n: &UserNotification, now: u64) -> Option<Notice> {
    let time_ms = n.CreationTime().map(datetime_to_unix_ms).unwrap_or(now);
    let mut display = String::new();
    let mut aumid = String::new();
    if let Ok(app) = n.AppInfo() {
        if let Ok(id) = app.AppUserModelId() {
            aumid = id.to_string_lossy();
        }
        if let Ok(info) = app.DisplayInfo() {
            if let Ok(name) = info.DisplayName() {
                display = name.to_string_lossy();
            }
        }
    }
    let texts = notification_texts(n);
    let notify_id = n.Id().unwrap_or(0);
    // v0.7.3：QQ/微信通知改由通知驱动通道（带 launch URL）独立轮询，这里跳过避免重复 ingest。
    if classify_notification_aumid(&aumid).is_some() {
        return None;
    }
    build_notice(&display, &aumid, notify_id, &texts, time_ms)
}

// ------------------------------------------------------------------ worker

/// 可中断睡眠（分片检查 shutdown，保证 controller 析构后 worker 能及时退出）。
fn sleep_interruptible(shutdown: &AtomicBool, ms: u64) {
    let deadline = Instant::now() + Duration::from_millis(ms);
    loop {
        if shutdown.load(Ordering::Relaxed) {
            return;
        }
        let now = Instant::now();
        if now >= deadline {
            return;
        }
        thread::sleep((deadline - now).min(Duration::from_millis(50)));
    }
}

/// 限频日志：同一 key 的变化立刻打，重复错误至少间隔 [`K_LOG_REPEAT_MS`]。
fn log_throttled(last: &mut Option<(String, Instant)>, key: &str, msg: &str) {
    let now = Instant::now();
    let due = match last {
        Some((k, t)) => k != key || now.duration_since(*t) >= Duration::from_millis(K_LOG_REPEAT_MS),
        None => true,
    };
    if due {
        crate::logline!("{msg}");
        *last = Some((key.to_string(), now));
    }
}

/// 等待轮询档位变成 `Some(ms)`（`None` = 暂停：阻塞等，CPU ≈ 0）。
///
/// 返回 `None` = 该退出；返回 `Some(ms)` = 外层应按该间隔轮询（并**立即**拉一次）。
/// 5s 超时只是兜底（`Drop` 会持锁 notify，正常立刻醒）；持锁检查 `shutdown` 避免丢唤醒。
fn wait_poll_interval(poll: &PollGate, shutdown: &AtomicBool) -> Option<u64> {
    let (lock, cv) = &**poll;
    let mut guard = match lock.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    loop {
        if shutdown.load(Ordering::Relaxed) {
            return None;
        }
        if let Some(ms) = *guard {
            return Some(ms);
        }
        guard = match cv.wait_timeout(guard, Duration::from_secs(5)) {
            Ok((g, _)) => g,
            Err(poisoned) => poisoned.into_inner().0,
        };
    }
}

/// 一个轮询周期内等待 `ms`；期间档位变化（暂停 / 改间隔）/ 退出都会立刻唤醒。
///
/// 返回 false = 该退出；返回 true 时外层重新读档位：暂停 → 去 `wait_poll_interval` 阻塞等待；
/// 新档位 → 立即轮询一次（`Some` 切换语义 = 「切档立即拉一次」）。
fn wait_poll_tick(poll: &PollGate, shutdown: &AtomicBool, ms: u64) -> bool {
    let (lock, cv) = &**poll;
    let deadline = Instant::now() + Duration::from_millis(ms);
    let mut guard = match lock.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    loop {
        if shutdown.load(Ordering::Relaxed) {
            return false;
        }
        match *guard {
            // 暂停了：外层会去 wait_poll_interval 阻塞（不在这里多拉一次）。
            None => return true,
            // 档位变了：立刻结束本周期 → 外层按新档位立即拉一次。
            Some(cur) if cur != ms => return true,
            _ => {}
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        guard = match cv.wait_timeout(guard, deadline - now) {
            Ok((g, _)) => g,
            Err(poisoned) => poisoned.into_inner().0,
        };
    }
}

/// 首次基线：建"已见 Id"集合 + 用最新 5 条填缓存（**不**向 UI 投历史通知）。
fn seed_baseline(
    list: &[UserNotification],
    seen: &mut HashSet<u32>,
    cache: &Arc<Mutex<VecDeque<Notice>>>,
) {
    for n in list {
        if let Ok(id) = n.Id() {
            seen.insert(id);
        }
    }
    let mut seeded: VecDeque<Notice> = VecDeque::new();
    // 列表 oldest→newest；从最新往回填，缓存保持"最新在前"。
    for n in list.iter().rev() {
        if seeded.len() >= K_RECENT_MAX {
            break;
        }
        if let Some(notice) = notice_from_user_notification(n, now_ms()) {
            push_recent(&mut seeded, notice);
        }
    }
    let cached = seeded.len();
    if let Ok(mut guard) = cache.lock() {
        *guard = seeded;
    }
    crate::logline!("notify baseline count={} cached={cached}", list.len());
}

/// 增量：**只在按 Id 去重之后**才解析文本/构造 [`Notice`]（避免每轮解析全部历史通知）。
///
/// 返回 false = UI receiver 已断开，worker 该退出。
fn dispatch_new(
    list: &[UserNotification],
    seen: &mut HashSet<u32>,
    cache: &Arc<Mutex<VecDeque<Notice>>>,
    tx: &Sender<Vec<Notice>>,
) -> bool {
    // 第一步：只取 Id（便宜），去重；本批没新 Id 直接返回，不做任何文本解析。
    let ids: Vec<u32> = list.iter().filter_map(|n| n.Id().ok()).collect();
    let new_ids = collect_new_ids(seen, &ids);
    if new_ids.is_empty() {
        return true;
    }
    // 第二步：只对新的那几条解析文本/构造 Notice。
    let now = now_ms();
    let mut batch: Vec<Notice> = Vec::with_capacity(new_ids.len());
    for n in list {
        let Ok(id) = n.Id() else {
            continue;
        };
        if !new_ids.contains(&id) {
            continue;
        }
        if let Some(notice) = notice_from_user_notification(n, now) {
            batch.push(notice);
        }
    }
    if batch.is_empty() {
        return true;
    }
    if let Ok(mut guard) = cache.lock() {
        for notice in &batch {
            push_recent(&mut guard, notice.clone());
        }
    }
    crate::logline!(
        "notify new count={} first='{}' last='{}'",
        batch.len(),
        batch.first().map(|n| n.title.as_str()).unwrap_or(""),
        batch.last().map(|n| n.title.as_str()).unwrap_or("")
    );
    tx.send(batch).is_ok()
}

/// worker 阶段：初始化 → 一次性基线 → 前台门控轮询。
enum Phase {
    Init,
    Baseline,
    Gated,
}

fn worker_main(
    tx: Sender<Vec<Notice>>,
    cache: Arc<Mutex<VecDeque<Notice>>>,
    poll: PollGate,
    shutdown: Arc<AtomicBool>,
) {
    crate::logline!(
        "notify worker start (interval-gated: foreground={K_POLL_MS}ms / background 可配 / None=paused, recent_max={K_RECENT_MAX})"
    );
    let mut phase = Phase::Init;
    let mut listener: Option<UserNotificationListener> = None;
    let mut requested = false;
    let mut backoff_ms = K_INIT_BACKOFF_BASE_MS;
    let mut last_log: Option<(String, Instant)> = None;
    let mut seen: HashSet<u32> = HashSet::new();
    let mut failures: u32 = 0;

    while !shutdown.load(Ordering::Relaxed) {
        match phase {
            // 1) 初始化：Current() + RequestAccessAsync()（只请求一次）；失败退避。
            Phase::Init => match init_listener(&mut requested) {
                Ok(l) => {
                    crate::logline!("notify listener ready");
                    listener = Some(l);
                    backoff_ms = K_INIT_BACKOFF_BASE_MS;
                    last_log = None;
                    failures = 0;
                    seen.clear();
                    phase = Phase::Baseline;
                }
                Err(InitError::NotAllowed(status)) => {
                    log_throttled(
                        &mut last_log,
                        "not-allowed",
                        &format!(
                            "notify listener not allowed (status={status}) — 通知访问未授权；\
                             空列表，{backoff_ms}ms 后重试"
                        ),
                    );
                    sleep_interruptible(&shutdown, backoff_ms);
                    backoff_ms = (backoff_ms * 2).min(K_INIT_BACKOFF_MAX_MS);
                }
                Err(InitError::Failed(msg)) => {
                    log_throttled(
                        &mut last_log,
                        "init-failed",
                        &format!("notify listener init failed: {msg}（{backoff_ms}ms 后重试）"),
                    );
                    sleep_interruptible(&shutdown, backoff_ms);
                    backoff_ms = (backoff_ms * 2).min(K_INIT_BACKOFF_MAX_MS);
                }
            },

            // 2) 一次性基线（后台也做这一次，保证 recent() 首次展开有历史可回填）。
            Phase::Baseline => {
                let Some(l) = listener.as_ref() else {
                    phase = Phase::Init;
                    continue;
                };
                match fetch_list(l) {
                    Ok(list) => {
                        seed_baseline(&list, &mut seen, &cache);
                        failures = 0;
                        phase = Phase::Gated;
                    }
                    Err(e) => {
                        failures += 1;
                        log_throttled(
                            &mut last_log,
                            "poll-failed",
                            &format!("notify baseline failed: {e}（第 {failures} 次）"),
                        );
                        if failures >= 3 {
                            listener = None;
                            phase = Phase::Init;
                        } else {
                            sleep_interruptible(&shutdown, K_POLL_MS);
                        }
                    }
                }
            }

            // 3) 档位轮询：None 时阻塞在 Condvar 上（CPU ≈ 0）；切 Some 立即拉一次。
            Phase::Gated => {
                let Some(l) = listener.as_ref() else {
                    phase = Phase::Init;
                    continue;
                };
                // 暂停：不轮询，等 set_poll_interval_ms(Some(..)) / 退出。
                let Some(interval_ms) = wait_poll_interval(&poll, &shutdown) else {
                    break;
                };
                match fetch_list(l) {
                    Ok(list) => {
                        failures = 0;
                        if !dispatch_new(&list, &mut seen, &cache, &tx) {
                            crate::logline!("notify UI receiver dropped, worker exit");
                            return;
                        }
                    }
                    Err(e) => {
                        failures += 1;
                        log_throttled(
                            &mut last_log,
                            "poll-failed",
                            &format!("notify poll failed: {e}（第 {failures} 次）"),
                        );
                        if failures >= 3 {
                            listener = None;
                            phase = Phase::Init;
                        }
                    }
                }
                // 按当前档位等下一轮；档位变化/暂停/退出会立刻唤醒（不空转）。
                if !wait_poll_tick(&poll, &shutdown, interval_ms) {
                    break;
                }
            }
        }
    }
    crate::logline!("notify worker exit");
}

// ------------------------------------------------------------------ 测试

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn app_name_prefers_display_name() {
        assert_eq!(app_name_from("DeepSeek Harness", "DeepSeekHarness.Notify"), "DeepSeek Harness");
        assert_eq!(app_name_from("  ", "DeepSeekHarness.Notify"), "DeepSeekHarness.Notify");
        assert_eq!(
            app_name_from("", "{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\WindowsPowerShell\\v1.0\\powershell.exe"),
            "powershell.exe"
        );
        assert_eq!(app_name_from("", "Pkg_family!AppId"), "AppId");
        assert_eq!(app_name_from("", ""), "通知");
    }

    #[test]
    fn build_notice_maps_fields() {
        let n = build_notice("微信", "WeChat", 42, &texts(&["张三", "你好", "在吗"]), 1700000000000)
            .unwrap();
        assert_eq!(n.app, "微信");
        assert_eq!(n.aumid, "WeChat", "v0.6.9 保留 AUMID 供点击跳转");
        assert_eq!(n.title, "张三");
        assert_eq!(n.body, "你好 在吗");
        assert_eq!(n.notify_id, 42);
        assert_eq!(n.time_ms, 1700000000000);
    }

    #[test]
    fn build_notice_falls_back_to_aumid_tail() {
        let n = build_notice("", "DeepSeekHarness.Notify", 7, &texts(&["任务完成"]), 1).unwrap();
        assert_eq!(n.app, "DeepSeekHarness.Notify");
        assert_eq!(n.aumid, "DeepSeekHarness.Notify");
        assert_eq!(n.title, "任务完成");
        assert_eq!(n.body, "");
    }

    #[test]
    fn build_notice_skips_empty_texts() {
        assert!(build_notice("App", "aumid", 0, &[], 0).is_none());
        assert!(build_notice("App", "aumid", 0, &texts(&["  ", " ", ""]), 0).is_none());
        let n = build_notice("App", "aumid", 0, &texts(&[" 只有标题 "]), 0).unwrap();
        assert_eq!(n.title, "只有标题");
        assert_eq!(n.body, "");
        let n = build_notice("App", "aumid", 0, &texts(&["", "只有正文"]), 0).unwrap();
        assert_eq!(n.title, "");
        assert_eq!(n.body, "只有正文");
    }

    #[test]
    fn datetime_to_unix_ms_known_values() {
        // Unix epoch：WinRT DateTime = 1601→1970 的差值。
        assert_eq!(datetime_to_unix_ms(DateTime { UniversalTime: K_1601_TO_1970_100NS }), 0);
        // 2001-09-09T01:46:40Z = 1_000_000_000s = 1_000_000_000_000ms
        // （1 秒 = 10_000_000 个 100ns 单位）
        let dt = DateTime {
            UniversalTime: K_1601_TO_1970_100NS + 1_000_000_000 * 10_000_000,
        };
        assert_eq!(datetime_to_unix_ms(dt), 1_000_000_000_000);
        // 早于 1970 / 异常值按 0。
        assert_eq!(datetime_to_unix_ms(DateTime { UniversalTime: 0 }), 0);
        assert_eq!(datetime_to_unix_ms(DateTime { UniversalTime: -12345 }), 0);
    }

    #[test]
    fn collect_new_ids_dedupes_across_polls() {
        let mut seen = HashSet::new();
        assert_eq!(collect_new_ids(&mut seen, &[1, 2, 2, 3]), vec![1, 2, 3]);
        // 下一轮：1、2、3 已见；4 新；5 新；3 重复。
        assert_eq!(collect_new_ids(&mut seen, &[1, 2, 3, 4, 5, 3]), vec![4, 5]);
        assert!(collect_new_ids(&mut seen, &[]).is_empty());
    }

    #[test]
    fn recent_cache_caps_at_five_newest_first() {
        let mut cache: VecDeque<Notice> = VecDeque::new();
        for i in 0..8u64 {
            push_recent(
                &mut cache,
                Notice {
                    app: "App".into(),
                    aumid: "App.Aumid".into(),
                    title: format!("t{i}"),
                    body: String::new(),
                    notify_id: i as u32,
                    time_ms: i,
                channel_row_key: None,
                    launch_url: None,
                },
            );
        }
        assert_eq!(cache.len(), K_RECENT_MAX);
        // 最新在前，最旧的 3 条被丢掉。
        let titles: Vec<&str> = cache.iter().map(|n| n.title.as_str()).collect();
        assert_eq!(titles, vec!["t7", "t6", "t5", "t4", "t3"]);
    }

    #[test]
    fn recent_cache_keeps_order_within_window() {
        let mut cache: VecDeque<Notice> = VecDeque::new();
        for i in 0..3u64 {
            push_recent(
                &mut cache,
                Notice {
                    app: "App".into(),
                    aumid: "App.Aumid".into(),
                    title: format!("t{i}"),
                    body: String::new(),
                    notify_id: i as u32,
                    time_ms: i,
                channel_row_key: None,
                    launch_url: None,
                },
            );
        }
        let titles: Vec<&str> = cache.iter().map(|n| n.title.as_str()).collect();
        assert_eq!(titles, vec!["t2", "t1", "t0"]);
    }

    /// 真机测试：自发 3 条 toast → 控制器应在 **1s 内**通过 `try_take()` 读到（含 app/title/body/time）。
    ///
    /// # 运行前提（重要）
    /// - 必须 **Medium 完整性**：把测试 exe 拷到 DSH 工作区外（如 `%LOCALAPPDATA%\MLand\`、
    ///   `C:\Windows\Temp\`）再跑，或让 `CARGO_TARGET_DIR` 指向工作区外再 `cargo test`。
    ///   在 `default-workspace` 里构建出的 exe 是 **Low IL → listener 一律 Denied（预期行为，不是 bug）**，
    ///   此时本测试会打印 SKIP 原因并直接返回，不会假通过。
    /// - 自发 toast 借用已注册的 Windows PowerShell AUMID（未打包进程发 toast 需要已注册 AUMID）。
    /// - 结束时会清掉 PowerShell 的 toast 历史（本测试发出的都在这条历史里）。
    ///
    /// 运行：`<拷出的测试 exe> --ignored --nocapture real_notification_roundtrip`
    #[test]
    #[ignore = "真机测试：必须 Medium IL（把 exe 拷到工作区外/或 CARGO_TARGET_DIR 指工作区外）；Low IL 下 Denied 是预期"]
    fn real_notification_roundtrip_within_1s() {
        // 先确认 listener 可用；Low IL / 未授权时给出明确提示并跳过（不假通过）。
        if !listener_allowed_or_skip("real_notification_roundtrip_within_1s") {
            return;
        }

        let mut ctl = NotificationController::new();
        // 前台门控：本测试要轮询，必须先置前台（默认后台=不轮询）。
        ctl.set_foreground(true);
        // 给 worker 时间完成首次列表（建基线）——之后才发 toast，才能测"增量检测"。
        thread::sleep(Duration::from_millis(1_200));

        let stamp = format!(
            "{:x}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos() & 0xffff_ffff)
                .unwrap_or(0)
        );
        let titles: Vec<String> = (0..3).map(|i| format!("MLAND-NOTIFY-{stamp}-{i}")).collect();
        for (i, title) in titles.iter().enumerate() {
            let body = format!("真机通知探针 #{i}");
            if !send_test_toast(title, &body) {
                eprintln!("[notify-real] SKIP: 发测试 toast 失败（需要已注册 AUMID + Medium IL）");
                return;
            }
        }
        let t0 = Instant::now();
        let mut got: Vec<Notice> = Vec::new();
        let mut first_latency: Option<Duration> = None;
        while t0.elapsed() < Duration::from_millis(2_000) {
            if let Some(batch) = ctl.try_take() {
                for notice in batch {
                    if titles.iter().any(|t| t == &notice.title) {
                        if first_latency.is_none() {
                            first_latency = Some(t0.elapsed());
                        }
                        println!(
                            "[notify-real] 读到 app='{}' title='{}' body='{}' time_ms={}",
                            notice.app, notice.title, notice.body, notice.time_ms
                        );
                        got.push(notice);
                    }
                }
            }
            if got.len() >= titles.len() {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }

        let first = first_latency.unwrap_or(Duration::from_secs(99));
        println!(
            "[notify-real] 收到 {}/{} 条，首条延迟 {}ms",
            got.len(),
            titles.len(),
            first.as_millis()
        );
        assert_eq!(
            got.len(),
            titles.len(),
            "应收到全部 {} 条自发通知（实际 {}）",
            titles.len(),
            got.len()
        );
        assert!(
            first <= Duration::from_millis(1_000),
            "首条通知检测耗时 {}ms > 1000ms（轮询间隔 {K_POLL_MS}ms）",
            first.as_millis()
        );
        // recent() 快照里也应包含（「消息」tab 回填用）。
        let recent = ctl.recent();
        assert!(
            recent
                .iter()
                .any(|n| titles.iter().any(|t| t == &n.title)),
            "recent() 应包含新通知，实际 {:?}",
            recent.iter().map(|n| n.title.as_str()).collect::<Vec<_>>()
        );
        assert!(recent.len() <= K_RECENT_MAX, "recent() 最多 {K_RECENT_MAX} 条");

        cleanup_powershell_toasts();
    }

    /// 轮询档位 CPU 验收（真机，前提同 [`real_notification_roundtrip_within_1s`]：Medium IL）。
    ///
    /// 1. **暂停 10s**：`set_poll_interval_ms(None)` → 期望 CPU 增量 ≈ 0（worker 阻塞 Condvar）；
    /// 2. **后台 2s 10s**：`Some(2000)` → v0.6.8 自动弹出检测档位的成本（单核口径 %）；
    /// 3. **前台 500ms 10s**：`Some(500)` → 消息页成本；
    /// 4. 暂停期间到达的通知不会被读；切档后**立即**轮询到（≤1s）。
    #[test]
    #[ignore = "真机测试：需 Medium IL；量轮询档位 CPU（暂停≈0 / 后台2s / 前台500ms）"]
    fn foreground_gating_cpu_profile() {
        if !listener_allowed_or_skip("foreground_gating_cpu_profile") {
            return;
        }
        let mut ctl = NotificationController::new();
        ctl.set_poll_interval_ms(Some(500));
        thread::sleep(Duration::from_millis(1_500)); // 基线 + 稳定轮询

        // 1) 暂停 10s：CPU 增量应 ≈ 0（worker 阻塞在 Condvar，不轮询）。
        ctl.set_poll_interval_ms(None);
        thread::sleep(Duration::from_millis(400)); // 等 worker 做完进行中的一次轮询并停车
        let p0 = process_cpu_ms();
        thread::sleep(Duration::from_secs(10));
        let paused_ms = process_cpu_ms().saturating_sub(p0);
        println!(
            "[notify-poll] 暂停 10s CPU 增量 = {paused_ms}ms（单核口径 {:.2}%）",
            paused_ms as f64 / 100.0
        );

        // 2) 后台 2s 档 10s：v0.6.8 自动弹出检测成本。
        ctl.set_poll_interval_ms(Some(2_000));
        thread::sleep(Duration::from_millis(400));
        let b0 = process_cpu_ms();
        thread::sleep(Duration::from_secs(10));
        let bg2_ms = process_cpu_ms().saturating_sub(b0);
        println!(
            "[notify-poll] 后台2s 10s CPU 增量 = {bg2_ms}ms（单核口径 {:.2}%）",
            bg2_ms as f64 / 100.0
        );

        // 3) 前台 500ms 档 10s：消息页成本。
        ctl.set_poll_interval_ms(Some(500));
        thread::sleep(Duration::from_millis(400));
        let f0 = process_cpu_ms();
        thread::sleep(Duration::from_secs(10));
        let fg_ms = process_cpu_ms().saturating_sub(f0);
        println!(
            "[notify-poll] 前台500ms 10s CPU 增量 = {fg_ms}ms（单核口径 {:.2}%）",
            fg_ms as f64 / 100.0
        );

        assert!(
            paused_ms <= 500,
            "暂停 10s CPU 应 ≈0，实测 {paused_ms}ms（门控失效？）"
        );
        assert!(
            bg2_ms > paused_ms,
            "后台 2s 轮询应有 CPU 成本：bg2={bg2_ms}ms paused={paused_ms}ms"
        );
        assert!(
            fg_ms > bg2_ms,
            "前台 500ms 轮询成本应高于后台 2s：fg={fg_ms}ms bg2={bg2_ms}ms"
        );

        // 4) 暂停期间不读；切档（Some）立即轮询到。
        ctl.set_poll_interval_ms(None);
        thread::sleep(Duration::from_millis(500));
        let stamp = format!(
            "{:x}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos() & 0xffff_ffff)
                .unwrap_or(0)
        );
        let title = format!("MLAND-FG-{stamp}");
        assert!(
            send_test_toast(&title, "poll gating probe"),
            "发测试 toast 失败"
        );
        thread::sleep(Duration::from_millis(1_200));
        let leaked = take_matching(&mut ctl, &[title.clone()]);
        assert!(
            leaked.is_empty(),
            "暂停时不应轮询到新通知（实测收到 {:?}）",
            leaked.iter().map(|n| n.title.as_str()).collect::<Vec<_>>()
        );
        let t0 = Instant::now();
        ctl.set_poll_interval_ms(Some(2_000));
        let mut got = Vec::new();
        while t0.elapsed() < Duration::from_millis(1_000) {
            got.extend(take_matching(&mut ctl, &[title.clone()]));
            if !got.is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        println!(
            "[notify-poll] 切档（Some 2000）后首条通知延迟 = {}ms（应 ≤1s，含立即轮询）",
            t0.elapsed().as_millis()
        );
        assert!(!got.is_empty(), "切档应立即轮询到暂停期间到达的通知");
        assert!(
            t0.elapsed() <= Duration::from_millis(1_000),
            "切档检测 {}ms > 1000ms",
            t0.elapsed().as_millis()
        );
        ctl.set_poll_interval_ms(None);
        cleanup_powershell_toasts();
    }

    /// 真机测试前置：listener 不可用（典型：Low IL）时打印 SKIP 并返回 false。
    fn listener_allowed_or_skip(test_name: &str) -> bool {
        match UserNotificationListener::Current() {
            Ok(l) => match l.GetAccessStatus() {
                Ok(s) if s == UserNotificationListenerAccessStatus::Allowed => true,
                Ok(other) => {
                    eprintln!(
                        "[{test_name}] SKIP: listener access status = {}（非 Allowed）。\n\
                         [{test_name}] 原因可能是本进程是 Low IL（exe 在 DSH 工作区里构建/启动）或用户未授权。\n\
                         [{test_name}] 解决：把测试 exe 拷到工作区外（如 %LOCALAPPDATA%\\MLand\\ 或 C:\\Windows\\Temp\\），\
                         或 CARGO_TARGET_DIR 指到工作区外。Low IL 下 Denied 是预期行为，不是 bug。",
                        other.0
                    );
                    false
                }
                Err(e) => {
                    eprintln!("[{test_name}] SKIP: GetAccessStatus 失败 hr={:?}", e.code());
                    false
                }
            },
            Err(e) => {
                eprintln!("[{test_name}] SKIP: Current() 失败 hr={:?}", e.code());
                false
            }
        }
    }

    /// 从 controller 里只挑出标题匹配的通知（测试辅助）。
    fn take_matching(ctl: &mut NotificationController, titles: &[String]) -> Vec<Notice> {
        let mut out = Vec::new();
        if let Some(batch) = ctl.try_take() {
            for notice in batch {
                if titles.iter().any(|t| t == &notice.title) {
                    out.push(notice);
                }
            }
        }
        out
    }

    /// 本进程累计 CPU 时间（ms，内核 + 用户）。前台门控 CPU 采样用。
    fn process_cpu_ms() -> u64 {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let ok = unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        };
        if ok.is_err() {
            return 0;
        }
        let to_ms = |ft: FILETIME| -> u64 {
            (((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64) / 10_000
        };
        to_ms(kernel) + to_ms(user)
    }

    /// 未打包进程发 toast：借用已注册的 Windows PowerShell AUMID（探针实测可用）。
    const POWERSHELL_AUMID: &str =
        "{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\\WindowsPowerShell\\v1.0\\powershell.exe";

    fn xml_escape(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    fn send_test_toast(title: &str, body: &str) -> bool {
        use windows::core::HSTRING;
        use windows::Data::Xml::Dom::XmlDocument;
        use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};

        let xml = format!(
            "<toast><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual></toast>",
            xml_escape(title),
            xml_escape(body)
        );
        let Ok(doc) = XmlDocument::new() else {
            return false;
        };
        if doc.LoadXml(&HSTRING::from(xml)).is_err() {
            return false;
        }
        let Ok(toast) = ToastNotification::CreateToastNotification(&doc) else {
            return false;
        };
        let Ok(notifier) = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(
            POWERSHELL_AUMID,
        )) else {
            return false;
        };
        notifier.Show(&toast).is_ok()
    }

    fn cleanup_powershell_toasts() {
        use windows::core::HSTRING;
        use windows::UI::Notifications::ToastNotificationManager;

        if let Ok(history) = ToastNotificationManager::History() {
            let _ = history.ClearWithId(&HSTRING::from(POWERSHELL_AUMID));
        }
    }
}
