//! v0.4 媒体控制数据层：Windows **SMTC**（GlobalSystemMediaTransportControlsSessionManager）。
//!
//! 只读系统当前媒体会话（标题/艺术家/专辑/播放状态/进度/封面）+ 播放控制（暂停/上下一首/进度跳转），
//! 供灵动岛内容层使用；**本模块不做渲染**（卡片 UI 由 `main.rs` + `text.rs` 接）。
//!
//! # 探针结论（真实应用实测，见 `verify/v040-media2/PROBE.md`）
//! - `windows 0.61` 需要 `Media_Control`（+ 传递 `Foundation`）与 `Storage_Streams`（封面）feature；
//! - 不需要显式 COM 初始化：`windows-core` 在 `CO_E_NOTINITIALIZED` 时自动 `CoIncrementMTAUsage()`；
//! - manager 首次 `RequestAsync()` 约 15ms（只做一次），之后轮询单次约 0.3–1.2ms；
//! - 无会话是常态 → `available=false`，上层回落时间/电量；
//! - 没有封面时 `Thumbnail()` 返回 `Err` 但 HRESULT 是 S_OK（null 对象）→ 只能用 `is_ok()` 判断；
//! - **真实应用（Apple Music / Edge）封面可读**：
//!   Apple Music 800×800 JPEG 252KB（open 2.5ms / read 0.5ms）、Edge PNG 8.4KB（open 0.2ms）；
//!   换歌那一拍封面就已经是新曲的（100ms 粒度无空档）；
//! - **PowerShell 读到的 `Size=0` 是投影假象**（`IRandomAccessStreamWithContentType.Size` 投影不可靠），
//!   不能用它判定封面有无；判定一律走本模块的 Rust/WinRT 路径；
//! - **阻塞 `.get()` 会把 UI 线程卡死**：用户实例（v0.4.0）在换歌取封面时 `IsHungAppWindow=true`、
//!   日志停在 `media session …` 之后（v0.4.2 实测）。因此本模块 **所有 WinRT 异步等待都带超时 + Cancel**，
//!   封面读取（含重试 + 图标兜底）跑在**独立工作线程**，UI 线程只 `try_take`。
//!
//! # 设计约定
//! - 懒初始化 manager，失败按 2s/4s/8s/16s 退避重试，不阻塞/不刷屏；
//! - 会话选择 `playing > 有封面 > GetCurrentSession（OS 当前会话）> 上次 playing 的 app_id`；
//! - 变化检测：字符串（标题/艺术家/状态…）变化才更新；**播放中进度每轮回报**（500ms 粒度）；
//! - 封面：`request_thumbnail`（非阻塞发请求）+ `try_take_thumbnail`（每轮取结果，不阻塞）
//!   （新的非阻塞接口，`main.rs` 后续切换）；同一 track 成功/失败都缓存，失败还会回退应用图标；
//! - 封面读取不在轮询路径上，只在换歌/首次出现时由 UI 显式请求（收起态是否请求由 `main.rs` 决定）。
//!
//! # 封面工作线程
//! `media.rs` 自管一个后台线程（`mland-cover`），持有一条「**同一时刻最多 1 个任务，新任务覆盖旧任务**」
//! 的待取队列：
//! 1. UI 调 `request_thumbnail(key, app_id)` → 塞任务、立即返回（不阻塞）；
//! 2. 工作线程用自己的 SMTC manager 按 AUMID 找会话，读 `Thumbnail` → `OpenReadAsync` → bytes；
//!    前 5s 内每 500ms 重试（≤10 次），单次 WinRT 操作 ≤1.2s 且超时即 `Cancel()`；
//! 3. SMTC 无封面 → AUMID → 64×64 应用图标 → 合成 `#F0F0F0` 浅色圆角底（黑图标在深色卡片也可见）
//!    → 纯 Rust 最小 PNG 编码（不新增依赖、不改 Cargo.toml）；
//! 4. 结果经 channel 回传，UI 用 `try_take_thumbnail(key)` 取（`None` = 还在取）。
//!
//! 四态日志（限频）：`cover fetch start` / `cover fetch ok` / `cover fetch failed` / `cover fetch timeout`。

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows::core::{Interface, PCWSTR};
use windows::Foundation::TimeSpan;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession as Session,
    GlobalSystemMediaTransportControlsSessionManager as Manager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus as WinPlaybackStatus,
};
use windows::Storage::Streams::{DataReader, IInputStream};
use windows::Win32::Foundation::{SIZE, WIN32_ERROR};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, DIB_RGB_COLORS, DIBSECTION, HGDIOBJ,
};
use windows::Win32::System::Com::{
    CoIncrementMTAUsage, CoInitializeEx, IBindCtx, COINIT_MULTITHREADED,
};
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, REG_VALUE_TYPE, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_RESIZETOFIT,
};

/// 封面字节上限（防御异常播放器；正常封面 5–300KB）。
const K_THUMB_MAX_BYTES: u64 = 4 * 1024 * 1024;
/// manager 初始化失败退避：2s、4s、8s、16s（封顶 16s；进程生命周期内最多重试到成功）。
const K_INIT_BACKOFF_BASE_MS: u64 = 2_000;
/// 轮询里读 MediaProperties 的单次上限（UI 线程，超时就当这轮没读到，下轮再试）。
const K_POLL_OP_TIMEOUT_MS: u64 = 120;
/// manager 首次 `RequestAsync` 的等待上限。
const K_INIT_TIMEOUT_MS: u64 = 3_000;
/// 播放控制的等待上限（按钮点击；超时按"播放器不接受"处理）。
const K_CONTROL_TIMEOUT_MS: u64 = 2_000;

/// 工作线程里「取一张封面」的总时限：前 5s 内每 500ms 重试一次。
const K_THUMB_TASK_DEADLINE_MS: u64 = 5_000;
/// 重试间隔。
const K_THUMB_RETRY_MS: u64 = 500;
/// 最多尝试次数。
const K_THUMB_MAX_ATTEMPTS: u32 = 10;
/// 单次 WinRT 操作（props / OpenReadAsync / LoadAsync）的等待上限，超时即 Cancel。
const K_THUMB_OP_TIMEOUT_MS: u64 = 1_200;
/// 「播放器明确没有封面」（`Thumbnail()` 为 null）的等待窗口：短些，尽早回退应用图标。
const K_THUMB_NO_COVER_WINDOW_MS: u64 = 1_200;
/// 应用图标边长（px）。
const K_ICON_PX: u32 = 64;
/// 应用图标浅色底（#F0F0F0；黑字形图标在深色卡片上也可见）。
const K_ICON_BG: [u8; 3] = [0xF0, 0xF0, 0xF0];

/// 播放状态三态（SMTC 的 closed/opened/changing 统一归到 Stopped）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum PlayStatus {
    #[default]
    Stopped,
    Playing,
    Paused,
}

impl PlayStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            PlayStatus::Playing => "playing",
            PlayStatus::Paused => "paused",
            PlayStatus::Stopped => "stopped",
        }
    }
}

/// 封面来源（日志 / UI 兜底用）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ThumbSource {
    /// 没有封面（SMTC 没有，应用图标也取不到）。
    #[default]
    None,
    /// SMTC `MediaProperties.Thumbnail` 的原始字节（JPEG/PNG/… 任意 WIC 可解格式）。
    Smtc,
    /// v0.14.2：SMTC 没有封面时，按 标题/歌手/专辑/时长 从网易云搜索匹配到的**专辑封面**（JPEG/PNG）。
    Online,
    /// AUMID → 应用图标（已合成浅色圆角底，PNG）。
    AppIcon,
}

impl ThumbSource {
    pub fn as_str(self) -> &'static str {
        match self {
            ThumbSource::None => "none",
            ThumbSource::Smtc => "smtc",
            ThumbSource::Online => "online",
            ThumbSource::AppIcon => "appicon",
        }
    }

    /// 是否是「真正的专辑封面」（SMTC 缩略图 / 在线匹配专辑封面）；应用图标不算。
    pub fn is_album_art(self) -> bool {
        matches!(self, ThumbSource::Smtc | ThumbSource::Online)
    }
}

/// 封面格式（只按签名探测，不解码；UI 层用 WIC 解）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CoverFormat {
    #[default]
    Unknown,
    Jpeg,
    Png,
    Bmp,
    Webp,
    Gif,
}

impl CoverFormat {
    /// 按文件签名探测格式（不解码）。
    pub fn sniff(bytes: &[u8]) -> CoverFormat {
        if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
            CoverFormat::Jpeg
        } else if bytes.len() >= 8 && &bytes[0..8] == b"\x89PNG\r\n\x1a\n" {
            CoverFormat::Png
        } else if bytes.len() >= 2 && &bytes[0..2] == b"BM" {
            CoverFormat::Bmp
        } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
            CoverFormat::Webp
        } else if bytes.len() >= 6 && (&bytes[0..6] == b"GIF89a" || &bytes[0..6] == b"GIF87a") {
            CoverFormat::Gif
        } else {
            CoverFormat::Unknown
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            CoverFormat::Unknown => "unknown",
            CoverFormat::Jpeg => "jpeg",
            CoverFormat::Png => "png",
            CoverFormat::Bmp => "bmp",
            CoverFormat::Webp => "webp",
            CoverFormat::Gif => "gif",
        }
    }
}

/// 一次封面读取的结果（工作线程 → UI）。
///
/// `bytes = None` = 这张专辑没有可用封面（SMTC 没有，应用图标也取不到）→ UI 画占位封面。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThumbResult {
    pub bytes: Option<Vec<u8>>,
    pub source: ThumbSource,
    pub format: CoverFormat,
    /// 工作线程从开始到出结果用了多少 ms（日志/排查用）。
    pub elapsed_ms: u64,
}

impl ThumbResult {
    /// 「没有封面」的结果。
    pub fn none() -> Self {
        ThumbResult { bytes: None, source: ThumbSource::None, format: CoverFormat::Unknown, elapsed_ms: 0 }
    }
}

/// 一次轮询得到的媒体状态快照。`available=false` 表示当前无会话/不可用（其余字段为空）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaState {
    pub available: bool,
    /// SMTC `SourceAppUserModelId`（如 `Spotify.exe`、`chrome.exe`、打包应用 AUMID）。
    pub app_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub status: PlayStatus,
    pub position_ms: u64,
    pub duration_ms: u64,
    /// 是否有封面（`Thumbnail()` 是 null 对象时 SMTC 返回 Err 但 HRESULT=S_OK）。
    pub has_thumbnail: bool,
    /// 封面来源（上一次已解析的结果；未解析时按 `has_thumbnail` 推断）。
    pub thumb_source: ThumbSource,
}

impl MediaState {
    /// 不可用态（无会话 / manager 拿不到）。
    pub fn unavailable() -> Self {
        MediaState {
            available: false,
            app_id: String::new(),
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            status: PlayStatus::Stopped,
            position_ms: 0,
            duration_ms: 0,
            has_thumbnail: false,
            thumb_source: ThumbSource::None,
        }
    }

    /// 卡片 UI 取封面时的缓存 key（三字段任一变化 = 换歌/换来源）。
    /// 卡片/胶囊 UI 任务用（`request_thumbnail(...)`）；v0.14.2 起把 **artist** 也纳入键：
    /// 同名歌曲/空专辑（如单曲、翻唱）不会因 `app+title+album` 相同而命中错误封面缓存。
    pub fn track_key(&self) -> String {
        format!(
            "{}\u{1}{}\u{1}{}\u{1}{}",
            self.app_id, self.title, self.artist, self.album
        )
    }
}

/// 「结构变化」= 需要重绘/重打日志的字段变化；**进度（position）不算结构变化**（播放中每轮都会变）。
/// 纯函数，便于单测。
pub fn structural_changed(prev: &MediaState, next: &MediaState) -> bool {
    prev.available != next.available
        || prev.app_id != next.app_id
        || prev.title != next.title
        || prev.artist != next.artist
        || prev.album != next.album
        || prev.status != next.status
        || prev.duration_ms != next.duration_ms
        || prev.has_thumbnail != next.has_thumbnail
        || prev.thumb_source != next.thumb_source
}

/// 这一轮要不要上报给上层：
/// - 首次 / 结构变化 → 报；
/// - 否则播放中、仅仅进度前进 → 也报（卡片进度条要 500ms 粒度）；暂停/停止时进度不变则不报。
/// 纯函数，便于单测。
fn should_report(prev: Option<&MediaState>, next: &MediaState) -> bool {
    match prev {
        None => true,
        Some(prev) => {
            structural_changed(prev, next)
                || (next.available
                    && next.status == PlayStatus::Playing
                    && prev.position_ms != next.position_ms)
        }
    }
}

/// SMTC 原始状态 → 三态。
fn map_status(s: WinPlaybackStatus) -> PlayStatus {
    if s == WinPlaybackStatus::Playing {
        PlayStatus::Playing
    } else if s == WinPlaybackStatus::Paused {
        PlayStatus::Paused
    } else {
        PlayStatus::Stopped
    }
}

/// `TimeSpan`（100ns 单位）→ 毫秒（负数/异常按 0 处理）。
fn ms_from(t: TimeSpan) -> u64 {
    (t.Duration.max(0) as u64) / 10_000
}

// ------------------------------------------------------------------ 异步等待（超时 + Cancel）

/// 等待 WinRT 异步操作的结果：**任何情况都不会无限阻塞**。
///
/// - 完成 → `Ok(结果)`；
/// - 超过 `timeout_ms` → `Cancel()` 后返回 `Err(Timeout)`；
/// - 操作本身失败/被取消 → 对应错误。
///
/// 为什么用宏而不是函数：`windows 0.61` 把异步类型挪到了 `windows-future` crate，
/// `windows::Foundation` 里既没有 `IAsyncOperation` 也没有 `AsyncStatus`（要命名的就得改 Cargo.toml）。
/// 宏在调用点对**推断出来的具体类型**调 `Status()/GetResults()/Cancel()`，不需要写类型名，
/// 也不用新增依赖。`AsyncStatus` 的常量值直接按 WinRT 定义比较：0=Started 1=Completed 2=Canceled 3=Error。
///
/// 实现是「轮询 + 1ms 睡眠」，不阻塞在 `IAsyncOperation::get()` 上——
/// 后者没有超时，已经在真实用户机器上把 UI 线程卡死过一次（见模块文档）。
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

// ------------------------------------------------------------------ 会话选择（纯逻辑）

/// 会话候选（选择逻辑只依赖前 5 个字段；标题等是选中后要用的完整快照）。
#[derive(Clone, Debug)]
struct Candidate {
    source_app: String,
    status: PlayStatus,
    has_thumbnail: bool,
    /// 是否是 `manager.GetCurrentSession()` 指到的会话（OS 认定的"最近活跃"）。
    is_current: bool,
    /// `GetSessions()` 里的顺序（兜底 tie-break：靠前的优先）。
    order: usize,
    title: String,
    artist: String,
    album: String,
    position_ms: u64,
    duration_ms: u64,
}

/// 会话选择：**playing > 有封面 > 当前会话 > 上次 playing 的 app > GetSessions 顺序**。
///
/// 说明（探针实测）：`TimelineProperties.LastUpdatedTime` 不可靠（刚播完暂停的会话反而更新），
/// 所以「最近活跃」用 `GetCurrentSession()` + `last_playing_app` 记忆来近似。
/// 纯函数，便于单测。
fn pick_session(cands: &[Candidate], last_playing_app: Option<&str>) -> Option<usize> {
    if cands.is_empty() {
        return None;
    }
    let rank = |c: &Candidate| -> (u8, u8, u8, u8, usize) {
        (
            if c.status == PlayStatus::Playing { 0 } else { 1 },
            if c.has_thumbnail { 0 } else { 1 },
            if c.is_current { 0 } else { 1 },
            if last_playing_app == Some(c.source_app.as_str()) { 0 } else { 1 },
            c.order, // 兜底：GetSessions 顺序靠前的优先
        )
    };
    (0..cands.len()).min_by_key(|&i| rank(&cands[i]))
}

/// 封面缓存策略：返回 `true` 表示需要真的去读一次（key 不同），`false` 表示命中缓存
/// （**失败/无封面也要缓存**，避免同一首歌每轮重试）。纯函数，便于单测。
#[cfg_attr(not(test), allow(dead_code))]
fn thumb_cache_miss(cache: &Option<(String, ThumbResult)>, track_key: &str) -> bool {
    match cache {
        Some((cached_key, _)) => cached_key != track_key,
        None => true,
    }
}

/// 重试判断（纯函数，便于单测）：还没到次数上限、也还没到 5s 总时限。
fn should_retry(attempt: u32, elapsed_ms: u64) -> bool {
    attempt < K_THUMB_MAX_ATTEMPTS && elapsed_ms < K_THUMB_TASK_DEADLINE_MS
}

/// 下一次重试前睡多久：500ms，但不超过剩余总时限。
fn retry_sleep_ms(elapsed_ms: u64) -> u64 {
    let remaining = K_THUMB_TASK_DEADLINE_MS.saturating_sub(elapsed_ms);
    K_THUMB_RETRY_MS.min(remaining)
}

/// track key 拆回 `(app, title, artist, album)`（v0.14.2 起含 artist；兼容旧 3 段 `app/title/album`）。
fn key_fields(key: &str) -> (&str, &str, &str, &str) {
    let mut it = key.split('\u{1}');
    let app = it.next().unwrap_or("");
    let title = it.next().unwrap_or("");
    let third = it.next().unwrap_or("");
    match it.next() {
        Some(album) => (app, title, third, album),
        None => (app, title, "", third),
    }
}

// ------------------------------------------------------------------ 封面工作线程

/// 一次取封面任务（UI → 工作线程）。
#[derive(Clone, Debug)]
struct CoverJob {
    key: String,
    app_id: String,
    /// v0.14.2：用于在「同 app 多会话」里精确匹配目标会话的属性（来自同一份 SMTC props）。
    title: String,
    artist: String,
    album: String,
    duration_ms: u64,
    seq: u64,
}

/// 会话属性是否就是任务要的那一首（同 app 多标签/多窗口时按 标题/歌手/专辑 精确匹配）。
///
/// job 与目标会话的 props 来自同一次 SMTC 读取，正常逐字段相等；任一方缺失的字段视为通配。
/// 这样同一 app 的其它会话（不同歌/不同专辑）会被跳过，而不会像旧实现那样「首个同 app 不符就判无封面」。
fn cover_job_meta_matches(job: &CoverJob, title: &str, artist: &str, album: &str) -> bool {
    let title_ok = job.title.is_empty() || title == job.title;
    let artist_ok = job.artist.is_empty() || artist.is_empty() || artist == job.artist;
    let album_ok = job.album.is_empty() || album.is_empty() || album == job.album;
    title_ok && artist_ok && album_ok
}

#[derive(Default)]
struct CoverShared {
    /// 待取任务（同一时刻最多 1 个；新任务直接覆盖旧的）。
    pending: Option<CoverJob>,
    stop: bool,
}

/// 工作线程句柄：任务队列 + 结果通道（UI 线程持有）。
struct CoverWorker {
    shared: Arc<(Mutex<CoverShared>, Condvar)>,
    rx: Receiver<ThumbDelivery>,
}

/// 工作线程 → UI 的结果投递。
#[derive(Clone, Debug)]
struct ThumbDelivery {
    key: String,
    seq: u64,
    result: ThumbResult,
}

/// SMTC 一侧读到的一次封面原始字节。
struct RawCover {
    bytes: Vec<u8>,
    format: CoverFormat,
    content_type: String,
}

/// 启动封面工作线程（懒启动；进程退出时线程随进程结束，不 join 以免拖住退出）。
fn spawn_cover_worker() -> Option<CoverWorker> {
    let shared = Arc::new((Mutex::new(CoverShared::default()), Condvar::new()));
    let (tx, rx) = std::sync::mpsc::channel::<ThumbDelivery>();
    let shared_worker = Arc::clone(&shared);
    let spawned = thread::Builder::new()
        .name("mland-cover".to_string())
        .spawn(move || run_cover_worker(shared_worker, tx));
    match spawned {
        Ok(_) => Some(CoverWorker { shared, rx }),
        Err(e) => {
            // 启动失败：worker 不存在，请求会一直 pending（UI 画占位封面）；标记后不再反复尝试。
            crate::logline!("cover worker spawn failed: {e}");
            None
        }
    }
}

fn lock_shared(shared: &Arc<(Mutex<CoverShared>, Condvar)>) -> std::sync::MutexGuard<'_, CoverShared> {
    let (lock, _) = &**shared;
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

/// 任务是否已经过期（被新任务覆盖 / 要求退出）。重试循环每次检查，避免白读旧歌。
fn job_is_stale(shared: &Arc<(Mutex<CoverShared>, Condvar)>, job: &CoverJob) -> bool {
    let g = lock_shared(shared);
    g.stop || g.pending.as_ref().map_or(false, |p| p.seq != job.seq)
}

fn run_cover_worker(shared: Arc<(Mutex<CoverShared>, Condvar)>, tx: Sender<ThumbDelivery>) {
    ensure_com_mta();
    let mut mgr: Option<Manager> = None;
    let mut icons: HashMap<String, Option<Vec<u8>>> = HashMap::new();
    loop {
        let job = {
            let (lock, cv) = &*shared;
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            while g.pending.is_none() && !g.stop {
                g = cv.wait(g).unwrap_or_else(|e| e.into_inner());
            }
            if g.stop {
                return;
            }
            g.pending.take()
        };
        let Some(job) = job else { continue };
        let result = fetch_cover(&mut mgr, &job, &shared, &mut icons);
        if tx.send(ThumbDelivery { key: job.key, seq: job.seq, result }).is_err() {
            return; // UI 已经走了
        }
    }
}

/// 在线封面结果 → `ThumbResult`（成功：`ThumbSource::Online` + 日志；失败：写限频日志后 None 继续兜底）。
fn online_cover_result(
    job: &CoverJob,
    t0: Instant,
    attempt: u32,
    source: &'static str,
    res: Result<Vec<u8>, String>,
) -> Option<ThumbResult> {
    match res {
        Ok(bytes) if !bytes.is_empty() => {
            let elapsed_ms = t0.elapsed().as_millis() as u64;
            let format = CoverFormat::sniff(&bytes);
            crate::logline!(
                "cover fetch ok source={} app={} format={} bytes={} attempts={} elapsed_ms={} title='{}' artist='{}'",
                source,
                job.app_id,
                format.as_str(),
                bytes.len(),
                attempt,
                elapsed_ms,
                job.title,
                job.artist
            );
            Some(ThumbResult {
                bytes: Some(bytes),
                source: ThumbSource::Online,
                format,
                elapsed_ms,
            })
        }
        Ok(_) => None,
        Err(why) => {
            crate::logline!(
                "cover online({}) unavailable app={} title='{}' reason='{}'",
                source,
                job.app_id,
                job.title,
                why
            );
            None
        }
    }
}

/// 工作线程主流程：SMTC 封面（5s / 500ms 重试）→ 网易云在线匹配专辑封面（v0.14.2）→ 应用图标兜底。
fn fetch_cover(
    mgr: &mut Option<Manager>,
    job: &CoverJob,
    shared: &Arc<(Mutex<CoverShared>, Condvar)>,
    icons: &mut HashMap<String, Option<Vec<u8>>>,
) -> ThumbResult {
    let t0 = Instant::now();
    let (_, key_title, _, _) = key_fields(&job.key);
    crate::logline!(
        "cover fetch start app={} title_len={} key_len={}",
        job.app_id,
        key_title.len(),
        job.key.len()
    );

    let mut attempt = 0u32;
    let mut last_reason: &'static str;
    let mut no_cover_since: Option<Instant> = None;
    let mut timeouts = 0u32;
    loop {
        if job_is_stale(shared, job) {
            crate::logline!("cover fetch abort stale app={} elapsed_ms={}", job.app_id, t0.elapsed().as_millis() as u64);
            return ThumbResult::none();
        }
        if !should_retry(attempt, t0.elapsed().as_millis() as u64) {
            last_reason = if attempt >= K_THUMB_MAX_ATTEMPTS { "attempts" } else { "deadline" };
            break;
        }
        attempt += 1;
        let remaining = K_THUMB_TASK_DEADLINE_MS.saturating_sub(t0.elapsed().as_millis() as u64);
        if remaining == 0 {
            last_reason = "deadline";
            break;
        }
        let op_timeout = remaining.min(K_THUMB_OP_TIMEOUT_MS);
        match read_cover_once(mgr, job, op_timeout) {
            Ok(Some(raw)) => {
                let elapsed_ms = t0.elapsed().as_millis() as u64;
                crate::logline!(
                    "cover fetch ok source=smtc app={} format={} bytes={} attempts={} elapsed_ms={} type='{}'",
                    job.app_id,
                    raw.format.as_str(),
                    raw.bytes.len(),
                    attempt,
                    elapsed_ms,
                    raw.content_type
                );
                return ThumbResult {
                    bytes: Some(raw.bytes),
                    source: ThumbSource::Smtc,
                    format: raw.format,
                    elapsed_ms,
                };
            }
            Ok(None) => {
                last_reason = "no-cover";
                let now = Instant::now();
                let since = *no_cover_since.get_or_insert(now);
                if now.duration_since(since).as_millis() >= K_THUMB_NO_COVER_WINDOW_MS as u128 {
                    break;
                }
            }
            Err(OpWaitErr::Timeout) => {
                timeouts += 1;
                last_reason = "timeout";
                // 限频：每次任务最多记首尾两个超时，避免 10 次刷屏。
                if timeouts == 1 || timeouts == K_THUMB_MAX_ATTEMPTS {
                    crate::logline!(
                        "cover fetch timeout attempt={} app={} op_timeout_ms={} elapsed_ms={}",
                        attempt,
                        job.app_id,
                        op_timeout,
                        t0.elapsed().as_millis() as u64
                    );
                }
            }
            Err(_) => last_reason = "error",
        }
        let sleep_ms = retry_sleep_ms(t0.elapsed().as_millis() as u64);
        if sleep_ms == 0 || !should_retry(attempt, t0.elapsed().as_millis() as u64) {
            break;
        }
        thread::sleep(Duration::from_millis(sleep_ms));
    }

    // 任务已被新歌覆盖 → 不再花时间取图标。
    if job_is_stale(shared, job) {
        crate::logline!("cover fetch abort stale-before-icon app={}", job.app_id);
        return ThumbResult::none();
    }

    // v0.14.2：SMTC 没给封面（或播放器只给 null 缩略图）→ 按 标题/歌手/专辑/时长 去网易云匹配**专辑封面**。
    // 避免把「应用图标」当成专辑封面显示；匹配不到/网络失败再回退应用图标（展开卡片用；胶囊只认真正专辑封面）。
    if !job.title.is_empty() {
        let r = online_cover_result(
            job,
            t0,
            attempt,
            "netease",
            crate::netease_lyrics::fetch_cover(
                &job.title,
                &job.artist,
                &job.album,
                job.duration_ms,
                4_600,
            ),
        );
        if let Some(t) = r {
            return t;
        }
        if job_is_stale(shared, job) {
            crate::logline!("cover fetch abort stale-after-online app={}", job.app_id);
            return ThumbResult::none();
        }
    }

    // 回退：AUMID → 应用图标（合成浅色圆角底 + PNG）。同一 app 只取一次。
    let icon = fetch_app_icon_png(&job.app_id, icons);
    let elapsed_ms = t0.elapsed().as_millis() as u64;
    match icon {
        Some(png) => {
            crate::logline!(
                "cover fetch ok source=appicon app={} format=png bytes={} attempts={} elapsed_ms={} smtc_reason={}",
                job.app_id,
                png.len(),
                attempt,
                elapsed_ms,
                last_reason
            );
            ThumbResult { bytes: Some(png), source: ThumbSource::AppIcon, format: CoverFormat::Png, elapsed_ms }
        }
        None => {
            crate::logline!(
                "cover fetch failed app={} reason={} attempts={} timeouts={} elapsed_ms={}",
                job.app_id,
                last_reason,
                attempt,
                timeouts,
                elapsed_ms
            );
            ThumbResult { bytes: None, source: ThumbSource::None, format: CoverFormat::Unknown, elapsed_ms }
        }
    }
}

/// 读一次 SMTC 封面（工作线程内）。
///
/// - `Ok(Some(..))`：拿到字节；
/// - `Ok(None)`：明确没有封面（无会话 / `Thumbnail()` 为 null / size=0 / 标题还不是这首）；
/// - `Err(Timeout)`：某一步 WinRT 操作超时（已 Cancel）。
fn read_cover_once(
    mgr: &mut Option<Manager>,
    job: &CoverJob,
    timeout_ms: u64,
) -> Result<Option<RawCover>, OpWaitErr> {
    let manager = ensure_worker_manager(mgr, timeout_ms)?;
    let sessions = manager.GetSessions().map_err(|_| OpWaitErr::Failed)?;
    let n = sessions.Size().unwrap_or(0);
    if n == 0 {
        return Ok(None);
    }
    for i in 0..n {
        let Ok(s) = sessions.GetAt(i) else { continue };
        let app = s.SourceAppUserModelId().map(|h| h.to_string_lossy()).unwrap_or_default();
        let app_matches = job.app_id.is_empty() || app == job.app_id;
        // v0.14.2：同 app 多会话（浏览器多标签/多窗口）时必须逐个看；只有「全系统仅 1 个会话」时
        // 才允许 AUMID 对不上（少数播放器会临时改 AUMID）的兜底。
        if !app_matches && n != 1 {
            continue;
        }
        let props_op = s.TryGetMediaPropertiesAsync().map_err(|_| OpWaitErr::Failed)?;
        let props = wait_op!(props_op, timeout_ms)?;
        let title = props.Title().map(|h| h.to_string_lossy()).unwrap_or_default();
        let artist = props.Artist().map(|h| h.to_string_lossy()).unwrap_or_default();
        let album = props.AlbumTitle().map(|h| h.to_string_lossy()).unwrap_or_default();
        // 只认「就是这一首」的会话（标题/歌手/专辑与 UI key 同源；缺失字段通配）。
        // 不匹配 = 这是同 app 的另一个会话（另一个标签/窗口），跳过继续找；旧实现在这里直接
        // `return Ok(None)` → 多会话时拿不到封面 → 退化成应用图标（错误封面的根因）。
        if !cover_job_meta_matches(job, &title, &artist, &album) {
            continue;
        }
        let thumb = match props.Thumbnail() {
            Ok(t) => t,
            Err(_) => return Ok(None), // null 对象（应用没有提供封面）
        };
        let open_op = thumb.OpenReadAsync().map_err(|_| OpWaitErr::Failed)?;
        let stream = wait_op!(open_op, timeout_ms)?;
        let content_type = stream.ContentType().map(|h| h.to_string_lossy()).unwrap_or_default();
        let size = stream.Size().unwrap_or(0);
        if size == 0 || size > K_THUMB_MAX_BYTES {
            return Ok(None);
        }
        let input: IInputStream = stream.cast().map_err(|_| OpWaitErr::Failed)?;
        let reader = DataReader::CreateDataReader(&input).map_err(|_| OpWaitErr::Failed)?;
        let load_op = reader.LoadAsync(size as u32).map_err(|_| OpWaitErr::Failed)?;
        let loaded = wait_op!(load_op, timeout_ms)?;
        if loaded == 0 {
            return Ok(None);
        }
        let mut buf = vec![0u8; loaded as usize];
        reader.ReadBytes(&mut buf).map_err(|_| OpWaitErr::Failed)?;
        let format = CoverFormat::sniff(&buf);
        return Ok(Some(RawCover { bytes: buf, format, content_type }));
    }
    Ok(None)
}

/// 工作线程里的 manager（懒初始化；失败下次任务再试）。
fn ensure_worker_manager(mgr: &mut Option<Manager>, timeout_ms: u64) -> Result<Manager, OpWaitErr> {
    if let Some(m) = mgr {
        return Ok(m.clone());
    }
    let request = Manager::RequestAsync().map_err(|_| OpWaitErr::Failed)?;
    let m = wait_op!(request, timeout_ms.max(200))?;
    *mgr = Some(m.clone());
    Ok(m)
}

// ------------------------------------------------------------------ AUMID → 应用图标

/// 保证本线程在 MTA（WIC / Shell 的 `CoCreateInstance` 需要）。
fn ensure_com_mta() {
    unsafe {
        if CoIncrementMTAUsage().is_err() {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
    }
}

/// AUMID 的候选解析名（顺序即优先级）：
/// 1. `shell:AppsFolder\<AUMID>`（打包应用 / 有开始菜单快捷方式的桌面应用）；
/// 2. AUMID 本身（少数播放器给的就是 exe 全路径 / shell: 路径）；
/// 3. 裸 exe 名（`Spotify.exe`）→ 注册表 `App Paths\<exe>` 解析出全路径（见 [`app_paths_exe`]）。
/// 纯函数，便于单测（注册表查询发生在 [`app_paths_exe`] 里）。
fn icon_candidates(app_id: &str) -> Vec<String> {
    let mut v = Vec::with_capacity(3);
    if app_id.is_empty() {
        return v;
    }
    v.push(format!("shell:AppsFolder\\{app_id}"));
    v.push(app_id.to_string());
    if !app_id.contains('\\') && !app_id.contains(':') && app_id.to_ascii_lowercase().ends_with(".exe") {
        if let Some(exe) = app_paths_exe(app_id) {
            v.push(exe);
        }
    }
    v
}

/// 从注册表 `App Paths\<exe>` 解析 exe 全路径（HKCU → HKLM → HKLM\WOW6432Node）。
///
/// SMTC 的桌面应用 AUMID 常常是裸 exe 名（如 `Spotify.exe`），`shell:AppsFolder` 解析不到，
/// 必须靠这条回退（本机 `wmplayer.exe` 已实测）。
fn app_paths_exe(exe: &str) -> Option<String> {
    const SUFFIX: &str = "Microsoft\\Windows\\CurrentVersion\\App Paths\\";
    let subs = [
        (HKEY_CURRENT_USER, format!("Software\\{SUFFIX}{exe}")),
        (HKEY_LOCAL_MACHINE, format!("Software\\{SUFFIX}{exe}")),
        (HKEY_LOCAL_MACHINE, format!("Software\\WOW6432Node\\{SUFFIX}{exe}")),
    ];
    for (root, sub) in subs {
        if let Some(value) = reg_default_string(root, &sub) {
            let cleaned = value.trim().trim_matches('"').trim().to_string();
            if !cleaned.is_empty() {
                return Some(cleaned);
            }
        }
    }
    None
}

/// 读注册表某个 key 的默认值（REG_SZ）。
fn reg_default_string(root: HKEY, subkey: &str) -> Option<String> {
    let sub: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
    let mut buf = [0u16; 1024];
    let mut size = (buf.len() * std::mem::size_of::<u16>()) as u32;
    let mut kind = REG_VALUE_TYPE::default();
    let rc = unsafe {
        RegGetValueW(
            root,
            PCWSTR(sub.as_ptr()),
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            Some(&mut kind),
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut size),
        )
    };
    if rc != WIN32_ERROR(0) {
        return None;
    }
    let chars = (size as usize / std::mem::size_of::<u16>()).saturating_sub(1).min(buf.len());
    if chars == 0 {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..chars]))
}

/// 取应用图标并编码成 PNG（带 per-app 缓存）。工作线程调用。
fn fetch_app_icon_png(app_id: &str, icons: &mut HashMap<String, Option<Vec<u8>>>) -> Option<Vec<u8>> {
    if let Some(cached) = icons.get(app_id) {
        return cached.clone();
    }
    let png = resolve_icon_rgba(app_id).map(|(w, h, rgba)| {
        let tile = compose_icon_tile(w, h, &rgba, K_ICON_PX);
        encode_png_rgba(K_ICON_PX, K_ICON_PX, &tile)
    });
    icons.insert(app_id.to_string(), png.clone());
    png
}

/// AUMID → 64×64 RGBA 应用图标（透明底）。
fn resolve_icon_rgba(app_id: &str) -> Option<(u32, u32, Vec<u8>)> {
    ensure_com_mta();
    for name in icon_candidates(app_id) {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        let item: windows::core::Result<IShellItemImageFactory> = unsafe {
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>)
        };
        let Ok(item) = item else { continue };
        let hbm = unsafe {
            item.GetImage(
                SIZE { cx: K_ICON_PX as i32, cy: K_ICON_PX as i32 },
                // 注意：不能用 SIIGBF_ICONONLY —— 对打包应用（Apple Music）会返回「通用文件」图标；
                // 不带 ICONONLY 才是真正的应用图标（MSEdge 两种 flag 结果一致）。
                SIIGBF_RESIZETOFIT,
            )
        };
        let Ok(hbm) = hbm else { continue };
        let rgba = hbitmap_to_rgba(hbm);
        unsafe {
            let _ = DeleteObject(HGDIOBJ(hbm.0));
        }
        if let Some(img) = rgba {
            return Some(img);
        }
    }
    None
}

/// HBITMAP（shell 图标）→ RGBA8（行 0 = 顶行）。优先 DIBSECTION.bmBits，退回 GetDIBits。
fn hbitmap_to_rgba(hbm: windows::Win32::Graphics::Gdi::HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    unsafe {
        let mut ds: DIBSECTION = std::mem::zeroed();
        let got = GetObjectW(
            hbm.into(),
            std::mem::size_of::<DIBSECTION>() as i32,
            Some(&mut ds as *mut _ as *mut _),
        );
        if got as usize == std::mem::size_of::<DIBSECTION>() {
            let (w, h, top_down, bpp) =
                (ds.dsBm.bmWidth, ds.dsBm.bmHeight, ds.dsBm.bmHeight < 0, ds.dsBm.bmBitsPixel);
            if !ds.dsBm.bmBits.is_null() && w > 0 && h != 0 && (bpp == 32 || bpp == 24) {
                let w = w as u32;
                let h = h.unsigned_abs();
                let stride = ds.dsBm.bmWidthBytes as usize;
                let src = ds.dsBm.bmBits as *const u8;
                let mut out = vec![0u8; (w * h * 4) as usize];
                for y in 0..h as usize {
                    let sy = if top_down { y } else { h as usize - 1 - y };
                    for x in 0..w as usize {
                        let s = sy * stride + x * (bpp as usize / 8);
                        let d = (y * w as usize + x) * 4;
                        out[d] = *src.add(s + 2);
                        out[d + 1] = *src.add(s + 1);
                        out[d + 2] = *src.add(s);
                        out[d + 3] = if bpp == 32 { *src.add(s + 3) } else { 255 };
                    }
                }
                return Some((w, h, out));
            }
        }
        // 普通 DDB：GetDIBits 拷一份 BGRA（顶行在前），再转 RGBA。
        let hdc = CreateCompatibleDC(None);
        if hdc.is_invalid() {
            return None;
        }
        let mut obj: BITMAP = std::mem::zeroed();
        if GetObjectW(
            hbm.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut obj as *mut _ as *mut _),
        ) == 0
        {
            let _ = DeleteDC(hdc);
            return None;
        }
        let (w, h) = (obj.bmWidth.max(0) as u32, obj.bmHeight.unsigned_abs());
        if w == 0 || h == 0 {
            let _ = DeleteDC(hdc);
            return None;
        }
        let mut bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: 0, // BI_RGB
                ..Default::default()
            },
            ..Default::default()
        };
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let lines = GetDIBits(
            hdc,
            hbm,
            0,
            h,
            Some(buf.as_mut_ptr() as *mut _),
            &mut bmi,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(hdc);
        if lines == 0 {
            return None;
        }
        for px in buf.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        Some((w, h, buf))
    }
}

/// 把图标（透明底）合成到 `#F0F0F0` 浅色底、裁成正方形、最近邻缩放到 `tile×tile`。
///
/// 结果全不透明：黑字形图标在深色卡片上也可见；彩色图标（Edge）放浅底同样清楚。
/// 圆角由 UI 层的 `decode_cover` 统一烘焙，这里只负责底色/缩放/混合（纯函数，便于单测）。
fn compose_icon_tile(w: u32, h: u32, rgba: &[u8], tile: u32) -> Vec<u8> {
    let mut out = vec![0u8; (tile as usize) * (tile as usize) * 4];
    for px in out.chunks_exact_mut(4) {
        px[0] = K_ICON_BG[0];
        px[1] = K_ICON_BG[1];
        px[2] = K_ICON_BG[2];
        px[3] = 255;
    }
    if w == 0 || h == 0 || tile == 0 || rgba.len() < (w as usize * h as usize * 4) {
        return out;
    }
    let side = w.min(h);
    let ox = (w - side) / 2;
    let oy = (h - side) / 2;
    for y in 0..tile as usize {
        let sy = (y as u64 * side as u64 / tile as u64) as u32 + oy;
        for x in 0..tile as usize {
            let sx = (x as u64 * side as u64 / tile as u64) as u32 + ox;
            let i = ((sy as usize * w as usize) + sx as usize) * 4;
            let a = rgba[i + 3] as f32 / 255.0;
            if a <= 0.0 {
                continue;
            }
            let d = (y * tile as usize + x) * 4;
            for c in 0..3 {
                let src = rgba[i + c] as f32;
                let base = out[d + c] as f32;
                out[d + c] = (src * a + base * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

// ------------------------------------------------------------------ 最小 PNG 编码（无依赖）

/// RGBA8 → PNG 字节（IHDR/IDAT/IEND；deflate 用 stored 块，不压缩）。
///
/// 只用于 64×64 应用图标（约 16KB，一次性），不新增依赖、不改 Cargo.toml。
fn encode_png_rgba(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }
    fn adler32(data: &[u8]) -> u32 {
        let (mut a, mut b) = (1u32, 0u32);
        for &x in data {
            a = (a + x as u32) % 65521;
            b = (b + a) % 65521;
        }
        (b << 16) | a
    }
    fn chunk(out: &mut Vec<u8>, ty: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(ty);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }

    let stride = (w as usize) * 4;
    let mut raw = Vec::with_capacity((stride + 1) * h as usize);
    for y in 0..h as usize {
        raw.push(0); // filter type 0
        let start = y * stride;
        let end = start + stride;
        if end <= rgba.len() {
            raw.extend_from_slice(&rgba[start..end]);
        } else {
            raw.extend(std::iter::repeat(0u8).take(stride));
        }
    }
    let mut z = vec![0x78, 0x01]; // zlib header（32K window, no dict）
    let mut off = 0usize;
    while off < raw.len() {
        let n = (raw.len() - off).min(65_535);
        let last = off + n >= raw.len();
        z.push(if last { 1 } else { 0 });
        z.extend_from_slice(&(n as u16).to_le_bytes());
        z.extend_from_slice(&(!(n as u16)).to_le_bytes());
        z.extend_from_slice(&raw[off..off + n]);
        off += n;
    }
    z.extend_from_slice(&adler32(&raw).to_be_bytes());
    let mut out = Vec::with_capacity(z.len() + 64);
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8bit RGBA, deflate, filter0, no interlace
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

// ------------------------------------------------------------------ MediaController

/// SMTC 媒体控制器（只读轮询 + 播放控制 + 封面按需取）。
pub struct MediaController {
    manager: Option<Manager>,
    /// 当前选中的会话（播放控制用；无会话时 None）。
    session: Option<Session>,
    /// 最近一次「已上报」的快照（变化检测基准）。
    last_state: Option<MediaState>,
    /// 上次看到在 playing 的 app_id（会话选择 tie-break 兜底）。
    last_playing_app: Option<String>,
    /// manager 初始化失败后的下次允许重试时刻。
    next_init_try: Option<Instant>,
    /// manager 初始化连续失败次数（退避用）。
    init_fail_count: u32,
    /// 封面缓存：同一 track key 只取一次（成功/失败都存）。
    thumb_cache: Option<(String, ThumbResult)>,
    /// 封面工作线程（懒启动）。
    worker: Option<CoverWorker>,
    /// 已投递任务序号（新任务覆盖旧任务）。
    thumb_seq: u64,
    /// 正在取的任务 `(key, seq)`。
    thumb_inflight: Option<(String, u64)>,
    /// 工作线程启动失败过（不再反复 spawn）。
    worker_failed: bool,
    /// 已解析成功的封面来源（同 track 时回填到 `MediaState.thumb_source`）。
    last_thumb_source: Option<(String, ThumbSource)>,
}

impl Default for MediaController {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for MediaController {
    fn drop(&mut self) {
        // 通知工作线程退出（不 join：线程可能正在一次有界读取里，进程退出会带走它）。
        if let Some(worker) = &self.worker {
            let (lock, cv) = &*worker.shared;
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            g.stop = true;
            g.pending = None;
            drop(g);
            cv.notify_all();
        }
    }
}

impl MediaController {
    pub fn new() -> Self {
        MediaController {
            manager: None,
            session: None,
            last_state: None,
            last_playing_app: None,
            next_init_try: None,
            init_fail_count: 0,
            thumb_cache: None,
            worker: None,
            thumb_seq: 0,
            thumb_inflight: None,
            worker_failed: false,
            last_thumb_source: None,
        }
    }

    /// 轮询一次（**变化才返回新状态**）。
    ///
    /// - 返回 `Some(state)`：首次可用 / 结构变化 / 播放中进度前进 / 会话消失；
    /// - 返回 `None`：没有变化（上层无需重绘）；
    /// - 无会话时**不会**在启动阶段反复返回不可用态（只在 available true→false 时报一次）。
    ///
    /// **所有 WinRT 等待都有超时**（`K_POLL_OP_TIMEOUT_MS`），单轮最坏 ~2×120ms，不会卡死。
    pub fn poll(&mut self) -> Option<MediaState> {
        let prev = self.last_state.clone();
        match self.read_state() {
            Some(next) => {
                let report = should_report(prev.as_ref(), &next);
                let structural = prev.as_ref().map_or(true, |p| structural_changed(p, &next));
                self.last_state = Some(next.clone());
                if !report {
                    return None;
                }
                if structural {
                    crate::logline!(
                        "media session app={} title={} status={} pos={}ms/{}ms thumb={} src={}",
                        next.app_id,
                        if next.title.is_empty() { "-" } else { &next.title },
                        next.status.as_str(),
                        next.position_ms,
                        next.duration_ms,
                        next.has_thumbnail as i32,
                        next.thumb_source.as_str()
                    );
                }
                Some(next)
            }
            None => {
                self.session = None;
                if prev.as_ref().map_or(false, |p| p.available) {
                    let off = MediaState::unavailable();
                    self.last_state = Some(off.clone());
                    crate::logline!("media session gone -> available=false");
                    Some(off)
                } else {
                    None
                }
            }
        }
    }

    /// 懒初始化 manager（失败按 2/4/8/16s 退避）。返回 None 表示「暂不可用」。
    fn ensure_manager(&mut self) -> Option<Manager> {
        if let Some(m) = &self.manager {
            return Some(m.clone());
        }
        if let Some(t) = self.next_init_try {
            if Instant::now() < t {
                return None;
            }
        }
        let result = Manager::RequestAsync()
            .map_err(|_| OpWaitErr::Failed)
            .and_then(|op| wait_op!(op, K_INIT_TIMEOUT_MS));
        match result {
            Ok(m) => {
                self.manager = Some(m.clone());
                let retried = self.init_fail_count;
                self.init_fail_count = 0;
                self.next_init_try = None;
                if retried > 0 {
                    crate::logline!("media manager ready after {} failed attempt(s)", retried);
                } else {
                    crate::logline!("media manager ready (SMTC)");
                }
                Some(m)
            }
            Err(e) => {
                self.init_fail_count = self.init_fail_count.saturating_add(1);
                let shift = self.init_fail_count.min(4).saturating_sub(1);
                let backoff_ms = K_INIT_BACKOFF_BASE_MS << shift;
                self.next_init_try = Some(Instant::now() + Duration::from_millis(backoff_ms));
                let kind = match e {
                    OpWaitErr::Timeout => "timeout",
                    OpWaitErr::Canceled => "canceled",
                    OpWaitErr::Failed => "failed",
                };
                crate::logline!(
                    "media manager init {kind} (attempt {}) -> retry in {}ms",
                    self.init_fail_count,
                    backoff_ms
                );
                None
            }
        }
    }

    /// 读一轮真实状态；None = 无会话/不可用。
    fn read_state(&mut self) -> Option<MediaState> {
        let mgr = self.ensure_manager()?;
        let sessions = mgr.GetSessions().ok()?;
        let n = sessions.Size().unwrap_or(0);
        if n == 0 {
            return None;
        }
        let current_app = mgr
            .GetCurrentSession()
            .ok()
            .and_then(|s| s.SourceAppUserModelId().ok())
            .map(|h| h.to_string_lossy());

        let mut handles: Vec<Session> = Vec::with_capacity(n as usize);
        let mut cands: Vec<Candidate> = Vec::with_capacity(n as usize);
        for i in 0..n {
            let Ok(s) = sessions.GetAt(i) else { continue };
            let source_app = s
                .SourceAppUserModelId()
                .map(|h| h.to_string_lossy())
                .unwrap_or_default();
            let status = s
                .GetPlaybackInfo()
                .and_then(|pi| pi.PlaybackStatus())
                .map(map_status)
                .unwrap_or(PlayStatus::Stopped);
            let (position_ms, duration_ms) = read_timeline(&s);
            let is_current = current_app.as_deref() == Some(source_app.as_str());
            cands.push(Candidate {
                source_app,
                status,
                has_thumbnail: false,
                is_current,
                order: i as usize,
                title: String::new(),
                artist: String::new(),
                album: String::new(),
                position_ms,
                duration_ms,
            });
            handles.push(s);
        }
        if cands.is_empty() {
            return None;
        }

        // 第二遍：只有可能被选中的候选才付「读元数据」成本：
        // - 有 playing 的会话 → 非 playing 的不可能赢，跳过；
        // - 全都没在播 → 都可能赢（要按"有封面"排序），全部读。
        let any_playing = cands.iter().any(|c| c.status == PlayStatus::Playing);
        for (idx, cand) in cands.iter_mut().enumerate() {
            if any_playing && cand.status != PlayStatus::Playing {
                continue;
            }
            let props = handles[idx]
                .TryGetMediaPropertiesAsync()
                .map_err(|_| OpWaitErr::Failed)
                .and_then(|op| wait_op!(op, K_POLL_OP_TIMEOUT_MS));
            if let Ok(props) = props {
                cand.has_thumbnail = props.Thumbnail().is_ok();
                cand.title = props.Title().map(|h| h.to_string_lossy()).unwrap_or_default();
                cand.artist = props.Artist().map(|h| h.to_string_lossy()).unwrap_or_default();
                cand.album = props.AlbumTitle().map(|h| h.to_string_lossy()).unwrap_or_default();
            }
        }

        let picked = pick_session(&cands, self.last_playing_app.as_deref())?;
        let c = &cands[picked];
        if c.status == PlayStatus::Playing {
            self.last_playing_app = Some(c.source_app.clone());
        }
        self.session = Some(handles[picked].clone());
        let key = format!("{}\u{1}{}\u{1}{}", c.source_app, c.title, c.album);
        let thumb_source = match &self.last_thumb_source {
            Some((k, src)) if *k == key => *src,
            _ => {
                if c.has_thumbnail {
                    ThumbSource::Smtc
                } else {
                    ThumbSource::None
                }
            }
        };
        Some(MediaState {
            available: true,
            app_id: c.source_app.clone(),
            title: c.title.clone(),
            artist: c.artist.clone(),
            album: c.album.clone(),
            status: c.status,
            position_ms: c.position_ms,
            duration_ms: c.duration_ms,
            has_thumbnail: c.has_thumbnail,
            thumb_source,
        })
    }

    /// **非阻塞**：请求取这张 track 的封面（同一时刻最多 1 个任务，新任务覆盖旧任务）。
    ///
    /// 已缓存 / 已在该 track 上取 → 直接返回。结果用 [`Self::try_take_thumbnail`] 取。
    /// 收起态是否请求由 `main.rs` 决定（卡片只在展开态可见）。
    pub fn request_thumbnail(
        &mut self,
        track_key: &str,
        app_id: &str,
        title: &str,
        artist: &str,
        album: &str,
        duration_ms: u64,
    ) {
        self.drain_worker();
        if self.thumb_cache.as_ref().map_or(false, |(k, _)| k == track_key) {
            return;
        }
        if self.thumb_inflight.as_ref().map_or(false, |(k, _)| k == track_key) {
            return;
        }
        if app_id.is_empty() && title.is_empty() {
            return;
        }
        self.ensure_worker();
        let Some(worker) = &self.worker else { return };
        self.thumb_seq = self.thumb_seq.wrapping_add(1);
        let seq = self.thumb_seq;
        let (lock, cv) = &*worker.shared;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        g.pending = Some(CoverJob {
            key: track_key.to_string(),
            app_id: app_id.to_string(),
            title: title.to_string(),
            artist: artist.to_string(),
            album: album.to_string(),
            duration_ms,
            seq,
        });
        drop(g);
        cv.notify_one();
        self.thumb_inflight = Some((track_key.to_string(), seq));
    }

    /// **非阻塞**：取封面结果。
    ///
    /// - `Some(result)`：已出结果（缓存命中或工作线程刚完成；`result.bytes=None` = 没有封面）；
    /// - `None`：还在取（UI 画占位封面，下一轮再取）。
    ///
    /// 若当前没有缓存也没在取，会自动用 `last_state.app_id` 发起一次请求。
    pub fn try_take_thumbnail(&mut self, track_key: &str) -> Option<ThumbResult> {
        self.drain_worker();
        if let Some((k, r)) = &self.thumb_cache {
            if k == track_key {
                return Some(r.clone());
            }
        }
        let inflight = self.thumb_inflight.as_ref().map_or(false, |(k, _)| k == track_key);
        if !inflight {
            if let Some(st) = self.last_state.as_ref().filter(|s| s.available).cloned() {
                self.request_thumbnail(
                    track_key,
                    &st.app_id,
                    &st.title,
                    &st.artist,
                    &st.album,
                    st.duration_ms,
                );
            }
        }
        None
    }

    /// 把工作线程已完成的结果收进缓存（只认当前在取的那个 key/seq）。
    fn drain_worker(&mut self) {
        let mut deliveries: Vec<ThumbDelivery> = Vec::new();
        if let Some(worker) = &self.worker {
            while let Ok(d) = worker.rx.try_recv() {
                deliveries.push(d);
            }
        }
        for d in deliveries {
            let Some((key, seq)) = self.thumb_inflight.clone() else { continue };
            if seq != d.seq || key != d.key {
                continue; // 过期的结果（已被新任务覆盖）
            }
            self.thumb_inflight = None;
            if d.result.source != ThumbSource::None {
                self.last_thumb_source = Some((d.key.clone(), d.result.source));
            }
            self.thumb_cache = Some((d.key.clone(), d.result));
        }
    }

    fn ensure_worker(&mut self) {
        if self.worker.is_some() || self.worker_failed {
            return;
        }
        match spawn_cover_worker() {
            Some(w) => self.worker = Some(w),
            None => self.worker_failed = true,
        }
    }

    /// 跳转到指定位置（进度条拖动用）。返回 false = 无会话 / 播放器不支持（`Ok(false)`）/ 超时。
    /// 探针实测：Apple Music 支持（`Ok(true)`，~0.2ms）。
    #[allow(dead_code)] // 进度条拖动 UI 接线后启用
    pub fn seek(&self, position_ms: u64) -> bool {
        let target = (position_ms as i64).saturating_mul(10_000);
        self.session
            .as_ref()
            .and_then(|s| s.TryChangePlaybackPositionAsync(target).ok())
            .and_then(|op| wait_op!(op, K_CONTROL_TIMEOUT_MS).ok())
            .unwrap_or(false)
    }

    /// 播放/暂停切换。返回 false = 当前无会话或播放器不接受该操作（`Ok(false)` 也算 false）。
    pub fn toggle_play_pause(&self) -> bool {
        self.session
            .as_ref()
            .and_then(|s| s.TryTogglePlayPauseAsync().ok())
            .and_then(|op| wait_op!(op, K_CONTROL_TIMEOUT_MS).ok())
            .unwrap_or(false)
    }

    /// 下一首。返回 false = 无会话/播放器不支持。
    pub fn next(&self) -> bool {
        self.session
            .as_ref()
            .and_then(|s| s.TrySkipNextAsync().ok())
            .and_then(|op| wait_op!(op, K_CONTROL_TIMEOUT_MS).ok())
            .unwrap_or(false)
    }

    /// 上一首。返回 false = 无会话/播放器不支持。
    pub fn previous(&self) -> bool {
        self.session
            .as_ref()
            .and_then(|s| s.TrySkipPreviousAsync().ok())
            .and_then(|op| wait_op!(op, K_CONTROL_TIMEOUT_MS).ok())
            .unwrap_or(false)
    }
}

/// 读时间轴：返回 (position_ms, duration_ms)。直播/无进度时可能 (0, 0)。
fn read_timeline(s: &Session) -> (u64, u64) {
    let Ok(tl) = s.GetTimelineProperties() else {
        return (0, 0);
    };
    let start = tl.StartTime().map(ms_from).unwrap_or(0);
    let end = tl.EndTime().map(ms_from).unwrap_or(0);
    let duration = end.saturating_sub(start);
    let mut position = tl.Position().map(ms_from).unwrap_or(0);
    if duration > 0 && position > duration {
        position = duration; // 有些播放器结束时 Position 会略超 EndTime
    }
    (position, duration)
}

// ------------------------------------------------------------------ 单测（不需要 GPU/SMTC）

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(status: PlayStatus, thumb: bool, current: bool, app: &str, order: usize) -> Candidate {
        Candidate {
            source_app: app.to_string(),
            status,
            has_thumbnail: thumb,
            is_current: current,
            order,
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            position_ms: 0,
            duration_ms: 0,
        }
    }

    fn state(title: &str, status: PlayStatus, position_ms: u64) -> MediaState {
        MediaState {
            available: true,
            app_id: "app.exe".to_string(),
            title: title.to_string(),
            artist: "artist".to_string(),
            album: "album".to_string(),
            status,
            position_ms,
            duration_ms: 180_000,
            has_thumbnail: false,
            thumb_source: ThumbSource::None,
        }
    }

    // ---------------------------------------------------------- pick_session

    #[test]
    fn pick_none_when_no_session() {
        assert_eq!(pick_session(&[], None), None);
    }

    #[test]
    fn pick_single() {
        let c = [cand(PlayStatus::Paused, false, false, "a", 0)];
        assert_eq!(pick_session(&c, None), Some(0));
    }

    #[test]
    fn pick_playing_beats_paused_with_thumbnail_and_current() {
        let c = [
            cand(PlayStatus::Paused, true, true, "paused.exe", 0),
            cand(PlayStatus::Playing, false, false, "play.exe", 1),
        ];
        assert_eq!(pick_session(&c, None), Some(1));
    }

    #[test]
    fn pick_playing_with_thumbnail_beats_playing_without() {
        let c = [
            cand(PlayStatus::Playing, false, true, "noart.exe", 0),
            cand(PlayStatus::Playing, true, false, "art.exe", 1),
        ];
        assert_eq!(pick_session(&c, None), Some(1));
    }

    #[test]
    fn pick_current_session_wins_among_paused_even_without_thumbnail() {
        let c = [
            cand(PlayStatus::Paused, false, false, "old.exe", 0),
            cand(PlayStatus::Paused, false, true, "current.exe", 1),
        ];
        assert_eq!(pick_session(&c, None), Some(1));
    }

    #[test]
    fn pick_thumbnail_beats_current_when_not_playing() {
        let c = [
            cand(PlayStatus::Paused, false, true, "current-noart.exe", 0),
            cand(PlayStatus::Paused, true, false, "art.exe", 1),
        ];
        assert_eq!(pick_session(&c, None), Some(1));
    }

    #[test]
    fn pick_last_playing_app_breaks_tie() {
        let c = [
            cand(PlayStatus::Paused, false, false, "other.exe", 0),
            cand(PlayStatus::Paused, false, false, "remembered.exe", 1),
        ];
        assert_eq!(pick_session(&c, Some("remembered.exe")), Some(1));
        assert_eq!(pick_session(&c, Some("nope.exe")), Some(0));
    }

    #[test]
    fn pick_current_beats_last_playing_app_per_lead_order() {
        let c = [
            cand(PlayStatus::Paused, false, true, "current.exe", 0),
            cand(PlayStatus::Paused, false, false, "remembered.exe", 1),
        ];
        assert_eq!(pick_session(&c, Some("remembered.exe")), Some(0));
    }

    #[test]
    fn pick_stopped_status_ranks_below_playing_and_paused_order() {
        let c = [
            cand(PlayStatus::Stopped, true, true, "stopped.exe", 0),
            cand(PlayStatus::Paused, false, false, "paused.exe", 1),
        ];
        assert_eq!(pick_session(&c, None), Some(0));
    }

    // ---------------------------------------------------------- 变化检测

    #[test]
    fn structural_ignores_position_only() {
        let a = state("t", PlayStatus::Playing, 1000);
        let mut b = a.clone();
        b.position_ms = 1500;
        assert!(!structural_changed(&a, &b), "进度不算结构变化");
    }

    #[test]
    fn structural_detects_each_field() {
        let a = state("t", PlayStatus::Playing, 1000);
        let mut cases: Vec<MediaState> = Vec::new();
        let mut b = a.clone();
        b.available = false;
        cases.push(b);
        let mut b = a.clone();
        b.app_id = "other.exe".into();
        cases.push(b);
        let mut b = a.clone();
        b.title = "t2".into();
        cases.push(b);
        let mut b = a.clone();
        b.artist = "a2".into();
        cases.push(b);
        let mut b = a.clone();
        b.album = "al2".into();
        cases.push(b);
        let mut b = a.clone();
        b.status = PlayStatus::Paused;
        cases.push(b);
        let mut b = a.clone();
        b.duration_ms = 1;
        cases.push(b);
        let mut b = a.clone();
        b.has_thumbnail = true;
        cases.push(b);
        let mut b = a.clone();
        b.thumb_source = ThumbSource::AppIcon;
        cases.push(b);
        for b in cases {
            assert!(structural_changed(&a, &b), "变化未被检测到: {b:?}");
            assert!(structural_changed(&b, &a), "变化检测应对称");
        }
    }

    #[test]
    fn report_first_state() {
        let a = state("t", PlayStatus::Paused, 0);
        assert!(should_report(None, &a));
    }

    #[test]
    fn report_progress_only_while_playing() {
        let p = state("t", PlayStatus::Playing, 1000);
        let mut n = p.clone();
        n.position_ms = 1500;
        assert!(should_report(Some(&p), &n), "播放中进度前进要上报（进度条 500ms 粒度）");

        let p = state("t", PlayStatus::Paused, 1000);
        let mut n = p.clone();
        n.position_ms = 1500;
        assert!(!should_report(Some(&p), &n), "暂停时单纯进度变化不上报");

        let p = state("t", PlayStatus::Paused, 1000);
        let n = p.clone();
        assert!(!should_report(Some(&p), &n), "状态没变不重复上报");
    }

    #[test]
    fn report_on_structural_change() {
        let p = state("t1", PlayStatus::Playing, 1000);
        let mut n = p.clone();
        n.title = "t2".into();
        assert!(should_report(Some(&p), &n));
        let mut n = p.clone();
        n.status = PlayStatus::Paused;
        assert!(should_report(Some(&p), &n));
        let mut n = p.clone();
        n.available = false;
        assert!(should_report(Some(&p), &n));
    }

    // ---------------------------------------------------------- 状态映射 / track_key / 封面缓存

    #[test]
    fn map_smtc_status_to_three_state() {
        assert_eq!(map_status(WinPlaybackStatus::Playing), PlayStatus::Playing);
        assert_eq!(map_status(WinPlaybackStatus::Paused), PlayStatus::Paused);
        assert_eq!(map_status(WinPlaybackStatus::Stopped), PlayStatus::Stopped);
        assert_eq!(map_status(WinPlaybackStatus::Closed), PlayStatus::Stopped);
        assert_eq!(map_status(WinPlaybackStatus::Opened), PlayStatus::Stopped);
        assert_eq!(map_status(WinPlaybackStatus::Changing), PlayStatus::Stopped);
    }

    #[test]
    fn play_status_labels() {
        assert_eq!(PlayStatus::Playing.as_str(), "playing");
        assert_eq!(PlayStatus::Paused.as_str(), "paused");
        assert_eq!(PlayStatus::Stopped.as_str(), "stopped");
    }

    #[test]
    fn track_key_differs_on_any_field() {
        let a = state("t", PlayStatus::Playing, 0);
        let mut b = a.clone();
        b.position_ms = 9_999;
        assert_eq!(a.track_key(), b.track_key());
        b.title = "t2".into();
        assert_ne!(a.track_key(), b.track_key());
        b.title = "t".into();
        b.album = "album2".into();
        assert_ne!(a.track_key(), b.track_key());
        b.album = "album".into();
        b.artist = "artist2".into();
        assert_ne!(a.track_key(), b.track_key(), "v0.14.2：同名同专辑不同歌手不得共用封面键");
        b.artist = a.artist.clone();
        b.app_id = "other.exe".into();
        assert_ne!(a.track_key(), b.track_key());
    }

    /// v0.14.2：同 app 多会话匹配——只有标题/歌手/专辑对得上（缺失字段通配）的会话才算目标；
    /// 同 app 的另一个标签/窗口（不同歌/不同专辑/不同歌手）必须跳过，而不是判「无封面」。
    #[test]
    fn cover_job_meta_matches_same_app_other_sessions() {
        let job = CoverJob {
            key: "MSEdge\u{1}晴天\u{1}周杰伦\u{1}叶惠美".into(),
            app_id: "MSEdge".into(),
            title: "晴天".into(),
            artist: "周杰伦".into(),
            album: "叶惠美".into(),
            duration_ms: 269_000,
            seq: 1,
        };
        assert!(cover_job_meta_matches(&job, "晴天", "周杰伦", "叶惠美"), "目标会话");
        assert!(!cover_job_meta_matches(&job, "七里香", "周杰伦", "七里香"), "同 app 另一首歌");
        assert!(!cover_job_meta_matches(&job, "晴天", "周杰伦", "其他专辑"), "同歌不同专辑");
        assert!(!cover_job_meta_matches(&job, "晴天", "翻唱歌手", "叶惠美"), "同歌不同歌手");
        // 任一方缺失字段 → 通配（部分播放器不填 artist/album）。
        assert!(cover_job_meta_matches(&job, "晴天", "", ""));
        let mut no_artist = job.clone();
        no_artist.artist.clear();
        no_artist.album.clear();
        assert!(cover_job_meta_matches(&no_artist, "晴天", "任何人", "任何专辑"));
        // 来源判定：smtc/online 是真正专辑封面；appicon 不是。
        assert!(ThumbSource::Smtc.is_album_art());
        assert!(ThumbSource::Online.is_album_art());
        assert!(!ThumbSource::AppIcon.is_album_art());
        assert!(!ThumbSource::None.is_album_art());
        assert_eq!(ThumbSource::Online.as_str(), "online");
    }

    #[test]
    fn thumb_cache_misses_only_for_new_key() {
        assert!(thumb_cache_miss(&None, "k1"));
        let cache = Some(("k1".to_string(), ThumbResult::none()));
        assert!(!thumb_cache_miss(&cache, "k1"));
        assert!(thumb_cache_miss(&cache, "k2"));
        let ok = ThumbResult {
            bytes: Some(vec![1, 2, 3]),
            source: ThumbSource::Smtc,
            format: CoverFormat::Jpeg,
            elapsed_ms: 2,
        };
        let cache = Some(("k1".to_string(), ok));
        assert!(!thumb_cache_miss(&cache, "k1"));
    }

    #[test]
    fn controls_false_without_session() {
        let c = MediaController::new();
        assert!(!c.toggle_play_pause());
        assert!(!c.next());
        assert!(!c.previous());
        assert!(!c.seek(10_000));
    }

    #[test]
    fn unavailable_state_is_inert() {
        let u = MediaState::unavailable();
        assert!(!u.available);
        assert_eq!(u.status, PlayStatus::Stopped);
        assert_eq!(u.position_ms, 0);
        assert_eq!(u.thumb_source, ThumbSource::None);
        // v0.14.2：track_key = app/title/artist/album 四段（空态 = 3 个分隔符）。
        assert_eq!(u.track_key(), "\u{1}\u{1}\u{1}");
        assert!(structural_changed(&u, &state("t", PlayStatus::Playing, 0)));
    }

    // ---------------------------------------------------------- 格式探测

    #[test]
    fn cover_format_sniffs_signatures() {
        assert_eq!(CoverFormat::sniff(&[]), CoverFormat::Unknown);
        assert_eq!(CoverFormat::sniff(&[0xFF, 0xD8, 0xFF, 0xE0]), CoverFormat::Jpeg);
        assert_eq!(CoverFormat::sniff(b"\x89PNG\r\n\x1a\nrest"), CoverFormat::Png);
        assert_eq!(CoverFormat::sniff(b"BM...."), CoverFormat::Bmp);
        assert_eq!(CoverFormat::sniff(b"RIFF\0\0\0\0WEBPVP8 "), CoverFormat::Webp);
        assert_eq!(CoverFormat::sniff(b"GIF89a...."), CoverFormat::Gif);
        assert_eq!(CoverFormat::sniff(b"GIF87a...."), CoverFormat::Gif);
        assert_eq!(CoverFormat::sniff(b"not-an-image"), CoverFormat::Unknown);
        // 半截头（长度不够）不能误判
        assert_eq!(CoverFormat::sniff(&[0xFF, 0xD8]), CoverFormat::Unknown);
        assert_eq!(CoverFormat::sniff(b"BM"), CoverFormat::Bmp); // 2 字节即可判 BMP（探针/UI 一致）
    }

    #[test]
    fn cover_format_labels() {
        assert_eq!(CoverFormat::Jpeg.as_str(), "jpeg");
        assert_eq!(CoverFormat::Png.as_str(), "png");
        assert_eq!(CoverFormat::Unknown.as_str(), "unknown");
    }

    // ---------------------------------------------------------- AUMID → 图标候选

    #[test]
    fn icon_candidates_put_apps_folder_first() {
        let c = icon_candidates("MSEdge");
        assert_eq!(c[0], "shell:AppsFolder\\MSEdge");
        assert_eq!(c[1], "MSEdge");

        let c = icon_candidates("AppleInc.AppleMusicWin_nzyj5cx40ttqa!App");
        assert_eq!(c[0], "shell:AppsFolder\\AppleInc.AppleMusicWin_nzyj5cx40ttqa!App");
        assert_eq!(c[1], "AppleInc.AppleMusicWin_nzyj5cx40ttqa!App");

        // 全路径：先 shell:AppsFolder（会失败，但顺序固定），再原路径
        let exe = r"C:\Program Files\Foo\bar.exe";
        let c = icon_candidates(exe);
        assert_eq!(c[0], format!("shell:AppsFolder\\{exe}"));
        assert_eq!(c[1], exe);

        assert!(icon_candidates("").is_empty());
    }

    #[test]
    fn icon_candidates_add_registry_path_for_bare_exe() {
        // 裸 exe 名：第 3 项是 App Paths 解析出的全路径（本机没装的话就没有第 3 项）。
        let c = icon_candidates("wmplayer.exe");
        assert_eq!(c[0], "shell:AppsFolder\\wmplayer.exe");
        if c.len() >= 3 {
            assert!(c[2].to_ascii_lowercase().ends_with(".exe"), "第 3 项应是 exe 全路径: {c:?}");
            assert!(c[2].contains('\\') || c[2].contains(':'), "第 3 项应是全路径: {c:?}");
        }
    }

    #[test]
    fn track_key_fields_roundtrip() {
        let s = MediaState {
            available: true,
            app_id: "AppleInc.AppleMusicWin_x!App".into(),
            title: "歌名 A".into(),
            artist: "艺人".into(),
            album: "专辑".into(),
            status: PlayStatus::Playing,
            position_ms: 0,
            duration_ms: 1,
            has_thumbnail: true,
            thumb_source: ThumbSource::Smtc,
        };
        let key = s.track_key();
        let (app, title, artist, album) = key_fields(&key);
        assert_eq!(app, "AppleInc.AppleMusicWin_x!App");
        assert_eq!(title, "歌名 A");
        assert_eq!(artist, "艺人");
        assert_eq!(album, "专辑");
        // 旧 3 段格式（app/title/album）兼容：artist 为空、第 3 段归 album。
        let (a2, t2, ar2, al2) = key_fields("MSEdge\u{1}旧歌\u{1}旧专辑");
        assert_eq!((a2, t2, ar2, al2), ("MSEdge", "旧歌", "", "旧专辑"));
    }

    // ---------------------------------------------------------- 重试策略

    #[test]
    fn retry_policy_limits_attempts_and_deadline() {
        assert!(should_retry(0, 0));
        assert!(should_retry(9, 4_999));
        assert!(!should_retry(10, 0), "最多 10 次");
        assert!(!should_retry(1, 5_000), "到 5s 总时限就不再重试");
        assert_eq!(retry_sleep_ms(0), K_THUMB_RETRY_MS);
        assert_eq!(retry_sleep_ms(4_800), 200, "重试间隔不超过剩余时限");
        assert_eq!(retry_sleep_ms(5_000), 0);
    }

    // ---------------------------------------------------------- 图标合成 / PNG 编码

    #[test]
    fn compose_icon_tile_fills_light_background() {
        // 4×4 全透明图标：合成后整张都是 #F0F0F0 不透明。
        let rgba = vec![0u8; 4 * 4 * 4];
        let tile = compose_icon_tile(4, 4, &rgba, 4);
        assert_eq!(tile.len(), 4 * 4 * 4);
        for px in tile.chunks_exact(4) {
            assert_eq!(&px[..3], &K_ICON_BG);
            assert_eq!(px[3], 255);
        }
    }

    #[test]
    fn compose_icon_tile_blends_dark_icon_onto_light_background() {
        // 4×4 图标：仅 (1,1) 是纯黑不透明，其余透明。
        let mut rgba = vec![0u8; 4 * 4 * 4];
        let i = (1 * 4 + 1) * 4;
        rgba[i..i + 4].copy_from_slice(&[0, 0, 0, 255]);
        let tile = compose_icon_tile(4, 4, &rgba, 4);
        let c = (1 * 4 + 1) * 4;
        assert_eq!(&tile[c..c + 4], &[0, 0, 0, 255], "黑图标像素保持黑（可见）");
        let bg = 0; // (0,0) 透明 → 浅底
        assert_eq!(&tile[bg..bg + 3], &K_ICON_BG);
        assert_eq!(tile[bg + 3], 255, "合成结果必须全不透明（深色卡片可读）");
    }

    #[test]
    fn compose_icon_tile_scales_to_tile_size() {
        let rgba = vec![255u8; 3 * 2 * 4];
        let tile = compose_icon_tile(3, 2, &rgba, 8);
        assert_eq!(tile.len(), 8 * 8 * 4);
        // 源像素 alpha=255 但 RGB=255（白）→ 叠在浅底上仍是白，且不透明。
        assert_eq!(tile[3], 255);
    }

    #[test]
    fn png_encoder_roundtrips_through_wic() {
        let (w, h) = (4u32, 4u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for px in rgba.chunks_exact_mut(4) {
            px.copy_from_slice(&[30, 90, 200, 255]); // R=30 G=90 B=200
        }
        let png = encode_png_rgba(w, h, &rgba);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let cover = crate::media_card::decode_cover(&png).expect("WIC 应能解出自己编的 PNG");
        assert_eq!((cover.width, cover.height), (4, 4));
        let i = (2 * 4 + 2) * 4; // decode_cover 输出 BGRA
        assert_eq!(&cover.bgra[i..i + 3], &[200, 90, 30]);
        assert_eq!(cover.bgra[i + 3], 255);
    }

    #[test]
    fn png_encoder_handles_empty_pixels_without_panic() {
        let png = encode_png_rgba(2, 2, &[]);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert!(png.windows(4).any(|w| w == b"IEND"));
    }

    // ---------------------------------------------------------- 真实应用集成（默认忽略）

    /// 真机验证：工作线程从当前 SMTC 会话读封面（需要本机有播放中的会话）。
    /// 手动跑：`cargo test --bin mland live_worker_cover_read -- --ignored --nocapture`
    #[test]
    #[ignore = "needs a live SMTC session on this machine"]
    fn live_worker_cover_read() {
        // 让 logline 真有落点（测试进程不走 main()，否则日志是 no-op），顺便验证四态日志。
        let log_dir = std::env::temp_dir();
        crate::util::init_log(&log_dir);
        let log_path = log_dir.join("mland.log");
        let mut c = MediaController::new();
        let mut state = None;
        for _ in 0..100 {
            if let Some(s) = c.poll() {
                if s.available {
                    state = Some(s);
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let Some(state) = state else {
            eprintln!("[skip] 本机当前没有 SMTC 会话");
            return;
        };
        eprintln!(
            "[live] app={} title={:?} has_thumb={} source={}",
            state.app_id,
            state.title,
            state.has_thumbnail,
            state.thumb_source.as_str()
        );
        let key = state.track_key();
        c.request_thumbnail(
            &key,
            &state.app_id,
            &state.title,
            &state.artist,
            &state.album,
            state.duration_ms,
        );
        let mut result = None;
        for _ in 0..120 {
            if let Some(r) = c.try_take_thumbnail(&key) {
                result = Some(r);
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let result = result.expect("工作线程 12s 内应返回结果（不允许无限挂住）");
        eprintln!(
            "[live] result source={} format={} bytes={:?} elapsed={}ms",
            result.source.as_str(),
            result.format.as_str(),
            result.bytes.as_ref().map(|b| b.len()),
            result.elapsed_ms
        );
        assert_ne!(result.source, ThumbSource::None, "真实会话应有封面（SMTC 或应用图标）");
        let bytes = result.bytes.expect("有 source 就应有字节");
        assert!(!bytes.is_empty());
        assert!(!matches!(result.format, CoverFormat::Unknown), "字节应能认出格式");
        let text = std::fs::read_to_string(&log_path).unwrap_or_default();
        let cover_lines: Vec<&str> = text.lines().filter(|l| l.contains("cover fetch")).collect();
        eprintln!("[live] cover logs: {}", cover_lines.join(" | "));
        assert!(cover_lines.iter().any(|l| l.contains("cover fetch start")), "应有开始日志");
        assert!(cover_lines.iter().any(|l| l.contains("cover fetch ok")), "应有成功日志");
    }

    /// 真机验证：SMTC 没有封面时，工作线程回退「AUMID → 应用图标 → 浅底 + PNG」。
    /// 手动跑：`cargo test --bin mland live_worker_app_icon_fallback -- --ignored --nocapture`
    #[test]
    #[ignore = "needs the real shell / SMTC on this machine"]
    fn live_worker_app_icon_fallback() {
        let log_dir = std::env::temp_dir();
        crate::util::init_log(&log_dir);
        let log_path = log_dir.join("mland.log");
        // 故意用一个不存在的 track key（标题对不上任何会话）→ SMTC 侧必然拿不到封面 → 走图标。
        let key = format!("MSEdge\u{1}__no_such_track__\u{1}\u{1}");
        let mut c = MediaController::new();
        c.request_thumbnail(&key, "MSEdge", "__no_such_track__", "", "", 0);
        let mut result = None;
        for _ in 0..80 {
            if let Some(r) = c.try_take_thumbnail(&key) {
                result = Some(r);
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let result = result.expect("工作线程 8s 内应返回（含重试窗口 + 图标兜底）");
        eprintln!(
            "[live] fallback source={} format={} bytes={:?} elapsed={}ms",
            result.source.as_str(),
            result.format.as_str(),
            result.bytes.as_ref().map(|b| b.len()),
            result.elapsed_ms
        );
        assert_eq!(result.source, ThumbSource::AppIcon, "SMTC 无封面时必须回退应用图标");
        assert_eq!(result.format, CoverFormat::Png);
        let png = result.bytes.expect("图标兜底应有 PNG 字节");
        let cover = crate::media_card::decode_cover(&png).expect("图标 PNG 应能被 WIC 解码");
        assert_eq!((cover.width, cover.height), (K_ICON_PX, K_ICON_PX));
        let text = std::fs::read_to_string(&log_path).unwrap_or_default();
        let fallback_lines: Vec<&str> =
            text.lines().filter(|l| l.contains("source=appicon") || l.contains("cover fetch failed")).collect();
        eprintln!("[live] fallback logs: {}", fallback_lines.join(" | "));
        assert!(
            fallback_lines.iter().any(|l| l.contains("source=appicon")),
            "应有 appicon 成功日志"
        );
    }

    /// 真机验证：AUMID → 应用图标 → 浅色底合成 → PNG → WIC 解码（兜底路径）。
    /// 手动跑：`cargo test --bin mland live_app_icon_pipeline -- --ignored --nocapture`
    #[test]
    #[ignore = "queries the real shell / registry on this machine"]
    fn live_app_icon_pipeline() {
        let mut cache = HashMap::new();
        let png = fetch_app_icon_png("MSEdge", &mut cache).expect("MSEdge 图标应能取到（本机有 Edge）");
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let cover = crate::media_card::decode_cover(&png).expect("合成的图标 PNG 应能被 WIC 解码");
        assert_eq!((cover.width, cover.height), (K_ICON_PX, K_ICON_PX));
        // 底图必须不透明、图标必须真的画上去（中间偏一点的位置 alpha=255）。
        let center = ((K_ICON_PX as usize / 2) * (K_ICON_PX as usize) + K_ICON_PX as usize / 2) * 4;
        assert_eq!(cover.bgra[center + 3], 255, "合成结果中心必须不透明");
        // 浅色底必须真的存在（Edge 图标自身几乎铺满，底只在图标圆角外的边角露出）。
        let (w, h, rgba) = resolve_icon_rgba("MSEdge").expect("MSEdge 图标原始 RGBA");
        let tile = compose_icon_tile(w, h, &rgba, K_ICON_PX);
        let bg_px = tile.chunks_exact(4).filter(|p| p[0] == K_ICON_BG[0] && p[1] == K_ICON_BG[1] && p[2] == K_ICON_BG[2]).count();
        assert!(bg_px > 0, "合成结果里应能看到浅色底（否则深色图标在深色卡片上不可见）");
        eprintln!(
            "[live] MSEdge icon png={}B decoded={}x{} bg_px={bg_px}",
            png.len(),
            cover.width,
            cover.height
        );
        // 打包应用 AUMID（本机 Apple Music）：黑字形图标必须能合成到浅底并解码。
        if let Some(png2) = fetch_app_icon_png("AppleInc.AppleMusicWin_nzyj5cx40ttqa!App", &mut cache) {
            let cover2 = crate::media_card::decode_cover(&png2).expect("Apple Music 图标 PNG 应可解码");
            let dark = cover2.bgra.chunks_exact(4).filter(|p| p[0] < 0x40 && p[1] < 0x40 && p[2] < 0x40).count();
            eprintln!(
                "[live] AppleMusic icon png={}B decoded={}x{} dark_px={dark}",
                png2.len(),
                cover2.width,
                cover2.height
            );
            assert!(dark > 0, "黑字形图标合成到浅底后应仍有深色像素（否则卡片上不可见）");
        }
    }
}
