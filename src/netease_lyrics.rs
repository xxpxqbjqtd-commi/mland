//! 网易云音乐官方歌词源（YRC 逐字 / LRC 行级，v0.12.0 新增）。
//!
//! # 链路（2026-12 本机实测可用，无需登录/API key）
//! 1. 搜索：`GET https://music.163.com/api/search/get/web?s=<title artist>&type=1&offset=0&total=true&limit=15`
//!    → `result.songs[]{id, name, duration(ms), artists[].name, album.name}`。
//! 2. 歌词：`POST https://music.163.com/api/song/lyric/v1`（表单
//!    `id=<id>&cp=false&lv=0&kv=0&tv=0&rv=0&yv=0&ytv=0&yrv=0`）
//!    → `yrc.lyric`（有逐字时）与 `lrc.lyric`（行级兜底）。
//!
//! # YRC 格式
//! ```text
//! {"t":0,"c":[{"tx":"作词: "}]}                 ← 制作人信息行（忽略）
//! [11190,1250](11190,270,0)在(11460,210,0)浪…   ← [行start,行dur](词absStart,词dur,第三字段)词…
//! ```
//! 与 QQ QRC **顺序相反**：YRC 是「时间戳在前、文字在后」；QRC 是「文字在前、时间戳在后」。
//! 行文本 = 各词文本原样拼接（空格/英文尾随空格保留）；行头/词标签的第三字段忽略。
//! 没有 YRC 的歌（实测《洋葱》《晴天》老版）自动退 `lrc.lyric` → 行级 `netease-lrc`。
//!
//! # 匹配
//! 搜索候选统一走 `lyrics::match_score`（标题/歌手/时长/专辑；>15s 拒、包含匹配 >10s 拒）；
//! 只对最匹配的候选拉歌词。失败 reason 可读（`search:…` / `lyric:…`）。

use std::time::{Duration, Instant};

use crate::lyrics::{
    match_score, parse_lrc, percent_encode, Json, LyricLine, ProviderKind, TrackCandidate,
    TrackQuery, Word,
};
use crate::lyrics_http::{HttpClient, HttpErr, K_BROWSER_UA};

/// 默认总预算（ms）。
pub(crate) const K_NETEASE_BUDGET_MS: u64 = 4_500;
/// 单请求超时（ms）。
const K_REQ_TIMEOUT_MS: u64 = 2_800;
const K_SEARCH_HOST: &str = "music.163.com";
const K_REFERER: &str = "https://music.163.com/";

// ------------------------------------------------------------------ 对外接口

/// 搜索并抓取网易云官方歌词（YRC 优先，LRC 兜底）。
pub(crate) fn fetch(
    title: &str,
    artist: &str,
    album_hint: &str,
    duration_ms: u64,
    budget_ms: u64,
) -> Result<TrackCandidate, String> {
    let t0 = Instant::now();
    let budget = if budget_ms == 0 { K_NETEASE_BUDGET_MS } else { budget_ms };
    let deadline = t0 + Duration::from_millis(budget);
    match fetch_inner(title, artist, album_hint, duration_ms, deadline) {
        Ok(cand) => {
            let stats = word_stats(&cand.lines);
            crate::logline!(
                "netease fetch title='{}' artist='{}' source={} lines={} word_lines={} full_cover={} words={} cover={:.2} pick='{}' pick_dur={} diff_ms={} elapsed_ms={}",
                title,
                artist,
                cand.source,
                cand.lines.len(),
                stats.word_lines,
                stats.full_cover,
                stats.words,
                stats.cover,
                cand.title,
                cand.duration_ms,
                duration_ms.abs_diff(cand.duration_ms),
                t0.elapsed().as_millis() as u64
            );
            Ok(cand)
        }
        Err(e) => {
            crate::logline!(
                "netease fetch title='{}' artist='{}' failed reason='{}' elapsed_ms={}",
                title,
                artist,
                e,
                t0.elapsed().as_millis() as u64
            );
            Err(e)
        }
    }
}

fn remaining_ms(deadline: Instant, what: &str) -> Result<u64, String> {
    let rem = deadline.saturating_duration_since(Instant::now()).as_millis() as u64;
    if rem < 500 {
        Err(format!("budget:{what}"))
    } else {
        Ok(rem.min(K_REQ_TIMEOUT_MS))
    }
}

fn http_reason(stage: &str, e: HttpErr) -> String {
    format!("{stage}:{}", e.reason())
}

fn fetch_inner(
    title: &str,
    artist: &str,
    album_hint: &str,
    duration_ms: u64,
    deadline: Instant,
) -> Result<TrackCandidate, String> {
    let title = title.trim();
    let artist = artist.trim();
    if title.is_empty() {
        return Err("empty-title".to_string());
    }
    let q = TrackQuery { title, artist, duration_ms };
    let mut http = HttpClient::new("netease", K_BROWSER_UA, K_REFERER);

    // 1) 搜索。v0.12.0：主用 `cloudsearch/pc`（返回 `ar/al/dt` 字段、本机稳定）；
    //    `search/get/web` 在连续请求后会 405「操作频繁」限流 → 作为兜底并给出可读 reason。
    let keyword = if artist.is_empty() { title.to_string() } else { format!("{title} {artist}") };
    let enc = percent_encode(&keyword);
    let mut songs: Vec<NeteaseSong> = Vec::new();
    let mut first_err = String::new();
    let cloud_path = format!("/api/cloudsearch/pc?s={enc}&type=1&limit=15&offset=0");
    match http.get(K_SEARCH_HOST, &cloud_path, remaining_ms(deadline, "search")?) {
        Ok(body) => {
            let text = String::from_utf8_lossy(&body);
            match crate::lyrics::parse_json_text(&text) {
                Ok(json) => songs = parse_search_songs(&json),
                Err(e) => first_err = format!("search:json:{}", e.0),
            }
        }
        Err(e) => first_err = http_reason("search", e),
    }
    if songs.is_empty() {
        // 兜底老接口（不带 total 参数）；若被限流会把 code/msg 写进 reason。
        let web_path = format!("/api/search/get/web?s={enc}&type=1&offset=0&total=true&limit=15");
        if let Ok(body) = http.get(K_SEARCH_HOST, &web_path, remaining_ms(deadline, "search").unwrap_or(1_500)) {
            let text = String::from_utf8_lossy(&body);
            if let Ok(json) = crate::lyrics::parse_json_text(&text) {
                songs = parse_search_songs(&json);
                if songs.is_empty() {
                    if let Some(why) = search_error_reason(&json) {
                        first_err = format!("search:{why}");
                    }
                }
            }
        }
    }
    crate::logline!("netease search keyword='{}' songs={}", keyword, songs.len());
    if songs.is_empty() {
        return Err(if first_err.is_empty() { "search:no-result".to_string() } else { first_err });
    }

    // 2) 选最匹配候选（标题/歌手/时长/专辑统一口径）。
    let mut best: Option<(i32, u64, NeteaseSong)> = None;
    for s in songs {
        let Some(ms) = match_score(&q, album_hint, &s.name, &s.artist, &s.album, s.duration_ms) else {
            continue;
        };
        let key = (ms.total, ms.diff_ms.unwrap_or(u64::MAX));
        let better = match &best {
            None => true,
            Some((bt, bd, _)) => key.0 > *bt || (key.0 == *bt && key.1 < *bd),
        };
        if better {
            best = Some((key.0, key.1, s));
        }
    }
    let Some((_, diff_key, s)) = best else {
        return Err("no-match".to_string());
    };
    crate::logline!(
        "netease match title='{}' artist='{}' pick='{}' pick_artist='{}' pick_album='{}' pick_dur={} diff_ms={}",
        title,
        artist,
        s.name,
        s.artist,
        s.album,
        s.duration_ms,
        if diff_key == u64::MAX { 0 } else { diff_key }
    );

    // 3) 歌词：YRC 优先，LRC 兜底。
    let rem = remaining_ms(deadline, "lyric")?;
    let form = format!(
        "id={}&cp=false&lv=0&kv=0&tv=0&rv=0&yv=0&ytv=0&yrv=0",
        s.id
    );
    let body = http
        .post(K_SEARCH_HOST, "/api/song/lyric/v1", "application/x-www-form-urlencoded", form.as_bytes(), rem)
        .map_err(|e| http_reason("lyric", e))?;
    let text = String::from_utf8(body).map_err(|_| "lyric:utf8".to_string())?;
    let json = crate::lyrics::parse_json_text(&text).map_err(|e| format!("lyric:json:{}", e.0))?;
    let yrc_raw = json.get("yrc").and_then(|y| y.get("lyric")).and_then(Json::as_str).unwrap_or("");
    let lrc_raw = json.get("lrc").and_then(|l| l.get("lyric")).and_then(Json::as_str).unwrap_or("");
    let mut yrc_lines = parse_yrc_content(yrc_raw);
    if yrc_lines.iter().any(|l| !l.words.is_empty()) {
        yrc_lines.retain(|l| !l.text.trim().is_empty());
        if !yrc_lines.is_empty() {
            return Ok(TrackCandidate {
                provider: ProviderKind::Netease,
                source: "netease-yrc",
                lines: yrc_lines,
                title: s.name,
                artist: s.artist,
                album: s.album,
                duration_ms: s.duration_ms,
                instrumental: false,
                is_plain: false,
            });
        }
    }
    let lrc_lines = parse_lrc(lrc_raw);
    if lrc_lines.is_empty() {
        return Err("lyric:empty".to_string());
    }
    if yrc_raw.trim().is_empty() {
        crate::logline!("netease yrc absent -> lrc fallback id={} lines={}", s.id, lrc_lines.len());
    } else {
        crate::logline!("netease yrc unusable -> lrc fallback id={} lines={}", s.id, lrc_lines.len());
    }
    Ok(TrackCandidate {
        provider: ProviderKind::Netease,
        source: "netease-lrc",
        lines: lrc_lines,
        title: s.name,
        artist: s.artist,
        album: s.album,
        duration_ms: s.duration_ms,
        instrumental: false,
        is_plain: false,
    })
}

// ------------------------------------------------------------------ 搜索解析

#[derive(Debug, Clone)]
struct NeteaseSong {
    id: u64,
    name: String,
    artist: String,
    album: String,
    duration_ms: u64,
    /// v0.14.2：专辑封面 URL（`al.picUrl` / `album.picUrl`；可能为空）——在线封面兜底用。
    pic_url: String,
}

fn parse_search_songs(json: &Json) -> Vec<NeteaseSong> {
    let Some(Json::Arr(items)) = json.get("result").and_then(|r| r.get("songs")) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for it in items {
        let Some(id) = it.get("id").and_then(Json::as_f64).filter(|n| *n > 0.0) else { continue };
        let name = it.get("name").and_then(Json::as_str).unwrap_or("").trim().to_string();
        if name.is_empty() {
            continue;
        }
        // `search/get/web` → artists/album/duration；`cloudsearch/pc` → ar/al/dt。
        let artist = match it.get("artists").or_else(|| it.get("ar")) {
            Some(Json::Arr(as_)) => as_
                .iter()
                .filter_map(|a| a.get("name").and_then(Json::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("/"),
            _ => it.get("artist").and_then(Json::as_str).unwrap_or("").trim().to_string(),
        };
        let al_obj = it.get("album").or_else(|| it.get("al"));
        let album = al_obj
            .and_then(|a| a.get("name"))
            .and_then(Json::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let pic_url = al_obj
            .and_then(|a| a.get("picUrl").or_else(|| a.get("pic_url")))
            .and_then(Json::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let duration_ms = it
            .get("duration")
            .or_else(|| it.get("dt"))
            .and_then(Json::as_f64)
            .unwrap_or(0.0)
            .max(0.0)
            .round() as u64;
        out.push(NeteaseSong {
            id: id.round() as u64,
            name,
            artist,
            album,
            duration_ms,
            pic_url,
        });
    }
    out
}

/// 搜索失败时的可读原因（限流 `code=405` / 风控 `code=-462` 等）。
fn search_error_reason(json: &Json) -> Option<String> {
    let code = json.get("code").and_then(Json::as_f64)?;
    if code == 0.0 {
        return None;
    }
    let msg = json.get("msg").or_else(|| json.get("message")).and_then(Json::as_str).unwrap_or("");
    let kind = if code == 405.0 || msg.contains("频繁") {
        "rate-limited".to_string()
    } else {
        format!("code{}", code as i64)
    };
    Some(kind)
}

// ------------------------------------------------------------------ v0.14.2 在线专辑封面（SMTC 无封面时的兜底）

/// 在线封面总预算（ms）：搜索（冷连接 ~1–2s）+ 图片（冷连接/CDN 抖动 ~1–3s，失败重试一次）。
pub(crate) const K_COVER_BUDGET_MS: u64 = 4_500;

/// 专辑封面 URL → `(host, path)`：只允许网易云图片 CDN（`*.music.126.net`）；`http://` 统一升级 `https://`；
/// 无 `param` 时追加 `?param=300y300`（小图，解码/传输更快；胶囊只画 ~45px、卡片 ~180px）。
fn cover_https_target(url: &str) -> Option<(String, String)> {
    let u = url.trim();
    let rest = u.strip_prefix("https://").or_else(|| u.strip_prefix("http://"))?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let host_l = host.trim().to_ascii_lowercase();
    if host_l.is_empty()
        || host_l.contains('@')
        || host_l.contains(' ')
        || !host_l
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    {
        return None;
    }
    // 防异常数据把封面下载指向任意主机：仅网易云图片 CDN。
    if !(host_l == "music.126.net" || host_l.ends_with(".music.126.net")) {
        return None;
    }
    let mut path = path.to_string();
    if !path.contains('?') {
        path.push_str("?param=300y300");
    } else if !path.contains("param=") {
        path.push_str("&param=300y300");
    }
    Some((host_l, path))
}

/// v0.14.2：SMTC 没有封面时，按 标题/歌手/专辑/时长 去网易云搜索匹配**最合适的专辑**并下载其封面。
///
/// 评分复用歌词的 `lyrics::match_score`（标题/歌手/时长/专辑；>15s 拒、包含匹配 >10s 拒），
/// 取最高分（同分取时长差最小）且带 `al.picUrl` 的候选；下载经 `lyrics_http`（仅 HTTPS，带超时/大小上限）。
/// 只返回真正的图片字节（JPEG/PNG/WebP，≤2MB）；任何失败返回可读 reason（上层回退应用图标/占位）。
pub(crate) fn fetch_cover(
    title: &str,
    artist: &str,
    album_hint: &str,
    duration_ms: u64,
    budget_ms: u64,
) -> Result<Vec<u8>, String> {
    let title = title.trim();
    let artist = artist.trim();
    if title.is_empty() {
        return Err("empty-title".to_string());
    }
    let budget = if budget_ms == 0 { K_COVER_BUDGET_MS } else { budget_ms };
    let deadline = Instant::now() + Duration::from_millis(budget);
    let mut http = HttpClient::new("cover", K_BROWSER_UA, K_REFERER);
    let keyword = if artist.is_empty() { title.to_string() } else { format!("{title} {artist}") };
    let enc = percent_encode(&keyword);

    let mut songs: Vec<NeteaseSong> = Vec::new();
    let mut first_err = String::new();
    let cloud_path = format!("/api/cloudsearch/pc?s={enc}&type=1&limit=15&offset=0");
    match http.get(K_SEARCH_HOST, &cloud_path, remaining_ms(deadline, "search")?) {
        Ok(body) => {
            let text = String::from_utf8_lossy(&body);
            match crate::lyrics::parse_json_text(&text) {
                Ok(json) => songs = parse_search_songs(&json),
                Err(e) => first_err = format!("search:json:{}", e.0),
            }
        }
        Err(e) => first_err = http_reason("search", e),
    }
    if songs.is_empty() {
        let web_path = format!("/api/search/get/web?s={enc}&type=1&offset=0&total=true&limit=15");
        let rem = remaining_ms(deadline, "search").unwrap_or(1_400);
        if let Ok(body) = http.get(K_SEARCH_HOST, &web_path, rem) {
            let text = String::from_utf8_lossy(&body);
            if let Ok(json) = crate::lyrics::parse_json_text(&text) {
                songs = parse_search_songs(&json);
                if songs.is_empty() {
                    if let Some(why) = search_error_reason(&json) {
                        first_err = format!("search:{why}");
                    }
                }
            }
        }
    }
    if songs.is_empty() {
        return Err(if first_err.is_empty() { "search:no-result".to_string() } else { first_err });
    }

    let q = TrackQuery { title, artist, duration_ms };
    let mut best: Option<(i32, u64, &NeteaseSong)> = None;
    for s in &songs {
        if s.pic_url.is_empty() {
            continue;
        }
        let Some(ms) = match_score(&q, album_hint, &s.name, &s.artist, &s.album, s.duration_ms) else {
            continue;
        };
        let key = (ms.total, ms.diff_ms.unwrap_or(u64::MAX));
        let better = match &best {
            None => true,
            Some((bt, bd, _)) => key.0 > *bt || (key.0 == *bt && key.1 < *bd),
        };
        if better {
            best = Some((key.0, key.1, s));
        }
    }
    let Some((score, diff_key, s)) = best else {
        return Err("no-match".to_string());
    };
    let Some((host, path)) = cover_https_target(&s.pic_url) else {
        return Err("cover:bad-url".to_string());
    };
    crate::logline!(
        "netease cover match title='{}' artist='{}' pick='{}' pick_artist='{}' pick_album='{}' pick_dur={} diff_ms={} score={} host={}",
        title,
        artist,
        s.name,
        s.artist,
        s.album,
        s.duration_ms,
        if diff_key == u64::MAX { 0 } else { diff_key },
        score,
        host
    );
    // 图片 CDN 冷连接偶发 2–3s（实测 p1→0.9s、p2→1.8s+ 超时）：单次 ≤2.6s，失败且预算够再试一次。
    let mut bytes: Option<Vec<u8>> = None;
    let mut last_img_err = String::new();
    for attempt_i in 0..2 {
        let rem = match remaining_ms(deadline, "image") {
            Ok(r) => r.min(2_600),
            Err(e) => {
                if attempt_i == 0 {
                    return Err(e);
                }
                break;
            }
        };
        if rem < 300 {
            break;
        }
        match http.get(&host, &path, rem) {
            Ok(b) => {
                bytes = Some(b);
                break;
            }
            Err(e) => {
                last_img_err = http_reason("image", e);
                let left = deadline.saturating_duration_since(Instant::now()).as_millis() as u64;
                if attempt_i == 0 && left >= 1_000 {
                    continue;
                }
                return Err(last_img_err);
            }
        }
    }
    let bytes = bytes.ok_or_else(|| if last_img_err.is_empty() { "image:deadline".to_string() } else { last_img_err })?;
    if bytes.is_empty() {
        return Err("image:empty".to_string());
    }
    if bytes.len() > 2 * 1024 * 1024 {
        return Err("image:too-large".to_string());
    }
    let fmt = crate::media::CoverFormat::sniff(&bytes);
    if fmt == crate::media::CoverFormat::Unknown {
        return Err("image:not-image".to_string());
    }
    crate::logline!(
        "netease cover ok title='{}' artist='{}' bytes={} format={} elapsed_ms={}",
        title,
        artist,
        bytes.len(),
        fmt.as_str(),
        t_elapsed_ms(deadline, budget)
    );
    Ok(bytes)
}

/// 预算内已用时间（ms；仅日志用）。
fn t_elapsed_ms(deadline: Instant, budget_ms: u64) -> u64 {
    let now = Instant::now();
    if deadline > now {
        budget_ms.saturating_sub(deadline.duration_since(now).as_millis() as u64)
    } else {
        budget_ms
    }
}

// ------------------------------------------------------------------ YRC 解析

/// 网易云 YRC 文本 → 行级+逐字（`(absStart,dur,?)text`；JSON 制作人信息行/元数据行忽略）。
pub(crate) fn parse_yrc_content(text: &str) -> Vec<LyricLine> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r').trim_start();
        if line.is_empty() || line.starts_with('{') || line.starts_with('<') {
            continue;
        }
        if let Some(l) = parse_yrc_line(line) {
            if !l.text.trim().is_empty() || !l.words.is_empty() {
                out.push(l);
            }
        }
    }
    out.sort_by_key(|l| l.start_ms);
    finalize_lines(&mut out);
    out
}

fn parse_yrc_line(line: &str) -> Option<LyricLine> {
    let rest = line.strip_prefix('[')?;
    let close = rest.find(']')?;
    let (start_ms, dur_ms) = parse_pair(&rest[..close])?;
    let body = &rest[close + 1..];
    if !body.starts_with('(') {
        // 没有词级标签的定时行（少数歌的 YRC 混入 LRC 行）：行级退化。
        let plain = body.trim();
        if plain.is_empty() {
            return None;
        }
        return Some(LyricLine {
            start_ms,
            end_ms: start_ms.saturating_add(dur_ms),
            text: plain.to_string(),
            words: Vec::new(),
        });
    }
    let mut words: Vec<Word> = Vec::new();
    let mut text = String::new();
    // YRC 词片段 = 「`(absStart,dur[,x])` 在前、文字在后」。文字里可能出现字面量 '('
    // （如 `(feat. …)`）：只有能解析成 `(数字,数字…)` 的括号才算下一个词标签。
    let mut i = 0usize;
    while i < body.len() {
        let tag = if body[i..].starts_with('(') {
            body[i + 1..]
                .find(')')
                .and_then(|rel| {
                    let close = i + 1 + rel;
                    parse_pair(&body[i + 1..close]).map(|p| (p, close))
                })
        } else {
            None
        };
        let Some(((ws, wd), close)) = tag else {
            // 不是词标签：剩余文本并入当前行（不再产生新词；若前面已有词，则只补文本）。
            let rest = &body[i..];
            if !words.is_empty() {
                text.push_str(rest);
            } else if !rest.trim().is_empty() {
                text.push_str(rest.trim());
            }
            break;
        };
        // 当前词文本 = 到下一个「合法词标签」的 '(' 之前。
        let mut k = close + 1;
        let mut seg_end = body.len();
        while let Some(rel) = body[k..].find('(') {
            let op = k + rel;
            let valid = body[op + 1..]
                .find(')')
                .and_then(|r| parse_pair(&body[op + 1..op + 1 + r]))
                .is_some();
            if valid {
                seg_end = op;
                break;
            }
            k = op + 1;
        }
        let seg = &body[close + 1..seg_end];
        if !seg.is_empty() {
            let w_start = ws.max(start_ms);
            words.push(Word {
                start_ms: w_start,
                end_ms: w_start.saturating_add(wd),
                text: seg.to_string(),
            });
            text.push_str(seg);
        }
        i = seg_end;
    }
    if words.is_empty() {
        let plain = body.trim();
        if plain.is_empty() {
            return None;
        }
        return Some(LyricLine {
            start_ms,
            end_ms: start_ms.saturating_add(dur_ms),
            text: plain.to_string(),
            words: Vec::new(),
        });
    }
    Some(LyricLine { start_ms, end_ms: start_ms.saturating_add(dur_ms), text, words })
}

fn parse_pair(s: &str) -> Option<(u64, u64)> {
    let mut it = s.split(',');
    let a = it.next()?.trim().parse::<u64>().ok()?;
    let b = it.next()?.trim().parse::<u64>().ok()?;
    Some((a, b))
}

/// 与 QRC 同口径的行后处理（词 start 单调、词 end/行 end 合法、零宽词补宽；不改词文本）。
fn finalize_lines(lines: &mut [LyricLine]) {
    let n = lines.len();
    for idx in 0..n {
        let line_start = lines[idx].start_ms;
        let mut prev = line_start;
        for w in lines[idx].words.iter_mut() {
            if w.start_ms < prev {
                w.start_ms = prev;
            }
            prev = w.start_ms;
            if w.end_ms < w.start_ms {
                w.end_ms = w.start_ms;
            }
        }
        if let Some(last) = lines[idx].words.last() {
            if last.end_ms > lines[idx].end_ms {
                lines[idx].end_ms = last.end_ms;
            }
        }
        let next_start = lines.get(idx + 1).map(|l| l.start_ms).unwrap_or(0);
        if lines[idx].end_ms <= lines[idx].start_ms {
            lines[idx].end_ms = if next_start > lines[idx].start_ms {
                next_start
            } else {
                lines[idx].start_ms + 8_000
            };
        }
        let line_end = lines[idx].end_ms;
        let wn = lines[idx].words.len();
        for j in 0..wn {
            if lines[idx].words[j].end_ms > lines[idx].words[j].start_ms {
                continue;
            }
            let next = lines[idx].words.get(j + 1).map(|w| w.start_ms);
            let end = match next {
                Some(ns) if ns > lines[idx].words[j].start_ms => ns,
                _ => line_end,
            };
            let start = lines[idx].words[j].start_ms;
            lines[idx].words[j].end_ms = end.max(start);
        }
    }
}

struct WordStats {
    word_lines: usize,
    full_cover: usize,
    words: usize,
    cover: f32,
}

fn word_stats(lines: &[LyricLine]) -> WordStats {
    let line_count = lines.iter().filter(|l| !l.text.trim().is_empty()).count();
    let mut word_lines = 0usize;
    let mut full_cover = 0usize;
    let mut words = 0usize;
    for l in lines {
        if l.text.trim().is_empty() {
            continue;
        }
        if !l.words.is_empty() {
            word_lines += 1;
            let wc: usize = l.words.iter().map(|w| w.text.chars().count()).sum();
            if wc == l.text.chars().count() {
                full_cover += 1;
            }
            words += l.words.len();
        }
    }
    WordStats {
        word_lines,
        full_cover,
        words,
        cover: if line_count > 0 { full_cover as f32 / line_count as f32 } else { 0.0 },
    }
}

// ================================================================== 单测

#[cfg(test)]
mod tests {
    use super::*;

    /// 真实 YRC 片段（《蒙娜丽莎的眼泪》截断 3 行 + 1 行 JSON 制作人信息；仅必要片段）。
    const YRC_EXCERPT: &str = include_str!("../verify/v0120-lyrics/fixtures/yrc_excerpt.txt");

    #[test]
    fn yrc_parses_real_excerpt_with_words_and_spaces() {
        let lines = parse_yrc_content(YRC_EXCERPT);
        assert_eq!(lines.len(), 3, "JSON 制作人行忽略后 3 行正文: {lines:#?}");
        let l0 = &lines[0];
        assert_eq!(l0.start_ms, 11_190);
        assert_eq!(l0.end_ms, 11_190 + 1_250);
        assert_eq!(l0.text, "在浪漫之都");
        assert_eq!(l0.words.len(), 5);
        assert_eq!(l0.words[0], Word { start_ms: 11_190, end_ms: 11_460, text: "在".into() });
        assert_eq!(l0.words[4], Word { start_ms: 12_200, end_ms: 12_440, text: "都".into() });
        // 第 2 行《你看到了蒙娜丽莎的微笑》末词 笑@16880-18140。
        let l1 = &lines[1];
        assert_eq!(l1.start_ms, 12_440);
        assert_eq!(l1.text, "你看到了蒙娜丽莎的微笑");
        assert_eq!(l1.words.len(), 11);
        assert_eq!(l1.words[10], Word { start_ms: 16_880, end_ms: 18_140, text: "笑".into() });
        // 第 3 行含尾随空格词「现 」：行文本保留空格，Σ词字符 == 行文本。
        let l2 = &lines[2];
        assert_eq!(l2.start_ms, 230_210);
        assert_eq!(l2.text, "才发现 爱你的人");
        assert_eq!(l2.words[2], Word { start_ms: 231_100, end_ms: 231_900, text: "现 ".into() });
        for l in &lines {
            let wc: usize = l.words.iter().map(|w| w.text.chars().count()).sum();
            assert_eq!(wc, l.text.chars().count(), "Σ词字符必须等于行文本: {}", l.text);
            let starts: Vec<u64> = l.words.iter().map(|w| w.start_ms).collect();
            assert!(starts.windows(2).all(|w| w[0] <= w[1]), "词 start 单调: {starts:?}");
            assert!(l.words.iter().all(|w| w.start_ms >= l.start_ms && w.end_ms <= l.end_ms));
        }
    }

    #[test]
    fn yrc_without_word_tags_degrades_to_line_level() {
        let lines = parse_yrc_content("[1000,2000]没有逐字的一行\n");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "没有逐字的一行");
        assert!(lines[0].words.is_empty());
        assert_eq!(lines[0].end_ms, 3_000);
    }

    #[test]
    fn yrc_tolerates_xml_tail_and_sorts() {
        let lines = parse_yrc_content("[5000,1000](5000,100,0)后(5100,100,0)行\n[1000,1000](1000,100,0)前(1100,100,0)行\n");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].start_ms, 1_000);
        assert_eq!(lines[1].start_ms, 5_000);
        assert_eq!(lines[0].text, "前行");
    }

    #[test]
    fn yrc_literal_parenthesis_in_text_is_kept() {
        // 文字里出现字面 '('（不是时间标签）时必须并入当前词文本。
        let lines = parse_yrc_content("[1000,3000](1000,200,0)甲(1200,200,0)(feat(1400,200,0)乙\n");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "甲(feat乙");
        assert_eq!(lines[0].words.len(), 3);
        assert_eq!(lines[0].words[1].text, "(feat");
        assert_eq!(lines[0].words[1].start_ms, 1_200);
        let wc: usize = lines[0].words.iter().map(|w| w.text.chars().count()).sum();
        assert_eq!(wc, lines[0].text.chars().count());
    }

    #[test]
    fn parse_search_songs_extracts_ids_durations_artists() {
        let j = crate::lyrics::parse_json_text(
            r#"{"result":{"songCount":2,"songs":[{"id":27599715,"name":"蜘蛛","duration":261619,"artists":[{"name":"林志炫"}],"album":{"name":"蒙娜丽莎的眼泪 豪华典藏版"}},{"id":110210,"name":"蜘蛛","duration":266880,"artists":[{"name":"林志炫"}],"album":{"name":"蒙娜丽莎的眼泪"}}]}}"#,
        )
        .unwrap();
        let songs = parse_search_songs(&j);
        assert_eq!(songs.len(), 2);
        assert_eq!(songs[0].id, 27_599_715);
        assert_eq!(songs[0].name, "蜘蛛");
        assert_eq!(songs[0].artist, "林志炫");
        assert_eq!(songs[0].album, "蒙娜丽莎的眼泪 豪华典藏版");
        assert_eq!(songs[0].duration_ms, 261_619);
        assert_eq!(songs[1].duration_ms, 266_880);
    }

    #[test]
    fn parse_cloudsearch_shape_and_rate_limit_reason() {
        // cloudsearch/pc：ar/al/dt 字段（v0.12.0 主搜索接口）。
        let j = crate::lyrics::parse_json_text(
            r#"{"result":{"songs":[{"id":27599715,"name":"蜘蛛","dt":261619,"ar":[{"name":"林志炫"}],"al":{"name":"蒙娜丽莎的眼泪 豪华典藏版"}},{"id":110210,"name":"蜘蛛","dt":266880,"ar":[{"name":"林志炫"}],"al":{"name":"蒙娜丽莎的眼泪"}}]}}"#,
        )
        .unwrap();
        let songs = parse_search_songs(&j);
        assert_eq!(songs.len(), 2);
        assert_eq!(songs[0].id, 27_599_715);
        assert_eq!(songs[0].duration_ms, 261_619);
        assert_eq!(songs[0].artist, "林志炫");
        assert_eq!(songs[0].album, "蒙娜丽莎的眼泪 豪华典藏版");
        // 限流响应（老接口 405）：可读 reason = rate-limited，而不是空结果。
        let limited = crate::lyrics::parse_json_text(
            r#"{"msg":"操作频繁，请稍候再试","code":405,"message":"操作频繁，请稍候再试"}"#,
        )
        .unwrap();
        assert_eq!(search_error_reason(&limited).as_deref(), Some("rate-limited"));
        let ok = crate::lyrics::parse_json_text(r#"{"result":{"songs":[]}}"#).unwrap();
        assert_eq!(search_error_reason(&ok), None);
        let blocked = crate::lyrics::parse_json_text(r#"{"code":-462,"message":"需要验证"}"#).unwrap();
        assert_eq!(search_error_reason(&blocked).as_deref(), Some("code-462"));
    }

    #[test]
    fn parse_search_songs_empty_on_missing_result() {
        let j = crate::lyrics::parse_json_text(r#"{"code":200,"result":{}}"#).unwrap();
        assert!(parse_search_songs(&j).is_empty());
        let j2 = crate::lyrics::parse_json_text(r#"{"result":{"songs":[{"id":0,"name":"x"}]}}"#).unwrap();
        assert!(parse_search_songs(&j2).is_empty());
    }

    #[test]
    fn word_stats_counts_full_cover() {
        let lines = parse_yrc_content(
            "[0,1000](0,100,0)A(100,100,0)B\n[1000,1000]无词行\n[2000,1000](2000,100,0)未(2100,100,0)覆盖\n",
        );
        let st = word_stats(&lines);
        // 第 3 行 text 由词拼接（覆盖），第 2 行无词。
        assert_eq!(st.word_lines, 2);
        assert_eq!(st.full_cover, 2);
        assert_eq!(st.words, 4);
        assert!((st.cover - 2.0 / 3.0).abs() < 1e-6);
    }

    /// v0.14.2：在线封面 URL 只允许网易云图片 CDN（防异常数据 SSRF）、http→https、追加 300x300 参数。
    #[test]
    fn cover_url_target_allows_only_netease_cdn_and_upgrades_https() {
        let (h, p) = cover_https_target("http://p2.music.126.net/abc==/123.jpg").unwrap();
        assert_eq!(h, "p2.music.126.net");
        assert_eq!(p, "/abc==/123.jpg?param=300y300");
        let (h, p) = cover_https_target("https://p2.music.126.net/x.jpg?param=600y600").unwrap();
        assert_eq!(h, "p2.music.126.net");
        assert!(p.contains("param=600y600") && !p.contains("300y300"), "已有 param 不覆盖：{p}");
        let (_, p) = cover_https_target("https://p2.music.126.net/x.jpg?foo=1").unwrap();
        assert!(p.ends_with("&param=300y300"), "{p}");
        for bad in [
            "ftp://p2.music.126.net/x.jpg",
            "http://evil.example/x.jpg",
            "http://p2.music.126.net@evil.example/x.jpg",
            "https://p2.music.126.net.evil.example/x.jpg",
            "https://music.126.net.evil.example/x.jpg",
            "",
            "javascript:alert(1)",
        ] {
            assert!(cover_https_target(bad).is_none(), "应拒绝：{bad}");
        }
    }

    /// v0.14.2：搜索结果解析出专辑封面 URL（cloudsearch 的 al.picUrl / 旧接口 album.picUrl）。
    #[test]
    fn parse_search_songs_extracts_pic_url() {
        let j = crate::lyrics::parse_json_text(
            r#"{"result":{"songs":[{"id":1,"name":"晴天","ar":[{"name":"周杰伦"}],"al":{"name":"叶惠美","picUrl":"http://p2.music.126.net/x.jpg"},"dt":269000}]}}"#,
        )
        .unwrap();
        let songs = parse_search_songs(&j);
        assert_eq!(songs.len(), 1);
        assert_eq!(songs[0].pic_url, "http://p2.music.126.net/x.jpg");
        let j2 = crate::lyrics::parse_json_text(
            r#"{"result":{"songs":[{"id":2,"name":"x","artists":[{"name":"a"}],"album":{"name":"b","picUrl":"http://p1.music.126.net/y.jpg"},"duration":1000}]}}"#,
        )
        .unwrap();
        assert_eq!(parse_search_songs(&j2)[0].pic_url, "http://p1.music.126.net/y.jpg");
    }
}
