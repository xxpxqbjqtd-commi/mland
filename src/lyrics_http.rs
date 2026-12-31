//! 多源歌词共用 HTTPS 客户端（WinHTTP，GET/POST；v0.12.0）。
//!
//! 背景：v0.12.0 起歌词不再只走 LRCLIB，还会并发请求 QQ 音乐 / 酷狗 / 网易云官方接口。
//! `lyrics.rs` 里的 `HttpConn` 与 `krc_lyrics.rs` 里的 `http_get` 都只做 GET，且各自绑定
//! 自己的业务；这里抽一个小的、线程内独占的客户端供 `qq_lyrics` / `netease_lyrics` 复用：
//! - **同 host 复用 keep-alive 连接**（QQ 的 search/detail/lyric 在同一进程内连续发）；
//! - GET / POST 都支持（QQ `musicu.fcg`、网易云 `lyric/v1` 是 POST JSON/表单）；
//! - 单请求有独立超时（调用方给 ms），失败时关闭连接、下次重新握手；
//! - 自动 gzip/deflate 解压（WinHTTP `WINHTTP_OPTION_DECOMPRESSION`）；响应体上限 2MB；
//! - 每次请求打一行 `lyrics http tag=… path='…' status=… bytes=… elapsed_ms=…`，证据可 grep。
//!
//! 不跨线程共享：每个 provider 线程各自 `HttpClient::new`（WinHTTP 句柄不保证线程安全）。

use std::ffi::c_void;
use std::time::Instant;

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

/// 响应体上限（正常歌词/搜索响应 ≤200KB；防御异常/超大响应）。
pub(crate) const K_MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
/// 单请求硬上限（ms）：调用方给的超时再大也不会超过它。
pub(crate) const K_MAX_REQUEST_MS: u64 = 6_000;

/// 浏览器 UA（QQ/网易 web 接口要求；酷狗同款）。
pub(crate) const K_BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

/// 失败原因（日志/可读 reason 用）。
#[derive(Debug, Clone)]
pub(crate) enum HttpErr {
    /// 请求超时（WinHTTP 12002 或自检超时）。
    Timeout,
    /// 非 200 状态码。
    Status(u16),
    /// 建连/发送/读取失败。
    Network(String),
    /// 响应体超过上限。
    TooLarge,
}

impl HttpErr {
    pub(crate) fn reason(&self) -> String {
        match self {
            HttpErr::Timeout => "timeout".to_string(),
            HttpErr::Status(s) => format!("http-{s}"),
            HttpErr::Network(m) => format!("network:{m}"),
            HttpErr::TooLarge => "body-too-large".to_string(),
        }
    }
}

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

fn last_err(what: &str) -> HttpErr {
    let code = unsafe { GetLastError().0 };
    if code == 12002 {
        // ERROR_WINHTTP_TIMEOUT
        HttpErr::Timeout
    } else {
        HttpErr::Network(format!("{what} err={code}"))
    }
}

/// 一个线程内独占的小 HTTP 客户端（同 host 复用连接）。
pub(crate) struct HttpClient {
    // 先声明 connect：Drop 时先关 connect 再关 session。
    connect: Option<HttpHandle>,
    session: Option<HttpHandle>,
    host: String,
    user_agent: String,
    referer: String,
    /// 日志 tag（qq / netease / …）。
    tag: &'static str,
}

impl HttpClient {
    pub(crate) fn new(tag: &'static str, user_agent: &str, referer: &str) -> Self {
        Self {
            connect: None,
            session: None,
            host: String::new(),
            user_agent: user_agent.to_string(),
            referer: referer.to_string(),
            tag,
        }
    }

    fn close(&mut self) {
        self.connect = None;
        self.session = None;
        self.host.clear();
    }

    /// HTTPS GET；返回 body（已解压）。
    pub(crate) fn get(&mut self, host: &str, path: &str, timeout_ms: u64) -> Result<Vec<u8>, HttpErr> {
        self.request(host, "GET", path, None, None, timeout_ms)
    }

    /// HTTPS POST（`content_type` 如 `application/json` / `application/x-www-form-urlencoded`）。
    pub(crate) fn post(
        &mut self,
        host: &str,
        path: &str,
        content_type: &str,
        body: &[u8],
        timeout_ms: u64,
    ) -> Result<Vec<u8>, HttpErr> {
        self.request(host, "POST", path, Some(content_type), Some(body), timeout_ms)
    }

    fn request(
        &mut self,
        host: &str,
        method: &str,
        path: &str,
        content_type: Option<&str>,
        body: Option<&[u8]>,
        timeout_ms: u64,
    ) -> Result<Vec<u8>, HttpErr> {
        let t = timeout_ms.clamp(800, K_MAX_REQUEST_MS);
        let started = Instant::now();
        let res = self.try_request(host, method, path, content_type, body, t);
        let elapsed = started.elapsed().as_millis() as u64;
        match &res {
            Ok(b) => crate::logline!(
                "lyrics http tag={} method={} host={} path='{}' status=200 bytes={} elapsed_ms={}",
                self.tag,
                method,
                host,
                path,
                b.len(),
                elapsed
            ),
            Err(e) => {
                crate::logline!(
                    "lyrics http tag={} method={} host={} path='{}' status=error reason='{}' bytes=0 elapsed_ms={}",
                    self.tag,
                    method,
                    host,
                    path,
                    e.reason(),
                    elapsed
                );
                // 失败后连接状态不可信：下次重新握手。
                self.close();
            }
        }
        res
    }

    fn try_request(
        &mut self,
        host: &str,
        method: &str,
        path: &str,
        content_type: Option<&str>,
        body: Option<&[u8]>,
        timeout_ms: u64,
    ) -> Result<Vec<u8>, HttpErr> {
        let deadline = Instant::now() + std::time::Duration::from_millis(timeout_ms);
        let reuse = self.connect.is_some() && self.host == host;
        let timeout_i = timeout_ms as i32;
        // 分阶段超时收紧：DNS/建连各自封顶（慢网下 4~6s 的请求能被及时判失败、留预算重试）。
        let resolve = timeout_i.min(800);
        let connect_to = timeout_i.min(1_200);
        unsafe {
            if self.session.is_none() {
                let agent = wide(&self.user_agent);
                let session = HttpHandle::new(WinHttpOpen(
                    PCWSTR::from_raw(agent.as_ptr()),
                    WINHTTP_ACCESS_TYPE_NO_PROXY,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    0,
                ))
                .ok_or_else(|| last_err("WinHttpOpen"))?;
                self.session = Some(session);
            }
            let session_ptr = self.session.as_ref().expect("session 刚创建").0;
            WinHttpSetTimeouts(session_ptr, resolve, connect_to, timeout_i, timeout_i)
                .map_err(|_| last_err("WinHttpSetTimeouts"))?;

            if !reuse {
                self.connect = None;
                self.host = host.to_string();
                let host_w = wide(host);
                let conn = HttpHandle::new(WinHttpConnect(
                    session_ptr,
                    PCWSTR::from_raw(host_w.as_ptr()),
                    443,
                    0,
                ))
                .ok_or_else(|| last_err("WinHttpConnect"))?;
                self.connect = Some(conn);
            }
            let conn_ptr = self.connect.as_ref().expect("connect 刚创建").0;

            let verb = wide(method);
            let object = wide(path);
            let req = HttpHandle::new(WinHttpOpenRequest(
                conn_ptr,
                PCWSTR::from_raw(verb.as_ptr()),
                PCWSTR::from_raw(object.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                WINHTTP_FLAG_SECURE,
            ))
            .ok_or_else(|| last_err("WinHttpOpenRequest"))?;

            let decomp_flags: u32 =
                WINHTTP_DECOMPRESSION_FLAG_GZIP | WINHTTP_DECOMPRESSION_FLAG_DEFLATE;
            let decomp_ok = WinHttpSetOption(
                Some(req.0 as *const c_void),
                WINHTTP_OPTION_DECOMPRESSION,
                Some(&decomp_flags.to_le_bytes()),
            )
            .is_ok();
            let enc_hdr = if decomp_ok { "Accept-Encoding: gzip, deflate\r\n" } else { "" };
            let ct_hdr = match content_type {
                Some(ct) => format!("Content-Type: {ct}\r\n"),
                None => String::new(),
            };
            let headers: Vec<u16> = format!(
                "User-Agent: {}\r\nReferer: {}\r\nAccept: application/json, text/plain, */*\r\n{enc_hdr}{ct_hdr}",
                self.user_agent, self.referer
            )
            .encode_utf16()
            .collect();
            WinHttpAddRequestHeaders(req.0, &headers, WINHTTP_ADDREQ_FLAG_ADD)
                .map_err(|_| last_err("WinHttpAddRequestHeaders"))?;

            let send = match body {
                Some(b) => WinHttpSendRequest(
                    req.0,
                    None,
                    Some(b.as_ptr() as *const c_void),
                    b.len() as u32,
                    b.len() as u32,
                    0,
                ),
                None => WinHttpSendRequest(req.0, None, None, 0, 0, 0),
            };
            send.map_err(|_| last_err("WinHttpSendRequest"))?;
            WinHttpReceiveResponse(req.0, std::ptr::null_mut())
                .map_err(|_| last_err("WinHttpReceiveResponse"))?;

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
            .map_err(|_| last_err("WinHttpQueryHeaders"))?;

            let mut out: Vec<u8> = Vec::new();
            let mut buf = [0u8; 16 * 1024];
            loop {
                if Instant::now() >= deadline {
                    return Err(HttpErr::Timeout);
                }
                let mut avail: u32 = 0;
                WinHttpQueryDataAvailable(req.0, &mut avail)
                    .map_err(|_| last_err("WinHttpQueryDataAvailable"))?;
                if avail == 0 {
                    break;
                }
                let want = avail.min(buf.len() as u32);
                let mut read: u32 = 0;
                WinHttpReadData(req.0, buf.as_mut_ptr() as *mut c_void, want, &mut read)
                    .map_err(|_| last_err("WinHttpReadData"))?;
                if read == 0 {
                    break;
                }
                out.extend_from_slice(&buf[..read as usize]);
                if out.len() > K_MAX_BODY_BYTES {
                    return Err(HttpErr::TooLarge);
                }
            }
            if status != 200 {
                return Err(HttpErr::Status(status as u16));
            }
            if out.is_empty() {
                return Err(HttpErr::Network("empty-body".to_string()));
            }
            Ok(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_err_reasons_are_readable() {
        assert_eq!(HttpErr::Timeout.reason(), "timeout");
        assert_eq!(HttpErr::Status(403).reason(), "http-403");
        assert_eq!(HttpErr::TooLarge.reason(), "body-too-large");
        assert!(HttpErr::Network("WinHttpSendRequest err=12002".into()).reason().contains("network:"));
    }
}
