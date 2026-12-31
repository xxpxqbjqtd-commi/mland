//! v0.8.2 用户需求：设置窗「导出日志」——把运行时日志、崩溃日志、设置与系统信息打成
//! 一个诊断包，并可选择直接打开导出目录。
//!
//! 文件来源（与现有模块保持同一口径）：
//! - **运行日志** `mland.log` / `.1` / `.2` / `.3`：`util::init_log` 固定写 **exe 所在目录**
//!   （5 MB 轮转 × 3 个历史档，见 `util.rs`）；测试钩子/未初始化时 `util::log_path()` 为 None。
//! - **崩溃日志** `crash.log` / `crash.log.1`：`crash.rs` 依次尝试 [`crate::config::app_dirs`]
//!   回退链（%APPDATA%\MLand → %LOCALAPPDATA%\MLand → exe\MLand），写第一个可写目录。
//! - `crash-recovery.json`（设备丢失自我重启防抖标记）、`wechat-a11y-recovery.json`（微信
//!   无障碍通道恢复标记）、`settings.json`（仅 UI 参数，不含账号/隐私数据）。
//!
//! 包内容：以上文件（**存在才拷**）+ 生成的 `system-info.txt`（系统环境/文件清单/崩溃说明）
//! + `README.txt`（每个文件是什么）。目标目录 = 用户选择的文件夹下
//! `MLand-logs-<yyyyMMdd-HHmmss>`（重名追加 `-2`/`-3`…）。
//!
//! 设计约束（与项目惯例一致）：
//! - **绝不 panic**：所有 IO/COM 失败都转成可读 `Err(String)`（UI 弹 MessageBox），或降级为
//!   包内说明（例如源文件全都不存在时仍生成 README/system-info 空壳）。
//! - 纯逻辑（文件名/去重/清单选择/system-info 文本/日期格式化）都是普通函数，单测覆盖；
//!   文件操作集中在 [`export_to`] / [`export_with`]。
//! - 文件夹选择框走 `IFileOpenDialog(FOS_PICKFOLDERS)`（`windows` crate 已有
//!   Win32_UI_Shell/Win32_System_Com feature，**不新增依赖/feature**）。

use std::ffi::c_void;
use std::path::{Path, PathBuf};

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{ERROR_SUCCESS, HWND, SYSTEMTIME};
use windows::Win32::Graphics::Gdi::{EnumDisplayDevicesW, DISPLAY_DEVICEW};
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};
use windows::Win32::System::SystemInformation::{
    GetLocalTime, GetSystemInfo, GlobalMemoryStatusEx, MEMORYSTATUSEX, SYSTEM_INFO,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_ICONERROR, MB_ICONQUESTION, MB_OK, MB_SETFOREGROUND, MB_YESNO, MESSAGEBOX_STYLE,
    SW_SHOWNORMAL,
};

use crate::file_pick::{message_box, pick_folder};

/// 导出子目录名前缀（`MLand-logs-<yyyyMMdd-HHmmss>`）。
const EXPORT_DIR_PREFIX: &str = "MLand-logs-";
/// 生成文件：系统信息（含文件清单 + 崩溃日志说明）。
pub const SYSTEM_INFO_FILE: &str = "system-info.txt";
/// 生成文件：包内文件说明。
pub const README_FILE: &str = "README.txt";

// ---------------------------------------------------------------- 导出清单（纯数据）

/// 文件类别（README/system-info 分组与说明用）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FileKind {
    RunLog,
    CrashLog,
    Recovery,
    Settings,
}

impl FileKind {
    fn label(self) -> &'static str {
        match self {
            FileKind::RunLog => "运行日志",
            FileKind::CrashLog => "崩溃日志",
            FileKind::Recovery => "恢复标记",
            FileKind::Settings => "设置",
        }
    }
}

/// 候选文件清单（**顺序即导出顺序**）：(文件名, 类别)。
///
/// 运行日志从 exe 目录取；其余按 [`crate::config::app_dirs`] 回退链取第一个存在的。
/// 存在才拷（不存在的只在 system-info 里标「不存在（未包含）」）。
const CANDIDATES: &[(&str, FileKind)] = &[
    ("mland.log", FileKind::RunLog),
    ("mland.log.1", FileKind::RunLog),
    ("mland.log.2", FileKind::RunLog),
    ("mland.log.3", FileKind::RunLog),
    ("crash.log", FileKind::CrashLog),
    ("crash.log.1", FileKind::CrashLog),
    ("crash-recovery.json", FileKind::Recovery),
    ("wechat-a11y-recovery.json", FileKind::Recovery),
    ("settings.json", FileKind::Settings),
];

/// 一个实际要拷贝的源文件（纯数据，便于单测）。
#[derive(Clone, Debug, PartialEq, Eq)]
struct ExportSource {
    /// 导出后的文件名（保持原名；重名候选已按回退链去重）。
    name: String,
    /// 源路径（绝对或相对均可）。
    path: PathBuf,
    kind: FileKind,
}

/// 文件清单行（system-info/README 用）：bytes=None 表示该候选文件不存在。
#[derive(Clone, Debug, PartialEq, Eq)]
struct FileRow {
    name: String,
    kind: FileKind,
    bytes: Option<u64>,
}

/// 纯函数：按「日志目录 + 配置目录回退链 + `exists` 判定」选出实际存在的候选文件。
///
/// - 运行日志：只在 `log_dir` 下找（util 日志固定写 exe 目录）；
/// - 崩溃/恢复/设置：按 `app_dirs` 顺序找第一个存在的（与 `crash.rs`/`config.rs` 一致）。
fn select_sources(
    log_dir: Option<&Path>,
    app_dirs: &[PathBuf],
    exists: &dyn Fn(&Path) -> bool,
) -> Vec<ExportSource> {
    let mut out: Vec<ExportSource> = Vec::new();
    for &(name, kind) in CANDIDATES {
        let found = match kind {
            FileKind::RunLog => log_dir.map(|dir| dir.join(name)).filter(|p| exists(p)),
            FileKind::CrashLog | FileKind::Recovery | FileKind::Settings => {
                app_dirs.iter().map(|dir| dir.join(name)).find(|p| exists(p))
            }
        };
        if let Some(path) = found {
            out.push(ExportSource { name: name.to_string(), path, kind });
        }
    }
    out
}

/// 纯函数：由候选清单 + 实际拷贝结果拼出文件清单行（缺的标 None）。
fn build_file_rows(copied: &[(String, u64)]) -> Vec<FileRow> {
    CANDIDATES
        .iter()
        .map(|&(name, kind)| FileRow {
            name: name.to_string(),
            kind,
            bytes: copied.iter().find(|(n, _)| n == name).map(|(_, b)| *b),
        })
        .collect()
}

// ---------------------------------------------------------------- 目录命名

/// 纯函数：导出子目录名（本地时间 `yyyyMMdd-HHmmss`）。
fn export_dir_name(st: &SYSTEMTIME) -> String {
    format!(
        "{}{:04}{:02}{:02}-{:02}{:02}{:02}",
        EXPORT_DIR_PREFIX, st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    )
}

/// 纯函数：同名目录去重（`base` 已存在则依次试 `base-2`、`base-3`…）。
///
/// 用「候选名是否存在」闭包注入，便于单测；真实调用传 `|name| parent.join(name).exists()`。
fn unique_dir_name(base: &str, exists: impl Fn(&str) -> bool) -> String {
    if !exists(base) {
        return base.to_string();
    }
    for suffix in 2..=9999u32 {
        let candidate = format!("{base}-{suffix}");
        if !exists(&candidate) {
            return candidate;
        }
    }
    format!("{base}-{}", std::process::id())
}

/// 在 `parent` 下创建唯一导出目录（`create_dir` 失败时返回可读错误）。
fn create_unique_export_dir(parent: &Path) -> Result<PathBuf, String> {
    let base = export_dir_name(&local_now());
    let name = unique_dir_name(&base, |n| parent.join(n).exists());
    let dir = parent.join(&name);
    std::fs::create_dir_all(&dir).map_err(|e| {
        crate::i18n::fill(
            crate::i18n::t(crate::i18n::K_ERR_LOGS_DIR_CREATE),
            &[&dir.display().to_string(), &e.to_string()],
        )
    })?;
    Ok(dir)
}

// ---------------------------------------------------------------- 纯文本：system-info / README

/// 导出时的系统环境快照（采集与渲染分离，便于单测渲染内容）。
#[derive(Clone, Debug, Default)]
struct SystemSnapshot {
    exported_at: String,
    timezone: String,
    version: &'static str,
    exe_path: String,
    exe_size: u64,
    /// exe 修改时间（UTC；用纯 Rust 的 SystemTime 计算，不依赖额外 Win32 feature）。
    exe_modified_utc: String,
    windows: String,
    cpu: String,
    cpu_logical: u32,
    memory_gb: f64,
    gpus: Vec<String>,
    displays: Vec<String>,
}

/// 字节数显示：`3222278 bytes (3.1 MB)`。
fn fmt_bytes(n: u64) -> String {
    format!("{} bytes ({:.1} MB)", n, n as f64 / (1024.0 * 1024.0))
}

/// 渲染 `system-info.txt`：系统环境 + 文件清单 + **崩溃日志说明**（用户需求：说明 panic 有
/// crash.log 记录、原生崩溃可能没有）。
fn render_system_info(snap: &SystemSnapshot, files: &[FileRow], failures: &[String]) -> String {
    let mut s = String::new();
    s.push_str("MLand 日志导出包 — 系统信息\n");
    s.push_str("========================================\n");
    s.push_str(&format!("导出时间: {}\n", snap.exported_at));
    s.push_str(&format!("时区: {}\n", snap.timezone));
    s.push_str(&format!("MLand 版本: {}\n", snap.version));

    s.push_str("\n[系统环境]\n");
    s.push_str(&format!("exe 路径: {}\n", snap.exe_path));
    s.push_str(&format!("exe 大小: {}\n", fmt_bytes(snap.exe_size)));
    s.push_str(&format!("exe 修改时间: {}\n", snap.exe_modified_utc));
    s.push_str(&format!("Windows: {}\n", snap.windows));
    s.push_str(&format!(
        "CPU: {}（{} 个逻辑处理器）\n",
        snap.cpu, snap.cpu_logical
    ));
    s.push_str(&format!("内存: {:.1} GB\n", snap.memory_gb));
    if snap.gpus.is_empty() {
        s.push_str("显卡: 未知\n");
    } else {
        s.push_str(&format!("显卡: {}\n", snap.gpus.join(" / ")));
    }
    s.push_str(&format!("显示器 ({}):\n", snap.displays.len()));
    if snap.displays.is_empty() {
        s.push_str("  （未枚举到显示器）\n");
    }
    for d in &snap.displays {
        s.push_str(&format!("  {d}\n"));
    }

    s.push_str("\n[文件清单]\n");
    for f in files {
        let status = match f.bytes {
            Some(bytes) => fmt_bytes(bytes),
            None => "不存在（未包含）".to_string(),
        };
        s.push_str(&format!("{:<26} {:<8} {}\n", f.name, f.kind.label(), status));
    }
    s.push_str(&format!("{:<26} {:<8} {}\n", SYSTEM_INFO_FILE, "生成", "本文件"));
    s.push_str(&format!("{:<26} {:<8} {}\n", README_FILE, "生成", "说明文件"));

    // 用户需求：system-info 里明确说明「崩溃数据记录情况」。
    s.push_str("\n[崩溃日志说明]\n");
    s.push_str(
        "- panic 崩溃：应用会把完整信息（时间 / 线程 / 位置 / 消息 / 堆栈）追加到 crash.log，\n  超过 1 MB 轮转并保留最近一份 crash.log.1。若本包内没有 crash.log，\n  说明应用自上次清理日志后没有再发生 panic。\n",
    );
    s.push_str(
        "- 原生崩溃（例如显卡驱动 / 系统级异常导致进程直接消失）可能不会产生 crash.log；\n  请打开 Windows 事件查看器（Windows 日志 → 应用程序），查看 Application Error /\n  Windows Error Reporting 记录，并把对应事件一起反馈。\n",
    );
    s.push_str(
        "- crash-recovery.json 记录上次「设备丢失自我重启」时间（重启防抖用）；\n  wechat-a11y-recovery.json 是微信无障碍通道的恢复标记。\n",
    );

    if !failures.is_empty() {
        s.push_str("\n[复制失败]\n");
        for f in failures {
            s.push_str(&format!("- {f}\n"));
        }
    }
    s
}

/// 渲染 `README.txt`：每个文件是什么 + 崩溃排查提示。
fn render_readme(snap: &SystemSnapshot, files: &[FileRow], failures: &[String]) -> String {
    let mut s = String::new();
    s.push_str("MLand 诊断日志包说明\n");
    s.push_str("========================================\n");
    s.push_str(&format!(
        "本文件夹由 MLand v{}「设置 → 系统 → 导出日志」生成。\n\n",
        snap.version
    ));
    s.push_str("文件说明：\n");
    s.push_str(
        "- mland.log / mland.log.1 / mland.log.2 / mland.log.3 —— 运行日志。\n  单文件 5 MB 轮转，编号越大越旧（.1 是最近一次轮转下来的历史），\n  记录启动、设置热生效、通知/媒体/抓屏等运行时事件。\n",
    );
    s.push_str(
        "- crash.log / crash.log.1 —— **panic 崩溃**记录（时间/线程/位置/消息/堆栈）。\n  超过 1 MB 轮转，只保留 1 份历史 crash.log.1。\n",
    );
    s.push_str(
        "- crash-recovery.json —— 上次「设备丢失自我重启」的时间戳（10 分钟防抖窗口用）。\n",
    );
    s.push_str(
        "- wechat-a11y-recovery.json —— 微信无障碍通道的恢复标记（存在才说明该通道近期被使用过）。\n",
    );
    s.push_str("- settings.json —— 用户设置（仅界面参数，不含账号/隐私数据，供复现问题用）。\n");
    s.push_str("- system-info.txt —— 导出时的系统环境（版本/Windows/CPU/内存/显卡/显示器/时区）与文件清单。\n");
    s.push_str("- README.txt —— 本说明。\n");

    s.push_str("\n崩溃排查提示：\n");
    s.push_str(
        "- **panic 崩溃**会写进 crash.log；如果本包没有 crash.log，说明应用自上次清理日志后没有发生 panic。\n",
    );
    s.push_str(
        "- 原生崩溃（显卡驱动 / 系统级异常等）可能不会留下 crash.log。请到\n  Windows 事件查看器（Windows 日志 → 应用程序）查看 Application Error /\n  Windows Error Reporting 事件，并记录事件时间与错误码。\n",
    );
    s.push_str(
        "- 反馈问题时请把整个文件夹压缩后发回（保留原始文件名与目录结构，便于对照）。\n",
    );

    s.push_str(&format!(
        "\n导出时存在 {} 个日志文件；本包共 {} 个文件（含本说明与 system-info.txt）。\n",
        files.iter().filter(|f| f.bytes.is_some()).count(),
        files.iter().filter(|f| f.bytes.is_some()).count() + 2
    ));
    if !failures.is_empty() {
        s.push_str("\n以下文件复制失败（详见 system-info.txt 的 [复制失败] 段）：\n");
        for f in failures {
            s.push_str(&format!("- {f}\n"));
        }
    }
    s
}

// ---------------------------------------------------------------- 导出主流程

/// 写 UTF-8（带 BOM）文本文件：Windows 记事本/部分编辑器按 BOM 识别中文更稳。
fn write_text_file(path: &Path, text: &str) -> Result<(), String> {
    let mut bytes = Vec::with_capacity(text.len() + 3);
    bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    bytes.extend_from_slice(text.as_bytes());
    std::fs::write(path, &bytes).map_err(|e| {
        crate::i18n::fill(
            crate::i18n::t(crate::i18n::K_ERR_LOGS_FILE_WRITE),
            &[&path.display().to_string(), &e.to_string()],
        )
    })
}

/// 目录内文件个数（非递归；失败返回 0，只用于提示/日志）。
pub fn count_files(dir: &Path) -> Result<usize, String> {
    let entries = std::fs::read_dir(dir).map_err(|e| {
        crate::i18n::fill(
            crate::i18n::t(crate::i18n::K_ERR_LOGS_DIR_READ),
            &[&dir.display().to_string(), &e.to_string()],
        )
    })?;
    let mut n = 0usize;
    for entry in entries.flatten() {
        if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            n += 1;
        }
    }
    Ok(n)
}

/// 采集当前真实源文件清单（存在才拷）。
fn collect_sources() -> Vec<ExportSource> {
    let log_dir = crate::util::log_path().and_then(|p| p.parent().map(|d| d.to_path_buf()));
    let app_dirs = crate::config::app_dirs();
    select_sources(log_dir.as_deref(), &app_dirs, &|p| p.is_file())
}

/// 导出主流程（可注入源清单/快照的版本，供单测；真实入口是 [`export_to`]）：
/// 建子目录 → 拷贝 → 生成 system-info.txt/README.txt → 返回导出目录。
fn export_with(
    parent: &Path,
    sources: Vec<ExportSource>,
    snapshot: SystemSnapshot,
) -> Result<PathBuf, String> {
    if parent.as_os_str().is_empty() {
        return Err(crate::i18n::t(crate::i18n::K_ERR_LOGS_DIR_EMPTY).to_string());
    }
    std::fs::create_dir_all(parent).map_err(|e| {
        crate::i18n::fill(
            crate::i18n::t(crate::i18n::K_ERR_LOGS_DIR_CREATE),
            &[&parent.display().to_string(), &e.to_string()],
        )
    })?;
    let dir = create_unique_export_dir(parent)?;

    let mut copied: Vec<(String, u64)> = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    for src in &sources {
        let dst = dir.join(&src.name);
        match std::fs::copy(&src.path, &dst) {
            Ok(bytes) => {
                crate::logline!(
                    "export logs copy {} <- {} bytes={}",
                    dst.display(),
                    src.path.display(),
                    bytes
                );
                copied.push((src.name.clone(), bytes));
            }
            Err(e) => {
                // 单个文件失败不中断整个导出：记进 system-info 的 [复制失败]，其余照常。
                let msg = format!("{}（源 {}）: {e}", src.name, src.path.display());
                crate::logline!("export logs copy failed: {msg}");
                failures.push(msg);
            }
        }
    }

    let rows = build_file_rows(&copied);
    let info = render_system_info(&snapshot, &rows, &failures);
    write_text_file(&dir.join(SYSTEM_INFO_FILE), &info)?;
    let readme = render_readme(&snapshot, &rows, &failures);
    write_text_file(&dir.join(README_FILE), &readme)?;

    let files = count_files(&dir).unwrap_or(0);
    crate::logline!(
        "export logs done dir={} files={} copied={} missing={} failed={}",
        dir.display(),
        files,
        copied.len(),
        rows.iter().filter(|r| r.bytes.is_none()).count(),
        failures.len()
    );
    Ok(dir)
}

/// 把日志包导出到 `parent` 下的新子目录；返回实际导出目录。
///
/// 失败（目录不可写等）返回可读错误；**源文件全部不存在时仍会生成** README/system-info 空壳
/// （说明包内没有日志），方便用户反馈「没有日志」的情况。
pub fn export_to(parent: &Path) -> Result<PathBuf, String> {
    export_with(parent, collect_sources(), SystemSnapshot::collect())
}

/// 导出日志（用户流程第一步）：弹文件夹选择框 → 导出。
///
/// `Ok(None)` = 用户在文件夹选择框点了取消（调用方只记日志、**不要弹错误**）。
pub fn export_logs(owner: Option<HWND>) -> Result<Option<PathBuf>, String> {
    match pick_folder(owner)? {
        Some(parent) => export_to(&parent).map(Some),
        None => Ok(None),
    }
}

/// 设置窗「导出日志」动作行的完整 UI 流程：选文件夹 → 导出 → MessageBox 询问是否打开文件夹。
///
/// - 取消选择框：只写日志 `export logs cancelled`，不弹错误；
/// - 成功：`MB_YESNO|MB_ICONQUESTION`「日志已导出到 … 文件数 N，是否打开文件夹？」→ 是则
///   `ShellExecuteW("open", explorer 路径)`；
/// - 失败：`MB_OK|MB_ICONERROR` 显示可读错误文本。
pub fn run_export_ui(owner: Option<HWND>) {
    use crate::i18n as t;
    match export_logs(owner) {
        Ok(None) => {
            crate::logline!("export logs cancelled");
        }
        Ok(Some(dir)) => {
            let files = count_files(&dir).unwrap_or(0);
            crate::logline!(
                "export logs ui done dir={} files={} ask_open_folder=1",
                dir.display(),
                files
            );
            let text = t::fill(
                t::t(t::K_MB_EXPORT_LOGS_OK),
                &[&dir.display().to_string(), &files.to_string()],
            );
            let style = MESSAGEBOX_STYLE(MB_YESNO.0 | MB_ICONQUESTION.0 | MB_SETFOREGROUND.0);
            if message_box(owner, &text, t::t(t::K_MB_EXPORT_LOGS_TITLE), style) == IDYES.0 {
                let opened = open_in_explorer(&dir);
                crate::logline!(
                    "export logs open folder dir={} opened={}",
                    dir.display(),
                    opened
                );
            } else {
                crate::logline!("export logs open folder declined dir={}", dir.display());
            }
        }
        Err(e) => {
            crate::logline!("export logs failed: {e}");
            let text = t::fill(t::t(t::K_MB_EXPORT_LOGS_FAIL), &[&e]);
            let style = MESSAGEBOX_STYLE(MB_OK.0 | MB_ICONERROR.0 | MB_SETFOREGROUND.0);
            let _ = message_box(owner, &text, t::t(t::K_MB_EXPORT_LOGS_FAIL_TITLE), style);
        }
    }
}

/// 在资源管理器中打开导出目录；失败只写日志（不影响已成功的导出）。
///
/// 主路径是需求指定的 `ShellExecuteW("open", <目录>)`。个别受限环境里 shell 会拒绝
/// 目录的 `open` 动词（返回 `SE_ERR_ACCESSDENIED=5`，例如进程完整性级别低于
/// explorer 时不能经 shell 启动 Medium IL 的 Explorer），此时**再兜底一次**
/// 直接 `CreateProcess explorer.exe <目录>`（不经过 shell 动词，实测受限级别下也能
/// 打开同一个文件夹窗口）。两条路径都失败才返回 false。
pub fn open_in_explorer(path: &Path) -> bool {
    let op = HSTRING::from("open");
    let target = HSTRING::from(path.display().to_string());
    let h = unsafe {
        ShellExecuteW(
            None,
            &op,
            &target,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecuteW 约定：返回值 > 32 = 成功（≤32 是错误码）。
    if h.0 as isize > 32 {
        crate::logline!(
            "export logs open folder dir={} opened=true via=shell_execute",
            path.display()
        );
        return true;
    }
    crate::logline!(
        "export logs open folder shell failed path={} ret={} -> fallback explorer.exe",
        path.display(),
        h.0 as isize
    );
    // 兜底：直接启动 explorer.exe（不经 shell 关联/动词）。
    match std::process::Command::new("explorer.exe").arg(path).spawn() {
        Ok(child) => {
            crate::logline!(
                "export logs open folder dir={} opened=true via=explorer_exe pid={}",
                path.display(),
                child.id()
            );
            true
        }
        Err(e) => {
            crate::logline!(
                "export logs open folder failed path={} err={e}",
                path.display()
            );
            false
        }
    }
}

// ---------------------------------------------------------------- 系统环境采集

/// 本地时间（`GetLocalTime`，随系统时区/夏令时）。
fn local_now() -> SYSTEMTIME {
    unsafe { GetLocalTime() }
}

/// `yyyy-MM-dd HH:mm:ss`（本地时间）。
fn format_local(st: &SYSTEMTIME) -> String {
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    )
}

/// 纯函数：Unix 秒 → `yyyy-MM-dd HH:mm:ss UTC`（不依赖额外 feature/依赖，可单测）。
fn format_unix_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02} UTC",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// 纯函数：Unix 天数 → 公历年月日（Howard Hinnant 的 civil_from_days 算法）。
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = mp + if mp < 10 { 3 } else { -9 }; // [1, 12]
    (y + i64::from(m <= 2), m as u32, d as u32)
}

/// HKLM 下读一个 REG_SZ 值（失败/空串 → None；所有 IO 错误吞掉）。
fn reg_string(subkey: PCWSTR, value: PCWSTR) -> Option<String> {
    unsafe {
        let mut size = 0u32;
        let rc = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey,
            value,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        );
        if rc != ERROR_SUCCESS || size < 2 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let rc = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey,
            value,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut c_void),
            Some(&mut size),
        );
        if rc != ERROR_SUCCESS {
            return None;
        }
        let wide: Vec<u16> = buf
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let text = String::from_utf16_lossy(&wide);
        let text = text.trim_end_matches('\0').trim();
        if text.is_empty() {
            None
        } else {
            Some(text.to_string())
        }
    }
}

/// HKLM 下读一个 REG_DWORD 值（失败 → None）。
fn reg_dword(subkey: PCWSTR, value: PCWSTR) -> Option<u32> {
    unsafe {
        let mut data = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        let rc = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey,
            value,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut u32 as *mut c_void),
            Some(&mut size),
        );
        if rc == ERROR_SUCCESS {
            Some(data)
        } else {
            None
        }
    }
}

/// 用户时区名（`TimeZoneKeyName`，如 `China Standard Time`）。
fn timezone_name() -> Option<String> {
    reg_string(
        w!("SYSTEM\\CurrentControlSet\\Control\\TimeZoneInformation"),
        w!("TimeZoneKeyName"),
    )
}

/// 纯函数：Windows 10/11 的 `ProductName` 在 Win11 上仍可能写「Windows 10」，按 build 号纠正。
fn normalize_windows_name(product: &str, build: &str) -> String {
    let is_win11 = build.trim().parse::<u32>().map(|b| b >= 22_000).unwrap_or(false);
    if is_win11 && product.contains("Windows 10") {
        product.replacen("Windows 10", "Windows 11", 1)
    } else {
        product.to_string()
    }
}

/// Windows 版本文本：`ProductName major.minor.build.UBR (DisplayVersion)`。
fn windows_version_text() -> String {
    let key = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    let product = reg_string(key, w!("ProductName")).unwrap_or_else(|| "Windows".to_string());
    let build = reg_string(key, w!("CurrentBuild")).unwrap_or_default();
    let ubr = reg_dword(key, w!("UBR"));
    let display = reg_string(key, w!("DisplayVersion"))
        .or_else(|| reg_string(key, w!("ReleaseId")))
        .unwrap_or_default();
    let major = reg_dword(key, w!("CurrentMajorVersionNumber"))
        .map(|v| v.to_string())
        .unwrap_or_else(|| "10".to_string());
    let minor = reg_dword(key, w!("CurrentMinorVersionNumber"))
        .map(|v| v.to_string())
        .unwrap_or_else(|| "0".to_string());
    let product = normalize_windows_name(&product, &build);
    let mut text = format!("{product} {major}.{minor}.{build}");
    if let Some(ubr) = ubr {
        text.push_str(&format!(".{ubr}"));
    }
    if !display.is_empty() {
        text.push_str(&format!(" ({display})"));
    }
    text
}

/// CPU 型号（注册表 `ProcessorNameString`）。
fn cpu_name() -> String {
    reg_string(
        w!("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0"),
        w!("ProcessorNameString"),
    )
    .unwrap_or_else(|| "未知".to_string())
}

/// 逻辑处理器个数（`GetSystemInfo`）。
fn logical_processors() -> u32 {
    let mut info = SYSTEM_INFO::default();
    unsafe { GetSystemInfo(&mut info) };
    info.dwNumberOfProcessors.max(1)
}

/// 物理内存总量（GB；失败 → 0）。
fn total_memory_gb() -> f64 {
    let mut mem = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    let ok = unsafe { GlobalMemoryStatusEx(&mut mem) }.is_ok();
    if ok {
        mem.ullTotalPhys as f64 / (1024.0 * 1024.0 * 1024.0)
    } else {
        0.0
    }
}

/// 显卡名列表（`EnumDisplayDevicesW` 的显示适配器；去重、跳过空串）。
fn gpu_names() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut index = 0u32;
    loop {
        let mut dd = DISPLAY_DEVICEW {
            cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
            ..Default::default()
        };
        let ok = unsafe { EnumDisplayDevicesW(PCWSTR::null(), index, &mut dd, 0) };
        if !ok.as_bool() {
            break;
        }
        index += 1;
        let name = String::from_utf16_lossy(&dd.DeviceString)
            .trim_end_matches('\0')
            .trim()
            .to_string();
        if !name.is_empty() && !out.contains(&name) {
            out.push(name);
        }
        if index > 16 {
            break; // 防御性上限：正常不会有这么多适配器。
        }
    }
    out
}

/// 显示器列表（复用 `monitors::enumerate`）：设备名、分辨率、缩放、主屏标记。
fn display_list() -> Vec<String> {
    crate::monitors::enumerate()
        .iter()
        .enumerate()
        .map(|(i, m)| {
            let device = if m.device.is_empty() {
                format!("rect:{},{},{},{}", m.rect.x, m.rect.y, m.rect.w, m.rect.h)
            } else {
                m.device.clone()
            };
            let scale = (m.scale() * 100.0).round() as i32;
            format!(
                "[{}] {} {}x{} @{}% dpi={}{}",
                i + 1,
                device,
                m.rect.w,
                m.rect.h,
                scale,
                m.dpi,
                if m.primary { "（主显示器）" } else { "" }
            )
        })
        .collect()
}

impl SystemSnapshot {
    /// 采集当前进程真实环境（只读）。
    fn collect() -> SystemSnapshot {
        let exe = std::env::current_exe().unwrap_or_default();
        let meta = std::fs::metadata(&exe).ok();
        let modified = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| format_unix_utc(d.as_secs()))
            .unwrap_or_else(|| "未知".to_string());
        SystemSnapshot {
            exported_at: format_local(&local_now()),
            timezone: timezone_name().unwrap_or_else(|| "未知".to_string()),
            version: crate::text::APP_VERSION,
            exe_path: exe.display().to_string(),
            exe_size: meta.as_ref().map(|m| m.len()).unwrap_or(0),
            exe_modified_utc: modified,
            windows: windows_version_text(),
            cpu: cpu_name(),
            cpu_logical: logical_processors(),
            memory_gb: total_memory_gb(),
            gpus: gpu_names(),
            displays: display_list(),
        }
    }
}

// ---------------------------------------------------------------- 自检（不参与 release 构建的行为）

#[cfg(test)]
mod tests {
    use super::*;

    /// 每个用例独立临时目录（沿用 util.rs/crash.rs 的命名约定，避免并行测试互踩）。
    fn temp_case(tag: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!("mland-export-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        dir
    }

    fn fake_snapshot() -> SystemSnapshot {
        SystemSnapshot {
            exported_at: "2026-12-13 15:42:03".to_string(),
            timezone: "China Standard Time".to_string(),
            version: "0.8.2",
            exe_path: r"C:\Users\Test\AppData\Local\MLand\mland.exe".to_string(),
            exe_size: 2_074_952,
            exe_modified_utc: "2026-12-12 23:00:00 UTC".to_string(),
            windows: "Microsoft Windows 11 Pro 10.0.26100.6899 (24H2)".to_string(),
            cpu: "AMD Ryzen 7 5800X 8-Core Processor".to_string(),
            cpu_logical: 16,
            memory_gb: 31.9,
            gpus: vec!["NVIDIA GeForce RTX 3070".to_string()],
            displays: vec![
                r"[1] \\.\DISPLAY1 2560x1440 @150% dpi=144（主显示器）".to_string(),
            ],
        }
    }

    fn fake_files() -> Vec<FileRow> {
        vec![
            FileRow { name: "mland.log".into(), kind: FileKind::RunLog, bytes: Some(3_222_278) },
            FileRow { name: "mland.log.1".into(), kind: FileKind::RunLog, bytes: Some(5_243_216) },
            FileRow { name: "crash.log".into(), kind: FileKind::CrashLog, bytes: None },
        ]
    }

    // ---- 目录命名 / 去重

    #[test]
    fn export_dir_name_formats_local_timestamp() {
        let st = SYSTEMTIME {
            wYear: 2026,
            wMonth: 12,
            wDay: 13,
            wHour: 9,
            wMinute: 5,
            wSecond: 7,
            ..Default::default()
        };
        assert_eq!(export_dir_name(&st), "MLand-logs-20261213-090507");
    }

    #[test]
    fn unique_dir_name_appends_suffixes() {
        // 不存在 → 原名。
        assert_eq!(unique_dir_name("a", |_| false), "a");
        // 只有 a → a-2。
        assert_eq!(unique_dir_name("a", |n| n == "a"), "a-2");
        // a / a-2 已存在 → a-3。
        assert_eq!(
            unique_dir_name("a", |n| n == "a" || n == "a-2"),
            "a-3"
        );
        // 极端：大量占用也不能 panic（落到最后兜底名）。
        let many: std::collections::HashSet<String> = (2..=10).map(|i| format!("a-{i}")).collect();
        let got = unique_dir_name("a", |n| n == "a" || many.contains(n));
        assert_eq!(got, "a-11");
    }

    // ---- 清单选择（哪些存在才拷）

    #[test]
    fn select_sources_uses_exe_dir_for_logs_and_app_dirs_fallback() {
        let log_dir = PathBuf::from(r"D:\logs");
        let app = vec![
            PathBuf::from(r"C:\Users\Test\AppData\Roaming\MLand"),
            PathBuf::from(r"C:\Users\Test\AppData\Local\MLand"),
        ];
        let existing: std::collections::HashSet<PathBuf> = [
            log_dir.join("mland.log"),
            log_dir.join("mland.log.2"), // 跳过 .1，只拷存在的
            app[1].join("crash.log"),   // %APPDATA% 没有 → 回退 %LOCALAPPDATA%
            app[0].join("settings.json"),
        ]
        .into_iter()
        .collect();
        let sources = select_sources(Some(&log_dir), &app, &|p| existing.contains(p));
        let names: Vec<(&str, bool)> = sources
            .iter()
            .map(|s| (s.name.as_str(), s.path.starts_with(&app[0]) || s.path.starts_with(&app[1])))
            .collect();
        assert_eq!(
            names,
            vec![
                ("mland.log", false),
                ("mland.log.2", false),
                ("crash.log", true),
                ("settings.json", true),
            ],
            "顺序 = 候选清单顺序；日志只从 exe 目录取，其它按 app_dirs 回退"
        );
        assert_eq!(sources[0].kind, FileKind::RunLog);
        assert_eq!(sources[2].kind, FileKind::CrashLog);
        assert_eq!(sources[3].kind, FileKind::Settings);
    }

    #[test]
    fn select_sources_empty_when_nothing_exists() {
        let app = vec![PathBuf::from(r"C:\x\MLand")];
        assert!(select_sources(None, &app, &|_| false).is_empty());
        assert!(select_sources(Some(Path::new(r"D:\none")), &app, &|_| false).is_empty());
    }

    #[test]
    fn build_file_rows_marks_missing_candidates() {
        let copied = vec![("mland.log".to_string(), 123u64)];
        let rows = build_file_rows(&copied);
        assert_eq!(rows.len(), CANDIDATES.len(), "所有候选都要出现在清单里");
        let mland = rows.iter().find(|r| r.name == "mland.log").unwrap();
        assert_eq!(mland.bytes, Some(123));
        let crash = rows.iter().find(|r| r.name == "crash.log").unwrap();
        assert_eq!(crash.bytes, None, "没拷到的候选标不存在");
        assert_eq!(crash.kind, FileKind::CrashLog);
    }

    // ---- 文本渲染

    #[test]
    fn system_info_contains_environment_file_list_and_crash_notes() {
        let text = render_system_info(&fake_snapshot(), &fake_files(), &[]);
        // 环境段（用户要求：版本 / exe / Windows / CPU / 内存 / 显卡 / 显示器 / 时区）。
        assert!(text.contains("MLand 版本: 0.8.2"), "{text}");
        assert!(text.contains(r"C:\Users\Test\AppData\Local\MLand\mland.exe"));
        assert!(text.contains("Microsoft Windows 11 Pro"));
        assert!(text.contains("AMD Ryzen 7 5800X"));
        assert!(text.contains("31.9 GB"));
        assert!(text.contains("NVIDIA GeForce RTX 3070"));
        assert!(text.contains("显示器 (1)"), "显示器列表");
        assert!(text.contains("China Standard Time"), "时区");
        // 文件清单：拷到的给大小，缺的标「不存在」。
        assert!(text.contains("mland.log"), "{text}");
        assert!(text.contains("3222278 bytes"));
        assert!(text.contains("5243216 bytes"));
        assert!(text.contains("不存在（未包含）"));
        // **崩溃日志说明**（lead 明确要求）。
        assert!(text.contains("[崩溃日志说明]"), "{text}");
        assert!(text.contains("crash.log"), "说明里要提到 crash.log");
        assert!(text.contains("事件查看器"), "原生崩溃提示查事件查看器");
        assert!(text.contains("panic"), "说明 panic 有记录");
        // 无失败段。
        assert!(!text.contains("[复制失败]"));
    }

    #[test]
    fn system_info_lists_copy_failures() {
        let failures = vec!["mland.log（源 D:\\x\\mland.log）: 拒绝访问".to_string()];
        let text = render_system_info(&fake_snapshot(), &fake_files(), &failures);
        assert!(text.contains("[复制失败]"));
        assert!(text.contains("拒绝访问"));
    }

    #[test]
    fn readme_explains_each_file_and_crash_cases() {
        let failures: Vec<String> = Vec::new();
        let text = render_readme(&fake_snapshot(), &fake_files(), &failures);
        assert!(text.contains("MLand 诊断日志包说明"));
        assert!(text.contains("v0.8.2"), "README 带版本");
        for name in [
            "mland.log",
            "crash.log",
            "crash-recovery.json",
            "wechat-a11y-recovery.json",
            "settings.json",
            "system-info.txt",
            "README.txt",
        ] {
            assert!(text.contains(name), "README 缺文件说明: {name}\n{text}");
        }
        assert!(text.contains("panic"));
        assert!(text.contains("事件查看器"), "原生崩溃 → 事件查看器");
        assert!(text.contains("压缩"), "反馈建议打包");
        // 文件计数：fake_files 里 2 个有 bytes（mland.log / mland.log.1）+ 2 个生成文件。
        assert!(text.contains("本包共 4 个文件"), "{text}");
    }

    // ---- 日期/版本纯函数

    #[test]
    fn format_unix_utc_known_values() {
        assert_eq!(format_unix_utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(format_unix_utc(1_704_067_200), "2024-01-01 00:00:00 UTC");
        assert_eq!(format_unix_utc(1_704_067_200 + 3_661), "2024-01-01 01:01:01 UTC");
        // 闰日：2024-02-29（1709164800）。
        assert_eq!(format_unix_utc(1_709_164_800), "2024-02-29 00:00:00 UTC");
    }

    #[test]
    fn normalize_windows_name_fixes_win11_product_name() {
        // Win11 build 26100 的 ProductName 仍写 Windows 10 → 纠正成 Windows 11。
        assert_eq!(
            normalize_windows_name("Windows 10 Pro", "26100"),
            "Windows 11 Pro"
        );
        // 真 Win10（19045）保持原样。
        assert_eq!(
            normalize_windows_name("Windows 10 Pro", "19045"),
            "Windows 10 Pro"
        );
        // 解析不了 build 时保持原样（不 panic）。
        assert_eq!(normalize_windows_name("Windows 10 Pro", ""), "Windows 10 Pro");
    }

    // ---- 导出主流程（注入假源文件；不碰真实日志/用户目录）

    #[test]
    fn export_with_copies_existing_files_and_generates_two_texts() {
        let root = temp_case("copy");
        let src_dir = root.join("src");
        std::fs::create_dir_all(&src_dir).expect("src");
        std::fs::write(src_dir.join("mland.log"), b"hello-runtime-log").expect("write log");
        std::fs::write(src_dir.join("crash.log"), b"panic-record").expect("write crash");
        let sources = vec![
            ExportSource {
                name: "mland.log".into(),
                path: src_dir.join("mland.log"),
                kind: FileKind::RunLog,
            },
            ExportSource {
                name: "crash.log".into(),
                path: src_dir.join("crash.log"),
                kind: FileKind::CrashLog,
            },
        ];
        let out = root.join("out");
        let dir = export_with(&out, sources, fake_snapshot()).expect("export ok");

        // 目录名 = MLand-logs-<时间>；导出文件内容逐字节一致。
        let name = dir.file_name().unwrap().to_string_lossy().to_string();
        assert!(name.starts_with("MLand-logs-"), "dir={name}");
        assert_eq!(std::fs::read(dir.join("mland.log")).unwrap(), b"hello-runtime-log");
        assert_eq!(std::fs::read(dir.join("crash.log")).unwrap(), b"panic-record");
        // 生成两份文本：system-info / README（带 UTF-8 BOM）。
        let info_bytes = std::fs::read(dir.join(SYSTEM_INFO_FILE)).unwrap();
        assert_eq!(&info_bytes[..3], &[0xEF, 0xBB, 0xBF], "UTF-8 BOM");
        let info = String::from_utf8(info_bytes).unwrap();
        // 文件清单里的大小必须来自真实拷贝结果（"hello-runtime-log" = 17 bytes）。
        assert!(info.contains("17 bytes"), "文件清单应来自真实拷贝大小: {info}");
        assert!(info.contains("crash.log"));
        let readme = std::fs::read_to_string(dir.join(README_FILE)).unwrap();
        assert!(readme.contains("MLand 诊断日志包说明"));
        // 总数 = 2 拷贝 + 2 生成。
        assert_eq!(count_files(&dir).unwrap(), 4);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn export_with_empty_sources_still_generates_shell() {
        // 需求：源目录不存在/没有任何日志时仍生成空壳 + 说明（不能返回 Err）。
        let root = temp_case("empty");
        let out = root.join("out");
        let dir = export_with(&out, Vec::new(), fake_snapshot()).expect("empty export ok");
        assert!(dir.is_dir());
        assert_eq!(count_files(&dir).unwrap(), 2, "只有 system-info + README");
        let info = std::fs::read_to_string(dir.join(SYSTEM_INFO_FILE)).unwrap();
        assert!(info.contains("不存在（未包含）"), "空包也要说明没有日志");
        assert!(info.contains("未枚举到显示器") || info.contains("显示器 ("), "环境段照常生成");
        let readme = std::fs::read_to_string(dir.join(README_FILE)).unwrap();
        assert!(readme.contains("本包共 2 个文件"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn export_with_same_parent_creates_unique_dirs() {
        let root = temp_case("dup");
        let out = root.join("out");
        let a = export_with(&out, Vec::new(), fake_snapshot()).expect("first");
        let b = export_with(&out, Vec::new(), fake_snapshot()).expect("second");
        assert_ne!(a, b, "同一秒连续导出不能覆盖");
        // 同一秒内第二个应带 -2 后缀；若跨秒也至少不重名（这里只断言两者独立）。
        assert!(b.file_name().unwrap().to_string_lossy().contains("MLand-logs-"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn export_with_unwritable_parent_returns_readable_error() {
        let root = temp_case("badparent");
        // 目标 parent 是一个「文件」→ create_dir_all 失败，必须返回可读 Err 而不是 panic。
        let file = root.join("not-a-dir");
        std::fs::write(&file, b"x").unwrap();
        let err = export_with(&file, Vec::new(), fake_snapshot()).unwrap_err();
        assert!(err.contains("无法创建导出目录"), "err={err}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
