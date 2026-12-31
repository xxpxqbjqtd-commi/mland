//! v0.5.1 媒体卡片音量控制数据层：**当前播放器的音频会话音量**（`ISimpleAudioVolume`）。
//!
//! 依据 `verify/v051-vol/PROBE.md`（方案 A：`IAudioSessionManager2` → `ISimpleAudioVolume`）：
//! - 会话存在时读写极便宜（`GetMasterVolume` 7~8µs / `SetMasterVolume` 17µs），可**拖动即提交**；
//! - 枚举热路径 0.45~0.9ms/次，但 **p95 偶发 14ms 尖峰** → 所有 COM 调用放独立 worker 线程，
//!   UI 线程只读 `Mutex` 缓存，**绝不进 COM**；
//! - 冷启动 5.8ms → 首次真正需要时懒初始化并缓存 `IMMDeviceEnumerator`/`IMMDevice`/`IAudioSessionManager2`；
//! - **AUMID 匹配坑**：打包应用的 SMTC `AppId` 与音频会话进程的 `AppId` 可能不同
//!   （本机 Apple Music：`…!App` vs `…!LibraryServer`）→ 必须按 **PackageFamilyName**（`!` 前段）匹配；
//! - 匹配不到会话 → `available=false`（UI 置灰），**绝不静默退回系统主音量**（PROBE §3 兜底策略）。
//!
//! # 线程模型
//! 自管一个 worker 线程 `mland-vol`（COM MTA，只在该线程创建/使用 Core Audio 接口）：
//! 懒初始化 → 按 `target` 匹配会话 → 读缓存 / 写所有匹配会话；UI 线程只做 `Mutex` 读写与通知。
//! 前台（卡片可见）8Hz 刷新；后台 condvar 无限等（CPU≈0）。拖动即提交：`set_volume` 入队即返回，
//! worker 立即写；本地写入后 300ms 内忽略轮询回读（PROBE §8.2），避免滑块被旧值抖回去。
//!
//! # 阶段 2（UI 接线，本文件不涉及渲染）
//! 1. `main.rs` 放 `volume: VolumeController::new()`；
//! 2. 媒体状态变化时 `set_target(&state.app_id)`（SMTC `SourceAppUserModelId`，裸 exe 名也可）；
//! 3. 媒体卡可见性变化时 `set_foreground(bool)`（可见 = 8Hz 刷新，收起 = CPU≈0）；
//! 4. 音量条拖动调 `set_volume`（30ms 节流，拖动即提交）、静音按钮调 `set_muted`；
//! 5. 每帧读 `state()`：`None` = 还没数据（别画/画占位）；`Some{available:false}` = **置灰且不显示数值**。

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::core::{Interface, GUID, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, APPMODEL_ERROR_NO_APPLICATION, ERROR_INSUFFICIENT_BUFFER,
};
use windows::Win32::Media::Audio::{
    eConsole, eRender, AudioSessionStateActive, AudioSessionStateExpired,
    IAudioSessionControl, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator,
    ISimpleAudioVolume, MMDeviceEnumerator,
};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};

// ==================================================================== 常量 / 时序

/// 前台轮询间隔（8Hz；PROBE 建议 4~10Hz；**只读已匹配会话**，7~8µs/个）。
const K_REFRESH: Duration = Duration::from_millis(120);
/// 全量枚举间隔（1Hz）：发现会话增删 / 换 PID / 会话失效（0.45~0.9ms/次 ≈ 0.05~0.09% 单核）。
///
/// 8Hz 便宜读 + 1Hz 全量枚举 → 前台音量轮询增量稳定 ≤0.3% 单核（阶段 2 CPU 验收项）。
const K_FULL_REFRESH: Duration = Duration::from_millis(1000);
/// 本地写入后抑制轮询回读的时长（PROBE §8.2：拖动中不要被回读覆盖滑块）。
const K_WRITE_SUPPRESS: Duration = Duration::from_millis(300);
/// 前台状态下重新确认「默认音频端点」的间隔（蓝牙/DAC 热切换兜底，PROBE §7 / §9 风险 7）。
const K_REVALIDATE: Duration = Duration::from_secs(30);
/// 初始化/枚举失败的最小退避与上限。
const K_INIT_BACKOFF_MIN: Duration = Duration::from_millis(500);
const K_INIT_BACKOFF_MAX: Duration = Duration::from_secs(2);

/// 会话状态原始值（`AudioSessionState`：0=Inactive / 1=Active / 2=Expired）。
const K_STATE_ACTIVE: i32 = AudioSessionStateActive.0;
const K_STATE_EXPIRED: i32 = AudioSessionStateExpired.0;

// ==================================================================== 对外类型

/// 一次匹配命中的「等级」。日志里出现 `method=S2` 这种；`None` = 无匹配（UI 置灰）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MatchMethod {
    /// S0：SMTC 给的是裸 exe 名（`Spotify.exe`）→ 按进程 exe 名匹配。
    ExeName,
    /// S1：进程 AUMID 与 SMTC AUMID 完全相等（打包应用理想情况）。
    AumidExact,
    /// S2：PackageFamilyName 相等（同一包不同 AppId / 子进程；Apple Music 实测唯一有效）。
    PkgFamily,
    /// S1 ∪ S2 并集：S1 命中时**不短路**，同 PackageFamilyName 的会话全部并入。
    ///
    /// Apple Music 实测：SMTC 的 `!App` 会话不发声（vol=0.345），真正出声的是
    /// `!LibraryServer` 会话；只写 S1 会"写了个不发声的会话"→ 听感音量不变。
    UnionS1S2,
    /// S3：名字启发（低置信，仅 S0~S2 全失败时兜底）。
    NameHeuristic,
    /// S4：短名前缀启发（低置信；S3 要求名字 ≥4 字符，S4 补 2~3 字符的短名）。
    Prefix,
    /// 无匹配 → `available=false`。
    #[default]
    None,
}

impl MatchMethod {
    /// 日志用短名（`None` = 无匹配）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ExeName => "S0",
            Self::AumidExact => "S1",
            Self::PkgFamily => "S2",
            Self::UnionS1S2 => "S1+S2 union",
            Self::NameHeuristic => "S3",
            Self::Prefix => "S4",
            Self::None => "None",
        }
    }
}

/// UI 每帧读取的音量快照（worker 定期刷新；UI 只读缓存，不触发 COM）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VolumeState {
    /// 有匹配会话且至少一个能读到音量（`false` = UI 置灰且不显示数值）。
    pub available: bool,
    /// 0..1（线性幅度，与系统音量合成器一致；主会话值）。
    pub volume: f32,
    /// 静音状态**独立于**音量（拉 0 不会自动静音，反之亦然）。
    pub muted: bool,
}

impl VolumeState {
    /// 不可用占位（匹配不到会话 / 枚举失败）。
    pub(crate) fn unavailable() -> Self {
        Self {
            available: false,
            volume: 0.0,
            muted: false,
        }
    }
}

// ==================================================================== 纯函数：匹配算法

/// 一个音频会话的「匹配所需信息」（不含 COM 接口，便于纯函数单测）。
#[derive(Clone, Debug, Default)]
pub(crate) struct SessionRow {
    pub pid: u32,
    pub exe_name: String,
    /// 进程 AUMID（打包应用才有；非打包应用为空）。
    pub proc_aumid: String,
    /// 原始 `AudioSessionState`（0/1/2，读失败 -1）。
    pub state: i32,
    /// `IsSystemSoundsSession()==S_OK`（注意 S_FALSE 也算成功，所以必须比 HRESULT==0）。
    pub is_system: bool,
    /// 读失败为 NaN。
    pub volume: f32,
    pub muted: bool,
    /// 会话峰值（`IAudioMeterInformation::GetPeakValue`，读失败 0）。
    ///
    /// 只用于「主会话择优」：同一 app 可能有多个会话（Apple Music: `!App` 不发声、
    /// `!LibraryServer` 在播），读音量要读**真正出声**的那个。
    pub peak: f32,
}

/// AUMID = `<PackageFamilyName>!<AppId>`；返回 `!` 前段（无 `!` 时返回整串）。
pub(crate) fn pkg_family(aumid: &str) -> &str {
    aumid.split('!').next().unwrap_or(aumid)
}

/// AUMID → 包内的应用名：`AppleInc.AppleMusicWin_nzyj5cx40ttqa!App` → `AppleMusicWin`。
pub(crate) fn aumid_app_name(aumid: &str) -> String {
    let fam = pkg_family(aumid);
    let fam = fam.rsplit('.').next().unwrap_or(fam);
    fam.split('_').next().unwrap_or(fam).to_string()
}

/// 名字归一化：只保留 ASCII 字母数字并转小写（`Apple Music Win!` → `applemusicwin`）。
pub(crate) fn norm_name(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// 音量合法性：NaN/∞ → `None`；其余 clamp 到 0..1（滑块可能有 1.0000001 的浮点误差）。
pub(crate) fn sanitize_volume(v: f32) -> Option<f32> {
    if v.is_finite() {
        Some(v.clamp(0.0, 1.0))
    } else {
        None
    }
}

/// 会话是否有资格参与匹配：系统提示音会话与 pid 0/4 一律排除（PROBE §2/§9 风险 6）。
fn eligible(row: &SessionRow) -> bool {
    !row.is_system && row.pid != 0 && row.pid != 4
}

/// 按 PROBE 建议的优先级把 SMTC 标识映射到**音频会话集合**（纯函数，供单测）。
///
/// 优先级：S0 exe 名 → **S1 ∪ S2**（AUMID 全等 ∪ PackageFamilyName，**并集、不短路**）
/// → S3 名字启发 → S4 短名前缀 → `None`。
///
/// ⚠️ S1 命中时**必须**把同包族的其它会话一并加入：Apple Music 的 SMTC `!App` 会话并不发声，
/// 真正出声的是 `!LibraryServer` 会话；只返回 S1 会写错会话（听感音量不变）。
/// 返回 `(会话下标集合, 命中等级)`；空 Vec + `None` = 无匹配（调用方置灰，绝不回退系统音量）。
pub(crate) fn match_sessions(rows: &[SessionRow], target: &str) -> (Vec<usize>, MatchMethod) {
    let t = target.trim();
    if t.is_empty() || rows.is_empty() {
        return (Vec::new(), MatchMethod::None);
    }
    let t_low = t.to_ascii_lowercase();
    let want_exe = t_low.ends_with(".exe");
    let want_fam = pkg_family(t).to_ascii_lowercase();
    let want_app = norm_name(&aumid_app_name(t));
    let hits = |pred: &dyn Fn(&SessionRow) -> bool| -> Vec<usize> {
        rows.iter()
            .enumerate()
            .filter(|(_, r)| eligible(r) && pred(r))
            .map(|(i, _)| i)
            .collect()
    };

    // S0：SMTC 给的就是 exe 名（Win32 播放器常见：Spotify.exe / chrome.exe / powershell.exe）
    if want_exe {
        let hit = hits(&|r: &SessionRow| r.exe_name.eq_ignore_ascii_case(&t_low));
        if !hit.is_empty() {
            return (hit, MatchMethod::ExeName);
        }
    }
    // S1：进程 AUMID 与 SMTC AUMID 完全相等（打包应用最理想情况）
    let s1 = hits(&|r: &SessionRow| {
        !r.proc_aumid.is_empty() && r.proc_aumid.eq_ignore_ascii_case(t)
    });
    // S2：PackageFamilyName 相等（同一包不同 AppId / 子进程）
    let s2 = if !want_fam.is_empty() {
        hits(&|r: &SessionRow| {
            !r.proc_aumid.is_empty() && pkg_family(&r.proc_aumid).eq_ignore_ascii_case(&want_fam)
        })
    } else {
        Vec::new()
    };
    // 并集（S2 天然覆盖 S1 的会话；仍显式去重合并，避免 want_fam 为空/边界情况漏掉 S1）。
    let mut union = s1.clone();
    for i in s2 {
        if !union.contains(&i) {
            union.push(i);
        }
    }
    if !union.is_empty() {
        let method = if !s1.is_empty() && union.len() > s1.len() {
            MatchMethod::UnionS1S2
        } else if !s1.is_empty() {
            MatchMethod::AumidExact
        } else {
            MatchMethod::PkgFamily
        };
        return (union, method);
    }
    // S3/S4 只对「打包应用 AUMID 形式」的 target 生效：裸 exe 名的 aumid_app_name 会退化成
    // `.exe` → `exe` 这种噪音词，contains 会误命中一堆无关会话 → 宁可置灰也不误控别的 app。
    if t.contains('!') && !want_app.is_empty() {
        // S3：名字启发（双向 contains；要求 ≥4 字符且不是极常见词，低置信）
        if want_app.len() >= 4 && !matches!(want_app.as_str(), "app" | "apps" | "exe" | "main") {
            let hit = hits(&|r: &SessionRow| {
                let exe_norm = norm_name(r.exe_name.trim_end_matches(".exe"));
                if !exe_norm.is_empty()
                    && (exe_norm.contains(&want_app) || want_app.contains(&exe_norm))
                {
                    return true;
                }
                if !r.proc_aumid.is_empty() {
                    let proc_app = norm_name(&aumid_app_name(&r.proc_aumid));
                    if !proc_app.is_empty()
                        && (proc_app.contains(&want_app) || want_app.contains(&proc_app))
                    {
                        return true;
                    }
                }
                false
            });
            if !hit.is_empty() {
                return (hit, MatchMethod::NameHeuristic);
            }
        }
        // S4：短名前缀（2~3 字符的短名，如 VLC / QQ；S3 的长度门槛够不到时补位）
        if want_app.len() >= 2 {
            let hit = hits(&|r: &SessionRow| {
                let exe_norm = norm_name(r.exe_name.trim_end_matches(".exe"));
                !exe_norm.is_empty()
                    && (want_app.starts_with(&exe_norm) || exe_norm.starts_with(&want_app))
            });
            if !hit.is_empty() {
                return (hit, MatchMethod::Prefix);
            }
        }
    }
    (Vec::new(), MatchMethod::None)
}

/// 匹配到的会话「主会话」：**`Active` 且 peak 最高** → 非 `Expired` 中 peak 最高 → 第一个。
///
/// 读 `volume`/`muted` 取自主会话；写入则对**全部**匹配会话写（同一 app 可能有多会话/多 PID）。
/// peak 是关键判据：Apple Music 的 `!App` 会话 Inactive/峰值 0，真正出声的 `!LibraryServer`
/// 会话 Active 且 peak>0 → 必须读发声会话的音量。
pub(crate) fn pick_primary(rows: &[SessionRow], matched: &[usize]) -> Option<usize> {
    if matched.is_empty() {
        return None;
    }
    let peak = |i: usize| if rows[i].peak.is_finite() { rows[i].peak } else { 0.0 };
    // 1) Active 中 peak 最高（同 peak 取靠前者，保证确定性）
    let mut best: Option<usize> = None;
    for &i in matched {
        if rows[i].state == K_STATE_ACTIVE {
            if best.map_or(true, |b| peak(i) > peak(b)) {
                best = Some(i);
            }
        }
    }
    if best.is_some() {
        return best;
    }
    // 2) 非 Expired 中 peak 最高
    let mut best: Option<usize> = None;
    for &i in matched {
        if rows[i].state >= 0 && rows[i].state != K_STATE_EXPIRED {
            if best.map_or(true, |b| peak(i) > peak(b)) {
                best = Some(i);
            }
        }
    }
    best.or_else(|| matched.first().copied())
}

/// 由会话集合构造给 UI 的快照：任一可读会话即可用；`volume`/`muted` 取自主会话。
///
/// 注意 `muted` 与 `volume` **完全独立**：静音时 `volume` 仍是记忆值；拉到 0 时 `muted` 仍为 false。
pub(crate) fn build_state(rows: &[SessionRow], matched: &[usize]) -> VolumeState {
    let primary = pick_primary(rows, matched)
        .and_then(|p| sanitize_volume(rows[p].volume).map(|v| (v, rows[p].muted)))
        .or_else(|| {
            matched.iter().find_map(|&i| {
                sanitize_volume(rows[i].volume).map(|v| (v, rows[i].muted))
            })
        });
    match primary {
        Some((volume, muted)) => VolumeState {
            available: true,
            volume,
            muted,
        },
        None => VolumeState::unavailable(),
    }
}

/// 匹配签名（按 `(pid, aumid)` 去重后排序）：用于「匹配集合变了才刷日志」而不刷屏。
fn matched_signature(rows: &[SessionRow], matched: &[usize]) -> String {
    let mut keys: Vec<(u32, String)> = matched
        .iter()
        .map(|&i| (rows[i].pid, rows[i].proc_aumid.to_ascii_lowercase()))
        .collect();
    keys.sort_unstable();
    keys.dedup();
    keys.iter()
        .map(|(p, a)| format!("{p}:{a}"))
        .collect::<Vec<_>>()
        .join(";")
}

/// 日志/诊断用的「去重后会话数」：写时写全部匹配会话，计数按 `(pid, aumid)` 去重（D2）。
pub(crate) fn matched_unique_count(rows: &[SessionRow], matched: &[usize]) -> usize {
    let mut keys: Vec<(u32, String)> = matched
        .iter()
        .map(|&i| (rows[i].pid, rows[i].proc_aumid.to_ascii_lowercase()))
        .collect();
    keys.sort_unstable();
    keys.dedup();
    keys.len()
}

// ==================================================================== Core Audio 封装（仅 worker 线程）

/// 进程信息缓存项（`pid → (exe 名, 进程 AUMID)`；`OpenProcess` 可能被拒，此时为空串）。
#[derive(Clone, Default)]
struct ProcInfo {
    exe_name: String,
    /// 非打包应用为空（`GetApplicationUserModelId` 返回 `APPMODEL_ERROR_NO_APPLICATION`，属正常）。
    aumid: String,
}

/// 缓存的 Core Audio 上下文（仅 worker 线程持有；设备切换时整体重建）。
struct AudioCtx {
    enumerator: IMMDeviceEnumerator,
    /// 当前默认端点的 id（`IMMDevice::GetId`），用来发现蓝牙/DAC 热切换。
    device_id: String,
    manager: IAudioSessionManager2,
}

/// Core Audio 返回的字符串是 CoTaskMemAlloc 出来的 PWSTR：复制成 String 后必须 CoTaskMemFree。
unsafe fn take_pwstr(p: PWSTR) -> String {
    if p.0.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *p.0.add(len) != 0 {
        len += 1;
    }
    let s = String::from_utf16_lossy(std::slice::from_raw_parts(p.0, len));
    CoTaskMemFree(Some(p.0 as *const core::ffi::c_void));
    s
}

/// 查一个 PID 的 exe 名 + 进程 AUMID（缓存在 worker 里；单次 1.3~13.6µs，冷 ~110µs）。
///
/// 容错：`OpenProcess` 被拒（受限/UWP）/进程已退出 → 返回空信息（不 panic、不刷日志），
/// 只是少一条匹配线索，不影响音量读写。
fn proc_info(pid: u32) -> ProcInfo {
    let mut info = ProcInfo::default();
    if pid == 0 || pid == 4 {
        return info;
    }
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return info;
        };
        let mut buf = [0u16; 1024];
        let mut size = buf.len() as u32;
        if QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok()
        {
            let path = OsString::from_wide(&buf[..size as usize])
                .to_string_lossy()
                .to_string();
            info.exe_name = path.rsplit('\\').next().unwrap_or(&path).to_string();
        }
        let mut len = 0u32;
        let r = GetApplicationUserModelId(handle, &mut len, None);
        if (r == ERROR_INSUFFICIENT_BUFFER || (r.0 == 0 && len > 0)) && len > 0 {
            let mut abuf = vec![0u16; len as usize];
            if GetApplicationUserModelId(handle, &mut len, Some(PWSTR(abuf.as_mut_ptr()))).0 == 0 {
                let mut n = 0usize;
                while n < abuf.len() && abuf[n] != 0 {
                    n += 1;
                }
                info.aumid = String::from_utf16_lossy(&abuf[..n]);
            }
        } else if r != APPMODEL_ERROR_NO_APPLICATION {
            // 其它错误（少见）也不管：匹配少一条线索而已。
        }
        let _ = CloseHandle(handle);
    }
    info
}

/// 懒初始化 Core Audio（worker 线程内调用；冷启动 ~5.8ms，一次）。
fn open_ctx() -> windows::core::Result<AudioCtx> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let device_id = take_pwstr(device.GetId()?);
        let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
        Ok(AudioCtx {
            enumerator,
            device_id,
            manager,
        })
    }
}

/// 读「当前默认音频端点」的 id（用于发现输出设备热切换；~0.7ms + GetId）。
unsafe fn current_endpoint_id(ctx: &AudioCtx) -> windows::core::Result<String> {
    let device = ctx.enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
    Ok(take_pwstr(device.GetId()?))
}

/// 直接读会话峰值（`IAudioMeterInformation::GetPeakValue`）。
///
/// 主工程 `Cargo.toml` 的 windows features **不含** `Win32_Media_Audio_Endpoints`（本次修复只允许改
/// `volume.rs`），因此这里按 COM vtable 手工 QueryInterface + 调 `GetPeakValue`（槽位 3）：
/// `IUnknown(QI/AddRef/Release) + GetPeakValue/GetMeteringChannelCount/...`。
/// 失败（非音频会话 / QI 拒绝）返回 `None` → 峰值只用于主会话择优，不影响音量读写。
unsafe fn session_peak(ctl: &IAudioSessionControl) -> Option<f32> {
    type QueryInterfaceFn =
        unsafe extern "system" fn(*mut core::ffi::c_void, *const GUID, *mut *mut core::ffi::c_void) -> i32;
    type ReleaseFn = unsafe extern "system" fn(*mut core::ffi::c_void) -> u32;
    type GetPeakValueFn = unsafe extern "system" fn(*mut core::ffi::c_void, *mut f32) -> i32;
    // IID_IAudioMeterInformation {C02216F6-8C67-4B5B-9D00-D008E73E0064}
    const IID_METER: GUID = GUID::from_u128(0xc02216f6_8c67_4b5b_9d00_d008e73e0064);
    let unknown = ctl.as_raw();
    if unknown.is_null() {
        return None;
    }
    // vtable[0]=QueryInterface / [1]=AddRef / [2]=Release
    let vt = *(unknown as *const *const *const core::ffi::c_void);
    let query_interface: QueryInterfaceFn = std::mem::transmute(*vt.add(0));
    let mut meter: *mut core::ffi::c_void = std::ptr::null_mut();
    if query_interface(unknown, &IID_METER, &mut meter).is_negative() || meter.is_null() {
        return None;
    }
    // IAudioMeterInformation vtable: [3]=GetPeakValue / [4]=GetMeteringChannelCount ...
    let meter_vt = *(meter as *const *const *const core::ffi::c_void);
    let get_peak: GetPeakValueFn = std::mem::transmute(*meter_vt.add(3));
    let release: ReleaseFn = std::mem::transmute(*meter_vt.add(2));
    let mut peak = f32::NAN;
    let hr = get_peak(meter, &mut peak);
    release(meter);
    if hr.is_negative() || !peak.is_finite() {
        None
    } else {
        Some(peak.clamp(0.0, 1.0))
    }
}

/// 枚举所有音频会话 + 读音量/静音/状态/峰值 + 补齐进程信息（热路径 ~0.45~0.9ms / 6 会话）。
///
/// 逐会话容错：拿不到 `IAudioSessionControl2`/`ISimpleAudioVolume` 的会话直接跳过；
/// 进程信息按 PID 集合变化才重查（`OpenProcess` 可能被拒，不刷日志）。
fn enumerate_sessions(
    ctx: &AudioCtx,
    proc_cache: &mut HashMap<u32, ProcInfo>,
) -> windows::core::Result<(Vec<SessionRow>, Vec<ISimpleAudioVolume>)> {
    struct RawSession {
        pid: u32,
        state: i32,
        is_system: bool,
        volume: f32,
        muted: bool,
        peak: f32,
        vol: ISimpleAudioVolume,
    }

    unsafe {
        let enumerator = ctx.manager.GetSessionEnumerator()?;
        let count = enumerator.GetCount()?;
        let mut raws: Vec<RawSession> = Vec::with_capacity(count.max(0) as usize);
        for i in 0..count {
            let Ok(ctl0) = enumerator.GetSession(i) else {
                continue;
            };
            let Ok(ctl) = ctl0.cast::<IAudioSessionControl2>() else {
                continue;
            };
            let Ok(vol) = ctl0.cast::<ISimpleAudioVolume>() else {
                continue;
            };
            let pid = ctl.GetProcessId().unwrap_or(0);
            let state = ctl0.GetState().map(|s| s.0).unwrap_or(-1);
            // 注意：S_FALSE(1) 也是「成功」，只有 HRESULT==0 才是系统声音会话。
            let is_system = ctl.IsSystemSoundsSession().0 == 0;
            let volume = vol.GetMasterVolume().unwrap_or(f32::NAN);
            let muted = vol.GetMute().map(|b| b.as_bool()).unwrap_or(false);
            // 峰值只用于主会话择优（Active 优先且 peak 最高）；读不到就当 0。
            let peak = session_peak(&ctl0).unwrap_or(0.0);
            raws.push(RawSession {
                pid,
                state,
                is_system,
                volume,
                muted,
                peak,
                vol,
            });
        }

        // 进程信息缓存：PID 集合变化才重查（否则复用，避免每轮 OpenProcess 被拒刷日志）。
        let mut pids: Vec<u32> = raws
            .iter()
            .map(|r| r.pid)
            .filter(|p| *p != 0 && *p != 4)
            .collect();
        pids.sort_unstable();
        pids.dedup();
        let cache_stale = pids.len() != proc_cache.len()
            || pids.iter().any(|p| !proc_cache.contains_key(p));
        if cache_stale {
            proc_cache.clear();
            for p in &pids {
                proc_cache.insert(*p, proc_info(*p));
            }
        }

        let mut rows = Vec::with_capacity(raws.len());
        let mut vols = Vec::with_capacity(raws.len());
        for r in raws {
            let info = proc_cache.get(&r.pid).cloned().unwrap_or_default();
            rows.push(SessionRow {
                pid: r.pid,
                exe_name: info.exe_name,
                proc_aumid: info.aumid,
                state: r.state,
                is_system: r.is_system,
                volume: r.volume,
                muted: r.muted,
                peak: r.peak,
            });
            vols.push(r.vol);
        }
        Ok((rows, vols))
    }
}

// ==================================================================== 共享状态 / worker

/// 待提交的写入（拖动时同一值反复覆盖，只保留最新；`None` = 本次不写该项）。
#[derive(Clone, Copy, Default)]
struct PendingWrite {
    volume: Option<f32>,
    muted: Option<bool>,
}

/// UI 与 worker 之间的共享状态（UI 只碰这里，绝不碰 COM）。
#[derive(Default)]
struct SharedInner {
    stop: bool,
    /// 卡片可见：true = 8Hz 刷新；false = condvar 无限等（CPU≈0）。
    foreground: bool,
    /// SMTC 标识（AUMID 或裸 exe 名；空 = 无 target）。
    target: Option<String>,
    target_epoch: u64,
    revalidate_epoch: u64,
    pending: PendingWrite,
    state: Option<VolumeState>,
    method: MatchMethod,
    /// 去重后的匹配会话数（日志/诊断用）。
    matched: usize,
    last_write_at: Option<Instant>,
    /// 初始化/枚举失败后的重试时刻（在 wait 里当作定时唤醒用）。
    retry_at: Option<Instant>,
}

type SharedPair = Arc<(Mutex<SharedInner>, Condvar)>;

fn lock_shared(shared: &SharedPair) -> std::sync::MutexGuard<'_, SharedInner> {
    let (lock, _cv) = &**shared;
    lock.lock().unwrap_or_else(|e| e.into_inner())
}

fn set_state(
    shared: &SharedPair,
    target: Option<&str>,
    state: Option<VolumeState>,
    method: MatchMethod,
    matched: usize,
) {
    let (lock, _cv) = &**shared;
    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
    // 换了 target 后 worker 若还在用旧结论，别把旧 app 的 state 写回去（防跨 app 串台）。
    let same_target = match (g.target.as_deref(), target) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        (None, None) => true,
        _ => false,
    };
    if !same_target {
        return;
    }
    g.state = state;
    g.method = method;
    g.matched = matched;
}

fn get_state(shared: &SharedPair) -> Option<VolumeState> {
    let g = lock_shared(shared);
    g.state
}

fn set_retry(shared: &SharedPair, at: Option<Instant>) {
    let (lock, _cv) = &**shared;
    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
    g.retry_at = at;
}

/// worker 一次唤醒的输入快照。
struct Wake {
    target: Option<String>,
    target_changed: bool,
    revalidate: bool,
    foreground: bool,
    pending: PendingWrite,
    last_write_at: Option<Instant>,
}

/// 限频日志：内容变化立刻打（签名类），或纯按间隔打（写入/错误类）。
#[derive(Default)]
struct RateLog {
    last: Option<Instant>,
    last_msg: String,
}

impl RateLog {
    fn due(&mut self, every: Duration) -> bool {
        let now = Instant::now();
        if self.last.map_or(true, |t| now.duration_since(t) >= every) {
            self.last = Some(now);
            true
        } else {
            false
        }
    }

    fn due_or_changed(&mut self, msg: &str, every: Duration) -> bool {
        let now = Instant::now();
        let changed = msg != self.last_msg;
        if changed || self.last.map_or(true, |t| now.duration_since(t) >= every) {
            self.last = Some(now);
            self.last_msg = msg.to_string();
            true
        } else {
            false
        }
    }
}

/// worker 主循环：`mland-vol`（COM MTA；所有 Core Audio 接口只在本线程创建/使用）。
fn run_worker(shared: SharedPair) {
    unsafe {
        // 新线程，MTA 一定成功；S_FALSE（已初始化）也算成功，错误只忽略（后续调用会自行失败并走容错）。
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    // 诊断：把 worker 线程 id 打进日志 → 验收可用 `(Get-Process).Threads[].TotalProcessorTime`
    // 精确量「音量轮询」的**线程级** CPU，不受主线程抓屏/渲染波动的干扰。
    crate::logline!("vol worker started tid={}", unsafe { GetCurrentThreadId() });
    let mut ctx: Option<AudioCtx> = None;
    let mut proc_cache: HashMap<u32, ProcInfo> = HashMap::new();
    let mut rows: Vec<SessionRow> = Vec::new();
    let mut vols: Vec<ISimpleAudioVolume> = Vec::new();
    let mut matched: Vec<usize> = Vec::new();
    let mut target_epoch_seen = 0u64;
    let mut revalidate_epoch_seen = 0u64;
    let mut last_refresh: Option<Instant> = None;
    // 上次**全量枚举**时刻（None = 下一轮必须全量）。
    let mut last_full: Option<Instant> = None;
    let mut last_revalidate: Option<Instant> = None;
    let mut enum_fail = 0u32;
    // 当前匹配结果（便宜读路径更新 state 时要带同样的 method/count，避免覆盖成 None）。
    let mut cur_method = MatchMethod::None;
    let mut cur_count = 0usize;
    let mut init_backoff = K_INIT_BACKOFF_MIN;
    let mut log_target = RateLog::default();
    let mut log_write = RateLog::default();
    let mut log_error = RateLog::default();

    loop {
        // ---------------- 等待工作 ----------------
        let wake = {
            let (lock, cv) = &*shared;
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if g.stop {
                    return;
                }
                let now = Instant::now();
                let due_refresh = g.foreground
                    && g.target.is_some()
                    && last_refresh.map_or(true, |t| now.duration_since(t) >= K_REFRESH);
                let due_retry = g.retry_at.map_or(false, |t| now >= t);
                if g.target_epoch != target_epoch_seen
                    || g.revalidate_epoch != revalidate_epoch_seen
                    || g.pending.volume.is_some()
                    || g.pending.muted.is_some()
                    || due_refresh
                    || due_retry
                {
                    break;
                }
                // 没活就等：前台按 8Hz 定时醒，后台无限等（CPU≈0）。
                let mut wait: Option<Duration> = None;
                if g.foreground && g.target.is_some() {
                    let deadline = last_refresh.unwrap_or(now) + K_REFRESH;
                    wait = Some(
                        deadline
                            .saturating_duration_since(now)
                            .max(Duration::from_millis(1)),
                    );
                }
                if let Some(rt) = g.retry_at {
                    let d = rt
                        .saturating_duration_since(now)
                        .max(Duration::from_millis(1));
                    wait = Some(wait.map_or(d, |w| w.min(d)));
                }
                g = match wait {
                    Some(d) => cv
                        .wait_timeout(g, d)
                        .unwrap_or_else(|e| e.into_inner())
                        .0,
                    None => cv.wait(g).unwrap_or_else(|e| e.into_inner()),
                };
            }
            let target_changed = g.target_epoch != target_epoch_seen;
            target_epoch_seen = g.target_epoch;
            let revalidate = g.revalidate_epoch != revalidate_epoch_seen;
            revalidate_epoch_seen = g.revalidate_epoch;
            let pending = PendingWrite {
                volume: g.pending.volume.take(),
                muted: g.pending.muted.take(),
            };
            Wake {
                target: g.target.clone(),
                target_changed,
                revalidate,
                foreground: g.foreground,
                pending,
                last_write_at: g.last_write_at,
            }
        };

        // ---------------- 无 target：清空，回到等待 ----------------
        let Some(target) = wake.target else {
            rows.clear();
            vols.clear();
            matched.clear();
            last_refresh = Some(Instant::now());
            set_state(&shared, None, None, MatchMethod::None, 0);
            continue;
        };

        // ---------------- 懒初始化 Core Audio（失败退避，不刷日志） ----------------
        if wake.target_changed {
            // 旧 target 的会话接口立即作废（避免写/读到上一个 app 的会话）。
            rows.clear();
            vols.clear();
            matched.clear();
            last_full = None;
        }
        if ctx.is_none() {
            // 退避期内只等不重试（否则前台 8Hz 每轮都 cold-open 5.8ms，直接烧 CPU）。
            let retry_due = lock_shared(&shared)
                .retry_at
                .map_or(true, |t| Instant::now() >= t);
            if !retry_due {
                last_refresh = Some(Instant::now());
                continue;
            }
            match open_ctx() {
                Ok(c) => {
                    crate::logline!("vol ctx ready device={}", c.device_id);
                    ctx = Some(c);
                    init_backoff = K_INIT_BACKOFF_MIN;
                    proc_cache.clear();
                    last_full = None;
                    last_revalidate = Some(Instant::now());
                    set_retry(&shared, None);
                }
                Err(e) => {
                    if log_error.due(Duration::from_secs(5)) {
                        crate::logline!("vol ctx open failed: {e}");
                    }
                    set_retry(&shared, Some(Instant::now() + init_backoff));
                    init_backoff = init_backoff.saturating_mul(2).min(K_INIT_BACKOFF_MAX);
                    last_refresh = Some(Instant::now());
                    set_state(
                        &shared,
                        Some(target.as_str()),
                        Some(VolumeState::unavailable()),
                        MatchMethod::None,
                        0,
                    );
                    continue;
                }
            }
        }

        // ---------------- 默认端点重验（开卡 / 每 30s；设备热切换兜底） ----------------
        let now = Instant::now();
        let need_revalidate = wake.revalidate
            || (wake.foreground
                && last_revalidate.map_or(true, |t| now.duration_since(t) >= K_REVALIDATE));
        if need_revalidate {
            last_revalidate = Some(now);
            let endpoint = match ctx.as_ref() {
                Some(c) => Some(unsafe { current_endpoint_id(c) }),
                None => None,
            };
            if let Some(res) = endpoint {
                match res {
                    Ok(id) => {
                        let same = ctx
                            .as_ref()
                            .map_or(true, |c| id.eq_ignore_ascii_case(&c.device_id));
                        if !same {
                            match open_ctx() {
                                Ok(c) => {
                                    crate::logline!(
                                        "vol ctx rebuilt (default endpoint changed) device={}",
                                        c.device_id
                                    );
                                    ctx = Some(c);
                                    proc_cache.clear();
                                    rows.clear();
                                    vols.clear();
                                    matched.clear();
                                    last_full = None;
                                    last_revalidate = Some(Instant::now());
                                    set_retry(&shared, None);
                                }
                                Err(e) => {
                                    if log_error.due(Duration::from_secs(5)) {
                                        crate::logline!("vol ctx rebuild failed: {e}");
                                    }
                                    set_retry(
                                        &shared,
                                        Some(Instant::now() + K_INIT_BACKOFF_MIN),
                                    );
                                }
                            }
                        }
                    }
                    Err(e) => {
                        if log_error.due(Duration::from_secs(5)) {
                            crate::logline!("vol endpoint revalidate failed: {e}");
                        }
                    }
                }
            }
        }

        // ---------------- 读：8Hz 便宜读（只读已匹配会话）+ 1Hz 全量枚举 ----------------
        //
        // CPU 预算（阶段 2 验收 ≤0.3% 单核）：全量枚举 0.45~0.9ms 只在「换 target / 首次 /
        // 每 1s / 会话失效」做；8Hz 热路径只对已匹配会话 GetMasterVolume/GetMute（7~8µs/个）。
        let now = Instant::now();
        let refresh_due = wake.foreground
            && last_refresh.map_or(true, |t| now.duration_since(t) >= K_REFRESH);
        let full_due = last_full.map_or(true, |t| now.duration_since(t) >= K_FULL_REFRESH);
        // 无匹配会话时也必须周期性全量（发现 app 重新产生音频会话），否则 UI 永远置灰。
        let need_full = wake.target_changed || rows.is_empty() || matched.is_empty() || full_due;
        if need_full {
            let enum_out = match ctx.as_ref() {
                Some(c) => Some(enumerate_sessions(c, &mut proc_cache)),
                None => None,
            };
            if let Some(res) = enum_out {
                match res {
                    Ok((new_rows, new_vols)) => {
                        enum_fail = 0;
                        last_refresh = Some(Instant::now());
                        last_full = Some(Instant::now());
                        set_retry(&shared, None);
                        let (idx, method) = match_sessions(&new_rows, &target);
                        // 日志按**原始匹配数**报（Apple Music 是 3 个：App + LibraryServer×2）；
                        // 去重数（pid+aumid）只用于「匹配签名变化」判重，避免刷日志。
                        let count = idx.len();
                        let unique = matched_unique_count(&new_rows, &idx);
                        let mut st = build_state(&new_rows, &idx);
                        // 本地写入 300ms 内不信任轮询回读（保住乐观值，避免滑块抖）。
                        if let Some(lw) = wake.last_write_at {
                            if lw.elapsed() < K_WRITE_SUPPRESS && !wake.target_changed {
                                if let Some(prev) = get_state(&shared) {
                                    if prev.available {
                                        st.volume = prev.volume;
                                        st.muted = prev.muted;
                                    }
                                }
                            }
                        }
                        let sig =
                            format!("{}|{}", method.as_str(), matched_signature(&new_rows, &idx));
                        if log_target.due_or_changed(&sig, Duration::from_secs(10)) {
                            crate::logline!(
                                "vol target matched sessions={} raw={} method={}",
                                unique,
                                count,
                                method.as_str()
                            );
                            // 主会话证据：Apple Music 应选中 Active 且 peak 最高的 `!LibraryServer`。
                            if let Some(p) = pick_primary(&new_rows, &idx) {
                                crate::logline!(
                                    "vol primary pid={} exe={} state={} peak={:.4} vol={:.3}",
                                    new_rows[p].pid,
                                    if new_rows[p].exe_name.is_empty() {
                                        "-"
                                    } else {
                                        &new_rows[p].exe_name
                                    },
                                    new_rows[p].state,
                                    new_rows[p].peak,
                                    new_rows[p].volume
                                );
                            }
                        }
                        rows = new_rows;
                        vols = new_vols;
                        matched = idx;
                        cur_method = method;
                        cur_count = unique;
                        set_state(&shared, Some(target.as_str()), Some(st), method, unique);
                    }
                    Err(e) => {
                        enum_fail += 1;
                        last_refresh = Some(Instant::now());
                        last_full = None; // 下一轮再全量
                        if log_error.due(Duration::from_secs(5)) {
                            crate::logline!("vol enumerate failed: {e}");
                        }
                        if enum_fail >= 2 {
                            // 连续失败 → 整个上下文重建（设备切换/音频引擎重启兜底）。
                            ctx = None;
                            proc_cache.clear();
                            rows.clear();
                            vols.clear();
                            matched.clear();
                            set_state(
                                &shared,
                                Some(target.as_str()),
                                Some(VolumeState::unavailable()),
                                MatchMethod::None,
                                0,
                            );
                            set_retry(&shared, Some(Instant::now() + K_INIT_BACKOFF_MIN));
                        } else {
                            set_retry(
                                &shared,
                                Some(Instant::now() + Duration::from_millis(300)),
                            );
                        }
                    }
                }
            }
        } else if refresh_due {
            // 便宜读：只读已匹配会话的音量/静音。任一读成功即可用；全部失败 → 下一轮全量。
            last_refresh = Some(Instant::now());
            let primary = pick_primary(&rows, &matched);
            let mut primary_read: Option<(f32, bool)> = None;
            let mut first_read: Option<(f32, bool)> = None;
            for &i in &matched {
                let v = unsafe { vols[i].GetMasterVolume() }
                    .ok()
                    .and_then(sanitize_volume);
                let m = unsafe { vols[i].GetMute() }.ok().map(|b| b.as_bool());
                if let (Some(v), Some(m)) = (v, m) {
                    if first_read.is_none() {
                        first_read = Some((v, m));
                    }
                    if Some(i) == primary {
                        primary_read = Some((v, m));
                    }
                }
            }
            match primary_read.or(first_read) {
                Some((volume, muted)) => {
                    let mut st = VolumeState {
                        available: true,
                        volume,
                        muted,
                    };
                    // 本地写入 300ms 内同样不采纳回读（与全量路径一致，拖动不抖）。
                    if let Some(lw) = wake.last_write_at {
                        if lw.elapsed() < K_WRITE_SUPPRESS && !wake.target_changed {
                            if let Some(prev) = get_state(&shared) {
                                if prev.available {
                                    st.volume = prev.volume;
                                    st.muted = prev.muted;
                                }
                            }
                        }
                    }
                    set_state(
                        &shared,
                        Some(target.as_str()),
                        Some(st),
                        cur_method,
                        cur_count,
                    );
                }
                None => {
                    // 会话接口已失效（app 退出/引擎重启）→ 下一轮全量重建匹配。
                    last_full = None;
                }
            }
        }

        // ---------------- 写（对全部匹配会话写；drag 快速路径不重新枚举） ----------------
        if wake.pending.volume.is_some() || wake.pending.muted.is_some() {
            if matched.is_empty() {
                if log_error.due(Duration::from_secs(5)) {
                    crate::logline!("vol set dropped (no matched session)");
                }
            } else {
                let tried = matched.len();
                let mut ok_v = 0usize;
                let mut ok_m = 0usize;
                for &i in &matched {
                    if let Some(v) = wake.pending.volume {
                        if unsafe { vols[i].SetMasterVolume(v, std::ptr::null()) }.is_ok() {
                            ok_v += 1;
                        }
                    }
                    if let Some(m) = wake.pending.muted {
                        if unsafe { vols[i].SetMute(m, std::ptr::null()) }.is_ok() {
                            ok_m += 1;
                        }
                    }
                }
                if ok_v > 0 || ok_m > 0 {
                    // 乐观更新：本地值立即成为 UI 的显示值（真正生效 ~5~20ms，PROBE §4.5）。
                    let (lock, _cv) = &*shared;
                    let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(st) = g.state.as_mut() {
                        if let Some(v) = wake.pending.volume {
                            if ok_v > 0 {
                                st.volume = v;
                                st.available = true;
                            }
                        }
                        if let Some(m) = wake.pending.muted {
                            if ok_m > 0 {
                                st.muted = m;
                            }
                        }
                    }
                    g.last_write_at = Some(Instant::now());
                }
                let mut parts = Vec::new();
                if let Some(v) = wake.pending.volume {
                    parts.push(format!("v={v:.2} ok={ok_v}"));
                }
                if let Some(m) = wake.pending.muted {
                    parts.push(format!("muted={} ok={ok_m}", u8::from(m)));
                }
                if log_write.due(Duration::from_millis(1000)) {
                    crate::logline!("vol set {} tried={tried}", parts.join(" "));
                }
            }
        }
    }
}

// ==================================================================== 对外控制器（UI 线程）

/// 音量控制器：UI 线程只调这些方法（全部非阻塞；COM 在 worker 线程）。
pub struct VolumeController {
    shared: SharedPair,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl VolumeController {
    /// 创建控制器：只建共享状态 + 启动 worker（**不做 COM**，冷启动留到首次需要时）。
    pub fn new() -> Self {
        let shared: SharedPair = Arc::new((Mutex::new(SharedInner::default()), Condvar::new()));
        let w = Arc::clone(&shared);
        let worker = match thread::Builder::new()
            .name("mland-vol".into())
            .spawn(move || run_worker(w))
        {
            Ok(h) => Some(h),
            Err(e) => {
                crate::logline!("vol worker spawn failed: {e}");
                None
            }
        };
        Self {
            shared,
            worker: Mutex::new(worker),
        }
    }

    /// 传入当前播放器的 SMTC 标识（AUMID 或裸 exe 名）；换应用时重算会话匹配。
    ///
    /// 幂等：同 id（大小写无关）重复调用不会重算/唤醒；`""` = 清空 target（UI 显示"无播放器"）。
    pub fn set_target(&self, smtc_id: &str) {
        let id = smtc_id.trim();
        let (lock, cv) = &*self.shared;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        let want = if id.is_empty() { None } else { Some(id) };
        let same = match (g.target.as_deref(), want) {
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        g.target = want.map(str::to_string);
        g.target_epoch = g.target_epoch.wrapping_add(1);
        // 换应用：旧 app 的音量/静音、「刚写过」的抑制窗、以及待提交写入都不适用了。
        g.state = None;
        g.method = MatchMethod::None;
        g.matched = 0;
        g.last_write_at = None;
        g.retry_at = None;
        g.pending = PendingWrite::default();
        cv.notify_one();
    }

    /// 非阻塞读取当前音量（worker 已缓存；UI 每帧可调，~几十 ns）。
    ///
    /// `None` = 还没数据（未设 target / 刚换 target 正在重算）；
    /// `Some{available:false}` = 匹配不到该播放器的音频会话（UI **置灰且不显示数值**）。
    pub fn state(&self) -> Option<VolumeState> {
        let g = lock_shared(&self.shared);
        g.state
    }

    /// 设置音量 0..1（非阻塞：丢给 worker，拖动即提交）。
    ///
    /// 返回 `false` = 参数非法（NaN/∞）、无 target、或当前没有可用会话（UI 应已置灰）。
    /// 参数越界会 clamp 到 0..1；静音状态不受影响。
    pub fn set_volume(&self, v: f32) -> bool {
        let Some(v) = sanitize_volume(v) else {
            return false;
        };
        let (lock, cv) = &*self.shared;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if g.target.is_none() || !g.state.map_or(false, |s| s.available) {
            return false;
        }
        g.pending.volume = Some(v);
        cv.notify_one();
        true
    }

    /// 设置静音（非阻塞；与音量**完全独立**，不改变 `volume` 值）。
    ///
    /// 返回 `false` 条件同 [`Self::set_volume`]。
    pub fn set_muted(&self, m: bool) -> bool {
        let (lock, cv) = &*self.shared;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if g.target.is_none() || !g.state.map_or(false, |s| s.available) {
            return false;
        }
        g.pending.muted = Some(m);
        cv.notify_one();
        true
    }

    /// 前台门控：`true` = 卡片可见（8Hz 刷新音量）；`false` = 暂停刷新（worker 无限等，CPU≈0）。
    pub fn set_foreground(&self, on: bool) {
        let (lock, cv) = &*self.shared;
        let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
        if g.foreground == on {
            return;
        }
        g.foreground = on;
        if on {
            // 重新确认默认端点 + 立即刷一次（开卡瞬间就能看到正确音量）。
            g.revalidate_epoch = g.revalidate_epoch.wrapping_add(1);
        }
        cv.notify_one();
    }

    /// 诊断：最近一次匹配的（等级, 去重后会话数）。UI 日志用；无匹配 = `(MatchMethod::None, 0)`。
    pub fn match_info(&self) -> (MatchMethod, usize) {
        let g = lock_shared(&self.shared);
        (g.method, g.matched)
    }
}

impl Default for VolumeController {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for VolumeController {
    fn drop(&mut self) {
        {
            let (lock, cv) = &*self.shared;
            let mut g = lock.lock().unwrap_or_else(|e| e.into_inner());
            g.stop = true;
            cv.notify_all();
        }
        let handle = self
            .worker
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(h) = handle {
            // worker 最多在一次 COM 调用（最坏 ~14ms）后退出，join 不会卡住 UI 退出。
            let _ = h.join();
        }
    }
}

// ==================================================================== 单测（纯函数 + 真机）

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

    fn row(pid: u32, exe: &str, aumid: &str, state: i32) -> SessionRow {
        SessionRow {
            pid,
            exe_name: exe.to_string(),
            proc_aumid: aumid.to_string(),
            state,
            is_system: false,
            volume: 1.0,
            muted: false,
            peak: 0.0,
        }
    }

    // ---------- 纯函数：PackageFamilyName / 名字归一化 ----------

    #[test]
    fn pkg_family_extracts_prefix() {
        assert_eq!(
            pkg_family("AppleInc.AppleMusicWin_nzyj5cx40ttqa!App"),
            "AppleInc.AppleMusicWin_nzyj5cx40ttqa"
        );
        assert_eq!(
            pkg_family("AppleInc.AppleMusicWin_nzyj5cx40ttqa!LibraryServer"),
            "AppleInc.AppleMusicWin_nzyj5cx40ttqa"
        );
        // 同一包族的不同 AppId → 包族名相同（S2 匹配的核心）
        assert_eq!(
            pkg_family("A.B_c!App"),
            pkg_family("A.B_c!LibraryServer")
        );
        assert_eq!(pkg_family("A.B_c!App"), "A.B_c");
        // 无 '!'：整串；空串：空
        assert_eq!(pkg_family("powershell.exe"), "powershell.exe");
        assert_eq!(pkg_family(""), "");
    }

    #[test]
    fn aumid_app_name_extracts_package_name() {
        assert_eq!(
            aumid_app_name("AppleInc.AppleMusicWin_nzyj5cx40ttqa!App"),
            "AppleMusicWin"
        );
        assert_eq!(aumid_app_name("Contoso.Music_pfn!App"), "Music");
        assert_eq!(aumid_app_name("powershell.exe"), "exe");
        assert_eq!(aumid_app_name(""), "");
    }

    #[test]
    fn norm_name_strips_and_lowercases() {
        assert_eq!(norm_name("Apple Music Win!"), "applemusicwin");
        assert_eq!(norm_name("AMPLibraryAgent.exe"), "amplibraryagentexe");
        assert_eq!(norm_name("   "), "");
        assert_eq!(norm_name("中文 name"), "name");
    }

    // ---------- 纯函数：匹配优先级 ----------

    #[test]
    fn s0_exe_name_matches_case_insensitively() {
        let rows = vec![
            row(100, "spotify.EXE", "", 0),
            row(200, "chrome.exe", "", 0),
        ];
        let (idx, m) = match_sessions(&rows, "Spotify.exe");
        assert_eq!(m, MatchMethod::ExeName);
        assert_eq!(idx, vec![0]);
    }

    #[test]
    fn s1_aumid_exact_match() {
        let aumid = "AppleInc.AppleMusicWin_nzyj5cx40ttqa!App";
        let rows = vec![
            row(1, "other.exe", "", 0),
            row(2, "AppleMusic.exe", aumid, 1),
        ];
        let (idx, m) = match_sessions(&rows, aumid);
        assert_eq!(m, MatchMethod::AumidExact);
        assert_eq!(idx, vec![1]);
    }

    #[test]
    fn s2_apple_music_real_case_two_sessions() {
        // 本机实测：SMTC `…!App`，音频会话进程 `…!LibraryServer`，同一 pid 两个会话（PROBE §2/§4.7）
        let target = "AppleInc.AppleMusicWin_nzyj5cx40ttqa!App";
        let rows = vec![
            row(1, "powershell.exe", "", 0),
            row(
                23716,
                "AMPLibraryAgent.exe",
                "AppleInc.AppleMusicWin_nzyj5cx40ttqa!LibraryServer",
                1,
            ),
            row(
                23716,
                "AMPLibraryAgent.exe",
                "AppleInc.AppleMusicWin_nzyj5cx40ttqa!LibraryServer",
                0,
            ),
            row(99, "msedge.exe", "", 0),
        ];
        let (idx, m) = match_sessions(&rows, target);
        assert_eq!(m, MatchMethod::PkgFamily, "Apple Music 必须走 S2 包族匹配");
        assert_eq!(idx, vec![1, 2], "同 pid 的两个会话都应匹配到");
        // 写全部、计数去重
        assert_eq!(matched_unique_count(&rows, &idx), 1);
        // 主会话优先 Active（index 1）
        assert_eq!(pick_primary(&rows, &idx), Some(1));
        let st = build_state(&rows, &idx);
        assert!(st.available);
    }

    #[test]
    fn union_s1_s2_apple_music_real_case() {
        // 本机实测（Apple Music 播放中）：
        //   pid=11544 AppleMusic.exe       !App           Inactive vol=0.345 peak=0     ← SMTC 给的是这个
        //   pid=36644 AMPLibraryAgent.exe  !LibraryServer Inactive vol=1.000 peak=0
        //   pid=36644 AMPLibraryAgent.exe  !LibraryServer Active   vol=1.000 peak=0.12 ← 真正出声
        // 旧实现只匹配 S1（!App）→ 写了个不发声的会话 → 听感音量不变。
        let target = "AppleInc.AppleMusicWin_nzyj5cx40ttqa!App";
        let mut app = row(
            11544,
            "AppleMusic.exe",
            "AppleInc.AppleMusicWin_nzyj5cx40ttqa!App",
            0,
        );
        app.volume = 0.345;
        let lib_inactive = row(
            36644,
            "AMPLibraryAgent.exe",
            "AppleInc.AppleMusicWin_nzyj5cx40ttqa!LibraryServer",
            0,
        );
        let mut lib_active = row(
            36644,
            "AMPLibraryAgent.exe",
            "AppleInc.AppleMusicWin_nzyj5cx40ttqa!LibraryServer",
            K_STATE_ACTIVE,
        );
        lib_active.peak = 0.1225;
        let rows = vec![
            row(1, "msedge.exe", "", 0),
            app,
            lib_inactive,
            lib_active,
        ];
        let (idx, m) = match_sessions(&rows, target);
        assert_eq!(m, MatchMethod::UnionS1S2, "S1 命中时必须把同包族会话并入（S1∪S2）");
        assert_eq!(idx, vec![1, 2, 3], "必须匹配 3 个：App + LibraryServer×2");
        // 主会话 = Active 且 peak 最高 → LibraryServer 的 Active 会话（不是 !App）
        assert_eq!(pick_primary(&rows, &idx), Some(3));
        let st = build_state(&rows, &idx);
        assert!(st.available);
        assert_eq!(st.volume, 1.0, "读的是真正出声的 LibraryServer 会话（不是 !App 的 0.345）");
        // 日志计数：原始匹配 3 个；`(pid,aumid)` 去重后 2 个（同 pid 的两个 LibraryServer）
        assert_eq!(idx.len(), 3);
        assert_eq!(matched_unique_count(&rows, &idx), 2);
    }

    #[test]
    fn priority_s1_keeps_pfn_siblings() {
        // 同一 target：一个会话 AUMID 全等（S1），一个只同包族（S2）→ 并集，不再只取 S1
        let target = "AppleInc.AppleMusicWin_nzyj5cx40ttqa!App";
        let rows = vec![
            row(
                1,
                "AMPLibraryAgent.exe",
                "AppleInc.AppleMusicWin_nzyj5cx40ttqa!App",
                1,
            ),
            row(
                2,
                "AMPLibraryAgent.exe",
                "AppleInc.AppleMusicWin_nzyj5cx40ttqa!LibraryServer",
                1,
            ),
        ];
        let (idx, m) = match_sessions(&rows, target);
        assert_eq!(m, MatchMethod::UnionS1S2);
        assert_eq!(idx, vec![0, 1]);
    }

    #[test]
    fn priority_s0_wins_over_s1() {
        // target 是裸 exe 名：先按 exe 名命中（S0），不会退化成与会话 AUMID 全等比较
        let rows = vec![
            row(1, "foo.exe", "", 0),
            row(2, "bar.exe", "foo.exe", 0),
        ];
        let (idx, m) = match_sessions(&rows, "foo.exe");
        assert_eq!(m, MatchMethod::ExeName);
        assert_eq!(idx, vec![0]);
    }

    #[test]
    fn system_sounds_and_pid0_pid4_excluded() {
        let mut sys = row(50, "powershell.exe", "", 1);
        sys.is_system = true;
        let rows = vec![
            sys,
            row(0, "powershell.exe", "", 1),
            row(4, "powershell.exe", "", 1),
            row(51, "powershell.exe", "", 1),
        ];
        let (idx, m) = match_sessions(&rows, "powershell.exe");
        assert_eq!(m, MatchMethod::ExeName);
        assert_eq!(idx, vec![3], "系统声音会话 / pid 0 / pid 4 都必须排除");
    }

    #[test]
    fn no_match_returns_none() {
        let rows = vec![row(1, "msedge.exe", "", 0), row(2, "explorer.exe", "", 0)];
        let (idx, m) = match_sessions(&rows, "AppleInc.AppleMusicWin_nzyj5cx40ttqa!App");
        assert!(idx.is_empty());
        assert_eq!(m, MatchMethod::None);
    }

    #[test]
    fn empty_inputs_are_safe() {
        assert_eq!(match_sessions(&[], "Spotify.exe"), (Vec::new(), MatchMethod::None));
        let rows = vec![row(1, "spotify.exe", "", 0)];
        assert_eq!(match_sessions(&rows, ""), (Vec::new(), MatchMethod::None));
        assert_eq!(match_sessions(&rows, "   "), (Vec::new(), MatchMethod::None));
        // 空 exe 名/空 aumid 的会话不该被子串匹配误伤
        let blank = vec![row(3, "", "", 0)];
        assert_eq!(match_sessions(&blank, "Spotify.exe"), (Vec::new(), MatchMethod::None));
    }

    #[test]
    fn s3_name_heuristic_for_packaged_target() {
        // 打包 target（含 '!'），exe 名包含包名 → 低置信 S3
        let rows = vec![row(1, "MusicApp.exe", "", 0)];
        let (idx, m) = match_sessions(&rows, "Contoso.MusicApp_pfn!App");
        assert_eq!(m, MatchMethod::NameHeuristic);
        assert_eq!(idx, vec![0]);
    }

    #[test]
    fn s4_short_name_prefix_for_packaged_target() {
        // 短名（<4 字符）走 S4 前缀；不会因为 S3 长度门槛而漏掉
        let rows = vec![row(1, "vlc.exe", "", 0)];
        let (idx, m) = match_sessions(&rows, "VideoLAN.VLC_pfn!App");
        assert_eq!(m, MatchMethod::Prefix);
        assert_eq!(idx, vec![0]);
    }

    #[test]
    fn s3_s4_disabled_for_bare_exe_target() {
        // 裸 exe target 的 aumid_app_name 会退化成 "exe"，启发式必须关闭（否则误控一堆会话）
        let rows = vec![row(1, "unknownhelper.exe", "", 0)];
        let (idx, m) = match_sessions(&rows, "unknown.exe");
        assert!(idx.is_empty(), "裸 exe 名不得走名字启发");
        assert_eq!(m, MatchMethod::None);
    }

    // ---------- 纯函数：音量 clamp / 主会话 / 状态构造 ----------

    #[test]
    fn sanitize_volume_clamps_and_rejects_non_finite() {
        assert_eq!(sanitize_volume(0.5), Some(0.5));
        assert_eq!(sanitize_volume(-0.25), Some(0.0));
        assert_eq!(sanitize_volume(1.5), Some(1.0));
        assert_eq!(sanitize_volume(0.0), Some(0.0));
        assert_eq!(sanitize_volume(1.0), Some(1.0));
        assert_eq!(sanitize_volume(f32::NAN), None);
        assert_eq!(sanitize_volume(f32::INFINITY), None);
        assert_eq!(sanitize_volume(f32::NEG_INFINITY), None);
    }

    #[test]
    fn pick_primary_prefers_active_then_non_expired_then_first() {
        let rows = vec![
            row(1, "a.exe", "", 0),          // Inactive
            row(2, "a.exe", "", K_STATE_ACTIVE), // Active
            row(3, "a.exe", "", 0),
        ];
        assert_eq!(pick_primary(&rows, &[0, 1, 2]), Some(1));

        let no_active = vec![row(1, "a.exe", "", 0), row(2, "a.exe", "", 0)];
        assert_eq!(pick_primary(&no_active, &[0, 1]), Some(0));

        let expired = vec![
            row(1, "a.exe", "", K_STATE_EXPIRED),
            row(2, "a.exe", "", 0),
        ];
        assert_eq!(pick_primary(&expired, &[0, 1]), Some(1));

        assert_eq!(pick_primary(&[], &[]), None);
        assert_eq!(pick_primary(&rows, &[]), None);
    }

    #[test]
    fn pick_primary_prefers_highest_peak() {
        // Active 中 peak 最高者优先（Apple Music: 多个 LibraryServer，真正出声的是 peak>0 的）
        let mut a = row(1, "a.exe", "", K_STATE_ACTIVE);
        a.peak = 0.10;
        let mut b = row(2, "a.exe", "", K_STATE_ACTIVE);
        b.peak = 0.30;
        let mut c = row(3, "a.exe", "", K_STATE_ACTIVE);
        c.peak = 0.20;
        let rows = vec![a, b, c];
        assert_eq!(pick_primary(&rows, &[0, 1, 2]), Some(1));
        // peak 相同时取靠前者（确定性）
        let rows2 = vec![
            row(1, "a.exe", "", K_STATE_ACTIVE),
            row(2, "a.exe", "", K_STATE_ACTIVE),
        ];
        assert_eq!(pick_primary(&rows2, &[0, 1]), Some(0));
        // 无 Active 时在非 Expired 中按 peak 最高挑（Apple Music paused 时也能读到发声会话）
        let mut i0 = row(1, "a.exe", "", 0);
        i0.peak = 0.0;
        let mut i1 = row(2, "a.exe", "", 0);
        i1.peak = 0.15;
        let rows3 = vec![i0, i1];
        assert_eq!(pick_primary(&rows3, &[0, 1]), Some(1));
        // Expired 会话即使 peak 高也不参与第二轮
        let mut exp = row(3, "a.exe", "", K_STATE_EXPIRED);
        exp.peak = 0.9;
        let rows4 = vec![exp, row(4, "a.exe", "", 0)];
        assert_eq!(pick_primary(&rows4, &[0, 1]), Some(1));
    }

    #[test]
    fn build_state_muted_is_independent_of_volume() {
        let mut r = row(1, "a.exe", "", 1);
        r.volume = 0.5;
        r.muted = true;
        let st = build_state(&[r], &[0]);
        assert!(st.available);
        assert_eq!(st.volume, 0.5, "静音不应把音量值改掉");
        assert!(st.muted);
    }

    #[test]
    fn build_state_volume_zero_does_not_imply_muted() {
        let mut r = row(1, "a.exe", "", 1);
        r.volume = 0.0;
        r.muted = false;
        let st = build_state(&[r], &[0]);
        assert!(st.available);
        assert_eq!(st.volume, 0.0);
        assert!(!st.muted, "拉到 0 不等于静音（两者独立）");
    }

    #[test]
    fn build_state_unavailable_without_matched_sessions() {
        let rows = vec![row(1, "a.exe", "", 1)];
        let st = build_state(&rows, &[]);
        assert!(!st.available);
        assert_eq!(st.volume, 0.0);
        assert!(!st.muted);
    }

    #[test]
    fn build_state_falls_back_to_readable_session() {
        // 主会话（Active）音量读失败（NaN），另一个可读 → 仍然可用并取可读值
        let mut bad = row(1, "a.exe", "", 1);
        bad.volume = f32::NAN;
        let mut good = row(2, "a.exe", "", 0);
        good.volume = 0.25;
        let st = build_state(&[bad, good], &[0, 1]);
        assert!(st.available);
        assert_eq!(st.volume, 0.25);
    }

    #[test]
    fn matched_counts_dedupe_pid_aumid() {
        let rows = vec![
            row(23716, "a.exe", "Pkg!LibraryServer", 1),
            row(23716, "a.exe", "Pkg!LibraryServer", 0),
            row(888, "a.exe", "Pkg!Other", 0),
        ];
        let (idx, m) = match_sessions(&rows, "Pkg!LibraryServer");
        // 并集语义：S1 命中 `Pkg!LibraryServer`，同包族（`Pkg`）的 `Pkg!Other` 也会并入。
        assert_eq!(m, MatchMethod::UnionS1S2);
        assert_eq!(idx, vec![0, 1, 2], "S1 命中 + 同包族会话 = 3 个");
        assert_eq!(matched_unique_count(&rows, &idx), 2);
        let sig = matched_signature(&rows, &idx);
        // signature 按稳定 key 排序（pid 升序 + aumid 字典序），与插入顺序无关。
        // pid 升序（888 在 23716 前）+ aumid 字典序；用行内值拼期望，避免手写大小写误差。
        let expected = format!(
            "888:{};23716:{}",
            rows[2].proc_aumid.to_ascii_lowercase(),
            rows[0].proc_aumid.to_ascii_lowercase()
        );
        assert_eq!(sig, expected);
    }

    // ---------- 控制器（无 target 的快速路径，不碰真机） ----------

    #[test]
    fn controller_without_target_is_safe() {
        let ctl = VolumeController::new();
        assert_eq!(ctl.state(), None);
        assert!(!ctl.set_volume(0.5), "无 target 不能接受写入");
        assert!(!ctl.set_muted(true), "无 target 不能接受静音");
        assert_eq!(ctl.match_info(), (MatchMethod::None, 0));
        ctl.set_target("");
        ctl.set_foreground(true);
        ctl.set_foreground(false);
        assert_eq!(ctl.state(), None);
    }

    // ---------- 真机（#[ignore]）：Apple Music 会话音量 roundtrip ----------

    /// 抑制窗（300ms）+ 至少一轮 8Hz 轮询后的**设备回读**（不是乐观缓存）。
    fn readback_after_suppress<F: Fn(&VolumeState) -> bool>(
        ctl: &VolumeController,
        timeout: Duration,
        pred: F,
    ) -> Option<VolumeState> {
        std::thread::sleep(K_WRITE_SUPPRESS + Duration::from_millis(250));
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(st) = ctl.state() {
                if pred(&st) {
                    return Some(st);
                }
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// 当前 SMTC 会话的 AppId（优先 Apple Music；没有 SMTC 就退回本机实测的 Apple Music AUMID）。
    fn real_target() -> String {
        use windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager as SmsManager;
        let mut ids: Vec<String> = Vec::new();
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        if let Ok(op) = SmsManager::RequestAsync() {
            if let Ok(mgr) = op.get() {
                if let Ok(sessions) = mgr.GetSessions() {
                    let n = sessions.Size().unwrap_or(0);
                    for i in 0..n {
                        if let Ok(s) = sessions.GetAt(i) {
                            if let Ok(id) = s.SourceAppUserModelId() {
                                ids.push(id.to_string_lossy());
                            }
                        }
                    }
                }
            }
        }
        ids.iter()
            .find(|id| id.to_ascii_lowercase().contains("applemusic"))
            .cloned()
            .or_else(|| ids.first().cloned())
            .unwrap_or_else(|| "AppleInc.AppleMusicWin_nzyj5cx40ttqa!App".to_string())
    }

    #[test]
    #[ignore = "真机测试：需要本机有正在运行的 SMTC 播放器（Apple Music）"]
    fn vol_real_apple_music_roundtrip() {
        let target = real_target();
        println!("[vol-real] SMTC 目标 = {target}");
        let ctl = VolumeController::new();
        ctl.set_target(&target);
        ctl.set_foreground(true);

        // 1) 等首次匹配（懒初始化 COM + 枚举，冷启动 ~6ms，留 3s 余量）
        let deadline = Instant::now() + Duration::from_secs(3);
        let st = loop {
            if let Some(st) = ctl.state() {
                break Some(st);
            }
            if Instant::now() >= deadline {
                break None;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let Some(st) = st else {
            panic!("[vol-real] 3 秒内未拿到音量状态（worker/COM 失败？）");
        };
        let (method, n) = ctl.match_info();
        println!(
            "[vol-real] state available={} volume={:.4} muted={} method={} sessions={n}",
            st.available,
            st.volume,
            st.muted,
            method.as_str()
        );
        assert!(st.available, "[vol-real] 匹配不到会话：{target} 无音频会话？");
        assert_ne!(method, MatchMethod::None);
        if target.to_ascii_lowercase().contains("applemusic") {
            // S1（!App）与 S2（!LibraryServer…）都命中时必须是并集；只有一种命中也接受。
            assert!(
                matches!(method, MatchMethod::UnionS1S2 | MatchMethod::PkgFamily | MatchMethod::AumidExact),
                "Apple Music 必须走 S1/S2/并集匹配，实际 {}",
                method.as_str()
            );
            assert!(n >= 1, "Apple Music 至少有 1 个音频会话");
        }

        let (orig_v, orig_m) = (st.volume, st.muted);
        println!("[vol-real] 原值 volume={orig_v:.4} muted={orig_m}");

        // 2) 设 0.5 / 0.0 / 1.0，每个都等抑制窗过期后从设备回读
        for want in [0.5f32, 0.0, 1.0] {
            assert!(ctl.set_volume(want), "[vol-real] set_volume({want}) 被拒绝");
            match readback_after_suppress(&ctl, Duration::from_secs(3), |s| {
                (s.volume - want).abs() <= 0.01
            }) {
                Some(s) => println!(
                    "[vol-real] set {want:.2} -> 设备回读 {:.4}（available={}）",
                    s.volume, s.available
                ),
                None => panic!("[vol-real] set {want:.2} 回读不匹配：{:?}", ctl.state()),
            }
        }

        // 3) 静音与音量独立：先 0.5，再静音 → muted=true 且 volume 仍 0.5
        assert!(ctl.set_volume(0.5));
        assert!(
            readback_after_suppress(&ctl, Duration::from_secs(3), |s| (s.volume - 0.5).abs() <= 0.01)
                .is_some(),
            "[vol-real] 0.5 未生效"
        );
        assert!(ctl.set_muted(true));
        let st = readback_after_suppress(&ctl, Duration::from_secs(3), |s| s.muted)
            .expect("[vol-real] 静音未生效");
        println!(
            "[vol-real] muted=true 后 volume={:.4} muted={}（音量值应保持 0.5）",
            st.volume, st.muted
        );
        assert!(
            (st.volume - 0.5).abs() <= 0.02,
            "静音不应改变音量数值：{}",
            st.volume
        );
        assert!(ctl.set_muted(false));
        let st = readback_after_suppress(&ctl, Duration::from_secs(3), |s| !s.muted)
            .expect("[vol-real] 取消静音未生效");
        println!("[vol-real] muted=false 后 volume={:.4} muted={}", st.volume, st.muted);

        // 4) 恢复原值
        assert!(ctl.set_volume(orig_v), "[vol-real] 恢复音量失败");
        assert!(ctl.set_muted(orig_m), "[vol-real] 恢复静音状态失败");
        let st = readback_after_suppress(&ctl, Duration::from_secs(3), |s| {
            (s.volume - orig_v).abs() <= 0.02 && s.muted == orig_m
        })
        .expect("[vol-real] 恢复原值回读失败");
        println!(
            "[vol-real] 已恢复 volume={:.4} muted={}（可用={}）",
            st.volume, st.muted, st.available
        );
        ctl.set_foreground(false);
    }

    /// Apple Music 多会话并集真机验证（**不需要 SMTC 会话/播放**，直接按 SMTC AUMID 定向）：
    /// 1) S1∪S2：target=`!App` 时实际匹配 `!App` + 同包族 `!LibraryServer`（播放时还有第二个 LibraryServer）；
    /// 2) 写音量对**所有**同包族会话生效（外部 `probe-vol sessions` 可交叉验证）；
    /// 3) `MLAND_VOL_UNION_HOLD_SECS=N` 时把音量保持 0.2 N 秒给外部 probe 留窗口，结束自动恢复原值。
    #[test]
    #[ignore = "真机：需要 Apple Music 进程产生 App + LibraryServer 音频会话"]
    fn vol_real_union_apple_music_writes_all_sessions() {
        const TARGET: &str = "AppleInc.AppleMusicWin_nzyj5cx40ttqa!App";
        let ctl = VolumeController::new();
        ctl.set_target(TARGET);
        ctl.set_foreground(true);
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut first = None;
        while Instant::now() < deadline {
            if let Some(s) = ctl.state() {
                first = Some(s);
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let Some(st) = first else {
            panic!("[vol-union] 3 秒内未拿到音量状态");
        };
        let (method, n) = ctl.match_info();
        println!(
            "[vol-union] target={TARGET} available={} volume={:.4} method={} sessions={n}",
            st.available, st.volume, method.as_str()
        );
        if !st.available {
            println!("[vol-union] SKIP：当前没有 Apple Music 音频会话（app 未运行）");
            return;
        }
        assert!(
            matches!(
                method,
                MatchMethod::UnionS1S2 | MatchMethod::PkgFamily | MatchMethod::AumidExact
            ),
            "匹配等级异常: {}",
            method.as_str()
        );
        if method == MatchMethod::UnionS1S2 {
            assert!(n >= 2, "并集应至少匹配 2 个会话，实际 {n}");
        }
        let orig = st.volume;
        assert!(ctl.set_volume(0.2), "[vol-union] set_volume(0.2) 被拒绝");
        let st = readback_after_suppress(&ctl, Duration::from_secs(3), |s| {
            (s.volume - 0.2).abs() <= 0.01
        })
        .expect("[vol-union] 0.2 设备回读失败");
        println!(
            "[vol-union] set 0.20 -> 主会话回读 {:.3}（method={} sessions={n}）",
            st.volume,
            method.as_str()
        );
        let hold: u64 = std::env::var("MLAND_VOL_UNION_HOLD_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0)
            .min(60);
        if hold > 0 {
            println!("[vol-union] HOLDING at 0.20 for {hold}s（外部 probe-vol sessions 验证窗口）");
            std::thread::sleep(Duration::from_secs(hold));
            println!("[vol-union] hold done");
        }
        assert!(ctl.set_volume(orig), "[vol-union] 恢复音量失败");
        let st = readback_after_suppress(&ctl, Duration::from_secs(3), |s| {
            (s.volume - orig).abs() <= 0.02
        })
        .expect("[vol-union] 恢复原值回读失败");
        println!("[vol-union] restored {:.3}", st.volume);
        ctl.set_foreground(false);
    }
}