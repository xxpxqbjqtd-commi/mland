//! v0.13.0 本地推送 / 扩展接入：本机回环 HTTP 接口，让脚本 / Agent / 第三方工具把通知推到岛上。
//!
//! 设计（lead 定稿，见 `verify/v0130-push/REPORT.md`）：
//! - **只监听回环** `127.0.0.1:47891`（可用环境变量 `MLAND_PUSH_PORT` 覆盖，测试/多实例用）；
//!   不监听 `0.0.0.0`，外部网络不可达。
//! - `POST /notify`（`Content-Type: application/json`）→ 一条通知进入岛内「消息」页，
//!   按设置走自动弹出 / 未读圆点 / 相对时间；带 `url` 时点击行用默认浏览器打开。
//!   要求 JSON 内容类型：浏览器跨站发 `text/plain` 简单请求会被 415 拒绝（无 CORS 预检，
//!   本地网页无法静默灌通知）。
//! - `GET /health` → 运行状态（供脚本/Agent 探活）。
//! - 设置 → 通知 → 本地推送：开/关、推送地址、发送测试通知（`ACTION_PUSH_TEST`）。
//! - CLI（不建窗、不写日志，单实例检测之前处理）：
//!   `mland.exe --notify "标题" ["正文"] [--notify-app NAME] [--notify-url URL] [--notify-silent]`
//!   `mland.exe --notify --json '{...}'`
//!
//! 载荷字段：
//! ```json
//! { "title": "构建完成", "body": "MLand v0.13.0 已发布", "app": "DSH",
//!   "url": "https://example.com/", "silent": false }
//! ```
//! - `title` / `body` 至少一个非空（只给 `body` 时取前 120 字作标题）；`app` 默认「推送」；
//!   `url` 只允许 `http://` / `https://`；`silent=true` 只进消息列表、不自动弹出。
//! - 文本清洗：控制字符/换行压成空格；上限 title 120 / body 500 / app 32 字符（超出截断加 `…`）。
//! - 仅内存保存（与系统通知同列，最多 `K_NOTICES_MAX` 条）；重启清空。

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::i18n::{self, Lang};
use crate::notifications::Notice;

/// 默认监听端口（仅 127.0.0.1）。
pub const K_PUSH_PORT: u16 = 47891;
/// 设置窗「推送地址」展示值（默认端口；环境变量覆盖时仅日志/健康检查反映实际端口）。
pub const K_PUSH_ADDR: &str = "127.0.0.1:47891";
/// 推送通知的 `aumid` 哨兵：消息行点击时据此走「打开 url / 收起」而不是 QQ/微信跳转。
pub const K_PUSH_AUMID: &str = "mland.push";

pub const K_MAX_HEADER_BYTES: usize = 16 * 1024;
pub const K_MAX_BODY_BYTES: usize = 64 * 1024;
pub const K_MAX_TITLE_CHARS: usize = 120;
pub const K_MAX_BODY_CHARS: usize = 500;
pub const K_MAX_APP_CHARS: usize = 32;
pub const K_MAX_URL_CHARS: usize = 2048;
/// 推送队列容量（有界；满时 `/notify` 返回 429，避免本机灌包拖垮主线程）。
pub const K_QUEUE_CAP: usize = 64;
/// 主线程每帧最多取走的推送条数（其余留到下一帧；避免单帧 O(n²) 插入尖峰）。
pub const K_POLL_BATCH: usize = 32;
/// 单连接总处理时限（含慢连接/半包；到点 408 并关闭，避免 Slowloris 长期占用）。
pub const K_CONN_DEADLINE_MS: u64 = 2500;
/// 同时处理中的连接上限（超过直接 503；防止本机连接洪水堆线程）。
pub const K_MAX_CONNS: usize = 8;

/// 实际使用的端口：`MLAND_PUSH_PORT` 覆盖，否则 [`K_PUSH_PORT`]。
pub fn push_port() -> u16 {
    std::env::var("MLAND_PUSH_PORT")
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|p| *p != 0)
        .unwrap_or(K_PUSH_PORT)
}

/// 一条待投递的推送（服务器线程 → 主线程 `poll`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushItem {
    pub app: String,
    pub title: String,
    pub body: String,
    pub url: Option<String>,
    pub silent: bool,
}

/// CLI `--notify*` 参数（`main.rs` 解析后传进来；见 [`run_cli_notify`]）。
#[derive(Clone, Debug, Default)]
pub struct CliNotify {
    pub title: Option<String>,
    pub body: Option<String>,
    pub app: Option<String>,
    pub url: Option<String>,
    pub silent: bool,
    pub json: Option<String>,
}

/// 推送通知判定（`aumid` 哨兵）。
pub fn is_push_notice(n: &Notice) -> bool {
    n.aumid == K_PUSH_AUMID
}

/// 推送项 → 岛内 `Notice`（与系统/通道消息同一列表模型）。
pub fn to_notice(item: &PushItem, now_ms: u64) -> Notice {
    Notice {
        app: item.app.clone(),
        aumid: K_PUSH_AUMID.to_string(),
        title: item.title.clone(),
        body: item.body.clone(),
        notify_id: 0,
        time_ms: now_ms,
        channel_row_key: None,
        launch_url: item.url.clone(),
    }
}

/// 文本清洗：控制字符/换行 → 空格（连续空白压一个）、去首尾空白；超过 `max_chars` 截断加 `…`。
pub fn sanitize_text(input: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(input.len().min(1024));
    let mut pending_space = false;
    for ch in input.chars() {
        let is_space = ch.is_whitespace() || ch.is_control();
        if is_space {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(ch);
    }
    let count = out.chars().count();
    if max_chars == 0 {
        return String::new();
    }
    if count <= max_chars {
        return out;
    }
    let mut cut: String = out.chars().take(max_chars.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// 允许的点击跳转：仅 `http://` / `https://`，长度 ≤ 2048，无空白/控制字符；
/// **要求有合法 host**（拒绝 `https://?x`、`https://#x`、`https://\evil`、`https://.` 等畸形串），
/// 拒绝 userinfo（`@`）与 `\ " ' < > | ^ ` { }` 等字符，端口（若有）必须为数字。
pub fn allowed_url(url: &str) -> bool {
    let u = url.trim();
    if u.is_empty() || u.chars().count() > K_MAX_URL_CHARS {
        return false;
    }
    if u.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let lower = u.to_ascii_lowercase();
    let rest = if lower.starts_with("https://") {
        &u[8..]
    } else if lower.starts_with("http://") {
        &u[7..]
    } else {
        return false;
    };
    if rest.chars().any(|c| {
        matches!(
            c,
            '\\' | '"' | '\'' | '<' | '>' | '|' | '^' | '`' | '{' | '}' | '@'
        )
    }) {
        return false;
    }
    // authority = 到首个 `/` / `?` / `#` 之前；必须非空且含合法 host。
    let auth_end = rest.find(|c| c == '/' || c == '?' || c == '#').unwrap_or(rest.len());
    let auth = &rest[..auth_end];
    if auth.is_empty() {
        return false;
    }
    let (host, port_opt): (&str, Option<&str>) = if let Some(stripped) = auth.strip_prefix('[') {
        // IPv6 字面量 [..]（可选 :port）
        let Some(close) = stripped.find(']') else {
            return false;
        };
        let h = &stripped[..close];
        let after = &stripped[close + 1..];
        if after.is_empty() {
            (h, None)
        } else if let Some(p) = after.strip_prefix(':') {
            (h, Some(p))
        } else {
            return false;
        }
    } else if let Some(i) = auth.find(':') {
        (&auth[..i], Some(&auth[i + 1..]))
    } else {
        (auth, None)
    };
    if host.is_empty() {
        return false;
    }
    if auth.starts_with('[') {
        // IPv6 字面量：只允许十六进制 / ':' / '.'。
        if host.is_empty()
            || host
                .chars()
                .any(|c| !(c.is_ascii_hexdigit() || c == ':' || c == '.'))
        {
            return false;
        }
    } else {
        // host 至少一个字母/数字（允许纯 IDN 域名）；允许字母数字/-/./_ 以及非 ASCII；拒绝其它符号。
        if !host.chars().any(|c| c.is_alphanumeric()) {
            return false;
        }
        if host
            .chars()
            .any(|c| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_') || !c.is_ascii()))
        {
            return false;
        }
    }
    if let Some(p) = port_opt {
        if !p.is_empty() && !p.chars().all(|c| c.is_ascii_digit()) {
            return false;
        }
    }
    true
}

/// 用系统默认关联打开 URL（`ShellExecuteW("open", url)`）；只接受 [`allowed_url`]。
pub fn open_url(url: &str) -> Result<(), String> {
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    if !allowed_url(url) {
        return Err("url not allowed (http/https only)".to_string());
    }
    let op = HSTRING::from("open");
    let target = HSTRING::from(url.trim());
    let h = unsafe { ShellExecuteW(None, &op, &target, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if h.0 as isize > 32 {
        Ok(())
    } else {
        Err(format!("ShellExecuteW ret={}", h.0 as isize))
    }
}

// ---------------------------------------------------------------- JSON 载荷解析（不引 serde）

#[derive(Debug, Default, Clone, PartialEq)]
struct RawPayload {
    title: Option<String>,
    body: Option<String>,
    app: Option<String>,
    url: Option<String>,
    silent: Option<bool>,
}

fn skip_ws(b: &[u8], i: &mut usize) {
    while let Some(&c) = b.get(*i) {
        if c == b' ' || c == b'\t' || c == b'\r' || c == b'\n' {
            *i += 1;
        } else {
            break;
        }
    }
}

fn read_hex4(b: &[u8], i: &mut usize) -> Result<u16, ()> {
    let mut v: u32 = 0;
    for _ in 0..4 {
        let c = *b.get(*i).ok_or(())?;
        *i += 1;
        let d = match c {
            b'0'..=b'9' => (c - b'0') as u32,
            b'a'..=b'f' => (c - b'a' + 10) as u32,
            b'A'..=b'F' => (c - b'A' + 10) as u32,
            _ => return Err(()),
        };
        v = (v << 4) | d;
    }
    Ok(v as u16)
}

fn parse_json_string(b: &[u8], i: &mut usize) -> Result<String, ()> {
    if b.get(*i) != Some(&b'"') {
        return Err(());
    }
    *i += 1;
    let mut out = String::new();
    let mut high: Option<u16> = None;
    loop {
        let c = *b.get(*i).ok_or(())?;
        *i += 1;
        if c == b'"' {
            if high.is_some() {
                return Err(());
            }
            return Ok(out);
        }
        if c == b'\\' {
            let e = *b.get(*i).ok_or(())?;
            *i += 1;
            // 高代理之后必须紧跟 \u 低代理（RFC 8259）；其它转义/普通字符一律拒绝。
            if high.is_some() && e != b'u' {
                return Err(());
            }
            match e {
                b'"' => out.push('"'),
                b'\\' => out.push('\\'),
                b'/' => out.push('/'),
                b'b' => out.push('\u{0008}'),
                b'f' => out.push('\u{000c}'),
                b'n' => out.push('\n'),
                b'r' => out.push('\r'),
                b't' => out.push('\t'),
                b'u' => {
                    let u = read_hex4(b, i)?;
                    if (0xD800..=0xDBFF).contains(&u) {
                        if high.is_some() {
                            return Err(());
                        }
                        high = Some(u);
                        continue;
                    }
                    if (0xDC00..=0xDFFF).contains(&u) {
                        let hi = high.take().ok_or(())?;
                        let cp = 0x10000 + (((hi as u32 - 0xD800) << 10) | (u as u32 - 0xDC00));
                        out.push(char::from_u32(cp).ok_or(())?);
                        continue;
                    }
                    if high.is_some() {
                        return Err(());
                    }
                    out.push(char::from_u32(u as u32).ok_or(())?);
                }
                _ => return Err(()),
            }
            continue;
        }
        if high.is_some() || c < 0x20 {
            return Err(());
        }
        if c < 0x80 {
            out.push(c as char);
            continue;
        }
        let len = if c & 0xE0 == 0xC0 {
            2
        } else if c & 0xF0 == 0xE0 {
            3
        } else if c & 0xF8 == 0xF0 {
            4
        } else {
            return Err(());
        };
        let start = *i - 1;
        if start + len > b.len() {
            return Err(());
        }
        let s = std::str::from_utf8(&b[start..start + len]).map_err(|_| ())?;
        out.push_str(s);
        *i = start + len;
    }
}

fn parse_json_bool(b: &[u8], i: &mut usize) -> Result<bool, ()> {
    if b[*i..].starts_with(b"true") {
        *i += 4;
        Ok(true)
    } else if b[*i..].starts_with(b"false") {
        *i += 5;
        Ok(false)
    } else {
        Err(())
    }
}

fn expect_null(b: &[u8], i: &mut usize) -> Result<(), ()> {
    if b[*i..].starts_with(b"null") {
        *i += 4;
        Ok(())
    } else {
        Err(())
    }
}

fn skip_json_number(b: &[u8], i: &mut usize) -> Result<(), ()> {
    let start = *i;
    if b.get(*i) == Some(&b'-') {
        *i += 1;
    }
    let d0 = *i;
    while let Some(&c) = b.get(*i) {
        if c.is_ascii_digit() {
            *i += 1;
        } else {
            break;
        }
    }
    if *i == d0 {
        return Err(());
    }
    if b.get(*i) == Some(&b'.') {
        *i += 1;
        let f0 = *i;
        while let Some(&c) = b.get(*i) {
            if c.is_ascii_digit() {
                *i += 1;
            } else {
                break;
            }
        }
        if *i == f0 {
            return Err(());
        }
    }
    if matches!(b.get(*i), Some(b'e') | Some(b'E')) {
        *i += 1;
        if matches!(b.get(*i), Some(b'+') | Some(b'-')) {
            *i += 1;
        }
        let e0 = *i;
        while let Some(&c) = b.get(*i) {
            if c.is_ascii_digit() {
                *i += 1;
            } else {
                break;
            }
        }
        if *i == e0 {
            return Err(());
        }
    }
    if *i == start {
        return Err(());
    }
    Ok(())
}

/// 解析 `/notify` 请求体（顶层对象；字符串/布尔/数字/null 值；未知键忽略；嵌套对象/数组拒绝）。
fn parse_payload(text: &str) -> Result<RawPayload, String> {
    let b = text.as_bytes();
    let mut i = 0usize;
    skip_ws(b, &mut i);
    if b.get(i) != Some(&b'{') {
        return Err("payload must be a JSON object".to_string());
    }
    i += 1;
    let mut out = RawPayload::default();
    skip_ws(b, &mut i);
    if b.get(i) == Some(&b'}') {
        i += 1;
        skip_ws(b, &mut i);
        if i != b.len() {
            return Err("trailing data after JSON object".to_string());
        }
        return Ok(out);
    }
    loop {
        skip_ws(b, &mut i);
        let key = parse_json_string(b, &mut i).map_err(|_| "invalid JSON key".to_string())?;
        skip_ws(b, &mut i);
        if b.get(i) != Some(&b':') {
            return Err("expected ':' after key".to_string());
        }
        i += 1;
        skip_ws(b, &mut i);
        let v = *b.get(i).ok_or_else(|| "unexpected end of JSON".to_string())?;
        match v {
            b'"' => {
                let s = parse_json_string(b, &mut i).map_err(|_| "invalid JSON string".to_string())?;
                match key.as_str() {
                    "title" => out.title = Some(s),
                    "body" => out.body = Some(s),
                    "app" => out.app = Some(s),
                    "url" => out.url = Some(s),
                    "silent" => return Err("'silent' must be a boolean".to_string()),
                    _ => {}
                }
            }
            b't' | b'f' => {
                let val = parse_json_bool(b, &mut i).map_err(|_| "invalid JSON literal".to_string())?;
                if key == "silent" {
                    out.silent = Some(val);
                } else if matches!(key.as_str(), "title" | "body" | "app" | "url") {
                    return Err(format!("'{key}' must be a string"));
                }
            }
            b'n' => {
                // `null` 对已知键等价于「未提供」（如 `"url": null`）；必填校验交给 `prepare_item`。
                expect_null(b, &mut i).map_err(|_| "invalid JSON literal".to_string())?;
            }
            b'-' | b'0'..=b'9' => {
                skip_json_number(b, &mut i).map_err(|_| "invalid JSON number".to_string())?;
                if matches!(key.as_str(), "title" | "body" | "app" | "url" | "silent") {
                    return Err(format!("'{key}' has wrong type"));
                }
            }
            _ => return Err("unsupported JSON value (objects/arrays not allowed)".to_string()),
        }
        skip_ws(b, &mut i);
        match b.get(i) {
            Some(b',') => {
                i += 1;
            }
            Some(b'}') => {
                i += 1;
                break;
            }
            _ => return Err("expected ',' or '}' in JSON object".to_string()),
        }
    }
    skip_ws(b, &mut i);
    if i != b.len() {
        return Err("trailing data after JSON object".to_string());
    }
    Ok(out)
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn json_err(msg: &str) -> String {
    format!("{{\"ok\":false,\"error\":\"{}\"}}", json_escape(msg))
}

/// 原始载荷 → 清洗/校验后的 [`PushItem`]（纯函数；`default_app` 由调用方按当前语言取）。
fn prepare_item(raw: RawPayload, default_app: &str) -> Result<PushItem, String> {
    let app = raw
        .app
        .as_deref()
        .map(|s| sanitize_text(s, K_MAX_APP_CHARS))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_app.to_string());
    let mut title = raw
        .title
        .as_deref()
        .map(|s| sanitize_text(s, K_MAX_TITLE_CHARS))
        .unwrap_or_default();
    let mut body = raw
        .body
        .as_deref()
        .map(|s| sanitize_text(s, K_MAX_BODY_CHARS))
        .unwrap_or_default();
    if title.is_empty() {
        if body.is_empty() {
            return Err("title or body is required".to_string());
        }
        title = sanitize_text(&body, K_MAX_TITLE_CHARS);
        body = String::new();
    }
    let url = match raw.url.as_deref().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        None => None,
        Some(u) => {
            if !allowed_url(u) {
                return Err("invalid url (only http/https, no spaces)".to_string());
            }
            Some(u.to_string())
        }
    };
    Ok(PushItem {
        app,
        title,
        body,
        url,
        silent: raw.silent.unwrap_or(false),
    })
}

fn short(s: &str, max: usize) -> String {
    let mut out: String = s.chars().take(max).collect();
    if s.chars().count() > max {
        out.push('…');
    }
    out
}

// ---------------------------------------------------------------- HTTP 服务器（回环）

#[derive(Debug)]
struct ParsedReq {
    method: String,
    path: String,
    /// `Host` 头（小写化；缺失为空串）。v0.13.0：必须为回环地址+本端口（挡 DNS rebinding）。
    host: String,
    /// `Origin` 头（小写化；非浏览器客户端无此头）。有则必须是本回环源。
    origin: Option<String>,
    content_type: String,
    body: Vec<u8>,
}

#[derive(Debug)]
enum ReqErr {
    Status(u16, &'static str),
}

fn find_subslice(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    (0..=hay.len() - needle.len()).find(|&i| &hay[i..i + needle.len()] == needle)
}

/// 增量解析 HTTP/1.x 请求：`Ok(None)` = 头/体未收全（继续读）；`Ok(Some)` = 完整请求；
/// `Err` = 400/405/413/431。
fn try_parse_request(buf: &[u8]) -> Result<Option<ParsedReq>, ReqErr> {
    let Some(hdr_end) = find_subslice(buf, b"\r\n\r\n") else {
        if buf.len() > K_MAX_HEADER_BYTES {
            return Err(ReqErr::Status(431, "request header too large"));
        }
        return Ok(None);
    };
    if hdr_end > K_MAX_HEADER_BYTES {
        return Err(ReqErr::Status(431, "request header too large"));
    }
    let head = std::str::from_utf8(&buf[..hdr_end]).map_err(|_| ReqErr::Status(400, "invalid request"))?;
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or("");
    let mut parts = first.split(' ');
    let method = parts.next().unwrap_or("").trim().to_string();
    let target = parts.next().unwrap_or("").trim().to_string();
    let version = parts.next().unwrap_or("");
    if method.is_empty() || target.is_empty() || !version.starts_with("HTTP/") {
        return Err(ReqErr::Status(400, "malformed request line"));
    }
    if method != "GET" && method != "POST" {
        return Err(ReqErr::Status(405, "method not allowed"));
    }
    let path = target.split('?').next().unwrap_or("").to_string();
    let mut content_length: Option<usize> = None;
    let mut content_type = String::new();
    let mut host = String::new();
    let mut origin: Option<String> = None;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err(ReqErr::Status(400, "malformed header"));
        };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim();
        match name.as_str() {
            "content-length" => {
                let n: usize = value
                    .parse()
                    .map_err(|_| ReqErr::Status(400, "invalid content-length"))?;
                if n > K_MAX_BODY_BYTES {
                    return Err(ReqErr::Status(413, "payload too large"));
                }
                content_length = Some(n);
            }
            "content-type" => content_type = value.to_ascii_lowercase(),
            "host" => host = value.to_ascii_lowercase(),
            "origin" => origin = Some(value.trim().to_ascii_lowercase()),
            _ => {}
        }
    }
    let cl = content_length.unwrap_or(0);
    let body_start = hdr_end + 4;
    if buf.len() < body_start + cl {
        return Ok(None);
    }
    let body = buf[body_start..body_start + cl].to_vec();
    Ok(Some(ParsedReq {
        method,
        path,
        host,
        origin,
        content_type,
        body,
    }))
}

/// 请求分发（纯逻辑 + 投递到主线程队列）；返回 (HTTP 状态码, JSON 响应体)。
fn dispatch(req: &ParsedReq, enabled: &AtomicBool, tx: &SyncSender<PushItem>, bound_port: u16) -> (u16, String) {
    // v0.13.0 安全：只接受回环 Host；带 Origin 的浏览器请求必须是本回环源。
    // 防 DNS rebinding（攻击者域名重新解析到 127.0.0.1 后同源 fetch 带 `Content-Type: application/json`）。
    let allowed_v4 = format!("127.0.0.1:{bound_port}");
    let allowed_name = format!("localhost:{bound_port}");
    if req.host != allowed_v4 && req.host != allowed_name {
        return (400, json_err("invalid Host header (loopback only)"));
    }
    if let Some(o) = &req.origin {
        let ok_origin = *o == format!("http://{allowed_v4}") || *o == format!("http://{allowed_name}");
        if !ok_origin {
            return (403, json_err("cross-origin request rejected"));
        }
    }
    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/health") => {
            let body = format!(
                "{{\"ok\":true,\"app\":\"mland\",\"version\":\"{}\",\"port\":{},\"pushEnabled\":{}}}",
                crate::text::APP_VERSION,
                bound_port,
                enabled.load(Ordering::Relaxed)
            );
            (200, body)
        }
        ("POST", "/notify") => {
            if !enabled.load(Ordering::Relaxed) {
                return (403, json_err("push disabled"));
            }
            let media = req
                .content_type
                .split(';')
                .next()
                .unwrap_or("")
                .trim();
            if !media.eq_ignore_ascii_case("application/json") {
                return (415, json_err("content-type must be application/json"));
            }
            let text = match std::str::from_utf8(&req.body) {
                Ok(t) => t,
                Err(_) => return (400, json_err("body must be utf-8")),
            };
            let raw = match parse_payload(text) {
                Ok(r) => r,
                Err(e) => return (400, json_err(&e)),
            };
            let item = match prepare_item(raw, i18n::t(i18n::K_PUSH_DEFAULT_APP)) {
                Ok(i) => i,
                Err(e) => return (400, json_err(&e)),
            };
            let app = short(&item.app, 32);
            let title = short(&item.title, 60);
            let has_url = item.url.is_some();
            let silent = item.silent;
            match tx.try_send(item) {
                Ok(()) => {}
                Err(mpsc::TrySendError::Full(_)) => {
                    return (429, json_err("push queue full; retry later"));
                }
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    return (503, json_err("push queue unavailable"));
                }
            }
            crate::logline!(
                "push server accepted app='{}' title='{}' silent={} url={}",
                app,
                title,
                silent as i32,
                has_url as i32
            );
            (200, "{\"ok\":true,\"queued\":1}".to_string())
        }
        (_, "/health") | (_, "/notify") => (405, json_err("method not allowed")),
        _ => (404, json_err("not found")),
    }
}

fn write_response(stream: &mut TcpStream, status: u16, body: &str) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        408 => "Request Timeout",
        415 => "Unsupported Media Type",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
    let _ = stream.shutdown(std::net::Shutdown::Both);
}

fn handle_conn(
    mut stream: TcpStream,
    enabled: &AtomicBool,
    stop: &AtomicBool,
    tx: &SyncSender<PushItem>,
    bound_port: u16,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
    // 总时限（不是单次 read 超时）：每轮按剩余时间设 read timeout；到点 408 并关闭。
    // 防 Slowloris：连上后每 ~1s 发 1 字节永远凑不齐头，旧实现会无限期占住 accept 线程。
    let deadline = Instant::now() + Duration::from_millis(K_CONN_DEADLINE_MS);
    let mut buf: Vec<u8> = Vec::with_capacity(1024);
    let mut tmp = [0u8; 4096];
    let outcome = loop {
        if stop.load(Ordering::Relaxed) {
            break Err(ReqErr::Status(503, "server stopping"));
        }
        if !enabled.load(Ordering::Relaxed) {
            break Err(ReqErr::Status(403, "push disabled"));
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break Err(ReqErr::Status(408, "request timeout"));
        }
        let _ = stream.set_read_timeout(Some(remaining.min(Duration::from_millis(400))));
        match stream.read(&mut tmp) {
            Ok(0) => break Err(ReqErr::Status(400, "empty request")),
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if buf.len() > K_MAX_HEADER_BYTES + K_MAX_BODY_BYTES + 64 {
                    break Err(ReqErr::Status(413, "payload too large"));
                }
                match try_parse_request(&buf) {
                    Ok(Some(req)) => break Ok(req),
                    Ok(None) => continue,
                    Err(e) => break Err(e),
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::Interrupted
                    || e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                // 未到总时限 → 继续等；到点 → 408。
                if Instant::now() >= deadline {
                    break Err(ReqErr::Status(408, "request timeout"));
                }
                continue;
            }
            Err(_) => break Err(ReqErr::Status(400, "read failed")),
        }
    };
    let (status, body) = match outcome {
        Ok(req) => dispatch(&req, enabled, tx, bound_port),
        Err(ReqErr::Status(code, msg)) => (code, json_err(msg)),
    };
    write_response(&mut stream, status, &body);
}

/// 服务器线程主循环：`enabled=false` 时释放监听（连接被拒）；重新开启时重新绑定。
fn server_loop(
    requested_port: u16,
    tx: SyncSender<PushItem>,
    enabled: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    #[allow(dead_code)] // 仅测试/诊断读取（`is_listening`）；生产由服务器线程写、日志体现。
    open: Arc<AtomicBool>,
    #[allow(dead_code)] // 仅测试/诊断读取（`port`）。
    bound_port: Arc<AtomicU16>,
) {
    let mut listener: Option<TcpListener> = None;
    let mut last_err_log: u64 = 0;
    let mut logged_disabled = false;
    let active = Arc::new(AtomicUsize::new(0));
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        if !enabled.load(Ordering::Relaxed) {
            if let Some(l) = listener.take() {
                drop(l);
                open.store(false, Ordering::Relaxed);
                crate::logline!("push server paused (disabled)");
                logged_disabled = true;
            } else if !logged_disabled {
                logged_disabled = true;
                open.store(false, Ordering::Relaxed);
                crate::logline!("push server disabled (pushEnabled=false; not listening)");
            }
            std::thread::sleep(Duration::from_millis(15));
            continue;
        }
        logged_disabled = false;
        if listener.is_none() {
            match TcpListener::bind((Ipv4Addr::LOCALHOST, requested_port)) {
                Ok(l) => {
                    let _ = l.set_nonblocking(true);
                    let actual = l.local_addr().map(|a| a.port()).unwrap_or(requested_port);
                    bound_port.store(actual, Ordering::Relaxed);
                    open.store(true, Ordering::Relaxed);
                    crate::logline!("push server listening addr=127.0.0.1:{} (loopback only)", actual);
                    listener = Some(l);
                }
                Err(e) => {
                    let now = crate::util::tick64();
                    if now.saturating_sub(last_err_log) > 5000 {
                        last_err_log = now;
                        crate::logline!(
                            "push server bind 127.0.0.1:{} failed: {} (retrying; push unavailable)",
                            requested_port,
                            e
                        );
                    }
                    std::thread::sleep(Duration::from_millis(250));
                    continue;
                }
            }
        }
        let Some(l) = listener.as_ref() else { continue };
        match l.accept() {
            Ok((stream, _peer)) => {
                // 每连接独立线程 + 并发上限：慢连接不再阻塞其它推送/关闭；`Drop` 只 join 监听线程。
                if active.load(Ordering::Relaxed) >= K_MAX_CONNS {
                    let mut s = stream;
                    write_response(&mut s, 503, &json_err("too many concurrent requests"));
                    continue;
                }
                active.fetch_add(1, Ordering::Relaxed);
                let tx2 = tx.clone();
                let enabled2 = enabled.clone();
                let stop2 = stop.clone();
                let active2 = active.clone();
                let port2 = bound_port.load(Ordering::Relaxed);
                let spawned = std::thread::Builder::new()
                    .name("mland-push-conn".to_string())
                    .spawn(move || {
                        handle_conn(stream, &enabled2, &stop2, &tx2, port2);
                        active2.fetch_sub(1, Ordering::Relaxed);
                    });
                if spawned.is_err() {
                    active.fetch_sub(1, Ordering::Relaxed);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(8));
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
    drop(listener.take());
    open.store(false, Ordering::Relaxed);
    crate::logline!("push server stopped");
}

/// 本地推送服务器句柄（主线程持有；后台线程 + 队列；`poll` 非阻塞取增量）。
pub struct PushServer {
    rx: Receiver<PushItem>,
    enabled: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    open: Arc<AtomicBool>,
    bound_port: Arc<AtomicU16>,
    handle: Option<JoinHandle<()>>,
}

impl PushServer {
    /// 启动服务器：生产用 `port=push_port()`、`enabled=settings.push_enabled`。
    pub fn start(enabled: bool) -> PushServer {
        Self::start_on(push_port(), enabled)
    }

    /// 指定端口启动（`port=0` = 临时端口，仅测试用；不读环境变量）。
    pub fn start_on(port: u16, enabled: bool) -> PushServer {
        let (tx, rx) = mpsc::sync_channel::<PushItem>(K_QUEUE_CAP);
        let enabled = Arc::new(AtomicBool::new(enabled));
        let stop = Arc::new(AtomicBool::new(false));
        let open = Arc::new(AtomicBool::new(false));
        let bound_port = Arc::new(AtomicU16::new(port));
        let handle = {
            let tx = tx.clone();
            let enabled = enabled.clone();
            let stop = stop.clone();
            let open = open.clone();
            let bound_port = bound_port.clone();
            std::thread::Builder::new()
                .name("mland-push".to_string())
                .spawn(move || server_loop(port, tx, enabled, stop, open, bound_port))
                .ok()
        };
        PushServer {
            rx,
            enabled,
            stop,
            open,
            bound_port,
            handle,
        }
    }

    /// 开/关（热生效；关 = 释放回环端口，连接被拒；开 = 重新绑定）。
    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
    }

    #[allow(dead_code)]
    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// 当前是否在监听（含实际绑定端口见 [`Self::port`]）。
    #[allow(dead_code)]
    pub fn is_listening(&self) -> bool {
        self.open.load(Ordering::Relaxed)
    }

    /// 当前绑定端口（未绑定时为请求端口；`start_on(0)` 成功后为实际临时端口）。
    #[allow(dead_code)]
    pub fn port(&self) -> u16 {
        self.bound_port.load(Ordering::Relaxed)
    }

    /// 非阻塞取出待处理推送（主线程 `poll_push` 每帧调用；每帧最多 [`K_POLL_BATCH`] 条，其余留到下一帧）。
    pub fn poll(&self) -> Vec<PushItem> {
        let mut out = Vec::with_capacity(4);
        while out.len() < K_POLL_BATCH {
            match self.rx.try_recv() {
                Ok(it) => out.push(it),
                Err(_) => break,
            }
        }
        out
    }
}

impl Drop for PushServer {
    fn drop(&mut self) {
        self.enabled.store(false, Ordering::Relaxed);
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

// ---------------------------------------------------------------- 客户端（CLI / 测试通知）

fn payload_to_json(item: &PushItem, silent: bool) -> String {
    let url = match &item.url {
        Some(u) => format!("\"{}\"", json_escape(u)),
        None => "null".to_string(),
    };
    format!(
        "{{\"title\":\"{}\",\"body\":\"{}\",\"app\":\"{}\",\"url\":{},\"silent\":{}}}",
        json_escape(&item.title),
        json_escape(&item.body),
        json_escape(&item.app),
        url,
        silent
    )
}

fn build_cli_payload(args: &CliNotify) -> Result<String, String> {
    let default_app = i18n::t(i18n::K_PUSH_DEFAULT_APP);
    if let Some(j) = args.json.as_deref() {
        // 混用直接报错（否则 `--json` 会静默吞掉 `--notify-silent` / `--notify-app` 等，行为反直觉）。
        if args.title.is_some()
            || args.body.is_some()
            || args.app.is_some()
            || args.url.is_some()
            || args.silent
        {
            return Err(
                "--json cannot be combined with title/body/--notify-app/--notify-url/--notify-silent"
                    .to_string(),
            );
        }
        let raw = parse_payload(j).map_err(|e| format!("--json: {e}"))?;
        let item = prepare_item(raw, default_app).map_err(|e| format!("--json: {e}"))?;
        let silent = item.silent;
        return Ok(payload_to_json(&item, silent));
    }
    // `--notify-app` / `--notify-url` 的取值以 `--` 开头 → 多半是漏了值/参数顺序错（避免吞掉后一个 flag）。
    for (name, val) in [("--notify-app", &args.app), ("--notify-url", &args.url)] {
        if let Some(v) = val {
            if v.trim_start().starts_with("--") {
                return Err(format!(
                    "{name} value looks like a flag (starts with --); use {name}=VALUE or reorder arguments"
                ));
            }
        }
    }
    let raw = RawPayload {
        title: args.title.clone(),
        body: args.body.clone(),
        app: args.app.clone(),
        url: args.url.clone(),
        silent: Some(args.silent),
    };
    let item = prepare_item(raw, default_app)?;
    let silent = item.silent;
    Ok(payload_to_json(&item, silent))
}

/// 发一个 HTTP 请求到 `127.0.0.1:port`（连接 600ms / 读 2.5s 超时）；返回 (状态码, 响应体)。
fn send_to(port: u16, payload_json: &str) -> Result<(u16, String), String> {
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(600))
        .map_err(|e| format!("connect 127.0.0.1:{port} failed: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(2500)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(1500)));
    let req = format!(
        "POST /notify HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        payload_json.len(),
        payload_json
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("write failed: {e}"))?;
    let mut resp: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                resp.extend_from_slice(&buf[..n]);
                if resp.len() > 64 * 1024 {
                    break;
                }
            }
            Err(e) => {
                if resp.is_empty() {
                    return Err(format!("read failed: {e}"));
                }
                break;
            }
        }
    }
    let text = String::from_utf8_lossy(&resp).to_string();
    let status = text
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.trim().to_string())
        .unwrap_or_default();
    if status == 0 {
        return Err(format!("invalid HTTP response: {}", short(&text, 80)));
    }
    Ok((status, body))
}

/// 发到指定端口的 `--notify`（测试/高级用；返回进程退出码）。
fn run_cli_notify_on(port: u16, args: &CliNotify) -> i32 {
    let payload = match build_cli_payload(args) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("mland --notify: {e}");
            return 2;
        }
    };
    match send_to(port, &payload) {
        Ok((200, body)) => {
            println!("{body}");
            0
        }
        Ok((code, body)) => {
            eprintln!("mland --notify: HTTP {code}: {body}");
            1
        }
        Err(e) => {
            eprintln!(
                "mland --notify: {e}\n(is MLand running, and Settings → Notifications → Local push enabled? default 127.0.0.1:{port})"
            );
            1
        }
    }
}

/// CLI 入口：`mland.exe --notify ...`（不建窗/不写日志；成功 0、服务端拒绝 1、参数错 2）。
pub fn run_cli_notify(args: &CliNotify) -> i32 {
    run_cli_notify_on(push_port(), args)
}

fn build_test_payload(lang: Lang) -> String {
    let item = PushItem {
        app: "MLand".to_string(),
        title: i18n::t_in(lang, i18n::K_PUSH_TEST_TITLE).to_string(),
        body: i18n::t_in(lang, i18n::K_PUSH_TEST_BODY).to_string(),
        url: None,
        silent: false,
    };
    payload_to_json(&item, false)
}

/// 设置窗动作「发送测试通知」：向本机推送服务发一条测试消息；失败弹 MessageBox 说明。
/// （经网络走与外部脚本完全相同的路径，验证的是端到端链路。）
pub fn send_test_push() {
    let lang = i18n::lang();
    let payload = build_test_payload(lang);
    let owner = crate::settings_ui::window_handle().map(|h| h.0 as isize);
    // 后台线程发送：设置窗回调在 UI 线程，绝不能被 HTTP 超时（端口被占用 / 慢服务）卡住。
    let spawned = std::thread::Builder::new()
        .name("mland-push-test".to_string())
        .spawn(move || match send_to(push_port(), &payload) {
            Ok((200, body)) => crate::logline!("push test sent ok body={}", body),
            Ok((code, body)) => {
                crate::logline!("push test failed http={} body={}", code, body);
                show_test_fail(lang, &format!("HTTP {code}: {body}"), owner);
            }
            Err(e) => {
                crate::logline!("push test failed err={}", e);
                show_test_fail(lang, &e, owner);
            }
        });
    if spawned.is_err() {
        crate::logline!("push test spawn failed");
    }
}

fn show_test_fail(lang: Lang, err: &str, owner: Option<isize>) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, MB_OK, MB_SETFOREGROUND};
    let caption = i18n::t_in(lang, i18n::K_MB_PUSH_TEST_FAIL_TITLE);
    let text = i18n::fill(i18n::t_in(lang, i18n::K_MB_PUSH_TEST_FAIL), &[err]);
    let hwnd = owner.map(|v| HWND(v as *mut core::ffi::c_void));
    crate::file_pick::message_box(hwnd, &text, caption, MB_OK | MB_ICONWARNING | MB_SETFOREGROUND);
}

// ---------------------------------------------------------------- 单测

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn wait_until(timeout_ms: u64, mut f: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(timeout_ms) {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        f()
    }

    /// 直接写原始 HTTP 请求（可控制 Content-Type / 方法），返回 (状态码, 响应体)。
    fn raw_http(port: u16, req: &str) -> (u16, String) {
        // 测试夹具里的占位 `Host: x` 自动补成合法回环 Host（v0.13.0 起强制校验）。
        let req = req.replace("Host: x", &format!("Host: 127.0.0.1:{port}"));
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(800)).expect("connect");
        let _ = stream.set_read_timeout(Some(Duration::from_millis(2500)));
        stream.write_all(req.as_bytes()).expect("write");
        let mut resp = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => resp.extend_from_slice(&buf[..n]),
                Err(_) => break,
            }
        }
        let text = String::from_utf8_lossy(&resp).to_string();
        let status = text
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0);
        let body = text
            .split_once("\r\n\r\n")
            .map(|(_, b)| b.trim().to_string())
            .unwrap_or_default();
        (status, body)
    }

    fn start_test_server(enabled: bool) -> PushServer {
        let srv = PushServer::start_on(0, enabled);
        assert!(
            wait_until(2000, || srv.is_listening() || !enabled),
            "test push server should listen (or stay closed when disabled)"
        );
        srv
    }

    // ---- 载荷解析 ----

    #[test]
    fn parse_payload_full_and_escapes() {
        let json = r#"{"title":"构建完成","body":"v0.13.0 已发布\n第 2 行","app":"DSH","url":"https://example.com/a?b=1","silent":true,"extra":123}"#;
        let raw = parse_payload(json).expect("parse");
        assert_eq!(raw.title.as_deref(), Some("构建完成"));
        assert_eq!(raw.body.as_deref(), Some("v0.13.0 已发布\n第 2 行"));
        assert_eq!(raw.app.as_deref(), Some("DSH"));
        assert_eq!(raw.url.as_deref(), Some("https://example.com/a?b=1"));
        assert_eq!(raw.silent, Some(true));
        // 转义：引号 / 反斜杠 / 斜杠 / \uXXXX / 代理对（😀 = U+1F600）
        let raw = parse_payload(r#"{"title":"a\"b\\c\/d\u4e2d\ud83d\ude00"}"#).expect("parse escapes");
        assert_eq!(raw.title.as_deref(), Some("a\"b\\c/d中😀"));
        // 空对象合法（由 prepare_item 再判 title/body 必需）
        assert_eq!(parse_payload("{}").unwrap(), RawPayload::default());
        assert_eq!(parse_payload(" { \"title\" : \"x\" } ").unwrap().title.as_deref(), Some("x"));
        // null 对已知键 = 未提供（payload_to_json 无 url 时写 null）
        let raw = parse_payload(r#"{"title":"x","url":null}"#).unwrap();
        assert_eq!(raw.url, None);
        assert_eq!(raw.title.as_deref(), Some("x"));
    }

    #[test]
    fn parse_payload_rejects_bad_json() {
        for bad in [
            "",
            "not json",
            "[]",
            "{\"title\":}",
            "{\"title\":\"x\"",
            "{\"title\":\"x\",}",
            "{\"title\":\"x\"} trailing",
            "{\"title\":\"\\q\"}",
            "{\"title\":\"\\u12\"}",
            "{\"title\":\"\\ud83d\"}",
            "{\"title\":\"\\ude00\"}",
            "{\"title\":{}}",
            "{\"title\":[\"x\"]}",
            "{\"title\":true}",
            "{\"title\":1e}",
            "{\"silent\":\"yes\"}",
            "{\"title\":\"x\",\"title\":\"y\"", // 截断
        ] {
            assert!(parse_payload(bad).is_err(), "should reject: {bad:?}");
        }
        // 未知键的 null / 数字 / 布尔值可跳过
        assert!(parse_payload(r#"{"a":null,"b":-1.5e3,"c":false,"title":"ok"}"#).is_ok());
    }

    // ---- 清洗 / 校验 ----

    #[test]
    fn sanitize_text_cases() {
        assert_eq!(sanitize_text("  a\r\n\tb  ", 50), "a b");
        assert_eq!(sanitize_text("a\n\n\nb", 50), "a b");
        assert_eq!(sanitize_text("\u{0007}bell\u{0000}", 50), "bell");
        assert_eq!(sanitize_text("", 50), "");
        // 截断：120 字 → 119 + …
        let long: String = "甲".repeat(200);
        let cut = sanitize_text(&long, 120);
        assert_eq!(cut.chars().count(), 120);
        assert!(cut.ends_with('…'));
        assert_eq!(sanitize_text("abc", 0), "");
        assert_eq!(sanitize_text("abc", 3), "abc");
        assert_eq!(sanitize_text("abcd", 3), "ab…");
    }

    #[test]
    fn allowed_url_cases() {
        assert!(allowed_url("http://example.com"));
        assert!(allowed_url("https://example.com/a/b?c=1#d"));
        assert!(allowed_url("HTTPS://EXAMPLE.COM"));
        assert!(!allowed_url(""));
        assert!(!allowed_url("example.com"));
        assert!(!allowed_url("ftp://example.com"));
        assert!(!allowed_url("javascript:alert(1)"));
        assert!(!allowed_url("file:///C:/x"));
        assert!(!allowed_url("https://"));
        assert!(!allowed_url("https:///path"));
        assert!(!allowed_url("https://example.com/a b"));
        assert!(!allowed_url("https://example.com/a\nb"), "内部换行必须拒绝");
        assert!(allowed_url("https://example.com/ "), "首尾空白由调用方 trim（prepare_item）");
        assert!(!allowed_url(&format!("https://example.com/{}", "a".repeat(2100))));
        // v0.13.0 复核加固：必须真的有 host；拒绝 userinfo / 反斜杠 / 非数字端口。
        for bad in [
            "https://?x",
            "https://#frag",
            "https://\\evil.com",
            "https://.",
            "https://:80",
            "https://user@example.com/",
            "https://example.com:abc/",
            "https://example.com/\"x",
            "https://example.com/|x",
        ] {
            assert!(!allowed_url(bad), "should reject: {bad:?}");
        }
        assert!(allowed_url("https://example.com:8443/a"));
        assert!(allowed_url("https://[::1]:47891/"));
        assert!(allowed_url("https://例子.测试/路径"));
    }

    #[test]
    fn prepare_item_defaults_and_limits() {
        let it = prepare_item(RawPayload::default(), "推送").unwrap_err();
        assert!(it.contains("required"), "{it}");

        // 只给 body → 取 body 当标题；app 缺省用 default_app
        let it = prepare_item(
            RawPayload {
                body: Some("只有正文".into()),
                ..Default::default()
            },
            "推送",
        )
        .unwrap();
        assert_eq!(it.title, "只有正文");
        assert_eq!(it.body, "");
        assert_eq!(it.app, "推送");
        assert_eq!(it.url, None);
        assert!(!it.silent);

        // 全字段 + 截断 + 清洗
        let raw = RawPayload {
            title: Some(format!("  {}  ", "标".repeat(200))),
            body: Some(format!("{}\n\n尾", "文".repeat(600))),
            app: Some("  my  app\u{0007}  ".into()),
            url: Some("  https://example.com/  ".into()),
            silent: Some(true),
        };
        let it = prepare_item(raw, "推送").unwrap();
        assert_eq!(it.title.chars().count(), 120);
        assert!(it.title.ends_with('…'));
        assert_eq!(it.body.chars().count(), 500);
        assert_eq!(it.app, "my app");
        assert_eq!(it.url.as_deref(), Some("https://example.com/"));
        assert!(it.silent);

        // 非法 url 直接拒绝
        let raw = RawPayload {
            title: Some("x".into()),
            url: Some("javascript:alert(1)".into()),
            ..Default::default()
        };
        assert!(prepare_item(raw, "推送").unwrap_err().contains("url"));
    }

    #[test]
    fn to_notice_marks_push_sentinel() {
        let item = PushItem {
            app: "DSH".into(),
            title: "t".into(),
            body: "b".into(),
            url: Some("https://example.com/".into()),
            silent: false,
        };
        let n = to_notice(&item, 1234);
        assert!(is_push_notice(&n));
        assert_eq!(n.aumid, K_PUSH_AUMID);
        assert_eq!(n.app, "DSH");
        assert_eq!(n.title, "t");
        assert_eq!(n.body, "b");
        assert_eq!(n.notify_id, 0);
        assert_eq!(n.time_ms, 1234);
        assert_eq!(n.channel_row_key, None);
        assert_eq!(n.launch_url.as_deref(), Some("https://example.com/"));
        let mut other = n.clone();
        other.aumid = "QQ".into();
        assert!(!is_push_notice(&other));
    }

    // ---- HTTP 解析 ----

    #[test]
    fn try_parse_request_cases() {
        // 未收全 → None
        assert!(try_parse_request(b"POST /notify HTTP/1.1\r\nHost: x\r\n").unwrap().is_none());
        assert!(try_parse_request(b"POST /notify HTTP/1.1\r\nContent-Length: 10\r\n\r\nabc").unwrap().is_none());
        // 完整 POST
        let raw = b"POST /notify?x=1 HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: 2\r\n\r\n{}";
        let req = try_parse_request(raw).unwrap().unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.path, "/notify");
        assert!(req.content_type.contains("application/json"));
        assert_eq!(req.body, b"{}");
        // GET 无体
        let req = try_parse_request(b"GET /health HTTP/1.1\r\nHost: x\r\n\r\n").unwrap().unwrap();
        assert_eq!((req.method.as_str(), req.path.as_str()), ("GET", "/health"));
        // 错误
        assert!(matches!(try_parse_request(b"BAD\r\n\r\n"), Err(ReqErr::Status(400, _))));
        assert!(matches!(
            try_parse_request(b"PUT /notify HTTP/1.1\r\n\r\n"),
            Err(ReqErr::Status(405, _))
        ));
        assert!(matches!(
            try_parse_request(b"POST /notify HTTP/1.1\r\nContent-Length: abc\r\n\r\n"),
            Err(ReqErr::Status(400, _))
        ));
        assert!(matches!(
            try_parse_request(b"POST /notify HTTP/1.1\r\nContent-Length: 999999\r\n\r\n"),
            Err(ReqErr::Status(413, _))
        ));
        let big = vec![b'A'; K_MAX_HEADER_BYTES + 10];
        assert!(matches!(try_parse_request(&big), Err(ReqErr::Status(431, _))));
        assert!(matches!(
            try_parse_request(b"POST /notify HTTP/1.1\r\nNoColonHere\r\n\r\n"),
            Err(ReqErr::Status(400, _))
        ));
    }

    // ---- 服务器端到端 ----

    #[test]
    fn server_health_and_notify_roundtrip() {
        let srv = start_test_server(true);
        let port = srv.port();
        assert_ne!(port, 0, "ephemeral port should be assigned");
        let (st, body) = raw_http(port, "GET /health HTTP/1.1\r\nHost: x\r\n\r\n");
        assert_eq!(st, 200);
        assert!(body.contains("\"ok\":true"), "{body}");
        assert!(body.contains("\"app\":\"mland\""), "{body}");
        assert!(body.contains(&format!("\"port\":{port}")), "{body}");
        assert!(body.contains("\"pushEnabled\":true"), "{body}");

        let payload = r#"{"title":"构建完成","body":"v0.13.0 已发布","app":"DSH","url":"https://example.com/","silent":false}"#;
        let req = format!(
            "POST /notify HTTP/1.1\r\nHost: x\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            payload.len(),
            payload
        );
        let (st, body) = raw_http(port, &req);
        assert_eq!(st, 200, "{body}");
        assert!(body.contains("\"ok\":true"), "{body}");
        let mut items = Vec::new();
        assert!(wait_until(1500, || {
            items.extend(srv.poll());
            !items.is_empty()
        }));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].app, "DSH");
        assert_eq!(items[0].title, "构建完成");
        assert_eq!(items[0].body, "v0.13.0 已发布");
        assert_eq!(items[0].url.as_deref(), Some("https://example.com/"));
        assert!(!items[0].silent);
        // 队列已取空
        assert!(srv.poll().is_empty());
    }

    #[test]
    fn server_validation_errors() {
        let srv = start_test_server(true);
        let port = srv.port();
        let post = |ct: &str, body: &str| {
            let req = format!(
                "POST /notify HTTP/1.1\r\nHost: x\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            raw_http(port, &req)
        };
        assert_eq!(post("text/plain", r#"{"title":"x"}"#).0, 415);
        assert_eq!(post("application/json", "not json").0, 400);
        assert_eq!(post("application/json", "{}").0, 400);
        assert_eq!(post("application/json", r#"{"title":"x","url":"javascript:1"}"#).0, 400);
        assert_eq!(post("application/json", r#"{"title":""}"#).0, 400);
        assert_eq!(raw_http(port, "GET /notify HTTP/1.1\r\nHost: x\r\n\r\n").0, 405);
        assert_eq!(raw_http(port, "POST /health HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n").0, 405);
        assert_eq!(raw_http(port, "GET /nope HTTP/1.1\r\nHost: x\r\n\r\n").0, 404);
        assert_eq!(raw_http(port, "DELETE /notify HTTP/1.1\r\nHost: x\r\n\r\n").0, 405);
        // 非法请求没有留下任何待投递项
        assert!(srv.poll().is_empty());
    }

    #[test]
    fn server_disable_closes_port_and_reenable_rebinds() {
        let srv = start_test_server(true);
        let p1 = srv.port();
        assert_eq!(raw_http(p1, "GET /health HTTP/1.1\r\nHost: x\r\n\r\n").0, 200);
        srv.set_enabled(false);
        assert!(wait_until(2000, || !srv.is_listening()), "disable should release listener");
        // 端口关闭后连接被拒（多个端口都试一下也无所谓，这里只测精确端口）
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, p1));
        assert!(TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_err());
        srv.set_enabled(true);
        assert!(wait_until(2000, || srv.is_listening()), "re-enable should rebind");
        let p2 = srv.port();
        assert_eq!(raw_http(p2, "GET /health HTTP/1.1\r\nHost: x\r\n\r\n").0, 200);
        let payload = r#"{"title":"重新开启"}"#;
        let req = format!(
            "POST /notify HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        );
        assert_eq!(raw_http(p2, &req).0, 200);
        let mut items = Vec::new();
        assert!(wait_until(1500, || {
            items.extend(srv.poll());
            !items.is_empty()
        }));
        assert_eq!(items[0].title, "重新开启");
    }

    #[test]
    fn server_started_disabled_does_not_listen_until_enabled() {
        let srv = PushServer::start_on(0, false);
        std::thread::sleep(Duration::from_millis(120));
        assert!(!srv.is_listening(), "must not listen while disabled");
        srv.set_enabled(true);
        assert!(wait_until(2000, || srv.is_listening()));
        assert_eq!(srv.port(), srv.port());
        assert_ne!(srv.port(), 0);
        let port = srv.port();
        assert_eq!(raw_http(port, "GET /health HTTP/1.1\r\nHost: x\r\n\r\n").0, 200);
    }

    // ---- CLI 载荷 / 发送 ----

    #[test]
    fn build_cli_payload_cases() {
        let args = CliNotify {
            title: Some("构建完成".into()),
            body: Some("v0.13.0".into()),
            app: Some("DSH".into()),
            url: Some("https://example.com/".into()),
            silent: true,
            json: None,
        };
        let json = build_cli_payload(&args).expect("payload");
        let raw = parse_payload(&json).expect("payload is valid JSON");
        assert_eq!(raw.title.as_deref(), Some("构建完成"));
        assert_eq!(raw.body.as_deref(), Some("v0.13.0"));
        assert_eq!(raw.app.as_deref(), Some("DSH"));
        assert_eq!(raw.url.as_deref(), Some("https://example.com/"));
        assert_eq!(raw.silent, Some(true));

        // --json 透传（规范化后重新序列化）
        let args = CliNotify {
            json: Some(r#"{"title":"t","body":"b","silent":true}"#.into()),
            ..Default::default()
        };
        let raw = parse_payload(&build_cli_payload(&args).unwrap()).unwrap();
        assert_eq!(raw.title.as_deref(), Some("t"));
        assert_eq!(raw.silent, Some(true));

        // 参数错：既无 title/body 也无 json
        assert!(build_cli_payload(&CliNotify::default()).is_err());
        // 缺标题但有正文 → 标题取正文
        let args = CliNotify {
            body: Some("仅正文".into()),
            ..Default::default()
        };
        let raw = parse_payload(&build_cli_payload(&args).unwrap()).unwrap();
        assert_eq!(raw.title.as_deref(), Some("仅正文"));
        // 非法 url
        let args = CliNotify {
            title: Some("x".into()),
            url: Some("file:///C:/x".into()),
            ..Default::default()
        };
        assert!(build_cli_payload(&args).is_err());
        // 非法 --json
        let args = CliNotify {
            json: Some("not json".into()),
            ..Default::default()
        };
        assert!(build_cli_payload(&args).is_err());
    }

    #[test]
    fn cli_send_to_test_server() {
        let srv = start_test_server(true);
        let port = srv.port();
        let args = CliNotify {
            title: Some("CLI 测试".into()),
            body: Some("来自 --notify".into()),
            app: Some("CLI".into()),
            url: None,
            silent: false,
            json: None,
        };
        assert_eq!(run_cli_notify_on(port, &args), 0);
        let mut items = Vec::new();
        assert!(wait_until(1500, || {
            items.extend(srv.poll());
            !items.is_empty()
        }));
        assert_eq!(items[0].title, "CLI 测试");
        assert_eq!(items[0].app, "CLI");
        // 参数错 → 退出码 2（不发请求）
        assert_eq!(run_cli_notify_on(port, &CliNotify::default()), 2);
        // 没有服务 → 退出码 1
        let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("probe port");
        let dead_port = probe.local_addr().expect("probe addr").port();
        drop(probe);
        let dead = PushServer::start_on(dead_port, false);
        let args = CliNotify {
            title: Some("x".into()),
            ..Default::default()
        };
        assert_eq!(run_cli_notify_on(dead_port, &args), 1);
        drop(dead);
    }

    #[test]
    fn test_payload_is_bilingual_and_valid() {
        for lang in [Lang::Zh, Lang::En] {
            let json = build_test_payload(lang);
            let raw = parse_payload(&json).expect("test payload valid");
            assert_eq!(
                raw.title.as_deref(),
                Some(i18n::t_in(lang, i18n::K_PUSH_TEST_TITLE))
            );
            assert_eq!(
                raw.body.as_deref(),
                Some(i18n::t_in(lang, i18n::K_PUSH_TEST_BODY))
            );
            assert_eq!(raw.app.as_deref(), Some("MLand"));
            // 走 prepare_item 仍合法
            let item = prepare_item(raw, "推送").expect("valid item");
            assert!(!item.title.is_empty());
            assert!(!item.body.is_empty());
        }
        assert_ne!(build_test_payload(Lang::Zh), build_test_payload(Lang::En));
    }

    #[test]
    fn push_port_default_and_env_override() {
        // 不改进程环境变量（避免并行测试互相干扰）；只验证默认常量 + 与当前环境一致的解析结果。
        assert_eq!(K_PUSH_PORT, 47891);
        assert_eq!(K_PUSH_ADDR, "127.0.0.1:47891");
        let want = std::env::var("MLAND_PUSH_PORT")
            .ok()
            .and_then(|v| v.trim().parse::<u16>().ok())
            .filter(|p| *p != 0)
            .unwrap_or(K_PUSH_PORT);
        assert_eq!(push_port(), want);
    }

    // ---- v0.13.0 复核加固：Host/Origin、媒体类型、慢连接、队列上限、recent 合并 ----

    #[test]
    fn server_host_and_origin_checks() {
        let srv = start_test_server(true);
        let port = srv.port();
        let body = r#"{"title":"host test"}"#;
        let mk = |host: &str, origin: Option<&str>| {
            let mut req = format!(
                "POST /notify HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                body.len()
            );
            if let Some(o) = origin {
                req.push_str(&format!("Origin: {o}\r\n"));
            }
            req.push_str("\r\n");
            req.push_str(body);
            req
        };
        // DNS rebinding：Host 不是回环 → 400
        assert_eq!(raw_http(port, &mk("evil.example:47891", None)).0, 400);
        assert_eq!(raw_http(port, &mk("evil.example", None)).0, 400);
        // 缺 Host（HTTP/1.0 风格）→ 400
        let no_host = format!(
            "POST /notify HTTP/1.0\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        assert_eq!(raw_http(port, &no_host).0, 400);
        // 合法 Host：127.0.0.1 / localhost + 本端口
        assert_eq!(raw_http(port, &mk(&format!("127.0.0.1:{port}"), None)).0, 200);
        assert_eq!(raw_http(port, &mk(&format!("localhost:{port}"), None)).0, 200);
        // 浏览器跨源 Origin → 403；同源 Origin → 200
        assert_eq!(
            raw_http(port, &mk(&format!("127.0.0.1:{port}"), Some("http://evil.example"))).0,
            403
        );
        assert_eq!(
            raw_http(port, &mk(&format!("127.0.0.1:{port}"), Some(&format!("http://127.0.0.1:{port}")))).0,
            200
        );
        assert_eq!(
            raw_http(port, &mk(&format!("localhost:{port}"), Some(&format!("http://localhost:{port}")))).0,
            200
        );
        // 合法请求入队（2 条无 Origin + 2 条同源 Origin = 4 条），其余全部拒绝
        let mut got = Vec::new();
        while got.len() < 16 {
            let part = srv.poll();
            if part.is_empty() {
                break;
            }
            got.extend(part);
        }
        assert_eq!(got.len(), 4, "4 个合法请求（2 host + 2 同源 Origin）应入队: {:?}", got.len());
        assert!(got.iter().all(|it| it.title == "host test"));
    }

    #[test]
    fn server_content_type_media_type_prefix() {
        let srv = start_test_server(true);
        let port = srv.port();
        let post = |ct: &str| {
            let body = r#"{"title":"ct"}"#;
            let req = format!(
                "POST /notify HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            raw_http(port, &req).0
        };
        assert_eq!(post("text/plain; x=application/json"), 415, "不能靠子串混过");
        assert_eq!(post("application/jsonp"), 415);
        assert_eq!(post("application/json"), 200);
        assert_eq!(post("Application/JSON; charset=utf-8"), 200);
        let mut got = Vec::new();
        while got.len() < 2 {
            let part = srv.poll();
            if part.is_empty() {
                break;
            }
            got.extend(part);
        }
        assert_eq!(got.len(), 2);
    }

    #[test]
    fn parse_payload_rejects_high_surrogate_followed_by_other_escape() {
        assert!(parse_payload(r#"{"title":"\ud83d\n\ude00"}"#).is_err());
        assert!(parse_payload(r#"{"title":"\ud83d\\\ude00"}"#).is_err());
        // 合法代理对仍通过
        assert_eq!(
            parse_payload(r#"{"title":"\ud83d\ude00"}"#).unwrap().title.as_deref(),
            Some("😀")
        );
    }

    #[test]
    fn build_cli_payload_rejects_mixing_and_flag_like_values() {
        // --json 与显式字段/静默混用 → 报错（不静默吞掉）
        let args = CliNotify {
            json: Some(r#"{"title":"x"}"#.into()),
            silent: true,
            ..Default::default()
        };
        assert!(build_cli_payload(&args).unwrap_err().contains("cannot be combined"));
        let args = CliNotify {
            json: Some(r#"{"title":"x"}"#.into()),
            app: Some("App".into()),
            ..Default::default()
        };
        assert!(build_cli_payload(&args).unwrap_err().contains("cannot be combined"));
        // --notify-app 吞掉后一个 flag → 报错（而不是把 "--notify-silent" 当 app）
        let args = CliNotify {
            title: Some("t".into()),
            app: Some("--notify-silent".into()),
            ..Default::default()
        };
        assert!(build_cli_payload(&args).unwrap_err().contains("looks like a flag"));
        let args = CliNotify {
            title: Some("t".into()),
            url: Some("--notify-silent".into()),
            ..Default::default()
        };
        assert!(build_cli_payload(&args).unwrap_err().contains("looks like a flag"));
    }

    #[test]
    fn server_bounded_queue_and_poll_batch() {
        let srv = start_test_server(true);
        let port = srv.port();
        let total = K_QUEUE_CAP + 8;
        let mut ok = 0usize;
        let mut full = 0usize;
        for i in 0..total {
            let body = format!(r#"{{"title":"q{i}"}}"#);
            let req = format!(
                "POST /notify HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let (st, _) = raw_http(port, &req);
            match st {
                200 => ok += 1,
                429 => full += 1,
                other => panic!("unexpected status {other}"),
            }
        }
        assert_eq!(ok, K_QUEUE_CAP, "队列容量 = {K_QUEUE_CAP}");
        assert_eq!(full, 8, "超出容量 8 条应 429");
        // 每帧最多取 K_POLL_BATCH 条
        let first = srv.poll();
        assert_eq!(first.len(), K_POLL_BATCH);
        assert_eq!(first[0].title, "q0", "FIFO");
        assert_eq!(first[K_POLL_BATCH - 1].title, format!("q{}", K_POLL_BATCH - 1));
        let mut rest = srv.poll();
        assert_eq!(rest.len(), K_QUEUE_CAP - K_POLL_BATCH);
        assert_eq!(rest.pop().unwrap().title, format!("q{}", K_QUEUE_CAP - 1));
        assert!(srv.poll().is_empty());
    }

    #[test]
    fn slow_connection_does_not_block_others_and_drop_is_fast() {
        let srv = start_test_server(true);
        let port = srv.port();
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        // 慢连接：只发半截请求头，不发结束空行（旧实现会占住 accept 线程直到 80KB 或 1.5s*N）。
        let mut slow = TcpStream::connect_timeout(&addr, Duration::from_millis(500)).expect("slow connect");
        slow.write_all(b"POST /notify HTTP/1.1\r\nHost: 127.0.0.1:47891\r\n").expect("slow write");
        std::thread::sleep(Duration::from_millis(120));
        // 正常请求必须立刻通过（每连接独立线程）
        let t0 = Instant::now();
        let body = r#"{"title":"fast"}"#;
        let req = format!(
            "POST /notify HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let (st, _) = raw_http(port, &req);
        assert_eq!(st, 200);
        assert!(t0.elapsed() < Duration::from_millis(800), "慢连接不应阻塞正常推送: {:?}", t0.elapsed());
        // 有活跃慢连接时 drop 必须快速返回（只 join 监听线程；连接线程带 2.5s 总时限）
        let t_drop = Instant::now();
        drop(srv);
        let elapsed = t_drop.elapsed();
        assert!(elapsed < Duration::from_millis(1500), "drop 不应被慢连接拖住: {:?}", elapsed);
        let _ = slow.shutdown(std::net::Shutdown::Both);
        drop(slow);
    }

    #[test]
    fn recent_merge_keeps_push_and_dedupes_system_history() {
        use crate::notifications::{merge_recent_into, Notice};
        let mk = |app: &str, aumid: &str, title: &str, id: u32, time_ms: u64, key: Option<&str>| Notice {
            app: app.into(),
            aumid: aumid.into(),
            title: title.into(),
            body: String::new(),
            notify_id: id,
            time_ms,
            channel_row_key: key.map(|s| s.to_string()),
            launch_url: None,
        };
        let push = mk("DSH", K_PUSH_AUMID, "构建完成", 0, 1000, None);
        let ch = mk("微信", "WeChat.exe", "群消息", 0, 900, Some("chat-1"));
        let sys_old = mk("QQ", "QQ", "旧系统通知", 7, 800, None);
        // recent：一条与已有系统通知重复（notify_id=7）、一条新系统通知、一条与推送同 app/title/time 的真实系统通知
        let recent = vec![
            mk("DSH", "DSH", "构建完成", 0, 1000, None),
            mk("QQ", "QQ", "新系统通知", 8, 2000, None),
            sys_old.clone(),
        ];
        let out = merge_recent_into(vec![push.clone(), ch.clone(), sys_old.clone()], recent, 10);
        assert_eq!(out.len(), 5, "3 已有 + 2 新系统（重复的 notify_id=7 去掉；推送不被当成重复）: {out:?}");
        assert!(out.iter().any(|n| n == &push), "推送行必须保留");
        assert!(out.iter().any(|n| n == &ch), "通道行必须保留");
        assert!(out.iter().any(|n| n == &sys_old), "已有系统行保留");
        assert!(out.iter().any(|n| n.notify_id == 8), "新系统通知追加");
        assert_eq!(
            out.iter().filter(|n| n.title == "构建完成").count(),
            2,
            "推送与真实系统通知同 app/title 时两者都保留（推送不吞系统通知）"
        );
        // 按时间降序
        for w in out.windows(2) {
            assert!(w[0].time_ms >= w[1].time_ms, "必须按 time_ms 降序: {out:?}");
        }
        // 空 existing：只取 recent 并截断
        let only = merge_recent_into(Vec::new(), vec![mk("A", "A", "a", 1, 10, None), mk("B", "B", "b", 2, 20, None)], 1);
        assert_eq!(only.len(), 1);
        assert_eq!(only[0].title, "b");
        // max 截断
        let out = merge_recent_into(vec![push.clone()], vec![mk("A", "A", "a", 1, 10, None), mk("B", "B", "b", 2, 20, None)], 2);
        assert_eq!(out.len(), 2);
        assert!(out.iter().any(|n| n == &push), "截断时已有推送优先保留");
    }
}
