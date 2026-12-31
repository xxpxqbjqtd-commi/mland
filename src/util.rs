//! 日志与计时小工具：日志写 exe 旁边的 mland.log（只追加，不抛异常）。
//!
//! 日志轮转（v0.3.1）：单文件上限 5 MB，保留 3 个历史 `mland.log.1/.2/.3`。
//! 启动时检查一次；运行中不逐条 stat，而是每写 512 条或每 60 秒检查一次。
//! 轮转失败只记一行 `log rotate failed: ...`，绝不影响主流程、不 panic。
//!
//! 轮转命名/移位规则全部由纯函数 [`rotate_paths`] / [`rotate_plan`] 决定（可单测），
//! 文件操作只在 [`rotate_if_over`] 里做。

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();

/// 单文件上限：5 MB。
const LOG_MAX_BYTES: u64 = 5 * 1024 * 1024;
/// 保留的历史文件个数：`mland.log.1` / `.2` / `.3`。
const LOG_KEEP: usize = 3;
/// 每写这么多条日志检查一次文件大小（避免每条都 stat）。
const LOG_CHECK_EVERY: u64 = 512;
/// 或者距离上次检查超过这么多毫秒也检查一次。
const LOG_CHECK_INTERVAL_MS: u64 = 60_000;

/// 已写日志条数（只增），用于「每 N 条检查一次」。
static LOG_WRITES: AtomicU64 = AtomicU64::new(0);
/// 上次检查大小时的 `tick64()` 毫秒值，用于「每 60 秒检查一次」。
static LOG_LAST_CHECK: AtomicU64 = AtomicU64::new(0);
/// 同一时刻只让一个线程做轮转，避免并发 rename。
static LOG_ROTATE_LOCK: Mutex<()> = Mutex::new(());

/// 在 main 开头调用一次：日志固定落在 exe 所在目录。
pub fn init_log(exe_dir: &Path) {
    let _ = LOG_PATH.set(exe_dir.join("mland.log"));
    // 记下"刚检查过"的时间点，让下面这条 mode 行不触发运行中的周期检查。
    LOG_LAST_CHECK.store(tick64(), Ordering::Relaxed);
    // 明确写出追加模式：每次启动都追加，历史日志（含迁移行）不会被清空。
    log("log mode=append file=mland.log (OpenOptions append=true)");
    // 启动时检查一次：旧版本永不轮转，历史文件可能已经很大。
    check_rotate(true);
}

/// 当前日志文件绝对路径（`init_log` 之后可用；未初始化时 None）。
///
/// v0.8.2「导出日志」用它定位 `mland.log` 系列（与写日志同一来源，避免两处各算 exe 目录）。
pub fn log_path() -> Option<PathBuf> {
    LOG_PATH.get().cloned()
}

pub fn log(msg: &str) {
    let Some(path) = LOG_PATH.get() else { return };
    // 先看是否该轮转，再写：轮转后这条日志落进新的 mland.log。
    check_rotate(false);
    write_line(path, msg);
}

/// 追加一行带本地时间戳的日志；任何 IO 错误都吞掉（日志不能拖垮主流程）。
fn write_line(path: &Path, msg: &str) {
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    let line = format!(
        "{:02}:{:02}:{:02}.{:03} {}\r\n",
        st.wHour, st.wMinute, st.wSecond, st.wMilliseconds, msg
    );
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

// ---------------------------------------------------------------- 轮转：检查时机

/// 是否到了检查大小的时机（纯函数，可单测）。
fn check_due(writes: u64, elapsed_ms: u64, force: bool) -> bool {
    force || writes % LOG_CHECK_EVERY == 0 || elapsed_ms >= LOG_CHECK_INTERVAL_MS
}

/// 运行中的周期检查 + 启动时的强制检查。`force=true` 时无条件检查（启动一次）。
fn check_rotate(force: bool) {
    let Some(path) = LOG_PATH.get() else { return };
    let writes = LOG_WRITES.fetch_add(1, Ordering::Relaxed) + 1;
    let now = tick64();
    if !check_due(
        writes,
        now.saturating_sub(LOG_LAST_CHECK.load(Ordering::Relaxed)),
        force,
    ) {
        return;
    }
    // 多个线程可能同时判定"该查了"：只让一个真的去 stat/rename（这里只是抢锁，不阻塞写）。
    let _guard = match LOG_ROTATE_LOCK.lock() {
        Ok(g) => g,
        // 锁被 poison 也继续：轮转路径绝不 panic。
        Err(poisoned) => poisoned.into_inner(),
    };
    // 抢到锁后复核：别的线程可能刚在本 tick 或之后检查过，不重复 stat。
    if !force && now <= LOG_LAST_CHECK.load(Ordering::Relaxed) {
        return;
    }
    LOG_LAST_CHECK.store(now, Ordering::Relaxed);

    match rotate_if_over(path, LOG_MAX_BYTES, LOG_KEEP) {
        Ok(Some(size)) => write_line(path, &rotate_ok_msg(size, LOG_KEEP, LOG_MAX_BYTES)),
        Ok(None) => {}
        Err(e) => write_line(path, &format!("log rotate failed: {e}")),
    }
}

// ---------------------------------------------------------------- 轮转：纯逻辑（可单测）

/// 是否该轮转：严格超过上限才轮转（等于上限不轮转，下一次写自然就超了）。
fn should_rotate(size: u64, max_bytes: u64) -> bool {
    size > max_bytes
}

/// `mland.log` → `mland.log.N`（纯函数，不碰文件系统）。
fn backup_path(log: &Path, n: usize) -> PathBuf {
    let mut name = log.as_os_str().to_os_string();
    name.push(format!(".{n}"));
    PathBuf::from(name)
}

/// 轮转后各历史文件应占用的路径，从旧到新：keep=3 → `[.3, .2, .1]`。
fn rotate_paths(log: &Path, keep: usize) -> Vec<PathBuf> {
    (1..=keep).rev().map(|n| backup_path(log, n)).collect()
}

/// 轮转要做的一次性操作（纯逻辑，可单测）。
#[derive(Debug, Clone, PartialEq, Eq)]
enum RotateOp {
    /// 删除最老的一档（不回滚、失败可容忍）。
    Remove(PathBuf),
    /// 把 `from` 改名成 `to`；源不存在（历史档位还没生成）时跳过。
    Rename { from: PathBuf, to: PathBuf },
}

/// keep=3 时的移位计划：删 .3 → .2→.3 → .1→.2 → 当前→.1。
fn rotate_plan(log: &Path, keep: usize) -> Vec<RotateOp> {
    let mut ops = Vec::new();
    if keep == 0 {
        return ops;
    }
    let slots = rotate_paths(log, keep); // [.3, .2, .1]
    // 最老的一档直接丢弃，让 .2→.3 不会因目标已存在而失败。
    ops.push(RotateOp::Remove(slots[0].clone()));
    for pair in slots.windows(2) {
        // pair = [更老, 更新]，例如 [.3, .2] → .2 改名成 .3
        ops.push(RotateOp::Rename {
            from: pair[1].clone(),
            to: pair[0].clone(),
        });
    }
    ops.push(RotateOp::Rename {
        from: log.to_path_buf(),
        to: slots[keep - 1].clone(),
    });
    ops
}

/// 轮转成功那行日志（纯函数，格式固定可单测）。
fn rotate_ok_msg(size: u64, keep: usize, max_bytes: u64) -> String {
    format!(
        "log rotate size={} -> mland.log.1 keep={} max={}MB",
        size,
        keep,
        max_bytes / (1024 * 1024)
    )
}

// ---------------------------------------------------------------- 轮转：文件操作

/// 超过上限就执行轮转；返回被轮转文件的大小（字节）。未超限返回 `Ok(None)`。
///
/// 失败时原样返回错误，由调用方记 `log rotate failed: ...` 后继续用当前文件。
fn rotate_if_over(log: &Path, max_bytes: u64, keep: usize) -> std::io::Result<Option<u64>> {
    if keep == 0 {
        return Ok(None);
    }
    let size = match std::fs::metadata(log) {
        Ok(m) => m.len(),
        // 文件还不存在：没有可轮转的内容。
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !should_rotate(size, max_bytes) {
        return Ok(None);
    }
    for op in rotate_plan(log, keep) {
        match op {
            RotateOp::Remove(p) => match std::fs::remove_file(&p) {
                Ok(()) => {}
                // 最老一档本来就不存在：正常情况。
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            },
            RotateOp::Rename { from, to } => match std::fs::rename(&from, &to) {
                Ok(()) => {}
                // 历史档位还没生成到这一档：跳过，不算失败。
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            },
        }
    }
    Ok(Some(size))
}

/// logline!("x={}", 1) —— 等价 C++ 版的 Log(snprintf(...))。
#[macro_export]
macro_rules! logline {
    ($($t:tt)*) => {
        $crate::util::log(&format!($($t)*))
    };
}

pub fn qpc() -> i64 {
    let mut v = 0i64;
    unsafe {
        let _ = windows::Win32::System::Performance::QueryPerformanceCounter(&mut v);
    }
    v
}

pub fn qpc_freq() -> i64 {
    let mut v = 0i64;
    unsafe {
        let _ = windows::Win32::System::Performance::QueryPerformanceFrequency(&mut v);
    }
    v
}

pub fn tick64() -> u64 {
    unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }
}

// ---------------------------------------------------------------- 时钟 / 电池（文字层用）

use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

/// 本地时间 HH:mm（每分钟变一次）。
pub fn clock_hhmm() -> String {
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:02}:{:02}", st.wHour, st.wMinute)
}

/// 电量文字：有电池显示百分比；台式机无电池显示「电源」。
pub fn battery_text() -> String {
    let mut st = unsafe { std::mem::zeroed::<SYSTEM_POWER_STATUS>() };
    if unsafe { GetSystemPowerStatus(&mut st) }.is_err() {
        return "电源".to_string();
    }
    // BatteryFlag = 128 (NoSystemBattery) / BatteryLifePercent = 255 (Unknown) → 无电池
    if st.BatteryFlag == 128 || st.BatteryLifePercent == 255 {
        return "电源".to_string();
    }
    format!("{}%", st.BatteryLifePercent)
}

// ---------------------------------------------------------------- 单测：轮转逻辑

#[cfg(test)]
mod rotate_tests {
    use super::*;

    /// 每个用例独立临时目录，避免并行测试互相干扰。
    fn temp_case(tag: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!("mland-log-rotate-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        dir
    }

    fn write_fill(path: &Path, len: usize) {
        std::fs::write(path, vec![b'A'; len]).expect("写测试文件");
    }

    fn fs_len(path: &Path) -> u64 {
        std::fs::metadata(path)
            .unwrap_or_else(|e| panic!("{} 应存在: {e}", path.display()))
            .len()
    }

    #[test]
    fn should_rotate_only_when_exceeding_limit() {
        assert!(!should_rotate(0, LOG_MAX_BYTES));
        assert!(!should_rotate(1000, 1024));
        // 恰好等于上限：不轮转（下一次 append 自然就超了）。
        assert!(!should_rotate(1024, 1024));
        // 超 1 字节：轮转。
        assert!(should_rotate(1025, 1024));
    }

    #[test]
    fn rotate_paths_name_mland_log_n_from_old_to_new() {
        let log = Path::new(r"D:\somewhere\mland.log");
        assert_eq!(
            rotate_paths(log, 3),
            vec![
                PathBuf::from(r"D:\somewhere\mland.log.3"),
                PathBuf::from(r"D:\somewhere\mland.log.2"),
                PathBuf::from(r"D:\somewhere\mland.log.1"),
            ]
        );
        assert!(rotate_paths(log, 0).is_empty());
    }

    #[test]
    fn rotate_plan_shifts_existing_history() {
        let log = PathBuf::from(r"D:\x\mland.log");
        assert_eq!(
            rotate_plan(&log, 3),
            vec![
                RotateOp::Remove(PathBuf::from(r"D:\x\mland.log.3")),
                RotateOp::Rename {
                    from: PathBuf::from(r"D:\x\mland.log.2"),
                    to: PathBuf::from(r"D:\x\mland.log.3"),
                },
                RotateOp::Rename {
                    from: PathBuf::from(r"D:\x\mland.log.1"),
                    to: PathBuf::from(r"D:\x\mland.log.2"),
                },
                RotateOp::Rename {
                    from: log.clone(),
                    to: PathBuf::from(r"D:\x\mland.log.1"),
                },
            ]
        );
        // keep=1 时只剩 当前→.1。
        assert_eq!(
            rotate_plan(&log, 1),
            vec![
                RotateOp::Remove(PathBuf::from(r"D:\x\mland.log.1")),
                RotateOp::Rename {
                    from: log.clone(),
                    to: PathBuf::from(r"D:\x\mland.log.1"),
                },
            ]
        );
    }

    #[test]
    fn check_due_every_512_writes() {
        assert!(!check_due(1, 0, false));
        assert!(!check_due(511, 0, false));
        assert!(check_due(512, 0, false));
        assert!(!check_due(513, 0, false));
        assert!(check_due(1024, 0, false));
    }

    #[test]
    fn check_due_every_60s_or_forced() {
        assert!(!check_due(1, LOG_CHECK_INTERVAL_MS - 1, false));
        assert!(check_due(1, LOG_CHECK_INTERVAL_MS, false));
        // 启动时强制检查一次。
        assert!(check_due(1, 0, true));
    }

    #[test]
    fn rotate_msg_format_is_stable() {
        assert_eq!(
            rotate_ok_msg(6_000_000, 3, LOG_MAX_BYTES),
            "log rotate size=6000000 -> mland.log.1 keep=3 max=5MB"
        );
    }

    #[test]
    fn no_rotate_below_limit_keeps_file() {
        let dir = temp_case("below");
        let log = dir.join("mland.log");
        write_fill(&log, 1000);
        assert_eq!(rotate_if_over(&log, 4096, 3).unwrap(), None);
        assert_eq!(fs_len(&log), 1000);
        assert!(!dir.join("mland.log.1").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_rotate_when_log_missing() {
        let dir = temp_case("missing");
        let log = dir.join("mland.log");
        assert_eq!(rotate_if_over(&log, 4096, 3).unwrap(), None);
        assert!(!log.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotate_once_above_limit() {
        let dir = temp_case("once");
        let log = dir.join("mland.log");
        write_fill(&log, 5000);
        assert_eq!(rotate_if_over(&log, 4096, 3).unwrap(), Some(5000));
        assert_eq!(fs_len(&dir.join("mland.log.1")), 5000);
        // 当前文件已被改名移走，下一次 append 会重建。
        assert!(!log.exists());
        assert!(!dir.join("mland.log.2").exists());
        assert!(!dir.join("mland.log.3").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotate_shift_with_all_history_present() {
        let dir = temp_case("shift");
        let log = dir.join("mland.log");
        write_fill(&log, 5000); // 当前
        write_fill(&dir.join("mland.log.1"), 111);
        write_fill(&dir.join("mland.log.2"), 222);
        write_fill(&dir.join("mland.log.3"), 333); // 最老：应被删除
        assert_eq!(rotate_if_over(&log, 4096, 3).unwrap(), Some(5000));
        // .1=旧当前，.2=旧.1，.3=旧.2，旧.3 消失。
        assert_eq!(fs_len(&dir.join("mland.log.1")), 5000);
        assert_eq!(fs_len(&dir.join("mland.log.2")), 111);
        assert_eq!(fs_len(&dir.join("mland.log.3")), 222);
        assert!(!dir.join("mland.log.4").exists());
        assert!(!log.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotate_keeps_only_three_history_files() {
        let dir = temp_case("keep3");
        let log = dir.join("mland.log");
        // 模拟长期运行：连续轮转 5 次，历史文件始终最多 3 个。
        for round in 0..5 {
            write_fill(&log, 5000);
            assert_eq!(rotate_if_over(&log, 4096, 3).unwrap(), Some(5000));
            let history = std::fs::read_dir(&dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_name().to_string_lossy().starts_with("mland.log."))
                .count();
            assert_eq!(history, std::cmp::min(round + 1, 3), "第 {round} 轮历史文件数");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
