//! 歌词模块（v0.12.0）：**QQ QRC / 酷狗 KRC / 网易云 YRC 三家官方逐字源 + LRCLIB 通用回退**
//! 并发竞速 → 统一评分选源 → 逐句/逐字时间轴，供媒体卡片「歌词显示区」实时滚动
//! （`words` 存在时用真实逐字时间；只有行级时退化为行内按比例擦除）。
//!
//! # 多源编排（v0.12.0）
//! - 四路并发：`qq_lyrics`（smartbox → song_detail → PlayLyricInfo QRC 3DES+zlib /
//!   fcg LRC 兜底）、`krc_lyrics`（搜索候选多探测 → krcs → download → KRC XOR+zlib）、
//!   `netease_lyrics`（cloudsearch → lyric/v1 → YRC / LRC 兜底）、LRCLIB 三路错峰首波；
//! - 预算：官方源 4.5s、总 10s；**词级命中后宽限 ≤1.5s**（若 app 对应平台尚未返回，等到它回
//!   或官方预算截止 → 对应平台优先）；仅行级命中时等 LRCLIB 短宽限窗（≤1.5s）；官方全失败
//!   才等 LRCLIB 到总预算；
//! - 评分（`score_track` / `lrclib_score`）：标题精确 60/包含 20、歌手 25/15、时长差
//!   ≤1s 40 / ≤3s 32 / ≤6s 24 / ≤10s 10 / ≤15s 0（**>15s 拒**；非精确标题 >10s 拒）、
//!   **词级 ≥5 行且覆盖 ≥50% +50**（部分 +20）、app 对应官方源 +25 / 其它官方 +10 / LRCLIB 0、
//!   专辑匹配 +8；同分依次比 词级 > 官方 > 时长差小 > 平台固定序；
//! - 日志：`lyrics provider=… status=ok|fail|reject reason=… diff_ms=… word_lines=… score=…`、
//!   `lyrics select source=… score=… base=… word=… source=… app=…`、`lyrics fetch ok … source=…`；
//! - 缓存 v4：键 `app|title|artist|album|duration`；v1–v3 视为 miss；**LRCLIB 行级缓存视为
//!   未命中**（允许重抓官方逐字），官方行级缓存可命中；词级结果覆盖行级；plain 不写盘；
//! - 验收钩子（debug only）：`--test-lyrics-fetch "<title>|<artist>|<dur>|<app>[|<album>]"`
//!   + `--test-lyrics-provider qq|kugou|netease|lrclib|all`（见 `debug_cli_fetch`）。
//!
//! # 数据源（2026-12 实测可用，无需 API key）
//! ## QQ QRC / 网易云 YRC（v0.12.0，见 `qq_lyrics.rs` / `netease_lyrics.rs`）
//! ## KRC（酷狗，`crate::krc_lyrics`；逐字/逐词真实时间）
//! 由 v0517-krc 模块实现（搜索 `songsearch.kugou.com` → `krcs.kugou.com` → `lyrics.kugou.com`，
//! KRC 二进制 XOR+zlib 解密）；v0.12.0 起改为「多搜索候选探测」（263s 坏候选 → 270s 候选）。
//!
//! ## LRCLIB（`https://lrclib.net` 公共歌词库）
//! - `GET /api/search?track_name=<title>&artist_name=<artist>` → JSON 数组（最多 20 条）；
//! - 空结果时再试 `GET /api/search?q=<title> <artist>`（`q` 会匹配标题/艺术家/专辑任意字段）；
//! - 每条记录字段：`trackName` / `artistName` / `albumName` / `duration`（秒，可能是小数）/
//!   `instrumental` / `plainLyrics`（可 null）/ `syncedLyrics`（LRC 文本，可 null）。
//! - 官方要求客户端在 `User-Agent` 里表明身份（版本号取 `CARGO_PKG_VERSION`，不写死）；
//!   匿名限流约 45 次/分、带 UA 约 90 次/分 → 负缓存 + 换歌才请求，正常使用远低于限额。
//!
//! # 线程模型（与 `media.rs` 的封面 worker 同构）
//! - `LyricsController::new()` 起一个后台线程 `mland-lyrics`；
//! - 待办队列 `Arc<(Mutex<LyricsShared>, Condvar)>`：**同一时刻最多 1 个任务，新任务覆盖旧任务**
//!   （`seq` 判断过期：用户快速换歌时旧请求的结果直接丢弃，不投递）；
//! - UI 线程只调 `request()`（塞任务 + 立即返回）与 `try_take()`（纯 `try_recv`，绝不阻塞）；
//!   **任何网络 / 磁盘 IO 都不在 UI 线程**。
//!
//! # 匹配策略
//! - **SMTC 脏字段清理（v0.5.13）**：Apple Music 会把 `"<artist> — <album>"` 拼进 artist
//!   （实测《洋葱》`artist="杨宗纬 — 鸽子"`）。查询 / 评分前用 [`split_artist_album`] 拆出干净
//!   artist（分隔符只认前后带空白的 `—` `–` `-` `－`，`Jay-Z`/`A-Lin` 不误拆），
//!   否则 `/api/get` 404、search 0 条 → 落 plain 甚至无歌词；
//! - 标题归一化（忽略大小写 / 空格 / 括号后缀）后：完全相同 +100，互相包含 +40，完全不相似直接丢弃；
//! - 艺术家：归一化后相同 +30，包含 +15；
//! - 时长差：≤6s +20（且标题完全一致再 +10 双重吻合），≤20s +5；
//! - **标题不完全一致且时长差 >20s → 丢弃**（明显不是同一首）；
//! - 有 `syncedLyrics` +8、有 `plainLyrics` +4（同分时优先带时间轴的版本）；
//! - 选中 `instrumental=true` → `LyricsResult::Instrumental`（纯音乐，无歌词）。
//!
//! # 有歌词却没时间轴（#2）的根因与修复（v0.5.13）
//! 1. 解析太严：`[mm:ss:ff]` 帧格式 / `[hh:mm:ss.xx]` / BOM / 行首空白 / 全角括号 → 0 行，
//!    旧代码静默落 plain（无日志）→ 解析器重写 + `lyrics parse` 诊断日志；
//! 2. `/api/get` 提前返回：get 只回一条记录，若它是 plain 而 search 里同曲有 synced 版，
//!    旧代码直接收口 plain → 现在 get 候选无「可解析 synced」时不提前返回，合并候选池统一选；
//! 3. 同 artist 只有 plain：首波并发里**只带标题 search** 扩大候选池，做同曲其它版本 /
//!    **跨歌手 synced 回退**（严格：标题归一化完全相等 + 时长差 ≤8s）→ 日志
//!    `lyrics cross-artist synced fallback`（《洋葱》实测走这条）；
//! 4. 磁盘缓存格式升级（v1→v2→v3），旧格式一律视为未命中重取。
//!
//! # 歌词源优先级（v0.5.17）：KRC（酷狗）逐字优先
//! - **KRC**（`crate::krc_lyrics::fetch_word_lyrics`，模块由 v0517-krc 提供）：行级 + **逐字/逐词
//!   真实时间**（`Word.start_ms/end_ms`），与 LRCLIB **并发**请求；KRC 可用（≥5 行且至少一行有
//!   words）立即赢（source=`kugou-krc`）；
//! - LRCLIB 已先出可用 synced 时，最多再等 KRC 一个宽限窗（1.2s），等不到就用 LRCLIB；
//! - LRCLIB 只有 plain（无 synced）时，等 KRC 到总预算（10s）——这是拿到时间轴的唯一机会；
//! - KRC miss/超时 → 完整回退现有 LRCLIB 流程（跨歌手回退等不变）。
//! - 渲染侧因此不再对 KRC 命中的歌「按行时长平均分」：words 里是真实逐字时间。
//!
//! # 解析（`parse_lrc`，纯函数 + 单测）
//! - 行级：`[mm:ss]` / `[mm:ss.x|.xx|.xxx]` / `[mm:ss:ff]`（1/100s 与 1/30s 两种解释都试，
//!   取时间线更单调的）/ `[hh:mm:ss.xx]` / 一行多标签 / `[offset:±ms]`；
//! - 增强型 LRC 逐字/逐词：`[00:12.34]<00:12.34>词1<00:12.80>词2` → [`Word`] 列表，
//!   `text` 去掉 `<...>` 标签；词 end = 下一词 start、行内最后一词 = 行结束；
//! - 元数据行（`[ar:]` `[ti:]` `[al:]` `[by:]` `[length:]` `[re:]` `[ve:]` …）忽略；
//!   空文本行保留为间隔；BOM / CRLF / 全角括号 / 标签内空白兼容；
//! - 输出结构 [`LyricLine`]：`start_ms` / `end_ms`（下一行 start，末行 +8s）/ `text` / `words`；
//!   渲染侧契约见 `island-rs/verify/v0513-lyrics/API.md`；
//! - 辅助：[`index_at`]（当前行二分索引，语义不变）、[`line_end_ms`]（含末行兜底）。
//!
//! # 缓存
//! - 内存缓存 `HashMap<track_key, Lyrics>` 上限 8 首（FIFO 淘汰，单首约几 KB ≪ 1MB 预算）；
//! - 负缓存 / 结论缓存（Error/NotFound/Instrumental）10 分钟内不重复请求；
//! - 磁盘缓存 `%APPDATA%\MLand\lyrics\<track_key 的 FNV-1a hash>.json`（**格式 v3**：含
//!   `end_ms` 与逐字/逐词 `words`；v1/v2 视为未命中重取），worker 按需读，第二次启动直接命中、
//!   不再发网络请求（日志 `lyrics cache hit` 可 grep）。**plain 结果不写盘**：它常是网络慢/
//!   超时没拿到 synced 的降级结果，写盘会固化「有歌词但永远没时间轴」。
//!   缓存目录回退链复用 `config::app_dirs()`（APPDATA → LOCALAPPDATA → exe 目录）。
//!
//! # HTTP（WinHTTP，不新增第三方 crate；v0.5.13 延迟优化）
//! 同步 WinHTTP（`WinHttpOpen` → `WinHttpConnect(443)` → `WinHttpOpenRequest(FLAG_SECURE)` →
//! `WinHttpSendRequest` / `WinHttpReceiveResponse` → `WinHttpReadData`），全部在 worker 线程。
//! - **连接复用**：worker 持 session/connect（[`HttpConn`]），同一 host 串行请求 keep-alive；
//! - **首波并发（错峰 0/250/500ms）**：`/api/get`、结构化 search、只带标题 search 三路
//!   `std::thread` 并发（`/api/get` 先发）；任一路带回可用 synced 立即返回，未发出的后续
//!   错峰线程直接放弃。错峰原因：三路 TLS 同时打 Cloudflare 时其中一路会偶发 10~40s
//!   （curl 三并发实测 1.9s/3.4s/**38.9s**，错峰 0/300/600ms → 1.9s/3.5s/4.4s），
//!   错峰后仍并发（窗口重叠），但避开 burst 排队 → 首抓 p95 大幅下降；
//! - 单请求软超时 8s + 一次快速重试；总预算 90s 只是兜底上限（首个可用结果就返回）；
//! - 目标：首次抓取 p50 ≤3s / p95 ≤6s（旧串行实现 3 请求 2~8s 会叠成 10~30s）。
//! JSON 与 URL percent-encode 都手写（项目零 serde 约定，见 `settings.rs` / `config.rs`）。
//!
//! # 日志（天然限频：同一 track 只会在换歌/负缓存过期时才请求）
//! - 四态：`lyrics fetch start` / `lyrics fetch ok` / `lyrics fetch failed` / `lyrics fetch timeout`；
//!   汇总行带 `elapsed_ms=… requests=N parallel=1`；
//! - 每请求：`lyrics http path='…' thread='…' parallel=1/0 reuse=1/0 status=… bytes=… elapsed_ms=…`；
//!   首波：`lyrics wave launch parallel=3` / `wave early_return` / `wave empty fallback=q`；
//! - 诊断（v0.5.13）：`lyrics normalize …`（脏 artist 清理）、
//!   `lyrics parse source=lrclib synced_lines=N word_lines=M first_raw='…'`（成功）、
//!   `lyrics parse failed …`（synced 存在但解析不出可用行）、
//!   `lyrics cross-artist synced fallback …`（跨歌手回退）；
//! - KRC（v0.5.17）：`lyrics source=kugou-krc lines=N words=M elapsed_ms=X`（KRC 命中）、
//!   `lyrics krc early_win` / `lyrics krc wins_after_grace`、`lyrics krc miss … fallback=lrclib`、
//!   `lyrics krc wait reason=lrclib-plain-only …`、`lyrics krc late ignore …`；
//! - 另有 `lyrics cache hit`、`lyrics cache store`、`lyrics fetch abort stale`。
//!
//! # 测试
//! - 纯函数单测在本文件 `mod tests`（LRC 各种格式 / 增强 LRC / 帧格式 / 脏 artist / index_at /
//!   line_end_ms / 匹配评分 / URL 编码 / 负缓存 / JSON / 磁盘缓存 v3 / KRC 选择逻辑 …）；
//! - 真实网络（默认 `#[ignore]`，证据在 `verify/v0513-lyrics/`）：
//!   `cargo test --bin mland net_ -- --ignored --nocapture --test-threads=1`
//!   （3 首 synced 抓取 + 《洋葱》脏 artist 跨歌手回退 + 冷缓存 p50/p95 + keep-alive 复用）；
//! - 测试注入：环境变量 `MLAND_LYRICS_TEST_HOST` 覆盖 API host（仅测试用，正常路径不设置）；
//!   设置成不可达地址即可验证 Error / 负缓存 / 磁盘命中不联网。

#![allow(dead_code)] // 面板接线由另一成员做；接线完成后可删除本行（模块内接口会被 main 使用）

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::GetLastError;
use windows::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_NO_PROXY,
    WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_DECOMPRESSION_FLAG_DEFLATE, WINHTTP_DECOMPRESSION_FLAG_GZIP,
    WINHTTP_FLAG_SECURE, WINHTTP_OPTION_DECOMPRESSION, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE,
};

// ------------------------------------------------------------------ 常量

/// LRCLIB API host（测试可用 `MLAND_LYRICS_TEST_HOST` 覆盖）。
const K_API_HOST: &str = "lrclib.net";
/// HTTPS 端口。
const K_API_PORT: u16 = 443;
/// LRCLIB 路径单次任务的总预算（v0.12.0 从 90s 收紧到 10s：官方源并发后 LRCLIB 只是回退，
/// 慢请求不再值得让用户干等；超时由编排层 `K_TOTAL_BUDGET_MS` 统一收口）。
const K_TIMEOUT_MS: u64 = 10_000;
/// 单请求软超时（v0.12.0：8s → 3.5s；实测 LRCLIB 慢请求 8~16s 超时，缩短后尽快回退）。
/// 仅 `/api/get` 允许一次快速重试（`K_HTTP_ATTEMPTS=2`），两个 search 不重试。
const K_REQUEST_TIMEOUT_MS: u64 = 3_500;
/// WinHTTP 各阶段超时（毫秒）：域名解析 / 建连 / 发请求 / 收数据。
// v0.12.0：LRCLIB 首波必须在总预算内收口（旧值 2.5/4/4/4 最坏可累加 14.5s → 卡死到 10s 总预算之后）。
const K_RESOLVE_TIMEOUT_MS: i32 = 1_000;
const K_CONNECT_TIMEOUT_MS: i32 = 1_500;
const K_SEND_TIMEOUT_MS: i32 = 2_500;
const K_RECEIVE_TIMEOUT_MS: i32 = 2_500;
/// 响应体上限（正常 search 响应 ~180KB；防御异常/超大响应）。
const K_MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
/// 内存歌词缓存上限（首）。
const K_MEM_MAX_TRACKS: usize = 8;
/// 磁盘缓存格式版本：v4（v0.12.0）= 行级 `end_ms` + 逐字/逐词 `words` + `source` + `wordLines`。
/// v1/v2/v3 一律视为未命中重取：v3 没有词级行数/来源语义，且旧缓存里的 LRCLIB 行级结果
/// 不能阻碍重新获取官方逐字（用户真实缓存文件保留、不删除，只当作 miss 重抓）。
const K_CACHE_VERSION: u64 = 4;
/// 负缓存 / 结论缓存有效期：10 分钟。
const K_NEG_TTL_MS: u64 = 10 * 60 * 1_000;
/// 时长差 ≤6s 视为「吻合」。
const K_DURATION_TOL_MS: f64 = 6_000.0;
/// 标题不完全一致时，时长差 >20s 直接丢弃。
const K_DURATION_REJECT_MS: f64 = 20_000.0;
/// 跨歌手 synced 回退的时长容差（严格）：标题归一化完全相等 + 时长差 ≤8s 才借用别的歌手版本。
///
/// 实测《洋葱》：SMTC `artist=杨宗纬 — 鸽子`；LRCLIB 杨宗纬版只有 plain，其它歌手 synced 版
/// 时长 274~281s（查询时长 278s）→ 差 ≤8s 内可取（同曲同词，仅编曲版本不同）。
const K_CROSS_ARTIST_SYNCED_TOL_MS: f64 = 8_000.0;
/// 官方源（QQ/酷狗/网易云）并发预算：4.5s 内必须收口（v0.12.0）。
const K_OFFICIAL_BUDGET_MS: u64 = 4_500;
/// 一次抓取的总预算：≥10s 才收口（官方词级命中会远早于此返回；仅行级命中给 LRCLIB 短宽限窗）。
const K_TOTAL_BUDGET_MS: u64 = 10_000;
/// 词级命中后的宽限窗：最多再等其它源 1.5s（拿更好的官方词级/更贴近的版本）。
const K_WORD_GRACE_MS: u64 = 1_500;
/// 仅行级命中后等 LRCLIB 的短宽限窗（官方源都结束后最多再等 1.5s）。
const K_LINE_GRACE_MS: u64 = 1_500;
/// 单请求最多尝试次数（快速重试一次；并发首波里不拖慢整体）。
const K_HTTP_ATTEMPTS: u32 = 2;
/// 重试前等待（短等待，避免把首波拖长）。
const K_RETRY_DELAY_MS: u64 = 120;
/// 客户端身份（LRCLIB 要求；版本号跟随 Cargo.toml，不写死）。
const K_USER_AGENT: &str = concat!("MLand/", env!("CARGO_PKG_VERSION"), " (lyrics widget)");

// ------------------------------------------------------------------ 公开数据类型

/// 词级时间戳（增强型 LRC 的 `<mm:ss.xx>词` / `<mm:ss.xxx>词`，毫秒）。
///
/// `end_ms` 由下一个词的 `start_ms` 决定；行内最后一个词 = 该行结束时间。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Word {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
}

/// 一行歌词（LRC 时间轴，毫秒）。
///
/// v0.5.13 新增 `end_ms` / `words`（渲染侧逐字擦除与行级滚动都按这个契约读）：
/// - `end_ms`：本行结束 = 下一行 `start_ms`；最后一行 = `start_ms + 8000` 兜底
///   （与 [`line_end_ms`] 同口径）；
/// - `words`：增强型 LRC 的逐字/逐词时间戳；空 = 只有行级时间轴（普通 LRC，
///   以及全部 `plain_lyrics` 静态歌词）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LyricLine {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: String,
    pub words: Vec<Word>,
}

impl LyricLine {
    /// 是否有词级时间轴（渲染侧据此决定是否逐字擦除）。
    pub fn has_words(&self) -> bool {
        !self.words.is_empty()
    }
}

/// 解析后的整首歌词。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lyrics {
    pub lines: Vec<LyricLine>,
    /// true = 有逐句时间戳（可滚动高亮）；false = 纯文本（静态显示）。
    pub synced: bool,
    /// 来源标记（`kugou-krc` / `lrclib` / `lrclib-plain`），日志与排查用。
    pub source: String,
}

/// 歌词来源（v0.5.17：KRC 逐字优先）。日志/选择逻辑用；`Lyrics.source` 存字符串。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LyricSourceTag {
    /// 酷狗 KRC：行级 + 逐字/逐词真实时间。
    KugouKrc,
    /// LRCLIB：行级 LRC（部分歌有增强型词标签）。
    Lrclib,
}

impl LyricSourceTag {
    fn as_str(self) -> &'static str {
        match self {
            LyricSourceTag::KugouKrc => "kugou-krc",
            LyricSourceTag::Lrclib => "lrclib",
        }
    }
}

/// 后台请求结果。
#[derive(Debug, Clone)]
pub enum LyricsResult {
    Ready(Lyrics),
    NotFound,
    Instrumental,
    Error(String),
}

// ------------------------------------------------------------------ LRC 解析（纯函数）

/// 最后一行歌词的兜底时长（没有下一行可参考时）：8 秒。
pub const K_LAST_LINE_FALLBACK_MS: u64 = 8_000;

/// 帧格式 `[mm:ss:ff]` 的两种解释（1/100 秒 vs 1/30 秒）。
///
/// 单看一个 `[00:10:30]` 无法判断 `30` 是「30 百分秒」还是「第 30 帧」，
/// 所以整篇解析时两种都算一遍，取「文件顺序上时间倒退更少」的那种（见
/// [`choose_frame_mode`]）；同分用最常见的 1/100 秒。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameMode {
    /// 1/100 秒（LRC 里最常见的帧写法）。
    Centis,
    /// 1/30 秒（老式逐帧歌词）。
    Fps30,
}

/// 解析出的原始时间戳（尚未叠加 offset）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RawTime {
    /// 已经是毫秒（`[mm:ss]` / `[mm:ss.xx]` / `[mm:ss.xxx]` / `[hh:mm:ss.xx]`）。
    Ms(u64),
    /// 帧格式 `[mm:ss:ff]`：前两段已换算成毫秒，`ff` 待按帧率解释。
    Frame { base_ms: u64, ff: u64 },
}

/// 一行歌词的原始解析结果。
#[derive(Debug, Default)]
struct RawLine {
    /// 行首时间标签（一行可以多个，`[00:12.34][00:45.67]词`）。
    times: Vec<RawTime>,
    /// 第一个词级标签之前的文字（增强型 LRC 可能有）。
    prefix: String,
    /// 词级标签 + 其后的文字段。
    words: Vec<(RawTime, String)>,
    /// 去掉 `<...>` 词级标签后的纯文本（= prefix + 各词文本，仅行首空白被裁掉）。
    text: String,
}

/// 只接受纯数字（空串/带符号都返回 None）。
fn parse_u64_digits(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u64>().ok()
}

/// 小数部分 → 毫秒（1 位 = 100ms，2 位 = 10ms，3 位 = 1ms；>3 位视为坏标签）。
fn frac_to_ms(f: &str) -> Option<u64> {
    if f.is_empty() || f.len() > 3 || !f.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let v: u64 = f.parse().ok()?;
    Some(v * 10u64.pow((3 - f.len()) as u32))
}

/// 秒部分 → (整秒, 小数毫秒)；无小数时小数部分为 0。
fn parse_seconds(s: &str) -> Option<(u64, u64)> {
    match s.split_once('.') {
        Some((sec, frac)) => Some((parse_u64_digits(sec)?, frac_to_ms(frac)?)),
        None => Some((parse_u64_digits(s)?, 0)),
    }
}

/// 解析一个标签内容（不含括号）：时间戳 → Some；`ar:`/`ti:` 等元数据 / 坏标签 → None。
fn parse_time_content(content: &str) -> Option<RawTime> {
    let content = content.trim();
    let parts: Vec<&str> = content.split(':').collect();
    match parts.len() {
        2 => {
            // `[mm:ss]` / `[mm:ss.x|.xx|.xxx]`
            let minutes = parse_u64_digits(parts[0].trim())?;
            let (secs, frac_ms) = parse_seconds(parts[1].trim())?;
            Some(RawTime::Ms(
                minutes.saturating_mul(60_000).saturating_add(secs.saturating_mul(1_000)).saturating_add(frac_ms),
            ))
        }
        3 => {
            let a = parse_u64_digits(parts[0].trim())?;
            let b = parse_u64_digits(parts[1].trim())?;
            let last = parts[2].trim();
            if last.contains('.') {
                // `[hh:mm:ss.xx]`（少见但兼容；第 3 段带小数才按小时解释，避免跟帧格式冲突）
                let (secs, frac_ms) = parse_seconds(last)?;
                Some(RawTime::Ms(
                    a.saturating_mul(3_600_000)
                        .saturating_add(b.saturating_mul(60_000))
                        .saturating_add(secs.saturating_mul(1_000))
                        .saturating_add(frac_ms),
                ))
            } else {
                // `[mm:ss:ff]`：帧率整篇解析时再定。
                let ff = parse_u64_digits(last)?;
                if ff > 99 {
                    return None;
                }
                Some(RawTime::Frame { base_ms: a.saturating_mul(60_000).saturating_add(b.saturating_mul(1_000)), ff })
            }
        }
        _ => None,
    }
}

/// 是否为行首时间标签的开括号（半角/全角）。
fn bracket_open(ch: char) -> bool {
    matches!(ch, '[' | '［')
}

/// 在 `s` 里找最先出现的 `]` / `］`，返回 (字节位置, 括号字符长度)；兼容全/半角混用。
fn find_bracket_close(s: &str) -> Option<(usize, usize)> {
    match (s.find(']'), s.find('］')) {
        (Some(a), Some(b)) => Some(if a <= b { (a, 1) } else { (b, 3) }),
        (Some(a), None) => Some((a, 1)),
        (None, Some(b)) => Some((b, 3)),
        (None, None) => None,
    }
}

/// 取一行开头连续的 `[时间戳]` 个数 + 正文起始字节下标。
///
/// 标签内允许空白（`[ 00:12.34 ]`）；遇到 `[ar:…]` 这类非时间标签立即停（本行不算歌词行）。
fn parse_time_tags(line: &str) -> (Vec<RawTime>, usize) {
    let mut times: Vec<RawTime> = Vec::new();
    let mut idx = 0usize;
    loop {
        let Some(open) = line[idx..].chars().next() else { break };
        if !bracket_open(open) {
            break;
        }
        let after_open = idx + open.len_utf8();
        let Some((rel, close_len)) = find_bracket_close(&line[after_open..]) else { break };
        let content_end = after_open + rel;
        match parse_time_content(&line[after_open..content_end]) {
            Some(t) => times.push(t),
            None => break,
        }
        idx = content_end + close_len;
    }
    (times, idx)
}

/// 行首 `[offset:±ms]` 解析（LRC 全局时间偏移，单位毫秒；支持半角/全角括号与空白）。
fn parse_offset_tag(line: &str) -> Option<i64> {
    let line = line.trim_start();
    let rest = line.strip_prefix('[').or_else(|| line.strip_prefix('［'))?;
    let close = rest.find(']').or_else(|| rest.find('］'))?;
    let content = rest[..close].trim();
    let (key, value) = content.split_once(':')?;
    if !key.trim().eq_ignore_ascii_case("offset") {
        return None;
    }
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    // i64 的 FromStr 接受 `+100` / `-200`。
    value.parse::<i64>().ok()
}

/// 词级标签括号（半角/全角各一对）。
fn word_bracket(ch: char) -> Option<char> {
    match ch {
        '<' => Some('>'),
        '＜' => Some('＞'),
        _ => None,
    }
}

/// 把一行正文拆成「前缀文本 + (词级时间戳, 文本段) 列表」。
///
/// 增强型 LRC：`<00:12.34>词1<00:12.80>词2` —— 标签时间作用于**其后**的文字段。
/// 第一个标签之前的文字进 `prefix`；不是合法时间戳的 `<...>` 原样当普通文本保留。
fn scan_word_tags(rest: &str) -> (String, Vec<(RawTime, String)>) {
    if !rest.contains('<') && !rest.contains('＜') {
        return (rest.to_string(), Vec::new());
    }
    let mut prefix = String::new();
    let mut words: Vec<(RawTime, String)> = Vec::new();
    let mut current = String::new();
    let mut pending: Option<RawTime> = None;
    let mut pos = 0usize;
    while pos < rest.len() {
        let Some(ch) = rest[pos..].chars().next() else { break };
        if let Some(close) = word_bracket(ch) {
            let after_open = pos + ch.len_utf8();
            if let Some(rel) = rest[after_open..].find(close) {
                let content_end = after_open + rel;
                if let Some(t) = parse_time_content(&rest[after_open..content_end]) {
                    // 合法词级标签：结算上一段（有标签 → words；还没有标签 → prefix）。
                    match pending.take() {
                        Some(prev) => words.push((prev, std::mem::take(&mut current))),
                        None => {
                            prefix.push_str(&current);
                            current.clear();
                        }
                    }
                    pending = Some(t);
                    pos = content_end + close.len_utf8();
                    continue;
                }
            }
            // 不合法 / 未闭合：把 `<` 当普通文本，继续往后扫。
            current.push(ch);
            pos += ch.len_utf8();
            continue;
        }
        current.push(ch);
        pos += ch.len_utf8();
    }
    match pending {
        Some(prev) => words.push((prev, current)),
        None => prefix.push_str(&current),
    }
    (prefix, words)
}

/// 原始时间戳 → 毫秒（帧格式按 `mode` 解释）。
fn resolve_raw_ms(t: RawTime, mode: FrameMode) -> u64 {
    match t {
        RawTime::Ms(ms) => ms,
        RawTime::Frame { base_ms, ff } => match mode {
            FrameMode::Centis => base_ms.saturating_add(ff.saturating_mul(10)),
            FrameMode::Fps30 => base_ms.saturating_add(ff.saturating_mul(1_000).saturating_add(15) / 30),
        },
    }
}

/// 叠加 `[offset:±ms]`；负值截断到 0（不能倒退成负数）。
fn apply_offset(ms: u64, offset: i64) -> u64 {
    (ms as i64).saturating_add(offset).max(0) as u64
}

/// 统计「文件顺序上时间倒退」的次数（越小越像正确的时间线）。
fn count_backwards(raw: &[RawLine], mode: FrameMode) -> u64 {
    let mut prev: Option<u64> = None;
    let mut n = 0u64;
    for line in raw {
        for t in line.times.iter().chain(line.words.iter().map(|(t, _)| t)) {
            let ms = resolve_raw_ms(*t, mode);
            if let Some(p) = prev {
                if ms < p {
                    n += 1;
                }
            }
            prev = Some(ms);
        }
    }
    n
}

/// 选帧格式解释：两种都试，取「时间线倒退更少」的那种；同分用 1/100 秒。
///
/// 没有帧格式标签时直接 Centis（不影响任何普通 LRC）。
fn choose_frame_mode(raw: &[RawLine]) -> FrameMode {
    let has_frame = raw.iter().any(|l| {
        l.times.iter().any(|t| matches!(t, RawTime::Frame { .. }))
            || l.words.iter().any(|(t, _)| matches!(t, RawTime::Frame { .. }))
    });
    if !has_frame {
        return FrameMode::Centis;
    }
    let centis = count_backwards(raw, FrameMode::Centis);
    let fps30 = count_backwards(raw, FrameMode::Fps30);
    if fps30 < centis {
        FrameMode::Fps30
    } else {
        FrameMode::Centis
    }
}

/// 增强型 LRC 行 → `words`（词级时间戳）；普通 LRC 行返回空。
///
/// 行内第一个词标签之前的文字（`prefix`）作为首词，`start_ms` = 本行 start。
fn build_words(line: &RawLine, mode: FrameMode, offset: i64) -> Vec<Word> {
    if line.words.is_empty() {
        return Vec::new();
    }
    let line_start =
        line.times.first().map(|t| apply_offset(resolve_raw_ms(*t, mode), offset)).unwrap_or(0);
    let mut out = Vec::with_capacity(line.words.len() + 1);
    if !line.prefix.trim().is_empty() {
        out.push(Word { start_ms: line_start, end_ms: line_start, text: line.prefix.clone() });
    }
    for (t, text) in &line.words {
        if text.is_empty() {
            continue; // `<a><b>词` 的空段没有可显示的字
        }
        let ms = apply_offset(resolve_raw_ms(*t, mode), offset);
        out.push(Word { start_ms: ms, end_ms: ms, text: text.clone() });
    }
    out
}

/// 排序后统一补 `end_ms`：
/// - 行结束 = 下一行 `start_ms`（末行 `start + 8s` 兜底）；
/// - 词结束 = 下一词 `start_ms`（行内最后一词 = 行结束），且不小于自身 start。
fn fill_ends(lines: &mut [LyricLine]) {
    let n = lines.len();
    for i in 0..n {
        let start = lines[i].start_ms;
        let end = if i + 1 < n {
            lines[i + 1].start_ms.max(start)
        } else {
            start.saturating_add(K_LAST_LINE_FALLBACK_MS)
        };
        {
            let words = &mut lines[i].words;
            let wn = words.len();
            for j in 0..wn {
                let wstart = words[j].start_ms;
                let wend = if j + 1 < wn { words[j + 1].start_ms } else { end };
                words[j].end_ms = wend.max(wstart);
            }
        }
        lines[i].end_ms = end;
    }
}

/// LRC 文本 → 逐句歌词（纯函数，可单测）。
///
/// 支持的格式（v0.5.13 起）：
/// - `[mm:ss]`、`[mm:ss.x]`、`[mm:ss.xx]`、`[mm:ss.xxx]`；
/// - `[mm:ss:ff]` 帧格式（1/100s 与 1/30s 两种解释都试，取时间线更单调的，见 [`choose_frame_mode`]）；
/// - `[hh:mm:ss.xx]`（第 3 段带小数才按小时解释）；
/// - 一行多个时间标签 `[00:12.34][00:45.67]词`（同一句重复出现在多个时间点）；
/// - 增强型 LRC 逐字：`[00:12.34]<00:12.34>词1<00:12.80>词2` → `words`，`text` 去掉 `<...>`；
/// - `[offset:±ms]`（加到所有时间上，负值按 0 截断）；BOM / CRLF / 全角括号 / 标签内空白都兼容；
/// - `[ar:]` `[ti:]` `[al:]` `[by:]` `[length:]` `[re:]` `[ve:]` 等元数据行忽略；
/// - 空文本行保留（作为间隔）；不是时间戳开头的「乱行」丢弃；
/// - 结果按 `start_ms` 稳定排序（多时间戳行保持文本顺序），并补齐 `end_ms` / 词 `end_ms`。
pub fn parse_lrc(s: &str) -> Vec<LyricLine> {
    // BOM 可能出现在文件最前面（UTF-8 文本常见）；`offset` 可能出现在任意行，先整篇扫一遍。
    let s = s.strip_prefix('\u{feff}').unwrap_or(s);
    let offset: i64 = s.lines().find_map(parse_offset_tag).unwrap_or(0);

    let mut raw: Vec<RawLine> = Vec::new();
    for line in s.lines() {
        let line = line.trim_end_matches('\r').trim_start();
        if line.is_empty() {
            continue;
        }
        let (times, text_start) = parse_time_tags(line);
        if times.is_empty() {
            continue; // 元数据行 / 乱行
        }
        let (prefix, words) = scan_word_tags(&line[text_start..]);
        let mut text = String::with_capacity(prefix.len() + words.iter().map(|(_, w)| w.len()).sum::<usize>());
        text.push_str(&prefix);
        for (_, w) in &words {
            text.push_str(w);
        }
        // LRCLIB 的时间戳后通常有一个空格：去掉行首空白（行内空白保留）。
        let text = text.trim_start().to_string();
        raw.push(RawLine { times, prefix, words, text });
    }

    let mode = choose_frame_mode(&raw);
    let mut out: Vec<LyricLine> = Vec::new();
    for line in &raw {
        let words = build_words(line, mode, offset);
        for t in &line.times {
            let start_ms = apply_offset(resolve_raw_ms(*t, mode), offset);
            out.push(LyricLine { start_ms, end_ms: start_ms, text: line.text.clone(), words: words.clone() });
        }
    }
    // 稳定排序：同一时间点的多标签保持文件里的文本顺序。
    out.sort_by_key(|l| l.start_ms);
    fill_ends(&mut out);
    out
}

/// 纯文本歌词（无时间轴）→ 静态行；`synced=false`，UI 只能静态展示。
///
/// `end_ms` 定义为 0（没有时间轴概念，渲染侧不要按时间进度擦除/滚动），`words` 为空。
fn plain_lyrics(plain: &str) -> Lyrics {
    let mut lines: Vec<LyricLine> = plain
        .lines()
        .map(|l| LyricLine {
            start_ms: 0,
            end_ms: 0,
            text: l.trim_end_matches('\r').to_string(),
            words: Vec::new(),
        })
        .collect();
    // 末尾空行没有展示价值；中间空行保留（段落间隔）。
    while lines.last().map_or(false, |l| l.text.is_empty()) {
        lines.pop();
    }
    Lyrics { lines, synced: false, source: "lrclib-plain".to_string() }
}

// ------------------------------------------------------------------ 当前行索引（纯函数）

/// 当前应高亮的行下标：最后一个 `start_ms <= pos_ms` 的行；空歌词 / 在第一行之前都返回 0。
///
/// 二分查找 O(log n)，面板每帧调用也不心疼。纯函数 + 单测。
pub fn index_at(lines: &[LyricLine], pos_ms: u64) -> usize {
    if lines.is_empty() {
        return 0;
    }
    let (mut lo, mut hi) = (0usize, lines.len());
    while lo < hi {
        let mid = (lo + hi) / 2;
        if lines[mid].start_ms <= pos_ms {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo.saturating_sub(1)
}

/// 第 `idx` 行的结束时间（毫秒）；空歌词 / 越界返回 0。
///
/// 与 [`LyricLine::end_ms`] 同口径：有下一行 = `max(下一行.start_ms, 本行.start_ms)`；
/// 最后一行 = `start_ms + K_LAST_LINE_FALLBACK_MS`（8s）。渲染侧逐字擦除/淡出可以直接用，
/// 不必自己再判断最后一行。
pub fn line_end_ms(lines: &[LyricLine], idx: usize) -> u64 {
    let Some(line) = lines.get(idx) else { return 0 };
    match lines.get(idx + 1) {
        Some(next) => next.start_ms.max(line.start_ms),
        None => line.start_ms.saturating_add(K_LAST_LINE_FALLBACK_MS),
    }
}

// ------------------------------------------------------------------ URL 编码（纯函数）

/// UTF-8 percent-encode（unreserved 之外全部 `%XX` 大写）；中文查询参数直接可用。
pub(crate) fn percent_encode(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(*b as char)
            }
            _ => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0F) as usize] as char);
            }
        }
    }
    out
}

/// 拼搜索请求路径：先结构化字段，空结果再全文 `q`。
fn search_path(title: &str, artist: &str, use_q: bool) -> String {
    let title = title.trim();
    let artist = artist.trim();
    if use_q {
        let q = if artist.is_empty() { title.to_string() } else { format!("{title} {artist}") };
        format!("/api/search?q={}", percent_encode(q.trim()))
    } else if artist.is_empty() {
        format!("/api/search?track_name={}", percent_encode(title))
    } else {
        format!("/api/search?track_name={}&artist_name={}", percent_encode(title), percent_encode(artist))
    }
}

/// 拼 `/api/get` 精确查询路径（一条记录，比 search 小得多、也快得多）。
///
/// `duration_s = 0`（SMTC 没给总时长）时不带 duration 参数（LRCLIB 会按名字匹配）。
fn get_path(title: &str, artist: &str, duration_ms: u64) -> String {
    let title = title.trim();
    let artist = artist.trim();
    let mut p = format!("/api/get?track_name={}", percent_encode(title));
    if !artist.is_empty() {
        p.push_str("&artist_name=");
        p.push_str(&percent_encode(artist));
    }
    if duration_ms > 0 {
        // LRCLIB 要求整秒；四舍五入到最近秒（匹配容差按 ±6s 打分）。
        let secs = (duration_ms as f64 / 1000.0).round() as u64;
        p.push_str(&format!("&duration={secs}"));
    }
    p
}

/// 测试注入用 host 覆盖（正常路径不设置该环境变量）。
fn api_host() -> String {
    std::env::var("MLAND_LYRICS_TEST_HOST").unwrap_or_else(|_| K_API_HOST.to_string())
}

// ------------------------------------------------------------------ 标题/艺术家归一化 + 匹配评分（纯函数）

/// 标题归一化：小写 + 去掉空白/标点 + 去掉括号后缀（`(Live)` `【伴奏】` 等）。
pub(crate) fn normalize_title(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut depth = 0u32;
    for ch in s.chars() {
        match ch {
            '(' | '（' | '[' | '【' | '{' | '〔' => depth += 1,
            ')' | '）' | ']' | '】' | '}' | '〕' => depth = depth.saturating_sub(1),
            _ if depth > 0 => {}
            _ => {
                if ch.is_alphanumeric() {
                    out.extend(ch.to_lowercase());
                }
            }
        }
    }
    out
}

/// 艺术家归一化：小写 + 只留字母数字（去掉空格/标点/分隔符）。
pub(crate) fn normalize_artist(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_alphanumeric() {
            out.extend(ch.to_lowercase());
        }
    }
    out
}

/// 轻量清理文本字段：去 BOM / 首尾空白（`trim` 覆盖全角空格 U+3000）。
pub(crate) fn clean_field(s: &str) -> String {
    s.trim_start_matches('\u{feff}').trim().to_string()
}

/// 拆分 SMTC 里常见的脏 artist：`"杨宗纬 — 鸽子"` → (`"杨宗纬"`, `Some("鸽子")`)。
///
/// Apple Music 的 SMTC 实测会把 `"<artist> — <album>"` 拼进 Artist 字段（`洋葱` 这首歌就是
/// `"杨宗纬 — 鸽子"`），拿它直接查 LRCLIB 会 404 / 0 条，所以查询与评分前先拆干净。
///
/// 分隔符只认「**前后都有空白**」的 `—`(U+2014) / `–`(U+2013) / `-`(ASCII) / `－`(U+FF0D)，
/// 因此 `Jay-Z` / `A-Lin` / `AC/DC` 这类无空格连字符不会被误拆（单测覆盖）。
/// 返回值第二项 = 右侧专辑名候选（MediaState.album 为空时可用于补全，UI 侧自行决定）。
pub fn split_artist_album(artist: &str) -> (String, Option<String>) {
    let artist = artist.trim_start_matches('\u{feff}');
    let chars: Vec<(usize, char)> = artist.char_indices().collect();
    if chars.len() >= 3 {
        for i in 1..chars.len() - 1 {
            let (pos, ch) = chars[i];
            if !matches!(ch, '—' | '–' | '-' | '－') {
                continue;
            }
            let prev_ws = chars[i - 1].1.is_whitespace();
            let next_ws = chars[i + 1].1.is_whitespace();
            if !prev_ws || !next_ws {
                continue;
            }
            let left = artist[..pos].trim();
            if left.is_empty() {
                continue;
            }
            let right = artist[pos + ch.len_utf8()..].trim();
            return (
                left.to_string(),
                if right.is_empty() { None } else { Some(right.to_string()) },
            );
        }
    }
    (artist.trim().to_string(), None)
}

/// 一次查询的输入（来自 SMTC `MediaState`；title/artist 已清理：artist 去掉了 `— 专辑` 后缀）。
#[derive(Clone, Copy, Debug)]
pub(crate) struct TrackQuery<'a> {
    pub(crate) title: &'a str,
    pub(crate) artist: &'a str,
    pub(crate) duration_ms: u64,
}

/// LRCLIB 返回的一条候选记录。
#[derive(Clone, Debug)]
struct Candidate {
    track: String,
    artist: String,
    album: String,
    /// 秒（可能是小数；0 = 未知）。
    duration: f64,
    instrumental: bool,
    plain: Option<String>,
    synced: Option<String>,
}

impl Candidate {
    fn has_synced(&self) -> bool {
        self.synced.as_ref().map_or(false, |s| !s.trim().is_empty())
    }
    fn has_plain(&self) -> bool {
        self.plain.as_ref().map_or(false, |s| !s.trim().is_empty())
    }
    fn has_any_lyrics(&self) -> bool {
        self.has_synced() || self.has_plain()
    }
    fn duration_diff_ms(&self, duration_ms: u64) -> f64 {
        if self.duration <= 0.0 || duration_ms == 0 {
            f64::INFINITY
        } else {
            (duration_ms as f64 - self.duration * 1_000.0).abs()
        }
    }
}

/// 候选评分；`None` = 明显不是同一首（丢弃）。
///
/// 规则见模块文档「匹配策略」。
fn score_candidate(q: &TrackQuery, c: &Candidate) -> Option<i32> {
    let qt = normalize_title(q.title);
    let ct = normalize_title(&c.track);
    if qt.is_empty() || ct.is_empty() {
        return None;
    }
    let title_eq = qt == ct;
    let title_partial = !title_eq
        && qt.chars().count() >= 2
        && (ct.contains(&qt) || qt.contains(&ct));
    if !title_eq && !title_partial {
        return None; // 标题完全不相似：宁可不显示，也不要挂错歌的歌词
    }

    let dur_diff = c.duration_diff_ms(q.duration_ms);
    // 明确规则：标题不完全一致 **且** 时长差 >20s → 丢弃。
    if !title_eq && dur_diff.is_finite() && dur_diff > K_DURATION_REJECT_MS {
        return None;
    }

    let mut score = if title_eq { 100 } else { 40 };

    let qa = normalize_artist(q.artist);
    let ca = normalize_artist(&c.artist);
    let artist_eq = !qa.is_empty() && qa == ca;
    let artist_partial = !artist_eq
        && !qa.is_empty()
        && !ca.is_empty()
        && qa.chars().count() >= 2
        && (ca.contains(&qa) || qa.contains(&ca));
    if artist_eq {
        score += 30;
    } else if artist_partial {
        score += 15;
    }

    if dur_diff <= K_DURATION_TOL_MS {
        score += 20;
        if title_eq {
            score += 10; // 标题 + 时长双重吻合
        }
    } else if dur_diff <= K_DURATION_REJECT_MS {
        score += 5;
    }

    if c.has_synced() {
        score += 8;
    } else if c.has_plain() {
        score += 4;
    }
    Some(score)
}

/// 从候选里选最佳：分高者胜；同分优先带时间轴、有时长、时长差更小。
fn pick_best<'a>(q: &TrackQuery, cands: &'a [Candidate]) -> Option<&'a Candidate> {
    let scored: Vec<(i32, &Candidate)> =
        cands.iter().filter_map(|c| score_candidate(q, c).map(|s| (s, c))).collect();
    scored
        .into_iter()
        .max_by(|(s1, c1), (s2, c2)| {
            s1.cmp(s2)
                .then_with(|| c1.has_synced().cmp(&c2.has_synced()))
                .then_with(|| c1.has_any_lyrics().cmp(&c2.has_any_lyrics()))
                // 时长差越小越好（反序）。
                .then_with(|| {
                    c2.duration_diff_ms(q.duration_ms)
                        .partial_cmp(&c1.duration_diff_ms(q.duration_ms))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        })
        .map(|(_, c)| c)
}

// ------------------------------------------------------------------ 极简 JSON 解析（零依赖约定）

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    pub(crate) fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(fields) => fields.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }
    pub(crate) fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Num(n) => Some(*n),
            _ => None,
        }
    }
    pub(crate) fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub(crate) struct JsonErr(pub(crate) &'static str);

struct JsonParser<'a> {
    b: &'a [u8],
    i: usize,
    depth: u32,
}

/// 解析一段 JSON 文本（只支持标准 JSON 标量/数组/对象；UTF-8 输入）。
pub(crate) fn parse_json_text(text: &str) -> Result<Json, JsonErr> {
    let mut p = JsonParser { b: text.as_bytes(), i: 0, depth: 0 };
    p.skip_ws();
    let v = p.value()?;
    p.skip_ws();
    if p.i != p.b.len() {
        return Err(JsonErr("trailing bytes"));
    }
    Ok(v)
}

impl<'a> JsonParser<'a> {
    fn skip_ws(&mut self) {
        while let Some(b' ' | b'\t' | b'\r' | b'\n') = self.b.get(self.i) {
            self.i += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    fn value(&mut self) -> Result<Json, JsonErr> {
        if self.depth > 32 {
            return Err(JsonErr("nesting too deep"));
        }
        match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => self.string().map(Json::Str),
            Some(b't') => self.literal("true", Json::Bool(true)),
            Some(b'f') => self.literal("false", Json::Bool(false)),
            Some(b'n') => self.literal("null", Json::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err(JsonErr("unexpected value")),
        }
    }

    fn literal(&mut self, word: &str, v: Json) -> Result<Json, JsonErr> {
        if self.b[self.i..].starts_with(word.as_bytes()) {
            self.i += word.len();
            Ok(v)
        } else {
            Err(JsonErr("bad literal"))
        }
    }

    fn number(&mut self) -> Result<Json, JsonErr> {
        let start = self.i;
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.i += 1;
        }
        if self.peek() == Some(b'.') {
            self.i += 1;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.i += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.i += 1;
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.i += 1;
            }
        }
        let s = std::str::from_utf8(&self.b[start..self.i]).map_err(|_| JsonErr("bad utf8 number"))?;
        s.parse::<f64>().map(Json::Num).map_err(|_| JsonErr("bad number"))
    }

    fn string(&mut self) -> Result<String, JsonErr> {
        if self.peek() != Some(b'"') {
            return Err(JsonErr("expect string"));
        }
        self.i += 1;
        let mut out = String::new();
        loop {
            let start = self.i;
            while let Some(b) = self.peek() {
                if b == b'"' || b == b'\\' {
                    break;
                }
                self.i += 1;
            }
            out.push_str(
                std::str::from_utf8(&self.b[start..self.i]).map_err(|_| JsonErr("bad utf8 string"))?,
            );
            match self.peek() {
                Some(b'"') => {
                    self.i += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.i += 1;
                    match self.peek() {
                        Some(b'"') => {
                            out.push('"');
                            self.i += 1;
                        }
                        Some(b'\\') => {
                            out.push('\\');
                            self.i += 1;
                        }
                        Some(b'/') => {
                            out.push('/');
                            self.i += 1;
                        }
                        Some(b'b') => {
                            out.push('\u{0008}');
                            self.i += 1;
                        }
                        Some(b'f') => {
                            out.push('\u{000C}');
                            self.i += 1;
                        }
                        Some(b'n') => {
                            out.push('\n');
                            self.i += 1;
                        }
                        Some(b'r') => {
                            out.push('\r');
                            self.i += 1;
                        }
                        Some(b't') => {
                            out.push('\t');
                            self.i += 1;
                        }
                        Some(b'u') => {
                            self.i += 1;
                            let hi = self.hex4()?;
                            let code = if (0xD800..=0xDBFF).contains(&hi) {
                                // UTF-16 代理对：必须紧跟 `\uDC00..\uDFFF`。
                                if self.peek() != Some(b'\\')
                                    || self.b.get(self.i + 1).copied() != Some(b'u')
                                {
                                    return Err(JsonErr("lone surrogate"));
                                }
                                self.i += 2;
                                let lo = self.hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&lo) {
                                    return Err(JsonErr("bad surrogate pair"));
                                }
                                0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
                            } else {
                                hi
                            };
                            out.push(char::from_u32(code).ok_or(JsonErr("bad unicode escape"))?);
                        }
                        _ => return Err(JsonErr("bad escape")),
                    }
                }
                _ => return Err(JsonErr("unterminated string")),
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, JsonErr> {
        let s = self
            .b
            .get(self.i..self.i + 4)
            .ok_or(JsonErr("short unicode escape"))?;
        let s = std::str::from_utf8(s).map_err(|_| JsonErr("bad unicode escape"))?;
        let v = u32::from_str_radix(s, 16).map_err(|_| JsonErr("bad unicode escape"))?;
        self.i += 4;
        Ok(v)
    }

    fn array(&mut self) -> Result<Json, JsonErr> {
        self.i += 1; // [
        self.depth += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.i += 1;
            self.depth -= 1;
            return Ok(Json::Arr(items));
        }
        loop {
            self.skip_ws();
            items.push(self.value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.i += 1;
                }
                Some(b']') => {
                    self.i += 1;
                    self.depth -= 1;
                    return Ok(Json::Arr(items));
                }
                _ => return Err(JsonErr("bad array")),
            }
        }
    }

    fn object(&mut self) -> Result<Json, JsonErr> {
        self.i += 1; // {
        self.depth += 1;
        let mut fields = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.i += 1;
            self.depth -= 1;
            return Ok(Json::Obj(fields));
        }
        loop {
            self.skip_ws();
            let key = self.string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(JsonErr("expect colon"));
            }
            self.i += 1;
            self.skip_ws();
            let v = self.value()?;
            fields.push((key, v));
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.i += 1;
                }
                Some(b'}') => {
                    self.i += 1;
                    self.depth -= 1;
                    return Ok(Json::Obj(fields));
                }
                _ => return Err(JsonErr("bad object")),
            }
        }
    }
}

/// LRCLIB 记录 JSON → 候选（缺 `trackName` / `artistName` 的条目丢弃）。
fn candidate_from_json(v: &Json) -> Option<Candidate> {
    let track = v
        .get("trackName")
        .and_then(Json::as_str)
        .or_else(|| v.get("name").and_then(Json::as_str))?
        .to_string();
    let artist = v.get("artistName").and_then(Json::as_str).unwrap_or_default().to_string();
    let album = v.get("albumName").and_then(Json::as_str).unwrap_or_default().to_string();
    let duration = v.get("duration").and_then(Json::as_f64).unwrap_or(0.0);
    let instrumental = v.get("instrumental").and_then(Json::as_bool).unwrap_or(false);
    let text_field = |name: &str| -> Option<String> {
        v.get(name)
            .and_then(Json::as_str)
            .map(str::to_string)
            .filter(|s| !s.trim().is_empty())
    };
    Some(Candidate {
        track,
        artist,
        album,
        duration,
        instrumental,
        plain: text_field("plainLyrics"),
        synced: text_field("syncedLyrics"),
    })
}

/// `/api/get` 响应体（单个对象）→ 候选；解析失败返回 None。
fn parse_single_json(body: &[u8]) -> Option<Candidate> {
    let text = std::str::from_utf8(body).ok()?;
    match parse_json_text(text).ok()? {
        Json::Obj(_) => {
            let json = parse_json_text(text).ok()?;
            candidate_from_json(&json)
        }
        _ => None,
    }
}

/// `/api/search` 响应体 → 候选列表；非数组 / 解析失败返回空（调用方按「没搜到」处理）。
fn parse_search_json(body: &[u8]) -> Vec<Candidate> {
    let Ok(text) = std::str::from_utf8(body) else { return Vec::new() };
    let Ok(json) = parse_json_text(text) else { return Vec::new() };
    match json {
        Json::Arr(items) => items.iter().filter_map(candidate_from_json).collect(),
        _ => Vec::new(),
    }
}

// ------------------------------------------------------------------ 磁盘缓存（worker 线程按需读写）

/// FNV-1a 64 位 hash → 16 位十六进制文件名（track_key 可能含中文/不可见分隔符，不能直接做文件名）。
fn track_hash(key: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    format!("{h:016x}")
}

fn disk_cache_path_in(root: &Path, key: &str) -> PathBuf {
    root.join(format!("{}.json", track_hash(key)))
}

/// v0.12.0 歌词缓存键：`app|title|artist|album|duration`（不可见分隔符 `\u{1}`）。
///
/// 含播放来源与时长：同一首歌在 Apple Music 与 QQ 音乐可能是不同版本（时长差几秒），
/// 缓存必须区分，避免拿 A 版本的逐字时间去套 B 版本音频。`title/artist/album` 保留原始
/// SMTC 字段（脏 artist 也一致），查询前再清洗。
pub fn lyrics_track_key(title: &str, artist: &str, album: &str, duration_ms: u64, app_id: &str) -> String {
    format!("{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}", app_id, title, artist, album, duration_ms)
}

/// JSON 字符串转义（写盘用；非 ASCII 原样保留，仍是合法 JSON）。
fn push_json_string(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// 写一首歌词到磁盘缓存目录；返回写入字节数。
fn disk_write_to(
    root: &Path,
    key: &str,
    title: &str,
    artist: &str,
    duration_ms: u64,
    ly: &Lyrics,
) -> Result<usize, String> {
    std::fs::create_dir_all(root).map_err(|e| format!("mkdir: {e}"))?;
    let path = disk_cache_path_in(root, key);
    let mut body = String::with_capacity(256 + ly.lines.len() * 64);
    // 缓存格式 v4（v0.12.0）：含行级 `e`（end_ms）、`w`（逐字/逐词 words）、`source`、`wordLines`。
    // v1/v2/v3 一律视为未命中重取（v3 无来源/词级语义，旧 LRCLIB 行级缓存不能阻碍官方逐字）。
    body.push_str(&format!("{{\"v\":{K_CACHE_VERSION},\"trackKey\":"));
    push_json_string(&mut body, key);
    body.push_str(",\"title\":");
    push_json_string(&mut body, title);
    body.push_str(",\"artist\":");
    push_json_string(&mut body, artist);
    body.push_str(&format!(
        ",\"durationMs\":{duration_ms},\"synced\":{},\"source\":",
        ly.synced
    ));
    push_json_string(&mut body, &ly.source);
    let word_lines = ly.lines.iter().filter(|l| !l.words.is_empty()).count();
    body.push_str(&format!(",\"wordLines\":{word_lines},\"lines\":["));
    for (i, l) in ly.lines.iter().enumerate() {
        if i > 0 {
            body.push(',');
        }
        body.push_str(&format!("{{\"t\":{},\"e\":{},\"s\":", l.start_ms, l.end_ms));
        push_json_string(&mut body, &l.text);
        if !l.words.is_empty() {
            body.push_str(",\"w\":[");
            for (j, w) in l.words.iter().enumerate() {
                if j > 0 {
                    body.push(',');
                }
                body.push_str(&format!("{{\"t\":{},\"e\":{},\"s\":", w.start_ms, w.end_ms));
                push_json_string(&mut body, &w.text);
                body.push('}');
            }
            body.push(']');
        }
        body.push('}');
    }
    body.push_str("]}");
    // 先写临时文件再 rename：进程中途退出不会留下半截 JSON。
    let tmp = path.with_extension("json.tmp");
    let bytes = body.len();
    std::fs::write(&tmp, body.as_bytes()).map_err(|e| format!("write: {e}"))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("rename: {e}")
    })?;
    Ok(bytes)
}

/// 读磁盘缓存；`track_key` 不符 / 时长差 >20s / 文件损坏 / 旧格式（v1–v3）都当未命中。
///
/// v4（v0.12.0）= 行级 `end_ms` + 逐字/逐词 `words` + `source` + `wordLines`。
/// **行级 LRCLIB 缓存视为未命中**：它常是「官方源当时失败/网络慢」的降级结果，不能阻碍
/// 下次重新拿到官方逐字；官方行级结果（如网易云只有 LRC）可正常命中；词级结果覆盖行级。
fn disk_read_from(root: &Path, key: &str, duration_ms: u64) -> Option<Lyrics> {
    let path = disk_cache_path_in(root, key);
    let text = std::fs::read_to_string(&path).ok()?;
    let json = parse_json_text(&text).ok()?;
    if json.get("v").and_then(Json::as_f64) != Some(K_CACHE_VERSION as f64) {
        return None;
    }
    if json.get("trackKey").and_then(Json::as_str) != Some(key) {
        return None;
    }
    // 同一 track_key 但时长差 >20s：可能换了版本/缓存过期，重新请求。
    let cached_dur = json.get("durationMs").and_then(Json::as_f64).unwrap_or(0.0);
    if duration_ms > 0
        && cached_dur > 0.0
        && (duration_ms as f64 - cached_dur).abs() > K_DURATION_REJECT_MS
    {
        return None;
    }
    let lines = match json.get("lines")? {
        Json::Arr(items) => items,
        _ => return None,
    };
    let mut out: Vec<LyricLine> = Vec::with_capacity(lines.len());
    for item in lines {
        let t = item.get("t").and_then(Json::as_f64)?;
        let e = item.get("e").and_then(Json::as_f64).unwrap_or(t);
        let s = item.get("s").and_then(Json::as_str)?.to_string();
        let mut words: Vec<Word> = Vec::new();
        if let Some(Json::Arr(ws)) = item.get("w") {
            for w in ws {
                let wt = w.get("t").and_then(Json::as_f64)?;
                let we = w.get("e").and_then(Json::as_f64).unwrap_or(wt);
                let ws_text = w.get("s").and_then(Json::as_str)?.to_string();
                words.push(Word { start_ms: wt as u64, end_ms: we as u64, text: ws_text });
            }
        }
        out.push(LyricLine { start_ms: t as u64, end_ms: e as u64, text: s, words });
    }
    if out.is_empty() {
        return None;
    }
    let synced = json.get("synced").and_then(Json::as_bool).unwrap_or(false);
    let source = json.get("source").and_then(Json::as_str).unwrap_or("lrclib").to_string();
    let word_lines = out.iter().filter(|l| !l.words.is_empty()).count();
    // 行级 LRCLIB 缓存 → 视为未命中（允许重抓官方逐字；旧 v3 已因版本检查直接 miss）。
    if word_lines == 0 && source.starts_with("lrclib") {
        crate::logline!(
            "lyrics cache skip reason=line-level-lrclib source={} title='{}' lines={}",
            source,
            json.get("title").and_then(Json::as_str).unwrap_or(""),
            out.len()
        );
        return None;
    }
    Some(Lyrics { lines: out, synced, source })
}

/// 按 `config::app_dirs()` 回退链读磁盘缓存（最多 3 个候选目录）。
fn disk_read_any(key: &str, duration_ms: u64) -> Option<Lyrics> {
    for dir in crate::config::app_dirs() {
        if let Some(ly) = disk_read_from(&dir.join("lyrics"), key, duration_ms) {
            return Some(ly);
        }
    }
    None
}

/// 按回退链写磁盘缓存（第一个可写目录即止）。
fn disk_write_any(key: &str, title: &str, artist: &str, duration_ms: u64, ly: &Lyrics) -> Result<usize, String> {
    let mut last = String::from("no config dir");
    for dir in crate::config::app_dirs() {
        match disk_write_to(&dir.join("lyrics"), key, title, artist, duration_ms, ly) {
            Ok(n) => return Ok(n),
            Err(e) => last = e,
        }
    }
    Err(last)
}

// ------------------------------------------------------------------ WinHTTP（只在 worker 线程调用）

/// WinHTTP 失败原因（区分超时 / HTTP 状态 / 网络错误，决定重试与日志四态）。
#[derive(Debug)]
enum FetchErr {
    Timeout,
    Status(u16),
    Network(String),
    TooLarge,
}

impl FetchErr {
    fn is_transient(&self) -> bool {
        matches!(self, FetchErr::Timeout | FetchErr::Network(_))
    }
    fn reason(&self) -> String {
        match self {
            FetchErr::Timeout => "timeout".to_string(),
            FetchErr::Status(c) => format!("http-{c}"),
            FetchErr::Network(m) => format!("network: {m}"),
            FetchErr::TooLarge => "body-too-large".to_string(),
        }
    }
}

/// RAII：`WinHttpCloseHandle` 在 Drop 里做；错误路径不会泄漏句柄。
struct HttpHandle(*mut core::ffi::c_void);

impl HttpHandle {
    fn new(p: *mut core::ffi::c_void) -> Option<Self> {
        if p.is_null() {
            None
        } else {
            Some(Self(p))
        }
    }
}

impl Drop for HttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

/// `&str` → NUL 结尾的 UTF-16（Win32 Wide API）。
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// WinHTTP 错误码 → FetchErr（12002 = ERROR_WINHTTP_TIMEOUT）。
fn net_err(what: &str) -> FetchErr {
    let code = unsafe { GetLastError().0 };
    let _ = (code, what);
    FetchErr::Network(format!("{what} err={code}"))
}

/// 总预算检查（各阶段之间 + 读 body 循环里都要调用）。
fn check_deadline(t0: Instant) -> Result<(), FetchErr> {
    if t0.elapsed().as_millis() as u64 >= K_TIMEOUT_MS {
        Err(FetchErr::Timeout)
    } else {
        Ok(())
    }
}

/// 每次实际 HTTP 请求（含重试）的计数（汇总日志 `requests=N` 用）。
#[derive(Default)]
struct RequestStats {
    count: AtomicU32,
}

impl RequestStats {
    fn bump(&self) {
        self.count.fetch_add(1, Ordering::Relaxed);
    }
    fn count(&self) -> u32 {
        self.count.load(Ordering::Relaxed)
    }
}

/// 一次 HTTP GET 的结果（含诊断字段）。
struct HttpResponse {
    body: Vec<u8>,
    status: u16,
    bytes: usize,
    elapsed_ms: u64,
    /// true = 复用了已有 connect（串行 keep-alive）；false = 本次新建连接（含 TCP/TLS 握手）。
    reuse: bool,
}

/// 可复用的 WinHTTP 客户端。
///
/// v0.5.13 延迟修复：旧实现每个请求都 `WinHttpOpen` + `WinHttpConnect`，每次都重新
/// TCP+TLS 握手（实测 2~3s/次）。这里缓存 session/connect，**同一 host 串行请求复用
/// keep-alive 连接**（日志 `http ... reuse=1/0`）；并发首波里每个线程用独立实例
/// （WinHTTP 句柄不跨线程共享，优先保证并发正确性 —— 见 [`fetch_first_wave`]）。
struct HttpConn {
    // 先声明 connect：Drop 时先关 connect 再关 session。
    connect: Option<HttpHandle>,
    session: Option<HttpHandle>,
    host: String,
}

impl HttpConn {
    fn new() -> Self {
        Self { connect: None, session: None, host: String::new() }
    }

    /// 关掉连接（重试 / 换 host 时用；下次请求重新握手）。
    fn close(&mut self) {
        self.connect = None;
        self.session = None;
        self.host.clear();
    }

    /// HTTPS GET（WinHTTP 同步）。transient 失败时**允许快速重试一次**（`allow_retry`）。
    ///
    /// `parallel=true` 表示在并发首波线程里执行（日志区分）。每次尝试都计入 `stats`。
    /// 并发首波里只有 `/api/get`（9KB，便宜）允许重试，两个 search（177KB→gzip 后 ~14KB）
    /// 不重试：避免慢网下重试风暴把首波拖成 30s+（实测反例见 REPORT §延迟）。
    fn get(
        &mut self,
        host: &str,
        path: &str,
        deadline: Instant,
        parallel: bool,
        allow_retry: bool,
        stats: &RequestStats,
    ) -> Result<HttpResponse, FetchErr> {
        let mut attempt = 0u32;
        loop {
            attempt += 1;
            stats.bump();
            let req_start = Instant::now();
            match self.try_get(host, path, deadline, parallel, req_start) {
                Ok(r) => return Ok(r),
                Err(e) if allow_retry && e.is_transient() && attempt < K_HTTP_ATTEMPTS => {
                    crate::logline!(
                        "lyrics http retry path='{}' attempt={} reason={} elapsed_ms={}",
                        path,
                        attempt,
                        e.reason(),
                        req_start.elapsed().as_millis() as u64
                    );
                    self.close();
                    if deadline.elapsed().as_millis() as u64 + K_RETRY_DELAY_MS >= K_TIMEOUT_MS {
                        return Err(e);
                    }
                    thread::sleep(Duration::from_millis(K_RETRY_DELAY_MS));
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn try_get(
        &mut self,
        host: &str,
        path: &str,
        deadline: Instant,
        parallel: bool,
        req_start: Instant,
    ) -> Result<HttpResponse, FetchErr> {
        let thread_name = std::thread::current().name().unwrap_or("?").to_string();
        let reuse = self.connect.is_some() && self.host == host;
        let res = (|| -> Result<HttpResponse, FetchErr> {
            unsafe {
                // 1) session 复用（整个 worker 生命周期只建一次）。
                if self.session.is_none() {
                    let agent = wide(K_USER_AGENT);
                    let session = HttpHandle::new(WinHttpOpen(
                        PCWSTR::from_raw(agent.as_ptr()),
                        WINHTTP_ACCESS_TYPE_NO_PROXY,
                        PCWSTR::null(),
                        PCWSTR::null(),
                        0,
                    ))
                    .ok_or_else(|| net_err("WinHttpOpen"))?;
                    WinHttpSetTimeouts(
                        session.0,
                        K_RESOLVE_TIMEOUT_MS,
                        K_CONNECT_TIMEOUT_MS,
                        K_SEND_TIMEOUT_MS,
                        K_RECEIVE_TIMEOUT_MS,
                    )
                    .map_err(|_| net_err("WinHttpSetTimeouts"))?;
                    self.session = Some(session);
                }
                check_deadline(deadline)?;
                // 2) connect 复用：同一 host 的串行请求走同一条 keep-alive 连接。
                if !reuse {
                    self.connect = None;
                    self.host = host.to_string();
                    let host_w = wide(host);
                    let conn = HttpHandle::new(WinHttpConnect(
                        self.session.as_ref().expect("session 刚创建").0,
                        PCWSTR::from_raw(host_w.as_ptr()),
                        K_API_PORT,
                        0,
                    ))
                    .ok_or_else(|| net_err("WinHttpConnect"))?;
                    self.connect = Some(conn);
                }
                check_deadline(deadline)?;

                // 3) request（开启 gzip 解压：search 响应 ~177KB → ~14KB，延迟从 3~8s 降到 1~2s）。
                //    WinHTTP 只要设置 WINHTTP_OPTION_DECOMPRESSION，就会在读取时自动解压；
                //    Accept-Encoding 头由客户端显式带上（服务器据此压缩）。
                let verb = wide("GET");
                let object = wide(path);
                let req = HttpHandle::new(WinHttpOpenRequest(
                    self.connect.as_ref().expect("connect 刚创建").0,
                    PCWSTR::from_raw(verb.as_ptr()),
                    PCWSTR::from_raw(object.as_ptr()),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    std::ptr::null(),
                    WINHTTP_FLAG_SECURE,
                ))
                .ok_or_else(|| net_err("WinHttpOpenRequest"))?;

                let decomp_flags: u32 =
                    WINHTTP_DECOMPRESSION_FLAG_GZIP | WINHTTP_DECOMPRESSION_FLAG_DEFLATE;
                let decomp_ok = WinHttpSetOption(
                    Some(req.0 as *const core::ffi::c_void),
                    WINHTTP_OPTION_DECOMPRESSION,
                    Some(&decomp_flags.to_le_bytes()),
                )
                .is_ok();
                if !decomp_ok {
                    crate::logline!("lyrics http decompress off path='{}'（WinHttpSetOption 失败）", path);
                }
                let enc_hdr = if decomp_ok { "Accept-Encoding: gzip, deflate\r\n" } else { "" };
                let headers: Vec<u16> =
                    format!("User-Agent: {K_USER_AGENT}\r\nAccept: application/json\r\n{enc_hdr}")
                        .encode_utf16()
                        .collect();
                WinHttpAddRequestHeaders(req.0, &headers, WINHTTP_ADDREQ_FLAG_ADD)
                    .map_err(|_| net_err("WinHttpAddRequestHeaders"))?;
                check_request_deadline(req_start)?;
                WinHttpSendRequest(req.0, None, None, 0, 0, 0)
                    .map_err(|_| net_err("WinHttpSendRequest"))?;
                check_request_deadline(req_start)?;
                WinHttpReceiveResponse(req.0, std::ptr::null_mut())
                    .map_err(|_| net_err("WinHttpReceiveResponse"))?;

                // 4) 状态码 + 读完整 body（非 200 也读完，保证连接可复用）。
                let mut status: u32 = 0;
                let mut status_len: u32 = std::mem::size_of::<u32>() as u32;
                let mut index: u32 = 0;
                WinHttpQueryHeaders(
                    req.0,
                    WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                    PCWSTR::null(),
                    Some(&mut status as *mut u32 as *mut core::ffi::c_void),
                    &mut status_len,
                    &mut index,
                )
                .map_err(|_| net_err("WinHttpQueryHeaders"))?;

                let mut body: Vec<u8> = Vec::new();
                let mut buf = [0u8; 16 * 1024];
                loop {
                    check_deadline(deadline)?;
                    check_request_deadline(req_start)?;
                    let mut avail: u32 = 0;
                    WinHttpQueryDataAvailable(req.0, &mut avail)
                        .map_err(|_| net_err("WinHttpQueryDataAvailable"))?;
                    if avail == 0 {
                        break;
                    }
                    let want = avail.min(buf.len() as u32);
                    let mut read: u32 = 0;
                    WinHttpReadData(req.0, buf.as_mut_ptr() as *mut core::ffi::c_void, want, &mut read)
                        .map_err(|_| net_err("WinHttpReadData"))?;
                    if read == 0 {
                        break;
                    }
                    body.extend_from_slice(&buf[..read as usize]);
                    if body.len() > K_MAX_BODY_BYTES {
                        return Err(FetchErr::TooLarge);
                    }
                }
                let elapsed_ms = req_start.elapsed().as_millis() as u64;
                if status != 200 {
                    return Err(FetchErr::Status(status as u16));
                }
                if body.is_empty() {
                    return Err(FetchErr::Network("empty body".to_string()));
                }
                Ok(HttpResponse { bytes: body.len(), body, status: status as u16, elapsed_ms, reuse })
            }
        })();
        match &res {
            Ok(r) => crate::logline!(
                "lyrics http path='{}' thread='{}' parallel={} reuse={} status={} bytes={} elapsed_ms={}",
                path,
                thread_name,
                parallel as i32,
                r.reuse as i32,
                r.status,
                r.bytes,
                r.elapsed_ms
            ),
            Err(e) => crate::logline!(
                "lyrics http path='{}' thread='{}' parallel={} reuse={} status=error reason='{}' bytes=0 elapsed_ms={}",
                path,
                thread_name,
                parallel as i32,
                reuse as i32,
                e.reason(),
                req_start.elapsed().as_millis() as u64
            ),
        }
        res
    }
}

/// 单请求软超时检查（读 body 循环里调用；总预算另由 [`check_deadline`] 收口）。
fn check_request_deadline(req_start: Instant) -> Result<(), FetchErr> {
    if req_start.elapsed().as_millis() as u64 >= K_REQUEST_TIMEOUT_MS {
        Err(FetchErr::Timeout)
    } else {
        Ok(())
    }
}

// ------------------------------------------------------------------ 多源歌词：匹配/评分/选源（纯函数，v0.12.0）

/// 标题/歌手匹配强度（`Unknown` = 任一侧字段缺失，按弱匹配计 0 分）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MatchKind {
    Exact,
    Contains,
    Unknown,
}

impl MatchKind {
    pub(crate) fn tag(self) -> &'static str {
        match self {
            MatchKind::Exact => "exact",
            MatchKind::Contains => "contains",
            MatchKind::Unknown => "unknown",
        }
    }
}

/// 歌词来源平台（v0.12.0 多源选源用）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProviderKind {
    Qq,
    Kugou,
    Netease,
    Lrclib,
}

impl ProviderKind {
    pub(crate) fn key(self) -> &'static str {
        match self {
            ProviderKind::Qq => "qq",
            ProviderKind::Kugou => "kugou",
            ProviderKind::Netease => "netease",
            ProviderKind::Lrclib => "lrclib",
        }
    }
    pub(crate) fn is_official(self) -> bool {
        !matches!(self, ProviderKind::Lrclib)
    }
    /// 同分时的确定性先后（QQ > 网易云 > 酷狗 > LRCLIB）。
    pub(crate) fn order(self) -> u8 {
        match self {
            ProviderKind::Qq => 0,
            ProviderKind::Netease => 1,
            ProviderKind::Kugou => 2,
            ProviderKind::Lrclib => 3,
        }
    }
    /// 当前播放来源是否就是该平台。
    pub(crate) fn matches_app(self, app: &str) -> bool {
        match self {
            ProviderKind::Qq => app_kind(app) == "qq",
            ProviderKind::Kugou => app_kind(app) == "kugou",
            ProviderKind::Netease => app_kind(app) == "netease",
            ProviderKind::Lrclib => false,
        }
    }
}

/// 播放来源归类（SMTC `app_id` / debug 钩子别名）。
pub(crate) fn app_kind(app: &str) -> &'static str {
    let a = app.trim().to_ascii_lowercase();
    if a.is_empty() {
        return "unknown";
    }
    if a.contains("applemusic") || a.contains("apple") {
        "apple"
    } else if a.contains("qqmusic") || a == "qq" || a.contains("qq音乐") {
        "qq"
    } else if a.contains("kugou") || a.contains("kgmusic") || a == "kugou" || a.contains("酷狗") {
        "kugou"
    } else if a.contains("cloudmusic")
        || a.contains("netease")
        || a.contains("music.163")
        || a == "netease"
        || a.contains("网易云")
    {
        "netease"
    } else {
        "other"
    }
}

/// 一个来源返回的一首歌词（含匹配元数据；评分由 [`score_track`] 统一算）。
#[derive(Clone, Debug)]
pub(crate) struct TrackCandidate {
    pub provider: ProviderKind,
    /// `qq-qrc` / `qq-lrc` / `kugou-krc` / `netease-yrc` / `netease-lrc` / `lrclib` / `lrclib-plain`
    pub source: &'static str,
    pub lines: Vec<LyricLine>,
    pub title: String,
    pub artist: String,
    pub album: String,
    /// 候选自身时长（ms；0 = 未知）。
    pub duration_ms: u64,
    pub instrumental: bool,
    /// 纯文本（无时间轴）结果：`synced=false`、不写盘。
    pub is_plain: bool,
}

/// 版本/变体关键词（标题归一化相等时用于把 Live/纯音乐/伴奏等判成「包含」而非「精确」）。
const VARIANT_WORDS: [&str; 24] = [
    "live", "现场", "演唱会", "纯音乐", "伴奏", "清唱", "remix", "dj", "翻唱", "cover",
    "instrumental", "karaoke", "钢琴", "吉他", "演奏", "女声", "男声", "童声", "原唱", "加速",
    "降调", "升调", "铃声", "片段",
];

fn variant_mask(s: &str) -> u32 {
    let l = s.to_lowercase();
    let mut m = 0u32;
    for (i, k) in VARIANT_WORDS.iter().enumerate() {
        if l.contains(k) {
            m |= 1 << i;
        }
    }
    m
}

/// 标题匹配：归一化后相等 → `Exact`（但版本关键词不同 → `Contains`）；互相包含（≥2 字）→ `Contains`。
pub(crate) fn title_match_kind(q_title: &str, c_title: &str) -> Option<MatchKind> {
    let qt = normalize_title(q_title);
    let ct = normalize_title(c_title);
    if qt.is_empty() || ct.is_empty() {
        return None;
    }
    if qt == ct {
        return Some(if variant_mask(q_title) == variant_mask(c_title) {
            MatchKind::Exact
        } else {
            MatchKind::Contains
        });
    }
    if qt.chars().count() >= 2 && (ct.contains(&qt) || qt.contains(&ct)) {
        return Some(MatchKind::Contains);
    }
    None
}

/// 歌手匹配：归一化后相同 → `Exact`；包含（≥2 字）→ `Contains`；任一侧缺失 → `Unknown`；不匹配 → None。
pub(crate) fn artist_match_kind(q_artist: &str, c_artist: &str) -> Option<MatchKind> {
    let qa = normalize_artist(q_artist);
    let ca = normalize_artist(c_artist);
    if qa.is_empty() || ca.is_empty() {
        return Some(MatchKind::Unknown);
    }
    if qa == ca {
        return Some(MatchKind::Exact);
    }
    if qa.chars().count() >= 2 && (ca.contains(&qa) || qa.contains(&ca)) {
        return Some(MatchKind::Contains);
    }
    None
}

/// 时长差（ms）分档：≤1s 40、≤3s 32、≤6s 24、≤10s 10、≤15s 0；>15s 无档（调用方拒）。
fn duration_tier(diff_ms: u64) -> i32 {
    if diff_ms <= 1_000 {
        40
    } else if diff_ms <= 3_000 {
        32
    } else if diff_ms <= 6_000 {
        24
    } else if diff_ms <= 10_000 {
        10
    } else {
        0
    }
}

/// 时长分（供 provider 内部排序；>15s 返回 None）。
pub(crate) fn duration_points(q_dur: u64, c_dur: u64) -> Option<i32> {
    if q_dur == 0 || c_dur == 0 {
        return Some(0);
    }
    let d = q_dur.abs_diff(c_dur);
    if d > 15_000 {
        None
    } else {
        Some(duration_tier(d))
    }
}

/// 匹配分（不含词级/来源加成）。`q` 的专辑提示来自 `album_hint`（artist 拆分出的 album 或 SMTC album）。
#[derive(Clone, Copy, Debug)]
pub(crate) struct MatchScore {
    pub total: i32,
    pub title: MatchKind,
    pub artist: MatchKind,
    pub duration_score: i32,
    pub album_score: i32,
    pub diff_ms: Option<u64>,
}

/// 官方源严格匹配：标题/歌手/时长/专辑；>15s 拒、包含匹配 >10s 拒；
/// 任一侧时长未知时只接受「标题精确 + 歌手精确」（查询未给歌手时歌手可未知）。
pub(crate) fn match_score(
    q: &TrackQuery,
    album_hint: &str,
    c_title: &str,
    c_artist: &str,
    c_album: &str,
    c_duration_ms: u64,
) -> Option<MatchScore> {
    match_score_with(q, album_hint, c_title, c_artist, c_album, c_duration_ms, false)
}

fn match_score_with(
    q: &TrackQuery,
    album_hint: &str,
    c_title: &str,
    c_artist: &str,
    c_album: &str,
    c_duration_ms: u64,
    relax: bool,
) -> Option<MatchScore> {
    let title = title_match_kind(q.title, c_title)?;
    let artist = match artist_match_kind(q.artist, c_artist) {
        Some(a) => a,
        None if relax => MatchKind::Unknown,
        None => return None,
    };
    let diff_ms = if q.duration_ms > 0 && c_duration_ms > 0 {
        Some(q.duration_ms.abs_diff(c_duration_ms))
    } else {
        None
    };
    if let Some(d) = diff_ms {
        if d > 15_000 {
            return None;
        }
        // 非精确标题（Live/伴奏/包含匹配）必须更贴近：>10s 直接拒。
        if title == MatchKind::Contains && d > 10_000 {
            return None;
        }
    } else if !relax {
        if title != MatchKind::Exact {
            return None;
        }
        if !normalize_artist(q.artist).is_empty() && artist != MatchKind::Exact {
            return None;
        }
    }
    let title_score = match title {
        MatchKind::Exact => 60,
        MatchKind::Contains => 20,
        MatchKind::Unknown => 0,
    };
    let artist_score = match artist {
        MatchKind::Exact => 25,
        MatchKind::Contains => 15,
        MatchKind::Unknown => 0,
    };
    let duration_score = diff_ms.map(duration_tier).unwrap_or(0);
    let album_score = if !album_hint.trim().is_empty()
        && !c_album.trim().is_empty()
        && normalize_title(album_hint) == normalize_title(c_album)
    {
        8
    } else {
        0
    };
    Some(MatchScore {
        total: title_score + artist_score + duration_score + album_score,
        title,
        artist,
        duration_score,
        album_score,
        diff_ms,
    })
}

/// 词级覆盖统计。
#[derive(Clone, Copy, Debug, Default)]
struct WordStats {
    /// 非空文本行数。
    line_count: usize,
    /// 有逐字时间的非空行数。
    word_lines: usize,
    /// Σ词字符 == 行文本字符 的行数（渲染侧可逐字推进的行）。
    full_cover: usize,
    /// 词总数。
    words: usize,
}

impl WordStats {
    fn cover(&self) -> f32 {
        if self.line_count > 0 {
            self.full_cover as f32 / self.line_count as f32
        } else {
            0.0
        }
    }
    /// 词级分：≥5 行且覆盖 ≥50% → 50；有词但不完整 → 20；无词 → 0。
    fn word_score(&self) -> i32 {
        if self.word_lines >= 5 && self.cover() >= 0.5 {
            50
        } else if self.word_lines > 0 {
            20
        } else {
            0
        }
    }
}

fn word_stats(lines: &[LyricLine]) -> WordStats {
    let mut st = WordStats::default();
    for l in lines {
        if l.text.trim().is_empty() {
            continue;
        }
        st.line_count += 1;
        if !l.words.is_empty() {
            st.word_lines += 1;
            st.words += l.words.len();
            let wc: usize = l.words.iter().map(|w| w.text.chars().count()).sum();
            if wc == l.text.chars().count() {
                st.full_cover += 1;
            }
        }
    }
    st
}

/// 来源加成：对应 app 的官方源 +25、其它官方源 +10、LRCLIB 0。
fn source_points(provider: ProviderKind, app: &str) -> i32 {
    if provider.is_official() {
        if provider.matches_app(app) {
            25
        } else {
            10
        }
    } else {
        0
    }
}

/// 词级加成（v0.12.0 时长感知）：词级完整但版本时长差 >6s（如 286s 合唱版 vs 278s 原版）只给部分分，
/// 避免「错版逐字」压过「时长更贴近的行级」——逐字时间对不上音频比行级更糟。
fn word_bonus(st: &WordStats, diff_ms: Option<u64>) -> i32 {
    let base = st.word_score();
    if base >= 50 && diff_ms.map_or(false, |d| d > 6_000) {
        20
    } else {
        base
    }
}

/// 最终评分明细（日志里能看出「为什么选它」）。
#[derive(Clone, Copy, Debug)]
pub(crate) struct TrackScore {
    pub total: i32,
    /// 标题/歌手/时长/专辑分（不含词级/来源）。
    pub base: i32,
    pub word: i32,
    pub source: i32,
    pub title: MatchKind,
    pub artist: MatchKind,
    pub duration_score: i32,
    pub album_score: i32,
    pub diff_ms: Option<u64>,
    pub word_lines: usize,
    pub full_cover: usize,
    pub words: usize,
    pub line_count: usize,
    pub cover: f32,
}

/// 官方源评分：匹配分 + 词级 + 来源；明显不匹配返回 None（拒）。
pub(crate) fn score_track(
    q: &TrackQuery,
    album_hint: &str,
    app: &str,
    c: &TrackCandidate,
) -> Option<TrackScore> {
    let ms = match_score(q, album_hint, &c.title, &c.artist, &c.album, c.duration_ms)?;
    let st = word_stats(&c.lines);
    let word = word_bonus(&st, ms.diff_ms);
    let source = source_points(c.provider, app);
    Some(TrackScore {
        total: ms.total + word + source,
        base: ms.total,
        word,
        source,
        title: ms.title,
        artist: ms.artist,
        duration_score: ms.duration_score,
        album_score: ms.album_score,
        diff_ms: ms.diff_ms,
        word_lines: st.word_lines,
        full_cover: st.full_cover,
        words: st.words,
        line_count: st.line_count,
        cover: st.cover(),
    })
}

/// LRCLIB 结果评分：候选池已按 LRCLIB 规则严选（跨歌手/标题含时长 20s 内），这里**不拒绝**，
/// 只按同一把尺子算分（来源 0 分、艺术家不匹配 0 分、>15s 时长 0 分），便于与官方源公平比选。
fn lrclib_score(q: &TrackQuery, album_hint: &str, c: &TrackCandidate) -> Option<TrackScore> {
    let title = title_match_kind(q.title, &c.title)?;
    let artist = artist_match_kind(q.artist, &c.artist).unwrap_or(MatchKind::Unknown);
    let diff_ms = if q.duration_ms > 0 && c.duration_ms > 0 {
        Some(q.duration_ms.abs_diff(c.duration_ms))
    } else {
        None
    };
    let title_score = match title {
        MatchKind::Exact => 60,
        MatchKind::Contains => 20,
        MatchKind::Unknown => 0,
    };
    let artist_score = match artist {
        MatchKind::Exact => 25,
        MatchKind::Contains => 15,
        MatchKind::Unknown => 0,
    };
    let duration_score = diff_ms.map(duration_tier).unwrap_or(0);
    let album_score = if !album_hint.trim().is_empty()
        && !c.album.trim().is_empty()
        && normalize_title(album_hint) == normalize_title(&c.album)
    {
        8
    } else {
        0
    };
    let st = word_stats(&c.lines);
    let word = word_bonus(&st, diff_ms);
    let base = title_score + artist_score + duration_score + album_score;
    Some(TrackScore {
        total: base + word,
        base,
        word,
        source: 0,
        title,
        artist,
        duration_score,
        album_score,
        diff_ms,
        word_lines: st.word_lines,
        full_cover: st.full_cover,
        words: st.words,
        line_count: st.line_count,
        cover: st.cover(),
    })
}

/// 从候选里选最佳（纯函数）：总分高者胜；同分依次比 词级分 > 官方源 > 时长差小 > 平台固定序。
fn select_best(hits: &[(TrackCandidate, TrackScore)]) -> Option<usize> {
    hits.iter()
        .enumerate()
        .max_by(|(_, (c1, s1)), (_, (c2, s2))| {
            s1.total
                .cmp(&s2.total)
                .then_with(|| s1.word.cmp(&s2.word))
                .then_with(|| c1.provider.is_official().cmp(&c2.provider.is_official()))
                .then_with(|| {
                    let d1 = s1.diff_ms.unwrap_or(u64::MAX);
                    let d2 = s2.diff_ms.unwrap_or(u64::MAX);
                    d2.cmp(&d1) // 差小者更优
                })
                .then_with(|| c2.provider.order().cmp(&c1.provider.order()))
        })
        .map(|(i, _)| i)
}

/// 测试/调试用：构造一个候选。
#[cfg(test)]
fn test_candidate(
    provider: ProviderKind,
    source: &'static str,
    title: &str,
    artist: &str,
    album: &str,
    duration_ms: u64,
    lines: Vec<LyricLine>,
) -> TrackCandidate {
    TrackCandidate {
        provider,
        source,
        lines,
        title: title.to_string(),
        artist: artist.to_string(),
        album: album.to_string(),
        duration_ms,
        instrumental: false,
        is_plain: false,
    }
}

// ------------------------------------------------------------------ 首波并发（LRCLIB，错峰三路）

/// 首波并发的一路任务种类（线程名 + 解析分派用）。
#[derive(Clone, Copy)]
enum WaveTask {
    Get,
    SearchFields,
    SearchTitleOnly,
}

impl WaveTask {
    fn thread_name(self) -> &'static str {
        match self {
            WaveTask::Get => "mland-lyrics-get",
            WaveTask::SearchFields => "mland-lyrics-search",
            WaveTask::SearchTitleOnly => "mland-lyrics-title",
        }
    }
    fn is_get(self) -> bool {
        matches!(self, WaveTask::Get)
    }
    /// 错峰启动延迟（ms）。实测三路 TLS 同时打 Cloudflare 时其中一路会偶发 10~40s，
    /// 错峰 0/250/500ms 后变成 1.9/3.5/4.4s（仍并发、避开 burst 排队）。
    fn delay_ms(self) -> u64 {
        match self {
            WaveTask::Get => 0,
            WaveTask::SearchFields => 250,
            WaveTask::SearchTitleOnly => 500,
        }
    }
}

/// 首波收口：任一可用 synced 就提前返回 / 三路都返回。
#[derive(Clone, Copy, PartialEq, Eq)]
enum WaveEnd {
    LrclibEarly,
    AllDone,
}

/// 首波并发：`/api/get` + 结构化 search + 只带标题 search，错峰 0/250/500ms 并发发出。
fn fetch_first_wave(
    q: &TrackQuery,
    duration_ms: u64,
    t0: Instant,
    stats: Arc<RequestStats>,
) -> (Vec<Candidate>, WaveEnd) {
    let host = api_host();
    let title_only = TrackQuery { title: q.title, artist: "", duration_ms };
    let tasks: [(WaveTask, String); 3] = [
        (WaveTask::Get, get_path(q.title, q.artist, duration_ms)),
        (WaveTask::SearchFields, search_path(q.title, q.artist, false)),
        (WaveTask::SearchTitleOnly, search_path(title_only.title, title_only.artist, false)),
    ];
    crate::logline!("lyrics wave launch parallel=3 stagger_ms=0/250/500 get=1 search=1 title_only=1");
    let (tx, rx) = std::sync::mpsc::channel::<Vec<Candidate>>();
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    for (task, path) in tasks {
        let tx = tx.clone();
        let host = host.clone();
        let stats = Arc::clone(&stats);
        let done = Arc::clone(&done);
        let delay = task.delay_ms();
        let spawned = thread::Builder::new()
            .name(task.thread_name().to_string())
            .spawn(move || {
                if delay > 0 {
                    thread::sleep(Duration::from_millis(delay));
                }
                if done.load(Ordering::Relaxed) {
                    return; // 已经有可用结果，这一路不用再发请求
                }
                let mut conn = HttpConn::new();
                let mut out: Vec<Candidate> = Vec::new();
                match conn.get(&host, &path, t0, true, task.is_get(), &stats) {
                    Ok(r) => {
                        if task.is_get() {
                            if let Some(c) = parse_single_json(&r.body) {
                                out.push(c);
                            }
                        } else {
                            out = parse_search_json(&r.body);
                        }
                    }
                    // 404 = 这首没有精确记录；按「这路没结果」处理。
                    Err(FetchErr::Status(404)) => {}
                    Err(_) => {}
                }
                let _ = tx.send(out);
            });
        if let Err(e) = spawned {
            crate::logline!("lyrics wave spawn failed thread={} err={e}", task.thread_name());
        }
    }
    drop(tx);
    let mut cands: Vec<Candidate> = Vec::new();
    let mut got = 0usize;
    // v0.12.0：首波最多等到总预算前 1.5s（给 q 兜底/收口留时间；避免某一路 WinHTTP 阶段超时
    // 累加把 LRCLIB 线程卡到总预算之后，出现「整源 10s 无任何日志」）。
    let wave_deadline = t0 + Duration::from_millis(K_TIMEOUT_MS.saturating_sub(1_500));
    loop {
        if got >= 3 || Instant::now() >= wave_deadline {
            break;
        }
        match rx.recv_timeout(Duration::from_millis(25)) {
            Ok(more) => {
                got += 1;
                cands.extend(more);
                if wave_has_usable_synced(q, &cands) {
                    done.store(true, Ordering::Relaxed);
                    return (cands, WaveEnd::LrclibEarly);
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    (cands, WaveEnd::AllDone)
}

/// 首波候选池里是否已有「能匹配 + 能解析出 synced」的版本（有就提前出结果）。
fn wave_has_usable_synced(q: &TrackQuery, cands: &[Candidate]) -> bool {
    cands.iter().any(|c| score_candidate(q, c).is_some() && usable_synced_lines(c).is_some())
}

/// 串行 search（worker 的 LRCLIB 线程自己持有的连接；同 host 复用 keep-alive）；404 视为空结果。
fn run_search(
    conn: &mut HttpConn,
    q: &TrackQuery,
    use_q: bool,
    t0: Instant,
    stats: &RequestStats,
) -> Result<Vec<Candidate>, FetchErr> {
    let path = search_path(q.title, q.artist, use_q);
    match conn.get(&api_host(), &path, t0, false, true, stats) {
        Ok(r) => Ok(parse_search_json(&r.body)),
        Err(FetchErr::Status(404)) => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

// ------------------------------------------------------------------ LRCLIB 候选池 → 结果

/// LRCLIB 线程的结果（v0.12.0：由编排层统一算分/选源）。
enum LrclibOutcome {
    Synced { lines: Vec<LyricLine>, cand: Candidate },
    Plain { lines: Vec<LyricLine>, cand: Candidate },
    Instrumental,
    NotFound,
    Error(String),
}

fn lrclib_track_from_candidate(cand: &Candidate, lines: Vec<LyricLine>, is_plain: bool) -> TrackCandidate {
    TrackCandidate {
        provider: ProviderKind::Lrclib,
        source: if is_plain { "lrclib-plain" } else { "lrclib" },
        lines,
        title: cand.track.clone(),
        artist: cand.artist.clone(),
        album: cand.album.clone(),
        duration_ms: if cand.duration > 0.0 { (cand.duration * 1000.0).round() as u64 } else { 0 },
        instrumental: false,
        is_plain,
    }
}

/// 日志用：压成一行、最多 80 个字符（避免把整首 LRC 打进日志）。
fn raw_excerpt(s: &str) -> String {
    const MAX: usize = 80;
    let mut out = String::with_capacity(MAX + 8);
    let mut n = 0usize;
    for ch in s.chars() {
        if n >= MAX {
            out.push('…');
            break;
        }
        match ch {
            '\n' | '\r' => out.push('⏎'),
            '\t' => out.push(' '),
            c => out.push(c),
        }
        n += 1;
    }
    out
}

/// 候选的 `syncedLyrics` 能解析出至少一行非空文本 → `Some(行)`；否则 None（=解析失败）。
fn usable_synced_lines(c: &Candidate) -> Option<Vec<LyricLine>> {
    let raw = c.synced.as_deref()?;
    if raw.trim().is_empty() {
        return None;
    }
    let lines = parse_lrc(raw);
    if lines.iter().any(|l| !l.text.trim().is_empty()) {
        Some(lines)
    } else {
        None
    }
}

/// 带词级时间轴的行数（诊断日志用）。
fn word_line_count(lines: &[LyricLine]) -> usize {
    lines.iter().filter(|l| !l.words.is_empty()).count()
}

/// 标题归一化后严格相等（跨版本回退的硬条件：不允许「包含」匹配）。
fn title_strict_eq(q: &TrackQuery, c: &Candidate) -> bool {
    let qt = normalize_title(q.title);
    !qt.is_empty() && qt == normalize_title(&c.track)
}

/// 候选与查询是同一 artist（归一化相等或互相包含；空 artist 视为不排除）。
fn artist_matches(q: &TrackQuery, c: &Candidate) -> bool {
    let qa = normalize_artist(q.artist);
    let ca = normalize_artist(&c.artist);
    if qa.is_empty() || ca.is_empty() {
        return true;
    }
    qa == ca || (qa.chars().count() >= 2 && (ca.contains(&qa) || qa.contains(&ca)))
}

/// 时长差在 `max_diff_ms` 内；任何一边时长未知 → false（回退到其它版本时不冒险）。
fn duration_within(q: &TrackQuery, c: &Candidate, max_diff_ms: f64) -> bool {
    let d = c.duration_diff_ms(q.duration_ms);
    d.is_finite() && d <= max_diff_ms
}

/// LRCLIB 候选池 → 结果（保留跨歌手 synced 回退 / plain / Instrumental 规则；v0.12.0 不再在这里写缓存/打 fetch ok）。
fn build_lrclib_outcome(
    q: &TrackQuery,
    cands: &[Candidate],
    job: &LyricsJob,
    t0: Instant,
    stats: &RequestStats,
) -> LrclibOutcome {
    let Some(best) = pick_best(q, cands) else {
        crate::logline!(
            "lyrics provider=lrclib status=reject reason=no-match candidates={} elapsed_ms={} requests={}",
            cands.len(),
            t0.elapsed().as_millis() as u64,
            stats.count()
        );
        return LrclibOutcome::NotFound;
    };
    if best.instrumental {
        crate::logline!(
            "lyrics provider=lrclib status=instrumental title='{}' elapsed_ms={} requests={}",
            best.track,
            t0.elapsed().as_millis() as u64,
            stats.count()
        );
        return LrclibOutcome::Instrumental;
    }
    // 1) 首选候选自己带可解析 synced。
    if let Some(lines) = usable_synced_lines(best) {
        let words = word_line_count(&lines);
        crate::logline!(
            "lyrics parse source=lrclib synced_lines={} word_lines={} first_raw='{}'",
            lines.len(),
            words,
            raw_excerpt(best.synced.as_deref().unwrap_or(""))
        );
        return LrclibOutcome::Synced { lines, cand: best.clone() };
    }
    // 2) 首选有 synced 但解析不出可用行：打诊断，继续找其它版本。
    if best.has_synced() {
        let lines = parse_lrc(best.synced.as_deref().unwrap_or(""));
        crate::logline!(
            "lyrics parse failed source=lrclib synced_lines={} word_lines={} first_raw='{}' fallback=other-version",
            lines.len(),
            word_line_count(&lines),
            raw_excerpt(best.synced.as_deref().unwrap_or(""))
        );
    }
    // 3a) 同 artist 的其它 synced 版本（标题严格相等；时长差 ≤20s 或任一边未知）。
    let same_pool: Vec<Candidate> = cands
        .iter()
        .filter(|c| {
            title_strict_eq(q, c)
                && artist_matches(q, c)
                && usable_synced_lines(c).is_some()
                && (duration_within(q, c, K_DURATION_REJECT_MS) || q.duration_ms == 0 || c.duration <= 0.0)
        })
        .cloned()
        .collect();
    if let Some(alt) = pick_best(q, &same_pool) {
        if let Some(lines) = usable_synced_lines(alt) {
            crate::logline!(
                "lyrics parse source=lrclib synced_lines={} word_lines={} first_raw='{}' (same-artist alt)",
                lines.len(),
                word_line_count(&lines),
                raw_excerpt(alt.synced.as_deref().unwrap_or(""))
            );
            return LrclibOutcome::Synced { lines, cand: alt.clone() };
        }
    }
    // 3b) 跨 artist synced 回退（strict：标题完全相等 + 时长差 ≤8s）。
    let cross_pool: Vec<Candidate> = cands
        .iter()
        .filter(|c| {
            !artist_matches(q, c)
                && title_strict_eq(q, c)
                && duration_within(q, c, K_CROSS_ARTIST_SYNCED_TOL_MS)
                && usable_synced_lines(c).is_some()
        })
        .cloned()
        .collect();
    if let Some(alt) = pick_best(q, &cross_pool) {
        if let Some(lines) = usable_synced_lines(alt) {
            crate::logline!(
                "lyrics cross-artist synced fallback title='{}' artist='{}' cand_artist='{}' cand_dur={:.1}s dur_diff_ms={:.0} lines={}",
                job.title,
                job.artist,
                alt.artist,
                alt.duration,
                alt.duration_diff_ms(q.duration_ms),
                lines.len()
            );
            crate::logline!(
                "lyrics parse source=lrclib synced_lines={} word_lines={} first_raw='{}' (cross-artist)",
                lines.len(),
                word_line_count(&lines),
                raw_excerpt(alt.synced.as_deref().unwrap_or(""))
            );
            return LrclibOutcome::Synced { lines, cand: alt.clone() };
        }
    }
    // 4) plain 兜底（首选优先，再看候选池里其它 plain 版本）。
    let make_plain = |c: &Candidate| -> Option<LrclibOutcome> {
        if !c.has_plain() {
            return None;
        }
        let ly = plain_lyrics(c.plain.as_deref().unwrap_or(""));
        if ly.lines.is_empty() {
            return None;
        }
        Some(LrclibOutcome::Plain { lines: ly.lines, cand: c.clone() })
    };
    if let Some(r) = make_plain(best) {
        return r;
    }
    let plain_pool: Vec<Candidate> = cands.iter().filter(|c| c.has_plain() && !c.instrumental).cloned().collect();
    if let Some(pc) = pick_best(q, &plain_pool) {
        if let Some(r) = make_plain(pc) {
            return r;
        }
    }
    crate::logline!(
        "lyrics provider=lrclib status=reject reason=no-usable-lyrics candidates={} elapsed_ms={} requests={}",
        cands.len(),
        t0.elapsed().as_millis() as u64,
        stats.count()
    );
    LrclibOutcome::NotFound
}

/// LRCLIB 线程主流程（首波并发 → 候选池；无候选时串行 `q` 兜底）。
fn lrclib_fetch(job: &LyricsJob, q: &TrackQuery, t0: Instant, stats: &Arc<RequestStats>) -> LrclibOutcome {
    let (mut cands, wave_end) = fetch_first_wave(q, job.duration_ms, t0, Arc::clone(stats));
    let elapsed = t0.elapsed().as_millis() as u64;
    match wave_end {
        WaveEnd::LrclibEarly => {
            crate::logline!(
                "lyrics wave early_return candidates={} elapsed_ms={} requests={}",
                cands.len(),
                elapsed,
                stats.count()
            );
            return build_lrclib_outcome(q, &cands, job, t0, stats);
        }
        WaveEnd::AllDone => {}
    }
    // 三路都没带回可用 synced：有候选（如只有 plain）→ 直接候选池；无候选 → 串行全文 q 兜底。
    if cands.is_empty() {
        crate::logline!("lyrics wave empty fallback=q elapsed_ms={}", elapsed);
        let mut conn = HttpConn::new();
        match run_search(&mut conn, q, true, t0, stats) {
            Ok(found) => cands = found,
            Err(e) => {
                crate::logline!(
                    "lyrics provider=lrclib status=fail reason='{}' elapsed_ms={} requests={}",
                    e.reason(),
                    t0.elapsed().as_millis() as u64,
                    stats.count()
                );
                return LrclibOutcome::Error(e.reason());
            }
        }
    }
    if cands.is_empty() {
        crate::logline!(
            "lyrics provider=lrclib status=not-found candidates=0 elapsed_ms={} requests={}",
            t0.elapsed().as_millis() as u64,
            stats.count()
        );
        return LrclibOutcome::NotFound;
    }
    build_lrclib_outcome(q, &cands, job, t0, stats)
}

// ------------------------------------------------------------------ 编排：四路并发 + 统一选源

/// provider 线程 → 编排层的投递结果。
enum ProviderOutcome {
    Hit(TrackCandidate),
    Instrumental,
    NotFound,
    Error(String),
}

/// 测试钩子/环境开关：`MLAND_LYRICS_TEST_HOST`（LRCLIB 测试注入）或 `MLAND_LYRICS_OFFICIAL=0`
/// 时关闭官方源（保持旧 LRCLIB 网络测试的语义；生产不设置）。
fn official_disabled_by_env() -> bool {
    if std::env::var_os("MLAND_LYRICS_TEST_HOST").is_some() {
        return true;
    }
    matches!(
        std::env::var("MLAND_LYRICS_OFFICIAL").as_deref(),
        Ok("0") | Ok("off") | Ok("false") | Ok("OFF") | Ok("FALSE")
    )
}

/// 日志用来源短名。
fn provider_label(kind: ProviderKind) -> &'static str {
    kind.key()
}

/// `lyrics fetch ok` 日志里的 `requests=`（LRCLIB 请求数；官方源各自在 `lyrics http tag=…` 里）。
fn log_fetch_ok(job: &LyricsJob, cand: &TrackCandidate, score: Option<&TrackScore>, t0: Instant, lrclib_requests: u32) {
    let st = word_stats(&cand.lines);
    let elapsed = t0.elapsed().as_millis() as u64;
    let score_s = score.map(|s| s.total).unwrap_or(0);
    if cand.is_plain {
        crate::logline!(
            "lyrics fetch ok title='{}' artist='{}' synced=false lines={} source=lrclib-plain cache=memory-only elapsed_ms={} requests={} parallel=4 score={}",
            job.title,
            job.artist,
            cand.lines.len(),
            elapsed,
            lrclib_requests,
            score_s
        );
    } else {
        crate::logline!(
            "lyrics fetch ok title='{}' artist='{}' album='{}' synced=true source={} lines={} words={} word_lines={} full_cover={} duration_ms={} elapsed_ms={} requests={} parallel=4 score={}",
            job.title,
            job.artist,
            cand.album,
            cand.source,
            cand.lines.len(),
            st.words,
            st.word_lines,
            st.full_cover,
            job.duration_ms,
            elapsed,
            lrclib_requests,
            score_s
        );
    }
}

/// 缓存写盘（synced 才写；plain 不写，避免固化降级结果）。
fn log_store(job: &LyricsJob, ly: &Lyrics) {
    match disk_write_any(&job.track_key, &job.title, &job.artist, job.duration_ms, ly) {
        Ok(bytes) => crate::logline!(
            "lyrics cache store lines={} bytes={} synced={} source={} word_lines={}",
            ly.lines.len(),
            bytes,
            ly.synced,
            ly.source,
            ly.lines.iter().filter(|l| !l.words.is_empty()).count()
        ),
        Err(e) => crate::logline!("lyrics cache store failed: {e}"),
    }
}

/// 日志：命中时的「为什么选它」。
fn log_select(cand: &TrackCandidate, score: &TrackScore, app: &str, elapsed_ms: u64, n_candidates: usize) {
    crate::logline!(
        "lyrics select source={} provider={} score={} base={} word={} source={} title={} artist={} dur_score={} album_score={} diff_ms={} word_lines={} full_cover={} line_count={} words={} lines={} app={} candidates={} elapsed_ms={}",
        cand.source,
        provider_label(cand.provider),
        score.total,
        score.base,
        score.word,
        score.source,
        score.title.tag(),
        score.artist.tag(),
        score.duration_score,
        score.album_score,
        score.diff_ms.map(|d| d as i64).unwrap_or(-1),
        score.word_lines,
        score.full_cover,
        score.line_count,
        score.words,
        cand.lines.len(),
        app_kind(app),
        n_candidates,
        elapsed_ms
    );
}

/// 日志：命中时的 provider 行。
fn log_provider_hit(kind: ProviderKind, cand: &TrackCandidate, score: &TrackScore, app: &str, elapsed_ms: u64) {
    crate::logline!(
        "lyrics provider={} source={} status=ok title='{}' artist='{}' album='{}' dur_ms={} diff_ms={} lines={} word_lines={} full_cover={} words={} score={} (base={} word={} source={} album={}) app={} elapsed_ms={}",
        provider_label(kind),
        cand.source,
        cand.title,
        cand.artist,
        cand.album,
        cand.duration_ms,
        score.diff_ms.map(|d| d as i64).unwrap_or(-1),
        cand.lines.len(),
        score.word_lines,
        score.full_cover,
        score.words,
        score.total,
        score.base,
        score.word,
        score.source,
        score.album_score,
        app_kind(app),
        elapsed_ms
    );
}

/// 主抓取入口（worker 线程 / debug 钩子）。
///
/// `filter = Some(kind)` 时只跑单个源（`--test-lyrics-provider` 验收）；`use_cache=false` 时
/// 不读不写磁盘缓存（debug 钩子，保证每次真抓、且不污染用户缓存）。
fn fetch_lyrics(job: &LyricsJob, filter: Option<ProviderKind>, use_cache: bool) -> LyricsResult {
    let t0 = Instant::now();
    // 1) 磁盘缓存（v4：含 source/wordLines；LRCLIB 行级视为未命中，见 disk_read_from）。
    if use_cache {
        if let Some(ly) = disk_read_any(&job.track_key, job.duration_ms) {
            let wl = ly.lines.iter().filter(|l| !l.words.is_empty()).count();
            crate::logline!(
                "lyrics cache hit title='{}' source={} synced={} lines={} word_lines={} elapsed_ms={}",
                job.title,
                ly.source,
                ly.synced,
                ly.lines.len(),
                wl,
                t0.elapsed().as_millis() as u64
            );
            return LyricsResult::Ready(ly);
        }
    }
    // 2) 清理 SMTC 脏字段（artist 里的 `— album` / 标题空白）。
    let clean_title = clean_field(&job.title);
    let (clean_artist, album_hint) = split_artist_album(&job.artist);
    let album = if !job.album.trim().is_empty() {
        clean_field(&job.album)
    } else {
        album_hint.clone().unwrap_or_default()
    };
    let app = job.app_id.trim().to_string();
    if clean_artist != job.artist.trim() || clean_title != job.title.trim() {
        crate::logline!(
            "lyrics normalize title='{}' artist_raw='{}' artist='{}' album_hint='{}'",
            clean_title,
            job.artist,
            clean_artist,
            album_hint.as_deref().unwrap_or("")
        );
    }
    let official_on = filter.map_or(true, |f| f.is_official()) && !official_disabled_by_env();
    let lrclib_on = filter.map_or(true, |k| k == ProviderKind::Lrclib);
    let expected = (if official_on {
        match filter {
            Some(_) => 1usize,
            None => 3usize,
        }
    } else {
        0usize
    }) + lrclib_on as usize;
    crate::logline!(
        "lyrics fetch start title='{}' artist='{}' album='{}' duration_ms={} app='{}' app_kind={} key_len={} parallel={} official={} lrclib={} filter={}",
        clean_title,
        clean_artist,
        album,
        job.duration_ms,
        app,
        app_kind(&app),
        job.track_key.len(),
        expected,
        official_on as i32,
        lrclib_on as i32,
        filter.map(|k| k.key()).unwrap_or("all")
    );

    let q = TrackQuery { title: &clean_title, artist: &clean_artist, duration_ms: job.duration_ms };

    // 3) 四路并发：QQ / 酷狗 / 网易云 / LRCLIB。每个 provider 线程有界超时、结束即退出。
    let (tx, rx) = std::sync::mpsc::channel::<(ProviderKind, ProviderOutcome, u64)>();
    let mut official_total = 0usize;
    if official_on {
        for kind in [ProviderKind::Qq, ProviderKind::Kugou, ProviderKind::Netease] {
            if filter.map_or(false, |f| f != kind) {
                continue;
            }
            official_total += 1;
            let tx = tx.clone();
            let title = clean_title.clone();
            let artist = clean_artist.clone();
            let album_t = album.clone();
            let dur = job.duration_ms;
            let spawned = thread::Builder::new()
                .name(format!("mland-lyrics-{}", kind.key()))
                .spawn(move || {
                    let started = Instant::now();
                    let res: Result<TrackCandidate, String> = match kind {
                        ProviderKind::Qq => crate::qq_lyrics::fetch(
                            &title, &artist, &album_t, dur, crate::qq_lyrics::K_QQ_BUDGET_MS,
                        ),
                        ProviderKind::Kugou => crate::krc_lyrics::fetch_word_lyrics_meta(
                            &title, &artist, dur, K_OFFICIAL_BUDGET_MS,
                        )
                        .map(|p| TrackCandidate {
                            provider: ProviderKind::Kugou,
                            source: "kugou-krc",
                            lines: p.lines,
                            title: p.title,
                            artist: p.artist,
                            album: String::new(),
                            duration_ms: p.duration_ms,
                            instrumental: false,
                            is_plain: false,
                        }),
                        ProviderKind::Netease => crate::netease_lyrics::fetch(
                            &title, &artist, &album_t, dur, crate::netease_lyrics::K_NETEASE_BUDGET_MS,
                        ),
                        ProviderKind::Lrclib => Err("internal:lrclib-in-official".to_string()),
                    };
                    let outcome = match res {
                        Ok(c) => ProviderOutcome::Hit(c),
                        Err(e) => ProviderOutcome::Error(e),
                    };
                    let _ = tx.send((kind, outcome, started.elapsed().as_millis() as u64));
                });
            if let Err(e) = spawned {
                crate::logline!("lyrics provider={} status=fail reason='spawn:{e}'", kind.key());
                official_total = official_total.saturating_sub(1);
            }
        }
    }
    let lrclib_requests: Arc<RequestStats> = Arc::new(RequestStats::default());
    let lrclib_running = lrclib_on;
    if lrclib_on {
        let tx = tx.clone();
        let job_t = job.clone();
        let q_title = clean_title.clone();
        let q_artist = clean_artist.clone();
        let dur = job.duration_ms;
        let stats = Arc::clone(&lrclib_requests);
        let spawned = thread::Builder::new()
            .name("mland-lyrics-lrclib".to_string())
            .spawn(move || {
                let started = Instant::now();
                let q = TrackQuery { title: &q_title, artist: &q_artist, duration_ms: dur };
                let outcome = match lrclib_fetch(&job_t, &q, started, &stats) {
                    LrclibOutcome::Synced { lines, cand } => {
                        ProviderOutcome::Hit(lrclib_track_from_candidate(&cand, lines, false))
                    }
                    LrclibOutcome::Plain { lines, cand } => {
                        ProviderOutcome::Hit(lrclib_track_from_candidate(&cand, lines, true))
                    }
                    LrclibOutcome::Instrumental => ProviderOutcome::Instrumental,
                    LrclibOutcome::NotFound => ProviderOutcome::NotFound,
                    LrclibOutcome::Error(e) => ProviderOutcome::Error(e),
                };
                let _ = tx.send((ProviderKind::Lrclib, outcome, started.elapsed().as_millis() as u64));
            });
        if let Err(e) = spawned {
            crate::logline!("lyrics provider=lrclib status=fail reason='spawn:{e}'");
        }
    }
    drop(tx);

    // 4) 收集 + 选源。
    // 预算：官方源 4.5s；总 10s。词级命中后宽限 ≤1.5s；仅行级命中时等 LRCLIB 短宽限；
    // 官方全失败时等 LRCLIB 到总预算。
    let total_deadline = t0 + Duration::from_millis(K_TOTAL_BUDGET_MS);
    let official_deadline = t0 + Duration::from_millis(K_OFFICIAL_BUDGET_MS);
    let mut hits: Vec<(TrackCandidate, TrackScore)> = Vec::new();
    let mut fails: Vec<(ProviderKind, String)> = Vec::new();
    let mut lrclib_outcome: Option<ProviderOutcome> = None;
    let mut official_done = 0usize;
    let mut lrclib_done = !lrclib_running;
    let mut first_word_at: Option<Instant> = None;
    let mut official_finished_at: Option<Instant> = None;
    let mut timed_out_providers: Vec<ProviderKind> = Vec::new();
    let mut done_providers: Vec<ProviderKind> = Vec::new();
    // 播放来源对应的官方平台（QQ/Kugou/NetEase）：它还没回时，即使别的源已给词级，
    // 也等到它回或官方预算截止（对应平台优先；Apple Music 无对应平台 → None）。
    let app_provider: Option<ProviderKind> = match app_kind(&app) {
        "qq" => Some(ProviderKind::Qq),
        "kugou" => Some(ProviderKind::Kugou),
        "netease" => Some(ProviderKind::Netease),
        _ => None,
    }
    .filter(|p| official_on && filter.map_or(true, |f| f == *p));
    loop {
        let now = Instant::now();
        let official_finished = official_done >= official_total || now >= official_deadline;
        if official_finished && official_finished_at.is_none() {
            official_finished_at = Some(now);
        }
        let has_word = hits.iter().any(|(_, s)| s.word_lines > 0);
        let any_official_hit = hits.iter().any(|(c, _)| c.provider.is_official());
        let off_done_at = official_finished_at.unwrap_or(now);
        let app_wait =
            app_provider.map_or(false, |p| !done_providers.contains(&p)) && now < official_deadline;
        let stop = if has_word {
            // 词级命中后最多再等宽限窗（≤1.5s）给其它官方/LRCLIB 更好的结果；
            // 若 app 对应平台还没回，则等到它回或官方预算截止（对应平台优先）。
            let grace_over =
                first_word_at.map_or(false, |t| t.elapsed() >= Duration::from_millis(K_WORD_GRACE_MS));
            if grace_over && !app_wait {
                true
            } else if official_finished && (lrclib_done || !lrclib_running) && !app_wait {
                true
            } else {
                now >= total_deadline
            }
        } else if any_official_hit {
            // 行级命中：等其它官方词级；再给 LRCLIB 一个短宽限窗。
            official_finished
                && (lrclib_done || now >= off_done_at + Duration::from_millis(K_LINE_GRACE_MS))
        } else if official_finished && lrclib_done {
            true
        } else if official_finished && !lrclib_running {
            true
        } else if now >= total_deadline {
            true
        } else {
            false
        };
        if stop {
            break;
        }
        let now = Instant::now();
        let left = total_deadline.saturating_duration_since(now);
        if left.is_zero() {
            break;
        }
        let wait = left.min(Duration::from_millis(50));
        match rx.recv_timeout(wait) {
            Ok((kind, outcome, elapsed_ms)) => {
                let is_official = kind.is_official();
                match outcome {
                    ProviderOutcome::Hit(cand) => {
                        let score = if kind == ProviderKind::Lrclib {
                            lrclib_score(&q, &album, &cand)
                        } else {
                            score_track(&q, &album, &app, &cand)
                        };
                        match score {
                            Some(sc) => {
                                if is_official {
                                    log_provider_hit(kind, &cand, &sc, &app, elapsed_ms);
                                } else {
                                    crate::logline!(
                                        "lyrics provider=lrclib source={} status=ok title='{}' artist='{}' album='{}' dur_ms={} diff_ms={} lines={} word_lines={} full_cover={} words={} score={} (base={} word={} source={} album={}) app={} elapsed_ms={}",
                                        cand.source,
                                        cand.title,
                                        cand.artist,
                                        cand.album,
                                        cand.duration_ms,
                                        sc.diff_ms.map(|d| d as i64).unwrap_or(-1),
                                        cand.lines.len(),
                                        sc.word_lines,
                                        sc.full_cover,
                                        sc.words,
                                        sc.total,
                                        sc.base,
                                        sc.word,
                                        sc.source,
                                        sc.album_score,
                                        app_kind(&app),
                                        elapsed_ms
                                    );
                                }
                                if sc.word_lines > 0 && first_word_at.is_none() {
                                    first_word_at = Some(Instant::now());
                                }
                                hits.push((cand, sc));
                            }
                            None => {
                                crate::logline!(
                                    "lyrics provider={} source={} status=reject reason=no-match title='{}' artist='{}' dur_ms={} elapsed_ms={}",
                                    provider_label(kind),
                                    cand.source,
                                    cand.title,
                                    cand.artist,
                                    cand.duration_ms,
                                    elapsed_ms
                                );
                                fails.push((kind, "no-match".to_string()));
                            }
                        }
                    }
                    ProviderOutcome::Instrumental => {
                        crate::logline!("lyrics provider=lrclib status=instrumental elapsed_ms={}", elapsed_ms);
                        lrclib_outcome = Some(ProviderOutcome::Instrumental);
                    }
                    ProviderOutcome::NotFound => {
                        crate::logline!("lyrics provider={} status=not-found elapsed_ms={}", provider_label(kind), elapsed_ms);
                        if !is_official {
                            lrclib_outcome = Some(ProviderOutcome::NotFound);
                        }
                    }
                    ProviderOutcome::Error(e) => {
                        crate::logline!(
                            "lyrics provider={} status=fail reason='{}' elapsed_ms={}",
                            provider_label(kind),
                            e,
                            elapsed_ms
                        );
                        if is_official {
                            fails.push((kind, e));
                        } else {
                            lrclib_outcome = Some(ProviderOutcome::Error(e));
                        }
                    }
                }
                done_providers.push(kind);
                if is_official {
                    official_done += 1;
                } else {
                    lrclib_done = true;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    // 超时未返回的 provider（在线程 detach 后结果被丢弃；记一条可读日志）。
    if official_done < official_total {
        for kind in [ProviderKind::Qq, ProviderKind::Kugou, ProviderKind::Netease] {
            if filter.map_or(false, |f| f != kind) || !official_on {
                continue;
            }
            if !hits.iter().any(|(c, _)| c.provider == kind) && !fails.iter().any(|(k, _)| *k == kind) {
                timed_out_providers.push(kind);
            }
        }
    }
    if !timed_out_providers.is_empty() {
        let names: Vec<&str> = timed_out_providers.iter().map(|k| k.key()).collect();
        crate::logline!(
            "lyrics provider timeout pending=[{}] elapsed_ms={}",
            names.join(","),
            t0.elapsed().as_millis() as u64
        );
    }
    let elapsed_ms = t0.elapsed().as_millis() as u64;
    let lrclib_reqs = lrclib_requests.count();

    // 5) 选最佳；没有命中时按 LRCLIB 结论/错误收口。
    if hits.is_empty() {
        match lrclib_outcome {
            Some(ProviderOutcome::Instrumental) => {
                crate::logline!(
                    "lyrics fetch ok title='{}' artist='{}' instrumental=true elapsed_ms={} requests={} parallel=4",
                    job.title,
                    job.artist,
                    elapsed_ms,
                    lrclib_reqs
                );
                return LyricsResult::Instrumental;
            }
            Some(ProviderOutcome::Error(e)) => {
                crate::logline!(
                    "lyrics fetch failed title='{}' reason='{}' elapsed_ms={} requests={} parallel=4",
                    job.title,
                    e,
                    elapsed_ms,
                    lrclib_reqs
                );
                return LyricsResult::Error(e);
            }
            _ => {
                let reason = if fails.is_empty() { "not-found".to_string() } else {
                    fails.iter().map(|(k, e)| format!("{}:{}", k.key(), e)).collect::<Vec<_>>().join(",")
                };
                crate::logline!(
                    "lyrics fetch failed title='{}' reason='{}' elapsed_ms={} requests={} parallel=4",
                    job.title,
                    reason,
                    elapsed_ms,
                    lrclib_reqs
                );
                // 只跑官方源（filter / LRCLIB 被关闭）且全部失败 → 返回可读 Error（如 `qq:search:timeout`）；
                // LRCLIB 路径给出 NotFound 时按「没有歌词」收口（保持旧行为）。
                if lrclib_outcome.is_none() && !fails.is_empty() {
                    return LyricsResult::Error(reason);
                }
                return LyricsResult::NotFound;
            }
        }
    }
    let best_idx = select_best(&hits).expect("hits 非空");
    let (cand, score) = &hits[best_idx];
    log_select(cand, score, &app, elapsed_ms, hits.len());
    crate::logline!(
        "lyrics source={} lines={} word_lines={} full_cover={} words={} score={} elapsed_ms={}",
        cand.source,
        cand.lines.len(),
        score.word_lines,
        score.full_cover,
        score.words,
        score.total,
        elapsed_ms
    );
    let ly = Lyrics {
        lines: cand.lines.clone(),
        synced: !cand.is_plain,
        source: cand.source.to_string(),
    };
    if use_cache && !cand.is_plain {
        log_store(job, &ly);
    }
    log_fetch_ok(job, cand, Some(score), t0, lrclib_reqs);
    LyricsResult::Ready(ly)
}

// ------------------------------------------------------------------ debug 钩子（--test-lyrics-fetch）

/// 把 debug 输出写入 stdout 和（若设置了 `MLAND_LYRICS_DEBUG_OUT`）文件。
fn debug_emit(lines: &[String], out_path: Option<&str>) {
    for l in lines {
        println!("{l}");
    }
    if let Some(p) = out_path {
        let _ = std::fs::write(p, lines.join("\n") + "\n");
    }
}

/// `--test-lyrics-fetch "<title>|<artist>|<duration_ms>|<app>[|<album>]"`（仅 debug 构建调用）。
///
/// 同步跑一次真实抓取（不读/不写缓存），stdout 与 `MLAND_LYRICS_DEBUG_OUT` 输出：
/// 本次新增的 provider/select/词级样本日志 + 结果摘要；同时日志照常进 `mland.log`。
/// 返回进程退出码：Ready=0，其它=1，参数错误=2。
pub(crate) fn debug_cli_fetch(spec: &str, provider: Option<&str>) -> i32 {
    let parts: Vec<&str> = spec.split('|').collect();
    if parts.len() < 4 {
        eprintln!(
            "[lyrics-fetch] bad spec (want title|artist|duration_ms|app[|album]): {spec}"
        );
        return 2;
    }
    let title = parts[0].trim().to_string();
    let artist = parts[1].trim().to_string();
    let duration_ms = parts[2].trim().parse::<u64>().unwrap_or(0);
    let app = parts[3].trim().to_string();
    let album = parts.get(4).map(|s| s.trim().to_string()).unwrap_or_default();
    let filter = match provider.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("all") => None,
        Some("qq") | Some("qqmusic") => Some(ProviderKind::Qq),
        Some("kugou") | Some("kg") => Some(ProviderKind::Kugou),
        Some("netease") | Some("ne") | Some("163") => Some(ProviderKind::Netease),
        Some("lrclib") => Some(ProviderKind::Lrclib),
        Some(other) => {
            eprintln!("[lyrics-fetch] unknown provider '{other}' (qq|kugou|netease|lrclib)");
            return 2;
        }
    };
    let key = lyrics_track_key(&title, &artist, &album, duration_ms, &app);
    let job = LyricsJob {
        track_key: key,
        title: title.clone(),
        artist: artist.clone(),
        album: album.clone(),
        app_id: app.clone(),
        duration_ms,
        seq: 0,
    };
    let mut out: Vec<String> = Vec::new();
    out.push(format!(
        "[lyrics-fetch] probe title='{}' artist='{}' album='{}' duration_ms={} app='{}' app_kind={} provider={}",
        title,
        artist,
        album,
        duration_ms,
        app,
        app_kind(&app),
        filter.map(|k| k.key()).unwrap_or("all")
    ));
    // 记录日志偏移：只回显本次抓取新增的日志行。
    let log_path = crate::util::log_path();
    let before_len = log_path
        .as_ref()
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .unwrap_or(0);
    let t0 = Instant::now();
    let res = fetch_lyrics(&job, filter, false);
    let elapsed = t0.elapsed().as_millis() as u64;
    if let Some(p) = log_path.as_ref() {
        if let Ok(bytes) = std::fs::read(p) {
            let from = (before_len as usize).min(bytes.len());
            let text = String::from_utf8_lossy(&bytes[from..]);
            for line in text.lines() {
                out.push(format!("[log] {line}"));
            }
        }
    }
    match &res {
        LyricsResult::Ready(ly) => {
            let st = word_stats(&ly.lines);
            out.push(format!(
                "[lyrics-fetch] result=ready source={} synced={} lines={} word_lines={} full_cover={} words={} elapsed_ms={}",
                ly.source,
                ly.synced as i32,
                ly.lines.len(),
                st.word_lines,
                st.full_cover,
                st.words,
                elapsed
            ));
            // 词级样本：优先取 2 行正文（跳过「歌手 - 歌名」「词：xx」「曲：xx」这类片头/制作人行）。
            let is_credit = |l: &LyricLine| {
                let t = l.text.trim();
                t.contains('：')
                    || t.contains(" - ")
                    || ["作词", "作曲", "编曲", "制作", "混音", "录音", "和声", "监制", "出品", "词：", "曲："]
                        .iter()
                        .any(|k| t.starts_with(k))
            };
            let mut chosen: Vec<usize> = ly
                .lines
                .iter()
                .enumerate()
                .filter(|(_, l)| {
                    !l.words.is_empty()
                        && !l.text.trim().is_empty()
                        && l.start_ms >= 5_000
                        && !is_credit(l)
                })
                .map(|(i, _)| i)
                .take(2)
                .collect();
            if chosen.len() < 2 {
                for (i, l) in ly.lines.iter().enumerate() {
                    if chosen.contains(&i) || l.words.is_empty() || l.text.trim().is_empty() {
                        continue;
                    }
                    chosen.push(i);
                    if chosen.len() >= 2 {
                        break;
                    }
                }
            }
            for i in chosen {
                let l = &ly.lines[i];
                out.push(format!(
                    "[lyrics-fetch] sample line={i} [{},{}] text='{}' words={}",
                    l.start_ms,
                    l.end_ms,
                    l.text,
                    l.words.len()
                ));
                let mut ws: Vec<String> = Vec::new();
                for w in l.words.iter().take(24) {
                    ws.push(format!("'{}'@{}-{}", w.text, w.start_ms, w.end_ms));
                }
                out.push(format!("[lyrics-fetch] sample words={}", ws.join(" ")));
            }
            debug_emit(&out, std::env::var("MLAND_LYRICS_DEBUG_OUT").ok().as_deref());
            0
        }
        other => {
            out.push(format!(
                "[lyrics-fetch] result={} elapsed_ms={}",
                match other {
                    LyricsResult::NotFound => "not-found".to_string(),
                    LyricsResult::Instrumental => "instrumental".to_string(),
                    LyricsResult::Error(e) => format!("error:{e}"),
                    LyricsResult::Ready(_) => "ready".to_string(),
                },
                elapsed
            ));
            debug_emit(&out, std::env::var("MLAND_LYRICS_DEBUG_OUT").ok().as_deref());
            1
        }
    }
}

// ------------------------------------------------------------------ 缓存：内存 / 负缓存

/// 内存歌词缓存（上限 8 首，FIFO 淘汰）。
#[derive(Default)]
struct MemCache {
    entries: HashMap<String, Lyrics>,
    order: VecDeque<String>,
}

impl MemCache {
    fn insert(&mut self, key: String, ly: Lyrics) {
        if self.entries.contains_key(&key) {
            // 已存在：刷新 LRU 顺序，不增加条目。
            self.order.retain(|k| k != &key);
        }
        self.entries.insert(key.clone(), ly);
        self.order.push_back(key);
        while self.order.len() > K_MEM_MAX_TRACKS {
            if let Some(old) = self.order.pop_front() {
                self.entries.remove(&old);
            }
        }
    }

    fn get(&self, key: &str) -> Option<&Lyrics> {
        self.entries.get(key)
    }

    fn len(&self) -> usize {
        self.entries.len()
    }
}

/// 负缓存 / 结论缓存：Error / NotFound / Instrumental 在 10 分钟内不重复请求。
#[derive(Default)]
struct NegCache {
    entries: HashMap<String, (Instant, LyricsResult)>,
}

impl NegCache {
    fn insert(&mut self, key: &str, result: LyricsResult) {
        self.insert_at(key, result, Instant::now());
    }

    fn insert_at(&mut self, key: &str, result: LyricsResult, now: Instant) {
        self.entries.insert(key.to_string(), (now, result));
    }

    /// 命中返回结果；过期则删除并返回 None（允许重新请求）。
    fn lookup(&mut self, key: &str, now: Instant) -> Option<LyricsResult> {
        let expired = match self.entries.get(key) {
            None => return None,
            Some((t, _)) => now.saturating_duration_since(*t).as_millis() as u64 >= K_NEG_TTL_MS,
        };
        if expired {
            self.entries.remove(key);
            return None;
        }
        self.entries.get(key).map(|(_, r)| r.clone())
    }

    fn len(&self) -> usize {
        self.entries.len()
    }
}

// ------------------------------------------------------------------ worker 线程

/// 一次取歌词任务（UI → worker）。
#[derive(Clone, Debug)]
struct LyricsJob {
    track_key: String,
    title: String,
    artist: String,
    /// SMTC album（空 = 用 artist 里拆出的 album hint）。
    album: String,
    /// SMTC app id（选源时用于「对应平台优先」；空 = 未知来源）。
    app_id: String,
    duration_ms: u64,
    seq: u64,
}

#[derive(Default)]
struct LyricsShared {
    /// 待取任务：同一时刻最多 1 个，新任务直接覆盖旧的。
    pending: Option<LyricsJob>,
    stop: bool,
}

/// worker 句柄（UI 线程持有）：任务队列 + 结果通道。
struct LyricsWorker {
    shared: Arc<(Mutex<LyricsShared>, Condvar)>,
    rx: Receiver<LyricsDelivery>,
}

/// worker → UI 的结果投递。
struct LyricsDelivery {
    track_key: String,
    seq: u64,
    result: LyricsResult,
}

fn lock_shared(shared: &Arc<(Mutex<LyricsShared>, Condvar)>) -> std::sync::MutexGuard<'_, LyricsShared> {
    let (lock, _) = &**shared;
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

/// 任务是否已被新任务覆盖 / 要求退出。
fn job_is_stale(shared: &Arc<(Mutex<LyricsShared>, Condvar)>, job: &LyricsJob) -> bool {
    let g = lock_shared(shared);
    g.stop || g.pending.as_ref().map_or(false, |p| p.seq != job.seq)
}

/// 启动 `mland-lyrics` 工作线程（懒启动；进程退出随进程结束，不 join 以免拖住退出）。
fn spawn_lyrics_worker() -> Option<LyricsWorker> {
    let shared = Arc::new((Mutex::new(LyricsShared::default()), Condvar::new()));
    let (tx, rx) = std::sync::mpsc::channel::<LyricsDelivery>();
    let shared_worker = Arc::clone(&shared);
    let spawned = thread::Builder::new()
        .name("mland-lyrics".to_string())
        .spawn(move || run_lyrics_worker(shared_worker, tx));
    match spawned {
        Ok(_) => Some(LyricsWorker { shared, rx }),
        Err(e) => {
            crate::logline!("lyrics worker spawn failed: {e}");
            None
        }
    }
}

fn run_lyrics_worker(shared: Arc<(Mutex<LyricsShared>, Condvar)>, tx: Sender<LyricsDelivery>) {
    loop {
        // 等待任务（无任务时睡在 condvar 上，不轮询、不耗 CPU）。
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
        if job_is_stale(&shared, &job) {
            crate::logline!("lyrics fetch abort stale title='{}' (before)", job.title);
            continue;
        }
        let result = fetch_lyrics(&job, None, true);
        // 请求期间用户换歌 → 结果作废（不投递给 UI）。
        if job_is_stale(&shared, &job) {
            crate::logline!("lyrics fetch abort stale title='{}' (after)", job.title);
            continue;
        }
        if tx.send(LyricsDelivery { track_key: job.track_key, seq: job.seq, result }).is_err() {
            return; // UI 已经走了
        }
    }
}

// ------------------------------------------------------------------ 控制器（UI 线程接口）

/// 歌词控制器：UI 线程只调它，网络/磁盘 IO 全在 `mland-lyrics` 线程。
///
/// 用法（面板侧）：
/// ```text
/// // 换歌时（非阻塞）：
/// lyrics.request(&track_key, &state.title, &state.artist, state.duration_ms);
/// // 每帧（非阻塞）：
/// if let Some((_key, result)) = lyrics.try_take() { /* 更新 UI */ }
/// // 每帧需要高亮行时：
/// let idx = lyrics.current_index(&track_key, state.position_ms);
/// ```
pub struct LyricsController {
    mem: MemCache,
    neg: NegCache,
    worker: Option<LyricsWorker>,
    worker_failed: bool,
    /// 正在请求的 (track_key, seq)。
    pending: Option<(String, u64)>,
    seq: u64,
    /// 已出结果、等 `try_take` 取走的一次性投递。
    ready: Option<(String, LyricsResult)>,
    /// 最近一次交给 caller 的 key（同一 track 不重复投递）。
    delivered: Option<String>,
}

impl LyricsController {
    /// 新建控制器并起 `mland-lyrics` worker 线程（失败只记日志，降级为「无歌词」）。
    pub fn new() -> Self {
        let mut c = LyricsController {
            mem: MemCache::default(),
            neg: NegCache::default(),
            worker: None,
            worker_failed: false,
            pending: None,
            seq: 0,
            ready: None,
            delivered: None,
        };
        c.ensure_worker();
        c
    }

    /// **非阻塞**：请求某 track 的歌词。
    ///
    /// 内存命中 / 负缓存命中 → 直接把结果放进 `ready`（下次 `try_take` 取走）；
    /// 同一 track 正在请求 / 已交付过 → 什么都不做；否则塞任务给 worker 立即返回。
    pub fn request(&mut self, track_key: &str, title: &str, artist: &str, duration_ms: u64) {
        self.request_full(track_key, title, artist, "", duration_ms, "");
    }

    /// v0.12.0：带 album / 播放来源 app_id 的请求（`main.rs` 生产路径用；缓存键由调用方算好）。
    pub fn request_full(
        &mut self,
        track_key: &str,
        title: &str,
        artist: &str,
        album: &str,
        duration_ms: u64,
        app_id: &str,
    ) {
        self.drain();
        if track_key.is_empty() {
            return;
        }
        // 内存里已有歌词 → 直接交给 caller（不再请求/不再读盘）。
        if let Some(ly) = self.mem.get(track_key) {
            self.deliver_cached(track_key, LyricsResult::Ready(ly.clone()));
            return;
        }
        // 10 分钟内的结论（纯音乐 / 没有 / 出错）→ 直接复用，不重复请求。
        if let Some(res) = self.neg.lookup(track_key, Instant::now()) {
            self.deliver_cached(track_key, res);
            return;
        }
        if self.pending.as_ref().map_or(false, |(k, _)| k == track_key) {
            return;
        }
        if title.trim().is_empty() {
            // 没标题没法搜：按「没有歌词」处理，避免每帧重试。
            let res = LyricsResult::NotFound;
            self.neg.insert(track_key, res.clone());
            self.deliver_cached(track_key, res);
            return;
        }
        self.ensure_worker();
        let Some(worker) = &self.worker else { return };
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        {
            let (lock, cv) = &*worker.shared;
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            g.pending = Some(LyricsJob {
                track_key: track_key.to_string(),
                title: title.to_string(),
                artist: artist.to_string(),
                album: album.to_string(),
                app_id: app_id.to_string(),
                duration_ms,
                seq,
            });
            drop(g);
            cv.notify_one();
        }
        self.pending = Some((track_key.to_string(), seq));
    }

    /// **非阻塞**：取一次已完成的结果；`None` = 还没有（UI 显示占位/无歌词）。
    pub fn try_take(&mut self) -> Option<(String, LyricsResult)> {
        self.drain();
        self.ready.take()
    }

    /// 当前应高亮的行下标（二分查找）；没歌词 / 还没拿到 → 0。
    pub fn current_index(&self, track_key: &str, position_ms: u64) -> usize {
        self.mem.get(track_key).map_or(0, |ly| index_at(&ly.lines, position_ms))
    }

    fn deliver_cached(&mut self, track_key: &str, res: LyricsResult) {
        if self.delivered.as_deref() == Some(track_key) {
            return; // 这个 track 的结果已经交给 caller 了
        }
        self.delivered = Some(track_key.to_string());
        self.ready = Some((track_key.to_string(), res));
    }

    /// 把 worker 已完成的结果收进缓存（只认当前在取的那个 key/seq）。
    fn drain(&mut self) {
        let mut deliveries: Vec<LyricsDelivery> = Vec::new();
        if let Some(worker) = &self.worker {
            while let Ok(d) = worker.rx.try_recv() {
                deliveries.push(d);
            }
        }
        for d in deliveries {
            let Some((pkey, pseq)) = self.pending.clone() else { continue };
            if pkey != d.track_key || pseq != d.seq {
                continue; // 过期结果（已被新任务覆盖）
            }
            self.pending = None;
            match &d.result {
                LyricsResult::Ready(ly) => self.mem.insert(d.track_key.clone(), ly.clone()),
                // 纯音乐 / 没有 / 出错：进入 10 分钟结论缓存（不写磁盘）。
                LyricsResult::Instrumental | LyricsResult::NotFound | LyricsResult::Error(_) => {
                    self.neg.insert(&d.track_key, d.result.clone())
                }
            }
            self.delivered = Some(d.track_key.clone());
            self.ready = Some((d.track_key, d.result));
        }
    }

    fn ensure_worker(&mut self) {
        if self.worker.is_some() || self.worker_failed {
            return;
        }
        match spawn_lyrics_worker() {
            Some(w) => self.worker = Some(w),
            None => self.worker_failed = true,
        }
    }
}

impl Default for LyricsController {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for LyricsController {
    fn drop(&mut self) {
        if let Some(worker) = &self.worker {
            {
                let (lock, cv) = &*worker.shared;
                let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
                g.stop = true;
                drop(g);
                cv.notify_one();
            }
        }
    }
}

// ================================================================== 单测

#[cfg(test)]
mod tests {
    use super::*;

    // ---------------------------------------------------------- 测试辅助

    fn cand(
        track: &str,
        artist: &str,
        duration: f64,
        synced: Option<&str>,
        plain: Option<&str>,
        instrumental: bool,
    ) -> Candidate {
        Candidate {
            track: track.to_string(),
            artist: artist.to_string(),
            album: "专辑".to_string(),
            duration,
            instrumental,
            plain: plain.map(str::to_string),
            synced: synced.map(str::to_string),
        }
    }

    fn query() -> TrackQuery<'static> {
        TrackQuery { title: "稻香", artist: "周杰伦", duration_ms: 223_000 }
    }

    /// 构造期望的行（`words` 为空；end_ms 与 `fill_ends` 同口径手填）。
    fn ll(start: u64, end: u64, text: &str) -> LyricLine {
        LyricLine { start_ms: start, end_ms: end, text: text.to_string(), words: Vec::new() }
    }

    fn starts(lines: &[LyricLine]) -> Vec<u64> {
        lines.iter().map(|l| l.start_ms).collect()
    }

    fn ends(lines: &[LyricLine]) -> Vec<u64> {
        lines.iter().map(|l| l.end_ms).collect()
    }

    fn texts(lines: &[LyricLine]) -> Vec<String> {
        lines.iter().map(|l| l.text.clone()).collect()
    }

    fn word_starts(words: &[Word]) -> Vec<u64> {
        words.iter().map(|w| w.start_ms).collect()
    }

    fn word_ends(words: &[Word]) -> Vec<u64> {
        words.iter().map(|w| w.end_ms).collect()
    }

    fn word_texts(words: &[Word]) -> Vec<String> {
        words.iter().map(|w| w.text.clone()).collect()
    }

    // ---------------------------------------------------------- LRC 解析：基础格式

    #[test]
    fn parse_lrc_basic_spans() {
        let v = parse_lrc("[00:01.00]第一句\n[00:03.50]第二句\n[01:02.25]第三句\n");
        assert_eq!(v.len(), 3);
        assert_eq!(v[0], ll(1_000, 3_500, "第一句"));
        assert_eq!(v[1], ll(3_500, 62_250, "第二句"));
        assert_eq!(v[2], ll(62_250, 70_250, "第三句")); // 末行 = start + 8s
    }

    #[test]
    fn parse_lrc_mm_ss_integer() {
        let v = parse_lrc("[00:01]a\n[01:02]b\n");
        assert_eq!(starts(&v), vec![1_000, 62_000]);
        assert_eq!(texts(&v), vec!["a", "b"]);
        assert_eq!(ends(&v), vec![62_000, 70_000]);
    }

    #[test]
    fn parse_lrc_fraction_digits() {
        // 1 位 = 100ms，2 位 = 10ms，3 位 = 1ms；无小数 = 0。
        let v = parse_lrc("[00:10.5]a\n[00:10.50]b\n[00:10.500]c\n[00:10]d");
        assert_eq!(starts(&v), vec![10_000, 10_500, 10_500, 10_500]);
        // 稳定排序：[00:10] 最早，其余按文件顺序。
        assert_eq!(texts(&v), vec!["d", "a", "b", "c"]);
    }

    #[test]
    fn parse_lrc_multiple_timestamps_per_line() {
        let v = parse_lrc("[00:10.00][00:20.00]副歌\n[00:30.00]结尾");
        assert_eq!(v.len(), 3);
        assert_eq!(starts(&v), vec![10_000, 20_000, 30_000]);
        assert_eq!(texts(&v), vec!["副歌", "副歌", "结尾"]);
        assert_eq!(ends(&v), vec![20_000, 30_000, 38_000]);
    }

    #[test]
    fn parse_lrc_ignores_metadata_lines() {
        let v = parse_lrc(
            "[ti:洋葱]\n[ar:杨宗纬]\n[al:鸽子]\n[by:test]\n[length:04:38]\n[re:LRCLIB]\n[ve:1]\n[kana:]\n[tool:x]\n[00:01.00]hi\n",
        );
        assert_eq!(v.len(), 1);
        assert_eq!(v[0], ll(1_000, 9_000, "hi"));
    }

    #[test]
    fn parse_lrc_offset_applied() {
        // 正 offset：时间整体后移。
        let v = parse_lrc("[offset:+100]\n[00:01.00]hi\n");
        assert_eq!(starts(&v), vec![1_100]);
        // 负 offset：时间前移，负值截断到 0（不能倒退成负数）。
        let v = parse_lrc("[offset:-2000]\n[00:01.50]x\n[00:10.00]y\n");
        assert_eq!(starts(&v), vec![0, 8_000]);
        // 无符号数也接受。
        let v = parse_lrc("[offset:500]\n[00:01.00]z\n");
        assert_eq!(starts(&v), vec![1_500]);
        // offset 行本身不是歌词行。
        assert_eq!(v.len(), 1);
    }

    #[test]
    fn parse_lrc_keeps_blank_text_lines() {
        let v = parse_lrc("[00:01.00]a\n[00:02.00]\n[00:03.00]   \n[00:04.00]b\n");
        assert_eq!(v.len(), 4);
        assert_eq!(texts(&v), vec!["a", "", "", "b"]);
        assert_eq!(ends(&v), vec![2_000, 3_000, 4_000, 12_000]);
    }

    #[test]
    fn parse_lrc_garbage_and_empty_input() {
        assert!(parse_lrc("").is_empty());
        // 完全没有合法时间戳：乱行 / 元数据 / 坏标签 / 未闭合标签 → 空。
        assert!(parse_lrc("just some text\n[ar:x]\n[00:1x.00]bad\n[00:10.00\n").is_empty());
        // 只有元数据没有时间戳 → 空。
        assert!(parse_lrc("[ti:x]\n[offset:100]\n").is_empty());
        // `[00:10]` 是合法时间戳（10s，空文本），只有它时不算乱行。
        let v = parse_lrc("[00:10]");
        assert_eq!(v.len(), 1);
        assert_eq!(v[0], ll(10_000, 18_000, ""));
    }

    #[test]
    fn parse_lrc_sorts_by_time() {
        let v = parse_lrc("[00:30.00]c\n[00:10.00]a\n[00:20.00]b\n");
        assert_eq!(texts(&v), vec!["a", "b", "c"]);
        assert_eq!(ends(&v), vec![20_000, 30_000, 38_000]);
    }

    #[test]
    fn parse_lrc_handles_crlf() {
        let v = parse_lrc("[00:01.00]a\r\n[00:02.00]b\r\n");
        assert_eq!(texts(&v), vec!["a", "b"]);
        assert_eq!(ends(&v), vec![2_000, 10_000]);
    }

    #[test]
    fn parse_lrc_bom_and_leading_whitespace() {
        let v = parse_lrc("\u{feff}[00:01.00][00:05.00]a\n");
        assert_eq!(starts(&v), vec![1_000, 5_000]);
        let v = parse_lrc("  \t[00:02.00]b\n   [00:03.00]c\n");
        assert_eq!(starts(&v), vec![2_000, 3_000]);
        // BOM + offset + CRLF 组合。
        let v = parse_lrc("\u{feff}[offset:+100]\r\n[00:01.00]x\r\n");
        assert_eq!(starts(&v), vec![1_100]);
    }

    #[test]
    fn parse_lrc_full_width_brackets_and_inner_space() {
        let v = parse_lrc("［00:01.00］a\n[ 00:02.50 ]b\n［00:04.00]c\n");
        assert_eq!(starts(&v), vec![1_000, 2_500, 4_000]);
        assert_eq!(texts(&v), vec!["a", "b", "c"]);
    }

    // ---------------------------------------------------------- LRC 解析：帧格式 / 小时格式

    #[test]
    fn parse_lrc_frame_centiseconds() {
        // `[00:10:50]` = 10.50s（1/100 秒）；下一行 11.00s 保持单调 → 取 1/100 秒解释。
        let v = parse_lrc("[00:10:50]a\n[00:11:00]b\n");
        assert_eq!(starts(&v), vec![10_500, 11_000]);
        // 跨秒高帧值：[00:10:90] = 10.90s（若按 1/30 会变成 13.0s，时间线倒退）。
        let v = parse_lrc("[00:10:90]x\n[00:11:00]y\n");
        assert_eq!(starts(&v), vec![10_900, 11_000]);
    }

    #[test]
    fn parse_lrc_frame_one_thirtieth_fallback() {
        // 文件顺序 11.00s → 10:50：按 1/100 解释会倒退（11000 > 10500）；
        // 按 1/30 解释 = 11.000s → 11.667s，时间线单调 → 选 1/30 秒。
        let v = parse_lrc("[00:11:00]a\n[00:10:50]b\n");
        assert_eq!(starts(&v), vec![11_000, 11_667]);
    }

    #[test]
    fn parse_lrc_frame_ambiguous_defaults_to_centiseconds() {
        // ff ≤ 29 时两种解释都单调 → 默认 1/100 秒（常见写法）。
        let v = parse_lrc("[00:10:29]a\n[00:10:30]b\n");
        assert_eq!(starts(&v), vec![10_290, 10_300]);
    }

    #[test]
    fn parse_lrc_hh_mm_ss() {
        // `[hh:mm:ss.xx]`：第 3 段带小数才按小时解释。
        let v = parse_lrc("[01:02:03.45]a\n[00:00:05.5]b");
        assert_eq!(starts(&v), vec![5_500, 3_723_450]);
        assert_eq!(texts(&v), vec!["b", "a"]);
    }

    #[test]
    fn parse_lrc_three_part_integer_is_frame_not_hours() {
        // `[01:02:03]` 无小数 → 按 `mm:ss:ff` 帧格式（1m02.03s），不是 1h2m3s。
        let v = parse_lrc("[01:02:03]a");
        assert_eq!(starts(&v), vec![62_030]);
    }

    // ---------------------------------------------------------- 增强型 LRC（逐字/逐词）

    #[test]
    fn enhanced_lrc_words_basic() {
        let v = parse_lrc("[00:12.34]<00:12.34>词1<00:12.80>词2<00:13.20>词3\n[00:15.00]下一行");
        assert_eq!(v.len(), 2);
        let line = &v[0];
        assert_eq!(line.start_ms, 12_340);
        assert_eq!(line.end_ms, 15_000);
        assert_eq!(line.text, "词1词2词3"); // 标签已从 text 剥掉
        assert!(line.has_words());
        assert_eq!(line.words.len(), 3);
        assert_eq!(word_starts(&line.words), vec![12_340, 12_800, 13_200]);
        assert_eq!(word_texts(&line.words), vec!["词1", "词2", "词3"]);
        // 词 end = 下一个词 start；行内最后一词 end = 行结束。
        assert_eq!(word_ends(&line.words), vec![12_800, 13_200, 15_000]);
        assert!(!v[1].has_words());
    }

    #[test]
    fn enhanced_lrc_prefix_text_becomes_first_word() {
        let v = parse_lrc("[00:01.00]前<00:01.20>后\n[00:02.00]x");
        let line = &v[0];
        assert_eq!(line.text, "前后");
        assert_eq!(word_texts(&line.words), vec!["前", "后"]);
        assert_eq!(word_starts(&line.words), vec![1_000, 1_200]);
        assert_eq!(word_ends(&line.words), vec![1_200, 2_000]);
    }

    #[test]
    fn enhanced_lrc_english_spaces_and_clean_text() {
        let v = parse_lrc("[00:01.00]<00:01.00>Hello <00:01.50>world<00:02.00>!\n[00:03.00]x");
        let line = &v[0];
        assert_eq!(line.text, "Hello world!");
        assert_eq!(word_texts(&line.words), vec!["Hello ", "world", "!"]);
        assert_eq!(word_ends(&line.words), vec![1_500, 2_000, 3_000]);
    }

    #[test]
    fn enhanced_lrc_last_word_uses_next_line_start() {
        let v = parse_lrc("[00:01.00]<00:01.00>一<00:01.50>二\n[00:04.00]<00:04.00>三\n");
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].end_ms, 4_000);
        assert_eq!(v[0].words.last().unwrap().end_ms, 4_000);
        // 最后一行兜底 8s。
        assert_eq!(v[1].end_ms, 12_000);
        assert_eq!(v[1].words.last().unwrap().end_ms, 12_000);
    }

    #[test]
    fn enhanced_lrc_offset_applies_to_words_too() {
        let v = parse_lrc("[offset:+500]\n[00:01.00]<00:01.00>a<00:01.40>b\n[00:03.00]x");
        let line = &v[0];
        assert_eq!(line.start_ms, 1_500);
        assert_eq!(word_starts(&line.words), vec![1_500, 1_900]);
        assert_eq!(v[0].end_ms, 3_500);
        assert_eq!(v[0].words.last().unwrap().end_ms, 3_500);
    }

    #[test]
    fn enhanced_lrc_invalid_tag_kept_as_text() {
        // `<不是时间>` 不是合法词级标签 → 原样保留在 text，不生成 words。
        let v = parse_lrc("[00:01.00]a<不是时间>b\n[00:02.00]x");
        assert_eq!(v[0].text, "a<不是时间>b");
        assert!(v[0].words.is_empty());
    }

    #[test]
    fn enhanced_lrc_multiple_line_timestamps_share_words() {
        let v = parse_lrc("[00:01.00][00:10.00]<00:01.00>词1<00:01.50>词2\n[00:15.00]x");
        assert_eq!(v.len(), 3);
        assert_eq!(v[0].start_ms, 1_000);
        assert_eq!(v[1].start_ms, 10_000);
        // 两个时间点都带同一份词级时间戳（词标签是绝对时间，不随行标签平移）。
        assert_eq!(v[0].text, "词1词2");
        assert_eq!(v[1].text, "词1词2");
        assert_eq!(word_starts(&v[1].words), vec![1_000, 1_500]);
    }

    #[test]
    fn enhanced_lrc_end_to_end_sample() {
        let src = "[ti:测试]\n[offset:-50]\n[00:01.00]<00:01.00>风<00:01.30>吹<00:01.60>过\n[00:04.00]<00:04.00>海<00:04.40>面\n[00:07.00]\n";
        let v = parse_lrc(src);
        assert_eq!(v.len(), 3);
        assert_eq!(texts(&v), vec!["风吹过", "海面", ""]);
        assert_eq!(starts(&v), vec![950, 3_950, 6_950]);
        assert!(v[0].has_words() && v[1].has_words());
        assert!(!v[2].has_words());
        for line in &v {
            assert!(line.end_ms > line.start_ms, "每行 end 应大于 start");
            assert!(!line.text.contains('<') && !line.text.contains('>'), "行文本应干净");
            for w in line.words.windows(2) {
                assert!(w[0].start_ms <= w[1].start_ms, "词时间应单调");
            }
            for w in &line.words {
                assert!(w.end_ms >= w.start_ms, "词 end 应 ≥ 词 start");
                assert!(!w.text.contains('<') && !w.text.contains('>'), "词文本应干净");
            }
            if let Some(last) = line.words.last() {
                assert_eq!(last.end_ms, line.end_ms, "行内最后一词 end = 行 end");
            }
        }
    }

    // ---------------------------------------------------------- index_at / line_end_ms

    #[test]
    fn index_at_boundaries() {
        let v = vec![ll(1_000, 2_000, "a"), ll(2_000, 3_000, "b"), ll(3_000, 11_000, "c")];
        assert_eq!(index_at(&v, 0), 0);
        assert_eq!(index_at(&v, 999), 0);
        assert_eq!(index_at(&v, 1_000), 0);
        assert_eq!(index_at(&v, 1_999), 0);
        assert_eq!(index_at(&v, 2_000), 1);
        assert_eq!(index_at(&v, 2_500), 1);
        assert_eq!(index_at(&v, 3_000), 2);
        assert_eq!(index_at(&v, 999_999), 2);
        assert_eq!(index_at(&v, u64::MAX), 2);
    }

    #[test]
    fn index_at_empty_and_single() {
        assert_eq!(index_at(&[], 0), 0);
        assert_eq!(index_at(&[], 12_345), 0);
        let one = vec![ll(5_000, 13_000, "x")];
        assert_eq!(index_at(&one, 0), 0);
        assert_eq!(index_at(&one, 5_000), 0);
        assert_eq!(index_at(&one, 9_000), 0);
    }

    #[test]
    fn index_at_matches_linear_scan() {
        // 与线性扫描交叉验证（防手写二分边界错）。
        let lines: Vec<LyricLine> =
            (0..50).map(|i| LyricLine { start_ms: i * 1_000, end_ms: i * 1_000 + 1_000, text: format!("l{i}"), words: Vec::new() }).collect();
        for pos in (0..55_000).step_by(137) {
            let mut expect = 0usize;
            for (i, l) in lines.iter().enumerate() {
                if l.start_ms <= pos {
                    expect = i;
                }
            }
            assert_eq!(index_at(&lines, pos), expect, "pos={pos}");
        }
    }

    #[test]
    fn line_end_ms_matches_filled_ends() {
        let lines = vec![ll(1_000, 2_000, "a"), ll(2_000, 3_000, "b"), ll(3_000, 11_000, "c")];
        assert_eq!(line_end_ms(&lines, 0), 2_000);
        assert_eq!(line_end_ms(&lines, 1), 3_000);
        assert_eq!(line_end_ms(&lines, 2), 11_000); // 末行 start + 8s
        assert_eq!(line_end_ms(&lines, 3), 0); // 越界
        assert_eq!(line_end_ms(&[], 0), 0);
    }

    #[test]
    fn line_end_ms_duplicate_starts_never_goes_backwards() {
        let lines = vec![ll(5_000, 5_000, "a"), ll(5_000, 13_000, "b")];
        assert_eq!(line_end_ms(&lines, 0), 5_000);
        assert_eq!(line_end_ms(&lines, 1), 13_000);
    }

    // ---------------------------------------------------------- artist 脏字段清理

    #[test]
    fn split_artist_album_handles_apple_music_dirty_artist() {
        assert_eq!(
            split_artist_album("杨宗纬 — 鸽子"),
            ("杨宗纬".to_string(), Some("鸽子".to_string()))
        );
        assert_eq!(
            split_artist_album("周杰伦 - 魔杰座"),
            ("周杰伦".to_string(), Some("魔杰座".to_string()))
        );
        assert_eq!(split_artist_album("A – B"), ("A".to_string(), Some("B".to_string())));
        assert_eq!(
            split_artist_album("周杰伦 － 魔杰座"),
            ("周杰伦".to_string(), Some("魔杰座".to_string()))
        );
        assert_eq!(
            split_artist_album("  杨宗纬 — 鸽子  "),
            ("杨宗纬".to_string(), Some("鸽子".to_string()))
        );
        // 无空格连字符 / 斜杠 / 单名不能拆。
        for raw in ["Jay-Z", "A-Lin", "AC/DC", "Beyoncé", "周杰伦"] {
            assert_eq!(split_artist_album(raw), (raw.to_string(), None), "raw={raw}");
        }
        // 右侧为空 → 只留 artist。
        assert_eq!(split_artist_album("杨宗纬 — "), ("杨宗纬".to_string(), None));
        assert_eq!(split_artist_album(""), (String::new(), None));
    }

    #[test]
    fn clean_field_strips_bom_and_fullwidth_space() {
        assert_eq!(clean_field("\u{feff} 洋葱\u{3000}"), "洋葱");
        assert_eq!(clean_field("  Bohemian Rhapsody "), "Bohemian Rhapsody");
    }

    #[test]
    fn usable_synced_lines_requires_parseable_text() {
        let plain_only = cand("洋葱", "杨宗纬", 278.0, None, Some("a\nb"), false);
        assert!(usable_synced_lines(&plain_only).is_none());
        let bad = cand("洋葱", "杨宗纬", 278.0, Some("这不是 LRC\n[ti:x]\n[00:xx]"), None, false);
        assert!(usable_synced_lines(&bad).is_none());
        let good = cand("洋葱", "杨宗纬", 278.0, Some("[00:01.00]<00:01.00>词<00:01.50>二\n"), None, false);
        let lines = usable_synced_lines(&good).expect("应能解析");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].words.len(), 2);
        assert_eq!(word_line_count(&lines), 1);
    }

    #[test]
    fn cross_artist_fallback_conditions() {
        let q = TrackQuery { title: "洋葱", artist: "杨宗纬", duration_ms: 278_000 };
        let other = cand("洋葱", "平安", 276.0, Some("[00:01.00]x"), None, false);
        assert!(title_strict_eq(&q, &other));
        assert!(!artist_matches(&q, &other));
        assert!(duration_within(&q, &other, K_CROSS_ARTIST_SYNCED_TOL_MS));
        // 时长差 9s > 8s → 跨歌手回退不可用（但同 artist 的 20s 口径仍算近）。
        let far = cand("洋葱", "平安", 287.0, Some("[00:01.00]x"), None, false);
        assert!(!duration_within(&q, &far, K_CROSS_ARTIST_SYNCED_TOL_MS));
        assert!(duration_within(&q, &far, K_DURATION_REJECT_MS));
        // 标题只「包含」不算严格相等（跨歌手回退必须完全相等）。
        let live = cand("洋葱 Live", "平安", 276.0, Some("[00:01.00]x"), None, false);
        assert!(!title_strict_eq(&q, &live));
        // 未知时长不能用于跨歌手回退。
        let unknown = cand("洋葱", "平安", 0.0, Some("[00:01.00]x"), None, false);
        assert!(!duration_within(&q, &unknown, K_CROSS_ARTIST_SYNCED_TOL_MS));
        // 同一 artist（带括号后缀）仍算同一人。
        let same = cand("洋葱", "杨宗纬 (Aska Yang)", 278.0, Some("[00:01.00]x"), None, false);
        assert!(artist_matches(&q, &same));
    }

    #[test]
    fn raw_excerpt_limits_and_flattens() {
        let s = "[00:01.00]第一行\n[00:02.00]第二行\r\n";
        let out = raw_excerpt(s);
        assert!(out.contains('⏎'));
        assert!(!out.contains('\n') && !out.contains('\r'));
        let long = "词".repeat(200);
        let out = raw_excerpt(&long);
        assert_eq!(out.chars().count(), 81); // 80 字 + 省略号
        assert!(out.ends_with('…'));
    }

    // ---------------------------------------------------------- 多源选源/评分（v0.12.0）

    /// 造一条带逐字时间的行：`parts` 为 `(词文本, start, end)`；行文本 = Σ词文本（覆盖一致）。
    fn line_with_words(start: u64, end: u64, parts: &[(&str, u64, u64)]) -> LyricLine {
        let words: Vec<Word> = parts
            .iter()
            .map(|(t, s, e)| Word { start_ms: *s, end_ms: *e, text: (*t).to_string() })
            .collect();
        let text = parts.iter().map(|(t, _, _)| *t).collect::<String>();
        LyricLine { start_ms: start, end_ms: end, text, words }
    }

    /// `n` 行、每行 2 个词（覆盖 100%）的逐字歌词。
    fn worded_lines(n: usize) -> Vec<LyricLine> {
        (0..n)
            .map(|i| {
                let s = i as u64 * 1_000;
                line_with_words(s, s + 900, &[("甲", s, s + 400), ("乙", s + 400, s + 900)])
            })
            .collect()
    }

    /// `n` 行、只有行级时间（无 words）。
    fn line_only_lines(n: usize) -> Vec<LyricLine> {
        (0..n)
            .map(|i| LyricLine {
                start_ms: i as u64 * 1_000,
                end_ms: i as u64 * 1_000 + 900,
                text: "甲".to_string(),
                words: Vec::new(),
            })
            .collect()
    }

    fn tquery<'a>(title: &'a str, artist: &'a str, dur: u64) -> TrackQuery<'a> {
        TrackQuery { title, artist, duration_ms: dur }
    }

    #[test]
    fn cache_version_is_v4_with_source_and_words() {
        assert_eq!(K_CACHE_VERSION, 4, "v4 缓存含 source/wordLines；旧缓存视为 miss 重取");
    }

    #[test]
    fn word_stats_and_word_score_thresholds() {
        let full = word_stats(&worded_lines(5));
        assert_eq!(full.line_count, 5);
        assert_eq!(full.word_lines, 5);
        assert_eq!(full.full_cover, 5);
        assert_eq!(full.words, 10);
        assert_eq!(full.word_score(), 50, "≥5 行且覆盖 100% → 词级满分");

        // 只有 4 行有词 → 不足 5 行，只给部分分。
        let few = word_stats(&worded_lines(4));
        assert_eq!(few.word_score(), 20);

        // 覆盖不足 50%：10 行里只有 2 行有词 → 20。
        let mut mixed = worded_lines(2);
        mixed.extend(line_only_lines(8));
        let st = word_stats(&mixed);
        assert_eq!(st.line_count, 10);
        assert_eq!(st.word_lines, 2);
        assert_eq!(st.full_cover, 2);
        assert_eq!(st.word_score(), 20);

        // 行级（无 words）→ 0。
        let none = word_stats(&line_only_lines(6));
        assert_eq!(none.word_lines, 0);
        assert_eq!(none.word_score(), 0);

        // 词字符与行文本不一致（无法逐字擦除）→ 不算 full_cover。
        let bad = vec![LyricLine {
            start_ms: 0,
            end_ms: 1_000,
            text: "甲乙丙".to_string(),
            words: vec![Word { start_ms: 0, end_ms: 500, text: "甲".into() }],
        }];
        let bst = word_stats(&bad);
        assert_eq!(bst.word_lines, 1);
        assert_eq!(bst.full_cover, 0);
        assert_eq!(bst.word_score(), 20, "有词但覆盖不完整 → 部分分");
    }

    #[test]
    fn title_matching_distinguishes_variants() {
        assert_eq!(title_match_kind("蜘蛛", "蜘蛛"), Some(MatchKind::Exact));
        assert_eq!(title_match_kind("蜘蛛", "蜘蛛 (纯音乐)"), Some(MatchKind::Contains));
        assert_eq!(title_match_kind("蒙娜丽莎的眼泪", "蒙娜丽莎的眼泪 (Live)"), Some(MatchKind::Contains));
        assert_eq!(title_match_kind("Coming Home", "coming home"), Some(MatchKind::Exact));
        assert_eq!(title_match_kind("晴天", "晴天 (原唱 周杰伦)"), Some(MatchKind::Contains));
        // 两边都带同一个版本词 → 仍算 Exact。
        assert_eq!(title_match_kind("晴天 (Live)", "晴天 (Live)"), Some(MatchKind::Exact));
        // 标题包含（≥2 字）→ 包含；完全不相关 → None。
        assert_eq!(title_match_kind("晴天", "晴天:从前从前有个人爱你很久"), Some(MatchKind::Contains));
        assert_eq!(title_match_kind("晴天", "稻香"), None);
        // 1 字标题不做「包含」匹配。
        assert_eq!(title_match_kind("冬", "冬天的秘密"), None);
    }

    #[test]
    fn artist_matching_rules() {
        assert_eq!(artist_match_kind("林志炫", "林志炫"), Some(MatchKind::Exact));
        assert_eq!(artist_match_kind("杨宗纬", "杨宗纬/沙一汀EL/霓虹花园"), Some(MatchKind::Contains));
        assert_eq!(artist_match_kind("周杰伦", "Jay"), None);
        assert_eq!(artist_match_kind("", "林志炫"), Some(MatchKind::Unknown));
        assert_eq!(artist_match_kind("林志炫", ""), Some(MatchKind::Unknown));
    }

    #[test]
    fn duration_tiers_and_reject() {
        assert_eq!(duration_points(266_000, 266_000), Some(40));
        assert_eq!(duration_points(266_000, 266_900), Some(40), "≤1s");
        assert_eq!(duration_points(266_000, 268_000), Some(32), "≤3s");
        assert_eq!(duration_points(266_000, 271_000), Some(24), "≤6s");
        assert_eq!(duration_points(266_000, 275_000), Some(10), "≤10s");
        assert_eq!(duration_points(266_000, 280_000), Some(0), "≤15s");
        assert_eq!(duration_points(266_000, 282_000), None, ">15s 拒绝");
        assert_eq!(duration_points(0, 266_000), Some(0), "未知时长不按差拒");
        // match_score：包含匹配 >10s 拒；>15s 拒；未知时长要求标题+歌手精确。
        let q = tquery("晴天", "周杰伦", 269_000);
        assert!(match_score(&q, "", "晴天", "周杰伦", "", 269_500).is_some());
        assert!(match_score(&q, "", "晴天", "周杰伦", "", 285_000).is_none(), ">15s");
        assert!(match_score(&q, "", "晴天 (Live)", "周杰伦", "", 282_000).is_none(), "包含且 >10s");
        assert!(match_score(&q, "", "晴天 (Live)", "周杰伦", "", 272_000).is_some(), "包含且 ≤10s");
        assert!(match_score(&q, "", "晴天", "周杰伦", "", 0).is_some(), "未知时长：精确标题+精确歌手可接受");
        assert!(match_score(&q, "", "晴天 (Live)", "周杰伦", "", 0).is_none(), "未知时长：包含/变体标题拒绝");
        assert!(match_score(&q, "", "晴天", "周杰伦/某人", "", 0).is_none(), "未知时长：歌手只收精确（包含不算）");
        assert!(match_score(&q, "", "晴天", "林俊杰", "", 0).is_none(), "未知时长：歌手不匹配拒绝");
        assert!(match_score(&tquery("晴天", "", 269_000), "", "晴天", "", "", 0).is_some(), "查询未给歌手时可未知");
    }

    #[test]
    fn score_track_prefers_word_level_and_app_source() {
        let q = tquery("蜘蛛", "林志炫", 261_000);
        let qq_word = test_candidate(
            ProviderKind::Qq, "qq-qrc", "蜘蛛", "林志炫", "蒙娜丽莎的眼泪", 266_000, worded_lines(6),
        );
        let netease_word = test_candidate(
            ProviderKind::Netease, "netease-yrc", "蜘蛛", "林志炫", "蒙娜丽莎的眼泪 豪华典藏版", 261_619,
            worded_lines(6),
        );
        let netease_line = test_candidate(
            ProviderKind::Netease, "netease-lrc", "蜘蛛", "林志炫", "蒙娜丽莎的眼泪 豪华典藏版", 261_619,
            line_only_lines(6),
        );
        // Apple Music：无 app 偏好 → 时长更近的网易云 YRC 胜 QQ（差 5s）。
        let qq_s = score_track(&q, "", "AppleInc.AppleMusicWin_nzyj5cx40ttqa!App", &qq_word).unwrap();
        let ne_s = score_track(&q, "", "AppleInc.AppleMusicWin_nzyj5cx40ttqa!App", &netease_word).unwrap();
        assert_eq!(qq_s.diff_ms, Some(5_000));
        assert_eq!(ne_s.diff_ms, Some(619));
        assert_eq!(qq_s.total, 60 + 25 + 24 + 50 + 10);
        assert_eq!(ne_s.total, 60 + 25 + 40 + 50 + 10);
        assert!(ne_s.total > qq_s.total, "Apple Music 应按匹配质量选网易云 YRC");
        // 同曲同匹配：词级（网易云 YRC）胜行级（网易云 LRC）。
        let ne_line_s = score_track(&q, "", "AppleInc.AppleMusicWin_nzyj5cx40ttqa!App", &netease_line).unwrap();
        assert_eq!(ne_line_s.word, 0);
        assert!(ne_s.total > ne_line_s.total);
        // 对应平台 app 优先：QQ 音乐播放 266s《蜘蛛》→ QQ QRC（diff 0）胜网易云 YRC。
        let q2 = tquery("蜘蛛", "林志炫", 266_000);
        let qq_s2 = score_track(&q2, "", "com.tencent.QQMusic", &qq_word).unwrap();
        let ne_s2 = score_track(&q2, "", "com.tencent.QQMusic", &netease_word).unwrap();
        assert_eq!(qq_s2.total, 60 + 25 + 40 + 50 + 25);
        assert_eq!(ne_s2.total, 60 + 25 + 24 + 50 + 10, "QQ 266s vs 网易云 261.6s 差 4.4s → 24 分档");
        assert!(qq_s2.total > ne_s2.total, "QQ 来源应优先 QQ QRC");
        // 不匹配直接拒。
        let wrong = test_candidate(
            ProviderKind::Qq, "qq-qrc", "稻香", "周杰伦", "", 223_000, worded_lines(6),
        );
        assert!(score_track(&q, "", "com.tencent.QQMusic", &wrong).is_none());
        // 明显异版（>15s）即使 app 对应也拒。
        let far = test_candidate(
            ProviderKind::Qq, "qq-qrc", "蜘蛛", "林志炫", "", 300_000, worded_lines(6),
        );
        assert!(score_track(&q, "", "com.tencent.QQMusic", &far).is_none());
    }

    #[test]
    fn select_best_prefers_word_then_official_then_lower_diff() {
        let q = tquery("洋葱", "杨宗纬", 278_000);
        let qq = test_candidate(ProviderKind::Qq, "qq-qrc", "洋葱", "杨宗纬", "鸽子", 278_000, worded_lines(6));
        let kugou = test_candidate(ProviderKind::Kugou, "kugou-krc", "洋葱", "杨宗纬", "", 278_560, worded_lines(6));
        let lrclib = test_candidate(ProviderKind::Lrclib, "lrclib", "洋葱", "杨宗纬", "鸽子", 278_400, line_only_lines(6));
        let app = "AppleInc.AppleMusicWin_nzyj5cx40ttqa!App";
        let mut hits: Vec<(TrackCandidate, TrackScore)> = Vec::new();
        for c in [&qq, &kugou, &lrclib] {
            let s = if c.provider.is_official() {
                // 空 album hint：QQ 与酷狗同分（都 40 分档、都官方、都词级）→ 时长差更小者胜。
                score_track(&q, "", app, c).unwrap()
            } else {
                lrclib_score(&q, "", c).unwrap()
            };
            hits.push((c.clone(), s));
        }
        let idx = select_best(&hits).unwrap();
        assert_eq!(hits[idx].0.source, "qq-qrc", "Apple Music：QQ 278s 精确命中 + 词级 → 胜出");
        // QQ 与酷狗同分（都 40 分档）→ 时长差更小的 QQ 胜。
        assert_eq!(hits[0].1.total, hits[1].1.total);
        assert_eq!(hits[0].1.total, 185);
        assert!(hits[0].1.diff_ms.unwrap() < hits[1].1.diff_ms.unwrap());
        // 词级优先：LRCLIB 词级（增强 LRC）胜官方行级。
        let q2 = tquery("晴天", "周杰伦", 269_000);
        let off_line = test_candidate(ProviderKind::Qq, "qq-lrc", "晴天", "周杰伦", "叶惠美", 269_000, line_only_lines(6));
        let lrc_word = test_candidate(ProviderKind::Lrclib, "lrclib", "晴天", "周杰伦", "叶惠美", 269_000, worded_lines(6));
        let mut hits2: Vec<(TrackCandidate, TrackScore)> = Vec::new();
        hits2.push((off_line.clone(), score_track(&q2, "叶惠美", app, &off_line).unwrap()));
        hits2.push((lrc_word.clone(), lrclib_score(&q2, "叶惠美", &lrc_word).unwrap()));
        assert_eq!(hits2[0].1.total, 60 + 25 + 40 + 0 + 10 + 8);
        assert_eq!(hits2[1].1.total, 60 + 25 + 40 + 50 + 0 + 8);
        assert_eq!(hits2[select_best(&hits2).unwrap()].0.source, "lrclib", "词级 LRCLIB 胜官方行级");
        // 同分且同级：官方胜 LRCLIB。
        let off_line2 = test_candidate(ProviderKind::Qq, "qq-lrc", "晴天", "周杰伦", "", 269_000, line_only_lines(6));
        let lrc_line2 = test_candidate(ProviderKind::Lrclib, "lrclib", "晴天", "周杰伦", "", 269_000, line_only_lines(6));
        let mut hits3: Vec<(TrackCandidate, TrackScore)> = Vec::new();
        hits3.push((off_line2.clone(), score_track(&q2, "", app, &off_line2).unwrap()));
        hits3.push((lrc_line2.clone(), lrclib_score(&q2, "", &lrc_line2).unwrap()));
        assert_eq!(hits3[0].1.total, 60 + 25 + 40 + 0 + 10);
        assert_eq!(hits3[1].1.total, 60 + 25 + 40 + 0 + 0);
        assert_eq!(hits3[select_best(&hits3).unwrap()].0.provider, ProviderKind::Qq, "同分官方优先");
    }

    #[test]
    fn app_kind_recognizes_players() {
        assert_eq!(app_kind("AppleInc.AppleMusicWin_nzyj5cx40ttqa!App"), "apple");
        assert_eq!(app_kind("com.tencent.QQMusic"), "qq");
        assert_eq!(app_kind("QQMusic.exe"), "qq");
        assert_eq!(app_kind("kugou"), "kugou");
        assert_eq!(app_kind("KuGouMusic.exe"), "kugou");
        assert_eq!(app_kind("cloudmusic.exe"), "netease");
        assert_eq!(app_kind("com.netease.cloudmusic"), "netease");
        assert_eq!(app_kind("Spotify.exe"), "other");
        assert_eq!(app_kind(""), "unknown");
    }

    #[test]
    fn word_level_version_mismatch_does_not_beat_much_closer_line_level() {
        // 实测场景（QQ 失败时）：QQ 只回 286s 合唱版（词级、artist 包含、diff 8s），
        // 网易云回 278.4s 原版（行级、artist 精确、diff 0.4s）→ 应选时长贴近的网易云行级，
        // 而不是 8s 错版的逐字（逐字时间对不上音频比行级更糟）。
        let q = tquery("洋葱", "杨宗纬", 278_000);
        let app = "AppleInc.AppleMusicWin_nzyj5cx40ttqa!App";
        let qq_collab = test_candidate(
            ProviderKind::Qq, "qq-qrc", "洋葱", "杨宗纬/白小白", "鸽子", 286_000, worded_lines(6),
        );
        let ne_lrc = test_candidate(
            ProviderKind::Netease, "netease-lrc", "洋葱", "杨宗纬", "鸽子", 278_400, line_only_lines(6),
        );
        let qs = score_track(&q, "", app, &qq_collab).unwrap();
        let ns = score_track(&q, "", app, &ne_lrc).unwrap();
        assert_eq!(qs.diff_ms, Some(8_000));
        assert_eq!(qs.word, 20, "diff>6s 的词级只给部分分");
        assert_eq!(qs.total, 60 + 15 + 10 + 20 + 10);
        assert_eq!(ns.total, 60 + 25 + 40 + 0 + 10);
        assert!(ns.total > qs.total, "更贴近的网易云行级应胜 8s 错版逐字");
        let mut hits = vec![(qq_collab, qs), (ne_lrc, ns)];
        assert_eq!(hits[select_best(&hits).unwrap()].0.source, "netease-lrc");
        // 同一版本（diff 0）时词级仍优先（总原则不变）。
        let qq_ok = test_candidate(
            ProviderKind::Qq, "qq-qrc", "洋葱", "杨宗纬", "鸽子", 278_000, worded_lines(6),
        );
        let qok = score_track(&q, "", app, &qq_ok).unwrap();
        assert_eq!(qok.word, 50);
        assert_eq!(qok.total, 185);
        hits[0] = (qq_ok, qok);
        assert_eq!(hits[select_best(&hits).unwrap()].0.source, "qq-qrc");
    }

    // ---------------------------------------------------------- URL 编码

    #[test]
    fn percent_encode_chinese_and_spaces() {
        assert_eq!(
            percent_encode("稻香 周杰伦"),
            "%E7%A8%BB%E9%A6%99%20%E5%91%A8%E6%9D%B0%E4%BC%A6"
        );
        assert_eq!(percent_encode("a&b=c?d/e#f"), "a%26b%3Dc%3Fd%2Fe%23f");
    }

    #[test]
    fn percent_encode_keeps_unreserved() {
        assert_eq!(percent_encode("AZaz09-._~"), "AZaz09-._~");
        assert_eq!(percent_encode(""), "");
    }

    #[test]
    fn search_path_builder() {
        assert_eq!(search_path("稻香", "周杰伦", false), "/api/search?track_name=%E7%A8%BB%E9%A6%99&artist_name=%E5%91%A8%E6%9D%B0%E4%BC%A6");
        assert_eq!(search_path("稻香", "周杰伦", true), "/api/search?q=%E7%A8%BB%E9%A6%99%20%E5%91%A8%E6%9D%B0%E4%BC%A6");
        // 艺术家缺失时只带标题，不生成 `artist_name=` 空参数。
        assert_eq!(search_path("Song", "  ", false), "/api/search?track_name=Song");
        assert_eq!(search_path("Song", "", true), "/api/search?q=Song");
        // 清理后的 artist（`杨宗纬 — 鸽子` → `杨宗纬`）拼出的 q 不含专辑后缀。
        assert_eq!(
            search_path("洋葱", &split_artist_album("杨宗纬 — 鸽子").0, true),
            "/api/search?q=%E6%B4%8B%E8%91%B1%20%E6%9D%A8%E5%AE%97%E7%BA%AC"
        );
    }

    // ---------------------------------------------------------- 标题/艺术家归一化 + 评分

    #[test]
    fn normalize_title_strips_case_space_brackets() {
        assert_eq!(normalize_title("  Dao Xiang (Live)  "), "daoxiang");
        assert_eq!(normalize_title("Dào Xiāng【伴奏】"), "dàoxiāng");
        assert_eq!(normalize_title("Song (feat. X) [Remix]"), "song");
        assert_eq!(normalize_title("稻香"), "稻香");
        assert_eq!(normalize_title("洋葱 (Live)"), normalize_title(" 洋葱 "));
    }

    #[test]
    fn normalize_artist_strips_punctuation() {
        assert_eq!(normalize_artist("杨宗纬 (Aska Yang)"), normalize_artist("杨宗纬askayang"));
        assert_eq!(normalize_artist("Jay-Z"), "jayz");
    }

    #[test]
    fn score_duration_tolerance() {
        let q = query();
        let exact = cand("稻香", "周杰伦", 223.0, Some("[00:01.00]x"), None, false);
        let within6 = cand("稻香", "周杰伦", 228.0, Some("[00:01.00]x"), None, false); // 差 5s
        let within20 = cand("稻香", "周杰伦", 240.0, Some("[00:01.00]x"), None, false); // 差 17s
        let far = cand("稻香", "周杰伦", 250.0, Some("[00:01.00]x"), None, false); // 差 27s，标题一致 → 保留但低分
        let s_exact = score_candidate(&q, &exact).unwrap();
        let s_6 = score_candidate(&q, &within6).unwrap();
        let s_20 = score_candidate(&q, &within20).unwrap();
        let s_far = score_candidate(&q, &far).unwrap();
        // ≤6s 都是「吻合」档：加分相同；同分时由 pick_best 用时长差更小者胜出。
        assert_eq!(s_exact, s_6, "diff 0/5s 都算 ≤6s 吻合档");
        assert!(s_exact > s_20, "≤6s 应比 17s 高分");
        assert!(s_20 > s_far, "≤20s 应比 27s 高分");
        // 同分（exact vs within6）时时长差更小的 exact 胜出。
        assert_eq!(pick_best(&q, &[far, within20, within6, exact]).unwrap().duration, 223.0);
    }

    #[test]
    fn score_rejects_obviously_wrong_track() {
        let q = query();
        // 标题完全不同 → 丢弃（哪怕艺术家/时长接近）。
        let other = cand("晴天", "周杰伦", 223.0, Some("[00:01.00]x"), None, false);
        assert!(score_candidate(&q, &other).is_none());
        // 标题相似（互相包含，但非完全相同）但时长差 >20s → 丢弃。
        let live = cand("稻香 完整版", "周杰伦", 300.0, Some("[00:01.00]x"), None, false);
        assert!(score_candidate(&q, &live).is_none());
        // 括号后缀在归一化时被去掉 = 标题完全一致，时长接近 → 保留。
        let live_ok = cand("稻香 (Live)", "周杰伦", 224.0, Some("[00:01.00]x"), None, false);
        assert!(score_candidate(&q, &live_ok).is_some());
        // 空标题候选直接丢弃。
        let empty = cand("", "周杰伦", 223.0, None, None, false);
        assert!(score_candidate(&q, &empty).is_none());
    }

    #[test]
    fn score_prefers_synced_version_and_picks_best() {
        let q = query();
        let synced = cand("稻香", "周杰伦", 223.0, Some("[00:01.00]x"), Some("x"), false);
        let plain = cand("稻香", "周杰伦", 223.0, None, Some("x"), false);
        assert!(score_candidate(&q, &synced).unwrap() > score_candidate(&q, &plain).unwrap());
        let pair = [plain, synced];
        let picked = pick_best(&q, &pair).unwrap();
        assert!(picked.synced.is_some(), "同分应优先带时间轴的版本");
        // 空候选集 → None。
        assert!(pick_best(&q, &[]).is_none());
    }

    // ---------------------------------------------------------- JSON

    #[test]
    fn json_parse_scalars_arrays_objects_escapes() {
        let j = parse_json_text(r#"{"a":"x\"y\n\u0041","b":[1,2.5,true,false,null],"c":{"d":-3e2}}"#)
            .unwrap();
        assert_eq!(j.get("a").and_then(Json::as_str), Some("x\"y\nA"));
        let arr = match j.get("b").unwrap() {
            Json::Arr(a) => a,
            _ => panic!("b 应为数组"),
        };
        assert_eq!(arr.len(), 5);
        assert_eq!(arr[0].as_f64(), Some(1.0));
        assert_eq!(arr[1].as_f64(), Some(2.5));
        assert_eq!(arr[2].as_bool(), Some(true));
        assert_eq!(arr[3].as_bool(), Some(false));
        assert!(matches!(arr[4], Json::Null));
        assert_eq!(j.get("c").and_then(|c| c.get("d")).and_then(Json::as_f64), Some(-300.0));
        // 非法 JSON → Err。
        assert!(parse_json_text("{bad}").is_err());
        assert!(parse_json_text("[1,]").is_err());
        assert!(parse_json_text("\"unterminated").is_err());
    }

    #[test]
    fn json_parse_unicode_escapes() {
        let j = parse_json_text(r#""\uD83C\uDFB5\u4E2D""#).unwrap();
        assert_eq!(j.as_str(), Some("🎵中"));
        // 孤立代理项 → Err。
        assert!(parse_json_text(r#""\uD800""#).is_err());
    }

    #[test]
    fn json_parse_search_record_to_candidate() {
        let body = r#"[{"trackName":"稻香","artistName":"周杰伦","albumName":"魔杰座","duration":223.0,"instrumental":false,"plainLyrics":"a\nb","syncedLyrics":"[00:01.00]a"},{"trackName":"纯音乐","artistName":"某人","duration":100,"instrumental":true,"plainLyrics":null,"syncedLyrics":null}]"#;
        let cands = parse_search_json(body.as_bytes());
        assert_eq!(cands.len(), 2);
        assert_eq!(cands[0].track, "稻香");
        assert_eq!(cands[0].artist, "周杰伦");
        assert_eq!(cands[0].duration, 223.0);
        assert!(cands[0].has_synced());
        assert!(cands[0].has_plain());
        assert!(!cands[0].instrumental);
        assert!(cands[1].instrumental);
        assert!(!cands[1].has_any_lyrics());
        // 非数组 / 坏 JSON → 空。
        assert!(parse_search_json(b"{\"message\":\"x\"}").is_empty());
        assert!(parse_search_json(b"not json").is_empty());
    }

    // ---------------------------------------------------------- 缓存

    #[test]
    fn negative_cache_ttl_is_10_minutes() {
        let t0 = Instant::now();
        let mut c = NegCache::default();
        c.insert_at("k", LyricsResult::NotFound, t0);
        // 599s 内命中。
        assert!(matches!(c.lookup("k", t0 + Duration::from_millis(599_000)), Some(LyricsResult::NotFound)));
        // 其它 key 不串。
        assert!(c.lookup("other", t0).is_none());
        // 600s 后过期 → None，且条目被移除（后续再查也为 None）。
        assert!(c.lookup("k", t0 + Duration::from_millis(600_001)).is_none());
        assert!(c.lookup("k", t0).is_none());
        assert_eq!(c.len(), 0);
    }

    #[test]
    fn memory_cache_caps_at_8_tracks() {
        let mut m = MemCache::default();
        for i in 0..10 {
            m.insert(
                format!("k{i}"),
                Lyrics {
                    lines: vec![ll(0, 0, "词")],
                    synced: true,
                    source: "t".to_string(),
                },
            );
        }
        assert_eq!(m.len(), K_MEM_MAX_TRACKS);
        assert!(m.get("k0").is_none());
        assert!(m.get("k1").is_none());
        assert!(m.get("k2").is_some());
        assert!(m.get("k9").is_some());
        // 重复插入已有 key 不增长。
        m.insert("k9".to_string(), Lyrics::default());
        assert_eq!(m.len(), K_MEM_MAX_TRACKS);
        // 8 首 × 每首 50 行 × 40 字节约 16KB，远小于 1MB 预算（验收口径的粗估）。
        let mut total = 0usize;
        for i in 0..8 {
            let ly = Lyrics {
                lines: (0..50)
                    .map(|n| LyricLine {
                        start_ms: n * 1_000,
                        end_ms: n * 1_000 + 1_000,
                        text: "一二三四五六七八九十".repeat(4),
                        words: Vec::new(),
                    })
                    .collect(),
                synced: true,
                source: "lrclib".to_string(),
            };
            total += ly.lines.iter().map(|l| l.text.len() + 16).sum::<usize>();
            m.insert(format!("m{i}"), ly);
        }
        assert!(total < 1024 * 1024, "8 首缓存约 {total} 字节，应 <1MB");
    }

    #[test]
    fn track_hash_stable_hex() {
        let key = "Spotify.exe\u{1}稻香\u{1}魔杰座";
        let h = track_hash(key);
        assert_eq!(h.len(), 16);
        assert!(h.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(h, track_hash(key));
        assert_ne!(h, track_hash("Spotify.exe\u{1}稻香\u{1}其它专辑"));
    }

    #[test]
    fn disk_cache_v4_roundtrip_words_source_and_old_cache_invalidation() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("build-tmp")
            .join(format!("lyrics-disk-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ly = Lyrics {
            lines: vec![
                ll(1_000, 2_000, "第一句"),
                LyricLine {
                    start_ms: 2_000,
                    end_ms: 3_000,
                    text: "带\"引号\"和\\反斜杠".to_string(),
                    words: vec![
                        Word { start_ms: 2_000, end_ms: 2_500, text: "带".to_string() },
                        Word { start_ms: 2_500, end_ms: 3_000, text: "引号".to_string() },
                    ],
                },
                ll(3_000, 11_000, ""),
            ],
            synced: true,
            source: "kugou-krc".to_string(),
        };
        let bytes = disk_write_to(&root, "key", "稻香", "周杰伦", 223_000, &ly).unwrap();
        assert!(bytes > 0);
        let text = std::fs::read_to_string(disk_cache_path_in(&root, "key")).unwrap();
        assert!(text.contains("\"v\":4"), "缓存应写 v4：{text}");
        assert!(text.contains("\"w\":["), "缓存应包含逐字 words（KRC 命中的关键）");
        assert!(text.contains("\"wordLines\":1"), "v4 应写词级行数（仅第 2 行有词）：{text}");
        assert!(text.contains("\"source\":\"kugou-krc\""), "v4 应写 source：{text}");
        let got = disk_read_from(&root, "key", 224_000).expect("磁盘缓存应命中");
        assert_eq!(got, ly);
        // 时长差 >20s → 失效（同一 key 不同版本）。
        assert!(disk_read_from(&root, "key", 300_000).is_none());
        // 其它 key 不命中。
        assert!(disk_read_from(&root, "other", 223_000).is_none());
        // 旧格式 v1 / v2 / v3 → 未命中（触发重取）：v3 没有来源/词级语义，旧 LRCLIB 行级不能阻碍官方逐字。
        let v1 = r#"{"v":1,"trackKey":"key","durationMs":223000,"synced":true,"source":"lrclib","lines":[{"t":1000,"s":"a"}]}"#;
        std::fs::write(disk_cache_path_in(&root, "key"), v1.as_bytes()).unwrap();
        assert!(disk_read_from(&root, "key", 223_000).is_none(), "v1 缓存应视为未命中");
        let v2 = r#"{"v":2,"trackKey":"key","durationMs":223000,"synced":true,"source":"lrclib","lines":[{"t":1000,"e":2000,"s":"a"}]}"#;
        std::fs::write(disk_cache_path_in(&root, "key"), v2.as_bytes()).unwrap();
        assert!(disk_read_from(&root, "key", 223_000).is_none(), "v2 缓存应视为未命中（无逐字）");
        let v3 = r#"{"v":3,"trackKey":"key","durationMs":223000,"synced":true,"source":"lrclib","lines":[{"t":1000,"e":2000,"s":"a"}]}"#;
        std::fs::write(disk_cache_path_in(&root, "key"), v3.as_bytes()).unwrap();
        assert!(disk_read_from(&root, "key", 223_000).is_none(), "v3 缓存应视为未命中（旧格式重取）");
        // v4 行级 LRCLIB 缓存 → 未命中（允许重抓官方逐字；不删除文件）。
        let v4_lrclib_line = r#"{"v":4,"trackKey":"key","title":"稻香","durationMs":223000,"synced":true,"source":"lrclib","wordLines":0,"lines":[{"t":1000,"e":2000,"s":"a"}]}"#;
        std::fs::write(disk_cache_path_in(&root, "key"), v4_lrclib_line.as_bytes()).unwrap();
        assert!(disk_read_from(&root, "key", 223_000).is_none(), "行级 LRCLIB 缓存应视为未命中");
        // v4 官方行级缓存（如网易云只有 LRC）→ 可命中。
        let v4_official_line = r#"{"v":4,"trackKey":"key","title":"稻香","durationMs":223000,"synced":true,"source":"netease-lrc","wordLines":0,"lines":[{"t":1000,"e":2000,"s":"a"}]}"#;
        std::fs::write(disk_cache_path_in(&root, "key"), v4_official_line.as_bytes()).unwrap();
        let got = disk_read_from(&root, "key", 223_000).expect("官方行级缓存应可命中");
        assert_eq!(got.source, "netease-lrc");
        assert!(!got.lines[0].has_words());
        // v4 词级官方缓存 → 命中且保留 words。
        std::fs::write(disk_cache_path_in(&root, "key"), text.as_bytes()).unwrap();
        let got = disk_read_from(&root, "key", 223_000).expect("词级缓存应命中");
        assert_eq!(got.source, "kugou-krc");
        assert!(got.lines.iter().any(|l| l.has_words()));
        // 损坏文件 → 未命中，不 panic。
        std::fs::write(disk_cache_path_in(&root, "key"), b"{broken").unwrap();
        assert!(disk_read_from(&root, "key", 223_000).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn plain_lyrics_are_static() {
        let ly = plain_lyrics("第一行\n\n第二行\n\n");
        assert!(!ly.synced);
        assert_eq!(ly.source, "lrclib-plain");
        assert_eq!(ly.lines.len(), 3);
        assert_eq!(ly.lines[0].text, "第一行");
        assert_eq!(ly.lines[1].text, "");
        assert_eq!(ly.lines[2].text, "第二行");
        for l in &ly.lines {
            // 无时间轴：start/end 都是 0，words 为空；渲染侧不要按时间擦除/滚动。
            assert_eq!(l.start_ms, 0);
            assert_eq!(l.end_ms, 0);
            assert!(l.words.is_empty());
        }
    }

    // ---------------------------------------------------------- 解析性能（验收口径：≤1ms）

    #[test]
    fn parse_lrc_under_1ms_for_typical_song() {
        let mut s = String::new();
        for i in 0..60 {
            let mm = i / 60;
            let ss = i % 60;
            s.push_str(&format!("[{mm:02}:{ss:02}.50]这是第 {i} 句歌词，用来验证解析耗时\n"));
        }
        let t = Instant::now();
        let v = parse_lrc(&s);
        let dt = t.elapsed();
        assert_eq!(v.len(), 60);
        assert!(
            dt < Duration::from_millis(1),
            "60 行 LRC 解析耗时 {dt:?}，应 ≤1ms（debug build）"
        );
    }

    // ---------------------------------------------------------- 真实网络（#[ignore]，证据写 verify/v0513-lyrics/）

    /// 初始化证据日志：verify/v0513-lyrics/mland.log（仅 ignore 测试用）。
    fn init_evidence_log() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("verify").join("v0513-lyrics");
        let _ = std::fs::create_dir_all(&dir);
        crate::util::init_log(&dir);
    }

    fn evidence_log_text() -> String {
        std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("verify")
                .join("v0513-lyrics")
                .join("mland.log"),
        )
        .unwrap_or_default()
    }

    /// 从证据日志里取最近一条 `lyrics fetch ok title='<title>' ... elapsed_ms=&requests=`。
    fn summary_for(title: &str) -> Option<(u64, u32)> {
        let log = evidence_log_text();
        let needle = format!("title='{title}'");
        let mut found = None;
        for line in log.lines() {
            if line.contains("lyrics fetch ok") && line.contains(&needle) {
                if let (Some(e), Some(r)) =
                    (field_u64(line, "elapsed_ms="), field_u64(line, "requests="))
                {
                    found = Some((e, r as u32));
                }
            }
        }
        found
    }

    /// 从日志行里取 `key=<数字>`。
    fn field_u64(line: &str, key: &str) -> Option<u64> {
        let idx = line.find(key)? + key.len();
        let rest = &line[idx..];
        let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
        rest[..end].parse::<u64>().ok()
    }

    /// 起一个一次性 controller 抓一首歌，返回 (elapsed_ms, 行数, synced)。
    fn fetch_timed(key: &str, title: &str, artist: &str, duration_ms: u64) -> (u64, usize, bool) {
        let t0 = Instant::now();
        let mut c = LyricsController::new();
        c.request(key, title, artist, duration_ms);
        let (_, res) = wait_result(&mut c, Duration::from_secs(150)).expect("worker 150s 内未返回");
        let elapsed = t0.elapsed().as_millis() as u64;
        match res {
            LyricsResult::Ready(ly) => (elapsed, ly.lines.len(), ly.synced),
            other => panic!("期望 Ready，实际 {other:?}"),
        }
    }

    fn wait_result(c: &mut LyricsController, timeout: Duration) -> Option<(String, LyricsResult)> {
        let t0 = Instant::now();
        while t0.elapsed() < timeout {
            if let Some(x) = c.try_take() {
                return Some(x);
            }
            thread::sleep(Duration::from_millis(20));
        }
        None
    }

    /// 真机取一首歌并断言「synced + 行数 + 时间轴单调」，返回解析后的歌词行数。
    fn fetch_and_check(key: &str, title: &str, artist: &str, duration_ms: u64, min_lines: usize) -> usize {
        // 这些是 LRCLIB 路径的验收：关闭官方源（v0.12.0 新增 `MLAND_LYRICS_OFFICIAL=0` 开关）。
        std::env::set_var("MLAND_LYRICS_OFFICIAL", "0");
        let t0 = Instant::now();
        let mut c = LyricsController::new();
        c.request(key, title, artist, duration_ms);
        let (got_key, res) = wait_result(&mut c, Duration::from_secs(150)).expect("worker 150s 内未返回");
        let elapsed = t0.elapsed();
        println!("[net] key={got_key} elapsed_ms={} title={title}", elapsed.as_millis());
        let out = match res {
            LyricsResult::Ready(ly) => {
                let words: usize = ly.lines.iter().filter(|l| !l.words.is_empty()).count();
                println!(
                    "[net] synced={} source={} lines={} word_lines={} elapsed_ms={}",
                    ly.synced,
                    ly.source,
                    ly.lines.len(),
                    words,
                    elapsed.as_millis()
                );
                for (i, l) in ly.lines.iter().take(3).enumerate() {
                    println!("[net] line[{i}] {:>7}ms..{:>7}ms words={} '{}'", l.start_ms, l.end_ms, l.words.len(), l.text);
                }
                assert!(ly.synced, "应拿到带时间轴的歌词（synced=true）");
                assert!(ly.lines.len() >= min_lines, "歌词行数应 ≥{min_lines}，实际 {}", ly.lines.len());
                assert!(
                    ly.lines.windows(2).all(|w| w[0].start_ms <= w[1].start_ms),
                    "时间轴应单调不减"
                );
                assert!(
                    ly.lines.iter().all(|l| l.end_ms >= l.start_ms),
                    "每行 end_ms 应 ≥ start_ms"
                );
                let non_empty = ly.lines.iter().filter(|l| !l.text.trim().is_empty()).count();
                assert!(non_empty >= min_lines, "非空文本行数应 ≥{min_lines}，实际 {non_empty}");
                // words 若存在：文本干净、时间单调、最后一词 end = 行 end。
                for l in ly.lines.iter().filter(|l| !l.words.is_empty()) {
                    assert!(!l.text.contains('<') && !l.text.contains('>'), "增强 LRC 行文本应去掉标签");
                    assert!(
                        l.words.windows(2).all(|w| w[0].start_ms <= w[1].start_ms),
                        "词时间应单调"
                    );
                    assert_eq!(l.words.last().unwrap().end_ms, l.end_ms);
                }
                ly.lines.len()
            }
            other => panic!("期望 Ready，实际 {other:?}"),
        };
        let _ = std::env::remove_var("MLAND_LYRICS_OFFICIAL");
        out
    }

    /// 真机验证 1：周杰伦《稻香》→ synced=true，行数 ≥20，时间轴单调。
    #[test]
    #[ignore = "真实网络：LRCLIB 稻香；cargo test --bin mland net_lyrics_ -- --ignored --nocapture --test-threads=1"]
    fn net_lyrics_dao_xiang() {
        init_evidence_log();
        fetch_and_check("verify::稻香::周杰伦", "稻香", "周杰伦", 223_000, 20);
    }

    /// 真机验证 2：周杰伦《晴天》→ synced=true，行数 ≥20。
    #[test]
    #[ignore = "真实网络：LRCLIB 晴天"]
    fn net_lyrics_qing_tian() {
        init_evidence_log();
        fetch_and_check("verify::晴天::周杰伦", "晴天", "周杰伦", 269_000, 20);
    }

    /// 真机验证 3：Queen《Bohemian Rhapsody》→ synced=true，行数 ≥20。
    #[test]
    #[ignore = "真实网络：LRCLIB Bohemian Rhapsody"]
    fn net_lyrics_bohemian_rhapsody() {
        init_evidence_log();
        fetch_and_check("verify::Bohemian Rhapsody::Queen", "Bohemian Rhapsody", "Queen", 355_000, 20);
    }

    /// 真机验证 4（#2 复现歌）：SMTC 脏 artist `杨宗纬 — 鸽子` → 跨歌手 synced 回退。
    ///
    /// LRCLIB 杨宗纬版只有 plain；其它歌手 synced 版时长 274~281s（查询 278s）。
    #[test]
    #[ignore = "真实网络：#2 复现歌《洋葱》跨歌手 synced 回退"]
    fn net_lyrics_onion_dirty_artist_cross_artist_fallback() {
        init_evidence_log();
        let log_before = evidence_log_text();
        let lines = fetch_and_check("verify::洋葱::杨宗纬 — 鸽子", "洋葱", "杨宗纬 — 鸽子", 278_000, 20);
        println!("[net] 洋葱 lines={lines}（走跨歌手 synced 回退）");
        let log_after = evidence_log_text();
        let new_part = if log_after.len() >= log_before.len() && log_after.is_char_boundary(log_before.len()) {
            &log_after[log_before.len()..]
        } else {
            ""
        };
        println!("[net] 新增日志片段：\n{new_part}");
        assert!(
            log_after.contains("lyrics normalize title='洋葱' artist_raw='杨宗纬 — 鸽子' artist='杨宗纬'"),
            "日志应记录 artist 归一化"
        );
        assert!(
            log_after.contains("lyrics cross-artist synced fallback"),
            "日志应记录跨歌手 synced 回退"
        );
    }

    /// 毫秒 → 增强 LRC 时间标签文本（`mm:ss.xxx`；超过 99 分钟用 `hh:mm:ss.xxx`）。
    fn fmt_lrc_ts(ms: u64) -> String {
        let total_s = ms / 1_000;
        let frac = ms % 1_000;
        let (h, m, s) = (total_s / 3_600, (total_s / 60) % 60, total_s % 60);
        if h > 0 {
            format!("{h:02}:{m:02}:{s:02}.{frac:03}")
        } else {
            format!("{m:02}:{s:02}.{frac:03}")
        }
    }

    /// 取真实行级 LRC 的第一句，生成一份「增强型 LRC 样例」（逐字标签按字均分该行时长）。
    /// 返回 (增强 LRC 文本, 期望行文本, 期望词数)。
    fn enhance_first_line(raw: &str) -> Option<(String, String, usize)> {
        let lines = parse_lrc(raw);
        let line = lines.iter().find(|l| !l.text.trim().is_empty() && l.end_ms > l.start_ms)?;
        let chars: Vec<char> = line.text.chars().collect();
        if chars.len() < 3 {
            return None;
        }
        let span = line.end_ms - line.start_ms;
        let step = (span / chars.len() as u64).max(1);
        let mut out = String::new();
        out.push('[');
        out.push_str(&fmt_lrc_ts(line.start_ms));
        out.push(']');
        for (i, ch) in chars.iter().enumerate() {
            let t = line.start_ms + i as u64 * step;
            out.push('<');
            out.push_str(&fmt_lrc_ts(t));
            out.push('>');
            out.push(*ch);
        }
        out.push('\n');
        // 下一行用来给本行定 end：本行 end + 1s。
        out.push('[');
        out.push_str(&fmt_lrc_ts(line.end_ms + 1_000));
        out.push_str("]下一行\n");
        Some((out, line.text.clone(), chars.len()))
    }

    /// 真机验证 5（逐字/词级）：真机拉一份行级 LRC → 注入 `<mm:ss.xxx>` 词标签 → 解析出 words。
    ///
    /// 实测 LRCLIB 的 syncedLyrics 基本没有 A2 逐字扩展（探针 9 首 `has_word_tag` 全为 false），
    /// 所以用真机数据 + 增强样例注入验证「网络数据 → 增强解析 → words/end_ms」全链路；
    /// 纯离线的增强 LRC 全格式断言见 `enhanced_lrc_end_to_end_sample`。
    #[test]
    #[ignore = "真实网络 + 增强 LRC 样例：words 端到端"]
    fn net_lyrics_enhanced_words_sample() {
        init_evidence_log();
        let host = api_host();
        let path = get_path("稻香", "周杰伦", 223_000);
        let stats = RequestStats::default();
        let mut conn = HttpConn::new();
        let resp = conn
            .get(&host, &path, Instant::now(), false, true, &stats)
            .expect("稻香 /api/get 网络请求失败");
        let cand = parse_single_json(&resp.body).expect("稻香 JSON 解析失败");
        let raw = cand.synced.expect("稻香应有 syncedLyrics");
        assert!(!raw.contains('<'), "LRCLIB 实测应为行级 LRC（不含词级标签）");
        let (enhanced, expect_text, expect_words) = enhance_first_line(&raw).expect("样例构造失败");
        println!("[net] 增强样例：{}", raw_excerpt(&enhanced));
        let lines = parse_lrc(&enhanced);
        assert_eq!(lines.len(), 2);
        let line = &lines[0];
        assert_eq!(line.text, expect_text, "增强样例 text 应去掉全部词标签");
        assert_eq!(line.words.len(), expect_words, "词数应等于字数");
        assert!(line.end_ms > line.start_ms);
        for w in line.words.windows(2) {
            assert!(w[0].start_ms <= w[1].start_ms);
        }
        for w in &line.words {
            assert!(w.end_ms >= w.start_ms);
            assert!(!w.text.contains('<') && !w.text.contains('>'));
        }
        assert_eq!(line.words.last().unwrap().end_ms, line.end_ms);
        println!(
            "[net] 增强样例解析：lines={} words={} text='{}' last_end_ms={}",
            lines.len(),
            line.words.len(),
            line.text,
            line.words.last().unwrap().end_ms
        );
    }

    /// 真机验证 6：LRCLIB 没有的歌 → NotFound（且不 panic）。
    #[test]
    #[ignore = "真实网络：NotFound 路径"]
    fn net_lyrics_not_found() {
        init_evidence_log();
        std::env::set_var("MLAND_LYRICS_OFFICIAL", "0");
        let t0 = Instant::now();
        let mut c = LyricsController::new();
        c.request(
            "verify::notfound::zzz",
            "MLand Lyrics Unit Test 不存在的歌曲 zzz 98765",
            "不存在的艺术家 zzz 12345",
            123_000,
        );
        // not-found 会依次走 `/api/get`（未命中/超时）→ 结构化 search → 只带标题 search → 全文 q；
        // 网络慢时每次请求最多吃满 90s 总预算，所以这里等 150s。
        let (_, res) = wait_result(&mut c, Duration::from_secs(150)).expect("worker 150s 内未返回");
        println!("[net] not-found 路径 elapsed_ms={} result={res:?}", t0.elapsed().as_millis());
        assert!(matches!(res, LyricsResult::NotFound), "期望 NotFound，实际 {res:?}");
        let _ = std::env::remove_var("MLAND_LYRICS_OFFICIAL");
    }

    /// 真机验证 7：错误 host（模拟断网/建连失败）→ Error；10 分钟内同 track 不重复请求。
    #[test]
    #[ignore = "真实网络：错误 host → Error + 负缓存（10min 不重试）"]
    fn net_lyrics_error_and_negative_cache() {
        init_evidence_log();
        // 测试注入：把 API host 换成不可达地址（本机 443 无监听 → 立即建连失败）。
        std::env::set_var("MLAND_LYRICS_TEST_HOST", "127.0.0.1");
        let mut c = LyricsController::new();
        // 1) 第一次请求 A → Error。
        let t0 = Instant::now();
        c.request("verify::err::a", "断网测试歌曲A", "断网测试艺术家", 100_000);
        let (_, res_a) = wait_result(&mut c, Duration::from_secs(15)).expect("A 15s 内未返回");
        let first_ms = t0.elapsed().as_millis();
        println!("[net] A 第一次 result={res_a:?} elapsed_ms={first_ms}");
        assert!(matches!(res_a, LyricsResult::Error(_)), "期望 Error，实际 {res_a:?}");
        // 2) 请求 B（换歌，仍失败）→ Error。
        c.request("verify::err::b", "断网测试歌曲B", "断网测试艺术家", 100_000);
        let (_, res_b) = wait_result(&mut c, Duration::from_secs(15)).expect("B 15s 内未返回");
        assert!(matches!(res_b, LyricsResult::Error(_)), "期望 Error，实际 {res_b:?}");
        // 3) 10 分钟内再请求 A：负缓存直接命中，不排队、不发网络请求、立即返回。
        let t2 = Instant::now();
        c.request("verify::err::a", "断网测试歌曲A", "断网测试艺术家", 100_000);
        let (_, res_a2) = c.try_take().expect("负缓存应立即返回结果");
        let cached_ms = t2.elapsed().as_millis();
        println!("[net] A 第二次（负缓存）result={res_a2:?} elapsed_ms={cached_ms}");
        assert!(cached_ms < 100, "负缓存命中应立即返回（实际 {cached_ms}ms）");
        assert!(c.pending.is_none(), "负缓存命中不应排新任务");
        assert!(matches!(res_a2, LyricsResult::Error(_)));
        let _ = std::env::remove_var("MLAND_LYRICS_TEST_HOST");
    }

    /// 真机验证 8：磁盘缓存第二次启动命中（需先跑 `net_lyrics_dao_xiang` 且同一 APPDATA）。
    #[test]
    #[ignore = "真实网络：磁盘缓存二启命中（先跑 net_lyrics_dao_xiang）"]
    fn net_lyrics_disk_cache_second_start() {
        init_evidence_log();
        // 把 host 指到不可达地址：若走网络必然 Error；能拿到 Ready 就证明磁盘命中。
        std::env::set_var("MLAND_LYRICS_TEST_HOST", "127.0.0.1");
        let t0 = Instant::now();
        let mut c = LyricsController::new();
        c.request("verify::稻香::周杰伦", "稻香", "周杰伦", 223_000);
        let (_, res) = wait_result(&mut c, Duration::from_secs(10)).expect("10s 内未返回");
        let elapsed = t0.elapsed();
        println!("[net] 二次启动（host 不可达）result={res:?} elapsed_ms={}", elapsed.as_millis());
        match res {
            LyricsResult::Ready(ly) => {
                assert!(ly.lines.len() >= 20);
                assert!(ly.synced, "磁盘缓存应保留 synced");
                // 验收口径（v0.5.13 延迟修复）：二次播放走磁盘缓存 ≤50ms。
                assert!(elapsed <= Duration::from_millis(50), "磁盘命中应 ≤50ms，实际 {elapsed:?}");
                println!(
                    "[net] disk cache hit: lines={} synced={} elapsed_ms={}（未发网络请求）",
                    ly.lines.len(),
                    ly.synced,
                    elapsed.as_millis()
                );
            }
            other => panic!("期望磁盘命中 Ready（先跑 net_lyrics_dao_xiang 写盘），实际 {other:?}"),
        }
        let _ = std::env::remove_var("MLAND_LYRICS_TEST_HOST");
    }

    /// 真机验证 10（延迟）：冷缓存 4 首（含用户复现歌 Deadman）首抓耗时 + 请求数 + p50/p95。
    ///
    /// 目标（本机网络实测 LRCLIB 单请求 2~8s）：并发首波 + 提前返回后 p50 ≤3s、p95 ≤6s。
    /// 断言留 1.5 倍网络抖动余量（4.5s / 9s），实测值以 `[net] latency` 行与报告为准。
    #[test]
    #[ignore = "真实网络：冷缓存首抓延迟（p50/p95）+ 请求数"]
    fn net_lyrics_latency_cold() {
        init_evidence_log();
        std::env::set_var("MLAND_LYRICS_OFFICIAL", "0");
        let songs = [
            ("verify::lat::稻香", "稻香", "周杰伦", 223_000u64),
            ("verify::lat::晴天", "晴天", "周杰伦", 269_000),
            ("verify::lat::Bohemian Rhapsody", "Bohemian Rhapsody", "Queen", 355_000),
            ("verify::lat::Deadman", "Deadman", "蔡徐坤 — Deadman - Single", 235_000),
        ];
        let mut times: Vec<u64> = Vec::new();
        // 让上一轮测试可能遗留的后台请求先收尾（真实用户换歌也远慢于这个间隔）。
        thread::sleep(Duration::from_millis(1_500));
        for (key, title, artist, dur) in songs {
            // 冷缓存：只删测试 key 的磁盘缓存（不动用户缓存目录里的其它文件）。
            for dir in crate::config::app_dirs() {
                let _ = std::fs::remove_file(disk_cache_path_in(&dir.join("lyrics"), key));
            }
            let (elapsed, lines, synced) = fetch_timed(key, title, artist, dur);
            let summary = summary_for(title);
            println!(
                "[net] latency title='{title}' elapsed_ms={elapsed} lines={lines} synced={synced} summary={summary:?} (summary=(elapsed,requests))"
            );
            assert!(synced, "title={title} 应 synced=true");
            assert!(lines >= 20, "title={title} 行数应 ≥20");
            assert!(elapsed <= 15_000, "title={title} 首抓 {elapsed}ms 超 15s");
            if let Some((log_elapsed, requests)) = summary {
                assert!(requests >= 1, "title={title} 日志应带 requests=N");
                println!("[net] latency title='{title}' log_elapsed_ms={log_elapsed} requests={requests}");
            }
            times.push(elapsed);
            // 3 首歌按「先后播放」节奏测（每首之间留 2s，避免上一首的后台请求干扰下一首）。
            thread::sleep(Duration::from_millis(2_000));
        }
        times.sort_unstable();
        // p50 = 中位数（偶数样本取中间两个平均）；p95 = 最大样本（nearest-rank）。
        let p50 = if times.len() % 2 == 0 {
            (times[times.len() / 2 - 1] + times[times.len() / 2]) / 2
        } else {
            times[times.len() / 2]
        };
        let p95 = *times.last().unwrap();
        println!("[net] latency p50={p50}ms p95={p95}ms samples={times:?}（p50=中位数，p95=nearest-rank）");
        assert!(p50 <= 4_500, "p50={p50}ms 应 ≤4.5s（目标 3s，留 1.5 倍抖动余量）");
        assert!(p95 <= 9_000, "p95={p95}ms 应 ≤9s（目标 6s，留 1.5 倍抖动余量）");
        let _ = std::env::remove_var("MLAND_LYRICS_OFFICIAL");
    }

    /// 真机验证 11（连接复用）：同一个 `HttpConn` 连续两次轻量 GET，第二次 reuse=1 且更快。
    ///
    /// 用 `search`（空结果 2 字节）而不是 `/api/get`：验证 keep-alive 语义不需要大 body，
    /// 网络抖动时也不会因为 8s 软超时把测试打成 flaky（真实 `/api/get` 复用证据见
    /// `net_lyrics_serial_fallback_keepalive` 的 `reuse=1` 日志）。
    #[test]
    #[ignore = "真实网络：WinHTTP keep-alive 连接复用"]
    fn net_http_conn_keepalive() {
        init_evidence_log();
        let host = api_host();
        let path = search_path("MLand Keepalive HTTP probe zzz", "No Such Artist zzz", false);
        let stats = RequestStats::default();
        let mut conn = HttpConn::new();
        // 网络偶发抽风：最多试 3 轮（每轮两次请求），拿到一次成功配对就够验证。
        let mut ok = None;
        for _ in 0..3 {
            let r1 = match conn.get(&host, &path, Instant::now(), false, true, &stats) {
                Ok(r) => r,
                Err(_) => {
                    conn.close();
                    thread::sleep(Duration::from_millis(500));
                    continue;
                }
            };
            let r2 = match conn.get(&host, &path, Instant::now(), false, true, &stats) {
                Ok(r) => r,
                Err(_) => {
                    conn.close();
                    thread::sleep(Duration::from_millis(500));
                    continue;
                }
            };
            ok = Some((r1, r2));
            break;
        }
        let (r1, r2) = ok.expect("3 轮都没拿到两次成功的轻量请求");
        println!(
            "[net] keepalive first_ms={} reuse={} bytes={} second_ms={} reuse={} bytes={} requests={}",
            r1.elapsed_ms,
            r1.reuse as i32,
            r1.bytes,
            r2.elapsed_ms,
            r2.reuse as i32,
            r2.bytes,
            stats.count()
        );
        assert!(!r1.reuse, "第一次请求应新建连接（reuse=0）");
        assert!(r2.reuse, "第二次请求应复用 keep-alive 连接（reuse=1）");
        assert!(!r2.body.is_empty());
        // 复用后应明显快于首次握手（宽松断言：快于首次或 <1.5s）。
        assert!(
            r2.elapsed_ms < r1.elapsed_ms || r2.elapsed_ms < 1_500,
            "复用连接第二次 {}ms 应快于首次 {}ms",
            r2.elapsed_ms,
            r1.elapsed_ms
        );
    }

    /// 真机验证 12（串行兜底复用）：两次 NotFound 请求，第二次 `q` 兜底应复用 worker 持久连接。
    ///
    /// 日志断言 `http ... reuse=1`（并发首波线程每次都是新连接 reuse=0，只有 worker 串行
    /// 兜底能复用）。只检查本次新增日志，避免旧日志干扰。
    #[test]
    #[ignore = "真实网络：串行兜底复用 keep-alive（日志 reuse=1）"]
    fn net_lyrics_serial_fallback_keepalive() {
        init_evidence_log();
        std::env::set_var("MLAND_LYRICS_OFFICIAL", "0");
        let before = evidence_log_text().len();
        let mut c = LyricsController::new();
        for (key, title) in [
            ("verify::ka::a", "MLand Keepalive Probe A zzz 9871"),
            ("verify::ka::b", "MLand Keepalive Probe B zzz 9872"),
        ] {
            c.request(key, title, "No Such Artist zzz", 100_000);
            let (_, res) = wait_result(&mut c, Duration::from_secs(150)).expect("150s 内未返回");
            assert!(matches!(res, LyricsResult::NotFound), "期望 NotFound，实际 {res:?}");
        }
        let log = evidence_log_text();
        let fresh =
            if log.len() >= before && log.is_char_boundary(before) { &log[before..] } else { "" };
        println!("[net] serial fallback 新增日志：\n{fresh}");
        assert!(
            fresh.contains("reuse=1"),
            "第二次串行 `q` 兜底应复用 keep-alive（新增日志应含 reuse=1）"
        );
        let _ = std::env::remove_var("MLAND_LYRICS_OFFICIAL");
    }

    /// 真机验证 13（v0.12.0 多源选源）：以酷狗音乐为播放来源（`app=kugou`），
    /// 蜘蛛/洋葱/晴天应命中 `kugou-krc`（对应平台优先 + 词级优先）。
    ///
    /// 注：Apple Music（无 app 偏好）下《蜘蛛》261s 会按时长/质量选网易云 YRC（261.619），
    /// 不是 KRC；KRC 本身的真机验收见 `krc_lyrics::tests::krc_net_*`。
    #[test]
    #[ignore = "真实网络：酷狗来源三首 → kugou-krc（多源选源）"]
    fn net_lyrics_krc_three_songs() {
        init_evidence_log();
        let songs = [
            ("verify::krc::蜘蛛", "蜘蛛", "林志炫", 266_000u64),
            ("verify::krc::洋葱", "洋葱", "杨宗纬 — 鸽子", 278_000),
            ("verify::krc::晴天", "晴天", "周杰伦", 269_000),
        ];
        let mut krc_hits = 0usize;
        let mut spider_krc = false;
        for (key, title, artist, duration_ms) in songs {
            for dir in crate::config::app_dirs() {
                let _ = std::fs::remove_file(disk_cache_path_in(&dir.join("lyrics"), key));
            }
            let t0 = Instant::now();
            let mut c = LyricsController::new();
            c.request_full(key, title, artist, "", duration_ms, "kugou");
            let (_, res) = wait_result(&mut c, Duration::from_secs(40)).expect("40s 内未返回");
            let elapsed = t0.elapsed().as_millis() as u64;
            match res {
                LyricsResult::Ready(ly) => {
                    let words: usize = ly.lines.iter().filter(|l| !l.words.is_empty()).count();
                    println!(
                        "[net] krc song='{title}' source={} lines={} word_lines={} elapsed_ms={elapsed}",
                        ly.source,
                        ly.lines.len(),
                        words
                    );
                    assert!(ly.synced, "{title} 应有时间轴");
                    if ly.source == "kugou-krc" {
                        assert!(words > 0, "{title} KRC 结果必须有逐字/逐词时间（不是平均分）");
                        krc_hits += 1;
                        if title == "蜘蛛" {
                            spider_krc = true;
                        }
                        // 逐字时间是 KRC 真实 `<offset,dur>`，**不是平均分**：
                        // 词的时长应有多种取值、词的 start 单调且在行区间内。
                        let mut durations: Vec<u64> = Vec::new();
                        for line in &ly.lines {
                            for w in line.words.windows(2) {
                                assert!(
                                    w[0].start_ms <= w[1].start_ms,
                                    "{title} 行内词 start 应单调: {} > {}",
                                    w[0].start_ms,
                                    w[1].start_ms
                                );
                            }
                            for w in &line.words {
                                assert!(
                                    w.start_ms >= line.start_ms && w.end_ms <= line.end_ms,
                                    "{title} 词区间应落在行区间内"
                                );
                                durations.push(w.end_ms.saturating_sub(w.start_ms));
                            }
                        }
                        let mut uniq = durations.clone();
                        uniq.sort_unstable();
                        uniq.dedup();
                        assert!(
                            uniq.len() >= 3,
                            "{title} 逐字时长应有多样取值（真实 KRC），实际只有 {} 种：{:?}",
                            uniq.len(),
                            &uniq[..uniq.len().min(8)]
                        );
                        // v4 磁盘缓存回读：source/words 必须保留（二次播放 ≤50ms）。
                        let mut c2 = LyricsController::new();
                        let hit0 = Instant::now();
                        c2.request_full(key, title, artist, "", duration_ms, "kugou");
                        let hit = c2.try_take().or_else(|| wait_result(&mut c2, Duration::from_secs(5)));
                        let hit_ms = hit0.elapsed();
                        match hit.expect("KRC 结果的 v4 磁盘缓存应命中") {
                            (_, LyricsResult::Ready(ly2)) => {
                                assert!(
                                    hit_ms <= Duration::from_millis(300),
                                    "{title} v4 磁盘命中应 ≤300ms（含 controller 起线程），实际 {hit_ms:?}"
                                );
                                assert_eq!(ly2.source, "kugou-krc");
                                assert!(
                                    ly2.lines.iter().any(|l| !l.words.is_empty()),
                                    "{title} v4 缓存应保留逐字 words"
                                );
                                println!(
                                    "[net] krc cache hit title='{title}' source={} lines={} hit_ms={}",
                                    ly2.source,
                                    ly2.lines.len(),
                                    hit_ms.as_millis()
                                );
                            }
                            other => panic!("{title} 期望磁盘命中 Ready，实际 {other:?}"),
                        }
                    } else {
                        // 允许个别歌 KRC 无数据 → 记录 fallback（日志里有具体原因）。
                        println!(
                            "[net] krc fallback title='{title}' source={} words={words}（日志 grep `lyrics provider=`）",
                            ly.source
                        );
                    }
                }
                other => panic!("{title} 期望 Ready，实际 {other:?}"),
            }
        }
        println!("[net] krc 命中 {krc_hits}/3");
        assert!(spider_krc, "《蜘蛛》必须命中 KRC 逐字歌词（用户指定验收点）");
        assert!(krc_hits >= 2, "至少 2/3 首应命中 KRC 逐字歌词");
    }

    /// 真机验证 14（v0.12.0）：所有源都失败时必须留下可读原因（provider status/reason + fetch failed）。
    #[test]
    #[ignore = "真实网络：全源失败 → 可读 reason 日志"]
    fn net_lyrics_krc_miss_fallback() {
        init_evidence_log();
        let before = evidence_log_text().len();
        // LRCLIB 指到不可达 host（同时关闭官方源）：不存在的歌 → 全失败 → Error/NotFound。
        std::env::set_var("MLAND_LYRICS_TEST_HOST", "127.0.0.1");
        let key = "verify::krc-miss::fallback";
        for dir in crate::config::app_dirs() {
            let _ = std::fs::remove_file(disk_cache_path_in(&dir.join("lyrics"), key));
        }
        let t0 = Instant::now();
        let mut c = LyricsController::new();
        c.request(key, "MLand KRC Miss Probe zzz 98765", "No Such Artist zzz", 123_000);
        let (_, res) = wait_result(&mut c, Duration::from_secs(40)).expect("40s 内未返回");
        println!("[net] krc-miss result={res:?} elapsed_ms={}", t0.elapsed().as_millis());
        let log = evidence_log_text();
        let fresh =
            if log.len() >= before && log.is_char_boundary(before) { &log[before..] } else { "" };
        println!("[net] krc-miss 新增日志：\n{fresh}");
        assert!(
            fresh.contains("lyrics provider=lrclib status=fail") || fresh.contains("lyrics provider=lrclib status=not-found"),
            "LRCLIB 失败时应记录可读 provider 状态（证明不吞错）"
        );
        assert!(
            fresh.contains("lyrics fetch failed"),
            "最终失败应记录 `lyrics fetch failed` 与 reason"
        );
        assert!(
            matches!(res, LyricsResult::Error(_) | LyricsResult::NotFound),
            "KRC miss 后应回退 LRCLIB（此处 Error/NotFound 均合理），实际 {res:?}"
        );
        let _ = std::env::remove_var("MLAND_LYRICS_TEST_HOST");
    }
}
