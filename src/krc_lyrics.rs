//! 酷狗 KRC 逐字歌词源（v0.5.17 新增）。
//!
//! 播放器侧（SMTC/Apple Music）只暴露整秒量化的 position，**不提供**任何歌词/逐字时间；LRCLIB
//! 只有行级 LRC。KRC 是酷狗逐字歌词格式，带每字真实时间戳，是当前唯一可抓的逐字源。
//!
//! # 对外接口
//! ```ignore
//! pub fn fetch_word_lyrics(
//!     title: &str, artist: &str, duration_ms: u64, budget_ms: u64,
//! ) -> Option<Vec<crate::lyrics::LyricLine>>
//! ```
//! 成功返回按 `start_ms` 稳定排序的行；失败/超时/预算耗尽一律 `None`（不 panic，调用方在 worker 线程）。
//!
//! # 三个 HTTP（全部 HTTPS，WinHTTP 同步，单请求 8s 超时，串行受 `budget_ms` 总预算约束）
//! 1. 搜索 `songsearch.kugou.com/song_search_v2`（`keyword=标题 歌手`）→ `data.lists[]`；
//! 2. KRC 元数据 `krcs.kugou.com/search?hash=&album_audio_id=` → `candidates[]`（id/accesskey/duration）；
//! 3. 下载 `lyrics.kugou.com/download?fmt=krc` → JSON `content` = base64(KRC 二进制)。
//!
//! # KRC 解密（实测参数，见 `verify/v0517-krc/REPORT.md`）
//! `base64 解码` → 去 4 字节 magic `krc1` → 逐字节 XOR（16 字节 key，`index % 16`）→ zlib inflate → UTF-8。
//!
//! # KRC 文本格式
//! ```text
//! [id:$00000000]                       ← 元数据行（忽略：`[...]` 内不是「数字,数字」）
//! [15972,6204]<0,380,0>我<380,990,0>在  ← 行头 [lineStart,lineDur] ms；<offset,dur,第三字段>
//! ```
//! 每个 `<off,dur,0>` 后跟该字/词的文本（英文一个标签可跟整个单词，含空格），
//! `off` 相对行首：`Word.start = lineStart + off`、`Word.end = start + dur`。
//!
//! # 匹配（时长来自 SMTC，Apple Music 整秒量化；酷狗 Duration 秒级四舍五入）
//! - 标题归一化（小写 + 只留字母数字，去空格/括号/标点）后**相等**优先于**包含**；
//! - 歌手名归一化后互相包含；
//! - 在合格候选里**全局取时长差最小**，且最小差 ≤ 8000ms 才接受
//!   （实测 Apple 目录《蜘蛛》261949ms vs 酷狗 266000ms = 4.0s，3s 会把唯一正确源拒掉；
//!   洋葱 0.4s / 晴天 0.75s）。
//!
//! # 限制
//! - 依赖酷狗公共接口，接口/风控变化时整条链路可能失效（失败只返回 `None`，不影响行级歌词兜底）；
//! - KRC 歌词源版本与 Apple Music 版本可能不同，逐字时间相对音频可能存在整体偏移（需后续「歌词偏移微调」）；
//! - 目前不做译文行（`[language:...]` 元数据）合并。

use std::ffi::c_void;
use std::io::Read;
use std::time::{Duration, Instant};

use crate::lyrics::{LyricLine, Word};

use windows::core::PCWSTR;
use windows::Win32::Foundation::GetLastError;
use windows::Win32::Networking::WinHttp::{
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetTimeouts, WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
    WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

// ------------------------------------------------------------------ 常量

/// 酷狗搜索接口 host。
const K_SEARCH_HOST: &str = "songsearch.kugou.com";
/// KRC 元数据接口 host。
const K_META_HOST: &str = "krcs.kugou.com";
/// KRC 下载接口 host。
const K_DOWNLOAD_HOST: &str = "lyrics.kugou.com";
/// 搜索/下载接口的 Referer（酷狗网页端）。
const K_REFERER: &str = "https://www.kugou.com/";
/// KRC 元数据接口的 Referer。
const K_META_REFERER: &str = "https://krcs.kugou.com/";
/// 浏览器 UA（酷狗接口要求）。
const K_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";
/// 调用方未给预算时的默认总预算（ms）。
pub const K_DEFAULT_BUDGET_MS: u64 = 12_000;
/// 单请求超时上限（ms）：v0.12.0 收紧到 2.2s（官方源总预算 4.5s；慢请求快速失败/重试）。
const K_REQUEST_TIMEOUT_MS: u64 = 2_200;
/// 剩余预算低于这个值就不再发下一个请求（连 DNS 都不够）。
const K_MIN_REQUEST_MS: u64 = 700;
/// 单个响应体上限（搜索响应约 10~60KB；2MB 足够且防呆）。
const K_MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
/// 搜索页大小。
const K_PAGE_SIZE: u32 = 10;
/// 最多探测多少个搜索候选（v0.12.0：实测《蒙娜丽莎的眼泪》263s 候选的 KRC 元数据指向
/// 无关曲目，270s 候选才正确 → 不能只试第一个搜索候选）。
const K_MAX_SEARCH_CANDIDATES: usize = 4;
/// 每个搜索候选最多试多少个 KRC 元数据候选（按标题/歌手/时长排序取前 N）。
const K_MAX_KRC_CANDIDATES: usize = 2;
/// 时长差容差（ms）：匹配候选里全局取最小差，且必须 ≤ 该值才接受。
///
/// 不能按规格原始值 3000 卡死：实测 Apple 目录《蜘蛛》= 261949ms，酷狗同曲 search
/// `Duration` = 266s、KRC 元数据 = 266000ms（不同母带/版本），差 4051ms；3s 会把唯一
/// 正确源拒掉。洋葱 278400 vs 278000（400ms）、晴天 269747 vs 269000（747ms）正常。
const K_DURATION_TOL_MS: u64 = 8_000;
/// 兜底行时长（与 `crate::lyrics::K_LAST_LINE_FALLBACK_MS` 同口径，本模块自留一份避免强耦合）。
const K_LAST_LINE_FALLBACK_MS: u64 = 8_000;

/// KRC 解密 XOR key（16 字节，按 `index % 16` 循环异或）。
const K_KRC_XOR_KEY: [u8; 16] = [
    0x40, 0x47, 0x61, 0x77, 0x5e, 0x32, 0x74, 0x47, 0x51, 0x36, 0x31, 0x2d, 0xce, 0xd2, 0x6e, 0x69,
];

// ------------------------------------------------------------------ 失败原因

/// 内部失败原因（只用于日志；对外统一 `None`）。
#[derive(Debug)]
enum Fail {
    /// 总预算耗尽。
    Budget,
    /// HTTP 层失败（建连/超时/非 200/空 body）。
    Http(String),
    /// JSON 解析或字段缺失。
    Json(&'static str),
    /// 没有匹配候选。
    NoMatch(&'static str),
    /// KRC 解密/解压/UTF-8 失败。
    Decode(&'static str),
    /// 解析出的歌词为空。
    Empty,
    /// 解出了歌词但没有任何逐字时间（对逐字源而言不可用）。
    NoWords,
}

impl Fail {
    fn reason(&self) -> String {
        match self {
            Fail::Budget => "budget".to_string(),
            Fail::Http(m) => format!("http:{m}"),
            Fail::Json(m) => format!("json:{m}"),
            Fail::NoMatch(m) => format!("no-match:{m}"),
            Fail::Decode(m) => format!("decode:{m}"),
            Fail::Empty => "empty-lyrics".to_string(),
            Fail::NoWords => "no-word-timings".to_string(),
        }
    }
}

// ------------------------------------------------------------------ 对外接口

/// 用标题/歌手/时长（ms）搜索并抓取酷狗 KRC 逐字歌词。
///
/// - `title` / `artist`：调用方已清理的标题/歌手（artist 可为空）；
/// - `duration_ms`：SMTC 时长（整秒量化即可；0 = 不做时长过滤）；
/// - `budget_ms`：总预算（0 = 默认 12000ms）；三个 HTTP 串行，单请求 ≤8s，超预算提前返回 `None`。
///
/// 成功返回按 `start_ms` 稳定排序的 [`LyricLine`]；`words` 为 KRC 逐字真实时间（不是平均分）。
/// 失败/超时返回 `None`，不会 panic。
#[allow(dead_code)] // 对外兼容接口（旧单测/验收脚本用）；生产经 fetch_word_lyrics_meta
pub fn fetch_word_lyrics(
    title: &str,
    artist: &str,
    duration_ms: u64,
    budget_ms: u64,
) -> Option<Vec<LyricLine>> {
    fetch_word_lyrics_meta(title, artist, duration_ms, budget_ms).ok().map(|p| p.lines)
}

/// 带匹配元数据的抓取结果（v0.12.0 多源选源评分用：标题/歌手/时长来自酷狗搜索候选）。
#[derive(Debug, Clone)]
pub(crate) struct KrcPick {
    pub title: String,
    pub artist: String,
    pub duration_ms: u64,
    pub lines: Vec<LyricLine>,
}

/// 用标题/歌手/时长（ms）搜索并抓取酷狗 KRC 逐字歌词，返回歌词 + 命中的搜索元数据。
pub(crate) fn fetch_word_lyrics_meta(
    title: &str,
    artist: &str,
    duration_ms: u64,
    budget_ms: u64,
) -> Result<KrcPick, String> {
    let t0 = Instant::now();
    let title = title.trim();
    let artist = artist.trim();
    let budget = if budget_ms == 0 { K_DEFAULT_BUDGET_MS } else { budget_ms };
    let deadline = t0 + Duration::from_millis(budget);

    if title.is_empty() {
        crate::logline!("krc fetch skip=empty-title elapsed_ms=0");
        return Err("empty-title".to_string());
    }

    match fetch_with_pick(title, artist, duration_ms, deadline) {
        Ok((lines, pick)) => {
            let word_lines = lines.iter().filter(|l| !l.words.is_empty()).count();
            let words: usize = lines.iter().map(|l| l.words.len()).sum();
            crate::logline!(
                "krc fetch title='{}' artist='{}' elapsed_ms={} lines={} word_lines={} words={} pick='{}' pick_dur={} search_diff_ms={} krc_diff_ms={} tried_search={} tried_krc={} skips={}",
                title,
                artist,
                t0.elapsed().as_millis() as u64,
                lines.len(),
                word_lines,
                words,
                pick.search_song,
                pick.search_dur_ms,
                pick.search_diff_ms,
                pick.krc_diff_ms,
                pick.tried_search,
                pick.tried_krc,
                pick.skips
            );
            Ok(KrcPick {
                title: pick.search_song.clone(),
                artist: pick.search_singer.clone(),
                duration_ms: pick.search_dur_ms,
                lines,
            })
        }
        Err(e) => {
            crate::logline!(
                "krc fetch title='{}' artist='{}' elapsed_ms={} failed reason='{}'",
                title,
                artist,
                t0.elapsed().as_millis() as u64,
                e.reason()
            );
            Err(e.reason())
        }
    }
}

/// 匹配结果诊断（生产日志用，真机验收测试直接打印）。
#[derive(Debug, Clone, Default)]
struct PickInfo {
    /// 搜索候选总数。
    search_cands: usize,
    /// 搜索阶段命中的候选名。
    search_song: String,
    /// 搜索阶段命中的候选歌手（评分/日志用）。
    search_singer: String,
    /// 搜索候选时长（ms）。
    search_dur_ms: u64,
    /// Apple/调用方时长与搜索候选的差（ms）。
    search_diff_ms: u64,
    /// KRC 元数据候选名。
    krc_song: String,
    /// KRC 元数据候选时长（ms）。
    krc_dur_ms: u64,
    /// Apple/调用方时长与 KRC 候选时长的差（ms）。
    krc_diff_ms: u64,
    /// 实际探测过的搜索候选数 / KRC 候选数 / 跳过的候选数（诊断多候选回退）。
    tried_search: usize,
    tried_krc: usize,
    skips: usize,
}

/// 完整抓取流程（测试用；生产入口是 [`fetch_word_lyrics`]）。
fn fetch_with_pick(
    title: &str,
    artist: &str,
    duration_ms: u64,
    deadline: Instant,
) -> Result<(Vec<LyricLine>, PickInfo), Fail> {
    let mut pick = PickInfo::default();

    // 1) 搜索：标题 歌手。
    let keyword = if artist.is_empty() { title.to_string() } else { format!("{title} {artist}") };
    let search_path = format!(
        "/song_search_v2?keyword={}&page=1&pagesize={}&platform=WebFilter&userid=0&clientver=2000\
         &iscorrection=1&privilege_filter=0&filter=10&token=&appid=1014",
        percent_encode(&keyword),
        K_PAGE_SIZE
    );
    // 搜索偶发慢（实测偶发 >4s → 整个源超时）：单次封顶 2.5s，失败且预算够就重试一次。
    let body = match http_get(K_SEARCH_HOST, &search_path, K_REFERER, deadline) {
        Ok(b) => b,
        Err(e) => {
            let rem = deadline.saturating_duration_since(Instant::now()).as_millis() as u64;
            if rem >= K_MIN_REQUEST_MS * 2 {
                crate::logline!("krc retry stage=search reason='{}' remaining_ms={}", e.reason(), rem);
                http_get(K_SEARCH_HOST, &search_path, K_REFERER, deadline)?
            } else {
                return Err(e);
            }
        }
    };
    let json = parse_json_body(&body)?;
    let items = parse_search_items(&json);
    pick.search_cands = items.len();
    crate::logline!(
        "krc search title='{}' artist='{}' cands={}",
        title,
        artist,
        items.len()
    );
    if items.is_empty() {
        return Err(Fail::NoMatch("search"));
    }
    let meta_deadline = deadline;
    // 2) 逐个探测搜索候选 → KRC 元数据 → 下载（坏候选跳过；最多 4 个搜索候选 × 2 个 KRC 候选）。
    let lookup = |item: &SearchItem| -> Result<Vec<KrcCandidate>, Fail> {
        if Instant::now() >= meta_deadline {
            return Err(Fail::Budget);
        }
        let meta_path = format!(
            "/search?ver=1&man=yes&client=mobi&keyword=&duration=&hash={}&album_audio_id={}",
            item.hash, item.album_id
        );
        let body = http_get(K_META_HOST, &meta_path, K_META_REFERER, meta_deadline)?;
        let json = parse_json_body(&body)?;
        Ok(parse_krc_candidates(&json))
    };
    let download = |cand: &KrcCandidate| -> Result<Vec<LyricLine>, Fail> {
        if Instant::now() >= deadline {
            return Err(Fail::Budget);
        }
        let download_path = format!(
            "/download?ver=1&client=pc&id={}&accesskey={}&fmt=krc&charset=utf8",
            cand.id, cand.accesskey
        );
        let body = http_get(K_DOWNLOAD_HOST, &download_path, K_META_REFERER, deadline)?;
        let json = parse_json_body(&body)?;
        let content = json.get("content").and_then(Json::as_str).ok_or(Fail::Json("content"))?;
        if content.trim().is_empty() {
            return Err(Fail::Empty);
        }
        let raw = base64_decode(content).ok_or(Fail::Decode("base64"))?;
        let text = decode_krc_payload(&raw)?;
        let lines = parse_krc_text(&text);
        if lines.is_empty() {
            return Err(Fail::Empty);
        }
        if !lines.iter().any(|l| !l.words.is_empty()) {
            return Err(Fail::NoWords);
        }
        Ok(lines)
    };
    let (item, cand, lines, skips, tried_search, tried_krc) =
        probe_and_download(&items, title, artist, duration_ms, lookup, download)?;
    pick.search_song = item.song.clone();
    pick.search_singer = item.singer.clone();
    pick.search_dur_ms = item.duration_ms;
    pick.search_diff_ms = item.duration_ms.abs_diff(duration_ms);
    pick.krc_song = cand.song.clone();
    pick.krc_dur_ms = cand.duration_ms;
    pick.krc_diff_ms = cand.duration_ms.abs_diff(duration_ms);
    pick.tried_search = tried_search;
    pick.tried_krc = tried_krc;
    pick.skips = skips;
    Ok((lines, pick))
}

// ------------------------------------------------------------------ 匹配

/// 标题/歌手归一化：小写 + 只保留字母数字（去掉空格、括号、连字符等）。
fn normalize(s: &str) -> String {
    s.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect()
}

/// 歌手匹配：归一化后互相包含（调用方没有歌手信息时视为匹配）。
fn singer_match(singer: &str, artist_norm: &str) -> bool {
    if artist_norm.is_empty() {
        return true;
    }
    let s = normalize(singer);
    if s.is_empty() {
        return false;
    }
    s.contains(artist_norm) || artist_norm.contains(&s)
}

/// 搜索候选。
#[derive(Debug, Clone)]
struct SearchItem {
    hash: String,
    song: String,
    singer: String,
    duration_ms: u64,
    album_id: String,
}

/// 从搜索候选里选最匹配的一条。
///
/// 顺序：标题归一化相等 + 歌手匹配 → 标题包含 + 歌手匹配（找不到相等标题时兜底）。
/// 每层内在合格候选里取时长差最小者；最小差必须 ≤ [`K_DURATION_TOL_MS`]。
fn rank_search_items(
    items: &[SearchItem],
    title: &str,
    artist: &str,
    duration_ms: u64,
) -> Vec<SearchItem> {
    let tn = normalize(title);
    if tn.is_empty() {
        return Vec::new();
    }
    let an = normalize(artist);
    let has_duration = duration_ms > 0;

    let mut exact: Vec<&SearchItem> = Vec::new();
    let mut contains: Vec<&SearchItem> = Vec::new();
    for it in items {
        let sn = normalize(&it.song);
        if sn.is_empty() || !singer_match(&it.singer, &an) {
            continue;
        }
        if sn == tn {
            exact.push(it);
        } else if sn.contains(&tn) {
            contains.push(it);
        }
    }
    let mut out: Vec<SearchItem> = Vec::new();
    for mut pool in [exact, contains] {
        pool.sort_by_key(|it| if has_duration { it.duration_ms.abs_diff(duration_ms) } else { 0 });
        for it in pool {
            let diff = if has_duration { it.duration_ms.abs_diff(duration_ms) } else { 0 };
            if has_duration && diff > K_DURATION_TOL_MS {
                continue;
            }
            out.push(it.clone());
        }
    }
    out
}

/// 没有可用搜索候选时的原因（区分「时长都不合适」与「根本没搜到」）。
fn search_no_match_reason(
    items: &[SearchItem],
    title: &str,
    artist: &str,
    duration_ms: u64,
) -> Fail {
    let tn = normalize(title);
    let an = normalize(artist);
    if tn.is_empty() {
        return Fail::NoMatch("empty-title");
    }
    let has_duration = duration_ms > 0;
    let mut title_matched = false;
    for it in items {
        let sn = normalize(&it.song);
        if sn.is_empty() || !singer_match(&it.singer, &an) {
            continue;
        }
        if sn == tn || sn.contains(&tn) {
            title_matched = true;
            if has_duration && it.duration_ms.abs_diff(duration_ms) <= K_DURATION_TOL_MS {
                return Fail::NoMatch("search");
            }
        }
    }
    if title_matched {
        Fail::NoMatch("duration-tolerance")
    } else {
        Fail::NoMatch("search")
    }
}

/// 从搜索候选里选最匹配的一条（v0.12.0 保留给旧单测；生产走 [`rank_search_items`] 多候选探测）。
#[cfg(test)]
fn pick_search_item(
    items: &[SearchItem],
    title: &str,
    artist: &str,
    duration_ms: u64,
) -> Result<SearchItem, Fail> {
    let ranked = rank_search_items(items, title, artist, duration_ms);
    match ranked.into_iter().next() {
        Some(first) => Ok(first),
        None => Err(search_no_match_reason(items, title, artist, duration_ms)),
    }
}

/// KRC 元数据候选。
#[derive(Debug, Clone)]
struct KrcCandidate {
    id: String,
    accesskey: String,
    song: String,
    singer: String,
    duration_ms: u64,
}

/// 从 KRC 元数据候选里选最匹配的一条。
///
/// 候选 `song` 有时是「周杰伦 - 晴天」这种带歌手的写法，有时只是「晴天」；`singer` 有时是
/// 上传者昵称。策略：
/// 1. 标题包含（双向）+ 歌手匹配；
/// 2. 标题包含（双向）+ 不要求歌手（上传者昵称场景兜底）；
/// 每层内取时长差最小者，最小差 ≤ [`K_DURATION_TOL_MS`]。
fn rank_krc_candidates(
    cands: &[KrcCandidate],
    title: &str,
    artist: &str,
    duration_ms: u64,
) -> Vec<KrcCandidate> {
    let tn = normalize(title);
    if tn.is_empty() {
        return Vec::new();
    }
    let an = normalize(artist);
    let has_duration = duration_ms > 0;

    let mut with_singer: Vec<&KrcCandidate> = Vec::new();
    let mut any_title: Vec<&KrcCandidate> = Vec::new();
    for c in cands {
        if c.id.is_empty() || c.accesskey.is_empty() {
            continue;
        }
        let sn = normalize(&c.song);
        if sn.is_empty() || !(sn.contains(&tn) || tn.contains(&sn)) {
            continue;
        }
        any_title.push(c);
        if singer_match(&c.singer, &an) {
            with_singer.push(c);
        }
    }
    let mut out: Vec<KrcCandidate> = Vec::new();
    for mut pool in [with_singer, any_title] {
        pool.sort_by_key(|c| if has_duration { c.duration_ms.abs_diff(duration_ms) } else { 0 });
        for c in pool {
            let diff = if has_duration { c.duration_ms.abs_diff(duration_ms) } else { 0 };
            if has_duration && diff > K_DURATION_TOL_MS {
                continue;
            }
            if out.iter().any(|x| x.id == c.id) {
                continue;
            }
            out.push(c.clone());
        }
    }
    out
}

fn krc_no_match_reason(
    cands: &[KrcCandidate],
    title: &str,
    artist: &str,
    duration_ms: u64,
) -> Fail {
    let tn = normalize(title);
    let an = normalize(artist);
    let has_duration = duration_ms > 0;
    let mut title_matched = false;
    for c in cands {
        if c.id.is_empty() || c.accesskey.is_empty() {
            continue;
        }
        let sn = normalize(&c.song);
        if sn.is_empty() || !(sn.contains(&tn) || tn.contains(&sn)) {
            continue;
        }
        title_matched = true;
        if (!has_duration || c.duration_ms.abs_diff(duration_ms) <= K_DURATION_TOL_MS)
            && singer_match(&c.singer, &an)
        {
            return Fail::NoMatch("krc-candidate");
        }
    }
    if title_matched {
        Fail::NoMatch("krc-duration-tolerance")
    } else {
        Fail::NoMatch("krc-candidate")
    }
}

/// 旧单测入口：取 KRC 元数据候选里最匹配的一条。
#[cfg(test)]
fn pick_krc_candidate(
    cands: &[KrcCandidate],
    title: &str,
    artist: &str,
    duration_ms: u64,
) -> Result<KrcCandidate, Fail> {
    let ranked = rank_krc_candidates(cands, title, artist, duration_ms);
    match ranked.into_iter().next() {
        Some(first) => Ok(first),
        None => Err(krc_no_match_reason(cands, title, artist, duration_ms)),
    }
}

/// 多候选探测（纯逻辑，可注入 lookup/download 做离线测试）：
/// 搜索候选按「标题精确 > 包含、时长差小」排序，逐个取 KRC 元数据、排序候选、下载；
/// 任何一步失败都跳过并继续下一个（最多 [`K_MAX_SEARCH_CANDIDATES`] 个搜索候选 ×
/// [`K_MAX_KRC_CANDIDATES`] 个 KRC 候选）。
///
/// 返回 `(命中的搜索候选, 命中的 KRC 候选, 歌词行, skips, tried_search, tried_krc)`。
fn probe_and_download<F, G>(
    items: &[SearchItem],
    title: &str,
    artist: &str,
    duration_ms: u64,
    mut lookup: F,
    mut download: G,
) -> Result<(SearchItem, KrcCandidate, Vec<LyricLine>, usize, usize, usize), Fail>
where
    F: FnMut(&SearchItem) -> Result<Vec<KrcCandidate>, Fail>,
    G: FnMut(&KrcCandidate) -> Result<Vec<LyricLine>, Fail>,
{
    let ranked = rank_search_items(items, title, artist, duration_ms);
    if ranked.is_empty() {
        return Err(search_no_match_reason(items, title, artist, duration_ms));
    }
    let mut tried_search = 0usize;
    let mut tried_krc = 0usize;
    let mut skips = 0usize;
    let mut last = Fail::NoMatch("krc-candidate");
    for (si, item) in ranked.iter().take(K_MAX_SEARCH_CANDIDATES).enumerate() {
        tried_search += 1;
        let diff = item.duration_ms.abs_diff(duration_ms);
        let cands = match lookup(item) {
            Ok(c) => c,
            Err(e) => {
                skips += 1;
                last = e;
                crate::logline!(
                    "krc skip search_rank={si} pick='{}' pick_dur={} diff_ms={} stage=krc-meta reason='{}'",
                    item.song,
                    item.duration_ms,
                    diff,
                    last.reason()
                );
                continue;
            }
        };
        let krc_ranked = rank_krc_candidates(&cands, title, artist, duration_ms);
        if krc_ranked.is_empty() {
            skips += 1;
            last = krc_no_match_reason(&cands, title, artist, duration_ms);
            crate::logline!(
                "krc skip search_rank={si} pick='{}' pick_dur={} diff_ms={} stage=krc-match krc_cands={} reason='{}'",
                item.song,
                item.duration_ms,
                diff,
                cands.len(),
                last.reason()
            );
            continue;
        }
        for (ki, cand) in krc_ranked.iter().take(K_MAX_KRC_CANDIDATES).enumerate() {
            tried_krc += 1;
            match download(cand) {
                Ok(lines) => {
                    crate::logline!(
                        "krc match search_rank={si} krc_rank={ki} pick='{}' pick_dur={} search_diff_ms={} krc='{}' krc_dur={} krc_diff_ms={} skips={skips}",
                        item.song,
                        item.duration_ms,
                        diff,
                        cand.song,
                        cand.duration_ms,
                        cand.duration_ms.abs_diff(duration_ms)
                    );
                    return Ok((item.clone(), cand.clone(), lines, skips, tried_search, tried_krc));
                }
                Err(e) => {
                    skips += 1;
                    last = e;
                    crate::logline!(
                        "krc skip search_rank={si} krc_rank={ki} id={} krc='{}' krc_dur={} stage=download reason='{}'",
                        cand.id,
                        cand.song,
                        cand.duration_ms,
                        last.reason()
                    );
                }
            }
        }
    }
    let _ = (tried_search, tried_krc);
    Err(last)
}

// ------------------------------------------------------------------ 搜索 JSON → 结构

fn parse_json_body(body: &[u8]) -> Result<Json, Fail> {
    let text = std::str::from_utf8(body).map_err(|_| Fail::Json("utf8"))?;
    // `JsonErr` 的消息透传进失败原因，便于日志定位。
    parse_json_text(text).map_err(|e| Fail::Json(e.0))
}

/// `data.lists[]` → 搜索候选（缺 FileHash / SongName 的条目丢弃）。
fn parse_search_items(json: &Json) -> Vec<SearchItem> {
    let Some(Json::Arr(lists)) = json.get("data").and_then(|d| d.get("lists")) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(lists.len());
    for it in lists {
        let Some(hash) = it.get("FileHash").and_then(json_to_string) else { continue };
        let Some(song) = it.get("SongName").and_then(json_to_string) else { continue };
        let hash = hash.trim().to_string();
        let song = song.trim().to_string();
        if hash.is_empty() || song.is_empty() {
            continue;
        }
        let singer = it.get("SingerName").and_then(json_to_string).unwrap_or_default();
        let duration_ms =
            it.get("Duration").and_then(json_to_u64).map(|s| s.saturating_mul(1000)).unwrap_or(0);
        let album_id = it.get("AlbumID").and_then(json_to_string).unwrap_or_default();
        out.push(SearchItem { hash, song, singer: singer.trim().to_string(), duration_ms, album_id });
    }
    out
}

/// `candidates[]` → KRC 元数据候选。
fn parse_krc_candidates(json: &Json) -> Vec<KrcCandidate> {
    let Some(Json::Arr(cands)) = json.get("candidates") else { return Vec::new() };
    let mut out = Vec::with_capacity(cands.len());
    for c in cands {
        let Some(id) = c.get("id").and_then(json_to_string) else { continue };
        let Some(accesskey) = c.get("accesskey").and_then(json_to_string) else { continue };
        let duration_ms = c.get("duration").and_then(json_to_u64).unwrap_or(0);
        let song = c.get("song").and_then(json_to_string).unwrap_or_default();
        let singer = c.get("singer").and_then(json_to_string).unwrap_or_default();
        out.push(KrcCandidate {
            id: id.trim().to_string(),
            accesskey: accesskey.trim().to_string(),
            song: song.trim().to_string(),
            singer: singer.trim().to_string(),
            duration_ms,
        });
    }
    out
}

/// JSON 值 → 字符串（数字按整数/浮点原样转换）。
fn json_to_string(v: &Json) -> Option<String> {
    match v {
        Json::Str(s) => Some(s.clone()),
        Json::Num(n) if n.is_finite() => {
            if n.fract() == 0.0 {
                Some(format!("{}", *n as i64))
            } else {
                Some(format!("{n}"))
            }
        }
        _ => None,
    }
}

/// JSON 值 → 非负整数（四舍五入）。
fn json_to_u64(v: &Json) -> Option<u64> {
    match v {
        Json::Num(n) if n.is_finite() && *n >= 0.0 => Some(n.round() as u64),
        Json::Str(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

// ------------------------------------------------------------------ HTTP（WinHTTP，独立小 helper）

/// RAII：`WinHttpCloseHandle` 在 Drop 里做；错误路径不会泄漏句柄。
struct HttpHandle(*mut c_void);

impl HttpHandle {
    fn new(p: *mut c_void) -> Option<Self> {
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

fn http_err(what: &str) -> Fail {
    let code = unsafe { GetLastError().0 };
    Fail::Http(format!("{what} err={code}"))
}

/// WinHTTP HTTPS GET（同步）。`deadline` 控制总预算，单请求额外有 8s 上限。
///
/// 每次调用自建 session/connect（三个请求分别属于三个 host，复用没有收益），
/// 非 200 / 超时 / 空 body / 超过 2MB 全部返回 `Err`。
fn http_get(
    host: &str,
    path: &str,
    referer: &str,
    deadline: Instant,
) -> Result<Vec<u8>, Fail> {
    let remaining = deadline.saturating_duration_since(Instant::now()).as_millis() as u64;
    if remaining < K_MIN_REQUEST_MS {
        return Err(Fail::Budget);
    }
    let timeout = remaining.min(K_REQUEST_TIMEOUT_MS) as i32;
    // 分阶段超时收紧：DNS/建连封顶，避免慢网下请求被阶段超时累加拖满总预算。
    let resolve = timeout.min(800);
    let connect = timeout.min(1_200);
    unsafe {
        let agent = wide(K_USER_AGENT);
        let session = HttpHandle::new(WinHttpOpen(
            PCWSTR::from_raw(agent.as_ptr()),
            WINHTTP_ACCESS_TYPE_NO_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ))
        .ok_or_else(|| http_err("WinHttpOpen"))?;

        WinHttpSetTimeouts(session.0, resolve, connect, timeout, timeout)
            .map_err(|_| http_err("WinHttpSetTimeouts"))?;

        let host_w = wide(host);
        let conn = HttpHandle::new(WinHttpConnect(
            session.0,
            PCWSTR::from_raw(host_w.as_ptr()),
            443,
            0,
        ))
        .ok_or_else(|| http_err("WinHttpConnect"))?;

        let verb = wide("GET");
        let object = wide(path);
        let req = HttpHandle::new(WinHttpOpenRequest(
            conn.0,
            PCWSTR::from_raw(verb.as_ptr()),
            PCWSTR::from_raw(object.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))
        .ok_or_else(|| http_err("WinHttpOpenRequest"))?;

        // 酷狗要求浏览器 UA + Referer；明确 identity，避免拿到压缩体后无法解析。
        let headers: Vec<u16> = format!(
            "User-Agent: {K_USER_AGENT}\r\nReferer: {referer}\r\nAccept: application/json, \
             text/plain, */*\r\nAccept-Encoding: identity\r\n"
        )
        .encode_utf16()
        .collect();
        WinHttpAddRequestHeaders(req.0, &headers, WINHTTP_ADDREQ_FLAG_ADD)
            .map_err(|_| http_err("WinHttpAddRequestHeaders"))?;

        if Instant::now() >= deadline {
            return Err(Fail::Budget);
        }
        WinHttpSendRequest(req.0, None, None, 0, 0, 0).map_err(|_| http_err("WinHttpSendRequest"))?;
        if Instant::now() >= deadline {
            return Err(Fail::Budget);
        }
        WinHttpReceiveResponse(req.0, std::ptr::null_mut())
            .map_err(|_| http_err("WinHttpReceiveResponse"))?;

        // 状态码。
        let mut status: u32 = 0;
        let mut status_len: u32 = std::mem::size_of::<u32>() as u32;
        let mut index: u32 = 0;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut c_void),
            &mut status_len,
            &mut index,
        )
        .map_err(|_| http_err("WinHttpQueryHeaders"))?;
        if status != 200 {
            return Err(Fail::Http(format!("status {status}")));
        }

        // 读完整 body。
        let mut body: Vec<u8> = Vec::new();
        let mut buf = [0u8; 16 * 1024];
        loop {
            if Instant::now() >= deadline {
                // 读 body 途中超预算：当作超时。
                return Err(Fail::Http("read-timeout".to_string()));
            }
            let mut avail: u32 = 0;
            WinHttpQueryDataAvailable(req.0, &mut avail)
                .map_err(|_| http_err("WinHttpQueryDataAvailable"))?;
            if avail == 0 {
                break;
            }
            let want = avail.min(buf.len() as u32);
            let mut read: u32 = 0;
            WinHttpReadData(req.0, buf.as_mut_ptr() as *mut c_void, want, &mut read)
                .map_err(|_| http_err("WinHttpReadData"))?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&buf[..read as usize]);
            if body.len() > K_MAX_BODY_BYTES {
                return Err(Fail::Http("body-too-large".to_string()));
            }
        }
        if body.is_empty() {
            return Err(Fail::Http("empty-body".to_string()));
        }
        Ok(body)
    }
}

// ------------------------------------------------------------------ KRC 解密

/// base64 解码（标准字母表，容忍换行/空白；`=` 只能出现在尾部）。
fn base64_decode(input: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let cleaned: Vec<u8> =
        input.as_bytes().iter().copied().filter(|b| !b.is_ascii_whitespace()).collect();
    if cleaned.is_empty() {
        return Some(Vec::new());
    }
    if cleaned.len() % 4 != 0 {
        return None;
    }
    let pad = cleaned.iter().rev().take_while(|&&b| b == b'=').count();
    if pad > 2 {
        return None;
    }
    let data_len = cleaned.len() - pad;
    if cleaned[..data_len].iter().any(|&b| b == b'=') {
        return None;
    }
    let mut out = Vec::with_capacity(cleaned.len() / 4 * 3);
    let mut acc: u32 = 0;
    let mut bits: u32 = 0;
    for &b in &cleaned[..data_len] {
        let v = val(b)? as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1u32 << bits) - 1;
        }
    }
    Some(out)
}

/// XOR 解密 + zlib 解压 KRC 二进制 → UTF-8 文本。
///
/// 二进制布局：`krc1` magic（4 字节）+ XOR(zlib(UTF-8 文本))。
/// zlib 用 flate2（纯 Rust `miniz_oxide` 后端）；少数变体是裸 deflate（无 2 字节 zlib 头），
/// 第二遍跳过 zlib 头再试一次。
fn decode_krc_payload(raw: &[u8]) -> Result<String, Fail> {
    let body = raw.strip_prefix(b"krc1").ok_or(Fail::Decode("magic"))?;
    let mut plain = Vec::with_capacity(body.len());
    for (i, &b) in body.iter().enumerate() {
        plain.push(b ^ K_KRC_XOR_KEY[i % K_KRC_XOR_KEY.len()]);
    }
    let inflated = inflate_zlib(&plain).ok_or(Fail::Decode("inflate"))?;
    String::from_utf8(inflated).map_err(|_| Fail::Decode("utf8"))
}

/// zlib inflate；带 zlib 头失败时按裸 deflate 重试（兼容变体）。
fn inflate_zlib(data: &[u8]) -> Option<Vec<u8>> {
    use flate2::read::{DeflateDecoder, ZlibDecoder};

    let mut out = Vec::new();
    if ZlibDecoder::new(data).read_to_end(&mut out).is_ok() && !out.is_empty() {
        return Some(out);
    }
    // 兼容：少数 KRC 变体是裸 deflate。zlib 头满足 (CMF*256+FLG) % 31 == 0。
    let has_zlib_header = data.len() > 2
        && (((data[0] as u16) << 8) | data[1] as u16) % 31 == 0
        && (data[0] & 0x0f) == 8;
    let body = if has_zlib_header { &data[2..] } else { data };
    out.clear();
    DeflateDecoder::new(body).read_to_end(&mut out).ok()?;
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

// ------------------------------------------------------------------ KRC 解析

/// KRC 文本 → 行级 + 逐字歌词（按 `start_ms` 稳定排序）。
///
/// 规则：
/// - 文件头 BOM 容忍；空行跳过；
/// - `[...]` 内是「数字,数字」才当行头（`[id:]` / `[ar:]` / `[offset:]` 等元数据行全部忽略；
///   其它任何乱行直接跳过）；
/// - 行头后按 `<off,dur,第三字段>` 切词，标签之间的文本原样采集（英文一个标签可跟整个单词含空格）；
/// - `<0,0,0>` 之类空文本占位直接丢弃；`words` 为空的行保留为行级（渲染退化）；
/// - 行 `end_ms` = 行头 `start+dur`，但不短于末词 `end`；零宽词 `end` 补到下一词/行尾。
fn parse_krc_text(text: &str) -> Vec<LyricLine> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut out: Vec<LyricLine> = Vec::new();
    for raw in text.split('\n') {
        let line = raw.trim_end_matches('\r');
        let line = line.strip_prefix('\u{feff}').unwrap_or(line);
        if line.trim().is_empty() {
            continue;
        }
        if let Some(l) = parse_krc_line(line) {
            out.push(l);
        }
    }
    out.retain(|l| !l.text.is_empty() || !l.words.is_empty());
    out.sort_by_key(|l| l.start_ms);
    finalize_lines(&mut out);
    out
}

/// 解析单行 `[start,dur]<off,dur,..>词...`；不是合法 KRC 行返回 `None`。
fn parse_krc_line(line: &str) -> Option<LyricLine> {
    let line = line.trim_start();
    let rest = line.strip_prefix('[')?;
    let close = rest.find(']')?;
    let (start_ms, dur_ms) = parse_u64_pair(&rest[..close])?;
    let body = &rest[close + 1..];

    // 第一个 '<' 之前的文本（正常 KRC 行为空；容错时保留）。
    let first_lt = body.find('<');
    let mut plain = String::new();
    let mut prefix_nonempty = false;
    match first_lt {
        Some(pos) => {
            plain.push_str(&body[..pos]);
            prefix_nonempty = !body[..pos].trim().is_empty();
        }
        None => plain.push_str(body), // 纯文本行：整段都是行文本。
    }

    let mut words: Vec<Word> = Vec::new();
    let mut pos = first_lt.unwrap_or(body.len());
    while pos < body.len() {
        let Some(gt_rel) = body[pos..].find('>') else { break };
        let gt = pos + gt_rel;
        let tag = &body[pos + 1..gt];
        let text_start = gt + 1;
        let next_lt = body[text_start..].find('<').map(|p| text_start + p).unwrap_or(body.len());
        let seg = &body[text_start..next_lt];
        // 无论标签是否合法，标签之间的文本都算行文本（去掉标签后拼接）。
        plain.push_str(seg);
        if let Some((off, wdur)) = parse_u64_pair(tag) {
            // 空文本段（`<0,0,0>` 占位）丢弃；**纯空白段保留**（如 `<399,399,0> ` 是英文词间空格，
            // v0.12.0 实测《Coming Home》282s 版：丢掉它会导致 Σ词字符 != 行文本 → 整行退化行级）。
            if !seg.is_empty() {
                let w_start = start_ms.saturating_add(off);
                words.push(Word {
                    start_ms: w_start,
                    end_ms: w_start.saturating_add(wdur),
                    text: seg.to_string(),
                });
            }
        }
        pos = next_lt;
    }

    // 行文本与词表对齐（v0.12.0）：无前缀文本时把首尾纯空白词裁掉、`text = Σ词文本`，
    // 保证渲染侧「Σ词字符 == 行文本」全行满足（逐字擦除不再退化行级）。有前缀文本
    // （容错样本 `前缀<0,100,0>词`）保持 `text=plain.trim()`，该行按行级退化。
    let mut text = plain.trim().to_string();
    if !words.is_empty() && !prefix_nonempty {
        while words.first().map_or(false, |w| w.text.trim().is_empty()) {
            words.remove(0);
        }
        while words.last().map_or(false, |w| w.text.trim().is_empty()) {
            words.pop();
        }
        if !words.is_empty() {
            text = words.iter().map(|w| w.text.as_str()).collect();
        }
    }
    if text.is_empty() && words.is_empty() {
        return None;
    }
    Some(LyricLine { start_ms, end_ms: start_ms.saturating_add(dur_ms), text, words })
}

/// 解析「a,b」（KRC 行头/词标签的前两个字段，后续字段忽略）。
fn parse_u64_pair(s: &str) -> Option<(u64, u64)> {
    let mut it = s.split(',');
    let a = it.next()?.trim().parse::<u64>().ok()?;
    let b = it.next()?.trim().parse::<u64>().ok()?;
    Some((a, b))
}

/// 行后处理：行 end 兜底、零宽词补宽、保持 words 内 start 单调（不重排文本）。
fn finalize_lines(lines: &mut [LyricLine]) {
    // 1) 行 end 不短于末词 end。
    for l in lines.iter_mut() {
        if let Some(last) = l.words.last() {
            if last.end_ms > l.end_ms {
                l.end_ms = last.end_ms;
            }
        }
    }
    // 2) 行头 dur=0 且没有词尾可依：用下一行 start，最后一行用 8s 兜底。
    let n = lines.len();
    for i in 0..n {
        if lines[i].end_ms <= lines[i].start_ms {
            let next = lines.get(i + 1).map(|l| l.start_ms).unwrap_or(0);
            lines[i].end_ms = if next > lines[i].start_ms {
                next
            } else {
                lines[i].start_ms.saturating_add(K_LAST_LINE_FALLBACK_MS)
            };
        }
    }
    // 3) 零宽词（dur=0）：补到下一词 start，否则行尾。
    for l in lines.iter_mut() {
        let line_end = l.end_ms;
        for j in 0..l.words.len() {
            if l.words[j].end_ms > l.words[j].start_ms {
                continue;
            }
            let next_start = l.words.get(j + 1).map(|w| w.start_ms);
            let end = match next_start {
                Some(ns) if ns > l.words[j].start_ms => ns,
                _ => line_end,
            };
            l.words[j].end_ms = end.max(l.words[j].start_ms);
        }
    }
}

// ------------------------------------------------------------------ URL 编码

/// UTF-8 percent-encode（unreserved 之外全部 `%XX` 大写）。
fn percent_encode(s: &str) -> String {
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
                out.push(HEX[(b & 0x0f) as usize] as char);
            }
        }
    }
    out
}

// ------------------------------------------------------------------ 极简 JSON 解析（零依赖约定）

#[derive(Debug, Clone, PartialEq)]
enum Json {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

impl Json {
    fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Obj(fields) => fields.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }
}

#[derive(Debug)]
struct JsonErr(&'static str);

struct JsonParser<'a> {
    b: &'a [u8],
    i: usize,
    depth: u32,
}

/// 解析一段标准 JSON（UTF-8 输入，对象/数组/字符串/数字/布尔/null）。
fn parse_json_text(text: &str) -> Result<Json, JsonErr> {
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
                std::str::from_utf8(&self.b[start..self.i])
                    .map_err(|_| JsonErr("bad utf8 string"))?,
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
                            out.push('\u{000c}');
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
                            let code = if (0xd800..=0xdbff).contains(&hi) {
                                if self.peek() != Some(b'\\')
                                    || self.b.get(self.i + 1).copied() != Some(b'u')
                                {
                                    return Err(JsonErr("lone surrogate"));
                                }
                                self.i += 2;
                                let lo = self.hex4()?;
                                if !(0xdc00..=0xdfff).contains(&lo) {
                                    return Err(JsonErr("bad surrogate pair"));
                                }
                                0x10000 + ((hi - 0xd800) << 10) + (lo - 0xdc00)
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
        let s = self.b.get(self.i..self.i + 4).ok_or(JsonErr("short unicode escape"))?;
        let s = std::str::from_utf8(s).map_err(|_| JsonErr("bad unicode escape"))?;
        let v = u32::from_str_radix(s, 16).map_err(|_| JsonErr("bad unicode escape"))?;
        self.i += 4;
        Ok(v)
    }

    fn array(&mut self) -> Result<Json, JsonErr> {
        self.i += 1;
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
                Some(b',') => self.i += 1,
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
        self.i += 1;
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
                Some(b',') => self.i += 1,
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

// ------------------------------------------------------------------ 单测（离线）

#[cfg(test)]
mod tests {
    use super::*;

    /// 真实《蜘蛛》前 2 行正文（版权小片段）。
    const SPIDER_HEAD: &[u8] = include_bytes!("../verify/v0517-krc/fixtures/spider_head.krc");
    /// 真实《晴天》片段（含 BOM + 英文唱名多字符标签）。
    const SUNNY_ENGLISH: &[u8] = include_bytes!("../verify/v0517-krc/fixtures/sunny_english.krc");
    /// 合成边界样本（元数据行/乱行/空行/占位/零宽词/无标签行）。
    const EDGE_CASES: &[u8] = include_bytes!("../verify/v0517-krc/fixtures/edge_cases.krc");

    // ---- base64

    #[test]
    fn base64_decodes_rfc4648_vectors() {
        assert_eq!(base64_decode("a3JjMQ==").unwrap(), b"krc1");
        assert_eq!(base64_decode("AAEC").unwrap(), vec![0, 1, 2]);
        assert_eq!(base64_decode("6JyY6Jub").unwrap(), "蜘蛛".as_bytes());
        // 容忍换行/空白（HTTP body 里可能折行）。
        assert_eq!(base64_decode("a3Jj\r\nMQ==").unwrap(), b"krc1");
        assert_eq!(base64_decode("").unwrap(), Vec::<u8>::new());
        // 非法输入。
        assert!(base64_decode("a3Jj!Q==").is_none());
        assert!(base64_decode("abc").is_none());
        assert!(base64_decode("ab=c").is_none());
    }

    // ---- 解密 + 解压 + 解析（真实样本）

    #[test]
    fn spider_excerpt_decrypts_and_parses_real_word_timings() {
        let text = decode_krc_payload(SPIDER_HEAD).expect("KRC 解密+inflate 应成功");
        assert!(text.contains("[ti:蜘蛛]"), "元数据应保留在原文里");

        let lines = parse_krc_text(&text);
        // fixture 里 4 行元数据被忽略，剩 3 行标题/词曲 + 2 行正文。
        assert_eq!(lines.len(), 5, "lines={lines:#?}");

        let line = lines.iter().find(|l| l.start_ms == 15_972).expect("第一行正文");
        assert_eq!(line.end_ms, 15_972 + 6_204);
        assert_eq!(line.text, "我在爱经过地方结网");
        assert_eq!(line.words.len(), 9);
        // 逐字真实时间（相对行首 offset + dur，不是平均分）。
        assert_eq!(
            line.words[0],
            Word { start_ms: 15_972, end_ms: 16_352, text: "我".to_string() }
        );
        assert_eq!(
            line.words[1],
            Word { start_ms: 16_352, end_ms: 17_342, text: "在".to_string() }
        );
        assert_eq!(line.words[8].start_ms, 15_972 + 5_284);
        assert_eq!(line.words[8].text, "网");

        let second = lines.iter().find(|l| l.start_ms == 21_876).expect("第二行正文");
        assert_eq!(second.text, "然后在角落静静地盼望");
        assert_eq!(second.words.first().unwrap().text, "然");

        // 词 start 单调且落在行区间内。
        for l in &lines {
            let starts: Vec<u64> = l.words.iter().map(|w| w.start_ms).collect();
            assert!(starts.windows(2).all(|w| w[0] <= w[1]), "词时间应单调: {starts:?}");
            for w in &l.words {
                assert!(w.start_ms >= l.start_ms && w.start_ms <= l.end_ms);
            }
        }
    }

    #[test]
    fn sunny_excerpt_handles_bom_and_english_multi_char_tags() {
        let text = decode_krc_payload(SUNNY_ENGLISH).expect("KRC 解密+inflate 应成功");
        assert!(text.starts_with('\u{feff}'), "fixture 带 BOM");

        let lines = parse_krc_text(&text);
        assert_eq!(lines.len(), 4, "4 行元数据忽略后剩 4 行正文");
        assert_eq!(lines[0].text, "故事的小黄花");

        let en = lines.iter().find(|l| l.start_ms == 42_788).expect("英文唱名行");
        assert_eq!(en.end_ms, 42_788 + 3_032);
        assert_eq!(en.text, "Re So So Si Do Si La");
        assert_eq!(en.words.len(), 7);
        // 一个 <...> 标签后跟整个英文单词（含尾随空格），按标签间原样采集。
        assert_eq!(en.words[0], Word { start_ms: 42_788, end_ms: 43_192, text: "Re ".to_string() });
        assert_eq!(en.words[1].text, "So ");
        assert_eq!(en.words[6].start_ms, 42_788 + 2_578);
        assert_eq!(en.words[6].text, "La");
        assert_eq!(en.words[6].end_ms, en.end_ms);
    }

    // ---- 边界/容错（合成样本）

    #[test]
    fn edge_cases_parse_tolerates_garbage_placeholders_and_empty_lines() {
        let text = decode_krc_payload(EDGE_CASES).expect("合成样本也应走完整解密链");
        let lines = parse_krc_text(&text);

        // 元数据行/乱行/空行/纯占位行剔除后剩 6 行（按 start 排序）。
        let starts: Vec<u64> = lines.iter().map(|l| l.start_ms).collect();
        assert_eq!(starts, vec![500, 1_500, 5_000, 7_000, 9_000, 9_500], "lines={lines:#?}");

        // 无逐字标签的纯文本行：保留行级，words 为空（渲染退化）。
        assert_eq!(lines[0].text, "纯文本无逐字标签");
        assert_eq!(lines[0].start_ms, 500);
        assert_eq!(lines[0].end_ms, 1_500);
        assert!(lines[0].words.is_empty());

        // 零宽词（<500,0,0>世）补到下一词 start；文本拼接正确。
        let l1 = &lines[1];
        assert_eq!(l1.text, "你好世界");
        assert_eq!(l1.end_ms, 3_500);
        assert_eq!(l1.words.len(), 4);
        assert_eq!(l1.words[2].text, "世");
        assert_eq!(l1.words[2].start_ms, 2_000);
        assert_eq!(l1.words[2].end_ms, 2_400, "零宽词补到下一词");
        assert_eq!(l1.words[3].start_ms, 2_400);

        // 空标签占位 + 原样文本。
        let l3 = &lines[3];
        assert_eq!(l3.text, "空标签前缀");
        assert_eq!(l3.words.len(), 1);
        assert_eq!(l3.words[0].start_ms, 7_100);

        // 行头前的前缀文本保留。
        let l4 = &lines[4];
        assert_eq!(l4.text, "前缀词");
        assert_eq!(l4.words.len(), 1);

        // 同 start 的零宽词/正常词：全行 words start 单调。
        let l5 = &lines[5];
        assert_eq!(l5.text, "ABC");
        let wstarts: Vec<u64> = l5.words.iter().map(|w| w.start_ms).collect();
        assert_eq!(wstarts, vec![9_500, 9_500, 9_600]);
        assert!(wstarts.windows(2).all(|w| w[0] <= w[1]));
    }

    #[test]
    fn krc_keeps_internal_space_words_and_trims_edge_whitespace() {
        // 实测《Coming Home》282s 版：`<399,399,0> ` 是词间空格，必须保留为词，否则 Σ词 != 行文本。
        let lines = parse_krc_text(
            "[0,1000]<0,100,0>Coming<100,100,0> <200,100,0>Home<300,100,0> \n\
             [1000,1000]<0,100,0> <100,100,0>A<200,100,0> \n",
        );
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "Coming Home");
        assert_eq!(lines[0].words.len(), 3);
        assert_eq!(lines[0].words[1].text, " ");
        assert_eq!(lines[0].words[1].start_ms, 100);
        let wc: usize = lines[0].words.iter().map(|w| w.text.chars().count()).sum();
        assert_eq!(wc, lines[0].text.chars().count());
        // 行首/行尾纯空白词裁掉：文本仍为 "A"、词表只剩 A，Σ词 == 行文本。
        assert_eq!(lines[1].text, "A");
        assert_eq!(lines[1].words.len(), 1);
        assert_eq!(lines[1].words[0].text, "A");
        assert_eq!(lines[1].words[0].start_ms, 1_100);
    }

    #[test]
    fn malformed_lines_are_skipped_or_tolerated() {
        let text = "\u{feff}[id:$00000000]\n\
                    [ar:测试]\n\
                    [100,200]<0,50,0>好<50,0,0>坏\n\
                    [300]bad-header\n\
                    no bracket at all\n\
                    [abc,def]<0,1,0>bad\n\
                    [400,100]<0,50,0>未闭合<50\n";
        let lines = parse_krc_text(text);
        assert_eq!(lines.len(), 2, "lines={lines:#?}");
        assert_eq!(lines[0].start_ms, 100);
        assert_eq!(lines[0].text, "好坏");
        assert_eq!(lines[0].words.len(), 2);
        // 未闭合的 '<' 之后不再产生新词，但已采集的文本不丢。
        assert_eq!(lines[1].start_ms, 400);
        assert_eq!(lines[1].text, "未闭合");
        assert_eq!(lines[1].words.len(), 1);
    }

    #[test]
    fn zero_duration_line_gets_fallback_end() {
        let lines = parse_krc_text("[1000,0]<0,0,0>X\n");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].start_ms, 1_000);
        assert_eq!(lines[0].end_ms, 1_000 + K_LAST_LINE_FALLBACK_MS);
        assert_eq!(lines[0].words[0].end_ms, 1_000 + K_LAST_LINE_FALLBACK_MS);
    }

    #[test]
    fn lines_are_stably_sorted_by_start() {
        let lines = parse_krc_text("[2000,500]<0,100,0>二\n[1000,500]<0,100,0>一\n[2000,500]<0,100,0>后\n");
        let texts: Vec<&str> = lines.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, vec!["一", "二", "后"]);
    }

    // ---- 匹配（纯函数）

    fn item(song: &str, singer: &str, secs: u64, hash: &str) -> SearchItem {
        SearchItem {
            hash: hash.to_string(),
            song: song.to_string(),
            singer: singer.to_string(),
            duration_ms: secs * 1000,
            album_id: String::new(),
        }
    }

    #[test]
    fn search_pick_prefers_exact_title_then_min_duration_diff() {
        let items = vec![
            item("蜘蛛 Spider (清唱版)", "林志炫", 190, "h1"),
            item("蜘蛛 (纯音乐)", "林志炫", 259, "h2"),
            item("蜘蛛", "林志炫", 266, "h3"),
        ];
        // 精确标题优先，即使包含候选时长更接近（纯音乐 259s 会被排除）。
        let pick = pick_search_item(&items, "蜘蛛", "林志炫", 261_949).unwrap();
        assert_eq!(pick.hash, "h3");
        assert_eq!(pick.duration_ms, 266_000);
        assert_eq!(pick.duration_ms.abs_diff(261_949), 4_051);
    }

    #[test]
    fn search_pick_rejects_too_far_duration() {
        let items = vec![item("晴天", "周杰伦", 299, "h1")];
        let err = pick_search_item(&items, "晴天", "周杰伦", 269_747).unwrap_err();
        assert!(matches!(err, Fail::NoMatch("duration-tolerance")), "err={err:?}");
    }

    #[test]
    fn search_pick_falls_back_to_contains_when_no_exact() {
        let items = vec![
            item("晴天 (Live)", "周杰伦", 269, "h1"),
            item("晴天 (Live)", "周杰伦", 299, "h2"),
        ];
        let pick = pick_search_item(&items, "晴天", "周杰伦", 269_747).unwrap();
        assert_eq!(pick.hash, "h1");
    }

    fn krc_cand(song: &str, singer: &str, ms: u64, id: &str) -> KrcCandidate {
        KrcCandidate {
            id: id.to_string(),
            accesskey: format!("key{id}"),
            song: song.to_string(),
            singer: singer.to_string(),
            duration_ms: ms,
        }
    }

    #[test]
    fn krc_pick_prefers_singer_match_then_min_duration_diff() {
        let cands = vec![
            krc_cand("晴天", "小安逸", 269_784, "1"),
            krc_cand("周杰伦 - 晴天", "hjt", 269_944, "2"),
            krc_cand("晴天", "周杰伦", 269_818, "3"),
        ];
        let pick = pick_krc_candidate(&cands, "晴天", "周杰伦", 269_747).unwrap();
        assert_eq!(pick.id, "3", "歌手匹配优先");
        assert_eq!(pick.duration_ms, 269_818);
    }

    #[test]
    fn krc_pick_falls_back_to_title_only_when_uploader_is_nickname() {
        let cands = vec![
            krc_cand("晴天", "小安逸", 269_784, "1"),
            krc_cand("晴天:从前从前有个人爱你很久 (节目)", "沫碎颜", 269_784, "2"),
        ];
        let pick = pick_krc_candidate(&cands, "晴天", "周杰伦", 269_747).unwrap();
        assert_eq!(pick.id, "1");
    }

    // ---- 多候选探测（v0.12.0：真实《蒙娜丽莎的眼泪》263s 坏候选 → 270s 候选）

    #[test]
    fn probe_skips_bad_263_candidate_and_lands_on_270() {
        let items = vec![
            item("蒙娜丽莎的眼泪", "林志炫", 270, "F8C6"),
            item("蒙娜丽莎的眼泪 (Live)", "林志炫", 295, "65E2"),
            item("蒙娜丽莎的眼泪", "林志炫", 263, "F92C"),
            item("蒙娜丽莎的眼泪", "林志炫", 60, "6A40"),
        ];
        let mut seen: Vec<String> = Vec::new();
        let lookup = |it: &SearchItem| -> Result<Vec<KrcCandidate>, Fail> {
            seen.push(it.hash.clone());
            match it.hash.as_str() {
                // 真实失败形态：263s 候选的 KRC 元数据只回一条无关曲目（时长 320s）。
                "F92C" => Ok(vec![krc_cand(
                    "The Seasons Op. 37b: June - Barcarole",
                    "arkady sevidov",
                    320_317,
                    "19525574",
                )]),
                // 270s 候选有正确 KRC 元数据。
                "F8C6" => Ok(vec![
                    krc_cand("蒙娜丽莎的眼泪", "林志炫", 270_519, "136986608"),
                    krc_cand("蒙娜丽莎的眼泪", "林志炫", 270_393, "135121839"),
                ]),
                _ => Ok(Vec::new()),
            }
        };
        let download = |c: &KrcCandidate| -> Result<Vec<LyricLine>, Fail> {
            if c.id == "136986608" {
                Ok(vec![LyricLine {
                    start_ms: 1_000,
                    end_ms: 2_000,
                    text: "甲".to_string(),
                    words: vec![Word { start_ms: 1_000, end_ms: 2_000, text: "甲".to_string() }],
                }])
            } else {
                Err(Fail::NoMatch("download-fail"))
            }
        };
        let (picked_item, cand, lines, skips, tried_search, tried_krc) =
            probe_and_download(&items, "蒙娜丽莎的眼泪", "林志炫", 266_000, lookup, download)
                .expect("263s 坏候选应被跳过、270s 候选应成功");
        assert_eq!(picked_item.hash, "F8C6", "最终应落到 270s 候选");
        assert_eq!(picked_item.duration_ms, 270_000);
        assert_eq!(cand.id, "136986608");
        assert_eq!(lines.len(), 1);
        // 263s 候选被跳过（1）；270s 候选里更贴近的 270393ms（id=135121839）先试但下载失败（+1），
        // 再试 270519ms（id=136986608）成功。
        assert_eq!(skips, 2);
        assert_eq!(tried_search, 2, "试了 263s、270s 两个搜索候选");
        assert_eq!(tried_krc, 2);
        // 263s 排第一（diff 3s < 270s 的 4s），且被探测过；295s/60s 超 8s 容差被排除。
        assert_eq!(seen, vec!["F92C".to_string(), "F8C6".to_string()]);
    }

    #[test]
    fn probe_tries_next_krc_candidate_when_download_fails() {
        let items = vec![item("晴天", "周杰伦", 270, "h1")];
        let lookup = |_: &SearchItem| -> Result<Vec<KrcCandidate>, Fail> {
            Ok(vec![
                krc_cand("晴天", "周杰伦", 269_800, "bad"),
                krc_cand("晴天", "周杰伦", 269_900, "good"),
            ])
        };
        let download = |c: &KrcCandidate| -> Result<Vec<LyricLine>, Fail> {
            if c.id == "good" {
                Ok(vec![LyricLine {
                    start_ms: 0,
                    end_ms: 1_000,
                    text: "晴".to_string(),
                    words: vec![Word { start_ms: 0, end_ms: 1_000, text: "晴".to_string() }],
                }])
            } else {
                Err(Fail::Decode("krc"))
            }
        };
        let (_, cand, _, skips, _, tried_krc) =
            probe_and_download(&items, "晴天", "周杰伦", 269_747, lookup, download).unwrap();
        assert_eq!(cand.id, "good");
        assert_eq!(skips, 1);
        assert_eq!(tried_krc, 2);
    }

    #[test]
    fn probe_errors_are_readable_when_everything_fails() {
        let items = vec![item("晴天", "周杰伦", 270, "h1")];
        let lookup = |_: &SearchItem| -> Result<Vec<KrcCandidate>, Fail> {
            Ok(vec![krc_cand("晴天", "周杰伦", 269_800, "bad")])
        };
        let download = |_: &KrcCandidate| -> Result<Vec<LyricLine>, Fail> { Err(Fail::NoWords) };
        let err = probe_and_download(&items, "晴天", "周杰伦", 269_747, lookup, download).unwrap_err();
        assert_eq!(err.reason(), "no-word-timings");
    }

    // ---- JSON / URL

    #[test]
    fn json_parses_kugou_like_payload() {
        let j = parse_json_text(
            r#"{"data":{"lists":[{"FileHash":"ABC","SongName":"蜘蛛","SingerName":"林志炫","Duration":266,"AlbumID":974304}]}}"#,
        )
        .unwrap();
        let items = parse_search_items(&j);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].hash, "ABC");
        assert_eq!(items[0].duration_ms, 266_000);
        assert_eq!(items[0].album_id, "974304");
    }

    #[test]
    fn json_rejects_truncated() {
        assert!(parse_json_text("{\"a\":1").is_err());
        assert!(parse_json_text("not json").is_err());
    }

    #[test]
    fn percent_encode_handles_cjk_and_space() {
        assert_eq!(percent_encode("蜘蛛 林志炫"), "%E8%9C%98%E8%9B%9B%20%E6%9E%97%E5%BF%97%E7%82%AB");
        assert_eq!(percent_encode("A-Z_0.9~"), "A-Z_0.9~");
    }

    #[test]
    fn tiny_budget_returns_none_without_network_or_panic() {
        // 预算小于单请求最低门槛：应在发 HTTP 之前就失败返回 None，不 panic、不阻塞。
        let t0 = Instant::now();
        let got = fetch_word_lyrics("蜘蛛", "林志炫", 261_949, 1);
        assert!(got.is_none());
        assert!(t0.elapsed().as_millis() < 500, "预算耗尽应立即返回");
        // 空标题同样不 panic。
        assert!(fetch_word_lyrics("", "", 0, 12_000).is_none());
    }

    // ---- 真机验收（默认 ignored；需要网络）

    #[test]
    #[ignore = "真实网络：酷狗 KRC 三首；cargo test --bin mland krc_net_ -- --ignored --nocapture --test-threads=1"]
    fn krc_net_fetch_three_songs() {
        // Apple Music 目录时长（iTunes Search API，ms）作为 SMTC duration 的等价输入。
        let cases: [(&str, &str, u64); 3] = [
            ("蜘蛛", "林志炫", 261_949),
            ("洋葱", "杨宗纬", 278_400),
            ("晴天", "周杰伦", 269_747),
        ];
        for (title, artist, duration_ms) in cases {
            // ① 验收走对外接口 `fetch_word_lyrics`。
            let t0 = Instant::now();
            let lines = fetch_word_lyrics(title, artist, duration_ms, K_DEFAULT_BUDGET_MS)
                .unwrap_or_else(|| panic!("{title}/{artist} KRC 抓取失败"));
            let elapsed = t0.elapsed().as_millis() as u64;

            // ② 再跑一次内部流程只为打印选中的候选/时长差（REPORT 用）。
            let deadline = Instant::now() + Duration::from_millis(K_DEFAULT_BUDGET_MS);
            let (_, pick) = fetch_with_pick(title, artist, duration_ms, deadline)
                .unwrap_or_else(|e| panic!("{title}/{artist} 诊断抓取失败: {}", e.reason()));

            let words: usize = lines.iter().map(|l| l.words.len()).sum();
            println!(
                "KRC_RESULT title={title} artist={artist} elapsed_ms={elapsed} lines={} words={} pick_search='{}' pick_search_dur={} search_diff={} pick_krc='{}' pick_krc_dur={} krc_diff={} search_cands={} tried_search={} tried_krc={} skips={}",
                lines.len(),
                words,
                pick.search_song,
                pick.search_dur_ms,
                pick.search_diff_ms,
                pick.krc_song,
                pick.krc_dur_ms,
                pick.krc_diff_ms,
                pick.search_cands,
                pick.tried_search,
                pick.tried_krc,
                pick.skips,
            );

            // 验收门槛：行数 ≥20、有逐字、词 start 单调且落在 [line.start, line.end]。
            assert!(lines.len() >= 20, "{title} 行数 {} < 20", lines.len());
            assert!(lines.iter().any(|l| !l.words.is_empty()), "{title} 没有任何逐字");
            for l in &lines {
                let starts: Vec<u64> = l.words.iter().map(|w| w.start_ms).collect();
                assert!(
                    starts.windows(2).all(|w| w[0] <= w[1]),
                    "{title} 行 '{}' 词时间非单调: {starts:?}",
                    l.text
                );
                for w in &l.words {
                    assert!(
                        w.start_ms >= l.start_ms && w.start_ms <= l.end_ms,
                        "{title} 词 '{}' start={} 不在行 [{}, {}]",
                        w.text,
                        w.start_ms,
                        l.start_ms,
                        l.end_ms
                    );
                    assert!(w.end_ms >= w.start_ms);
                }
            }
            assert!(elapsed <= K_DEFAULT_BUDGET_MS, "{title} elapsed={elapsed} 超预算");

            // 《蜘蛛》打印前 2 行正文的逐字真实时间（跳过「歌手 - 歌名」「词：xx」这类单字标题行）。
            if title == "蜘蛛" {
                let lyric: Vec<&LyricLine> =
                    lines.iter().filter(|l| l.words.len() >= 2).collect();
                for l in lyric.iter().take(2) {
                    println!(
                        "KRC_SAMPLE title={title} line=[{},{}] text='{}'",
                        l.start_ms, l.end_ms, l.text
                    );
                    let words: Vec<String> = l
                        .words
                        .iter()
                        .map(|w| format!("{}@{}-{}", w.text.trim(), w.start_ms, w.end_ms))
                        .collect();
                    println!("KRC_SAMPLE_WORDS {}", words.join(" "));
                }
            }
        }
    }

    /// v0.12.0 回归：真实《蒙娜丽莎的眼泪》(266s) 必须跳过 263s 坏候选、命中 270s 候选。
    #[test]
    #[ignore = "真实网络：多候选回退（263s 坏候选 → 270s）；cargo test --bin mland krc_net_ -- --ignored --nocapture --test-threads=1"]
    fn krc_net_mona_lisa_skips_bad_candidate() {
        let t0 = Instant::now();
        let pick = fetch_word_lyrics_meta("蒙娜丽莎的眼泪", "林志炫", 266_000, K_DEFAULT_BUDGET_MS)
            .expect("应跳过 263s 坏候选并命中 270s 候选");
        let elapsed = t0.elapsed().as_millis() as u64;
        let words: usize = pick.lines.iter().map(|l| l.words.len()).sum();
        println!(
            "KRC_MONA title={} artist={} elapsed_ms={} lines={} words={} pick_title='{}' pick_dur={}",
            pick.title,
            pick.artist,
            elapsed,
            pick.lines.len(),
            words,
            pick.title,
            pick.duration_ms
        );
        assert!(pick.lines.len() >= 20, "行数 {} < 20", pick.lines.len());
        assert!(pick.lines.iter().any(|l| !l.words.is_empty()));
        assert_eq!(pick.duration_ms, 270_000, "应命中 270s 候选而不是 263s 坏候选");
        assert!(elapsed <= K_DEFAULT_BUDGET_MS);
    }
}
