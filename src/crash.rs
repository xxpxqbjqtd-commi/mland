//! panic 捕获 + 崩溃日志（v0.7.0）。
//!
//! 目标：panic 时进程不再「无声消失」——退出前把**完整信息**追加到
//! `%APPDATA%\MLand\crash.log`（回退链复用 [`crate::config::app_dirs`]），
//! 同时往普通日志 `mland.log` 写一行摘要。
//!
//! 设计要点（全部为「崩溃路径不二次崩溃」服务）：
//! - [`install`] 在 `main` 最早期调用一次；只做一次 `set_hook`。
//! - hook 内只做字符串拼装 + `OpenOptions::append` + `write_all`，**所有 IO 错误一律丢弃**；
//!   不 `unwrap`、不 `expect`、不递归打日志。
//! - 防重入：`IN_HOOK` 原子标记；格式化过程中若再 panic，直接交给原 hook（不重复写文件）。
//! - 写完后调用原 hook（保留 debug 构建下 stderr 的默认 panic 输出），不改变进程退出语义：
//!   debug 走 unwind（11100 之外由 std 退出 101），release 是 `panic=abort`（hook 后 abort）。
//! - 轮转：`crash.log` 严格超过 1 MB → `crash.log.1`（只保留 1 个历史档）。
//!   轮转计划/阈值是纯函数，可单测；文件操作只在 [`append_record`] 内部做。
//!
//! 记录格式（稳定、可 grep；每个 panic 一个以 `====` 开头的块）：
//! ```text
//! ==== 2026-12-12 16:40:12.345 pid=47908 version=0.6.17 thread=main
//! panic at src/main.rs:123:45
//! message: test-panic: boom
//! backtrace:
//!    0: ...
//! ```

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Once;

/// 崩溃日志单文件上限：1 MB（超过就轮转）。
pub const K_CRASH_MAX_BYTES: u64 = 1024 * 1024;
/// 历史档个数：`crash.log.1`（只留 1 个，1 MB × 2）。
pub const K_CRASH_KEEP: usize = 1;
/// 普通日志（mland.log）摘要行的消息截断长度，避免超长 panic 消息刷屏。
const K_LOG_MSG_MAX: usize = 400;

static INSTALLED: Once = Once::new();
/// hook 重入防护：写文件/格式化期间再次 panic 时不再递归记录。
static IN_HOOK: AtomicBool = AtomicBool::new(false);

// ---------------------------------------------------------------- 安装

/// 在 `main` 最早期调用一次：安装 panic hook（幂等）。
///
/// 若此前已有 hook（例如测试框架），会被 `take_hook` 取出并在记录后继续调用；
/// 因此本函数只负责「附加」崩溃日志，不吞掉既有 panic 输出。
pub fn install() {
    INSTALLED.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            // 防重入：只有第一个进入的 panic 记录；嵌套 panic 直接走原 hook。
            if !IN_HOOK.swap(true, Ordering::SeqCst) {
                record(info);
                IN_HOOK.store(false, Ordering::SeqCst);
            }
            prev(info);
        }));
    });
}

// ---------------------------------------------------------------- 记录

/// panic hook 主路径：拼装记录 → 轮转 → 追加写 crash.log → 普通日志一行。
fn record(info: &std::panic::PanicHookInfo<'_>) {
    let message = panic_message(info);
    let location = info
        .location()
        .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
        .unwrap_or_else(|| "<unknown>".to_string());
    let thread = std::thread::current()
        .name()
        .unwrap_or("<unnamed>")
        .to_string();
    let st = local_now();
    let ts = format_system_time(&st);
    // 只有 debug 构建抓 backtrace（release 没有符号，抓了也没用且要多花时间）。
    let backtrace = if cfg!(debug_assertions) {
        Some(format!("{}", std::backtrace::Backtrace::force_capture()))
    } else {
        None
    };
    let record = format_record(
        &ts,
        std::process::id(),
        env!("CARGO_PKG_VERSION"),
        &thread,
        &location,
        &message,
        backtrace.as_deref(),
    );
    let path = append_record(&record);
    // 普通日志一行（日志已初始化才生效；未初始化时 util::log 自己 no-op）。
    match path {
        Some(p) => crate::logline!(
            "crash panic thread={} location={} msg={} file={}",
            thread,
            location,
            truncate_log_msg(&message),
            p.display()
        ),
        None => crate::logline!(
            "crash panic thread={} location={} msg={} file=<write failed>",
            thread,
            location,
            truncate_log_msg(&message)
        ),
    }
}

fn panic_message(info: &std::panic::PanicHookInfo<'_>) -> String {
    let payload = info.payload();
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "<non-string panic payload>".to_string()
    }
}

/// 普通日志摘要用的消息截断（按字符，不切坏 UTF-8）。
fn truncate_log_msg(msg: &str) -> String {
    if msg.chars().count() <= K_LOG_MSG_MAX {
        return msg.replace('\n', "\\n").replace('\r', "");
    }
    let mut out: String = msg.chars().take(K_LOG_MSG_MAX).collect();
    out.push_str("...");
    out.replace('\n', "\\n").replace('\r', "")
}

/// 纯函数：一条 panic 记录的完整文本（可单测，不碰文件系统）。
pub fn format_record(
    ts: &str,
    pid: u32,
    version: &str,
    thread: &str,
    location: &str,
    message: &str,
    backtrace: Option<&str>,
) -> String {
    let mut out = String::with_capacity(512 + message.len());
    out.push_str(&format!(
        "==== {} pid={} version={} thread={}\n",
        ts, pid, version, thread
    ));
    out.push_str(&format!("panic at {}\n", location));
    out.push_str(&format!("message: {}\n", message));
    match backtrace {
        Some(bt) => {
            out.push_str("backtrace:\n");
            out.push_str(bt.trim_end_matches(['\r', '\n']));
            out.push('\n');
        }
        None => out.push_str("backtrace: <disabled in release build>\n"),
    }
    out
}

// ---------------------------------------------------------------- 时间

fn local_now() -> windows::Win32::Foundation::SYSTEMTIME {
    unsafe { windows::Win32::System::SystemInformation::GetLocalTime() }
}

/// 纯函数：SYSTEMTIME → `YYYY-MM-DD HH:MM:SS.mmm`（本地时间，与 mland.log 时区一致）。
pub fn format_system_time(st: &windows::Win32::Foundation::SYSTEMTIME) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    )
}

// ---------------------------------------------------------------- 轮转（纯逻辑 + 文件操作）

/// 是否该轮转：**严格超过**上限才轮转（等于上限不轮转，下一次写自然就超了）。
pub fn should_rotate(size: u64) -> bool {
    size > K_CRASH_MAX_BYTES
}

/// 历史档路径：`crash.log` → `crash.log.1`。
pub fn backup_path(log: &Path) -> PathBuf {
    let mut name = log.as_os_str().to_os_string();
    name.push(".1");
    PathBuf::from(name)
}

/// 超过上限就执行轮转（删除旧历史 → 当前改名成 .1）；返回被轮转文件的大小。
/// 失败只返回错误，由调用方忽略（崩溃路径继续写当前文件）。
fn rotate_if_over(log: &Path) -> std::io::Result<Option<u64>> {
    if K_CRASH_KEEP == 0 {
        return Ok(None);
    }
    let size = match std::fs::metadata(log) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !should_rotate(size) {
        return Ok(None);
    }
    let backup = backup_path(log);
    match std::fs::remove_file(&backup) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    std::fs::rename(log, &backup)?;
    Ok(Some(size))
}

/// 追加一条记录；依次尝试 `app_dirs()` 回退链，第一个成功写入的目录返回其路径。
/// 全部失败返回 None（绝不 panic）。
fn append_record(record: &str) -> Option<PathBuf> {
    for dir in crate::config::app_dirs() {
        let path = dir.join("crash.log");
        let attempt = (|| -> std::io::Result<()> {
            std::fs::create_dir_all(&dir)?;
            // 轮转失败不影响本次写入（继续往现有文件追加）。
            let _ = rotate_if_over(&path);
            let mut f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)?;
            f.write_all(record.as_bytes())?;
            Ok(())
        })();
        if attempt.is_ok() {
            return Some(path);
        }
    }
    None
}

// ---------------------------------------------------------------- 受控自我重启（R1-b）防抖标记

/// 设备丢失自我重启的防抖窗口（10 分钟）：窗口内只允许重启一次，防止驱动持续故障时无限重启。
pub const K_GFX_RESTART_DEBOUNCE_MS: u64 = 10 * 60 * 1000;

/// `%APPDATA%\MLand\crash-recovery.json`：记录上次「设备丢失自我重启」的 unix ms。
pub fn recovery_marker_path() -> Option<PathBuf> {
    crate::config::app_dirs()
        .into_iter()
        .next()
        .map(|d| d.join("crash-recovery.json"))
}

/// 纯函数：防抖判定——`last_restart_ms == 0`（从未重启）或距上次 ≥ 窗口 才允许。
pub fn restart_allowed(now_ms: u64, last_restart_ms: u64, debounce_ms: u64) -> bool {
    last_restart_ms == 0 || now_ms.saturating_sub(last_restart_ms) >= debounce_ms
}

/// 读上次重启时间（文件缺失/损坏 → 0；任何 IO 错误都忽略）。
pub fn read_last_restart_ms(path: &Path) -> u64 {
    let Ok(text) = std::fs::read_to_string(path) else {
        return 0;
    };
    let needle = "\"last_restart_ms\"";
    let Some(idx) = text.find(needle) else { return 0 };
    let rest = &text[idx + needle.len()..];
    let Some(rest) = rest.trim_start().strip_prefix(':') else { return 0 };
    let rest = rest.trim_start();
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse::<u64>().unwrap_or(0)
}

/// 写上次重启时间（失败忽略——重启流程不因标记写不进去而中断）。
pub fn write_last_restart_ms(path: &Path, now_ms: u64) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let text = format!("{{\n  \"last_restart_ms\": {}\n}}\n", now_ms);
    let _ = std::fs::write(path, text);
}

// ---------------------------------------------------------------- 单测

#[cfg(test)]
mod crash_tests {
    use super::*;

    fn temp_case(tag: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!("mland-crash-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        dir
    }

    fn st(year: u16, month: u16, day: u16, h: u16, m: u16, s: u16, ms: u16) -> windows::Win32::Foundation::SYSTEMTIME {
        windows::Win32::Foundation::SYSTEMTIME {
            wYear: year,
            wMonth: month,
            wDay: day,
            wHour: h,
            wMinute: m,
            wSecond: s,
            wMilliseconds: ms,
            ..Default::default()
        }
    }

    #[test]
    fn format_record_contains_all_fields() {
        let rec = format_record(
            "2026-12-12 16:40:12.345",
            47908,
            "0.6.17",
            "main",
            "src/main.rs:123:45",
            "test-panic: boom",
            Some("   0: mland\n   1: std::panicking\n"),
        );
        assert!(rec.starts_with("==== 2026-12-12 16:40:12.345 pid=47908 version=0.6.17 thread=main\n"));
        assert!(rec.contains("panic at src/main.rs:123:45\n"));
        assert!(rec.contains("message: test-panic: boom\n"));
        assert!(rec.contains("backtrace:\n   0: mland\n   1: std::panicking\n"));
        // 记录必须以换行结尾，方便追加多条不粘连。
        assert!(rec.ends_with('\n'));
    }

    #[test]
    fn format_record_without_backtrace_is_explicit() {
        let rec = format_record("t", 1, "0.6.17", "worker", "x.rs:1:2", "msg", None);
        assert!(rec.contains("backtrace: <disabled in release build>"));
        assert!(!rec.contains("backtrace:\n"));
    }

    #[test]
    fn format_system_time_is_zero_padded() {
        assert_eq!(
            format_system_time(&st(2026, 12, 5, 3, 7, 9, 42)),
            "2026-12-05 03:07:09.042"
        );
        assert_eq!(
            format_system_time(&st(2026, 1, 1, 0, 0, 0, 0)),
            "2026-01-01 00:00:00.000"
        );
    }

    #[test]
    fn should_rotate_only_when_exceeding_limit() {
        assert!(!should_rotate(0));
        assert!(!should_rotate(K_CRASH_MAX_BYTES)); // 恰好 1 MB：不轮转
        assert!(should_rotate(K_CRASH_MAX_BYTES + 1));
    }

    #[test]
    fn backup_path_appends_dot_one() {
        assert_eq!(
            backup_path(Path::new(r"D:\x\crash.log")),
            PathBuf::from(r"D:\x\crash.log.1")
        );
    }

    #[test]
    fn rotate_moves_current_to_history() {
        let dir = temp_case("rotate");
        let log = dir.join("crash.log");
        std::fs::write(&log, vec![b'X'; (K_CRASH_MAX_BYTES + 10) as usize]).unwrap();
        let rotated = rotate_if_over(&log).unwrap();
        assert_eq!(rotated, Some(K_CRASH_MAX_BYTES + 10));
        assert!(!log.exists(), "当前文件已被改名");
        assert!(dir.join("crash.log.1").exists(), "历史档生成");
        // 再触发一次：旧历史档被新历史档替换（只保留 1 个）。
        std::fs::write(&log, vec![b'Y'; (K_CRASH_MAX_BYTES + 5) as usize]).unwrap();
        assert_eq!(rotate_if_over(&log).unwrap(), Some(K_CRASH_MAX_BYTES + 5));
        assert_eq!(std::fs::metadata(dir.join("crash.log.1")).unwrap().len(), K_CRASH_MAX_BYTES + 5);
        assert!(!dir.join("crash.log.2").exists(), "只保留 1 个历史档");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotate_skips_below_limit_and_missing_file() {
        let dir = temp_case("nolimit");
        let log = dir.join("crash.log");
        // 文件不存在：不报错、不生成。
        assert_eq!(rotate_if_over(&log).unwrap(), None);
        assert!(!log.exists());
        std::fs::write(&log, b"short").unwrap();
        assert_eq!(rotate_if_over(&log).unwrap(), None);
        assert_eq!(std::fs::metadata(&log).unwrap().len(), 5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn append_creates_dir_and_appends() {
        let dir = temp_case("append");
        let log = dir.join("crash.log");
        std::fs::write(&log, b"old\n").unwrap();
        // 直接测底层追加（绕过 app_dirs 回退链，保持测试与用户环境无关）。
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(&log).unwrap();
        f.write_all(b"new\n").unwrap();
        drop(f);
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "old\nnew\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn truncate_log_msg_handles_long_and_multiline() {
        assert_eq!(truncate_log_msg("a\nb"), "a\\nb");
        let long = "字".repeat(K_LOG_MSG_MAX + 10);
        let out = truncate_log_msg(&long);
        assert!(out.ends_with("..."));
        assert_eq!(out.chars().count(), K_LOG_MSG_MAX + 3);
        // 短消息不截断
        assert_eq!(truncate_log_msg("short"), "short");
    }

    /// R1-b：10 分钟内最多自我重启 1 次（防抖）。
    #[test]
    fn restart_debounce_allows_once_per_window() {
        assert!(restart_allowed(1_000, 0, K_GFX_RESTART_DEBOUNCE_MS), "从未重启 → 允许");
        assert!(!restart_allowed(1_000, 1_000, K_GFX_RESTART_DEBOUNCE_MS), "刚重启过 → 拒绝");
        assert!(
            !restart_allowed(1_000 + K_GFX_RESTART_DEBOUNCE_MS - 1, 1_000, K_GFX_RESTART_DEBOUNCE_MS),
            "窗口内 → 拒绝"
        );
        assert!(
            restart_allowed(1_000 + K_GFX_RESTART_DEBOUNCE_MS, 1_000, K_GFX_RESTART_DEBOUNCE_MS),
            "窗口到期 → 允许"
        );
    }

    #[test]
    fn recovery_marker_roundtrip_and_corrupt_fallback() {
        let dir = temp_case("marker");
        let path = dir.join("crash-recovery.json");
        assert_eq!(read_last_restart_ms(&path), 0, "文件不存在 → 0");
        write_last_restart_ms(&path, 1765500000123);
        assert_eq!(read_last_restart_ms(&path), 1_765_500_000_123);
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(read_last_restart_ms(&path), 0, "损坏 → 0（按从未重启处理）");
        std::fs::write(&path, "{\"last_restart_ms\": 42}").unwrap();
        assert_eq!(read_last_restart_ms(&path), 42);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
