//! QQ 音乐官方逐字歌词源（QRC，v0.12.0 新增）。
//!
//! # 链路（2026-12 本机实测可用，无需登录/API key）
//! 1. 搜索：`GET https://c.y.qq.com/splcloud/fcgi-bin/smartbox_new.fcg?key=<title artist>&format=json`
//!    → `data.song.itemlist[]{id, mid, name, singer}`（`client_search_cp` / `musicu` 搜索本机
//!    500 / 2001 不可用，故用 smartbox；smartbox 不带时长，需第 2 步补）。
//! 2. 详情：`POST https://u.y.qq.com/cgi-bin/musicu.fcg`
//!    `music.pf_song_detail_svr/get_song_detail_yqq {song_mid}` → `track_info.interval`(秒)/
//!    `name`/`singer[].name`/`album.name`。
//! 3. 歌词：`POST https://u.y.qq.com/cgi-bin/musicu.fcg`
//!    `music.musichallSong.PlayLyricInfo/GetPlayLyricInfo {songMID, songID, qrc:1, crypt:0}`
//!    → `req.data.lyric`（QRC 时是 **hex 密文**；无 QRC 时可能是明文 LRC）。
//!    兜底：`GET https://c.y.qq.com/lyric/fcgi-bin/fcg_query_lyric_new.fcg?songmid=<mid>&format=json&nobase64=1`
//!    → 明文 LRC（`lyric` 字段）。
//!
//! # QRC 解密（实测参数，见 `verify/v0120-lyrics/REPORT.md`）
//! ```text
//! hex 解码 → QQ 定制 3DES-ECB 解密（24 字节 key，PC-2 置换为标准表 -1 的变体）→ zlib inflate → UTF-8 XML
//! ```
//! - key = `!@#)(*$%123ZXC!@!@#)(NHL`（24 字节）；PC-2 / 位移表 / S-box 为标准 DES 常量，
//!   但位编号为小端字序（`des_bitnum`），**不能**换用系统标准 3DES（实测标准 3DES 解不出 zlib 头）。
//! - 解密后的文本是 `<Lyric_1 LyricType="1" LyricContent="..."/>`，`LyricContent` 里：
//!   - 元数据行 `[ti:…]` `[ar:…]` `[offset:…]`（忽略）；
//!   - 正文行 `[lineStart,lineDur]字(absStart,dur)字(absStart,dur)…`（**文字在前、时间戳在后**；
//!     注意与网易云 YRC 的 `(start,dur,0)字` 顺序相反）。
//! - 行文本 = 各词文本**原样拼接**（空格是独立/尾随词片段，不能 trim；末尾 XML 尾巴丢弃）。
//!
//! # 匹配
//! 搜索/详情候选统一用 `lyrics::match_score`（标题/歌手/时长/专辑；>15s 直接拒、包含匹配
//! >10s 拒）；只对通过匹配的候选取歌词。失败原因可读（`search:…` / `detail:…` / `qrc:…`）。

use std::io::Read;
use std::time::{Duration, Instant};

use crate::lyrics::{
    artist_match_kind, match_score, parse_lrc, percent_encode, title_match_kind, Json, MatchKind,
    LyricLine, ProviderKind, TrackCandidate, TrackQuery, Word,
};
use crate::lyrics_http::{HttpClient, HttpErr, K_BROWSER_UA};

/// 默认总预算（ms）：官方源并发预算 4.5s；调用方一般传 4500。
pub(crate) const K_QQ_BUDGET_MS: u64 = 4_500;
/// 单请求超时（ms）：搜索/详情/歌词各自 ≤2.8s，整体受 deadline 约束。
const K_REQ_TIMEOUT_MS: u64 = 2_800;
/// 最多取详情的候选数（smartbox 一次最多给 4~5 首同名曲）。
const K_MAX_DETAILS: usize = 5;

const K_REFERER: &str = "https://y.qq.com/";
const K_SEARCH_HOST: &str = "c.y.qq.com";
const K_MUSICU_HOST: &str = "u.y.qq.com";

/// QQ 音乐 QRC 3DES key（24 字节）。
const K_QRC_3DES_KEY: [u8; 24] = *b"!@#)(*$%123ZXC!@!@#)(NHL";

// ------------------------------------------------------------------ 对外接口

/// 搜索并抓取 QQ 音乐官方歌词。
///
/// 返回 `Ok(TrackCandidate)`：`source` 为 `qq-qrc`（有逐字）或 `qq-lrc`（仅行级）；
/// 失败返回可读 `reason`（含 `search:` / `detail:` / `qrc:` / `lrc:` 前缀）。
pub(crate) fn fetch(
    title: &str,
    artist: &str,
    album_hint: &str,
    duration_ms: u64,
    budget_ms: u64,
) -> Result<TrackCandidate, String> {
    let t0 = Instant::now();
    let budget = if budget_ms == 0 { K_QQ_BUDGET_MS } else { budget_ms };
    let deadline = t0 + Duration::from_millis(budget);
    match fetch_inner(title, artist, album_hint, duration_ms, deadline) {
        Ok(cand) => {
            let st = word_stats(&cand.lines);
            crate::logline!(
                "qq fetch title='{}' artist='{}' source={} lines={} word_lines={} full_cover={} words={} cover={:.2} pick='{}' pick_dur={} diff_ms={} elapsed_ms={}",
                title,
                artist,
                cand.source,
                cand.lines.len(),
                st.word_lines,
                st.full_cover,
                st.words,
                st.cover,
                cand.title,
                cand.duration_ms,
                duration_ms.abs_diff(cand.duration_ms),
                t0.elapsed().as_millis() as u64
            );
            Ok(cand)
        }
        Err(e) => {
            crate::logline!(
                "qq fetch title='{}' artist='{}' failed reason='{}' elapsed_ms={}",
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
    let mut http = HttpClient::new("qq", K_BROWSER_UA, K_REFERER);

    // 1) smartbox 搜索。
    let keyword = if artist.is_empty() { title.to_string() } else { format!("{title} {artist}") };
    let search_path = format!(
        "/splcloud/fcgi-bin/smartbox_new.fcg?key={}&format=json&inCharset=utf-8&outCharset=utf-8",
        percent_encode(&keyword)
    );
    // 搜索偶发慢（实测 1.2~4s）：首次限制 1.7s，失败且预算还够就快速重试一次。
    let first_timeout = remaining_ms(deadline, "search")?.min(1_700);
    let body = match http.get(K_SEARCH_HOST, &search_path, first_timeout) {
        Ok(b) => b,
        Err(e) => {
            let rem = deadline.saturating_duration_since(Instant::now()).as_millis() as u64;
            if rem >= 1_200 {
                crate::logline!("qq retry stage=search reason='{}' remaining_ms={}", e.reason(), rem);
                let t = remaining_ms(deadline, "search")?.min(2_600);
                http.get(K_SEARCH_HOST, &search_path, t).map_err(|e2| http_reason("search", e2))?
            } else {
                return Err(http_reason("search", e));
            }
        }
    };
    let text = String::from_utf8(body).map_err(|_| "search:utf8".to_string())?;
    let json = crate::lyrics::parse_json_text(&text).map_err(|e| format!("search:json:{}", e.0))?;
    let songs = parse_smartbox(&json);
    crate::logline!(
        "qq search keyword='{}' songs={}",
        keyword,
        songs.len()
    );
    if songs.is_empty() {
        return Err("search:no-result".to_string());
    }
    // 先按 title/artist 过滤排序（smartbox 不带时长，时长在详情里）。
    let mut ranked: Vec<(i32, usize, QqSong)> = Vec::new();
    for (idx, s) in songs.into_iter().enumerate() {
        let Some(tk) = title_match_kind(title, &s.name) else { continue };
        let Some(ak) = artist_match_kind(artist, &s.singer) else { continue };
        // 未知时长时：只接受标题严格相等 + 歌手严格相等（或未给歌手）。
        let rank = match tk {
            MatchKind::Exact => 3,
            MatchKind::Contains => 2,
            MatchKind::Unknown => 0,
        } + match ak {
            MatchKind::Exact => 2,
            MatchKind::Contains => 1,
            MatchKind::Unknown => 0,
        };
        ranked.push((rank, idx, s));
    }
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut detail_cands: Vec<QqSong> = ranked.into_iter().take(K_MAX_DETAILS).map(|(_, _, s)| s).collect();
    if detail_cands.is_empty() {
        // 标题/歌手都没匹配上：仍可拿详情后统一校验（smartbox 有时 singer 带后缀）。
        detail_cands = songs_fallback(&text);
        if detail_cands.is_empty() {
            return Err("no-match".to_string());
        }
    }

    // 2) 详情（补时长/专辑/规范标题）。v0.12.0：并发展开（同名候选 2~4 首），
    //    避免串行 3s/次把 4.5s 官方预算吃光（实测《洋葱》串行 detail 超时导致整源失败）。
    let mut details: Vec<QqDetail> = Vec::new();
    let mut last_detail_err = String::new();
    let (dtx, drx) = std::sync::mpsc::channel::<(QqSong, Result<QqDetail, String>)>();
    let pending_details = detail_cands.len();
    for s in detail_cands {
        let tx = dtx.clone();
        let spawned = std::thread::Builder::new()
            .name("mland-lyrics-qq-detail".to_string())
            .spawn(move || {
                let res = fetch_detail(&s.mid, K_REQ_TIMEOUT_MS);
                let _ = tx.send((s, res));
            });
        if let Err(e) = spawned {
            crate::logline!("qq detail spawn failed err={e}");
        }
    }
    drop(dtx);
    let mut got = 0usize;
    while got < pending_details {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let wait = deadline.saturating_duration_since(now).min(Duration::from_millis(100));
        match drx.recv_timeout(wait) {
            Ok((s, r)) => {
                got += 1;
                match r {
                    Ok(mut d) => {
                        if d.mid.is_empty() {
                            d.mid = s.mid.clone();
                        }
                        if d.id == 0 {
                            d.id = s.id;
                        }
                        details.push(d);
                    }
                    Err(e) => last_detail_err = format!("detail:{e}"),
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    crate::logline!(
        "qq details requested={} got={}",
        pending_details,
        details.len()
    );
    if details.is_empty() {
        return Err(if last_detail_err.is_empty() { "detail:timeout".to_string() } else { last_detail_err });
    }

    // 3) 选最匹配的详情（标题/歌手/时长/专辑统一口径）。
    let mut best: Option<(i32, u64, QqDetail)> = None;
    for d in details {
        let Some(ms) = match_score(&q, album_hint, &d.name, &d.singer, &d.album, d.duration_ms) else {
            continue;
        };
        let key = (ms.total, ms.diff_ms.unwrap_or(u64::MAX));
        let better = match &best {
            None => true,
            Some((bt, bd, _)) => key.0 > *bt || (key.0 == *bt && key.1 < *bd),
        };
        if better {
            best = Some((key.0, key.1, d));
        }
    }
    let Some((_, diff_key, d)) = best else {
        return Err("no-match".to_string());
    };
    crate::logline!(
        "qq match title='{}' artist='{}' pick='{}' pick_artist='{}' pick_album='{}' pick_dur={} diff_ms={}",
        title,
        artist,
        d.name,
        d.singer,
        d.album,
        d.duration_ms,
        if diff_key == u64::MAX { 0 } else { diff_key }
    );

    // 4) 歌词：先 PlayLyricInfo（QRC 逐字；无 QRC 时可能是 LRC），失败再 fcg LRC。
    let qrc_err = match fetch_play_lyric(&mut http, &d, deadline) {
        Ok(lines) if !lines.is_empty() => {
            let source = if lines.iter().any(|l| !l.words.is_empty()) { "qq-qrc" } else { "qq-lrc" };
            return Ok(TrackCandidate {
                provider: ProviderKind::Qq,
                source,
                lines,
                title: d.name,
                artist: d.singer,
                album: d.album,
                duration_ms: d.duration_ms,
                instrumental: false,
                is_plain: false,
            });
        }
        Ok(_) => "play-lyric:empty".to_string(),
        Err(e) => e,
    };
    crate::logline!("qq qrc fallback=lrc reason='{}'", qrc_err);

    // 5) fcg 老接口（明文 LRC）兜底。
    let lrc_path = format!(
        "/lyric/fcgi-bin/fcg_query_lyric_new.fcg?songmid={}&format=json&nobase64=1&g_tk=5381&loginUin=0&hostUin=0&platform=yqq&needNewCode=0",
        d.mid
    );
    let body = http
        .get(K_SEARCH_HOST, &lrc_path, remaining_ms(deadline, "lrc")?)
        .map_err(|e| format!("{};lrc:{}", qrc_err, e.reason()))?;
    let text = String::from_utf8(body).map_err(|_| format!("{};lrc:utf8", qrc_err))?;
    let json = crate::lyrics::parse_json_text(&text).map_err(|e| format!("{};lrc:json:{}", qrc_err, e.0))?;
    let raw = json.get("lyric").and_then(Json::as_str).unwrap_or("");
    let raw = decode_entities(raw);
    let lines = parse_lrc(&raw);
    if lines.is_empty() {
        return Err(format!("{qrc_err};lrc:empty"));
    }
    Ok(TrackCandidate {
        provider: ProviderKind::Qq,
        source: "qq-lrc",
        lines,
        title: d.name,
        artist: d.singer,
        album: d.album,
        duration_ms: d.duration_ms,
        instrumental: false,
        is_plain: false,
    })
}

/// 单首详情（`get_song_detail_yqq`）；每个并发详情线程独立客户端（WinHTTP 不跨线程共享）。
fn fetch_detail(mid: &str, timeout_ms: u64) -> Result<QqDetail, String> {
    let mut http = HttpClient::new("qq", K_BROWSER_UA, K_REFERER);
    let body = format!(
        "{{\"comm\":{{\"ct\":24,\"cv\":0}},\"songinfo\":{{\"method\":\"get_song_detail_yqq\",\"param\":{{\"song_type\":0,\"song_mid\":\"{}\"}},\"module\":\"music.pf_song_detail_svr\"}}}}",
        mid
    );
    let resp = http
        .post(K_MUSICU_HOST, "/cgi-bin/musicu.fcg", "application/json", body.as_bytes(), timeout_ms)
        .map_err(|e| e.reason())?;
    let text = String::from_utf8(resp).map_err(|_| "utf8".to_string())?;
    let json = crate::lyrics::parse_json_text(&text).map_err(|e| format!("json:{}", e.0))?;
    parse_song_detail(&json).ok_or_else(|| "parse".to_string())
}

/// 标题/歌手都没匹配上时的兜底候选列表（极少数 smartbox 返回的 singer 带奇怪后缀）。
fn songs_fallback(text: &str) -> Vec<QqSong> {
    let Ok(json) = crate::lyrics::parse_json_text(text) else { return Vec::new() };
    parse_smartbox(&json)
}

// ------------------------------------------------------------------ 搜索/详情解析

#[derive(Debug, Clone)]
struct QqSong {
    mid: String,
    id: u64,
    name: String,
    singer: String,
}

#[derive(Debug, Clone)]
struct QqDetail {
    mid: String,
    id: u64,
    name: String,
    singer: String,
    album: String,
    duration_ms: u64,
}

fn json_str(v: &Json, key: &str) -> Option<String> {
    v.get(key).and_then(Json::as_str).map(|s| s.trim().to_string())
}

fn json_u64(v: &Json, key: &str) -> Option<u64> {
    match v.get(key)? {
        Json::Num(n) if n.is_finite() && *n >= 0.0 => Some(n.round() as u64),
        Json::Str(s) => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

/// smartbox 响应 → 歌曲候选（`data.song.itemlist[]`）。
fn parse_smartbox(json: &Json) -> Vec<QqSong> {
    let Some(Json::Arr(items)) = json
        .get("data")
        .and_then(|d| d.get("song"))
        .and_then(|s| s.get("itemlist"))
    else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len());
    for it in items {
        let Some(mid) = json_str(it, "mid") else { continue };
        let Some(name) = json_str(it, "name") else { continue };
        let id = json_u64(it, "id").unwrap_or(0);
        if mid.is_empty() || name.is_empty() {
            continue;
        }
        let singer = json_str(it, "singer").unwrap_or_default();
        out.push(QqSong { mid, id, name, singer });
    }
    out
}

/// `get_song_detail_yqq` 响应 → 详情（`songinfo.data.track_info`）。
fn parse_song_detail(json: &Json) -> Option<QqDetail> {
    let t = json.get("songinfo")?.get("data")?.get("track_info")?;
    let name = t.get("name").and_then(Json::as_str).unwrap_or("").trim().to_string();
    if name.is_empty() {
        return None;
    }
    let mid = t.get("mid").and_then(Json::as_str).unwrap_or("").trim().to_string();
    let id = t.get("id").and_then(Json::as_f64).unwrap_or(0.0).max(0.0) as u64;
    let interval = t.get("interval").and_then(Json::as_f64).unwrap_or(0.0).max(0.0);
    let duration_ms = (interval * 1000.0).round() as u64;
    let singer = match t.get("singer") {
        Some(Json::Arr(items)) => items
            .iter()
            .filter_map(|s| s.get("name").and_then(Json::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("/"),
        _ => String::new(),
    };
    let album = t
        .get("album")
        .and_then(|a| a.get("name"))
        .and_then(Json::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    Some(QqDetail { mid, id, name, singer, album, duration_ms })
}

// ------------------------------------------------------------------ 歌词接口

/// PlayLyricInfo → QRC 解密+解析 / 明文 LRC 解析；空 → `Ok(vec![])`。
fn fetch_play_lyric(http: &mut HttpClient, d: &QqDetail, deadline: Instant) -> Result<Vec<LyricLine>, String> {
    let rem = remaining_ms(deadline, "play-lyric")?;
    let body = format!(
        "{{\"comm\":{{\"ct\":24,\"cv\":0}},\"req\":{{\"module\":\"music.musichallSong.PlayLyricInfo\",\"method\":\"GetPlayLyricInfo\",\"param\":{{\"songMID\":\"{}\",\"songID\":{},\"trans\":0,\"roma\":0,\"crypt\":0,\"lrc_t\":0,\"qrc\":1,\"type\":0}}}}}}",
        d.mid, d.id
    );
    let resp = http
        .post(K_MUSICU_HOST, "/cgi-bin/musicu.fcg", "application/json", body.as_bytes(), rem)
        .map_err(|e| format!("play-lyric:{}", e.reason()))?;
    let text = String::from_utf8(resp).map_err(|_| "play-lyric:utf8".to_string())?;
    let json = crate::lyrics::parse_json_text(&text).map_err(|e| format!("play-lyric:json:{}", e.0))?;
    let data = json.get("req").and_then(|r| r.get("data")).ok_or_else(|| "play-lyric:no-data".to_string())?;
    let raw = data.get("lyric").and_then(Json::as_str).unwrap_or("").trim().to_string();
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    if looks_like_qrc_hex(&raw) {
        let xml = qrc_decrypt(&raw)?;
        let lines = parse_qrc_xml(&xml);
        if lines.is_empty() {
            return Err("qrc:parse-empty".to_string());
        }
        return Ok(lines);
    }
    // 不是 hex → 服务端回了明文 LRC。
    let lines = parse_lrc(&decode_entities(&raw));
    Ok(lines)
}

/// QRC 密文判据：全部为十六进制字符且长度为偶数、≥32 字符。
fn looks_like_qrc_hex(s: &str) -> bool {
    s.len() >= 32 && s.len() % 2 == 0 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

// ------------------------------------------------------------------ QRC 解密（QQ 定制 3DES + zlib）

/// 解密 QRC hex 串 → 明文 XML。失败返回可读 reason（`qrc:hex` / `qrc:length` / `qrc:inflate` / `qrc:utf8`）。
pub(crate) fn qrc_decrypt(hex: &str) -> Result<String, String> {
    let ct = hex_decode(hex).ok_or_else(|| "qrc:hex".to_string())?;
    if ct.is_empty() || ct.len() % 8 != 0 {
        return Err("qrc:length".to_string());
    }
    let schedule = triple_des_key_setup(&K_QRC_3DES_KEY, DES_DECRYPT);
    let mut plain = Vec::with_capacity(ct.len());
    for chunk in ct.chunks_exact(8) {
        let mut block = [0u8; 8];
        block.copy_from_slice(chunk);
        plain.extend_from_slice(&triple_des_crypt(block, &schedule));
    }
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(&plain[..])
        .read_to_end(&mut out)
        .map_err(|_| "qrc:inflate".to_string())?;
    String::from_utf8(out).map_err(|_| "qrc:utf8".to_string())
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if b.len() % 2 != 0 {
        return None;
    }
    let val = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(b.len() / 2);
    for pair in b.chunks_exact(2) {
        out.push((val(pair[0])? << 4) | val(pair[1])?);
    }
    Some(out)
}

const DES_ENCRYPT: u8 = 1;
const DES_DECRYPT: u8 = 0;

const DES_SBOX: [[u8; 64]; 8] = [
    [
        14, 4, 13, 1, 2, 15, 11, 8, 3, 10, 6, 12, 5, 9, 0, 7,
        0, 15, 7, 4, 14, 2, 13, 1, 10, 6, 12, 11, 9, 5, 3, 8,
        4, 1, 14, 8, 13, 6, 2, 11, 15, 12, 9, 7, 3, 10, 5, 0,
        15, 12, 8, 2, 4, 9, 1, 7, 5, 11, 3, 14, 10, 0, 6, 13,
    ],
    [
        15, 1, 8, 14, 6, 11, 3, 4, 9, 7, 2, 13, 12, 0, 5, 10,
        3, 13, 4, 7, 15, 2, 8, 15, 12, 0, 1, 10, 6, 9, 11, 5,
        0, 14, 7, 11, 10, 4, 13, 1, 5, 8, 12, 6, 9, 3, 2, 15,
        13, 8, 10, 1, 3, 15, 4, 2, 11, 6, 7, 12, 0, 5, 14, 9,
    ],
    [
        10, 0, 9, 14, 6, 3, 15, 5, 1, 13, 12, 7, 11, 4, 2, 8,
        13, 7, 0, 9, 3, 4, 6, 10, 2, 8, 5, 14, 12, 11, 15, 1,
        13, 6, 4, 9, 8, 15, 3, 0, 11, 1, 2, 12, 5, 10, 14, 7,
        1, 10, 13, 0, 6, 9, 8, 7, 4, 15, 14, 3, 11, 5, 2, 12,
    ],
    [
        7, 13, 14, 3, 0, 6, 9, 10, 1, 2, 8, 5, 11, 12, 4, 15,
        13, 8, 11, 5, 6, 15, 0, 3, 4, 7, 2, 12, 1, 10, 14, 9,
        10, 6, 9, 0, 12, 11, 7, 13, 15, 1, 3, 14, 5, 2, 8, 4,
        3, 15, 0, 6, 10, 10, 13, 8, 9, 4, 5, 11, 12, 7, 2, 14,
    ],
    [
        2, 12, 4, 1, 7, 10, 11, 6, 8, 5, 3, 15, 13, 0, 14, 9,
        14, 11, 2, 12, 4, 7, 13, 1, 5, 0, 15, 10, 3, 9, 8, 6,
        4, 2, 1, 11, 10, 13, 7, 8, 15, 9, 12, 5, 6, 3, 0, 14,
        11, 8, 12, 7, 1, 14, 2, 13, 6, 15, 0, 9, 10, 4, 5, 3,
    ],
    [
        12, 1, 10, 15, 9, 2, 6, 8, 0, 13, 3, 4, 14, 7, 5, 11,
        10, 15, 4, 2, 7, 12, 9, 5, 6, 1, 13, 14, 0, 11, 3, 8,
        9, 14, 15, 5, 2, 8, 12, 3, 7, 0, 4, 10, 1, 13, 11, 6,
        4, 3, 2, 12, 9, 5, 15, 10, 11, 14, 1, 7, 6, 0, 8, 13,
    ],
    [
        4, 11, 2, 14, 15, 0, 8, 13, 3, 12, 9, 7, 5, 10, 6, 1,
        13, 0, 11, 7, 4, 9, 1, 10, 14, 3, 5, 12, 2, 15, 8, 6,
        1, 4, 11, 13, 12, 3, 7, 14, 10, 15, 6, 8, 0, 5, 9, 2,
        6, 11, 13, 8, 1, 4, 10, 7, 9, 5, 0, 15, 14, 2, 3, 12,
    ],
    [
        13, 2, 8, 4, 6, 15, 11, 1, 10, 9, 3, 14, 5, 0, 12, 7,
        1, 15, 13, 8, 10, 3, 7, 4, 12, 5, 6, 11, 0, 14, 9, 2,
        7, 11, 4, 1, 9, 12, 14, 2, 0, 6, 10, 13, 15, 3, 5, 8,
        2, 1, 14, 7, 4, 10, 8, 13, 15, 12, 9, 0, 3, 5, 6, 11,
    ],
];
const DES_KEY_RND_SHIFT: [u32; 16] = [1, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1];
const DES_KEY_PERM_C: [usize; 28] = [
    56, 48, 40, 32, 24, 16, 8, 0, 57, 49, 41, 33, 25, 17, 9, 1, 58, 50, 42, 34, 26, 18, 10, 2, 59,
    51, 43, 35,
];
const DES_KEY_PERM_D: [usize; 28] = [
    62, 54, 46, 38, 30, 22, 14, 6, 61, 53, 45, 37, 29, 21, 13, 5, 60, 52, 44, 36, 28, 20, 12, 4,
    27, 19, 11, 3,
];
const DES_KEY_COMPRESSION: [usize; 48] = [
    13, 16, 10, 23, 0, 4, 2, 27, 14, 5, 20, 9, 22, 18, 11, 3, 25, 7, 15, 6, 26, 19, 12, 1, 40, 51,
    30, 36, 46, 54, 29, 39, 50, 44, 32, 47, 43, 48, 38, 55, 33, 52, 45, 41, 49, 35, 28, 31,
];

/// 小端位编号取 1 bit（b: 0..64）。
fn des_bitnum(a: &[u8], b: usize, c: u32) -> u32 {
    let byte = a[(b / 32) * 4 + 3 - (b % 32) / 8];
    (((byte >> (7 - b % 8)) & 1) as u32) << c
}

fn des_bitnum_intr(a: u32, b: u32, c: u32) -> u32 {
    ((a >> (31 - b)) & 1) << c
}

fn des_bitnum_intl(a: u32, b: u32, c: u32) -> u32 {
    (a.wrapping_shl(b) & 0x8000_0000) >> c
}

fn des_sbox_bit(a: u32) -> usize {
    ((a & 32) | ((a & 31) >> 1) | ((a & 1) << 4)) as usize
}

fn des_initial_permutation(inp: &[u8; 8]) -> (u32, u32) {
    let s0 = des_bitnum(inp, 57, 31)
        | des_bitnum(inp, 49, 30)
        | des_bitnum(inp, 41, 29)
        | des_bitnum(inp, 33, 28)
        | des_bitnum(inp, 25, 27)
        | des_bitnum(inp, 17, 26)
        | des_bitnum(inp, 9, 25)
        | des_bitnum(inp, 1, 24)
        | des_bitnum(inp, 59, 23)
        | des_bitnum(inp, 51, 22)
        | des_bitnum(inp, 43, 21)
        | des_bitnum(inp, 35, 20)
        | des_bitnum(inp, 27, 19)
        | des_bitnum(inp, 19, 18)
        | des_bitnum(inp, 11, 17)
        | des_bitnum(inp, 3, 16)
        | des_bitnum(inp, 61, 15)
        | des_bitnum(inp, 53, 14)
        | des_bitnum(inp, 45, 13)
        | des_bitnum(inp, 37, 12)
        | des_bitnum(inp, 29, 11)
        | des_bitnum(inp, 21, 10)
        | des_bitnum(inp, 13, 9)
        | des_bitnum(inp, 5, 8)
        | des_bitnum(inp, 63, 7)
        | des_bitnum(inp, 55, 6)
        | des_bitnum(inp, 47, 5)
        | des_bitnum(inp, 39, 4)
        | des_bitnum(inp, 31, 3)
        | des_bitnum(inp, 23, 2)
        | des_bitnum(inp, 15, 1)
        | des_bitnum(inp, 7, 0);
    let s1 = des_bitnum(inp, 56, 31)
        | des_bitnum(inp, 48, 30)
        | des_bitnum(inp, 40, 29)
        | des_bitnum(inp, 32, 28)
        | des_bitnum(inp, 24, 27)
        | des_bitnum(inp, 16, 26)
        | des_bitnum(inp, 8, 25)
        | des_bitnum(inp, 0, 24)
        | des_bitnum(inp, 58, 23)
        | des_bitnum(inp, 50, 22)
        | des_bitnum(inp, 42, 21)
        | des_bitnum(inp, 34, 20)
        | des_bitnum(inp, 26, 19)
        | des_bitnum(inp, 18, 18)
        | des_bitnum(inp, 10, 17)
        | des_bitnum(inp, 2, 16)
        | des_bitnum(inp, 60, 15)
        | des_bitnum(inp, 52, 14)
        | des_bitnum(inp, 44, 13)
        | des_bitnum(inp, 36, 12)
        | des_bitnum(inp, 28, 11)
        | des_bitnum(inp, 20, 10)
        | des_bitnum(inp, 12, 9)
        | des_bitnum(inp, 4, 8)
        | des_bitnum(inp, 62, 7)
        | des_bitnum(inp, 54, 6)
        | des_bitnum(inp, 46, 5)
        | des_bitnum(inp, 38, 4)
        | des_bitnum(inp, 30, 3)
        | des_bitnum(inp, 22, 2)
        | des_bitnum(inp, 14, 1)
        | des_bitnum(inp, 6, 0);
    (s0, s1)
}

fn des_inverse_permutation(s0: u32, s1: u32) -> [u8; 8] {
    let mut data = [0u8; 8];
    let row = |bits: [(u32, u32, u32); 8]| -> u8 {
        let mut v = 0u32;
        for (s, b, c) in bits {
            v |= des_bitnum_intr(s, b, c);
        }
        (v & 0xFF) as u8
    };
    data[3] = row([(s1, 7, 7), (s0, 7, 6), (s1, 15, 5), (s0, 15, 4), (s1, 23, 3), (s0, 23, 2), (s1, 31, 1), (s0, 31, 0)]);
    data[2] = row([(s1, 6, 7), (s0, 6, 6), (s1, 14, 5), (s0, 14, 4), (s1, 22, 3), (s0, 22, 2), (s1, 30, 1), (s0, 30, 0)]);
    data[1] = row([(s1, 5, 7), (s0, 5, 6), (s1, 13, 5), (s0, 13, 4), (s1, 21, 3), (s0, 21, 2), (s1, 29, 1), (s0, 29, 0)]);
    data[0] = row([(s1, 4, 7), (s0, 4, 6), (s1, 12, 5), (s0, 12, 4), (s1, 20, 3), (s0, 20, 2), (s1, 28, 1), (s0, 28, 0)]);
    data[7] = row([(s1, 3, 7), (s0, 3, 6), (s1, 11, 5), (s0, 11, 4), (s1, 19, 3), (s0, 19, 2), (s1, 27, 1), (s0, 27, 0)]);
    data[6] = row([(s1, 2, 7), (s0, 2, 6), (s1, 10, 5), (s0, 10, 4), (s1, 18, 3), (s0, 18, 2), (s1, 26, 1), (s0, 26, 0)]);
    data[5] = row([(s1, 1, 7), (s0, 1, 6), (s1, 9, 5), (s0, 9, 4), (s1, 17, 3), (s0, 17, 2), (s1, 25, 1), (s0, 25, 0)]);
    data[4] = row([(s1, 0, 7), (s0, 0, 6), (s1, 8, 5), (s0, 8, 4), (s1, 16, 3), (s0, 16, 2), (s1, 24, 1), (s0, 24, 0)]);
    data
}

fn des_f(state: u32, key: &[u32; 6]) -> u32 {
    let t1 = des_bitnum_intl(state, 31, 0)
        | ((state & 0xF000_0000) >> 1)
        | des_bitnum_intl(state, 4, 5)
        | des_bitnum_intl(state, 3, 6)
        | ((state & 0x0F00_0000) >> 3)
        | des_bitnum_intl(state, 8, 11)
        | des_bitnum_intl(state, 7, 12)
        | ((state & 0x00F0_0000) >> 5)
        | des_bitnum_intl(state, 12, 17)
        | des_bitnum_intl(state, 11, 18)
        | ((state & 0x000F_0000) >> 7)
        | des_bitnum_intl(state, 16, 23);
    let t2 = des_bitnum_intl(state, 15, 0)
        | ((state & 0x0000_F000) << 15)
        | des_bitnum_intl(state, 20, 5)
        | des_bitnum_intl(state, 19, 6)
        | ((state & 0x0000_0F00) << 13)
        | des_bitnum_intl(state, 24, 11)
        | des_bitnum_intl(state, 23, 12)
        | ((state & 0x0000_00F0) << 11)
        | des_bitnum_intl(state, 28, 17)
        | des_bitnum_intl(state, 27, 18)
        | ((state & 0x0000_000F) << 9)
        | des_bitnum_intl(state, 0, 23);
    let lrg = [
        ((t1 >> 24) & 0xFF) ^ key[0],
        ((t1 >> 16) & 0xFF) ^ key[1],
        ((t1 >> 8) & 0xFF) ^ key[2],
        ((t2 >> 24) & 0xFF) ^ key[3],
        ((t2 >> 16) & 0xFF) ^ key[4],
        ((t2 >> 8) & 0xFF) ^ key[5],
    ];
    let state = ((DES_SBOX[0][des_sbox_bit(lrg[0] >> 2)] as u32) << 28)
        | ((DES_SBOX[1][des_sbox_bit(((lrg[0] & 0x03) << 4) | (lrg[1] >> 4))] as u32) << 24)
        | ((DES_SBOX[2][des_sbox_bit(((lrg[1] & 0x0F) << 2) | (lrg[2] >> 6))] as u32) << 20)
        | ((DES_SBOX[3][des_sbox_bit(lrg[2] & 0x3F)] as u32) << 16)
        | ((DES_SBOX[4][des_sbox_bit(lrg[3] >> 2)] as u32) << 12)
        | ((DES_SBOX[5][des_sbox_bit(((lrg[3] & 0x03) << 4) | (lrg[4] >> 4))] as u32) << 8)
        | ((DES_SBOX[6][des_sbox_bit(((lrg[4] & 0x0F) << 2) | (lrg[5] >> 6))] as u32) << 4)
        | (DES_SBOX[7][des_sbox_bit(lrg[5] & 0x3F)] as u32);
    let out_bits: [(u32, u32); 32] = [
        (15, 0),
        (6, 1),
        (19, 2),
        (20, 3),
        (28, 4),
        (11, 5),
        (27, 6),
        (16, 7),
        (0, 8),
        (14, 9),
        (22, 10),
        (25, 11),
        (4, 12),
        (17, 13),
        (30, 14),
        (9, 15),
        (1, 16),
        (7, 17),
        (23, 18),
        (13, 19),
        (31, 20),
        (26, 21),
        (2, 22),
        (8, 23),
        (18, 24),
        (12, 25),
        (29, 26),
        (5, 27),
        (21, 28),
        (10, 29),
        (3, 30),
        (24, 31),
    ];
    let mut out = 0u32;
    for (b, c) in out_bits {
        out |= des_bitnum_intl(state, b, c);
    }
    out
}

fn des_crypt(inp: &[u8; 8], key: &[[u32; 6]; 16]) -> [u8; 8] {
    let (mut s0, mut s1) = des_initial_permutation(inp);
    for idx in 0..15 {
        let prev_s1 = s1;
        s1 = des_f(s1, &key[idx]) ^ s0;
        s0 = prev_s1;
    }
    s0 = des_f(s1, &key[15]) ^ s0;
    des_inverse_permutation(s0, s1)
}

fn des_key_schedule(key: &[u8], mode: u8) -> [[u32; 6]; 16] {
    let mut sched = [[0u32; 6]; 16];
    let mut c = 0u32;
    for i in 0..28 {
        c |= des_bitnum(key, DES_KEY_PERM_C[i], 31 - i as u32);
    }
    let mut d = 0u32;
    for i in 0..28 {
        d |= des_bitnum(key, DES_KEY_PERM_D[i], 31 - i as u32);
    }
    for i in 0..16 {
        let sh = DES_KEY_RND_SHIFT[i];
        c = ((c << sh) | (c >> (28 - sh))) & 0xFFFF_FFF0;
        d = ((d << sh) | (d >> (28 - sh))) & 0xFFFF_FFF0;
        let togen = if mode == DES_ENCRYPT { i } else { 15 - i };
        for j in 0..24 {
            sched[togen][j / 8] |= des_bitnum_intr(c, DES_KEY_COMPRESSION[j] as u32, 7 - (j as u32 % 8));
        }
        for j in 24..48 {
            sched[togen][j / 8] |=
                des_bitnum_intr(d, DES_KEY_COMPRESSION[j] as u32 - 27, 7 - (j as u32 % 8));
        }
    }
    sched
}

fn triple_des_key_setup(key: &[u8; 24], mode: u8) -> [[[u32; 6]; 16]; 3] {
    if mode == DES_ENCRYPT {
        [
            des_key_schedule(&key[0..8], DES_ENCRYPT),
            des_key_schedule(&key[8..16], DES_DECRYPT),
            des_key_schedule(&key[16..24], DES_ENCRYPT),
        ]
    } else {
        [
            des_key_schedule(&key[16..24], DES_DECRYPT),
            des_key_schedule(&key[8..16], DES_ENCRYPT),
            des_key_schedule(&key[0..8], DES_DECRYPT),
        ]
    }
}

fn triple_des_crypt(data: [u8; 8], keys: &[[[u32; 6]; 16]; 3]) -> [u8; 8] {
    let mut d = data;
    for k in keys {
        d = des_crypt(&d, k);
    }
    d
}

// ------------------------------------------------------------------ QRC / YRC 解析

/// 从解密后的 QRC XML 提取 `LyricContent` 并解析；也容忍直接传 `LyricContent` 文本。
pub(crate) fn parse_qrc_xml(xml: &str) -> Vec<LyricLine> {
    let content = extract_qrc_content(xml).unwrap_or_else(|| xml.to_string());
    parse_qrc_content(&content)
}

fn extract_qrc_content(xml: &str) -> Option<String> {
    const MARK: &str = "LyricContent=\"";
    let start = xml.find(MARK)? + MARK.len();
    let rest = &xml[start..];
    let end = rest.find('"')?;
    Some(decode_entities(&rest[..end]))
}

/// QRC `LyricContent` → 行级 + 逐字（文字在前、`(absStart,dur)` 在后）。
pub(crate) fn parse_qrc_content(content: &str) -> Vec<LyricLine> {
    let content = content.strip_prefix('\u{feff}').unwrap_or(content);
    let mut out = Vec::new();
    for raw in content.lines() {
        let line = raw.trim_end_matches('\r').trim_start();
        if line.is_empty() || line.starts_with('<') || line.starts_with('?') {
            continue;
        }
        if let Some(l) = parse_qrc_line(line) {
            out.push(l);
        }
    }
    out.retain(|l| !l.text.is_empty() || !l.words.is_empty());
    out.sort_by_key(|l| l.start_ms);
    finalize_tagged_lines(&mut out);
    out
}

fn parse_qrc_line(line: &str) -> Option<LyricLine> {
    let rest = line.strip_prefix('[')?;
    let close = rest.find(']')?;
    let (start_ms, dur_ms) = parse_pair(&rest[..close])?;
    let body = &rest[close + 1..];
    let mut words: Vec<Word> = Vec::new();
    let mut text = String::new();
    // QRC 词片段 = 「文字在前、`(absStart,dur)` 在后」。字面量 '('（如标题里的
    // `(Terry Lin)`）会紧跟真正的标签：`((3420,380)Terry` —— 只有能解析成
    // `(数字,数字)` 的括号才是时间标签，否则当普通文本累积（v0.12.0 实测修复：
    // 《蜘蛛》标题行少了字面 '(' 会导致 Σ词字符 != 行文本、渲染退化行级）。
    let mut pending = String::new();
    let mut i = 0usize;
    while i < body.len() {
        let Some(open_rel) = body[i..].find('(') else { break };
        let open = i + open_rel;
        pending.push_str(&body[i..open]);
        let mut is_tag = false;
        if let Some(close_rel) = body[open + 1..].find(')') {
            let close = open + 1 + close_rel;
            if let Some((ws, wd)) = parse_pair(&body[open + 1..close]) {
                is_tag = true;
                if !pending.is_empty() {
                    let w_start = ws.max(start_ms);
                    words.push(Word {
                        start_ms: w_start,
                        end_ms: w_start.saturating_add(wd),
                        text: pending.clone(),
                    });
                    text.push_str(&pending);
                    pending.clear();
                }
                i = close + 1;
            }
        }
        if !is_tag {
            // 不是时间标签：'(' 当普通文本，继续从下一个字符找。
            pending.push('(');
            i = open + 1;
        }
    }
    if words.is_empty() {
        // 没有可解析的词级标签：整段当行文本（行级退化）。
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

/// 解析「a,b[,c]」前两段为 u64（第三段忽略）。
fn parse_pair(s: &str) -> Option<(u64, u64)> {
    let mut it = s.split(',');
    let a = it.next()?.trim().parse::<u64>().ok()?;
    let b = it.next()?.trim().parse::<u64>().ok()?;
    Some((a, b))
}

/// 行后处理：词 start 单调（不小于行首/前词）、词 end 合法、行 end 不短于末词 end、
/// 零宽词补到下一词/行尾、行 end 兜底。**不改词文本**（保持 Σ词字符 == 行文本）。
fn finalize_tagged_lines(lines: &mut [LyricLine]) {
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

// ------------------------------------------------------------------ 工具

/// 常见 XML/HTML 实体解码（`&amp;` `&lt;` `&gt;` `&quot;` `&apos;` `&#39;`）。
pub(crate) fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        let (entity, len) = if after.starts_with("&amp;") {
            ("&", 5)
        } else if after.starts_with("&lt;") {
            ("<", 4)
        } else if after.starts_with("&gt;") {
            (">", 4)
        } else if after.starts_with("&quot;") {
            ("\"", 6)
        } else if after.starts_with("&apos;") {
            ("'", 6)
        } else if after.starts_with("&#39;") {
            ("'", 5)
        } else {
            out.push('&');
            rest = &rest[pos + 1..];
            continue;
        };
        out.push_str(entity);
        rest = &after[len..];
    }
    out.push_str(rest);
    out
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

    /// 自写明文密文对（Python 独立原型加密生成；不含版权歌词）。
    const QRC_SYNTH_HEX: &str = include_str!("../verify/v0120-lyrics/fixtures/qrc_synth.hex");
    const QRC_SYNTH_PLAIN: &str = include_str!("../verify/v0120-lyrics/fixtures/qrc_synth_plain.txt");
    /// 真实 QRC 前 2 行正文（脱敏截断；由同一算法加密的 fixture）。
    const QRC_REAL_HEX: &str = include_str!("../verify/v0120-lyrics/fixtures/qrc_real_excerpt.hex");
    const QRC_REAL_XML: &str = include_str!("../verify/v0120-lyrics/fixtures/qrc_real_excerpt.xml");

    #[test]
    fn qrc_decrypts_python_generated_known_plaintext() {
        let got = qrc_decrypt(QRC_SYNTH_HEX.trim()).expect("合成密文应能解密");
        assert_eq!(got, QRC_SYNTH_PLAIN, "Rust 3DES+zlib 结果必须与 Python 原型逐字节一致");
    }

    #[test]
    fn qrc_decrypts_real_excerpt_and_parses_words() {
        let xml = qrc_decrypt(QRC_REAL_HEX.trim()).expect("真实小样应能解密");
        assert_eq!(xml, QRC_REAL_XML);
        let lines = parse_qrc_xml(&xml);
        assert_eq!(lines.len(), 2, "元数据行忽略后 2 行正文: {lines:#?}");
        // 第 1 行：在(12946,170)浪(13116,170)…都(13706,220)
        let l0 = &lines[0];
        assert_eq!(l0.start_ms, 12_946);
        assert_eq!(l0.end_ms, 12_946 + 980);
        assert_eq!(l0.text, "在浪漫之都");
        assert_eq!(l0.words.len(), 5);
        assert_eq!(l0.words[0], Word { start_ms: 12_946, end_ms: 13_116, text: "在".into() });
        assert_eq!(l0.words[4], Word { start_ms: 13_706, end_ms: 13_926, text: "都".into() });
        // 第 2 行：…莎(15676,1959)的(17635,200)微(17835,710)笑(18545,1100)
        let l1 = &lines[1];
        assert_eq!(l1.start_ms, 14_136);
        assert_eq!(l1.end_ms, 14_136 + 5_509);
        assert_eq!(l1.text, "你看到了蒙娜丽莎的微笑");
        assert_eq!(l1.words.len(), 11);
        assert_eq!(l1.words[7], Word { start_ms: 15_676, end_ms: 17_635, text: "莎".into() });
        assert_eq!(l1.words[10], Word { start_ms: 18_545, end_ms: 19_645, text: "笑".into() });
        // 词字符覆盖 + 单调 + 落在行区间。
        for l in &lines {
            let wc: usize = l.words.iter().map(|w| w.text.chars().count()).sum();
            assert_eq!(wc, l.text.chars().count(), "Σ词字符必须等于行文本");
            let starts: Vec<u64> = l.words.iter().map(|w| w.start_ms).collect();
            assert!(starts.windows(2).all(|w| w[0] <= w[1]), "词 start 单调: {starts:?}");
            assert!(l.words.iter().all(|w| w.start_ms >= l.start_ms && w.end_ms <= l.end_ms));
        }
    }

    #[test]
    fn qrc_parse_handles_spaces_punctuation_and_xml_tail() {
        // 空格是独立词片段；末尾 XML 尾巴（" />）不产生词。
        let content = "[0,3230]测(0,500)试(500,500) (1000,500)Line(1500,500) - (2000,500)OK(2500,500)\n[3230,3000]尾(3230,400)巴(3630,400)\"/>";
        let lines = parse_qrc_content(content);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "测试 Line - OK");
        assert_eq!(lines[0].words.len(), 6);
        assert_eq!(lines[0].words[2].text, " ");
        assert_eq!(lines[0].words[4].text, " - ");
        let wc: usize = lines[0].words.iter().map(|w| w.text.chars().count()).sum();
        assert_eq!(wc, lines[0].text.chars().count());
        // 行 2 的 `"/>` 在最后一个 ')' 之后，被丢弃。
        assert_eq!(lines[1].text, "尾巴");
        assert_eq!(lines[1].words.len(), 2);
    }

    #[test]
    fn qrc_parse_line_without_word_tags_degrades_to_line_level() {
        let lines = parse_qrc_content("[1000,2000]没有逐字标签的一行\n");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "没有逐字标签的一行");
        assert!(lines[0].words.is_empty());
        assert_eq!(lines[0].end_ms, 3_000);
    }

    #[test]
    fn qrc_literal_parenthesis_in_text_is_kept() {
        // 真实形态（《蜘蛛》标题行）：`((3420,380)Terry` —— 字面 '(' 紧跟时间标签。
        // 旧解析会把字面 '(' 当标签吞掉 → Σ词字符 != 行文本（19 vs 20）→ 整行退化行级。
        let content =
            "[0,1000]甲(0,100) - (200,100)乙(300,100) (400,100)((500,100)Terry(600,100) (700,100)Lin(800,100))(900,100)\n";
        let lines = parse_qrc_content(content);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "甲 - 乙 (Terry Lin)");
        assert_eq!(lines[0].words.len(), 9);
        assert!(lines[0].words.iter().any(|w| w.text == "("));
        assert!(lines[0].words.iter().any(|w| w.text == ")"));
        let wc: usize = lines[0].words.iter().map(|w| w.text.chars().count()).sum();
        assert_eq!(wc, lines[0].text.chars().count(), "Σ词字符必须等于行文本");
    }

    #[test]
    fn qrc_parse_drops_metadata_and_sorts() {
        let content = "[ti:测试]\n[ar:某人]\n[offset:0]\n[5000,1000]后(5000,100)行(5100,100)\n[1000,1000]前(1000,100)行(1100,100)\n";
        let lines = parse_qrc_content(content);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].start_ms, 1_000);
        assert_eq!(lines[1].start_ms, 5_000);
    }

    #[test]
    fn qrc_decrypt_rejects_bad_input() {
        assert_eq!(qrc_decrypt("zz").unwrap_err(), "qrc:hex");
        assert_eq!(qrc_decrypt("deadbe").unwrap_err(), "qrc:length");
        // 合法 hex + 8 字节对齐，但不是有效密文 → inflate 失败（不能当明文放行）。
        let garbage = "deadbeef".repeat(40);
        let err = qrc_decrypt(&garbage).unwrap_err();
        assert!(err == "qrc:inflate" || err == "qrc:utf8", "err={err}");
    }

    #[test]
    fn hex_detection_matches_qrc_ciphertext() {
        assert!(looks_like_qrc_hex(&"AB".repeat(20)));
        assert!(!looks_like_qrc_hex("[00:01.00]歌词")); // 不是 hex
        assert!(!looks_like_qrc_hex("abc")); // 奇数长度
        assert!(!looks_like_qrc_hex("abcd")); // 太短
    }

    #[test]
    fn parse_smartbox_extracts_songs() {
        let j = crate::lyrics::parse_json_text(
            r#"{"code":0,"data":{"song":{"count":2,"itemlist":[{"id":107705,"mid":"001ySTLv33Fq3z","name":"蜘蛛","singer":"林志炫"},{"id":"107704","mid":"000mtPsZ0kRcZi","name":"蒙娜丽莎的眼泪","singer":"林志炫"}]}}}"#,
        )
        .unwrap();
        let songs = parse_smartbox(&j);
        assert_eq!(songs.len(), 2);
        assert_eq!(songs[0].mid, "001ySTLv33Fq3z");
        assert_eq!(songs[0].id, 107_705);
        assert_eq!(songs[0].name, "蜘蛛");
        assert_eq!(songs[0].singer, "林志炫");
        assert_eq!(songs[1].id, 107_704);
    }

    #[test]
    fn parse_smartbox_empty_when_missing() {
        let j = crate::lyrics::parse_json_text(r#"{"code":0,"data":{}}"#).unwrap();
        assert!(parse_smartbox(&j).is_empty());
    }

    #[test]
    fn parse_song_detail_extracts_interval_and_meta() {
        let j = crate::lyrics::parse_json_text(
            r#"{"code":0,"songinfo":{"code":0,"data":{"track_info":{"id":107705,"mid":"001ySTLv33Fq3z","name":"蜘蛛","interval":266,"singer":[{"name":"林志炫"}],"album":{"name":"蒙娜丽莎的眼泪"}}}}}"#,
        )
        .unwrap();
        let d = parse_song_detail(&j).unwrap();
        assert_eq!(d.mid, "001ySTLv33Fq3z");
        assert_eq!(d.id, 107_705);
        assert_eq!(d.name, "蜘蛛");
        assert_eq!(d.singer, "林志炫");
        assert_eq!(d.album, "蒙娜丽莎的眼泪");
        assert_eq!(d.duration_ms, 266_000);
    }

    #[test]
    fn decode_entities_handles_common_xml_entities() {
        assert_eq!(decode_entities("a&amp;b&lt;c&gt;d&quot;e&apos;f&#39;g"), "a&b<c>d\"e'f'g");
        assert_eq!(decode_entities("no entities"), "no entities");
        assert_eq!(decode_entities("x & y"), "x & y");
    }
}
