//! MLand dynamic island —— D3D11 + DirectComposition 原生实现的 Rust 等价重写。
//!
//! 规格来源（逐条照搬，不重新设计）：
//!   island-v3/src/main.cpp      窗口/DComp/swapchain、Desktop Duplication、定时器、
//!                               命中测试、CLI、托盘、日志、dump
//!   island-v3/params/params.h   比例参数模型（→ src/params.rs）
//!   main.cpp 的 HLSL 字符串      原样抽到 src/shader.hlsl（数学一行未改）
//!
//! 单进程，无 WebView2、无 GUI 框架；只用 windows crate 直接调 Win32/D3D11/DXGI/DComp。

#![windows_subsystem = "windows"]

mod capture;
mod wgc_capture;
mod config;
mod crash;
mod content_theme;
mod clipboard;
mod dragout;
mod plugin;
mod plugin_icons;
mod demo;
mod file_pick;
mod fonts;
mod glass;
mod i18n;
mod lyrics;
mod krc_lyrics;
mod lyrics_http;
mod qq_lyrics;
mod netease_lyrics;
mod log_export;
mod media;
mod monitors;
mod notifications;
mod notify_pop;
mod notify_activate;
mod push;
mod uia_click;
mod shell_flash;
mod qq_channel;
mod channels;
mod qq_notify;
mod wechat_channel;
mod media_card;
mod params;
mod liquid_thumb;
mod settings;
mod settings_content;
mod settings_io;
mod settings_shape;
mod settings_ui;
mod spring;
mod spectrum;
mod system_theme;
mod text;
mod todo;
mod todo_input;
mod tray;
mod shortcuts;
mod updater;
mod util;
mod volume;

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, GlobalFree, HANDLE, HGLOBAL, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM, WAIT_OBJECT_0};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::{OleInitialize, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, DROPFILES, HDROP, ShellExecuteW};

use windows::Win32::Graphics::Gdi::{
    EnumDisplaySettingsW, GetMonitorInfoW, DEVMODEW, ENUM_CURRENT_SETTINGS, MONITORINFO,
    MONITORINFOEXW, MonitorFromWindow, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    CancelWaitableTimer, CreateMutexW, CreateWaitableTimerExW, GetCurrentProcess, GetCurrentProcessId,
    OpenProcess, QueryFullProcessImageNameW, ReleaseMutex, SetProcessInformation, SetWaitableTimer,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE, ProcessPowerThrottling,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, ReleaseCapture, SetCapture, VK_ESCAPE, VK_LBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowW, GetCursorPos, GetForegroundWindow,
    GetMessageW, GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindowVisible, KillTimer, LoadCursorW,
    MsgWaitForMultipleObjectsEx,
    PeekMessageW, PostMessageW, PostQuitMessage,
    RegisterClassExW, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    TranslateMessage, GWL_EXSTYLE, HTCLIENT, HTTRANSPARENT, HWND_TOPMOST, IDC_ARROW, IDC_HAND, MSG, MWMO_INPUTAVAILABLE,
    PM_REMOVE, QS_ALLINPUT, SET_WINDOW_POS_FLAGS, SetCursor,
    SHOW_WINDOW_CMD, SW_HIDE, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, WM_DROPFILES,
    WINDOW_EX_STYLE, WNDCLASSEXW, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, WM_QUIT,
};

use capture::Capture;
use wgc_capture::WgcCapture;
use glass::{DebugFlags, Gfx};
use media::MediaController;
use settings::Settings;
use spring::{CLOSE_TUNING, OPEN_TUNING};
use text::{TextContent, TextLayer};
use util::{qpc, qpc_freq, tick64};

// ---------------------------------------------------------------- 常量（与 C++ 版一致）

const K_TIMER_FRAME: usize = 1;
const K_TIMER_HIT: usize = 2;
const K_TIMER_TEXT: usize = 4;
const K_HIT_MS: u32 = 12;
/// task-56：空闲（岛收起/展开不交互）时 hit 定时器降到 50ms（20Hz）。
/// 理由：悬停展开有 400~850ms 窗口（实测 `hover expand after 852ms`），30Hz 的检测粒度最多让
/// 「鼠标刚进入岛」晚 30ms，用户不可能感知；但 12ms→30ms 能省掉约 0.45% 空闲 CPU。
const K_HIT_IDLE_MS: u32 = 50;
/// v0.4：SMTC 媒体轮询两档（展开 500ms / 收起 2s），搭现有 frame_tick 节拍，不新增定时器/线程。
/// 探针实测：一次完整轮询（枚举会话 + 状态 + 进度 + 标题）约 0.3–1.2ms，500ms 一次 CPU 占用可忽略。
const K_MEDIA_POLL_EXPANDED_MS: u64 = 500;
const K_MEDIA_POLL_COLLAPSED_MS: u64 = 2_000;
/// v0.14.0：胶囊频谱可见（或最近有可听音频）时的媒体轮询周期（250ms）。
/// 让「开始/暂停播放 → 条出现/消失」在 ~0.3s 内跟上（SMTC Playing/Paused 变化），
/// 同时只在媒体会话存在（采集已启动）时生效；无媒体时仍是收起 2s 省 CPU。
const K_MEDIA_POLL_SPECTRUM_MS: u64 = 250;
/// v0.14.0：胶囊频谱渲染节拍（30fps；不走用户 120fps 上限，避免条动画白烧 CPU）。
const K_SPECTRUM_FRAME_US: f64 = 33_333.0;
/// v0.5.13 歌词延迟修复：媒体页展开 + 有逐句时间轴歌词 + 播放中 → 轮询提到 **100ms**。
///
/// Apple Music 的 SMTC position 是**整秒量化**且 1~2s 才变一次，100ms 轮询保证：
/// ① 秒边界阶跃被**最迟 100ms** 捕捉到（锚点时刻误差 ≤100ms）；
/// ② `--lyric-trace` 的验收采样（UI 位置 vs SMTC 原始位置）是 10Hz。
/// 只在「用户正看着歌词」这一条件下提频（其余展开 500ms / 收起 2s 不变），10Hz × ~0.5ms ≈ 0.5% 单核。
const K_MEDIA_POLL_LYRICS_MS: u64 = 100;
/// 歌词外推的重锚阈值：预测位置与 SMTC 新值偏差超过它就视为 seek/跳转 → 重锚（允许倒退）。
/// SMTC 是整秒量化（量化余量 ~1s），所以阈值必须 >1s；取 1.5s 既不被量化误触，又能抓住真实 seek。
const K_LYRIC_RESYNC_MS: i64 = 1_500;
/// 歌词驱动重绘的节拍：默认 **30fps**（`--lyric-fps 60` 可提到 60fps）。
///
/// 逐字擦除每帧都在推进，但**玻璃 pass / Present 每帧都要走一遍**（后缓冲内容不保留），
/// 所以歌词帧 = 一次完整 Present：60fps 的 CPU 约为 30fps 的 1.8×，而逐字擦除在 30fps 下已足够平滑。
/// 取 30ms 而不是 33ms：60Hz 帧定时器上 30ms ≈ 每 2 帧一次（正好 30fps），33ms 会滑成每 3 帧一次（20fps）。
const K_LYRIC_REDRAW_GAP_MS: u64 = 30;
/// 滚动动画期间的重绘节拍（60fps）：动画只有 ~140ms，多画几帧换平滑度。
const K_LYRIC_SCROLL_GAP_MS: u64 = 16;
/// 换行滚动动画时长（ms，ease-out cubic）。用户要求 100~180ms。
const K_LYRIC_SCROLL_MS: u64 = 140;
/// v0.4 进度条拖动：按下后移动超过 3 CSS px 才算「拖动」（未移动的单击直接 seek 到点击位置）。
const K_PROGRESS_DRAG_THRESHOLD_CSS: f32 = 3.0;
/// 拖动预览重绘上限（µs，~30Hz）：鼠标事件可达 1000/s，只重画进度块（~0.2–0.3ms/次）。
/// 30Hz × 0.25ms ≈ 0.75% 单核，在「拖动期间 CPU ≤ 展开空闲 +1%」预算内。
const K_PROGRESS_PREVIEW_GAP_US: f64 = 33_000.0;
/// v0.5.1 应用音量滑轨拖动：提交节流（ms，拖动即提交；30ms ≈ 33Hz）。
///
/// `ISimpleAudioVolume::SetMasterVolume` 单次 ~17µs，30ms 一次 ≈ 0.06% 单核；引擎无斜坡、
/// 5~20ms 真实生效（PROBE §4.5）→ 手感等同系统音量合成器。
const K_VOLUME_DRAG_COMMIT_MS: u64 = 30;
/// 音量拖动「已越过拖动阈值」的判定距离（CSS px，与进度条同一口径）。
const K_VOLUME_DRAG_THRESHOLD_CSS: f32 = 3.0;
/// 音量拖动中「值变化 ≥ 此值才提交」——避免同一位置反复唤醒 worker（写入是幂等的，但要省唤醒）。
const K_VOLUME_DRAG_EPS: f32 = 0.005;
/// 「此播放器不支持拖动」提示：总时长 / 淡入 / 淡出（ms）。
const K_SEEK_HINT_MS: u64 = 2_000;
const K_SEEK_HINT_FADE_IN_MS: u64 = 150;
const K_SEEK_HINT_FADE_OUT_MS: u64 = 350;
/// 提示淡入淡出期间的重绘节拍（ms，~30Hz；α 量化进 `CardPartialKey`，只重画进度块）。
const K_SEEK_HINT_GAP_MS: u64 = 33;
// v0.9.2：Toast / 提示文字改由 `src/i18n.rs` 提供（按当前界面语言现取）。
/// 顶部「恢复默认位置」二次确认窗口（ms）：第一次点击进入确认态，3s 内第二次点击执行。
const K_RESET_ARM_MS: u64 = 3_000;
/// 复位/确认 Toast 的显示时长（ms）。
const K_TOAST_MS: u64 = 2_000;
/// 通知列表最多保留的条数（消息页）。
const K_NOTICES_MAX: usize = 30;
/// v0.6.8 验收钩子 `--test-notify-inject` 的默认注入延时（ms）：等 app 初始化/首帧稳定。
const K_TEST_NOTIFY_INJECT_DELAY_MS: u64 = 1_200;
/// seek 之后核对 SMTC 报回 position 的等待窗口 / 容差（验收：前后 position 对比）。
const K_SEEK_VERIFY_MS: u64 = 3_000;
const K_SEEK_VERIFY_TOLERANCE_MS: i64 = 2_000;
/// 抓屏/刷新档位（task-56 最终方案：按可见性分两档，见 `CapTier` 与 `App::poll_capture`）：
/// - FAST 16.67ms（60fps）：悬停 / 展开 / 拖动 / 展开收起动画 / tuck 拉出 / 设置预览 / 托盘菜单
///   —— 用户在看岛内内容，延迟优先（实测展开态玻璃延迟 13ms 量级）。
/// - SLOW 200ms（5fps）：收起且无任何交互 —— 小胶囊（525×53）没人盯着玻璃背景更新，5fps 足够；
///   且 5fps 下每秒只有 5 次 Present → 自激回声帧也只有 ~5/s，回声环被自然压制 → 空闲 CPU ~1%。
///
/// ⚠️ 这不是旧的"UI 状态驱动 bug"：旧版的问题是「收起空闲 5fps，但**展开/悬停时也没及时升 60fps**」。
/// 现在只要进入"用户要看"的状态（光标进入岛 / 展开 / 拖动 / 动画 / 预览），都会**立即**升 60fps
/// 并立刻抓一帧渲染（hit_tick 里 `request_frame_soon`），不依赖 200ms 网格。
const K_CAP_POLL_FAST_MS: f64 = 16.667;
/// 展开但光标不在岛内：task-60b 起与交互态一致 **60fps**（实测 10fps 网格 e2e_present p50 54ms 用户可感）。
/// region copy 后每帧只拷 ~1MB，提帧成本低；降档只由"收起空闲"使用。
const K_CAP_POLL_MEDIUM_MS: f64 = 16.667;
const K_CAP_POLL_SLOW_MS: f64 = 200.0;
/// task-60b：展开/交互态渲染合并间隔（v0.8 起 = 用户帧率上限；见 `App::cap_render_gap_us`）。
/// 背景变化连续时"每帧都渲染"换取内容实时性（用户诉求：不要慢半拍）；收起空闲仍按 IDLE 合并省 CPU。
///
/// task-60e：桌面快照的新鲜度上限（ms）。动画/tuck 开始前若快照超过它，就先刷新内容，
/// 否则动画里会显示"上一个界面"（用户 bug）。120ms 保证内容基本是当前的，同时允许
/// 连续动画（expand→collapse）在 120ms 内复用同一张快照，少付刷新成本。
const K_SNAPSHOT_FRESH_MS: u64 = 350;
/// 非交互档（展开空闲 10fps / 收起 5fps）的渲染合并间隔：10fps。
/// 玻璃背景是静态的，用户读内容时 15fps 背景重绘看不出差别，但能再省 ~1% CPU。
const K_CAP_IDLE_RENDER_GAP_US: f64 = 100_000.0;
/// 抓屏轮询档位（按可见性两档；档位切换在 `App::poll_capture` / `App::hit_tick`）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum CapTier {
    Fast,
    Medium,
    Slow,
}

impl CapTier {
    /// 该档位的轮询周期（ms）。
    fn period_ms(self) -> f64 {
        match self {
            CapTier::Fast => K_CAP_POLL_FAST_MS,
            CapTier::Medium => K_CAP_POLL_MEDIUM_MS,
            CapTier::Slow => K_CAP_POLL_SLOW_MS,
        }
    }
    fn fps_label(self) -> &'static str {
        match self {
            CapTier::Fast => "60fps",
            CapTier::Medium => "60fps",
            CapTier::Slow => "5fps",
        }
    }
}
/// SetWaitableTimer 从到期到 frame_tick 真正执行的实测延迟（µs，本机 300~500）。
/// 排下一帧时提前这么多，使 Present 间隔稳定在 16.7ms 而不是 17.1ms。
const K_FRAME_WAKE_LATENCY_US: f64 = 400.0;
/// task-50b：动画 wall 时长目标（用户明确要求「不要加快动画」，保持修复前的观感速度）。
/// 修复前实测 wall：展开 768~796ms、收回 508~520ms —— 那是 16ms WM_TIMER 欠帧把
/// 512ms/352ms 的设计时长拉长的结果。这里**不改缓动、不改帧率**，只把喂给 spring 的时间
/// 均匀放慢：k = spring 落定所需的「模拟毫秒」/ 目标 wall 毫秒。
/// 于是帧率仍 60fps（帧数 = 目标时长/16.7ms），但每帧积分步长按 k 缩小。
/// 想让动画更快/更慢，只改这两个数即可。
/// 数值已按实测标定（目标值 → 实测 wall = 目标 + 首帧/末帧补偿 ~18ms 展开 / ~7ms 收回）：
/// 772 → 实测 ~790ms（旧观感 768~796）；508 → 实测 ~515ms（旧观感 508~520）。
  const K_ANIM_TARGET_OPEN_MS: f64 = 772.0;
  const K_ANIM_TARGET_CLOSE_MS: f64 = 508.0;
  /// v0.20.0：展开/收起 stage 的额外边距（CSS px），给 `OPEN_TUNING` 弹簧过冲留出空间。
  /// 左右对称加宽；底部加高（顶部贴屏幕边固定）。过冲峰值由 `stage_margins_css` 按实际尺寸差计算 + 此 pad。
  const K_STAGE_MARGIN_PAD_CSS: f64 = 12.0;
/// v0.15.0：功能区切 tab 的展开态内高度过渡（两界面长度不同时）。
/// v0.15.1：**对应方向弹簧**——变高用展开弹簧 `OPEN_TUNING`（0.35 / ζ0.80，轻微过冲回弹），
/// 变矮用收起弹簧 `CLOSE_TUNING`（0.28 / ζ0.92，更阻尼利落）；目标墙钟：变高 ~500ms、变矮 ~420ms。
const K_TAB_RESIZE_OPEN_MS: f64 = 500.0;
const K_TAB_RESIZE_CLOSE_MS: f64 = 420.0;
/// 时钟/电量检查节拍：只检查内容是否变化，变了才重绘（内容没变不 Present）。
const K_TEXT_MS: u32 = 1000;
const K_TIMER_DUMP: usize = 5;
/// 托盘图标重试：Explorer 刚启动时 Shell_NotifyIcon 常失败，失败后每 2 秒重试、最多 10 次。
const K_TIMER_TRAY_RETRY: usize = 6;
const K_TRAY_RETRY_MS: u32 = 2000;
const K_TRAY_RETRY_MAX: u32 = 10;
/// 验收钩子 `--apply-collapsed-w`：启动后多久应用第一个值 / 连续值之间的间隔。
const K_HOOK_WIDTH_DELAY_MS: u64 = 1500;
const K_HOOK_WIDTH_STEP_MS: u64 = 500;

// ---- 交互（task-10）----
/// 左键按下后移动超过 4 CSS px 才进入拖拽（防误触）。
const K_DRAG_THRESHOLD_CSS: f32 = 4.0;
/// 距工作区顶 < 6 CSS px 松手 → tuck。
const K_TUCK_EDGE_CSS: f32 = 6.0;
/// tuck 细线态目标尺寸（device px，两侧真胶囊圆头）：比用户参考图 108×8 略细、更长。
const K_TUCK_LINE_W: i32 = 130;
const K_TUCK_LINE_H: i32 = 6;
/// tuck 细线命中区垂直容差（device px）：6px 高太细，命中区上下各放宽这么多。
const K_TUCK_HIT_PAD: i32 = 4;
/// tuck 细线收缩/拉出的动画时长（ms）。240ms 让 130×6 的收缩有足够可见的中间帧。
const K_TUCK_ANIM_MS: u64 = 240;
/// **默认值常量**（v0.5.3 起不再作为运行时硬编码）：悬停展开阈值从 `Settings::hover_expand_ms()`
/// 读（默认 `hover_expand_secs = 2`）。保留常量作为兜底/单测基准。
const K_HOVER_EXPAND_MS: i32 = 2_000;
/// **默认值常量**（v0.5.3）：展开后自动收起阈值从 `Settings::auto_collapse_ms()` 读
/// （默认 `auto_collapse_secs = 3`；0 = 移出立即收起）。保留常量作为兜底/单测基准。
const K_LEAVE_COLLAPSE_MS: i32 = 3_000;
/// tuck 细线拉出后，至少停留这么久（ms）才允许悬停展开面板（fly-island `MIN_OPEN_DELAY_MS`：
/// 先滑出、再展开，两步不重叠；用户设置的 `hover_expand_secs` 更大时以设置为准）。
const K_TUCK_HOVER_MIN_OPEN_MS: u64 = 320;
pub const K_PRIME_WAIT_MS: u32 = 50;
pub const K_PRIME_TRIES: i32 = 4;
pub const K_DUP_SUMMARY_MS: u64 = 5_000;
/// 拖动/动画期间的重绘节拍（ms）。16ms → 约 60fps；只有 dirty 时才真正 render。
const K_FRAME_MS: u32 = 16;
/// 两次 Present 的最小间隔（v0.8 起 = present 周期 − 1ms 容差；见 `App::min_render_gap_us`）。
/// 旧实现固定 15ms（约 62fps 限速，避免 125Hz/1000Hz 鼠标带来重绘风暴）；现在跟随帧率上限：
/// 120/无上限档不再被 15ms 门槛卡成 ~60fps；60fps 档 ≈ 15.7ms，与旧行为基本一致。
/// 松手后「强制同步一帧」的最长等待（ms）：桌面在拖动期间变过就立刻拿到最新帧；
/// 没变过则最多等这么久（一次性 8ms，只在松手瞬间）。拖动期间不做任何抓屏。
const K_DRAG_RESUME_WAIT_MS: u32 = 8;
const WM_TRAYICON: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 1;
/// 验收钩子：给岛窗口发 WM_APP+7 → 打开设置窗（用于单例/截图测试，等价于托盘「设置…」）。
const WM_OPEN_SETTINGS: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 7;
/// 岛的窗口类名（窗口创建 + 单实例「窗口层」检测共用）。
const K_WINDOW_CLASS: &str = "MLandIsland";
/// 单实例互斥体名（Local\ = 当前登录会话级）。
const K_MUTEX_NAME: &str = "Local\\MLand.Island";
/// 设置窗窗口类名（settings_ui.rs 里的 `MLandSettings`；只用于 FindWindowW 检测，不改接口）。
const K_SETTINGS_WINDOW_CLASS: &str = "MLandSettings";
/// 设置预览保持时长：最后一次「展开外观参数」变更后 1.5s 自动回收。
const K_PREVIEW_HOLD_MS: u64 = 1500;

/// 只记一次：展开态文字里的版本号来源（验收用）。
static LOGGED_VERSION_UI: AtomicBool = AtomicBool::new(false);

static mut APP: *mut App = std::ptr::null_mut();

/// v0.7.0：单实例互斥体句柄（设备丢失受控自我重启时，spawn 子进程前必须先释放它；
/// 用原子 isize 保存，0 = 未持有）。
static SINGLE_INSTANCE_MUTEX: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
/// v0.27.0：主岛窗口句柄（更新器通过它请求正常 WM_CLOSE 退出后替换 exe）。
static MAIN_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// v0.27.0：更新助手在后台请求当前实例正常退出（走既有 WM_CLOSE 保存/清理路径）。
pub(crate) fn request_update_exit() -> bool {
    let raw = MAIN_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return false;
    }
    unsafe {
        PostMessageW(
            Some(HWND(raw as *mut c_void)),
            windows::Win32::UI::WindowsAndMessaging::WM_CLOSE,
            WPARAM(0),
            LPARAM(0),
        )
        .is_ok()
    }
}

fn store_single_instance_mutex(h: HANDLE) {
    SINGLE_INSTANCE_MUTEX.store(h.0 as isize, std::sync::atomic::Ordering::SeqCst);
}

/// 释放并关闭单实例互斥体（幂等）。自我重启前必须调用，否则子进程会判定「已在运行」。
fn release_single_instance_mutex() {
    let v = SINGLE_INSTANCE_MUTEX.swap(0, std::sync::atomic::Ordering::SeqCst);
    if v != 0 {
        unsafe {
            let h = HANDLE(v as *mut std::ffi::c_void);
            let _ = ReleaseMutex(h);
            let _ = CloseHandle(h);
        }
    }
}

fn app_ptr() -> *mut App {
    unsafe { APP }
}

/// 全局 App 引用（设置窗等模块用；只在消息循环里访问，单线程）。
#[allow(dead_code)] // 角色 B 的内容接线会用到
pub(crate) fn app() -> &'static mut App {
    unsafe { &mut *APP }
}

#[allow(dead_code)] // 角色 B 的内容接线会用到
pub(crate) fn app_settings() -> Settings {
    app().settings.clone()
}

/// 设置窗改完一项后调用：clamp → 存盘 → 热应用（尺寸立即跳变，不做弹簧动画）。
#[allow(dead_code)] // 角色 B 的内容接线会用到
pub(crate) fn apply_settings_from_ui(s: Settings) {
    app().apply_settings_impl(s, true);
}

/// 拖动滑块过程中的预览：同样热应用，但不写盘/不打日志（松手时再走 persist 路径）。
#[allow(dead_code)] // 角色 B 的内容接线会用到
pub(crate) fn apply_settings_preview(s: Settings) {
    app().apply_settings_impl(s, false);
}

/// v0.4.0 设置面板「恢复默认位置」动作入口（settings_content 的 Action 行在**第二次点击确认后**调用）：
/// 把岛移回当前显示器工作区顶部正中 + 写盘 + 立即重排。日志与细节见 App::reset_position_to_default。
pub(crate) fn reset_position_to_default() {
    app().reset_position_to_default();
}

/// `--test-media-fake` 的假媒体快照：持续播放、固定标题/时长（位置由调用方按启动时间算）。
///
/// 用途：歌词逐字擦除/滚动/延迟渲染的**离线确定性 dump**——不依赖外部 SMTC 探针播放器，
/// 也不走封面/歌词网络请求（`poll_media` 里 fake 分支直接返回）。
fn fake_media_state(position_ms: u64, paused: bool) -> media::MediaState {
    media::MediaState {
        available: true,
        app_id: "MLand.FakePlayer.exe".to_string(),
        title: "逐字擦除验收曲目".to_string(),
        artist: "MLand 验收".to_string(),
        album: "v0.5.13".to_string(),
        status: if paused { media::PlayStatus::Paused } else { media::PlayStatus::Playing },
        position_ms,
        duration_ms: 240_000,
        has_thumbnail: false,
        thumb_source: media::ThumbSource::None,
    }
}

/// `--test-lyrics-demo` 的假歌词：8 句、每 4s 一句（含时间戳，synced=true）。
///
/// v0.5.13：默认**词级样例**（每行 3~4 个词，词时长按字数比例分），奇数行带 words、
/// 偶数行只有行级时间轴 → 一次 dump 同时覆盖「词级擦除」和「行级按比例擦除」两条路径。
/// `line_only=true` 时全部退化成行级（验收行级比例擦除）。
///
/// 仅离线验收渲染用；真实歌词由 `lyrics.rs`（LRCLIB）提供，经 `App::lyric_source` 接入。
fn demo_lyrics(line_only: bool) -> lyrics::Lyrics {
    const TEXTS: [&str; 8] = [
        "窗外的风轻轻吹过",
        "把黄昏写进玻璃",
        "我在岛屿的这一侧",
        "听见潮汐的呼吸",
        "灯光落在旧照片",
        "时间慢得像一句叹息",
        "如果此刻能停留",
        "就让旋律替我说话",
    ];
    let lines = TEXTS
        .iter()
        .enumerate()
        .map(|(i, text)| {
            let start = i as u64 * 4_000;
            let end = start + 4_000;
            // 奇数行给词级样例（按下标均分，词内按字数比例分配时间）；偶数行只给行级。
            let words = if !line_only && i % 2 == 0 {
                demo_words(text, start, end)
            } else {
                Vec::new()
            };
            lyrics::LyricLine { start_ms: start, end_ms: end, text: (*text).to_string(), words }
        })
        .collect();
    lyrics::Lyrics { lines, synced: true, source: "demo".to_string() }
}

/// 把一句假歌词切成 3 个字符一段的「词」（模拟逐字时间轴；必须覆盖行内**每一个**字符，
/// 包括空格——渲染侧要求 `Σ词字符数 == 行字符数`，否则会退化行级比例）。
///
/// 时间按字符数比例分配，最后一段 end 补到行尾。
fn demo_words(text: &str, start_ms: u64, end_ms: u64) -> Vec<lyrics::Word> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let mut chunks: Vec<(usize, usize)> = Vec::new();
    let mut from = 0usize;
    while from < chars.len() {
        let to = (from + 3).min(chars.len());
        chunks.push((from, to));
        from = to;
    }
    let total_chars = chars.len() as u64;
    let span = end_ms.saturating_sub(start_ms).max(1);
    let mut used = 0u64;
    let n = chunks.len();
    chunks
        .iter()
        .enumerate()
        .map(|(i, (from, to))| {
            let wc = (*to - *from) as u64;
            let w_start = start_ms + span * used / total_chars.max(1);
            used += wc;
            let w_end = if i + 1 == n { end_ms } else { start_ms + span * used / total_chars.max(1) };
            lyrics::Word {
                start_ms: w_start,
                end_ms: w_end.max(w_start),
                text: chars[*from..*to].iter().collect(),
            }
        })
        .collect()
}

/// 渲染用的一行结束毫秒：优先 `LyricLine::end_ms`；缺失/非法时用下一行 start（末行 +8s 兜底）。
fn render_line_end(line: &lyrics::LyricLine, next: Option<&lyrics::LyricLine>) -> u64 {
    if line.end_ms > line.start_ms {
        return line.end_ms;
    }
    next.map(|n| n.start_ms.max(line.start_ms))
        .unwrap_or_else(|| line.start_ms.saturating_add(8_000))
}

/// 把歌词数据转成渲染视图（v0.5.13）。
///
/// 两段式构建：先把每行的词转成 `LyricRenderWord` 存进 `words_buf`，再建引用这些词的
/// `LyricRenderLine`（避免自引用结构；线条目数量很小，每帧分配可忽略）。
fn build_lyric_view<'a>(
    src: &'a lyrics::Lyrics,
    words_buf: &'a mut Vec<Vec<media_card::LyricRenderWord<'a>>>,
) -> Vec<media_card::LyricRenderLine<'a>> {
    words_buf.clear();
    words_buf.reserve(src.lines.len());
    for line in &src.lines {
        let mut ws: Vec<media_card::LyricRenderWord<'a>> = Vec::with_capacity(line.words.len());
        for w in &line.words {
            ws.push(media_card::LyricRenderWord {
                start_ms: w.start_ms,
                end_ms: w.end_ms,
                text: &w.text,
            });
        }
        words_buf.push(ws);
    }
    src.lines
        .iter()
        .enumerate()
        .map(|(i, line)| media_card::LyricRenderLine {
            start_ms: line.start_ms,
            end_ms: render_line_end(line, src.lines.get(i + 1)),
            text: &line.text,
            words: words_buf[i].as_slice(),
        })
        .collect()
}

/// 当前 unix 毫秒（消息列表的相对时间格式化用）。
/// v0.5.11：把设备像素 patch 夹进面板（采样纹理 = 窗口区域；空闲时窗口=面板）。
fn clamp_patch(p: [u32; 4], max_w: u32, max_h: u32) -> Option<[u32; 4]> {
    let [x, y, w, h] = p;
    if w == 0 || h == 0 || max_w == 0 || max_h == 0 {
        return None;
    }
    let w = w.min(max_w);
    let h = h.min(max_h);
    let x = x.min(max_w - w);
    let y = y.min(max_h - h);
    Some([x, y, w, h])
}

/// v0.5.11：深色玻璃（dark tone）会把背景压暗，固定白字（与 v0.5.10 逐像素一致）；
/// 通透玻璃（clear tone）才按采样自适应。纯函数，便于单测。
fn effective_theme_decision(
    dark_tone: bool,
    raw: content_theme::ThemeDecision,
) -> content_theme::ThemeDecision {
    if dark_tone {
        content_theme::ThemeDecision::WHITE
    } else {
        raw
    }
}

fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------- v0.26.2 展开期「出现即可点」

/// 玻璃 squircle 可见性判定容差（device px）：文字层合成用 `smoothstep(1.8, -0.6, d)`，
/// `d < 1.8` 即有任何可见像素。命中取 `d <= 0.75`（约 40% 可见），避免点到几乎透明的外沿，
/// 又能覆盖刚被玻璃揭示出来的边缘控件。
const K_GLASS_HIT_EPS: f32 = 0.75;

/// 当前帧玻璃轮廓（client 设备像素，与 render 的 `glass_clip_rect_dip` / `glass_radius_dip` /
/// `glass_shape_n` 同源）：[x, y, w, h, radius, n]。用于 `WM_NCHITTEST` 与内容命中遮罩。
#[derive(Clone, Copy, Debug, PartialEq)]
struct GlassMask {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    n: f32,
}

impl GlassMask {
    /// 与 `text.rs` `TEXT_QUAD_HLSL` / `shader.hlsl` 同一个 sdSquircle（负 = 轮廓内）。
    fn sdf_dev(&self, cx: f32, cy: f32) -> f32 {
        let hsx = self.w * 0.5;
        let hsy = self.h * 0.5;
        let r = self.radius.max(0.0);
        let n = self.n.max(2.0);
        let px = (cx - (self.x + hsx)).abs();
        let py = (cy - (self.y + hsy)).abs();
        let qx = px - (hsx - r);
        let qy = py - (hsy - r);
        if qx <= 0.0 && qy <= 0.0 {
            qx.max(qy) - r
        } else if qx <= 0.0 {
            qy - r
        } else if qy <= 0.0 {
            qx - r
        } else {
            (qx.abs().powf(n) + qy.abs().powf(n)).powf(1.0 / n) - r
        }
    }

    fn hit_dev(&self, cx: f32, cy: f32) -> bool {
        self.sdf_dev(cx, cy) <= K_GLASS_HIT_EPS
    }
}

/// 文字层在窗口 client（设备像素）中的原点：必须与 render 的 `text.set_composite_offset(...)` +
/// `text.draw(draw_w, draw_h)` + `LayerAnchor::Center`（动画期）完全同源。
///
/// - 展开动画（`animating && expanded && !resize`）：目标布局固定在最终位置：
///   `x = (win_w - target_w) / 2`，`y = 0`（v0.20.1 固定揭示，不随面板中心移动）。
/// - 切 tab 高度过渡（`animating && expanded && resize`）：目标布局在**当前**面板矩形内居中
///   （`quad_params` 的 `LayerAnchor::Center`：`ox=(width-target_w).div_euclid(2)`），再叠加面板
///   在 stage 内的偏移。
/// - 稳定态 / 收起动画：布局层贴面板原点（`panel_x, panel_y`）。
#[allow(clippy::too_many_arguments)]
fn content_layer_origin_dev(
    animating: bool,
    expanded: bool,
    resize: bool,
    width: i32,
    height: i32,
    win_w: i32,
    panel_x: i32,
    panel_y: i32,
    target_w: i32,
    target_h: i32,
) -> (i32, i32) {
    if animating && expanded {
        if resize {
            (
                panel_x + (width - target_w).div_euclid(2),
                panel_y + (height - target_h).div_euclid(2),
            )
        } else {
            ((win_w - target_w) / 2, 0)
        }
    } else {
        (panel_x, panel_y)
    }
}

/// v0.5.10：稳定展开态面板玻璃圆角（DIP）。
///
/// 与 `App::render()` 里 `u.radius / scale` **完全同一套公式**：
/// `params::make_expanded_for(h_css, scale)` → 乘设置里的圆角倍率 → 夹半高 → /scale。
/// 布局层（顶部功能栏/底部控制行的圆角自适应内缩）必须与渲染同源，否则控件会按错误圆角避让；
/// 单测 `expanded_radius_matches_glass_uniforms` 断言两者一致。
fn expanded_panel_radius_dip(
    expanded_h_css: f32,
    dpi_scale: f32,
    settings_radius: f32,
    window_h_device: f32,
) -> f32 {
    let sc = dpi_scale.max(0.01);
    let mut u = params::make_expanded_for(expanded_h_css, sc);
    u.radius *= settings_radius / params::K_REF_PANEL_RADIUS;
    // 与 apply_material_overrides() 相同的半高夹（device px）。
    let max_radius = window_h_device * 0.5;
    if u.radius > max_radius {
        u.radius = max_radius;
    }
    if u.radius < 0.0 {
        u.radius = 0.0;
    }
    u.radius / sc
}

/// v0.12.1：文字层动画目标（纯函数，单测覆盖）：显式告诉文字层「现在在动画中 + 目标布局 +
/// 目标布局的稳定尺寸」，不再让文字层靠 `stage || size_changed` 猜动画态。
///
/// - 展开目标：按**展开面板稳定尺寸**（stage 尺寸；= 展开完成时的面板尺寸）渲染/复用冻结层；
/// - 收起目标：按**胶囊稳定尺寸**（= 收起完成时的面板尺寸）渲染/复用冻结层；
///   收起首帧即使窗口 == 面板（960×480）也绝不用 960×480 画面板——这是空玻璃帧的根因；
/// - 非动画：`None`（静态，按当前面板尺寸）。
fn text_anim_target(
    animating: bool,
    expanded: bool,
    expanded_px: (i32, i32),
    collapsed_px: (i32, i32),
) -> Option<text::AnimTarget> {
    if !animating {
        return None;
    }
    let px = if expanded { expanded_px } else { collapsed_px };
    Some(text::AnimTarget { expanded, px: (px.0.max(1), px.1.max(1)) })
}

/// v0.15.0：功能区切 tab 高度过渡的插值（纯函数，单测覆盖）：`k`=0 → 切换前高度，`k`=1 → 新 tab 目标高度。
/// v0.15.1：`k` 为对应方向弹簧的进度，**不夹上界**——`OPEN_TUNING` 过冲到 >1 时面板略越过目标再回弹
/// （展开弹簧的过冲必须真实体现在高度上，而非夹在目标处等余振）；只夹下限 0（弹簧不会反向）。
fn tab_resize_panel_h_css(from_h_css: i32, target_h_css: i32, k: f64) -> f64 {
    let k = k.max(0.0);
    from_h_css as f64 + (target_h_css - from_h_css) as f64 * k
}

/// v0.12.1：文字层内容组装条件（纯函数，单测覆盖）。
///
/// 展开稳定态与**展开动画期（目标展开）**都要画真实卡片/列表：`expanded` 在动画一开始就切到
/// 目标布局，所以「目标展开」= `expanded=true`；收起目标（`expanded=false`）与 tuck 态不画。
fn render_content_active_for(expanded: bool, tucked: bool, tuck_anim: bool, tuck_t: f32) -> bool {
    expanded && !tucked && !tuck_anim && tuck_t >= 0.999
}

/// v0.12.1：文字层渲染用的媒体卡片条件（纯函数，单测覆盖）。
fn render_card_active_for(
    expanded: bool,
    tucked: bool,
    tuck_anim: bool,
    tuck_t: f32,
    media_visible: bool,
    tab: media_card::PanelTab,
) -> bool {
    render_content_active_for(expanded, tucked, tuck_anim, tuck_t)
        && media_visible
        && tab == media_card::PanelTab::Media
}

#[cfg(test)]
mod content_theme_tests {
    use super::{clamp_patch, effective_theme_decision};
    use crate::content_theme::ThemeDecision;

    #[test]
    fn dark_tone_forces_white_text() {
        let forced = ThemeDecision { bar_dark_text: true, content_dark_text: true };
        assert_eq!(effective_theme_decision(true, forced), ThemeDecision::WHITE);
        // clear tone 原样透传（各自独立）。
        let mixed = ThemeDecision { bar_dark_text: false, content_dark_text: true };
        assert_eq!(effective_theme_decision(false, mixed), mixed);
        assert_eq!(effective_theme_decision(false, ThemeDecision::WHITE), ThemeDecision::WHITE);
    }

    #[test]
    fn clamp_patch_keeps_inside_panel() {
        assert_eq!(clamp_patch([10, 10, 18, 18], 960, 480), Some([10, 10, 18, 18]));
        // 越界 → 平移进面板，不缩尺寸（除非比面板还大）。
        assert_eq!(clamp_patch([950, 470, 18, 18], 960, 480), Some([942, 462, 18, 18]));
        assert_eq!(clamp_patch([0, 0, 2000, 8], 960, 480), Some([0, 0, 960, 8]));
        assert_eq!(clamp_patch([0, 0, 0, 8], 960, 480), None);
    }
}

#[cfg(test)]
mod radius_helper_tests {
    use super::expanded_panel_radius_dip;
    use crate::params;

    /// v0.5.10：布局用的圆角 helper 必须与 render() 里 `u.radius / scale` 完全同源。
    #[test]
    fn expanded_radius_matches_glass_uniforms() {
        for h in [160.0f32, 234.0, 308.0, 320.0, 420.0, 520.0] {
            for scale in [1.0f32, 1.5] {
                for settings_radius in [55.0f32, 80.0, 120.0] {
                    let window_h_device = h * scale;
                    let helper =
                        expanded_panel_radius_dip(h, scale, settings_radius, window_h_device);
                    // 复刻 render()：make_expanded_for → 设置圆角倍率 → 夹半高（device）→ /scale
                    let mut u = params::make_expanded_for(h, scale);
                    u.radius *= settings_radius / params::K_REF_PANEL_RADIUS;
                    let max_radius = window_h_device * 0.5;
                    if u.radius > max_radius {
                        u.radius = max_radius;
                    }
                    if u.radius < 0.0 {
                        u.radius = 0.0;
                    }
                    let expected = u.radius / scale;
                    assert!(
                        (helper - expected).abs() < 1e-4,
                        "h={h} scale={scale} settings_radius={settings_radius}: {helper} vs {expected}"
                    );
                }
            }
        }
        // 默认 640×320 @1.5：radius = 70.4 DIP（= v0.5.9 日志里的 device 105.6 / 1.5）。
        assert!((expanded_panel_radius_dip(320.0, 1.5, 55.0, 480.0) - 70.4).abs() < 1e-3);
    }

    /// v0.12.1：展开动画期文字层传的**目标稳定圆角**必须与稳定展开态 render 的 `u.radius/scale`
    /// 完全同值（同口径：device 高 = ceil(css×scale) = 稳定态 self.height）。否则动画首帧建的缓存键
    /// 在动画结束的静态帧会 `panel_radius` 失配 → 多一次重画；若传插值圆角则每帧重画。
    #[test]
    fn expand_animation_target_radius_equals_static_expanded_radius() {
        for h in [160.0f32, 215.0, 320.0, 420.0, 520.0] {
            for scale in [1.0f32, 1.25, 1.5, 1.75] {
                for settings_radius in [55.0f32, 80.0, 120.0] {
                    let h_dev = ((h as f64) * (scale as f64)).ceil().max(1.0) as f32;
                    let target = expanded_panel_radius_dip(h, scale, settings_radius, h_dev);
                    // 稳定展开态 render：make_expanded_for(h,scale) → 设置倍率 → 夹 self.height*0.5 → /scale
                    let mut u = params::make_expanded_for(h, scale);
                    u.radius *= settings_radius / params::K_REF_PANEL_RADIUS;
                    let max_radius = h_dev * 0.5;
                    if u.radius > max_radius {
                        u.radius = max_radius;
                    }
                    if u.radius < 0.0 {
                        u.radius = 0.0;
                    }
                    let stable = u.radius / scale;
                    assert!(
                        (target - stable).abs() < 1e-4,
                        "h={h} scale={scale} settings_radius={settings_radius}: target={target} stable={stable}"
                    );
                }
            }
        }
        // 插值圆角是另一回事：动画中途（如 40% 进度）的玻璃圆角明显小于目标值 → 绝不能进文字层缓存键。
        let target = expanded_panel_radius_dip(320.0, 1.5, 55.0, 480.0);
        let mut mid = params::make_pill_for(38.0, 1.5);
        mid.radius += (params::make_expanded_for(320.0, 1.5).radius - mid.radius) * 0.4;
        assert!((target - mid.radius / 1.5).abs() > 5.0, "目标圆角 != 动画插值圆角（证明不能传插值）");
    }
}

/// v0.12.1：文字层动画目标 / 渲染内容组装（纯函数）单测。
#[cfg(test)]
mod anim_plan_tests {
    use super::{render_card_active_for, render_content_active_for, text_anim_target};
    use crate::media_card::PanelTab;

    #[test]
    fn text_anim_target_uses_target_layout_stable_sizes() {
        let expanded = (960, 480);
        let collapsed = (510, 57);
        // 非动画 → None（静态按当前面板尺寸）。
        assert_eq!(text_anim_target(false, true, expanded, collapsed), None);
        assert_eq!(text_anim_target(false, false, expanded, collapsed), None);
        // 展开动画：目标布局 = 展开，尺寸 = 展开面板稳定尺寸（首帧即按它渲染带卡片的层）。
        let a = text_anim_target(true, true, expanded, collapsed).unwrap();
        assert!(a.expanded);
        assert_eq!(a.px, (960, 480));
        // 收起动画：目标布局 = 收起，尺寸 = 胶囊稳定尺寸（首帧绝不按 960×480 画收起布局）。
        let c = text_anim_target(true, false, expanded, collapsed).unwrap();
        assert!(!c.expanded);
        assert_eq!(c.px, (510, 57));
        // 极端 0 尺寸夹到 ≥1（避免 0 尺寸离屏层）。
        let z = text_anim_target(true, false, (0, 0), (0, 0)).unwrap();
        assert_eq!(z.px, (1, 1));
    }

    /// v0.15.0：切 tab 高度过渡插值——k=0 旧高、k=1 新高、中间严格递增。
    /// v0.15.1：**保留过冲**（k>1 → 高度越过目标再回弹；不夹上界），只夹下界 0。
    #[test]
    fn tab_resize_height_interpolates_and_keeps_spring_overshoot() {
        assert_eq!(super::tab_resize_panel_h_css(246, 330, 0.0), 246.0);
        assert_eq!(super::tab_resize_panel_h_css(246, 330, 1.0), 330.0);
        assert!((super::tab_resize_panel_h_css(246, 330, 0.5) - 288.0).abs() < 1e-9);
        // 变矮：0→旧高（大）、1→新高（小）。
        assert_eq!(super::tab_resize_panel_h_css(330, 246, 0.0), 330.0);
        assert_eq!(super::tab_resize_panel_h_css(330, 246, 1.0), 246.0);
        // 展开弹簧过冲：k>1 → 略高于目标（OPEN_TUNING 真实过冲体现在高度上）。
        let over = super::tab_resize_panel_h_css(246, 330, 1.02);
        assert!((over - (330.0 + 84.0 * 0.02)).abs() < 1e-9 && over > 330.0);
        // 收起弹簧回弹：k>1 → 略低于目标（反过来同样越过目标）。
        let under = super::tab_resize_panel_h_css(330, 246, 1.02);
        assert!((under - (246.0 - 84.0 * 0.02)).abs() < 1e-9 && under < 246.0);
        // 下界夹 0（弹簧不会反向越过起点）。
        assert_eq!(super::tab_resize_panel_h_css(246, 330, -0.2), 246.0);
        // 中间帧严格介于两端之间（证明是连续展开而非瞬跳）。
        let mut prev = 246.0;
        for i in 1..=10 {
            let h = super::tab_resize_panel_h_css(246, 330, i as f64 / 10.0);
            assert!(h > prev);
            if i < 10 {
                assert!(h < 330.0);
            } else {
                assert!((h - 330.0).abs() < 1e-9);
            }
            prev = h;
        }
    }

    /// v0.15.1：方向对应弹簧的过冲——展开弹簧（OPEN_TUNING）有可见过冲，收起弹簧（CLOSE_TUNING）更阻尼；
    /// 且展开过冲 > 收起过冲（与 app 的展开/收起观感一致）。
    #[test]
    fn directional_springs_peak_matches_expand_vs_close() {
        use crate::spring::{CLOSE_TUNING, OPEN_TUNING};
        let open = super::spring_peak(OPEN_TUNING);
        let close = super::spring_peak(CLOSE_TUNING);
        assert!(open > 1.005, "OPEN_TUNING 应有可见过冲，peak={open}");
        assert!(open < 1.05, "OPEN_TUNING 过冲不应夸张，peak={open}");
        assert!(close > 1.0 && close < 1.01, "CLOSE_TUNING 应更阻尼（过冲很小），peak={close}");
        assert!(open > close, "展开过冲应大于收起过冲：open={open} close={close}");
        // 过冲换算到真实高度：261→428 展开峰值约 +2.5 CSS；stage 需预留 ceil(peak_h)。
          let peak_h = 261.0 + (428.0 - 261.0) * open;
          assert!(peak_h > 428.0 && peak_h < 433.0, "261→428 峰值={peak_h}");
          assert_eq!(peak_h.ceil() as i32, 431);
      }

      /// v0.20.2：stage 不再左右留边（宽=目标宽；过冲宽度夹到目标宽）→ 展开结束窗口 x/宽度不变；
      /// 高度仍在底部边距内过冲；圆角完整（面板宽=窗宽）。
      #[test]
      fn stage_margins_cover_open_spring_overshoot() {
          use crate::spring::OPEN_TUNING;
          let f = super::spring_peak(OPEN_TUNING) - 1.0;
          for (cw, ew, ch, eh) in [
              (261.0, 627.0, 35.0, 259.0),   // 当前用户尺寸
              (340.0, 640.0, 38.0, 320.0),   // 默认
              (160.0, 1200.0, 26.0, 520.0),  // 极值
          ] {
              let (side, bottom) = super::stage_margins_css(cw, ew, ch, eh);
              assert_eq!(side, 0.0, "v0.20.2 不再左右留边（stage 宽=目标宽）");
              assert!(bottom >= 12.0, "底部至少保留 pad");
              assert!((eh - ch) * f <= bottom + 1e-9, "纵向过冲未被 stage 覆盖: {ch}→{eh}");
              let stage_w = ew.ceil() as i32;
              let stage_h = (eh + bottom).ceil() as i32;
              let (w, h) = super::clamp_stage_panel((ew * (1.0 + f)).ceil() as i32, (eh * (1.0 + f)).ceil() as i32, stage_w, stage_h);
              assert_eq!(w, stage_w, "宽度过冲夹到目标宽（不会超窗/裁角）");
              assert!(h as f64 <= eh + bottom + 1e-9, "高度在底部边距内");
          }
      }

      #[test]
      fn render_content_active_covers_expand_animation_not_collapse_or_tuck() {
        // 展开稳定态与展开动画期（目标 expanded=true）都画真实卡片/列表 → true。
        assert!(render_content_active_for(true, false, false, 1.0));
        // 收起动画/收起静态（目标 collapsed）→ false（画 time/battery）。
        assert!(!render_content_active_for(false, false, false, 1.0));
        // tuck 态 / tuck 过渡 → false。
        assert!(!render_content_active_for(true, true, false, 1.0));
        assert!(!render_content_active_for(true, false, true, 1.0));
        assert!(!render_content_active_for(true, false, false, 0.5));
    }

    #[test]
    fn render_card_active_for_expand_animation_vs_placeholder_and_list() {
        let media = PanelTab::Media;
        let msg = PanelTab::Messages;
        // 展开动画期 + 有媒体 + 媒体 tab → 画真实卡片（旧实现这里 false → 占位页）。
        assert!(render_card_active_for(true, false, false, 1.0, true, media));
        // 无媒体 → 占位页。
        assert!(!render_card_active_for(true, false, false, 1.0, false, media));
        // 消息页 → 走列表（不是媒体卡片）。
        assert!(!render_card_active_for(true, false, false, 1.0, true, msg));
        // 收起目标 → 不画卡片。
        assert!(!render_card_active_for(false, false, false, 1.0, true, media));
        // tuck 态 → 不画卡片。
        assert!(!render_card_active_for(true, true, false, 1.0, true, media));
    }
}

/// `--test-notices-demo` 的 5 条假通知（不接 WinRT；时间分别 now−2min / −1h / −26h / −2天 / −3天）。
///
/// v0.5.9：3 条 → 5 条，让「消息显示条数」1..=5 的五档都能被验收覆盖（默认设置仍只显示 3 行：
/// 展开高 320 的列表容量 = 3，且 `messages_rows` 默认 3）。
/// v0.6.13：日志用截断（main 内多处新日志共用）。
fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        s.chars().take(n).collect::<String>() + "…"
    }
}

fn demo_notices(enabled: bool) -> Vec<notifications::Notice> {
    if !enabled {
        return Vec::new();
    }
    let now = unix_now_ms();
    vec![
        notifications::Notice {
            app: "微信".to_string(),
            aumid: "WeChat.exe".to_string(),
            title: "设计小组".to_string(),
            body: "新版界面已提测，方便时帮忙看下效果。".to_string(),
            notify_id: 9001,
            channel_row_key: None,
            launch_url: None,
            time_ms: now.saturating_sub(2 * 60_000),
        },
        notifications::Notice {
            app: "钉钉".to_string(),
            aumid: "DingTalk.exe".to_string(),
            title: "MLand 开发群".to_string(),
            body: "v0.27.0 更新已提测，请查收发布说明".to_string(),
            notify_id: 9002,
            channel_row_key: None,
            launch_url: None,
            time_ms: now.saturating_sub(60 * 60_000),
        },
        notifications::Notice {
            app: "Microsoft Teams".to_string(),
            aumid: "MSTeams_8wekyb3d8bbwe!MSTeams".to_string(),
            title: "Weekly Sync".to_string(),
            body: "会议 10:00 开始，Teams 链接已发送到邮箱".to_string(),
            notify_id: 9003,
            channel_row_key: None,
            launch_url: None,
            time_ms: now.saturating_sub(26 * 60 * 60_000),
        },
        notifications::Notice {
            app: "邮件".to_string(),
            aumid: "microsoft.windowscommunicationsapps_8wekyb3d8bbwe!App".to_string(),
            title: "构建完成".to_string(),
            body: "MLand v0.27.0 候选构建已产出，请复核更新面板".to_string(),
            notify_id: 9004,
            channel_row_key: None,
            launch_url: None,
            time_ms: now.saturating_sub(2 * 24 * 60 * 60_000),
        },
        notifications::Notice {
            app: "微信".to_string(),
            aumid: "WeChat.exe".to_string(),
            title: "文件传输助手".to_string(),
            body: "发布截图.zip（12.4 MB）已接收".to_string(),
            notify_id: 9005,
            channel_row_key: None,
            launch_url: None,
            time_ms: now.saturating_sub(3 * 24 * 60 * 60_000),
        },
    ]
}

/// Unix 毫秒（`--test-notify-inject` 注入的 Notice.time_ms 用；消息页相对时间按真实时间算）。
/// 解析 `--test-notify-inject` 文本里的 `\uXXXX` 转义（验收脚本避免把中文写进 `.cmd` 批处理，
/// 防止 cmd.exe 按本地代码页破坏字节）。非转义部分原样保留。
fn decode_unicode_escapes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && chars.peek() == Some(&'u') {
            chars.next();
            let mut hex = String::new();
            for _ in 0..4 {
                match chars.next() {
                    Some(h) => hex.push(h),
                    None => break,
                }
            }
            if hex.len() == 4 {
                if let Ok(v) = u32::from_str_radix(&hex, 16) {
                    if let Some(ch) = char::from_u32(v) {
                        out.push(ch);
                        continue;
                    }
                }
            }
            out.push_str("\\u");
            out.push_str(&hex);
        } else {
            out.push(c);
        }
    }
    out
}

/// 解析 u32：支持 `0x887A0026` / `887A0026h` 不写前缀也行（纯十六进制字母视为 hex）与十进制。
fn parse_u32_hex(s: &str) -> Option<u32> {
    let s = s.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return u32::from_str_radix(hex, 16).ok();
    }
    if s.chars().any(|c| c.is_ascii_hexdigit() && !c.is_ascii_digit()) {
        return u32::from_str_radix(s, 16).ok();
    }
    s.parse::<u32>().ok()
}

// ---------------------------------------------------------------- CLI

#[derive(Clone, Debug, Default)]
struct Cli {
    expanded: bool,
    solid: bool,
    size: Option<(i32, i32)>,
    scale: Option<f32>,
    y: Option<i32>,
    dump: Option<PathBuf>,
    debug: DebugFlags,
    probe_log: bool,
    /// --capture-wgc：抓屏后端用 Windows.Graphics.Capture（默认 DDA；失败自动回退 DDA）。
    /// --capture-dda 显式指定 DDA（与默认等价，便于 A/B 脚本统一传参）。
    capture_wgc: bool,
    no_exclude: bool,
    /// 诊断用：`--capture-recordable` —— 外部录屏/截图能看到岛，但 DDA 抓屏仍排除自身。
    capture_recordable: bool,
    /// 诊断自测：`--test-hdr-frames` —— BGRA 反向编码成 FLOAT 走 HDR 归一化路径（验证端到端）。
    test_hdr_frames: bool,
    /// v0.13.0 `--notify`：CLI 推送模式（不建窗、不写日志、不参与单实例；发到本机回环推送服务后退出）。
    notify: bool,
    /// v0.17.0：安装器/卸载器用——`--enable-autostart` / `--disable-autostart` 改 settings.autostart 并写/删 HKCU Run 后退出。
    enable_autostart: bool,
    disable_autostart: bool,
    notify_title: Option<String>,
    notify_body: Option<String>,
    notify_app: Option<String>,
    notify_url: Option<String>,
    notify_silent: bool,
    notify_json: Option<String>,
    /// 验收钩子：`--test-push-no-open` —— 点击推送消息行时不真的打开 URL（只打日志，避免自动化测试弹浏览器）。
    test_push_no_open: bool,
      /// 验收钩子：`--test-push-toggle "<ms>:<0|1>"` —— 到点热切换本地推送开关（走设置窗同一 `apply_settings_impl` 路径并落盘）。
      test_push_toggle: Option<(u64, bool)>,
      /// 验收钩子：`--test-icon-theme "<ms>:<dark|light>"` —— 到点热切换主题图标（走设置窗同一 `apply_settings_impl` 路径并落盘）。
      test_icon_theme: Option<(u64, bool)>,
    /// --tone dark（--dark 为 C++ 兼容别名）；默认 clear = 通透。
    tone_dark: bool,
    /// --no-text：验收用，关文字层做前后像素 diff 证明文字确实画上去了。
    no_text: bool,
    /// v0.14.0：`--no-spectrum` 关掉胶囊音频频谱（A/B、性能对比、故障排查用）。
    no_spectrum: bool,
    /// v0.14.0：`--spectrum-log` 诊断：频谱可见时约 4Hz 打一条 `spectrum log bars=[...]`（验证采集/响应）。
    spectrum_log: bool,
    /// --freeze-backdrop：验收用，抓屏只保留 prime 那一帧（配合 --no-exclude 截图，
    /// 避免岛把自己抓进背景后形成白化反馈）。
    freeze_backdrop: bool,
    /// --show-glass-demo：在岛下方铺全屏彩虹条纹，便于直观看到玻璃折射。默认关闭。
    show_glass_demo: bool,
    /// --show-light-demo：验收钩子，在岛下方铺浅色渐变（验证浅底文字可读性）。默认关闭。
    show_light_demo: bool,
    /// --no-text-shadow：验收用，关掉文字阴影做 before/after 对比。
    no_text_shadow: bool,
    /// --no-hover：验收钩子，关掉悬停展开/失焦收起/外部点击/ESC（让自动化脚本状态可预测）。
    no_hover: bool,
    /// --dump-delay-ms N：动画结束后再等 N ms 才 dump（给自动化拖拽留时间）。
    dump_delay_ms: u32,
    /// --dump-after-anims N：只在第 N 段动画结束后 dump（0=无动画，启动 delay 后直接 dump）。
    dump_after_anims: Option<u32>,
    /// --dump-anim-frame N：在动画第 N 帧 dump（验收"动画期文字可见/位置跟随面板"用）。
    dump_anim_frame: Option<u32>,
    /// --dump-anim-seq K:N：在第 K 段动画的第 N 帧 dump（验收动画期背景是否当前内容）。
    dump_anim_seq: Option<(u32, u32)>,
    /// --test-input <path>：验收钩子。从控制文件读取假光标/鼠标边沿，
    /// 不碰真实鼠标（用户在全屏游戏里时真实光标会被游戏捕获）。
    test_input: Option<PathBuf>,
    /// --open-settings：启动时打开设置窗（验收截图用；托盘菜单也能开）。
    /// v0.6.13 `--test-settings-section <id>`：打开设置窗后切到指定分区（截图用）。
    test_settings_section: Option<String>,
    /// v0.10.0 `--test-settings-rows <section>:<n>`：验收钩子（**debug only**）。
    /// 给指定分区追加 n 行合成滑杆，用于截「滚动到底 / 滚动条」图
    /// （正常 5 个分区一屏放下、无滚动条）；release 构建忽略并记 ignored 日志。
    test_settings_rows: Option<(String, usize)>,
    open_settings: bool,
    /// --settings-demo：验收/演示用，临时在左栏多一个「测试」分项（只加数据，不改布局代码）。
    settings_demo: bool,
    /// --tone / --dark 是否显式指定（显式时覆盖 settings.json 里的色调）。
    tone_explicit: bool,
    /// --apply-collapsed-w <N[,N...]>：验收钩子。启动后按固定间隔依次热改收起宽，
    /// 走与设置窗滑块完全相同的热应用路径（apply_settings_impl），验证居中伸缩。
    apply_collapsed_w: Vec<i32>,
    /// --test-instance-isolated <tag>：**仅测试用**（勿在分发版引导用户使用）。
    /// 带此参时跳过单实例检测（mutex 名加 `.test.<tag>` 后缀，不查窗口/进程层），
    /// 以便用户实例在跑时也能起测试实例。
    test_instance_isolated: Option<String>,
    /// --apply-tuck-delay <secs>：验收钩子。启动后热应用一次新的贴边等待秒数（验证热生效）。
    apply_tuck_delay: Option<u32>,
    /// --apply-expand-mode <click|hover>：验收钩子（v0.5.3）。启动后热应用一次展开方式。
    apply_expand_mode: Option<settings::ExpandMode>,
    /// --apply-hover-expand-secs <secs>：验收钩子（v0.5.3）。启动后热应用一次悬停展开延迟。
    apply_hover_expand_secs: Option<u32>,
    /// --apply-auto-collapse-secs <secs>：验收钩子（v0.5.3）。启动后热应用一次展开后自动收起。
    apply_auto_collapse_secs: Option<u32>,
    /// --apply-auto-pop-secs <secs>：验收钩子（v0.6.9）。启动后热应用一次自动弹出停留秒数
    /// （走与设置窗完全相同的 `apply_settings_impl` 路径，验证「只影响下一次弹出」）。
    apply_auto_pop_secs: Option<u32>,
    /// --test-tone-switch-ms <ms>：验收钩子（v0.5.11）。启动后到点热切换一次 tone（dark↔clear），
    /// 用于验证「切 tone 后 1s 内内容颜色决策恢复正确」。
    test_tone_switch_ms: Option<u64>,
    /// --test-system-theme <light|dark>：v0.9.1 验收钩子（**debug only**）。覆盖 Windows 应用模式
    /// 检测值（light = 系统浅色 → 通透；dark = 系统深色 → 深色），用于「跟随系统」验收。
    /// release 构建忽略并记 ignored 日志。
    test_system_theme: Option<bool>,
    /// --test-system-theme-change <delay_ms>:<light|dark>：v0.9.1 验收钩子（**debug only**）。
    /// 到点改覆盖值并调用与 `WM_SETTINGCHANGE` **完全相同**的 `on_system_setting_change()` 热应用路径。
    test_system_theme_change: Option<(u64, bool)>,
    /// --test-frame-rate <delay_ms>:<cap>：验收钩子（v0.8，debug only）。到点把帧率上限热切换成
    /// 30/60/120/0，走与设置窗相同的 `apply_settings_impl` 热生效路径（验证日志/周期/内容封顶）。
    test_frame_rate: Option<(u64, u32)>,
    /// --test-language <zh-CN|en-US>：v0.9.2 验收钩子（**debug only**）。启动时覆盖界面语言，
    /// **只改内存不落盘**（避免误改用户 settings.json；持久化用隔离 settings.json/设置窗切换验证）。
    test_language: Option<crate::i18n::Lang>,
    /// --test-language-change <delay_ms>:<zh-CN|en-US>：v0.9.2 验收钩子（**debug only**）。
    /// 到点走与设置窗语言行**完全相同**的 `apply_settings_impl(…, persist=true)` 热切换路径。
    test_language_change: Option<(u64, crate::i18n::Lang)>,
    /// --perf-log：拖拽性能诊断埋点（默认关）。开启后拖动期间逐事件 + 拖动结束打性能统计。
    perf_log: bool,
    /// --test-drop-cache-on-drag：诊断钩子。拖动开始时丢掉整屏桌面缓存，验证无缓存回退路径。
    test_drop_cache_on_drag: bool,
    /// --test-card-progress-nudge：验收钩子。卡片首帧后强制一次「局部进度重绘」做 A/B 逐像素对比。
    test_card_nudge: bool,
    /// --test-capture-ms <ms>：诊断钩子。固定抓屏节拍（关掉自适应，用于 A/B 测 CPU）。
    test_capture_ms: Option<u32>,
    /// --test-fake-frames：诊断钩子。每次 capture tick 假装有新桌面帧（DDA 被占用时模拟桌面持续变化）。
    test_fake_frames: bool,
    /// --event-capture：A/B 实验钩子。事件驱动抓屏：AcquireNextFrame 阻塞到下一帧就绪（最多本 tick 周期），
    /// 替代固定网格 polling（候选降帧龄/降 e2e；默认关，测完再决定是否变主路径）。
    event_capture: bool,
    /// --no-drag-live-capture：关闭"拖动期实时区域抓屏"（A/B 对照用；默认开启）。
    no_drag_live_capture: bool,
    /// --present-mode <0-3>：task-60 呈现对齐方式 A/B 钩子。
    /// 0=Present(0,0) 异步（旧行为）/ 1=Present(1,0) 等 VSync / 2=DwmFlush 后 Present / 3=waitable swapchain。
    present_mode: u8,
    /// --anim-fps <0|60|120|240>：task-60 动画帧率档位（0=跟随显示器刷新率）。
    anim_fps: u32,
    /// --test-fps <30|60|120|0>：v0.8 临时验收钩子（**debug only**）。强制帧率档位，
    /// 统一作用于 frame_tick 定时器周期（动画帧 / 脏帧 / 展开态抓屏采样，0=岛所在显示器刷新率），
    /// 用于测量各档 CPU/内存/实际帧率。release 构建忽略（不进入产品行为）。
    test_fps: Option<u32>,
    /// --test-export-logs <dir>：v0.8.2 验收钩子（**debug only**）。跳过文件夹选择框，
    /// 直接把日志包导出到 `<dir>\MLand-logs-<时间>`，打一行
    /// `test hook: export logs -> <path> files=N` 后退出（不建窗口/不抢单实例 mutex）。
    /// release 忽略（只记一行，不进入产品行为）。
    test_export_logs: Option<PathBuf>,
    /// --test-export-settings <path>：v0.9.0 验收钩子（**debug only**）。跳过「导出设置」保存框，
    /// 直接把当前设置写成导出 JSON 到 `<path>`，打一行
    /// `test hook: export settings -> <path> keys=N` 后**继续正常启动**（不退出）。
    /// release 忽略（只记一行，不进入产品行为）。
    test_export_settings: Option<PathBuf>,
    /// --test-import-settings <path>：v0.9.0 验收钩子（**debug only**）。跳过「导入设置」打开框，
    /// 解析/校验 `<path>` 后落盘到 settings.json，打一行
    /// `test hook: import settings ok keys=N ...` 后**继续正常启动**（随后启动加载即热生效）。
    /// release 忽略（只记一行，不进入产品行为）。
    test_import_settings: Option<PathBuf>,
    /// --test-no-card：验收钩子。强制「无媒体数据」路径（即使系统里有 SMTC 会话）：
    /// 媒体 tab 显示占位页（占位封面 + 「暂无播放」），用来验证无媒体渲染。
    test_no_card: bool,
    /// --test-media-fake：验收钩子（v0.5.13）。不连 SMTC，直接注入持续播放的假媒体
    /// （标题/时长固定、位置按启动时间推进）→ 歌词逐字擦除/滚动可离线、确定性 dump。
    /// `--test-media-fake=<ms>` → 位置固定在该毫秒且状态为暂停（确定性 A/B dump）。
    test_media_fake: bool,
    /// `--test-media-fake=<ms>`：固定位置（None = 按启动时间推进）。
    test_media_fake_pos: Option<u64>,
    /// `--test-media-fake=quantized`：模拟 Apple Music 式 SMTC（整秒量化 position + 每 1.2s 更新）。
    test_media_fake_quant: bool,
    /// v0.14.1 验收钩子：`--test-cover <图片路径>` —— 给 `--test-media-fake` 注入封面（WIC 解码 + 圆角烘焙），
    /// 离线验证收起胶囊媒体态「左专辑封面」；真实 SMTC 仍走 `sync_card_cover` 原链路。
    test_cover: Option<PathBuf>,
    /// --test-lyrics-demo：验收钩子。注入几行假歌词 + 当前行（不接网络），验证歌词区渲染。
    /// v0.5.13：默认词级样例（奇数行带 words）；`--test-lyrics-demo=line` → 全行级样例。
    test_lyrics_demo: bool,
    /// --test-lyrics-demo=line：全行级样例（验收「行内按字符比例擦除」路径）。
    test_lyrics_demo_line: bool,
    /// --test-lyrics-lrc <path>：验收钩子（v0.5.13）。读 LRC 文件 → `lyrics::parse_lrc` →
    /// 直接作为当前歌词（synced=true；支持增强 LRC 的 `<mm:ss.xx>` 词级标签）。
    test_lyrics_lrc: Option<PathBuf>,
    /// --test-lyrics-fetch "<title>|<artist>|<duration_ms>|<app>[|<album>]"：v0.12.0 验收钩子
    /// （**debug only**；release 忽略）。同步跑一次真实多源抓取（QQ/酷狗/网易云/LRCLIB），
    /// stdout + `MLAND_LYRICS_DEBUG_OUT` 输出各源结果/选源/词级样本后退出；不读不写缓存。
    test_lyrics_fetch: Option<String>,
    /// --test-lyrics-provider <qq|kugou|netease|lrclib|all>：v0.12.0 验收钩子（配合
    /// `--test-lyrics-fetch`；debug only）。只跑指定源，输出该源 HTTP/解析/失败原因。
    test_lyrics_provider: Option<String>,
    /// --test-lyric-pos <ms>：验收钩子（v0.5.13）。冻结歌词外推位置（不走 SMTC/时钟），
    /// 用于「同一行 0%/33%/66%/100% 擦除进度」确定性 dump。
    test_lyric_pos: Option<u64>,
    /// --test-lyrics-offset <secs>：验收钩子（v0.6.1）。覆盖设置里的歌词偏移（秒，可负），
    /// 便于 dump 验收「偏移后当前行/逐字擦除提前/延后 N 秒」；默认 None = 用 settings 值。
    test_lyrics_offset_secs: Option<f32>,
    /// --test-lyric-seek-at <delay_ms:pos_ms[,...]>：验收钩子（v0.5.13）。启动后到点把歌词位置
    /// 切到指定毫秒（触发换行滚动动画）→ 配合 `--dump-delay-ms` dump 滚动中间帧。
    test_lyric_seek_at: Vec<(u64, u64)>,
    /// --dump-on-lyric-scroll：验收钩子（v0.5.13）。滚动动画进行到 ~50% 时 dump 一帧后退出
    /// （确定性抓「换行滚动中间帧」，不依赖外部定时器与启动抖动的赛跑）。
    dump_on_lyric_scroll: bool,
    /// --test-lyric-nudge：歌词首帧画出后强制一次**歌词块局部重绘**（局部 vs 整层 MAE=0 验收）。
    test_lyric_nudge: bool,
    /// --lyric-trace：歌词时钟/外推误差/局部重绘逐次日志（验收用；默认关，零生产开销）。
    lyric_trace: bool,
    /// --lyric-fps <30|60>：歌词驱动重绘节拍（默认 30fps；60fps 用于对比 CPU/平滑度）。
    lyric_fps: u32,
    /// --test-seek-unsupported：验收钩子。`seek()` 一律按「播放器不支持」处理（回弹 + 2s 提示），
    /// 用来在没有「不支持 seek 的真实播放器」时验证回弹/提示路径（`media.rs` 冻结，钩子放在 UI 侧）。
    test_seek_unsupported: bool,
    /// --test-progress-drag <start,end[,hold_ms]>：验收钩子。无鼠标合成进度条拖动（百分比 0..100；
    /// 第三个参数 = 到位后持续来回拖动多久，用于测「拖动期间 CPU」）。
    /// 走**真实** `on_lbutton_down`/`on_mouse_move`/`on_lbutton_up` 路径（lParam 合成坐标），
    /// 不碰真实鼠标（用户可能在游戏里）。
    test_progress_drag: Option<(f32, f32, u64)>,
    /// --dump-progress-drag[=hint]：验收钩子。拖动中（高亮+预览时间）或回弹提示时 dump 一帧后退出。
    dump_progress_drag: Option<u8>,
    /// --test-volume-demo=<pct[,mute][,unavailable]>：验收钩子。强制 UI 显示指定音量状态
    /// （0..100 百分比 + 可选静音/不可用），不写系统音量；用于确定性 dump（三档 + 静音 + 置灰）。
    test_volume_demo: Option<VolumeDemo>,
    /// --test-volume-drag <start,end[,hold_ms]>：验收钩子。合成音量滑轨拖动（百分比 0..100；
    /// 第三个参数 = 到位后来回拖动多久，测拖动期 CPU/局部重绘）。走真实鼠标消息处理路径，不碰真实鼠标。
    test_volume_drag: Option<(f32, f32, u64)>,
    /// --dump-volume-drag：验收钩子。拖动中（knob 高亮）dump 一帧后退出。
    dump_volume_drag: bool,
    /// --test-volume-toggle-mute：验收钩子。合成单击喇叭图标（验证静音 toggle + 回读日志）。
    test_volume_toggle_mute: bool,
    /// --test-volume-nofront：CPU A/B 钩子。强制音量 worker 后台（front=false，8Hz 轮询暂停）。
    test_volume_nofront: bool,
    /// --test-notices-demo：验收钩子。注入 5 条假通知（不接 WinRT），验证消息列表渲染。
    /// v0.5.9：3 → 5 条，覆盖「消息显示条数」1..=5 全档验收。
    test_notices_demo: bool,
    /// --test-notices-count <N>：验收钩子（v0.5.9）。把 `--test-notices-demo` 的假通知截到 N 条，
    /// 用来验证「实际内容不足时按实际条数自适应、下方留空」。
    test_notices_count: Option<usize>,
    /// --test-lyrics-count <N>：验收钩子（v0.5.9）。把 `--test-lyrics-demo` 的假歌词截到 N 行，
    /// 用来验证「歌词不足时按实际行数自适应、歌词区留空」。
    test_lyrics_count: Option<usize>,
    /// v0.6.8 `--test-notify-inject "<[delay_ms:]app|title|body[|aumid]>"`（可重复）：注入假通知，
    /// 走**与真实增量完全相同**的 ingest 路径（更新列表 + 触发自动弹出）；默认启动后 1200ms 注入。
    /// v0.6.9 第 4 段可选 = AUMID（点击跳转失败路径/策略测试用；缺省 `test.inject.aumid`）。
    test_notify_inject: Vec<(u64, String, String, String, String)>,
    /// v0.7.2 `--test-notify-launch <delay_ms>:<title>|<launch_url>`：注入带 launch URL 的 QQ 通知。
    test_notify_launch: Vec<(u64, String, String, String)>,
    /// v0.6.8 `--dump-at "<ms>:<path>[;<ms>:<path>...]"`：验收钩子，绝对时间多点 dump（BMP），
    /// 全部拍完才退出；用于一次 run 拍「弹出后」+「6s 后已收起」两张。
    dump_at: Vec<(u64, PathBuf)>,
    /// v0.6.8 `--test-notify-bg-ms <ms>`：CPU A/B 钩子，覆盖后台检测轮询间隔（默认 2s）。
    test_notify_bg_ms: Option<u64>,
    /// v0.6.11 `--test-jump-notice "<delay_ms>:<idx>"`：验收钩子（无需真实鼠标）——
    /// 到点直接对消息列表第 idx 条走 jump 后台流程（QQ UIA / DSH 窗口前置测试用）。
    test_jump_notice: Option<(u64, usize)>,
    /// v0.6.12 `--test-jump-title "<delay_ms>:<title>"`：按通知标题精确匹配触发 jump（不依赖列表下标）。
    test_jump_title: Option<(u64, String)>,
    /// v0.7.1 `--test-click-row "<delay_ms>:<idx>"`：到点直接触发一次列表行点击（验收通用消息点击用）。
    test_click_row: Option<(u64, usize)>,
    /// v0.15.0 验收钩子：`--test-click-tab <delay_ms>:<tab>`。
    test_click_tab: Option<(u64, String)>,
    /// v0.16.0 验收钩子：`--test-drop-files <delay_ms>:<path1;path2;…>`。
    test_drop_files: Option<(u64, Vec<String>)>,
    /// v0.16.0 验收钩子：`--test-drop-hdrop <delay_ms>:<path1;path2;…>`（进程内构造真实 HDROP → `on_drop_hdrop`）。
    test_drop_hdrop: Option<(u64, Vec<String>)>,
    /// v0.16.0 验收钩子：`--test-list-hit <delay_ms>:<row:N|remove:N|add>`（通用列表命中，不依赖真实鼠标）。
      test_list_hit: Option<(u64, String)>,
      /// v0.26.1 验收钩子：`--test-title-action <delay_ms>`（可重复）→ 直接走 activate_list_hit(TitleAction)。
      test_title_action: Vec<u64>,
    /// v0.22.0 验收钩子：`--test-more-pick <delay_ms>:<token|label>`：在「…」隐藏项里选一项切页（走 activate_bar 同路径，不弹阻塞菜单）。
    test_more_pick: Option<(u64, String)>,
    /// --test-tab <messages|todo|media>：验收钩子。启动即选中指定 tab（确定性 dump 用）。
    test_tab: Option<String>,
    /// v0.6.13 `--test-channel "<delay_ms>:<flash:QQ|WeChat 或 msg:app|title|body|row_key>"`（可重复）：
    /// 验收钩子——模拟闪动事件 / 直接喂一条通道消息（去重、自动弹出测试用）。
    test_channel: Vec<(u64, String)>,
      /// v0.18.0 验收钩子：`--test-plugin "<delay_ms>:<spec>"`（import:/import-folder:/toggle:…/command:…/download:…/remove:…/refresh）。
      test_plugin: Vec<(u64, String)>,
      /// v0.25.0 验收钩子：`<delay_ms>:<plugin_id>:<field>=<text>` 直接走 plugin::set_input_value
      /// +（若有）run_command（与点击输入行→模态窗确认同一路径；跳过阻塞输入窗，便于 E2E）。
      test_plugin_input: Vec<(u64, String, String, String)>,
    /// v0.7.0 `--test-panic=<msg>`：**仅 debug 构建**的验收钩子——启动后到点在主线程 panic 一次，
    /// 用于验收 crash.log（记录完整性 / 轮转 / 无二次崩溃）。release 构建忽略该参数。
    test_panic: Option<String>,
    /// `--test-panic-delay-ms <ms>`：`--test-panic` 的触发延时（默认 1500ms，等首帧/日志就绪）。
    test_panic_delay_ms: u64,
    // ---- v0.7.0 稳定性/多屏 验收钩子 ----
    /// `--test-capture-drop[=<ms>]`：到点丢当前抓屏源（DDA: 丢 duplication 保底图 / WGC: 关 session），
    /// 走真实恢复状态机。默认 1500ms。
    test_capture_drop: Option<u64>,
    /// `--test-capture-fail-hr <delay_ms>:<hr>`（可重复）：到点让下一次 acquire 以该 HRESULT 失败
    /// （如 `1500:0x887A0026` = ACCESS_LOST），验证失败分类→恢复路径。
    test_capture_fail_hr: Vec<(u64, u32)>,
    /// `--test-wgc-freeze[=<ms>]`：到点暂停 WGC 供帧（模拟 FrameArrived 停摆），验证 stall 恢复。
    test_wgc_freeze: Option<u64>,
    /// `--test-gfx-lost[=<ms>]`：debug only——到点注入一次「设备丢失」，走受控自我重启（R1-b）。
    test_gfx_lost: Option<u64>,
    /// `--test-monitors <json>`：覆盖显示器枚举（本机单屏时做多屏纯逻辑验收，见 monitors.rs）。
    test_monitors: Option<String>,
    /// `--test-monitors-switch <delay_ms>:<json>`（可重复）：到点替换显示器列表 → 走真实拓扑变化路径。
    test_monitors_switch: Vec<(u64, String)>,
    /// `--test-start-monitor <device>`：启动目标屏（验收非主屏位置恢复；C 阶段使用）。
    test_start_monitor: Option<String>,
    /// `--test-set-position <delay_ms>:<x>,<y>`：到点设 anchor + clamp + apply_layout + save_position。
    test_set_position: Option<(u64, i32, i32)>,
    /// `--test-dpi-change <delay_ms>:<scale>`（可重复）：到点走与 WM_DPICHANGED 相同的 on_dpi_changed。
    test_dpi_change: Vec<(u64, f32)>,
    /// `--recovered`：内部参数（受控自我重启的子进程自带），不是用户可用的开关。
    recovered: bool,
}

/// v0.9.1 验收钩子参数解析：`light` → `true`（系统浅色 → 通透），`dark` → `false`（系统深色 → 深色）。
///
/// 大小写无关、两端空白忽略；其它值 → `None`（调用方记 ignored 日志）。纯函数，单测覆盖。
fn parse_system_theme_arg(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "light" => Some(true),
        "dark" => Some(false),
        _ => None,
    }
}

impl Cli {
    fn parse() -> Cli {
        let mut c = Cli::default();
        // task-60：动画默认 60fps（保持旧观感/基线）；--anim-fps 0 才是"跟随刷新率"。
        c.anim_fps = 60;
        // v0.5.13：歌词驱动重绘默认 30fps（--lyric-fps 60 可提）。
        c.lyric_fps = 30;
        // v0.7.0：--test-panic 默认启动后 1.5s 触发（让首帧/日志/屏基本就绪）。
        c.test_panic_delay_ms = 1500;
        let args: Vec<String> = std::env::args().skip(1).collect();
        let mut i = 0;
        while i < args.len() {
            let a = args[i].as_str();
            // 支持 "--size 780x250" 与 "--size=780x250" 两种写法。
            let (key, inline) = match a.split_once('=') {
                Some((k, v)) => (k, Some(v.to_string())),
                None => (a, None),
            };
            let take = |i: &mut usize| -> Option<String> {
                if let Some(v) = inline.clone() {
                    return Some(v);
                }
                *i += 1;
                args.get(*i).cloned()
            };
            match key {
                "--expanded" => c.expanded = true,
                "--solid" => c.solid = true,
                "--ps-flat" => c.debug.flat = true,
                "--ps-alpha" => c.debug.alpha = true,
                "--ps-size" => c.debug.size = true,
                "--ps-uv" => c.debug.uv = true,
                "--ps-tex" => c.debug.tex = true,
                "--probe-log" => c.probe_log = true,
                "--capture-wgc" => c.capture_wgc = true,
                "--capture-dda" => c.capture_wgc = false,
                "--no-exclude" => c.no_exclude = true,
                "--capture-recordable" => c.capture_recordable = true,
                "--test-hdr-frames" => c.test_hdr_frames = true,
                // v0.13.0 本地推送 CLI：`mland.exe --notify "标题" ["正文"] [--notify-app X] [--notify-url U] [--notify-silent]`
                // 或 `--notify --json '{...}'`。不建窗/不写日志；在 run() 里单实例检测之前直接发送并退出。
        // v0.17.0：安装器/卸载器用：只改 autostart 设置 + HKCU Run，然后立即退出（不建窗/不参与单实例）。
        "--enable-autostart" => c.enable_autostart = true,
        "--disable-autostart" => c.disable_autostart = true,
        "--notify" | "--push" => {
                    c.notify = true;
                    if let Some(v) = inline.clone() {
                        c.notify_title = Some(v);
                    } else if let Some(v) = args.get(i + 1).cloned() {
                        if !v.starts_with("--") {
                            i += 1;
                            c.notify_title = Some(v);
                        }
                    }
                    // 可选正文：紧跟的、不以 `--` 开头的下一个参数。
                    if let Some(v) = args.get(i + 1).cloned() {
                        if !v.starts_with("--") {
                            i += 1;
                            c.notify_body = Some(v);
                        }
                    }
                }
                "--notify-json" | "--push-json" | "--json" => {
                    c.notify = true;
                    c.notify_json = take(&mut i);
                }
                "--notify-app" | "--push-app" => {
                    c.notify = true;
                    c.notify_app = take(&mut i);
                }
                "--notify-url" | "--push-url" => {
                    c.notify = true;
                    c.notify_url = take(&mut i);
                }
                "--notify-silent" | "--push-silent" => {
                    c.notify = true;
                    c.notify_silent = true;
                }
                // 验收钩子：点击推送消息行时不真的打开 URL（自动化点击测试用）。
                "--test-push-no-open" => c.test_push_no_open = true,
                  "--test-push-toggle" => {
                      // v0.13.0 验收钩子：`<delay_ms>:<0|1>` 到点热切换本地推送开关。
                      if let Some(v) = take(&mut i) {
                          if let Some((ms_s, on_s)) = v.trim().split_once(':') {
                              if let (Ok(ms), Ok(on)) =
                                  (ms_s.trim().parse::<u64>(), on_s.trim().parse::<u8>())
                              {
                                  c.test_push_toggle = Some((ms, on != 0));
                              }
                          }
                      }
                  }
                  "--test-icon-theme" => {
                      // v0.19.0 验收钩子：`<delay_ms>:<dark|light>` 到点热切换主题图标（托盘底板）。
                      if let Some(v) = take(&mut i) {
                          if let Some((ms_s, theme_s)) = v.trim().split_once(':') {
                              if let Ok(ms) = ms_s.trim().parse::<u64>() {
                                  let t = theme_s.trim().to_ascii_lowercase();
                                  if t == "dark" || t == "light" {
                                      c.test_icon_theme = Some((ms, t == "light"));
                                  }
                              }
                          }
                      }
                  }
                "--tone" => {
                    if let Some(v) = take(&mut i) {
                        c.tone_dark = v.trim().eq_ignore_ascii_case("dark");
                        c.tone_explicit = true;
                    }
                }
                "--dark" => {
                    c.tone_dark = true; // C++ 版兼容别名
                    c.tone_explicit = true;
                }
                "--open-settings" => c.open_settings = true,
                "--settings-demo" => c.settings_demo = true,
                "--test-settings-section" => {
                    if let Some(v) = take(&mut i) {
                        c.test_settings_section = Some(v.trim().to_string());
                    }
                }
                "--test-settings-rows" => {
                    if let Some(v) = take(&mut i) {
                        let v = v.trim();
                        let mut it = v.rsplitn(2, ':');
                        let n = it.next().and_then(|s| s.trim().parse::<usize>().ok());
                        let id = it.next().map(|s| s.trim().to_string());
                        match (id, n) {
                            (Some(id), Some(n)) => c.test_settings_rows = Some((id, n)),
                            _ => logline!(
                                "test hook: --test-settings-rows invalid arg={v:?} (want <section>:<n>)"
                            ),
                        }
                    }
                }
                "--no-text" => c.no_text = true,
                "--no-spectrum" => c.no_spectrum = true,
                "--spectrum-log" => c.spectrum_log = true,
                "--freeze-backdrop" => c.freeze_backdrop = true,
                "--show-glass-demo" => c.show_glass_demo = true,
                "--show-light-demo" => c.show_light_demo = true,
                "--no-text-shadow" => c.no_text_shadow = true,
                "--no-hover" => c.no_hover = true,
                "--test-input" => {
                    if let Some(v) = take(&mut i) {
                        c.test_input = Some(PathBuf::from(v.trim()));
                    }
                }
                "--dump-delay-ms" => {
                    if let Some(v) = take(&mut i) {
                        c.dump_delay_ms = v.trim().parse::<u32>().unwrap_or(0);
                    }
                }
                "--dump-after-anims" => {
                    if let Some(v) = take(&mut i) {
                        if let Ok(n) = v.trim().parse::<u32>() {
                            c.dump_after_anims = Some(n);
                        }
                    }
                }
                "--dump-anim-frame" => {
                    if let Some(v) = take(&mut i) {
                        if let Ok(n) = v.trim().parse::<u32>() {
                            c.dump_anim_frame = Some(n);
                        }
                    }
                }
                "--dump-anim-seq" => {
                    if let Some(v) = take(&mut i) {
                        if let Some((k, n)) = v.trim().split_once(':') {
                            if let (Ok(k), Ok(n)) = (k.parse::<u32>(), n.parse::<u32>()) {
                                c.dump_anim_seq = Some((k, n));
                            }
                        }
                    }
                }
                "--size" => {
                    if let Some(v) = take(&mut i) {
                        if let Some((w, h)) = v.split_once('x') {
                            if let (Ok(w), Ok(h)) = (w.trim().parse::<i32>(), h.trim().parse::<i32>()) {
                                if w > 0 && h > 0 {
                                    c.size = Some((w, h));
                                }
                            }
                        }
                    }
                }
                "--scale" => {
                    if let Some(v) = take(&mut i) {
                        if let Ok(s) = v.trim().parse::<f32>() {
                            if s > 0.1 && s < 8.0 {
                                c.scale = Some(s);
                            }
                        }
                    }
                }
                "--y" => {
                    if let Some(v) = take(&mut i) {
                        if let Ok(y) = v.trim().parse::<i32>() {
                            c.y = Some(y);
                        }
                    }
                }
                "--dump" => {
                    if let Some(v) = take(&mut i) {
                        c.dump = Some(PathBuf::from(v));
                    }
                }
                "--apply-collapsed-w" => {
                    // 验收钩子：N 或逗号分隔序列（340,520,440,600），间隔见 K_HOOK_WIDTH_STEP_MS。
                    if let Some(v) = take(&mut i) {
                        c.apply_collapsed_w = v
                            .split(',')
                            .filter_map(|t| t.trim().parse::<i32>().ok())
                            .collect();
                    }
                }
                "--apply-tuck-delay" => {
                    // 验收钩子：启动后热应用一次新的贴边等待秒数（验证设置热生效）。
                    if let Some(v) = take(&mut i) {
                        if let Ok(secs) = v.trim().parse::<u32>() {
                            c.apply_tuck_delay = Some(secs);
                        }
                    }
                }
                "--test-instance-isolated" => {
                    // 验收钩子（仅测试用）：跳过单实例检测，mutex 名加 .test.<tag> 后缀。
                    if let Some(v) = take(&mut i) {
                        let tag = v.trim().to_string();
                        if !tag.is_empty() {
                            c.test_instance_isolated = Some(tag);
                        }
                    }
                }
                "--apply-expand-mode" => {
                    // v0.5.3 验收钩子：启动后热应用一次展开方式（与设置窗同一条热生效路径）。
                    if let Some(v) = take(&mut i) {
                        match v.trim().to_ascii_lowercase().as_str() {
                            "click" => c.apply_expand_mode = Some(settings::ExpandMode::Click),
                            "hover" => c.apply_expand_mode = Some(settings::ExpandMode::Hover),
                            other => logline!("cli --apply-expand-mode ignored unknown value={other:?}"),
                        }
                    }
                }
                "--apply-hover-expand-secs" => {
                    // v0.5.3 验收钩子：启动后热应用一次悬停展开延迟秒数。
                    if let Some(v) = take(&mut i) {
                        if let Ok(secs) = v.trim().parse::<u32>() {
                            c.apply_hover_expand_secs = Some(secs);
                        }
                    }
                }
                "--apply-auto-pop-secs" => {
                    // v0.6.9 验收钩子：启动后热应用一次自动弹出停留秒数。
                    if let Some(v) = take(&mut i) {
                        if let Ok(secs) = v.trim().parse::<u32>() {
                            c.apply_auto_pop_secs = Some(secs);
                        }
                    }
                }
                "--apply-auto-collapse-secs" => {
                    // v0.5.3 验收钩子：启动后热应用一次展开后自动收起秒数。
                    if let Some(v) = take(&mut i) {
                        if let Ok(secs) = v.trim().parse::<u32>() {
                            c.apply_auto_collapse_secs = Some(secs);
                        }
                    }
                }
                "--test-tone-switch-ms" => {
                    // v0.5.11 验收钩子：到点热切换一次 tone（dark↔clear）。
                    if let Some(v) = take(&mut i) {
                        if let Ok(ms) = v.trim().parse::<u64>() {
                            if (100..=60_000).contains(&ms) {
                                c.test_tone_switch_ms = Some(ms);
                            }
                        }
                    }
                }
                "--test-system-theme" => {
                    // v0.9.1 验收钩子（debug only）：覆盖系统深浅检测值（light=浅色→通透 / dark=深色）。
                    if let Some(v) = take(&mut i) {
                        match parse_system_theme_arg(&v) {
                            Some(light) => c.test_system_theme = Some(light),
                            None => logline!(
                                "cli --test-system-theme ignored unknown value={:?} (want light|dark)",
                                v.trim()
                            ),
                        }
                    }
                }
                "--test-system-theme-change" => {
                    // v0.9.1 验收钩子（debug only）：`<delay_ms>:<light|dark>`，到点模拟系统主题切换
                    // （走与 WM_SETTINGCHANGE 相同的 on_system_setting_change() 热应用路径）。
                    if let Some(v) = take(&mut i) {
                        let mut parsed = None;
                        if let Some((ms_s, theme_s)) = v.trim().split_once(':') {
                            if let Ok(ms) = ms_s.trim().parse::<u64>() {
                                if (100..=60_000).contains(&ms) {
                                    parsed = parse_system_theme_arg(theme_s).map(|light| (ms, light));
                                }
                            }
                        }
                        match parsed {
                            Some(change) => c.test_system_theme_change = Some(change),
                            None => logline!(
                                "cli --test-system-theme-change ignored invalid value={:?} (want <delay_ms>:<light|dark>)",
                                v.trim()
                            ),
                        }
                    }
                }
                "--test-frame-rate" => {
                    // v0.8 验收钩子（debug only）：到点把 frameRateCap 热切换成指定档位。
                    // 格式 `<delay_ms>:<cap>`，cap ∈ {0=无上限, 30, 60, 120}；走 apply_settings_impl
                    // 热生效路径（与设置窗点选完全一致），用于验证日志/周期变化。
                    if let Some(v) = take(&mut i) {
                        if let Some((d, cap_s)) = v.trim().split_once(':') {
                            if let (Ok(ms), Ok(cap)) =
                                (d.trim().parse::<u64>(), cap_s.trim().parse::<u32>())
                            {
                                if (100..=60_000).contains(&ms) && matches!(cap, 0 | 30 | 60 | 120) {
                                    c.test_frame_rate = Some((ms, cap));
                                }
                            }
                        }
                    }
                }
                "--perf-log" => c.perf_log = true,
                "--test-language" => {
                    // v0.9.2 验收钩子（debug only）：启动时覆盖界面语言（只内存，不落盘）。
                    if let Some(v) = take(&mut i) {
                        match crate::i18n::Lang::parse_opt(Some(v.trim())) {
                            Some(lang) => c.test_language = Some(lang),
                            None => logline!(
                                "cli --test-language ignored invalid value={:?} (want zh-CN|en-US)",
                                v.trim()
                            ),
                        }
                    }
                }
                "--test-language-change" => {
                    // v0.9.2 验收钩子（debug only）：`<delay_ms>:<zh-CN|en-US>`，到点走设置行同一条
                    // apply_settings_impl(…, persist=true) 热切换路径（并落盘）。
                    if let Some(v) = take(&mut i) {
                        let mut parsed = None;
                        if let Some((d, lang_s)) = v.trim().split_once(':') {
                            let ms = d.trim().parse::<u64>().ok();
                            let lang = crate::i18n::Lang::parse_opt(Some(lang_s.trim()));
                            if let (Some(ms), Some(lang)) = (ms, lang) {
                                if (100..=60_000).contains(&ms) {
                                    parsed = Some((ms, lang));
                                }
                            }
                        }
                        match parsed {
                            Some(change) => c.test_language_change = Some(change),
                            None => logline!(
                                "cli --test-language-change ignored invalid value={:?} (want <delay_ms>:<zh-CN|en-US>)",
                                v.trim()
                            ),
                        }
                    }
                }
                "--test-drop-cache-on-drag" => c.test_drop_cache_on_drag = true,
                "--test-card-progress-nudge" => c.test_card_nudge = true,
                "--test-capture-ms" => {
                    if let Some(v) = take(&mut i) {
                        if let Ok(ms) = v.trim().parse::<u32>() {
                            if ms >= 1 && ms <= 5000 {
                                c.test_capture_ms = Some(ms);
                            }
                        }
                    }
                }
                "--test-fake-frames" => c.test_fake_frames = true,
                "--no-drag-live-capture" => c.no_drag_live_capture = true,
                "--event-capture" => c.event_capture = true,
                "--present-mode" => {
                    if let Some(v) = take(&mut i) {
                        if let Ok(n) = v.trim().parse::<u8>() {
                            c.present_mode = n.min(3);
                        }
                    }
                }
                "--anim-fps" => {
                    if let Some(v) = take(&mut i) {
                        if let Ok(n) = v.trim().parse::<u32>() {
                            c.anim_fps = n.min(360);
                        }
                    }
                }
                "--test-fps" => {
                    // v0.8 临时钩子（debug only）：强制帧率档位 30/60/120/0（0=跟随刷新率）。
                    if let Some(v) = take(&mut i) {
                        if let Ok(n) = v.trim().parse::<u32>() {
                            c.test_fps = Some(if n == 0 { 0 } else { n.clamp(24, 360) });
                        }
                    }
                }
                "--test-export-logs" => {
                    // v0.8.2 验收钩子（debug only）：跳过文件夹选择框直接导出到指定目录。
                    if let Some(v) = take(&mut i) {
                        let path = v.trim();
                        if !path.is_empty() {
                            c.test_export_logs = Some(PathBuf::from(path));
                        }
                    }
                }
                "--test-export-settings" => {
                    // v0.9.0 验收钩子（debug only）：跳过保存框直接导出设置 JSON。
                    if let Some(v) = take(&mut i) {
                        let path = v.trim();
                        if !path.is_empty() {
                            c.test_export_settings = Some(PathBuf::from(path));
                        }
                    }
                }
                "--test-import-settings" => {
                    // v0.9.0 验收钩子（debug only）：跳过打开框直接导入设置 JSON 并落盘。
                    if let Some(v) = take(&mut i) {
                        let path = v.trim();
                        if !path.is_empty() {
                            c.test_import_settings = Some(PathBuf::from(path));
                        }
                    }
                }
                "--test-no-card" => c.test_no_card = true,
                "--test-media-fake" => {
                    // `--test-media-fake` = 播放中推进；`--test-media-fake=12000` = 固定 12000ms（暂停）；
                    // `--test-media-fake=quantized` = 整秒量化 + 1.2s 更新（Apple Music 式 SMTC）。
                    c.test_media_fake = true;
                    let v = inline.as_deref().map(|s| s.trim().to_string());
                    c.test_media_fake_pos = v.as_deref().and_then(|s| s.parse::<u64>().ok());
                    c.test_media_fake_quant = v
                        .as_deref()
                        .map_or(false, |s| s.eq_ignore_ascii_case("quantized"));
                }
                "--test-cover" => {
                    if let Some(v) = take(&mut i) {
                        let p = v.trim();
                        if !p.is_empty() {
                            c.test_cover = Some(PathBuf::from(p));
                        }
                    }
                }
                "--test-lyrics-demo" => {
                    // v0.5.13：`--test-lyrics-demo[=line]`（=line 走全行级样例）。
                    c.test_lyrics_demo = true;
                    c.test_lyrics_demo_line =
                        inline.as_deref().map_or(false, |v| v.trim().eq_ignore_ascii_case("line"));
                }
                "--test-lyrics-lrc" => {
                    if let Some(v) = take(&mut i) {
                        c.test_lyrics_lrc = Some(PathBuf::from(v.trim()));
                    }
                }
                "--test-lyrics-fetch" => {
                    if let Some(v) = take(&mut i) {
                        c.test_lyrics_fetch = Some(v.trim().to_string());
                    }
                }
                "--test-lyrics-provider" => {
                    if let Some(v) = take(&mut i) {
                        c.test_lyrics_provider = Some(v.trim().to_string());
                    }
                }
                "--test-lyric-pos" => {
                    if let Some(v) = take(&mut i) {
                        if let Ok(ms) = v.trim().parse::<u64>() {
                            c.test_lyric_pos = Some(ms);
                        }
                    }
                }
                "--test-lyrics-offset" => {
                    // v0.6.1 验收钩子：歌词偏移覆盖（秒，可负；`+1.5` / `-2` 均可）。
                    if let Some(v) = take(&mut i) {
                        if let Ok(secs) = v.trim().parse::<f32>() {
                            c.test_lyrics_offset_secs = Some(secs);
                        }
                    }
                }
                "--test-lyric-seek-at" => {
                    // `delay_ms:pos_ms[,delay_ms:pos_ms,...]`（启动后第 delay_ms 毫秒切到 pos_ms）。
                    if let Some(v) = take(&mut i) {
                        for part in v.split(',') {
                            if let Some((d, p)) = part.split_once(':') {
                                if let (Ok(d), Ok(p)) =
                                    (d.trim().parse::<u64>(), p.trim().parse::<u64>())
                                {
                                    if c.test_lyric_seek_at.len() < 8 {
                                        c.test_lyric_seek_at.push((d, p));
                                    }
                                }
                            }
                        }
                        c.test_lyric_seek_at.sort_by_key(|x| x.0);
                    }
                }
                "--test-lyric-nudge" => c.test_lyric_nudge = true,
                "--dump-on-lyric-scroll" => c.dump_on_lyric_scroll = true,
                "--lyric-trace" => c.lyric_trace = true,
                "--lyric-fps" => {
                    if let Some(v) = take(&mut i) {
                        if let Ok(n) = v.trim().parse::<u32>() {
                            c.lyric_fps = if n >= 55 { 60 } else { 30 };
                        }
                    }
                }
                "--test-seek-unsupported" => c.test_seek_unsupported = true,
                "--test-progress-drag" => {
                    // 验收钩子：合成进度条拖动（`start,end[,hold_ms]`；百分比）。
                    if let Some(v) = take(&mut i) {
                        let parts: Vec<&str> = v.split(',').collect();
                        if parts.len() >= 2 {
                            if let (Ok(a), Ok(b)) = (parts[0].trim().parse::<f32>(), parts[1].trim().parse::<f32>())
                            {
                                let clamp = |p: f32| p.clamp(0.0, 100.0);
                                let hold = parts
                                    .get(2)
                                    .and_then(|h| h.trim().parse::<u64>().ok())
                                    .unwrap_or(0)
                                    .min(120_000);
                                c.test_progress_drag = Some((clamp(a), clamp(b), hold));
                            }
                        }
                    }
                }
                "--dump-progress-drag" => {
                    // 可选值（只认 = 形式）：缺省/`mid` = 拖动中 dump；`=hint` = 回弹提示时 dump。
                    let mode = inline.as_deref().map(|s| s.trim().to_ascii_lowercase());
                    c.dump_progress_drag = Some(if mode.as_deref() == Some("hint") { 1 } else { 0 });
                }
                "--test-volume-demo" => {
                    // `pct[,mute][,unavailable]`：pct 0..100；token 大小写无关。
                    if let Some(v) = take(&mut i) {
                        let mut demo = VolumeDemo::default();
                        let mut has_pct = false;
                        for part in v.split(',') {
                            let p = part.trim();
                            if p.eq_ignore_ascii_case("mute") || p.eq_ignore_ascii_case("muted") {
                                demo.muted = true;
                            } else if p.eq_ignore_ascii_case("unavailable")
                                || p.eq_ignore_ascii_case("gray")
                                || p.eq_ignore_ascii_case("grey")
                            {
                                demo.unavailable = true;
                            } else if let Ok(n) = p.parse::<f32>() {
                                demo.pct = n.clamp(0.0, 100.0).round() as u8;
                                has_pct = true;
                            }
                        }
                        if has_pct {
                            c.test_volume_demo = Some(demo);
                        }
                    }
                }
                "--test-volume-drag" => {
                    // `start,end[,hold_ms]`（百分比）。
                    if let Some(v) = take(&mut i) {
                        let parts: Vec<&str> = v.split(',').collect();
                        if parts.len() >= 2 {
                            if let (Ok(a), Ok(b)) =
                                (parts[0].trim().parse::<f32>(), parts[1].trim().parse::<f32>())
                            {
                                let clamp = |p: f32| p.clamp(0.0, 100.0);
                                let hold = parts
                                    .get(2)
                                    .and_then(|h| h.trim().parse::<u64>().ok())
                                    .unwrap_or(0)
                                    .min(120_000);
                                c.test_volume_drag = Some((clamp(a), clamp(b), hold));
                            }
                        }
                    }
                }
                "--dump-volume-drag" => c.dump_volume_drag = true,
                "--test-volume-toggle-mute" => c.test_volume_toggle_mute = true,
                "--test-volume-nofront" => c.test_volume_nofront = true,
                "--test-notices-demo" => c.test_notices_demo = true,
                "--test-notices-count" => {
                    // v0.5.9 验收钩子：把假通知截到 N 条（内容不足场景）。
                    if let Some(v) = take(&mut i) {
                        if let Ok(n) = v.trim().parse::<usize>() {
                            c.test_notices_count = Some(n);
                        }
                    }
                }
                "--test-lyrics-count" => {
                    // v0.5.9 验收钩子：把假歌词截到 N 行（歌词不足场景）。
                    if let Some(v) = take(&mut i) {
                        if let Ok(n) = v.trim().parse::<usize>() {
                            c.test_lyrics_count = Some(n);
                        }
                    }
                }
                "--test-notify-inject" => {
                    // v0.6.8 验收钩子：注入一条假通知（可重复）。
                    // 格式：`[delay_ms:]app|title|body[|aumid]`；不写 delay 时默认 1200ms。
                    if let Some(v) = take(&mut i) {
                        let raw = v.trim();
                        let mut rest = raw;
                        let mut delay_ms = K_TEST_NOTIFY_INJECT_DELAY_MS;
                        if let Some((head, tail)) = raw.split_once(':') {
                            if tail.contains('|') {
                                if let Ok(ms) = head.trim().parse::<u64>() {
                                    delay_ms = ms;
                                    rest = tail;
                                }
                            }
                        }
                        let parts: Vec<&str> = rest.split('|').map(|s| s.trim()).collect();
                        if parts.len() >= 2 && !parts[0].is_empty() {
                            let app = decode_unicode_escapes(parts[0]);
                            let title = decode_unicode_escapes(parts[1]);
                            // body 允许包含 '|'（第 3 段以后都算 body）；第 4 段约定为 AUMID 时
                            // 用 4 段形式（app|title|body|aumid）——body 里出现 '|' 的旧用法保持兼容。
                            let (body, aumid) = if parts.len() >= 4 {
                                (
                                    decode_unicode_escapes(parts[2]),
                                    decode_unicode_escapes(parts[3]),
                                )
                            } else {
                                (
                                    decode_unicode_escapes(&parts[2..].join("|")),
                                    "test.inject.aumid".to_string(),
                                )
                            };
                            c.test_notify_inject.push((delay_ms, app, title, body, aumid));
                        } else {
                            logline!(
                                "test hook: --test-notify-inject 参数无效（需要 app|title[|body][|aumid]）: {raw}"
                            );
                        }
                    }
                }
                "--test-notify-launch" => {
                    // v0.7.3 验收钩子：注入带 launch URL 的通知（QQ/微信；走真实 ingest + 点击 launch 路径）。
                    // 格式：`[delay_ms:][app|]title|launch_url`
                    if let Some(v) = take(&mut i) {
                        let raw = v.trim();
                        let mut rest = raw;
                        let mut delay_ms = K_TEST_NOTIFY_INJECT_DELAY_MS;
                        if let Some((head, tail)) = raw.split_once(':') {
                            if tail.contains('|') {
                                if let Ok(ms) = head.trim().parse::<u64>() {
                                    delay_ms = ms;
                                    rest = tail;
                                }
                            }
                        }
                        let parts: Vec<&str> = rest.split('|').collect();
                        let parsed = if parts.len() >= 3
                            && (parts[0].contains("微信")
                                || parts[0].eq_ignore_ascii_case("QQ")
                                || parts[0].eq_ignore_ascii_case("wechat"))
                        {
                            Some((
                                decode_unicode_escapes(parts[0]),
                                decode_unicode_escapes(parts[1]),
                                decode_unicode_escapes(&parts[2..].join("|")),
                            ))
                        } else if let Some((title, url)) = rest.split_once('|') {
                            Some((
                                "QQ".to_string(),
                                decode_unicode_escapes(title.trim()),
                                decode_unicode_escapes(url.trim()),
                            ))
                        } else {
                            None
                        };
                        match parsed {
                            Some((app, title, url)) => {
                                c.test_notify_launch.push((delay_ms, app, title, url))
                            }
                            None => logline!(
                                "test hook: --test-notify-launch 参数无效（需要 [app|]title|launch_url）: {raw}"
                            ),
                        }
                    }
                }
                "--dump-at" => {
                    // v0.6.8 验收钩子：`<ms>:<path>[;<ms>:<path>...]`，绝对时间多点 dump。
                    if let Some(v) = take(&mut i) {
                        for seg in v.split(';') {
                            let seg = seg.trim();
                            if seg.is_empty() {
                                continue;
                            }
                            if let Some((ms_s, path_s)) = seg.split_once(':') {
                                if let Ok(ms) = ms_s.trim().parse::<u64>() {
                                    let path = path_s.trim();
                                    if !path.is_empty() {
                                        c.dump_at.push((ms, PathBuf::from(path)));
                                    }
                                }
                            }
                        }
                    }
                }
                "--test-notify-bg-ms" => {
                    // v0.6.8 CPU A/B 钩子：覆盖后台检测轮询间隔。
                    if let Some(v) = take(&mut i) {
                        if let Ok(ms) = v.trim().parse::<u64>() {
                            c.test_notify_bg_ms = Some(ms.clamp(100, 60_000));
                        }
                    }
                }
                "--test-jump-title" => {
                    // v0.6.12 验收钩子：`<delay_ms>:<title>` 按标题精确匹配触发 jump。
                    if let Some(v) = take(&mut i) {
                        if let Some((d, title)) = v.trim().split_once(':') {
                            if let Ok(delay) = d.trim().parse::<u64>() {
                                c.test_jump_title = Some((delay, title.to_string()));
                            }
                        }
                    }
                }
                "--test-panic" => {
                    // v0.7.0 验收钩子（debug only）：到点主线程 panic，验收 crash.log。
                    if let Some(v) = take(&mut i) {
                        c.test_panic = Some(v);
                    }
                }
                "--test-panic-delay-ms" => {
                    if let Some(v) = take(&mut i) {
                        if let Ok(ms) = v.trim().parse::<u64>() {
                            c.test_panic_delay_ms = ms.clamp(100, 60_000);
                        }
                    }
                }
                "--test-capture-drop" => {
                    // v0.7.0：可选 inline 延时；不写 = 1500ms。只认 inline（不吞后面的参数）。
                    let ms = inline
                        .as_deref()
                        .and_then(|v| v.trim().parse::<u64>().ok())
                        .unwrap_or(K_TEST_HOOK_DELAY_MS)
                        .clamp(100, 120_000);
                    c.test_capture_drop = Some(ms);
                }
                "--test-capture-fail-hr" => {
                    // v0.7.0：`<delay_ms>:<hr>`（hr 支持 `0x887A0026` / 十进制，可重复）。
                    if let Some(v) = take(&mut i) {
                        if let Some((d, h)) = v.trim().split_once(':') {
                            if let Ok(delay) = d.trim().parse::<u64>() {
                                if let Some(hr) = parse_u32_hex(h.trim()) {
                                    c.test_capture_fail_hr.push((delay, hr));
                                } else {
                                    logline!("test hook: --test-capture-fail-hr 无法解析 hr={h:?}");
                                }
                            }
                        }
                    }
                }
                "--test-wgc-freeze" => {
                    let ms = inline
                        .as_deref()
                        .and_then(|v| v.trim().parse::<u64>().ok())
                        .unwrap_or(K_TEST_HOOK_DELAY_MS)
                        .clamp(100, 120_000);
                    c.test_wgc_freeze = Some(ms);
                }
                "--test-gfx-lost" => {
                    // debug only；release 构建忽略（见 run() 日志）。
                    let ms = inline
                        .as_deref()
                        .and_then(|v| v.trim().parse::<u64>().ok())
                        .unwrap_or(K_TEST_HOOK_DELAY_MS)
                        .clamp(100, 120_000);
                    c.test_gfx_lost = Some(ms);
                }
                "--test-monitors" => {
                    if let Some(v) = take(&mut i) {
                        c.test_monitors = Some(v);
                    }
                }
                "--test-monitors-switch" => {
                    if let Some(v) = take(&mut i) {
                        if let Some((d, json)) = v.trim().split_once(':') {
                            if let Ok(delay) = d.trim().parse::<u64>() {
                                c.test_monitors_switch.push((delay, json.to_string()));
                            }
                        }
                    }
                }
                "--test-start-monitor" => {
                    if let Some(v) = take(&mut i) {
                        c.test_start_monitor = Some(v.trim().to_string());
                    }
                }
                "--test-set-position" => {
                    if let Some(v) = take(&mut i) {
                        if let Some((d, xy)) = v.trim().split_once(':') {
                            let parts: Vec<&str> = xy.split(',').collect();
                            if parts.len() >= 2 {
                                if let (Ok(delay), Ok(x), Ok(y)) = (
                                    d.trim().parse::<u64>(),
                                    parts[0].trim().parse::<i32>(),
                                    parts[1].trim().parse::<i32>(),
                                ) {
                                    c.test_set_position = Some((delay, x, y));
                                }
                            }
                        }
                    }
                }
                "--test-dpi-change" => {
                    if let Some(v) = take(&mut i) {
                        if let Some((d, s)) = v.trim().split_once(':') {
                            if let (Ok(delay), Ok(scale)) = (d.trim().parse::<u64>(), s.trim().parse::<f32>())
                            {
                                if (0.5..=4.0).contains(&scale) {
                                    c.test_dpi_change.push((delay, scale));
                                }
                            }
                        }
                    }
                }
                "--recovered" => c.recovered = true,
                "--test-jump-notice" => {
                    // v0.6.11 验收钩子：`<delay_ms>:<idx>` 直接触发一次消息跳转（不点桌面）。
                    if let Some(v) = take(&mut i) {
                        if let Some((d, idx)) = v.trim().split_once(':') {
                            if let (Ok(delay), Ok(idx)) =
                                (d.trim().parse::<u64>(), idx.trim().parse::<usize>())
                            {
                                c.test_jump_notice = Some((delay, idx));
                            }
                        }
                    }
                }
                "--test-click-row" => {
                    // v0.7.1 验收钩子：`<delay_ms>:<idx>` 直接触发一次列表行点击。
                    if let Some(v) = take(&mut i) {
                        if let Some((d, idx)) = v.trim().split_once(':') {
                            if let (Ok(delay), Ok(idx)) =
                                (d.trim().parse::<u64>(), idx.trim().parse::<usize>())
                            {
                                c.test_click_row = Some((delay, idx));
                            }
                        }
                    }
                }
                  "--test-list-hit" => {
                    // v0.16.0 验收钩子：`<delay_ms>:<row:N|remove:N|add>` → 直接走 activate_list_hit。
                    if let Some(v) = take(&mut i) {
                        if let Some((d, spec)) = v.trim().split_once(':') {
                            if let Ok(delay) = d.trim().parse::<u64>() {
                                c.test_list_hit = Some((delay, spec.trim().to_string()));
                            }
                        }
                    }
                }
                "--test-click-tab" => {
                    // v0.15.0 验收钩子：`<delay_ms>:<tab>` 到点走真实 activate_bar(Tab) 路径切 tab（高度过渡验收）。
                    if let Some(v) = take(&mut i) {
                        if let Some((d, name)) = v.trim().split_once(':') {
                            if let Ok(delay) = d.trim().parse::<u64>() {
                                // v0.22.0：原始选择器（支持内置名 / plugin / plugin:<id> / plugin:<N> / builtin:*），运行期按当前 tabs 解析
                                c.test_click_tab = Some((delay, name.trim().to_string()));
                            }
                        }
                    }
                }
                "--test-drop-files" => {
                    // v0.16.0 验收钩子：`<delay_ms>:<path1;path2;…>` → 走与 WM_DROPFILES 相同的暂存路径。
                    if let Some(v) = take(&mut i) {
                        if let Some((d, rest)) = v.trim().split_once(':') {
                            if let Ok(delay) = d.trim().parse::<u64>() {
                                let paths: Vec<String> = rest
                                    .split(';')
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .collect();
                                if !paths.is_empty() {
                                    c.test_drop_files = Some((delay, paths));
                                }
                            }
                        }
                    }
                }
                "--test-drop-hdrop" => {
                    // v0.16.0 验收钩子：`<delay_ms>:<path1;path2;…>` → 进程内构造真实 HDROP，走 WM_DROPFILES 同一处理函数。
                    if let Some(v) = take(&mut i) {
                        if let Some((d, rest)) = v.trim().split_once(':') {
                            if let Ok(delay) = d.trim().parse::<u64>() {
                                let paths: Vec<String> = rest
                                    .split(';')
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(str::to_string)
                                    .collect();
                                if !paths.is_empty() {
                                    c.test_drop_hdrop = Some((delay, paths));
                                }
                            }
                        }
                    }
                }
        "--test-channel" => {
                    // v0.6.13 验收钩子：`<delay_ms>:<flash:app 或 msg:app|title|body|row_key>`。
                    if let Some(v) = take(&mut i) {
                        if let Some((d, script)) = v.trim().split_once(':') {
                            if let Ok(delay) = d.trim().parse::<u64>() {
                                c.test_channel.push((delay, script.to_string()));
                            }
                        }
                    }
                }
                "--test-plugin" => {
                    // v0.18.0 验收钩子：`<delay_ms>:<spec>` → 走插件中心同一 plugin:: 函数（import:/toggle:/command:/download:…）。
                    if let Some(v) = take(&mut i) {
                        if let Some((d, spec)) = v.trim().split_once(':') {
                            if let Ok(delay) = d.trim().parse::<u64>() {
                                c.test_plugin.push((delay, spec.trim().to_string()));
                            }
                        }
                    }
                }
                  "--test-plugin-input" => {
                      // v0.25.0 验收钩子：`<delay_ms>:<plugin_id>:<field>=<text>`。
                      if let Some(v) = take(&mut i) {
                          if let Some((d, rest)) = v.trim().split_once(':') {
                              if let Ok(delay) = d.trim().parse::<u64>() {
                                  if let Some((pid, ft)) = rest.split_once(':') {
                                      if let Some((field, text)) = ft.split_once('=') {
                                          c.test_plugin_input.push((
                                              delay,
                                              pid.trim().to_string(),
                                              field.trim().to_string(),
                                              text.to_string(),
                                          ));
                                      }
                                  }
                              }
                          }
                      }
                  }
                  "--test-title-action" => {
                      // v0.26.1 验收钩子：`<delay_ms>` → 剪贴板标题行右上角扩展入口（打开/关闭）。
                      if let Some(v) = take(&mut i) {
                          if let Ok(ms) = v.trim().parse::<u64>() {
                              c.test_title_action.push(ms);
                          }
                      }
                  }
                  "--test-more-pick" => {
                    // v0.22.0 验收钩子：`<delay_ms>:<token|label>` 在「…」隐藏项里选一项切页（不弹阻塞菜单）
                    if let Some(v) = take(&mut i) {
                        if let Some((d, spec)) = v.trim().split_once(':') {
                            if let Ok(delay) = d.trim().parse::<u64>() {
                                c.test_more_pick = Some((delay, spec.trim().to_string()));
                            }
                        }
                    }
                }
                "--test-tab" => {
                    // 验收钩子：启动即选中指定 tab（dump 用；默认仍从「媒体」开始）。
                    if let Some(v) = take(&mut i) {
                        // v0.22.0：原始选择器；plugin / plugin:<id> / plugin:<N> / builtin:* / 内置名
                        c.test_tab = Some(v.trim().to_string());
                    }
                }
                _ => {}
            }
            i += 1;
        }
        c
    }
}

// ---------------------------------------------------------------- App

// ---------------------------------------------------------------- 拖拽性能埋点（--perf-log）

/// 分位数：p 用 0..1（0.95 = p95）。样本为空返回 0。
fn pctl(v: &[f64], p: f64) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.total_cmp(b));
    let idx = (((s.len() - 1) as f64) * p).round() as usize;
    s[idx.min(s.len() - 1)]
}

fn stat3(v: &[f64]) -> (f64, f64, f64) {
    // (avg, p95, max)
    if v.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    let avg = v.iter().sum::<f64>() / v.len() as f64;
    (avg, pctl(v, 0.95), v.iter().cloned().fold(0.0, f64::max))
}

fn stat4(v: &[f64]) -> (f64, f64, f64, f64) {
    // (avg, p50, p95, max)
    (stat3(v).0, pctl(v, 0.50), stat3(v).1, stat3(v).2)
}

/// task-60：标准差（动画帧间隔抖动用）。
fn stat_std(v: &[f64]) -> f64 {
    if v.len() < 2 {
        return 0.0;
    }
    let avg = v.iter().sum::<f64>() / v.len() as f64;
    (v.iter().map(|x| (x - avg) * (x - avg)).sum::<f64>() / v.len() as f64).sqrt()
}

/// task-60：探测显示器刷新率（Hz）。
/// 优先用当前显示模式（`EnumDisplaySettingsW` 的 dmDisplayFrequency，锁屏/空闲也准），
/// 失败才回退到 `DwmFlush` 相邻间隔中位数。
fn detect_refresh_hz() -> f64 {
    // 1) 当前显示模式（主显示器）
    unsafe {
        let mut dm = std::mem::zeroed::<DEVMODEW>();
        dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        if EnumDisplaySettingsW(PCWSTR::null(), ENUM_CURRENT_SETTINGS, &mut dm).as_bool() {
            let hz = dm.dmDisplayFrequency as f64;
            if hz >= 20.0 {
                return hz;
            }
        }
    }
    // 2) 回退：DwmFlush 周期中位数
    let mut samples: Vec<f64> = Vec::new();
    let mut prev = 0i64;
    for _ in 0..8 {
        let ok = unsafe { DwmFlush() }.is_ok();
        let now = qpc();
        if ok && prev != 0 {
            let us = qpc_us(now - prev);
            if (500.0..40_000.0).contains(&us) {
                samples.push(us);
            }
        }
        prev = now;
    }
    if samples.is_empty() {
        return 60.0;
    }
    samples.sort_by(|a, b| a.total_cmp(b));
    let period_us = samples[samples.len() / 2];
    let hz = 1_000_000.0 / period_us;
    const KNOWN: [f64; 14] = [
        24.0, 30.0, 50.0, 60.0, 72.0, 75.0, 90.0, 100.0, 120.0, 144.0, 165.0, 180.0, 240.0, 360.0,
    ];
    let mut best = hz;
    let mut best_d = 4.0;
    for k in KNOWN {
        let d = (hz - k).abs();
        if d < best_d && d < k * 0.05 {
            best_d = d;
            best = k;
        }
    }
    best
}

/// task-60：动画帧目标周期（µs）。
/// `anim_fps=0` → 跟随刷新率（1 个刷新周期）；否则按目标 fps 算周期，
/// 并**量化到刷新周期的整数倍**（240Hz：60fps=4 周期 16.667ms、120fps=2 周期 8.333ms）。
fn anim_frame_period_us(anim_fps: u32, refresh_hz: f64) -> f64 {
    let rp = 1_000_000.0 / refresh_hz.max(1.0);
    let target = if anim_fps == 0 {
        rp
    } else {
        1_000_000.0 / anim_fps.max(1) as f64
    };
    let n = (target / rp).round().max(1.0);
    rp * n
}

// ---------------------------------------------------------------- v0.8 帧率上限（纯函数，单测覆盖）

/// v0.8：**内容重绘**（歌词擦除/滚动等局部重绘）的独立帧率上限。
///
/// 用户确认口径：「内容重绘单独封顶 60（= min(60, 帧率上限)）」——动画 present 与抓屏采样按
/// 用户选的帧率上限，但歌词/进度等内容重绘不跟着放大（实测 120 档会把歌词块重绘从 ~30/s
/// 拉到 ~108/s，白烧约 2 倍 CPU）。
const K_CONTENT_REDRAW_MAX_FPS: f64 = 60.0;

/// v0.8：实际生效帧率档位（`Settings::frame_rate_cap` + 岛所在显示器刷新率）。
///
/// - `0`（无上限）→ 0（调用方按显示器刷新率换算周期）；
/// - `120` 但刷新率 <118Hz → 回落 60（用户要求：120 选项在低刷屏上不可用）；
/// - 其它（30/60）原样返回。
fn effective_frame_cap(cap: u32, refresh_hz: f64) -> u32 {
    if cap == 120 && refresh_hz < settings_content::K_FRAME_RATE_120_MIN_HZ {
        60
    } else {
        cap
    }
}

/// v0.8：帧率档位 → present/抓屏采样周期（µs）。`cap==0` = 跟随显示器刷新率。
///
/// 注意：`--test-fps` 钩子（debug only）会覆盖本函数结果用于测量，见 `App::present_period_us`。
fn frame_cap_period_us(cap: u32, refresh_hz: f64) -> f64 {
    let hz = if cap == 0 { refresh_hz.max(1.0) } else { cap.max(1) as f64 };
    (1_000_000.0 / hz).max(1_000.0)
}

/// v0.8：内容重绘最小间隔（µs）= `1e6 / min(60, 有效帧率)`。
///
/// 有效帧率 = 无上限时用显示器刷新率，否则用档位值；再与 60 取小。
fn content_redraw_gap_us(cap: u32, refresh_hz: f64) -> f64 {
    let effective_hz = if cap == 0 { refresh_hz.max(1.0) } else { cap.max(1) as f64 };
    let fps = effective_hz.min(K_CONTENT_REDRAW_MAX_FPS).max(1.0);
    1_000_000.0 / fps
}

/// v0.8：岛**所在显示器**的当前刷新率（Hz）。
///
/// 需求明确：必须用岛所在屏，不能取主屏（本机有 120Hz 主屏 + 144Hz/165Hz 的其它屏/虚拟屏）。
/// 路径：`MonitorFromWindow(hwnd)` → `GetMonitorInfoW`（MONITORINFOEXW.szDevice）→
/// `EnumDisplaySettingsW(szDevice, ENUM_CURRENT_SETTINGS).dmDisplayFrequency`。
/// 任一步失败 → 回退旧的 [`detect_refresh_hz`]（主屏 / DwmFlush 中位数）。
fn detect_refresh_hz_for_island(hwnd: HWND) -> f64 {
    unsafe {
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if !mon.is_invalid() {
            let mut mi = MONITORINFOEXW::default();
            mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            let ok = GetMonitorInfoW(mon, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool();
            if ok {
                let end = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(mi.szDevice.len());
                if end > 0 {
                    let mut dm = std::mem::zeroed::<DEVMODEW>();
                    dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
                    if EnumDisplaySettingsW(
                        PCWSTR(mi.szDevice.as_ptr()),
                        ENUM_CURRENT_SETTINGS,
                        &mut dm,
                    )
                    .as_bool()
                    {
                        let hz = dm.dmDisplayFrequency as f64;
                        if hz >= 20.0 {
                            return hz;
                        }
                    }
                }
            }
        }
    }
    detect_refresh_hz()
}

/// 拖动期间的关键性能样本。只有 `--perf-log` 时采集/打印（默认关，生产路径零开销）。
///
/// 统计窗口 = 一次拖动（drag.moved=true 起，到鼠标松开止）：
/// - moves / applies / fills / renders / presents / acquires / acquired
/// - 每段耗时：apply_layout（SetWindowPos+resize）、acquire（AcquireNextFrame 本身）、
///   整屏 copy、区域 fill、render（含 draw/present）、present
/// - Present 间隔分布（>33ms 的个数 = 卡顿帧）
/// - 背景刷新延迟：最后一次窗口移动 → 抓屏纹理重填完成 / → 下一帧 Present 完成
/// - 背景错位量：任意时刻窗口位置相对「最近一次 Present 时窗口位置」的位移（px）
#[derive(Default)]
struct Perf {
    enabled: bool,
    active: bool,
    /// task-60：动画埋点用的显示器刷新率与动画帧率档位（由 begin_anim 传入）。
    refresh_hz: f64,
    anim_fps_cfg: u32,
    freq: i64,
    t_start: i64,
    moves: u32,
    applies: u32,
    fills: u32,
    renders: u32,
    presents: u32,
    acquires: u32,
    acquired: u32,
    apply_us: Vec<f64>,
    acquire_us: Vec<f64>,
    copy_us: Vec<f64>,
    fill_us: Vec<f64>,
    render_us: Vec<f64>,
    present_us: Vec<f64>,
    /// 拖动期间相邻 Present 的间隔（µs）
    intervals_us: Vec<f64>,
    /// 最后一次窗口移动 → 抓屏纹理重填完成（µs）
    refresh_us: Vec<f64>,
    /// 最后一次窗口移动 → 下一帧 Present 完成（µs）
    vis_refresh_us: Vec<f64>,
    /// 每次移动时：窗口位置相对最近一次 Present 时窗口位置的位移（px）
    misalign_px: Vec<f64>,
    /// Present 时刻「背景内容位置 vs 窗口位置」的真实错位（px）：两者在同一次调用里
    /// 取同一窗口矩形，应恒为 0；用来证明 misalign_px 的 8px 只是「一帧窗口位移」而非错位。
    content_err_px: Vec<f64>,
    /// 最近一次窗口移动完成时刻（QPC）
    last_move_qpc: i64,
    /// 最近一次 Present 时刻 / 窗口位置（anchor 坐标）
    last_present_qpc: i64,
    last_present_win: (i32, i32),
    /// WM_TIMER 实际间隔观测（H5 定时器量化）
    capture_ticks_us: Vec<f64>,
    frame_ticks_us: Vec<f64>,
    last_capture_tick_qpc: i64,
    last_frame_tick_qpc: i64,
    // ---- task-50 动画流畅度埋点：一次动画（展开/收起/tuck 过渡）逐帧记录 ----
    /// 0=无；b'X'=展开 b'C'=收起 b'T'=tuck 过渡
    anim_kind: u8,
    anim_start_qpc: i64,
    anim_last_qpc: i64,
    /// 动画开始 → 首帧 Present 的延迟（µs）
    anim_first_frame_us: f64,
    anim_frames: u32,
    /// 相邻动画帧 Present 的间隔（µs）
    anim_intervals_us: Vec<f64>,
    /// 喂给 spring 的真实 dt（µs）
    anim_dt_us: Vec<f64>,
    /// task-60c tuck CPU 定位：hit_tick 每次耗时（µs）与消息循环唤醒计数。
    hit_us: Vec<f64>,
    loop_wakes: u32,
    /// task-60 Phase 0：逐帧耗时分解（apply_layout 计算 / SetWindowPos / ResizeBuffers /
    /// ensure_capture 纹理重建 / fill / render），用于定位 p95 尖峰来源。
    anim_layout_us: Vec<f64>,
    anim_setwin_us: Vec<f64>,
    anim_resize_us: Vec<f64>,
    anim_capalloc_us: Vec<f64>,
    anim_fill_us: Vec<f64>,
    anim_render_us: Vec<f64>,
    /// task-50b：本段动画的目标 wall 时长（ms）与「wall 50% 时刻的 spring 值」（缓动形状对比用）。
    anim_target_ms: f64,
    anim_mid_spring: f64,
}

impl Perf {
    /// 样本直方图（按给定分界，最后一档 >= 最后一个边界）。
    fn hist(v: &[f64], edges: &[f64]) -> String {
        let mut counts = vec![0usize; edges.len() + 1];
        for &x in v {
            let mut placed = false;
            for (i, &e) in edges.iter().enumerate() {
                if x < e {
                    counts[i] += 1;
                    placed = true;
                    break;
                }
            }
            if !placed {
                if let Some(last) = counts.last_mut() {
                    *last += 1;
                }
            }
        }
        counts
            .iter()
            .map(|c| c.to_string())
            .collect::<Vec<_>>()
            .join(",")
    }

    fn new(enabled: bool) -> Perf {
        Perf {
            enabled,
            freq: qpc_freq(),
            t_start: qpc(),
            ..Default::default()
        }
    }

    fn us(&self, delta: i64) -> f64 {
        if self.freq <= 0 {
            0.0
        } else {
            delta as f64 * 1_000_000.0 / self.freq as f64
        }
    }

    fn begin_drag(&mut self, win: (i32, i32)) {
        if !self.enabled || self.active {
            return;
        }
        self.active = true;
        self.t_start = qpc();
        self.last_present_win = win;
        self.last_present_qpc = 0;
        self.moves = 0;
        self.applies = 0;
        self.fills = 0;
        self.renders = 0;
        self.presents = 0;
        self.acquires = 0;
        self.acquired = 0;
        self.apply_us.clear();
        self.acquire_us.clear();
        self.copy_us.clear();
        self.fill_us.clear();
        self.render_us.clear();
        self.present_us.clear();
        self.intervals_us.clear();
        self.refresh_us.clear();
        self.vis_refresh_us.clear();
        self.misalign_px.clear();
        self.content_err_px.clear();
        self.last_move_qpc = 0;
        self.last_present_qpc = 0;
        logline!("perf drag_begin");
    }

    /// 一次拖动结束：打印汇总（每个指标一行，便于 grep/脚本解析）。
    fn end_drag(&mut self) {
        if !self.enabled || !self.active {
            return;
        }
        self.active = false;
        let dur_ms = self.us(qpc() - self.t_start) / 1000.0;
        logline!(
            "perf drag_summary dur_ms={:.0} moves={} applies={} fills={} renders={} presents={} acquires={} acquired={}",
            dur_ms,
            self.moves,
            self.applies,
            self.fills,
            self.renders,
            self.presents,
            self.acquires,
            self.acquired
        );
        let (a, p, m) = stat3(&self.apply_us);
        logline!("perf apply_us n={} avg={:.1} p95={:.1} max={:.1}", self.apply_us.len(), a, p, m);
        let (a, p, m) = stat3(&self.acquire_us);
        logline!("perf acquire_us n={} avg={:.3} p95={:.3} max={:.3}", self.acquire_us.len(), a, p, m);
        let (a, p, m) = stat3(&self.copy_us);
        logline!("perf copy_desktop_us n={} avg={:.1} p95={:.1} max={:.1}", self.copy_us.len(), a, p, m);
        let (a, p, m) = stat3(&self.fill_us);
        logline!("perf fill_region_us n={} avg={:.1} p95={:.1} max={:.1}", self.fill_us.len(), a, p, m);
        let (a, p, m) = stat3(&self.render_us);
        logline!("perf render_us n={} avg={:.1} p95={:.1} max={:.1}", self.render_us.len(), a, p, m);
        let (a, p, m) = stat3(&self.present_us);
        logline!("perf present_us n={} avg={:.1} p95={:.1} max={:.1}", self.present_us.len(), a, p, m);
        let (a, p50, p95, m) = stat4(&self.intervals_us);
        let over33 = self.intervals_us.iter().filter(|&&x| x > 33_000.0).count();
        logline!(
            "perf interval_us n={} avg={:.1} p50={:.1} p95={:.1} max={:.1} over33ms={}",
            self.intervals_us.len(),
            a,
            p50,
            p95,
            m,
            over33
        );
        logline!(
            "perf interval_hist_ms bucket_edges=<16.7,<20,<25,<33,<50,<100,>=100 counts={}",
            Perf::hist(&self.intervals_us, &[16_700.0, 20_000.0, 25_000.0, 33_000.0, 50_000.0, 100_000.0])
        );
        let (a, p, m) = stat3(&self.refresh_us);
        logline!("perf refresh_fill_us n={} avg={:.1} p95={:.1} max={:.1}", self.refresh_us.len(), a, p, m);
        let (a, p, m) = stat3(&self.vis_refresh_us);
        logline!("perf refresh_present_us n={} avg={:.1} p95={:.1} max={:.1}", self.vis_refresh_us.len(), a, p, m);
        let (a, p, m) = stat3(&self.misalign_px);
        logline!("perf misalign_px n={} avg={:.1} p95={:.1} max={:.1}", self.misalign_px.len(), a, p, m);
        logline!(
            "perf misalign_meaning \"每帧窗口位移(=相邻两次Present之间窗口移动的距离)\""
        );
        let (a, p, m) = stat3(&self.content_err_px);
        logline!(
            "perf content_err_px n={} avg={:.3} p95={:.3} max={:.3} (Present 时刻 背景快照位置 vs 窗口位置)",
            self.content_err_px.len(),
            a,
            p,
            m
        );
        logline!("perf drag_end");
    }

    // ---------------------------------------------------------- task-50：动画帧埋点

    /// 动画开始（展开/收起/tuck 过渡）：重置逐帧样本。
    fn begin_anim(&mut self, kind: u8, target_ms: f64, refresh_hz: f64, anim_fps_cfg: u32) {
        if !self.enabled {
            return;
        }
        self.anim_kind = kind;
        self.refresh_hz = refresh_hz;
        self.anim_fps_cfg = anim_fps_cfg;
        self.anim_target_ms = target_ms;
        self.anim_mid_spring = -1.0;
        self.anim_start_qpc = qpc();
        self.anim_last_qpc = 0;
        self.anim_first_frame_us = 0.0;
        self.anim_frames = 0;
        self.anim_intervals_us.clear();
        self.anim_dt_us.clear();
        logline!("perf anim_begin kind={}", kind as char);
    }

    /// 动画帧 Present 后调用：记录帧间隔 / 尺寸 / spring 值（逐帧日志供时间轴对齐）。
    fn note_anim_frame(&mut self, t_present: i64, _size: (i32, i32), spring: f64, dt_us: f64) {
        if !self.enabled || self.anim_kind == 0 {
            return;
        }
        // 缓动形状对比：记录 wall 50% 时刻的 spring 值（与旧版同口径比较）。
        if self.anim_mid_spring < 0.0 {
            let elapsed_ms = self.us(t_present - self.anim_start_qpc) / 1000.0;
            if elapsed_ms >= self.anim_target_ms * 0.5 {
                self.anim_mid_spring = spring;
            }
        }
        self.anim_frames += 1;
        let interval = if self.anim_last_qpc != 0 {
            self.us(t_present - self.anim_last_qpc)
        } else {
            0.0
        };
        if self.anim_last_qpc == 0 {
            self.anim_first_frame_us = self.us(t_present - self.anim_start_qpc);
        } else {
            self.anim_intervals_us.push(interval);
        }
        // 动画帧（task-50）：只收集统计，不逐帧写日志——60fps 下每帧写日志的磁盘 IO 会
        // 反过来制造 20~40ms 的帧间隔尖峰（测量伪影）。逐帧时间轴在需要时用 ev render 看。
        self.anim_last_qpc = t_present;
        self.anim_dt_us.push(dt_us);
    }

    /// 动画结束：打印帧数/时长/帧间隔分布（验收数字，可直接 grep）。
    fn end_anim(&mut self) {
        if !self.enabled || self.anim_kind == 0 {
            return;
        }
        let kind = self.anim_kind as char;
        self.anim_kind = 0;
        let dur_ms = self.us(qpc() - self.anim_start_qpc) / 1000.0;
        let n = self.anim_intervals_us.len();
        let (a, p50, p95, m) = stat4(&self.anim_intervals_us);
        let over33 = self.anim_intervals_us.iter().filter(|&&x| x > 33_000.0).count();
        let (dt_a, _, dt_m) = stat3(&self.anim_dt_us);
        // task-60：实测 fps 与抖动（帧间隔标准差），用于验证"呈现对齐刷新周期整数倍"。
        let fps_measured = self.anim_frames as f64 / (dur_ms / 1000.0).max(0.001);
        let jitter_std = stat_std(&self.anim_intervals_us);
        // 理论 60fps 帧数 = 时长/16.7ms；达成率 = 实际帧数 / 理论帧数
        let expect = (dur_ms / 16.7).max(1.0);
        logline!(
            "perf anim_summary kind={} frames={} dur_ms={:.1} fps={:.1} jitter_std_us={:.1} refresh_hz={:.0} anim_fps_cfg={} first_frame_us={:.1} expect60fps={:.1} ratio={:.3} target_ms={:.0} spring@50pct={:.4}",
            kind,
            self.anim_frames,
            dur_ms,
            fps_measured,
            jitter_std,
            self.refresh_hz,
            self.anim_fps_cfg,
            self.anim_first_frame_us,
            expect,
            self.anim_frames as f64 / expect,
            self.anim_target_ms,
            self.anim_mid_spring
        );
        logline!(
            "perf anim_interval_us n={} avg={:.1} p50={:.1} p95={:.1} max={:.1} over33ms={}",
            n,
            a,
            p50,
            p95,
            m,
            over33
        );
        logline!(
            "perf anim_interval_hist_ms bucket_edges=<16.7,<20,<25,<33,<50,<100,>=100 counts={}",
            Perf::hist(
                &self.anim_intervals_us,
                &[16_700.0, 20_000.0, 25_000.0, 33_000.0, 50_000.0, 100_000.0]
            )
        );
        logline!(
            "perf anim_dt_us n={} avg={:.1} max={:.1}",
            self.anim_dt_us.len(),
            dt_a,
            dt_m
        );
        // task-60 Phase 0：逐帧耗时分解（定位 p95 尖峰来源：SetWindowPos / ResizeBuffers / 纹理重建）。
        let (wa, wp, wm) = stat3(&self.anim_setwin_us);
        let (ra, rp, rm) = stat3(&self.anim_resize_us);
        let (ca, cp, cm) = stat3(&self.anim_capalloc_us);
        let (fa, _, fm) = stat3(&self.anim_fill_us);
        let (xa, xp, xm) = stat3(&self.anim_render_us);
        logline!(
            "perf anim_breakdown_us n={} setwin avg={:.1} p95={:.1} max={:.1} | resize avg={:.1} p95={:.1} max={:.1} | capalloc avg={:.1} p95={:.1} max={:.1} | fill avg={:.1} max={:.1} | render avg={:.1} p95={:.1} max={:.1}",
            self.anim_render_us.len(),
            wa, wp, wm,
            ra, rp, rm,
            ca, cp, cm,
            fa, fm,
            xa, xp, xm
        );
    }

    /// 每 5 秒打印一次 WM_TIMER 实际间隔（验证 15.625ms 量化假设）。
    fn log_timer_quantization(&mut self) {
        if !self.enabled {
            return;
        }
        if !self.capture_ticks_us.is_empty() {
            let (a, p, m) = stat3(&self.capture_ticks_us);
            let n = self.capture_ticks_us.len();
            logline!(
                "perf timer_capture n={} avg_us={:.1} p95_us={:.1} max_us={:.1}",
                n,
                a,
                p,
                m
            );
            logline!(
                "perf timer_capture_hist_us edges=<16000,<32000,<47500,<62500,<100000,<200000,>=200000 counts={}",
                Perf::hist(
                    &self.capture_ticks_us,
                    &[16_000.0, 32_000.0, 47_500.0, 62_500.0, 100_000.0, 200_000.0]
                )
            );
            self.capture_ticks_us.clear();
        }
        if !self.frame_ticks_us.is_empty() {
            let (a, p, m) = stat3(&self.frame_ticks_us);
            let n = self.frame_ticks_us.len();
            logline!(
                "perf timer_frame n={} avg_us={:.1} p95_us={:.1} max_us={:.1}",
                n,
                a,
                p,
                m
            );
            logline!(
                "perf timer_frame_hist_us edges=<16000,<20000,<33000,<50000,>=50000 counts={}",
                Perf::hist(&self.frame_ticks_us, &[16_000.0, 20_000.0, 33_000.0, 50_000.0])
            );
            self.frame_ticks_us.clear();
        }
    }
}

// ---------------------------------------------------------------- 精确定时器（winmm 动态加载）

/// 当前是否处于 timeBeginPeriod(1) 状态（只在 UI 线程改）。
static TIMER_RES_1MS: AtomicBool = AtomicBool::new(false);

/// QPC 差值 → 微秒。
fn qpc_us(delta: i64) -> f64 {
    let freq = qpc_freq();
    if freq <= 0 {
        0.0
    } else {
        delta as f64 * 1_000_000.0 / freq as f64
    }
}

/// task-50b：模拟一条 spring 从 `from` 到 `to` 落定需要多少「模拟毫秒」。
/// 与 `Spring::step` 的 1ms 子步积分同源，用来反推动画时间缩放 k = sim_settle / 目标 wall 时长。
fn spring_settle_ms(tuning: spring::Tuning, from: f64, to: f64) -> f64 {
    let mut s = spring::Spring::new(tuning);
    s.value = from;
    s.target = to;
    s.velocity = 0.0;
    let mut ms = 0.0f64;
    while ms < 5000.0 {
        if !s.step(0.001) {
            break;
        }
        ms += 1.0;
    }
    ms.max(1.0)
}

/// v0.15.1：一条 spring 从 0→1 的最大过冲值（≥1；`OPEN_TUNING` ≈1.015、`CLOSE_TUNING` ≈1.0006）。
/// 切 tab 的 stage 高度按 `from + (to-from)*peak` 预留，保证生长弹簧的过冲不会被 stage 窗口裁掉。
  fn spring_peak(tuning: spring::Tuning) -> f64 {
    let mut s = spring::Spring::new(tuning);
    s.value = 0.0;
    s.restart(1.0);
    let mut ms = 0.0f64;
    while ms < 5000.0 {
        if !s.step(0.001) {
            break;
        }
        ms += 1.0;
    }
      s.peak.max(1.0)
  }

  /// v0.20.0：展开/收起动画 stage 的额外边距（CSS px）——`(每侧, 底部)`。
  ///
  /// 旧版 stage 恰为展开后目标尺寸：`OPEN_TUNING` 过冲（peak>1）时面板 w/h 超过 stage，被窗口边界
  /// 裁掉圆角（展开后段 4 个角变成直角 / 超出圆角线）。这里按实际尺寸差 × 过冲比例 + pad 预留：
    /// - **v0.20.2：左右不再留边（side = 0）**——stage 宽 = 展开目标宽；宽度过冲在 apply_layout 夹到目标宽。
    ///   这样展开结束退出 stage 时窗口 x / 宽度不变（只缩小底部透明边距高度），DWM 旧帧不会在右移后的
    ///   窗口原点显示 → 消除“展开刚完成整体向右闪一下”；四角仍完整（面板宽=窗口宽，圆角在窗内）。
  /// - 底部留 `(eh-ch)*f + pad`：顶部固定、向下生长，过冲高度落在底部边距内；
  /// - `f = peak - 1`（`spring_peak(OPEN_TUNING)`，实测 ≈0.015；测试守护覆盖）。
  /// stage 始终带边距（含切 tab / tuck / 快照区域），这样动画前的桌面快照区域、WGC 快照都覆盖动画范围。
/// v0.20.2：stage 内面板尺寸夹取。宽度夹到 stage 宽（stage 宽=展开目标宽）：宽度不做过冲（否则要么裁角、
/// 要么结束时要水平移窗）；高度允许在底部边距内过冲（stage 高=目标高+底部边距）。→ 展开结束窗口 x/宽度不变，
/// 旧 stage 帧与新静态帧在水平方向完全对齐，DWM 即使迟一帧也只看到同样的内容（不会右闪）。
fn clamp_stage_panel(w: i32, h: i32, stage_w: i32, stage_h: i32) -> (i32, i32) {
    (w.min(stage_w).max(1), h.min(stage_h).max(1))
}

  fn stage_margins_css(
      collapsed_w: f64,
      expanded_w: f64,
      collapsed_h: f64,
      expanded_h: f64,
  ) -> (f64, f64) {
      use std::sync::OnceLock;
      static FRAC: OnceLock<f64> = OnceLock::new();
      let f = *FRAC.get_or_init(|| (spring_peak(spring::OPEN_TUNING) - 1.0).max(0.0));
        let _ = (collapsed_w, expanded_w);
        let side = 0.0; // v0.20.2: no horizontal margin (stage width = target width); width overshoot is clamped
      let bottom = ((expanded_h - collapsed_h).max(0.0) * f) + K_STAGE_MARGIN_PAD_CSS;
      (side, bottom)
  }

/// 动态取 winmm 的 timeBeginPeriod/timeEndPeriod。
/// （Cargo.toml 里没有 Win32_System_Timer feature；按 capture.rs 取 SetWindowCompositionAttribute
/// 的同样办法拿导出函数，避免为一个 API 改依赖。）
unsafe fn winmm_period_fn(name: &[u8]) -> Option<unsafe extern "system" fn(u32) -> u32> {
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    static WINMM: std::sync::OnceLock<isize> = std::sync::OnceLock::new();
    let h = *WINMM.get_or_init(|| unsafe {
        let dll = wide("winmm.dll");
        LoadLibraryW(PCWSTR::from_raw(dll.as_ptr()))
            .map(|m| m.0 as isize)
            .unwrap_or(0)
    });
    if h == 0 {
        return None;
    }
    let proc = GetProcAddress(
        HMODULE(h as *mut c_void),
        windows::core::PCSTR::from_raw(name.as_ptr()),
    )?;
    Some(std::mem::transmute(proc))
}

/// 交互/动画期间把系统定时器粒度提到 1ms：`WM_TIMER` 不再被 15.625ms 取整
/// （否则 33ms→46.875ms≈21.3fps、16ms→15.6/31.25ms 交替）。退出交互立即恢复，空闲功耗不变。
fn set_timer_resolution_1ms(on: bool) {
    if on == TIMER_RES_1MS.load(Ordering::Relaxed) {
        return;
    }
    let mut ok = false;
    unsafe {
        if on {
            if let Some(f) = winmm_period_fn(b"timeBeginPeriod\0") {
                ok = f(1) == 0;
            }
        } else if let Some(f) = winmm_period_fn(b"timeEndPeriod\0") {
            ok = f(1) == 0;
        }
    }
    // 只打首次生效结果（诊断定时器量化用）；失败不影响功能，只是节拍可能退回 15.625ms 粒度。
    if on {
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if !LOGGED.swap(true, Ordering::Relaxed) {
            logline!("timer resolution 1ms on ok={} (winmm dynamic load)", ok as i32);
        }
    }
    TIMER_RES_1MS.store(on, Ordering::Relaxed);
}

// ---------------------------------------------------------------- v0.5.13 歌词位置外推 / 滚动动画

/// 本地位置外推时钟 **v2**（延迟修复）：
///
/// SMTC 上报的 `position_ms` 是**整秒量化**且 1~2s 才更新一次（实测 Apple Music：pos=46
/// 连续 1.2s 才变 47，且始终是 1000 的整数倍）。直接拿它画歌词会滞后一个上报周期；
/// 而用「Δpos/Δwall」自校准播放速率又会被量化噪声带偏（v1 实测估出 1.05~1.15 →
/// 外推漂移 + 频繁重锚 → 视觉「忽快忽慢」）。v2 彻底去掉速率猜测：
///
/// - **rate 固定 1.0**（Apple Music 等播放器就是原速；将来要用速率应当从
///   `TryGetPlaybackInfo` 取，不允许猜）。
/// - **秒边界锚定**：`reported` 从 p 阶跃到 p+k（k≥1、正向、且与预测偏差 ≤1.5s）时，
///   认为真实位置在**观察到上报的时刻**刚好跨过 p 秒边界 → 锚点 = `(reported, now)`；
///   上报值不变时按 wall clock ×1.0 外推。这样把「1s 量化台阶」变成「秒边界处的精确锚定」，
///   稳态误差 ≈ 轮询间隔 + SMTC 内部上报延迟。
/// - **重锚策略**：预测与上报偏差 > [`K_LYRIC_RESYNC_MS`]（1.5s）→ 视为 seek/跳转（允许倒退）；
///   播放↔暂停、换歌 → 以新上报重锚；暂停时冻结在当前外推位置（不因量化值倒退）。
/// - **单调性**：非 seek 锚定不回退（基准取 `max(reported, predicted)`，只容忍
///   [`K_LYRIC_MAX_BACK_MS`] 的微小纠偏回退）→ 连续播放时 UI 位置严格单调不减。
///
/// 时间基准 = QPC 微秒（f64）；`tick64` 默认 15.625ms 分辨率会让外推/节流抖一帧。
#[derive(Clone, Debug)]
struct LyricClock {
    /// 当前 track（换歌 → 全部重置）。
    track_key: String,
    /// 锚点：位置 + 时刻（QPC 微秒）。
    base_pos: u64,
    anchor_us: f64,
    playing: bool,
    duration_ms: u64,
    /// 最近一次 SMTC 原始上报值（整秒量化）与观察时刻。
    last_report_pos: u64,
    last_report_us: f64,
    /// 最近一次锚定的时刻（行切换对齐日志用）。
    last_anchor_us: f64,
    /// 首次锚定的 QPC（日志相对 t=0）。
    t0_us: f64,
    /// 诊断计数：锚定次数 / seek 次数。
    anchors: u64,
    seeks: u64,
}

impl Default for LyricClock {
    fn default() -> LyricClock {
        LyricClock {
            track_key: String::new(),
            base_pos: 0,
            anchor_us: 0.0,
            playing: false,
            duration_ms: 0,
            last_report_pos: 0,
            last_report_us: 0.0,
            last_anchor_us: 0.0,
            t0_us: 0.0,
            anchors: 0,
            seeks: 0,
        }
    }
}

/// v0.6.1：歌词渲染位置 = `clamp(base + offset, 0, duration)`。
///
/// - `base_ms`：播放器位置（或 `--test-lyric-pos` 冻结值）；
/// - `offset_ms`：用户歌词偏移（`lyrics_offset_secs × 1000`，可负）；
/// - `duration_ms`：歌曲时长；**0 = 未知** → 只做下限 clamp（0），不上限（避免把整首歌词夹没）；
/// - 用 i64 + saturating_add，极端偏移不溢出/不 panic；任何输入都返回 `0..=duration`。
fn lyric_render_pos_with_offset(base_ms: u64, offset_ms: i64, duration_ms: u64) -> u64 {
    let p = (base_ms as i64).saturating_add(offset_ms).max(0);
    let p = p as u64;
    if duration_ms > 0 {
        p.min(duration_ms)
    } else {
        p
    }
}

/// 一次媒体轮询对外推时钟的影响（诊断 / 验收：秒边界锚定 + 误差）。
#[derive(Clone, Copy, Debug, Default)]
struct LyricPollOutcome {
    /// 换歌 / 首次 / 时长变 / 恢复播放 → 全量重置。
    reset: bool,
    /// 预测与上报偏差 >1.5s → seek / 跳转重锚（允许倒退）。
    seek: bool,
    /// 本轮是否做了锚定（上报值阶跃 / 播放状态变化）。
    anchored: bool,
    /// 本轮是否是**秒边界中点锚定**（v3）：k=1 的整秒阶跃，用 b=(t_prev+t_now)/2 作为边界时刻。
    anchor_mid: bool,
    /// 重锚前的外推位置（UI 在锚定前一刻的位置）。
    predicted_pos: u64,
    /// SMTC 原始上报位置（整秒量化）。
    reported_pos: u64,
    /// 锚点相对时刻（ms，自首次锚定起）。
    t_ms: f64,
    /// 上一次轮询/本次轮询/边界估计 b 的相对时刻（ms，自首次锚定起；仅中点锚定有意义）。
    t_prev_ms: f64,
    t_now_ms: f64,
    b_ms: f64,
    /// 中点锚定的半窗口（ms）= (t_now − t_prev)/2，即边界时刻估计的最大误差。
    half_window_ms: f64,
    /// 锚点让 UI 移动了多少（ms；>0 前跳 / <0 回退；秒边界处通常只有 ±100ms 量级）。
    anchor_step_ms: i64,
    /// 锚定后 `锚点位置 − SMTC 原始值`（ms；量化余量，0..1000）。
    anchor_residual_ms: i64,
    /// 本轮 `UI 位置 − SMTC 原始位置`（ms，重锚前；连续播放时应在 0..≈1000）。
    ui_minus_smtc_ms: i64,
}

impl LyricClock {
    /// 全量重锚（换歌 / 首次 / 时长变化）。时间基准 = QPC 微秒（f64）。
    fn reset(&mut self, now_us: f64, st: &media::MediaState) {
        self.track_key = st.track_key();
        self.base_pos = st.position_ms;
        self.anchor_us = now_us;
        self.playing = st.status == media::PlayStatus::Playing;
        self.duration_ms = st.duration_ms;
        self.last_report_pos = st.position_ms;
        self.last_report_us = now_us;
        self.last_anchor_us = now_us;
        if self.t0_us == 0.0 {
            self.t0_us = now_us;
        }
        self.anchors += 1;
    }

    /// 外推到 `now_us` 的播放位置（暂停 = 冻结；rate 恒 1.0；clamp 到 [0, duration]）。
    fn pos_at(&self, now_us: f64) -> u64 {
        let mut p = self.base_pos;
        if self.playing {
            let dt_us = (now_us - self.anchor_us).max(0.0);
            p = p.saturating_add((dt_us / 1000.0) as u64);
        }
        if self.duration_ms > 0 {
            p.min(self.duration_ms)
        } else {
            p
        }
    }

    /// 日志用的相对时刻（ms，自首次锚定起）。
    fn t_ms(&self, now_us: f64) -> f64 {
        ((now_us - self.t0_us).max(0.0)) / 1000.0
    }

    /// 单调锚定（v2 路径）：非 seek 时基准取 `max(reported, predicted)` → 连续播放时 UI 位置**严格不回退**；
    /// seek / 暂停态用户拖动才允许回退（`allow_backward`）。返回锚点造成的位移（ms；非 seek 时 ≥0）。
    fn anchor(&mut self, now_us: f64, reported: u64, predicted: u64, allow_backward: bool) -> i64 {
        let base = if allow_backward { reported } else { reported.max(predicted) };
        let step = base as i64 - predicted as i64;
        self.base_pos = base;
        self.anchor_us = now_us;
        self.last_anchor_us = now_us;
        self.anchors += 1;
        step
    }

    /// **秒边界中点锚定（v3）**：上报值从 p−1000 阶跃到 p（k=1 整秒），真实跨过 p 秒边界的时刻在
    /// (t_prev, t_now] 内均匀分布 → 取中点 `b = (t_prev+t_now)/2` 作为边界时刻，锚点 `pos(b)=p`，
    /// 之后按 ×1.0 外推（`pos(now)=p+(now−b)`）。边界时刻估计的最大误差 = 半个轮询间隔。
    ///
    /// 单调保护：若按 b 锚定后 now 时刻位置 < 锚定前预测位置，则把基准上移，使 UI 恰好停在预测位置
    ///（不回退；位移记 0）。返回 `(step_now_ms, residual_ms, b_us)`。
    fn anchor_mid(
        &mut self,
        t_prev_us: f64,
        t_now_us: f64,
        reported: u64,
        predicted_now: u64,
    ) -> (i64, i64, f64) {
        let b = 0.5 * (t_prev_us + t_now_us);
        let b = b.min(t_now_us).max(t_prev_us);
        let adv_now = ((t_now_us - b).max(0.0) / 1000.0) as u64;
        let mut base = reported;
        let mut ui_now = reported.saturating_add(adv_now);
        if ui_now < predicted_now {
            base = reported.saturating_add(predicted_now - ui_now);
            ui_now = predicted_now;
        }
        self.base_pos = base;
        self.anchor_us = b;
        self.last_anchor_us = t_now_us;
        self.anchors += 1;
        (ui_now as i64 - predicted_now as i64, base as i64 - reported as i64, b)
    }

    /// 收到一轮 SMTC 快照：秒边界（中点）锚定 / seek 重锚 / 播放状态变化，并给出验收指标。
    fn on_poll(&mut self, now_us: f64, st: &media::MediaState) -> LyricPollOutcome {
        let mut out = LyricPollOutcome::default();
        let playing = st.status == media::PlayStatus::Playing;
        let reported = st.position_ms;
        let key = st.track_key();
        let dur_changed = st.duration_ms != self.duration_ms;
        if !st.available || key != self.track_key || dur_changed {
            self.reset(now_us, st);
            out.reset = true;
            out.reported_pos = reported;
            out.predicted_pos = reported;
            out.t_ms = self.t_ms(now_us);
            return out;
        }
        // v3：上一次轮询（还是旧上报值）的时刻 / 值，用于秒边界中点估计。
        let t_prev = self.last_report_us;
        let p_prev = self.last_report_pos;
        let predicted = self.pos_at(now_us);
        out.predicted_pos = predicted;
        out.reported_pos = reported;
        out.t_ms = self.t_ms(now_us);
        out.t_prev_ms = self.t_ms(t_prev);
        out.t_now_ms = out.t_ms;
        out.ui_minus_smtc_ms = predicted as i64 - reported as i64;
        let delta = reported as i64 - predicted as i64;
        let step = reported as i64 - p_prev as i64;
        let mut do_anchor = false;
        let mut allow_backward = false;
        let mut do_mid = false;
        if !self.playing && playing {
            // 恢复播放：以新上报为锚（暂停期间用户可能拖过进度 → 允许倒退）。
            do_anchor = true;
            allow_backward = true;
            out.reset = true;
        } else if self.playing && !playing {
            // 播放→暂停：冻结在当前外推位置（量化值可能落后，不能回退）；之后按暂停态处理。
            do_anchor = true;
        } else if !playing {
            // 暂停态：只有上报变化（用户在暂停时 seek）才重锚。
            if step != 0 {
                do_anchor = true;
                allow_backward = true;
            }
        } else if step != 0 {
            if delta.abs() > K_LYRIC_RESYNC_MS {
                // 相对预测跳变过大 → seek / 换段，允许倒退重锚（不做中点：跨越多个秒边界）。
                do_anchor = true;
                allow_backward = true;
                out.seek = true;
            } else if step > 0 {
                // 正向阶跃 = SMTC 秒边界。k=1（整秒）→ 中点锚定；k≥2 / 非整秒 → t_now 锚定。
                let k = step / 1_000;
                let rem = step % 1_000;
                if rem == 0 && k == 1 {
                    do_mid = true;
                } else {
                    do_anchor = true;
                }
            }
            // step < 0 且偏差不大：量化噪声/时钟回拨 → 只更新 last_report，继续外推。
        }
        if do_mid {
            let (step_now, residual, b) = self.anchor_mid(t_prev, now_us, reported, predicted);
            out.anchor_step_ms = step_now;
            out.anchor_residual_ms = residual;
            out.anchored = true;
            out.anchor_mid = true;
            out.b_ms = self.t_ms(b);
            out.half_window_ms = ((now_us - t_prev).max(0.0)) / 2000.0;
        } else if do_anchor {
            out.anchor_step_ms = self.anchor(now_us, reported, predicted, allow_backward);
            out.anchored = true;
            out.b_ms = self.t_ms(now_us);
            out.anchor_residual_ms = self.base_pos as i64 - reported as i64;
            if out.seek {
                self.seeks += 1;
            }
        }
        self.last_report_pos = reported;
        self.last_report_us = now_us;
        self.playing = playing;
        self.duration_ms = st.duration_ms;
        out
    }
}

/// 换行滚动动画状态（from → to 的 [`K_LYRIC_SCROLL_MS`] ease-out cubic）。
#[derive(Clone, Copy, Debug)]
struct LyricScrollAnim {
    from: f32,
    to: f32,
    start_us: f64,
}

/// 歌词时钟 / 秒边界锚定统计（`--lyric-trace` 时每 1s 汇总一条）。
#[derive(Default, Debug)]
struct LyricStats {
    /// 每轮 `UI 位置 − SMTC 原始位置`（ms，有符号；连续播放时 0..≈1000）。
    ui_minus_smtc: Vec<i64>,
    /// 每次锚定的 |位移|（ms；秒边界处目标 ≤150ms）。
    anchor_steps: Vec<i64>,
    /// 锚定后 `锚点 − SMTC 原始值` 的余量（ms）。
    anchor_residuals: Vec<i64>,
    /// v3 中点锚定的半窗口（ms）= (t_now−t_prev)/2（边界时刻估计的最大误差）。
    half_windows: Vec<i64>,
    /// 轮询次数 / 锚定次数 / 中点锚定次数 / seek 次数。
    polls: u64,
    anchors: u64,
    mid_anchors: u64,
    seeks: u64,
    last_log_tick: u64,
}

/// v0.7.0：WGC 帧流停摆阈值（连续这么久没有新帧 → 判定 session 失效并重建）。
const K_WGC_STALL_MS: u64 = 2_000;
/// v0.7.0：显示器拓扑兜底轮询间隔（WM_DISPLAYCHANGE / WM_SETTINGCHANGE 之外的 2s 定时比较）。
const K_TOPOLOGY_POLL_MS: u64 = 2_000;
/// v0.7.0 测试钩子默认延时（等启动/首帧/日志就绪）。
const K_TEST_HOOK_DELAY_MS: u64 = 1_500;

/// v0.7.0 抓屏恢复状态机（DDA/WGC 共用）。
///
/// 生命周期：失败 → `active=true`（记 trigger/attempt/开始时刻）→ 按退避尝试重开 →
/// 成功 `reset()` 并打 `capture recovery done`；失败累加 attempt、下一次尝试时间+退避。
/// 恢复期间 `capture`/`wgc` 的最后一帧纹理保留（不黑），`prime_backdrop` 成功才覆盖。
#[derive(Default)]
struct CaptureRecovery {
    active: bool,
    /// 最近一次触发原因（`access_lost` / `monitor_changed` / `topology` / `wgc_stalled` …）。
    trigger: String,
    /// 已尝试重开次数（退避表 index）。
    attempt: u32,
    /// 本轮恢复开始时刻（tick64 ms）。
    started_ms: u64,
    /// 下一次允许尝试重开的 tick64 ms。
    next_retry_ms: u64,
    /// 本轮累计失败/触发次数（日志/诊断用）。
    failures: u32,
}

#[derive(Clone)]
struct SlotIconCache {
    key: String,
    gen: u64,
    bitmap: Option<std::sync::Arc<media_card::CoverBitmap>>,
}

fn builtin_tab_for_token(token: &str) -> Option<media_card::PanelTab> {
    match token {
        "builtin:messages" => Some(media_card::PanelTab::Messages),
        "builtin:media" => Some(media_card::PanelTab::Media),
        "builtin:todo" => Some(media_card::PanelTab::Todo),
        "builtin:clipboard" => Some(media_card::PanelTab::Clipboard),
        _ => None,
    }
}

struct App {
    hwnd: HWND,
    gfx: Gfx,
    capture: Capture,
    /// 建立 duplication 时窗口所在显示器。跨显示器拖动后要重建（缓存纹理属于旧屏）。
    capture_monitor: isize,
    /// 拖动过程中窗口跨到了别的显示器：拖动期间不重填（避免画错位），松手后重建抓屏。
    monitor_changed: bool,
    // ---- v0.7.0：多显示器 / 拓扑 / 抓屏恢复 ----
    /// 当前显示器列表（启动时枚举；`--test-monitors` 时来自注入）。
    monitors: Vec<monitors::MonitorInfo>,
    /// 测试钩子：注入的显示器列表（Some 时所有逻辑查询都用它，不碰真实枚举）。
    monitors_override: Option<Vec<monitors::MonitorInfo>>,
    /// 测试钩子：到点替换显示器列表（走真实拓扑变化路径）。
    test_monitors_switch: Vec<(u64, Vec<monitors::MonitorInfo>)>,
    /// 上次拓扑检查的 tick64 ms。
    topology_check_tick: u64,
    /// WM_DISPLAYCHANGE / WM_SETTINGCHANGE 置位：下一次 hit_tick 立即检查拓扑。
    topology_dirty: bool,
    /// 抓屏恢复状态机。
    recovery: CaptureRecovery,
    /// 设备丢失已处理（防止同一进程内重复触发 restarting/suppressed 日志）。
    device_lost_handled: bool,
    /// v0.7.0 测试钩子到期 tick：丢抓屏源 / WGC 停帧 / 设备丢失 / 注入失败码。
    hook_capture_drop: Option<u64>,
    hook_wgc_freeze: Option<u64>,
    hook_gfx_lost: Option<u64>,
    hook_capture_fail: Vec<(u64, u32)>,
    /// v0.7.0：每屏位置记忆（启动从 position.json 读入；save_position 更新后再原子落盘）。
    positions: Vec<config::SavedMonitorPos>,
    /// v0.7.0 测试钩子：`--test-set-position <delay_ms>:<x>,<y>`（设 anchor + save_position）。
    hook_set_position: Option<(u64, i32, i32)>,
    /// v0.7.0 测试钩子：`--test-dpi-change <delay_ms>:<scale>`（走 on_dpi_changed）。
    hook_dpi_change: Vec<(u64, f32)>,
    /// --capture-wgc 的 WGC 后端（成功打开时 Some；回退 DDA 时 None）。
    wgc: Option<WgcCapture>,
    /// 当前抓屏实际生效后端是否为 WGC（打开/重建/首帧失败会置 false 并回退 DDA）。
    wgc_active: bool,
    /// 用户是否请求 WGC（--capture-wgc）。回退后仍保留，显示器切换/重试时重新尝试。
    wgc_requested: bool,
    /// --probe-log（WGC 后端也要读回平均色做同样的探针日志）。
    probe_log_enabled: bool,
    /// --no-exclude（验收截图用：故意不排除岛，允许自捕获；此时 WGC 仍可使用）。
    capture_no_exclude: bool,
    progress: spring::Spring,
    expanded: bool,
    animating: bool,
    /// v0.15.0：功能区切 tab 时的高度过渡（展开态内展开/收拢）；`None` = 普通展开/收起或无动画。
    resize_anim: Option<TabResizeAnim>,
    /// 窗口 device 尺寸（task-55：窗口 = 面板，无投影留白）。
    width: i32,
    height: i32,
    // task-55：移除岛玻璃投影后窗口 = 面板（pad=0），几何只用 width/height。
    scale: f32,
    size_override: Option<(i32, i32)>,
    /// v0.5.9 自适应展开高度（DIP）：= `clamp(max(settings.expanded_h, required_h), 160, 520)`。
    ///
    /// 由 [`Self::refresh_adaptive_height`] 在展开稳定态/切 tab/改设置/内容变化时重算；
    /// 动画期间冻结（不从数据中途改目标，避免 stage 尺寸与面板目标打架）。
    /// `--size` 测试钩子优先（显式尺寸覆盖时不做自适应，保持旧验收脚本确定性）。
    adaptive_h: i32,
    dump_path: Option<PathBuf>,
    solid: bool,
    cursor_inside: bool,
    outside_ms: i32,
    tray: tray::Tray,
    /// 托盘图标添加失败后的重试计数（最多 K_TRAY_RETRY_MAX 次）。
    tray_retry_attempts: u32,
    last_present_qpc: i64,
    logged_param_state: i32,
    logged_draw: bool,
    /// 上一次打印过的稳定态几何 (width, height)。
    logged_layout: (i32, i32),
    logged_present: bool,
    last_topmost_tick: u64,
    logged_text_error: bool,
    /// DirectWrite + Direct2D 文字层（初始化失败时为 None，程序其余功能照常）。
    text: Option<TextLayer>,
    /// false = 通透（默认，tint=0/light=1）；true = 深色（tint=1.05/light=0）。
    dark_tone: bool,
    /// v0.9.1 系统「应用模式」浅色标记（最近一次检测值；`true` = 浅色）。
    /// 读取失败/尚未检测时按 `true` 处理（→「跟随系统」保底通透）。
    system_light: bool,
    /// v0.11.0 设置窗当前有效明暗（`true` = 深色界面）：启动 / 界面主题设置 / 系统主题变化时更新，
    /// 驱动 `settings_ui::request_ui_theme` 热重绘（与岛玻璃 `dark_tone` 完全独立）。
    ui_theme_dark: bool,
    /// v0.9.1 debug 钩子覆盖值（`Some` = 忽略真实注册表；release 恒 `None`）。
    system_theme_override: Option<bool>,
    /// v0.9.1 debug 钩子：到点模拟系统主题变化（与 `WM_SETTINGCHANGE` 同一热应用路径）。
    hook_system_theme_change: Option<(u64, bool)>,
    /// --no-text：验收时关掉文字层，做像素 diff 证明文字确实有画。
    no_text: bool,
    /// v0.14.0：胶囊音频频谱（WASAPI 环回 → 5 根竖线；懒启动，见 `spectrum.rs`）。
    spectrum: spectrum::SpectrumController,
    /// `--no-spectrum`：禁用频谱（A/B 与排查用）；`--spectrum-log`：诊断日志（~4Hz）。
    no_spectrum: bool,
    spectrum_log: bool,
    /// 频谱上一次可见状态（show/hide 日志 + 切态补一帧）。
    spectrum_was_visible: bool,
    /// v0.14.1：收起媒体态（左封面+右频谱）上一次是否激活（capsule media show/hide 日志 + 切态重绘）。
    capsule_media_was_active: bool,
    /// 诊断日志限频（tick64 毫秒）。
    spectrum_log_tick: u64,
    /// --freeze-backdrop：抓屏只保留首帧（截图验证用）。
    freeze_backdrop: bool,
    /// 文字是否画暗阴影（默认开；--no-text-shadow 关掉做对比截图）。
    text_shadow: bool,
    // ---- v0.5.11 内容颜色自适应：采样岛背后屏幕亮度 → 顶栏/内容区各自白字/黑字 ----
    /// 两区决策状态机（EMA + 滞回 + 最短保持）。
    theme: content_theme::ThemeState,
    /// 本帧生效的决策（dark tone 时强制白字，保证深色玻璃档零回归）。
    theme_decision: content_theme::ThemeDecision,
    /// 最近一次采样 / 日志的 tick64 ms。
    theme_last_sample_tick: u64,
    theme_last_log_tick: u64,
    /// 采样耗时统计（µs）：次数 / 总和 / 最大值（验收 CPU 数据用）。
    theme_sample_n: u32,
    theme_sample_sum_us: f64,
    theme_sample_max_us: f64,
    /// 累计决策切换次数（防闪烁验收日志用）。
    theme_changes: u32,
    /// v0.5.11：轻量亮度采样器（staging 复用；DDA/WGC 抓屏纹理通用）。
    theme_sampler: capture::LumaSampler,
    /// 上次采样读回耗时（µs）。
    theme_last_luma_us: f64,
    /// v0.5.12：强制立即采样（动画结束 / tone 切换 / 尺寸稳定后），跳过 40ms/200ms 网格。
    theme_force_sample: bool,
    /// v0.5.12：上一帧是否在动画中（识别动画结束 → 立即补采一次）。
    theme_prev_animating: bool,
    /// v0.5.12：动画结束 tick64（日志：结束→首次采样的间隔）。
    theme_anim_end_tick: u64,
    /// v0.5.12：本帧采样时刻（日志：采样→决策→重画的 app 侧延迟）。
    theme_sample_tick: u64,
    /// v0.5.12：本帧决策变了、待 text.draw 完成后打"applied"日志。
    theme_changed_pending: bool,
    /// 当前显示的时间/电量（内容不变就不重绘）。
    time_text: String,
    battery_text: String,

    // ---- v0.4 媒体（SMTC 数据层；卡片渲染见下方 card_*）----
    /// SMTC 媒体控制器：惰性初始化 + 变化才返回；轮询在 `frame_tick` 的 `poll_media` 里做。
    media: MediaController,
    /// 最近一次媒体状态（None = 启动至今还没见过会话 / 不可用）。卡片显示条件读这里。
    media_state: Option<media::MediaState>,
    /// 上次媒体轮询的 tick64 ms（展开 500ms / 收起 2s 两档门控）。
    media_poll_tick: u64,

    // ---- v0.5 消息列表 / 待办列表 ----
    /// 通知数据（v050-notify 的 `NotificationController::try_take` 填充；当前数据源恒空，
    /// `--test-notices-demo` 注入 3 条假数据验证渲染）。最新的在前。
    notices: Vec<notifications::Notice>,
    /// 通知控制器（worker 线程 + 缓存；UI 线程只非阻塞 `try_take`）。
    notice_ctl: notifications::NotificationController,
    /// 上次通知轮询的 tick64 ms（1s 门控）。
    notice_poll_tick: u64,
    /// 「消息」tab 首次展开时是否已用 `recent()` 回填过历史通知（`--test-notices-demo` 时直接算已填）。
    notice_recent_loaded: bool,
    /// worker 当前轮询间隔（None = 暂停；Some(500) = 消息页前台；Some(2000) = 自动弹出后台检测）。
    /// 只在变化时调 `set_poll_interval_ms`（幂等，减少无谓唤醒）。
    notice_poll_interval: Option<u64>,
    /// v0.6.8：自动弹出状态机（纯逻辑在 `notify_pop`）。
    auto_pop: notify_pop::AutoPop,
    /// v0.6.8：待执行「弹出」动作（app/title/prev_tab/stay_ms）：在**帧首**才真正切 tab + 启动展开动画。
    ///
    /// 必须延到帧首：若在 frame_tick 中段（poll_notices）启动动画，同一帧末尾的
    /// `if self.animating && !size_moving { animating = false; … }` 会把它误判为"动画已结束"，
    /// 导致瞬间跳变、丢动画（实测 v0.6.8 首轮验收踩到）。
    auto_pop_open_pending: Option<(String, String, media_card::PanelTab, u64)>,
    /// v0.6.9：本轮弹出的停留时长（ms，来自设置 `autoPopSecs`；close 日志用）。
    auto_pop_last_stay_ms: u64,
    /// v0.6.8：待执行「到点收起」：同样必须延到帧首，保证收起动画完整播放。
    auto_pop_collapse_pending: bool,
    /// v0.6.8：自动弹出期间用户关闭了开关 → 本轮收完时日志 reason=disabled。
    auto_pop_disabled_during: bool,
    /// v0.6.9：点击消息行跳转控制器（后台线程 + 忙标记；结果回 UI 线程决定收起/提示）。
    jump_ctl: notify_activate::JumpController,
    /// v0.6.13：独立消息通道（shell hook + UIA 快照；后台线程，不阻塞 UI）。
    channels: channels::Channels,
    /// v0.13.0：本地推送服务（回环 HTTP 127.0.0.1:47891；后台线程 + 队列；`poll_push` 非阻塞取增量）。
    push_ctl: push::PushServer,
    /// 验收钩子 `--test-push-no-open`：点击推送消息行时不真的打开 URL（只打日志）。
    test_push_no_open: bool,
    /// v0.7.2：QQ Windows 通知驱动通道（独立轮询；launch URL 直达会话）。
    qq_notify: qq_notify::NotifyChannel,
    /// v0.6.13 验收钩子：到点执行 `--test-channel` 脚本（模拟闪动 / 直接喂通道消息）。
    test_channel: Vec<(u64, String)>,
      /// v0.18.0 验收钩子：`--test-plugin <delay_ms>:<spec>`（到点一次性执行）。
      test_plugin: Vec<(u64, String)>,
      test_plugin_input: Vec<(u64, String, String, String)>,
    /// v0.22.0：功能区顺序（4 内置 + 已启用 slot 插件；`plugin::ordered_tabs()`；统一交错序）。
    tabs: Vec<plugin::TabEntry>,
      /// v0.22.0：所有已启用 slot 插件视图（含因宽度被隐藏的），按功能区插件顺序。
      plugin_slots: Vec<plugin::SlotView>,
      /// v0.26.0：并入剪贴板页的增强插件视图（`enhances: "clipboard"`；不占功能区 tab）。
      clipboard_ext: Vec<plugin::SlotView>,
      /// v0.26.1：剪贴板页当前是否打开扩展视图（标题行右上角入口切换；默认显示剪贴板历史）。
      clipboard_ext_open: bool,
    /// v0.22.0：当前插件页对应的插件 id（切到内置 tab 后保留；回来时恢复）。
    active_plugin_id: Option<String>,
    /// v0.22.0：插件 PNG 图标缓存（plugin id → 解码 bitmap + gen；文字层按 gen 缓存 D2D bitmap）。
    slot_icons: std::collections::HashMap<String, SlotIconCache>,
    slot_icon_gen: u64,
    /// v0.6.9：跳转成功后的「收起岛」同样**延到下一帧帧首**执行（与 auto-pop 同一原因：
    /// 在 frame_tick 中段启动收起动画会被同帧末尾的 `animating && !size_moving` 误判/跳过 stage，
    /// 导致窗口不缩回胶囊）。实测首轮点击验收踩到（dump 仍是 960×480）。
    jump_collapse_pending: bool,
    /// v0.6.9 验收钩子 `--apply-auto-pop-secs`：启动后一次热应用（到期 tick, 秒数）。
    hook_auto_pop_secs: Option<(u64, u32)>,
    /// v0.6.8 验收钩子：`--test-notify-inject` 待注入（到期 tick64, Notice）。
    test_notify_inject: Vec<(u64, notifications::Notice)>,
    /// v0.7.2 验收钩子：带 launch URL 的 QQ 通知（到期 tick, Notice）。
    test_notify_launch: Vec<(u64, notifications::Notice)>,
    /// v0.6.8 验收钩子：`--test-notify-bg-ms` 覆盖后台检测间隔（None = 用 `notify_pop::K_AUTO_POP_POLL_MS`）。
    test_notify_bg_ms: Option<u64>,
    /// v0.6.11 验收钩子：`--test-jump-notice` 到点直接触发一次 jump（无需鼠标点击桌面）。
    test_jump_notice: Option<(u64, usize)>,
    /// v0.7.1 验收钩子：`--test-click-row` 到点直接触发一次列表行点击（通用消息点击验收）。
    test_click_row: Option<(u64, usize)>,
    /// v0.15.0 验收钩子：`--test-click-tab <delay_ms>:<tab>` 到点走真实 `activate_bar(Tab)` 路径切 tab（高度过渡验收）。
    test_click_tab: Option<(u64, String)>,
    /// v0.16.0 验收钩子：`--test-drop-files <delay_ms>:<path1;path2;…>` 走与 WM_DROPFILES 相同的文件暂存路径。
    test_drop_files: Option<(u64, Vec<String>)>,
    /// v0.16.0 验收钩子：`--test-drop-hdrop <delay_ms>:<path1;path2;…>`。
    test_drop_hdrop: Option<(u64, Vec<String>)>,
    /// v0.16.0 验收钩子：`--test-list-hit <delay_ms>:<row:N|remove:N|add>`。
    test_list_hit: Option<(u64, String)>,
    test_title_action: Vec<u64>,
    /// v0.22.0 验收钩子：`--test-more-pick <delay_ms>:<token|label>`。
    test_more_pick: Option<(u64, String)>,
    /// v0.6.12 验收钩子：按标题触发 jump（不依赖列表下标）。
    test_jump_title: Option<(u64, String)>,
    /// v0.7.0 验收钩子：`--test-panic` 到点（tick64, msg）在主线程 panic（debug only；None=不触发）。
    test_panic_due: Option<(u64, String)>,
    /// v0.6.8 验收钩子：`--dump-at` 多点 dump（到期 tick64, 路径；按时间升序）。
    dump_at: Vec<(u64, PathBuf)>,
    /// 待办列表（启动 `todo::load()`；每次增删改后 `save()` 落盘）。
    todo: todo::TodoList,
    /// v0.16.0：剪贴板 / 文件暂存（剪贴板历史 + 复制的文件 + 拖入的暂存文件）。
    clipboard: clipboard::ClipboardStore,
    /// 剪贴板行展示文本（与 `clipboard.entries()` 同长；元信息/预览/目录由 `rebuild_clip_view` 生成）。
    clip_view: Vec<ClipRowView>,
    /// 上次观察到的剪贴板序列号（`GetClipboardSequenceNumber`；自身写入后同步为最新，避免回捕）。
    clip_seq: u32,
    /// 剪贴板轮询节拍（ms；hit_tick 每 ~350ms 检查序列号，开销极低）。
    clip_poll_tick: u64,
    /// v0.16.1：剪贴板文件/文本行按下后的拖出候选（entry 下标, 按下屏幕坐标）；移动超过阈值 → OLE 拖出。
    clip_drag_armed: Option<(usize, (i32, i32))>,
    /// v0.16.1：拖出结束后吞掉同一次松手/点击（避免拖完又触发一次行点击）。
    clip_drag_skip_click: bool,
    /// 列表页首行偏移（滚轮滚动；切 tab 归零；0 = 从最新一条开始）。
    list_scroll: usize,
    /// 列表页 hover（待办行删除 × 高亮；进文字层缓存键）。
    list_hover: media_card::ListHover,
    /// 列表页按下命中（松手时消费：勾选/删除/加号/行本身；按下即吞掉，不进拖拽）。
    list_pressed: Option<media_card::ListHit>,
    /// 输入窗（添加待办）打开中：屏蔽岛交互 + 禁止自动收起/贴边。
    input_open: bool,

    // ---- v0.4.2 歌词（`lyrics.rs`：LRCLIB 在线歌词，worker 线程 + 缓存）----
    /// 歌词控制器：UI 线程只 `request()` / `try_take()`，网络与磁盘 IO 全在 worker 线程。
    lyrics_ctl: lyrics::LyricsController,
    /// 当前歌词对应的 track key（换歌时清空旧歌词 + 发新请求）。
    lyrics_track_key: String,
    /// 当前 track 的歌词数据（None = 未就绪 / 无歌词 / 纯音乐 → 歌词区显示占位）。
    lyrics_data: Option<lyrics::Lyrics>,

    // ---- v0.5.13 歌词渲染：本地位置外推 + 逐字擦除 + 平滑滚动动画 ----
    /// 本地位置外推时钟（歌词高亮/擦除用，不再直接用 SMTC 的 500ms 粒度值）。
    lyric_clock: LyricClock,
    /// 歌词可见窗口中心行（连续坐标；`NaN` = 未初始化 → 下一步直接跳到目标，不播动画）。
    lyric_center_row: f32,
    /// 换行滚动动画（None = 已收敛）。
    lyric_scroll_anim: Option<LyricScrollAnim>,
    /// 上次登记的歌词渲染键（30/60fps 节流：画面真的变了才置 dirty）。
    lyric_last_key: Option<media_card::LyricPaintKey>,
    /// 上次由歌词驱动重绘的时刻（QPC 微秒）。
    lyric_last_redraw_us: f64,
    /// 上一次渲染的当前行下标（行切换日志用：验收「切行时刻 vs SMTC 秒边界/锚点」对齐）。
    lyric_last_active: Option<usize>,
    /// `--test-lyric-pos`：冻结歌词位置（确定性 dump 验收）。
    lyric_pos_override: Option<u64>,
    /// `--test-lyrics-offset <secs>`：覆盖设置里的歌词偏移（验收钩子；None = 用 settings）。
    test_lyrics_offset_secs: Option<f32>,
    /// 上次打印过的歌词偏移毫秒数（变化时打一行 `lyric offset ms=..`）。
    logged_lyric_offset_ms: i64,
    /// `--test-lyric-nudge`：歌词首帧画出后强制一次歌词块局部重绘（A/B MAE=0）。
    test_lyric_nudge: bool,
    test_lyric_nudged: bool,
    /// `--lyric-trace`：歌词时钟 / 外推误差 / 局部重绘逐次日志。
    lyric_trace: bool,
    /// 歌词驱动重绘节拍（ms；30fps=33 / 60fps=16）。
    lyric_redraw_gap_ms: u64,
    /// 歌词时钟 / 外推误差统计。
    lyric_stats: LyricStats,

    // ---- v0.4 媒体卡片（渲染层，lead 确认的设计）----
    /// 解码封面缓存：track_key → 预乘 BGRA 正方形封面（LRU ≤8 张 / ≤3.2MB）。
    card_cache: media_card::CoverCache,
    /// 当前会话封面（与缓存共享同一个 `Arc`，不做第二份拷贝；None = 画占位封面）。
    card_cover: Option<Arc<media_card::CoverBitmap>>,
    /// v0.14.2：当前 `card_cover` 是否是**真正的专辑封面**（SMTC 缩略图 / 在线匹配；false = 应用图标兜底/无封面）。
    /// 胶囊媒体态只显示真正专辑封面（否则画占位音符）；应用图标兜底仍供展开卡片使用。
    card_cover_is_album: bool,
    /// 封面代数：换歌 / 解码完成 / 清空时 +1；`text.rs` 据此重建 D2D 位图。
    card_cover_gen: u32,
    /// 上次取过封面的 track key（只有换歌才 fetch+decode，~2-4ms 一次）。
    card_track_key: String,
    /// 当前 track 的封面是否已向工作线程发出请求、还没拿到结果（非阻塞 `try_take` 用）。
    card_cover_pending: bool,
    /// 卡片按钮按下（松手时执行控制；按下即吞掉，不进拖拽状态机）。
    card_pressed: Option<media_card::CardHit>,
    /// 按下点落在卡片背景（非按钮）：松手不收起，但保留拖拽。
    card_bg_pressed: bool,
    /// v0.4 进度条拖动态（按下进度条 → 松手 seek；拖动态吞掉面板拖拽/收起）。None = 未在拖。
    card_progress_drag: Option<ProgressDrag>,
    /// 「此播放器不支持拖动」提示起点（tick64 ms）；None = 无提示。
    card_hint_start: Option<u64>,
    /// 提示淡入淡出最近一次触发重绘的 tick（限制到 ~30Hz）。
    card_hint_last_tick: u64,
    /// seek 之后等下一轮轮询核对 position（验收日志：前后对比）。
    card_seek_check: Option<SeekCheck>,
    /// --test-seek-unsupported 钩子（seek 一律按 false）。
    test_seek_unsupported: bool,
    /// --test-progress-drag 钩子的合成拖动状态机。
    test_progress_drag: Option<TestProgressDrag>,
    /// --dump-progress-drag[=hint] 钩子（0=拖动中 dump，1=回弹提示时 dump）。
    dump_progress_drag: Option<u8>,
    /// `--test-card-progress-nudge` 验收钩子：卡片首帧画出后强制一次局部进度重绘（A/B 对比用）。
    test_card_nudge: bool,
    /// 上述钩子只触发一次。
    test_card_nudged: bool,
    /// `--test-no-card`：强制走「无卡片」路径（验收：同背景证明零回归）。
    test_no_card: bool,
    /// `--test-media-fake`：注入假媒体（离线确定性 dump；不连 SMTC）。
    test_media_fake: bool,
    /// `--test-media-fake=<ms>`：固定位置（None = 按启动时间推进/播放中）。
    test_media_fake_pos: Option<u64>,
    /// `--test-media-fake=quantized`：模拟 Apple Music 式 SMTC —— position 是**整秒量化**且
    /// 每 1.2s 才更新一次（离线确定性复跑 LyricClock v2 的秒边界锚定）。
    test_media_fake_quant: bool,
    /// 假媒体起点 tick（首次轮询时置）；位置 = now − t0。
    fake_media_t0: u64,
    /// `--test-lyric-seek-at`：启动后到点把歌词位置切到指定毫秒（[(due_qpc_us, pos_ms)]）。
    lyric_seek_at: Vec<(f64, u64)>,
    /// 下一个待执行的 `lyric_seek_at` 下标。
    lyric_seek_next: usize,
    /// `--dump-on-lyric-scroll`：滚动动画中途 dump 一帧（只触发一次）。
    dump_on_lyric_scroll: bool,
    dump_lyric_scroll_taken: bool,

    // ---- v0.5.1 应用音量（媒体卡右侧音量条）----
    /// 会话音量控制器（worker 线程：COM 全在那边；UI 只读缓存 + 非阻塞提交）。
    volume_ctl: volume::VolumeController,
    /// 音量 worker 前台门控状态：卡片可见 = true（8Hz 轮询）；其余 false（worker 暂停，CPU≈0）。
    volume_front: bool,
    /// 音量滑轨拖动态；None = 未在拖。
    card_volume_drag: Option<VolumeDrag>,
    /// 上一帧显示的音量组视图：变化才置 dirty 重绘（外部改音量 / worker 首帧就绪）。
    volume_last_view: media_card::VolumeView,
    /// `--test-volume-demo` 显示态覆盖（验收 dump 用；不写系统音量）。
    volume_demo: Option<VolumeDemo>,
    /// `--test-volume-drag` 合成拖动状态机。
    test_volume_drag: Option<TestVolumeDrag>,
    /// `--dump-volume-drag`：拖动中 dump 一帧后退出。
    dump_volume_drag: bool,
    /// `--test-volume-toggle-mute`：合成单击喇叭图标（只触发一次）。
    test_volume_toggle_mute: bool,
    /// `--test-volume-nofront`：CPU A/B：强制音量 worker 后台（front=false）。
    test_volume_nofront: bool,

    // ---- task-10 交互状态 ----
    /// 用户设置（task-11）：尺寸 / 圆角 / 带宽 / 色散 / 色调 / 字号 / 自启。
    settings: Settings,
    /// 收起态窗口的**水平中心 x** + 窗口顶部 y（device px，tuck 之前的位置）。
    /// 展开/收起/改宽度都围绕这个中心对称伸缩（左 `cx-w/2`、右 `cx+w/2`）。
    /// 注意：不是左边缘——`position.json` 里存的 x 才是左边缘（旧格式兼容）。
    anchor: (i32, i32),
    /// 拖拽状态机。
    drag: DragState,
    /// tuck 模式：窗口只露顶部一条。
    tucked: bool,
    /// tuck 模式下是否已被悬停拉出。
    tuck_out: bool,
    /// 自动贴边武装（v0.23.2 引入，v0.26.16 扩展）：
    /// - 岛原本处于 tuck、被拉出/展开过（不是拖离顶部）→ true；鼠标离开后按「贴边等待」到点
    ///   自动缩回顶部细线；
    /// - v0.26.16：**普通展开→收起到顶部胶囊**（锚点在顶部带内）也置 true，修复
    ///   「缩成胶囊后再也不会自动收上去缩边」；不在顶部带内的收起胶囊不武装；
    /// - `leave_tuck()`（拖离顶部 / 关闭贴边等）清零；拖到顶边松手 `enter_tuck()` 再置 true。
    tuck_sticky: bool,
    /// 0 = 完全 tucked，1 = 完全拉出（位置插值用）。
    tuck_t: f32,
    /// tuck 拉出/缩回动画。
    tuck_anim: Option<TuckAnim>,
    /// 鼠标在岛内累计时长（悬停展开用）。
    inside_ms: i32,
    // ---- v0.5.3 展开/收起状态机（对齐 fly-island useHoverExpand + idleCollapse）----
    /// 悬停展开「已武装」：岛在光标下打开/关闭后置 false，光标必须**移出再移入**才能再次悬停展开
    /// （fly-island `armedRef`；防点击/收起后光标还停在原地 → 立刻又被悬停展开的抖动循环）。
    hover_armed: bool,
    /// v0.20.3 / v0.26.20：从非 stage（收起/胶囊/细线）进入 stage 时先隐藏窗口，等 stage 首帧
    /// Present + DwmFlush 后再显示 → 避免 DWM 在 SetWindowPos 后、首帧前把旧表面按新窗口原点/尺寸
    /// 显示（展开时“全展开一闪”；贴边收缩时旧胶囊在 stage 左缘 x=anchor−448 闪一下再缩）。
    /// tuck 路径在隐藏期间还冻结动画时钟（step_tuck），首帧显示后才从 from 开始计时。
    hide_until_stage_ready: bool,
    /// 展开面板在打开后是否被光标进入过（fly-island `enteredRef`；悬停离开计时的前提）。
    hover_entered: bool,
    /// 左键是否按住（fly-island `pressingRef`：按住/拖动中推迟自动收起，pointerdown 取消待展开计时）。
    pressing: bool,
    /// 本次按下的屏幕坐标（松手时判断是否点在顶栏 collapse 区；键鼠消息 lParam 只在 down 里有）。
    press_screen: Option<(i32, i32)>,
    /// tuck 细线被悬停拉出的起始 tick64 ms（0 = 未处于「拉出后停留」状态）。
    /// fly-island useTuckedHoverOpen：拉出后停留 `max(hover_expand_secs, 320ms)` 再展开面板。
    tucked_hover_since: u64,
    /// 全局键鼠轮询的上一帧状态（ESC / 点击岛外）。
    prev_lbutton: bool,
    prev_escape: bool,
    /// 托盘菜单打开期间不做“点击岛外收起”。
    menu_open: bool,
    /// 顶部功能区 hover 目标（tab / 复位 / 设置；v0.4.1 替换旧齿轮按钮）。
    bar_hover: media_card::PanelHover,
    /// hover 日志只记第一次变化，避免刷屏。
    bar_hover_logged: bool,
    /// 功能区按下标记：松手时消费这次点击（切 tab / 复位 / 开设置窗，不触发收起）。
    bar_pressed: Option<media_card::PanelHit>,
    /// 当前选中的功能分区 tab（默认「媒体」）。
    active_tab: media_card::PanelTab,
    /// 「恢复默认位置」二次确认的截止 tick64 ms（0 = 不在确认态）。
    reset_armed_until: u64,
    /// 卡片内 Toast（复位确认 / 已恢复默认位置）；None = 不显示。
    toast: Option<ToastState>,
    /// --test-lyrics-demo：用假歌词验证歌词区渲染（不接网络；v041-lyrics 真数据后续接入）。
    lyrics_demo: Option<lyrics::Lyrics>,
    /// 当前所在显示器设备名（存 position.json 用）。
    monitor_name: String,
    /// --no-hover：禁用自动悬停行为（验收用）。
    no_hover: bool,
    /// --dump-delay-ms：动画结束后延迟 dump。
    dump_delay_ms: u32,
    /// --dump-after-anims：只在第 N 段动画结束后 dump（0=启动后无动画直接 dump）。
    dump_after_anims: Option<u32>,
    /// --dump-anim-frame：在动画第 N 帧 dump（验收动画期文字/面板位置）。
    dump_anim_frame: Option<u32>,
    /// --dump-anim-frame 已触发（只 dump 一次）。
    dump_anim_taken: bool,
    /// --dump-anim-seq：在第 K 段动画的第 N 帧 dump。
    dump_anim_seq: Option<(u32, u32)>,
    /// --dump-anim-seq 已触发。
    dump_anim_seq_taken: bool,
    /// 已完成的动画段数（--dump-after-anims 用）。
    anims_done: u32,
    // ---- 验收钩子：控制文件驱动（不碰真实鼠标）----
    test_input: Option<PathBuf>,
    test_cursor: Option<(i32, i32)>,
    test_escape_flag: bool,
    test_click_flag: bool,
    test_prev_escape: bool,
    test_prev_click: bool,
    /// 验收钩子（--apply-collapsed-w）：待应用的热改宽度序列 + 下一个到期的 tick。
    hook_widths: Vec<i32>,
    hook_next_tick: u64,
    /// 验收钩子（--apply-tuck-delay）：启动后热应用一次 (到期 tick, 秒数)。
    hook_tuck_delay: Option<(u64, u32)>,
    /// 验收钩子（--test-tone-switch-ms）：到点热切换一次 tone 的 tick64 ms。
    hook_tone_switch_tick: Option<u64>,
    /// 验收钩子（--test-frame-rate）：到点热切换一次帧率上限 (到期 tick64, cap)。
    hook_frame_rate: Option<(u64, u32)>,
    /// 验收钩子（--test-language-change）：到点走设置窗语言行同一条热切换路径 (到期 tick64, lang)。
    hook_language_change: Option<(u64, crate::i18n::Lang)>,
      /// 验收钩子（--test-push-toggle）：到点走设置窗本地推送开关同一条热切换路径 (到期 tick64, 开/关)。
      hook_push_toggle: Option<(u64, bool)>,
      /// 验收钩子（--test-icon-theme）：到点走主题图标行同一条热切换路径 (到期 tick64, 是否浅色)。
      hook_icon_theme: Option<(u64, bool)>,
    /// 验收钩子（--apply-expand-mode / --apply-hover-expand-secs / --apply-auto-collapse-secs）：
    /// 启动后一次热应用（到期 tick + 三个可选字段），走与设置窗完全相同的热生效路径。
    hook_expand: Option<(u64, Option<settings::ExpandMode>, Option<u32>, Option<u32>)>,
    /// 鼠标「刚离开岛」的真实时刻（tick64 ms；0 = 当前在岛内）。
    /// tuck 等待时间必须用真实时钟计时：hit 定时器实际周期 > K_HIT_MS，用 tick 计数会偏大。
    outside_since_tick: u64,
    /// 设置「展开外观」参数变更时的实时预览（到期 tick + 进入预览前的状态，用于恢复）。
    preview: Option<SettingsPreview>,
    /// --perf-log：拖拽性能埋点（默认关）。
    perf: Perf,
    /// --test-drop-cache-on-drag：诊断钩子，拖动开始时丢掉整屏桌面缓存。
    test_drop_cache_on_drag: bool,
    /// task-56：抓屏轮询/刷新档位（两档：Fast 60fps / Slow 5fps，按可见性切换）。
    cap_tier: CapTier,
    /// 连续帧流被合并渲染时置位：由 frame_tick 在 ≥ 合并间隔后统一渲染
    /// （保 CPU，见 `App::cap_render_gap_us` / 用户帧率上限）。
    cap_render_pending: bool,
    /// task-56：hit 定时器当前周期（K_HIT_MS 活跃 / K_HIT_IDLE_MS 空闲）。
    hit_ms_current: u32,
    /// task-56：上次 hit_tick 的 tick64 ms（inside_ms/outside_ms 用真实 dt，避免改周期后悬停计时变慢）。
    last_hit_tick: u64,
    /// task-56：连续变化流里每 4 帧抽查一次签名（回声期逐帧查）；每次渲染后归零。
    /// --test-capture-ms：固定抓屏节拍（None=活动驱动自适应）。
    capture_ms_override: Option<u32>,
    /// --test-fake-frames：每个 capture tick 假装有新桌面帧。
    fake_frames: bool,
    /// --test-input 文件签名缓存（mtime+len），避免每 tick 重复读文件。
    test_input_sig: Option<(std::time::SystemTime, u64)>,
    /// 触发本次 render 的原因：b'C'=抓屏新帧 b'A'=动画 b'D'=拖动/脏帧 b'O'=其它。
    render_reason: u8,
    /// 拖动中：窗口位置/尺寸变了，等定时器合并重绘。
    dirty: bool,
    /// 本帧抓屏纹理重填完成的 QPC（0 = 未填）。
    last_fill_qpc: i64,
    /// 本帧重填时用的窗口位置（anchor）：Present 时与当前 anchor 比 → 真实内容错位。
    win_at_fill: (i32, i32),
    /// 帧定时器是否已启动（拖动/动画期间 ≤60fps 重绘用）。
    frame_timer_on: bool,
    /// task-50：高精度 waitable timer 句柄（动画/交互帧时钟，绕开 WM_TIMER 的 15.625ms 量化）。
    frame_timer: HANDLE,
    /// waitable timer 创建成功 = true；失败则退回 WM_TIMER 路径（行为同旧版）。
    frame_timer_precise: bool,
    /// 本段动画开始时刻（QPC）：第一帧真实 dt 用它算。
    anim_start_qpc: i64,
    /// task-50b：本段动画的时间缩放 k（dt_eff = dt_real × k），由目标 wall 时长反推。
    anim_time_scale: f64,
    /// 上次 Present 的 QPC（≤60fps 限速用）。
    last_render_qpc: i64,
    /// 上一动画帧的 QPC（用真实 dt 喂 spring；0 = 本段动画还没出过帧）。
    anim_last_tick_qpc: i64,
    /// 本帧喂给 spring 的真实 dt（µs，仅埋点用）。
    anim_dt_us_last: f64,
    /// task-60：显示器刷新率（Hz，启动时用 DwmFlush 周期中位数探测）。
    display_refresh_hz: f64,
    /// task-60：动画帧目标周期（µs，已量化到刷新周期整数倍）。
    /// v0.8 起**不直接驱动动画**（动画 present 周期 = 用户帧率上限 `frame_period_us`），
    /// 仅保留给 `--anim-fps` 的旧验收脚本/日志参考。
    /// task-60：动画帧率档位（0=跟随刷新率；60/120/240 用于 A/B）。
    anim_fps: u32,
    /// v0.8：实际生效的帧率档位（30/60/120/0=无上限；120 在不支持屏上回退 60）。
    frame_cap: u32,
    /// v0.8：present / 抓屏采样周期（µs）= 1e6 / 有效帧率（0=显示器刷新率）。
    frame_period_us: f64,
    /// v0.8：内容重绘最小间隔（µs）= 1e6 / min(60, 有效帧率)；供 text.rs 歌词块重绘封顶。
    content_redraw_gap_us: f64,
    /// v0.8 `--test-fps`（debug only）：强制帧周期（µs）。None = 用用户设置（生产行为）。
    fps_cap_period_us: Option<f64>,
    /// task-60 Phase 1：窗口尺寸（空闲 = 面板；动画期临时放大 = stage）。
    win_w: i32,
    win_h: i32,
    /// 面板左上角在窗口内的偏移（device px）。空闲时 (0,0)。
    panel_x: i32,
    panel_y: i32,
    /// 当前窗口是否处于"动画期临时放大 stage"模式。
    stage_mode: bool,
    /// task-60b 优先级2：拖动期是否恢复区域抓屏（~1MB/帧，玻璃内容实时；关闭=冻结起手快照）。
    /// task-60c A/B：事件驱动抓屏（阻塞 acquire 等下一帧；默认关）。
    event_capture: bool,
    /// task-60b 优先级2：拖动期是否恢复区域抓屏（~1MB/帧，玻璃内容实时；关闭=冻结起手快照）。
    drag_live_capture: bool,
    /// 上次实际应用的窗口几何 (x, y, w, h)：动画期窗口几何不变时**不再每帧 SetWindowPos**。
    applied_win: Option<(i32, i32, i32, i32)>,
    /// task-60d：启动阶段标志——首帧真正 Present 前不要建整屏 BitBlt 快照（避免 33MB 常驻）。
    boot_done: bool,
    /// task-60d：最近一次运动（apply_layout）的 tick64；空闲释放整屏快照做 3s 去抖（连续拖动复用）。
    last_motion_tick: u64,
}

/// 设置预览状态：最后一次变更后 1.5s 到期，然后恢复到进入预览前的状态。
#[derive(Clone, Copy)]
struct SettingsPreview {
    until_tick: u64,
    prev_expanded: bool,
    prev_tucked_line: bool,
}

#[derive(Clone, Copy, Default)]
struct DragState {
    active: bool,
    moved: bool,
    start_cursor: (i32, i32),
    start_anchor: (i32, i32),
    /// task-57：本帧待应用的窗口位置（WM_MOUSEMOVE 只记录，不调 SetWindowPos）。
    /// frame_tick 每帧最多应用一次 → 位置与内容同帧生效；快拖时 SetWindowPos 从 500/s 降到 ≤60/s。
    pending_anchor: Option<(i32, i32)>,
}

/// v0.4 进度条拖动态（与窗口拖拽 `DragState` **互斥**：进度条按下时不进 `DragState`，窗口不动）。
#[derive(Clone, Copy)]
struct ProgressDrag {
    /// 当前预览位置（ms，已 clamp 到 `0..=duration`）。
    preview_ms: u64,
    /// 按下时的 SMTC position（日志 / 单击判定用）。
    start_position_ms: u64,
    /// 按下点（屏幕坐标）：移动超过 [`K_PROGRESS_DRAG_THRESHOLD_CSS`] 才算「拖动」。
    press_screen: (i32, i32),
    /// 是否已越过拖动阈值（未越过的松手 = 单击 → seek 到点击位置）。
    moved: bool,
    /// 最近一次真正触发预览重绘的 QPC（~30Hz 限速）。
    last_apply_qpc: i64,
}

/// seek 之后核对 SMTC 报回 position 的状态（`poll_media` 里消费）。
#[derive(Clone, Copy)]
struct SeekCheck {
    target_ms: u64,
    start_tick: u64,
}

/// `--test-progress-drag` 状态机：0=待按下 1=已按下 2=已拖到中段 3=已拖到末段 4=收尾 5=保持抖动。
#[derive(Clone, Copy)]
struct TestProgressDrag {
    stage: u8,
    next_tick: u64,
    start_pct: f32,
    end_pct: f32,
    /// `--test-progress-drag a,b,hold_ms` 的第三个参数：到位后持续来回拖动多久（测 CPU 用；0=不保持）。
    hold_ms: u64,
    /// 保持窗口结束时刻（tick64 ms）。
    hold_until: u64,
    /// 保持窗口内来回切换方向。
    flip: bool,
}

/// v0.5.1 应用音量滑轨拖动态（与 `ProgressDrag` 互斥）。
///
/// 与进度条 seek 的「松手提交」不同：音量**拖动即提交**（PROBE §8.2：写入 17µs、无斜坡、5~20ms
/// 真实生效，和系统音量合成器手感一致），松手只做最后一次强制提交 + 日志。
#[derive(Clone, Copy)]
struct VolumeDrag {
    /// 本地预览音量 0..1（UI 显示权威值；拖动中不被 8Hz 回读覆盖）。
    preview: f32,
    /// 按下点（屏幕坐标）：移动超过阈值才算「拖动」。
    press_screen: (i32, i32),
    /// 是否已越过拖动阈值（只影响日志/高亮）。
    moved: bool,
    /// 上次真正提交的 tick64 ms（[`K_VOLUME_DRAG_COMMIT_MS`] 节流）。
    last_commit_tick: u64,
    /// 上次提交给 worker 的值（`K_VOLUME_DRAG_EPS` 去重，省 wake）。
    last_sent: f32,
    /// 上次真正触发局部重绘的 tick64 ms（30ms 节流：鼠标事件 60~1000Hz，不必每事件重画）。
    last_paint_tick: u64,
    /// 按下时的窗口矩形 `(left, top, w, h)`：验收断言「拖动音量期间窗口位置不变」。
    window_before: (i32, i32, i32, i32),
}

/// `--test-volume-drag start,end[,hold_ms]` 状态机（与 progress 同一套 stage 语义）。
#[derive(Clone, Copy)]
struct TestVolumeDrag {
    stage: u8,
    next_tick: u64,
    start_pct: f32,
    end_pct: f32,
    /// 已发出的斜坡步数（0..=8）：合成拖动分 8 步从 start 走到 end，用来验证 30ms 节流多次提交。
    ramp_i: u8,
    hold_ms: u64,
    hold_until: u64,
    flip: bool,
}

/// `--test-volume-demo=<pct[,mute][,unavailable]>`：强制 UI 显示态（确定性 dump，不写系统音量）。
#[derive(Clone, Copy, Debug, Default)]
struct VolumeDemo {
    /// 0..=100（百分比）。
    pct: u8,
    muted: bool,
    unavailable: bool,
}

#[derive(Clone, Copy)]
struct TuckAnim {
    start_tick: u64,
    from: f32,
    to: f32,
}

/// v0.15.0：功能区切 tab 时的高度过渡（展开态内「展开/收拢」）。
///
/// - `from_h_css`：切换前 tab 的稳定展开高度；目标高度 = 当前 `adaptive_h`（切换后 tab 的高度）。
/// - `spring`：0→1 的**方向对应弹簧**（v0.15.1：变高 `OPEN_TUNING`、变矮 `CLOSE_TUNING`；`time_scale` 把模拟毫秒
///   换成目标墙钟时长）；`progress` 恒为 1.0（始终展开态）。过冲值 >1 时高度真实越过目标再回弹。
/// - `stage_h_css`：过渡期 stage 高度 = `max(from, to, from+(to-from)*peak)`——变矮时装得下起始面板，
///   变高时也装得下展开弹簧的过冲峰值（否则过冲会被窗口裁掉）。
///   文字层按**目标** tab 的稳定尺寸画新内容（顶部锚定，`quad_params` 按当前面板高裁剪 → 自顶向下展开/收拢）。
#[derive(Clone, Copy)]
struct TabResizeAnim {
    from_h_css: i32,
    to_h_css: i32,
    spring: spring::Spring,
    time_scale: f64,
    target_ms: f64,
    stage_h_css: i32,
}

/// 卡片内 Toast（复位确认 / 已恢复默认位置）：`until` 到期后清掉并重画。
#[derive(Clone, Copy)]
struct ToastState {
    text: &'static str,
    until: u64,
}

/// v0.16.0：剪贴板 / 文件暂存页的一行展示文本（owned；`rebuild_clip_view` 在数据变化时重建）。
#[derive(Clone, Debug, Default)]
struct ClipRowView {
    /// 类型小字：`文本 · 128 字符` / `文件 · 2 项` / `拖入 · 1 项`。
    meta: String,
    /// 主行：文本首行预览 / 第一个文件名。
    primary: String,
    /// 次行：文本第二行预览 / 文件所在目录。
    secondary: String,
}

impl App {
    fn expanded_w_css(&self) -> i32 {
        self.size_override
            .map(|(w, _)| w)
            .unwrap_or(self.settings.expanded_w)
    }

    /// v0.5.9：展开面板的**实际**高度（DIP）——设置 `expanded_h` 只是下限，
    /// 当前 tab 内容需要更高时由 [`Self::adaptive_h`] 加长；`--size` 显式覆盖优先。
    fn expanded_h_css(&self) -> i32 {
        if let Some((_, h)) = self.size_override {
            return h;
        }
        self.adaptive_h
    }

    // ---------------------------------------------------------- v0.5.9 自适应界面

    /// 媒体页「实际歌词行数」（没有会话/没有歌词 → 0；`--test-lyrics-demo` 优先）。
    fn lyrics_line_count(&self) -> usize {
        if !self.media_visible() {
            return 0;
        }
        self.lyric_source().map(|l| l.lines.len()).unwrap_or(0)
    }

    /// 当前 tab 内容需要的最少展开高度（DIP）；0 = 用设置里的 `expanded_h` 兜底。
    ///
    /// - 消息页：`rows_shown = min(messages_rows, 实际通知数)`（待办页不参与本次自适应 → 0）；
    /// - 媒体页：`lines_shown = min(lyrics_lines, 实际歌词行数)`；歌词/封面/控制行都放得下取最大；
    /// - 内容为 0 → 0（显示现有占位，面板不缩小）。
    fn required_expanded_h(&self) -> f32 {
        let sc = self.scale.max(0.01);
        match self.active_tab {
            media_card::PanelTab::Messages => {
                let rows = self
                    .notices
                    .len()
                    .min(self.settings.messages_rows as usize);
                media_card::required_height_list(self.expanded_w_css() as f32, rows, sc)
            }
            media_card::PanelTab::Media => {
                let lines = self
                    .lyrics_line_count()
                    .min(self.settings.lyrics_lines as usize);
                media_card::required_height_media(self.expanded_w_css() as f32, lines, sc)
            }
            // v0.16.0：剪贴板 / 文件页与消息页同一套列表高度（最多显示 messages_rows 条）。
              media_card::PanelTab::Clipboard => {
                  // v0.26.1：扩展视图按整页所需行；历史视图按 min(历史, messages_rows)。
                  // 有扩展入口但历史为空时至少按 1 行布局（标题行可见，入口不被紧凑档隐藏）。
                  let rows = if self.clipboard_ext_open && !self.clipboard_ext.is_empty() {
                      self.clip_ext_entries().len().max(1)
                  } else {
                      let base = self.clipboard.len().min(self.settings.messages_rows as usize);
                      if self.clipboard_ext.is_empty() { base } else { base.max(1) }
                  };
                  media_card::required_height_list(self.expanded_w_css() as f32, rows, sc)
              }
            // 待办页保持 v0.5.8 行为（不参与自适应），除非实现上自然统一；本次不统一。
            media_card::PanelTab::Todo => 0.0,
            // v0.21.0：插件原生页与剪贴板同一套列表高度（行数受 messages_rows 上限；更多行可滚动）。
              media_card::PanelTab::Plugins => {
                  let rows = self
                      .active_slot_view()
                      // v0.26.4：按实际块数（卡片行 + 富组件 + 文本行）算所需高度；
                      // 否则 2 行卡片页只按 rows 计数会算成 1 行高 → 刷新行被滚出可视区。
                      .map(|s| s.block_count())
                      .unwrap_or(0)
                      .min(self.settings.messages_rows as usize);
                media_card::required_height_list(self.expanded_w_css() as f32, rows, sc)
            }
        }
    }

    /// 计算当前应有的自适应展开高度（DIP，取整到整 DIP：`expanded_h` 与 required 都是整数常量组合）。
    fn compute_adaptive_expanded_h_css(&self) -> i32 {
        if self.size_override.is_some() {
            return self.size_override.map(|(_, h)| h).unwrap_or(self.settings.expanded_h);
        }
        media_card::adaptive_expanded_h(
            self.settings.expanded_h as f32,
            self.required_expanded_h(),
        )
        .round() as i32
    }

    /// 重算自适应展开高度；返回是否变化。**不**触发重排/重绘（调用方按所处状态决定）。
    fn refresh_adaptive_height(&mut self) -> bool {
        let want = self.compute_adaptive_expanded_h_css();
        if want == self.adaptive_h {
            return false;
        }
        let old = self.adaptive_h;
        self.adaptive_h = want;
        logline!(
            "adaptive expandedH {} -> {} tab={:?} messagesRows={} lyricsLines={} notices={} lyrics={} base={}",
            old,
            want,
            self.active_tab,
            self.settings.messages_rows,
            self.settings.lyrics_lines,
            self.notices.len(),
            self.lyrics_line_count(),
            self.settings.expanded_h
        );
        true
    }

    fn collapsed_w_css(&self) -> i32 {
        self.settings.collapsed_w
    }

    fn collapsed_h_css(&self) -> i32 {
        self.settings.collapsed_h
    }

    fn set_topmost(&self) {
        let _ = unsafe {
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SET_WINDOW_POS_FLAGS(SWP_NOMOVE.0 | SWP_NOSIZE.0 | SWP_NOACTIVATE.0),
            )
        };
    }

    fn set_transparent_ex_style(&self, on: bool) {
        unsafe {
            let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32;
            let new = if on { ex | WS_EX_TRANSPARENT.0 } else { ex & !WS_EX_TRANSPARENT.0 };
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, new as isize);
        }
    }

    // ---------------------------------------------------------- 几何：位置 / 尺寸 / tuck

    fn collapsed_px_w(&self) -> i32 {
        (self.collapsed_w_css() as f32 * self.scale).ceil() as i32
    }

    /// 收起胶囊高度（device px）：与 `apply_layout` 的 `ceil(collapsed_h_css * scale)` 同源。
    fn collapsed_px_h(&self) -> i32 {
        (self.collapsed_h_css() as f32 * self.scale).ceil() as i32
    }

    /// 取 anchor 所在显示器的工作区（多显示器：跟随岛所在屏；v0.7.0 走显示器列表，可注入单测）。
    fn work_area_at(&self, pt: (i32, i32)) -> RECT {
        match monitors::pick_monitor(&self.monitors, pt) {
            Some(m) => m.work.to_rect(),
            None => RECT::default(),
        }
    }

    /// 从当前窗口位置反推 anchor（拖拽开始 / 结束时用）。
    /// anchor.0 = 水平中心：展开/收起态窗口本来就以此中心对称，直接取实际窗口中心即可。
    fn anchor_from_window(&mut self) {
        let mut wr = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut wr) }.is_err() {
            return;
        }
        self.anchor.0 = wr.left + (wr.right - wr.left) / 2;
        self.anchor.1 = wr.top;
    }

    /// 把 anchor 限制在当前尺寸的工作区内（拖拽期间 / 松手时）。
    /// anchor.0 是窗口水平中心；若因边界钳制导致中心被迫偏移，记一条日志。
    fn clamp_anchor(&mut self) {
        self.anchor = self.clamp_anchor_value(self.anchor);
    }

    /// 同 `clamp_anchor`，但返回钳制后的值、不改 self（task-57：mousemove 只算 pending 位置用）。
    fn clamp_anchor_value(&self, anchor: (i32, i32)) -> (i32, i32) {
        let (w, h) = (self.width.max(1), self.height.max(1));
        let work = self.work_area_at(anchor);
        let mut left = anchor.0 - w / 2;
        let mut top = anchor.1;
        left = left.clamp(work.left, (work.right - w).max(work.left));
        top = top.clamp(work.top, (work.bottom - h).max(work.top));
        let cx = left + w / 2;
        if cx != anchor.0 {
            logline!(
                "anchor clamped center={} was={} size={}x{} work={}..{}",
                cx,
                anchor.0,
                w,
                h,
                work.left,
                work.right
            );
        }
        (cx, top)
    }

    /// 当前尺寸对应的窗口目标位置（tuck 时按 tuck_t 插值），并夹取在屏幕内。
    /// 水平方向始终以 anchor.0（中心）对称展开：`left = cx - w/2`。
    /// 因此改 collapsedW/expandedW 时窗口从中间向两头伸缩，而不是从左向右长。
    /// tuck 稳定态（tuck_t=0）：目标 y = 工作区顶部，细线完整可见（不是露出半截）。
    fn window_target_pos(&self, w: i32, h: i32) -> (i32, i32) {
        let work = self.work_area_at(self.anchor);
        let mut left = self.anchor.0 - w / 2;
        left = left.clamp(work.left, (work.right - w).max(work.left));
        let normal_top = self.anchor.1.clamp(work.top, (work.bottom - h).max(work.top));
        // v0.7.0：tuck 顶边按**当前屏**工作区顶边（monitors::tuck_top，可注入单测）。
        let tucked_top = self
            .logical_monitor()
            .map(|m| monitors::tuck_top(&m))
            .unwrap_or(work.top);
        let t = self.tuck_t.clamp(0.0, 1.0) as f64;
        let e = t * t * (3.0 - 2.0 * t);
        let top = (tucked_top as f64 + (normal_top - tucked_top) as f64 * e).round() as i32;
        (left, top)
    }

    /// task-60 Phase 1：stage（动画期临时放大窗口）的 device 尺寸 = 展开态面板尺寸。
      /// 展开/收起/tuck 动画全程窗口保持这个尺寸，面板矩形在其中变化 → 动画帧零 resize。
      fn stage_size_dev(&self) -> (i32, i32) {
        // v0.20.0: stage = target expanded size + spring overshoot margins. v0.20.2: NO side margin (stage width = target width); width overshoot is clamped in apply_layout -> on expand end window x/width stay unchanged, only bottom transparent margin height shrinks; top aligns anchor.1.
          let (mw, mb) = stage_margins_css(
              self.collapsed_w_css() as f64,
              self.expanded_w_css() as f64,
              self.collapsed_h_css() as f64,
              self.expanded_h_css() as f64,
          );
            let _ = mw;
            let w = ((self.expanded_w_css() as f64) * self.scale as f64).ceil() as i32;
          // v0.15.0：切 tab 高度过渡期 stage 取 max(旧高, 新高)；v0.15.1 再留出生长弹簧的过冲峰值。
          let h_css = match &self.resize_anim {
              Some(ra) => ra.stage_h_css as f64,
              None => self.expanded_h_css() as f64,
          };
          let h = ((h_css + mb) * self.scale as f64).ceil() as i32;
          (w.max(1), h.max(1))
      }

    /// v0.15.0：文字层目标稳定尺寸 = **目标 tab** 的展开尺寸。
    /// 切 tab 高度过渡时与 `stage_size_dev()` 不同（变矮时 stage 取旧高更大）：文字层始终按目标 tab
    /// 的稳定布局一次画好（锚定左上），`quad_params` 再按当前面板高裁剪 → 自顶向下展开/收拢，不逐帧重排。
    fn target_stable_size_dev(&self) -> (i32, i32) {
        let w = (self.expanded_w_css() as f64 * self.scale as f64).ceil() as i32;
        let h = (self.expanded_h_css() as f64 * self.scale as f64).ceil() as i32;
        (w.max(1), h.max(1))
    }

    /// v0.15.0：启动「功能区切 tab 高度过渡」（仅展开稳定态；两界面高度不同）。
    /// v0.15.1：**方向对应弹簧**——变高用 `OPEN_TUNING`（展开弹簧，~500ms，轻微过冲后回弹到目标），
    /// 变矮用 `CLOSE_TUNING`（收起弹簧，~420ms，更阻尼）；`progress` 保持 1.0（展开档）。
    fn start_tab_resize_anim(&mut self, from_h_css: i32, to_h_css: i32) -> bool {
        if from_h_css == to_h_css || !self.expanded || self.tucked || self.tuck_anim.is_some() {
            return false;
        }
        let grow = to_h_css > from_h_css;
        let (tuning, target_ms, spring_name) = if grow {
            (OPEN_TUNING, K_TAB_RESIZE_OPEN_MS, "open")
        } else {
            (CLOSE_TUNING, K_TAB_RESIZE_CLOSE_MS, "close")
        };
        let sim_settle_ms = spring_settle_ms(tuning, 0.0, 1.0);
        let time_scale = (sim_settle_ms / target_ms).clamp(0.1, 1.0);
        // 过冲峰值：stage 预留到 `from + (to-from)*peak`（变高时 peak>1 → stage 比目标高一点）。
        let peak_k = spring_peak(tuning);
        let peak_h_css = from_h_css as f64 + (to_h_css - from_h_css) as f64 * peak_k;
        let stage_h_css = from_h_css.max(to_h_css).max(peak_h_css.ceil() as i32);
        let mut spring = spring::Spring::new(tuning);
        spring.value = 0.0;
        spring.restart(1.0);
        self.resize_anim = Some(TabResizeAnim {
            from_h_css,
            to_h_css,
            spring,
            time_scale,
            target_ms,
            stage_h_css,
        });
        // 始终展开态：progress 恒 1.0（宽度 = expanded_w；高度由 resize_anim 单独插值）。
        self.progress.value = 1.0;
        self.progress.target = 1.0;
        self.progress.velocity = 0.0;
        self.animating = true;
        self.anim_time_scale = 1.0;
        self.anim_last_tick_qpc = 0;
        self.anim_start_qpc = qpc();
        self.perf
            .begin_anim(b'R', target_ms, self.display_refresh_hz, self.anim_fps);
        crate::logline!(
            "tab resize anim start {} -> {} grow={} spring={} sim_settle_ms={:.1} target_ms={:.0} time_scale={:.4} peak_k={:.5} peak_h_css={:.1} stage_h_css={}",
            from_h_css,
            to_h_css,
            grow as i32,
            spring_name,
            sim_settle_ms,
            target_ms,
            time_scale,
            peak_k,
            peak_h_css,
            stage_h_css
        );
        self.request_frame_soon();
        true
    }

    /// 验收钩子：从控制文件读假光标 + 鼠标/键盘边沿（不碰真实输入设备）。
    /// 文件格式（每行 key=value，整体重读）：x / y / escape / click。
    /// 用 mtime+len 缓存：文件没变就不重复读（否则每 15.6ms 一次文件 IO 会给测量/空闲 CPU 抹黑）。
    fn reload_test_input(&mut self) {
        let Some(path) = self.test_input.clone() else { return };
        let sig = std::fs::metadata(&path)
            .ok()
            .and_then(|m| Some((m.modified().ok()?, m.len())));
        let Some(sig) = sig else { return };
        if self.test_input_sig == Some(sig) {
            return;
        }
        self.test_input_sig = Some(sig);
        let Ok(text) = std::fs::read_to_string(&path) else { return };
        let get = |key: &str| -> Option<i32> {
            text.lines().find_map(|l| {
                let (k, v) = l.split_once('=')?;
                if k.trim() == key {
                    v.trim().parse::<i32>().ok()
                } else {
                    None
                }
            })
        };
        if let (Some(x), Some(y)) = (get("x"), get("y")) {
            self.test_cursor = Some((x, y));
        }
        self.test_escape_flag = get("escape").unwrap_or(0) != 0;
        self.test_click_flag = get("click").unwrap_or(0) != 0;
    }

    fn poll_test_input(&mut self, inside: bool) {
        // 设置窗预览期间不因 ESC / 点击岛外收起（用户正在调参数）。
        let preview = self.preview.is_some();
        if self.test_escape_flag && !self.test_prev_escape && self.expanded && !self.animating && !preview {
            logline!("esc collapse");
            self.toggle();
        }
        self.test_prev_escape = self.test_escape_flag;
        // v0.5.3：点击岛外收起仅 Hover 模式（与 poll_global_input 同一口径）。
        if self.settings.expand_mode == settings::ExpandMode::Hover
            && self.test_click_flag
            && !self.test_prev_click
            && self.expanded
            && !inside
            && !self.drag.active
            && self.card_progress_drag.is_none()
            && self.card_volume_drag.is_none()
            && !self.menu_open
            && !preview
        {
            logline!("click outside collapse");
            self.toggle();
        }
        self.test_prev_click = self.test_click_flag;
    }

    /// 验收钩子：`--apply-collapsed-w` 序列 / `--apply-tuck-delay` / `--apply-expand-*` 一次性热应用。
    /// 都走与设置窗滑块相同的热应用路径（apply_settings_impl → apply_layout）。
    fn poll_acceptance_hooks(&mut self) {
        // ---- v0.7.0：稳定性 / 多屏测试钩子（到点一次性执行）----
        let now = tick64();
          if let Some(idx) = self.test_plugin.iter().position(|(d, _)| now >= *d) {
              let (_, spec) = self.test_plugin.remove(idx);
              crate::logline!("test hook: plugin spec={}", spec);
              match run_plugin_test_spec(&spec) {
                  Ok(m) => crate::logline!("test hook: plugin ok {}", m),
                  Err(e) => crate::logline!("test hook: plugin failed {}", e),
              }
          }
          // v0.25.0：输入框组件值（不弹模态窗；与点击输入行确认同一 plugin::set_input_value 路径）。
          if let Some(idx) = self.test_plugin_input.iter().position(|(d, _, _, _)| now >= *d) {
              let (_, pid, field, text) = self.test_plugin_input.remove(idx);
              match crate::plugin::set_input_value(&pid, &field, &text) {
                  Ok(cmd_opt) => {
                      crate::logline!("test hook: plugin input id={} field={} len={} saved", pid, field, text.chars().count());
                      if let Some(cmd) = cmd_opt {
                          match crate::plugin::run_command(&pid, &cmd) {
                              Ok(()) => crate::logline!("test hook: plugin input submit id={} field={} cmd={}", pid, field, cmd),
                              Err(e) => crate::logline!("test hook: plugin input submit failed id={} field={} err='{}'", pid, field, truncate(&e, 80)),
                          }
                      }
                      self.dirty = true;
                      if !self.animating { self.render(); }
                  }
                  Err(e) => crate::logline!("test hook: plugin input failed id={} field={} err='{}'", pid, field, truncate(&e, 80)),
              }
          }
        if let Some(due) = self.hook_capture_drop {
            if now >= due {
                self.hook_capture_drop = None;
                let backend = if self.wgc_active { "wgc" } else { "dda" };
                crate::logline!(
                    "test hook: --test-capture-drop fired -> drop capture source backend={backend} (走真实恢复路径)"
                );
                self.mark_capture_rebuild("test_drop");
                self.capture_reopen_attempt();
            }
        }
        while !self.hook_capture_fail.is_empty() && now >= self.hook_capture_fail[0].0 {
            let (due, hr) = self.hook_capture_fail.remove(0);
            crate::logline!(
                "test hook: --test-capture-fail-hr fired due_ms={due} hr=0x{hr:08X} (下一次 acquire 注入失败)"
            );
            self.capture.force_next_failure(hr);
        }
        if let Some(due) = self.hook_wgc_freeze {
            if now >= due {
                self.hook_wgc_freeze = None;
                if let Some(w) = self.wgc.as_mut() {
                    w.debug_freeze_frames();
                    crate::logline!(
                        "test hook: --test-wgc-freeze fired -> wgc frames frozen (stall 检测应触发恢复)"
                    );
                } else {
                    crate::logline!(
                        "test hook: --test-wgc-freeze ignored (wgc backend not active; 需要 --capture-wgc)"
                    );
                }
            }
        }
        if let Some(due) = self.hook_gfx_lost {
            if now >= due {
                self.hook_gfx_lost = None;
                crate::logline!("test hook: --test-gfx-lost fired -> 注入设备丢失（debug only）");
                self.handle_device_lost("test-hook");
            }
        }
        // v0.7.0 多屏/DPI 测试钩子
        if let Some((due, x, y)) = self.hook_set_position {
            if now >= due {
                self.hook_set_position = None;
                self.anchor = (x, y);
                self.clamp_anchor();
                self.apply_layout(self.progress.value);
                self.save_position();
                crate::logline!(
                    "test hook: --test-set-position fired -> anchor=({},{}) monitor={} saved",
                    self.anchor.0,
                    self.anchor.1,
                    self.monitor_name
                );
                self.request_render();
            }
        }
        while !self.hook_dpi_change.is_empty() && now >= self.hook_dpi_change[0].0 {
            let (due, scale) = self.hook_dpi_change.remove(0);
            crate::logline!(
                "test hook: --test-dpi-change fired due_ms={due} scale={scale:.2} (走 on_dpi_changed)"
            );
            self.on_dpi_changed(scale, "test-hook");
        }
        // v0.6.13：--test-channel 到点执行（模拟闪动 / 直接喂通道消息）。
        if !self.test_channel.is_empty() {
            let now = tick64();
            let mut due: Vec<String> = Vec::new();
            let mut i = 0;
            while i < self.test_channel.len() {
                if now >= self.test_channel[i].0 {
                    due.push(self.test_channel.remove(i).1);
                } else {
                    i += 1;
                }
            }
            for script in due {
                if let Some(app_name) = script.strip_prefix("flash:") {
                    let app = if app_name.eq_ignore_ascii_case("QQ") {
                        shell_flash::FlashApp::QQ
                    } else if app_name.eq_ignore_ascii_case("WeChat") {
                        shell_flash::FlashApp::WeChat
                    } else {
                        crate::logline!("test channel: unknown flash app '{app_name}'");
                        continue;
                    };
                    crate::logline!("test channel: inject flash app={}", app.as_str());
                    self.channels.inject_flash(app);
                } else if let Some(rest) = script.strip_prefix("msg:") {
                    let parts: Vec<&str> = rest.split('|').collect();
                    if parts.len() >= 2 {
                        let app: &'static str = if parts[0].eq_ignore_ascii_case("wechat")
                            || parts[0].contains("微信")
                        {
                            "微信"
                        } else {
                            "QQ"
                        };
                        let msg = channels::ChannelMessage {
                            app,
                            title: parts[1].to_string(),
                            body: parts.get(2).map(|s| s.to_string()).unwrap_or_default(),
                            row_key: parts
                                .get(3)
                                .map(|s| s.to_string())
                                .unwrap_or_else(|| parts[1].to_string()),
                            aumid: "QQ".to_string(),
                        };
                        let now_ms = unix_now_ms();
                        crate::logline!(
                            "test channel: inject msg app='{}' title='{}' body='{}'",
                            msg.app,
                            truncate(&msg.title, 60),
                            truncate(&msg.body, 60)
                        );
                        self.ingest_channel_notices(vec![msg.to_notice(now_ms)], now, now_ms);
                    }
                } else {
                    crate::logline!("test channel: unknown script '{script}'");
                }
            }
        }
        if let Some((due, idx)) = self.test_click_row {
            if tick64() >= due {
                self.test_click_row = None;
                crate::logline!("test hook: click row idx={idx}");
                self.activate_list_hit(media_card::ListHit::Row(idx));
            }
        }
        if let Some((due, sel)) = self.test_click_tab.clone() {
            if tick64() >= due {
                self.test_click_tab = None;
                if let Some(i) = self.resolve_tab_selector(&sel) {
                    let label = self
                        .tabs
                        .get(i)
                        .map(|e| e.label.clone())
                        .unwrap_or_default();
                    crate::logline!(
                        "test hook: click tab {} (idx={}) via activate_bar",
                        label,
                        i
                    );
                    self.activate_bar(media_card::PanelHit::Tab(i));
                } else {
                    crate::logline!("test hook: click tab selector '{}' not found", sel);
                }
            }
        }
        if let Some((due, spec)) = self.test_more_pick.clone() {
            if tick64() >= due {
                self.test_more_pick = None;
                self.run_test_more_pick(&spec);
            }
        }
        if let Some((due, paths)) = self.test_drop_files.clone() {
            if tick64() >= due {
                self.test_drop_files = None;
                crate::logline!("test hook: drop files n={} via accept_dropped_files", paths.len());
                self.accept_dropped_files(paths, "test-hook");
            }
        }
        if let Some((due, paths)) = self.test_drop_hdrop.clone() {
            if tick64() >= due {
                self.test_drop_hdrop = None;
                match build_hdrop(&paths) {
                    Some(hdrop) => {
                        crate::logline!(
                            "test hook: drop hdrop n={} (in-process HDROP -> on_drop_hdrop)",
                            paths.len()
                        );
                        self.on_drop_hdrop(hdrop);
                    }
                    None => crate::logline!("test hook: drop hdrop build failed n={}", paths.len()),
                }
            }
        }
        if let Some((due, spec)) = self.test_list_hit.clone() {
            if tick64() >= due {
                self.test_list_hit = None;
                let parts: Vec<&str> = spec.split(':').collect();
                  let hit = match parts.as_slice() {
                      ["row", n] => n.parse::<usize>().ok().map(media_card::ListHit::Row),
                      ["remove", n] => n.parse::<usize>().ok().map(media_card::ListHit::Remove),
                      // v0.26.4：`tile:<可见行>:<列>`（0 左 / 1 右）—— 验收/调试卡片命中。
                      ["tile", r, c] => match (r.parse::<usize>(), c.parse::<u8>()) {
                          (Ok(r), Ok(c)) if c <= 1 => Some(media_card::ListHit::Tile(r, c)),
                          _ => None,
                      },
                        ["add"] => Some(media_card::ListHit::Add),
                      ["action"] => Some(media_card::ListHit::TitleAction),
                    _ => None,
                };
                if let Some(hit) = hit {
                    crate::logline!("test hook: list hit {:?} via activate_list_hit", hit);
                    self.activate_list_hit(hit);
                } else {
                    crate::logline!("test hook: bad list hit '{}'", spec);
                }
            }
        }
        // v0.6.12：--test-jump-title 到点按标题匹配触发一次 jump（不依赖列表下标）。
        if let Some((due, title)) = self.test_jump_title.clone() {
            if tick64() >= due {
                self.test_jump_title = None;
                if let Some(n) = self.notices.iter().find(|n| n.title.trim() == title.trim()).cloned()
                {
                    crate::logline!(
                        "test hook: jump title '{}' app='{}' aumid='{}'",
                        n.title,
                        n.app,
                        n.aumid
                    );
                    let req = notify_activate::JumpRequest {
                        aumid: n.aumid.clone(),
                        app: n.app.clone(),
                        title: n.title.clone(),
                        body: n.body.clone(),
                        notify_id: n.notify_id,
                    };
                    if !self.jump_ctl.spawn(req) {
                        crate::logline!("test hook: jump busy (ignored)");
                    }
                } else {
                    crate::logline!("test hook: jump title '{}' not found", title);
                }
            }
        }
        // v0.6.11：--test-jump-notice 到点直接触发一次 jump（后台线程；**不模拟桌面点击**）。
        if let Some((due, idx)) = self.test_jump_notice {
            if tick64() >= due {
                self.test_jump_notice = None;
                if let Some(n) = self.notices.get(idx).cloned() {
                    crate::logline!(
                        "test hook: jump notice idx={idx} app='{}' aumid='{}' title='{}'",
                        n.app,
                        n.aumid,
                        n.title
                    );
                    let req = notify_activate::JumpRequest {
                        aumid: n.aumid.clone(),
                        app: n.app.clone(),
                        title: n.title.clone(),
                        body: n.body.clone(),
                        notify_id: n.notify_id,
                    };
                    if !self.jump_ctl.spawn(req) {
                        crate::logline!("test hook: jump busy (ignored)");
                    }
                } else {
                    crate::logline!(
                        "test hook: jump idx={idx} out of range n={}",
                        self.notices.len()
                    );
                }
            }
        }
        // v0.6.8：--test-notify-inject 到点注入假通知（走真实 ingest + 自动弹出路径）。
        if !self.test_notify_inject.is_empty() {
            let now = tick64();
            let mut due: Vec<notifications::Notice> = Vec::new();
            let mut i = 0;
            while i < self.test_notify_inject.len() {
                if now >= self.test_notify_inject[i].0 {
                    due.push(self.test_notify_inject.remove(i).1);
                } else {
                    i += 1;
                }
            }
            for notice in due {
                crate::logline!(
                    "test notify inject app='{}' title='{}' body='{}' time_ms={}",
                    notice.app,
                    notice.title,
                    notice.body,
                    notice.time_ms
                );
                self.ingest_notices(vec![notice], now);
            }
        }
        // v0.7.2：--test-notify-launch 到点注入带 launch URL 的 QQ 通知。
        if !self.test_notify_launch.is_empty() {
            let now = tick64();
            let mut due: Vec<notifications::Notice> = Vec::new();
            let mut i = 0;
            while i < self.test_notify_launch.len() {
                if now >= self.test_notify_launch[i].0 {
                    due.push(self.test_notify_launch.remove(i).1);
                } else {
                    i += 1;
                }
            }
            for notice in due {
                crate::logline!(
                    "test notify launch inject title='{}' launch_url={}",
                    notice.title,
                    notice.launch_url.is_some() as i32
                );
                self.ingest_notices(vec![notice], now);
            }
        }
        // v0.5.11：--test-tone-switch-ms 到点热切换一次 tone（dark↔clear）。
        if let Some(due) = self.hook_tone_switch_tick {
            if tick64() >= due {
                self.hook_tone_switch_tick = None;
                let to_dark = !self.dark_tone;
                self.set_tone(to_dark, true);
                logline!(
                    "test tone switch -> {}",
                    if to_dark { "dark" } else { "clear" }
                );
            }
        }
        // v0.9.1：--test-system-theme-change 到点模拟系统主题切换（走与 WM_SETTINGCHANGE
        // 完全相同的 on_system_setting_change() 热应用路径；debug only）。
        if let Some((due, light)) = self.hook_system_theme_change {
            if tick64() >= due {
                self.hook_system_theme_change = None;
                logline!(
                    "test hook: --test-system-theme-change fired value={} (debug only)",
                    if light { "light" } else { "dark" }
                );
                self.system_theme_override = Some(light);
                self.on_system_setting_change("test-hook");
            }
        }
        // v0.8：--test-frame-rate 到点热切换一次帧率上限（与设置窗点选同一条热生效路径）。
        if let Some((due, cap)) = self.hook_frame_rate {
            if tick64() >= due {
                self.hook_frame_rate = None;
                let before = self.settings.frame_rate_cap;
                let mut s = self.settings.clone();
                s.frame_rate_cap = cap;
                crate::logline!(
                    "test hook: --test-frame-rate fired cap={} (before={}) -> apply_settings_impl (hot apply path)",
                    cap,
                    before
                );
                self.apply_settings_impl(s, false);
            }
        }
        // v0.9.2：--test-language-change 到点热切换一次界面语言（与设置窗语言行**同一条**路径：
        // apply_settings_impl(…, persist=true) → 全局 i18n + 设置窗重装 + 岛文字层缓存失效 + 落盘）。
        if let Some((due, lang)) = self.hook_language_change {
            if tick64() >= due {
                self.hook_language_change = None;
                let before = self.settings.language;
                let mut s = self.settings.clone();
                s.language = lang;
                crate::logline!(
                    "test hook: --test-language-change fired language={} (before={}) -> apply_settings_impl (hot apply path, persisted)",
                    lang.as_str(),
                    before.as_str()
                );
                self.apply_settings_impl(s, true);
            }
        }
        // v0.13.0：--test-push-toggle 到点热切换本地推送开关（与设置窗开关同一路径：apply_settings_impl + 落盘）。
          if let Some((due, on)) = self.hook_push_toggle {
            if tick64() >= due {
                self.hook_push_toggle = None;
                let before = self.settings.push_enabled;
                let mut s = self.settings.clone();
                s.push_enabled = on;
                crate::logline!(
                    "test hook: --test-push-toggle fired pushEnabled={} (before={}) -> apply_settings_impl (hot apply path, persisted)",
                    on as i32,
                    before as i32
                );
                self.apply_settings_impl(s, true);
              }
          }
          // v0.26.1：剪贴板标题行右上角扩展入口（可重复：打开→关闭→再打开）。
          if let Some(idx) = self.test_title_action.iter().position(|d| tick64() >= *d) {
              let due = self.test_title_action.remove(idx);
              crate::logline!("test hook: title action due={} via activate_list_hit(TitleAction)", due);
              self.activate_list_hit(media_card::ListHit::TitleAction);
          }
          // v0.19.0：--test-icon-theme 到点热切换主题图标（与设置窗主题图标行同一路径：apply_settings_impl + 落盘）。
          if let Some((due, light)) = self.hook_icon_theme {
              if tick64() >= due {
                  self.hook_icon_theme = None;
                  let before = self.settings.icon_theme;
                  let mut s = self.settings.clone();
                  s.icon_theme = if light { settings::IconTheme::Light } else { settings::IconTheme::Dark };
                  crate::logline!(
                      "test hook: --test-icon-theme fired iconTheme={} (before={}) -> apply_settings_impl (hot apply path, persisted)",
                      s.icon_theme.as_str(),
                      before.as_str()
                  );
                  self.apply_settings_impl(s, true);
              }
          }
        // --apply-expand-mode / --apply-hover-expand-secs / --apply-auto-collapse-secs：
        // 启动后热应用一次展开设置（验证 v0.5.3 热生效路径）。
        if let Some((due, mode, hover_secs, auto_secs)) = self.hook_expand {
            if tick64() >= due {
                self.hook_expand = None;
                let mut s = self.settings.clone();
                if let Some(mode) = mode {
                    s.expand_mode = mode;
                }
                if let Some(secs) = hover_secs {
                    s.hover_expand_secs = secs;
                }
                if let Some(secs) = auto_secs {
                    s.auto_collapse_secs = secs;
                }
                logline!(
                    "hook apply expand settings mode={} hoverExpandSecs={:?} autoCollapseSecs={:?} (hot apply path)",
                    s.expand_mode.as_str(),
                    hover_secs,
                    auto_secs
                );
                self.apply_settings_impl(s, true);
            }
        }
        // --apply-auto-pop-secs：v0.6.9 启动后热应用一次自动弹出停留秒数（验证「只影响下一次」）。
        if let Some((due, secs)) = self.hook_auto_pop_secs {
            if tick64() >= due {
                self.hook_auto_pop_secs = None;
                logline!("hook apply auto_pop_secs={} (hot apply path)", secs);
                let mut s = self.settings.clone();
                s.auto_pop_secs = secs;
                self.apply_settings_impl(s, true);
            }
        }
        // --apply-tuck-delay：启动后热应用一次新的贴边等待秒数（验证设置热生效）。
        if let Some((due, secs)) = self.hook_tuck_delay {
            if tick64() >= due {
                self.hook_tuck_delay = None;
                logline!("hook apply tuck_delay_secs={} (hot apply path)", secs);
                let mut s = self.settings.clone();
                s.tuck_delay_secs = secs;
                self.apply_settings_impl(s, true);
            }
        }
        // --apply-collapsed-w：按固定间隔依次热改收起宽。
        if self.hook_widths.is_empty() {
            return;
        }
        let now = tick64();
        if now < self.hook_next_tick {
            return;
        }
        let n = self.hook_widths.remove(0);
        self.hook_next_tick = now + K_HOOK_WIDTH_STEP_MS;
        logline!("hook apply collapsed_w={} (hot apply path)", n);
        let mut s = self.settings.clone();
        s.collapsed_w = n;
        self.apply_settings_impl(s, true);
    }

    /// 布局一帧：按 spring 进度算窗口 = 面板尺寸（task-55 移除投影后 pad=0），
    /// 放到 anchor/tuck 位置，同步 swapchain / 抓屏纹理。
    ///
    /// tuck 时尺寸从收起/展开尺寸平滑插值到细线 (K_TUCK_LINE_W × K_TUCK_LINE_H)。
    fn apply_layout(&mut self, t: f64) {
        // task-59：窗口即将移动/改尺寸 → **先**确保整屏快照存在，再 SetWindowPos。
        // 这是比"每个调用点自己记得快照"更可靠的单一入口：任何运动（拖动/动画/tuck/设置热改）
        // 都会走 apply_layout，保证第一帧就有正确的整屏背景可裁（否则第一帧会画错位）。
        self.ensure_desktop_snapshot();
        // task-60e：ensure 之后再记录运动时刻——这样 ensure 能用"上一帧时间"判断
        // 本次运动是否是新一次起手（新起手才刷新快照，动画中途不重复刷新）。
        self.last_motion_tick = tick64();
        let cw = self.collapsed_w_css() as f64;
        let ch = self.collapsed_h_css() as f64;
        let panel_w_css = cw + (self.expanded_w_css() as f64 - cw) * t;
        let exp_h_css = self.expanded_h_css() as f64;
        // v0.15.0：切 tab 高度过渡——宽度仍走 progress（=1 → expanded_w）；高度由 resize_anim 的弹簧插值
        // 从切换前高度平滑展开/收拢到新 tab 的目标高度（progress 恒 1.0，因此不会误走收起档）。
        let panel_h_css = match &self.resize_anim {
            Some(ra) => tab_resize_panel_h_css(ra.from_h_css, ra.to_h_css, ra.spring.value),
            None => ch + (exp_h_css - ch) * t,
        };
        let mut pw = (panel_w_css * self.scale as f64).ceil() as i32;
        let mut ph = (panel_h_css * self.scale as f64).ceil() as i32;
        // 1 = 完全 tucked，0 = 完全拉出；smoothstep 后把尺寸收敛到细线。
        let tu = (1.0 - self.tuck_t.clamp(0.0, 1.0)) as f64;
        let te = tu * tu * (3.0 - 2.0 * tu);
        pw = (pw as f64 + (K_TUCK_LINE_W as f64 - pw as f64) * te).round() as i32;
        ph = (ph as f64 + (K_TUCK_LINE_H as f64 - ph as f64) * te).round() as i32;
        // v0.20.2: stage width = target expanded width (no side margin); clamp overshoot width to stage width.
        // -> at expand end window x/width do NOT change (only height shrinks, cropping transparent bottom margin);
        //    old stage frame and new static frame align horizontally -> no DWM +22px right flash.
        let need_stage = self.animating || self.tuck_anim.is_some();
        let (win_w, win_h) = if need_stage { self.stage_size_dev() } else { (pw, ph) };
        let (w, h) = if need_stage { clamp_stage_panel(pw, ph, win_w, win_h) } else { (pw, ph) };
        if let Some(ra) = &self.resize_anim {
            crate::logline!(
                "tab resize frame h_css={:.1} k={:.3} panel={}x{}",
                panel_h_css,
                ra.spring.value,
                w,
                h
            );
        }
        // task-60 Phase 1：动画期（含 tuck 过渡）窗口临时放大到 stage（展开态最大尺寸）。
        // 面板矩形在 stage 内变化 → 动画帧 **零 SetWindowPos / 零 ResizeBuffers / 零纹理重建**；
        // 空闲时窗口仍 = 面板（命中/齿轮/托盘/文字/位置记忆全部保持旧语义）。
        self.panel_x = ((win_w - w) / 2).max(0);
        self.panel_y = 0;
        let (x, y) = if need_stage {
            // stage 水平居中于 anchor、顶部对齐 anchor；面板在 stage 内同样居中 → 可见面板位置与旧版一致。
            (self.anchor.0 - win_w / 2, self.anchor.1)
        } else {
            self.window_target_pos(w, h)
        };
        if self.tuck_t > 0.0 && self.tuck_t < 1.0 {
            // tuck 过渡每帧一行：验收时直接数中间尺寸，证明不是瞬跳（报面板尺寸/屏幕位置）。
            logline!(
                "tuck frame size={}x{} at=({},{}) tuck_t={:.3}",
                w,
                h,
                x + self.panel_x,
                y + self.panel_y,
                self.tuck_t
            );
        }
        let t_layout0 = qpc();
        // 只有几何真的变化才 SetWindowPos（stage 期间几何恒定 → 动画帧 0 次系统调用）。
        if self.applied_win != Some((x, y, win_w, win_h)) {
            let mut flags = SWP_NOACTIVATE.0;
            // v0.26.20：准备 stage 首帧期间窗口已 SW_HIDE；这里绝不能再带 SWP_SHOWWINDOW，
            // 否则会在 render/Present 之前把窗口重新显示出来，旧的收起表面又按 stage 原点闪一下。
            // 首帧 Present+DwmFlush 后由同一帧末尾显式 ShowWindow(SW_SHOWNOACTIVATE)。
            if !self.hide_until_stage_ready {
                flags |= SWP_SHOWWINDOW.0;
            }
            let _ = unsafe {
                SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    x,
                    y,
                    win_w,
                    win_h,
                    SET_WINDOW_POS_FLAGS(flags),
                )
            };
            self.applied_win = Some((x, y, win_w, win_h));
        }
        if self.stage_mode != need_stage {
            self.stage_mode = need_stage;
            logline!(
                "stage {} window={}x{} panel={}x{} panel_offset=({}, {}) win=({}, {})",
                if need_stage { "enter" } else { "exit" },
                win_w,
                win_h,
                w,
                h,
                self.panel_x,
                self.panel_y,
                x,
                y
            );
        }
        let t_setwin = qpc();
        if let Err(e) = self.gfx.resize(win_w, win_h) {
            logline!("resize {win_w}x{win_h} failed: {e}");
        }
        let t_resize = qpc();
        if !self.capture_ensure(win_w, win_h) {
            logline!("ensure_capture {win_w}x{win_h} failed");
        }
        let t_alloc = qpc();
        self.capture.mark_stale();
        if self.perf.enabled && self.animating {
            crate::logline!(
                "dbg layout anim win={}x{} panel={}x{} cap={}x{}",
                win_w,
                win_h,
                w,
                h,
                self.capture.capture_size().0,
                self.capture.capture_size().1
            );
        }
        self.width = w;
        self.height = h;
        self.win_w = win_w;
        self.win_h = win_h;
        // task-60 Phase 0/1：动画帧耗时分解（现在 SetWindowPos/ResizeBuffers 应只在 stage 进出时非零）。
        if self.perf.enabled && self.animating {
            self.perf.anim_layout_us.push(qpc_us(t_setwin - t_layout0));
            self.perf.anim_setwin_us.push(qpc_us(t_setwin - t_layout0));
            self.perf.anim_resize_us.push(qpc_us(t_resize - t_setwin));
            self.perf.anim_capalloc_us.push(qpc_us(t_alloc - t_resize));
        }
    }

    // ---------------------------------------------------------- tuck

    fn start_tuck_anim(&mut self, to: f32) {
        logline!(
            "tuck anim start from={:.3} to={:.3} dur_ms={} line={}x{}",
            self.tuck_t,
            to,
            K_TUCK_ANIM_MS,
            K_TUCK_LINE_W,
            K_TUCK_LINE_H
        );
        self.tuck_anim = Some(TuckAnim { start_tick: tick64(), from: self.tuck_t, to });
        // task-50：tuck 过渡也按动画帧埋点（若当前没有展开/收起动画在记）
        if self.perf.anim_kind == 0 {
            self.perf.begin_anim(b'T', K_TUCK_ANIM_MS as f64, self.display_refresh_hz, self.anim_fps);
            self.anim_last_tick_qpc = 0;
        }
        self.ensure_frame_timer();
        // v0.26.20：空闲收起态帧定时器在慢档网格上，ensure 不会提前下一帧（实测贴边开始后首帧迟到150ms）。
        // 必须像展开/收起一样把当前定时器重排到 ~1ms；否则延迟期间旧画面留在 stage 新原点=向左闪，
        // 且 start_tick 已经把延迟计入动画，首帧只剩 tuck_t≈0.376 的小尺寸（跳变）。时钟重置在首帧显示时。
        self.request_frame_soon();
    }

    /// 推进 tuck 动画；返回本帧是否推进了它（含最后一帧：保证精确终态也被 apply_layout）。
    fn step_tuck(&mut self, now: u64) -> bool {
        let Some(a) = self.tuck_anim else { return false };
        // v0.26.20：stage 首帧还没 Present/显示时，不消耗动画时间也不缩尺寸：
        // 第一帧按 from（完整当前形态）渲染，DwmFlush+Show 后把 start_tick 置为此刻；从下一帧才真正开始缩。
        if self.hide_until_stage_ready {
            self.tuck_t = a.from;
            return true;
        }
        let dur = K_TUCK_ANIM_MS.max(1) as f32;
        let t = ((now.saturating_sub(a.start_tick)) as f32 / dur).clamp(0.0, 1.0);
        let e = t * t * (3.0 - 2.0 * t);
        self.tuck_t = a.from + (a.to - a.from) * e;
        if t >= 1.0 {
            self.tuck_t = a.to;
            self.tuck_anim = None;
            if a.to == 0.0 {
                // 细线稳定态：打印最终尺寸/位置（radius 见随后首帧的 glassParams state=tuck-line）。
                let (x, y) = self.window_target_pos(K_TUCK_LINE_W, K_TUCK_LINE_H);
                logline!(
                    "tuck line size={}x{} at=({}, {}) (transition end)",
                    K_TUCK_LINE_W,
                    K_TUCK_LINE_H,
                    x,
                    y
                );
            } else {
                logline!("tuck line transition end (pulled out) tuck_t={:.3}", self.tuck_t);
            }
        }
        true
    }

    /// 进入 tuck：收缩成贴在工作区顶部的细线（130×6 device，真胶囊）。
    /// 「永不贴边」（settings.tuck_never）时直接忽略：拖到顶边松手也只正常停在顶部。
    fn enter_tuck(&mut self) {
        if self.preview.is_some() {
            // 设置窗预览期间岛保持展开，即使用户把它拖到顶部也不缩成细线。
            logline!("tuck disabled (preview: settings open)");
            return;
        }
        if self.settings.tuck_never {
            logline!("tuck disabled (never)");
            return;
        }
        self.tucked = true;
        self.tuck_out = false;
        self.tuck_sticky = true;
        if self.expanded {
            self.toggle();
        }
        // v0.26.20：从普通胶囊（非 stage）缩边，窗口会从 420x53@x=anchor-210 变成
        // stage 897x363@x=anchor-448。先隐藏，等完整的当前胶囊在 stage 居中位置真正 Present 后再显示，
        // 避免 DWM 把上一帧 420 宽旧表面按 stage 左上角摆到 anchor-448 → 先向左闪再缩。
        if !self.stage_mode && unsafe { IsWindowVisible(self.hwnd) }.as_bool() {
            self.hide_until_stage_ready = true;
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            logline!("stage enter hide (tuck from non-stage): hidden until first full-size tuck frame presented");
        }
        self.start_tuck_anim(0.0);
        self.apply_layout(self.progress.value);
        logline!(
            "tuck enter anchor=({}, {}) line={}x{} (transition start from current size)",
            self.anchor.0,
            self.anchor.1,
            K_TUCK_LINE_W,
            K_TUCK_LINE_H
        );
    }

    /// 退出 tuck（立刻恢复完整尺寸；拖动等不关心过渡的路径用）。
    fn leave_tuck(&mut self) {
        self.tucked = false;
        self.tuck_out = true;
        self.tuck_sticky = false;
        self.tuck_anim = None;
        self.tuck_t = 1.0;
    }

    /// 平滑退出 tuck：tuck_t 插值回 1（细线上悬停拉出 / 点击展开用，不瞬跳）。
    fn leave_tuck_smooth(&mut self) {
        self.tucked = false;
        self.tuck_out = true;
        if self.tuck_t < 0.999 {
            self.start_tuck_anim(1.0);
        }
    }

    // ---------------------------------------------------------- 拖拽 / 点击

    /// 从鼠标消息的 lParam 取 client 坐标，再换算成屏幕坐标。
    /// （用 lParam 而不是 GetCursorPos：真实拖拽一致，同时允许验收脚本 PostMessage 合成拖拽，
    /// 不会去碰用户的真实鼠标。）
    fn lparam_screen(&self, lp: LPARAM) -> (i32, i32) {
        let x = (lp.0 as u32 & 0xFFFF) as i16 as i32;
        let y = ((lp.0 as u32 >> 16) & 0xFFFF) as i16 as i32;
        let mut wr = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut wr) }.is_err() {
            return (x, y);
        }
        (wr.left + x, wr.top + y)
    }

    fn on_lbutton_down(&mut self, lp: LPARAM) {
        // 输入窗模态期间：岛的鼠标消息一律忽略（输入窗自己处理；防止误触收起/拖拽）。
        if self.input_open {
            return;
        }
        // v0.16.1：新的一次按下 → 清掉上一次拖出遗留的「吞掉松手」标记与拖出候选。
          self.clip_drag_skip_click = false;
          self.clip_drag_armed = None;
          let screen_pt = self.lparam_screen(lp);
          // v0.26.2：真实输入已由 WM_NCHITTEST 按当前玻璃轮廓过滤；合成/PostMessage 路径同样拦截，
          // 未出现的区域（玻璃轮廓之外）不进入拖拽/收起状态机。
          if !self.pt_on_island(screen_pt) {
              return;
          }
          // v0.5.3 悬停状态机（fly-island useHoverExpand 的 pointerdown）：
        // 按下即取消待展开计时并解除武装；松开前不自动收起（pressingRef）。
        self.pressing = true;
        self.press_screen = Some(screen_pt);
        if self.settings.expand_mode == settings::ExpandMode::Hover && self.hover_armed {
            self.hover_armed = false;
            logline!("expand armed=false (pointerdown; pending hover cancelled)");
        }
          // v0.4.1 顶部功能区（tab / 复位 / 设置）：命中则只准备消费这次点击，
          // 不进入拖拽/展开收起状态机。v0.26.2：展开动画期只要图标已经被玻璃轮廓揭示出来就能点。
          if self.render_content_active() {
            if let Some(hit) = self.screen_pt_on_bar(screen_pt) {
                self.bar_pressed = Some(hit);
                let hit_desc = match hit {
                    media_card::PanelHit::Tab(i) => self
                        .tabs
                        .get(i)
                        .map(|e| e.label.clone())
                        .unwrap_or_else(|| "tab".to_string()),
                    media_card::PanelHit::More => "more".to_string(),
                    other => other.as_str().to_string(),
                };
                crate::logline!("panel bar press hit={}", hit_desc);
                return;
            }
        }
        // v0.5 列表页（消息/待办）：勾选圈 / 删除 × / 加号 / 行本身都**按下即吞掉**
        // （不进拖拽/收起状态机）；真正动作在松手时消费（与卡片按钮同一模式）。
        if self.active_tab != media_card::PanelTab::Media {
            if let Some(hit) = self.screen_pt_on_list(screen_pt) {
                let mut wr = RECT::default();
                let _ = unsafe { GetWindowRect(self.hwnd, &mut wr) };
                crate::logline!(
                    "list press tab={} hit={} idx={:?} pt=({},{}) wr=({},{},{},{}) (drag suppressed)",
                    self.active_tab.label(),
                    hit.as_str(),
                    hit.index(),
                    screen_pt.0,
                    screen_pt.1,
                    wr.left,
                    wr.top,
                    wr.right - wr.left,
                    wr.bottom - wr.top
                );
                self.list_pressed = Some(hit);
                // v0.16.1：剪贴板行（文本 / 文件 / 拖入）按下后可拖出；越过阈值才真正开始 OLE 拖放。
                if self.active_tab == media_card::PanelTab::Clipboard {
                    if let media_card::ListHit::Row(row) = hit {
                        let idx = self.list_scroll + row;
                        if self.clipboard.entries().get(idx).is_some() {
                            self.clip_drag_armed = Some((idx, screen_pt));
                            unsafe {
                                SetCapture(self.hwnd);
                            }
                        }
                    }
                }
                return;
            }
        }
          // v0.4 卡片按钮：**按下即吞掉**（不进拖拽状态机，避免「点播放」变成拖窗口）。
          // v0.26.2：展开动画期卡片按目标布局固定在最终位置，按钮/进度条/音量轨一出现就能点/拖。
          if self.render_card_active() {
            let dip = self.screen_pt_to_panel_dip(screen_pt);
            let hit = self.screen_pt_on_card_button(screen_pt);
            let mut wr = RECT::default();
            let _ = unsafe { GetWindowRect(self.hwnd, &mut wr) };
            crate::logline!(
                "media card press pt=({},{}) wr=({},{}) panel=({},{}) scale={:.2} dip={:?} hit={}",
                screen_pt.0,
                screen_pt.1,
                wr.left,
                wr.top,
                self.panel_x,
                self.panel_y,
                self.scale,
                dip.map(|(x, y)| (format!("{x:.1}"), format!("{y:.1}"))),
                hit.map(|h| h.as_str()).unwrap_or("none")
            );
            if let Some(hit) = hit {
                if hit == media_card::CardHit::Progress {
                    // v0.4 进度条：进入拖动态（吞掉面板拖拽/收起），松手 seek / 回弹。
                    self.begin_progress_drag(screen_pt);
                    return;
                }
                if hit == media_card::CardHit::Volume {
                    // v0.5.1 音量滑轨：进入拖动态（拖动即提交），窗口不动。
                    self.begin_volume_drag(screen_pt);
                    return;
                }
                self.card_pressed = Some(hit);
                self.card_bg_pressed = false;
                crate::logline!("media card press hit={} (drag suppressed)", hit.as_str());
                return;
            }
        }
        // v0.4 卡片背景（非按钮）：点击不收起，但**保留拖拽**（岛仍可拖动）。
        self.card_bg_pressed = self.screen_pt_on_card(screen_pt);
        if self.tucked && !self.tuck_out {
            // 点在 tuck 条上：松手时展开（不进入拖拽）
            self.drag.active = false;
            return;
        }
        self.anchor_from_window();
        // task-59：按下鼠标可能是拖动的开端 → 提前准备整屏快照（只一次，约 30~40ms），
        // 避免越过拖动阈值那一刻才发现没快照（第一帧背景错位/起手卡顿）。
        if !self.wgc_active && !self.capture.has_desktop() {
            self.ensure_desktop_snapshot();
        }
        let c = self.lparam_screen(lp);
        self.drag = DragState {
            active: true,
            moved: false,
            start_cursor: c,
            start_anchor: self.anchor,
            pending_anchor: None,
        };
        unsafe {
            SetCapture(self.hwnd);
        }
    }

    fn on_mouse_move(&mut self, lp: LPARAM) {
        // v0.5.1 音量滑轨拖动：按下后移动只更新本地预览 + 30ms 节流提交，
        // **不进入窗口拖拽**（`self.drag.active` 全程 false → SetWindowPos 不会被触发）。
        if self.card_volume_drag.is_some() {
            let pt = self.lparam_screen(lp);
            self.update_volume_preview(pt);
            return;
        }
        // v0.4 进度条拖动：按下进度条后，移动（即使移出进度条/移出卡片）只更新预览，
        // **不进入窗口拖拽**（`self.drag.active` 全程 false → SetWindowPos 不会被触发）。
        if self.card_progress_drag.is_some() {
            let pt = self.lparam_screen(lp);
            self.update_progress_preview(pt);
            return;
        }
        // v0.16.1：剪贴板行按住拖动 → 超过阈值 → OLE 拖出（不移动岛；拖完不触发行点击）。
        if let Some((idx, start)) = self.clip_drag_armed {
            let c = self.lparam_screen(lp);
            let dx = (c.0 - start.0) as f64;
            let dy = (c.1 - start.1) as f64;
            let threshold = ((K_DRAG_THRESHOLD_CSS * self.scale) as f64).max(4.0);
            if (dx * dx + dy * dy).sqrt() >= threshold {
                self.clip_drag_armed = None;
                self.list_pressed = None;
                self.clip_drag_skip_click = true;
                unsafe {
                    let _ = ReleaseCapture();
                }
                self.start_clip_drag_out(idx);
                self.clip_drag_skip_click = true;
                self.list_hover = media_card::ListHover::None;
                self.dirty = true;
                self.render();
            }
            return;
        }
        if !self.drag.active {
            return;
        }
        let c = self.lparam_screen(lp);
        let dx = c.0 - self.drag.start_cursor.0;
        let dy = c.1 - self.drag.start_cursor.1;
        let threshold = K_DRAG_THRESHOLD_CSS * self.scale;
        if !self.drag.moved && ((dx * dx + dy * dy) as f32).sqrt() >= threshold {
            self.drag.moved = true;
            // task-60d：拖动需要**整屏**桌面快照（可能拖到屏幕任意位置）。在越过阈值这一刻
            // （第一帧移动之前、begin_drag 之前）一次性准备好：
            // 区域快照 → 先丢；短等 DDA 帧（2ms，桌面在变化时可成功）；否则整屏 BitBlt（~80ms，一次性）。
            // 这样拖动帧内不再出现"快照重建 80ms"导致的 content_err / 帧间隔尖峰。
            // v0.5.8：WGC 后端不需要 desktop 快照（每帧直接从 WGC 全屏帧拷当前窗口矩形），
            // 跳过整屏 BitBlt/快照准备，避免拖动起手多付 5~80ms。
            if !self.wgc_active {
                if self.capture.has_desktop() && self.capture.desktop_is_region_snapshot() {
                    self.capture.drop_desktop_cache();
                }
                if !self.capture.has_desktop() {
                    let got = if self.capture.has_dup() {
                        self.capture
                            .snapshot_desktop(&self.gfx.device, &self.gfx.context, 2)
                    } else {
                        false
                    };
                    if !got {
                        let ok = self
                            .capture
                            .seed_desktop_via_bitblt(&self.gfx.device, &self.gfx.context, self.hwnd);
                        logline!("drag start full desktop seed bitblt={}", ok as i32);
                    }
                }
            }
            if self.tucked {
                self.leave_tuck();
            }
            self.perf.begin_drag(self.anchor);
            // 诊断钩子：模拟「拖动开始时缓存从未填充」的边界情况（验证 BitBlt 整屏兜底）。
            if self.test_drop_cache_on_drag && !self.wgc_active {
                self.test_drop_cache_on_drag = false;
                self.capture.drop_desktop_cache();
                logline!("test hook: desktop cache dropped at drag start (simulate no-cache)");
                // 钩子场景强制走一次 BitBlt 兜底，验证"无 DDA 快照"时的降级路径。
                let ok = self
                    .capture
                    .seed_desktop_via_bitblt(&self.gfx.device, &self.gfx.context, self.hwnd);
                logline!("test hook: bitblt seed={}", ok as i32);
            }
            logline!("drag start anchor=({}, {})", self.anchor.0, self.anchor.1);
        }
        if self.drag.moved {
            let anchor = (self.drag.start_anchor.0 + dx, self.drag.start_anchor.1 + dy);
            // task-57：mousemove 只记录 pending 位置，**不调 apply_layout/SetWindowPos**。
            // 快速拖动时事件可达 500~1000/s：逐事件 SetWindowPos 会让 DWM 被高频触发、
            // 每帧位移忽大忽小（实测 120/180/220/1080px 乱跳）→ 抽搐；且每事件 ~1.1ms
            // 的 apply 成本会吃掉 60fps 预算。改由 frame_tick 每帧最多应用一次。
            // 事件路径不做钳制/系统调用：只记录原始 pending 位置（钳制放到 frame_tick 每帧一次），
            // 这样 500~1000 事件/s 时每个 WM_MOUSEMOVE 的成本≈几个整数运算。
            self.drag.pending_anchor = Some(anchor);
            if self.perf.enabled {
                let mx = anchor.0 - self.perf.last_present_win.0;
                let my = anchor.1 - self.perf.last_present_win.1;
                let misalign = ((mx * mx + my * my) as f64).sqrt();
                self.perf.moves += 1;
                self.perf.misalign_px.push(misalign);
                self.perf.last_move_qpc = qpc();
                logline!(
                    "perf ev move t_ms={:.1} pending=({}, {}) misalign_px={:.0}",
                    self.perf.us(self.perf.last_move_qpc - self.perf.t_start) / 1000.0,
                    anchor.0,
                    anchor.1,
                    misalign
                );
            }
        }
    }

    fn on_lbutton_up(&mut self) {
        // v0.5.3 悬停状态机：松手结束 pressingRef；按下点留给顶栏 collapse 区判定。
        // （放在输入窗早退之前：输入窗模态期间漏掉的松手也要清掉按压态，否则自动收起永远被推迟。）
        self.pressing = false;
        let press_screen = self.press_screen.take();
          // 输入窗模态期间：忽略岛的松手消息（输入窗关闭后由 activate_list_hit 继续）。
          if self.input_open {
              return;
          }
          // v0.26.2：没有对应按下的松手（按下点落在当前玻璃轮廓之外被拦截 / 合成消息）→
          // 不消费任何点击、不触发展开/收起/拖拽（与真实输入下 WM_NCHITTEST 穿透一致）。
          if press_screen.is_none() {
              return;
          }
          // v0.16.1：拖出结束后的同一次松手 → 只清理状态，不触发行点击/收起/拖动。
        if self.clip_drag_skip_click {
            self.clip_drag_skip_click = false;
            self.clip_drag_armed = None;
            self.list_pressed = None;
            unsafe {
                let _ = ReleaseCapture();
            }
            return;
        }
        // v0.5.1 音量滑轨拖动：松手 = 最后一次强制提交（拖动即提交，不回跳），绝不触发面板收起/展开。
        if self.card_volume_drag.is_some() {
            self.finish_volume_drag(true);
            return;
        }
        // v0.4 进度条拖动：松手 = 提交 seek（失败 → 自动回弹 + 2s 提示），绝不触发面板收起/展开。
        if self.card_progress_drag.is_some() {
            self.finish_progress_drag(true);
            return;
        }
        // 顶部功能区点击消费掉这次按下/松开：切 tab / 复位 / 打开设置窗，
        // 绝不触发“点击面板收起”。
        if let Some(hit) = self.bar_pressed.take() {
            self.activate_bar(hit);
            return;
        }
        // v0.5 列表页点击消费：勾选 / 删除 / 加号 / 行本身 —— 绝不触发收起/拖拽。
        if let Some(hit) = self.list_pressed.take() {
            self.activate_list_hit(hit);
            return;
        }
        // v0.4 卡片按钮：执行 SMTC 控制（播放/暂停、上一首、下一首），**不触发展开/收起**。
        if let Some(hit) = self.card_pressed.take() {
            // v0.5.1 喇叭图标：单击 toggle 静音（与播放按钮同一「按下吞掉、松手消费」模式）。
            if hit == media_card::CardHit::Mute {
                self.on_volume_mute_click();
                return;
            }
            let ok = match hit {
                media_card::CardHit::PlayPause => self.media.toggle_play_pause(),
                media_card::CardHit::Prev => self.media.previous(),
                media_card::CardHit::Next => self.media.next(),
                // 进度条/音量条按下走各自拖动态，永远到不了这里。
                media_card::CardHit::Progress | media_card::CardHit::Volume | media_card::CardHit::Mute => {
                    false
                }
            };
            // 立即轮询一次：状态/换歌日志与卡片尽快更新（仍走 frame_tick，不新增线程）。
            self.media_poll_tick = 0;
            self.dirty = true;
            crate::logline!(
                "media ctrl hit={} ok={} (card button click consumed; no expand/collapse)",
                hit.as_str(),
                ok as i32
            );
            self.render();
            return;
        }
        let card_bg = std::mem::take(&mut self.card_bg_pressed);
        let was_drag = self.drag.active && self.drag.moved;
        // task-57：松手时先把还没应用的 pending 位置落地（最终位置必须等于最后一次鼠标位置）。
        if let Some(anchor) = self.drag.pending_anchor.take() {
            self.anchor = anchor;
            self.apply_layout(self.progress.value);
        }
        self.drag = DragState::default();
        unsafe {
            let _ = ReleaseCapture();
        }
        if was_drag {
            self.clamp_anchor();
            self.save_position();
            let work = self.work_area_at(self.anchor);
            let edge = (K_TUCK_EDGE_CSS * self.scale).round() as i32;
            // v0.7.0：贴边永远按**当前屏**工作区顶边算（monitors::near_top，与旧 `< edge` 语义一致）。
            let near_top = monitors::near_top(self.anchor.1, work.top, edge);
            if near_top {
                self.enter_tuck();
            } else {
                self.leave_tuck();
                self.apply_layout(self.progress.value);
            }
            logline!(
                "drag end anchor=({}, {}) near_top={} monitor={}",
                self.anchor.0,
                self.anchor.1,
                near_top,
                self.monitor_name
            );
            self.perf.end_drag();
            // 拖动期间帧定时器的实际节拍（验证 16ms 是否真的 ~16ms，而不是 15.6/31.25 交替）。
            self.perf.log_timer_quantization();
            // 抓屏恢复：拖动期间抓屏=0，松手立刻「强制同步一帧」（最多等 8ms，只在松手瞬间）：
            // task-59：恢复时直接做**区域拷贝**（当前窗口位置 → capture，~1MB），不再用整屏 desktop。
            // 跨显示器时这里会 rebuild duplication + 同步首帧。
            self.sync_capture_monitor();
            let t_resume = qpc();
            let got = self.capture_acquire(
                self.win_w.max(1),
                self.win_h.max(1),
                K_DRAG_RESUME_WAIT_MS,
            );
            if got {
                // 区域拷贝已把 capture 填成当前位置内容 → Present 时位置=内容。
                self.win_at_fill = self.anchor;
            } else {
                // 拿不到新帧：用拖动快照按当前位置重填（WGC 后端无快照，保留上一帧=冻一帧）。
                self.capture_fill_now(self.width, self.height);
            }
            let snap = self.capture.snapshot_count;
            logline!(
                "drag end -> capture resume sync={} waited_us={:.0} snapshots={} desktop={}x{}",
                got as i32,
                qpc_us(qpc() - t_resume),
                snap,
                self.capture.desktop_size().0,
                self.capture.desktop_size().1
            );
            self.request_render();
            return;
        }
        // 细线点击 / 已被悬停拉出的 tuck 状态：平滑拉出（不瞬跳）并展开。
        if self.tucked {
            self.leave_tuck_smooth();
            if !self.expanded {
                self.toggle();
            } else {
                self.render();
            }
            logline!("tuck strip click -> pull out + expand");
            return;
        }
        // v0.4 卡片背景点击：不收起（但上面的拖拽路径仍然有效；按钮另有分支）。
        if card_bg {
            crate::logline!("media card background click: no collapse");
            self.render();
            return;
        }
        // v0.5.3 展开态点击口径（fly-island IslandHeader 的 island__collapse-target）：
        // 只有点在顶栏「collapse 区」（顶栏减去功能控件的剩余矩形）才收起；
        // 功能控件点击在上面 bar_pressed/list_pressed/card_pressed 分支已被消费（控件优先）。
        if self.expanded {
            let zone_hit = press_screen
                .map(|pt| self.screen_pt_in_collapse_zone(pt))
                .unwrap_or(false);
            if zone_hit {
                logline!(
                    "expand mode={} collapse-target hit -> collapse (pt={:?})",
                    self.settings.expand_mode.as_str(),
                    press_screen
                );
                self.toggle();
                return;
            }
            if self.settings.expand_mode == settings::ExpandMode::Click {
                // Click 模式：点卡片/歌词/进度/顶栏控件/其它空处都不收起（严格按用户要求）。
                logline!(
                    "expand mode=click click ignored (not collapse-target) pt={:?}",
                    press_screen
                );
                self.render();
                return;
            }
            crate::logline!("collapse triggered by panel click");
            self.toggle();
            return;
        }
        // 收起态点击 → 展开（两种模式都保留「点胶囊展开」，fly-island IslandCollapsedBar onClick）。
        logline!(
            "expand mode={} expand (collapsed click)",
            self.settings.expand_mode.as_str()
        );
        self.toggle();
    }

    /// 列表页松手动作：勾选 / 删除 / 添加待办 / 行本身（无操作）。
    ///
    /// 全部走「松手消费」模式：动作后只重绘列表，绝不触发面板拖拽/收起；日志带窗口位置前后对比。
    /// v0.26.0：点击插件页 / 剪贴板增强区的第 idx 个块（富组件 button/input/link/chart 或旧 command 行）。
    /// 与旧 Plugins 页逻辑相同；`slot` 为调用时克隆的 SlotView（避免持有 self 借用时又要 &mut self）。
    fn activate_slot_block(&mut self, slot: plugin::SlotView, idx: usize) {
        let pid = slot.id.clone();
        let nc = slot.components.len();
        let comp = if idx < nc { Some(slot.components[idx].clone()) } else { None };
        // 先克隆旧 rows 的 command（避免持有 slot 借用时又要 &mut self 弹 toast/输入窗）。
        let row_lookup: Option<Option<String>> = slot.rows.get(idx.saturating_sub(nc)).map(|r| r.command.clone());
        let rows_len = slot.rows.len();
        if let Some(comp) = comp {
            match comp {
                plugin::ViewComponent::Button { label, command, disabled, .. } => {
                    if disabled {
                        crate::logline!("plugin slot button disabled idx={} id={} label='{}'", idx, pid, truncate(&label, 24));
                        return;
                    }
                    let Some(cmd) = command else {
                        crate::logline!("plugin slot button read-only idx={} id={}", idx, pid);
                        return;
                    };
                    match crate::plugin::run_command(&pid, &cmd) {
                        Ok(()) => crate::logline!("plugin slot button click id={} cmd={} idx={} label='{}'", pid, cmd, idx, truncate(&label, 24)),
                        Err(e) => {
                            crate::logline!("plugin slot button failed id={} cmd={} idx={} err='{}'", pid, cmd, idx, truncate(&e, 80));
                            self.set_toast(crate::i18n::t(crate::i18n::K_TOAST_PLUGIN_CMD_FAILED), K_TOAST_MS);
                            self.dirty = true;
                            if !self.animating { self.render(); }
                        }
                    }
                    return;
                }
                plugin::ViewComponent::Input { id: field, label, value, .. } => {
                    let title = slot.title.clone();
                    crate::logline!("plugin input open id={} field={} title='{}' label='{}'", pid, field, truncate(&title, 40), truncate(&label, 30));
                    self.input_open = true;
                    let text = todo_input::open_prompt(self.hwnd, &title, &label, &value);
                    self.input_open = false;
                    match text {
                        Some(text) => match crate::plugin::set_input_value(&pid, &field, &text) {
                            Ok(cmd_opt) => {
                                crate::logline!("plugin input confirm id={} field={} len={}", pid, field, text.chars().count());
                                if let Some(cmd) = cmd_opt {
                                    match crate::plugin::run_command(&pid, &cmd) {
                                        Ok(()) => crate::logline!("plugin input submit id={} field={} cmd={}", pid, field, cmd),
                                        Err(e) => {
                                            crate::logline!("plugin input submit failed id={} field={} cmd={} err='{}'", pid, field, cmd, truncate(&e, 80));
                                            self.set_toast(crate::i18n::t(crate::i18n::K_TOAST_PLUGIN_CMD_FAILED), K_TOAST_MS);
                                        }
                                    }
                                }
                            }
                            Err(e) => crate::logline!("plugin input set failed id={} field={} err='{}'", pid, field, truncate(&e, 80)),
                        },
                        None => crate::logline!("plugin input cancel id={} field={}", pid, field),
                    }
                    self.dirty = true;
                    if !self.animating { self.render(); }
                    return;
                }
                plugin::ViewComponent::Link { url, label, .. } => {
                    match crate::plugin::open_url(&url) {
                        Ok(()) => crate::logline!("plugin link open id={} label='{}' url='{}'", pid, truncate(&label, 24), truncate(&url, 160)),
                        Err(e) => crate::logline!("plugin link open failed id={} url='{}' err='{}'", pid, truncate(&url, 160), truncate(&e, 80)),
                    }
                    return;
                }
                plugin::ViewComponent::Chart { id: cid, .. } => {
                    crate::logline!("plugin slot chart read-only idx={} id={} chart={}", idx, pid, cid);
                    return;
                }
            }
        }
        let Some(cmd_opt) = row_lookup else {
            crate::logline!("plugin slot row miss idx={} rows={} comps={}", idx, rows_len, nc);
            return;
        };
        let Some(cmd) = cmd_opt else {
            crate::logline!("plugin slot row read-only idx={} id={}", idx, pid);
            return;
        };
        match crate::plugin::run_command(&pid, &cmd) {
            Ok(()) => crate::logline!("plugin slot row click id={} cmd={} idx={}", pid, cmd, idx),
            Err(e) => {
                crate::logline!("plugin slot row click failed id={} cmd={} idx={} err='{}'", pid, cmd, idx, truncate(&e, 80));
                self.set_toast(crate::i18n::t(crate::i18n::K_TOAST_PLUGIN_CMD_FAILED), K_TOAST_MS);
                self.dirty = true;
                if !self.animating { self.render(); }
            }
        }
    }
    fn activate_list_hit(&mut self, hit: media_card::ListHit) {
        let mut wr_before = RECT::default();
        let _ = unsafe { GetWindowRect(self.hwnd, &mut wr_before) };
          let start = self.list_scroll;
          match hit {
              // v0.26.1：剪贴板标题行右上角扩展入口：打开/关闭扩展视图（不影响剪贴板历史）。
                media_card::ListHit::TitleAction => {
                    if self.active_tab == media_card::PanelTab::Clipboard {
                        self.set_clipboard_ext_open(!self.clipboard_ext_open);
                    }
                }
                // v0.26.4：插件页 2 列设备卡片 —— 按卡片自己的 command 触发（左右两列互不干扰）。
                media_card::ListHit::Tile(i, col) => {
                    let block = start + i;
                    if self.active_tab != media_card::PanelTab::Plugins {
                        return;
                    }
                    let Some(slot) = self.active_slot_view().cloned() else {
                        crate::logline!("plugin tile click ignored: no plugin mounted row={} col={}", i, col);
                        return;
                    };
                    let grid = slot.tile_row_count();
                    let ti = if block < grid { block * 2 + col as usize } else { usize::MAX };
                    let Some(tile) = slot.tiles.get(ti).cloned() else {
                        crate::logline!("plugin tile click miss idx={} grid_rows={} col={}", block, grid, col);
                        return;
                    };
                    let Some(cmd) = tile.command.clone() else {
                        crate::logline!("plugin tile read-only idx={} col={} id={}", block, col, slot.id);
                        return;
                    };
                    match crate::plugin::run_command(&slot.id, &cmd) {
                        Ok(()) => crate::logline!(
                            "plugin tile click id={} cmd={} row={} col={} tile={} title='{}'",
                            slot.id,
                            cmd,
                            i,
                            col,
                            ti,
                            truncate(&tile.title, 30)
                        ),
                        Err(e) => {
                            crate::logline!(
                                "plugin tile click failed id={} cmd={} tile={} err='{}'",
                                slot.id,
                                cmd,
                                ti,
                                truncate(&e, 80)
                            );
                            self.set_toast(crate::i18n::t(crate::i18n::K_TOAST_PLUGIN_CMD_FAILED), K_TOAST_MS);
                            self.dirty = true;
                            if !self.animating {
                                self.render();
                            }
                        }
                    }
                }
                media_card::ListHit::Row(i) => {
                  let idx = start + i;
                  // v0.21.0/v0.25.0/v0.26.0：插件原生页 / 剪贴板增强区 —— 富组件 + 旧 command 行。
                  if self.active_tab == media_card::PanelTab::Plugins {
                      let Some(slot) = self.active_slot_view().cloned() else {
                          crate::logline!("plugin slot row click ignored: no plugin mounted idx={}", idx);
                          return;
                      };
                        // v0.26.4：块下标含卡片行；卡片行由 ListHit::Tile 处理，这里换算回 legacy 块下标。
                        let grid = slot.tile_row_count();
                        if idx < grid {
                            crate::logline!("plugin tile row click via Row ignored idx={} grid_rows={}", idx, grid);
                            return;
                        }
                        self.activate_slot_block(slot, idx - grid);
                        return;
                    }
                  // v0.26.1：剪贴板页右上角入口打开扩展视图后，列表仅显示增强插件区（区段头 + 插件块）；
                  // 未打开时列表是剪贴板历史条目。
                  if self.active_tab == media_card::PanelTab::Clipboard {
                      if self.clipboard_ext_open && !self.clipboard_ext.is_empty() {
                          let ext = self.clip_ext_entries();
                          if idx < ext.len() {
                              match ext[idx] {
                                  (_, None) => crate::logline!("clipboard ext header click idx={}", idx),
                                  (vi, Some(b)) => {
                                      if let Some(slot) = self.clipboard_ext.get(vi).cloned() {
                                          crate::logline!("clipboard ext click id={} target=clipboard idx={}", slot.id, idx);
                                          self.activate_slot_block(slot, b);
                                      }
                                  }
                              }
                              return;
                          }
                      }
                      self.activate_clip_row(idx);
                      return;
                  }
                if self.active_tab == media_card::PanelTab::Messages {
                    // v0.6.9：点消息行 → 后台激活来源应用/对话；成功才收起岛（失败保持展开给用户看）。
                    if let Some(notice) = self.notices.get(idx).cloned() {
                        // v0.13.0：本地推送消息行——不跳应用；带 url 则用默认浏览器打开，否则仅收起（已读语义）；
                        // 无论哪种都收起岛（与系统通知/通道消息点击一致）。`--test-push-no-open` 只打日志不弹浏览器。
                        if crate::push::is_push_notice(&notice) {
                            let app = notice.app.clone();
                            let title = truncate(&notice.title, 40);
                            match notice.launch_url.clone() {
                                Some(url) if crate::push::allowed_url(&url) => {
                                    crate::logline!(
                                        "push notice click idx={} app='{}' title='{}' url='{}'",
                                        idx,
                                        app,
                                        title,
                                        truncate(&url, 120)
                                    );
                                    self.jump_collapse_pending = true;
                                    if self.test_push_no_open {
                                        crate::logline!(
                                            "test hook: push url open skipped (dry-run) url='{}'",
                                            truncate(&url, 120)
                                        );
                                    } else {
                                        std::thread::spawn(move || match crate::push::open_url(&url) {
                                            Ok(()) => crate::logline!(
                                                "push url open ok url='{}'",
                                                truncate(&url, 120)
                                            ),
                                            Err(e) => crate::logline!(
                                                "push url open failed err='{}' url='{}'",
                                                e,
                                                truncate(&url, 120)
                                            ),
                                        });
                                    }
                                }
                                _ => {
                                    crate::logline!(
                                        "push notice click idx={} app='{}' title='{}' (no url -> collapse)",
                                        idx,
                                        app,
                                        title
                                    );
                                    self.jump_collapse_pending = true;
                                }
                            }
                            return;
                        }
                        // v0.7.2/0.7.3：QQ/微信通知带 launch URL → 直接 ShellExecute 打开对应会话（失败回退 UIA）。
                        if let Some(url) = notice.launch_url.clone() {
                            if crate::qq_notify::scheme_allowed(&url) {
                                crate::logline!(
                                    "notice jump notify-channel launch_url=1 app='{}' title='{}'",
                                    notice.app,
                                    truncate(&notice.title, 40)
                                );
                                self.jump_collapse_pending = true;
                                let req = notify_activate::JumpRequest {
                                    aumid: notice.aumid.clone(),
                                    app: notice.app.clone(),
                                    title: notice.title.clone(),
                                    body: notice.body.clone(),
                                    notify_id: notice.notify_id,
                                };
                                let nid = notice.notify_id;
                                let app = if notice.app.contains("微信") {
                                    notifications::NotifyApp::WeChat
                                } else {
                                    notifications::NotifyApp::Qq
                                };
                                std::thread::spawn(move || {
                                    crate::qq_notify::jump_via_launch_or_uia(req, url, nid, app)
                                });
                                return;
                            }
                        }
                        // v0.7.1：通道通用降级消息（窗口不可读时）→ 只唤起应用窗口，不打开具体会话。
                        if notice
                            .channel_row_key
                            .as_deref()
                            .map(crate::channels::is_generic_row_key)
                            .unwrap_or(false)
                        {
                            let app = notice.app.clone();
                            crate::logline!("notice jump generic app='{}' (wake window)", app);
                            self.jump_collapse_pending = true;
                            std::thread::spawn(move || {
                                if app.contains("微信") {
                                    // v0.7.4（仿 fly-island）：托盘微信用 weixin:// 协议唤出（不 ShowWindow 强显），
                                    // 成功后再补读一次 UIA 会话列表。
                                    match crate::wechat_channel::restore_and_read_once() {
                                        Ok(rows) => crate::logline!(
                                            "channel generic click app='{}' restore=protocol rows={}",
                                            app,
                                            rows
                                        ),
                                        Err(e) => {
                                            crate::logline!(
                                                "channel generic click app='{}' restore=protocol failed reason='{}' -> fallback wake",
                                                app,
                                                e
                                            );
                                            match crate::notify_activate::wake_app_window(&app) {
                                                Ok(()) => crate::logline!(
                                                    "channel generic click app='{}' wake=ok (fallback)",
                                                    app
                                                ),
                                                Err(e) => crate::logline!(
                                                    "channel generic click app='{}' wake=failed reason='{}'",
                                                    app,
                                                    e
                                                ),
                                            }
                                        }
                                    }
                                } else {
                                    match crate::notify_activate::wake_app_window(&app) {
                                        Ok(()) => crate::logline!(
                                            "channel generic click app='{}' wake=ok",
                                            app
                                        ),
                                        Err(e) => crate::logline!(
                                            "channel generic click app='{}' wake=failed reason='{}'",
                                            app,
                                            e
                                        ),
                                    }
                                }
                            });
                            return;
                        }
                        // v0.6.13：微信独立通道消息 → 优先按 row_key 打开具体聊天（失败回退 window-foreground）。
                        let is_wechat_channel = notice.channel_row_key.is_some()
                            && (notice.app.contains("微信")
                                || notice.app.eq_ignore_ascii_case("wechat")
                                || notice.aumid.to_ascii_lowercase().contains("wechat"));
                        if is_wechat_channel {
                            let key = notice.channel_row_key.clone().unwrap_or_default();
                            crate::logline!(
                                "notice jump wechat-channel row_key='{}' (open_conversation)",
                                truncate(&key, 60)
                            );
                            self.jump_collapse_pending = true;
                            std::thread::spawn(move || {
                                match crate::wechat_channel::open_conversation(&key) {
                                    Ok(()) => crate::logline!(
                                        "wechat channel open ok row_key='{}'",
                                        truncate(&key, 60)
                                    ),
                                    Err(e) => crate::logline!(
                                        "wechat channel open failed row_key='{}' reason='{}'",
                                        truncate(&key, 60),
                                        e
                                    ),
                                }
                            });
                            return;
                        }
                        let req = notify_activate::JumpRequest {
                            aumid: notice.aumid.clone(),
                            app: notice.app.clone(),
                            title: notice.title.clone(),
                            body: notice.body.clone(),
                            notify_id: notice.notify_id,
                        };
                        crate::logline!(
                            "notice jump click idx={} app='{}' aumid='{}' title='{}'",
                            idx,
                            notice.app,
                            notice.aumid,
                            notice.title
                        );
                        // v0.6.12：点击即收起（不等跳转结果；失败只写日志，不自动重新展开）。
                        self.jump_collapse_pending = true;
                        if !self.jump_ctl.spawn(req) {
                            crate::logline!("notice jump busy (ignored duplicate click)");
                        }
                    } else {
                        crate::logline!("notice jump miss idx={} n={}", idx, self.notices.len());
                    }
                } else {
                    crate::logline!(
                        "list row click tab={} idx={} (no-op)",
                        self.active_tab.label(),
                        idx
                    );
                }
            }
            media_card::ListHit::Toggle(i) => {
                if let Some(item) = self.todo.items().get(start + i) {
                    let id = item.id;
                    let ok = self.todo.toggle(id);
                    self.todo.save();
                    let done = self.todo.items().iter().find(|it| it.id == id).map(|it| it.done);
                    crate::logline!(
                        "todo toggle id={} ok={} done={:?} idx={} scroll={} n={}",
                        id,
                        ok as i32,
                        done,
                        start + i,
                        self.list_scroll,
                        self.todo.items().len()
                    );
                    self.dirty = true;
                } else {
                    crate::logline!("todo toggle miss idx={} scroll={} n={}", start + i, start, self.todo.items().len());
                }
            }
              media_card::ListHit::Remove(i) => {
                  if self.active_tab == media_card::PanelTab::Clipboard {
                      self.remove_clip_row(start + i);
                } else if let Some(item) = self.todo.items().get(start + i) {
                    let id = item.id;
                    let text_len = item.text.len();
                    let ok = self.todo.remove(id);
                    self.todo.save();
                    crate::logline!(
                        "todo remove id={} ok={} text_len={} idx={} n={}",
                        id,
                        ok as i32,
                        text_len,
                        start + i,
                        self.todo.items().len()
                    );
                    self.clamp_list_scroll();
                    self.dirty = true;
                } else {
                    crate::logline!("todo remove miss idx={} scroll={} n={}", start + i, start, self.todo.items().len());
                }
            }
            media_card::ListHit::Add => {
                if self.active_tab == media_card::PanelTab::Clipboard {
                    let n = self.clipboard.clear();
                    self.clipboard.save();
                    self.rebuild_clip_view();
                    self.list_scroll = 0;
                    self.list_hover = media_card::ListHover::None;
                    self.set_toast(crate::i18n::t(crate::i18n::K_TOAST_CLIP_CLEARED), K_TOAST_MS);
                    crate::logline!(
                        "clipboard clear n={} entries={} (history only; system clipboard untouched)",
                        n,
                        self.clipboard.len()
                    );
                    self.after_clip_list_changed();
                } else if self.todo.items().len() >= todo::K_MAX_ITEMS {
                    crate::logline!("todo add rejected full n={} cap={}", self.todo.items().len(), todo::K_MAX_ITEMS);
        self.set_toast(crate::i18n::t(crate::i18n::K_TOAST_TODO_FULL), K_TOAST_MS);
                } else {
                    crate::logline!("todo input open (modal; island interaction suppressed)");
                    self.input_open = true;
                    let text = todo_input::open(self.hwnd);
                    self.input_open = false;
                    match text {
                        Some(text) => match self.todo.add(&text) {
                            Some(id) => {
                                self.todo.save();
                                self.list_scroll = 0;
                                crate::logline!(
                                    "todo add id={} text_len={} n={} (scroll reset 0)",
                                    id,
                                    text.len(),
                                    self.todo.items().len()
                                );
                                self.dirty = true;
                            }
                            None => crate::logline!("todo add rejected (empty/limit)"),
                        },
                        None => crate::logline!("todo add cancelled (empty input or Esc/取消)"),
                    }
                }
            }
        }
        let mut wr_after = RECT::default();
        let _ = unsafe { GetWindowRect(self.hwnd, &mut wr_after) };
        crate::logline!(
            "list hit action={} idx={:?} wr_before=({},{},{},{}) wr_after=({},{},{},{}) moved={}",
            hit.as_str(),
            hit.index(),
            wr_before.left,
            wr_before.top,
            wr_before.right - wr_before.left,
            wr_before.bottom - wr_before.top,
            wr_after.left,
            wr_after.top,
            wr_after.right - wr_after.left,
            wr_after.bottom - wr_after.top,
            ((wr_before.left != wr_after.left)
                || (wr_before.top != wr_after.top)
                || (wr_before.right != wr_after.right)
                || (wr_before.bottom != wr_after.bottom)) as i32
        );
        if !self.animating {
            self.render();
        }
    }

    // ---------------------------------------------------------- 进度条拖动（v0.4 seek）

    /// 按下进度条 → 进入拖动态。
    ///
    /// - 拖动态吞掉面板拖拽/收起：`self.drag` 保持 inactive，`card_bg_pressed=true`（松手不收起）；
    /// - `duration=0`（直播/无时间轴）不进入拖动态（没有可跳转的目标），按卡片背景处理；
    /// - `SetCapture` 保证移出窗口也能收到 mousemove/lbuttonup；
    /// - 预览值先按按下点算一次（进度条立刻跳到点击位置，符合主流播放器手感）。
    fn begin_progress_drag(&mut self, screen_pt: (i32, i32)) {
        let Some(layout) = self.card_layout_dip() else { return };
        let Some((x, y)) = self.screen_pt_to_panel_dip(screen_pt) else { return };
        let Some(state) = self.media_state.as_ref().filter(|s| s.available) else { return };
        let (pos, dur) = (state.position_ms, state.duration_ms);
        if dur == 0 {
            // 直播/无时间轴：不 seek、不收起（交给"点卡片背景"路径）。
            self.card_bg_pressed = true;
            crate::logline!(
                "media progress press ignored duration=0 (live/no timeline) x={:.1} y={:.1}",
                x,
                y
            );
            return;
        }
        let preview = media_card::position_from_x(layout.progress, x, dur);
        self.card_progress_drag = Some(ProgressDrag {
            preview_ms: preview,
            start_position_ms: pos,
            press_screen: screen_pt,
            moved: false,
            last_apply_qpc: 0,
        });
        self.card_pressed = None;
        // 吞掉这次按下：不进入窗口拖拽、点外不收起；松手走 seek 而不是"点卡片"/"展开收起"。
        self.card_bg_pressed = true;
        self.drag.active = false;
        // 用户又开始交互 → 旧提示立即让位（拖动中时间行要显示预览时间）。
        self.card_hint_start = None;
        self.card_hint_last_tick = 0;
        // 合成拖动的验收钩子不抢真实鼠标捕获（否则会劫持用户正在用的鼠标）。
        if self.test_progress_drag.is_none() {
            unsafe {
                SetCapture(self.hwnd);
            }
        }
        crate::logline!(
            "media progress drag start preview_ms={} pos_ms={} dur_ms={} x={:.1} y={:.1}",
            preview,
            pos,
            dur,
            x,
            y
        );
        self.dirty = true;
    }

    /// 拖动中：按 x 更新预览（clamp 到 0..duration），~30Hz 触发进度块局部重绘。
    fn update_progress_preview(&mut self, screen_pt: (i32, i32)) {
        let Some(layout) = self.card_layout_dip() else { return };
        let Some((x, _y)) = self.screen_pt_to_panel_dip(screen_pt) else { return };
        let dur = match self.media_state.as_ref().filter(|s| s.available) {
            Some(s) => s.duration_ms,
            None => return,
        };
        if dur == 0 {
            return;
        }
        let preview = media_card::position_from_x(layout.progress, x, dur);
        let Some(d) = self.card_progress_drag.as_mut() else { return };
        // 越过阈值才算「拖动」（日志区分单击/拖动；单击松手也是 seek 到点击位置）。
        if !d.moved {
            let dx = screen_pt.0 - d.press_screen.0;
            let dy = screen_pt.1 - d.press_screen.1;
            if ((dx * dx + dy * dy) as f32).sqrt() >= K_PROGRESS_DRAG_THRESHOLD_CSS * self.scale {
                d.moved = true;
                crate::logline!("media progress drag move preview_ms={} (threshold crossed)", preview);
            }
        }
        if d.preview_ms == preview {
            return;
        }
        d.preview_ms = preview;
        let now = qpc();
        // 预览重绘限速 ~30Hz：鼠标 125~1000Hz，但只重画进度块（cost ≈ 0.2–0.3ms）。
        let due =
            d.last_apply_qpc == 0 || qpc_us(now - d.last_apply_qpc) >= K_PROGRESS_PREVIEW_GAP_US;
        if due {
            d.last_apply_qpc = now;
            self.dirty = true;
        }
    }

    /// 松手：提交 seek；播放器不支持（`Ok(false)`/无会话/超时）→ 自动回弹 + 2s 提示。
    ///
    /// `commit=false` = 拖动被取消（鼠标捕获丢失，WM_CAPTURECHANGED）：不 seek、不回弹。
    fn finish_progress_drag(&mut self, commit: bool) {
        let Some(d) = self.card_progress_drag.take() else { return };
        // 消费按下时置的「吞掉点卡片」标记（不清会污染下一次点击）。
        self.card_bg_pressed = false;
        if self.test_progress_drag.is_none() {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        let dur = self.media_state.as_ref().map(|s| s.duration_ms).unwrap_or(0);
        if !commit {
            crate::logline!(
                "media progress drag canceled preview_ms={} pos_ms={} -> no seek",
                d.preview_ms,
                d.start_position_ms
            );
            self.dirty = true;
            if !self.animating {
                self.render();
            }
            return;
        }
        let target = d.preview_ms;
        if !d.moved && target == d.start_position_ms {
            // 单击原位：没有真正要跳转的目标 → 不调 SMTC（省一次最长 2s 的等待），也不提示。
            crate::logline!(
                "media progress click at current position -> no seek pos_ms={}",
                d.start_position_ms
            );
            self.dirty = true;
            if !self.animating {
                self.render();
            }
            return;
        }
        let ok = if self.test_seek_unsupported {
            crate::logline!(
                "test hook: --test-seek-unsupported -> seek() forced false (simulate unsupported player)"
            );
            false
        } else {
            self.media.seek(target)
        };
        // 立刻重拉一次媒体状态：seek 成功 → 尽快拿到新 position；不支持 → 拿到回弹基准。
        self.media_poll_tick = 0;
        if ok {
            // 乐观更新：暂停态 `poll()` 不报位置变化（`should_report` 只报播放中进度），
            // 先让卡片跟手，下一轮播放中轮询会带回真实值并核对。
            if let Some(st) = self.media_state.as_mut() {
                st.position_ms = target;
            }
            self.card_seek_check = Some(SeekCheck { target_ms: target, start_tick: tick64() });
            self.card_hint_start = None;
            self.card_hint_last_tick = 0;
            crate::logline!(
                "media seek ok target_ms={} pos_before_ms={} moved={} dur_ms={} (SMTC TryChangePlaybackPositionAsync)",
                target,
                d.start_position_ms,
                d.moved as i32,
                dur
            );
        } else {
            // **自动回弹**：`media_state` 未改（仍是 SMTC 的真实 position），本次 render 即回到原位；
            // 同时显示 2s 提示。下一轮轮询（media_poll_tick=0）再校准一次。
            self.card_seek_check = None;
            self.card_hint_start = Some(tick64());
            self.card_hint_last_tick = 0;
            crate::logline!(
                "media seek unsupported target_ms={} pos_before_ms={} dur_ms={} test_hook={} -> bounce to real position + hint {}ms",
                target,
                d.start_position_ms,
                dur,
                self.test_seek_unsupported as i32,
                K_SEEK_HINT_MS
            );
        }
        self.dirty = true;
        if !self.animating {
            self.render();
        }
    }

    // ---------------------------------------------------------- 应用音量（v0.5.1 卡片右侧音量条）

    /// 当前帧要画的音量组视图：`--test-volume-demo` 覆盖 > 拖动态（本地预览）> worker 缓存。
    ///
    /// `None`/`Some{available:false}` → 置灰（UI 不隐藏、不显示数值）；拖动中 `dragging=true`
    /// → text.rs 画加粗轨道 + 放大提亮的 knob。
    fn volume_view(&self) -> media_card::VolumeView {
        if let Some(demo) = self.volume_demo {
            return media_card::VolumeView {
                available: !demo.unavailable,
                volume: demo.pct as f32 / 100.0,
                muted: demo.muted,
                dragging: false,
            };
        }
        if let Some(d) = self.card_volume_drag {
            return media_card::VolumeView {
                // 只有真正能拖（按下时可用）才会进拖动态 → 这里恒 true。
                available: true,
                volume: d.preview,
                muted: self.volume_ctl.state().map_or(false, |s| s.muted),
                dragging: true,
            };
        }
        match self.volume_ctl.state() {
            Some(st) if st.available => media_card::VolumeView {
                available: true,
                volume: st.volume,
                muted: st.muted,
                dragging: false,
            },
            Some(_) | None => media_card::VolumeView::default(),
        }
    }

    /// 音量门控（每帧，纯 `Mutex` 读 + 幂等调用，不做 COM）：
    /// - `set_target`：当前播放器的 SMTC 标识（`media_state.app_id`，幂等；无媒体 → 清空）；
    /// - `set_foreground`：卡片可见才 8Hz 轮询，收起/动画/贴边 → worker 暂停（CPU≈0）；
    /// - 显示态变化（外部改音量 / worker 首帧就绪）→ `dirty` 重绘（局部键只擦音量组）。
    fn poll_volume(&mut self, _now: u64) {
        let target = self
            .media_state
            .as_ref()
            .filter(|s| s.available)
            .map(|s| s.app_id.clone())
            .unwrap_or_default();
        self.volume_ctl.set_target(&target);
        let want_front = self.card_active() && !self.test_volume_nofront;
        if want_front != self.volume_front {
            self.volume_front = want_front;
            self.volume_ctl.set_foreground(want_front);
            crate::logline!(
                "vol foreground={} (worker {})",
                want_front as i32,
                if want_front {
                    "polling 8Hz"
                } else {
                    "paused"
                }
            );
        }
        let view = self.volume_view();
        if view != self.volume_last_view {
            self.volume_last_view = view;
            self.dirty = true;
        }
    }

    /// 按下音量滑轨 → 进入拖动态（**吞掉面板拖拽/收起**，窗口不动）。
    ///
    /// - 不可用（无匹配音频会话 / demo=unavailable）：只吞掉这次点击 + 日志，**无任何副作用**；
    /// - 可用：按下点立刻映射为音量并提交（与系统音量合成器一致），之后移动 30ms 节流提交；
    /// - `SetCapture` 保证移出窗口也能收到 move/up（合成钩子不抢真实鼠标）。
    fn begin_volume_drag(&mut self, screen_pt: (i32, i32)) {
        let Some(layout) = self.card_layout_dip() else { return };
        let Some((x, y)) = self.screen_pt_to_panel_dip(screen_pt) else { return };
        let view = self.volume_view();
        let mut wr = RECT::default();
        let _ = unsafe { GetWindowRect(self.hwnd, &mut wr) };
        let window_before = (wr.left, wr.top, wr.right - wr.left, wr.bottom - wr.top);
        if !view.available {
            // 吞掉按下（不收起、不拖窗口），但没有任何写入。
            self.card_bg_pressed = true;
            self.drag.active = false;
            crate::logline!(
                "vol press ignored unavailable x={:.1} y={:.1} window=({}, {}, {}, {}) (card click consumed; no volume session)",
                x,
                y,
                window_before.0,
                window_before.1,
                window_before.2,
                window_before.3
            );
            return;
        }
        let preview = media_card::volume_from_x(layout.volume_track, x);
        let ok = self.volume_ctl.set_volume(preview);
        self.card_volume_drag = Some(VolumeDrag {
            preview,
            press_screen: screen_pt,
            moved: false,
            last_commit_tick: tick64(),
            last_sent: preview,
            last_paint_tick: tick64(),
            window_before,
        });
        self.card_pressed = None;
        self.card_bg_pressed = true;
        self.drag.active = false;
        self.card_hint_start = None;
        self.card_hint_last_tick = 0;
        if self.test_volume_drag.is_none() {
            unsafe {
                SetCapture(self.hwnd);
            }
        }
        self.dirty = true;
        let (match_method, match_sessions) = self.volume_ctl.match_info();
        crate::logline!(
            "vol drag start v={:.2} pressed=({},{}) window=({}, {}, {}, {}) set_ok={} match_method={} match_sessions={}",
            preview,
            screen_pt.0,
            screen_pt.1,
            window_before.0,
            window_before.1,
            window_before.2,
            window_before.3,
            ok as i32,
            match_method.as_str(),
            match_sessions
        );
    }

    /// 拖动中：按 x 更新本地预览；30ms 节流**提交给 worker**（拖动即提交）。
    fn update_volume_preview(&mut self, screen_pt: (i32, i32)) {
        let Some(layout) = self.card_layout_dip() else { return };
        let Some((x, _y)) = self.screen_pt_to_panel_dip(screen_pt) else { return };
        let preview = media_card::volume_from_x(layout.volume_track, x);
        let now = tick64();
        let mut commit = false;
        let mut crossed = false;
        {
            let Some(d) = self.card_volume_drag.as_mut() else { return };
            if !d.moved {
                let dx = screen_pt.0 - d.press_screen.0;
                let dy = screen_pt.1 - d.press_screen.1;
                if ((dx * dx + dy * dy) as f32).sqrt() >= K_VOLUME_DRAG_THRESHOLD_CSS * self.scale
                {
                    d.moved = true;
                    crossed = true;
                }
            }
            d.preview = preview;
            if now.saturating_sub(d.last_commit_tick) >= K_VOLUME_DRAG_COMMIT_MS
                && (d.last_sent - preview).abs() >= K_VOLUME_DRAG_EPS
            {
                d.last_commit_tick = now;
                d.last_sent = preview;
                commit = true;
            }
        }
        if crossed {
            crate::logline!("vol drag move v={:.2} (threshold crossed)", preview);
        }
        if commit {
            let ok = self.volume_ctl.set_volume(preview);
            crate::logline!("vol drag set v={:.2} ok={}", preview, ok as i32);
        }
        // 重绘也按 30ms 节流（鼠标事件 60~1000Hz；只擦音量窄区域，约 0.4ms/次 → 拖动期 ≤1.3% 单核、瞬时）。
        let repaint_due = {
            let Some(d) = self.card_volume_drag.as_mut() else { return };
            if now.saturating_sub(d.last_paint_tick) >= K_VOLUME_DRAG_COMMIT_MS {
                d.last_paint_tick = now;
                true
            } else {
                false
            }
        };
        if repaint_due {
            self.dirty = true;
        }
    }

    /// 松手：做最后一次**强制提交**并记录窗口位置不变（验收证据）。
    ///
    /// `commit=false` = 捕获丢失（Alt-Tab / 安全桌面 / UAC）→ 停止拖动，不做最终提交
    /// （已提交的中间值保留；不回跳，符合系统音量合成器行为）。
    fn finish_volume_drag(&mut self, commit: bool) {
        let Some(d) = self.card_volume_drag.take() else { return };
        self.card_bg_pressed = false;
        if self.test_volume_drag.is_none() {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        if commit {
            let ok = self.volume_ctl.set_volume(d.preview);
            crate::logline!(
                "vol drag end v={:.2} ok={} moved={}",
                d.preview,
                ok as i32,
                d.moved as i32
            );
            // 验收证据：拖动音量期间窗口位置必须完全不变（面板拖拽已被吞掉）。
            let mut wr = RECT::default();
            let _ = unsafe { GetWindowRect(self.hwnd, &mut wr) };
            let after = (wr.left, wr.top, wr.right - wr.left, wr.bottom - wr.top);
            let unchanged = after == d.window_before;
            crate::logline!(
                "vol drag window before=({}, {}, {}, {}) after=({}, {}, {}, {}) unchanged={}",
                d.window_before.0,
                d.window_before.1,
                d.window_before.2,
                d.window_before.3,
                after.0,
                after.1,
                after.2,
                after.3,
                unchanged as i32
            );
        } else {
            crate::logline!(
                "vol drag canceled v={:.2} moved={} (no final commit)",
                d.preview,
                d.moved as i32
            );
        }
        self.dirty = true;
        if !self.animating {
            self.render();
        }
    }

    /// 单击喇叭图标：toggle 静音（与音量独立）。
    fn on_volume_mute_click(&mut self) {
        let view = self.volume_view();
        if !view.available {
            self.dirty = true;
            crate::logline!("vol mute click ignored unavailable (no volume session)");
            return;
        }
        let want = !view.muted;
        let ok = self.volume_ctl.set_muted(want);
        self.dirty = true;
        crate::logline!("vol mute toggle -> muted={} ok={}", want as i32, ok as i32);
        if !self.animating {
            self.render();
        }
    }

    /// `--test-volume-drag`：用合成 lParam 走真实鼠标路径（按下 → 中段 → 末段 → 松手）。
    ///
    /// 不碰真实鼠标：`begin_volume_drag` 在合成钩子下不 `SetCapture`，只调用消息处理函数本身。
    fn poll_test_volume_drag(&mut self, now: u64) {
        let Some(mut td) = self.test_volume_drag else { return };
        if now < td.next_tick {
            return;
        }
        // 等第一张卡片画出来（命中测试/布局都已是真实终态）。
        if !self.card_active() || self.last_render_qpc == 0 {
            return;
        }
        let Some(layout) = self.card_layout_dip() else { return };
        let sc = self.scale.max(0.01);
        let y_dip = layout.volume_track.center_y();
        let (panel_x, panel_y) = (self.panel_x, self.panel_y);
        let lparam_at = move |x_dip: f32| -> LPARAM {
            let cx = panel_x + (x_dip * sc).round() as i32;
            let cy = panel_y + (y_dip * sc).round() as i32;
            LPARAM((((cx as u32) & 0xFFFF) | (((cy as u32) & 0xFFFF) << 16)) as isize)
        };
        let x_at = |pct: f32| {
            layout.volume_track.left + layout.volume_track.width() * (pct / 100.0)
        };
        let (lp_start, lp_end) = (
            lparam_at(x_at(td.start_pct)),
            lparam_at(x_at(td.end_pct)),
        );
        // 8 步斜坡：从 start 走到 end（用来验证 30ms 节流确实多次提交、且值单调不回跳）。
        let step_pct = |td: &TestVolumeDrag, i: u8| -> f32 {
            td.start_pct + (td.end_pct - td.start_pct) * (i as f32 / 8.0)
        };
        match td.stage {
            0 => {
                td.stage = 1;
                td.next_tick = now + 180;
                self.test_volume_drag = Some(td);
                crate::logline!(
                    "test hook: volume drag press pct={:.1} (synthetic lParam, no real mouse)",
                    td.start_pct
                );
                self.on_lbutton_down(lp_start);
            }
            1 => {
                td.stage = 2;
                td.ramp_i = 1;
                td.next_tick = now + 60;
                self.test_volume_drag = Some(td);
                crate::logline!("test hook: volume drag move -> step 1/8 (threshold crossed)");
                self.on_mouse_move(lparam_at(x_at(step_pct(&td, 1))));
            }
            2 => {
                if td.ramp_i < 8 {
                    td.ramp_i += 1;
                    td.next_tick = now + 60;
                    let pct = step_pct(&td, td.ramp_i);
                    self.test_volume_drag = Some(td);
                    self.on_mouse_move(lparam_at(x_at(pct)));
                } else if td.hold_ms > 0 {
                    td.stage = 5;
                    td.hold_until = now + td.hold_ms;
                    td.next_tick = now + 40;
                    td.flip = true;
                    self.test_volume_drag = Some(td);
                    crate::logline!(
                        "test hook: volume drag hold {}ms (continuous commit, CPU sample window)",
                        td.hold_ms
                    );
                    self.on_mouse_move(lp_end);
                } else {
                    td.stage = 3;
                    td.next_tick = now + 220;
                    self.test_volume_drag = Some(td);
                    crate::logline!("test hook: volume drag move -> end pct={:.1}", td.end_pct);
                    self.on_mouse_move(lp_end);
                    if self.dump_volume_drag && self.dump_path.is_some() {
                        if !self.animating {
                            self.render();
                        }
                        crate::logline!("test hook: dump mid-drag (volume knob highlight)");
                        self.dump_now();
                        return;
                    }
                }
            }
            5 => {
                if now >= td.hold_until {
                    td.stage = 3;
                    td.next_tick = now + 120;
                    self.test_volume_drag = Some(td);
                    crate::logline!("test hook: volume drag hold done at end pct={:.1}", td.end_pct);
                } else {
                    td.flip = !td.flip;
                    td.next_tick = now + 40;
                    let lo = td.start_pct.min(td.end_pct);
                    let hi = td.start_pct.max(td.end_pct);
                    let pct = if td.flip { hi } else { lo };
                    self.test_volume_drag = Some(td);
                    self.on_mouse_move(lparam_at(x_at(pct)));
                }
            }
            3 => {
                td.stage = 4;
                td.next_tick = now + 320;
                self.test_volume_drag = Some(td);
                crate::logline!("test hook: volume drag release");
                self.on_lbutton_up();
            }
            _ => {
                self.test_volume_drag = None;
            }
        }
    }

    /// `--test-volume-toggle-mute`：等卡片画出后合成一次喇叭点击（down + up 走真实 hit 路径）。
    fn poll_test_volume_toggle_mute(&mut self) {
        if !self.test_volume_toggle_mute {
            return;
        }
        if !self.card_active() || self.last_render_qpc == 0 {
            return;
        }
        let Some(layout) = self.card_layout_dip() else { return };
        self.test_volume_toggle_mute = false;
        let sc = self.scale.max(0.01);
        let cx = self.panel_x + (layout.btn_mute.center_x() * sc).round() as i32;
        let cy = self.panel_y + (layout.btn_mute.center_y() * sc).round() as i32;
        let lp = LPARAM((((cx as u32) & 0xFFFF) | (((cy as u32) & 0xFFFF) << 16)) as isize);
        crate::logline!("test hook: volume toggle-mute click (synthetic lParam)");
        self.on_lbutton_down(lp);
        self.on_lbutton_up();
    }

    /// 提示当前透明度（0..1）；None = 没提示/已结束。
    ///
    /// 150ms 淡入 → 1500ms 全亮 → 350ms 淡出（共 2s）。
    fn card_hint_alpha(&self) -> Option<f32> {
        let start = self.card_hint_start?;
        let age = tick64().saturating_sub(start);
        if age >= K_SEEK_HINT_MS {
            return None;
        }
        if age < K_SEEK_HINT_FADE_IN_MS {
            Some(age as f32 / K_SEEK_HINT_FADE_IN_MS as f32)
        } else if age + K_SEEK_HINT_FADE_OUT_MS < K_SEEK_HINT_MS {
            Some(1.0)
        } else {
            let left = K_SEEK_HINT_MS - age;
            Some((left as f32 / K_SEEK_HINT_FADE_OUT_MS as f32).clamp(0.0, 1.0))
        }
    }

    /// 每帧：推进提示淡入淡出（α 变化进 `CardPartialKey` → 只重画进度块），到期清除。
    fn poll_seek_hint(&mut self, now: u64) {
        let Some(start) = self.card_hint_start else {
            self.card_hint_last_tick = 0;
            return;
        };
        let age = now.saturating_sub(start);
        if age >= K_SEEK_HINT_MS || !self.card_active() {
            self.card_hint_start = None;
            self.card_hint_last_tick = 0;
            self.dirty = true;
            crate::logline!(
                "media seek hint end after_ms={} card_active={}",
                age,
                self.card_active() as i32
            );
            return;
        }
        // ~30Hz 上限：提示淡入淡出只需要 30fps 的观感，不必每帧重画进度块。
        if self.card_hint_last_tick == 0 || now.saturating_sub(self.card_hint_last_tick) >= K_SEEK_HINT_GAP_MS
        {
            self.card_hint_last_tick = now;
            self.dirty = true;
        }
    }

    /// seek 之后核对播放器报回的 position（最多等 `K_SEEK_VERIFY_MS`；验收证据）。
    fn verify_seek(&mut self) {
        let Some(chk) = self.card_seek_check else { return };
        let Some(state) = self.media_state.as_ref() else { return };
        let age = tick64().saturating_sub(chk.start_tick);
        let delta = state.position_ms as i64 - chk.target_ms as i64;
        if delta.abs() <= K_SEEK_VERIFY_TOLERANCE_MS || age >= K_SEEK_VERIFY_MS {
            self.card_seek_check = None;
            crate::logline!(
                "media seek verify target_ms={} position_ms={} delta_ms={} after_ms={} (SMTC position after seek)",
                chk.target_ms,
                state.position_ms,
                delta,
                age
            );
        }
    }

    /// seek 核对超时兜底：暂停态播放器不会因「位置变化」触发 `poll()` 上报，
    /// 这里到点清掉等待并明确记一条（避免等待状态永久挂着、日志看起来像没验证）。
    fn poll_seek_check(&mut self, now: u64) {
        let Some(chk) = self.card_seek_check else { return };
        let age = now.saturating_sub(chk.start_tick);
        if age >= K_SEEK_VERIFY_MS {
            self.card_seek_check = None;
            crate::logline!(
                "media seek verify timeout target_ms={} after_ms={} (no new SMTC poll: paused player does not report position changes)",
                chk.target_ms,
                age
            );
        }
    }

    /// `--test-progress-drag`：用合成 lParam 走真实鼠标路径（按下 → 中段 → 末段 → 松手）。
    ///
    /// 不碰真实鼠标：不 `SetCapture`（见 `begin_progress_drag`），只调用消息处理函数本身。
    fn poll_test_progress_drag(&mut self, now: u64) {
        let Some(mut td) = self.test_progress_drag else { return };
        if now < td.next_tick {
            return;
        }
        // 等第一张卡片画出来（保证命中测试/布局都已经是真实终态）。
        if !self.card_active() || self.last_render_qpc == 0 {
            return;
        }
        let Some(layout) = self.card_layout_dip() else { return };
        let sc = self.scale.max(0.01);
        let y_dip = layout.progress.center_y();
        // 面板 DIP → 窗口客户区 device px（`lparam_screen` 会再加窗口左上角，换算回屏幕坐标）。
        // 只捕获拷贝（不借 self）：后面要改 `self.test_progress_drag` / 调 `&mut self` 方法。
        let (panel_x, panel_y) = (self.panel_x, self.panel_y);
        let lparam_at = move |x_dip: f32| -> LPARAM {
            let cx = panel_x + (x_dip * sc).round() as i32;
            let cy = panel_y + (y_dip * sc).round() as i32;
            LPARAM((((cx as u32) & 0xFFFF) | (((cy as u32) & 0xFFFF) << 16)) as isize)
        };
        let x_at = |pct: f32| layout.progress.left + layout.progress.width() * (pct / 100.0);
        let (lp_start, lp_mid, lp_end) = (
            lparam_at(x_at(td.start_pct)),
            lparam_at(x_at((td.start_pct + td.end_pct) * 0.5)),
            lparam_at(x_at(td.end_pct)),
        );
        match td.stage {
            0 => {
                td.stage = 1;
                td.next_tick = now + 180;
                self.test_progress_drag = Some(td);
                crate::logline!(
                    "test hook: progress drag press pct={:.1} (synthetic lParam, no real mouse)",
                    td.start_pct
                );
                self.on_lbutton_down(lp_start);
            }
            1 => {
                td.stage = 2;
                td.next_tick = now + 180;
                self.test_progress_drag = Some(td);
                crate::logline!("test hook: progress drag move -> mid (threshold crossed)");
                self.on_mouse_move(lp_mid);
            }
            2 => {
                if td.hold_ms > 0 {
                    // 到位后进入「持续拖动」窗口（CPU 采样用）：每 40ms 在 start/end 之间来回。
                    td.stage = 5;
                    td.hold_until = now + td.hold_ms;
                    td.next_tick = now + 40;
                    td.flip = true;
                    self.test_progress_drag = Some(td);
                    crate::logline!(
                        "test hook: progress drag hold {}ms (continuous preview redraw, CPU sample window)",
                        td.hold_ms
                    );
                    self.on_mouse_move(lp_end);
                } else {
                    td.stage = 3;
                    td.next_tick = now + 220;
                    self.test_progress_drag = Some(td);
                    crate::logline!("test hook: progress drag move -> end pct={:.1}", td.end_pct);
                    self.on_mouse_move(lp_end);
                    if self.dump_progress_drag == Some(0) && self.dump_path.is_some() {
                        if !self.animating {
                            self.render();
                        }
                        crate::logline!("test hook: dump mid-drag (highlight + preview time)");
                        self.dump_now();
                        return;
                    }
                }
            }
            5 => {
                if now >= td.hold_until {
                    td.stage = 3;
                    td.next_tick = now + 120;
                    self.test_progress_drag = Some(td);
                    crate::logline!("test hook: progress drag hold done at end pct={:.1}", td.end_pct);
                } else {
                    // 来回拖动：每个 tick 换一次端点（~25 次预览更新/s → 压测局部重绘路径）。
                    td.flip = !td.flip;
                    td.next_tick = now + 40;
                    let lo = td.start_pct.min(td.end_pct);
                    let hi = td.start_pct.max(td.end_pct);
                    let pct = if td.flip { hi } else { lo };
                    self.test_progress_drag = Some(td);
                    self.on_mouse_move(lparam_at(x_at(pct)));
                }
            }
            3 => {
                td.stage = 4;
                td.next_tick = now + 320;
                self.test_progress_drag = Some(td);
                crate::logline!("test hook: progress drag release");
                self.on_lbutton_up();
            }
            _ => {
                self.test_progress_drag = None;
                if self.dump_progress_drag == Some(1) && self.dump_path.is_some() {
                    if !self.animating {
                        self.render();
                    }
                    crate::logline!("test hook: dump seek hint (bounce + 2s toast)");
                    self.dump_now();
                }
            }
        }
    }


    /// v0.7.0：保存**当前显示器**的位置（每屏一条），并同步 legacy 顶层字段（旧版本可读）。
    ///
    /// - x = 收起态窗口左边缘（不是内部锚点中心；格式向后兼容）；
    /// - 保存的永远是 `anchor`（用户拖到/恢复到的**完整态**位置）；tuck 只改窗口目标位置不改 anchor；
    /// - 条目 key = 当前屏 `\\.\DISPLAYn`（或几何 key），同时存 work/rect 供 DPI/设备名变化时换算。
    fn save_position(&mut self) {
        let mon = self.logical_monitor();
        let key = mon
            .as_ref()
            .map(|m| m.key())
            .unwrap_or_else(|| self.monitor_name.clone());
        self.monitor_name = key.clone();
        let entry = config::SavedMonitorPos {
            monitor: key.clone(),
            x: self.anchor.0 - self.collapsed_px_w() / 2,
            y: self.anchor.1,
            dpi: self.scale,
            work: mon
                .as_ref()
                .map(|m| [m.work.x, m.work.y, m.work.w, m.work.h])
                .unwrap_or([0, 0, 0, 0]),
            rect: mon
                .as_ref()
                .map(|m| [m.rect.x, m.rect.y, m.rect.w, m.rect.h])
                .unwrap_or([0, 0, 0, 0]),
        };
        if let Some(slot) = self.positions.iter_mut().find(|p| p.monitor == entry.monitor) {
            *slot = entry.clone();
        } else {
            self.positions.push(entry.clone());
        }
        match config::save_positions(&self.positions, &entry) {
            Ok(path) => logline!(
                "position saved x={} y={} dpi={:.2} monitor={} entries={} anchor_center=({},{}) tucked={} tuck_t={:.2} path={}",
                entry.x,
                entry.y,
                entry.dpi,
                entry.monitor,
                self.positions.len(),
                self.anchor.0,
                self.anchor.1,
                self.tucked,
                self.tuck_t,
                path.display()
            ),
            Err(e) => logline!("position save failed: {e}"),
        }
    }

    /// v0.4.0「恢复默认位置」（设置面板动作行）：把岛移到**当前显示器**（anchor 所在屏）工作区顶部正中，
    /// 立即重排 + 写盘（position.json 格式不变：x = 收起态左边缘），并打前后位置日志。
    ///
    /// 与拖动结束路径的区别：这里直接以「工作区顶部」为目标；若岛当前处于 tuck 细线态，
    /// `apply_layout` 会按 tuck_t 把它摆回贴顶细线（anchor 仍是顶部正中，后续拉出/重开都在正确位置）。
    fn reset_position_to_default(&mut self) {
        let old = self.anchor;
        // 「当前显示器」= 岛当前 anchor 所在的屏（多显示器时回到用户正在用的那块屏，而不是主屏）。
        let work = self.work_area_at(old);
        let target = (work.left + (work.right - work.left) / 2, work.top);
        // 夹取：岛比工作区还宽时中心允许偏移（和拖动的边界规则一致）。
        let (cx, top) = self.clamp_anchor_value(target);
        self.anchor = (cx, top);
        // 立刻生效：按当前展开/收起/tuck 进度重新摆窗口（apply_layout 内部处理 stage/tuck 插值）。
        self.apply_layout(self.progress.value);
        self.save_position();
        logline!(
            "settings reset-pos applied old_center={} old_y={} new_center={} new_y={} work={}..{} monitor={} changed={}",
            old.0,
            old.1,
            self.anchor.0,
            self.anchor.1,
            work.left,
            work.right,
            self.monitor_name,
            (old != self.anchor) as i32
        );
        if !self.animating {
            self.render();
        }
    }

    /// 全局键鼠轮询：ESC 收起 / 点击岛外收起（WS_EX_NOACTIVATE 窗口没有键盘焦点，只能轮询）。
    fn poll_global_input(&mut self, inside: bool) {
        // 设置窗预览期间不因 ESC / 点击岛外收起（用户正在调参数）。
        // 输入窗模态期间同理：ESC / 点外都交给输入窗，岛不收起（否则输入时岛缩回去）。
        let preview = self.preview.is_some();
        let esc = unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) } as u16 & 0x8000 != 0;
        if esc && !self.prev_escape && self.expanded && !self.animating && !preview && !self.input_open {
            logline!("esc collapse");
            self.toggle();
        }
        self.prev_escape = esc;

        // v0.5.3 点击岛外收起：仅 Hover 模式（保持旧手感）；Click 模式明确「点岛外不收起」，
        // 交给顶栏 collapse 区 / ESC / 托盘（用户要求 + fly-island 语义）。
        if self.settings.expand_mode != settings::ExpandMode::Hover {
            self.prev_lbutton = unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } as u16 & 0x8000 != 0;
            return;
        }
        let lb = unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } as u16 & 0x8000 != 0;
        if lb
            && !self.prev_lbutton
            && self.expanded
            && !inside
            && !self.drag.active
            && self.card_progress_drag.is_none()
            && self.card_volume_drag.is_none()
            && !self.menu_open
            && !preview
            && !self.input_open
        {
            logline!("click outside collapse");
            self.toggle();
        }
        self.prev_lbutton = lb;
    }

    /// 把岛切换到指定展开/收起状态（不翻转；预览恢复也用它）。
    fn set_expanded_state(&mut self, want_expanded: bool) {
        // v0.15.0：切 tab 高度过渡（resize_anim）期间 expanded 未变 → 重复的「保持展开」调用不得重启动画。
        if self.expanded == want_expanded && (!self.animating || self.resize_anim.is_some()) {
            return;
        }
        // 普通展开/收起接管：取消切 tab 高度过渡。
        self.resize_anim = None;
        // v0.5.9 自适应界面：展开动画的目标尺寸来自自适应高度 → 开始前确保它是最新的
        // （内容可能在上一帧刚变化；动画期间目标冻结，不再从数据中途改）。
        if want_expanded {
            self.refresh_adaptive_height();
        }
        let was_expanded = self.expanded;
        // v0.26.16：普通展开→自动/手动收起到顶部胶囊也要武装自动贴边。
        // 旧逻辑只有「从 tuck 拉出/展开」才置 tuck_sticky；从未 tuck 的普通胶囊收起后永远是 false，
        // 于是 should_sticky_tuck 永不触发，缩成胶囊后再也不会收上去缩边。
        // 只在「顶部带内 + 普通收起（非 enter_tuck/preview 的胶囊）」武装；拖离顶部由 leave_tuck 清零。
        if was_expanded
            && !want_expanded
            && !self.tucked
            && !self.tuck_sticky
        {
            let work = self.work_area_at(self.anchor);
            if tuck_arm_at_top(self.anchor.1, work.top, self.scale) {
                self.tuck_sticky = true;
                crate::logline!(
                    "tuck armed (normal collapse to top capsule; anchor_y={} work_top={} delay={}ms)",
                    self.anchor.1,
                    work.top,
                    self.settings.tuck_delay_ms()
                );
            }
        }
          self.expanded = want_expanded;
          // v0.26.5（待发布）：点开灵动岛且当前停在插件面板（如「外设电量」）→ 立即通知该插件刷新；
          // 与点击/切换插件 tab 的 activate 同一条路（插件据此重新扫描）。设置预览展开不算用户打开面板。
          if want_expanded
              && !was_expanded
              && self.preview.is_none()
              && self.active_tab == media_card::PanelTab::Plugins
          {
              if let Some(id) = self.active_plugin_id.clone() {
                  match crate::plugin::activate_slot(&id) {
                      Ok(()) => crate::logline!("plugin slot opened by expand id={}", id),
                      Err(e) => crate::logline!(
                          "plugin activate failed id={} err='{}'",
                          id,
                          truncate(&e, 80)
                      ),
                  }
              }
          }
          // v0.20.3：从收起空闲态开始展开 → 窗口将从 392×53@anchor−196 跳到 stage 941×412@anchor−470（x 左移 274）。
        // DWM 在 SetWindowPos 后、首帧 Present 前可能仍显示上一帧收起表面（被拉伸到新窗口 → 看起来像一整块
        // 已展开面板；或放在新原点 → 胶囊闪到左边）一帧。先 SW_HIDE，等 stage 首帧 render/Present 后再显示。
        if want_expanded
            && !was_expanded
            && !self.stage_mode
            && self.tuck_anim.is_none()
            && unsafe { IsWindowVisible(self.hwnd) }.as_bool()
        {
            self.hide_until_stage_ready = true;
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            logline!("stage enter hide (expand from collapsed): hidden until first animation frame presented");
        }
        let (tuning, target_ms) = if want_expanded {
            (OPEN_TUNING, K_ANIM_TARGET_OPEN_MS)
        } else {
            (CLOSE_TUNING, K_ANIM_TARGET_CLOSE_MS)
        };
        // task-50b：以目标 wall 时长反推时间缩放 k（保持原观感速度，但帧率仍是 60fps）。
        let (from, to) = if want_expanded { (0.0, 1.0) } else { (1.0, 0.0) };
        let sim_settle_ms = spring_settle_ms(tuning, from, to);
        self.anim_time_scale = (sim_settle_ms / target_ms).clamp(0.1, 1.0);
        logline!(
            "anim time scale k={:.4} sim_settle_ms={:.1} target_ms={:.0} (task-50b, 时间均匀放慢/缓动不变)",
            self.anim_time_scale,
            sim_settle_ms,
            target_ms
        );
        self.progress.retune(tuning);
        self.progress.restart(if want_expanded { 1.0 } else { 0.0 });
        self.animating = true;
        // task-50：记录一次动画的逐帧样本（展开 b'X' / 收起 b'C'）
        self.perf
            .begin_anim(
                if want_expanded { b'X' } else { b'C' },
                target_ms,
                self.display_refresh_hz,
                self.anim_fps,
            );
        self.anim_last_tick_qpc = 0;
        self.anim_start_qpc = qpc();
        // v0.5.6：动画第一帧必须**立刻**来——空闲时帧定时器在 200ms 慢档网格上，
        // 用 ensure_frame_timer() 只会「已在跑就返回」，第一帧最多迟到 ~200ms，
        // 表现为悬停触碰后动画明显卡一下。request_frame_soon() 把当前定时器重排到 1ms 后。
        self.request_frame_soon();
        // v0.5.3 悬停状态机（fly-island useHoverExpand）：展开/收起状态变化时维护 armed/entered。
        // - 打开/关闭发生在光标下 → armed=false（光标必须移出再移入才能再次悬停展开）；
        // - 展开 → entered = 光标是否已在面板上；收起 → entered=false；
        // - 停留计时从状态切换点重新累计，避免旧的停留时长立刻触发下一次展开/收起。
        let inside = self.cursor_on_island();
        self.inside_ms = 0;
        self.hover_entered = want_expanded && inside;
        if inside {
            if self.hover_armed {
                logline!("expand armed=false (leave+return to re-arm)");
            }
            self.hover_armed = false;
        }
        self.tucked_hover_since = 0;
    }

    fn toggle(&mut self) {
        // 设置预览期间岛保持展开：用户点击/托盘/ESC 触发的收起一律忽略（预览结束由
        // poll_settings_preview_expiry 恢复状态，不走这里）。
        if self.preview.is_some() {
            logline!("preview active: toggle ignored");
            return;
        }
        self.set_expanded_state(!self.expanded);
    }

    /// 命中「展开外观」参数变更时进入/刷新设置预览：岛展开，1.5s 后恢复原状态。
    fn begin_or_extend_settings_preview(&mut self, reason: &'static str) {
        let now = tick64();
        match self.preview {
            Some(mut p) => {
                p.until_tick = now + K_PREVIEW_HOLD_MS;
                self.preview = Some(p);
                logline!("preview extend reason={}", reason);
            }
            None => {
                let prev_expanded = self.expanded;
                let prev_tucked_line = self.tucked && !self.tuck_out;
                self.preview = Some(SettingsPreview {
                    until_tick: now + K_PREVIEW_HOLD_MS,
                    prev_expanded,
                    prev_tucked_line,
                });
                logline!("preview expand reason={}", reason);
                // tuck 细线先平滑拉出，再展开（不要把 130×6 瞬跳到胶囊）。
                if prev_tucked_line {
                    self.tucked = false;
                    self.tuck_out = true;
                    self.start_tuck_anim(1.0);
                }
                if !prev_expanded {
                    self.set_expanded_state(true);
                }
            }
        }
    }

    /// 预览到期：恢复到进入预览前的状态（原本收起→收起；原本 tuck 细线→回细线）。
    fn end_settings_preview(&mut self) {
        let Some(p) = self.preview.take() else { return };
        if p.prev_tucked_line {
            // 原本是 tuck 细线：先落回收起尺寸（progress=0），再走 tuck 收缩动画回 130×6。
            logline!("preview end -> tuck line (restore)");
            self.expanded = false;
            self.animating = false;
            self.resize_anim = None;
            self.progress.value = 0.0;
            self.progress.target = 0.0;
            self.progress.velocity = 0.0;
            self.tucked = true;
            self.tuck_out = false;
            self.start_tuck_anim(0.0);
        } else if p.prev_expanded {
            logline!("preview end -> expanded (was expanded before preview)");
        } else {
            logline!("preview end -> collapse");
            self.set_expanded_state(false);
        }
    }

    /// 每 tick 检查预览是否到期（1.5s 无新变更 → 收回）。
    fn poll_settings_preview_expiry(&mut self) {
        if let Some(p) = self.preview {
            if tick64() >= p.until_tick {
                self.end_settings_preview();
            }
        }
    }

    /// 当前色调对应的 uTint / uLight（定稿：dark → 1.05/0，clear → 0/1）。
    fn effective_tint_light(&self) -> (f32, f32) {
        if self.dark_tone {
            (params::K_TINT_DARK, params::K_LIGHT_DARK)
        } else {
            (params::K_TINT_CLEAR, params::K_LIGHT_CLEAR)
        }
    }

    /// 切换深色/通透玻璃（托盘菜单或 CLI 初始化）。热生效：立即重绘一次。
    fn set_tone(&mut self, dark: bool, render_now: bool) {
        self.dark_tone = dark;
        // v0.5.12：tone 切换后立即重采样一次（不等 40ms 网格）。
        self.theme_force_sample = true;
        let (tint, light) = self.effective_tint_light();
        logline!(
            "tone={} tint={:.2} light={:.2}",
            if dark { "dark" } else { "clear" },
            tint,
            light
        );
        if render_now && !self.animating {
            self.render();
        }
    }

    /// 托盘「深色 / 通透」切换色调：**显式**写 `tone_mode = Dark/Clear` 并持久化。
    ///
    /// v0.9.1 语义：托盘是显式选择，会覆盖「跟随系统」；日志同时打印解析后的 effective
    /// （`tone=...` 行由 [`Self::set_tone`] 打，这里补 mode/system_light 说明来源）。
    fn set_tone_persist(&mut self, dark: bool) {
        self.settings.tone_mode = if dark {
            settings::ToneMode::Dark
        } else {
            settings::ToneMode::Clear
        };
        self.set_tone(dark, true);
        logline!(
            "tone mode={} system_light={} effective={} (tray explicit, overrides system)",
            self.settings.tone_mode.as_str(),
            if self.system_light { 1 } else { 0 },
            if dark { "dark" } else { "clear" }
        );
        self.save_settings();
    }

    /// v0.9.1：系统主题可能变化（`WM_SETTINGCHANGE`）时重新检测并热应用。
    ///
    /// v0.11.0：除岛色调（`tone_mode == System`）外，设置窗界面主题（`ui_theme == System`）也跟随
    /// 同一系统深浅；两者都**不是**跟随系统时直接返回（零成本）。
    /// 检测来源优先 debug 覆盖值。检测值与上次相同 → 幂等返回
    /// （Windows 对任何设置变更都会广播 WM_SETTINGCHANGE，避免无谓重绘/日志刷屏）。
    /// 界面主题变化只重绘设置窗（`request_ui_theme`），**不**触发岛重绘/重采样。
    /// debug 钩子 `--test-system-theme-change` 走**同一个**方法（`source=test-hook`），
    /// 保证验收路径 = 真实路径。
    fn on_system_setting_change(&mut self, source: &str) {
        let need_tone = self.settings.tone_mode == settings::ToneMode::System;
        let need_ui = self.settings.ui_theme == settings::UiTheme::System;
        if !need_tone && !need_ui {
            return;
        }
        let light = detect_system_light(self.system_theme_override, source);
        if light == self.system_light {
            return;
        }
        self.system_light = light;
        if need_tone {
            let want = settings::resolve_dark_tone(settings::ToneMode::System, light);
            logline!(
                "tone mode=system system_light={} effective={} (hot apply)",
                if light { 1 } else { 0 },
                if want { "dark" } else { "clear" }
            );
            if want != self.dark_tone {
                self.set_tone(want, true);
            }
            self.request_render();
        }
        if need_ui {
            let dark = settings::resolve_ui_theme(settings::UiTheme::System, light);
            if dark != self.ui_theme_dark {
                self.ui_theme_dark = dark;
                settings_ui::request_ui_theme(dark);
                logline!(
                    "ui theme={} requested=system system_light={} (hot apply)",
                    if dark { "dark" } else { "light" },
                    if light { 1 } else { 0 }
                );
            }
        }
    }

    /// 把 settings 写回 settings.json（失败只记日志，不影响运行）。
    fn save_settings(&mut self) {
        match settings::save(&self.settings) {
            Ok(path) => logline!("settings saved path={}", path.display()),
            Err(e) => logline!("settings save failed: {e}"),
        }
    }

    /// 材质覆盖：用户设置里的圆角/带宽/色散按现有比例模型叠加（不改 params.rs 常量）。
    fn apply_material_overrides(&self, u: &mut params::GlassUniforms) {
        let band_factor = self.settings.band / params::K_REF_PANEL_BAND;
        u.band *= band_factor;
        u.strength *= band_factor;
        u.ca = self.settings.ca;
        let radius_factor = self.settings.radius / params::K_REF_PANEL_RADIUS;
        u.radius *= radius_factor;
        let max_radius = (self.height as f32) * 0.5;
        if u.radius > max_radius {
            u.radius = max_radius;
        }
        if u.radius < 0.0 {
            u.radius = 0.0;
        }
    }

    /// tuck 细线态材质：随 tuck_t 平滑过渡到「半径 = 当前窗口高的一半」的真胶囊（6 device → r=3）。
    /// band/strength 用 params.rs 的比例模型按当前高换算，避免 6px 高时沿用收起的 20+ px 带宽；
    /// 半径最后再夹一次半高（sdSquircle 半径 > 半高时形状会塌掉）。
    fn apply_tuck_line_material(&self, u: &mut params::GlassUniforms) {
        let tu = (1.0 - self.tuck_t.clamp(0.0, 1.0)) as f32;
        if tu <= 0.0 {
            return;
        }
        let te = tu * tu * (3.0 - 2.0 * tu);
        let h = self.height.max(1) as f32;
        let css_h = h / self.scale.max(0.01);
        let mut line = params::make_pill_for(css_h, self.scale);
        let band_factor = self.settings.band / params::K_REF_PANEL_BAND;
        line.band *= band_factor;
        line.strength *= band_factor;
        u.radius += (h * 0.5 - u.radius) * te;
        u.band += (line.band - u.band) * te;
        u.strength += (line.strength - u.strength) * te;
        let max_r = h * 0.5;
        if u.radius > max_r {
            u.radius = max_r;
        }
    }

    /// 某个展开高下的 device 材质值（验收日志用：证明 band/高 比例不变）。
    #[allow(dead_code)] // 角色 B 的内容接线会用到
    fn expanded_material_for(&self, h_css: i32) -> (f32, f32, f32) {
        let mut u = params::make_expanded_for(h_css as f32, self.scale);
        let band_factor = self.settings.band / params::K_REF_PANEL_BAND;
        u.band *= band_factor;
        u.strength *= band_factor;
        u.radius *= self.settings.radius / params::K_REF_PANEL_RADIUS;
        let max_radius = (h_css as f32 * self.scale) * 0.5;
        if u.radius > max_radius {
            u.radius = max_radius;
        }
        (u.band, u.strength, u.radius)
    }

    /// 热应用设置：clamp → 存盘 → 尺寸立即跳变（不做弹簧动画）+ 材质/字号/色调/自启生效。
    #[allow(dead_code)] // 角色 B 的内容接线会用到
    fn apply_settings_impl(&mut self, mut s: Settings, persist: bool) {
        s.clamp();
        let old = self.settings.clone();
        let size_changed = s.collapsed_w != old.collapsed_w
            || s.collapsed_h != old.collapsed_h
            || s.expanded_w != old.expanded_w
            || s.expanded_h != old.expanded_h;
        let tuck_changed = s.tuck_delay_secs != old.tuck_delay_secs
            || s.tuck_never != old.tuck_never;
        // v0.5.3 展开方式/延迟/自动收起热生效：重置悬停/离开计时，避免旧计时用新阈值误触发。
        let expand_changed = s.expand_mode != old.expand_mode
            || s.hover_expand_secs != old.hover_expand_secs
            || s.auto_collapse_secs != old.auto_collapse_secs;
        // 材质参数变了：让渲染层下一帧重新打印一次 glassParams（验收要能看到 radius/band/ca 变化）。
        let material_changed = s.radius != old.radius || s.band != old.band || s.ca != old.ca;
        // v0.5.9 自适应界面：展开高下限 / 显示条数 / 歌词行数变化都可能改自适应高度。
        let adaptive_setting_changed = s.expanded_w != old.expanded_w
            || s.expanded_h != old.expanded_h
            || s.messages_rows != old.messages_rows
            || s.lyrics_lines != old.lyrics_lines;
        // v0.6.1 歌词偏移：立即生效（下一帧 step_lyrics 用新偏移算位置）；这里让歌词缓存键失效，
        // 保证当帧就重画（不等下一次 30fps 节流）。
        let lyrics_offset_changed = s.lyrics_offset_secs != old.lyrics_offset_secs;
        // v0.6.8 新消息自动弹出开关：立即生效（下一帧 poll_notices 重算 worker 轮询档位）。
        let auto_pop_changed = s.auto_pop_notifications != old.auto_pop_notifications;
        // v0.6.9 弹出停留秒数：立即保存，**只对下一次弹出**生效（正在弹的保持原 deadline）。
        let auto_pop_secs_changed = s.auto_pop_secs != old.auto_pop_secs;
        // v0.11.0：行置灰规则变化（自动弹出关 → 弹出停留置灰；展开方式=点击 → 悬停延迟/自动收起置灰）。
        // 需要延迟重铺行数据让置灰立即生效（与语言/导入同一 `request_content_refresh` 路径；
        // 壳侧 `set_rows` 会做动效对账，不截断正在进行的开关/Choice 过渡）。
        let row_grey_changed = s.auto_pop_notifications != old.auto_pop_notifications
            || (s.expand_mode == settings::ExpandMode::Click)
                != (old.expand_mode == settings::ExpandMode::Click);
        // v0.6.13：独立消息通道开关（默认开）热生效。
        let channel_changed = s.qq_channel_enabled != old.qq_channel_enabled
            || s.wechat_channel_enabled != old.wechat_channel_enabled
            || s.channel_poll_fallback != old.channel_poll_fallback;
        // v0.13.0：本地推送开关热生效（关 = 释放回环端口；开 = 重新绑定）。
        let push_changed = s.push_enabled != old.push_enabled;
        // v0.8：帧率上限变化（外观设置）→ 重算 present 周期 / 内容重绘间隔（热生效，不重启）。
        let frame_rate_changed = s.frame_rate_cap != old.frame_rate_cap;
        // v0.9.0：字体族变化 → 重建文字层格式 + 设置窗格式（热生效，不重启）。
        let font_family_changed = s.font_family != old.font_family;
        // v0.9.1：色调模式变化 → 按「模式 + 系统深浅」重新解析实际 tone。
        // （system 模式在系统主题变化时由 on_system_setting_change 走同一解析口径，不在这里处理。）
        let tone_mode_changed = s.tone_mode != old.tone_mode;
        // v0.9.2：界面语言变化 → 全局 i18n 语言 + 设置窗延迟重装文案 + 岛文字层下一帧整层重画。
        let language_changed = s.language != old.language;
          // v0.11.0：界面主题变化（或有效深浅变化）→ 设置窗立即重绘（与 toneMode 完全解耦）。
          let ui_theme_changed = s.ui_theme != old.ui_theme;
          // v0.19.0：主题图标（托盘底板）变化 → 运行时切换托盘图标。
          let icon_theme_changed = s.icon_theme != old.icon_theme;
        let new_dark_tone = settings::resolve_dark_tone(s.tone_mode, self.system_light);
        let new_ui_dark = settings::resolve_ui_theme(s.ui_theme, self.system_light);
        self.settings = s.clone();
        if language_changed {
            crate::i18n::set_lang(s.language);
            logline!("language={} (hot apply)", s.language.as_str());
            // 岛文字层：CacheKey 含 lang → 下一帧必然重画（这里再 request_render 保证不等抓屏变化）。
            self.request_render();
            // 设置窗：PostMessage 延迟重装行数据 + 重绘（不能在 on_row_changed 回调期间重入借用）；
            // 窗口标题由 `settings_ui::window_title()` 在绘制/刷新时现取。
            settings_ui::request_content_refresh();
        }
        if row_grey_changed {
            settings_ui::request_content_refresh();
        }
        // v0.11.0：界面主题热生效——延迟 PostMessage 到设置窗消息循环（避免 on_row_changed 回调里
        // 重入借用）；窗口立即按新配色重绘，焦点/滚动位置/行数据都不动，并已由 persist 落盘。
          if ui_theme_changed || new_ui_dark != self.ui_theme_dark {
              self.ui_theme_dark = new_ui_dark;
              settings_ui::request_ui_theme(new_ui_dark);
              logline!(
                  "ui theme={} requested={} system_light={} (hot apply)",
                  if new_ui_dark { "dark" } else { "light" },
                  s.ui_theme.as_str(),
                  if self.system_light { 1 } else { 0 }
              );
          }
          // v0.19.0：主题图标（托盘图标底板）热切换（深色黑底 / 浅色白底）。
          if icon_theme_changed {
              self.tray.set_icon_theme(s.icon_theme.is_light());
              // 设置窗（若开着）：延迟重铺行数据，让「主题图标」Choice 的选中态与持久化值同步（含外部/钩子热切）。
              settings_ui::request_content_refresh();
              // 桌面 / 开始菜单快捷方式图标也同步切换（两套 ico 随安装目录提供）。
              crate::shortcuts::sync_for_theme(s.icon_theme.is_light());
              logline!("icon theme={} (hot apply)", s.icon_theme.as_str());
          }
          if channel_changed {
            self.channels.apply(self.channel_settings());
        }
        if push_changed {
            self.push_ctl.set_enabled(s.push_enabled);
            crate::logline!(
                "push server enabled={} (hot apply)",
                s.push_enabled as i32
            );
        }
        if frame_rate_changed {
            let cap = effective_frame_cap(s.frame_rate_cap, self.display_refresh_hz);
            let period = frame_cap_period_us(cap, self.display_refresh_hz);
            let gap = content_redraw_gap_us(cap, self.display_refresh_hz);
            self.frame_cap = cap;
            self.frame_period_us = period;
            self.content_redraw_gap_us = gap;
            crate::logline!(
                "frame rate cap={} (settings={}) displayRefresh={:.0}Hz period={:.3}ms contentRedrawCap={:.0}fps (hot apply)",
                cap,
                s.frame_rate_cap,
                self.display_refresh_hz,
                period / 1000.0,
                (1_000_000.0 / gap.max(1.0)).round()
            );
            self.request_frame_soon();
        }
        if lyrics_offset_changed {
            self.lyric_last_key = None;
            self.dirty = true;
        }
        // 早于设置预览：先更新目标高度，预览动画第一帧就朝正确尺寸走。
        let adaptive_changed = if adaptive_setting_changed {
            self.refresh_adaptive_height()
        } else {
            false
        };
        if material_changed {
            self.logged_param_state = -1;
        }
        // v0.9.1：tone 生效值由「模式 + 系统深浅」解析（不再直接读保存的 bool）。
        // 走 set_tone() 保证 tint/light 选择、强制重采样与日志口径与托盘/启动完全一致。
        if new_dark_tone != self.dark_tone {
            self.set_tone(new_dark_tone, false);
            self.request_render();
        }
        if tone_mode_changed {
            logline!(
                "tone mode={} system_light={} effective={} (settings)",
                s.tone_mode.as_str(),
                if self.system_light { 1 } else { 0 },
                if new_dark_tone { "dark" } else { "clear" }
            );
        }
        // v0.6.8 自动弹出开关：即时生效（下一篇 poll_notices 重算 worker 轮询档位）。
        if auto_pop_changed {
            if !s.auto_pop_notifications && self.auto_pop.is_popping() {
                // 正在弹出时关闭：不硬中断（否则岛可能卡在半展开/半收起）→ 让本轮按 6s 收完，
                // 日志原因标 disabled（验收要求）。
                self.auto_pop_disabled_during = true;
                crate::logline!(
                    "auto-pop disabled while popping (current pop will finish its 6s, reason=disabled)"
                );
            } else {
                crate::logline!(
                    "auto-pop setting={} (hot apply; worker poll mode re-evaluated next tick)",
                    s.auto_pop_notifications as i32
                );
            }
            // 立刻重算档位，不等旧节拍。
            self.notice_poll_tick = 0;
        }
        // v0.6.9 弹出停留：即时落盘/生效，但只影响下一次弹出（本轮 Popping 的 deadline 不变）。
        if auto_pop_secs_changed {
            crate::logline!(
                "auto-pop stay={}s (next pop only; current pop keeps its deadline)",
                s.auto_pop_secs
            );
        }
        // 设置窗里调整「展开外观」参数 → 岛展开做实时预览；最后一次变更后 1.5s 自动恢复原状态。
        if let Some(reason) = appearance_preview_reason(&old, &s) {
            if settings_window_open() {
                self.begin_or_extend_settings_preview(reason);
            }
        }
        // 贴边设置热生效：变化时打印新值（启动时也会打印一次）。
        if tuck_changed {
            if s.tuck_never {
                logline!("tuck disabled (never)");
            } else {
                logline!("tuck delay={}ms", s.tuck_delay_ms());
            }
        }
        // v0.5.3 展开设置热生效：立即生效（不需要重启），同时清空所有悬停/离开计时。
        if expand_changed {
            self.inside_ms = 0;
            self.outside_ms = 0;
            self.outside_since_tick = 0;
            self.tucked_hover_since = 0;
            self.hover_entered = self.expanded;
            // 收起态：光标若已在岛上，按 fly-island 语义先解除武装（要移出再移入才悬停展开）。
            self.hover_armed = if self.expanded {
                false
            } else {
                !self.cursor_on_island()
            };
            logline!(
                "expand settings applied mode={} hoverExpandSecs={} autoCollapseSecs={} (hot apply, timers reset)",
                s.expand_mode.as_str(),
                s.hover_expand_secs,
                s.auto_collapse_secs
            );
        }
        // 「永不贴边」热开启时，如果岛此刻正处在 tuck 细线态，立刻拉回正常收起态。
        if s.tuck_never && self.tucked {
            self.leave_tuck();
            self.apply_layout(self.progress.value);
        }
        if let Some(text) = &mut self.text {
            if let Err(e) = text.set_font_scale(s.font_scale) {
                logline!("font scale apply failed: {e}");
            }
        }
        // v0.9.0 字体族热生效：岛文字层重建全部格式（缓存失效 → 下一帧重画）；
        // 设置窗若开着则 PostMessage 延迟重建（不能在 on_row_changed 回调里直接 with_ui 重入借用）。
        if font_family_changed {
            let requested = s.font_family;
            let family = fonts::resolved_name(requested);
            if let Some(text) = &mut self.text {
                if let Err(e) = text.set_font_family(family) {
                    logline!("font family apply failed: {e}");
                }
            }
            settings_ui::request_font_family(family);
            self.dirty = true;
            self.request_frame_soon();
            logline!(
                "font family={} requested={} label={} id={} fallback={} available=\"{}\" (hot apply)",
                family,
                requested.as_str(),
                requested.label(),
                fonts::resolved(requested).as_str(),
                if fonts::availability().fallback(requested) { 1 } else { 0 },
                fonts::availability_summary()
            );
        }
        if s.autostart != old.autostart {
            match settings::set_autostart_registered(s.autostart) {
                Ok(()) => logline!(
                    "autostart={} HKCU Run\\\\MLand {}",
                    if s.autostart { 1 } else { 0 },
                    if s.autostart { "written" } else { "deleted" }
                ),
                Err(e) => logline!("autostart write failed: {e}"),
            }
        }

        if persist {
        logline!(
            "settings applied collapsed={}x{} expanded={}x{} radius={:.2} band={:.2} ca={:.2} tone={} fontPercent={} fontFamily={} language={} autostart={} tuckDelay={}s tuckNever={} expandMode={} hoverExpandSecs={} autoCollapseSecs={} messagesRows={} lyricsLines={} lyricsOffsetSecs={:+.1} autoPopNotifications={} autoPopSecs={} frameRateCap={} uiTheme={}",
            s.collapsed_w,
            s.collapsed_h,
            s.expanded_w,
            s.expanded_h,
            s.radius,
            s.band,
            s.ca,
            s.tone_mode.as_str(),
            (s.font_scale * 100.0).round() as i32,
            s.font_family.as_str(),
            s.language.as_str(),
            if s.autostart { 1 } else { 0 },
            s.tuck_delay_secs,
            if s.tuck_never { 1 } else { 0 },
            s.expand_mode.as_str(),
            s.hover_expand_secs,
            s.auto_collapse_secs,
            s.messages_rows,
            s.lyrics_lines,
            s.lyrics_offset_secs,
            s.auto_pop_notifications as i32,
            s.auto_pop_secs,
            s.frame_rate_cap,
            s.ui_theme.as_str()
        );
        }

        if size_changed {
            // 尺寸直接跳：不跑弹簧动画。
            self.animating = false;
            self.resize_anim = None;
            self.tuck_anim = None;
            self.progress.value = if self.expanded { 1.0 } else { 0.0 };
            self.progress.target = self.progress.value;
            self.progress.velocity = 0.0;
            self.apply_layout(self.progress.value);
            // 验收日志：展开高变化时打印 band/strength/radius 前后 device 值与 band/高 比例。
            if persist && s.expanded_h != old.expanded_h {
                let (ob, os, or) = self.expanded_material_for(old.expanded_h);
                let (nb, ns, nr) = self.expanded_material_for(s.expanded_h);
                let old_h = old.expanded_h as f32 * self.scale;
                let new_h = s.expanded_h as f32 * self.scale;
                logline!(
                    "glassRatio expandedH {}->{} band {:.2}->{:.2} strength {:.2}->{:.2} radius {:.2}->{:.2} bandPerHeight {:.6}->{:.6}",
                    old.expanded_h,
                    s.expanded_h,
                    ob,
                    nb,
                    os,
                    ns,
                    or,
                    nr,
                    ob / old_h.max(1.0),
                    nb / new_h.max(1.0)
                );
            }
        } else if adaptive_changed && self.expanded && !self.animating && !self.tucked {
            // v0.5.9：只改「显示条数/歌词行数」时 size_changed=false，但自适应高度可能变 →
            // 稳定展开态下立即重排（与尺寸热改一样直接跳，不跑弹簧）。
            self.apply_layout(self.progress.value);
            logline!(
                "adaptive expandedH re-applied on settings change value={} (v0.5.9)",
                self.expanded_h_css()
            );
        }
        if persist {
            self.save_settings();
        }
        if !self.animating {
            self.render();
        }
    }

    /// 时钟/电量检查：只有内容真的变了才重绘 + Present（每分钟一次时间更新，避免空转）。
    fn text_tick(&mut self) {
        let t = util::clock_hhmm();
        let b = util::battery_text();
        if t == self.time_text && b == self.battery_text {
            return;
        }
        self.time_text = t;
        self.battery_text = b;
        if !self.animating {
            self.render();
        }
    }

    fn prime_backdrop(&mut self) {
        if self.wgc_active {
            let (fw, fh) = (self.width.max(1), self.height.max(1));
            if let Some(wg) = self.wgc.as_mut() {
                if wg.prime_backdrop(&self.gfx.device, &self.gfx.context, self.hwnd, fw, fh) {
                    return;
                }
            }
            // 首帧失败：WGC 后端不可用 → 回退 DDA（保底不黑屏）。
            logline!("capture backend=wgc prime failed -> fallback dda");
            self.wgc_shutdown();
            if !self.capture.open(&self.gfx.device, self.hwnd) {
                logline!("duplication unavailable after wgc fallback");
            }
        }
        self.capture.prime_backdrop(
            &self.gfx.device,
            &self.gfx.context,
            self.hwnd,
            self.width,
            self.height,
        );
        // task-60d：启动时**不再**预建整屏 desktop（BitBlt seed 33MB）。
        // 启动瞬间 DDA 往往还没 open/首帧未到，原逻辑会把 33MB 整屏纹理建好并常驻（PWS +30MB）。
        // 稳态只需要 region capture；整屏快照改为"运动开始前懒加载"：
        // `ensure_desktop_snapshot()`（apply_layout 顶部）在真正要移动/动画时才建，失败才 BitBlt 兜底。
    }

    /// task-59：**唯一的"运动开始前快照"入口**（apply_layout 顶部强制调用）。
    /// 稳态不保留整屏 desktop；一旦要移动/改尺寸（拖动、展开收起动画、tuck、设置热改），
    /// 必须先拿一张最近帧的整屏快照，后面各帧才能按新窗口矩形从它重填背景。
    fn ensure_desktop_snapshot(&mut self) {
        // task-60d：启动阶段（首帧还没 Present）DDA 往往还没 open——此时**不要**建整屏快照。
        if !self.boot_done {
            return;
        }
        let (sw, sh) = self.stage_size_dev();
        let sx = self.anchor.0 - sw / 2;
        let sy = self.anchor.1;
        // v0.5.8：WGC 后端用自己的"区域桌面快照"（来自 WGC 合成帧）。
        // 不能用 BitBlt：WGC session 存在时 GDI 截屏可能抓不到 DComp 岛窗口，会与 DDA 基线内容不一致。
        if self.wgc_active && !self.capture.has_desktop() {
            let motion_ongoing = self.last_motion_tick != 0
                && tick64().saturating_sub(self.last_motion_tick) <= K_SNAPSHOT_FRESH_MS;
            let (fresh, covers) = match self.wgc.as_ref() {
                Some(w) => {
                    let fresh = w.has_snapshot() && w.snapshot_age_ms() <= K_SNAPSHOT_FRESH_MS;
                    let (rx, ry, rw, rh) = w.snapshot_rect();
                    let covers = rw > 0
                        && sx >= rx
                        && sy >= ry
                        && sx + sw <= rx + rw as i32
                        && sy + sh <= ry + rh as i32;
                    (fresh, covers)
                }
                None => (false, false),
            };
            if covers && (fresh || motion_ongoing) {
                return;
            }
            if self.drag.active {
                // 拖动可能拖到快照区域外：每帧 live WGC acquire 足够（WGC 帧是整个显示器）。
                return;
            }
            if let Some(w) = self.wgc.as_mut() {
                let ok = w.snapshot_region(&self.gfx.device, &self.gfx.context, sx, sy, sw, sh);
                logline!(
                    "wgc desktop snapshot ok={} size={}x{} origin=({},{})",
                    ok as i32,
                    sw,
                    sh,
                    sx,
                    sy
                );
            }
            return;
        }
        if self.capture.has_desktop() {
            // task-60e：运动是否正在进行中（上一帧刚动过）→ 动画中途不再重复刷新快照
            // （否则每 120ms 刷新一次会给 780ms 动画添 6 次 5~8ms 抖动）；新一次起手（闲置后）才刷新。
            let motion_ongoing = self.last_motion_tick != 0
                && tick64().saturating_sub(self.last_motion_tick) <= K_SNAPSHOT_FRESH_MS;
            let region = self.capture.desktop_is_region_snapshot();
            // task-60e：**新鲜度**判断——旧逻辑只看"覆盖范围"，快照可能是几分钟前的，
            // 动画里就会显示上一个界面（用户 bug：DSH 白窗/蓝壁纸切换后动画背景还是旧的）。
            let fresh = self.capture.desktop_snapshot_age_ms() <= K_SNAPSHOT_FRESH_MS;
            if self.drag.active {
                // 拖动：整屏快照可覆盖任意位置，直接复用（拖动期内容由 live capture 更新，年龄不敏感）；
                // 区域快照覆盖不了任意拖动 → 丢掉，下面重建整屏。
                if !region {
                    return;
                }
            } else {
                let covers = if region {
                    let (dx, dy, dw, dh) = self.capture.desktop_rect();
                    sx >= dx && sy >= dy && sx + sw <= dx + dw as i32 && sy + sh <= dy + dh as i32
                } else {
                    true
                };
                if covers && (fresh || motion_ongoing) {
                    return;
                }
                if covers && region {
                    // 区域快照过旧 → **原地刷新内容**（复用 1.8MB 纹理，~5.6ms）；
                    // 不重建纹理、不占新内存，动画首帧只多 ~5~8ms。
                    let t_r = qpc();
                    let a0 = self.capture.desktop_snapshot_age_ms();
                    if self.capture.refresh_desktop_region_via_bitblt(
                        &self.gfx.device,
                        &self.gfx.context,
                        sx,
                        sy,
                        sw,
                        sh,
                    ) {
                        logline!(
                            "desktop snapshot refresh ok age_before_ms={} us={:.0}",
                            a0.min(9_999) as i32,
                            qpc_us(qpc() - t_r)
                        );
                        return;
                    }
                }
            }
            self.capture.drop_desktop_cache();
        }
        // 重建：
        // - 拖动：整屏 BitBlt（~78ms 一次性；正常已在拖动阈值处预建，这里是兜底）；
        // - 动画/tuck/设置热改：区域 BitBlt（~5.6ms，1.8MB）——**不再**优先 DDA 整屏快照（避免 33MB 瞬时占内存）。
        let t0 = qpc();
        // v0.5.8：WGC 后端打开时 WGC session 的创建/首帧会让首次合成晚于窗口 Present；
        // BitBlt 快照如果抢在合成前会抓到"没有岛"的桌面（--freeze-backdrop 门禁会与 DDA 基线不一致）。
        // 这里只在 WGC 模式补一次 DwmFlush，DDA 路径行为不变。
        if self.wgc_active {
            self.capture.wait_for_compositor();
            std::thread::sleep(std::time::Duration::from_millis(80));
        }
        let ok = if self.drag.active {
            self.capture
                .seed_desktop_via_bitblt(&self.gfx.device, &self.gfx.context, self.hwnd)
        } else {
            self.capture.seed_desktop_region_via_bitblt(
                &self.gfx.device,
                &self.gfx.context,
                sx,
                sy,
                sw,
                sh,
            )
        };
        logline!(
            "desktop snapshot rebuild bitblt ok={} drag={} age_ms={} total_us={:.0}",
            ok as i32,
            self.drag.active as i32,
            self.capture.desktop_snapshot_age_ms().min(9_999) as i32,
            qpc_us(qpc() - t0)
        );
    }

    /// 抓屏帧格式可能变（BGRA8 / HDR 的 R16G16B16A16_FLOAT），岛区域纹理要跟着重建。
    /// v0.5.8：后端可能是 DDA 或 WGC，这里统一路由到实际生效的后端。
    fn sync_capture(&mut self) {
        // task-60 Phase 1：抓屏纹理 = 窗口（stage）尺寸，不是面板尺寸。
        let (w, h) = (self.win_w.max(1), self.win_h.max(1));
        if !self.capture_ensure(w, h) {
            logline!("ensure_capture {}x{} failed", w, h);
        }
    }

    // ---------------------------------------------------- v0.5.8 抓屏后端路由（DDA / WGC）
    // 最小接线原则：main.rs 其余逻辑（动画/拖动/快照/渲染）不改，只在"抓屏来源"这一层切换。
    // WGC 后端在以下情况回退 DDA：
    //   - 低完整性进程（CreateForMonitor E_ACCESSDENIED）
    //   - 窗口排除（WDA_EXCLUDEFROMCAPTURE）失败 → 会自捕获
    //   - 光标属性/StartCapture/首帧失败
    //   - session 失效且重建失败

    fn capture_ensure(&mut self, w: i32, h: i32) -> bool {
        if self.wgc_active {
            if let Some(wg) = self.wgc.as_mut() {
                if wg.ensure_capture(&self.gfx.device, &self.gfx.context, w, h) {
                    return true;
                }
                logline!("wgc ensure_capture {}x{} failed", w, h);
                return false;
            }
            self.wgc_active = false;
        }
        self.capture.ensure_capture(&self.gfx.device, w, h)
    }

    fn capture_acquire(&mut self, width: i32, height: i32, wait_ms: u32) -> bool {
        if self.wgc_active {
            if let Some(wg) = self.wgc.as_mut() {
                return wg.acquire_region(
                    &self.gfx.device,
                    &self.gfx.context,
                    self.hwnd,
                    width,
                    height,
                    wait_ms,
                );
            }
            self.wgc_active = false;
        }
        self.capture.acquire_region(
            &self.gfx.device,
            &self.gfx.context,
            self.hwnd,
            width,
            height,
            wait_ms,
        )
    }

    /// 窗口尺寸/位置刚变化、需要立刻把新窗口矩形填一帧（动画结束/拖动结束/dump 用）。
    /// WGC 没有自己的 desktop 快照：优先用 DDA 侧桌面缓存（BitBlt seed）填充 —— 与 DDA 基线
    /// 逐像素一致（--freeze-backdrop / --dump 门禁关键）；没有快照时短等一帧 WGC live 内容。
    fn capture_fill_now(&mut self, width: i32, height: i32) -> bool {
        if self.wgc_active {
            // 优先用 DDA 侧"WGC session 打开前"建好的区域桌面快照（与 v0.5.7 基线 BitBlt 快照同源）。
            if self.capture.has_desktop() {
                let ok = {
                    let dst = self.wgc.as_ref().and_then(|w| w.texture());
                    match dst {
                        Some(tex) => self.capture.copy_desktop_to(
                            &self.gfx.context,
                            tex,
                            self.hwnd,
                            width,
                            height,
                        ),
                        None => false,
                    }
                };
                if ok {
                    return true;
                }
            }
            // 没有 DDA 快照时再用 WGC 自己的合成帧快照。
            if let Some(w) = self.wgc.as_ref() {
                if w.has_snapshot()
                    && w.copy_snapshot_to_capture(&self.gfx.context, self.hwnd, width, height)
                {
                    return true;
                }
            }
            return self.capture_acquire(width, height, K_DRAG_RESUME_WAIT_MS);
        }
        self.capture
            .fill_region(&self.gfx.context, self.hwnd, width, height)
    }

    fn capture_probe(&mut self) {
        if self.wgc_active {
            if let Some(wg) = self.wgc.as_mut() {
                wg.probe(&self.gfx.context, &self.gfx.device);
            }
            return;
        }
        self.capture.probe(&self.gfx.context, &self.gfx.device);
    }

    fn capture_srv(&self) -> Option<&windows::Win32::Graphics::Direct3D11::ID3D11ShaderResourceView> {
        if self.wgc_active {
            self.wgc.as_ref().and_then(|w| w.srv())
        } else {
            self.capture.srv()
        }
    }

    fn capture_last_acquire_us(&self) -> f64 {
        if self.wgc_active {
            self.wgc.as_ref().map(|w| w.last_acquire_us).unwrap_or(0.0)
        } else {
            self.capture.last_acquire_us
        }
    }

    fn capture_last_copy_us(&self) -> f64 {
        if self.wgc_active {
            self.wgc.as_ref().map(|w| w.last_copy_us).unwrap_or(0.0)
        } else {
            self.capture.last_copy_us
        }
    }

    fn capture_frames_total(&self) -> i64 {
        if self.wgc_active {
            self.wgc.as_ref().map(|w| w.frames_total).unwrap_or(0)
        } else {
            self.capture.frames_total
        }
    }

    /// 当前后端是否"已打开、可以抓帧"（无副作用；拖动期 live capture 的条件用）。
    fn capture_live_ready(&self) -> bool {
        if self.wgc_active {
            self.wgc.as_ref().map(|w| w.is_open()).unwrap_or(false)
        } else {
            self.capture.has_dup()
        }
    }

    /// 打开用户请求的后端；失败自动回退 DDA。
    fn open_capture_backend(&mut self) {
        if self.wgc_requested {
            self.wgc_prepare_snapshot();
        }
        if self.wgc_requested && self.wgc_open_here() {
            self.prime_backdrop();
            if self.wgc_active {
                logline!("capture backend=wgc ready");
                return;
            }
            logline!("capture backend=wgc prime failed reason=no-first-frame -> fallback dda");
            // prime_backdrop 内部已回退 DDA 并填好首帧，这里不要再 open 一次。
            return;
        }
        if self.wgc_requested {
            self.wgc_shutdown();
            logline!("capture backend=wgc open failed reason=see-above -> fallback dda");
        }
        self.wgc_active = false;
        if !self.capture.open(&self.gfx.device, self.hwnd) {
            logline!("duplication unavailable, glass will sample stale backdrop");
        }
        self.prime_backdrop();
    }

    /// WGC 打开前的准备：先把首帧渲染并等合成，再用 BitBlt 建"区域桌面快照"。
    ///
    /// 为什么要在 WGC session 打开之前做：本机实测 **WGC monitor session 存在时 GDI BitBlt 抓不到
    /// DComp 岛窗口**（岛区域直接是后面的桌面）。v0.5.7 基线的 --freeze-backdrop 冻结帧来自
    /// "渲染首帧后的 BitBlt 快照"，所以 WGC 模式必须在 session 打开前截同一份快照，玻璃门禁才能逐像素一致。
    fn wgc_prepare_snapshot(&mut self) {
        // 首帧（岛处于收起态）先渲染出来；render 同时会置 boot_done。
        if !self.boot_done {
            self.render();
        }
        self.capture.wait_for_compositor();
        let (sw, sh) = self.stage_size_dev();
        let sx = self.anchor.0 - sw / 2;
        let sy = self.anchor.1;
        let ok = self.capture.seed_desktop_region_via_bitblt(
            &self.gfx.device,
            &self.gfx.context,
            sx,
            sy,
            sw,
            sh,
        );
        logline!(
            "wgc pre-open desktop snapshot bitblt ok={} size={}x{} origin=({},{})",
            ok as i32,
            sw,
            sh,
            sx,
            sy
        );
    }

    /// 用当前设备/窗口打开 WGC，成功则置 wgc_active。
    fn wgc_open_here(&mut self) -> bool {
        if !self.capture.excluded && !self.capture_no_exclude {
            // WDA 排除失败时 WGC 会把岛自己抓进背景（自捕获反馈）→ 不允许走 WGC。
            // --no-exclude 是验收截图模式（故意允许自捕获），此时不拦。
            logline!("capture backend=wgc skipped reason=window-exclusion(WDA)-failed");
            return false;
        }
        let mut wg = WgcCapture::new(self.probe_log_enabled);
        if !wg.open(&self.gfx.device, self.hwnd) {
            return false;
        }
        self.wgc = Some(wg);
        self.wgc_active = true;
        true
    }

    fn wgc_shutdown(&mut self) {
        if let Some(mut wg) = self.wgc.take() {
            wg.shutdown();
        }
        self.wgc_active = false;
    }

    /// session 失效后的重建/重试；返回 false 表示本 tick 没有可用的抓屏源。
    ///
    /// v0.7.0：所有失败/重开统一走 [`CaptureRecovery`]（失败分类 + 退避 + 稳定日志），
    /// 恢复期间保留 `capture`/`wgc` 最后一帧底图（岛不黑）。
    fn capture_source_ready(&mut self) -> bool {
        let now = tick64();
        // 1) 消费上一次 acquire 的失败（ACCESS_LOST / DEVICE_REMOVED / BUSY …）。
        if let Some(f) = self.capture.take_failure() {
            self.on_capture_failure(f);
        }
        // 2) 已就绪：WGC 还要检查「session 在但帧流停摆」。
        if self.capture_live_ready() {
            if self.wgc_active {
                let stalled_ms = self
                    .wgc
                    .as_ref()
                    .map(|w| w.frame_stalled_ms(now))
                    .unwrap_or(0);
                let stalled = self
                    .wgc
                    .as_ref()
                    .map(|w| {
                        crate::wgc_capture::frame_stall_due(
                            now,
                            w.last_frame_tick(),
                            K_WGC_STALL_MS,
                        )
                    })
                    .unwrap_or(false);
                if stalled {
                    crate::logline!(
                        "wgc frame stalled ms={} threshold_ms={} -> session rebuild",
                        stalled_ms,
                        K_WGC_STALL_MS
                    );
                    self.recovery_begin("wgc_stalled");
                    self.mark_capture_rebuild("wgc_stalled");
                    return self.capture_reopen_attempt();
                }
            }
            if self.recovery.active {
                let elapsed = now.saturating_sub(self.recovery.started_ms);
                crate::logline!(
                    "capture recovery done trigger={} attempts={} elapsed_ms={} reopen ok=1",
                    self.recovery.trigger,
                    self.recovery.attempt,
                    elapsed
                );
                self.recovery = CaptureRecovery::default();
            }
            return true;
        }
        // 3) 未就绪：进入/维持恢复态，按退避尝试重开。
        if !self.recovery.active {
            let trigger = if self.wgc_active {
                "wgc_session_lost"
            } else {
                "duplication_unavailable"
            };
            self.recovery_begin(trigger);
        }
        if now >= self.recovery.next_retry_ms {
            self.capture_reopen_attempt();
        }
        self.capture_live_ready()
    }

    /// v0.7.0：进入（或维持）抓屏恢复态。首次触发记录开始时刻；重复失败只累加计数。
    fn recovery_begin(&mut self, trigger: &str) {
        let now = tick64();
        if self.recovery.active {
            self.recovery.failures = self.recovery.failures.saturating_add(1);
            if self.recovery.trigger != trigger {
                self.recovery.trigger = trigger.to_string();
            }
            return;
        }
        self.recovery = CaptureRecovery {
            active: true,
            trigger: trigger.to_string(),
            attempt: 0,
            started_ms: now,
            next_retry_ms: now,
            failures: 1,
        };
        crate::logline!(
            "capture recovery begin trigger={} monitor={} (backdrop=last-frame; island keeps visible)",
            trigger,
            self.current_monitor_key()
        );
    }

    /// v0.7.0：执行一次重开尝试（DDA/WGC，含 WGC→DDA 回退），并按结果打统一日志。
    /// 返回 true = 本次已恢复出可用抓屏源。
    fn capture_reopen_attempt(&mut self) -> bool {
        let now = tick64();
        let t0 = qpc();
        self.recovery.attempt = self.recovery.attempt.saturating_add(1);
        let attempt = self.recovery.attempt;
        let ok = if self.wgc_requested {
            // 用户要求 WGC：每次重开都先试 WGC（失败回退 DDA，与旧行为一致）。
            if self.wgc.is_some() {
                self.wgc_shutdown();
            }
            self.wgc_active = false;
            self.wgc = None;
            if self.wgc_open_here() {
                self.prime_backdrop();
                self.capture_live_ready()
            } else {
                crate::logline!("capture backend=wgc reopen failed -> fallback dda");
                self.wgc_active = false;
                if self.capture.open(&self.gfx.device, self.hwnd) {
                    self.prime_backdrop();
                    self.capture_live_ready()
                } else {
                    false
                }
            }
        } else if self.capture.open(&self.gfx.device, self.hwnd) {
            self.prime_backdrop();
            self.capture_live_ready()
        } else {
            false
        };
        let elapsed_ms = (qpc_us(qpc() - t0) / 1000.0).round().max(0.0) as u64;
        // 失败重试走退避（最长 2s 一次）；长时间不可用（锁屏/别的实例占 DDA）时限流日志：
        // 前 3 次每次都打（验收要看 attempt=1/2/3）+ 之后每 20 次打一次 + 成功必打。
        let should_log = ok || attempt <= 3 || attempt % 20 == 0;
        if should_log {
            crate::logline!(
                "capture recovery trigger={} attempt={} monitor={} reopen ok={} elapsed_ms={} failures={}",
                self.recovery.trigger,
                attempt,
                self.current_monitor_key(),
                ok as i32,
                elapsed_ms,
                self.recovery.failures
            );
        }
        if ok {
            let elapsed = now.saturating_sub(self.recovery.started_ms);
            crate::logline!(
                "capture recovery done trigger={} attempts={} elapsed_ms={} reopen ok=1",
                self.recovery.trigger,
                attempt,
                elapsed
            );
            self.recovery = CaptureRecovery::default();
            self.request_render();
        } else {
            self.recovery.next_retry_ms =
                now.saturating_add(capture::reopen_backoff_ms(attempt));
        }
        ok
    }

    /// v0.7.0：抓屏失败分类后的动作。
    fn on_capture_failure(&mut self, f: capture::CaptureFailure) {
        crate::logline!(
            "capture failure class={} device_recovery={} monitor={}",
            f.as_str(),
            f.needs_device_recovery() as i32,
            self.current_monitor_key()
        );
        if f.needs_device_recovery() {
            self.handle_device_lost(f.as_str());
            return;
        }
        // ACCESS_LOST / BUSY / DENIED / OTHER：capture 侧已丢 dup + 保底图，这里立即允许重开。
        self.recovery_begin(f.as_str());
        if self.recovery.active {
            self.recovery.next_retry_ms = tick64();
        }
    }

    /// v0.7.0：标记「抓屏源需要重建」——只丢 duplication/session，保留最后一帧底图。
    fn mark_capture_rebuild(&mut self, trigger: &str) {
        if self.wgc_active || self.wgc.is_some() {
            if let Some(w) = self.wgc.as_mut() {
                w.drop_session_keep_backdrop();
            }
            self.wgc_active = false;
            self.wgc = None;
        } else {
            self.capture.drop_duplication_keep_backdrop();
        }
        self.recovery_begin(trigger);
        if self.recovery.active {
            self.recovery.next_retry_ms = tick64();
        }
    }

    // ---------------------------------------------------------- v0.7.0：设备丢失（R1-b 受控自我重启）

    /// 设备丢失（`DXGI_ERROR_DEVICE_REMOVED/RESET`）：渲染 device 已失效，单靠重开 duplication
    /// 无法恢复。按 lead 决策走 **受控自我重启**：
    /// 保存位置 → 写防抖标记 → 释放单实例 mutex → spawn 自身（`--recovered`）→ 干净退出。
    /// 10 分钟内已重启过 → 不重启（保留最后一帧 + 日志提示手动重启），避免驱动持续故障时无限重启。
    fn handle_device_lost(&mut self, trigger: &str) {
        if self.device_lost_handled {
            return;
        }
        self.device_lost_handled = true;
        self.recovery = CaptureRecovery::default();
        let now_ms = unix_now_ms();
        let path = crash::recovery_marker_path();
        let last = path.as_deref().map(crash::read_last_restart_ms).unwrap_or(0);
        if !crash::restart_allowed(now_ms, last, crash::K_GFX_RESTART_DEBOUNCE_MS) {
            crate::logline!(
                "gfx device lost trigger={} -> restart suppressed (last_restart_ago_ms={} debounce_ms={}) keep-last-frame; 需手动重启 MLand",
                trigger,
                now_ms.saturating_sub(last),
                crash::K_GFX_RESTART_DEBOUNCE_MS
            );
            return;
        }
        // 先落盘位置/设置（重启后回到原位置、收起态）。
        self.save_position();
        if let Some(p) = path.as_deref() {
            crash::write_last_restart_ms(p, now_ms);
        }
        crate::logline!(
            "gfx device lost trigger={} -> restarting (controlled self-restart R1-b; position saved)",
            trigger
        );
        self.spawn_recovered_and_exit();
    }

    /// v0.7.0：spawn 自身并退出。必须先释放单实例 mutex，再 spawn，再 exit。
    fn spawn_recovered_and_exit(&mut self) -> ! {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("mland.exe"));
        let mut args: Vec<std::ffi::OsString> = std::env::args_os()
            .skip(1)
            // 测试钩子不能带进子进程（否则重启后又立刻注入设备丢失 → 循环）。
            .filter(|a| {
                let s = a.to_string_lossy();
                !s.starts_with("--test-gfx-lost") && s != "--recovered"
            })
            .collect();
        args.push(std::ffi::OsString::from("--recovered"));
        // 子进程要拿单实例锁：父进程必须先 ReleaseMutex + CloseHandle。
        release_single_instance_mutex();
        match std::process::Command::new(&exe).args(&args).spawn() {
            Ok(child) => crate::logline!(
                "gfx restart spawn ok child_pid={} exe={}",
                child.id(),
                exe.display()
            ),
            Err(e) => crate::logline!(
                "gfx restart spawn failed: {e} (manual restart required) exe={}",
                exe.display()
            ),
        }
        std::process::exit(0);
    }

    fn capture_maybe_log_summary(&mut self) -> bool {
        if self.wgc_active {
            if let Some(wg) = self.wgc.as_mut() {
                return wg.maybe_log_summary();
            }
            return false;
        }
        self.capture.maybe_log_summary()
    }

    /// v0.4：SMTC 媒体轮询（展开 500ms / 收起 2s 两档），搭现有 frame_tick 节拍，不新增定时器/线程。
    /// 变化（换歌/状态/可用性/播放中进度）→ `dirty` 重绘；日志在 `media.rs` 内已限频（仅结构变化）。
    ///
    /// v0.5.13 歌词延迟修复：**媒体页展开 + 有逐句时间轴歌词 + 播放中** → 轮询提到 200ms
    /// （见 [`K_MEDIA_POLL_LYRICS_MS`]）；其余时候保持旧口径（展开 500ms / 收起 2s，省 CPU）。
    /// 每轮都喂一次 [`LyricClock`]（外推锚点 + 速率自校准 + 误差统计）。
    ///
    /// 封面在这里**非阻塞**推进：每轮都 `try_take_thumbnail`；只有卡片可见时才 `request_thumbnail`，
    /// 收起 / 动画 / 贴边态一律不请求（降低暴露面，见 `verify/v040-media2/PROBE.md`）。
    fn poll_media(&mut self, now: u64) {
        let period = self.media_poll_period();
        // media_poll_tick=0 = 还没轮询过 → 立刻轮询一次（之后按 tick64 真实时间门控）。
        if self.media_poll_tick != 0 && now.saturating_sub(self.media_poll_tick) < period {
            return;
        }
        if self.lyric_trace {
            crate::logline!(
                "media poll attempt period={}ms since_last={}ms expanded={} panel_active={}",
                period,
                now.saturating_sub(self.media_poll_tick),
                self.expanded as i32,
                self.panel_active() as i32
            );
        }
        self.media_poll_tick = now;
        let polled = if self.test_media_fake {
            match self.test_media_fake_pos {
                Some(fixed) => Some(fake_media_state(fixed, true)),
                None => {
                    if self.fake_media_t0 == 0 {
                        self.fake_media_t0 = now;
                    }
                    let elapsed = now.saturating_sub(self.fake_media_t0);
                    // `=quantized`：Apple Music 式 SMTC —— 每 1.2s 采样一次**真实位置并 floor 到整秒**
                    // （所以上报值每次 +1000 或 +2000ms，平均 1×，和真实播放器一致）。
                    let pos = if self.test_media_fake_quant {
                        let snap = (elapsed / 1_200) * 1_200;
                        (snap / 1_000) * 1_000
                    } else {
                        elapsed
                    };
                    Some(fake_media_state(pos, false))
                }
            }
        } else {
            self.media.poll()
        };
        if let Some(state) = polled {
            let available = state.available;
            // v0.5.13：先喂外推时钟（秒边界锚定 + 验收指标），再覆盖 media_state。
            // 时钟时间基准 = QPC 微秒（tick64 的 15.625ms 分辨率会让外推抖动一个帧）。
            let now_us = qpc_us(qpc());
            let outcome = self.lyric_clock.on_poll(now_us, &state);
            self.lyric_record_poll(now, &state, &outcome);
            self.media_state = Some(state);
            if available && !self.no_spectrum && !self.no_text {
                // v0.14.0：发现 SMTC 媒体会话 → 懒启动环回采集（胶囊频谱数据源；仅首次真正起线程）。
                self.spectrum.ensure_started();
            }
            if !available {
            // 会话消失：丢当前封面（缓存保留，重新出现时秒回）+ 下次重新取。
            self.card_cover = None;
            self.card_cover_is_album = false;
            self.card_cover_gen = self.card_cover_gen.wrapping_add(1);
                self.card_track_key.clear();
                self.card_cover_pending = false;
            }
            self.dirty = true;
            // v0.4 seek 验收：seek 之后核对 SMTC 报回的 position（「前后 position 对比」证据）。
            self.verify_seek();
        } else if let Some(state) = self.media_state.as_ref().filter(|s| s.available).cloned() {
            // v3：SMTC 值没变时 `media.poll()` 返回 None（media.rs 的 should_report 判定），
            // 但**时钟必须按 100ms 轮询节拍看到「上报值仍未变」**，否则秒边界中点锚定的 t_prev
            // 会退化成「上一次变化时刻」（~1s 前），中点就没有意义。这里用缓存的最后状态喂时钟：
            // 上报值不变 → 只更新 last_poll_us，不外推、不锚定。
            let now_us = qpc_us(qpc());
            let outcome = self.lyric_clock.on_poll(now_us, &state);
            self.lyric_record_poll(now, &state, &outcome);
        }

        // 封面：**每轮**都来一次（非阻塞），不看 media.poll 是否返回 None：暂停时也要把结果取回来。
        // v0.5.13：假媒体没有真实封面/歌词来源 → 跳过网络路径（保证离线确定性）。
        if self.test_media_fake {
            return;
        }
        let Some(state) = self.media_state.as_ref().filter(|s| s.available).cloned() else {
            return;
        };
        if self.card_cover_gate_open() {
            if self.sync_card_cover(&state) {
                self.dirty = true;
            }
        } else if state.track_key() != self.card_track_key && self.card_cover.is_some() {
            // 收起 / 动画 / 贴边：不请求、不取结果，只把旧封面清掉（展开后再取，避免闪旧图）。
            // 只在真的还有旧封面时清一次，避免每轮 bump 代数导致无谓重绘。
            self.card_cover = None;
            self.card_cover_is_album = false;
            self.card_cover_gen = self.card_cover_gen.wrapping_add(1);
            crate::logline!("media card cover gated (island not visible) -> fetch on expand");
            self.dirty = true;
        }

        // v0.4.2 歌词：与封面的门控一致（面板可见 + 媒体页才请求），UI 线程零阻塞。
        // v0.5.13：demo / --test-lyrics-lrc 已注入歌词时**不发网络请求**（离线验收确定性）。
        if self.lyrics_demo.is_none() && self.card_cover_gate_open() && self.sync_lyrics(&state) {
            self.dirty = true;
        }
    }

    /// v0.14.0/0.14.1：收起胶囊媒体态 / 频谱每帧推进（在 `poll_media` 之后调用）——切态补一帧 + 日志 + 诊断条高铁。
    ///
    /// - `capsule media show/hide`：媒体态（封面 + 频谱，替换时钟/电量）切换（播放↔暂停 / 展开 / 贴边 / `--no-spectrum`）；
    /// - `spectrum bars show/hide`：条开始/停止跳动（媒体态激活 **且** 环回采集就绪）；
    /// - 条高变化本身不置 `dirty`：由帧尾的 30fps 频谱节拍渲染（`render_reason='S'`），避免把 120fps 上限拉满；
    ///   只有切态才 `dirty=true` + `request_frame_soon()`（暂停/展开/贴边后立刻切回/擦掉，播放恢复立即补画）。
    fn tick_spectrum(&mut self, now: u64) {
        let active = self.capsule_media_active();
        let bars_ready = active && self.spectrum.capture_ok();
        let active_changed = active != self.capsule_media_was_active;
        let bars_changed = bars_ready != self.spectrum_was_visible;
        if active_changed || bars_changed {
            self.capsule_media_was_active = active;
            self.spectrum_was_visible = bars_ready;
            self.dirty = true;
            self.request_frame_soon();
            if active_changed {
                if active {
                    crate::logline!(
                        "capsule media show (cover+spectrum; media playing + collapsed; cover={} bars={})",
                        self.card_cover.is_some() as i32,
                        bars_ready as i32
                    );
                } else {
                    crate::logline!(
                        "capsule media hide reason={}",
                        self.spectrum_hide_reason()
                    );
                }
            }
            if bars_changed {
                if bars_ready {
                    let b = self.spectrum.bars();
                    crate::logline!(
                        "spectrum bars show (media playing + collapsed capsule) bars=[{:.2},{:.2},{:.2},{:.2},{:.2}]",
                        b[0],
                        b[1],
                        b[2],
                        b[3],
                        b[4]
                    );
                } else {
                    crate::logline!(
                        "spectrum bars hide reason={}",
                        self.spectrum_hide_reason()
                    );
                }
            }
        }
        if bars_ready && self.spectrum_log && now.saturating_sub(self.spectrum_log_tick) >= 250 {
            self.spectrum_log_tick = now;
            let b = self.spectrum.bars();
            let k = self.spectrum.levels_u8();
            crate::logline!(
                "spectrum log bars=[{:.2},{:.2},{:.2},{:.2},{:.2}] u8=[{},{},{},{},{}] capture=1 playing=1",
                b[0],
                b[1],
                b[2],
                b[3],
                b[4],
                k[0],
                k[1],
                k[2],
                k[3],
                k[4]
            );
        }
    }

    /// v0.5.13：媒体轮询周期（歌词热路径 100ms；其余沿用 v0.4 两档；v0.14.0 频谱快速档 250ms）。
    fn media_poll_period(&self) -> u64 {
        let card_active = self.card_active();
        let synced = self.lyric_source().map_or(false, |l| l.synced && !l.lines.is_empty());
        let playing = self
            .media_state
            .as_ref()
            .map_or(false, |s| s.status == media::PlayStatus::Playing);
        let hot = card_active && synced && playing;
        if self.lyric_trace {
            crate::logline!(
                "media poll period hot={} card_active={} synced={} playing={}",
                hot as i32,
                card_active as i32,
                synced as i32,
                playing as i32
            );
        }
        if hot {
            K_MEDIA_POLL_LYRICS_MS
        } else if !self.expanded
            && (playing || self.spectrum.audio_recent(crate::util::tick64()))
        {
            // v0.14.0：收起胶囊频谱——媒体在播 / 最近有可听音频（音乐起停后 ~0.9s 内）→ 250ms 快速轮询，
            // 让「开始/暂停 → 条出现/消失」≤ ~0.3s 跟上 SMTC；媒体会话不存在时采集未启动 → audio_recent 恒 false → 仍 2s。
            K_MEDIA_POLL_SPECTRUM_MS
        } else if self.expanded {
            K_MEDIA_POLL_EXPANDED_MS
        } else {
            K_MEDIA_POLL_COLLAPSED_MS
        }
    }

    /// v0.5.13：记录一轮时钟锚定/统计。
    ///
    /// - 每次**锚定**都打一条：
    ///   `lyric anchor mid t_prev=.. t_now=.. b=.. p=.. step_now=.. half_window=..`（v3 秒边界中点锚定）
    ///   或 `lyric anchor p=.. t=.. step=.. predicted=.. residual=.. …`（seek/长间隔/状态切换锚定）；
    /// - `--lyric-trace` 时每轮打 `lyric poll ui=.. smtc=..`（10Hz 采样，UI 位置 vs SMTC 原始位置）；
    /// - 每 1s 汇总 p50/p95/max（`ui_minus_smtc` / 锚定台阶 / 锚定余量 / 中点半窗口）→ 验收毫秒表。
    fn lyric_record_poll(&mut self, now: u64, st: &media::MediaState, out: &LyricPollOutcome) {
        if out.anchored && out.anchor_mid {
            // v3 秒边界中点锚定：b=(t_prev+t_now)/2，日志供验收核对「b 与 SMTC 跳变时刻偏差」。
            crate::logline!(
                "lyric anchor mid t_prev={:.1}ms t_now={:.1}ms b={:.1}ms p={}ms step_now={}ms residual={}ms half_window={:.1}ms ui_minus_smtc={}ms playing={}",
                out.t_prev_ms,
                out.t_now_ms,
                out.b_ms,
                out.reported_pos,
                out.anchor_step_ms,
                out.anchor_residual_ms,
                out.half_window_ms,
                out.ui_minus_smtc_ms,
                self.lyric_clock.playing as i32
            );
        } else if out.anchored {
            crate::logline!(
                "lyric anchor p={}ms t={:.1}ms step={}ms predicted={}ms residual={}ms ui_minus_smtc={}ms seek={} reset={} playing={}",
                out.reported_pos,
                out.t_ms,
                out.anchor_step_ms,
                out.predicted_pos,
                out.anchor_residual_ms,
                out.ui_minus_smtc_ms,
                out.seek as i32,
                out.reset as i32,
                self.lyric_clock.playing as i32
            );
        }
        if self.lyric_trace {
            crate::logline!(
                "lyric poll ui={}ms smtc={}ms playing={} anchored={} mid={} seek={} reset={} step={}ms ui_minus_smtc={}ms t={:.1}ms",
                out.predicted_pos,
                st.position_ms,
                self.lyric_clock.playing as i32,
                out.anchored as i32,
                out.anchor_mid as i32,
                out.seek as i32,
                out.reset as i32,
                out.anchor_step_ms,
                out.ui_minus_smtc_ms,
                out.t_ms
            );
        }
        if !(self.lyric_clock.playing || out.reset) {
            return;
        }
        self.lyric_stats.polls += 1;
        if !out.reset && !out.seek {
            self.lyric_stats.ui_minus_smtc.push(out.ui_minus_smtc_ms);
            if self.lyric_stats.ui_minus_smtc.len() > 600 {
                self.lyric_stats.ui_minus_smtc.remove(0);
            }
        }
        if out.anchored {
            self.lyric_stats.anchors += 1;
            self.lyric_stats.anchor_steps.push(out.anchor_step_ms.abs());
            if self.lyric_stats.anchor_steps.len() > 600 {
                self.lyric_stats.anchor_steps.remove(0);
            }
            self.lyric_stats.anchor_residuals.push(out.anchor_residual_ms.abs());
            if self.lyric_stats.anchor_residuals.len() > 600 {
                self.lyric_stats.anchor_residuals.remove(0);
            }
            if out.anchor_mid {
                self.lyric_stats.mid_anchors += 1;
                // 半窗口量化到整 ms（统计 p50/p95/max）。
                self.lyric_stats.half_windows.push(out.half_window_ms.round() as i64);
                if self.lyric_stats.half_windows.len() > 600 {
                    self.lyric_stats.half_windows.remove(0);
                }
            }
        }
        if out.seek {
            self.lyric_stats.seeks += 1;
        }
        let due = self.lyric_stats.last_log_tick == 0
            || now.saturating_sub(self.lyric_stats.last_log_tick) >= 1_000;
        if !due || self.lyric_stats.polls < 2 {
            return;
        }
        self.lyric_stats.last_log_tick = now;
        let p90 = |v: &[i64], p: f64| -> i64 {
            if v.is_empty() {
                0
            } else {
                let mut s = v.to_vec();
                s.sort_unstable();
                s[(((s.len() - 1) as f64) * p).round() as usize]
            }
        };
        let ui = self.lyric_stats.ui_minus_smtc.clone();
        let steps = self.lyric_stats.anchor_steps.clone();
        let residuals = self.lyric_stats.anchor_residuals.clone();
        let halves = self.lyric_stats.half_windows.clone();
        let p95 = |v: &[i64]| p90(v, 0.95);
        crate::logline!(
            "lyric clock stat ui_minus_smtc_ms p50={} p95={} min={} max={} n={} | anchor_step_ms p50={} p95={} max={} n={} | anchor_residual_ms p95={} max={} | half_window_ms p50={} p95={} max={} | anchors={} mid={} seeks={} polls={}",
            p90(&ui, 0.50),
            p95(&ui),
            ui.iter().min().copied().unwrap_or(0),
            ui.iter().max().copied().unwrap_or(0),
            ui.len(),
            p90(&steps, 0.50),
            p95(&steps),
            steps.iter().max().copied().unwrap_or(0),
            steps.len(),
            p95(&residuals),
            residuals.iter().max().copied().unwrap_or(0),
            p90(&halves, 0.50),
            p95(&halves),
            halves.iter().max().copied().unwrap_or(0),
            self.lyric_stats.anchors,
            self.lyric_stats.mid_anchors,
            self.lyric_stats.seeks,
            self.lyric_stats.polls
        );
    }

    /// v0.5 消息列表轮询（v0.6.8：轮询档位 = 消息页前台 500ms / 自动弹出后台检测 2s / 暂停）。
    ///
    /// 数据源是 v050-notify 的 `NotificationController`：
    /// - 首次进入「消息」tab（或启动即选中）→ `recent()` 非阻塞回填最近 5 条历史；
    /// - 之后 `try_take()` 拿增量 → 新通知插最前、最多保留 [`K_NOTICES_MAX`] 条；
    /// - v0.6.8：新通知还会交给自动弹出状态机（开关开 + 岛收起 → 切消息页展开，6s 后收起）。
    /// - 低完整性（Low IL）/ 未授权时两条路径都返回空（日志由 notifications.rs 限频打印，属预期）。
    /// v0.6.13：从 Settings 组装通道开关。
    fn channel_settings(&self) -> channels::ChannelSettings {
        channels::ChannelSettings {
            qq_enabled: self.settings.qq_channel_enabled,
            wechat_enabled: self.settings.wechat_channel_enabled,
            poll_fallback: self.settings.channel_poll_fallback,
        }
    }

    /// v0.6.13：独立消息通道非阻塞轮询与 ingest（后台线程做 UIA，不卡 UI）。
    /// v0.7.2：QQ 通知驱动通道 → 与系统通知同一条 ingest 路径（消息页/自动弹出/未读角标）。
    fn poll_qq_notify(&mut self, now: u64) {
        let now_ms = unix_now_ms();
        while let Some(m) = self.qq_notify.try_take() {
            let (app_name, aumid) = match m.app {
                notifications::NotifyApp::Qq => ("QQ", "QQ"),
                notifications::NotifyApp::WeChat => ("微信", "WeChat.exe"),
            };
            crate::logline!(
                "notify channel ingest app={} id={} title='{}' body='{}' launch_url={}",
                app_name,
                m.id,
                truncate(&m.title, 40),
                truncate(&m.body, 40),
                m.launch_url.is_some() as i32
            );
            let notice = notifications::Notice {
                app: app_name.to_string(),
                aumid: aumid.to_string(),
                title: m.title,
                body: m.body,
                notify_id: m.id,
                time_ms: now_ms,
                channel_row_key: None,
                launch_url: m.launch_url,
            };
            self.ingest_notices(vec![notice], now);
        }
    }

    /// v0.13.0：本地推送轮询——取回环 HTTP 服务队列里的新推送，进「消息」列表；
    /// 非 `silent` 的走与系统通知相同的 `maybe_auto_pop`（自动弹出/停留/用户接管逻辑全复用）。
    fn poll_push(&mut self, now: u64) {
        // 设置热生效兜底（apply_settings_impl 里也同步；每帧一次原子写，成本可忽略）。
        self.push_ctl.set_enabled(self.settings.push_enabled);
        let items = self.push_ctl.poll();
        if items.is_empty() {
            return;
        }
        let now_ms = unix_now_ms();
        let mut latest_pop: Option<(String, String)> = None;
        let mut inserted = 0usize;
        for item in items {
            let silent = item.silent;
            let notice = crate::push::to_notice(&item, now_ms);
            crate::logline!(
                "push ingest app='{}' title='{}' body='{}' silent={} url={}",
                item.app,
                truncate(&item.title, 60),
                truncate(&item.body, 60),
                silent as i32,
                item.url.is_some() as i32
            );
            if !silent {
                latest_pop = Some((item.app.clone(), item.title.clone()));
            }
            self.notices.insert(0, notice);
            inserted += 1;
        }
        if inserted > 0 {
            self.notices.truncate(K_NOTICES_MAX);
            if self.active_tab == media_card::PanelTab::Messages {
                self.list_scroll = 0;
            }
            self.dirty = true;
            crate::logline!(
                "notices updated new={} total={} (push)",
                inserted,
                self.notices.len()
            );
            if let Some((app, title)) = latest_pop {
                self.maybe_auto_pop(now, &app, &title);
            }
        }
    }

    // ---------------------------------------------------------- v0.22.0 多插件槽 / 动态功能区 / 溢出菜单

  /// 当前插件页对应的 SlotView（active_plugin_id 失效时回退第一个）。
    fn active_slot_view(&self) -> Option<&plugin::SlotView> {
        if let Some(id) = self.active_plugin_id.as_deref() {
            if let Some(v) = self.plugin_slots.iter().find(|v| v.id == id) {
                return Some(v);
            }
        }
        self.plugin_slots.first()
    }

    /// v0.26.0：剪贴板增强区的行布局（显示在剪贴板列表最前）：`(view_idx, None)` = 该增强的区段头，
    /// `(view_idx, Some(block_idx))` = 该增强的第 block 个块（components 在前 + rows 在后）。
    /// 多增强或首块为富组件时画区段头（标题 + 「扩展」）；纯文本单增强也保留标题，保证来源清晰。
    fn clip_ext_entries(&self) -> Vec<(usize, Option<usize>)> {
        let mut out = Vec::new();
        for (vi, v) in self.clipboard_ext.iter().enumerate() {
            out.push((vi, None));
            for b in 0..v.block_count() {
                out.push((vi, Some(b)));
            }
        }
        out
    }

    /// v0.26.1：剪贴板页标题行右上角的扩展入口（矩形 + 文案）。关闭时显示增强标题（如「剪贴板统计」），
    /// 打开后显示「返回剪贴板」；多增强时「扩展 N」。仅非紧凑档（标题可见）& 确实有增强时存在。
    fn clipboard_ext_action(&self, layout: &media_card::ListLayout) -> Option<(media_card::Rect, String)> {
        if self.active_tab != media_card::PanelTab::Clipboard
            || self.clipboard_ext.is_empty()
            || layout.title.width() < 150.0
            || layout.title.height() < 8.0
        {
            return None;
        }
        let label = if self.clipboard_ext_open {
            "返回剪贴板".to_string()
        } else if self.clipboard_ext.len() == 1 {
            let t: String = self.clipboard_ext[0].title.trim().chars().take(8).collect();
            if t.is_empty() { "扩展".to_string() } else { t }
        } else {
            format!("扩展 {}", self.clipboard_ext.len())
        };
        let w = ((label.chars().count() as f32) * 14.0 + 24.0).clamp(64.0, 150.0);
        let title = layout.title;
        Some((
            media_card::Rect::new(title.right - w, title.top - 3.0, title.right, title.bottom + 1.0),
            label,
        ))
    }

    /// v0.26.1：打开/关闭剪贴板扩展视图（标题行右上角入口）：回顶、清 hover/pressed、自适应高度动画。
    fn set_clipboard_ext_open(&mut self, open: bool) {
        if self.clipboard_ext_open == open {
            return;
        }
        self.clipboard_ext_open = open;
        if open {
            // 打开入口时顺手让增强插件刷新一次（activate；旧版兼容示例的重复 notify 会被抑制）。
            let n = crate::plugin::activate_enhancements("clipboard");
            if n > 0 {
                crate::logline!("clipboard ext entry: enhancements activated n={}", n);
            }
        }
        self.list_scroll = 0;
        self.list_hover = media_card::ListHover::None;
        self.list_pressed = None;
        let old_h = self.adaptive_h;
        let changed = self.refresh_adaptive_height();
        let new_h = self.adaptive_h;
        if changed && self.panel_active() && !self.animating {
            if old_h != new_h {
                self.start_tab_resize_anim(old_h, new_h);
            } else {
                self.apply_layout(self.progress.value);
            }
            self.clamp_list_scroll();
        }
        self.dirty = true;
        crate::logline!(
            "clipboard ext view open={} rows={} (entry at title top-right)",
            open as i32,
            if open { self.clip_ext_entries().len() } else { self.clipboard.len() }
        );
        if !self.animating {
            self.render();
        }
    }

      /// v0.26.0：SlotView 第 idx 个块 → ListRow（Plugins 页与剪贴板增强区共用）。
      /// v0.26.4：块顺序 = 卡片行（每行 2 张）→ 富组件 → 文本行；卡片行返回 `PluginTiles`。
      fn slot_block_row<'a>(slot: &'a plugin::SlotView, idx: usize) -> Option<media_card::ListRow<'a>> {
          let grid = slot.tile_row_count();
          if idx < grid {
              let a = idx * 2;
              let b = (a + 2).min(slot.tiles.len());
              return Some(media_card::ListRow {
                  kind: media_card::ListRowKind::PluginTiles,
                  tiles: &slot.tiles[a..b],
                  ..Default::default()
              });
          }
          let idx = idx - grid;
          let nc = slot.components.len();
        if idx < nc {
            Some(match &slot.components[idx] {
                plugin::ViewComponent::Button { label, title, detail, primary, disabled, .. } => {
                    media_card::ListRow {
                        kind: media_card::ListRowKind::PluginButton,
                        primary: title,
                        secondary: detail,
                        chip: label,
                        disabled: *disabled,
                        primary_style: *primary,
                        ..Default::default()
                    }
                }
                plugin::ViewComponent::Input { label, value, placeholder, .. } => {
                    media_card::ListRow {
                        kind: media_card::ListRowKind::PluginInput,
                        primary: label,
                        value,
                        placeholder,
                        ..Default::default()
                    }
                }
                plugin::ViewComponent::Chart { title, data, .. } => {
                    media_card::ListRow {
                        kind: media_card::ListRowKind::PluginChart,
                        primary: title,
                        chart: Some(data),
                        ..Default::default()
                    }
                }
                plugin::ViewComponent::Link { label, title, detail, .. } => {
                    media_card::ListRow {
                        kind: media_card::ListRowKind::PluginLink,
                        primary: title,
                        secondary: detail,
                        chip: label,
                        ..Default::default()
                    }
                }
            })
        } else {
            let row = slot.rows.get(idx - nc)?;
            Some(media_card::ListRow {
                kind: media_card::ListRowKind::Notice,
                app: &row.app,
                primary: &row.title,
                secondary: &row.detail,
                time: &row.badge,
                done: true, // 不画未读圆点
                ..Default::default()
            })
        }
    }

  /// 当前页在 `self.tabs` 全量顺序中的下标（内置按 active_tab；插件按 active_plugin_id）。
  fn selected_tab_index(&self) -> Option<usize> {
      self.tabs.iter().position(|e| match e.plugin_id.as_deref() {
          Some(id) => {
              self.active_tab == media_card::PanelTab::Plugins
                  && self.active_plugin_id.as_deref() == Some(id)
          }
          None => builtin_tab_for_token(&e.token) == Some(self.active_tab),
      })
  }

  /// 「…」菜单当前隐藏的 tab（全量下标, 标签）。只有 has_more 时非空。
  fn more_menu_hidden(&self) -> Vec<(usize, String)> {
      let Some(layout) = self.panel_layout_dip() else { return Vec::new() };
      if !layout.bar.has_more {
          return Vec::new();
      }
      self.tabs
          .iter()
          .enumerate()
          .skip(layout.bar.tab_count)
          .map(|(i, e)| (i, e.label.clone()))
          .collect()
  }

  /// v0.22.0：按当前 tabs 的 PNG 图标路径/主题适配/文件 mtime 同步图标缓存（只重解码变化项）。
  fn sync_slot_icons(&mut self) {
        let mut want: Vec<(String, String, Option<std::path::PathBuf>, bool)> = Vec::new();
        for e in &self.tabs {
            let Some(id) = e.plugin_id.as_deref() else { continue };
            if let Some(g) = e.slot_glyph.as_deref() {
                crate::logline!("plugin slot glyph id={} glyph={} (built-in monochrome line icon)", id, g);
            }
            if let Some(p) = &e.slot_icon_path {
              let meta = std::fs::metadata(p).ok();
              let mtime = meta
                  .as_ref()
                  .and_then(|m| m.modified().ok())
                  .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                  .map(|d| d.as_nanos())
                  .unwrap_or(0);
              let len = meta.as_ref().map(|m| m.len()).unwrap_or(0);
              let key = format!("{}|{}|{}|{}", p.display(), e.icon_adapt as i32, mtime, len);
              want.push((id.to_string(), key, Some(p.clone()), e.icon_adapt));
          } else {
              want.push((id.to_string(), format!("none|{}", e.icon_adapt as i32), None, e.icon_adapt));
          }
      }
      let ids: std::collections::HashSet<&str> = want.iter().map(|(id, ..)| id.as_str()).collect();
      self.slot_icons.retain(|id, _| ids.contains(id.as_str()));
      for (id, key, path, adapt) in want {
          if self.slot_icons.get(&id).map(|c| c.key == key).unwrap_or(false) {
              continue;
          }
          self.slot_icon_gen = self.slot_icon_gen.wrapping_add(1);
          let gen = self.slot_icon_gen;
          let mut bitmap = None;
          if let Some(p) = path {
              match crate::plugin_icons::load_icon_file(&p, adapt) {
                  Ok(loaded) => {
                      crate::logline!(
                          "plugin icon loaded id={} path='{}' px={}x{} adapt={} luma={:.3}",
                          id,
                          p.display(),
                          loaded.bitmap.width,
                          loaded.bitmap.height,
                          loaded.adapted as i32,
                          loaded.luma
                      );
                      bitmap = Some(std::sync::Arc::new(loaded.bitmap));
                  }
                  Err(e) => {
                      crate::logline!(
                          "plugin icon fallback id={} path='{}' adapt={} err='{}'",
                          id,
                          p.display(),
                          adapt as i32,
                          truncate(&e, 100)
                      );
                  }
              }
          }
          self.slot_icons.insert(id, SlotIconCache { key, gen, bitmap });
      }
  }

  /// v0.22.0：同步功能区顺序/插件视图/图标；顺序或插件集合/内容变化时重绘、必要时自适应高度/补位。
    fn sync_plugin_tabs(&mut self) {
        let new_tabs = crate::plugin::ordered_tabs();
        let new_slots = crate::plugin::slot_plugins();
        // v0.26.0：剪贴板增强插件（`enhances: "clipboard"`）不占 tab，视图并入剪贴板页。
        let new_ext = crate::plugin::enhancement_views("clipboard");
        if new_tabs == self.tabs && new_slots == self.plugin_slots && new_ext == self.clipboard_ext {
            return;
        }
        let ext_changed = new_ext != self.clipboard_ext;
        let old_ext_total: usize = self.clipboard_ext.iter().map(|v| 1 + v.block_count()).sum();
      let old_active_tab = self.active_tab;
      let old_active_plugin = self.active_plugin_id.clone();
      let old_plugin_index = old_active_plugin
          .as_deref()
          .and_then(|id| self.plugin_slots.iter().position(|v| v.id == id))
          .or_else(|| {
              if old_active_tab == media_card::PanelTab::Plugins && !self.plugin_slots.is_empty() {
                  Some(0)
              } else {
                  None
              }
          });
      let old_tab_index = self.selected_tab_index();
      let old_rows = self.active_slot_view().map(|s| s.rows.len()).unwrap_or(0);
        self.tabs = new_tabs;
        self.plugin_slots = new_slots;
        self.clipboard_ext = new_ext;
        let new_ext_total: usize = self.clipboard_ext.iter().map(|v| 1 + v.block_count()).sum();
      self.sync_slot_icons();
      let mut fallback = String::new();
        if self.active_tab == media_card::PanelTab::Plugins {
          if self.plugin_slots.is_empty() {
              let idx = old_tab_index.unwrap_or(0).min(self.tabs.len().saturating_sub(1));
              let target = self
                  .tabs
                  .get(idx)
                  .and_then(|e| builtin_tab_for_token(&e.token))
                  .unwrap_or(media_card::PanelTab::Media);
              self.active_plugin_id = None;
              self.active_tab = target;
              fallback = format!("no plugin tabs -> fallback to {}", target.label());
          } else if self
              .active_plugin_id
              .as_deref()
              .and_then(|id| self.plugin_slots.iter().position(|v| v.id == id))
              .is_none()
          {
              let k = old_plugin_index.unwrap_or(0).min(self.plugin_slots.len() - 1);
              let id = self.plugin_slots[k].id.clone();
              self.active_plugin_id = Some(id.clone());
              let _ = crate::plugin::activate_slot(&id);
              fallback = format!("active plugin missing -> fallback to {}", id);
          }
      } else if self
          .active_plugin_id
          .as_deref()
          .and_then(|id| self.plugin_slots.iter().position(|v| v.id == id))
          .is_none()
      {
          self.active_plugin_id = self.plugin_slots.first().map(|s| s.id.clone());
      }
      let new_rows = self.active_slot_view().map(|s| s.rows.len()).unwrap_or(0);
      let plugin_changed = old_active_plugin != self.active_plugin_id;
      if self.active_tab == media_card::PanelTab::Plugins {
          if plugin_changed || old_rows != new_rows {
              self.list_scroll = 0;
              self.list_hover = media_card::ListHover::None;
              self.list_pressed = None;
          }
          let old_h = self.adaptive_h;
          let changed = self.refresh_adaptive_height();
          if changed && self.panel_active() && !self.animating {
              let new_h = self.adaptive_h;
              if old_h != new_h {
                  self.start_tab_resize_anim(old_h, new_h);
              } else {
                  self.apply_layout(self.progress.value);
              }
              self.clamp_list_scroll();
            }
        }
          // v0.26.0：剪贴板增强区变化 → 行数/高度同步；行数变了就回到顶部（避免滚到错位条目）。
          if ext_changed {
              let was_open = self.clipboard_ext_open;
              if self.clipboard_ext.is_empty() {
                  // 增强插件被禁用/移除 → 扩展视图自动退回剪贴板历史。
                  self.clipboard_ext_open = false;
                  if was_open {
                      crate::logline!("clipboard ext view open=0 (auto: extensions empty)");
                  }
              }
              crate::logline!(
                "plugin extensions updated target=clipboard views={} rows={} -> {} active_tab={}",
                self.clipboard_ext.len(),
                old_ext_total,
                new_ext_total,
                self.active_tab.label()
              );
              if self.active_tab == media_card::PanelTab::Clipboard {
                  // 仅当扩展视图正在/刚在显示时才因行数变化回顶；纯历史视图不受 ext 行数影响。
                  if old_ext_total != new_ext_total && (self.clipboard_ext_open || was_open) {
                      self.list_scroll = 0;
                    self.list_hover = media_card::ListHover::None;
                    self.list_pressed = None;
                }
                let old_h = self.adaptive_h;
                let changed = self.refresh_adaptive_height();
                if changed && self.panel_active() && !self.animating {
                    let new_h = self.adaptive_h;
                    if old_h != new_h {
                        self.start_tab_resize_anim(old_h, new_h);
                    } else {
                        self.apply_layout(self.progress.value);
                    }
                    self.clamp_list_scroll();
                }
            }
        }
        self.dirty = true;
      let mounted = self.active_slot_view().map(|s| s.id.clone()).unwrap_or_default();
      let custom = self.active_slot_view().map(|s| s.custom).unwrap_or(false);
      crate::logline!(
          "plugin tabs updated mounted='{}' tabs={} plugins={} rows {} -> {} custom={} active_tab={} active_plugin={:?} {}",
          mounted,
          self.tabs.len(),
          self.plugin_slots.len(),
          old_rows,
          new_rows,
          custom as i32,
          self.active_tab.label(),
          self.active_plugin_id,
          fallback
      );
  }

  /// 验收/测试选择器 → 全量 tabs 下标：内置名 / plugin / plugin:<id> / plugin:<N> / builtin:* / token / label。
  fn resolve_tab_selector(&self, sel: &str) -> Option<usize> {
      let s = sel.trim();
      let low = s.to_ascii_lowercase();
      let builtin = |token: &str| self.tabs.iter().position(|e| e.token == token);
      match low.as_str() {
          "messages" | "message" | "msg" => builtin("builtin:messages"),
          "todo" => builtin("builtin:todo"),
          "media" => builtin("builtin:media"),
          "clipboard" | "clip" | "file" | "files" => builtin("builtin:clipboard"),
          "plugin" | "plugins" | "slot" => self.tabs.iter().position(|e| e.plugin_id.is_some()),
          _ => {
              if let Some(rest) = s.strip_prefix("plugin:") {
                  if let Ok(n) = rest.parse::<usize>() {
                      self.tabs
                          .iter()
                          .enumerate()
                          .filter(|(_, e)| e.plugin_id.is_some())
                          .nth(n)
                          .map(|(i, _)| i)
                  } else {
                      self.tabs.iter().position(|e| e.plugin_id.as_deref() == Some(rest))
                  }
              } else if s.starts_with("builtin:") {
                  builtin(s)
              } else {
                  self.tabs.iter().position(|e| e.token == s || e.label == s)
              }
          }
      }
  }

  /// v0.22.0：切到全量 tabs 第 i 项（可见槽 idx=全量下标；隐藏项由「…」菜单调用，idx 可 >= tab_count）。
  fn activate_tab_index(&mut self, i: usize) {
      let Some(entry) = self.tabs.get(i).cloned() else { return };
      let label = entry.label.clone();
      let is_plugin = entry.plugin_id.is_some();
      let target_tab = builtin_tab_for_token(&entry.token).unwrap_or(media_card::PanelTab::Plugins);
      if is_plugin {
          let id = entry.plugin_id.clone().unwrap_or_default();
          let same = self.active_tab == media_card::PanelTab::Plugins
              && self.active_plugin_id.as_deref() == Some(id.as_str());
          if same {
              match crate::plugin::activate_slot(&id) {
                  Ok(()) => crate::logline!("plugin slot re-activate id={}", id),
                  Err(e) => crate::logline!("plugin activate failed id={} err='{}'", id, truncate(&e, 80)),
              }
              return;
          }
          self.active_plugin_id = Some(id);
      }
        if !is_plugin && self.active_tab == target_tab {
            if target_tab == media_card::PanelTab::Clipboard {
                // 再次点击剪贴板 tab：若正打开扩展视图 → 先退回剪贴板历史。
                if self.clipboard_ext_open {
                    self.set_clipboard_ext_open(false);
                }
                let n = crate::plugin::activate_enhancements("clipboard");
                if n > 0 {
                    crate::logline!("clipboard re-open: enhancements activated n={}", n);
                }
            }
            return;
        }
        let prev_tab = self.active_tab;
        let old_h = self.adaptive_h;
        // v0.26.1：切页默认回到剪贴板历史视图（右上角入口重新打开统计）；不在其它 tab 保留扩展态。
        self.clipboard_ext_open = false;
        self.active_tab = target_tab;
        if target_tab == media_card::PanelTab::Clipboard {
            // v0.26.0：切到剪贴板页（或重新点击）→ 给显式增强插件发 activate（刷新内嵌统计 view）。
            let n = crate::plugin::activate_enhancements("clipboard");
            if n > 0 {
                crate::logline!("clipboard opened: enhancements activated n={}", n);
            }
        }
      if self.list_scroll != 0 {
          crate::logline!("list scroll reset (tab switch) {} -> 0", self.list_scroll);
      }
      self.list_scroll = 0;
      self.list_hover = media_card::ListHover::None;
      self.list_pressed = None;
      if target_tab == media_card::PanelTab::Messages {
          self.notice_poll_tick = 0;
          self.try_fill_notices_recent();
      }
      if let Some(id) = self.tabs.get(i).and_then(|e| e.plugin_id.clone()) {
          match crate::plugin::activate_slot(&id) {
              Ok(()) => crate::logline!("plugin slot opened id={}", id),
              Err(e) => crate::logline!("plugin activate failed id={} err='{}'", id, truncate(&e, 80)),
          }
      }
        let adaptive_changed = self.refresh_adaptive_height();
        let new_h = self.adaptive_h;
        let was_stable = self.panel_active();
        // v0.26.2：切 tab 高度过渡动画进行中再次切页（过渡期也可点）→ 从当前插值高度平滑重定向，
        // 不在动画结束时瞬跳。
        let resize_cur_h = if self.animating && self.expanded {
            self.resize_anim
                .as_ref()
                .map(|ra| tab_resize_panel_h_css(ra.from_h_css, ra.to_h_css, ra.spring.value).round() as i32)
        } else {
            None
        };
        if let Some(cur_h) = resize_cur_h {
            if cur_h != new_h {
                self.start_tab_resize_anim(cur_h, new_h);
                crate::logline!(
                    "panel tab resize retarget {} -> {} cur_h={} -> new_h={}",
                    prev_tab.label(),
                    label,
                    cur_h,
                    new_h
                );
            } else {
                self.resize_anim = None;
                self.animating = false;
                self.apply_layout(self.progress.value);
                self.clamp_list_scroll();
            }
        } else if adaptive_changed && was_stable && old_h != new_h {
            self.start_tab_resize_anim(old_h, new_h);
          crate::logline!(
              "panel tab height anim {} -> {} old_h={} new_h={} delta={} (v0.15.0)",
              prev_tab.label(),
              label,
              old_h,
              new_h,
              new_h - old_h
          );
      } else if adaptive_changed && was_stable {
          self.apply_layout(self.progress.value);
          self.clamp_list_scroll();
      }
      self.dirty = true;
      if self.reset_armed_until != 0 {
          self.reset_armed_until = 0;
      }
      crate::logline!("panel tab -> {} (idx={})", label, i);
      if !self.animating {
          self.render();
      }
  }

  /// v0.22.0：点「…」→ 原生弹出菜单列出所有隐藏 tab（内置 + 插件），选中即切页。
  fn open_more_menu(&mut self) {
      let Some(layout) = self.panel_layout_dip() else { return };
      if !layout.bar.has_more {
          return;
      }
      let hidden = self.more_menu_hidden();
      if hidden.is_empty() {
          return;
      }
      let items: Vec<String> = hidden.iter().map(|(_, l)| l.clone()).collect();
      let sc = self.scale.max(0.01);
      let mut wr = RECT::default();
      let _ = unsafe { GetWindowRect(self.hwnd, &mut wr) };
      let x = wr.left + self.panel_x + (layout.bar.more.left * sc).round() as i32;
      let y = wr.top + self.panel_y + (layout.bar.more.bottom * sc).round() as i32 + 2;
      self.menu_open = true;
      let picked = crate::tray::show_items_menu(self.hwnd, x, y, &items);
      self.menu_open = false;
      crate::logline!(
          "bar more menu items={} picked={:?} at=({},{})",
          items.len(),
          picked,
          x,
          y
      );
      if let Some(k) = picked {
          if let Some((full_idx, _)) = hidden.get(k) {
              let idx = *full_idx;
              self.activate_tab_index(idx);
          }
      }
      self.dirty = true;
      if !self.animating {
          self.render();
      }
  }

  /// v0.22.0 验收钩子：模拟「…」菜单选择（不弹阻塞菜单，但走同一 hidden 列表 + activate_tab_index）。
  fn run_test_more_pick(&mut self, token: &str) {
      let hidden = self.more_menu_hidden();
      let labels: Vec<String> = hidden.iter().map(|(_, l)| l.clone()).collect();
      crate::logline!(
          "test hook: more menu hidden={} items={:?} pick='{}'",
          hidden.len(),
          labels,
          token
      );
      let hit = hidden.iter().find(|(i, l)| {
          self.tabs
              .get(*i)
              .map(|e| {
                  e.token == token
                      || e.label == token
                      || e.plugin_id.as_deref() == Some(token)
                      || l == token
              })
              .unwrap_or(false)
      });
      match hit {
          Some((full_idx, _)) => {
              let idx = *full_idx;
              crate::logline!("test hook: more pick token='{}' idx={}", token, idx);
              self.activate_tab_index(idx);
          }
          None => crate::logline!("test hook: more pick token='{}' not-found", token),
      }
  }

  /// v0.18.0：外接插件通知轮询——`plugin::pump()` 取回插件 stdout 的 `notify`；进「消息」列表，
    /// 非 silent 走与推送/系统通知相同的 `maybe_auto_pop`。`aumid` 用 push 哨兵 → 点击 URL 复用既有逻辑。
    /// v0.21.0：同 tick 同步功能区插件槽（`slot_plugin()` 变化 → 插件原生页重绘/重排）。
    fn poll_plugins(&mut self, now: u64) {
        let evs = crate::plugin::pump();
        let now_ms = unix_now_ms();
        let mut latest_pop: Option<(String, String)> = None;
        let mut inserted = 0usize;
        for ev in evs {
            let item = crate::push::PushItem {
                app: ev.app,
                title: ev.title,
                body: ev.body,
                url: ev.url,
                silent: ev.silent,
            };
            let notice = crate::push::to_notice(&item, now_ms);
            crate::logline!(
                "plugin notify id={} app='{}' title='{}' silent={} url={}",
                ev.plugin_id,
                truncate(&item.app, 40),
                truncate(&item.title, 60),
                item.silent as i32,
                item.url.is_some() as i32
            );
            if !item.silent {
                latest_pop = Some((item.app.clone(), item.title.clone()));
            }
            self.notices.insert(0, notice);
            inserted += 1;
        }
        if inserted > 0 {
            self.notices.truncate(K_NOTICES_MAX);
            if self.active_tab == media_card::PanelTab::Messages {
                self.list_scroll = 0;
            }
            self.dirty = true;
            crate::logline!(
                "notices updated new={} total={} (plugin)",
                inserted,
                self.notices.len()
            );
            if let Some((app, title)) = latest_pop {
                self.maybe_auto_pop(now, &app, &title);
            }
        }
        // v0.22.0：同步功能区顺序/插件视图/图标（view/status/开关/退出/安装/排序/图标适配）。
        self.sync_plugin_tabs();
    }

    fn poll_channels(&mut self, now: u64) {
        self.channels
            .set_island_visible(self.island_visible_for_polling());
        let msgs = self.channels.poll();
        if msgs.is_empty() {
            return;
        }
        let now_ms = unix_now_ms();
        let batch: Vec<notifications::Notice> =
            msgs.iter().map(|m| m.to_notice(now_ms)).collect();
        self.ingest_channel_notices(batch, now, now_ms);
    }

    /// 通道消息 ingest：与系统通知按 `app+title ±10s` 去重。
    /// - 已有系统通知同 key → 丢弃通道消息（系统优先；系统 body 空则补全）；
    /// - 已有通道消息同 key → 只更新 body/time，不重复插；
    /// - 否则插入并触发自动弹出。
    fn ingest_channel_notices(
        &mut self,
        batch: Vec<notifications::Notice>,
        now: u64,
        now_ms: u64,
    ) {
        let mut inserted = 0usize;
        let mut latest: Option<notifications::Notice> = None;
        for notice in batch {
            // v0.13.0：推送行不参与通道去重匹配——推送可自定义 app/title，不应吞掉真实 QQ/微信消息。
            let existing = self.notices.iter().position(|n| {
                !crate::push::is_push_notice(n)
                    && channels::same_key(&n.app, &n.title, &notice.app, &notice.title)
                    && channels::within_dedupe_window(n.time_ms, notice.time_ms)
            });
            if existing.is_none() {
                // 无同 key（正常新消息）——不打印扫描明细，避免生产日志噪声。
            }
            if let Some(idx) = existing {
                let is_system = self.notices[idx].channel_row_key.is_none();
                if is_system {
                    crate::logline!(
                        "channel dedupe skip (system wins) app='{}' title='{}' existing_id={}",
                        notice.app,
                        truncate(&notice.title, 60),
                        self.notices[idx].notify_id
                    );
                    if self.notices[idx].body.trim().is_empty() && !notice.body.trim().is_empty() {
                        let body = notice.body.clone();
                        self.notices[idx].body = body;
                        self.dirty = true;
                    }
                } else {
                    let body = notice.body.clone();
                    let time = notice.time_ms;
                    if self.notices[idx].body != body {
                        self.notices[idx].body = body;
                        self.notices[idx].time_ms = time;
                        self.dirty = true;
                        crate::logline!(
                            "channel dedupe update app='{}' title='{}'",
                            notice.app,
                            truncate(&notice.title, 60)
                        );
                    }
                }
                continue;
            }
            crate::logline!(
                "channel ingest app='{}' title='{}' body='{}' row_key='{}'",
                notice.app,
                truncate(&notice.title, 60),
                truncate(&notice.body, 60),
                truncate(notice.channel_row_key.as_deref().unwrap_or(""), 60)
            );
            latest = Some(notice.clone());
            self.notices.insert(0, notice);
            inserted += 1;
        }
        if inserted > 0 {
            self.notices.truncate(K_NOTICES_MAX);
            if self.active_tab == media_card::PanelTab::Messages {
                self.list_scroll = 0;
            }
            self.dirty = true;
            crate::logline!("notices updated new={} total={} (channel)", inserted, self.notices.len());
            if let Some(latest) = latest {
                self.maybe_auto_pop(now, &latest.app, &latest.title);
            }
        }
        let _ = now_ms;
    }

    fn poll_notices(&mut self, now: u64) {
        // 1) worker 轮询档位（每帧决策；变化才下发。纯整数运算，零 WinRT）。
        let foreground = self.panel_active() && self.active_tab == media_card::PanelTab::Messages;
        let bg_ok = self.notice_background_ok();
        let bg_interval = self
            .test_notify_bg_ms
            .unwrap_or(notify_pop::K_AUTO_POP_POLL_MS);
        let interval = notify_pop::poll_interval_ms(
            foreground,
            self.settings.auto_pop_notifications,
            bg_ok,
            bg_interval,
        );
        if self.notice_poll_interval != interval {
            self.notice_poll_interval = interval;
            self.notice_ctl.set_poll_interval_ms(interval);
            crate::logline!(
                "notices poll interval={:?}ms (foreground={} bg_ok={} autoPop={} bgOverride={})",
                interval,
                foreground as i32,
                bg_ok as i32,
                self.settings.auto_pop_notifications as i32,
                self.test_notify_bg_ms.map(|v| v as i64).unwrap_or(-1)
            );
        }
        // 2) UI 侧取增量节拍：自动弹出开启时 250ms（e2e 检测延迟 ≈ 后台间隔 + ≤250ms）；否则 1s。
        let period = if self.settings.auto_pop_notifications {
            notify_pop::K_NOTICE_POLL_ACTIVE_MS
        } else {
            notify_pop::K_NOTICE_POLL_IDLE_MS
        };
        if self.notice_poll_tick != 0 && now.saturating_sub(self.notice_poll_tick) < period {
            return;
        }
        self.notice_poll_tick = now;
        // 3) 历史回填（首次进入消息 tab）。
        self.try_fill_notices_recent();
        // 4) 增量 → 统一 ingest（真实通知 / 假通知注入共用）。
        let Some(batch) = self.notice_ctl.try_take() else {
            return;
        };
        self.ingest_notices(batch, now);
    }

    /// 增量统一入口（真实通知 / `--test-notify-inject` 假通知共用）：
    /// 插到列表最前 + 裁剪 + 触发自动弹出。
    fn ingest_notices(&mut self, batch: Vec<notifications::Notice>, now: u64) {
        if batch.is_empty() {
            return;
        }
        let n = batch.len();
        // 最新一条（到达顺序里最后一条）用于日志/触发决策。
        let latest = batch.last().cloned();
        for notice in batch.into_iter().rev() {
            // v0.6.13：系统通知优先——同 app+title ±10s 内已有「通道消息」→ 原地替换（保持一条）。
            if let Some(pos) = self.notices.iter().position(|n| {
                n.channel_row_key.is_some()
                    && channels::same_key(&n.app, &n.title, &notice.app, &notice.title)
                    && channels::within_dedupe_window(n.time_ms, notice.time_ms)
            }) {
                let old = self.notices.remove(pos);
                crate::logline!(
                    "channel dedupe merge (system replace) app='{}' title='{}' channel_row='{}'",
                    notice.app,
                    truncate(&notice.title, 60),
                    truncate(old.channel_row_key.as_deref().unwrap_or(""), 60)
                );
            }
            self.notices.insert(0, notice);
        }
        self.notices.truncate(K_NOTICES_MAX);
        if self.active_tab == media_card::PanelTab::Messages {
            self.list_scroll = 0;
        }
        self.dirty = true;
        crate::logline!("notices updated new={} total={}", n, self.notices.len());
        if let Some(latest) = latest {
            self.maybe_auto_pop(now, &latest.app, &latest.title);
        }
    }

    /// 自动弹出决策（开关开 + 岛收起稳定 + 可见 → 切消息 tab + 走现有展开动画）。
    fn maybe_auto_pop(&mut self, now: u64, app: &str, title: &str) {
        let facts = self.auto_pop_facts();
        let prev_tab = self.active_tab;
        // v0.6.9：停留时长来自设置（1–10s；**只对本次弹出生效**）。
        let stay_ms = (self.settings.auto_pop_secs.clamp(1, 10) as u64) * 1000;
        match self
            .auto_pop
            .try_start_with_stay(now, &facts, prev_tab, stay_ms)
        {
            notify_pop::Start::Popped { prev_tab } => {
                // 动作延到下一帧帧首执行（见 `auto_pop_open_pending` 注释）：避免同帧末尾
                // `animating && !size_moving` 把刚启动的展开动画误判为已结束。
                self.auto_pop_last_stay_ms = stay_ms;
                self.auto_pop_open_pending =
                    Some((app.to_string(), title.to_string(), prev_tab, stay_ms));
            }
            notify_pop::Start::Skipped(reason) => {
                crate::logline!(
                    "auto-pop skip reason={} app='{app}' title='{title}'",
                    reason.reason()
                );
            }
            notify_pop::Start::AlreadyPopping => {
                crate::logline!(
                    "auto-pop merge app='{app}' title='{title}' (只弹一次，deadline 不重置)"
                );
            }
        }
    }

    /// 组装自动弹出状态机事实（纯字段读取）。
    fn auto_pop_facts(&self) -> notify_pop::Facts {
        notify_pop::Facts {
            enabled: self.settings.auto_pop_notifications,
            visible: self.island_visible_for_polling(),
            expanded: self.expanded,
            animating: self.animating,
            tucked: self.tucked,
            tucked_line: self.tucked && !self.tuck_out,
            preview: self.preview.is_some(),
            input_open: self.input_open,
            dragging: self.drag.active,
            pressing: self.pressing,
            menu_open: self.menu_open,
        }
    }

    /// 后台检测条件：岛**收起稳定**（非展开/非 tuck/非动画/无预览）且可见。
    /// 已展开时不会自动弹出；用户在看岛时不需要额外后台轮询（省 CPU）。
    fn notice_background_ok(&self) -> bool {
        !self.expanded
            && !self.animating
            && !self.tucked
            && self.tuck_anim.is_none()
            && self.preview.is_none()
            && self.island_visible_for_polling()
    }

    /// 岛「可见」判定（自动弹出后台轮询用）：
    /// - `IsWindowVisible` / `IsIconic` 覆盖隐藏/最小化；
    /// - 锁屏启发式：锁屏后默认桌面没有前台窗口 → `GetForegroundWindow()==NULL`（无新 Cargo feature，
    ///   近似判断，仅用于暂停后台轮询；恢复后新通知会被下一次轮询补上）。
    fn island_visible_for_polling(&self) -> bool {
        let win_visible =
            unsafe { IsWindowVisible(self.hwnd).as_bool() && !IsIconic(self.hwnd).as_bool() };
        win_visible && !desktop_locked_heuristic()
    }

    /// v0.6.8：自动弹出状态机每帧推进（6s 到点收起；用户接管则取消；收完后恢复 tab）。
    fn tick_auto_pop(&mut self, now: u64) {
        // v0.23.2：自动弹出的展开动作延到下一帧帧首执行（auto_pop_open_pending）；本帧末尾
        // auto_pop 已处于 Popping 但 expanded 仍是 false，旧逻辑会误判成「用户自己收起」→
        // 状态被打回 Idle → 到了停留时间也不收起，岛永远停在展开态（看似永不贴边）。
        if !auto_pop_tick_allowed(self.auto_pop_open_pending.is_some()) {
            return;
        }
        if !self.auto_pop.is_popping() {
            return;
        }
        let takeover = self.cursor_inside
            || self.pressing
            || self.drag.active
            || self.input_open
            || self.card_progress_drag.is_some()
            || self.card_volume_drag.is_some()
            || self.menu_open;
        match self
            .auto_pop
            .tick(now, takeover, self.expanded, self.animating)
        {
            notify_pop::Tick::Nothing => {}
            notify_pop::Tick::AutoCollapse => {
                let reason = if self.auto_pop_disabled_during {
                    "disabled"
                } else {
                    "timeout"
                };
                crate::logline!(
                    "auto-pop close (stay_ms={} reason={}) -> 帧首启动收起动画",
                    self.auto_pop_last_stay_ms,
                    reason
                );
                self.auto_pop_collapse_pending = true;
            }
            notify_pop::Tick::RestoreTab { tab } => {
                self.active_tab = tab;
                self.auto_pop_disabled_during = false;
                self.dirty = true;
                crate::logline!("auto-pop restore tab={} (弹出前 tab 已恢复)", tab.label());
            }
            notify_pop::Tick::Cancelled => {
                self.auto_pop_disabled_during = false;
                crate::logline!(
                    "auto-pop cancel reason=user-takeover (取消自动收起，不改 tab/展开)"
                );
            }
            notify_pop::Tick::UserCollapsed => {
                self.auto_pop_disabled_during = false;
                crate::logline!("auto-pop cancel reason=user-collapsed (用户自己收起，不强制恢复 tab)");
            }
        }
    }

    /// v0.6.9：取点击跳转的结果（后台线程回传）——成功才收起岛；失败保持展开 + 日志。
    fn poll_jump_result(&mut self) {
        let Some(res) = self.jump_ctl.try_take() else { return };
        if res.ok {
            crate::logline!(
                "notice jump done strategy={} evidence={} partial={} elapsed_ms={} -> 帧首收起岛",
                res.strategy,
                res.evidence,
                res.partial as i32,
                res.elapsed_ms
            );
            // v0.6.12：收起已在点击时立即触发（见 activate_list_hit），这里只写日志。
            // （失败也保持已收起，不自动重新展开——速度优先。）
            self.jump_collapse_pending = false;
        } else {
            crate::logline!(
                "notice jump failed strategy={} evidence={} partial={} reason='{}' elapsed_ms={} (keep island expanded)",
                res.strategy,
                res.evidence,
                res.partial as i32,
                res.reason,
                res.elapsed_ms
            );
            // lead：失败不要收起岛（用户还能看消息）；提示机制可选，当前只用日志。
        }
    }

    /// v0.6.8 验收钩子：`--dump-at` 到点 dump（多点；全部拍完才退出）。
    fn poll_dump_at(&mut self, now: u64) {
        if self.dump_at.is_empty() {
            return;
        }
        let mut due: Vec<PathBuf> = Vec::new();
        let mut i = 0;
        while i < self.dump_at.len() {
            if now >= self.dump_at[i].0 {
                due.push(self.dump_at.remove(i).1);
            } else {
                i += 1;
            }
        }
        if due.is_empty() {
            return;
        }
        for path in due {
            self.dump_image(&path);
        }
        if self.dump_at.is_empty() {
            unsafe {
                PostQuitMessage(0);
            }
        }
    }

    /// 首次进入「消息」tab：用 `NotificationController::recent()` 回填历史（非阻塞，最多 5 条）。
    /// v0.13.0：改为**合并**（保留已到列表里的推送/通道/先到通知），不再整表替换——否则先到的推送
    /// 会被系统历史覆盖丢失（冷启动 + 非静默推送自动弹出正好命中该路径）。
    fn try_fill_notices_recent(&mut self) {
        if self.notice_recent_loaded || self.active_tab != media_card::PanelTab::Messages {
            return;
        }
        let recent = self.notice_ctl.recent();
        if recent.is_empty() {
            return;
        }
        let n = recent.len();
        let existing = self.notices.len();
        self.notices = notifications::merge_recent_into(
            std::mem::take(&mut self.notices),
            recent,
            K_NOTICES_MAX,
        );
        let total = self.notices.len();
        self.notice_recent_loaded = true;
        self.list_scroll = 0;
        self.dirty = true;
        crate::logline!(
            "notices recent filled/merged existing={} recent={} total={} (首次进入消息 tab 回填；保留已有推送/通道行)",
            existing,
            n,
            total
        );
    }

    /// 歌词：换歌时 `request()`（worker 线程取 LRCLIB）；每轮 `try_take()` 取结果。
    ///
    /// 返回 `true` = 本帧歌词状态变了（调用方置 `dirty` 重绘）。
    fn sync_lyrics(&mut self, state: &media::MediaState) -> bool {
        // v0.12.0：歌词缓存键含来源 app / 标题 / 歌手 / 专辑 / 时长（同一首歌不同版本/平台不串缓存）。
        let key = lyrics::lyrics_track_key(
            &state.title,
            &state.artist,
            &state.album,
            state.duration_ms,
            &state.app_id,
        );
        let mut changed = false;
        if key != self.lyrics_track_key {
            // 换歌：先清旧歌词（占位过渡），再发请求——请求本身不阻塞。
            self.lyrics_track_key = key.clone();
            if self.lyrics_data.is_some() {
                self.lyrics_data = None;
                changed = true;
            }
            self.lyrics_ctl.request_full(
                &key,
                &state.title,
                &state.artist,
                &state.album,
                state.duration_ms,
                &state.app_id,
            );
        }
        // 每轮都尝试取结果（暂停时 worker 也可能刚返回，不能只看 media.poll 的返回值）。
        if let Some((done_key, result)) = self.lyrics_ctl.try_take() {
            if done_key == self.lyrics_track_key {
                match result {
                    lyrics::LyricsResult::Ready(l) => {
                        crate::logline!(
                            "lyrics ready lines={} synced={} source={}",
                            l.lines.len(),
                            l.synced as i32,
                            l.source
                        );
                        self.lyrics_data = Some(l);
                    }
                    other => {
                        crate::logline!("lyrics unavailable ({:?})", other);
                        self.lyrics_data = None;
                    }
                }
                changed = true;
            }
        }
        if changed {
            // v0.5.13：歌词数据换了（换歌/新结果/无歌词）→ 滚动位置/擦除键/行切换记录直接作废，
            // 下一帧 step_lyrics 会按新数据直接落位（不播跨歌的长滚动动画）。
            self.lyric_center_row = f32::NAN;
            self.lyric_scroll_anim = None;
            self.lyric_last_key = None;
            self.lyric_last_active = None;
        }
        changed
    }

    /// 封面请求门控：
    /// - 展开态媒体页（原有：面板真的可见且媒体页在显示）；
    /// - **v0.14.1**：收起胶囊媒体态（播放中）也需要封面 → 只要媒体在播（且未 `--no-spectrum`/`--no-text`）就预取，
    ///   包括展开在消息/待办 tab 时（收起瞬间封面已就绪）；暂停/无媒体/禁用时仍不请求。
    fn card_cover_gate_open(&self) -> bool {
        if !self.media_visible() {
            return false;
        }
        if self.panel_active() && self.active_tab == media_card::PanelTab::Media {
            return true;
        }
        self.media_playing() && !self.no_spectrum && !self.no_text
    }

    /// v0.4 卡片封面：**非阻塞**——换歌时只发 `request_thumbnail`（工作线程取），
    /// 之后每轮 `try_take_thumbnail` 取结果（`None` = 还在取，卡片画占位封面）。
    ///
    /// - `has_thumbnail=false` 也请求：工作线程会在 SMTC 无封面时回退应用图标（`ThumbSource::AppIcon`）；
    /// - 解码/缓存/prefetch 只在拿到结果那一次做（换歌一次 ~1-3ms，不阻塞）；
    /// - 返回 `true` = 本帧封面状态变了（调用方置 `dirty` 重绘）。
    fn sync_card_cover(&mut self, state: &media::MediaState) -> bool {
        let key = state.track_key();
        let mut changed = false;
        if key != self.card_track_key {
            self.card_track_key = key.clone();
            self.card_cover_pending = false;
            if let Some(cached) = self.card_cache.get(&key) {
                self.card_cover = Some(cached);
                // 缓存只存真正专辑封面（SMTC / 在线匹配）；应用图标不入缓存。
                self.card_cover_is_album = true;
                self.card_cover_gen = self.card_cover_gen.wrapping_add(1);
                crate::logline!("media card cover cache=hit track_len={} entries={}", key.len(), self.card_cache.len());
                return true;
            }
            // 换歌：先清旧封面（占位过渡），再发请求——请求本身不阻塞。
            self.card_cover = None;
            self.card_cover_is_album = false;
            self.card_cover_gen = self.card_cover_gen.wrapping_add(1);
            // v0.14.2：把 标题/歌手/专辑/时长 一并交给工作线程 → 多会话精确匹配 + 在线封面兜底。
            self.media.request_thumbnail(
                &key,
                &state.app_id,
                &state.title,
                &state.artist,
                &state.album,
                state.duration_ms,
            );
            // 没有 AUMID 且没有标题的会话请求会被工作线程直接忽略，别让它一直 pending（否则每轮空转）。
            self.card_cover_pending = !state.app_id.is_empty() || !state.title.is_empty();
            changed = true;
        }
        if !self.card_cover_pending {
            return changed;
        }
        let Some(result) = self.media.try_take_thumbnail(&key) else {
            return changed; // 工作线程还在取 → 保持占位封面，下一轮再取
        };
        self.card_cover_pending = false;
        match result.bytes {
            Some(bytes) => match media_card::decode_cover(&bytes) {
                Some(cover) => {
                    let px = (cover.width, cover.height);
                    let arc = Arc::new(cover);
                    // v0.14.2：只有真正专辑封面（SMTC / 在线匹配）进缓存；应用图标兜底不入缓存，
                    // 这样胶囊媒体态不会把应用图标当专辑封面（`card_cover_is_album=false` → 占位音符）。
                    let is_album = result.source.is_album_art();
                    if is_album {
                        self.card_cache.insert(key.clone(), arc.clone());
                    }
                    self.card_cover = Some(arc.clone());
                    self.card_cover_is_album = is_album;
                    self.card_cover_gen = self.card_cover_gen.wrapping_add(1);
                    // 提前建 D2D 位图（一次性 ~0.3-1ms；避免卡片首次出现的 settle 帧额外变重）。
                    if let Some(text) = &self.text {
                        if let Err(e) = text.prefetch_cover(arc.as_ref(), self.card_cover_gen) {
                            crate::logline!("media card cover prefetch failed: {e}");
                        }
                    }
                    crate::logline!(
                        "media card cover decoded px={}x{} src_bytes={} source={} format={} elapsed_ms={} cache_entries={} cache_bytes={}",
                        px.0,
                        px.1,
                        bytes.len(),
                        result.source.as_str(),
                        result.format.as_str(),
                        result.elapsed_ms,
                        self.card_cache.len(),
                        self.card_cache.bytes()
                    );
                }
                None => {
                    self.card_cover = None;
                    self.card_cover_is_album = false;
                    self.card_cover_gen = self.card_cover_gen.wrapping_add(1);
                    crate::logline!(
                        "media card cover decode failed ({} bytes, source={} format={}) -> placeholder cover",
                        bytes.len(),
                        result.source.as_str(),
                        result.format.as_str()
                    );
                }
            },
            None => {
                self.card_cover = None;
                self.card_cover_is_album = false;
                self.card_cover_gen = self.card_cover_gen.wrapping_add(1);
                crate::logline!(
                    "media card cover none (smtc+online+appicon unavailable, elapsed_ms={}) -> placeholder cover",
                    result.elapsed_ms
                );
            }
        }
        true
    }

    /// 面板处于「展开稳定态」：顶部功能区 + 内容卡可见、可交互（与是否有媒体无关）。
    ///
    /// 收起态 / 展开收起动画 / tuck 态不响应交互（命中/按钮/hover 全部走 Stable 语义）；
    /// 文字层在**展开动画期**会按目标布局画真实卡片/列表（见 [`Self::render_content_active`]），
    /// 但交互仍以本函数为准（动画期点击不落到卡片按钮上）。
    fn panel_active(&self) -> bool {
        self.expanded
            && !self.animating
            && !self.tucked
            && self.tuck_anim.is_none()
            && self.tuck_t >= 0.999
    }

    /// 媒体数据可见（有 SMTC 会话且未被 `--test-no-card` 屏蔽）。
    fn media_visible(&self) -> bool {
        if self.test_no_card {
            return false;
        }
        self.media_state.as_ref().map_or(false, |s| s.available)
    }

    /// 媒体卡片内容条件（进度条/封面/控制按钮/歌词在此条件才绘制）：
    /// **展开稳定态 && 当前是媒体 tab && 有媒体会话**。
    fn card_active(&self) -> bool {
        self.panel_active() && self.media_visible() && self.active_tab == media_card::PanelTab::Media
    }

    /// v0.14.0：媒体正在播放（SMTC `Playing`；受 `--test-no-card` 屏蔽；`--test-media-fake` 也算）。
    fn media_playing(&self) -> bool {
        self.media_visible()
            && self
                .media_state
                .as_ref()
                .map_or(false, |s| s.status == media::PlayStatus::Playing)
    }

    /// v0.14.1：收起胶囊媒体态是否激活——**收起稳定态 && 媒体正在播放 && 未被 --no-spectrum/--no-text 关闭**。
    /// 激活时收起层画「左专辑封面 + 右频谱（替换电量；采集未就绪时回退电量）」；否则经典「时钟 + 电量」。
    /// 展开态有完整媒体卡片；动画/贴边/拖动/暂停一律不激活（保持 v0.12.1 动画零重绘与手势确定）。
    fn capsule_media_active(&self) -> bool {
        if self.no_spectrum || self.no_text || self.text.is_none() {
            return false;
        }
        if self.expanded
            || self.animating
            || self.tucked
            || self.tuck_anim.is_some()
            || self.drag.active
        {
            return false;
        }
        self.media_playing()
    }

    /// v0.14.0/0.14.1：频谱条是否在跳——媒体态激活 **且** 环回采集就绪（决定 30fps 节拍与日志）。
    fn spectrum_visible(&self) -> bool {
        self.capsule_media_active() && self.spectrum.capture_ok()
    }

    /// 频谱当前不显示的原因（show/hide 日志与排查；可见时返回空串）。
    fn spectrum_hide_reason(&self) -> &'static str {
        if self.no_spectrum {
            "disabled"
        } else if self.no_text || self.text.is_none() {
            "no-text"
        } else if self.expanded {
            "expanded"
        } else if self.animating {
            "animating"
        } else if self.tucked {
            "tucked"
        } else if self.tuck_anim.is_some() {
            "tuck-anim"
        } else if self.drag.active {
            "dragging"
        } else if !self.media_playing() {
            "not-playing"
        } else if !self.spectrum.capture_ok() {
            "capture-not-ready"
        } else {
            ""
        }
    }

    /// 交给文字层的收起媒体态视图（封面身份 + 5 段条高）；未激活时 `None`（→ 经典时钟+电量布局）。
    fn capsule_media_view(&self) -> Option<text::CapsuleMediaView<'_>> {
        if !self.capsule_media_active() {
            return None;
        }
        Some(text::CapsuleMediaView {
            // 只把真正专辑封面给胶囊；应用图标兜底/无封面 → None → 占位音符（不把图标当专辑封面）。
            cover: if self.card_cover_is_album {
                self.card_cover.as_deref()
            } else {
                None
            },
            cover_gen: self.card_cover_gen,
            bars: if self.spectrum.capture_ok() {
                Some(self.spectrum.levels_u8())
            } else {
                None
            },
        })
    }

    /// 频谱可见时的最小渲染间隔：30fps（用户帧率上限更低时跟随上限）。
    /// 留 3ms 余量（同 `min_render_gap_us` 口径）：帧定时器周期 = 33.33ms，若阈值也取 33.33ms，
    /// 下一 tick 的 elapsed 会略小于阈值（渲染耗时 + 唤醒误差）→ 变成隔帧渲染（实测掉到 ~15fps）。
    fn spectrum_frame_gap_us(&self) -> f64 {
        (self.present_period_us().max(K_SPECTRUM_FRAME_US) - 3_000.0).max(1_000.0)
    }

    /// v0.12.1：**文字层内容组装**条件（卡片 / 消息 / 待办列表）。
    ///
    /// 展开稳定态或**展开动画期（目标展开）**都为 true：动画期目标布局本来就是展开态，首帧按
    /// 目标尺寸渲染的冻结层必须直接画真实卡片/列表（旧实现用 `card_active()` → 动画期恒 false
    /// → 只画占位页，动画结束才跳回真实卡片）。收起目标（`expanded=false`）为 false → 收起层画
    /// time/battery；tuck 态仍为 false。**交互/命中仍用 [`Self::panel_active`]/[`Self::card_active`]**。
    fn render_content_active(&self) -> bool {
        render_content_active_for(
            self.expanded,
            self.tucked,
            self.tuck_anim.is_some(),
            self.tuck_t,
        )
    }

    /// v0.12.1：文字层渲染用的媒体卡片条件（展开动画期也画真实 `CardData`：歌名/封面/歌词/进度/音量）。
    fn render_card_active(&self) -> bool {
        render_card_active_for(
            self.expanded,
            self.tucked,
            self.tuck_anim.is_some(),
            self.tuck_t,
            self.media_visible(),
            self.active_tab,
        )
    }

    /// 当前歌词数据源：`--test-lyrics-demo` / `--test-lyrics-lrc` 注入的数据优先（离线验收确定性），
    /// 否则用 `lyrics.rs`（LRCLIB）取回的真实歌词。空歌词 → `None`（歌词区显示占位）。
    fn lyric_source(&self) -> Option<&lyrics::Lyrics> {
        if let Some(demo) = self.lyrics_demo.as_ref() {
            if !demo.lines.is_empty() {
                return Some(demo);
            }
        }
        let real = self.lyrics_data.as_ref()?;
        if real.lines.is_empty() {
            return None;
        }
        Some(real)
    }

    /// 本帧歌词用于擦除/滚动的位置（v0.5.13 延迟修复；v0.6.1 叠加用户偏移）：
    /// 基准 = `--test-lyric-pos` 冻结值 → 否则 [`LyricClock`] 本地外推（暂停自动冻结、seek 重锚）；
    /// 再叠加 v0.6.1 歌词偏移（`lyrics_offset_secs` 或 `--test-lyrics-offset` 覆盖），
    /// 并 clamp 到 `[0, duration]`（duration 未知时只做下限）。
    ///
    /// 当前行索引 / 逐字擦除 / 换行滚动 / `--test-lyric-pos` 基准都走这一个函数。
    fn lyric_pos_now(&self) -> u64 {
        let base = if let Some(p) = self.lyric_pos_override {
            p
        } else {
            self.lyric_clock.pos_at(qpc_us(qpc()))
        };
        lyric_render_pos_with_offset(base, self.lyric_offset_ms(), self.lyric_clock.duration_ms)
    }

    /// v0.6.1：当前生效的歌词偏移毫秒数（`--test-lyrics-offset` 覆盖 > 设置值）。
    fn lyric_offset_ms(&self) -> i64 {
        match self.test_lyrics_offset_secs {
            Some(secs) if secs.is_finite() => (secs as f64 * 1000.0).round() as i64,
            Some(_) => 0,
            None => self.settings.lyrics_offset_ms(),
        }
    }

    /// v0.6.1：偏移变化时打一行日志（启动首帧 / 设置窗改值 / 测试钩子生效各一次）。
    fn log_lyric_offset_if_changed(&mut self) {
        let off = self.lyric_offset_ms();
        if off == self.logged_lyric_offset_ms {
            return;
        }
        self.logged_lyric_offset_ms = off;
        crate::logline!(
            "lyric offset ms={} ({:+.1}s, source={}, settings={:+.1}s)",
            off,
            off as f64 / 1000.0,
            if self.test_lyrics_offset_secs.is_some() { "test-hook" } else { "settings" },
            self.settings.lyrics_offset_secs
        );
    }

    /// 歌词可见行数（与 `text.rs` 绘制时同一条布局链：`layout() → cap_lyrics_visible`）。
    fn lyric_visible_rows(&self) -> usize {
        let sc = self.scale.max(0.01);
        media_card::visible_lyric_rows(
            self.width.max(1) as f32 / sc,
            self.height.max(1) as f32 / sc,
            sc,
            self.current_panel_radius_dip(),
            self.settings.lyrics_lines as usize,
        )
    }

    /// 本帧渲染用的歌词位置：`(外推位置，中心行)`。
    fn lyric_render_state(&self) -> (u64, f32) {
        (self.lyric_pos_now(), self.lyric_center_row)
    }

    /// 当前歌词的**局部重绘键**（与纹理层 `CardData::lyric_paint_key` 用同一套纯函数算出，
    /// 所以「main 判定变化」==「纹理层判定需要重绘」，不会多刷也不漏帧）。
    fn lyric_paint_key_now(
        &self,
        src: &lyrics::Lyrics,
        pos: u64,
        center: f32,
    ) -> media_card::LyricPaintKey {
        let n = src.lines.len();
        let active = lyrics::index_at(&src.lines, pos).min(n.saturating_sub(1));
        let line = &src.lines[active];
        let words: Vec<media_card::LyricRenderWord<'_>> = line
            .words
            .iter()
            .map(|w| media_card::LyricRenderWord {
                start_ms: w.start_ms,
                end_ms: w.end_ms,
                text: &w.text,
            })
            .collect();
        let render_line = media_card::LyricRenderLine {
            start_ms: line.start_ms,
            end_ms: render_line_end(line, src.lines.get(active + 1)),
            text: &line.text,
            words: &words,
        };
        let wipe = media_card::line_wipe_chars(&render_line, pos);
        media_card::LyricPaintKey {
            active,
            wipe_cq: (wipe * 100.0).round().clamp(0.0, u32::MAX as f32) as u32,
            scroll_cq: (center * 100.0).round().clamp(i32::MIN as f32, i32::MAX as f32) as i32,
            synced: true,
        }
    }

    /// v0.5.13 验收钩子（`--test-lyric-seek-at`）：到点切换歌词位置，触发换行滚动动画。
    fn poll_test_lyric_seek(&mut self, now_us: f64) {
        while self.lyric_seek_next < self.lyric_seek_at.len() {
            let (due_us, pos) = self.lyric_seek_at[self.lyric_seek_next];
            if now_us < due_us {
                break;
            }
            self.lyric_seek_next += 1;
            self.lyric_pos_override = Some(pos);
            // 强制下一步重新登记重绘（位置跳到新行 → 滚动动画启动）。
            self.lyric_last_key = None;
            self.dirty = true;
            crate::logline!(
                "test hook: lyric seek pos={}ms late_us={:.0} (scroll-anim dump)",
                pos,
                now_us - due_us
            );
        }
    }

    /// v0.5.13：每帧推进「歌词滚动动画 + 逐字擦除重绘登记」。时间基准 = QPC 微秒（不用 tick64，
    /// 否则 15.625ms 分辨率会把 30/60fps 节流与 140ms 动画都抖上一帧）。
    ///
    /// - 换行 → 目标中心行变化 → [`K_LYRIC_SCROLL_MS`] ease-out 滚动（不是瞬跳）；
    /// - 擦除/滚动**画面真的变了**才置 `dirty`（键与纹理层一致），并按 30fps（滚动期 60fps）节流；
    /// - 换歌/seek 导致目标跳变超过一屏 → 直接跳（不播一段长滚动）。
    fn step_lyrics(&mut self) {
        let now_us = qpc_us(qpc());
        let (n, synced) = match self.lyric_source() {
            Some(s) => (s.lines.len(), s.synced),
            None => return,
        };
        if !synced || n == 0 || !self.card_active() {
            return;
        }
        let visible = self.lyric_visible_rows();
        let pos = self.lyric_pos_now();
        let active = self
            .lyric_source()
            .map(|s| lyrics::index_at(&s.lines, pos).min(s.lines.len().saturating_sub(1)))
            .unwrap_or(0);
        // 行切换日志（验收：切行时刻 vs SMTC 秒边界锚点；`start=行起始毫秒`、`pos=切行时 UI 位置`）。
        if self.lyric_last_active != Some(active) {
            let prev = self.lyric_last_active;
            self.lyric_last_active = Some(active);
            let since_anchor_ms = if self.lyric_clock.last_anchor_us > 0.0 {
                (now_us - self.lyric_clock.last_anchor_us).max(0.0) / 1000.0
            } else {
                -1.0
            };
            let start_ms = self
                .lyric_source()
                .and_then(|s| s.lines.get(active))
                .map(|l| l.start_ms)
                .unwrap_or(0);
            crate::logline!(
                "lyric line {}->{} pos={}ms start={}ms t={:.0}ms since_anchor={:.0}ms",
                prev.map(|v| v as i64).unwrap_or(-1),
                active,
                pos,
                start_ms,
                self.lyric_clock.t_ms(now_us),
                since_anchor_ms
            );
        }
        let target = media_card::lyric_target_center_row(n, active, visible);
        // 首次（NaN）/ 异常值 → 直接落位。
        let mut jump = !self.lyric_center_row.is_finite();
        if jump {
            self.lyric_center_row = target;
            self.lyric_scroll_anim = None;
        }
        // 目标变化 → 起/重启动画；跳变超过约一屏（换歌/seek）→ 直接跳。
        let anim_to = self.lyric_scroll_anim.map(|a| a.to);
        let delta = target - self.lyric_center_row;
        if delta.abs() > 1e-4 && anim_to.map_or(true, |to| (to - target).abs() > 1e-4) {
            if delta.abs() >= visible as f32 * 0.98 {
                self.lyric_center_row = target;
                self.lyric_scroll_anim = None;
                jump = true;
            } else {
                self.lyric_scroll_anim = Some(LyricScrollAnim {
                    from: self.lyric_center_row,
                    to: target,
                    start_us: now_us,
                });
            }
        }
        let mut animating = false;
        if let Some(a) = self.lyric_scroll_anim {
            let elapsed_us = (now_us - a.start_us).max(0.0);
            let t = (elapsed_us / (K_LYRIC_SCROLL_MS as f64 * 1000.0)).clamp(0.0, 1.0) as f32;
            // ease-out cubic：起步快、收尾慢（140ms 内停下，不瞬跳）。
            let e = 1.0 - (1.0 - t).powi(3);
            self.lyric_center_row = a.from + (a.to - a.from) * e;
            if t >= 1.0 {
                self.lyric_center_row = a.to;
                self.lyric_scroll_anim = None;
            } else {
                animating = true;
            }
            // 验收钩子：滚动动画进行到 ~45% 时 dump 一帧（确定性抓中间帧，不靠定时器赛跑）。
            if self.dump_on_lyric_scroll
                && !self.dump_lyric_scroll_taken
                && animating
                && t >= 0.45
                && self.dump_path.is_some()
            {
                self.dump_lyric_scroll_taken = true;
                crate::logline!(
                    "test hook: dump on lyric scroll t={:.2} center={:.2} from={:.2} to={:.2} (mid-frame)",
                    t,
                    self.lyric_center_row,
                    a.from,
                    a.to
                );
                self.dump_now();
                return;
            }
        }
        let center = self.lyric_center_row;
        let Some(src) = self.lyric_source() else { return };
        let key = self.lyric_paint_key_now(src, pos, center);
        if self.lyric_last_key == Some(key) && !animating {
            return;
        }
        let gap = if animating { K_LYRIC_SCROLL_GAP_MS } else { self.lyric_redraw_gap_ms };
        // QPC 节流（+0.5ms 容差吸收 tick 网格抖动：16.7ms 网格上要稳定跑满 60fps）。
        let gap_us = (gap as f64 + 0.5) * 1000.0;
        let since_us = if self.lyric_last_redraw_us > 0.0 {
            (now_us - self.lyric_last_redraw_us).max(0.0)
        } else {
            gap_us
        };
        if since_us < gap_us {
            return;
        }
        self.lyric_last_key = Some(key);
        self.lyric_last_redraw_us = now_us;
        self.dirty = true;
        if self.lyric_trace {
            crate::logline!(
                "lyric tick pos={}ms active={} wipe_cq={} center={:.2} anim={} jump={} gap_ms={} since_us={:.0}",
                pos,
                key.active,
                key.wipe_cq,
                center,
                animating as i32,
                jump as i32,
                gap,
                since_us
            );
        }
    }

    /// v0.5.12 内容颜色自适应：可见态 25Hz（40ms）/ 收起空闲 5Hz（200ms）采样岛背后屏幕亮度。
    ///
    /// - 采样源 = 玻璃同一张抓屏纹理（DDA/WGC 均可；默认排除岛自身 → 采到的是背景）；
    /// - 动画/tuck/收起过渡/不可见时暂停（保留上次决策）；**动画结束当帧强制补采一次**；
    /// - dark tone 强制白字（[`effective_theme_decision`]），保证深色档零回归；
    /// - 决策：大跳变第 1 次采样即切（绕过 dwell），渐变连续 2 次采样切（详见 `content_theme`）。
    fn poll_content_theme(&mut self, panel_radius_dip: f32) {
        let now = tick64();
        // 动画结束检测：animating true→false 的这一帧 → 强制补采（不等网格）。
        if self.theme_prev_animating && !self.animating {
            self.theme_force_sample = true;
            self.theme_anim_end_tick = now;
            logline!("content theme anim end -> immediate resample");
        }
        self.theme_prev_animating = self.animating;

        if self.no_text || self.animating || self.tuck_anim.is_some() || self.tucked {
            return;
        }
        let interval = if self.expanded {
            content_theme::K_SAMPLE_INTERVAL_VISIBLE_MS // 25Hz
        } else {
            content_theme::K_SAMPLE_INTERVAL_IDLE_MS // 5Hz
        };
        if !self.theme_force_sample && now.saturating_sub(self.theme_last_sample_tick) < interval {
            return;
        }
        let forced = self.theme_force_sample;
        let since_anim_end = if self.theme_anim_end_tick != 0 && now >= self.theme_anim_end_tick {
            now.saturating_sub(self.theme_anim_end_tick)
        } else {
            0
        };
        self.theme_force_sample = false;
        self.theme_last_sample_tick = now;
        self.theme_sample_tick = now;

        let sc = self.scale.max(0.01);
        let wd = self.width.max(1) as f32 / sc;
        let hd = self.height.max(1) as f32 / sc;
        let layout = if self.expanded {
            Some(media_card::layout_tabs(wd, hd, sc, panel_radius_dip, self.tabs.len()))
        } else {
            None
        };
        let rects = content_theme::sample_rects(wd, hd, layout.as_ref());
        let (panel_dev_w, panel_dev_h) = (self.width.max(1) as u32, self.height.max(1) as u32);

        // 6 块 patch（3 顶栏 + 3 内容，v0.5.12 由 4+4 减少到 3+3：25Hz 下控制 CPU）。
        let mut patches: Vec<[u32; 4]> = Vec::with_capacity(6);
        let mut bar_n = 0usize;
        let mut content_n = 0usize;
        for b in content_theme::patch_boxes(&rects.bar, sc).iter() {
            if let Some(p) = clamp_patch(*b, panel_dev_w, panel_dev_h) {
                patches.push(p);
                bar_n += 1;
            }
        }
        for b in content_theme::patch_boxes(&rects.content, sc).iter() {
            if let Some(p) = clamp_patch(*b, panel_dev_w, panel_dev_h) {
                patches.push(p);
                content_n += 1;
            }
        }
        if patches.is_empty() {
            return;
        }

        let t0 = std::time::Instant::now();
        let Some(luma) = self.sample_theme_luma(&patches) else {
            return;
        };
        let sample_us = t0.elapsed().as_secs_f64() * 1e6;
        self.theme_last_luma_us = sample_us;
        self.theme_sample_n += 1;
        self.theme_sample_sum_us += sample_us;
        if sample_us > self.theme_sample_max_us {
            self.theme_sample_max_us = sample_us;
        }

        // 按 patch 顺序聚合两区（每区 3 块，≥2 块有效即可）。
        let mut bar_sum = 0.0f32;
        let mut bar_cnt = 0usize;
        let mut content_sum = 0.0f32;
        let mut content_cnt = 0usize;
        for (i, y) in luma.iter().enumerate() {
            if i < bar_n {
                bar_sum += *y;
                bar_cnt += 1;
            } else if i < bar_n + content_n {
                content_sum += *y;
                content_cnt += 1;
            }
        }
        let sample = content_theme::LumaSample {
            bar: if bar_cnt >= 2 { Some(bar_sum / bar_cnt as f32) } else { None },
            content: if content_cnt >= 2 { Some(content_sum / content_cnt as f32) } else { None },
        };
        let raw = self.theme.update(sample, now);
        let (sw_bar, sw_content) = self.theme.last_switch();
        let decision = effective_theme_decision(self.dark_tone, raw);
        let changed = decision != self.theme_decision;
        if changed {
            self.theme_changes += 1;
            self.theme_changed_pending = true;
            let (sb, sc2) = self.theme.smoothed();
            logline!(
                "content theme change tone={} bar={} (raw={:?} ema={:?} app_ms={}) content={} (raw={:?} ema={:?} app_ms={}) forced={}",
                if self.dark_tone { "dark" } else { "clear" },
                if decision.bar_dark_text { "black" } else { "white" },
                sample.bar,
                sb,
                sw_bar.app_latency_ms,
                if decision.content_dark_text { "black" } else { "white" },
                sample.content,
                sc2,
                sw_content.app_latency_ms,
                forced as i32
            );
            let _ = (sw_bar.changed, sw_content.changed);
        }
        self.theme_decision = decision;

        // 采样日志节流 2s（含节奏/原始 Y/EMA/决策/耗时；验收直接 grep）。
        if now.saturating_sub(self.theme_last_log_tick) >= 2000 {
            self.theme_last_log_tick = now;
            let (sb, sc2) = self.theme.smoothed();
            let avg_us = if self.theme_sample_n > 0 {
                self.theme_sample_sum_us / self.theme_sample_n as f64
            } else {
                0.0
            };
            logline!(
                "content theme tone={} bar={:?} content={:?} -> bar={} content={} raw_us={:.1} avg_us={:.1} max_us={:.1} n={} changes={} interval_ms={} visible={} since_anim_end_ms={}",
                if self.dark_tone { "dark" } else { "clear" },
                sb,
                sc2,
                if decision.bar_dark_text { "black" } else { "white" },
                if decision.content_dark_text { "black" } else { "white" },
                sample_us,
                avg_us,
                self.theme_sample_max_us,
                self.theme_sample_n,
                self.theme_changes,
                interval,
                self.expanded as i32,
                since_anim_end
            );
        }
    }

    /// 从当前抓屏纹理（DDA 或 WGC，与玻璃采样同一张）读回 patch 平均亮度。
    fn sample_theme_luma(&mut self, patches: &[[u32; 4]]) -> Option<Vec<f32>> {
        let tex = if self.wgc_active {
            self.wgc.as_ref().and_then(|w| w.texture()).cloned()?
        } else {
            self.capture.texture().cloned()?
        };
        let ctx = self.gfx.context.clone();
        let dev = self.gfx.device.clone();
        self.theme_sampler.sample(&ctx, &dev, &tex, patches)
    }

      /// 当前面板布局（DIP，功能区 + 内容卡）——渲染与命中测试**共用同一个** `media_card::layout`。
      ///
      /// v0.26.2：展开/切 tab 过渡动画期也返回**目标布局**（与 `render()` 的 `text_content_geometry`
      /// + `layout_tabs` 同源）→ 内容只要被玻璃轮廓揭示出来就能命中；收起/贴边态仍返回 None。
      fn panel_layout_dip(&self) -> Option<media_card::PanelLayout> {
          if !self.render_content_active() {
              return None;
          }
          let sc = self.scale.max(0.01);
          let (cw, ch, radius) = self.text_content_geometry();
          let wd = cw.max(1) as f32 / sc;
          let hd = ch.max(1) as f32 / sc;
          Some(media_card::layout_tabs(wd, hd, sc, radius, self.tabs.len()))
      }

      /// v0.26.2：当前帧玻璃 squircle 轮廓（client 设备像素）。与 `render()` 里 `u.radius` 的
      /// 组装顺序完全一致：进度/切 tab 插值 → 设置圆角倍率 → 半高夹 → tuck 细线过渡 → capsule
      /// 指数混合（`params::glass_shape_n`）。用于 `WM_NCHITTEST` 与内容可见性裁剪。
      fn glass_mask_dev(&self) -> GlassMask {
          let sc = self.scale.max(0.01);
          let h_panel = self.height.max(1) as f32;
          let t01 = self.progress.value.clamp(0.0, 1.0);
          let smooth_t = (t01 * t01 * (3.0 - 2.0 * t01)) as f32;
          let pill = params::make_pill_for(self.collapsed_h_css() as f32, sc);
          let panel = params::make_expanded_for(self.expanded_h_css() as f32, sc);
          let mut radius = if let Some(ra) = &self.resize_anim {
              let k = ra.spring.value.clamp(0.0, 1.0) as f32;
              let sk = k * k * (3.0 - 2.0 * k);
              let from = params::make_expanded_for(ra.from_h_css as f32, sc);
              from.radius + (panel.radius - from.radius) * sk
          } else {
              pill.radius + (panel.radius - pill.radius) * smooth_t
          };
          // 与 apply_material_overrides() 一致：设置圆角倍率 + 半高夹（device px）。
          radius *= self.settings.radius / params::K_REF_PANEL_RADIUS;
          let max_radius = h_panel * 0.5;
          if radius > max_radius {
              radius = max_radius;
          }
          if radius < 0.0 {
              radius = 0.0;
          }
          // 与 apply_tuck_line_material() 一致：tuck_t<1 时半径向半高过渡（贴边细线/拉出）。
          let tu = (1.0 - self.tuck_t.clamp(0.0, 1.0)) as f32;
          if tu > 0.0 {
              let te = tu * tu * (3.0 - 2.0 * tu);
              radius += (h_panel * 0.5 - radius) * te;
              if radius > h_panel * 0.5 {
                  radius = h_panel * 0.5;
              }
          }
          let n = params::glass_shape_n(radius, h_panel, params::K_SQUIRCLE);
          GlassMask {
              x: self.panel_x.max(0) as f32,
              y: self.panel_y.max(0) as f32,
              w: self.width.max(1) as f32,
              h: h_panel,
              radius,
              n,
          }
      }

      /// v0.26.2：可见内容的布局层原点（client 设备像素），见 [`content_layer_origin_dev`]。
      fn content_layer_origin_dev(&self) -> (i32, i32) {
          let (tw, th) = if self.animating && self.expanded {
              self.target_stable_size_dev()
          } else {
              (self.width.max(1), self.height.max(1))
          };
          content_layer_origin_dev(
              self.animating,
              self.expanded,
              self.resize_anim.is_some(),
              self.width,
              self.height,
              self.win_w,
              self.panel_x,
              self.panel_y,
              tw,
              th,
          )
      }

    /// v0.5.10：当前稳定展开态的面板玻璃圆角（DIP），与 `render()` 的 `u.radius / scale` 同源。
    fn current_panel_radius_dip(&self) -> f32 {
        expanded_panel_radius_dip(
            self.expanded_h_css() as f32,
            self.scale,
            self.settings.radius,
            self.height as f32,
        )
    }

    /// v0.12.1：展开目标布局的**稳定**面板圆角（DIP）= 展开完成（progress=1）时 `render()` 的
    /// `u.radius / scale`（= `expanded_panel_radius_dip` 按目标高度夹半高；与
    /// [`Self::current_panel_radius_dip`] 在稳定展开态同值）。
    ///
    /// 展开动画期文字层必须传它（不是玻璃的逐帧插值圆角）：`panel_radius_cq` 是展开布局缓存键的
    /// 一部分，传插值圆角会让整层每帧重画（v0.12.0 展开闪烁根因）。
    fn target_expanded_radius_dip(&self) -> f32 {
        let h_css = self.expanded_h_css() as f32;
        // 与 apply_layout / stage_size_dev 同口径：device 高度 = ceil(css * scale)，
        // 这样与稳定展开态的 self.height 完全一致（= 稳定态 u.radius/scale）。
        let h_dev = (h_css as f64 * self.scale as f64).ceil().max(1.0) as f32;
        expanded_panel_radius_dip(h_css, self.scale, self.settings.radius, h_dev)
    }

    /// v0.12.1：文字层内容组装（卡片 / 消息 / 待办列表）用几何，与 text 层 `paint_layer` 同源：
    /// - 静态：当前面板尺寸 + 当前面板圆角；
    /// - 展开动画：**目标展开尺寸 + 目标稳定圆角**（列表可见行数/卡片布局按最终布局组，
    ///   冻结层首帧就画对真实列表，不会先画少行/占位再跳）；
    /// - 收起动画：当前面板尺寸（收起布局不画卡片/列表，仅 time/battery）。
    fn text_content_geometry(&self) -> (i32, i32, f32) {
        if self.animating && self.expanded {
            // v0.15.0：切 tab 高度过渡时用**目标** tab 的稳定尺寸（不是 stage：变矮时 stage 取旧高更大），
            // 列表/卡片按新 tab 的最终布局组装；裁剪由 `quad_params` 按当前面板高完成。
            let (w, h) = self.target_stable_size_dev();
            (w, h, self.target_expanded_radius_dip())
        } else {
            (self.width.max(1), self.height.max(1), self.current_panel_radius_dip())
        }
    }

    /// v0.12.1：本帧传给文字层的显式动画目标（`None` = 静态）。
    fn text_anim_target_for_frame(&self) -> Option<text::AnimTarget> {
        text_anim_target(
            self.animating,
            self.expanded,
            // v0.15.0：展开目标 = 目标 tab 稳定尺寸（切 tab 过渡时与 stage 不同）。
            self.target_stable_size_dev(),
            (self.collapsed_px_w(), self.collapsed_px_h()),
        )
    }

    /// 当前内容卡布局（DIP）；与 [`Self::panel_layout_dip`] 同一份结果。
    fn card_layout_dip(&self) -> Option<media_card::CardLayout> {
        self.panel_layout_dip().map(|p| p.card)
    }

      /// 屏幕点 → 当前可见内容的布局 DIP 坐标（stage 偏移 + DPI + 动画期目标布局原点都换算掉）。
      ///
      /// v0.26.2：先按**当前帧玻璃 squircle** 遮罩裁剪——只命中被揭示出来的部分；展开动画期
      /// 布局层固定在最终目标位置（与 `render()` 的 `fixed_expand` 同源），因此内容一出现就能命中。
      fn screen_pt_to_panel_dip(&self, pt: (i32, i32)) -> Option<(f32, f32)> {
          if !self.render_content_active() {
              return None;
          }
          let mut wr = RECT::default();
          if unsafe { GetWindowRect(self.hwnd, &mut wr) }.is_err() {
              return None;
          }
          let sc = self.scale.max(0.01);
          let cx = (pt.0 - wr.left) as f32;
          let cy = (pt.1 - wr.top) as f32;
          if !self.glass_mask_dev().hit_dev(cx, cy) {
              return None;
          }
          let (ox, oy) = self.content_layer_origin_dev();
          Some(((cx - ox as f32) / sc, (cy - oy as f32) / sc))
      }

    /// 命中卡片按钮（None = 不是按钮 = 卡片背景/岛其它区域）。
    fn screen_pt_on_card_button(&self, pt: (i32, i32)) -> Option<media_card::CardHit> {
        let layout = self.card_layout_dip()?;
        let (x, y) = self.screen_pt_to_panel_dip(pt)?;
        media_card::hit(&layout, x, y)
    }

    /// 命中卡片背景（用于「点卡片不收起」；按钮区域由 [`Self::screen_pt_on_card_button`] 先处理）。
    fn screen_pt_on_card(&self, pt: (i32, i32)) -> bool {
        let Some(layout) = self.card_layout_dip() else { return false };
        let Some((x, y)) = self.screen_pt_to_panel_dip(pt) else { return false };
        layout.card.contains(x, y)
    }

    // ---------------------------------------------------------- v0.5 列表页（消息 / 待办）

    /// 当前光标屏幕坐标（优先验收钩子的合成光标 `--test-input`，与 bar hover 同一口径）。
    fn cursor_point(&self) -> Option<(i32, i32)> {
        if let Some(p) = self.test_cursor {
            return Some(p);
        }
        let mut p = POINT::default();
        if unsafe { GetCursorPos(&mut p) }.is_err() {
            return None;
        }
        Some((p.x, p.y))
    }

    /// 当前列表页（消息/待办/剪贴板）**全部**条目数；媒体 tab = 0。
    fn active_list_len(&self) -> usize {
        match self.active_tab {
            media_card::PanelTab::Messages => self.notices.len(),
            media_card::PanelTab::Todo => self.todo.items().len(),
              // v0.26.1：剪贴板页 = 历史列表（默认）或 扩展视图（右上角入口打开）；不再混排。
              media_card::PanelTab::Clipboard => {
                  if self.clipboard_ext_open && !self.clipboard_ext.is_empty() {
                      self.clip_ext_entries().len()
                  } else {
                      self.clipboard.len()
                  }
              }
                // v0.21.0：插件原生页 = 插件 view 行 / 自动状态+命令行
                media_card::PanelTab::Plugins => {
                    // v0.25.0：富组件 + 文本行
                    // v0.26.4：+ 2 列卡片行（tile_row_count）+ 富组件 + 文本行。
                    self.active_slot_view().map(|s| s.block_count()).unwrap_or(0)
                }
            media_card::PanelTab::Media => 0,
        }
    }

    /// 当前列表页的**显示条数上限**（v0.5.9）：消息页 = 设置 `messages_rows`；
    /// 待办页不参与本次自适应 → `usize::MAX`（保持 v0.5.8 按卡高算可见行）。
    fn list_max_rows(&self) -> usize {
        match self.active_tab {
              media_card::PanelTab::Messages => {
                  self.settings.messages_rows as usize
              }
              // v0.26.1：历史视图仍受 messages_rows 上限；扩展视图按整页显示（与插件页同规则）。
              media_card::PanelTab::Clipboard => {
                  if self.clipboard_ext_open && !self.clipboard_ext.is_empty() {
                      usize::MAX
                  } else {
                      self.settings.messages_rows as usize
                  }
              }
            // v0.21.0：插件行最多 K_MAX_VIEW_ROWS(12)；按卡片可见容量显示，超出滚动，不再按 messages_rows 截断。
            media_card::PanelTab::Todo
            | media_card::PanelTab::Media
            | media_card::PanelTab::Plugins => usize::MAX,
        }
    }

    /// 当前列表页布局（DIP）；只在展开稳定态 + 非媒体 tab 有意义。
    fn list_layout_dip(&self) -> Option<media_card::ListLayout> {
        let card = self.card_layout_dip()?;
        Some(media_card::layout_list_page_capped(
            card.card,
            self.scale.max(0.01),
            self.active_list_len(),
            self.list_max_rows(),
        ))
    }

    /// 列表页标题 / 空态文案（消息/待办/剪贴板/插件各自文案；插件标题 = 挂载插件名）。
    fn list_page_text(&self) -> (&str, &str) {
        use crate::i18n as t;
        match self.active_tab {
            media_card::PanelTab::Messages => (t::t(t::K_ISLAND_MSG_TITLE), t::t(t::K_ISLAND_MSG_EMPTY)),
            media_card::PanelTab::Todo => (t::t(t::K_ISLAND_TODO_TITLE), t::t(t::K_ISLAND_TODO_EMPTY)),
            media_card::PanelTab::Clipboard => {
                (t::t(t::K_ISLAND_CLIP_TITLE), t::t(t::K_ISLAND_CLIP_EMPTY))
            }
            media_card::PanelTab::Media => ("", t::t(t::K_ISLAND_MEDIA_EMPTY)),
            // v0.21.0：插件槽 —— 有挂载插件则标题=插件名；没有则占位「插件 / 未挂载插件」。
            media_card::PanelTab::Plugins => (
                self.active_slot_view()
                    .map(|s| s.title.as_str())
                    .unwrap_or_else(|| t::t(t::K_ISLAND_PLUGIN_TITLE)),
                if self.active_slot_view().is_some() {
                    t::t(t::K_ISLAND_PLUGIN_EMPTY_MOUNTED)
                } else {
                    t::t(t::K_ISLAND_PLUGIN_EMPTY)
                },
            ),
        }
    }

    /// v0.16.0：列表页底部按钮文案（待办「＋ 添加待办」/ 剪贴板「清空剪贴板」；其它页为空）。
    fn list_add_label(&self) -> &'static str {
        use crate::i18n as t;
        match self.active_tab {
            media_card::PanelTab::Todo => t::t(t::K_ISLAND_ADD_TODO),
              media_card::PanelTab::Clipboard => {
                  if self.clipboard_ext_open && !self.clipboard_ext.is_empty() {
                      ""
                  } else {
                      t::t(t::K_ISLAND_CLEAR_CLIP)
                  }
              }
            _ => "",
        }
    }

    /// 组出当前列表页的**可见行**（渲染与命中共用；只含 `list_scroll` 起的可见窗口）。
    ///
    /// `times` 与 `self.notices` 同长（消息页的相对时间）；待办页传空切片即可。
    fn fill_list_rows<'a>(
        &'a self,
        layout: &media_card::ListLayout,
        times: &'a [String],
        clip_times: &'a [String],
        rows: &mut Vec<media_card::ListRow<'a>>,
    ) {
        rows.clear();
        let total = self.active_list_len();
        let start = self.list_scroll.min(total);
        let take = layout.visible_rows;
        match self.active_tab {
            media_card::PanelTab::Messages => {
                for (i, n) in self.notices.iter().enumerate().skip(start).take(take) {
                    rows.push(media_card::ListRow {
                        kind: media_card::ListRowKind::Notice,
                        app: &n.app,
                        primary: &n.title,
                        secondary: &n.body,
                          time: times.get(i).map(|s| s.as_str()).unwrap_or(""),
                          done: false, // Notice 暂无已读标志 → 一律画未读圆点（v050-notify 后可映射）
                          hit: media_card::Rect::default(),
                          ..Default::default()
                    });
                }
            }
            media_card::PanelTab::Todo => {
                for (i, it) in self.todo.items().iter().enumerate().skip(start).take(take) {
                    let idx = i - start;
                    rows.push(media_card::ListRow {
                        kind: media_card::ListRowKind::Todo,
                        app: "",
                        primary: &it.text,
                        secondary: "",
                          time: "",
                          done: it.done,
                          hit: layout.toggle_rect(idx),
                          ..Default::default()
                    });
                }
            }
              media_card::PanelTab::Clipboard => {
                  // v0.26.1：默认显示剪贴板历史；右上角入口打开后显示扩展视图（增强区，不与历史混排）。
                  if self.clipboard_ext_open && !self.clipboard_ext.is_empty() {
                      let ext = self.clip_ext_entries();
                      let end = (start + take).min(ext.len());
                      for gi in start..end {
                          let (vi, block) = ext[gi];
                          let Some(slot) = self.clipboard_ext.get(vi) else { continue };
                          match block {
                              None => rows.push(media_card::ListRow {
                                  kind: media_card::ListRowKind::ExtHeader,
                                primary: &slot.title,
                                chip: "扩展",
                                done: true,
                                ..Default::default()
                            }),
                            Some(b) => {
                                if let Some(row) = Self::slot_block_row(slot, b) {
                                    rows.push(row);
                                  }
                              }
                          }
                      }
                  } else {
                      for (i, e) in self.clipboard.entries().iter().enumerate().skip(start).take(take) {
                          let view = self.clip_view.get(i);
                          let kind = match e.kind {
                              clipboard::ClipKind::Text => media_card::ListRowKind::ClipText,
                              clipboard::ClipKind::Files => media_card::ListRowKind::ClipFiles,
                              clipboard::ClipKind::Dropped => media_card::ListRowKind::ClipDrop,
                          };
                        rows.push(media_card::ListRow {
                            kind,
                              app: view.map(|v| v.meta.as_str()).unwrap_or(""),
                              primary: view.map(|v| v.primary.as_str()).unwrap_or(""),
                              secondary: view.map(|v| v.secondary.as_str()).unwrap_or(""),
                              time: clip_times.get(i).map(|s| s.as_str()).unwrap_or(""),
                              done: true, // 不画未读圆点
                              hit: media_card::Rect::default(),
                              ..Default::default()
                          });
                      }
                  }
              }
            // v0.21.0/v0.25.0/v0.26.0：插件原生页（富组件在前，旧 rows 文本行在后；行号=块下标）。
            media_card::PanelTab::Plugins => {
                if let Some(slot) = self.active_slot_view() {
                    let total = slot.block_count();
                    let end = (start + take).min(total);
                    for idx in start..end {
                        if let Some(row) = Self::slot_block_row(slot, idx) {
                            rows.push(row);
                        }
                    }
                }
            }
            media_card::PanelTab::Media => {}
        }
    }

    /// 消息页相对时间字符串（与 `self.notices` 同长；待办页返回空）。
    fn notice_times(&self) -> Vec<String> {
        if self.active_tab != media_card::PanelTab::Messages {
            return Vec::new();
        }
        let now = unix_now_ms();
        self.notices
            .iter()
            .map(|n| media_card::format_relative_time(n.time_ms, now, crate::i18n::lang()))
            .collect()
    }

    /// v0.16.0：剪贴板页相对时间（与 `clipboard.entries()` 同长；其它 tab 返回空）。
    fn clip_times(&self) -> Vec<String> {
        if self.active_tab != media_card::PanelTab::Clipboard {
            return Vec::new();
        }
        let now = unix_now_ms();
        let lang = crate::i18n::lang();
        self.clipboard
            .entries()
            .iter()
            .map(|e| media_card::format_relative_time(e.created_ms, now, lang))
            .collect()
    }

    /// 列表页命中测试（屏幕坐标 → ListHit）；媒体 tab / 未展开 / 未命中返回 None。
    fn screen_pt_on_list(&self, pt: (i32, i32)) -> Option<media_card::ListHit> {
        if self.active_tab == media_card::PanelTab::Media {
            return None;
        }
        let layout = self.list_layout_dip()?;
        let (x, y) = self.screen_pt_to_panel_dip(pt)?;
        let times = self.notice_times();
        let clip_times = self.clip_times();
        let mut rows: Vec<media_card::ListRow<'_>> = Vec::new();
        self.fill_list_rows(&layout, &times, &clip_times, &mut rows);
          let (title, empty_text) = self.list_page_text();
          let ext_action = self.clipboard_ext_action(&layout);
          let add_button = if matches!(
              self.active_tab,
              media_card::PanelTab::Todo | media_card::PanelTab::Clipboard
          ) && !(self.active_tab == media_card::PanelTab::Clipboard
              && self.clipboard_ext_open
              && !self.clipboard_ext.is_empty())
          {
              Some(layout.add_button)
          } else {
              None
          };
          let add_label = self.list_add_label();
          let page = media_card::ListPage {
              title,
              rows: &rows,
              empty_text,
              add_button,
              add_label,
              title_action: ext_action.as_ref().map(|(r, _)| *r),
              title_action_label: ext_action.as_ref().map(|(_, l)| l.as_str()).unwrap_or(""),
              title_action_active: self.clipboard_ext_open,
          };
        media_card::list_hit(&layout, &page, x, y)
    }

    // ---------------------------------------------------------- v0.16.0：剪贴板 / 文件暂存

    /// 重建剪贴板页的行展示文本（数据变化时调用；时间在渲染时按当前时刻实时算）。
    fn rebuild_clip_view(&mut self) {
        use crate::i18n as t;
        let mut out: Vec<ClipRowView> = Vec::with_capacity(self.clipboard.len());
        for e in self.clipboard.entries() {
            let mut v = ClipRowView::default();
            match e.kind {
                clipboard::ClipKind::Text => {
                    let chars = e.text.chars().count();
                    v.meta = format!(
                        "{} · {} {}",
                        t::t(t::K_CLIP_LABEL_TEXT),
                        chars,
                        t::t(t::K_CLIP_CHARS)
                    );
                    let lines: Vec<&str> = e
                        .text
                        .lines()
                        .map(|l| l.trim())
                        .filter(|l| !l.is_empty())
                        .collect();
                    v.primary = single_line_preview(lines.first().copied().unwrap_or(""), 90);
                    if lines.len() > 1 {
                        v.secondary = single_line_preview(lines[1], 110);
                    }
                }
                clipboard::ClipKind::Files | clipboard::ClipKind::Dropped => {
                    let label = if e.kind == clipboard::ClipKind::Files {
                        t::t(t::K_CLIP_LABEL_FILES)
                    } else {
                        t::t(t::K_CLIP_LABEL_DROP)
                    };
                    v.meta = format!(
                        "{} · {} {}",
                        label,
                        e.paths.len(),
                        t::t(t::K_CLIP_ITEMS)
                    );
                    let first = e.paths.first().map(|s| s.as_str()).unwrap_or("");
                    v.primary = file_display_name(first);
                    v.secondary = parent_dir_display(first);
                }
            }
            out.push(v);
        }
        self.clip_view = out;
    }

    /// 剪贴板列表变化后（捕获/删除/清空）：重算自适应高度（仅剪贴板页）、夹滚动、重绘。
    fn after_clip_list_changed(&mut self) {
        self.dirty = true;
        if self.active_tab != media_card::PanelTab::Clipboard {
            return;
        }
        let changed = self.refresh_adaptive_height();
        if changed && self.panel_active() {
            self.apply_layout(self.progress.value);
        }
        self.clamp_list_scroll();
    }

    /// 点剪贴板行：文本 → 复制回剪贴板；复制来的文件 → 复制回剪贴板；拖入的暂存文件 → 打开。
    fn activate_clip_row(&mut self, idx: usize) {
        let Some(entry) = self.clipboard.entries().get(idx).cloned() else {
            crate::logline!("clipboard row miss idx={} n={}", idx, self.clipboard.len());
            return;
        };
        match entry.kind {
            clipboard::ClipKind::Text => {
                let ok = self.clipboard_set_text(&entry.text);
                if ok {
                    self.mark_clipboard_written();
                    self.set_toast(crate::i18n::t(crate::i18n::K_TOAST_CLIP_COPIED), K_TOAST_MS);
                } else {
                    self.set_toast(crate::i18n::t(crate::i18n::K_TOAST_CLIP_FAILED), K_TOAST_MS);
                }
                crate::logline!(
                    "clipboard copy kind=text id={} chars={} ok={}",
                    entry.id,
                    entry.text.chars().count(),
                    ok as i32
                );
                self.dirty = true;
            }
            clipboard::ClipKind::Files => {
                let ok = self.clipboard_set_files(&entry.paths);
                if ok {
                    self.mark_clipboard_written();
                    self.set_toast(crate::i18n::t(crate::i18n::K_TOAST_FILE_COPIED), K_TOAST_MS);
                } else {
                    self.set_toast(crate::i18n::t(crate::i18n::K_TOAST_CLIP_FAILED), K_TOAST_MS);
                }
                crate::logline!(
                    "clipboard copy kind=files id={} n={} ok={}",
                    entry.id,
                    entry.paths.len(),
                    ok as i32
                );
                self.dirty = true;
            }
            clipboard::ClipKind::Dropped => {
                let opened = self.open_clip_paths(&entry.paths);
                crate::logline!(
                    "clipboard open kind=drop id={} n={} opened={}",
                    entry.id,
                    entry.paths.len(),
                    opened
                );
                if opened == 0 {
                    self.set_toast(crate::i18n::t(crate::i18n::K_TOAST_CLIP_FAILED), K_TOAST_MS);
                    self.dirty = true;
                }
            }
        }
    }

    /// 删除一条剪贴板 / 文件记录（只删历史，不动系统剪贴板）。
    fn remove_clip_row(&mut self, idx: usize) {
        let Some(entry) = self.clipboard.entries().get(idx).cloned() else {
            crate::logline!("clipboard remove miss idx={} n={}", idx, self.clipboard.len());
            return;
        };
        let ok = self.clipboard.remove(entry.id);
        self.clipboard.save();
        self.rebuild_clip_view();
        crate::logline!(
            "clipboard remove id={} kind={} ok={} idx={} n={}",
            entry.id,
            entry.kind.as_str(),
            ok as i32,
            idx,
            self.clipboard.len()
        );
        self.after_clip_list_changed();
    }

    /// 自身写入剪贴板后同步序列号（防止把刚写入的内容再次捕获；剪贴板管理器追加格式导致的再次变化由去重兜底）。
    fn mark_clipboard_written(&mut self) {
        let seq = unsafe { GetClipboardSequenceNumber() };
        if seq != 0 {
            self.clip_seq = seq;
        }
    }

    /// 剪贴板轮询（hit_tick 调用；每 ~350ms 看一次序列号，未变化零成本）。
    fn clipboard_poll(&mut self) {
        let now = tick64();
        if self.clip_poll_tick != 0 && now.saturating_sub(self.clip_poll_tick) < 350 {
            return;
        }
        self.clip_poll_tick = now;
        self.clipboard_capture_once();
    }

    /// 检查一次剪贴板：序列号变化 → 读取文件列表（CF_HDROP）或文本（CF_UNICODETEXT）。
    /// 隐私：`ExcludeClipboardContentFromMonitorProcessing` / `CanIncludeInClipboardHistory=0` → 跳过。
    /// 日志只记类型/长度/条数，不打印正文或路径内容（路径长度除外）。
    fn clipboard_capture_once(&mut self) -> bool {
        let seq = unsafe { GetClipboardSequenceNumber() };
        if seq == 0 || seq == self.clip_seq {
            return false;
        }
        if unsafe { OpenClipboard(Some(self.hwnd)) }.is_err() {
            return false; // 别的程序占用 → 不改 clip_seq，下次再试
        }
        struct CloseGuard;
        impl Drop for CloseGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = CloseClipboard();
                }
            }
        }
        let _guard = CloseGuard;
        // 敏感格式过滤（密码管理器 / Windows 剪贴板历史排除标记）。
        let excluded = unsafe {
            let s1 = to_wide("ExcludeClipboardContentFromMonitorProcessing");
            let f1 = RegisterClipboardFormatW(PCWSTR::from_raw(s1.as_ptr()));
            let s2 = to_wide("CanIncludeInClipboardHistory");
            let f2 = RegisterClipboardFormatW(PCWSTR::from_raw(s2.as_ptr()));
            clipboard_flag_u32(f1).map_or(false, |v| v != 0)
                || clipboard_flag_u32(f2).map_or(false, |v| v == 0)
        };
        if excluded {
            self.clip_seq = seq;
            crate::logline!("clipboard skip sensitive (excluded by source format flag)");
            return false;
        }
        let mut added = false;
        let mut kind = "none";
        let mut count = 0usize;
        // 1) 文件列表优先（资源管理器 Ctrl+C）。
        if unsafe { IsClipboardFormatAvailable(CF_HDROP.0 as u32) }.is_ok() {
            if let Ok(h) = unsafe { GetClipboardData(CF_HDROP.0 as u32) } {
                if !h.0.is_null() {
                    let hdrop = HDROP(h.0);
                    let mut paths = read_hdrop_paths(hdrop, 200);
                    if !paths.is_empty() {
                        count = paths.len();
                        if let Some(id) = self.clipboard.add_files(
                            &paths,
                            clipboard::ClipKind::Files,
                            unix_now_ms(),
                        ) {
                            self.clipboard.save();
                            self.rebuild_clip_view();
                            added = true;
                            kind = "files";
                            crate::logline!(
                                "clipboard capture kind=files n={} id={} entries={}",
                                count,
                                id,
                                self.clipboard.len()
                            );
                        }
                        paths.clear();
                    }
                }
            }
        }
        // 2) 文本（CF_UNICODETEXT）。
        if !added && unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32) }.is_ok() {
            if let Ok(h) = unsafe { GetClipboardData(CF_UNICODETEXT.0 as u32) } {
                if !h.0.is_null() {
                    let p = unsafe { GlobalLock(HGLOBAL(h.0)) };
                    if !p.is_null() {
                        let mut len = 0usize;
                        unsafe {
                            while *(p as *const u16).add(len) != 0 && len < 200_000 {
                                len += 1;
                            }
                        }
                        let slice = unsafe { std::slice::from_raw_parts(p as *const u16, len) };
                        let text = String::from_utf16_lossy(slice);
                        unsafe {
                            let _ = GlobalUnlock(HGLOBAL(h.0));
                        }
                        let trimmed = text.trim();
                        if !trimmed.is_empty() {
                            count = trimmed.chars().count();
                            if let Some(id) = self.clipboard.add_text(trimmed, unix_now_ms()) {
                                self.clipboard.save();
                                self.rebuild_clip_view();
                                added = true;
                                kind = "text";
                                crate::logline!(
                                    "clipboard capture kind=text chars={} id={} entries={}",
                                    count,
                                    id,
                                    self.clipboard.len()
                                );
                            }
                        }
                    }
                }
            }
        }
        self.clip_seq = seq;
        if added {
            self.clip_poll_tick = tick64();
            if self.active_tab == media_card::PanelTab::Clipboard {
                self.list_scroll = 0; // 新条目置顶
                self.after_clip_list_changed();
            } else {
                self.dirty = true;
            }
            crate::logline!(
                "clipboard history append kind={} count={} entries={} tab={}",
                kind,
                count,
                self.clipboard.len(),
                self.active_tab.label()
            );
        }
        added
    }

    /// 写文本到系统剪贴板（CF_UNICODETEXT）。成功后调用方 `mark_clipboard_written()`。
    fn clipboard_set_text(&mut self, text: &str) -> bool {
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = wide.len() * 2;
        unsafe {
            let Ok(hglobal) = GlobalAlloc(GMEM_MOVEABLE, bytes) else {
                return false;
            };
            let p = GlobalLock(hglobal);
            if p.is_null() {
                let _ = GlobalFree(Some(hglobal));
                return false;
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, p as *mut u8, bytes);
            let _ = GlobalUnlock(hglobal);
            if OpenClipboard(Some(self.hwnd)).is_err() {
                let _ = GlobalFree(Some(hglobal));
                return false;
            }
            let ok = EmptyClipboard().is_ok()
                && SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(hglobal.0))).is_ok();
            let _ = CloseClipboard();
            if !ok {
                let _ = GlobalFree(Some(hglobal));
            }
            ok
        }
    }

    /// 写文件列表到系统剪贴板（CF_HDROP；DROPFILES + UTF-16 路径双 NUL 结尾）。
    fn clipboard_set_files(&mut self, paths: &[String]) -> bool {
        let wides: Vec<Vec<u16>> = paths
            .iter()
            .take(clipboard::K_MAX_FILES)
            .map(|p| p.encode_utf16().chain(std::iter::once(0)).collect())
            .collect();
        if wides.is_empty() {
            return false;
        }
        let header = std::mem::size_of::<DROPFILES>();
        let payload: usize = wides.iter().map(|w| w.len() * 2).sum::<usize>() + 2;
        let total = header + payload;
        unsafe {
            let Ok(hglobal) = GlobalAlloc(GMEM_MOVEABLE, total) else {
                return false;
            };
            let p = GlobalLock(hglobal);
            if p.is_null() {
                let _ = GlobalFree(Some(hglobal));
                return false;
            }
            let df = DROPFILES {
                pFiles: header as u32,
                pt: POINT { x: 0, y: 0 },
                fNC: false.into(),
                fWide: true.into(),
            };
            std::ptr::write(p as *mut DROPFILES, df);
            let mut off = header;
            for w in &wides {
                let b = w.len() * 2;
                std::ptr::copy_nonoverlapping(w.as_ptr() as *const u8, (p as *mut u8).add(off), b);
                off += b;
            }
            *(p as *mut u8).add(off) = 0;
            *(p as *mut u8).add(off + 1) = 0;
            let _ = GlobalUnlock(hglobal);
            if OpenClipboard(Some(self.hwnd)).is_err() {
                let _ = GlobalFree(Some(hglobal));
                return false;
            }
            let ok = EmptyClipboard().is_ok()
                && SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(hglobal.0))).is_ok();
            let _ = CloseClipboard();
            if !ok {
                let _ = GlobalFree(Some(hglobal));
            }
            ok
        }
    }

    /// 用默认程序打开拖入的暂存文件；返回成功打开的数量。
    fn open_clip_paths(&mut self, paths: &[String]) -> usize {
        let mut ok = 0usize;
        let verb = to_wide("open");
        for p in paths.iter().take(clipboard::K_MAX_FILES) {
            let w = to_wide(p);
            let r = unsafe {
                ShellExecuteW(
                    Some(self.hwnd),
                    PCWSTR::from_raw(verb.as_ptr()),
                    PCWSTR::from_raw(w.as_ptr()),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                )
            };
            if r.0 as isize > 32 {
                ok += 1;
            }
        }
        ok
    }

    /// WM_DROPFILES：读 HDROP 路径 → 暂存（与 `--test-drop-files` 共用 `accept_dropped_files`）。
    fn on_drop_hdrop(&mut self, hdrop: HDROP) {
        let paths = read_hdrop_paths(hdrop, 200);
        unsafe { DragFinish(hdrop) };
        self.accept_dropped_files(paths, "WM_DROPFILES");
    }

    /// 接收拖入的文件：记入「拖入」暂存 + 自动切到剪贴板页（折叠时展开）+ Toast。
    fn accept_dropped_files(&mut self, paths: Vec<String>, source: &str) {
        let clean: Vec<String> = paths
            .into_iter()
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
        if clean.is_empty() {
            crate::logline!("drop files: empty source={source}");
            return;
        }
        let n = clean.len();
        let id = self
            .clipboard
            .add_files(&clean, clipboard::ClipKind::Dropped, unix_now_ms());
        if id.is_some() {
            self.clipboard.save();
            self.rebuild_clip_view();
        }
        // 切到剪贴板页（新条目置顶）；折叠态拖入则展开显示。
        let was_expanded = self.expanded;
        if !self.animating {
            self.active_tab = media_card::PanelTab::Clipboard;
            self.list_scroll = 0;
            self.list_hover = media_card::ListHover::None;
            self.list_pressed = None;
            if was_expanded {
                let changed = self.refresh_adaptive_height();
                if changed && self.panel_active() {
                    self.apply_layout(self.progress.value);
                }
            } else {
                self.refresh_adaptive_height();
                self.set_expanded_state(true);
            }
        }
        self.set_toast(crate::i18n::t(crate::i18n::K_TOAST_FILE_STAGED), K_TOAST_MS);
        self.dirty = true;
        crate::logline!(
            "drop files source={} n={} id={:?} entries={} tab={} expanded={}",
            source,
            n,
            id,
            self.clipboard.len(),
            self.active_tab.label(),
            was_expanded as i32
        );
    }

    /// v0.16.1：把剪贴板页条目**拖出去**（文件 → CF_HDROP；文本 → CF_UNICODETEXT；OLE DoDragDrop，阻塞到放下/取消）。
    fn start_clip_drag_out(&mut self, idx: usize) {
        let Some(entry) = self.clipboard.entries().get(idx).cloned() else {
            return;
        };
        let (paths, text): (Vec<String>, Option<String>) = match entry.kind {
            clipboard::ClipKind::Text => (Vec::new(), Some(entry.text.clone())),
            clipboard::ClipKind::Files | clipboard::ClipKind::Dropped => (entry.paths.clone(), None),
        };
        crate::logline!(
            "clipboard drag-out start idx={} kind={} n={} chars={}",
            idx,
            entry.kind.as_str(),
            paths.len(),
            text.as_ref().map(|t| t.chars().count()).unwrap_or(0)
        );
        let (hr, effect) = dragout::drag_out(self.hwnd, &paths, text.as_deref());
        crate::logline!(
            "clipboard drag-out end idx={} kind={} hr=0x{:08X} effect={}",
            idx,
            entry.kind.as_str(),
            hr as u32,
            effect
        );
        self.dirty = true;
    }

    /// 列表行 hover（消息行可点击 → 手型；待办行删除 × 高亮）；hit tick 调用。
    fn update_list_hover(&mut self) {
        let hover = self.compute_list_hover();
        // v0.26.15：光标统一在 hit_tick_inner（随两处 hover 更新后）与 WM_SETCURSOR 实时设置；
        // 这里不再自行 SetCursor，避免与功能区 hover 的先后顺序打架。
        if hover == self.list_hover {
            return;
        }
        self.list_hover = hover;
        crate::logline!("list hover -> {:?}", hover);
        if !self.animating {
            self.render();
        }
    }

      fn compute_list_hover(&self) -> media_card::ListHover {
          // v0.26.2：展开/切 tab 动画期也可 hover（按当前可见轮廓 + 目标布局），出现即可交互。
          if !self.render_content_active() || self.active_tab == media_card::PanelTab::Media {
              return media_card::ListHover::None;
          }
        let Some(layout) = self.list_layout_dip() else { return media_card::ListHover::None };
        let Some(pt) = self.cursor_point() else { return media_card::ListHover::None };
          let Some((x, y)) = self.screen_pt_to_panel_dip(pt) else {
              return media_card::ListHover::None;
          };
          // v0.26.1：剪贴板标题行右上角扩展入口（在列表区之外，先于 list.contains 判定）。
          if self.active_tab == media_card::PanelTab::Clipboard {
              if let Some((rect, _)) = self.clipboard_ext_action(&layout) {
                  if rect.inflate(2.0).contains(x, y) {
                      return media_card::ListHover::TitleAction;
                  }
              }
          }
          if !layout.list.contains(x, y) {
            return media_card::ListHover::None;
        }
        let idx = ((y - layout.list.top) / layout.row_h.max(1.0)).floor().max(0.0) as usize;
        if self.active_tab == media_card::PanelTab::Messages {
            // v0.6.9：消息行可点击（跳转来源应用/对话）→ hover 高亮 + 手型。
            if idx < layout.visible_rows.min(self.notices.len().saturating_sub(self.list_scroll)) {
                return media_card::ListHover::Notice(idx);
            }
            return media_card::ListHover::None;
        }
          // v0.16.0：剪贴板行整行可点（复制/打开）+ 右侧删除 ×。
          if self.active_tab == media_card::PanelTab::Clipboard {
              // v0.26.1：扩展视图打开时只有插件块可 hover（区段头只读）；否则按剪贴板历史行处理。
              if self.clipboard_ext_open && !self.clipboard_ext.is_empty() {
                  let ext = self.clip_ext_entries();
                  let n = ext.len().saturating_sub(self.list_scroll);
                  if idx < layout.visible_rows.min(n) {
                      let (vi, block) = ext[self.list_scroll + idx];
                      if let (Some(slot), Some(b)) = (self.clipboard_ext.get(vi), block) {
                          if slot.block_clickable(b) {
                              return media_card::ListHover::Notice(idx);
                          }
                      }
                  }
                  return media_card::ListHover::None;
              }
              let n = self.clipboard.len().saturating_sub(self.list_scroll);
              if idx < layout.visible_rows.min(n) {
                  if layout.remove_rect(idx).contains(x, y) {
                      return media_card::ListHover::Remove(idx);
                  }
                  return media_card::ListHover::Notice(idx);
              }
              return media_card::ListHover::None;
          }
          // v0.21.0：插件原生页 —— 只有带 command 的行可点（手型 + hover 高亮）；只读行不高亮。
            if self.active_tab == media_card::PanelTab::Plugins {
                let Some(slot) = self.active_slot_view() else { return media_card::ListHover::None };
                // v0.26.4：卡片行按列分别 hover（part=0 左 / 1 右）；其余块沿用整行 Notice。
                let grid = slot.tile_row_count();
                let n = slot.block_count().saturating_sub(self.list_scroll);
                if idx < layout.visible_rows.min(n) {
                    let bidx = self.list_scroll + idx;
                    if bidx < grid {
                        if let Some(col) = layout.tile_col_at(idx, x, y) {
                            let ti = bidx * 2 + col as usize;
                            if slot.tiles.get(ti).map(|t| t.command.is_some()).unwrap_or(false) {
                                return media_card::ListHover::Tile(idx, col);
                            }
                        }
                        return media_card::ListHover::None;
                    }
                    if slot.block_clickable(bidx) {
                        return media_card::ListHover::Notice(idx);
                    }
                }
              return media_card::ListHover::None;
          }
        if idx < layout.visible_rows.min(self.todo.items().len().saturating_sub(self.list_scroll))
            && layout.remove_rect(idx).contains(x, y)
        {
            media_card::ListHover::Remove(idx)
        } else {
            media_card::ListHover::None
        }
    }

    /// 把 `list_scroll` 夹到当前布局允许的范围（删除/切换/数据变化后调用）。
    fn clamp_list_scroll(&mut self) {
        let Some(layout) = self.list_layout_dip() else { return };
        if self.list_scroll > layout.max_scroll {
            let old = self.list_scroll;
            self.list_scroll = layout.max_scroll;
            crate::logline!("list scroll clamped {} -> {} max={}", old, self.list_scroll, layout.max_scroll);
        }
    }

    /// 滚轮处理：只在「展开稳定 && 列表页 && 光标在 list 矩形内」时滚动 ±1 行。
    ///
    /// 返回 true = 已处理（调用方吞掉 WM_MOUSEWHEEL）；false = 交回 DefWindowProc（面板其它区域行为不变）。
      fn on_mouse_wheel(&mut self, wp: WPARAM, lp: LPARAM) -> bool {
          let delta = ((wp.0 as u32 >> 16) & 0xFFFF) as u16 as i16;
          if delta == 0 || !self.render_content_active() || self.active_tab == media_card::PanelTab::Media {
              return false;
          }
        let Some(layout) = self.list_layout_dip() else { return false };
        // WM_MOUSEWHEEL 的 lParam 是屏幕坐标（有符号 16 位）。
        let sx = (lp.0 as u32 & 0xFFFF) as i16 as i32;
        let sy = ((lp.0 as u32 >> 16) & 0xFFFF) as i16 as i32;
        let Some((x, y)) = self.screen_pt_to_panel_dip((sx, sy)) else { return false };
        if !layout.list.contains(x, y) {
            return false;
        }
        let step: i32 = if delta > 0 { -1 } else { 1 };
        let before = self.list_scroll;
        let after = (before as i32 + step).clamp(0, layout.max_scroll as i32) as usize;
        if after != before {
            self.list_scroll = after;
            crate::logline!(
                "list wheel tab={} delta={} offset {} -> {} (visible={} total={} max={})",
                self.active_tab.label(),
                delta,
                before,
                after,
                layout.visible_rows,
                self.active_list_len(),
                layout.max_scroll
            );
            self.dirty = true;
            if !self.animating {
                self.render();
            }
        } else {
            crate::logline!(
                "list wheel tab={} delta={} offset={} at_bound (total={} max={})",
                self.active_tab.label(),
                delta,
                before,
                self.active_list_len(),
                layout.max_scroll
            );
        }
        true
    }

    fn frame_tick(&mut self) {
        let now = tick64();
        let t_frame = qpc();
        // v0.6.8 自动弹出：展开/收起动画必须在**帧首（动画步进之前）**启动。
        // 否则同一帧末尾的 `if animating && !size_moving` 会把刚启动的动画误判为"已结束"
        // （瞬间跳变、丢动画；v0.6.8 首轮验收实测踩到）。
        if let Some((app, title, prev_tab, stay_ms)) = self.auto_pop_open_pending.take() {
            self.active_tab = media_card::PanelTab::Messages;
            self.list_scroll = 0;
            self.set_expanded_state(true);
            self.dirty = true;
            crate::logline!(
                "auto-pop open app='{app}' title='{title}' prev_tab={} stay_ms={stay_ms} (frame-start expand, 动画期实时抓屏)",
                prev_tab.label()
            );
        }
        if self.auto_pop_collapse_pending {
            self.auto_pop_collapse_pending = false;
            self.set_expanded_state(false);
            crate::logline!("auto-pop collapse start (frame-start close anim)");
        }
        // v0.6.9：点击跳转成功后的收起也在帧首执行（否则窗口不缩回胶囊，见字段注释）。
        if self.jump_collapse_pending {
            self.jump_collapse_pending = false;
            self.set_expanded_state(false);
            crate::logline!("notice jump collapse start (frame-start close anim)");
        }
        // task-60c：拖动起手尖峰定位用（--perf-log 时逐 tick 记录）。
        let mut tick_applied = false;
        let mut tick_gap_us = 0.0f64;
        if self.perf.enabled {
            let t = t_frame;
            if self.perf.last_frame_tick_qpc != 0 {
                let d = self.perf.us(t - self.perf.last_frame_tick_qpc);
                tick_gap_us = d;
                self.perf.frame_ticks_us.push(d);
            }
            self.perf.last_frame_tick_qpc = t;
        }
        let mut size_moving = false;
        if self.animating {
            // task-50：用 QPC 真实 dt 喂 spring（不再用名义 16ms），定时器抖动不会让动画变速。
            let dt_real_us = if self.anim_last_tick_qpc == 0 {
                qpc_us(t_frame - self.anim_start_qpc)
            } else {
                qpc_us(t_frame - self.anim_last_tick_qpc)
            }
            .clamp(1_000.0, 50_000.0);
            self.anim_last_tick_qpc = t_frame;
            // task-50b：时间均匀放慢 k 倍（保持原观感时长；帧率仍是 60fps，缓动形状不变）。
            let dt_eff_us = dt_real_us * self.anim_time_scale;
            self.anim_dt_us_last = dt_eff_us;
            size_moving = self.progress.step(dt_eff_us / 1_000_000.0);
            // v0.15.0：切 tab 高度弹簧（独立时间缩放；progress 恒 1.0 不动）。
            if let Some(ra) = self.resize_anim.as_mut() {
                let dt_resize = dt_real_us * ra.time_scale / 1_000_000.0;
                if ra.spring.step(dt_resize) {
                    size_moving = true;
                }
            }
        } else {
            self.anim_dt_us_last = 0.0;
        }
        let tuck_moving = self.step_tuck(now);
        if self.animating || tuck_moving {
            // v0.5.7：展开/收起动画期间**实时抓屏**再渲染——不能冻结动画开始前的最后一帧再缩放。
            // 动画期窗口固定在 stage 尺寸（Phase-1），区域拷贝 ~1MB/帧、60fps 下约 60MB/s，可接受。
            if self.animating {
                let (rs_w, rs_h) = self.stage_size_dev();
                self.capture
                    .set_region_rect(self.anchor.0 - rs_w / 2, self.anchor.1, rs_w, rs_h);
                self.poll_capture();
            }
            self.apply_layout(self.progress.value);
            self.dirty = false;
            self.render_reason = b'A';
            self.render();
            if self.hide_until_stage_ready {
                // 首帧已 Present → 现在显示窗口：DWM 第一次合成即为正确的 stage 首帧（不再闪旧表面/拉伸帧）。
                // v0.20.3b：Present 可能还在队列里；先 DwmFlush 确保首帧已被 DWM 合成/接管，再显示窗口，
                // 否则 ShowWindow 瞬间 DWM 仍可能拿旧（收起）表面按新窗口几何显示。
                unsafe {
                    let _ = DwmFlush();
                }
                self.hide_until_stage_ready = false;
                unsafe {
                    let _ = ShowWindow(self.hwnd, SHOW_WINDOW_CMD(4)); // SW_SHOWNOACTIVATE
                }
                if let Some(a) = self.tuck_anim.as_mut() {
                    // v0.26.20：隐藏的准备时间不计入 tuck 240ms；显示完整当前形态后才开始计时。
                    a.start_tick = tick64();
                    crate::logline!(
                        "stage enter show (tuck): revealed full-size first frame after Present+DwmFlush; tuck_t={:.3} clock reset",
                        self.tuck_t
                    );
                } else {
                    logline!("stage enter show (expand): revealed after first animation frame presented + DwmFlush");
                }
            }
        }
        // v0.5.9 自适应界面：内容/设置在后台变化（新通知、歌词到达、切歌）→ 重算展开高度。
        // 展开稳定态下同一帧内 `apply_layout`（改窗口尺寸）+ 置脏重绘 → 不留旧尺寸、不闪。
        // 动画/tuck 过渡期间冻结目标（避免 stage 尺寸与面板目标中途打架；动画结束那帧再补重算）。
        if !self.animating && self.tuck_anim.is_none() {
            let adaptive_changed = self.refresh_adaptive_height();
            if adaptive_changed && self.panel_active() {
                self.apply_layout(self.progress.value);
                // 面板变矮/变高都可能改变列表可见行数 → 滚动偏移重新夹取（列表页之外是 no-op）。
                self.clamp_list_scroll();
                self.dirty = true;
            }
        }
        // task-60e：告诉抓屏层"当前运动区域"——稳态抓帧时顺带把该区域刷进区域快照，
        // 动画开始时快照就是当前桌面内容（帧龄 ≤ 一个抓屏周期），无需 BitBlt 刷新。
        if !self.animating && self.tuck_anim.is_none() {
            let (rs_w, rs_h) = self.stage_size_dev();
            self.capture
                .set_region_rect(self.anchor.0 - rs_w / 2, self.anchor.1, rs_w, rs_h);
            self.poll_capture();
        }
        // 连续帧流的合并渲染（poll_capture 里登记的 pending）：
        // task-60b：pending 帧的渲染合并间隔 = 展开/交互态 16.7ms（60fps，内容实时）；收起空闲 100ms（省 CPU）。
        if self.cap_render_pending
            && self.last_render_qpc != 0
            && qpc_us(qpc() - self.last_render_qpc) >= self.cap_render_gap_us()
        {
            self.cap_render_pending = false;
            self.render_reason = b'C';
            self.render();
        }
        // task-57：拖动位置合并到帧节拍——每帧至多 1 次 SetWindowPos + 1 次 fill + 1 次 render，
        // **位置与内容同帧生效**。根因（实测）：mousemove 可达 500~1000/s，逐事件 SetWindowPos 让
        // DWM 被高频触发、每渲染帧采样到的位移忽大忽小（120/180/220/1080px）→ 抽搐；
        // 且每事件 ~1.1ms apply 成本在极快拖动时吃掉 60fps 预算（500 事件/s 时 CPU 71%）。
        if self.drag.active {
            if let Some(anchor) = self.drag.pending_anchor.take() {
                self.anchor = anchor;
                self.clamp_anchor(); // 每帧一次钳制（事件路径不再逐事件钳制/查询工作区）
                let t_apply = qpc();
                self.apply_layout(self.progress.value);
                let apply_us = self.perf.us(qpc() - t_apply);
                // 跨显示器：缓存纹理属于旧屏，拖动期间不重填（冻住旧图，好过画错位），松手后重建抓屏。
                let mon =
                    unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) }.0 as isize;
                if mon != self.capture_monitor && !self.monitor_changed {
                    self.monitor_changed = true;
                    logline!(
                        "drag crossed monitor from=0x{:X} to=0x{:X} (backdrop frozen until drop)",
                        self.capture_monitor as usize,
                        mon as usize
                    );
                }
                if self.perf.enabled {
                    self.perf.applies += 1;
                    self.perf.apply_us.push(apply_us);
                    logline!(
                        "perf ev apply t_ms={:.1} win=({}, {}) apply_us={:.1}",
                        self.perf.us(qpc() - self.perf.t_start) / 1000.0,
                        anchor.0,
                        anchor.1,
                        apply_us
                    );
                }
                // task-60b 优先级2：拖动期**恢复区域抓屏**（每帧只拷 ~1MB），玻璃内容随桌面实时变化，
                // 不再冻结在起手快照。抓不到新帧（桌面静止/跨显示器/DDA 未就绪）时回退"起手快照按当前位置
                // 重填"，保证 content_err=0 与画面正确性不退化。
                let live =
                    if self.drag_live_capture && !self.monitor_changed && self.capture_live_ready()
                    {
                        let got = self.capture_acquire(
                            self.win_w.max(1),
                            self.win_h.max(1),
                            0,
                        );
                        if self.perf.enabled {
                            self.perf.acquires += 1;
                            if got {
                                self.perf.acquired += 1;
                            }
                        }
                        got
                    } else {
                        false
                    };
                if live {
                    // 区域拷贝已按当前窗口矩形填好 → Present 时 位置=内容（与稳态 region 路径一致）。
                    self.win_at_fill = self.anchor;
                    self.capture_probe();
                } else {
                    // 回退：标记 stale，render() 内的 fill_stale 按当前窗口矩形从起手快照重填。
                    self.capture.mark_stale();
                }
                self.dirty = false;
                self.render_reason = b'D';
                self.render();
                tick_applied = true;
            }
        }
        // v0.4：SMTC 媒体轮询（展开 500ms / 收起 2s；搭本 tick 节拍，不新增定时器/线程）。
        self.poll_media(now);
        // v0.5.13：验收钩子（到点切换歌词位置，触发滚动动画）→ 再推进歌词动画/重绘登记。
        self.poll_test_lyric_seek(qpc_us(qpc()));
        // v0.6.1：歌词偏移变化（设置窗热改 / 测试钩子）→ 打一行 `lyric offset ms=..`。
        self.log_lyric_offset_if_changed();
        // v0.5.13：歌词本地位置外推 + 逐字擦除/滚动动画 → 画面真的变了才置 dirty（30fps 节流）。
        self.step_lyrics();
        // v0.5.1：应用音量门控（target 幂等 + 前台 8Hz；纯缓存读，无 COM）。
        self.poll_volume(now);
        // v0.5：消息列表数据轮询（v050-notify 的控制器非阻塞 try_take）。
        self.poll_notices(now);
        // v0.6.13：独立消息通道（shell hook 闪动 + UIA 快照；后台线程，非阻塞）。
        self.poll_channels(now);
        self.poll_qq_notify(now);
        // v0.13.0：本地推送（回环 HTTP 队列 → 消息列表 + 自动弹出；见 `push.rs`）。
        self.poll_push(now);
        // v0.18.0：外接插件事件（notify/status/log/tick；见 `plugin.rs`）。
        self.poll_plugins(now);
        // v0.6.8：新消息自动弹出（6s 到点收起 / 用户接管取消 / 收完恢复 tab）。
        self.tick_auto_pop(now);
        // v0.6.9：点击消息行跳转结果（成功收起岛 / 失败保持展开）。
        self.poll_jump_result();
        // v0.6.8 验收钩子：--dump-at 多点 dump（拍完才退出）。
        self.poll_dump_at(now);
        // v0.4 进度条拖动 / seek 提示：
        // - 卡片不可见（收起 / 动画 / 会话消失）→ 强制取消拖动态（不 seek；`media_state` 没被改过）；
        // - 提示淡入淡出（α 进 `CardPartialKey` → 只重画进度块，~30Hz）；
        // - `--test-progress-drag` / `--test-volume-drag` 合成拖动状态机（验收钩子，默认关）。
        if !self.card_active() && self.card_volume_drag.take().is_some() {
            crate::logline!("vol drag dropped (card no longer visible)");
            // 按下的那次点击仍然算「卡片上的按下」：松手不收起。
            self.card_bg_pressed = true;
        }
        if !self.card_active() && self.card_progress_drag.take().is_some() {
            crate::logline!("media progress drag dropped (card no longer visible)");
            // 按下的那次点击仍然算「卡片上的按下」：松手不收起。
            self.card_bg_pressed = true;
        }
        self.poll_seek_hint(now);
        self.poll_seek_check(now);
        self.poll_test_progress_drag(now);
        self.poll_test_volume_drag(now);
        self.poll_test_volume_toggle_mute();
        // v0.4 卡片验收钩子：首帧卡片画出后强制一次局部进度重绘（与 --card-no-partial 的整层重绘做 A/B）。
        if self.test_card_nudge && !self.test_card_nudged && self.card_active() && self.last_render_qpc != 0 {
            self.test_card_nudged = true;
            if let Some(text) = &self.text {
                text.test_nudge_progress();
            }
            self.dirty = true;
            crate::logline!("test hook: card progress nudge -> next draw uses partial progress redraw");
        }
        // v0.5.13 歌词验收钩子：首帧歌词画出后强制一次**歌词块局部重绘**（与整层重绘 A/B MAE=0）。
        if self.test_lyric_nudge
            && !self.test_lyric_nudged
            && self.card_active()
            && self.last_render_qpc != 0
            && self.lyric_source().map_or(false, |l| l.synced && !l.lines.is_empty())
        {
            self.test_lyric_nudged = true;
            if let Some(text) = &self.text {
                text.test_nudge_lyrics();
            }
            self.dirty = true;
            crate::logline!(
                "test hook: lyric nudge -> next draw uses lyrics partial redraw (pos={}ms)",
                self.lyric_pos_now()
            );
        }
        // v0.14.0：胶囊频谱可见性/日志（媒体播放 + 收起 + 采集就绪；切态时置 dirty 并立即排帧）。
        self.tick_spectrum(now);
        // 渲染不再依赖「抓到新 DDA 帧」，所以拖动时背景永远跟手。
        if self.dirty {
            let now_qpc = qpc();
            if self.last_render_qpc == 0
                || qpc_us(now_qpc - self.last_render_qpc) >= self.min_render_gap_us()
            {
                self.dirty = false;
                self.render_reason = b'D';
                self.render();
            }
        }
        if self.animating && !size_moving {
            self.animating = false;
            // v0.15.0：切 tab 高度过渡结束 → 清 resize_anim；随后的 apply_layout 直接落到目标高度
            // （stage 退出，窗口 = 新 tab 的展开尺寸）。
            if let Some(ra) = self.resize_anim.take() {
                crate::logline!(
                    "tab resize anim end h_css={} -> {} (spring={:.4} target_ms={:.0})",
                    ra.from_h_css,
                    ra.to_h_css,
                    ra.spring.value,
                    ra.target_ms
                );
            }
            // v0.5.9：动画期间冻结了自适应高度（内容可能在动画中变化）→ 收敛这一帧补一次重算，
            // 让随后的 apply_layout 直接落到正确尺寸（不出现「先停在旧高、下一帧再跳」）。
            let adaptive_changed = self.refresh_adaptive_height();
            if adaptive_changed {
                logline!("adaptive expandedH applied on animation end (v0.5.9)");
            }
            // task-60 Phase 1：动画结束 → 窗口从 stage 一次性缩回最终面板尺寸（本段动画唯一一次 resize），
            // 之后按最终面板尺寸补一次区域填充并渲染（文字恢复绘制，面板外 stage 区域不存在了）。
            self.apply_layout(self.progress.value);
            self.sync_capture();
            let (fw, fh) = (self.win_w.max(1), self.win_h.max(1));
            self.capture_fill_now(fw, fh);
            self.render_reason = b'A';
            self.render();
            self.anims_done += 1;
            // --dump-after-anims N：只在第 N 段动画结束后 dump（未指定则保持旧行为：每段结束都可 dump）。
            let dump_due = match self.dump_after_anims {
                Some(n) => self.anims_done >= n,
                None => true,
            };
            // v0.12.1 验收钩子修正：`--dump-anim-seq` / `--dump-anim-frame` 已在动画帧上 dump 并
            // PostQuit 时，本帧末尾的动画结束自动 `--dump` 不得再覆盖同一路径（旧行为：收敛帧
            // 的动画帧 dump 被静态帧 dump 覆盖，f32 只能拿到 510×57 静态帧）。
            if self.dump_path.is_some()
                && dump_due
                && !self.dump_anim_seq_taken
                && !self.dump_anim_taken
            {
                if self.dump_delay_ms > 0 {
                    // 验收钩子：给自动化拖拽留时间，之后再 dump。
                    unsafe {
                        SetTimer(Some(self.hwnd), K_TIMER_DUMP, self.dump_delay_ms, None);
                    }
                } else {
                    self.dump_now();
                }
            }
            logline!(
                "spring target={:.2} peak={:.4} dupTotal={}",
                self.progress.target,
                self.progress.peak,
                self.capture_frames_total()
            );
        }
        // v0.14.0：胶囊频谱 30fps 渲染节拍（只在收起稳定态 + 媒体播放 + 采集就绪；独立于 dirty / 120fps 上限）。
        // 条高（量化）变化 → 文字层收起层重画（reason=spectrum）；同值 → 仅合成（缓存命中）。
        if self.spectrum_visible()
            && self.last_render_qpc != 0
            && qpc_us(qpc() - self.last_render_qpc) >= self.spectrum_frame_gap_us()
        {
            self.dirty = false;
            self.render_reason = b'S';
            self.render();
        }
        // task-54：帧定时器**常驻**（抓屏轮询靠它驱动），周期随状态变化：
        //   - 动画 / 脏帧 / 拖动 / tuck 过渡：用户「帧率上限」（v0.8，默认 60fps）；
        //   - 展开空闲：同一上限（抓屏采样频率与 present 同口径）；
        //   - 收起空闲：慢档 5fps（上限远高于它，保持不变）；--test-capture-ms 钩子固定周期优先。
        if self.frame_timer_precise {
            let busy = self.animating
                || self.tuck_anim.is_some()
                || self.dirty
                || self.drag.active;
            // v0.8：动画/抓屏采样周期 = 用户帧率上限（生产）或 --test-fps 覆盖（测量）。
            let period_us = if busy {
                self.present_period_us()
            } else if let Some(ms) = self.capture_ms_override {
                ms as f64 * 1000.0
            } else if self.spectrum_visible() {
                // v0.14.0：胶囊频谱 30fps（不走 120fps 上限；用户帧率上限更低时跟随上限）。
                self.present_period_us().max(K_SPECTRUM_FRAME_US)
            } else if self.cap_tier == CapTier::Slow {
                self.cap_tier.period_ms() * 1000.0
            } else {
                self.present_period_us()
            };
            let elapsed_us = qpc_us(qpc() - t_frame);
            let due_us = (period_us - elapsed_us - K_FRAME_WAKE_LATENCY_US).max(1_000.0) as i64;
            self.arm_frame_timer(due_us);
            if self.perf.enabled {
                logline!(
                    "perf ev tick t_ms={:.1} tick_gap_us={:.0} elapsed_us={:.0} due_us={} period_us={:.0} rendered={} pending={}",
                    self.perf.us(t_frame - self.perf.t_start) / 1000.0,
                    tick_gap_us,
                    elapsed_us,
                    due_us,
                    period_us,
                    tick_applied as i32,
                    self.drag.pending_anchor.is_some() as i32
                );
            }
        } else if !self.frame_timer_on {
            // 回退（waitable timer 创建失败）：WM_TIMER 16ms 常驻，行为同旧版
            self.frame_timer_on = true;
            set_timer_resolution_1ms(true);
            unsafe {
                let _ = SetTimer(Some(self.hwnd), K_TIMER_FRAME, K_FRAME_MS, None);
            }
        }
        // task-50：一段动画（spring 收敛 / tuck 过渡）全部结束 → 打印逐帧统计。
        if self.perf.anim_kind != 0 && !self.animating && self.tuck_anim.is_none() {
            self.perf.end_anim();
        }
    }

    /// 把当前后缓冲导出成 BMP 并退出（--dump / --dump-delay-ms）。
    /// 把当前后缓冲导出成 BMP（**不退出**；`--dump` 与 v0.6.8 的 `--dump-at` 共用）。
    fn dump_image(&mut self, path: &Path) {
        self.sync_capture();
        // task-60：动画期窗口是 stage，dump 前按窗口（stage）尺寸重填，backbuffer 也是 stage 尺寸。
        // v0.5.8：与 v0.5.7 基线一致，dump 前总是重填一次（DDA: capture.fill_region 从 desktop 缓存；
        // WGC: 用同一份 DDA desktop 快照 copy 到 WGC 纹理 → --freeze-backdrop 门禁逐像素一致）。
        let (fw, fh) = (self.win_w.max(1), self.win_h.max(1));
        self.capture_fill_now(fw, fh);
        if std::env::var("MLAND_DEBUG_FILL_BMP").is_ok() {
            self.capture.debug_dump_desktop(
                &self.gfx.device,
                &self.gfx.context,
                &format!("filltest-snapshot-{}.bmp", std::process::id()),
            );
            if let Some(wg) = self.wgc.as_mut() {
                wg.debug_dump_capture(
                    &self.gfx.device,
                    &self.gfx.context,
                    &format!("filltest-capture-{}.bmp", std::process::id()),
                );
            }
        }
        self.render();
        match self.gfx.dump_back_buffer(path) {
            Ok((w, h)) => logline!("dumped {}x{} path={}", w, h, path.display()),
            Err(e) => logline!("dump failed path={} err={e}", path.display()),
        }
    }

    /// 把当前后缓冲导出成 BMP 并退出（--dump / --dump-delay-ms）。
    fn dump_now(&mut self) {
        if let Some(path) = self.dump_path.clone() {
            self.dump_image(&path);
        }
        unsafe { PostQuitMessage(0) };
    }

    fn hit_tick(&mut self) {
        let t_hit = qpc();
        self.hit_tick_inner();
        self.update_hit_rate();
        // task-60c tuck CPU 定位：hit 频率 20/s，若每次 ~0.6ms 就能解释 ~1.5% 空闲 CPU。
        if self.perf.enabled {
            self.perf.hit_us.push(qpc_us(qpc() - t_hit));
            if self.perf.hit_us.len() % 100 == 0 {
                let (a, p, m) = stat3(&self.perf.hit_us);
                logline!(
                    "perf hit_tick n={} avg_us={:.1} p95_us={:.1} max_us={:.1} loop_wakes={}",
                    self.perf.hit_us.len(),
                    a,
                    p,
                    m,
                    self.perf.loop_wakes
                );
                self.perf.hit_us.clear();
            }
        }
        // task-56：进入"用户在看"的状态（光标进入岛 / 展开 / 拖动 / 动画 / 预览 / 菜单 / 齿轮）
        // → **立即**升 60fps 并马上抓一帧渲染，绝不等 200ms 慢档网格（展开瞬间玻璃延迟 ≤33ms）。
        if self.cap_tier != CapTier::Fast && self.needs_fast_capture() {
            self.cap_tier = CapTier::Fast;
            logline!("capture rate -> 60fps (hover/expanded, immediate upgrade)");
            self.request_frame_soon();
        }
    }

    /// task-56：hit 定时器动态周期。空闲（收起、无悬停/拖动/动画/菜单/预览/齿轮）时 30ms，
    /// 其它时候 12ms（保持拖动/悬停手感）。只在周期变化时重装 SetTimer + 打日志。
    fn update_hit_rate(&mut self) {
        // task-60c：tuck 两种态（细线 / 拉出条）都用 50ms idle hit——
        // 内容只是指示条/小胶囊，拉出检测最多晚 50ms 完全可接受；
        // 若按 12ms 跑 hit_tick（~190µs × 83 次/s）会白烧 ~1.5% 空闲 CPU。
        let want_active = (self.cursor_inside && !self.tucked)
            || self.drag.active
            || self.card_progress_drag.is_some()
            || self.card_volume_drag.is_some()
            || self.animating
            || self.tuck_anim.is_some()
            || self.menu_open
            || self.preview.is_some()
            || self.bar_hover != media_card::PanelHover::None;
        let want_ms = if want_active { K_HIT_MS } else { K_HIT_IDLE_MS };
        if want_ms == self.hit_ms_current {
            return;
        }
        self.hit_ms_current = want_ms;
        unsafe {
            let _ = SetTimer(Some(self.hwnd), K_TIMER_HIT, want_ms, None);
        }
        logline!(
            "hit rate -> {}ms ({})",
            want_ms,
            if want_active { "active" } else { "idle" }
        );
    }


    fn hit_tick_inner(&mut self) {
        // task-56：hit 周期会在 12/30ms 间切换，inside_ms/outside_ms 必须按真实 dt 累加，
        // 否则悬停展开（hover_expand_secs）与自动收起（auto_collapse_secs）的计时会随周期漂移。
        let now_tick = tick64();
        let dt = if self.last_hit_tick == 0 {
            K_HIT_MS as u64
        } else {
            now_tick.saturating_sub(self.last_hit_tick).clamp(1, 200)
        };
        self.last_hit_tick = now_tick;
        // v0.7.0：显示器拓扑兜底轮询（2s）+ WM_DISPLAYCHANGE/WM_SETTINGCHANGE 置 dirty 后立即检查。
        if self.topology_dirty || now_tick.saturating_sub(self.topology_check_tick) >= K_TOPOLOGY_POLL_MS
        {
            let reason = if self.topology_dirty { "wm_message" } else { "poll_2s" };
            self.refresh_monitors(reason);
        }
        self.poll_settings_preview_expiry();
        self.poll_acceptance_hooks();
        // v0.16.0：剪贴板序列号轮询（内部 350ms 节流；未变化零成本）。
        self.clipboard_poll();
        self.update_bar_hover();
        self.update_list_hover();
        // v0.26.15：两处 hover 都更新完后按同一规则设光标（状态可因内容/滚动变化而变化，光标不一定移动）。
        set_hover_cursor(hover_wants_hand(self.bar_hover, self.list_hover));
        self.poll_toast();
        self.reload_test_input();
        let inside = self.cursor_on_island();
        if self.test_input.is_some() {
            self.poll_test_input(inside);
        } else if !self.no_hover {
            self.poll_global_input(inside);
        }
        let hover_mode = self.settings.expand_mode == settings::ExpandMode::Hover;
        let was_outside_ms = self.outside_ms;
        if inside {
            self.outside_ms = 0;
            self.outside_since_tick = 0;
            self.inside_ms = self.inside_ms.saturating_add(dt as i32);
            if !self.cursor_inside {
                self.cursor_inside = true;
                self.set_transparent_ex_style(false);
            }
            // v0.5.3：光标回到岛上 → 取消「离开后自动收起」计时（fly-island idlePlan：光标在岛上不计时）。
            if hover_mode && was_outside_ms > 0 && self.expanded {
                logline!(
                    "expand mode=hover re-enter cancel (was outside {}ms; auto-collapse cancelled)",
                    was_outside_ms
                );
            }
            // 展开面板在打开后被光标进入过（fly-island enteredRef，日志/语义留档）。
            if self.expanded {
                self.hover_entered = true;
            }
            // tuck 条悬停 → 拉出成正常收起态（细线 6px 高的命中放宽在 pt_on_island 内，保持原行为）
            if self.tucked && !self.tuck_out {
                self.tuck_out = true;
                self.tucked_hover_since = tick64();
                // fly-island：滑出会把普通悬停展开「解除武装」（要移出再回来），
                // 拉出后的展开交给下面的「停留再展开」独立计时（useTuckedHoverOpen）。
                if hover_mode && self.hover_armed {
                    logline!("expand armed=false (leave+return to re-arm) tuck pull-out");
                }
                self.hover_armed = false;
                self.start_tuck_anim(1.0);
                logline!("tuck pull-out");
            }
            if !self.no_hover && !self.expanded && !self.animating {
                // (A) Hover 模式：光标在收起胶囊上停留 ≥ hover_expand_secs → 展开。
                //     条件与 fly-island useHoverExpand 一致：已武装、无按压/拖动/输入窗/进度/音量拖动。
                let threshold = self.hover_expand_threshold_ms();
                if !self.tucked
                    && !self.drag.active
                    && !self.pressing
                    && !self.input_open
                    && self.card_progress_drag.is_none()
                    && self.card_volume_drag.is_none()
                    && hover_should_expand(hover_mode, self.expanded, self.hover_armed, self.inside_ms, threshold)
                {
                    logline!(
                        "expand mode=hover dwell_ms={} -> expand (threshold={}ms, hoverExpandSecs={})",
                        self.inside_ms,
                        threshold,
                        self.settings.hover_expand_secs
                    );
                    self.toggle();
                }
                // (B) tuck 拉出后停留 → 展开面板（fly-island useTuckedHoverOpen：先滑出再展开，
                //     阈值 = max(hover_expand_secs, 320ms)，Click 模式只拉出不展开）。
                if hover_mode
                    && self.tucked
                    && self.tuck_out
                    && self.tuck_anim.is_none()
                    && self.tucked_hover_since != 0
                    && !self.drag.active
                    && !self.pressing
                    && !self.input_open
                    && self.card_progress_drag.is_none()
                    && self.card_volume_drag.is_none()
                {
                    let dwell = tick64().saturating_sub(self.tucked_hover_since);
                    let need = (self.hover_expand_threshold_ms().max(0) as u64)
                        .max(K_TUCK_HOVER_MIN_OPEN_MS);
                    if dwell >= need {
                        logline!(
                            "expand mode=hover tucked dwell_ms={} -> expand (threshold={}ms)",
                            dwell,
                            need
                        );
                        self.leave_tuck_smooth();
                        self.set_expanded_state(true);
                    }
                }
            }
            return;
        }
        self.inside_ms = 0;
        self.outside_ms = self.outside_ms.saturating_add(dt as i32);
        // v0.5.3：光标离开岛 → 重新武装悬停展开（fly-island：armed 只在 inside=false 时恢复）。
        if hover_mode && !self.no_hover && !self.hover_armed {
            self.hover_armed = true;
            logline!("expand armed=true (cursor left island; hover can open again)");
        }
        if self.tucked_hover_since != 0 && !self.tucked {
            self.tucked_hover_since = 0;
        }
        if self.outside_since_tick == 0 {
            // 记录「刚离开岛」的真实时刻：贴边等待时间按真实时钟计，不受 hit 定时器周期误差影响。
            self.outside_since_tick = tick64();
            // v0.5.6 验收日志：展开后光标离开 → 自动收起计划（0 = 离开立即收起）。
            // 点击模式明确「不做自动收回」（用户要求），只记一条日志留档。
            let auto_ms = self.auto_collapse_threshold_ms();
            if hover_mode && self.expanded {
                logline!(
                    "expand mode=hover leave -> auto_collapse in {}ms (autoCollapseSecs={}{}, entered={})",
                    auto_ms,
                    self.settings.auto_collapse_secs,
                    if self.settings.auto_collapse_secs == 0 { ", 0=立即" } else { "" },
                    self.hover_entered
                );
            } else if self.settings.expand_mode == settings::ExpandMode::Click && self.expanded {
                logline!(
                    "expand mode=click leave -> no auto_collapse (click mode: collapse only via topbar zone/ESC/tray)"
                );
            }
        }
        if self.cursor_inside && self.outside_ms >= 120 {
            self.cursor_inside = false;
            self.set_transparent_ex_style(true);
        }
        // tuck 拉出后鼠标离开 → 按「贴边等待时间」设置缩回细线；
        // tuck_never=true 时整体跳过（永不贴边，离开也不缩回）。
        let delay_ms = self.settings.tuck_delay_ms().max(0) as u64;
        let outside_real_ms = tick64().saturating_sub(self.outside_since_tick);
        if self.tucked
            && self.tuck_out
            && !self.input_open
            && self.preview.is_none()
            && should_hide_tuck(self.settings.tuck_never, delay_ms, outside_real_ms)
        {
            self.tuck_out = false;
            self.tucked_hover_since = 0;
            self.start_tuck_anim(0.0);
            logline!("tuck hide after {}ms", delay_ms);
        }
        // v0.23.2：粘性贴边。从 tuck 拉出后若停留超过展开阈值 → 面板展开（tucked 已清零），
        // 或者点 tuck 条拉出并展开；此时鼠标离开只走「自动收起」回到普通胶囊，旧逻辑再也不会
        // 贴回顶部（用户感受：经常不贴边、永远不贴边）。只要 origin 是 tuck（tuck_sticky），
        // 在鼠标离开真实时长 ≥ 贴边等待、且岛不处于动画/拖动/输入/预览/菜单时自动 enter_tuck。
        let sticky_blocked = self.drag.active
            || self.pressing
            || self.input_open
            || self.preview.is_some()
            || self.menu_open;
        if should_sticky_tuck(
            self.tuck_sticky,
            self.tucked,
            self.animating,
            self.tuck_anim.is_some(),
            sticky_blocked,
            self.settings.tuck_never,
            delay_ms,
            outside_real_ms,
        ) {
            logline!(
                "sticky tuck auto after outside_real_ms={} (delay={}ms expanded={})",
                outside_real_ms,
                delay_ms,
                self.expanded as i32
            );
            self.enter_tuck();
            return;
        }
        // v0.5.3 展开后自动收起（仅 Hover 模式）：点击模式按用户要求「不做自动收回」，
        // 只能通过点顶栏 collapse 区 / ESC / 托盘菜单收起。
        // - v0.5.6：auto_collapse_secs = 0 → **移出岛上就立即收起**（不再是「不收起」）；
        // - 只有光标打开后确实进过面板（hover_entered）才计时收，托盘/快捷键打开不误收；
        // - 按住/拖动/进度/音量拖动/自动动画/输入窗模态/设置预览/tuck 期间推迟（fly-island pressingRef）。
        let auto_ms = self.auto_collapse_threshold_ms();
        if self.settings.expand_mode == settings::ExpandMode::Hover
            && !self.no_hover
            && self.hover_entered
            && idle_should_collapse(self.expanded, auto_ms, self.outside_ms)
            && !self.animating
            && !self.drag.active
            && !self.pressing
            && self.card_progress_drag.is_none()
            && self.card_volume_drag.is_none()
            && !self.tucked
            && !self.input_open
            && self.preview.is_none()
        {
            logline!(
                "expand idle collapse mode={} after outside_ms={} (autoCollapseSecs={}{})",
                self.settings.expand_mode.as_str(),
                self.outside_ms,
                self.settings.auto_collapse_secs,
                if self.settings.auto_collapse_secs == 0 { ", 0=立即" } else { "" }
            );
            self.toggle();
        }
    }

    /// 抓屏轮询（task-56 最终方案：按可见性两档）。由高精度 waitable timer 的 frame_tick 每 tick 调用。
    /// - 用户在看（悬停/展开/拖动/动画/预览/菜单/齿轮）→ FAST 60fps：内容延迟优先；
    /// - 收起空闲 → SLOW 5fps：小胶囊（510×57）没人盯玻璃背景更新，且 5fps 下每秒只有 5 次 Present，
    ///   自激回声帧也只有 ~5/s，回声环被自然压制（空闲 CPU ~1%）。
    /// 升档是"事件驱动、立即生效"的：hit_tick 检测到光标进入/展开等状态会立刻 request_frame_soon()，
    /// 不依赖 200ms 网格；连续帧流的渲染仍按用户帧率上限（展开/交互）合并控制 CPU。
    fn poll_capture(&mut self) {
        let t_tick = qpc();
        if self.perf.enabled {
            if self.perf.last_capture_tick_qpc != 0 {
                let d = self.perf.us(t_tick - self.perf.last_capture_tick_qpc);
                self.perf.capture_ticks_us.push(d);
            }
            self.perf.last_capture_tick_qpc = t_tick;
        }
        if !unsafe { IsWindowVisible(self.hwnd) }.as_bool() && !self.hide_until_stage_ready {
            return;
        }
        if self.freeze_backdrop {
            return; // 截图验证模式：背景冻结在首帧，避免 --no-exclude 时自捕获反馈
        }
        // 拖动期间不抓屏（背景只用缓存整屏纹理重填，避免每帧 33MB 拷贝）；
        // 缓存还没建立（启动即拖动 / 锁屏）时仍走抓屏兜底。
        if self.drag.active && self.capture.has_desktop() {
            return;
        }
        // v0.5.7：**展开/收起动画期间照常实时抓屏**——用户要求动画过程中屏幕内容也要实时渲染，
        // 不能只用动画开始前的一帧冻结纹理做缩放。动画期间窗口固定在 stage 尺寸（Phase-1），
        // 区域拷贝（~1MB/帧）成本可控；tuck 细线动画仍跳过（130×6 的指示条，不需要实时背景）。
        if self.tuck_anim.is_some() && self.capture.has_desktop() {
            return;
        }

        let fixed = self.capture_ms_override.is_some();
        // task-56：三档按"用户是否在看"分（升档已由 hit_tick 立即完成；这里负责降档/保持一致）：
        // - 悬停/拖动/动画/预览/菜单 → 60fps（交互，延迟优先）；
        // - 展开但光标不在岛内 → 30fps（在读内容，但玻璃背景静态，30fps 够）；
        // - 收起空闲 → 5fps（小胶囊没人盯背景更新，且压制自激回声环）。
        if !fixed {
            let want = if self.needs_fast_capture() {
                CapTier::Fast
            } else if self.expanded {
                CapTier::Medium
            } else {
                CapTier::Slow
            };
            if want != self.cap_tier {
                self.cap_tier = want;
                logline!(
                    "capture rate -> {} ({})",
                    want.fps_label(),
                    match want {
                        CapTier::Fast => "hover/expanded-interactive/drag/anim",
                        CapTier::Medium => "expanded idle",
                        CapTier::Slow => "collapsed idle",
                    }
                );
            }
        }
        let since_render_us = if self.last_render_qpc == 0 {
            f64::MAX
        } else {
            qpc_us(qpc() - self.last_render_qpc)
        };

        let got = if self.fake_frames {
            // 诊断钩子：模拟「每次轮询都拿到新帧」（不碰真实 DDA；DDA 被占用/锁屏时也能测负载）。
            self.capture.frames_5s += 1;
            self.capture.frames_total += 1;
            self.capture.mark_stale();
            true
        } else {
            // 跨显示器：旧 capture 抓的是旧屏，缓存纹理不能当新屏用（会画错位）。
            self.sync_capture_monitor();
            // 后端未就绪（WGC session 丢失 / DDA duplication 未开）→ 重试/重建；本 tick 返回。
            if !self.capture_source_ready() {
                return;
            }
            // task-59：稳态只把**岛窗口区域**从 DDA 帧拷进 capture（~1MB），不碰整屏 desktop。
            // task-60c A/B：--event-capture 时阻塞等下一帧就绪（最多到本 tick 周期末），
            // 让"帧就绪"而不是"固定 16.7ms 网格"决定处理时刻 → 预期帧龄/e2e 下降。
            let wait_ms = if self.event_capture {
                let period_us = self
                    .capture_ms_override
                    .map(|ms| ms as f64 * 1000.0)
                    .unwrap_or(self.cap_tier.period_ms() * 1000.0);
                let spent_us = qpc_us(qpc() - t_tick);
                ((period_us - spent_us).clamp(1_000.0, 16_667.0) / 1000.0) as u32
            } else {
                0
            };
            // v0.12.2：抓屏纹理 = 窗口（stage）尺寸；动画期必须按窗口尺寸拷整窗，
            // 不能用（上一帧）面板尺寸（否则 capture 被反复重建，且矩阵/快照对不上）。
            let got = self.capture_acquire(self.win_w.max(1), self.win_h.max(1), wait_ms);
            if self.perf.enabled {
                crate::logline!(
                    "dbg acq got={} anim={} panel={}x{} win={}x{} cap={}x{} cap_fmt={} frame_fmt={} desk_fmt={}",
                    got as i32,
                    self.animating as i32,
                    self.width,
                    self.height,
                    self.win_w,
                    self.win_h,
                    self.capture.capture_size().0,
                    self.capture.capture_size().1,
                    self.capture.capture_format().0,
                    self.capture.frame_format().0,
                    self.capture.desktop_format().0
                );
            }
            if self.perf.enabled {
                self.perf.acquires += 1;
                self.perf.acquire_us.push(self.capture_last_acquire_us());
                if got {
                    self.perf.acquired += 1;
                    self.perf.copy_us.push(self.capture_last_copy_us());
                }
            }
            got
        };

        if got {
            // 区域拷贝已经把 capture 填成"当前位置"的桌面内容 → Present 时位置=内容。
            self.win_at_fill = self.anchor;
            // 纹理更新（内容新鲜；之后无论谁触发渲染都能看到最新桌面）
            self.sync_capture();
            self.fill_stale();
            self.capture_probe();
            if !self.animating {
                // task-60b：展开/交互态每帧都渲染（16.7ms 合并），收起空闲仍 100ms 合并省 CPU。
                if since_render_us >= self.cap_render_gap_us() {
                    self.cap_render_pending = false;
                    self.render_reason = b'C';
                    self.render();
                } else {
                    self.cap_render_pending = true;
                }
            }
        }

        // task-60d：稳态空闲释放整屏 desktop 快照——**不能只在 got 分支里做**：
        // task-60d：稳态空闲释放**整屏**快照（区域快照 ~1.8MB 常驻不释放）。
        // 旧逻辑只在 got 分支里 drop——种子路径/静态桌面下 DDA 不交帧，drop 永远不执行 → 33MB 常驻。
        // 整屏快照做 3s 去抖：连续拖动/动画期间复用，避免每次起手重新 BitBlt（78ms）。
        if self.cap_tier == CapTier::Slow
            && !self.wgc_active
            && !self.drag.active
            && !self.animating
            && self.tuck_anim.is_none()
            && !self.cursor_inside
            && !self.capture.desktop_is_region_snapshot()
            && tick64().saturating_sub(self.last_motion_tick) > 3_000
        {
            self.capture.drop_desktop_cache();
            // 释放整屏后立刻补一张"动画区域"小快照（960×480≈1.8MB）：避免下一次动画在动画帧里
            // 再付一次 BitBlt（37ms → 帧间隔 >33ms）。
            if self.boot_done {
                let (sw, sh) = self.stage_size_dev();
                let sx = self.anchor.0 - sw / 2;
                let sy = self.anchor.1;
                let _ = self.capture.seed_desktop_region_via_bitblt(
                    &self.gfx.device,
                    &self.gfx.context,
                    sx,
                    sy,
                    sw,
                    sh,
                );
            }
        }
        if self.capture_maybe_log_summary() {
            self.perf.log_timer_quantization();
        }
    }

    /// task-56：是否需要 **60fps** 抓屏/刷新（= 用户正在与岛交互、需要最低延迟）。
    /// 只有"交互态"算：光标在岛内 / 拖动 / 动画 / tuck 拉出 / 设置预览 / 托盘菜单 / 齿轮悬停。
    /// 展开但光标不在岛内 → 不算（走 30fps 档）；收起空闲 → 5fps 档。
    fn needs_fast_capture(&self) -> bool {
        // task-60c：tuck 状态下（细线 / 拉出条）内容只是指示条，不需要 60fps 抓屏——拉出条态
        // 实测 60fps 抓屏+渲染 ~5.7%，而用户通常只是"路过"；5fps/100ms 渲染足够。
        // （tuck_anim 动画期间 poll_capture 本来就不抓屏，动画渲染走 frame_timer 不受影响。）
        if self.tucked {
            return false;
        }
        self.cursor_inside
            || self.drag.active
            || self.animating
            || self.tuck_anim.is_some()
            || self.preview.is_some()
            || self.menu_open
            || self.bar_hover != media_card::PanelHover::None
    }

    /// task-60b：当前档位的渲染合并间隔（µs）。
    /// 展开/交互态（Fast/Medium）→ 用户帧率上限（v0.8，默认 60fps）；
    /// 收起空闲（Slow）→ 10fps（100ms，小胶囊没人盯背景更新，省 CPU）。
    /// tuck 细线/拉出条（tuck_t<0.999）始终用 100ms：内容只是指示条，60fps 渲染纯浪费
    /// （实测拉出条态 60fps 渲染让 CPU 从 ~0.5% 涨到 1.7%）。
    ///
    /// 留 1ms 容差：合并间隔 == 定时器周期时，tick 抖动会让「本帧恰好差 0.2ms」判为未到 →
    /// 隔帧渲染（v0.8 测量实测 30fps 档只出 16.7fps）。减去容差让每 tick 的帧都能落地。
    fn cap_render_gap_us(&self) -> f64 {
        if self.cap_tier == CapTier::Slow || self.tuck_t < 0.999 {
            K_CAP_IDLE_RENDER_GAP_US
        } else {
            (self.present_period_us() - 1_000.0).max(1_000.0)
        }
    }

    /// v0.8：脏帧立即重绘的最小间隔（= present 周期 - 1ms 容差）。
    ///
    /// 60fps 档 ≈ 15.7ms（与旧的 15ms 宽松口径基本一致）；30fps 档 32.3ms；120/无上限档 7.3ms
    /// （不收紧的话 15ms 门槛会把高刷档卡成 ~60fps）。
    fn min_render_gap_us(&self) -> f64 {
        (self.present_period_us() - 1_000.0).max(1_000.0)
    }

    /// v0.8：present / 抓屏采样周期（µs）：`--test-fps`（debug 钩子）优先，否则用户设置。
    fn present_period_us(&self) -> f64 {
        self.fps_cap_period_us.unwrap_or(self.frame_period_us).max(1_000.0)
    }

    /// v0.8：内容重绘最小间隔（µs）：`--test-fps` 覆盖时按覆盖后的有效帧率重算（≤60fps）。
    fn content_gap_us(&self) -> f64 {
        match self.fps_cap_period_us {
            Some(p) if p > 0.0 => {
                let hz = (1_000_000.0 / p).max(1.0);
                (1_000_000.0 / hz.min(K_CONTENT_REDRAW_MAX_FPS).max(1.0)).max(1_000.0)
            }
            _ => self.content_redraw_gap_us,
        }
    }
    /// task-56：**立即**把帧定时器排到 ~1ms 后（升档用）——不等 200ms 慢档网格。
    fn request_frame_soon(&mut self) {
        if !self.frame_timer_on {
            self.ensure_frame_timer(); // 内部会 arm 1ms
            return;
        }
        if self.frame_timer_precise {
            self.arm_frame_timer(1_000);
        } else {
            unsafe {
                let _ = SetTimer(Some(self.hwnd), K_TIMER_FRAME, 1, None);
            }
        }
        self.frame_timer_on = true;
    }

    /// 跨显示器后重建抓屏：旧 duplication 抓的是旧屏，缓存纹理不能当新屏用。
    ///
    /// v0.7.0：保留最后一帧（不 drop capture 纹理）→ 岛在重开到首帧前不黑；
    /// 并修复「跨屏后拖回原屏时 monitor_changed 永远卡 true」的旧 bug（同屏分支也要清标记）。
    fn sync_capture_monitor(&mut self) {
        let mon = unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) }.0 as isize;
        if mon == self.capture_monitor {
            self.monitor_changed = false;
            return;
        }
        let old = self.capture_monitor;
        self.capture_monitor = mon;
        self.monitor_changed = false;
        self.monitor_name = self.current_monitor_key();
        crate::logline!(
            "capture monitor changed from=0x{:X} to=0x{:X} monitor={} -> rebuild (keep last backdrop)",
            old as usize,
            mon as usize,
            self.monitor_name
        );
        self.recovery_begin("monitor_changed");
        self.mark_capture_rebuild("monitor_changed");
        self.capture_reopen_attempt();
    }

    // ---------------------------------------------------------- v0.7.0：显示器拓扑 / 逻辑屏

    /// 逻辑屏 key（用于位置记忆 / 日志）：按 anchor 在显示器列表里选屏；列表为空时回退旧字段。
    fn current_monitor_key(&self) -> String {
        monitors::pick_monitor(&self.monitors, self.anchor)
            .map(|m| m.key())
            .unwrap_or_else(|| self.monitor_name.clone())
    }

    /// 当前显示器列表（测试钩子注入时用注入列表，不碰真实枚举）。
    fn current_monitor_list(&self) -> Vec<monitors::MonitorInfo> {
        match &self.monitors_override {
            Some(v) => v.clone(),
            None => monitors::enumerate(),
        }
    }

    /// 逻辑当屏（anchor 所在显示器）。
    fn logical_monitor(&self) -> Option<monitors::MonitorInfo> {
        monitors::pick_monitor(&self.monitors, self.anchor).cloned()
    }

    /// 拓扑检查：落地 `--test-monitors-switch` → 重新取列表 → diff → 变化则处理。
    /// 调用点：hit_tick 每 2s 一次；WM_DISPLAYCHANGE/WM_SETTINGCHANGE 置 dirty 后立即一次。
    fn refresh_monitors(&mut self, reason: &str) {
        let now = tick64();
        self.topology_check_tick = now;
        self.topology_dirty = false;
        // 测试钩子：到点替换注入列表（走与真实拓扑变化相同的 diff/处理路径）。
        while !self.test_monitors_switch.is_empty() && self.test_monitors_switch[0].0 <= now {
            let (due, list) = self.test_monitors_switch.remove(0);
            crate::logline!(
                "test hook: --test-monitors-switch fired due_ms={} n={} list=[{}]",
                due,
                list.len(),
                monitors::format_monitors(&list)
            );
            self.monitors_override = Some(list);
        }
        let new_list = self.current_monitor_list();
        let diff = monitors::topology_diff(&self.monitors, &new_list);
        // v0.8：刷新率变化（改 Hz / 换屏）不一定改拓扑（分辨率/工作区可不变）→ 每次检查都重测
        // 岛所在屏刷新率；120 档在不支持屏上回退 60，周期/内容重绘间隔同步热生效。
        self.refresh_display_refresh_hz(reason);
        if diff.is_empty() {
            return;
        }
        crate::logline!(
            "monitors changed reason={} n_old={} n_new={} {}",
            reason,
            self.monitors.len(),
            new_list.len(),
            diff.log_line()
        );
        self.monitors = new_list;
        self.on_topology_changed();
    }

    /// v0.8：重测**岛所在显示器**刷新率（`WM_DISPLAYCHANGE` / 2s 拓扑兜底都会走到这里）。
    ///
    /// 变化时：120 档在 <118Hz 屏上回退 60 → 重算 present 周期 / 内容重绘间隔 → 热生效；
    /// 同步设置窗「显示器刷新率」只读行数据源（窗口开着时立即重铺行）。
    fn refresh_display_refresh_hz(&mut self, reason: &str) {
        let hz = detect_refresh_hz_for_island(self.hwnd);
        if (hz - self.display_refresh_hz).abs() < 0.5 {
            return;
        }
        let old = self.display_refresh_hz;
        self.display_refresh_hz = hz;
        let cap_cfg = self.settings.frame_rate_cap;
        let cap = effective_frame_cap(cap_cfg, hz);
        let period = frame_cap_period_us(cap, hz);
        let gap = content_redraw_gap_us(cap, hz);
        self.frame_cap = cap;
        self.frame_period_us = period;
        self.content_redraw_gap_us = gap;
        settings_content::set_display_refresh_hz(hz);
        crate::logline!(
            "display refresh {:.0}Hz -> {:.0}Hz (reason={}): frame cap={} (settings={}) period={:.3}ms contentGap={:.3}ms",
            old,
            hz,
            reason,
            cap,
            cap_cfg,
            period / 1000.0,
            gap / 1000.0
        );
        if settings_window_open() {
            settings_content::install();
        }
        self.request_frame_soon();
    }

    /// 拓扑变化后的处理：岛所在屏失效则迁移、DPI 变化重排、抓屏重建（保留最后一帧）。
    fn on_topology_changed(&mut self) {
        // 1) 岛所在显示器还在吗（工作区包含 anchor）？被拔掉/分辨率变了 → 迁到主屏默认位置。
        if self.logical_monitor().is_none()
            || !monitors::position_in_work(&self.monitors, self.anchor.0, self.anchor.1)
        {
            let target = self
                .monitors
                .iter()
                .find(|m| m.primary)
                .or_else(|| self.monitors.first())
                .cloned();
            if let Some(mon) = target {
                let old = self.anchor;
                let cw = self.collapsed_px_w();
                let (cx, top) = monitors::default_anchor(&mon, cw);
                self.anchor = (cx, top);
                self.clamp_anchor();
                self.monitor_name = mon.key();
                crate::logline!(
                    "topology relocated old_center=({},{}) new_center=({},{}) monitor={} (旧屏消失/工作区变化)",
                    old.0,
                    old.1,
                    self.anchor.0,
                    self.anchor.1,
                    mon.key()
                );
                self.save_position();
            }
        }
        // 2) 当屏 DPI 变化（拓扑里 dpi 字段）→ 走统一的 scale 重建路径。
        if let Some(mon) = self.logical_monitor() {
            let want = mon.scale();
            if (want - self.scale).abs() > 0.001 {
                self.on_dpi_changed(want, "topology");
            }
            self.monitor_name = mon.key();
        }
        // 3) 抓屏重建（keep last backdrop）+ 立即尝试一次 + 重排重绘。
        self.mark_capture_rebuild("topology");
        self.capture_reopen_attempt();
        self.apply_layout(self.progress.value);
        self.request_render();
    }

    /// v0.7.0：DPI/scale 变化（WM_DPICHANGED / 拓扑 dpi 变化 / --test-dpi-change 共用）。
    ///
    /// CSS 尺寸不变、device 尺寸按新 scale 重算；anchor 是窗口水平中心 + 顶部，保持不动 →
    /// 视觉上以岛中心为基准缩放。文字层缓存键含 scale（`scale_bits`），下一帧自动重画。
    fn on_dpi_changed(&mut self, new_scale: f32, source: &str) {
        let new_scale = new_scale.clamp(0.5, 4.0);
        let old = self.scale;
        if (new_scale - old).abs() <= 0.001 {
            return;
        }
        self.scale = new_scale;
        crate::logline!(
            "dpi changed old={:.2} new={:.2} dpi={} source={} monitor={}",
            old,
            new_scale,
            monitors::dpi_from_scale(new_scale),
            source,
            self.current_monitor_key()
        );
        self.apply_layout(self.progress.value);
        self.request_render();
    }

    /// 标记「需要重绘」：≥60fps 限速下立即重绘（拖动跟手，不等 DDA 帧也不等定时器），
    /// 否则留给帧定时器合并（≤60fps）；并确保帧定时器在跑。
    fn request_render(&mut self) {
        if self.gfx.rtv.is_none() {
            return;
        }
        self.dirty = true;
        let now = qpc();
        let due =
            self.last_render_qpc == 0 || qpc_us(now - self.last_render_qpc) >= self.min_render_gap_us();
        if due {
            self.dirty = false;
            self.render_reason = b'D';
            self.render();
        }
        self.ensure_frame_timer();
    }

    /// 帧定时器：拖动/动画期间保持 ~60fps 节拍（空闲时 frame_tick 会停掉）。
    /// task-50：优先用高精度 waitable timer（16.667ms/帧，不受 WM_TIMER 15.625ms 量化影响）；
    /// 创建失败时退回原来的 16ms WM_TIMER（行为同旧版）。
    fn ensure_frame_timer(&mut self) {
        if self.frame_timer_on {
            return;
        }
        self.frame_timer_on = true;
        if self.frame_timer_precise {
            self.arm_frame_timer(1_000); // 1ms 后出第一帧（动画启动延迟 ≈1ms）
        } else {
            set_timer_resolution_1ms(true);
            unsafe {
                let _ = SetTimer(Some(self.hwnd), K_TIMER_FRAME, K_FRAME_MS, None);
            }
        }
    }

    /// 精确帧定时器：一次性 arm，`due_us` 为相对当前时刻的延时（µs）。
    /// 每帧只 arm 一次 → 下一帧时间 = 本帧结束时刻 + (16.667ms − 本帧耗时)，节拍稳定 60fps。
    fn arm_frame_timer(&self, due_us: i64) {
        if !self.frame_timer_precise {
            return;
        }
        let due = -(due_us.max(100) * 10); // 100ns 单位；负数 = 相对
        unsafe {
            let _ = SetWaitableTimer(self.frame_timer, &due, 0, None, None, false);
        }
    }

    /// 退出清理：停掉帧定时器。
    fn cancel_frame_timer(&mut self) {
        if !self.frame_timer_on {
            return;
        }
        self.frame_timer_on = false;
        if self.frame_timer_precise {
            unsafe {
                let _ = CancelWaitableTimer(self.frame_timer);
            }
        } else {
            let _ = unsafe { KillTimer(Some(self.hwnd), K_TIMER_FRAME) };
            set_timer_resolution_1ms(false);
        }
    }

    /// 消息循环用：精确帧定时器是否在等待中（是 → MsgWait，否 → GetMessage 阻塞）。
    fn precise_frame_waiting(&self) -> bool {
        self.frame_timer_precise && self.frame_timer_on
    }

    /// 从缓存整屏纹理重填岛区域纹理（+ --perf-log 统计）。返回本次 fill 耗时 µs（没填=0）。
    fn fill_stale(&mut self) -> f64 {
        let dbg_anim = self.perf.enabled && self.animating;
        let dbg_pre = if dbg_anim {
            Some((
                self.capture.is_stale(),
                self.capture.has_desktop(),
                self.capture.capture_size(),
                self.capture.desktop_rect(),
                (self.win_w, self.win_h),
            ))
        } else {
            None
        };
        // WGC 后端每帧 acquire 已把当前窗口矩形填满；不需要 DDA desktop 重填（它的缓存也不属于 WGC 纹理）。
        if self.wgc_active {
            if let Some(p) = dbg_pre {
                crate::logline!(
                    "dbg fill anim -> wgc early stale={} has_desktop={} cap={}x{} desk={:?} win={}x{}",
                    p.0, p.1, (p.2).0, (p.2).1, p.3, (p.4).0, (p.4).1
                );
            }
            return 0.0;
        }
        // 跨显示器拖动中：缓存属于旧屏，宁可短暂冻结也不画错位（松手后重建抓屏再刷新）。
        if self.monitor_changed {
            return 0.0;
        }
        if !self.capture.has_desktop() {
            return 0.0;
        }
        // task-60 Phase 1：fill 按窗口（stage）矩形从桌面快照重填，玻璃再采样面板子矩形。
        let (fw, fh) = (self.win_w.max(1), self.win_h.max(1));
        let dbg_ok = self.capture.fill_if_stale(&self.gfx.context, self.hwnd, fw, fh);
        if let Some(p) = dbg_pre {
            crate::logline!(
                "dbg fill anim -> ok={} stale0={} has_desktop={} cap0={}x{} desk={:?} win={}x{} cap1={}x{}",
                dbg_ok as i32,
                p.0,
                p.1,
                (p.2).0,
                (p.2).1,
                p.3,
                (p.4).0,
                (p.4).1,
                self.capture.capture_size().0,
                self.capture.capture_size().1
            );
        }
        if !dbg_ok {
            return 0.0;
        }
        self.last_fill_qpc = qpc();
        self.win_at_fill = self.anchor;
        if !self.perf.enabled {
            return 0.0;
        }
        let fill_us = self.capture.last_fill_us;
        self.perf.fills += 1;
        self.perf.fill_us.push(fill_us);
        if self.perf.active && self.perf.last_move_qpc != 0 {
            let d = self.perf.us(self.last_fill_qpc - self.perf.last_move_qpc);
            self.perf.refresh_us.push(d);
        }
        fill_us
    }

    /// --perf-log：一次 Present 完成后的样本记录 + 逐事件日志（帧时间轴，用于和拖动时间轴对齐）。
    fn perf_after_present(&mut self, t_render: i64, t_present: i64, t_present_done: i64, fill_us: f64) {
        self.last_render_qpc = t_present_done;
        self.perf.last_present_win = self.anchor;
        // task-50：动画帧（reason=A）逐帧记录 Present 时间/尺寸/spring 值/真实 dt。
        if self.render_reason == b'A' && self.perf.anim_kind != 0 {
            let anim_spring = self
                .resize_anim
                .map(|r| r.spring.value)
                .unwrap_or(self.progress.value);
            self.perf.note_anim_frame(
                t_present_done,
                (self.width, self.height),
                anim_spring,
                self.anim_dt_us_last,
            );
            // task-60 验收钩子：动画第 N 帧 dump（验证"动画期文字可见、位置跟随面板"）。
            // task-60e 验收钩子：第 K 段动画第 N 帧 dump（验证动画期背景是当前内容）。
            if let Some((want_seq, want_frame)) = self.dump_anim_seq {
                if !self.dump_anim_seq_taken
                    && self.animating
                    && self.anims_done == want_seq.saturating_sub(1)
                    && self.perf.anim_frames == want_frame
                {
                    self.dump_anim_seq_taken = true;
                    self.dump_now();
                    return;
                }
            }
            if let Some(n) = self.dump_anim_frame {
                if !self.dump_anim_taken && self.perf.anim_frames >= n {
                    self.dump_anim_taken = true;
                    self.dump_now();
                    return;
                }
            }
        }
        let prev_present = self.perf.last_present_qpc;
        self.perf.last_present_qpc = t_present_done;
        if !self.perf.enabled {
            return;
        }
        let present_us = self.perf.us(t_present_done - t_present);
        let render_us = self.perf.us(t_present_done - t_render);
        // task-60 Phase 0：动画帧的 fill/render 耗时分解。
        if self.render_reason == b'A' && self.perf.anim_kind != 0 {
            self.perf.anim_fill_us.push(fill_us);
            self.perf.anim_render_us.push(render_us);
        }
        self.perf.renders += 1;
        self.perf.presents += 1;
        self.perf.render_us.push(render_us);
        self.perf.present_us.push(present_us);
        let interval = if prev_present != 0 {
            self.perf.us(t_present_done - prev_present)
        } else {
            0.0
        };
        if prev_present != 0 && self.perf.active {
            self.perf.intervals_us.push(interval);
        }
        if self.perf.active && self.perf.last_move_qpc != 0 && self.last_fill_qpc >= self.perf.last_move_qpc {
            let d = self.perf.us(t_present_done - self.perf.last_move_qpc);
            self.perf.vis_refresh_us.push(d);
        }
        // Present 时刻的真实内容错位：本帧背景快照取的窗口位置 vs 呈现时的窗口位置。
        if self.perf.active {
            let ex = (self.anchor.0 - self.win_at_fill.0) as f64;
            let ey = (self.anchor.1 - self.win_at_fill.1) as f64;
            self.perf.content_err_px.push((ex * ex + ey * ey).sqrt());
        }
        // 逐事件日志：拖动/抓屏帧保留（拖动时间轴用）；动画帧不写（60fps 逐帧 IO 会制造
        // 20~40ms 的假尖峰，动画统计看 perf anim_summary 即可）。
        if self.render_reason != b'A' {
            logline!(
                "perf ev render t_ms={:.1} reason={} win=({}, {}) fill_us={:.1} render_us={:.1} present_us={:.1} interval_us={:.1}",
                self.perf.us(t_present_done - self.perf.t_start) / 1000.0,
                self.render_reason as char,
                self.anchor.0,
                self.anchor.1,
                fill_us,
                render_us,
                present_us,
                interval
            );
        }
    }

    fn render(&mut self) {
        if self.gfx.rtv.is_none() {
            return;
        }
        // 本次渲染会从缓存整屏纹理按「当前窗口矩形」重填 → 脏帧已被消费。
        self.dirty = false;
        let t_render = qpc();
        // 纹理是新的（改过尺寸/格式）或桌面帧刚更新过：从最近一帧桌面重取岛区域。
        self.sync_capture();
        let fill_us = self.fill_stale();
        if self.perf.enabled {
            crate::logline!(
                "dbg render reason={} fill={:.1} stale={} cap={}x{} cap_fmt={} frame_fmt={} desk_fmt={} win={}x{} panel={}x{}",
                self.render_reason as char,
                fill_us,
                self.capture.is_stale() as i32,
                self.capture.capture_size().0,
                self.capture.capture_size().1,
                self.capture.capture_format().0,
                self.capture.frame_format().0,
                self.capture.desktop_format().0,
                self.win_w,
                self.win_h,
                self.width,
                self.height
            );
        }

        if self.solid {
            // 纯色测试：不跑着色器，确认 DComp 能把 swapchain 内容显示出来。
            self.gfx.clear([0.85, 0.25, 0.20, 1.0]);
            self.set_topmost();
            let t_p = qpc();
            let _ = self.gfx.present();
            let t_pd = qpc();
            self.last_present_qpc = t_pd;
            self.perf_after_present(t_render, t_p, t_pd, fill_us);
            return;
        }

        // 尺寸、radius、band、strength 都按同一个 spring 进度 smoothT 在收起/展开两档之间插值。
        // 两档的 radius/band/strength 由 params.rs 按「当前面板高 / 参考面板高」等比换算（CSS px），
        // 再 × scale 得到 device px。
        let t01 = self.progress.value.clamp(0.0, 1.0);
        let smooth_t = (t01 * t01 * (3.0 - 2.0 * t01)) as f32;
        let pill = params::make_pill_for(self.collapsed_h_css() as f32, self.scale);
        let panel = params::make_expanded_for(self.expanded_h_css() as f32, self.scale);
        // v0.15.0：切 tab 高度过渡——玻璃圆角/带宽/强度从「旧高度展开面板」平滑过渡到「新高度展开面板」，
        // 与高度弹簧同步（smoothstep 形状缓和）；普通展开/收起仍走 pill↔panel 的 progress 插值。
        let mut u = if let Some(ra) = &self.resize_anim {
            let k = ra.spring.value.clamp(0.0, 1.0) as f32;
            let sk = k * k * (3.0 - 2.0 * k);
            let from = params::make_expanded_for(ra.from_h_css as f32, self.scale);
            let mut u0 = from;
            u0.radius = from.radius + (panel.radius - from.radius) * sk;
            u0.band = from.band + (panel.band - from.band) * sk;
            u0.strength = from.strength + (panel.strength - from.strength) * sk;
            u0
        } else {
            let mut u = panel;
            u.radius = pill.radius + (panel.radius - pill.radius) * smooth_t;
            u.band = pill.band + (panel.band - pill.band) * smooth_t;
            u.strength = pill.strength + (panel.strength - pill.strength) * smooth_t;
            u
        };
        // 深色玻璃 / 通透玻璃（定稿 preview.js:525 uTint、:532 uLight）。
        let (tone_tint, tone_light) = self.effective_tint_light();
        u.tint = tone_tint;
        u.light = tone_light;
        // 设置窗里的圆角/带宽/色散叠加到比例模型上（不改 params.rs 常量）。
        self.apply_material_overrides(&mut u);
        // tuck 细线态：半径固定为当前窗口高的一半（6 device px → 3），band/strength 按细线比例缩。
        self.apply_tuck_line_material(&mut u);
        // 面板玻璃圆角（DIP）→ 文字层卡片圆角 = 它 − 20 DIP（同心圆角，见 media_card::card_radius_dip）。
        // v0.5.1-fix 起卡片背景就是面板玻璃本身，不再有第二次模糊采样 pass。
        let panel_radius_dip = u.radius / self.scale.max(0.01);

        // 参数核对日志：每个稳定状态的首帧打一次最终 device 值。
        if !self.animating {
            let tuck_line = self.tucked && self.tuck_t <= 0.001;
            let state = if tuck_line { 2 } else if self.expanded { 1 } else { 0 };
            if self.logged_param_state != state {
                self.logged_param_state = state;
                if tuck_line {
                    // 验收：细线半径必须 = 高/2（真胶囊）。capsule 越接近 1 越圆。
                    logline!(
                        "glassParams state=tuck-line size={}x{} scale={:.2} radius={:.2} band={:.2} strength={:.2} capsule={:.3} tint={:.2}",
                        self.width,
                        self.height,
                        self.scale,
                        u.radius,
                        u.band,
                        u.strength,
                        (u.radius / (self.height.max(1) as f32 * 0.5)).clamp(0.0, 1.0),
                        u.tint
                    );
                } else {
                    let ref_h = if self.expanded { params::K_REF_PANEL_H } else { params::K_REF_PILL_H };
                    let cur_h = if self.expanded {
                        self.expanded_h_css() as f32
                    } else {
                        self.collapsed_h_css() as f32
                    };
                    logline!(
                        "glassParams state={} size={}x{} scale={:.2} cssH={:.1} refH={:.1} s={:.4} radius={:.2} band={:.2} strength={:.2} light={:.2} rimSpread={:.2} tint={:.2}",
                        if self.expanded { "expanded" } else { "collapsed" },
                        self.width,
                        self.height,
                        self.scale,
                        cur_h,
                        ref_h,
                        cur_h / ref_h,
                        u.radius,
                        u.band,
                        u.strength,
                        u.light,
                        u.rim_spread,
                        u.tint
                    );
                }
            }
        }

        if !self.logged_draw {
            self.logged_draw = true;
            logline!(
                "draw size={}x{} rtvBound={} srvBound={}",
                self.width,
                self.height,
                self.gfx.rtv.is_some(),
                self.capture_srv().is_some()
            );
        }
        // 稳定态的几何日志（task-55：窗口 = 面板，无投影留白）。尺寸变化后重打一次。
        if !self.animating && (self.width, self.height) != self.logged_layout {
            self.logged_layout = (self.width, self.height);
            // 卡片几何：背景 = 面板玻璃本身（v0.5.1-fix 去掉第二次模糊采样 pass），
            // 上角圆角仍与面板同心（= 面板圆角 − 20 DIP），封面圆角再按 0.55 派生；
            // v0.10.1：下角 = 面板 squircle 的 20 DIP 等距内缩曲线（r_eff = max(面板圆角, 36.5)）。
            let card_r = media_card::card_radius_dip(panel_radius_dip);
            let corner_r_eff = media_card::effective_outer_radius(panel_radius_dip);
            logline!(
                "layout window={}x{} (window == panel, pad=0) card_radius_dip={:.2} cover_radius_dip={:.2} inset={:.1} DIP bottom_corner=offset n={:.4} inset={:.1} r_eff={:.2} (card bg = panel glass, no extra blur pass)",
                self.width,
                self.height,
                card_r,
                media_card::cover_radius_dip(card_r),
                media_card::K_CARD_INSET_DIP,
                params::K_SQUIRCLE,
                media_card::K_CARD_INSET_DIP,
                corner_r_eff
            );
        }

        // v0.5.11：内容颜色自适应（5Hz 采样；动画期暂停）。必须在文字层绘制前更新决策。
        self.poll_content_theme(panel_radius_dip);

        let srv = self.capture_srv().cloned();
        // task-60 Phase 1：窗口（stage）与面板是两个尺寸；玻璃 pass 画面板子矩形、采样窗内 uv。
        let win_w = self.win_w.max(1);
        let win_h = self.win_h.max(1);
        let panel_w = self.width.max(1);
        let panel_h = self.height.max(1);
        let panel_x = self.panel_x.max(0) as f32;
        let panel_y = self.panel_y.max(0) as f32;
        let tuck_line_state = self.tuck_t < 0.999 || self.tuck_anim.is_some();

        // 帧序（task-55：移除岛玻璃投影）—— Clear → 玻璃 pass（直接画 backbuffer）
        // → D2D 文字层（白 8% 底罩 + 面板同族黑色渐变叠加 + 描边/封面/文字/按钮）。
        self.gfx.clear([0.0, 0.0, 0.0, 0.0]);
        self.gfx.draw_glass(
            (panel_w as f32, panel_h as f32),
            (panel_x, panel_y),
            (win_w as f32, win_h as f32),
            &u,
            srv.as_ref(),
        );

        // 玻璃 pass 之后解绑 RTV，让 D2D 文字层接管同一个后缓冲画时间/电量。
        self.gfx.unbind_render_target();
        // 文字层绘制错误（块内不能改 self，块外统一记录/限频打日志）。
        let mut text_draw_err: Option<String> = None;
        // task-60 Phase 1 + textcache task-58c：动画期 stage 内面板偏移通过"合成目标偏移"实现——
        // 文字层仍按**面板尺寸**布局（缓存键/冻结逻辑不变），合成时整体平移到面板在窗口内的位置；
        // 偏移不进缓存键 → 动画期依然命中/冻结，零重画。
        if !self.no_text && !tuck_line_state {
            if let Some(text) = &self.text {
                // task-60 / v0.12.1：动画期布局档位固定为目标态（展开/收起一开始就切），并显式把
                // 目标动画态/目标稳定尺寸传给文字层（`TextContent.anim`）：动画期按目标布局稳定尺寸
                // 渲染/冻结（首次画一次，之后零重画）；不再靠尺寸变化猜动画态。
                let expanded_layout = self.expanded;
                if expanded_layout && !LOGGED_VERSION_UI.swap(true, Ordering::Relaxed) {
                    crate::logline!(
                        "island expanded version_tag={} version={} source=CARGO_PKG_VERSION",
                        text::APP_VERSION_TAG,
                        text::APP_VERSION
                    );
                }
                // v0.4.1 功能分区：内容按 active_tab 组装
                // （媒体页 = CardData；消息/待办 = ListPage，数据来自 notices / todo.items）。
                // 进度条拖动中：`preview_ms` 覆盖真实 position（2Hz 轮询不会打架）。
                let preview_ms = self.card_progress_drag.map(|d| d.preview_ms);
                // v0.5.1：右侧音量组视图（demo 覆盖 / 拖动本地预览 / worker 缓存）。
                let volume_view = self.volume_view();
                // v0.5.13 歌词：外推位置 + 渲染视图（词级/行级同一套）。
                // 位置/中心行都在 main 侧算好（`step_lyrics`），text.rs 只按它画逐字擦除 + 平滑滚动。
                let lyric_src = self.lyric_source();
                let (lyric_pos, lyric_center) = self.lyric_render_state();
                let mut lyric_words_buf: Vec<Vec<media_card::LyricRenderWord<'_>>> = Vec::new();
                let lyric_lines = lyric_src
                    .map(|src| build_lyric_view(src, &mut lyric_words_buf))
                    .unwrap_or_default();
                let lyric_view: Option<media_card::LyricsView<'_>> = lyric_src.map(|src| {
                    let active = if lyric_lines.is_empty() {
                        0
                    } else {
                        lyrics::index_at(&src.lines, lyric_pos).min(lyric_lines.len() - 1)
                    };
                    media_card::LyricsView {
                        lines: &lyric_lines,
                        active,
                        synced: src.synced,
                        pos_ms: lyric_pos,
                        center_row: lyric_center,
                    }
                });
                // v0.12.1：展开动画期也组装真实卡片（`render_card_active`；交互仍用 `card_active`），
                // 否则动画期只能画「暂无播放」占位页、结束才跳回卡片。
                let card = if self.render_card_active() {
                    self.media_state.as_ref().filter(|s| s.available).map(|st| {
                        media_card::CardData {
                            title: if st.title.is_empty() { "未知曲目" } else { &st.title },
                            artist: if st.artist.is_empty() { "未知艺术家" } else { &st.artist },
                            playing: st.status == media::PlayStatus::Playing,
                            position_ms: st.position_ms,
                            duration_ms: st.duration_ms,
                            cover: self.card_cover.as_deref(),
                            cover_gen: self.card_cover_gen,
                            preview_ms,
                            lyrics: lyric_view,
                            volume: volume_view,
                        }
                    })
                } else {
                    None
                };
                // Toast：复位确认/已恢复优先；否则 seek 不支持提示（α 淡入淡出）。
                let hint_alpha = self.card_hint_alpha();
                let toast = if let Some(t) = &self.toast {
                    Some(media_card::ToastView { text: t.text, alpha: 1.0 })
                } else if let Some(a) = hint_alpha.filter(|a| *a > 0.001) {
        Some(media_card::ToastView {
            text: crate::i18n::t(crate::i18n::K_TOAST_SEEK_UNSUPPORTED),
            alpha: a,
        })
                } else {
                    None
                };
                // v0.5 消息/待办列表页：可见行 + 布局（与 text.rs 用同一个 layout_list_page）。
                // v0.12.1：几何按**目标布局**组（展开动画期 = 目标尺寸 + 目标稳定圆角），与冻结层
                // paint 同源 → 动画首帧就是完整目标列表（可见行数不按缩小的面板算）。
                // 消息行时间用相对时间（纯函数）；待办行不需要时间。
                let notice_times = self.notice_times();
                let clip_times = self.clip_times();
                let sc = self.scale.max(0.01);
                let (content_w, content_h, content_radius_dip) = self.text_content_geometry();
                let card_rect = media_card::layout_tabs(
                    content_w as f32 / sc,
                    content_h as f32 / sc,
                    sc,
                    content_radius_dip,
                    self.tabs.len(),
                )
                .card
                .card;
                let list_geo = media_card::layout_list_page_capped(
                    card_rect,
                    sc,
                    self.active_list_len(),
                    self.list_max_rows(),
                );
                let mut list_rows: Vec<media_card::ListRow<'_>> = Vec::new();
                // 只有展开稳定态 / 展开动画期才组列表行（收起目标不画列表；收起层只画 time/battery）。
                if self.render_content_active() {
                    self.fill_list_rows(&list_geo, &notice_times, &clip_times, &mut list_rows);
                }
                  let (page_title, page_empty) = self.list_page_text();
                  let ext_action = self.clipboard_ext_action(&list_geo);
                  let clip_ext_view = self.active_tab == media_card::PanelTab::Clipboard
                      && self.clipboard_ext_open
                      && !self.clipboard_ext.is_empty();
                  let list_page = media_card::ListPage {
                      title: page_title,
                      rows: &list_rows,
                      empty_text: page_empty,
                      add_button: if matches!(
                          self.active_tab,
                          media_card::PanelTab::Todo | media_card::PanelTab::Clipboard
                      ) && !clip_ext_view
                      {
                          Some(list_geo.add_button)
                      } else {
                          None
                      },
                      add_label: self.list_add_label(),
                      title_action: ext_action.as_ref().map(|(r, _)| *r),
                      title_action_label: ext_action.as_ref().map(|(_, l)| l.as_str()).unwrap_or(""),
                      title_action_active: self.clipboard_ext_open,
                  };
                let tab_content = match self.active_tab {
                    media_card::PanelTab::Media => media_card::TabContent::Media(card.as_ref()),
                    media_card::PanelTab::Messages => media_card::TabContent::Messages(list_page),
                    media_card::PanelTab::Todo => media_card::TabContent::Todo(list_page),
                    media_card::PanelTab::Clipboard => media_card::TabContent::Clipboard(list_page),
                    // v0.21.0：插件原生页（list_page 的行来自当前 active plugin）
                    media_card::PanelTab::Plugins => media_card::TabContent::Plugins(list_page),
                };
                // v0.22.0：动态功能区（全量 tabs → BarTabView；bar_selected 用“可见真实 tab”下标）。
                let bar_tabs: Vec<text::BarTabView<'_>> = self
                    .tabs
                    .iter()
                    .map(|e| {
                        let pid = e.plugin_id.as_deref();
                        let (icon, icon_gen) = match pid.and_then(|id| self.slot_icons.get(id)) {
                            Some(c) => (c.bitmap.as_deref(), c.gen),
                            None => (None, 0),
                        };
                        text::BarTabView {
                            kind: builtin_tab_for_token(&e.token)
                                .unwrap_or(media_card::PanelTab::Plugins),
                            plugin: pid.is_some(),
                              label: &e.label,
                              icon,
                              icon_gen,
                              glyph: e.slot_glyph.as_deref().and_then(text::slot_glyph_for),
                          }
                    })
                    .collect();
                let sel_full = self.selected_tab_index();
                let visible_real = media_card::layout_tabs(
                    content_w as f32 / sc,
                    content_h as f32 / sc,
                    sc,
                    content_radius_dip,
                    self.tabs.len(),
                )
                .bar
                .tab_count;
                let bar_selected = sel_full.filter(|i| *i < visible_real);
                let bar_more_active = visible_real < self.tabs.len()
                    && sel_full.map(|i| i >= visible_real).unwrap_or(false);
                let bar_sig = {
                    let mut h: u64 = 1469598103934665603;
                    for e in &self.tabs {
                        for b in e.token.as_bytes() {
                            h ^= *b as u64;
                            h = h.wrapping_mul(1099511628211);
                        }
                        for b in e.label.as_bytes() {
                            h ^= *b as u64;
                            h = h.wrapping_mul(1099511628211);
                        }
                        let gen = e
                            .plugin_id
                            .as_deref()
                            .and_then(|id| self.slot_icons.get(id))
                            .map(|c| c.gen)
                            .unwrap_or(0);
                          for b in gen.to_le_bytes() {
                              h ^= b as u64;
                              h = h.wrapping_mul(1099511628211);
                          }
                          // v0.26.7（待发布）：slotGlyph 变化也要让功能栏缓存失效。
                          for b in e.slot_glyph.as_deref().unwrap_or("").as_bytes() {
                              h ^= *b as u64;
                              h = h.wrapping_mul(1099511628211);
                          }
                      }
                    h
                };
                // v0.20.1：当前面板在 stage 内的位置（DIP）——裁剪窗口用；固定偏移的合成见下方。
                let sc = self.scale.max(0.01);
                let content = TextContent {
                    time: &self.time_text,
                    battery: &self.battery_text,
                    expanded: expanded_layout,
                    scale: self.scale,
                    shadow: self.text_shadow,
                    // 文字层内部平移（offset_x）保持 0；stage 偏移走 set_composite_offset。
                    offset_x: 0.0,
                    // 卡片圆角 = 面板玻璃圆角 − 20 DIP（同心圆角）：D2D 白罩/渐变叠加/描边的
                    // 圆角都按它算，与面板玻璃边缘对齐（卡片背景就是面板玻璃本身，无第二遍采样）。
                  // v0.12.1：展开动画期传**目标稳定圆角**（content_radius_dip），不是玻璃插值圆角
                  // → 展开布局缓存键（panel_radius_cq）整段动画恒定，不再逐帧重画。
                  panel_radius_dip: content_radius_dip,
                  // v0.20.0：**当前帧**玻璃圆角（逐帧插值）与超椭圆指数 → 仅用于合成时把文字层裁进
                  // 玻璃 squircle 轮廓（不进缓存键）；避免展开动画中封面/右上按钮伸出圆角线。
                  glass_radius_dip: u.radius / self.scale.max(0.01),
                  glass_shape_n: params::glass_shape_n(u.radius, panel_h as f32, u.n),
                  // v0.20.1：当前面板在 stage 内的矩形（DIP）→ 圆角裁剪窗口（固定内容仅被它裁剪）。
                  glass_clip_rect_dip: [
                      panel_x as f32 / sc,
                      panel_y as f32 / sc,
                      panel_w as f32 / sc,
                      panel_h as f32 / sc,
                  ],
                  // v0.5.1 卡片黑色渐变叠加层档位（dark 峰值 0.55 / clear 0.42；曲线同面板）。
                    dark_tone: self.dark_tone,
                    // v0.5.11 内容颜色自适应（dark tone 已由 poll_content_theme 强制白字）。
                    bar_dark_text: self.theme_decision.bar_dark_text,
                    content_dark_text: self.theme_decision.content_dark_text,
                    tab: self.active_tab,
                    tab_content,
                    list_scroll: self.list_scroll,
                    list_hover: self.list_hover,
                    // v0.5.9：媒体页歌词区最多显示行数（设置值；文字层按它夹可见行）。
                    lyrics_lines: self.settings.lyrics_lines,
                    // v0.12.1：动画期冻结 hover/armed/toast 键——动画层是目标布局的冻结层，
                    // 这些瞬态变化（鼠标移出、确认态超时、提示淡出）不得触发动画期重画；
                    // 动画结束后若仍有效，静态帧再按真实状态重画一次（0~1 次）。
                    bar_tabs: &bar_tabs,
                    bar_selected,
                    bar_sig,
                    bar_more_active,
                      // v0.26.2：展开动画期也可 hover 顶栏控件（出现即可点）；收起动画保持冻结。
                      bar_hover: if self.animating && !self.expanded {
                          media_card::PanelHover::None
                      } else {
                          self.bar_hover
                      },
                    bar_armed: if self.animating {
                        false
                    } else {
                        self.reset_armed_until != 0
                    },
                    toast: if self.animating { None } else { toast },
                    // v0.8：内容重绘封顶（= 1e6/min(60, 帧率上限)）；抓屏驱动的渲染帧不把
                    // 歌词块重绘拉满（text.rs 内部按该间隔跳帧并累计 lyric_gated）。
                    content_gap_us: self.content_gap_us(),
                    // v0.12.1：显式动画目标（目标布局 + 目标稳定尺寸）；None = 静态。
                    anim: self.text_anim_target_for_frame(),
                    // v0.14.1：收起胶囊媒体态（播放中：左封面 + 右频谱；否则 None → 时钟+电量）。
                    capsule_media: self.capsule_media_view(),
                };
                // stage 内面板位置（DIP）：空闲时 (0,0)，动画期随面板矩形变化，只影响合成位置。
                // v0.20.1：展开动画期把目标布局**固定在最终位置**（stage 内 = 目标面板原点），
                // 不随当前面板中心/弹簧逐帧移动 → 内部界面保持平稳；只由当前玻璃圆角窗从中心向四面
                // 逐步裁剪揭示（mask 仍用当前面板 glass_clip_rect_dip）。收起/tab 过渡/静态保持原路径。
                let fixed_expand = self.animating && self.expanded && self.resize_anim.is_none();
                let (draw_w, draw_h, comp_dx, comp_dy) = if fixed_expand {
                    let (tw, th) = self.target_stable_size_dev();
                    let tx = (self.win_w - tw) / 2;
                    (tw, th, tx as f32 / sc, 0.0)
                } else {
                    (panel_w, panel_h, panel_x / sc, panel_y / sc)
                };
                text.set_composite_offset(comp_dx, comp_dy);
                if let Err(e) = text.draw(
                    self.gfx.swap_chain(),
                    draw_w,
                    draw_h,
                    &content,
                ) {
                    text_draw_err = Some(e);
                }
            }
        }
        if let Some(e) = text_draw_err {
            if !self.logged_text_error {
                self.logged_text_error = true;
                logline!("text draw failed: {e}");
            }
        }

        // v0.5.12：本帧决策变化 → text.draw 已完成重画；记"采样→决策→重画"的 app 侧延迟。
        if self.theme_changed_pending {
            self.theme_changed_pending = false;
            logline!(
                "content theme applied sample_to_draw_ms={}",
                tick64().saturating_sub(self.theme_sample_tick)
            );
        }

        // 岛必须一直在最上层：1 秒校准一次足够（每帧 SetWindowPos 会吃掉 CPU）。
        // 菜单打开期间不能抢回 topmost，否则菜单会被压到玻璃下面。
        let now = tick64();
        if !self.menu_open && now - self.last_topmost_tick >= 1000 {
            self.last_topmost_tick = now;
            self.set_topmost();
        }

        let t_p = qpc();
        let hr = self.gfx.present();
        let t_pd = qpc();
        self.last_present_qpc = t_pd;
        self.perf_after_present(t_render, t_p, t_pd, fill_us);
        // v0.7.0：Present 返回设备级错误（DEVICE_REMOVED/RESET）= 渲染 device 已失效 →
        // 走受控自我重启（R1-b）；其它错误忽略（保持旧行为）。
        if hr.is_err() {
            if let Some(f) = capture::classify_failure(hr.0 as u32) {
                if f.needs_device_recovery() {
                    self.handle_device_lost("present");
                }
            }
        }
        if !self.logged_present {
            self.logged_present = true;
            logline!(
                "Present hr=0x{:08X} size={}x{}",
                hr.0 as u32,
                self.width,
                self.height
            );
        }
        self.boot_done = true;
    }

    /// 屏幕点是否落在岛（面板）上。窗口 = 面板（task-55 无留白），窗口内坐标即面板坐标。
    fn pt_on_island(&self, pt: (i32, i32)) -> bool {
        let mut wr = RECT::default();
        if unsafe { GetWindowRect(self.hwnd, &mut wr) }.is_err() {
            return false;
        }
        // task-60 Phase 1：窗口可能是动画期放大的 stage → 面板矩形 = 窗口矩形 + 面板偏移。
        // 空闲时 offset=(0,0) 且窗口=面板，行为与旧版完全一致（stage 透明区靠 HTTRANSPARENT 穿透）。
        let left = wr.left + self.panel_x;
        let top = wr.top + self.panel_y;
        let w = self.width.max(1);
        let h = self.height.max(1);
        // tuck 状态（细线 / 拉出/缩回动画）：按面板矩形命中。
        // 细线只有 6 device px 高：命中区上下各放宽 K_TUCK_HIT_PAD，否则太难点到。
        if self.tucked || self.tuck_t < 0.999 || self.tuck_anim.is_some() {
            return pt.0 >= left
                && pt.0 < left + w
                && pt.1 >= top - K_TUCK_HIT_PAD
                && pt.1 < top + h + K_TUCK_HIT_PAD;
        }
          // v0.26.2：与当前帧玻璃轮廓完全同源（radius 插值、设置倍率/半高夹、tuck 过渡、capsule
          // 指数混合），展开动画期也按「已经露出来的轮廓」接收鼠标 → 出现即能点。
          let mask = self.glass_mask_dev();
          mask.hit_dev((pt.0 - wr.left) as f32, (pt.1 - wr.top) as f32)
      }

    /// 与着色器同一个 squircle SDF 的命中测试（光标路径）。
    fn cursor_on_island(&self) -> bool {
        let pt = match self.test_cursor {
            Some((x, y)) => (x, y),
            None => {
                let mut p = POINT::default();
                if unsafe { GetCursorPos(&mut p) }.is_err() {
                    return false;
                }
                (p.x, p.y)
            }
        };
        self.pt_on_island(pt)
    }

    // ---------------------------------------------------------- v0.5.3 展开/收起（fly-island 对齐）

    /// 悬停展开阈值（ms）：`Settings::hover_expand_ms()`（0–8 秒；0 = 碰到立即展开）。
    /// 只有负数（配置损坏的极端情况）才回落默认常量，0 必须原样保留。
    fn hover_expand_threshold_ms(&self) -> i32 {
        let ms = self.settings.hover_expand_ms();
        if ms < 0 {
            K_HOVER_EXPAND_MS
        } else {
            ms
        }
    }

    /// 展开后自动收起阈值（ms）：`Settings::auto_collapse_ms()`（0–15 秒，0 = 移出立即收起）。
    /// 只对负数（配置损坏的极端情况）回落默认常量，0 必须原样保留。
    fn auto_collapse_threshold_ms(&self) -> i32 {
        let ms = self.settings.auto_collapse_ms();
        if ms < 0 {
            K_LEAVE_COLLAPSE_MS
        } else {
            ms
        }
    }

    /// 展开稳定态下的顶栏 collapse 区（DIP）：顶栏减去功能控件（tab 槽/复位/设置）后的剩余矩形。
    /// 与 fly-island `IslandHeader` 的 `island__collapse-target` 同构：占满顶栏剩余宽度、高 = 顶栏高。
    fn collapse_zones_dip(&self) -> Vec<media_card::Rect> {
        let Some(layout) = self.panel_layout_dip() else {
            return Vec::new();
        };
        let mut controls =
            Vec::with_capacity(media_card::K_TAB_SLOTS + 2);
        for r in layout.bar.tabs.iter() {
            controls.push(*r);
        }
        controls.push(layout.bar.btn_reset);
        controls.push(layout.bar.btn_settings);
        collapse_zone(layout.bar.bar, &controls)
    }

    /// 屏幕点是否落在顶栏 collapse 区（命中优先级：功能控件 > collapse 区 > 其它）。
    /// 控件矩形内一律不算（与 fly-island 的按钮事件 stopPropagation 同效；这里再兜一层浮点边界）。
    fn screen_pt_in_collapse_zone(&self, pt: (i32, i32)) -> bool {
        let Some(layout) = self.panel_layout_dip() else {
            return false;
        };
        let Some((x, y)) = self.screen_pt_to_panel_dip(pt) else {
            return false;
        };
        if media_card::panel_hit(&layout, x, y).is_some() {
            return false;
        }
        self.collapse_zones_dip()
            .iter()
            .any(|z| z.contains(x, y))
    }

    /// 托盘图标首次添加失败 → 起 2 秒定时器重试（最多 10 次）。
    fn schedule_tray_retry(&mut self) {
        if self.tray.is_added() {
            return;
        }
        unsafe {
            SetTimer(Some(self.hwnd), K_TIMER_TRAY_RETRY, K_TRAY_RETRY_MS, None);
        }
        crate::logline!(
            "tray retry scheduled interval_ms={} max_attempts={} (Shell_NotifyIcon failed)",
            K_TRAY_RETRY_MS,
            K_TRAY_RETRY_MAX
        );
    }

    fn tray_retry_tick(&mut self) {
        if self.tray.is_added() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), K_TIMER_TRAY_RETRY);
            }
            return;
        }
        self.tray_retry_attempts += 1;
        self.tray.add();
        if self.tray.is_added() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), K_TIMER_TRAY_RETRY);
            }
            crate::logline!("tray icon added=true after retries={}", self.tray_retry_attempts);
        } else if self.tray_retry_attempts >= K_TRAY_RETRY_MAX {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), K_TIMER_TRAY_RETRY);
            }
            crate::logline!(
                "tray retry exhausted attempts={} fallback=island_right_click_menu(5 items)",
                self.tray_retry_attempts
            );
        } else {
            crate::logline!(
                "tray retry attempt={} failed; next in {}ms",
                self.tray_retry_attempts,
                K_TRAY_RETRY_MS
            );
        }
    }

    /// 屏幕点 → 顶部功能区命中目标（展开稳定态才有；保留空位不可点）。
    fn screen_pt_on_bar(&self, pt: (i32, i32)) -> Option<media_card::PanelHit> {
        let layout = self.panel_layout_dip()?;
        let (x, y) = self.screen_pt_to_panel_dip(pt)?;
        media_card::panel_hit(&layout, x, y)
    }

    fn cursor_on_bar(&self) -> media_card::PanelHover {
        let pt = match self.test_cursor {
            Some(p) => p,
            None => {
                let mut p = POINT::default();
                if unsafe { GetCursorPos(&mut p) }.is_err() {
                    return media_card::PanelHover::None;
                }
                (p.x, p.y)
            }
        };
        match self.screen_pt_on_bar(pt) {
            Some(media_card::PanelHit::Reset) => media_card::PanelHover::Reset,
            Some(media_card::PanelHit::Settings) => media_card::PanelHover::Settings,
            Some(media_card::PanelHit::Tab(i)) => media_card::PanelHover::Tab(i),
            Some(media_card::PanelHit::More) => media_card::PanelHover::More,
            None => media_card::PanelHover::None,
        }
    }

    /// v0.26.15：WM_SETCURSOR 的实时命中判断（按此刻鼠标位置，不用上一 tick 的缓存 hover）。
    fn wants_hand_cursor_live(&self) -> bool {
        hover_wants_hand(self.cursor_on_bar(), self.compute_list_hover())
    }

    /// 功能区 hover：状态变化时记日志 + 重绘（hit tick 调用；光标由 hit_tick_inner / WM_SETCURSOR 统一设置）。
    fn update_bar_hover(&mut self) {
        let hover = self.cursor_on_bar();
        if hover == self.bar_hover {
            return;
        }
        self.bar_hover = hover;
        self.bar_hover_logged = true;
        crate::logline!(
            "panel bar hover={:?} cursor={}",
            hover,
            if hover != media_card::PanelHover::None { "hand" } else { "arrow" }
        );
        if !self.animating {
            self.render();
        }
    }

    /// 功能区松手消费：切 tab / 插件槽 / 「…」溢出菜单 / 复位（二次确认）/ 设置窗；不触发展开收起。
    fn activate_bar(&mut self, hit: media_card::PanelHit) {
        match hit {
            media_card::PanelHit::Tab(i) => self.activate_tab_index(i),
            media_card::PanelHit::More => self.open_more_menu(),
            media_card::PanelHit::Settings => {
                crate::logline!("panel bar settings button clicked");
                settings_ui::open();
            }
            media_card::PanelHit::Reset => self.on_reset_click(),
        }
    }

    /// 「恢复默认位置」按钮：第一次点击进入确认态（3s 超时），确认后第二次点击真正执行。
    fn on_reset_click(&mut self) {
        let now = tick64();
        if self.reset_armed_until != 0 && now < self.reset_armed_until {
            self.reset_armed_until = 0;
        self.set_toast(crate::i18n::t(crate::i18n::K_TOAST_RESET_DONE), K_TOAST_MS);
            crate::logline!("panel bar reset-pos confirmed (second click) -> execute reset_position_to_default");
            self.reset_position_to_default();
        } else {
            self.reset_armed_until = now + K_RESET_ARM_MS;
        self.set_toast(crate::i18n::t(crate::i18n::K_TOAST_RESET_CONFIRM), K_RESET_ARM_MS);
            crate::logline!("panel bar reset-pos armed for {}ms (click again to confirm)", K_RESET_ARM_MS);
        }
        self.dirty = true;
        if !self.animating {
            self.render();
        }
    }

    fn set_toast(&mut self, text: &'static str, ms: u64) {
        self.toast = Some(ToastState { text, until: tick64() + ms });
    }

    /// 确认态 / Toast 超时清理（hit tick 调用；到期后重画一次去掉高亮/Toast）。
    fn poll_toast(&mut self) {
        let now = tick64();
        let mut changed = false;
        if self.reset_armed_until != 0 && now >= self.reset_armed_until {
            self.reset_armed_until = 0;
            changed = true;
            crate::logline!("panel bar reset-pos confirm timeout (armed state cleared)");
        }
        if let Some(t) = self.toast {
            if now >= t.until {
                self.toast = None;
                changed = true;
                crate::logline!("panel toast cleared");
            }
        }
        if changed {
            self.dirty = true;
            if !self.animating {
                self.render();
            }
        }
    }

    fn show_tray_menu(&mut self) {
        // 托盘图标的右键菜单保留（岛本体右键不再弹菜单，见 wndproc WM_RBUTTONUP）。
        self.menu_open = true;
        // v0.9.2：日志带上当前语言与菜单文案（验收 grep：切语言后下一次右键即新文案）。
        let labels: Vec<&str> = tray::menu_plan(crate::i18n::lang())
            .into_iter()
            .filter(|(id, _)| *id != 0)
            .map(|(_, text)| text)
            .collect();
        crate::logline!(
            "tray menu opened items=5 lang={} labels=\"{}\" (tray icon only)",
            crate::i18n::lang().as_str(),
            labels.join("|")
        );
        let cmd = tray::show_menu(self.hwnd);
        self.menu_open = false;
        match cmd {
            Some(tray::CMD_TOGGLE) => self.toggle(),
            Some(tray::CMD_TONE_DARK) => self.set_tone_persist(true),
            Some(tray::CMD_TONE_CLEAR) => self.set_tone_persist(false),
            Some(tray::CMD_SETTINGS) => settings_ui::open(),
            Some(tray::CMD_QUIT) => {
                let _ = unsafe {
                    PostMessageW(Some(self.hwnd), windows::Win32::UI::WindowsAndMessaging::WM_CLOSE, WPARAM(0), LPARAM(0))
                };
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------- v0.16.0：剪贴板 / 文件辅助

/// `&str` → 以 NUL 结尾的 UTF-16（Win32 宽字符串调用用）。
fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 读剪贴板自定义格式（DWORD 标志）——`ExcludeClipboardContentFromMonitorProcessing` /
/// `CanIncludeInClipboardHistory`：需在 `OpenClipboard` 已成功时调用。失败 → None。
fn clipboard_flag_u32(format_id: u32) -> Option<u32> {
    if format_id == 0 {
        return None;
    }
    unsafe {
        let h = GetClipboardData(format_id).ok()?;
        if h.0.is_null() {
            return None;
        }
        let p = GlobalLock(HGLOBAL(h.0));
        if p.is_null() {
            return None;
        }
        let v = *(p as *const u32);
        let _ = GlobalUnlock(HGLOBAL(h.0));
        Some(v)
    }
}

/// 从 HDROP 读路径列表（最多 `max` 个；空/失败跳过）。不负责 `DragFinish`。
fn read_hdrop_paths(hdrop: HDROP, max: usize) -> Vec<String> {
    unsafe {
        let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None).min(max as u32);
        let mut out = Vec::new();
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, None) as usize;
            if len == 0 {
                continue;
            }
            let mut buf = vec![0u16; len + 1];
            let got = DragQueryFileW(hdrop, i, Some(&mut buf)) as usize;
            if got == 0 {
                continue;
            }
            let s = String::from_utf16_lossy(&buf[..got.min(len)]);
            if !s.trim().is_empty() {
                out.push(s);
            }
        }
        out
    }
}

/// v0.18.0 验收钩子：`--test-plugin` 的 spec → 调插件中心同一组 `plugin::` 函数（不依赖鼠标点设置行）。
fn run_plugin_test_spec(spec: &str) -> Result<String, String> {
    if let Some(rest) = spec.strip_prefix("import-folder:") {
        let m = crate::plugin::import_folder(Path::new(rest))?;
        return Ok(format!("import-folder id={} version={}", m.id, m.version));
    }
    if let Some(rest) = spec.strip_prefix("import:") {
        let m = crate::plugin::import_archive(Path::new(rest))?;
        return Ok(format!("import id={} version={}", m.id, m.version));
    }
    if let Some(rest) = spec.strip_prefix("toggle:") {
        let (id, on) = rest.rsplit_once(':').ok_or("toggle spec: <id>:<0|1>")?;
        crate::plugin::set_enabled(id, on == "1")?;
        return Ok(format!("toggle id={} on={}", id, on));
    }
    if let Some(rest) = spec.strip_prefix("command:") {
        let (id, cmd) = rest.split_once(':').ok_or("command spec: <id>:<cmd>")?;
        crate::plugin::run_command(id, cmd)?;
        return Ok(format!("command id={} cmd={}", id, cmd));
    }
    if let Some(rest) = spec.strip_prefix("download:") {
        let entries = crate::plugin::catalog_entries();
        let e = entries.iter().find(|e| e.id == rest).ok_or_else(|| format!("catalog entry not found: {rest}"))?;
        let m = crate::plugin::download_install(e)?;
        return Ok(format!("download id={} version={} url={}", m.id, m.version, e.url));
    }
    if let Some(rest) = spec.strip_prefix("remove:") {
        crate::plugin::uninstall(rest)?;
        return Ok(format!("remove id={}", rest));
    }
    if let Some(token) = spec.strip_prefix("tab-up:") {
        crate::plugin::move_tab(token, -1)?;
        return Ok(format!("tab-up token={}", token));
    }
    if let Some(token) = spec.strip_prefix("tab-down:") {
        crate::plugin::move_tab(token, 1)?;
        return Ok(format!("tab-down token={}", token));
    }
    if let Some(rest) = spec.strip_prefix("icon-adapt:") {
        let (id, on) = rest.rsplit_once(':').ok_or("icon-adapt spec: <id>:<0|1>")?;
        crate::plugin::set_icon_adapt(id, on == "1" || on.eq_ignore_ascii_case("auto"))?;
        return Ok(format!("icon-adapt id={} on={}", id, on));
    }
    if spec == "refresh" {
        let (n, errs) = crate::plugin::refresh();
        return if errs.is_empty() { Ok(format!("refresh installed={}", n)) } else { Err(errs) };
    }
    Err(format!("unknown plugin spec: {spec}"))
}

/// v0.16.0：进程内构造 HDROP（测试 `on_drop_hdrop` / `read_hdrop_paths` 用；布局与 `clipboard_set_files` 相同）。
/// 调用方把返回的 HDROP 交给 `on_drop_hdrop`（内部 `DragFinish` 释放）。
fn build_hdrop(paths: &[String]) -> Option<HDROP> {
    let wides: Vec<Vec<u16>> = paths
        .iter()
        .take(clipboard::K_MAX_FILES)
        .map(|p| p.encode_utf16().chain(std::iter::once(0)).collect())
        .collect();
    if wides.is_empty() {
        return None;
    }
    let header = std::mem::size_of::<DROPFILES>();
    let payload: usize = wides.iter().map(|w| w.len() * 2).sum::<usize>() + 2;
    let total = header + payload;
    unsafe {
        let hglobal = GlobalAlloc(GMEM_MOVEABLE, total).ok()?;
        let p = GlobalLock(hglobal);
        if p.is_null() {
            let _ = GlobalFree(Some(hglobal));
            return None;
        }
        let df = DROPFILES {
            pFiles: header as u32,
            pt: POINT { x: 0, y: 0 },
            fNC: false.into(),
            fWide: true.into(),
        };
        std::ptr::write(p as *mut DROPFILES, df);
        let mut off = header;
        for w in &wides {
            let b = w.len() * 2;
            std::ptr::copy_nonoverlapping(w.as_ptr() as *const u8, (p as *mut u8).add(off), b);
            off += b;
        }
        *(p as *mut u8).add(off) = 0;
        *(p as *mut u8).add(off + 1) = 0;
        let _ = GlobalUnlock(hglobal);
        Some(HDROP(hglobal.0))
    }
}

/// 单行预览：空白折叠为一个空格；超过 `max_chars` 截断加 `…`（char 边界安全）。
fn single_line_preview(s: &str, max_chars: usize) -> String {
    let flat: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max_chars {
        return flat;
    }
    let mut out: String = flat.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// 路径 → 显示名（最后一个 `\` 或 `/` 之后；根路径原样）。
fn file_display_name(path: &str) -> String {
    let trimmed = path.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() {
        return path.to_string();
    }
    match trimmed.rsplit(['\\', '/']).next() {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => path.to_string(),
    }
}

/// 路径 → 所在目录（去掉最后一段；无分隔符 → 空）。
fn parent_dir_display(path: &str) -> String {
    let trimmed = path.trim_end_matches(['\\', '/']);
    match trimmed.rfind(['\\', '/']) {
        Some(0) => trimmed[..1].to_string(),
        Some(i) => trimmed[..i].to_string(),
        None => String::new(),
    }
}

// ---------------------------------------------------------------- 窗口过程

/// v0.26.15：悬浮手型光标的唯一判定规则（acceptance 可单测）：
/// 顶部功能区任意可点目标（tab/设置齿轮/…/复位）→ 手型；列表页仅可点消息行、插件可点卡片、
/// 剪贴板右上扩展入口 → 手型。删除 × 与只读行保持箭头（沿用 v0.6.9 起的既有语义）。
fn hover_wants_hand(bar: media_card::PanelHover, list: media_card::ListHover) -> bool {
    bar != media_card::PanelHover::None
        || matches!(
            list,
            media_card::ListHover::Notice(_)
                | media_card::ListHover::Tile(_, _)
                | media_card::ListHover::TitleAction
        )
}

/// v0.26.15：应用悬浮光标。命中可点项时使用 IDC_HAND，其余（含只读行、非客户区/桌面上方）
/// 一律 IDC_ARROW；由 tick 与 WM_SETCURSOR 共用，不再依赖「先被系统重置成箭头、等下一 tick 再改回手型」。
fn set_hover_cursor(hand: bool) {
    unsafe {
        let cur = LoadCursorW(None, if hand { IDC_HAND } else { IDC_ARROW }).unwrap_or_default();
        SetCursor(Some(cur));
    }
}

unsafe extern "system" fn wndproc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    let app = app_ptr();
    if !app.is_null() {
        match msg {
            windows::Win32::UI::WindowsAndMessaging::WM_SETCURSOR => {
                // v0.26.15：命中测试码在 lParam 低字；HTCLIENT 时由本窗口决定光标并返回 TRUE，
                // 阻止 DefWindowProc 用类光标（箭头）覆盖导致手型/箭头随鼠标移动交替闪烁。
                // 用实时命中而不是缓存 hover：鼠标从空白处滑入可点项的第一条 WM_SETCURSOR 就是手型。
                let hit = (lp.0 as u32 & 0xFFFF) as u32;
                if hit == HTCLIENT as u32 {
                    set_hover_cursor((*app).wants_hand_cursor_live());
                    return LRESULT(1);
                }
            }
            windows::Win32::UI::WindowsAndMessaging::WM_NCHITTEST => {
                // task-55：窗口 = 面板，窗口内仍按 squircle 形状判定（圆角外穿透到桌面）。
                let x = (lp.0 as u32 & 0xFFFF) as i16 as i32;
                let y = ((lp.0 as u32 >> 16) & 0xFFFF) as i16 as i32;
                if (*app).pt_on_island((x, y)) {
                    return LRESULT(HTCLIENT as isize);
                }
                return LRESULT(HTTRANSPARENT as isize);
            }
            windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONDOWN => {
                (*app).on_lbutton_down(lp);
                return LRESULT(0);
            }
            windows::Win32::UI::WindowsAndMessaging::WM_MOUSEMOVE => {
                (*app).on_mouse_move(lp);
                return LRESULT(0);
            }
            windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONUP => {
                (*app).on_lbutton_up();
                return LRESULT(0);
            }
            windows::Win32::UI::WindowsAndMessaging::WM_MOUSEWHEEL => {
                // v0.5：只有「列表页 + 光标在 list 矩形内」才滚动列表；其余交回 DefWindowProc。
                if (*app).on_mouse_wheel(wp, lp) {
                    return LRESULT(0);
                }
            }
            windows::Win32::UI::WindowsAndMessaging::WM_CAPTURECHANGED => {
                (*app).perf.end_drag();
                (*app).drag = DragState::default();
                // 音量滑轨拖动期间丢失鼠标捕获（Alt-Tab / 安全桌面 / UAC）→ 取消拖动：
                // 不做最终提交（已提交的中间值保留，不回跳）。
                if (*app).card_volume_drag.is_some() {
                    (*app).finish_volume_drag(false);
                }
                // 进度条拖动期间丢失鼠标捕获（Alt-Tab / 安全桌面 / UAC）→ 取消拖动：
                // 不 seek、不回弹（`media_state` 从未被改，下一帧仍是真实进度）。
                if (*app).card_progress_drag.is_some() {
                    (*app).finish_progress_drag(false);
                }
                return LRESULT(0);
            }
            windows::Win32::UI::WindowsAndMessaging::WM_RBUTTONUP => {
                // 用户方案（task-18）：岛本体右键不再弹任何菜单；设置入口在展开态右上角齿轮，
                // 退出/设置走托盘图标右键菜单。
                return LRESULT(0);
            }
            windows::Win32::UI::WindowsAndMessaging::WM_TIMER => {
                match wp.0 {
                    K_TIMER_FRAME => (*app).frame_tick(),
                    K_TIMER_HIT => (*app).hit_tick(),
                    K_TIMER_TEXT => (*app).text_tick(),
                    K_TIMER_DUMP => (*app).dump_now(),
                    K_TIMER_TRAY_RETRY => (*app).tray_retry_tick(),
                    _ => {}
                }
                return LRESULT(0);
            }
            // v0.7.0：显示器拓扑变化（分辨率/数量/主屏/工作区）→ 置 dirty，下一次 hit_tick
            // 立即重新枚举 + diff（不直接在消息里做重活，避免重入）。
            windows::Win32::UI::WindowsAndMessaging::WM_DISPLAYCHANGE => {
                (*app).topology_dirty = true;
                return LRESULT(0);
            }
            // v0.9.1：WM_SETTINGCHANGE 既可能来自显示器拓扑变化，也可能来自系统主题切换
            // （ImmersiveColorSet）。除拓扑 dirty 外，再让「跟随系统」重读深浅并热应用；
            // 非 system 模式内部直接返回（零成本）。
            windows::Win32::UI::WindowsAndMessaging::WM_SETTINGCHANGE => {
                (*app).topology_dirty = true;
                (*app).on_system_setting_change("WM_SETTINGCHANGE");
                return LRESULT(0);
            }
            // v0.7.0：窗口跨屏 → Per-Monitor-V2 的 WM_DPICHANGED。low word = 新 DPI。
            // 不动系统建议矩形（lParam）：岛的位置/尺寸完全由自己的布局状态机决定。
            windows::Win32::UI::WindowsAndMessaging::WM_DPICHANGED => {
                let new_dpi = (wp.0 as u32) & 0xFFFF;
                if new_dpi > 0 {
                    (*app).on_dpi_changed(new_dpi as f32 / 96.0, "window");
                }
                return LRESULT(0);
            }
            WM_OPEN_SETTINGS => {
                settings_ui::open();
                return LRESULT(0);
            }
            WM_TRAYICON => {
                let code = (lp.0 as u32) & 0xFFFF;
                if code == windows::Win32::UI::WindowsAndMessaging::WM_RBUTTONUP {
                    (*app).show_tray_menu();
                } else if code == windows::Win32::UI::WindowsAndMessaging::WM_LBUTTONUP {
                    (*app).toggle();
                }
                return LRESULT(0);
            }
            // v0.16.0：文件拖入岛（DragAcceptFiles）→ 暂存到剪贴板页的文件列表。
            WM_DROPFILES => {
                (*app).on_drop_hdrop(HDROP(wp.0 as *mut c_void));
                return LRESULT(0);
            }
            windows::Win32::UI::WindowsAndMessaging::WM_CLOSE => {
                // v0.4.0 位置记忆：退出前保存「用户关闭时所在的位置」。
                // 托盘「退出」也是 PostMessage(WM_CLOSE) 走这里，因此两条退出路径共用同一保存点。
                // 保存的是 anchor（完整态位置），tuck 细线态不会污染（见 save_position 注释）。
                (*app).save_position();
                crate::plugin::shutdown_all();
                unsafe { PostQuitMessage(0) };
                return LRESULT(0);
            }
            windows::Win32::UI::WindowsAndMessaging::WM_DESTROY => {
                // 不重复保存：正常退出走 WM_CLOSE；这里只结束消息循环（--dump 钩子也走 PostQuitMessage）。
                crate::plugin::shutdown_all();
                unsafe { PostQuitMessage(0) };
                return LRESULT(0);
            }
            _ => {}
        }
    }
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

// ---------------------------------------------------------------- WinMain

// ---------------------------------------------------------------- v0.7.0：启动位置恢复计划

/// 位置恢复来源（日志/验收 grep 用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RestoreSource {
    /// 精确命中该显示器的 key（`\\.\DISPLAYn`）。
    PerMonitor,
    /// 设备名变了但几何一致（hot-plug 后 DISPLAYn 编号变化）。
    MonitorGeometry,
    /// 旧版单条数据（`positions` 缺失）→ 当作**主屏**位置。
    LegacyPrimary,
    /// 旧版单条数据里 `monitor` 正好等于当前启动屏 key。
    LegacyKey,
    /// 没有可用保存位置 → 默认顶部居中。
    Default,
}

impl RestoreSource {
    fn label(self) -> &'static str {
        match self {
            RestoreSource::PerMonitor => "per-monitor",
            RestoreSource::MonitorGeometry => "monitor-geometry",
            RestoreSource::LegacyPrimary => "legacy-primary",
            RestoreSource::LegacyKey => "legacy-key",
            RestoreSource::Default => "default",
        }
    }
}

/// 纯数据：启动时该用哪条保存位置、保存时的 DPI/工作区（用于换算）。
#[derive(Debug, Clone, Copy)]
struct RestorePlan {
    source: RestoreSource,
    /// 保存的收起态**左边缘** x + 窗口顶部 y（device px）。
    pos: Option<(i32, i32)>,
    /// 保存时的 dpiScale。
    entry_scale: f32,
    /// 保存时该显示器工作区（DPI 变化时按它换算 DIP 相对位置）。
    entry_work: monitors::MonRect,
}

/// 纯函数：为启动屏选择位置记忆条目（可注入显示器列表/条目，单测覆盖）。
///
/// 优先级：精确 key → 几何（rect 相同）→ legacy（旧数据当主屏；非主屏需 key 相同）→ 默认。
fn choose_restore_plan(
    entries: &[config::SavedMonitorPos],
    legacy: Option<&config::SavedPosition>,
    monitors: &[monitors::MonitorInfo],
    start: &monitors::MonitorInfo,
) -> RestorePlan {
    let _ = monitors; // 保留参数：未来可做“最近屏”策略；当前只对启动屏决策
    let to_plan = |source: RestoreSource, e: &config::SavedMonitorPos| RestorePlan {
        source,
        pos: Some((e.x, e.y)),
        entry_scale: e.scale(),
        entry_work: if e.work[2] > 0 && e.work[3] > 0 {
            monitors::MonRect::new(e.work[0], e.work[1], e.work[2], e.work[3])
        } else {
            start.work
        },
    };
    // 1) 精确 key
    if let Some(e) = entries.iter().find(|e| e.monitor == start.key()) {
        return to_plan(RestoreSource::PerMonitor, e);
    }
    // 2) 几何回退（设备名变化：rect 完全一致）
    if start.rect.w > 0 && start.rect.h > 0 {
        if let Some(e) = entries.iter().find(|e| {
            e.rect[2] > 0
                && e.rect[3] > 0
                && e.rect == [start.rect.x, start.rect.y, start.rect.w, start.rect.h]
        }) {
            return to_plan(RestoreSource::MonitorGeometry, e);
        }
    }
    // 3) legacy 单条（旧数据当主屏位置；非主屏只有 key 完全相同时才用）
    if let Some(l) = legacy {
        let key_matches = !l.monitor.is_empty() && l.monitor == start.key();
        if key_matches {
            return RestorePlan {
                source: RestoreSource::LegacyKey,
                pos: Some((l.x, l.y)),
                entry_scale: if l.dpi > 0.0 { l.dpi } else { 1.0 },
                entry_work: start.work,
            };
        }
        if start.primary {
            return RestorePlan {
                source: RestoreSource::LegacyPrimary,
                pos: Some((l.x, l.y)),
                entry_scale: if l.dpi > 0.0 { l.dpi } else { 1.0 },
                entry_work: start.work,
            };
        }
    }
    RestorePlan {
        source: RestoreSource::Default,
        pos: None,
        entry_scale: 1.0,
        entry_work: start.work,
    }
}

/// 纯函数：把保存位置换算到当前屏当前 DPI，并返回 **anchor 中心 x + 顶部 y**（device px）。
///
/// - 保存的 x 是收起态左边缘 → 转中心：`x + collapsed_w/2`；
/// - DPI 变化：`monitors::rescale_position` 按「工作区相对 DIP 位置」换算（见该函数文档）；
/// - 结果必须落在启动屏工作区内（左边缘或中心任一命中即算），否则 None（调用方走默认位置）。
fn restore_anchor(
    plan: &RestorePlan,
    start: &monitors::MonitorInfo,
    collapsed_w: i32,
    scale: f32,
) -> Option<(i32, i32, bool)> {
    let (sx, sy) = plan.pos?;
    let dpi_changed = (plan.entry_scale - scale).abs() > 0.001;
    let work_changed = plan.entry_work != start.work;
    let (rx, ry) = if dpi_changed || work_changed {
        monitors::rescale_position(
            (sx, sy),
            plan.entry_scale,
            scale,
            &plan.entry_work,
            &start.work,
        )
    } else {
        (sx, sy)
    };
    let cx = rx.saturating_add(collapsed_w / 2);
    if start.work.contains((rx, ry)) || start.work.contains((cx, ry)) {
        Some((cx, ry, dpi_changed || work_changed))
    } else {
        None
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 单实例互斥体结果（P2 修复：CreateMutexW 可能返回 NULL，不能直接继续当成功）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MutexState {
    /// CreateMutexW 失败（句柄为 NULL），带 GetLastError 值。
    /// Low 完整性 / 权限不足时常见 err=5（拒绝访问）——此时必须靠窗口/进程层兜底，不能直接放行。
    Failed(u32),
    /// 互斥体已存在：另一个实例在跑，当前应退出。
    AlreadyRunning,
    /// 新建/打开成功，由当前进程持有。
    Ok,
}

fn classify_single_instance_mutex(mutex: HANDLE, last_err: u32) -> MutexState {
    if mutex.0.is_null() {
        MutexState::Failed(last_err)
    } else if last_err == windows::Win32::Foundation::ERROR_ALREADY_EXISTS.0 {
        MutexState::AlreadyRunning
    } else {
        MutexState::Ok
    }
}

/// 三层单实例检测的结论（纯数据，便于单测）。
#[derive(Debug, Clone, PartialEq, Eq)]
enum SingleInstanceVerdict {
    /// 互斥体成功且窗口层也没发现别的岛窗口（进程层不查，省开销）。
    MutexExclusive,
    /// 互斥体不可用，但窗口层 + 进程层都确认没有别的实例：放行。
    LayeredExclusive,
    /// 发现另一个实例：当前进程退出（exit 0，不弹窗）。
    Reject(InstanceEvidence),
}

/// 判定另一个实例存在的证据 / 命中的层。
#[derive(Debug, Clone, PartialEq, Eq)]
enum InstanceEvidence {
    /// 命名互斥体已存在（CreateMutexW 返回 ERROR_ALREADY_EXISTS）。
    Mutex,
    /// 按窗口类名找到另一个岛窗口（本进程此时尚未创建窗口）。
    Window(isize),
    /// 按进程枚举找到另一个 mland.exe（pid + 完整 exe 路径）。
    Process { pid: u32, exe: String },
}

/// 三层检测的纯判定函数（单测覆盖三条拦截路径）。
/// - 互斥体已存在 → 拒绝；
/// - 互斥体成功也**补查窗口层**（~µs）：堵住"Low/互斥体建不成的实例先跑起来 → 正常实例
///   后启动时 CreateMutexW 反而成功 → 误判独苗 → 两个岛"的顺序漏洞；
/// - 互斥体不可用（Low 完整性 err=5 等）→ 进程层优先（日志带 pid+exe，最可诊断），窗口层再兜底。
fn decide_single_instance(
    mutex: MutexState,
    other_window: Option<isize>,
    other_process: Option<(u32, String)>,
) -> SingleInstanceVerdict {
    match mutex {
        MutexState::AlreadyRunning => SingleInstanceVerdict::Reject(InstanceEvidence::Mutex),
        MutexState::Ok => {
            // 互斥体成功也常做一次窗口类名检查；进程枚举仍然只在互斥体失败时做（省开销）。
            if let Some(hwnd) = other_window {
                SingleInstanceVerdict::Reject(InstanceEvidence::Window(hwnd))
            } else {
                SingleInstanceVerdict::MutexExclusive
            }
        }
        MutexState::Failed(_) => {
            if let Some((pid, exe)) = other_process {
                SingleInstanceVerdict::Reject(InstanceEvidence::Process { pid, exe })
            } else if let Some(hwnd) = other_window {
                SingleInstanceVerdict::Reject(InstanceEvidence::Window(hwnd))
            } else {
                SingleInstanceVerdict::LayeredExclusive
            }
        }
    }
}

// ---------------------------------------------------------------- 进程枚举（CreateToolhelp32Snapshot）
// 约束是"只改 main.rs"：不往 Cargo.toml 加 windows feature，所以这里直接声明 kernel32 导出。
// PROCESSENTRY32W 布局与 Windows SDK 完全一致（含 szExeFile[260]，总 568 字节）。

const K_TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
const K_PROCESS_ENTRY_EXE_MAX: usize = 260;

#[repr(C)]
struct ProcessEntry32W {
    dw_size: u32,
    cnt_usage: u32,
    th32_process_id: u32,
    th32_default_heap_id: usize,
    th32_module_id: u32,
    cnt_threads: u32,
    th32_parent_process_id: u32,
    pc_pri_class_base: i32,
    dw_flags: u32,
    sz_exe_file: [u16; K_PROCESS_ENTRY_EXE_MAX],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateToolhelp32Snapshot(dw_flags: u32, th32_process_id: u32) -> HANDLE;
    fn Process32FirstW(snapshot: HANDLE, entry: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(snapshot: HANDLE, entry: *mut ProcessEntry32W) -> i32;
}

/// 第二层兜底：按窗口类名找已存在的岛窗口（本进程窗口此时还没创建，找到即是别的实例）。
fn find_other_island_window() -> Option<isize> {
    let class_name = wide(K_WINDOW_CLASS);
    let found = unsafe { FindWindowW(PCWSTR::from_raw(class_name.as_ptr()), PCWSTR::null()) };
    found.ok().map(|hwnd| hwnd.0 as isize)
}

/// 第三层兜底：枚举进程找别的 `mland.exe`（排除自己），返回 (pid, 完整 exe 路径)。
/// 不同路径的两个构建都叫 mland.exe，所以这一层能拦住它们。
fn find_other_mland_process() -> Option<(u32, String)> {
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(K_TH32CS_SNAPPROCESS, 0);
        // INVALID_HANDLE_VALUE = (HANDLE)-1：snapshot 失败时不做进程层判定（窗口层仍兜底）。
        if snapshot.0.is_null() || snapshot.0 as isize == -1 {
            return None;
        }
        let mut entry = std::mem::zeroed::<ProcessEntry32W>();
        entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
        let self_pid = GetCurrentProcessId();
        let mut found = None;
        if Process32FirstW(snapshot, &mut entry) != 0 {
            loop {
                let name_end = entry
                    .sz_exe_file
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(K_PROCESS_ENTRY_EXE_MAX);
                let name = String::from_utf16_lossy(&entry.sz_exe_file[..name_end]);
                let pid = entry.th32_process_id;
                if pid != 0 && pid != self_pid && name.eq_ignore_ascii_case("mland.exe") {
                    found = Some((pid, process_exe_path(pid)));
                    break;
                }
                if Process32NextW(snapshot, &mut entry) == 0 {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
        found
    }
}

/// 取进程的完整 exe 路径；权限不足时返回 `<unknown>`（不能因为取不到路径就漏判）。
fn process_exe_path(pid: u32) -> String {
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return "<unknown>".to_string();
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let path = if QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR::from_raw(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok()
        {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            "<unknown>".to_string()
        };
        let _ = CloseHandle(handle);
        path
    }
}

/// 「展开外观」参数变更判定：返回触发设置预览的字段名（用于日志），不触发返回 None。
/// 触发（需要即时可视化）：expanded_w / expanded_h / radius / band / ca / tone 模式 / font_percent。
/// 不触发（不打扰，岛保持原状态）：collapsed_w / collapsed_h / autostart / tuck_delay_secs / tuck_never。
fn appearance_preview_reason(old: &Settings, new: &Settings) -> Option<&'static str> {
    if new.expanded_w != old.expanded_w {
        return Some("expanded_w");
    }
    if new.expanded_h != old.expanded_h {
        return Some("expanded_h");
    }
    if new.radius != old.radius {
        return Some("radius");
    }
    if new.band != old.band {
        return Some("band");
    }
    if new.ca != old.ca {
        return Some("ca");
    }
    // v0.9.1：色调「模式」变化触发预览（system 模式下系统主题变化不触发预览，避免被打扰）。
    if new.tone_mode != old.tone_mode {
        return Some("tone");
    }
    if new.font_scale != old.font_scale {
        return Some("font_percent");
    }
    // v0.5.9 自适应界面：改显示条数/歌词行数会改变展开面板高度 → 同样展开预览，即时可见。
    if new.messages_rows != old.messages_rows {
        return Some("messages_rows");
    }
    if new.lyrics_lines != old.lyrics_lines {
        return Some("lyrics_lines");
    }
    None
}

/// 设置窗当前是否打开（按窗口类名查；窗口关闭时 settings_ui 会 DestroyWindow，所以找到即打开）。
/// 只读检测，不改 settings_ui.rs 接口。
fn settings_window_open() -> bool {
    let class_name = wide(K_SETTINGS_WINDOW_CLASS);
    unsafe { FindWindowW(PCWSTR::from_raw(class_name.as_ptr()), PCWSTR::null()) }.is_ok()
}

/// 展开态顶栏的 **collapse 区**（v0.5.3，fly-island `island__collapse-target` 同构）：
/// 顶栏矩形减去功能控件（tab 槽 / 复位 / 设置）后的剩余水平区间，每个区间都是整条顶栏高。
///
/// - 控件优先：控件占用的 x 区间一律不算 collapse 区（点控件不收起）；
/// - 返回 `Vec<Rect>` 而不是单个 Rect：控件可能把顶栏切成多块（fly-island 里 collapse-target
///   是 flex 剩余宽度，本质是「顶栏减控件」；这里用通用做法，控件不在两端时也能正确切开）；
/// - 控件区间先裁剪到顶栏内、再合并重叠，避免负宽度/重复矩形。
fn collapse_zone(bar: media_card::Rect, controls: &[media_card::Rect]) -> Vec<media_card::Rect> {
    if bar.right <= bar.left + 0.5 || bar.bottom <= bar.top + 0.5 {
        return Vec::new();
    }
    // 每个控件只关心水平占用（全部控件都在顶栏高度内），裁剪 + 排序 + 合并。
    let mut spans: Vec<(f32, f32)> = controls
        .iter()
        .filter_map(|c| {
            let left = c.left.max(bar.left);
            let right = c.right.min(bar.right);
            if right > left { Some((left, right)) } else { None }
        })
        .collect();
    spans.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut merged: Vec<(f32, f32)> = Vec::with_capacity(spans.len());
    for (left, right) in spans {
        match merged.last_mut() {
            Some(last) if left <= last.1 => last.1 = last.1.max(right),
            _ => merged.push((left, right)),
        }
    }
    let mut out = Vec::with_capacity(merged.len() + 1);
    let mut x = bar.left;
    for (left, right) in merged {
        if left > x + 0.5 {
            out.push(media_card::Rect::new(x, bar.top, left, bar.bottom));
        }
        x = x.max(right);
    }
    if x < bar.right - 0.5 {
        out.push(media_card::Rect::new(x, bar.top, bar.right, bar.bottom));
    }
    out
}

/// 悬停展开判定（纯函数，便于单测）：Hover 模式 + 收起态 + 已武装 + 停留 ≥ 阈值。
/// `threshold_ms = 0` 表示「碰到立即展开」（停留 0ms 即满足）。
/// 不包含拖动/输入窗/动画等运行时抑制条件（那些在 `hit_tick_inner` 里另判）。
fn hover_should_expand(hover_mode: bool, expanded: bool, armed: bool, inside_ms: i32, threshold_ms: i32) -> bool {
    hover_mode && !expanded && armed && threshold_ms >= 0 && inside_ms >= threshold_ms
}

/// 锁屏启发式（v0.6.8 自动弹出后台轮询用）：锁屏后默认桌面没有前台窗口 → `GetForegroundWindow()==NULL`。
///
/// 为什么不用更严格的锁屏事件：需要 `Win32_System_RemoteDesktop` feature（本轮写域不含 Cargo.toml）。
/// 这里只用于**暂停后台轮询**：判断错误最坏结果是「锁屏期间仍以 2s 轮询」（CPU 略增）或
/// 「罕见无前台窗口时暂停」（解锁后下一次轮询补齐），不影响正确性。
fn desktop_locked_heuristic() -> bool {
    unsafe { GetForegroundWindow().0.is_null() }
}

/// 展开后自动收起判定（纯函数，便于单测）：展开态 + 离开时长 ≥ 阈值。
/// `auto_collapse_ms = 0` 表示「离开立即收起」（v0.5.6 用户口径）。
fn idle_should_collapse(expanded: bool, auto_collapse_ms: i32, outside_ms: i32) -> bool {
    expanded && auto_collapse_ms >= 0 && outside_ms >= auto_collapse_ms
}

/// tuck 收回判定（纯函数，便于单测）：
/// - `tuck_never = true` → 永不收回（永不贴边）；
/// - 否则鼠标离开岛的真实时长 ≥ 配置延迟（ms）才收回。
fn should_hide_tuck(tuck_never: bool, delay_ms: u64, outside_real_ms: u64) -> bool {
    !tuck_never && outside_real_ms >= delay_ms
}

/// v0.26.16：普通收起胶囊是否位于可自动贴边的顶部带（与拖拽松手 near_top 同一阈值：
/// `K_TUCK_EDGE_CSS × scale`，1.5× 时 6 CSS → 9 device px，严格小于）。
/// 用于「展开→收起到顶部胶囊」时武装自动贴边；拖离顶部后 leave_tuck 清零，不会粘回。
fn tuck_arm_at_top(anchor_y: i32, work_top: i32, scale: f32) -> bool {
    monitors::near_top(anchor_y, work_top, (K_TUCK_EDGE_CSS * scale).round() as i32)
}

/// 自动贴边到点判定（纯函数，便于单测；v0.23.2 起为粘性贴边，v0.26.16 起 `sticky` 也包含
/// 「在顶部收起的普通胶囊」）：
/// - 必须已武装（`sticky=true`）：tuck 来源，或在顶部带内普通收起（v0.26.16）；
/// - 拖离顶部 leave_tuck 会清零 sticky，之后不会粘回；关闭贴边时也清除；
/// - 已经贴回（`tucked=true`）不重复；
/// - 动画中（展开/收起/tuck 过渡）、被拖动/按压/输入窗/预览/菜单占用时推迟；
/// - `tuck_never=true` 永不贴边；
/// - 鼠标离开真实时长 ≥ 贴边等待才收回。
/// 展开稳定态（`expanded=true` 且 `animating=false`）也允许到点直接贴边（会经 enter_tuck 收起）。
fn should_sticky_tuck(
    sticky: bool,
    tucked: bool,
    animating: bool,
    tuck_anim: bool,
    blocked: bool,
    tuck_never: bool,
    delay_ms: u64,
    outside_real_ms: u64,
) -> bool {
    sticky
        && !tucked
        && !animating
        && !tuck_anim
        && !blocked
        && !tuck_never
        && outside_real_ms >= delay_ms
}

/// v0.23.2：自动弹出「打开动作」在下一帧帧首才执行；在此之前不能推进 auto_pop 状态机，
/// 否则会把「还没展开」误判成用户自己收起（UserCollapsed），导致到点也不自动收起。
fn auto_pop_tick_allowed(auto_pop_open_pending: bool) -> bool {
    !auto_pop_open_pending
}

/// v0.9.1：检测 Windows「应用模式」是否浅色。
///
/// - `override_value`（debug 钩子 `--test-system-theme` / `--test-system-theme-change`）优先；
/// - 否则读 HKCU `AppsUseLightTheme`；**读取失败保守回落浅色**（→ 通透，与产品默认一致）并记日志；
/// - `source` 只用于日志区分（startup / WM_SETTINGCHANGE / test hook）。
///
/// 启动 / `WM_SETTINGCHANGE` / debug 钩子三处共用，保证只有一条检测口径。
fn detect_system_light(override_value: Option<bool>, source: &str) -> bool {
    if let Some(light) = override_value {
        logline!(
            "system theme override value={} source={} (debug hook)",
            if light { "light" } else { "dark" },
            source
        );
        return light;
    }
    let result = system_theme::system_uses_light_theme();
    if let Err(e) = &result {
        logline!("system theme read failed: {e} -> fallback light (effective clear)");
    }
    system_theme::light_or_fallback(result)
}

fn run() -> i32 {
    // v0.27.0：更新助手模式必须在 DPI / 单实例 / 日志初始化之前处理（它只做文件替换并拉起新进程）。
    if let Some(code) = updater::try_apply_update_mode() {
        return code;
    }
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("mland.exe"));
    let exe_dir = exe.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| PathBuf::from("."));
    let cli = Cli::parse();
    // v0.13.0：`--notify` 是纯 CLI 发送模式——不写日志、不建窗、不参与单实例（可发给运行中的实例）。
    if cli.notify {
        let args = push::CliNotify {
            title: cli.notify_title.clone(),
            body: cli.notify_body.clone(),
            app: cli.notify_app.clone(),
            url: cli.notify_url.clone(),
            silent: cli.notify_silent,
            json: cli.notify_json.clone(),
        };
        return push::run_cli_notify(&args);
    }
    // v0.17.0：安装器「开机自启」复选框 / 卸载器清理：同步 settings.autostart 与 HKCU Run（与设置窗同一写入函数）。
    if cli.enable_autostart || cli.disable_autostart {
        let enabled = cli.enable_autostart;
        let mut s = match settings::load() {
            settings::LoadOutcome::Loaded(s, _) => s,
            _ => settings::Settings::default(),
        };
        s.autostart = enabled;
        let reg = settings::set_autostart_registered(enabled);
        let saved = settings::save(&s);
        return if reg.is_ok() && saved.is_ok() { 0 } else { 1 };
    }
    util::init_log(&exe_dir);
    // v0.27.0：清理上次更新遗留 `.old`/helper；CLI 更新模式不创建窗口/不参与单实例。
    updater::cleanup_stale_files();
    if let Some(code) = updater::cli_update_mode() {
        return code;
    }
    // task-50：关闭 Windows 能效节流（EcoQoS / power throttling）。
    // 岛窗口是 WS_EX_NOACTIVATE 的后台窗口，系统可能把它当成「用户没在看」的进程降频；
    // 被降频时 waitable timer 唤醒会延后数 ms，动画帧间隔出现 20~29ms 尖峰。
    // 只关「执行速度节流」，不动其它策略；失败不影响功能（只是尖峰概率高一点）。
    unsafe {
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0, // 0 = 关闭该节流
        };
        let r = SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            &state as *const _ as *const c_void,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
        logline!("power throttling disabled ok={}", r.is_ok());
    }
    // 版本号单一来源（Cargo.toml package.version）：供日志验收，界面显示见 text::APP_VERSION_TAG。
    logline!(
        "app version={} source=CARGO_PKG_VERSION",
        text::APP_VERSION
    );
    // v0.27.0：后台静默检查一次更新（只更新设置窗状态，不自动下载/安装）。
    updater::start_background_auto_check();

    // v0.8.2 验收钩子：--test-export-logs <dir>（**debug only**）——跳过文件夹选择框直接导出并退出。
    // 放在单实例检测/建窗之前：不弹设置窗、不创建 mutex、不干扰用户实例；只写日志文件。
    if let Some(dir) = cli.test_export_logs.as_deref() {
        if !cfg!(debug_assertions) {
            logline!(
                "test hook: --test-export-logs ignored dir={} (release build; debug only)",
                dir.display()
            );
        } else {
            return match log_export::export_to(dir) {
                Ok(path) => {
                    let files = log_export::count_files(&path).unwrap_or(0);
                    logline!("test hook: export logs -> {} files={}", path.display(), files);
                    0
                }
                Err(e) => {
                    logline!("test hook: export logs failed dir={}: {e}", dir.display());
                    1
                }
            };
        }
    }
    // v0.9.0 验收钩子（**debug only**）：--test-export-settings <path> / --test-import-settings <path>。
    // 与 --test-export-logs 同位置（单实例检测/建窗之前）：不弹对话框、不碰用户实例；
    // 打完日志**继续正常启动**（导入的结果先落盘，随后启动加载即热生效）。
    if let Some(path) = cli.test_export_settings.as_deref() {
        if !cfg!(debug_assertions) {
            logline!(
                "test hook: --test-export-settings ignored path={} (release build; debug only)",
                path.display()
            );
        } else {
            let s = match settings::load() {
                settings::LoadOutcome::Loaded(s, _) => s,
                _ => Settings::default(),
            };
            match settings_io::export_to(path, &s) {
                Ok(()) => logline!(
                    "test hook: export settings -> {} keys={}",
                    path.display(),
                    settings::KNOWN_KEY_COUNT
                ),
                Err(e) => logline!(
                    "test hook: export settings failed path={}: {e}",
                    path.display()
                ),
            }
        }
    }
    if let Some(path) = cli.test_import_settings.as_deref() {
        if !cfg!(debug_assertions) {
            logline!(
                "test hook: --test-import-settings ignored path={} (release build; debug only)",
                path.display()
            );
        } else {
            match settings_io::import_from(path) {
                Ok(mut outcome) => {
                    // v0.13.0：旧版导出没有 pushEnabled → 保留当前（磁盘）开关，不静默开回环端口。
                    if outcome.missing_push_enabled {
                        let cur = match settings::load() {
                            settings::LoadOutcome::Loaded(s, _) => s.push_enabled,
                            _ => false,
                        };
                        outcome.settings.push_enabled = cur;
                        logline!(
                            "test hook: import settings old export (no pushEnabled) -> keep current={}",
                            cur as i32
                        );
                    }
                    match settings::save(&outcome.settings) {
                    Ok(saved) => logline!(
                        "test hook: import settings ok keys={} appVersion={} fileVersion={} -> saved={} (applied on normal startup)",
                        outcome.keys,
                        outcome.app_version,
                        outcome.file_version,
                        saved.display()
                    ),
                    Err(e) => logline!(
                        "test hook: import settings ok keys={} but save failed: {e}",
                        outcome.keys
                    ),
                    }
                }
                Err(e) => logline!(
                    "test hook: import settings failed path={}: {e}",
                    path.display()
                ),
            }
        }
    }
    // v0.7.0：--test-panic 钩子标注（debug 才真正生效；release 只记一行忽略日志）。
    if let Some(msg) = cli.test_panic.as_deref() {
        if cfg!(debug_assertions) {
            logline!(
                "test hook: --test-panic enabled delay_ms={} msg={:?} (debug build; panic on main thread)",
                cli.test_panic_delay_ms,
                msg
            );
        } else {
            logline!(
                "test hook: --test-panic ignored msg={:?} (release build; debug only)",
                msg
            );
        }
    }
    // 诊断钩子显式标注（仅显式传参时生效；生产实例永远不打这些行）。
    if cli.test_fake_frames {
        logline!("test hook: --test-fake-frames enabled (模拟桌面持续变化，仅测试用)");
    }
    if let Some(ms) = cli.test_capture_ms {
        logline!(
            "test hook: --test-capture-ms={} enabled (固定抓屏节拍/关闭自适应，仅测试用)",
            ms
        );
    }
    if cli.test_drop_cache_on_drag {
        logline!("test hook: --test-drop-cache-on-drag enabled (仅测试用)");
    }
    if cli.perf_log {
        logline!("test hook: --perf-log enabled (拖拽性能埋点，仅诊断用)");
    }
    // v0.12.0 验收钩子：--test-lyrics-fetch（debug only）——在单实例检测/建窗/起 worker 之前
    // 同步跑一次真实多源歌词抓取并退出；不读不写磁盘缓存、不碰用户实例、不留后台进程。
    if let Some(spec) = cli.test_lyrics_fetch.as_deref() {
        if !cfg!(debug_assertions) {
            logline!(
                "test hook: --test-lyrics-fetch ignored spec='{}' (release build; debug only)",
                spec
            );
        } else {
            logline!(
                "test hook: --test-lyrics-fetch enabled spec='{}' provider={} (debug build; 真实网络抓取后退出)",
                spec,
                cli.test_lyrics_provider.as_deref().unwrap_or("all")
            );
            return lyrics::debug_cli_fetch(spec, cli.test_lyrics_provider.as_deref());
        }
    }
    if cli.test_seek_unsupported {
        logline!(
            "test hook: --test-seek-unsupported enabled (seek() forced false -> 回弹 + 2s 提示，仅验收用)"
        );
    }
    if let Some((a, b, hold)) = cli.test_progress_drag {
        logline!(
            "test hook: --test-progress-drag start={:.1}% end={:.1}% hold_ms={} enabled (合成 lParam 走真实鼠标路径，不碰真实鼠标)",
            a,
            b,
            hold
        );
        if cli.dump_progress_drag.is_none() {
            logline!("test hook: --test-progress-drag without --dump-progress-drag (只跑拖动+seek，不 dump)");
        }
    }
    if let Some(mode) = cli.dump_progress_drag {
        logline!(
            "test hook: --dump-progress-drag={} enabled ({})",
            if mode == 1 { "hint" } else { "mid" },
            if mode == 1 { "回弹提示时 dump" } else { "拖动中 dump" }
        );
        if cli.test_progress_drag.is_none() {
            logline!("test hook: --dump-progress-drag 需要同时给 --test-progress-drag，否则不会触发");
        }
    }
    if let Some(demo) = cli.test_volume_demo {
        logline!(
            "test hook: --test-volume-demo pct={} muted={} unavailable={} enabled (强制 UI 显示态，不写系统音量，仅验收用)",
            demo.pct,
            demo.muted as i32,
            demo.unavailable as i32
        );
    }
    if let Some((a, b, hold)) = cli.test_volume_drag {
        logline!(
            "test hook: --test-volume-drag start={:.1}% end={:.1}% hold_ms={} enabled (合成 lParam 走真实鼠标路径，不碰真实鼠标)",
            a,
            b,
            hold
        );
        if !cli.dump_volume_drag {
            logline!("test hook: --test-volume-drag without --dump-volume-drag (只跑拖动，不 dump)");
        }
    }
    if cli.dump_volume_drag {
        logline!("test hook: --dump-volume-drag enabled (拖动中 knob 高亮态 dump 后退出)");
        if cli.test_volume_drag.is_none() {
            logline!("test hook: --dump-volume-drag 需要同时给 --test-volume-drag，否则不会触发");
        }
    }
    if cli.test_volume_toggle_mute {
        logline!("test hook: --test-volume-toggle-mute enabled (合成单击喇叭图标，仅验收用)");
    }
    if cli.test_volume_nofront {
        logline!("test hook: --test-volume-nofront enabled (音量 worker 强制后台，CPU A/B 用)");
    }
    if cli.test_notices_demo {
        logline!("test hook: --test-notices-demo enabled (注入 5 条假通知，仅测试用)");
    }
    if !cli.test_notify_inject.is_empty() {
        logline!(
            "test hook: --test-notify-inject n={} (到点注入假通知 → ingest → 自动弹出路径，仅测试用)",
            cli.test_notify_inject.len()
        );
    }
    if !cli.dump_at.is_empty() {
        logline!(
            "test hook: --dump-at n={} (绝对时间多点 dump，全部拍完退出，仅测试用)",
            cli.dump_at.len()
        );
    }
    if let Some(ms) = cli.test_notify_bg_ms {
        logline!("test hook: --test-notify-bg-ms {ms} (覆盖后台检测轮询间隔，CPU A/B 用)");
    }
    if let Some(tab) = &cli.test_tab {
        logline!(
            "test hook: --test-tab={} enabled (启动即选中该 tab，仅测试用)",
            tab
        );
    }

    // ---- v0.7.0：显示器列表（真实枚举 / --test-monitors 注入）+ 稳定性钩子日志 ----
    let monitors_override = match cli.test_monitors.as_deref() {
        None => None,
        Some(json) => match monitors::parse_test_monitors(json) {
            Ok(v) => {
                logline!(
                    "test hook: --test-monitors injected n={} list=[{}] (逻辑验收用；抓屏仍用真实 output)",
                    v.len(),
                    monitors::format_monitors(&v)
                );
                Some(v)
            }
            Err(e) => {
                logline!("test hook: --test-monitors invalid json: {e} (ignored -> 用真实枚举)");
                None
            }
        },
    };
    let test_monitors_switch: Vec<(u64, Vec<monitors::MonitorInfo>)> = {
        let base = tick64();
        let mut v: Vec<(u64, Vec<monitors::MonitorInfo>)> = Vec::new();
        for (delay, json) in &cli.test_monitors_switch {
            match monitors::parse_test_monitors(json) {
                Ok(list) => {
                    logline!(
                        "test hook: --test-monitors-switch delay_ms={} n={} list=[{}]",
                        delay,
                        list.len(),
                        monitors::format_monitors(&list)
                    );
                    v.push((base.saturating_add(*delay), list));
                }
                Err(e) => logline!("test hook: --test-monitors-switch invalid json: {e} (ignored)"),
            }
        }
        v.sort_by_key(|e| e.0);
        v
    };
    if let Some(ms) = cli.test_capture_drop {
        logline!(
            "test hook: --test-capture-drop delay_ms={} (丢抓屏源 → 走真实恢复状态机，仅测试用)",
            ms
        );
    }
    for (delay, hr) in &cli.test_capture_fail_hr {
        logline!(
            "test hook: --test-capture-fail-hr delay_ms={} hr=0x{:08X} (注入一次抓屏失败，仅测试用)",
            delay,
            hr
        );
    }
    if let Some(ms) = cli.test_wgc_freeze {
        logline!(
            "test hook: --test-wgc-freeze delay_ms={} (暂停 WGC 供帧 → 验证 stall 恢复，仅测试用)",
            ms
        );
    }
    if let Some(ms) = cli.test_gfx_lost {
        if cfg!(debug_assertions) {
            logline!(
                "test hook: --test-gfx-lost delay_ms={} (注入设备丢失 → 受控自我重启，debug only)",
                ms
            );
        } else {
            logline!("test hook: --test-gfx-lost ignored (release build; debug only)");
        }
    }
    if cli.recovered {
        logline!("recovered=1 (受控自我重启子进程：设备丢失恢复，位置/设置已持久化)");
    }
    let monitors_init = monitors_override
        .clone()
        .unwrap_or_else(monitors::enumerate);
    logline!(
        "monitors init n={} source={} list=[{}]",
        monitors_init.len(),
        if monitors_override.is_some() { "test" } else { "real" },
        monitors::format_monitors(&monitors_init)
    );

    // ---- 单实例：三层检测（互斥体 → 进程枚举 → 窗口类名），任一判定已存在就退出 ----
    // 用户反馈"改任务时出现两个岛"：根因是 Low 完整性下 CreateMutexW 返回 err=5 时旧逻辑
    // 记日志后继续运行。现在互斥体不可用时改走进程/窗口兜底，仍然只允许一个岛。
    //
    // 验收钩子 --test-instance-isolated <tag>：**仅测试用**（勿在分发版引导用户使用）。
    // 带参时用独立 mutex 名（.test.<tag> 后缀）并跳过窗口/进程层，便于用户实例运行中起
    // 隔离测试实例；不带参时下面的生产路径完全不变。
    let isolated_tag = cli.test_instance_isolated.clone();
    let mutex_name_str = match &isolated_tag {
        Some(tag) => format!("{K_MUTEX_NAME}.test.{tag}"),
        None => K_MUTEX_NAME.to_string(),
    };
    let mutex_name = wide(&mutex_name_str);
    let mutex = unsafe { CreateMutexW(None, true, PCWSTR::from_raw(mutex_name.as_ptr())) };
    // CreateMutexW 后必须立刻取 LastError（后续 API 会覆盖它）。
    let last_err = unsafe { windows::Win32::Foundation::GetLastError() };
    let mutex_handle = mutex.as_ref().copied().unwrap_or_default();
    let mutex_state = classify_single_instance_mutex(mutex_handle, last_err.0);
    if let Some(tag) = isolated_tag.as_deref() {
        // 大声标注这是测试钩子：生产实例永远不会打这一行，也不会走这个分支。
        logline!(
            "single instance skipped (test-isolated) tag={} mutex={} (dev hook; 勿在分发版引导用户使用)",
            tag,
            mutex_name_str
        );
    } else if cli.recovered {
        // v0.7.0 R1-b：受控自我重启的子进程。父进程 spawn 前已 Release+Close mutex；
        // 此时父窗口可能还没销毁，窗口/进程层会误判双开 → 只认 mutex，跳过兜底层。
        match mutex_state {
            MutexState::Ok => logline!(
                "single instance recovered=1 layer=mutex handle=0x{:X} (controlled self-restart)",
                mutex_handle.0 as usize
            ),
            MutexState::Failed(e) => logline!(
                "single instance recovered=1 mutex failed err={} -> continue (受控重启，父进程已退出中)",
                e
            ),
            MutexState::AlreadyRunning => {
                logline!("single instance recovered=1 rejected (mutex still held -> exit)");
                return 0;
            }
        }
    } else {
        if let MutexState::Failed(e) = mutex_state {
            // 受限启动（Low 完整性）/ 权限不足：互斥体不可靠，改用进程 + 窗口兜底，绝不放行双开。
            logline!("single instance mutex failed err={} fallback=process+window", e);
        }
        // 窗口层常做（~µs）：既能兜底互斥体不可用的场景，也能堵住
        // "Low/建不成互斥体的实例先跑起来 → 正常实例后启动时互斥体反而成功"的双开顺序；
        // 进程枚举只在互斥体不可靠时才做（省开销）。
        let other_window = find_other_island_window();
        let other_process = if mutex_state == MutexState::Ok {
            None
        } else {
            find_other_mland_process()
        };
        match decide_single_instance(mutex_state, other_window, other_process) {
            SingleInstanceVerdict::MutexExclusive => {
                logline!(
                    "single instance ok layer=mutex handle=0x{:X}",
                    mutex_handle.0 as usize
                );
            }
            SingleInstanceVerdict::LayeredExclusive => {
                logline!("single instance ok layer=mutex+window+process (mutex unavailable, no other instance)");
            }
            SingleInstanceVerdict::Reject(InstanceEvidence::Mutex) => {
                logline!("single instance rejected layer=mutex (second instance, exit)");
                return 0;
            }
            SingleInstanceVerdict::Reject(InstanceEvidence::Window(hwnd)) => {
                if mutex_state == MutexState::Ok {
                    // 互斥体成功却仍有岛窗口：说明先跑的实例没建成互斥体（Low/受限启动），必须退出。
                    logline!(
                        "single instance rejected layer=window (mutex ok but window exists) hwnd=0x{:X} (second instance, exit)",
                        hwnd as usize
                    );
                } else {
                    logline!(
                        "single instance rejected layer=window hwnd=0x{:X} (second instance, exit)",
                        hwnd as usize
                    );
                }
                return 0;
            }
            SingleInstanceVerdict::Reject(InstanceEvidence::Process { pid, exe }) => {
                logline!(
                    "single instance rejected layer=process pid={} exe={} (second instance, exit)",
                    pid,
                    exe
                );
                return 0;
            }
        }
    }
    // v0.7.0：记住互斥体句柄——设备丢失受控重启前必须先释放它（子进程才能拿到单实例锁）。
    if !mutex_handle.0.is_null() {
        store_single_instance_mutex(mutex_handle);
    }

    // ---- task-18：Fly Dark → MLand 旧数据迁移（只做一次；单实例锁内执行，避免并发）----
    config::migrate_legacy();
    settings::migrate_autostart();

    // ---- task-11：加载 settings.json（缺失/损坏都回退默认并记日志，不崩）----
    let mut settings = match settings::load() {
        settings::LoadOutcome::Loaded(s, path) => {
            logline!(
                "settings loaded path={} collapsed={}x{} expanded={}x{} radius={:.2} band={:.2} ca={:.2} tone={} fontPercent={} autostart={} lyricsOffsetSecs={:+.1} language={}",
                path.display(),
                s.collapsed_w,
                s.collapsed_h,
                s.expanded_w,
                s.expanded_h,
                s.radius,
                s.band,
                s.ca,
                s.tone_mode.as_str(),
                (s.font_scale * 100.0).round() as i32,
                if s.autostart { 1 } else { 0 },
                s.lyrics_offset_secs,
                s.language.as_str()
            );
            s
        }
        settings::LoadOutcome::Missing => {
            let s = Settings::default();
            logline!("settings missing -> defaults");
            s
        }
        settings::LoadOutcome::Corrupt(path) => {
            let s = Settings::default();
            logline!(
                "settings invalid path={} -> defaults collapsed={}x{} expanded={}x{}",
                path.display(),
                s.collapsed_w,
                s.collapsed_h,
                s.expanded_w,
                s.expanded_h
            );
            s
        }
    };
    // 开机自启：以 settings.json 为准，把注册表校准到期望状态（日志可 grep）。
    // v0.17.0：`--test-instance-isolated` 的隔离测试实例**不碰全局 HKCU Run**——否则它按自己副本的
    // settings.autostart（常见为 false）启动时，会把用户真实安装的 Run\MLand 删掉/改成测试 exe。
    let registered = settings::autostart_registered();
    if isolated_tag.is_some() {
        logline!("autostart sync skipped (isolated test instance)");
    } else if registered != settings.autostart {
        match settings::set_autostart_registered(settings.autostart) {
            Ok(()) => logline!(
                "autostart synced requested={} registry={}",
                if settings.autostart { 1 } else { 0 },
                if settings.autostart { "written" } else { "deleted" }
            ),
            Err(e) => logline!("autostart sync failed: {e}"),
        }
    }
    settings.clamp();
    // v0.9.2 界面语言：`--test-language <zh-CN|en-US>`（debug only）只覆盖**内存**（不落盘，
    // 避免误改用户 settings.json；持久化验收用隔离 settings.json/设置窗切换）。
    // 全局语言必须在任何 UI（托盘/设置窗/岛文字层）创建之前写入。
    if let Some(lang) = cli.test_language {
        if !cfg!(debug_assertions) {
            logline!("test hook: --test-language ignored (release build; debug only)");
        } else {
            settings.language = lang;
            logline!(
                "test hook: --test-language {} (debug only, in-memory, not persisted)",
                lang.as_str()
            );
        }
    }
    if cli.test_language_change.is_some() && !cfg!(debug_assertions) {
        logline!("test hook: --test-language-change ignored (release build; debug only)");
    }
    crate::i18n::set_lang(settings.language);
    logline!("language={} (startup)", settings.language.as_str());
    // 贴边等待设置：启动时打印一次（设置热变更时 apply_settings_impl 也会打印）。
    if settings.tuck_never {
        logline!("tuck disabled (never)");
    } else {
        logline!("tuck delay={}ms", settings.tuck_delay_ms());
    }
    // v0.5.3 展开方式：启动时打印一次（验收日志 grep；热变更时 apply_settings_impl 再打）。
    logline!(
        "expand settings loaded mode={} hoverExpandSecs={} autoCollapseSecs={} (mode click/hover; autoCollapse 0=never)",
        settings.expand_mode.as_str(),
        settings.hover_expand_secs,
        settings.auto_collapse_secs
    );
    // v0.9.0 字体族：启动时打印「存储档位 → 实际生效族」与可用性（验收 grep：
    // 默认档 system 必须解析成 Segoe UI，与 v0.8.2 的岛文字外观逐像素一致）。
    {
        let requested = settings.font_family;
        let resolved = fonts::resolved(requested);
        logline!(
            "font family={} requested={} label={} id={} fallback={} available=\"{}\" (startup)",
            fonts::resolved_name(requested),
            requested.as_str(),
            requested.label(),
            resolved.as_str(),
            if fonts::availability().fallback(requested) { 1 } else { 0 },
            fonts::availability_summary()
        );
    }
    // v0.9.1 色调跟随系统：启动时检测 Windows 应用模式（仅在「跟随系统」模式下影响实际 tone；
    // 其它模式也检测并打印，便于验收对比）。读取失败 → 保守回落浅色（→ 通透）。
    let system_theme_override = if cfg!(debug_assertions) {
        cli.test_system_theme
    } else {
        None
    };
    if cli.test_system_theme.is_some() && !cfg!(debug_assertions) {
        logline!("test hook: --test-system-theme ignored (release build; debug only)");
    }
    if cli.test_system_theme_change.is_some() && !cfg!(debug_assertions) {
        logline!("test hook: --test-system-theme-change ignored (release build; debug only)");
    }
    let system_light = detect_system_light(system_theme_override, "startup");
    logline!(
        "tone mode={} system_light={} effective={} (startup)",
        settings.tone_mode.as_str(),
        if system_light { 1 } else { 0 },
        if settings::resolve_dark_tone(settings.tone_mode, system_light) {
            "dark"
        } else {
            "clear"
        }
    );
    // v0.11.0 设置窗界面主题：启动解析一次并记日志；开窗前写入设置窗 PENDING（窗口创建时消费，
    // `--open-settings` / 托盘打开的第一帧就是正确明暗）。系统当前深色 + uiTheme=system → 深色。
    let ui_theme_dark = settings::resolve_ui_theme(settings.ui_theme, system_light);
    logline!(
        "ui theme={} requested={} system_light={} (startup)",
        if ui_theme_dark { "dark" } else { "light" },
        settings.ui_theme.as_str(),
        if system_light { 1 } else { 0 }
    );
    settings_ui::set_ui_theme(ui_theme_dark);

    // ---- v0.7.0：启动几何（多显示器 / 混合 DPI）：选屏 + 每屏位置恢复 + 初始 scale ----
    //
    // 旧版启动只看主屏工作区 + GetDpiForWindow（窗口在 0,0）；多屏下会选错屏/选错 scale。
    // 新流程：显示器列表（真实/注入）→ 目标屏（主屏或 --test-start-monitor）
    //   → 目标屏 DPI 得初始 scale → 从 position.json 找该屏条目（无则 legacy 主屏回退）
    //   → 按保存时 DPI 换算 device 坐标 → 夹到目标屏工作区 → **用最终位置/尺寸创建窗口**。
    let saved_positions = config::load_positions();
    let start_monitor: monitors::MonitorInfo = {
        let by_hook = cli
            .test_start_monitor
            .as_deref()
            .and_then(|k| monitors::find_by_key(&monitors_init, k))
            .cloned();
        if let (Some(key), None) = (cli.test_start_monitor.as_deref(), by_hook.as_ref()) {
            logline!(
                "test hook: --test-start-monitor key={:?} not found (fallback primary)",
                key
            );
        }
        by_hook
            .or_else(|| monitors_init.iter().find(|m| m.primary).cloned())
            .unwrap_or_else(|| monitors_init[0].clone())
    };
    let scale0 = cli
        .scale
        .unwrap_or_else(|| start_monitor.scale())
        .clamp(0.5, 4.0);
    let (mut collapsed_w, mut collapsed_h) = (
        monitors::px_from_css(settings.collapsed_w as f32, scale0).max(1),
        monitors::px_from_css(settings.collapsed_h as f32, scale0).max(1),
    );
    let restore = choose_restore_plan(
        &saved_positions.entries,
        saved_positions.legacy.as_ref(),
        &monitors_init,
        &start_monitor,
    );
    let mut anchor = monitors::default_anchor(&start_monitor, collapsed_w);
    let monitor_name = start_monitor.key();
    if let Some(y) = cli.y {
        // --y 验收钩子：相对目标屏工作区顶部的 device px 偏移，忽略保存位置（语义与原版一致）。
        anchor.1 = start_monitor.work.y.saturating_add(y);
        logline!(
            "position override by --y: center={} y={} monitor={}",
            anchor.0,
            anchor.1,
            monitor_name
        );
    } else if restore.pos.is_some() {
        let restored =
            restore_anchor(&restore, &start_monitor, collapsed_w, scale0);
        match restored {
            Some((cx, y, rescaled)) => {
                // restore_anchor 返回的已经是 anchor 中心 x（左边缘 + collapsed_w/2）。
                anchor = (cx, y);
                let p = restore.pos.unwrap_or((0, 0));
                logline!(
                    "position restore source={} monitor={} x={} y={} dpi={:.2} rescaled={} -> center={} y={}",
                    restore.source.label(),
                    monitor_name,
                    p.0,
                    p.1,
                    restore.entry_scale,
                    rescaled as i32,
                    anchor.0,
                    anchor.1
                );
            }
            None => {
                let p = restore.pos.unwrap_or((0, 0));
                logline!(
                    "position invalid source={} x={} y={} -> default center={} y={}",
                    restore.source.label(),
                    p.0,
                    p.1,
                    anchor.0,
                    anchor.1
                );
            }
        }
    } else {
        logline!(
            "position default source={} center={} y={}",
            restore.source.label(),
            anchor.0,
            anchor.1
        );
    }
    // 夹到目标屏工作区（中心允许偏移：岛比工作区还宽时至少贴左）。
    {
        let wa = start_monitor.work;
        let left = anchor.0 - collapsed_w / 2;
        let clamped = left.clamp(wa.x, (wa.right() - collapsed_w).max(wa.x));
        let top = anchor
            .1
            .clamp(wa.y, (wa.bottom() - collapsed_h).max(wa.y));
        if clamped != left || top != anchor.1 {
            logline!(
                "anchor clamped center={}->{} y={}->{} left={}->{} work=({},{},{}x{})",
                anchor.0,
                clamped + collapsed_w / 2,
                anchor.1,
                top,
                left,
                clamped,
                wa.x,
                wa.y,
                wa.w,
                wa.h
            );
            anchor = (clamped + collapsed_w / 2, top);
        }
    }
    logline!(
        "start geometry monitor={} primary={} scale={:.2} collapsed={}x{} anchor=({},{}) source={} entries={}",
        monitor_name,
        start_monitor.primary as i32,
        scale0,
        collapsed_w,
        collapsed_h,
        anchor.0,
        anchor.1,
        restore.source.label(),
        saved_positions.entries.len()
    );

    // 窗口类 + 窗口（WS_POPUP + 无重定向位图 / 置顶 / 工具窗 / 不激活）
    let class_name = wide(K_WINDOW_CLASS);
    let window_title = wide("MLand");
    let hmodule: windows::Win32::Foundation::HMODULE =
        unsafe { GetModuleHandleW(PCWSTR::null()) }
            .unwrap_or(windows::Win32::Foundation::HMODULE(std::ptr::null_mut()));
    let hinstance: HINSTANCE = hmodule.into();
    let mut wc = unsafe { std::mem::zeroed::<WNDCLASSEXW>() };
    wc.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
    wc.lpfnWndProc = Some(wndproc);
    wc.hInstance = hinstance;
    wc.hCursor = unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default();
    wc.lpszClassName = PCWSTR::from_raw(class_name.as_ptr());
    if unsafe { RegisterClassExW(&wc) } == 0 {
        logline!("RegisterClassExW failed");
        return 0;
    }

    let ex_style = WINDOW_EX_STYLE(
        WS_EX_NOREDIRECTIONBITMAP.0
            | WS_EX_TOPMOST.0
            | WS_EX_TOOLWINDOW.0
            | WS_EX_NOACTIVATE.0,
    );
    let hwnd = match unsafe {
        CreateWindowExW(
            ex_style,
            PCWSTR::from_raw(class_name.as_ptr()),
            PCWSTR::from_raw(window_title.as_ptr()),
            WS_POPUP,
            anchor.0 - collapsed_w / 2,
            anchor.1,
            collapsed_w,
            collapsed_h,
            None,
            None,
            Some(hinstance),
            None,
        )
    } {
        Ok(h) => h,
        Err(e) => {
            logline!("CreateWindowEx failed: {e}");
            return 0;
        }
    };
    MAIN_HWND.store(hwnd.0 as isize, Ordering::Relaxed);

    // v0.16.0：接受拖入文件（WM_DROPFILES → 剪贴板页的「拖入」暂存）。
    unsafe { DragAcceptFiles(hwnd, true) };

    // v0.16.1：OLE 初始化——从剪贴板页把文件/文本**拖出去**（DoDragDrop）；失败只影响拖出。
    let ole_ok = unsafe { OleInitialize(None) }.is_ok();
    logline!("ole init ok={} (drag-out enabled)", ole_ok as i32);

    // task-60：探测显示器刷新率，并算动画帧目标周期（量化到刷新周期整数倍）。
    // v0.8：必须用**岛所在显示器**的刷新率（本机存在 120/144/165Hz 多屏，不能取主屏）。
    let display_refresh_hz = detect_refresh_hz_for_island(hwnd);
    let anim_frame_period_us = anim_frame_period_us(cli.anim_fps, display_refresh_hz);
    // v0.8：用户设置「帧率上限」（30/60/120/0=无上限）→ 实际档位 / present 周期 / 内容重绘间隔。
    let frame_cap = effective_frame_cap(settings.frame_rate_cap, display_refresh_hz);
    let frame_period_us = frame_cap_period_us(frame_cap, display_refresh_hz);
    let content_redraw_gap_us = content_redraw_gap_us(frame_cap, display_refresh_hz);
    // 设置窗「显示器刷新率」只读行 / 120 档置灰逻辑的数据源。
    settings_content::set_display_refresh_hz(display_refresh_hz);
    logline!(
        "v0.8 frame rate cap={} (settings={}) displayRefresh={:.0}Hz presentPeriod={:.3}ms contentRedrawCap={:.0}fps contentGap={:.3}ms",
        frame_cap,
        settings.frame_rate_cap,
        display_refresh_hz,
        frame_period_us / 1000.0,
        1_000_000.0 / content_redraw_gap_us.max(1.0),
        content_redraw_gap_us / 1000.0
    );
    // v0.8 `--test-fps`（debug only）：把目标帧周期固定为 1/F（0 = 跟随岛所在显示器刷新率），
    // 统一作用于动画帧 / 脏帧 / 展开态抓屏采样，用于测量各档 CPU/内存/实际帧率。
    // 产品行为由上面的 settings.frame_rate_cap 决定；本钩子只覆盖周期（release 构建忽略）。
    let fps_cap_period_us = match cli.test_fps {
        Some(fps) if cfg!(debug_assertions) => {
            let hz = if fps == 0 { display_refresh_hz } else { fps as f64 };
            let period = 1_000_000.0 / hz.max(1.0);
            logline!(
                "test hook: --test-fps fps={} -> period={:.3}ms refresh={:.0}Hz (debug only)",
                fps,
                period / 1000.0,
                display_refresh_hz
            );
            Some(period)
        }
        Some(fps) => {
            // release 构建不进入产品行为（避免"隐藏开关"影响发布版）。
            logline!("test hook: --test-fps ignored (release build) fps={}", fps);
            None
        }
        None => None,
    };
    logline!(
        "task-60 display refresh={:.0}Hz period={:.3}ms anim_fps={} anim_period={:.3}ms present_mode={}",
        display_refresh_hz,
        1000.0 / display_refresh_hz,
        cli.anim_fps,
        anim_frame_period_us / 1000.0,
        cli.present_mode
    );
    let gfx = match Gfx::new(hwnd, cli.debug, cli.present_mode) {
        Ok(g) => g,
        Err(e) => {
            logline!("InitDevice failed: {e}");
            return 0;
        }
    };

    // v0.7.0：窗口已按目标屏位置创建；用 GetDpiForWindow 复核（Per-Monitor-V2 下应 = 目标屏 DPI）。
    let mut scale = unsafe { GetDpiForWindow(hwnd) } as f32 / 96.0;
    if let Some(s) = cli.scale {
        scale = s;
    }
    if (scale - scale0).abs() > 0.001 {
        // 目标屏 DPI 与创建位置推算不一致（--scale / 显示器拓扑在启动瞬间变化）→ 以窗口实际 DPI
        // 为准：按新 scale 重算收起尺寸，anchor 中心不变（apply_layout 稍后统一重排）。
        let new_w = monitors::px_from_css(settings.collapsed_w as f32, scale).max(1);
        let new_h = monitors::px_from_css(settings.collapsed_h as f32, scale).max(1);
        logline!(
            "start dpi reconcile old_scale={:.2} new_scale={:.2} collapsed={}x{}",
            scale0,
            scale,
            new_w,
            new_h
        );
        collapsed_w = new_w;
        collapsed_h = new_h;
        let wa = start_monitor.work;
        let left = anchor.0 - collapsed_w / 2;
        let clamped = left.clamp(wa.x, (wa.right() - collapsed_w).max(wa.x));
        let top = anchor
            .1
            .clamp(wa.y, (wa.bottom() - collapsed_h).max(wa.y));
        if clamped != left || top != anchor.1 {
            logline!(
                "anchor clamped (scale reconcile) center={}->{} y={}->{} work=({},{},{}x{})",
                anchor.0,
                clamped + collapsed_w / 2,
                anchor.1,
                top,
                wa.x,
                wa.y,
                wa.w,
                wa.h
            );
            anchor = (clamped + collapsed_w / 2, top);
        }
    }

    let mut progress = spring::Spring::new(OPEN_TUNING);
    progress.value = 0.0;
    progress.target = 0.0;

    logline!("start");
    logline!("scale={:.2}", scale);

    // DirectWrite + Direct2D 文字层：失败不影响玻璃（记录后继续跑）。
    // v0.9.0：字体族按设置创建（缺字体已回退；默认档 system = Segoe UI = v0.8.2 行为）。
    let text_layer = match TextLayer::new(&gfx.device, fonts::resolved_name(settings.font_family)) {
        Ok(t) => Some(t),
        Err(e) => {
            logline!("text layer init failed: {e}");
            None
        }
    };

    let mon0 = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) }.0 as isize;
    // --test-lyrics-demo：注入假歌词（v0.5.13 默认词级样例；`=line` 走全行级）验证歌词区渲染。
    // --test-lyrics-lrc <path>：读 LRC 文件 → `lyrics::parse_lrc` → 直接作为当前歌词（离线确定性验收）。
    // v0.5.9：--test-lyrics-count N 把假歌词截到 N 行（验证「歌词不足时按实际行数自适应」）。
    let lyrics_demo = if let Some(path) = cli.test_lyrics_lrc.as_ref() {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let lines = lyrics::parse_lrc(&text);
                let words: usize = lines.iter().map(|l| l.words.len()).sum();
                logline!(
                    "test hook: --test-lyrics-lrc {} lines={} words={}",
                    path.display(),
                    lines.len(),
                    words
                );
                if lines.is_empty() {
                    None
                } else {
                    Some(lyrics::Lyrics {
                        lines,
                        synced: true,
                        source: format!("lrc-file:{}", path.display()),
                    })
                }
            }
            Err(e) => {
                logline!("test hook: --test-lyrics-lrc read failed path={} err={e}", path.display());
                None
            }
        }
    } else if cli.test_lyrics_demo {
        let mut demo = demo_lyrics(cli.test_lyrics_demo_line);
        if let Some(n) = cli.test_lyrics_count {
            demo.lines.truncate(n);
            logline!("test hook: --test-lyrics-count {n} (demo lyrics lines={})", demo.lines.len());
        }
        logline!(
            "test hook: --test-lyrics-demo line_only={} lines={} words={}",
            cli.test_lyrics_demo_line as i32,
            demo.lines.len(),
            demo.lines.iter().map(|l| l.words.len()).sum::<usize>()
        );
        Some(demo)
    } else {
        None
    };
    // v0.5.9：--test-notices-count N 把假通知截到 N 条（验证「内容不足按实际条数自适应」）。
    let mut demo_notices_vec = demo_notices(cli.test_notices_demo);
    if let Some(n) = cli.test_notices_count {
        demo_notices_vec.truncate(n);
        logline!(
            "test hook: --test-notices-count {n} (demo notices={})",
            demo_notices_vec.len()
        );
    }
    // v0.5 待办数据：启动读 `%APPDATA%\MLand\todo.json`（缺失/损坏 → 空表 + 日志，不崩）。
    let todo = todo::TodoList::load();
    crate::logline!("todo startup n={} caps={}", todo.items().len(), todo::K_MAX_ITEMS);
    // task-50：高精度 waitable timer 作为动画/交互帧时钟。
    // WM_TIMER(16ms) 在系统 15.625ms 粒度下会被量化成 15.625/31.25ms 交替，动画帧率只有 ~40fps。
    // 这个 timer 用 CREATE_WAITABLE_TIMER_HIGH_RESOLUTION（Win10 1803+，实测间隔 16.0~16.6ms）。
    // 创建失败则回退到 WM_TIMER（行为同旧版），不影响功能。
    let (frame_timer, frame_timer_precise) = unsafe {
        match CreateWaitableTimerExW(
            None,
            PCWSTR::null(),
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
            0x1F0003, // TIMER_ALL_ACCESS
        ) {
            Ok(h) => {
                logline!(
                    "frame timer = waitable(high-res) handle=0x{:X} (task-50)",
                    h.0 as usize
                );
                (h, true)
            }
            Err(e) => {
                logline!("waitable timer create failed: {e} -> fallback to WM_TIMER");
                (HANDLE::default(), false)
            }
        }
    };
    // v0.13.0：本地推送服务按设置启动（默认开；绑定 127.0.0.1:47891 回环；后台线程不阻塞启停）。
    let push_enabled0 = settings.push_enabled;
    // v0.14.1 验收钩子：--test-cover 注入封面（离线验证收起胶囊媒体态左封面；真实 SMTC 走 sync_card_cover）。
    let test_cover: Option<Arc<media_card::CoverBitmap>> = cli.test_cover.as_ref().and_then(|p| {
        match std::fs::read(p) {
            Ok(bytes) => match media_card::decode_cover(&bytes) {
                Some(c) => {
                    logline!(
                        "test hook: cover injected path={} px={}x{}",
                        p.display(),
                        c.width,
                        c.height
                    );
                    Some(Arc::new(c))
                }
                None => {
                    logline!("test hook: --test-cover decode failed path={}", p.display());
                    None
                }
            },
            Err(e) => {
                logline!(
                    "test hook: --test-cover read failed path={}: {e}",
                    p.display()
                );
                None
            }
        }
    });
    let test_cover_gen = if test_cover.is_some() { 1u32 } else { 0 };
    let app = Box::new(App {
        hwnd,
        gfx,
        capture: {
            let mut cap = Capture::new(cli.no_exclude, cli.probe_log);
            cap.set_recordable(cli.capture_recordable);
            cap.set_test_hdr_frames(cli.test_hdr_frames);
            cap
        },
        capture_monitor: mon0,
        monitor_changed: false,
        // ---- v0.7.0：多显示器 / 拓扑 / 抓屏恢复 ----
        monitors: monitors_init.clone(),
        monitors_override: monitors_override.clone(),
        test_monitors_switch: test_monitors_switch.clone(),
        topology_check_tick: tick64(),
        topology_dirty: false,
        recovery: CaptureRecovery::default(),
        device_lost_handled: false,
        hook_capture_drop: cli
            .test_capture_drop
            .map(|ms| tick64().saturating_add(ms)),
        hook_wgc_freeze: cli
            .test_wgc_freeze
            .map(|ms| tick64().saturating_add(ms)),
        hook_gfx_lost: if cfg!(debug_assertions) {
            cli.test_gfx_lost.map(|ms| tick64().saturating_add(ms))
        } else {
            None
        },
        hook_capture_fail: {
            let base = tick64();
            let mut v: Vec<(u64, u32)> = cli
                .test_capture_fail_hr
                .iter()
                .map(|(d, hr)| (base.saturating_add(*d), *hr))
                .collect();
            v.sort_by_key(|e| e.0);
            v
        },
        positions: saved_positions.entries.clone(),
        hook_set_position: cli
            .test_set_position
            .map(|(d, x, y)| (tick64().saturating_add(d), x, y)),
        hook_dpi_change: {
            let base = tick64();
            let mut v: Vec<(u64, f32)> = cli
                .test_dpi_change
                .iter()
                .map(|(d, s)| (base.saturating_add(*d), *s))
                .collect();
            v.sort_by_key(|e| e.0);
            v
        },
        wgc: None,
        wgc_active: false,
        wgc_requested: cli.capture_wgc,
        probe_log_enabled: cli.probe_log,
        capture_no_exclude: cli.no_exclude,
        progress,
        expanded: false,
        animating: false,
        resize_anim: None,
        width: 0,
        height: 0,
        scale,
        size_override: cli.size,
        // v0.5.9：先按设置给初值；test_tab / 通知回填之后会再重算一次（见 run() 里 apply_layout 前）。
        adaptive_h: cli.size.map(|(_, h)| h).unwrap_or(settings.expanded_h),
        dump_path: cli.dump.clone(),
        solid: cli.solid,
        cursor_inside: false,
        outside_ms: 0,
        tray: tray::Tray::new(hwnd, WM_TRAYICON),
        tray_retry_attempts: 0,
        last_present_qpc: 0,
        logged_param_state: -1,
        logged_draw: false,
        logged_layout: (0, 0),
        logged_present: false,
        last_topmost_tick: 0,
        logged_text_error: false,
        text: text_layer,
        // v0.9.1：显式 --tone 覆盖；否则按「色调模式 + 系统深浅」解析（system 模式跟随系统）。
        dark_tone: if cli.tone_explicit {
            cli.tone_dark
        } else {
            settings::resolve_dark_tone(settings.tone_mode, system_light)
        },
        system_light,
        ui_theme_dark,
        system_theme_override,
        settings,
        no_text: cli.no_text,
        spectrum: spectrum::SpectrumController::new(),
        no_spectrum: cli.no_spectrum,
        spectrum_log: cli.spectrum_log,
        spectrum_was_visible: false,
        capsule_media_was_active: false,
        spectrum_log_tick: 0,
        freeze_backdrop: cli.freeze_backdrop,
        text_shadow: !cli.no_text_shadow,
        theme: content_theme::ThemeState::new(),
        theme_decision: content_theme::ThemeDecision::WHITE,
        theme_last_sample_tick: 0,
        theme_last_log_tick: 0,
        theme_sample_n: 0,
        theme_sample_sum_us: 0.0,
        theme_sample_max_us: 0.0,
        theme_changes: 0,
        theme_sampler: capture::LumaSampler::new(),
        theme_last_luma_us: 0.0,
        theme_force_sample: false,
        theme_prev_animating: false,
        theme_anim_end_tick: 0,
        theme_sample_tick: 0,
        theme_changed_pending: false,
        time_text: util::clock_hhmm(),
        battery_text: util::battery_text(),
        media: MediaController::new(),
        media_state: None,
        media_poll_tick: 0,
        notices: demo_notices_vec,
        notice_ctl: notifications::NotificationController::new(),
        notice_poll_tick: 0,
        // 假数据已填 → 不再用真实 recent() 覆盖（dump 验收可重复）。
        notice_recent_loaded: cli.test_notices_demo,
        notice_poll_interval: None,
        auto_pop: notify_pop::AutoPop::new(),
        auto_pop_open_pending: None,
        auto_pop_last_stay_ms: notify_pop::K_AUTO_POP_STAY_DEFAULT_MS,
        auto_pop_collapse_pending: false,
        auto_pop_disabled_during: false,
        jump_ctl: notify_activate::JumpController::new(),
        channels: channels::Channels::new(Arc::new(AtomicBool::new(true))),
        push_ctl: push::PushServer::start(push_enabled0),
        test_push_no_open: cli.test_push_no_open,
        qq_notify: qq_notify::NotifyChannel::start(),
        test_channel: { let base = tick64(); cli.test_channel.iter().map(|(d, s)| (base.saturating_add(*d), s.clone())).collect() },
          test_plugin: { let base = tick64(); cli.test_plugin.iter().map(|(d, s)| (base.saturating_add(*d), s.clone())).collect() },
          test_plugin_input: { let base = tick64(); cli.test_plugin_input.iter().map(|(d, p, f, t)| (base.saturating_add(*d), p.clone(), f.clone(), t.clone())).collect() },
        tabs: Vec::new(),
          plugin_slots: Vec::new(),
          clipboard_ext: Vec::new(),
          clipboard_ext_open: false,
        active_plugin_id: None,
        slot_icons: std::collections::HashMap::new(),
        slot_icon_gen: 0,
        jump_collapse_pending: false,
        hook_auto_pop_secs: cli
            .apply_auto_pop_secs
            .map(|secs| (tick64() + K_HOOK_WIDTH_DELAY_MS, secs)),
        // v0.7.3 验收钩子：带 launch URL 的 QQ/微信通知。
        test_notify_launch: {
            let base = tick64();
            cli.test_notify_launch
                .iter()
                .map(|(delay_ms, app, title, url)| {
                    let (app_name, aumid) = if app.contains("微信") {
                        ("微信", "WeChat.exe")
                    } else {
                        ("QQ", "QQ")
                    };
                    (
                        base.saturating_add(*delay_ms),
                        notifications::Notice {
                            app: app_name.to_string(),
                            aumid: aumid.to_string(),
                            title: title.clone(),
                            body: "测试通知".to_string(),
                            notify_id: 0,
                            time_ms: unix_now_ms(),
                            channel_row_key: None,
                            launch_url: Some(url.clone()),
                        },
                    )
                })
                .collect()
        },
        // v0.6.8 验收钩子：假通知注入 + 多点 dump（按启动 tick 换算到期时刻）。
        test_notify_inject: {
            let base = tick64();
            cli.test_notify_inject
                .iter()
                .map(|(delay_ms, app, title, body, aumid)| {
                    (
                        base.saturating_add(*delay_ms),
                        notifications::Notice {
                            app: app.clone(),
                            aumid: aumid.clone(),
                            title: title.clone(),
                            body: body.clone(),
                            notify_id: 0,
                            channel_row_key: None,
                            launch_url: None,
                            time_ms: unix_now_ms(),
                        },
                    )
                })
                .collect()
        },
        test_notify_bg_ms: cli.test_notify_bg_ms,
        test_jump_notice: cli
            .test_jump_notice
            .map(|(delay, idx)| (tick64() + delay, idx)),
        test_click_row: cli
            .test_click_row
            .map(|(delay, idx)| (tick64() + delay, idx)),
        test_click_tab: cli
            .test_click_tab
            .map(|(delay, tab)| (tick64() + delay, tab)),
        test_drop_files: cli
            .test_drop_files
            .map(|(delay, paths)| (tick64() + delay, paths)),
        test_drop_hdrop: cli
            .test_drop_hdrop
            .map(|(delay, paths)| (tick64() + delay, paths)),
          test_list_hit: cli
              .test_list_hit
              .map(|(delay, spec)| (tick64() + delay, spec)),
          test_title_action: {
              let base = tick64();
              cli.test_title_action.iter().map(|d| base.saturating_add(*d)).collect()
          },
        test_more_pick: cli
            .test_more_pick
            .map(|(delay, spec)| (tick64() + delay, spec)),
        test_jump_title: cli
            .test_jump_title
            .map(|(delay, title)| (tick64() + delay, title)),
        // v0.7.0：--test-panic 到点（debug only；release 构建永不触发）。
        test_panic_due: if cfg!(debug_assertions) {
            cli.test_panic
                .clone()
                .map(|msg| (tick64().saturating_add(cli.test_panic_delay_ms), msg))
        } else {
            None
        },
        dump_at: {
            let base = tick64();
            let mut v: Vec<(u64, PathBuf)> = cli
                .dump_at
                .iter()
                .map(|(ms, path)| (base.saturating_add(*ms), path.clone()))
                .collect();
            v.sort_by_key(|e| e.0);
            v
        },
        todo,
        clipboard: clipboard::ClipboardStore::load(),
        clip_view: Vec::new(),
        clip_seq: unsafe { GetClipboardSequenceNumber() },
        clip_poll_tick: 0,
        clip_drag_armed: None,
        clip_drag_skip_click: false,
        list_scroll: 0,
        list_hover: media_card::ListHover::None,
        list_pressed: None,
        input_open: false,
        lyrics_ctl: lyrics::LyricsController::new(),
        lyrics_track_key: String::new(),
        lyrics_data: None,
        lyric_clock: LyricClock::default(),
        lyric_center_row: f32::NAN,
        lyric_scroll_anim: None,
        lyric_last_active: None,
        lyric_last_key: None,
        lyric_last_redraw_us: 0.0,
        lyric_pos_override: cli.test_lyric_pos,
        test_lyrics_offset_secs: cli.test_lyrics_offset_secs,
        logged_lyric_offset_ms: i64::MIN,
        test_lyric_nudge: cli.test_lyric_nudge,
        test_lyric_nudged: false,
        lyric_trace: cli.lyric_trace,
        lyric_redraw_gap_ms: if cli.lyric_fps >= 60 { K_LYRIC_SCROLL_GAP_MS } else { K_LYRIC_REDRAW_GAP_MS },
        lyric_stats: LyricStats::default(),
        card_cache: media_card::CoverCache::new(),
        card_cover: test_cover,
        card_cover_is_album: test_cover_gen != 0,
        card_cover_gen: test_cover_gen,
        card_track_key: String::new(),
        card_cover_pending: false,
        card_pressed: None,
        card_bg_pressed: false,
        card_progress_drag: None,
        card_hint_start: None,
        card_hint_last_tick: 0,
        card_seek_check: None,
        test_seek_unsupported: cli.test_seek_unsupported,
        test_progress_drag: cli.test_progress_drag.map(|(a, b, hold)| TestProgressDrag {
            stage: 0,
            next_tick: tick64() + 1_200,
            start_pct: a,
            end_pct: b,
            hold_ms: hold,
            hold_until: 0,
            flip: false,
        }),
        dump_progress_drag: cli.dump_progress_drag,
        test_card_nudge: cli.test_card_nudge,
        test_card_nudged: false,
        test_no_card: cli.test_no_card,
        test_media_fake: cli.test_media_fake,
        test_media_fake_pos: cli.test_media_fake_pos,
        test_media_fake_quant: cli.test_media_fake_quant,
        fake_media_t0: 0,
        lyric_seek_at: cli
            .test_lyric_seek_at
            .iter()
            .map(|(delay_ms, pos)| (qpc_us(qpc()) + *delay_ms as f64 * 1000.0, *pos))
            .collect(),
        lyric_seek_next: 0,
        dump_on_lyric_scroll: cli.dump_on_lyric_scroll,
        dump_lyric_scroll_taken: false,
        volume_ctl: volume::VolumeController::new(),
        volume_front: false,
        card_volume_drag: None,
        volume_last_view: media_card::VolumeView::default(),
        volume_demo: cli.test_volume_demo,
        test_volume_drag: cli.test_volume_drag.map(|(a, b, hold)| TestVolumeDrag {
            stage: 0,
            next_tick: tick64() + 1_200,
            start_pct: a,
            end_pct: b,
            ramp_i: 0,
            hold_ms: hold,
            hold_until: 0,
            flip: false,
        }),
        dump_volume_drag: cli.dump_volume_drag,
        test_volume_toggle_mute: cli.test_volume_toggle_mute,
        test_volume_nofront: cli.test_volume_nofront,
        anchor,
        drag: DragState::default(),
        tucked: false,
        tuck_out: true,
        tuck_sticky: false,
        tuck_t: 1.0,
        tuck_anim: None,
        inside_ms: 0,
        hover_armed: true,
        hide_until_stage_ready: false,
        hover_entered: false,
        pressing: false,
        press_screen: None,
        tucked_hover_since: 0,
        prev_lbutton: false,
        prev_escape: false,
        menu_open: false,
        bar_hover: media_card::PanelHover::None,
        bar_hover_logged: false,
        bar_pressed: None,
        active_tab: media_card::PanelTab::Media,
        reset_armed_until: 0,
        toast: None,
        lyrics_demo,
        monitor_name,
        dump_anim_seq: cli.dump_anim_seq,
        no_hover: cli.no_hover,
        dump_anim_seq_taken: false,
        dump_delay_ms: cli.dump_delay_ms,
        dump_after_anims: cli.dump_after_anims,
        dump_anim_frame: cli.dump_anim_frame,
        dump_anim_taken: false,
        anims_done: 0,
        test_input: cli.test_input.clone(),
        test_cursor: None,
        test_escape_flag: false,
        test_click_flag: false,
        test_prev_escape: false,
        test_prev_click: false,
        hook_widths: cli.apply_collapsed_w.clone(),
        hook_next_tick: tick64() + K_HOOK_WIDTH_DELAY_MS,
        hook_tuck_delay: cli
            .apply_tuck_delay
            .map(|secs| (tick64() + K_HOOK_WIDTH_DELAY_MS, secs)),
        // v0.5.11 验收钩子：到点热切换一次 tone。
        hook_tone_switch_tick: cli.test_tone_switch_ms.map(|ms| tick64() + ms),
        // v0.9.1 验收钩子：到点模拟系统主题切换（与 WM_SETTINGCHANGE 同一热应用路径；debug only）。
        hook_system_theme_change: if cfg!(debug_assertions) {
            cli.test_system_theme_change
                .map(|(ms, light)| (tick64() + ms, light))
        } else {
            None
        },
        // v0.8 验收钩子：到点热切换一次帧率上限（走 apply_settings_impl 热生效路径）。
        // 仅 debug 构建生效；release 忽略该参数（与 --test-panic 的 debug 门一致）。
        hook_frame_rate: if cfg!(debug_assertions) {
            cli.test_frame_rate.map(|(ms, cap)| (tick64() + ms, cap))
        } else {
            None
        },
        // v0.9.2 验收钩子：到点热切换一次界面语言（走设置窗语言行同一条 apply_settings_impl 路径）。
        hook_language_change: if cfg!(debug_assertions) {
            cli.test_language_change.map(|(ms, lang)| (tick64() + ms, lang))
        } else {
            None
        },
        // v0.13.0 验收钩子：--test-push-toggle（任何构建都生效；只走设置热应用路径，不改变默认行为）。
          hook_push_toggle: cli
              .test_push_toggle
              .map(|(ms, on)| (tick64() + ms, on)),
          // v0.19.0 验收钩子：--test-icon-theme（任何构建都生效；只走设置热应用路径，不改变默认行为）。
          hook_icon_theme: cli.test_icon_theme.map(|(ms, light)| (tick64() + ms, light)),
        // v0.5.3 验收钩子：任一展开设置给了就启动后热应用一次。
        hook_expand: if cli.apply_expand_mode.is_some()
            || cli.apply_hover_expand_secs.is_some()
            || cli.apply_auto_collapse_secs.is_some()
        {
            Some((
                tick64() + K_HOOK_WIDTH_DELAY_MS,
                cli.apply_expand_mode,
                cli.apply_hover_expand_secs,
                cli.apply_auto_collapse_secs,
            ))
        } else {
            None
        },
        outside_since_tick: 0,
        preview: None,
        perf: Perf::new(cli.perf_log),
        test_drop_cache_on_drag: cli.test_drop_cache_on_drag,
        cap_tier: CapTier::Fast,
        cap_render_pending: false,
        hit_ms_current: K_HIT_MS,
        last_hit_tick: 0,
        capture_ms_override: cli.test_capture_ms,
        fake_frames: cli.test_fake_frames,
        drag_live_capture: !cli.no_drag_live_capture,
        event_capture: cli.event_capture,
        test_input_sig: None,
        render_reason: b'O',
        dirty: false,
        last_fill_qpc: 0,
        win_at_fill: (0, 0),
        frame_timer_on: false,
        frame_timer,
        frame_timer_precise,
        anim_start_qpc: 0,
        anim_time_scale: 1.0,
        last_render_qpc: 0,
        anim_last_tick_qpc: 0,
        anim_dt_us_last: 0.0,
        display_refresh_hz,
        anim_fps: cli.anim_fps,
        frame_cap,
        frame_period_us,
        content_redraw_gap_us,
        fps_cap_period_us,
        win_w: 0,
        win_h: 0,
        panel_x: 0,
        panel_y: 0,
        stage_mode: false,
        applied_win: None,
        boot_done: false,
        last_motion_tick: 0,

    });
    let app: &'static mut App = Box::leak(app);
    unsafe { APP = app as *mut App };
    // v0.6.13：启动时按设置启停独立消息通道（默认全开）。
    {
        let cs = app.channel_settings();
        app.channels.apply(cs);
        logline!(
            "channels init qq={} wechat={} pollFallback={} installed={}",
            cs.qq_enabled as i32,
            cs.wechat_enabled as i32,
            cs.poll_fallback as i32,
            app.channels.installed() as i32
        );
    }

    // v0.16.0：剪贴板历史行展示文本（load 之后、首帧之前建好）。
    app.rebuild_clip_view();

    // v0.18.0：启动外接插件（v0.22.0 提前到 --test-tab 之前，插件顺序/选择器/图标需要它）。
    crate::plugin::init();
    app.sync_plugin_tabs();

    // --test-tab：启动即选中指定 tab（dump 验收用；生产实例永远不会走这里）。
    // v0.22.0：选择器支持内置名 / plugin / plugin:<id> / plugin:<N> / builtin:*。
    if let Some(sel) = cli.test_tab.clone() {
        if let Some(i) = app.resolve_tab_selector(&sel) {
            let entry = app.tabs[i].clone();
            let label = entry.label.clone();
            if let Some(id) = entry.plugin_id.clone() {
                app.active_plugin_id = Some(id);
                app.active_tab = media_card::PanelTab::Plugins;
              } else {
                  app.active_tab =
                      builtin_tab_for_token(&entry.token).unwrap_or(media_card::PanelTab::Media);
              }
              if app.active_tab == media_card::PanelTab::Clipboard {
                  let n = crate::plugin::activate_enhancements("clipboard");
                  crate::logline!("test hook: clipboard enhancements activated n={}", n);
              }
            crate::logline!(
                "test hook: active_tab -> {} (idx={}) applied",
                label,
                i
            );
            if app.active_tab == media_card::PanelTab::Messages {
                app.try_fill_notices_recent();
            }
        } else {
            crate::logline!(
                "test hook: --test-tab selector '{}' not found (tabs={})",
                sel,
                app.tabs.len()
            );
        }
    }

    // 设置里的字号缩放 / 色调在首帧前生效。
    if let Some(text) = &mut app.text {
        if let Err(e) = text.set_font_scale(app.settings.font_scale) {
            logline!("font scale apply failed: {e}");
        }
    }
    app.apply_layout(0.0);
    // v0.5.9：首帧前算一次自适应展开高度（展开态 dump / 后续动画目标用它）。
    if app.size_override.is_none() {
        let before = app.settings.expanded_h;
        app.refresh_adaptive_height();
        logline!(
            "adaptive expandedH init value={} base={} required={:.1} tab={:?} (v0.5.9)",
            app.expanded_h_css(),
            before,
            app.required_expanded_h(),
            app.active_tab
        );
    }
    // 验收钩子：--dump-after-anims 0 = 无动画，启动 delay 后直接 dump（Phase 1 的"空闲帧"参考 dump 用）。
    if app.dump_path.is_some() && app.dump_delay_ms > 0 && app.dump_after_anims == Some(0) {
        unsafe {
            SetTimer(Some(app.hwnd), K_TIMER_DUMP, app.dump_delay_ms, None);
        }
    }
    unsafe {
        let _ = ShowWindow(hwnd, SHOW_WINDOW_CMD(4)); // SW_SHOWNOACTIVATE
    }

    // 初始色调日志（与托盘切换同格式，验收脚本直接 grep）。
    // 显式 --tone 覆盖 settings.json；否则按「色调模式 + 系统深浅」解析（system 模式跟随系统）。
    let initial_dark = if cli.tone_explicit {
        cli.tone_dark
    } else {
        settings::resolve_dark_tone(app.settings.tone_mode, app.system_light)
    };
    app.set_tone(initial_dark, false);

    // 背景演示窗口（开发/验收用）：--show-glass-demo = 彩虹条纹，--show-light-demo = 浅色渐变。
    let demo_mode = if cli.show_glass_demo {
        Some(demo::DemoMode::Rainbow)
    } else if cli.show_light_demo {
        Some(demo::DemoMode::Light)
    } else {
        None
    };
    if let Some(mode) = demo_mode {
        match demo::show(hwnd, mode) {
            Ok(()) => logline!("glass demo enabled"),
            Err(e) => logline!("glass demo failed: {e}"),
        }
    }

    // 顺序有讲究：先把岛排除在抓屏外、等它到达合成器，再开抓屏抓首帧，
    // 否则首帧会把岛自己抓进背景（玻璃叠自己，越叠越糊）。
    // v0.5.8：--capture-wgc 时先试 WGC，失败（低完整性/WDA 失败/首帧失败）自动回退 DDA。
    app.capture.exclude_from_capture(hwnd);
    app.capture.wait_for_compositor();
    app.open_capture_backend();
    let now = tick64();
    app.capture.summary_tick = now;
    app.last_topmost_tick = now;

    unsafe {
        SetTimer(Some(hwnd), K_TIMER_HIT, K_HIT_MS, None);
        // task-54：抓屏轮询改由高精度 waitable timer 的 frame_tick 驱动（不再用 K_TIMER_CAPTURE）。
        // 这里先把 timer 装上，从此常驻；周期按「动画/拖动/抓屏档位」动态变化（见 frame_tick）。
        app.ensure_frame_timer();
        // 时钟/电量：每秒检查一次内容，变了才重绘（避免空转）。
        SetTimer(Some(hwnd), K_TIMER_TEXT, K_TEXT_MS, None);
    }

      // v0.19.0：按「主题图标」设置选托盘底板（默认深色 = Tray::new 已加载；浅色在此替换成 app-light.ico）。
      if app.settings.icon_theme.is_light() {
          app.tray.set_icon_theme(true);
      }
      app.tray.add();
      app.schedule_tray_retry();
      // v0.19.0：桌面 / 开始菜单快捷方式图标也跟随「主题图标」设置（深色 app-dark.ico / 浅色 app-light.ico）。
      crate::shortcuts::sync_for_theme(app.settings.icon_theme.is_light());

    // 验收钩子：启动即打开设置窗（--open-settings）。
    if cli.settings_demo {
        settings_ui::set_demo(true);
    }
    if cli.open_settings {
        settings_ui::open();
        if let Some(id) = cli.test_settings_section.as_deref() {
            settings_ui::select_section_by_id(id);
        }
    }
    // v0.10.0 滚动验收钩子（debug only）：给指定分区追加合成行后重绘（正常分区一屏放下、无滚动条）。
    if cli.test_settings_rows.is_some() && !cfg!(debug_assertions) {
        logline!("test hook: --test-settings-rows ignored (release build; debug only)");
    }
    #[cfg(debug_assertions)]
    if let Some((id, n)) = cli.test_settings_rows.as_ref() {
        if cli.open_settings {
            crate::settings_content::inject_test_rows(id, *n);
        } else {
            logline!("test hook: --test-settings-rows requires --open-settings (ignored)");
        }
    }

    // task-60d：启动预热"动画区域"背景快照（区域 BitBlt，~1.8MB，一次性）。
    // 静态桌面下 DDA 不交帧，等第一次动画才建会把动画帧间隔打到 >33ms（实测 37ms）；
    // 区域快照可常驻（1.8MB），动画/设置热改都复用它；拖动按需升级为整屏快照（3s 空闲后释放）。
    app.render(); // 保证 boot_done
    app.ensure_desktop_snapshot();

    // 启动参数
    if cli.expanded {
        // v0.12.1 验收钩子：启动即展开时先拉一次媒体状态——否则首个动画帧可能早于首次
        // `poll_media`（SMTC / 假媒体），冻结层首帧会按「无媒体」画占位页、下一帧媒体到达再重画
        // 一次（`reason=card`），看起来像「占位→卡片」跳变。真实用户展开前岛已轮询过媒体，
        // 不受影响；这里只让 `--expanded` 确定性验收路径的首帧就拿到真实媒体数据。
        app.poll_media(tick64());
        app.toggle();
    } else {
        app.render();
    }

    // 消息循环
    // task-50：动画/拖动期间帧定时器是高精度 waitable timer —— 用 MsgWaitForMultipleObjectsEx
    // 同时等「消息」和「帧定时器」；空闲（定时器没 arm）时退回 GetMessage 阻塞，CPU 不空转。
    let mut msg = MSG::default();
    let mut quit = false;
    while !quit {
        // v0.7.0 验收钩子：--test-panic 到点后在**消息循环体（非 wndproc 栈）**panic，
        // 保证 panic 在普通 Rust 栈上展开（不会撞 `extern "system"` 边界的 abort），
        // crash hook 先写 crash.log，再按 debug 构建默认行为退出（exit 101）。
        if let Some((due, _)) = app.test_panic_due.as_ref() {
            if tick64() >= *due {
                let msg = app.test_panic_due.take().map(|(_, m)| m).unwrap_or_default();
                crate::logline!("test hook: --test-panic firing msg={:?} (debug build)", msg);
                panic!("test-panic: {msg}");
            }
        }
        if app.perf.enabled {
            app.perf.loop_wakes = app.perf.loop_wakes.wrapping_add(1);
        }
        if app.precise_frame_waiting() {
            let handles = [app.frame_timer];
            let r = unsafe {
                MsgWaitForMultipleObjectsEx(Some(&handles), INFINITE, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
            };
            if r.0 == WAIT_OBJECT_0.0 {
                // 帧定时器到点：推进动画/脏帧重绘，frame_tick 自己会 arm 下一帧
                app.frame_tick();
            } else if r.0 == WAIT_OBJECT_0.0 + 1 {
                // 有消息：全部取出来派发
                loop {
                    let ok = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) };
                    if !ok.as_bool() {
                        break;
                    }
                    if msg.message == WM_QUIT {
                        quit = true;
                        break;
                    }
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }
        } else {
            let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            if ret.0 <= 0 {
                break;
            }
            if msg.message == WM_QUIT {
                break;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    // 退出清理：停掉常驻帧定时器（task-54 起它一直运行，负责抓屏轮询）。
    crate::plugin::shutdown_all();
    app.cancel_frame_timer();
    app.tray.delete();
    // v0.14.0：停掉频谱采集线程（WASAPI 环回释放；幂等；Drop 也会兜底）。
    app.spectrum.stop();
    // v0.7.0：互斥体统一走 release_single_instance_mutex（自我重启路径可能已提前释放，幂等）。
    release_single_instance_mutex();
    0
}

fn main() {
    // v0.7.0：放在最早期——任何 panic 都要先落 crash.log（hook 内部只用裸文件写，不依赖日志初始化）。
    crash::install();
    std::process::exit(run());
}

#[cfg(test)]
mod notify_inject_tests {
    use super::decode_unicode_escapes;

    /// v0.6.8：`--test-notify-inject` 的 `\uXXXX` 转义解码（验收脚本用 ASCII 传中文，避开 cmd 代码页）。
    #[test]
    fn decode_unicode_escapes_works() {
        assert_eq!(decode_unicode_escapes("abc"), "abc");
        assert_eq!(
            decode_unicode_escapes(r"\u5728\u5417\uff1f"),
            "在吗？"
        );
        assert_eq!(
            decode_unicode_escapes(r"WeChat|Zhang San|\u4f60\u597d"),
            "WeChat|Zhang San|你好"
        );
        // 非法转义原样保留（不 panic、不吞字符）。
        assert_eq!(decode_unicode_escapes(r"\uZZZZ"), r"\uZZZZ");
        assert_eq!(decode_unicode_escapes("\\u"), r"\u");
    }
}

#[cfg(test)]
mod tuck_delay_tests {
    use super::{auto_pop_tick_allowed, should_hide_tuck, should_sticky_tuck, tuck_arm_at_top};
    use crate::settings::Settings;

    /// 验收 #1：clamp 边界（1→2、99→10、6→6000ms）。
    #[test]
    fn tuck_delay_clamp_and_ms_boundaries() {
        let mut s = Settings::default();
        assert_eq!(s.tuck_delay_secs, 5, "默认 5 秒");
        assert_eq!(s.tuck_delay_ms(), 5000);

        s.tuck_delay_secs = 1;
        s.clamp();
        assert_eq!(s.tuck_delay_secs, 2, "1 应夹到 2");
        assert_eq!(s.tuck_delay_ms(), 2000);

        s.tuck_delay_secs = 99;
        s.clamp();
        assert_eq!(s.tuck_delay_secs, 10, "99 应夹到 10");
        assert_eq!(s.tuck_delay_ms(), 10000);

        s.tuck_delay_secs = 6;
        s.clamp();
        assert_eq!(s.tuck_delay_secs, 6);
        assert_eq!(s.tuck_delay_ms(), 6000);

        // 0 也夹到 2；tuck_delay_ms 自身再做一次 clamp（防御未 clamp 的调用方）。
        s.tuck_delay_secs = 0;
        assert_eq!(s.tuck_delay_ms(), 2000);
    }

    /// 验收 #3：tuck_never 时无论离开多久都不收回。
    #[test]
    fn tuck_never_never_hides() {
        assert!(!should_hide_tuck(true, 2000, 999_999));
        assert!(!should_hide_tuck(true, 10_000, u64::MAX));
        assert!(should_hide_tuck(false, 2000, 999_999));
    }

    /// 到点判定：刚好达到/超过才收回，差 1ms 不收回。
    #[test]
    fn hide_threshold_is_inclusive() {
        assert!(!should_hide_tuck(false, 2000, 1999));
        assert!(should_hide_tuck(false, 2000, 2000));
        assert!(should_hide_tuck(false, 2000, 2001));
        assert!(!should_hide_tuck(false, 10_000, 9_999));
        assert!(should_hide_tuck(false, 10_000, 10_000));
    }

    /// 自动贴边到点判定：
    /// - 未武装（sticky=false）不触发；v0.26.16 起普通收起胶囊在顶部带内会被武装（见下一条测试）；
    /// - tuck 拉出/展开后，鼠标离开达到「贴边等待」到点、且不在动画/占用时自动贴回；
    /// - 已贴回、动画中、拖动/按压/输入窗/预览/菜单占用、tuck_never 都不得触发。
    #[test]
    fn sticky_tuck_only_for_tuck_origin_and_at_deadline() {
        let base = |sticky, tucked, animating, tuck_anim, blocked, never, delay, outside| {
            should_sticky_tuck(sticky, tucked, animating, tuck_anim, blocked, never, delay, outside)
        };
        // 正常到点：sticky + 未贴回 + 稳定 + 无占用 + 允许贴边 + outside>=2000。
        assert!(!base(true, false, false, false, false, false, 2000, 1999));
        assert!(base(true, false, false, false, false, false, 2000, 2000));
        assert!(base(true, false, false, false, false, false, 2000, 5000));
        // 未武装（sticky=false，例如不在顶部带内收起的普通胶囊，或已拖离顶部）不触发。
        assert!(!base(false, false, false, false, false, false, 2000, 999_999));
        // 已经贴回（tucked=true）不重复触发（交给普通 tuck hide 路径）。
        assert!(!base(true, true, false, false, false, false, 2000, 999_999));
        // 展开/收起/tuck 动画期间推迟，动画结束后的下一 tick 再判。
        assert!(!base(true, false, true, false, false, false, 2000, 999_999));
        assert!(!base(true, false, false, true, false, false, 2000, 999_999));
        // 拖动/按压/输入窗/预览/菜单任一占用 → 推迟。
        for blocked in [true] {
            assert!(!base(true, false, false, false, blocked, false, 2000, 999_999));
        }
        // 永不贴边 → 不触发。
        assert!(!base(true, false, false, false, false, true, 2000, 999_999));
    }

    /// v0.26.16：普通展开→收起到顶部胶囊时也自动武装贴边；不在顶部带内的收起胶囊不武装；
    /// 拖离顶部 leave_tuck 清零后，即使离开再久也不触发。
    #[test]
    fn normal_collapse_at_top_arms_tuck_and_dragged_away_does_not() {
        // 1.5×：6 CSS × 1.5 = 9 px，strictly <；与拖到顶松手的 near_top 同阈值。
        assert!(tuck_arm_at_top(0, 0, 1.5));
        assert!(tuck_arm_at_top(8, 0, 1.5));
        assert!(!tuck_arm_at_top(9, 0, 1.5), "顶部带边界：9px 不武装");
        assert!(!tuck_arm_at_top(300, 0, 1.5), "拖到屏幕中间的胶囊不武装");
        // 1.0× → 6px；2.0× → 12px。
        assert!(tuck_arm_at_top(5, 0, 1.0));
        assert!(!tuck_arm_at_top(6, 0, 1.0));
        assert!(tuck_arm_at_top(11, 0, 2.0));
        assert!(!tuck_arm_at_top(12, 0, 2.0));
        // 多显示器负坐标工作区顶。
        assert!(tuck_arm_at_top(-1080, -1080, 2.0));
        assert!(tuck_arm_at_top(-1069, -1080, 2.0), "距顶 11px < 12px 仍在顶部带内");
        assert!(!tuck_arm_at_top(-1068, -1080, 2.0), "距顶 12px 不武装");
        // 武装后：到点（>=delay）才触发；被拖离顶部 leave_tuck 清零后永不触发。
        let armed = |delay, outside| {
            should_sticky_tuck(true, false, false, false, false, false, delay, outside)
        };
        assert!(!armed(2000, 1999));
        assert!(armed(2000, 2000));
        assert!(!should_sticky_tuck(false, false, false, false, false, false, 2000, 999_999),
            "拖离顶部后 sticky=false 不应再贴回");
        // 永不贴边仍不触发（sticky 已武装也一样）。
        assert!(!should_sticky_tuck(true, false, false, false, false, true, 2000, 999_999));
    }

    /// v0.23.2 自动弹出卡死根因回归：auto_pop_open_pending 尚未在帧首执行时，
    /// 本帧末尾不能推进 auto_pop（否则 !expanded && !animating 被误判成用户收起）。
    #[test]
    fn auto_pop_pending_open_is_not_user_collapsed() {
        assert!(!auto_pop_tick_allowed(true), "本帧有 pending open：跳过状态机推进");
        assert!(auto_pop_tick_allowed(false), "pending 已消费（下一帧已展开）才推进");
    }
}

#[cfg(test)]
mod expand_tests {
    use super::{
        collapse_zone, hover_should_expand, idle_should_collapse, K_HOVER_EXPAND_MS,
        K_LEAVE_COLLAPSE_MS, K_TUCK_HOVER_MIN_OPEN_MS,
    };
    use crate::media_card::{Rect, K_FUNC_BAR_H, K_TAB_SLOTS};
    use crate::settings::{ExpandMode, Settings};

    const EPS: f32 = 0.01;

    fn approx(a: f32, b: f32) -> bool {
        (a - b).abs() < EPS
    }

    fn rect(l: f32, t: f32, r: f32, b: f32) -> Rect {
        Rect::new(l, t, r, b)
    }

    /// 验收 #1：默认值 = fly-island 对齐（Hover / 2s / 3s），且默认常量与设置默认值一致。
    #[test]
    fn expand_defaults_match_constants() {
        let s = Settings::default();
        assert_eq!(s.expand_mode, ExpandMode::Hover);
        assert_eq!(s.hover_expand_ms(), K_HOVER_EXPAND_MS, "默认 2s 与常量一致");
        assert_eq!(s.auto_collapse_ms(), K_LEAVE_COLLAPSE_MS, "默认 3s 与常量一致");
        assert_eq!(K_TUCK_HOVER_MIN_OPEN_MS, 320, "fly-island MIN_OPEN_DELAY_MS");
    }

    /// collapse_zone 几何：无控件 → 整条顶栏；控件在两端 → 中间一块；控件把顶栏切满 → 无区。
    #[test]
    fn collapse_zone_geometry_basic() {
        let bar = rect(0.0, 0.0, 640.0, K_FUNC_BAR_H);
        assert_eq!(K_FUNC_BAR_H, 44.0, "顶栏高 = 44 DIP（fly-island header 同高口径）");

        // 没有控件：整条顶栏都是 collapse 区。
        let z = collapse_zone(bar, &[]);
        assert_eq!(z.len(), 1);
        assert!(approx(z[0].left, 0.0) && approx(z[0].right, 640.0));
        assert!(approx(z[0].top, 0.0) && approx(z[0].bottom, K_FUNC_BAR_H));

        // v0.22.0：无插件时左侧 4 个内置 tab 槽 + 右侧复位/设置：控件把顶栏切成多块
        // （槽间空隙也算 collapse 区；只要不是控件，点哪儿都能收）。
        // 与 fly-island 的「剩余宽度」语义一致：只要不是控件，点哪儿都能收）。
        let mut controls = Vec::new();
        for i in 0..4 {
            let left = 16.0 + i as f32 * 42.0;
            controls.push(rect(left, 6.0, left + 32.0, 38.0));
        }
        controls.push(rect(560.0, 8.0, 588.0, 36.0)); // reset
        controls.push(rect(596.0, 8.0, 624.0, 36.0)); // settings
        let z = collapse_zone(bar, &controls);
        let expected: [(f32, f32); 7] = [
            (0.0, 16.0),
            (48.0, 58.0),
            (90.0, 100.0),
            (132.0, 142.0),
            (174.0, 560.0),
            (588.0, 596.0),
            (624.0, 640.0),
        ];
        assert_eq!(z.len(), expected.len(), "顶栏被控件切成 7 段: {z:?}");
        for (i, (l, r)) in expected.iter().enumerate() {
            assert!(approx(z[i].left, *l), "zone[{i}].left={} 期望 {l}", z[i].left);
            assert!(approx(z[i].right, *r), "zone[{i}].right={} 期望 {r}", z[i].right);
            assert!(
                approx(z[i].top, 0.0) && approx(z[i].bottom, K_FUNC_BAR_H),
                "zone[{i}] 高 = 顶栏高"
            );
        }
        // 中间那块（174..560）是最大的 collapse 区，覆盖面板水平中心。
        let mid = z.iter().find(|r| r.width() > 300.0).expect("应有一块大的中间区");
        assert!(approx(mid.left, 174.0) && approx(mid.right, 560.0));
        assert!(mid.contains(320.0, 22.0), "面板中心点应落在 collapse 区");

        // 控件把顶栏切满（从 0 到 640）：没有 collapse 区。
        assert!(collapse_zone(bar, &[rect(-10.0, 0.0, 650.0, 44.0)]).is_empty());
    }

    /// 命中优先级：控件矩形内的点不属于任何 collapse 区；控件间隙才属于。
    #[test]
    fn collapse_zone_prioritizes_controls() {
        let bar = rect(0.0, 0.0, 640.0, K_FUNC_BAR_H);
        let controls = [
            rect(16.0, 6.0, 48.0, 38.0),
            rect(58.0, 6.0, 90.0, 38.0),
        ];
        let zones = collapse_zone(bar, &controls);
        let in_zone = |x: f32, y: f32| zones.iter().any(|z| z.contains(x, y));
        // 控件矩形内不能算 collapse 区（控件优先；运行时有 panel_hit 兜第一层，这里验几何）。
        assert!(!in_zone(32.0, 22.0), "tab 控件内不能触发收起");
        assert!(!in_zone(16.5, 22.0), "控件左缘内侧不属于 collapse 区");
        assert!(!in_zone(89.5, 22.0), "控件右缘内侧不属于 collapse 区");
        // 控件之间的空隙、右侧空白：属于 collapse 区。
        assert!(in_zone(53.0, 22.0), "两个控件之间的空隙属于 collapse 区");
        assert!(in_zone(300.0, 22.0));
        // 顶栏之外（y > 44）不属于 collapse 区（那是卡片区）。
        assert!(!in_zone(300.0, 60.0));
    }

    /// 控件区间裁剪/合并：越界控件被裁到顶栏内、重叠控件合并成一段。
    #[test]
    fn collapse_zone_clips_and_merges_controls() {
        let bar = bar_rect();
        let zones = collapse_zone(
            bar,
            &[rect(-30.0, 0.0, 50.0, 44.0), rect(40.0, 0.0, 90.0, 44.0)],
        );
        // 左控件裁到 0..50、与 40..90 合并 → 0..90；剩余 90..200 一块。
        assert_eq!(zones.len(), 1);
        assert!(approx(zones[0].left, 90.0));
        assert!(approx(zones[0].right, 200.0));

        // 空/负面积顶栏 → 无 collapse 区（防御）。
        assert!(collapse_zone(rect(10.0, 0.0, 10.0, 44.0), &[]).is_empty());
    }

    fn bar_rect() -> Rect {
        rect(0.0, 0.0, 200.0, 44.0)
    }

    /// 悬停展开纯逻辑：Hover 模式 + 收起 + armed + 停留 ≥ 阈值；Click 模式永不成立。
    #[test]
    fn hover_expand_predicate() {
        assert!(!hover_should_expand(false, false, true, 999_999, 2000), "Click 模式不悬停展开");
        assert!(!hover_should_expand(true, true, true, 999_999, 2000), "已展开不再展开");
        assert!(!hover_should_expand(true, false, false, 999_999, 2000), "未武装（打开后没移出）不展开");
        assert!(!hover_should_expand(true, false, true, 1999, 2000), "差 1ms 不展开");
        assert!(hover_should_expand(true, false, true, 2000, 2000), "到点展开（阈值含等于）");
        assert!(hover_should_expand(true, false, true, 8000, 8000), "8s 档到点展开");
        assert!(!hover_should_expand(true, false, true, 5000, 8000), "8s 档悬停 5s 不展开");
        // v0.5.5：0 秒档 = 碰到立即展开（停留 0ms 就满足）。
        assert!(hover_should_expand(true, false, true, 0, 0), "0s 档：停留 0ms 立即展开");
        assert!(hover_should_expand(true, false, true, 1, 0), "0s 档：停留 1ms 也展开");
    }

    /// 自动收起纯逻辑：0 = 移出立即收起（用户口径），其余按离开时长。
    #[test]
    fn idle_collapse_predicate() {
        assert!(idle_should_collapse(true, 0, 0), "0 = 离开立即收起");
        assert!(idle_should_collapse(true, 0, 50), "0 档：离开第一个 tick 即收");
        assert!(!idle_should_collapse(false, 0, 999_999), "收起态无自动收起");
        assert!(!idle_should_collapse(false, 3000, 999_999), "收起态无自动收起");
        assert!(!idle_should_collapse(true, 3000, 2999), "差 1ms 不收");
        assert!(idle_should_collapse(true, 3000, 3000), "到点收起（含等于）");
        assert!(idle_should_collapse(true, 15_000, 15_000), "0..15 上限档");
    }
}

#[cfg(test)]
mod settings_preview_tests {
    use super::{appearance_preview_reason, Settings};

    fn reason_after(change: impl FnOnce(&mut Settings)) -> Option<&'static str> {
        let old = Settings::default();
        let mut new = old.clone();
        change(&mut new);
        appearance_preview_reason(&old, &new)
    }

    /// 验收：只有「展开外观」参数触发预览（expanded_w/h、radius、band、ca、tone、font_percent、
    /// v0.5.9 的 messages_rows / lyrics_lines）。
    #[test]
    fn expanded_appearance_fields_trigger_preview() {
        assert_eq!(reason_after(|s| s.expanded_w = 900), Some("expanded_w"));
        assert_eq!(reason_after(|s| s.expanded_h = 400), Some("expanded_h"));
        assert_eq!(reason_after(|s| s.radius = 80.0), Some("radius"));
        assert_eq!(reason_after(|s| s.band = 70.0), Some("band"));
        assert_eq!(reason_after(|s| s.ca = 12.0), Some("ca"));
        assert_eq!(reason_after(|s| s.tone_mode = crate::settings::ToneMode::Dark), Some("tone"));
        assert_eq!(reason_after(|s| s.font_scale = 1.2), Some("font_percent"));
        // v0.5.9 自适应界面：改显示条数/歌词行数会改展开面板高度 → 也要展开预览。
        assert_eq!(reason_after(|s| s.messages_rows = 5), Some("messages_rows"));
        assert_eq!(reason_after(|s| s.lyrics_lines = 7), Some("lyrics_lines"));
    }

    /// v0.9.1：色调「模式」切到深色/跟随系统都触发预览；保持默认通透不算变化。
    #[test]
    fn tone_mode_change_triggers_preview() {
        use crate::settings::ToneMode;
        assert_eq!(reason_after(|s| s.tone_mode = ToneMode::Dark), Some("tone"));
        assert_eq!(reason_after(|s| s.tone_mode = ToneMode::System), Some("tone"));
        assert_eq!(
            reason_after(|s| s.tone_mode = ToneMode::Clear),
            None,
            "默认 clear → clear 不算变化"
        );
    }

    /// v0.9.1：`--test-system-theme[-change]` 的 `<light|dark>` 参数解析（大小写/空白容错）。
    #[test]
    fn system_theme_hook_arg_parsing() {
        use super::parse_system_theme_arg;
        assert_eq!(parse_system_theme_arg("light"), Some(true), "light = 系统浅色");
        assert_eq!(parse_system_theme_arg("dark"), Some(false), "dark = 系统深色");
        assert_eq!(parse_system_theme_arg(" LIGHT "), Some(true));
        assert_eq!(parse_system_theme_arg("Dark"), Some(false));
        assert_eq!(parse_system_theme_arg("banana"), None);
        assert_eq!(parse_system_theme_arg(""), None);
    }

    /// 验收：收起尺寸 / 自启 / 贴边等待 / 永不贴边 变更不触发预览（岛保持原状，不打扰）。
    #[test]
    fn non_visual_settings_do_not_trigger_preview() {
        assert_eq!(reason_after(|s| s.collapsed_w = 420), None);
        assert_eq!(reason_after(|s| s.collapsed_h = 50), None);
        assert_eq!(reason_after(|s| s.autostart = true), None);
        assert_eq!(reason_after(|s| s.tuck_delay_secs = 9), None);
        assert_eq!(reason_after(|s| s.tuck_never = true), None);
        // 什么都没改 → 不触发。
        assert_eq!(reason_after(|_| {}), None);
    }
}

#[cfg(test)]
mod single_instance_tests {
    use super::{
        classify_single_instance_mutex, decide_single_instance, InstanceEvidence, MutexState,
        SingleInstanceVerdict,
    };
    use windows::Win32::Foundation::{HANDLE, ERROR_ALREADY_EXISTS};

    // ---- 互斥体层分类 ----

    #[test]
    fn null_mutex_keeps_running_with_error() {
        // Low 完整性下 CreateMutexW 返回 NULL 且 LastError=5：必须报 Failed（交给兜底层），不 panic。
        assert_eq!(classify_single_instance_mutex(HANDLE::default(), 5), MutexState::Failed(5));
    }

    #[test]
    fn existing_mutex_exits() {
        let fake = HANDLE(1 as *mut core::ffi::c_void);
        assert_eq!(
            classify_single_instance_mutex(fake, ERROR_ALREADY_EXISTS.0),
            MutexState::AlreadyRunning
        );
    }

    #[test]
    fn new_mutex_is_ok() {
        let fake = HANDLE(1 as *mut core::ffi::c_void);
        assert_eq!(classify_single_instance_mutex(fake, 0), MutexState::Ok);
    }

    // ---- 三层判定（task-43 验收 #6：三条拦截路径都要有单测）----

    #[test]
    fn layer1_mutex_already_running_rejects() {
        // 互斥体已存在时，哪怕窗口/进程层也有证据，都判定为第一层拒绝。
        assert_eq!(
            decide_single_instance(
                MutexState::AlreadyRunning,
                Some(0x1234),
                Some((4321, "C:\\other\\mland.exe".to_string()))
            ),
            SingleInstanceVerdict::Reject(InstanceEvidence::Mutex)
        );
    }

    #[test]
    fn layer2_window_found_rejects_when_process_misses() {
        // 互斥体不可用 + 进程层没找到（例如对方 exe 名不是 mland.exe）→ 窗口层面拒。
        assert_eq!(
            decide_single_instance(MutexState::Failed(5), Some(0xABCD), None),
            SingleInstanceVerdict::Reject(InstanceEvidence::Window(0xABCD))
        );
    }

    #[test]
    fn layer3_process_found_rejects_with_pid_and_exe() {
        // 互斥体不可用（Low 完整性 err=5）→ 进程层带 pid + 完整 exe 路径拒绝。
        let exe = "C:\\Users\\Test\\AppData\\Local\\MLand\\mland.exe".to_string();
        assert_eq!(
            decide_single_instance(MutexState::Failed(5), None, Some((4321, exe.clone()))),
            SingleInstanceVerdict::Reject(InstanceEvidence::Process { pid: 4321, exe })
        );
    }

    #[test]
    fn process_layer_wins_over_window_layer() {
        // 两层都有证据时优先进程层（日志带 pid+exe，最可诊断）。
        assert_eq!(
            decide_single_instance(
                MutexState::Failed(5),
                Some(0x11),
                Some((77, "D:\\dist\\mland.exe".to_string()))
            ),
            SingleInstanceVerdict::Reject(InstanceEvidence::Process {
                pid: 77,
                exe: "D:\\dist\\mland.exe".to_string()
            })
        );
    }

    #[test]
    fn mutex_ok_but_window_exists_rejects_window_layer() {
        // 新兜底："Low 实例先跑（互斥体没建成）→ 正常实例后启动时互斥体反而成功"的顺序。
        // 互斥体成功也必须补查窗口层，发现别的岛窗口就拒绝（layer=window）。
        assert_eq!(
            decide_single_instance(MutexState::Ok, Some(0x1234), None),
            SingleInstanceVerdict::Reject(InstanceEvidence::Window(0x1234))
        );
    }

    #[test]
    fn mutex_ok_clean_is_mutex_exclusive() {
        // 互斥体成功 + 窗口层干净 → 放行；进程层在 mutex Ok 时不查（传了也不采信）。
        assert_eq!(
            decide_single_instance(
                MutexState::Ok,
                None,
                Some((77, "D:\\dist\\mland.exe".to_string()))
            ),
            SingleInstanceVerdict::MutexExclusive
        );
    }

    #[test]
    fn layered_ok_when_mutex_unavailable_and_clean() {
        // 互斥体不可用但确实没有别的实例（Low 完整性的唯一实例）→ 三层放行。
        assert_eq!(
            decide_single_instance(MutexState::Failed(5), None, None),
            SingleInstanceVerdict::LayeredExclusive
        );
    }
}


#[cfg(test)]
mod lyric_clock_tests {
    use super::{build_lyric_view, demo_lyrics, render_line_end, LyricClock, LyricStats};

    fn state(pos_ms: u64, playing: bool, duration_ms: u64, title: &str) -> crate::media::MediaState {
        crate::media::MediaState {
            available: true,
            app_id: "test.exe".to_string(),
            title: title.to_string(),
            artist: "artist".to_string(),
            album: "album".to_string(),
            status: if playing { crate::media::PlayStatus::Playing } else { crate::media::PlayStatus::Paused },
            position_ms: pos_ms,
            duration_ms,
            has_thumbnail: false,
            thumb_source: crate::media::ThumbSource::None,
        }
    }

    const MS: f64 = 1_000.0; // 1ms = 1000 微秒

    /// v3 核心：SMTC 整秒量化 + 1s 上报 → **秒边界中点锚定** `pos(b)=(t_prev+t_now)/2`。
    ///
    /// 场景：Apple Music 式上报（position 始终 1000 的整数倍，约每 1s 变一次），100ms 轮询。
    /// 期望：① 两次上报之间按 wall clock ×1.0 外推（不猜速率）；
    ///       ② 上报阶跃时用**中点** b 作为边界时刻 → uI 位置 = p + (now−b)（半窗口 ≈50ms）；
    ///       ③ `UI − SMTC 原始值` 落在 0..≈1000；
    ///       ④ 全程位置单调不减；锚点台阶只有半窗口量级。
    #[test]
    fn clock_second_boundary_anchor_monotonic() {
        let mut c = LyricClock::default();
        // t=0 首次上报 10s（整数秒）。
        let out = c.on_poll(0.0, &state(10_000, true, 240_000, "曲目"));
        assert!(out.reset, "首轮必须重锚");
        // 900ms 内：上报不变 → 按 wall clock 外推。
        assert_eq!(c.pos_at(500.0 * MS), 10_500);
        let out = c.on_poll(900.0 * MS, &state(10_000, true, 240_000, "曲目"));
        assert!(!out.anchored, "上报未变不得重锚");
        assert_eq!(out.ui_minus_smtc_ms, 900, "UI 领先量化值 900ms");
        // t=1000ms：上报跳到 11000（SMTC 秒边界）→ 中点锚定：t_prev=900，b=950，pos(1000)=11000+50。
        let out = c.on_poll(1_000.0 * MS, &state(11_000, true, 240_000, "曲目"));
        assert!(out.anchored && !out.seek, "秒边界必须锚定且不是 seek");
        assert!(out.anchor_mid, "k=1 整秒阶跃必须走中点锚定");
        assert!((out.half_window_ms - 50.0).abs() < 0.01, "half_window={}", out.half_window_ms);
        assert!((out.b_ms - 950.0).abs() < 0.01, "b={}", out.b_ms);
        assert!(out.anchor_step_ms.abs() <= 200, "锚点位移={}ms", out.anchor_step_ms);
        assert_eq!(c.pos_at(1_000.0 * MS), 11_050, "中点锚定后 now 位置 = p + 半窗口");
        // 继续外推，位置单调。
        let mut prev = c.pos_at(1_000.0 * MS);
        for t in 1..=10 {
            let p = c.pos_at((1_000 + t * 100) as f64 * MS);
            assert!(p >= prev, "外推必须单调不减: t={t} p={p} prev={prev}");
            prev = p;
        }
        assert_eq!(c.pos_at(2_000.0 * MS), 12_050);
    }

    /// v3 中点锚定的收益：真实边界在轮询窗口内任意时刻，v3 的边界估计误差 ≤ 半个窗口；
    /// v2（用观察时刻 t_now）的误差在 [0, 窗口] 内。用同一段构造数据对比两种模型的误差。
    #[test]
    fn clock_midpoint_halves_boundary_error() {
        // 构造：100ms 轮询；真实位置 = wall clock；SMTC 在真实位置跨过 1000ms 边界后的**下一次轮询**
        // 才看到新值（这里设真实跨界 1043ms，轮询 1100ms 看到 1000）。
        let mut c = LyricClock::default();
        c.on_poll(900.0 * MS, &state(0, true, 240_000, "t"));
        c.on_poll(1_000.0 * MS, &state(0, true, 240_000, "t"));
        // 真实跨界在 1043ms；1100ms 轮询看到 1000。
        let out = c.on_poll(1_100.0 * MS, &state(1_000, true, 240_000, "t"));
        assert!(out.anchor_mid, "应走中点锚定");
        assert!((out.half_window_ms - 50.0).abs() < 0.01, "half_window={}", out.half_window_ms);
        // 相对时间基：t0 = 首次锚定（900ms）。t_prev=100ms、t_now=200ms、b=150ms。
        // 真实跨界 = 1043ms 绝对 → 相对 143ms；v3 边界误差 = |150−143| = 7ms；v2（观察时刻）误差 = 57ms。
        let truth_cross_rel = 143.0f64;
        let v2_now_rel = 200.0f64;
        let b_est_err = (out.b_ms - truth_cross_rel).abs();
        let v2_est_err = (v2_now_rel - truth_cross_rel).abs();
        assert!(b_est_err <= out.half_window_ms + 0.01, "v3 边界误差 {b_est_err} 应 ≤ 半窗口");
        assert!(b_est_err < v2_est_err, "v3({b_est_err}) 应优于 v2({v2_est_err})");
        // UI 在 1100ms 时 = 1000 + 半窗口；真实 1100 时 = 1057 → 误差 = |1050-1057| = 7ms。
        let ui = c.pos_at(1_100.0 * MS) as i64;
        let truth_1100 = 1_100i64 - 43; // 真实位置比 wall clock 早 43ms 跨过 1000
        assert!((ui - truth_1100).abs() <= out.half_window_ms as i64, "UI={ui} truth={truth_1100}");
        // k≥2（跨 2 秒）不做中点：直接 t_now 锚定。
        c.on_poll(2_200.0 * MS, &state(2_000, true, 240_000, "t")); // 900ms 后跳 2s
        let out = c.on_poll(3_300.0 * MS, &state(4_000, true, 240_000, "t"));
        assert!(!out.anchor_mid, "k≥2 不应走中点（按长间隔/seek 处理）");
    }

    /// 连续 10s（每 1.2s 才上报一次、整秒量化）的完整模拟：位置单调不减、与真实位置偏差始终 <350ms。
    ///
    /// 这是用户「歌词滞后/忽快忽慢」的直接回归用例：v1 的 rate 自校准在量化噪声下会估出
    /// 1.05~1.15 → 10s 后漂移数百 ms；v2 固定 rate=1.0 + 秒边界锚定，偏差有界。
    #[test]
    fn clock_quantized_reports_stay_bounded_and_monotonic() {
        let mut c = LyricClock::default();
        let mut prev = 0u64;
        let mut max_abs_err = 0i64;
        let mut first = true;
        // 真实位置从 0 开始；SMTC 每 1.2s 上报一次 floor(真实位置)（整秒量化）。
        let mut last_report = 0u64;
        let mut next_report_t = 0.0f64;
        let mut t_ms = 0.0f64;
        while t_ms <= 10_000.0 {
            let truth = t_ms as u64; // rate 1.0
            let reported = if t_ms + 1e-6 >= next_report_t {
                next_report_t += 1_200.0;
                last_report = (truth / 1000) * 1000; // floor 到整秒
                last_report
            } else {
                last_report
            };
            let out = c.on_poll(t_ms * MS, &state(reported, true, 240_000, "t"));
            if first {
                assert!(out.reset);
                first = false;
            }
            let ui = c.pos_at(t_ms * MS);
            assert!(ui >= prev, "位置倒退: t={t_ms} ui={ui} prev={prev}");
            prev = ui;
            let err = ui as i64 - truth as i64;
            max_abs_err = max_abs_err.max(err.abs());
            t_ms += 100.0;
        }
        assert!(max_abs_err < 350, "量化上报下 UI 位置误差 max={max_abs_err}ms 应 <350ms");
        // 一直不在 seek 模式：锚定次数应远小于轮询次数（只在秒边界锚定）。
        assert!(c.seeks == 0, "不得误判 seek: seeks={}", c.seeks);
        assert!(c.anchors <= 12, "10s 内锚定次数={} 应 ≤12（≈1 次/s）", c.anchors);
    }

    /// 暂停：位置冻结（不外推、不因量化值倒退）；恢复播放以新上报为锚（允许用户拖过进度）。
    #[test]
    fn clock_freezes_when_paused_and_resyncs_on_resume() {
        let mut c = LyricClock::default();
        c.on_poll(0.0, &state(5_000, true, 180_000, "t"));
        // 播放中到 600ms（UI=5600），SMTC 仍报 5000（量化）。
        let before = c.pos_at(600.0 * MS);
        assert_eq!(before, 5_600);
        // 播放→暂停（上报 5000，量化落后 600ms）→ 冻结在 5600，不能回退到 5000。
        let out = c.on_poll(600.0 * MS, &state(5_000, false, 180_000, "t"));
        assert!(out.anchored);
        assert_eq!(c.pos_at(600.0 * MS), 5_600, "暂停冻结在当前外推位置（不倒退）");
        assert_eq!(c.pos_at(9_999.0 * MS), 5_600, "暂停后不外推");
        // 暂停时用户 seek 到 60s → 重锚（允许倒退/前进），位置冻结在新值。
        let out = c.on_poll(10_000.0 * MS, &state(60_000, false, 180_000, "t"));
        assert!(out.anchored);
        assert_eq!(c.pos_at(10_000.0 * MS), 60_000);
        assert_eq!(c.pos_at(12_000.0 * MS), 60_000);
        // 恢复播放 → 以新上报为锚。
        let out = c.on_poll(13_000.0 * MS, &state(60_000, true, 180_000, "t"));
        assert!(out.reset, "恢复播放必须重锚");
        assert_eq!(c.pos_at(13_000.0 * MS), 60_000);
        assert_eq!(c.pos_at(13_500.0 * MS), 60_500);
    }

    /// seek / 跳转：相对预测偏差 >1.5s → 重锚并允许倒退；换歌 → 全量 reset。
    #[test]
    fn clock_resyncs_on_seek_and_track_change() {
        let mut c = LyricClock::default();
        c.on_poll(0.0, &state(10_000, true, 240_000, "A"));
        assert_eq!(c.pos_at(1_000.0 * MS), 11_000);
        // 用户 seek 回到 120s（预测 12.5s，偏差 >1.5s）→ seek 重锚（允许倒退）。
        let out = c.on_poll(1_500.0 * MS, &state(120_000, true, 240_000, "A"));
        assert!(out.seek && out.anchored && !out.reset, "应为 seek 重锚");
        assert_eq!(c.pos_at(1_500.0 * MS), 120_000);
        assert_eq!(c.pos_at(1_700.0 * MS), 120_200);
        // 向前跳 30s（偏差 >1.5s）→ 判 seek（而不是秒边界）。
        let out = c.on_poll(2_000.0 * MS, &state(150_500, true, 240_000, "A"));
        assert!(out.seek, "前跳 30s 应判 seek");
        assert_eq!(c.pos_at(2_000.0 * MS), 150_500);
        // 换歌 → 全量 reset，位置从新歌 0 开始。
        let out = c.on_poll(2_400.0 * MS, &state(0, true, 200_000, "B"));
        assert!(out.reset);
        assert_eq!(c.pos_at(2_400.0 * MS), 0);
        assert_eq!(c.pos_at(2_900.0 * MS), 500);
    }

    /// 整秒量化下的「小偏差」不得判 seek（否则每次上报都跳一下）；位置 clamp 到 duration。
    #[test]
    fn clock_quantization_no_false_seek_and_clamps() {
        let mut c = LyricClock::default();
        c.on_poll(0.0, &state(0, true, 10_000, "t"));
        // 上报只前进 1s（整秒量化正常），预测约 +1.05s → 偏差小，不得 seek。
        let out = c.on_poll(1_050.0 * MS, &state(1_000, true, 10_000, "t"));
        assert!(!out.seek, "整秒量化不得误判 seek (delta={}ms)", out.anchored);
        assert!(out.anchored, "正向阶跃应锚定");
        // 上报比预测小 900ms（量化余量）→ 也不得 seek。
        let out = c.on_poll(1_500.0 * MS, &state(1_000, true, 10_000, "t"));
        assert!(!out.seek, "量化余量不得误判 seek");
        assert!(!out.anchored, "上报未变不重锚");
        // 外推不越过时长。
        assert_eq!(c.pos_at(100_000.0 * MS), 10_000, "clamp 到 duration");
        // 极端：上报值为 0（无时间轴/直播）时不 panic，位置按外推走。
        let mut z = LyricClock::default();
        z.on_poll(0.0, &state(0, true, 0, "live"));
        assert_eq!(z.pos_at(5_000.0 * MS), 5_000, "duration=0 不 clamp");
    }

    /// 统计容器：新字段默认空。
    #[test]
    fn lyric_stats_defaults() {
        let s = LyricStats::default();
        assert!(s.ui_minus_smtc.is_empty());
        assert!(s.anchor_steps.is_empty());
        assert!(s.anchor_residuals.is_empty());
        assert_eq!(s.polls, 0);
        assert_eq!(s.anchors, 0);
        assert_eq!(s.seeks, 0);
    }

    /// demo 词级样例必须满足渲染侧前提：Σ词字符数 == 行字符数（否则会退化行级比例）。
    #[test]
    fn demo_lyrics_word_timing_covers_every_char() {
        let ly = demo_lyrics(false);
        assert_eq!(ly.lines.len(), 8);
        assert!(ly.synced);
        let mut word_lines = 0;
        for line in &ly.lines {
            assert!(line.end_ms > line.start_ms, "demo 行必须有 end_ms");
            if line.words.is_empty() {
                continue;
            }
            word_lines += 1;
            let wc: usize = line.words.iter().map(|w| w.text.chars().count()).sum();
            assert_eq!(wc, line.text.chars().count(), "行 {:?} 词字符数不一致", line.text);
            // 词时间单调不减，且最后一个词结束于行尾。
            let mut prev = line.start_ms;
            for w in &line.words {
                assert!(w.start_ms >= prev);
                assert!(w.end_ms >= w.start_ms);
                prev = w.end_ms;
            }
            assert_eq!(line.words.last().unwrap().end_ms, line.end_ms);
        }
        assert!(word_lines > 0, "demo 必须含词级行");
        // 行级样例：全部没有 words（验收「按行内字符比例擦除」）。
        let line_only = demo_lyrics(true);
        assert!(line_only.lines.iter().all(|l| l.words.is_empty()));
    }

    /// 行结束兜底：优先用 end_ms；缺失时用下一行 start；末行 +8s。
    #[test]
    fn render_line_end_fallbacks() {
        let mk = |start: u64, end: u64| crate::lyrics::LyricLine {
            start_ms: start,
            end_ms: end,
            text: "x".to_string(),
            words: Vec::new(),
        };
        let a = mk(1_000, 5_000);
        let b = mk(7_000, 0);
        assert_eq!(render_line_end(&a, Some(&b)), 5_000, "有 end_ms 用它");
        assert_eq!(render_line_end(&b, None), 15_000, "末行缺失 → +8s");
        assert_eq!(render_line_end(&b, Some(&a)), 7_000, "缺失 → 下一行 start（不早于本行）");
        let zero = mk(7_000, 7_000);
        assert_eq!(render_line_end(&zero, None), 15_000, "end<=start 也兜底");
    }

    /// 歌词数据 → 渲染视图：行/词都正确映射（文字借用源字符串，不复制）。
    #[test]
    fn build_lyric_view_maps_lines_and_words() {
        let ly = demo_lyrics(false);
        let mut buf = Vec::new();
        let view = build_lyric_view(&ly, &mut buf);
        assert_eq!(view.len(), ly.lines.len());
        for (i, line) in view.iter().enumerate() {
            assert_eq!(line.start_ms, ly.lines[i].start_ms);
            assert_eq!(line.end_ms, ly.lines[i].end_ms);
            assert_eq!(line.text, ly.lines[i].text.as_str());
            assert_eq!(line.words.len(), ly.lines[i].words.len());
            for (j, w) in line.words.iter().enumerate() {
                assert_eq!(w.text, ly.lines[i].words[j].text.as_str());
                assert_eq!(w.start_ms, ly.lines[i].words[j].start_ms);
            }
        }
    }
}

#[cfg(test)]
mod task54_cap_tier_tests {
    use super::{spring, spring_settle_ms, CapTier, K_ANIM_TARGET_CLOSE_MS, K_ANIM_TARGET_OPEN_MS};

    /// 抓屏档位周期/标签必须与设计一致（task-60b：展开空闲也升到 60fps；收起空闲 5fps）。
    #[test]
    fn cap_tier_periods_and_labels() {
        assert!((CapTier::Fast.period_ms() - 16.667).abs() < 1e-3);
        // task-60b：展开空闲 10fps → 60fps（用户诉求：内容不要慢半拍；region copy 后成本低）
        assert!((CapTier::Medium.period_ms() - 16.667).abs() < 1e-3);
        assert!((CapTier::Slow.period_ms() - 200.0).abs() < 1e-6);
        assert_eq!(CapTier::Fast.fps_label(), "60fps");
        assert_eq!(CapTier::Medium.fps_label(), "60fps");
        assert_eq!(CapTier::Slow.fps_label(), "5fps");
        // 收起空闲档 5fps = 200ms 网格；展开/悬停档必须仍是 60fps（延迟优先）
        assert!((CapTier::Fast.period_ms() - 16.667).abs() < 1e-3);
    }

    /// task-50b 的动画时间缩放依赖「spring 落定模拟时长」：数值漂移会导致动画时长跑出目标区间。
    #[test]
    fn spring_settle_ms_matches_animation_targets() {
        let open = spring_settle_ms(spring::OPEN_TUNING, 0.0, 1.0);
        let close = spring_settle_ms(spring::CLOSE_TUNING, 1.0, 0.0);
        assert!((450.0..=550.0).contains(&open), "open settle_ms={open}");
        assert!((300.0..=380.0).contains(&close), "close settle_ms={close}");
        // 时间缩放 k = settle/target，应落在 0.55~0.75（约 0.63/0.65）
        let k_open = open / K_ANIM_TARGET_OPEN_MS;
        let k_close = close / K_ANIM_TARGET_CLOSE_MS;
        assert!((0.55..=0.75).contains(&k_open), "k_open={k_open}");
        assert!((0.55..=0.75).contains(&k_close), "k_close={k_close}");
    }
}

#[cfg(test)]
mod frame_rate_cap_tests {
    use super::{
        content_redraw_gap_us, effective_frame_cap, frame_cap_period_us, K_CONTENT_REDRAW_MAX_FPS,
    };

    /// v0.8：120 档在 <118Hz 屏上回退 60；30/60/0（无上限）原样返回。
    #[test]
    fn effective_cap_falls_back_120_on_low_refresh() {
        for hz in [0.0, 30.0, 59.94, 60.0, 100.0, 117.9] {
            assert_eq!(effective_frame_cap(120, hz), 60, "hz={hz} 不支持 120 → 回退 60");
        }
        for hz in [118.0, 119.0, 119.88, 120.0, 144.0, 240.0] {
            assert_eq!(effective_frame_cap(120, hz), 120, "hz={hz} 支持 120");
        }
        assert_eq!(effective_frame_cap(60, 60.0), 60);
        assert_eq!(effective_frame_cap(30, 120.0), 30);
        assert_eq!(effective_frame_cap(0, 120.0), 0, "无上限原样返回（调用方按刷新率换算）");
    }

    /// v0.8：帧率档位 → present 周期（µs）。0 = 跟随显示器刷新率。
    #[test]
    fn frame_cap_period_matches_rates() {
        assert!((frame_cap_period_us(30, 120.0) - 33_333.33).abs() < 0.1);
        assert!((frame_cap_period_us(60, 120.0) - 16_666.67).abs() < 0.1);
        assert!((frame_cap_period_us(120, 120.0) - 8_333.33).abs() < 0.1);
        assert!((frame_cap_period_us(0, 120.0) - 8_333.33).abs() < 0.1, "无上限 = 120Hz");
        assert!((frame_cap_period_us(0, 144.0) - 6_944.44).abs() < 0.1, "无上限 = 144Hz");
        assert!((frame_cap_period_us(0, 60.0) - 16_666.67).abs() < 0.1);
        // 异常刷新率（0/负数）不除零、不 panic，下限夹到 1ms。
        assert!(frame_cap_period_us(0, 0.0) >= 1_000.0);
        assert!(frame_cap_period_us(0, -5.0) >= 1_000.0);
    }

    /// v0.8：内容重绘间隔 = 1e6 / min(60, 有效帧率)。
    #[test]
    fn content_redraw_gap_is_capped_at_60fps() {
        // 30 档：内容也 30fps。
        assert!((content_redraw_gap_us(30, 120.0) - 33_333.33).abs() < 0.1);
        // 60 档：16.667ms。
        assert!((content_redraw_gap_us(60, 120.0) - 16_666.67).abs() < 0.1);
        // 120 档：仍封顶 60fps（这是本项的核心——不跟着放大）。
        assert!((content_redraw_gap_us(120, 120.0) - 16_666.67).abs() < 0.1);
        // 无上限 + 120Hz：同样封顶 60。
        assert!((content_redraw_gap_us(0, 120.0) - 16_666.67).abs() < 0.1);
        // 无上限 + 60Hz：有效 60 → 16.667ms。
        assert!((content_redraw_gap_us(0, 60.0) - 16_666.67).abs() < 0.1);
        // 无上限 + 30Hz 低刷屏：min(60,30)=30 → 33.3ms。
        assert!((content_redraw_gap_us(0, 30.0) - 33_333.33).abs() < 0.1);
        assert_eq!(K_CONTENT_REDRAW_MAX_FPS, 60.0, "用户确认口径：内容重绘封顶 60");
    }
}

#[cfg(test)]
mod lyric_offset_tests {
    use super::lyric_render_pos_with_offset;

    /// v0.6.1：渲染位置 = clamp(基准 + 偏移, 0, duration)。
    #[test]
    fn offset_shifts_render_position() {
        assert_eq!(lyric_render_pos_with_offset(3000, 0, 60_000), 3000);
        assert_eq!(lyric_render_pos_with_offset(3000, 1500, 60_000), 4500);
        assert_eq!(lyric_render_pos_with_offset(3000, -6000, 60_000), 0, "负偏移夹到 0");
        assert_eq!(lyric_render_pos_with_offset(0, -6000, 60_000), 0, "起点负偏移不越界");
        assert_eq!(lyric_render_pos_with_offset(58_000, 6000, 60_000), 60_000, "正偏移夹到 duration");
        assert_eq!(lyric_render_pos_with_offset(60_000, 0, 60_000), 60_000);
        assert_eq!(lyric_render_pos_with_offset(28_000, 6000, 60_000), 34_000, "中段不受 duration 影响");
        // duration 未知（0）：只做下限 clamp，不上限。
        assert_eq!(lyric_render_pos_with_offset(0, 6000, 0), 6000);
        assert_eq!(lyric_render_pos_with_offset(100, -6000, 0), 0);
        // 极端值不溢出、不 panic。
        assert_eq!(lyric_render_pos_with_offset(0, i64::MAX, 60_000), 60_000);
        assert_eq!(lyric_render_pos_with_offset(100, i64::MIN, 60_000), 0);
    }

    /// v0.6.1：「+1.5s 偏移」与「播放位置本身 +1.5s」必须得到完全相同的渲染位置
    /// （当前行/逐字擦除/滚动都吃同一个 pos）。
    #[test]
    fn offset_equivalent_to_advancing_playback() {
        for base in [0u64, 1000, 3000, 4500, 12_500, 28_000, 58_000] {
            assert_eq!(
                lyric_render_pos_with_offset(base, 1500, 60_000),
                lyric_render_pos_with_offset(base + 1500, 0, 60_000),
                "base={base}"
            );
        }
        // 负偏移同理（基准 ≥ 1.5s 时）。
        for base in [1500u64, 3000, 12_500, 58_000] {
            assert_eq!(
                lyric_render_pos_with_offset(base, -1500, 60_000),
                lyric_render_pos_with_offset(base - 1500, 0, 60_000),
                "base={base}"
            );
        }
    }
}

// ---------------------------------------------------------------- v0.7.0：启动位置恢复计划单测

#[cfg(test)]
mod restore_plan_tests {
    use super::*;
    use crate::monitors::{MonRect, MonitorInfo};

    fn mon(device: &str, rect: (i32, i32, i32, i32), dpi: u32, primary: bool) -> MonitorInfo {
        MonitorInfo {
            device: device.to_string(),
            rect: MonRect::new(rect.0, rect.1, rect.2, rect.3),
            work: MonRect::new(rect.0, rect.1, rect.2, rect.3),
            primary,
            dpi,
        }
    }

    fn entry(monitor: &str, x: i32, y: i32, dpi: f32, rect: [i32; 4]) -> config::SavedMonitorPos {
        config::SavedMonitorPos {
            monitor: monitor.to_string(),
            x,
            y,
            dpi,
            work: rect,
            rect,
        }
    }

    fn primary() -> MonitorInfo {
        mon(r"\\.\DISPLAY1", (0, 0, 3840, 2160), 144, true)
    }
    fn secondary() -> MonitorInfo {
        mon(r"\\.\DISPLAY2", (3840, 0, 1920, 1080), 96, false)
    }

    #[test]
    fn exact_monitor_key_wins() {
        let entries = vec![
            entry(r"\\.\DISPLAY1", 1689, 0, 1.5, [0, 0, 3840, 2160]),
            entry(r"\\.\DISPLAY2", 4000, 100, 1.0, [3840, 0, 1920, 1080]),
        ];
        let plan = choose_restore_plan(&entries, None, &[primary(), secondary()], &secondary());
        assert_eq!(plan.source, RestoreSource::PerMonitor);
        assert_eq!(plan.pos, Some((4000, 100)));
        assert!((plan.entry_scale - 1.0).abs() < 1e-6);
    }

    #[test]
    fn geometry_fallback_when_device_name_changed() {
        // 热插拔后 \\.\DISPLAY1 → \\.\DISPLAY19，但物理矩形一致 → 几何回退命中。
        let entries = vec![entry(r"\\.\DISPLAY19", 1689, 0, 1.5, [0, 0, 3840, 2160])];
        let plan = choose_restore_plan(&entries, None, &[primary()], &primary());
        assert_eq!(plan.source, RestoreSource::MonitorGeometry);
        assert_eq!(plan.pos, Some((1689, 0)));
    }

    #[test]
    fn legacy_single_entry_becomes_primary_position() {
        let legacy = config::SavedPosition {
            x: 1665,
            y: 4,
            dpi: 1.5,
            monitor: r"\\.\OLD".to_string(),
        };
        let plan = choose_restore_plan(&[], Some(&legacy), &[primary()], &primary());
        assert_eq!(plan.source, RestoreSource::LegacyPrimary, "旧数据当主屏位置");
        assert_eq!(plan.pos, Some((1665, 4)));
    }

    #[test]
    fn legacy_key_matches_non_primary_start() {
        let legacy = config::SavedPosition {
            x: 4100,
            y: 10,
            dpi: 1.0,
            monitor: r"\\.\DISPLAY2".to_string(),
        };
        let plan = choose_restore_plan(&[], Some(&legacy), &[primary(), secondary()], &secondary());
        assert_eq!(plan.source, RestoreSource::LegacyKey);
        assert_eq!(plan.pos, Some((4100, 10)));
    }

    #[test]
    fn legacy_ignored_for_other_non_primary_monitor() {
        let legacy = config::SavedPosition {
            x: 100,
            y: 10,
            dpi: 1.5,
            monitor: r"\\.\DISPLAY1".to_string(),
        };
        let plan = choose_restore_plan(&[], Some(&legacy), &[primary(), secondary()], &secondary());
        assert_eq!(plan.source, RestoreSource::Default, "不能把主屏位置搬到副屏");
        assert_eq!(plan.pos, None);
    }

    #[test]
    fn no_data_means_default() {
        let plan = choose_restore_plan(&[], None, &[primary()], &primary());
        assert_eq!(plan.source, RestoreSource::Default);
        assert_eq!(plan.pos, None);
    }

    #[test]
    fn restore_same_dpi_converts_left_edge_to_center() {
        let plan = RestorePlan {
            source: RestoreSource::PerMonitor,
            pos: Some((1689, 0)),
            entry_scale: 1.5,
            entry_work: MonRect::new(0, 0, 3840, 2160),
        };
        let m = primary();
        // 150% 下收起宽 462：中心 = 1689 + 231 = 1920
        let got = restore_anchor(&plan, &m, 462, 1.5).expect("应恢复");
        assert_eq!(got, (1920, 0, false));
    }

    #[test]
    fn restore_rescales_when_dpi_changed() {
        // 保存时 150% x=1689（= 1126 DIP），现在 100%：x = 1126，中心 = 1126 + 154 = 1280
        let plan = RestorePlan {
            source: RestoreSource::PerMonitor,
            pos: Some((1689, 0)),
            entry_scale: 1.5,
            entry_work: MonRect::new(0, 0, 3840, 2160),
        };
        let got = restore_anchor(&plan, &primary(), 308, 1.0).expect("应恢复");
        assert_eq!(got, (1280, 0, true));
    }

    #[test]
    fn restore_accounts_for_work_origin_move() {
        // 同一块屏被重排（工作区原点 100,0 → 0,0）：DIP 相对位置保持。
        let plan = RestorePlan {
            source: RestoreSource::PerMonitor,
            pos: Some((150, 20)),
            entry_scale: 1.0,
            entry_work: MonRect::new(100, 0, 1920, 1080),
        };
        let m = mon(r"\\.\DISPLAY1", (0, 0, 1920, 1080), 96, true);
        let got = restore_anchor(&plan, &m, 308, 1.0).expect("应恢复");
        assert_eq!(got.0, 50 + 154, "相对工作区偏移 (50,20) → 绝对 x=50");
        assert_eq!(got.1, 20);
    }

    #[test]
      fn restore_rejects_position_outside_start_monitor() {
        let plan = RestorePlan {
            source: RestoreSource::PerMonitor,
            pos: Some((9999, 0)),
            entry_scale: 1.0,
            entry_work: MonRect::new(0, 0, 3840, 2160),
        };
          assert_eq!(restore_anchor(&plan, &primary(), 308, 1.0), None);
      }
  }

  /// v0.26.2：展开动画期「出现即可点」的纯几何（与 render 同源的布局层原点 + 玻璃 SDF 遮罩）。
  #[cfg(test)]
  mod appear_click_tests {
      use super::{content_layer_origin_dev, expanded_panel_radius_dip, GlassMask, K_GLASS_HIT_EPS};
      use crate::media_card;
      use crate::params;

      #[test]
      fn content_origin_matches_render_anchors() {
          // 稳定态：布局层 = 面板，贴面板原点。
          assert_eq!(content_layer_origin_dev(false, true, false, 897, 341, 897, 0, 0, 897, 341), (0, 0));
          assert_eq!(content_layer_origin_dev(false, true, false, 897, 341, 920, 12, 0, 897, 341), (12, 0));
          // 展开动画（fixed_expand）：目标布局固定在最终位置 = (win_w - target_w)/2, 0（不随面板中心移动）。
          assert_eq!(content_layer_origin_dev(true, true, false, 421, 53, 897, 238, 0, 897, 341), (0, 0));
          assert_eq!(content_layer_origin_dev(true, true, false, 421, 53, 1000, 100, 0, 900, 341), (50, 0));
          // 切 tab 高度过渡（resize_anim）：目标层在当前面板内居中（quad_params Center：div_euclid(2)）。
          // 变矮 341→316 CSS 对应 device 474→? 这里直接验公式：高度小于目标时 oy 为负（顶部裁掉），大于时 oy 为正。
          assert_eq!(content_layer_origin_dev(true, true, true, 897, 360, 897, 0, 0, 897, 341), (0, 9));
          assert_eq!(content_layer_origin_dev(true, true, true, 897, 380, 897, 0, 0, 897, 474), (0, -47));
          // 奇数差向下取整（与 quad_params 的 div_euclid 一致，Rust 负数 / 向零截断会差 1px）。
          assert_eq!(content_layer_origin_dev(true, true, true, 897, 340, 897, 0, 0, 897, 341), (0, -1));
          assert_eq!(content_layer_origin_dev(true, true, true, 897, 342, 897, 0, 0, 897, 341), (0, 0));
          // 收起动画：仍贴面板原点（不提供交互，但映射公式保持旧语义）。
          assert_eq!(content_layer_origin_dev(true, false, false, 500, 100, 897, 198, 0, 897, 341), (198, 0));
      }

      #[test]
      fn glass_mask_sdf_is_squircle_and_capsule() {
          let r = expanded_panel_radius_dip(227.0, 1.5, 40.0, 341.0);
          assert!((r - 36.32).abs() < 0.05, "user radius=40 @227css → {r} DIP");
          let n = params::glass_shape_n(r * 1.5, 341.0, params::K_SQUIRCLE);
          let m = GlassMask { x: 0.0, y: 0.0, w: 897.0, h: 341.0, radius: r * 1.5, n };
          assert!(m.hit_dev(448.5, 170.5), "中心必在轮廓内");
          assert!(m.hit_dev(0.5, 170.5), "左边缘中点在内");
          assert!(m.hit_dev(896.5, 170.5), "右边缘中点在内");
          assert!(!m.hit_dev(0.5, 0.5), "左上角（圆角外）不在内");
          assert!(!m.hit_dev(896.5, 0.5), "右上角不在内");
          assert!(!m.hit_dev(-50.0, 170.5), "轮廓外远处不在内");
          // 容差：d = K_GLASS_HIT_EPS 以内可点，超出不可点（squircle 角部沿对角线取样）。
          let cx = r * 1.5;
          let cy = r * 1.5;
          let sx = cx - r * 1.5 * 0.5f32.powf(1.0 / n);
          let sy = cy - r * 1.5 * 0.5f32.powf(1.0 / n);
          let d = m.sdf_dev(sx, sy);
          assert!((d - 0.0).abs() < 0.05, "对角线 45° 采样点应在轮廓上 d={d}");
          assert!(m.hit_dev(sx + 0.5, sy + 0.5), "轮廓内侧 0.7px 命中");
          assert!(!m.hit_dev(sx - 3.0, sy - 3.0), "轮廓外侧 ~4px 不命中");
          // 平直右边缘的可见性容差：d=0.5 可点（约 40% 可见），d=1.0 超出容差不可点。
          assert!(m.hit_dev(897.0 + 0.5, 170.5), "d=0.5 在容差内");
          assert!(!m.hit_dev(897.0 + 1.0, 170.5), "d=1.0 超出容差");
          assert!(K_GLASS_HIT_EPS > 0.0 && K_GLASS_HIT_EPS < 1.8, "容差应介于实心与可见边缘之间");

          // 胶囊（收起/展开早期，radius = h/2 → capsule 指数混合到 n=2）：四角全圆，边中点仍在内。
          let rc = 53.0 * 0.5;
          let nc = params::glass_shape_n(rc, 53.0, params::K_SQUIRCLE);
          assert!((nc - 2.0).abs() < 1e-4, "胶囊指数 n=2, got {nc}");
          let c = GlassMask { x: 0.0, y: 0.0, w: 420.0, h: 53.0, radius: rc, n: nc };
          assert!(c.hit_dev(210.0, 26.5));
          assert!(c.hit_dev(20.0, 26.5));
          assert!(!c.hit_dev(2.0, 2.0), "胶囊角落不可点");
          // 半径 > 半高时由 sdf 兜底不出错（shader 同样以 r 直接计算）。
          let big = GlassMask { x: 0.0, y: 0.0, w: 420.0, h: 53.0, radius: 80.0, n: 2.0 };
          assert!(big.hit_dev(210.0, 26.5));
      }

      #[test]
      fn appearing_tabs_are_hittable_only_after_revealed() {
          // 598x227 DIP 面板 @1.5，用户圆角 40：与 render 的 layout_tabs 同源。
          let sc = 1.5f32;
          let r_dip = expanded_panel_radius_dip(227.0, sc, 40.0, 341.0);
          let layout = media_card::layout_tabs(598.0, 227.0, sc, r_dip, 4);
          let centers: Vec<(f32, f32)> = layout.bar.tabs[..4]
              .iter()
              .map(|t| (t.center_x() * sc, t.center_y() * sc))
              .collect();
          // 展开中段：面板 697x298、居中于 stage（panel_x=100, w=697），半径约 40 device。
          let mid = GlassMask { x: 100.0, y: 0.0, w: 697.0, h: 298.0, radius: 40.0, n: 3.03 };
          // 展开目标布局层原点 = (0,0)（fixed_expand）→ client 像素 = DIP * 1.5。
          let revealed = |i: usize| mid.hit_dev(centers[i].0, centers[i].1);
          assert!(!revealed(0), "早期最左 tab0 尚未被玻璃揭示 → 不可点");
          assert!(revealed(2), "中段 tab2 已在轮廓内 → 可点");
          assert!(revealed(3), "中段 tab3 已在轮廓内 → 可点");
          // 同一 client 点映射回布局 DIP（origin 0）后确实落在对应 tab 矩形内。
          let x_dip = centers[2].0 / sc;
          let y_dip = centers[2].1 / sc;
          assert!(layout.bar.tabs[2].contains(x_dip, y_dip));
          assert_eq!(media_card::panel_hit(&layout, x_dip, y_dip), Some(media_card::PanelHit::Tab(2)));
          // 面板长到接近满宽后 tab0 才进入可见轮廓。
          let late = GlassMask { x: 40.0, y: 0.0, w: 817.0, h: 330.0, radius: 52.0, n: 3.03 };
          assert!(late.hit_dev(centers[0].0, centers[0].1), "后期 tab0 出现后可点");
          // 未命中轮廓的点不能映射为控件命中：t=0 时 pill 420x53 居中 (238.5..658.5) 不含 tab0(≈48)。
          let early = GlassMask { x: 238.0, y: 0.0, w: 421.0, h: 53.0, radius: 17.0, n: 2.1 };
          assert!(!early.hit_dev(centers[0].0, centers[0].1));
      }
  }

#[cfg(test)]
mod hover_cursor_tests {
    use super::*;
    use media_card::{ListHover, PanelHover, PanelHit};

    /// v0.26.15：只有真正的可点列表项显示手型；删除 ×、只读块、空 hover 必须保持箭头。
    #[test]
    fn list_hover_hand_matches_clickable_items() {
        for h in [
            ListHover::Notice(0),
            ListHover::Notice(4),
            ListHover::Tile(0, 0),
            ListHover::Tile(2, 1),
            ListHover::TitleAction,
        ] {
            assert!(hover_wants_hand(PanelHover::None, h), "{h:?} 应为手型");
        }
        for h in [ListHover::None, ListHover::Remove(0), ListHover::Remove(3)] {
            assert!(!hover_wants_hand(PanelHover::None, h), "{h:?} 应保持箭头");
        }
    }

    /// v0.26.15：顶部功能区任意可点项都是手型，并且顶部 + 列表组合时不漏判/不误判。
    #[test]
    fn bar_hover_hand_covers_all_panel_hits_and_combines_with_list() {
        let bar_hovers = [
            PanelHover::Reset,
            PanelHover::Settings,
            PanelHover::Tab(0),
            PanelHover::Tab(3),
            PanelHover::More,
        ];
        for b in bar_hovers {
            for h in [
                ListHover::None,
                ListHover::Remove(0),
                ListHover::Notice(0),
                ListHover::Tile(0, 1),
                ListHover::TitleAction,
            ] {
                assert!(hover_wants_hand(b, h), "{b:?} + {h:?} 应为手型");
            }
        }
        assert_eq!(PanelHover::None, PanelHover::None);
        assert!(!hover_wants_hand(PanelHover::None, ListHover::None));
        assert!(hover_wants_hand(PanelHover::None, ListHover::TitleAction));
        // 编译期确认 PanelHit 与 PanelHover 都仍存在（防止枚举改名后测试悄悄漏覆盖）。
        let _ = PanelHit::Reset;
    }
}
