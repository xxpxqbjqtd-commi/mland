//! Desktop Duplication 抓屏 + 自捕获排除。
//!
//! 与 island-v3/src/main.cpp 的抓屏部分逐条等价：
//!   - 33ms 抓屏节拍由 main.rs 的 WM_TIMER 驱动（本模块只负责单次抓取）；
//!   - 每次拿到 dup 帧整块拷到 g_desktop（最近一帧桌面），岛区域纹理再从它按
//!     当前窗口矩形 CopySubresourceRegion 重填 —— 改尺寸/移动时没有新帧也能填；
//!   - 桌面静止时 dup 不交付，复用上一帧；首帧才退回 BitBlt 一次；
//!   - 自捕获排除：SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE) +
//!     SetWindowCompositionAttribute(WCA_EXCLUDED_FROM_DDA=24)，任一条生效即可；

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::core::{Interface, BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11ShaderResourceView, ID3D11Texture2D,
    D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter, IDXGIDevice, IDXGIOutput, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
    DXGI_ERROR_ACCESS_DENIED, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_DEVICE_HUNG,
    DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, DXGI_ERROR_NOT_CURRENTLY_AVAILABLE,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTPUT_DESC,
};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW,
    MonitorFromWindow, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, CAPTUREBLT,
    DIB_RGB_COLORS, HDC, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST, SRCCOPY,
};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE};

use crate::util::{qpc, qpc_freq, tick64};
use crate::logline;

const WCA_EXCLUDED_FROM_DDA: u32 = 24;



#[repr(C)]
struct CompositionData {
    attribute: u32,
    data: *mut c_void,
    size: usize,
}

type SetWindowCompositionAttributeFn =
    unsafe extern "system" fn(HWND, *mut CompositionData) -> BOOL;

/// 供 --probe-log 用的读回均值。
struct ProbeState {
    staging: Option<ID3D11Texture2D>,
    w: u32,
    h: u32,
}

/// v0.5.11：7 块 patch 的小读回采样器（staging 复用；格式随抓屏帧：BGRA8 / HDR RGBA16F）。
pub struct LumaSampler {
    staging: Option<ID3D11Texture2D>,
    format: DXGI_FORMAT,
    slots: u32,
    /// 上一轮已提交 Copy 的 patch 尺寸（Map 后按它读像素）。
    pending_dims: Vec<(u32, u32)>,
    /// 上一轮是否已提交（下一轮才 Map）。
    pending: bool,
}

impl LumaSampler {
    pub fn new() -> LumaSampler {
        LumaSampler { staging: None, format: DXGI_FORMAT(0), slots: 0, pending_dims: Vec::new(), pending: false }
    }

    /// 每块 patch 的 staging 槽位尺寸（device px，正好容纳 24×24 的 patch；2.0 DPI 下 12 DIP=24px）。
    const SLOT: u32 = 32;

    pub fn sample(
        &mut self,
        context: &ID3D11DeviceContext,
        device: &ID3D11Device,
        src: &ID3D11Texture2D,
        patches: &[[u32; 4]],
    ) -> Option<Vec<f32>> {
        // 延迟读回（v0.5.11）：本节**先 Map 上一轮已拷好的 staging**（GPU 早已完成，Map ~µs），
        // 再提交本轮 Copy。这样 5Hz 采样不会因 Map 同步等待 GPU 而 stall ~0.4ms。
        let prev = self.read_pending(context);
        if patches.is_empty() {
            return prev;
        }
        let mut desc = unsafe { std::mem::zeroed::<D3D11_TEXTURE2D_DESC>() };
        unsafe { src.GetDesc(&mut desc) };
        let format = desc.Format;
        let is_bgra = format == DXGI_FORMAT_B8G8R8A8_UNORM;
        let is_hdr = format == DXGI_FORMAT_R16G16B16A16_FLOAT;
        if !is_bgra && !is_hdr {
            return prev;
        }
        let slots = patches.len() as u32;
        if self.staging.is_none() || self.format != format || self.slots != slots {
            self.staging = None;
            self.pending = false;
            let mut sd = desc;
            sd.Width = slots * Self::SLOT;
            sd.Height = Self::SLOT;
            sd.MipLevels = 1;
            sd.ArraySize = 1;
            sd.Usage = D3D11_USAGE_STAGING;
            sd.BindFlags = 0;
            sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            sd.MiscFlags = 0;
            let mut staging: Option<ID3D11Texture2D> = None;
            if unsafe { device.CreateTexture2D(&sd, None, Some(&mut staging)) }.is_err() {
                return prev;
            }
            self.staging = staging;
            self.format = format;
            self.slots = slots;
        }
        let Some(staging) = self.staging.as_ref() else { return prev };
        let mut dims = Vec::with_capacity(patches.len());
        for (i, p) in patches.iter().enumerate() {
            let [x, y, w, h] = *p;
            if w == 0 || h == 0 || w > Self::SLOT || h > Self::SLOT {
                self.pending = false;
                return prev;
            }
            if x + w > desc.Width || y + h > desc.Height {
                self.pending = false;
                return prev;
            }
            let bx = D3D11_BOX {
                left: x,
                top: y,
                front: 0,
                right: x + w,
                bottom: y + h,
                back: 1,
            };
            unsafe {
                context.CopySubresourceRegion(
                    staging,
                    0,
                    i as u32 * Self::SLOT,
                    0,
                    0,
                    src,
                    0,
                    Some(&bx),
                )
            };
            dims.push((w, h));
        }
        self.pending_dims = dims;
        self.pending = true;
        prev
    }

    /// 读取上一轮已提交的 staging（Map → 逐 patch 求平均 Y → Unmap）。没有 pending 返回 None。
    fn read_pending(&mut self, context: &ID3D11DeviceContext) -> Option<Vec<f32>> {
        if !self.pending {
            return None;
        }
        self.pending = false;
        let staging = self.staging.as_ref()?;
        let dims = std::mem::take(&mut self.pending_dims);
        let mut desc = unsafe { std::mem::zeroed::<D3D11_TEXTURE2D_DESC>() };
        unsafe { staging.GetDesc(&mut desc) };
        let is_hdr = desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT;
        let mut mapped = unsafe { std::mem::zeroed::<D3D11_MAPPED_SUBRESOURCE>() };
        if unsafe { context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }.is_err() {
            return None;
        }
        let mut out = Vec::with_capacity(dims.len());
        unsafe {
            let base = mapped.pData as *const u8;
            let row_pitch = mapped.RowPitch as usize;
            for (i, (w, h)) in dims.iter().enumerate() {
                let sx = i * Self::SLOT as usize * if is_hdr { 8 } else { 4 };
                let mut sum = 0.0f64;
                let mut n = 0u32;
                for yy in 0..*h as usize {
                    let row = base.add(yy * row_pitch + sx);
                    for xx in 0..*w as usize {
                        if !is_hdr {
                            let q = row.add(xx * 4);
                            let b = *q as u8;
                            let g = *q.add(1) as u8;
                            let r = *q.add(2) as u8;
                            sum += crate::content_theme::luma_rgb(r, g, b) as f64;
                        } else {
                            let q = row.add(xx * 8) as *const u16;
                            let r = half_to_f32(*q);
                            let g = half_to_f32(*q.add(1));
                            let b = half_to_f32(*q.add(2));
                            sum += crate::content_theme::luma_linear(r, g, b) as f64;
                        }
                        n += 1;
                    }
                }
                out.push(if n == 0 { 0.0 } else { (sum / n as f64) as f32 });
            }
            context.Unmap(staging, 0);
        }
        Some(out)
    }
}

/// half-float（IEEE 754 binary16）→ f32（HDR 抓屏帧的 R16G16B16A16_FLOAT）。
fn half_to_f32(bits: u16) -> f32 {
    let sign = ((bits >> 15) & 0x1) as u32;
    let exp = ((bits >> 10) & 0x1f) as u32;
    let mant = (bits & 0x3ff) as u32;
    let f = if exp == 0 {
        if mant == 0 {
            0.0
        } else {
            (mant as f32 / 1024.0) * 2.0f32.powi(-14)
        }
    } else if exp == 0x1f {
        if mant == 0 {
            f32::INFINITY
        } else {
            f32::NAN
        }
    } else {
        (1.0 + mant as f32 / 1024.0) * 2.0f32.powi(exp as i32 - 15)
    };
    if sign == 1 {
        -f
    } else {
        f
    }
}

/// v0.12.3：HDR 抓屏帧（`R16G16B16A16_FLOAT`，scRGB 线性）→ SDR sRGB u8 的 65536 项 LUT。
///
/// 用户环境的 DDA 会在 **FLOAT(HDR) 与 BGRA(SDR) 帧之间逐帧切换**；FLOAT 帧若按原值直接给玻璃采样，
/// 线性值会比 sRGB 显示暗很多（灰→暗灰、暗场→近黑），表现为"发灰变暗 / 整片玻璃变黑一瞬"。
/// 这里统一转成 sRGB BGRA（与 BGRA 帧观感一致）。
fn hdr_srgb_lut() -> &'static [u8; 65536] {
    static LUT: OnceLock<[u8; 65536]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut out = [0u8; 65536];
        for (i, slot) in out.iter_mut().enumerate() {
            let v = half_to_f32(i as u16);
            let c = if v.is_nan() {
                0.0f32
            } else {
                v.clamp(0.0, 1.0)
            };
            let s = if c <= 0.003_130_8 {
                12.92 * c
            } else {
                1.055 * c.powf(1.0 / 2.4) - 0.055
            };
            *slot = (s * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
        }
        out
    })
}

/// 反向 LUT：sRGB u8 → 线性 half（诊断自测 `--test-hdr-frames` 用，正向 LUT 的逆）。
fn bgra_to_hdr_lut() -> &'static [u16; 256] {
    static LUT: OnceLock<[u16; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut out = [0u16; 256];
        for (i, slot) in out.iter_mut().enumerate() {
            let s = i as f32 / 255.0;
            let lin = if s <= 0.040_45 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            };
            *slot = f32_to_half(lin);
        }
        out
    })
}

/// f32 → IEEE 754 binary16（仅诊断自测用；输入为 0..1 线性值）。
fn f32_to_half(v: f32) -> u16 {
    let x = v.to_bits();
    let sign = ((x >> 16) & 0x8000) as u16;
    let exp = ((x >> 23) & 0xff) as i32 - 127 + 15;
    let mant = (x >> 13) & 0x3ff;
    if exp <= 0 {
        if exp < -10 {
            return sign;
        }
        let m = (mant | 0x400) >> (1 - exp);
        return sign | m as u16;
    }
    if exp >= 31 {
        return sign | 0x7c00;
    }
    sign | ((exp as u16) << 10) | mant as u16
}

// ---------------------------------------------------------------- v0.7.0：抓屏失败分类 / 恢复退避

/// 抓屏失败分类（纯逻辑，可单测）。`main.rs` 的恢复状态机按它决定「重开 duplication /
/// 等退避 / 触发设备丢失处理」。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureFailure {
    /// `DXGI_ERROR_ACCESS_LOST`：锁屏 / 安全桌面 / 会话切换 / 显示器拓扑变化——duplication 失效，
    /// 保留最后一帧底图、退避后重开即可。
    AccessLost,
    /// `DXGI_ERROR_DEVICE_REMOVED`：渲染 device 也没了（驱动重置/显卡移除），需要上层恢复。
    DeviceRemoved,
    /// `DXGI_ERROR_DEVICE_RESET` / `DXGI_ERROR_DEVICE_HUNG`：设备重置/挂起。
    DeviceReset,
    /// `DXGI_ERROR_NOT_CURRENTLY_AVAILABLE`：已有别的进程占用 duplication（另一个实例）。
    Busy,
    /// `DXGI_ERROR_ACCESS_DENIED`：权限不足（低完整性等）。
    Denied,
    /// 其它错误码（原样保留诊断）。
    Other(u32),
}

impl CaptureFailure {
    /// 日志里的稳定短名（验收 grep：`capture recovery trigger=access_lost …`）。
    pub fn as_str(&self) -> &'static str {
        match self {
            CaptureFailure::AccessLost => "access_lost",
            CaptureFailure::DeviceRemoved => "device_removed",
            CaptureFailure::DeviceReset => "device_reset",
            CaptureFailure::Busy => "busy",
            CaptureFailure::Denied => "denied",
            CaptureFailure::Other(_) => "other",
        }
    }

    /// 是否需要「设备级恢复」（不能只重开 duplication）。
    pub fn needs_device_recovery(&self) -> bool {
        matches!(self, CaptureFailure::DeviceRemoved | CaptureFailure::DeviceReset)
    }
}

/// HRESULT（u32 形式）→ 失败分类。命中 `WAIT_TIMEOUT` 返回 None（超时=桌面静止，不是失败）。
pub fn classify_failure(hr: u32) -> Option<CaptureFailure> {
    let h = windows::core::HRESULT(hr as i32);
    if h == DXGI_ERROR_WAIT_TIMEOUT {
        return None;
    }
    if h == DXGI_ERROR_ACCESS_LOST {
        Some(CaptureFailure::AccessLost)
    } else if h == DXGI_ERROR_DEVICE_REMOVED {
        Some(CaptureFailure::DeviceRemoved)
    } else if h == DXGI_ERROR_DEVICE_RESET || h == DXGI_ERROR_DEVICE_HUNG {
        Some(CaptureFailure::DeviceReset)
    } else if h == DXGI_ERROR_NOT_CURRENTLY_AVAILABLE {
        Some(CaptureFailure::Busy)
    } else if h == DXGI_ERROR_ACCESS_DENIED {
        Some(CaptureFailure::Denied)
    } else {
        Some(CaptureFailure::Other(hr))
    }
}

/// 重开 duplication 的退避（ms，attempt 从 1 开始）：100/200/400/800/1600/2000（封顶 2s）。
/// 成功后调用方把 attempt 归零。
pub fn reopen_backoff_ms(attempt: u32) -> u64 {
    const TABLE: [u64; 6] = [100, 200, 400, 800, 1_600, 2_000];
    let i = attempt.saturating_sub(1) as usize;
    TABLE[i.min(TABLE.len() - 1)]
}

pub struct Capture {
    dup: Option<IDXGIOutputDuplication>,
    capture: Option<ID3D11Texture2D>,
    srv: Option<ID3D11ShaderResourceView>,
    /// 最近一帧整块桌面。
    desktop: Option<ID3D11Texture2D>,
    desktop_w: u32,
    /// task-60d：desktop 是否为"运动区域快照"（动画用，~1.8MB，可常驻）而非整屏（33MB，空闲即释放）。
    desktop_is_region: bool,
    /// v0.12.2：desktop 快照纹理的**实际格式**（BGRA8 或 HDR R16G16B16A16_FLOAT）。
    /// 不能拿 `frame_format` 代替：`acquire_region` 会在读帧时先把 `frame_format` 改成当前帧格式，
    /// 导致"帧格式变了但旧快照还是旧格式"检测不到（v0.12.2 修复的闪烁根因）。
    desktop_format: DXGI_FORMAT,
    /// task-60e：desktop 快照的拍摄时刻（tick64 ms）；0 = 无快照。用于动画开始前判断快照是否过旧。
    desktop_snapshot_tick: u64,
    desktop_h: u32,
    /// task-60e：刷新区域快照用的**常驻** DIB+内存 DC（避免每次 CreateDIBSection 1.8MB 分配 ~20-30ms）。
    dib_dc: Option<HDC>,
    dib_bmp: Option<HGDIOBJ>,
    dib_bits: usize,
    dib_w: u32,
    /// task-60e：稳态每帧从 DDA 帧顺带更新的"运动区域快照"矩形 (x,y,w,h)；None=不更新。
    region_rect: Option<(i32, i32, i32, i32)>,
    dib_h: u32,
    /// desktop 纹理 (0,0) 对应的屏幕坐标（DDA 抓的是某个 output，原点=该 output 左上角）。
    desktop_ox: i32,
    desktop_oy: i32,
    /// 当前 duplication 所在 output 的屏幕原点（open 时记录，acquire 时同步给 desktop）。
    mon_ox: i32,
    mon_oy: i32,
    /// 最近一帧桌面的格式（BGRA8，或 HDR 时 DDA 交付的 R16G16B16A16_FLOAT）。
    /// 岛区域纹理必须用同一格式才能 CopySubresourceRegion。
    frame_format: DXGI_FORMAT,
    /// 岛区域纹理需要从 desktop 重填。
    stale: bool,
    pub excluded: bool,
    no_exclude: bool,
    /// 诊断用：`--capture-recordable` —— 跳过 WDA 排除、保留 WCA_DDA 排除。
    /// 这样外部屏幕录制/截图能看到岛（便于定位动画闪烁），而 DDA 抓屏仍排除岛自身（不会自捕获反馈）。
    recordable: bool,
    /// 诊断自测：`--test-hdr-frames` —— 把每帧 BGRA 反向编码成 FLOAT 再走 HDR 归一化路径（验证端到端）。
    test_hdr_frames: bool,
    /// 诊断：HDR(FLOAT) 帧归一化计数与最近一次日志时刻（限频 250ms 打一条，便于实机确认 FLOAT 帧是否出现）。
    hdr_norm_frames: u64,
    hdr_norm_log_tick: u64,
    /// HDR 归一化复用 staging 纹理（FLOAT，CPU 读回）；避免每帧 CreateTexture2D。
    hdr_stage: Option<(u32, u32, ID3D11Texture2D)>,
    probe_log: bool,
    probe: ProbeState,
    pub frames_5s: i64,
    pub frames_total: i64,
    pub present_total: i64,
    pub last_frame_lag_ms: f64,
    /// perf 埋点（--perf-log）：上次 `acquire` 中 `AcquireNextFrame` 自身墙钟耗时（µs）。
    /// 拖动时它是否阻塞 UI 线程由这个数字判定（H1）。
    pub last_acquire_us: f64,
    /// perf 埋点：上次 `acquire` 中整屏 `CopyResource(desktop, tex)` 的墙钟耗时（µs，CPU 侧提交时间）。
    pub last_copy_us: f64,
    /// perf 埋点：上次 `fill_region` 的墙钟耗时（µs，区域拷贝）。
    pub last_fill_us: f64,
    pub summary_tick: u64,
    last_fail_log_tick: u64,
    logged_bad_format: bool,
    /// v0.7.0：最近一次抓屏失败（`main.rs` 恢复状态机消费；`take_failure()` 取走后清空）。
    last_failure: Option<CaptureFailure>,
    /// v0.7.0 测试钩子：下一次 `acquire_region` 直接以该 HRESULT 失败（模拟 ACCESS_LOST 等）。
    debug_force_failure: Option<u32>,
    // ---- task-59：拷贝字节埋点（region = 每帧区域拷；full = 整屏快照）----
    /// 最近 5s 内区域拷贝字节数与整屏快照字节数（5s 摘要后清零）。
    pub copy_region_5s: u64,
    pub copy_full_5s: u64,
    /// 累计值（全程对账用）。
    pub copy_region_total: u64,
    pub copy_full_total: u64,
    /// 整屏快照次数（拖动/动画开始各一次）与上次快照总耗时（µs）。
    pub snapshot_count: u64,
    pub last_snapshot_us: f64,
    logged_desktop_alloc: bool,
}

/// v0.12.2：区域 desktop 快照是否需要重建（尺寸 / **实际格式** / 屏幕原点任一变化）。
///
/// 独立成纯函数便于单测：格式必须与快照纹理实际格式比较（`desktop_format`），
/// 否则 HDR(FLOAT) ↔ SDR(BGRA) 切换后旧快照不会重建，动画期 fill 会因格式不一致失败 → 玻璃变黑。
fn region_snapshot_needs_recreate(
    cur_w: u32,
    cur_h: u32,
    cur_format: DXGI_FORMAT,
    cur_ox: i32,
    cur_oy: i32,
    want_w: u32,
    want_h: u32,
    want_format: DXGI_FORMAT,
    want_ox: i32,
    want_oy: i32,
) -> bool {
    cur_w != want_w
        || cur_h != want_h
        || cur_format != want_format
        || cur_ox != want_ox
        || cur_oy != want_oy
}

impl Capture {
    pub fn new(no_exclude: bool, probe_log: bool) -> Capture {
        Capture {
            dup: None,
            capture: None,
            srv: None,
            desktop: None,
            desktop_is_region: false,
            desktop_format: DXGI_FORMAT_B8G8R8A8_UNORM,
            desktop_snapshot_tick: 0,
            dib_dc: None,
            dib_bmp: None,
            dib_bits: 0,
            dib_w: 0,
            dib_h: 0,
            region_rect: None,
            desktop_w: 0,
            desktop_h: 0,
            desktop_ox: 0,
            desktop_oy: 0,
            mon_ox: 0,
            mon_oy: 0,
            frame_format: DXGI_FORMAT_B8G8R8A8_UNORM,
            stale: true,
        excluded: false,
        no_exclude,
        recordable: false,
        test_hdr_frames: false,
        hdr_norm_frames: 0,
        hdr_norm_log_tick: 0,
        hdr_stage: None,
        probe_log,
            probe: ProbeState { staging: None, w: 0, h: 0 },
            frames_5s: 0,
            frames_total: 0,
            present_total: 0,
            last_frame_lag_ms: 0.0,
            last_acquire_us: 0.0,
            last_copy_us: 0.0,
            last_fill_us: 0.0,
            summary_tick: 0,
            last_fail_log_tick: 0,
            logged_bad_format: false,
            last_failure: None,
            debug_force_failure: None,
            copy_region_5s: 0,
            copy_full_5s: 0,
            copy_region_total: 0,
            copy_full_total: 0,
            snapshot_count: 0,
            last_snapshot_us: 0.0,
            logged_desktop_alloc: false,
        }
    }

    pub fn srv(&self) -> Option<&ID3D11ShaderResourceView> {
        self.srv.as_ref()
    }

    /// v0.5.11：岛区域抓屏纹理（内容颜色自适应采样用；与玻璃采样**同一张**纹理）。
    pub fn texture(&self) -> Option<&ID3D11Texture2D> {
        self.capture.as_ref()
    }

    pub fn has_dup(&self) -> bool {
        self.dup.is_some()
    }

    pub fn has_desktop(&self) -> bool {
        self.desktop.is_some()
    }

    /// 诊断：当前 capture 纹理尺寸（0,0 = 无）。
    pub fn capture_size(&self) -> (i32, i32) {
        (self.cur_w(), self.cur_h())
    }

    /// 诊断：当前 capture / desktop 快照 / 当前帧格式。
    pub fn capture_format(&self) -> DXGI_FORMAT {
        self.cur_format()
    }
    pub fn desktop_format(&self) -> DXGI_FORMAT {
        self.desktop_format
    }
    pub fn frame_format(&self) -> DXGI_FORMAT {
        self.frame_format
    }

    /// 诊断：stale 标志。
    pub fn is_stale(&self) -> bool {
        self.stale
    }
    /// task-60d：desktop 纹理的屏幕矩形 (x, y, w, h)（区域快照用）。
    pub fn desktop_rect(&self) -> (i32, i32, u32, u32) {
        (self.desktop_ox, self.desktop_oy, self.desktop_w, self.desktop_h)
    }
    /// task-60e：desktop 快照年龄（ms）；无快照返回 u64::MAX。
    pub fn desktop_snapshot_age_ms(&self) -> u64 {
        if self.desktop.is_none() {
            return u64::MAX;
        }
        tick64().saturating_sub(self.desktop_snapshot_tick)
    }
    /// task-60d：是否区域快照（可常驻，不参与空闲释放）。
    pub fn desktop_is_region_snapshot(&self) -> bool {
        self.desktop_is_region
    }

    /// task-60e：由主循环每帧告知"当前运动区域"；acquire_region 会顺带把该区域从 DDA 帧拷进
    /// 常驻区域快照（GPU CopySubresourceRegion ~µs），动画开始时快照自然是最新的，不需要 BitBlt。
    pub fn set_region_rect(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.region_rect = if w > 0 && h > 0 {
            Some((x, y, w, h))
        } else {
            None
        };
    }

    /// 最近一帧整屏桌面纹理尺寸（日志/诊断用）。
    pub fn desktop_size(&self) -> (u32, u32) {
        (self.desktop_w, self.desktop_h)
    }

    /// 只丢掉整屏桌面缓存（保留 duplication）：模拟「缓存从未填充」的边界情况测试用。
    pub fn drop_desktop_cache(&mut self) {
        self.release_desktop();
        self.stale = true;
    }

    pub fn mark_stale(&mut self) {
        self.stale = true;
    }

    /// v0.7.0：**只丢 duplication + 桌面缓存，保留 `capture`/`srv` 最后一帧底图**。
    ///
    /// 恢复期间（ACCESS_LOST / 跨屏重开 / 拓扑变化）用它：重开成功前玻璃继续采样上一帧，
    /// 岛不会黑/透明；重开并抓到新帧后 `acquire_region` 会覆盖这张纹理。
    pub fn drop_duplication_keep_backdrop(&mut self) {
        self.dup = None;
        self.release_desktop();
        self.stale = true;
    }

    /// v0.7.0：取走最近一次失败（恢复状态机消费一次即清空）。
    pub fn take_failure(&mut self) -> Option<CaptureFailure> {
        self.last_failure.take()
    }

    /// v0.7.0：记录一次失败（内部用；acquire/snapshot 失败路径调用）。
    fn note_failure(&mut self, hr: u32) {
        if let Some(f) = classify_failure(hr) {
            self.last_failure = Some(f);
        }
    }

    /// v0.7.0 测试钩子：让**下一次** `acquire_region` 以指定 HRESULT 失败（模拟 ACCESS_LOST 等）。
    pub fn force_next_failure(&mut self, hr: u32) {
        self.debug_force_failure = Some(hr);
    }

    /// 把岛排除在抓屏之外（两条 API 都开，任一生效即可）。
    pub fn exclude_from_capture(&mut self, hwnd: HWND) {
        if self.no_exclude {
            logline!("exclude skipped (--no-exclude)");
            return;
        }
        if self.recordable {
            // 诊断模式：只做 DDA 排除（WCA_DDA），不做 WDA（让外部录屏/截图能拍到岛）。
            let wca_ok = set_wca_exclude(hwnd, true);
            self.excluded = wca_ok;
            logline!(
                "exclude(recordable) WDA=skipped WCA_DDA={} result={}",
                wca_ok as i32,
                self.excluded as i32
            );
            return;
        }
        let wda = unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) };
        let wda_ok = wda.is_ok();
        let wca_ok = set_wca_exclude(hwnd, true);
        self.excluded = wda_ok || wca_ok;
        logline!(
            "exclude WDA={} err={} WCA_DDA={} result={}",
            wda_ok as i32,
            match &wda {
                Ok(()) => 0,
                Err(e) => e.code().0,
            },
            wca_ok as i32,
            self.excluded as i32
        );
    }

    /// 诊断开关：`--capture-recordable`（见字段注释）。
    pub fn set_recordable(&mut self, v: bool) {
        self.recordable = v;
    }

    /// 诊断开关：`--test-hdr-frames`（见字段注释）。
    pub fn set_test_hdr_frames(&mut self, v: bool) {
        self.test_hdr_frames = v;
    }

    /// 等 DWM 把窗口可见性/排除属性和成到桌面，再抓首帧。
    pub fn wait_for_compositor(&self) {
        unsafe {
            use windows::Win32::Graphics::Dwm::DwmFlush;
            let _ = DwmFlush();
            windows::Win32::System::SystemInformation::GetTickCount64();
            // Sleep(20)：与 C++ 版一致
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// 打开 Desktop Duplication（选岛所在输出）。失败时限速打日志。
    pub fn open(&mut self, device: &ID3D11Device, hwnd: HWND) -> bool {
        let Ok(dxgi_device) = device.cast::<IDXGIDevice>() else {
            logline!("no IDXGIDevice");
            return false;
        };
        let Ok(adapter) = (unsafe { dxgi_device.GetAdapter() }) else {
            logline!("GetAdapter failed");
            return false;
        };

        let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        let mut mi = unsafe { std::mem::zeroed::<MONITORINFO>() };
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        unsafe { let _ = GetMonitorInfoW(mon, &mut mi); };
        self.mon_ox = mi.rcMonitor.left;
        self.mon_oy = mi.rcMonitor.top;

        let chosen = find_output(&adapter, &mi);
        let Some(chosen) = chosen else {
            logline!("no output for monitor");
            return false;
        };

        let Ok(output1) = chosen.cast::<IDXGIOutput1>() else {
            logline!("no IDXGIOutput1");
            return false;
        };
        match unsafe { output1.DuplicateOutput(device) } {
            Ok(dup) => {
                self.dup = Some(dup);
                logline!(
                    "duplication opened monitor={},{} {}x{}",
                    mi.rcMonitor.left,
                    mi.rcMonitor.top,
                    mi.rcMonitor.right - mi.rcMonitor.left,
                    mi.rcMonitor.bottom - mi.rcMonitor.top
                );
                true
            }
            Err(e) => {
                // 锁屏 / 独占全屏时这里会一直失败，抓屏循环每秒重试一次，日志限速 30 秒一条。
                let now = tick64();
                if now - self.last_fail_log_tick >= 30_000 {
                    self.last_fail_log_tick = now;
                    logline!("DuplicateOutput failed hr=0x{:08X}", e.code().0 as u32);
                }
                false
            }
        }
    }

    fn release_capture(&mut self) {
        self.srv = None;
        self.capture = None;
        self.stale = true;
    }

    /// 确保岛区域纹理尺寸正确。
    pub fn ensure_capture(&mut self, device: &ID3D11Device, width: i32, height: i32) -> bool {
        if self.capture.is_some()
            && self.cur_w() == width
            && self.cur_h() == height
            && self.cur_format() == self.frame_format
        {
            return true;
        }
        let old_desc = self.capture.as_ref().map(|t| unsafe {
            let mut d = std::mem::zeroed::<D3D11_TEXTURE2D_DESC>();
            t.GetDesc(&mut d);
            (d.Width as i32, d.Height as i32, d.Format.0)
        });
        crate::logline!(
            "capture texture recreate {}x{} fmt={} (old {:?})",
            width,
            height,
            self.frame_format.0,
            old_desc
        );
        self.release_capture();
        let mut desc = unsafe { std::mem::zeroed::<D3D11_TEXTURE2D_DESC>() };
        desc.Width = width as u32;
        desc.Height = height as u32;
        desc.MipLevels = 1;
        desc.ArraySize = 1;
        desc.Format = self.frame_format;
        desc.SampleDesc.Count = 1;
        desc.Usage = D3D11_USAGE_DEFAULT;
        desc.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
        let mut tex: Option<ID3D11Texture2D> = None;
        if unsafe { device.CreateTexture2D(&desc, None, Some(&mut tex)) }.is_err() {
            return false;
        }
        let Some(tex) = tex else { return false };
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        if unsafe { device.CreateShaderResourceView(&tex, None, Some(&mut srv)) }.is_err() {
            return false;
        }
        self.srv = srv;
        self.capture = Some(tex);
        true
    }

    fn cur_w(&self) -> i32 {
        match &self.capture {
            Some(t) => unsafe {
                let mut d = std::mem::zeroed::<D3D11_TEXTURE2D_DESC>();
                t.GetDesc(&mut d);
                d.Width as i32
            },
            None => 0,
        }
    }

    fn cur_h(&self) -> i32 {
        match &self.capture {
            Some(t) => unsafe {
                let mut d = std::mem::zeroed::<D3D11_TEXTURE2D_DESC>();
                t.GetDesc(&mut d);
                d.Height as i32
            },
            None => 0,
        }
    }

    fn cur_format(&self) -> DXGI_FORMAT {
        match &self.capture {
            Some(t) => unsafe {
                let mut d = std::mem::zeroed::<D3D11_TEXTURE2D_DESC>();
                t.GetDesc(&mut d);
                d.Format
            },
            None => DXGI_FORMAT(0),
        }
    }

    fn release_desktop(&mut self) {
        if self.desktop.is_some() {
            logline!("desktop cache drop (释放 33MB VRAM)");
        }
        self.desktop = None;
        self.desktop_w = 0;
        self.desktop_h = 0;
        self.desktop_is_region = false;
        self.desktop_format = DXGI_FORMAT_B8G8R8A8_UNORM;
        self.desktop_snapshot_tick = 0;
    }

    /// 把岛窗口当前矩形从「最近一帧桌面」拷到岛区域纹理。
    pub fn fill_region(
        &mut self,
        context: &ID3D11DeviceContext,
        hwnd: HWND,
        width: i32,
        height: i32,
    ) -> bool {
        let t0 = qpc();
        let ok = self.fill_region_inner(context, hwnd, width, height);
        if ok {
            self.last_fill_us = qpc_us(qpc() - t0);
        }
        ok
    }

    fn fill_region_inner(
        &mut self,
        context: &ID3D11DeviceContext,
        hwnd: HWND,
        width: i32,
        height: i32,
    ) -> bool {
        // 克隆 COM 句柄（AddRef）：格式不匹配时需要丢弃旧快照，不能一边借用一边改 self。
        let (desktop, capture) = (self.desktop.clone(), self.capture.clone());
        let (Some(desktop), Some(capture)) = (desktop.as_ref(), capture.as_ref()) else {
            crate::logline!(
                "fill fail: none desktop={} capture={}",
                self.desktop.is_some() as i32,
                self.capture.is_some() as i32
            );
            return false;
        };
        if width <= 0 || height <= 0 {
            crate::logline!("fill fail: bad size {}x{}", width, height);
            return false;
        }
        // CopySubresourceRegion 要求源/目标格式一致（HDR 帧是 R16G16B16A16_FLOAT）。
        {
            let mut d = unsafe { std::mem::zeroed::<D3D11_TEXTURE2D_DESC>() };
            unsafe { desktop.GetDesc(&mut d) };
            if d.Format != self.cur_format() {
                crate::logline!(
                    "fill fail: format desktop={} capture={} frame_format={} desk={}x{} rect=({},{},{},{}) win={}x{} -> 丢弃旧格式快照，下一帧按当前帧格式重建",
                    d.Format.0,
                    self.cur_format().0,
                    self.frame_format.0,
                    self.desktop_w,
                    self.desktop_h,
                    self.desktop_ox,
                    self.desktop_oy,
                    self.desktop_w,
                    self.desktop_h,
                    width,
                    height
                );
                // 旧快照格式与当前捕获格式不一致（典型：HDR FLOAT ↔ BGRA 切换）。
                // 丢弃旧快照并标 stale：下一帧 acquire 会用当前帧格式重建区域快照；
                // 若下一帧没有新帧，ensure_desktop_snapshot 会按 BitBlt(BGRA) 重建。
                self.release_desktop();
                self.stale = true;
                return false;
            }
        }
        let mut wr = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut wr) }.is_err() {
            crate::logline!("fill fail: GetWindowRect err");
            return false;
        }
        let left = wr.left;
        let top = wr.top;
        let right = left + width;
        let bottom = top + height;

        // 贴边 / 跨显示器时窗口有一部分在桌面纹理外：裁剪源矩形，目标坐标同步平移。
        // desktop 纹理的 (0,0) 对应屏幕坐标 (desktop_ox, desktop_oy)（DDA = 该 output 左上角）。
        let (ox, oy) = (self.desktop_ox, self.desktop_oy);
        let (dx1, dy1) = (ox + self.desktop_w as i32, oy + self.desktop_h as i32);
        let sx = left.max(ox);
        let sy = top.max(oy);
        let ex = right.min(dx1);
        let ey = bottom.min(dy1);
        if ex <= sx || ey <= sy {
            crate::logline!(
                "fill fail: empty box left={} top={} right={} bottom={} sx={} sy={} ex={} ey={} desk_ox={} desk_oy={} desk={}x{}",
                left,
                top,
                right,
                bottom,
                sx,
                sy,
                ex,
                ey,
                ox,
                oy,
                self.desktop_w,
                self.desktop_h
            );
            return false;
        }

        let bx = D3D11_BOX {
            left: (sx - ox) as u32,
            top: (sy - oy) as u32,
            front: 0,
            right: (ex - ox) as u32,
            bottom: (ey - oy) as u32,
            back: 1,
        };
        unsafe {
            context.CopySubresourceRegion(
                capture,
                0,
                (sx - left) as u32,
                (sy - top) as u32,
                0,
                desktop,
                0,
                Some(&bx),
            )
        };
        self.stale = false;
        true
    }

    /// v0.5.8：把 desktop 快照（BitBlt seed / DDA 整屏缓存）按窗口当前矩形拷到调用方给的纹理。
    /// WGC 后端没有自己的 desktop 缓存；`--freeze-backdrop` / 动画结束 / dump 时复用 DDA 侧
    /// 同一份快照填充，保证玻璃输入内容与 DDA 基线逐像素一致（区域裁剪规则与 `fill_region` 相同）。
    pub fn copy_desktop_to(
        &self,
        context: &ID3D11DeviceContext,
        dst: &ID3D11Texture2D,
        hwnd: HWND,
        width: i32,
        height: i32,
    ) -> bool {
        let Some(desktop) = self.desktop.as_ref() else {
            return false;
        };
        if width <= 0 || height <= 0 {
            return false;
        }
        let mut dd = unsafe { std::mem::zeroed::<D3D11_TEXTURE2D_DESC>() };
        unsafe { desktop.GetDesc(&mut dd) };
        let mut td = unsafe { std::mem::zeroed::<D3D11_TEXTURE2D_DESC>() };
        unsafe { dst.GetDesc(&mut td) };
        if dd.Format != td.Format {
            return false;
        }
        let mut wr = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut wr) }.is_err() {
            return false;
        }
        let left = wr.left;
        let top = wr.top;
        let right = left + width;
        let bottom = top + height;
        let (ox, oy) = (self.desktop_ox, self.desktop_oy);
        let (dx1, dy1) = (ox + self.desktop_w as i32, oy + self.desktop_h as i32);
        let sx = left.max(ox);
        let sy = top.max(oy);
        let ex = right.min(dx1);
        let ey = bottom.min(dy1);
        if ex <= sx || ey <= sy {
            return false;
        }
        let bx = D3D11_BOX {
            left: (sx - ox) as u32,
            top: (sy - oy) as u32,
            front: 0,
            right: (ex - ox) as u32,
            bottom: (ey - oy) as u32,
            back: 1,
        };
        unsafe {
            context.CopySubresourceRegion(
                dst,
                0,
                (sx - left) as u32,
                (sy - top) as u32,
                0,
                desktop,
                0,
                Some(&bx),
            )
        };
        true
    }

    /// v0.5.8 调试：把 desktop 缓存纹理存成 BMP（排查 WGC 复用快照内容是否一致）。
    pub fn debug_dump_desktop(
        &self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        path: &str,
    ) -> bool {
        let Some(desktop) = self.desktop.as_ref() else {
            return false;
        };
        debug_dump_texture(device, context, desktop, path)
    }

    pub fn fill_if_stale(
        &mut self,
        context: &ID3D11DeviceContext,
        hwnd: HWND,
        width: i32,
        height: i32,
    ) -> bool {
        if self.stale && self.desktop.is_some() {
            return self.fill_region(context, hwnd, width, height);
        }
        false
    }

    /// 取一帧并把**岛窗口区域**直接从 DDA 帧拷进 capture 纹理（约 1MB/帧，不碰整屏 desktop）。
    /// 返回 true = 拿到了新帧且区域拷贝成功（capture 内容就是当前位置的桌面）。
    /// 源/目标格式一致：capture 按 frame_format 创建（BGRA8 或 HDR R16G16B16A16_FLOAT）。
    pub fn acquire_region(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        hwnd: HWND,
        width: i32,
        height: i32,
        timeout_ms: u32,
    ) -> bool {
        // v0.7.0 测试钩子：注入一次抓屏失败（走与真实 ACCESS_LOST 完全相同的恢复路径）。
        if let Some(hr) = self.debug_force_failure.take() {
            self.last_failure = classify_failure(hr);
            self.dup = None;
            self.release_desktop();
            self.stale = true;
            logline!(
                "AcquireNextFrame failed (test-injected) hr=0x{:08X}",
                hr
            );
            return false;
        }
        let Some(dup) = self.dup.clone() else { return false };
        let mut info = unsafe { std::mem::zeroed::<DXGI_OUTDUPL_FRAME_INFO>() };
        let mut resource: Option<IDXGIResource> = None;
        let t_acq = qpc();
        match unsafe { dup.AcquireNextFrame(timeout_ms, &mut info, &mut resource) } {
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                self.last_acquire_us = qpc_us(qpc() - t_acq);
                return false;
            }
            Err(e) => {
                self.last_acquire_us = qpc_us(qpc() - t_acq);
                // 锁屏 / 改分辨率 / 驱动重置都会让 duplication 失效，丢掉重开
                // （保留 capture 最后一帧底图，恢复期间玻璃不黑）。
                let hr = e.code().0 as u32;
                self.note_failure(hr);
                logline!("AcquireNextFrame failed hr=0x{:08X}", hr);
                self.dup = None;
                self.release_desktop();
                return false;
            }
            Ok(()) => {}
        }
        self.last_acquire_us = qpc_us(qpc() - t_acq);
        let Some(resource) = resource else {
            let _ = unsafe { dup.ReleaseFrame() };
            return false;
        };

        let mut copied = false;
        let mut hdr_normalized = false;
        if let Ok(tex) = resource.cast::<ID3D11Texture2D>() {
            let mut desc = unsafe { std::mem::zeroed::<D3D11_TEXTURE2D_DESC>() };
            unsafe { tex.GetDesc(&mut desc) };
            if desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM {
                if self.test_hdr_frames {
                    // 诊断自测钩子：BGRA 帧反向编码成 FLOAT 再走 HDR 归一化路径（验证端到端）。
                    self.frame_format = DXGI_FORMAT_B8G8R8A8_UNORM;
                    if self.ensure_capture(device, width, height) {
                        let capture_only = self.desktop.is_some() && !self.desktop_is_region;
                        let ok = if capture_only {
                            crate::logline!(
                                "test-hdr-frames: BGRA -> FLOAT -> normalize(capture-only)"
                            );
                            self.test_normalize_bgra_via_hdr_capture(
                                device, context, hwnd, &tex, &desc, width, height,
                            )
                        } else {
                            crate::logline!("test-hdr-frames: BGRA -> FLOAT -> normalize");
                            self.test_normalize_bgra_via_hdr(
                                device, context, hwnd, &tex, &desc, width, height,
                            )
                        };
                        if ok {
                            copied = true;
                            hdr_normalized = true;
                        }
                    }
                } else if self.frame_format != desc.Format {
                    crate::logline!(
                        "dda frame format {} -> {}",
                        self.frame_format.0,
                        desc.Format.0
                    );
                }
                if !self.test_hdr_frames {
                self.frame_format = desc.Format;
                if self.ensure_capture(device, width, height) {
                    if let Some((dx, dy, bx, bytes)) =
                        self.window_rect_box(hwnd, width, height, desc.Width, desc.Height)
                    {
                        if let Some(capture) = self.capture.as_ref() {
                            let t_copy = qpc();
                            unsafe {
                                context.CopySubresourceRegion(
                                    capture,
                                    0,
                                    dx,
                                    dy,
                                    0,
                                    &tex,
                                    0,
                                    Some(&bx),
                                );
                            }
                            self.last_copy_us = qpc_us(qpc() - t_copy);
                            self.copy_region_5s += bytes as u64;
                            self.copy_region_total += bytes as u64;
                            copied = true;
                            self.update_region_snapshot_from_frame(device, context, &tex, &desc);
                        }
                    }
                }
                }
            } else if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
                // v0.12.3：HDR 帧（FLOAT 线性）统一归一化成 SDR BGRA8；capture/snapshot 恒 BGRA。
                if self.frame_format != DXGI_FORMAT_B8G8R8A8_UNORM {
                    crate::logline!(
                        "dda frame FLOAT -> normalized BGRA (old frame fmt={})",
                        self.frame_format.0
                    );
                }
                self.frame_format = DXGI_FORMAT_B8G8R8A8_UNORM;
                if self.ensure_capture(device, width, height) {
                    // v0.12.5：拖动期或整屏快照存在时，只把窗口区域归一化进 capture，
                    // 绝不用区域快照替换整屏快照（否则拖动帧会陷入 60ms BitBlt 循环）。
                    let capture_only = self.desktop.is_some() && !self.desktop_is_region;
                    let ok = if capture_only {
                        let mut wr = RECT::default();
                        let win_origin = if unsafe { GetWindowRect(hwnd, &mut wr) }.is_ok() {
                            (wr.left - self.mon_ox, wr.top - self.mon_oy)
                        } else {
                            (0, 0)
                        };
                        self.normalize_hdr_to_capture(
                            device,
                            context,
                            &tex,
                            (desc.Width, desc.Height),
                            win_origin,
                            width,
                            height,
                        )
                    } else {
                        self.normalize_hdr_frame(
                            device,
                            context,
                            hwnd,
                            &tex,
                            (desc.Width, desc.Height),
                            (
                                self.region_rect.map(|r| r.0).unwrap_or(0) - self.mon_ox,
                                self.region_rect.map(|r| r.1).unwrap_or(0) - self.mon_oy,
                            ),
                            width,
                            height,
                        )
                    };
                    if ok {
                        copied = true;
                        hdr_normalized = true;
                    }
                }
            } else if !self.logged_bad_format {
                self.logged_bad_format = true;
                logline!("unexpected dup format={}", desc.Format.0);
            }
        }
        let _ = unsafe { dup.ReleaseFrame() };

        if !copied {
            return false;
        }
        self.note_frame_info(&info);
        // capture 已被当前位置的桌面内容填满 → 不需要再从 desktop 重填。
        if !hdr_normalized {
            self.stale = false;
        }
        true
    }

    /// 取/建可复用的 FLOAT staging 纹理（CPU 读回；按尺寸复用，避免每帧 CreateTexture2D）。
    fn hdr_stage_tex(&mut self, device: &ID3D11Device, w: u32, h: u32) -> Option<ID3D11Texture2D> {
        if let Some((sw, sh, t)) = &self.hdr_stage {
            if *sw == w && *sh == h {
                return Some(t.clone());
            }
        }
        self.hdr_stage = None;
        let mut sd: D3D11_TEXTURE2D_DESC = unsafe { std::mem::zeroed() };
        sd.Width = w;
        sd.Height = h;
        sd.MipLevels = 1;
        sd.ArraySize = 1;
        sd.Format = DXGI_FORMAT_R16G16B16A16_FLOAT;
        sd.SampleDesc.Count = 1;
        sd.Usage = D3D11_USAGE_STAGING;
        sd.BindFlags = 0;
        sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging: Option<ID3D11Texture2D> = None;
        if unsafe { device.CreateTexture2D(&sd, None, Some(&mut staging)) }.is_err() {
            return None;
        }
        let t = staging?;
        self.hdr_stage = Some((w, h, t.clone()));
        Some(t)
    }

    /// v0.12.5：拖动/整屏快照期间，把一帧 HDR（FLOAT 线性）的**窗口矩形**归一化成 sRGB BGRA8 直接写进
    /// capture（不动整屏 desktop 快照）。
    ///
    /// 根因（v0.12.4 拖动卡顿）：拖动期 `ensure_desktop_snapshot` 要保留**整屏**快照；而 `normalize_hdr_frame`
    /// 会按 stage region 重建区域快照 → 整屏快照被替换成区域快照 → 下一帧拖动路径发现不是整屏 → 丢快照 +
    /// `BitBlt` 整屏 40–60ms → HDR 帧再次替换区域 → 每 ~100ms 循环一次（实测 2.5s 内 46 次 BitBlt、CPU 54%）。
    /// 这里只归一化当前窗口区域写入 capture，整屏快照保持 BGRA 不动，拖动帧零 BitBlt。
    fn normalize_hdr_to_capture(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        tex: &ID3D11Texture2D,
        src_size: (u32, u32),
        src_origin: (i32, i32),
        width: i32,
        height: i32,
    ) -> bool {
        if width <= 0 || height <= 0 {
            return false;
        }
        let (x, y) = src_origin;
        if x < 0 || y < 0 || (x + width) as u32 > src_size.0 || (y + height) as u32 > src_size.1 {
            return false;
        }
        // 1) FLOAT 窗口区域 → staging（CPU 读回），线性 → sRGB 查表
        let Some(staging) = self.hdr_stage_tex(device, width as u32, height as u32) else {
            return false;
        };
        let bx = D3D11_BOX {
            left: x as u32,
            top: y as u32,
            front: 0,
            right: (x + width) as u32,
            bottom: (y + height) as u32,
            back: 1,
        };
        unsafe {
            context.CopySubresourceRegion(&staging, 0, 0, 0, 0, tex, 0, Some(&bx));
        }
        let mut mapped = unsafe { std::mem::zeroed::<D3D11_MAPPED_SUBRESOURCE>() };
        if unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }.is_err() {
            return false;
        }
        let lut = hdr_srgb_lut();
        let (uw, uh) = (width as usize, height as usize);
        let mut bgra = vec![0u8; uw * uh * 4];
        let base = mapped.pData as *const u8;
        let pitch = mapped.RowPitch as usize;
        for row in 0..uh {
            let src = unsafe { base.add(row * pitch) } as *const u16;
            let dst = &mut bgra[row * uw * 4..(row + 1) * uw * 4];
            for col in 0..uw {
                let p = unsafe { src.add(col * 4) };
                let (r, g, b) = unsafe { (*p, *p.add(1), *p.add(2)) };
                let o = col * 4;
                dst[o] = lut[b as usize];
                dst[o + 1] = lut[g as usize];
                dst[o + 2] = lut[r as usize];
                dst[o + 3] = 255;
            }
        }
        unsafe { context.Unmap(&staging, 0) };
        // 2) 直接写进 capture（BGRA；整屏 desktop 快照保持不动）
        let Some(capture) = self.capture.clone() else {
            return false;
        };
        unsafe {
            context.UpdateSubresource(
                &capture,
                0,
                None,
                bgra.as_ptr() as *const c_void,
                (width * 4) as u32,
                0,
            );
        }
        self.hdr_norm_frames += 1;
        let now = tick64();
        if now.saturating_sub(self.hdr_norm_log_tick) >= 250 {
            self.hdr_norm_log_tick = now;
            crate::logline!(
                "hdr frame normalized -> BGRA(capture) count={} {}x{}",
                self.hdr_norm_frames,
                width,
                height
            );
        }
        self.stale = false;
        true
    }

    /// 诊断自测（`--test-hdr-frames` 拖动期）：BGRA 窗口区域反向编码成 FLOAT，再走 capture-only 归一化
    /// （验证拖动期不再替换整屏快照）。
    fn test_normalize_bgra_via_hdr_capture(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        hwnd: HWND,
        tex: &ID3D11Texture2D,
        desc: &D3D11_TEXTURE2D_DESC,
        width: i32,
        height: i32,
    ) -> bool {
        if width <= 0 || height <= 0 {
            return false;
        }
        let mut wr = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut wr) }.is_err() {
            return false;
        }
        let x = wr.left - self.mon_ox;
        let y = wr.top - self.mon_oy;
        if x < 0 || y < 0 || (x + width) as u32 > desc.Width || (y + height) as u32 > desc.Height {
            return false;
        }
        // BGRA 窗口区域 → staging
        let mut sd: D3D11_TEXTURE2D_DESC = unsafe { std::mem::zeroed() };
        sd.Width = width as u32;
        sd.Height = height as u32;
        sd.MipLevels = 1;
        sd.ArraySize = 1;
        sd.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
        sd.SampleDesc.Count = 1;
        sd.Usage = D3D11_USAGE_STAGING;
        sd.BindFlags = 0;
        sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging: Option<ID3D11Texture2D> = None;
        if unsafe { device.CreateTexture2D(&sd, None, Some(&mut staging)) }.is_err() {
            return false;
        }
        let Some(staging) = staging else { return false };
        let bx = D3D11_BOX {
            left: x as u32,
            top: y as u32,
            front: 0,
            right: (x + width) as u32,
            bottom: (y + height) as u32,
            back: 1,
        };
        unsafe {
            context.CopySubresourceRegion(&staging, 0, 0, 0, 0, tex, 0, Some(&bx));
        }
        let mut mapped = unsafe { std::mem::zeroed::<D3D11_MAPPED_SUBRESOURCE>() };
        if unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }.is_err() {
            return false;
        }
        let inv = bgra_to_hdr_lut();
        let (uw, uh) = (width as usize, height as usize);
        let mut hbuf = vec![0u16; uw * uh * 4];
        let base = mapped.pData as *const u8;
        let pitch = mapped.RowPitch as usize;
        for row in 0..uh {
            let src = unsafe { base.add(row * pitch) };
            let dst = &mut hbuf[row * uw * 4..(row + 1) * uw * 4];
            for col in 0..uw {
                let p = unsafe { src.add(col * 4) };
                let (b, g, r) = unsafe { (*p, *p.add(1), *p.add(2)) };
                let o = col * 4;
                dst[o] = inv[r as usize];
                dst[o + 1] = inv[g as usize];
                dst[o + 2] = inv[b as usize];
                dst[o + 3] = 0x3c00;
            }
        }
        unsafe { context.Unmap(&staging, 0) };
        // FLOAT 临时纹理（窗口大小）
        let mut fd: D3D11_TEXTURE2D_DESC = unsafe { std::mem::zeroed() };
        fd.Width = width as u32;
        fd.Height = height as u32;
        fd.MipLevels = 1;
        fd.ArraySize = 1;
        fd.Format = DXGI_FORMAT_R16G16B16A16_FLOAT;
        fd.SampleDesc.Count = 1;
        fd.Usage = D3D11_USAGE_DEFAULT;
        fd.BindFlags = 0;
        let mut ft: Option<ID3D11Texture2D> = None;
        if unsafe { device.CreateTexture2D(&fd, None, Some(&mut ft)) }.is_err() {
            return false;
        }
        let Some(ft) = ft else { return false };
        unsafe {
            context.UpdateSubresource(
                &ft,
                0,
                None,
                hbuf.as_ptr() as *const c_void,
                (width * 8) as u32,
                0,
            );
        }
        self.normalize_hdr_to_capture(
            device,
            context,
            &ft,
            (width as u32, height as u32),
            (0, 0),
            width,
            height,
        )
    }

    /// 诊断自测（`--test-hdr-frames`）：把 BGRA 帧的区域反向编码成 FLOAT 临时纹理，再走正式
    /// `normalize_hdr_frame` 路径；用于在非 HDR 环境验证 HDR 归一化端到端（含 staging 读回 / LUT / 回填）。
    fn test_normalize_bgra_via_hdr(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        hwnd: HWND,
        tex: &ID3D11Texture2D,
        desc: &D3D11_TEXTURE2D_DESC,
        width: i32,
        height: i32,
    ) -> bool {
        let Some((rx, ry, rw, rh)) = self.region_rect else {
            return false;
        };
        if rw <= 0 || rh <= 0 {
            return false;
        }
        let x = rx - self.mon_ox;
        let y = ry - self.mon_oy;
        if x < 0 || y < 0 || (x + rw) as u32 > desc.Width || (y + rh) as u32 > desc.Height {
            return false;
        }
        // 1) BGRA 区域 → staging
        let mut sd: D3D11_TEXTURE2D_DESC = unsafe { std::mem::zeroed() };
        sd.Width = rw as u32;
        sd.Height = rh as u32;
        sd.MipLevels = 1;
        sd.ArraySize = 1;
        sd.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
        sd.SampleDesc.Count = 1;
        sd.Usage = D3D11_USAGE_STAGING;
        sd.BindFlags = 0;
        sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging: Option<ID3D11Texture2D> = None;
        if unsafe { device.CreateTexture2D(&sd, None, Some(&mut staging)) }.is_err() {
            return false;
        }
        let Some(staging) = staging else { return false };
        let bx = D3D11_BOX {
            left: x as u32,
            top: y as u32,
            front: 0,
            right: (x + rw) as u32,
            bottom: (y + rh) as u32,
            back: 1,
        };
        unsafe {
            context.CopySubresourceRegion(&staging, 0, 0, 0, 0, tex, 0, Some(&bx));
        }
        let mut mapped = unsafe { std::mem::zeroed::<D3D11_MAPPED_SUBRESOURCE>() };
        if unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }.is_err() {
            return false;
        }
        let inv = bgra_to_hdr_lut();
        let (uw, uh) = (rw as usize, rh as usize);
        let mut hbuf = vec![0u16; uw * uh * 4];
        let base = mapped.pData as *const u8;
        let pitch = mapped.RowPitch as usize;
        for row in 0..uh {
            let src = unsafe { base.add(row * pitch) };
            let dst = &mut hbuf[row * uw * 4..(row + 1) * uw * 4];
            for col in 0..uw {
                let p = unsafe { src.add(col * 4) };
                let (b, g, r) = unsafe { (*p, *p.add(1), *p.add(2)) };
                let o = col * 4;
                dst[o] = inv[r as usize];
                dst[o + 1] = inv[g as usize];
                dst[o + 2] = inv[b as usize];
                dst[o + 3] = 0x3c00; // 1.0
            }
        }
        unsafe { context.Unmap(&staging, 0) };
        // 2) FLOAT 临时纹理（区域大小）
        let mut fd: D3D11_TEXTURE2D_DESC = unsafe { std::mem::zeroed() };
        fd.Width = rw as u32;
        fd.Height = rh as u32;
        fd.MipLevels = 1;
        fd.ArraySize = 1;
        fd.Format = DXGI_FORMAT_R16G16B16A16_FLOAT;
        fd.SampleDesc.Count = 1;
        fd.Usage = D3D11_USAGE_DEFAULT;
        fd.BindFlags = 0;
        let mut ft: Option<ID3D11Texture2D> = None;
        if unsafe { device.CreateTexture2D(&fd, None, Some(&mut ft)) }.is_err() {
            return false;
        }
        let Some(ft) = ft else { return false };
        unsafe {
            context.UpdateSubresource(
                &ft,
                0,
                None,
                hbuf.as_ptr() as *const c_void,
                (rw * 8) as u32,
                0,
            );
        }
        // 3) 走正式归一化（源=区域纹理，origin=(0,0)）
        self.normalize_hdr_frame(
            device,
            context,
            hwnd,
            &ft,
            (rw as u32, rh as u32),
            (0, 0),
            width,
            height,
        )
    }

    /// v0.12.3：把一帧 HDR（`R16G16B16A16_FLOAT` 线性）抓屏归一化成 SDR BGRA8 写进区域快照，并立刻回填 capture。
    ///
    /// 用户环境的 DDA 会在 FLOAT/BGRA 帧之间逐帧切换（鼠标移动/内容更新时）；若 FLOAT 帧按线性值直接给玻璃
    /// 采样会明显偏暗（灰→暗灰、暗场→近黑），与相邻 BGRA 帧交替就表现为"发灰变暗 / 整片玻璃变黑一瞬"。
    /// 统一转成 sRGB BGRA（与 BGRA 帧观感一致），capture/snapshot 恒为 BGRA。
    fn normalize_hdr_frame(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        hwnd: HWND,
        tex: &ID3D11Texture2D,
        src_size: (u32, u32),
        src_box_origin: (i32, i32),
        width: i32,
        height: i32,
    ) -> bool {
        let Some((rx, ry, rw, rh)) = self.region_rect else {
            return false;
        };
        if rw <= 0 || rh <= 0 {
            return false;
        }
        let (x, y) = src_box_origin;
        if x < 0 || y < 0 || (x + rw) as u32 > src_size.0 || (y + rh) as u32 > src_size.1 {
            return false;
        }
        // 1) FLOAT 区域 → staging（CPU 读回），线性 → sRGB 查表
        let Some(staging) = self.hdr_stage_tex(device, rw as u32, rh as u32) else {
            return false;
        };
        let bx = D3D11_BOX {
            left: x as u32,
            top: y as u32,
            front: 0,
            right: (x + rw) as u32,
            bottom: (y + rh) as u32,
            back: 1,
        };
        unsafe {
            context.CopySubresourceRegion(&staging, 0, 0, 0, 0, tex, 0, Some(&bx));
        }
        let mut mapped = unsafe { std::mem::zeroed::<D3D11_MAPPED_SUBRESOURCE>() };
        if unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }.is_err() {
            return false;
        }
        let lut = hdr_srgb_lut();
        let (uw, uh) = (rw as usize, rh as usize);
        let mut bgra = vec![0u8; uw * uh * 4];
        let base = mapped.pData as *const u8;
        let pitch = mapped.RowPitch as usize;
        for row in 0..uh {
            let src = unsafe { base.add(row * pitch) } as *const u16;
            let dst = &mut bgra[row * uw * 4..(row + 1) * uw * 4];
            for col in 0..uw {
                let p = unsafe { src.add(col * 4) };
                let (r, g, b) = unsafe { (*p, *p.add(1), *p.add(2)) };
                let o = col * 4;
                dst[o] = lut[b as usize];
                dst[o + 1] = lut[g as usize];
                dst[o + 2] = lut[r as usize];
                dst[o + 3] = 255;
            }
        }
        unsafe { context.Unmap(&staging, 0) };
        // 2) 区域快照：BGRA8 & 同矩形（不等则重建）
        let need_new = self.desktop.is_none()
            || region_snapshot_needs_recreate(
                self.desktop_w,
                self.desktop_h,
                self.desktop_format,
                self.desktop_ox,
                self.desktop_oy,
                rw as u32,
                rh as u32,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                rx,
                ry,
            );
        if need_new {
            self.release_desktop();
            let mut dd: D3D11_TEXTURE2D_DESC = unsafe { std::mem::zeroed() };
            dd.Width = rw as u32;
            dd.Height = rh as u32;
            dd.MipLevels = 1;
            dd.ArraySize = 1;
            dd.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
            dd.SampleDesc.Count = 1;
            dd.Usage = D3D11_USAGE_DEFAULT;
            dd.BindFlags = 0;
            let mut dt: Option<ID3D11Texture2D> = None;
            if unsafe { device.CreateTexture2D(&dd, None, Some(&mut dt)) }.is_err() {
                return false;
            }
            let Some(dt) = dt else { return false };
            self.desktop = Some(dt);
            self.desktop_w = rw as u32;
            self.desktop_h = rh as u32;
            self.desktop_ox = rx;
            self.desktop_oy = ry;
            self.desktop_is_region = true;
            self.desktop_format = DXGI_FORMAT_B8G8R8A8_UNORM;
        }
        let Some(desktop) = self.desktop.clone() else {
            return false;
        };
        unsafe {
            context.UpdateSubresource(
                &desktop,
                0,
                None,
                bgra.as_ptr() as *const c_void,
                (rw * 4) as u32,
                0,
            );
        }
        self.desktop_snapshot_tick = tick64();
        let bytes = (rw as u64) * (rh as u64) * 4;
        self.copy_region_5s += bytes;
        self.copy_region_total += bytes;
        self.hdr_norm_frames += 1;
        let now = tick64();
        if now.saturating_sub(self.hdr_norm_log_tick) >= 250 {
            self.hdr_norm_log_tick = now;
            crate::logline!(
                "hdr frame normalized -> BGRA count={} src={}x{}",
                self.hdr_norm_frames,
                rw,
                rh
            );
        }
        // 3) 立刻按窗口矩形回填 capture（BGRA→BGRA）；失败则保持 stale，后续 fill 重试。
        self.stale = true;
        let _ = self.fill_region_inner(context, hwnd, width, height);
        true
    }

    /// 一次性整屏快照（33.2MB，只在"运动开始"时调用一次）：供拖动/动画期间按新窗口矩形重填背景。
    /// 返回 true = desktop 已建好且内容=最近一帧桌面。
    pub fn snapshot_desktop(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        timeout_ms: u32,
    ) -> bool {
        let t0 = qpc();
        // v0.12.5：拖动整屏快照只接受 BGRA 帧。DDA 在 HDR 下会逐帧交替 FLOAT/BGRA；
        // FLOAT 整屏快照无法直接回填 BGRA capture（会触发格式不一致→丢快照→60ms BitBlt 循环），
        // 所以遇到 FLOAT 帧就跳过、等下一帧 BGRA（最多 ~16ms），仍没有则由调用方 BitBlt 兜底一次。
        for attempt in 0..6 {
            if attempt > 0 && qpc_us(qpc() - t0) > 16_000.0 {
                break;
            }
            let Some(dup) = self.dup.clone() else { return false };
            let mut info = unsafe { std::mem::zeroed::<DXGI_OUTDUPL_FRAME_INFO>() };
            let mut resource: Option<IDXGIResource> = None;
            match unsafe { dup.AcquireNextFrame(timeout_ms, &mut info, &mut resource) } {
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
                Err(e) => {
                    let hr = e.code().0 as u32;
                    self.note_failure(hr);
                    logline!("snapshot AcquireNextFrame failed hr=0x{:08X}", hr);
                    self.dup = None;
                    self.release_desktop();
                    return false;
                }
                Ok(()) => {}
            }
            let Some(resource) = resource else {
                let _ = unsafe { dup.ReleaseFrame() };
                continue;
            };
            let mut ok = false;
            if let Ok(tex) = resource.cast::<ID3D11Texture2D>() {
                let mut desc = unsafe { std::mem::zeroed::<D3D11_TEXTURE2D_DESC>() };
                unsafe { tex.GetDesc(&mut desc) };
                if desc.Format == DXGI_FORMAT_B8G8R8A8_UNORM {
                    self.frame_format = desc.Format;
                    if self.ensure_desktop_tex(device, &desc) {
                        if let Some(desktop) = self.desktop.as_ref() {
                            let t_copy = qpc();
                            unsafe { context.CopyResource(desktop, &tex) };
                            self.last_copy_us = qpc_us(qpc() - t_copy);
                            let bytes = (desc.Width as u64) * (desc.Height as u64) * 4;
                            self.copy_full_5s += bytes;
                            self.copy_full_total += bytes;
                            self.desktop_snapshot_tick = tick64();
                            self.desktop_ox = self.mon_ox;
                            self.desktop_oy = self.mon_oy;
                            ok = true;
                        }
                    }
                }
            }
            let _ = unsafe { dup.ReleaseFrame() };
            if ok {
                self.note_frame_info(&info);
                self.snapshot_count += 1;
                self.last_snapshot_us = qpc_us(qpc() - t0);
                logline!(
                    "desktop snapshot ok size={}x{} total_us={:.0} acquire_us={:.0} copy_us={:.0} snapshots={}",
                    self.desktop_w,
                    self.desktop_h,
                    self.last_snapshot_us,
                    self.last_acquire_us,
                    self.last_copy_us,
                    self.snapshot_count
                );
                return true;
            }
        }
        false
    }

    /// 统计一帧的公共部分（frames/present/lag）。
    fn note_frame_info(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO) {
        self.frames_5s += 1;
        self.frames_total += 1;
        // LastPresentTime 非零 = 桌面内容真的变了；只有鼠标动时它保持 0。
        if info.LastPresentTime != 0 {
            self.present_total += 1;
            let freq = qpc_freq();
            if freq > 0 {
                let now = qpc();
                let lag = (now - info.LastPresentTime) as f64 * 1000.0 / freq as f64;
                self.last_frame_lag_ms = lag.max(0.0);
            }
        }
    }

    /// 建/复用整屏 desktop 纹理（尺寸或格式变了就重建）。只在快照路径调用。
    fn ensure_desktop_tex(
        &mut self,
        device: &ID3D11Device,
        src: &D3D11_TEXTURE2D_DESC,
    ) -> bool {
        let need_new = self.desktop.is_none()
            || self.desktop_w != src.Width
            || self.desktop_h != src.Height
            || self.desktop_format != src.Format;
        if !need_new {
            return true;
        }
        self.release_desktop();
        let mut dd = *src;
        dd.Usage = D3D11_USAGE_DEFAULT;
        dd.BindFlags = 0;
        dd.CPUAccessFlags = 0;
        dd.MiscFlags = 0;
        dd.ArraySize = 1;
        dd.MipLevels = 1;
        let mut desktop: Option<ID3D11Texture2D> = None;
        if unsafe { device.CreateTexture2D(&dd, None, Some(&mut desktop)) }.is_err() {
            return false;
        }
        let Some(d) = desktop else { return false };
        self.desktop = Some(d);
        self.desktop_snapshot_tick = tick64();
        self.desktop_is_region = false;
        self.desktop_format = src.Format;
        self.desktop_w = src.Width;
        self.desktop_h = src.Height;
        self.desktop_ox = self.mon_ox;
        self.desktop_oy = self.mon_oy;
        if !self.logged_desktop_alloc {
            self.logged_desktop_alloc = true;
            logline!(
                "desktop cache alloc {}x{} ({:.1}MB VRAM); 只在拖动/动画期间存在",
                src.Width,
                src.Height,
                (src.Width as f64) * (src.Height as f64) * 4.0 / 1_048_576.0
            );
        }
        true
    }

    /// 窗口矩形 → (capture 目标偏移 dx,dy, DDA 帧源 box, 拷贝字节数)。
    /// 帧原点 = mon_ox/mon_oy（DDA 抓的是某个 output）。贴边/跨屏时裁剪源 box 并平移目标。
    fn window_rect_box(
        &self,
        hwnd: HWND,
        width: i32,
        height: i32,
        fw: u32,
        fh: u32,
    ) -> Option<(u32, u32, D3D11_BOX, u32)> {
        if width <= 0 || height <= 0 || fw == 0 || fh == 0 {
            return None;
        }
        let mut wr = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut wr) }.is_err() {
            return None;
        }
        let (ox, oy) = (self.mon_ox, self.mon_oy);
        let (left, top) = (wr.left, wr.top);
        let (right, bottom) = (left + width, top + height);
        let sx = left.max(ox);
        let sy = top.max(oy);
        let ex = right.min(ox + fw as i32);
        let ey = bottom.min(oy + fh as i32);
        if ex <= sx || ey <= sy {
            return None;
        }
        let bx = D3D11_BOX {
            left: (sx - ox) as u32,
            top: (sy - oy) as u32,
            front: 0,
            right: (ex - ox) as u32,
            bottom: (ey - oy) as u32,
            back: 1,
        };
        let dx = (sx - left) as u32;
        let dy = (sy - top) as u32;
        let bytes = (ex - sx) as u32 * (ey - sy) as u32 * 4;
        Some((dx, dy, bx, bytes))
    }

    /// BitBlt 兜底：只有首帧（dup 在桌面静止时一帧都不交付）或 duplication 起不来时才用。
    /// 慢（约 20–40 ms）但一定拿得到；此时窗口可见，允许抓到岛自己一次，仅首帧。
    pub fn capture_via_bitblt(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        hwnd: HWND,
        width: i32,
        height: i32,
    ) -> bool {
        if width <= 0 || height <= 0 {
            return false;
        }
        // BitBlt 给的是 BGRA8 像素；若当前纹理是 HDR 格式，先切回 BGRA8。
        if self.frame_format != DXGI_FORMAT_B8G8R8A8_UNORM || self.capture.is_none() {
            self.frame_format = DXGI_FORMAT_B8G8R8A8_UNORM;
            self.release_desktop();
            if !self.ensure_capture(device, width, height) {
                return false;
            }
        }
        let Some(capture) = self.capture.as_ref() else { return false };
        let mut wr = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut wr) }.is_err() {
            return false;
        }

        let mut bi = unsafe { std::mem::zeroed::<BITMAPINFO>() };
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height, // 自顶向下
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0, // BI_RGB
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };

        unsafe {
            let screen: HDC = GetDC(None);
            if screen.0.is_null() {
                return false;
            }
            let mem = CreateCompatibleDC(Some(screen));
            let mut bits: *mut c_void = std::ptr::null_mut();
            let Ok(dib) = CreateDIBSection(Some(screen), &bi, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                let _ = DeleteDC(mem); ReleaseDC(None, screen);
                return false;
            };
            let old = SelectObject(mem, HGDIOBJ(dib.0));
            let ok = BitBlt(mem, 0, 0, width, height, Some(screen), wr.left, wr.top, SRCCOPY | CAPTUREBLT).is_ok();
            SelectObject(mem, old);

            if ok {
                context.UpdateSubresource(capture, 0, None, bits, (width * 4) as u32, 0);
                self.stale = false;
            }

            let _ = DeleteObject(HGDIOBJ(dib.0));
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            ok
        }
    }

    /// 首帧填充：等 dup 新帧最多 ~200ms；桌面静止时 dup 不交付，退回 BitBlt 一次。
    pub fn prime_backdrop(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        hwnd: HWND,
        width: i32,
        height: i32,
    ) -> bool {
        let t0 = tick64();
        for _ in 0..crate::K_PRIME_TRIES {
            // task-59：首帧也走"区域直拷"，不再建整屏 desktop。
            if self.acquire_region(
                device,
                context,
                hwnd,
                width,
                height,
                crate::K_PRIME_WAIT_MS,
            ) {
                logline!(
                    "backdrop firstFrame=dup-region waited={}ms size={}x{}",
                    tick64() - t0,
                    width,
                    height
                );
                return true;
            }
            if !self.has_dup() {
                break; // duplication 起不来，别白等
            }
        }
        if self.capture_via_bitblt(device, context, hwnd, width, height) {
            logline!(
                "backdrop firstFrame=bitblt waited={}ms size={}x{}",
                tick64() - t0,
                width,
                height
            );
            return true;
        }
        logline!("backdrop firstFrame=none");
        false
    }

    /// BitBlt 整屏兜底：DDA 一帧都没交付时（锁屏 / 显示器刚唤醒 / 启动即拖动），
    /// 至少把「整屏桌面」缓存建起来——这正是不改窗口位置也能在拖动时按绝对位置重填的关键。
    /// 只在 `desktop` 为空时调用（一次性成本 ~10-30ms，之后可忽略）。
    pub fn seed_desktop_via_bitblt(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        hwnd: HWND,
    ) -> bool {
        if self.desktop.is_some() {
            return true;
        }
        let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        let mut mi = unsafe { std::mem::zeroed::<MONITORINFO>() };
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if unsafe { GetMonitorInfoW(mon, &mut mi) }.as_bool() {
            self.mon_ox = mi.rcMonitor.left;
            self.mon_oy = mi.rcMonitor.top;
        }
        let mw = mi.rcMonitor.right - mi.rcMonitor.left;
        let mh = mi.rcMonitor.bottom - mi.rcMonitor.top;
        if mw <= 0 || mh <= 0 {
            return false;
        }
        self.frame_format = DXGI_FORMAT_B8G8R8A8_UNORM;
        self.release_desktop();
        self.release_capture();
        let mut desc = unsafe { std::mem::zeroed::<D3D11_TEXTURE2D_DESC>() };
        desc.Width = mw as u32;
        desc.Height = mh as u32;
        desc.MipLevels = 1;
        desc.ArraySize = 1;
        desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
        desc.SampleDesc.Count = 1;
        desc.Usage = D3D11_USAGE_DEFAULT;
        desc.BindFlags = 0;
        let mut desktop: Option<ID3D11Texture2D> = None;
        if unsafe { device.CreateTexture2D(&desc, None, Some(&mut desktop)) }.is_err() {
            return false;
        }
        let Some(desktop) = desktop else { return false };
        let mut bi = unsafe { std::mem::zeroed::<BITMAPINFO>() };
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: mw,
            biHeight: -mh,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };
        let ok = unsafe {
            let screen: HDC = GetDC(None);
            if screen.0.is_null() {
                return false;
            }
            let mem = CreateCompatibleDC(Some(screen));
            let mut bits: *mut c_void = std::ptr::null_mut();
            let mut result = false;
            if let Ok(dib) = CreateDIBSection(Some(screen), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
                let old = SelectObject(mem, HGDIOBJ(dib.0));
                result = BitBlt(
                    mem,
                    0,
                    0,
                    mw,
                    mh,
                    Some(screen),
                    self.mon_ox,
                    self.mon_oy,
                    SRCCOPY | CAPTUREBLT,
                )
                .is_ok();
                SelectObject(mem, old);
                if result {
                    context.UpdateSubresource(&desktop, 0, None, bits, (mw * 4) as u32, 0);
                }
                let _ = DeleteObject(HGDIOBJ(dib.0));
            }
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            result
        };
        if !ok {
            logline!("seed desktop bitblt failed");
            return false;
        }
        self.desktop = Some(desktop);
        self.desktop_snapshot_tick = tick64();
        self.desktop_is_region = false;
        self.desktop_format = DXGI_FORMAT_B8G8R8A8_UNORM;
        self.desktop_w = mw as u32;
        self.desktop_h = mh as u32;
        self.desktop_ox = self.mon_ox;
        self.desktop_oy = self.mon_oy;
        self.stale = true;
        logline!(
            "seed desktop=bitblt {}x{} origin=({},{})",
            mw,
            mh,
            self.mon_ox,
            self.mon_oy
        );
        true
    }
    /// task-60d：**区域** BitBlt 整屏兜底——只抓"运动可能覆盖的矩形"（动画/tuck 用展开面板 bounds，
    /// 约 960×480≈1.8MB）。相比整屏 BitBlt（3840×2160，实测 ~78ms + 33MB 上传），区域只要 ~5.6ms，
    /// 且桌面缓存只有 1.8MB —— 解决"静态桌面下首次动画退化到 150ms BitBlt"的问题。
    /// desktop_ox/oy 设为区域屏幕原点，fill_region 的钳制逻辑原本就按 desktop_ox/oy 工作。
    pub fn seed_desktop_region_via_bitblt(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> bool {
        if width <= 0 || height <= 0 {
            return false;
        }
        self.frame_format = DXGI_FORMAT_B8G8R8A8_UNORM;
        self.release_desktop();
        self.release_capture();
        let mut desc = unsafe { std::mem::zeroed::<D3D11_TEXTURE2D_DESC>() };
        desc.Width = width as u32;
        desc.Height = height as u32;
        desc.MipLevels = 1;
        desc.ArraySize = 1;
        desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
        desc.SampleDesc.Count = 1;
        desc.Usage = D3D11_USAGE_DEFAULT;
        desc.BindFlags = 0;
        let mut desktop: Option<ID3D11Texture2D> = None;
        if unsafe { device.CreateTexture2D(&desc, None, Some(&mut desktop)) }.is_err() {
            return false;
        }
        let Some(desktop) = desktop else { return false };
        let mut bi = unsafe { std::mem::zeroed::<BITMAPINFO>() };
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };
        let ok = unsafe {
            let screen: HDC = GetDC(None);
            if screen.0.is_null() {
                return false;
            }
            let mem = CreateCompatibleDC(Some(screen));
            let mut bits: *mut c_void = std::ptr::null_mut();
            let mut result = false;
            if let Ok(dib) = CreateDIBSection(Some(screen), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
                let old = SelectObject(mem, HGDIOBJ(dib.0));
                result = BitBlt(
                    mem,
                    0,
                    0,
                    width,
                    height,
                    Some(screen),
                    x,
                    y,
                    SRCCOPY | CAPTUREBLT,
                )
                .is_ok();
                SelectObject(mem, old);
                if result {
                    context.UpdateSubresource(&desktop, 0, None, bits, (width * 4) as u32, 0);
                }
                let _ = DeleteObject(HGDIOBJ(dib.0));
            }
            let _ = DeleteDC(mem);
            ReleaseDC(None, screen);
            result
        };
        if !ok {
            logline!("seed desktop region bitblt failed {}x{} at ({},{})", width, height, x, y);
            return false;
        }
        self.desktop = Some(desktop);
        self.desktop_snapshot_tick = tick64();
        self.desktop_w = width as u32;
        self.desktop_h = height as u32;
        self.desktop_is_region = true;
        self.desktop_format = DXGI_FORMAT_B8G8R8A8_UNORM;
        self.desktop_ox = x;
        self.desktop_oy = y;
        self.stale = true;
        logline!("seed desktop=bitblt-region {}x{} origin=({},{})", width, height, x, y);
        true
    }
    /// task-60e：刷新"区域快照"的内容（**复用**已分配的 desktop 纹理，不重建/不占新内存）。
    /// 动画开始前若发现快照过旧，用它把当前屏幕内容重新 BitBlt 进去（~5.6ms，一次性）。
    /// 纹理尺寸/原点/格式不匹配时退回 `seed_desktop_region_via_bitblt`。
    /// task-60e：稳态每帧从 DDA 帧**顺带**更新运动区域快照（GPU CopySubresourceRegion，~1.8MB/帧，
    /// CPU 仅 ~1µs）。这样动画开始时快照内容就是当前桌面（帧龄 ≤ 一个抓屏周期），
    /// 不再需要在动画首帧做 BitBlt（实测 DDA 打开时 BitBlt 要 24~43ms，会顶坏首帧）。
    fn update_region_snapshot_from_frame(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        tex: &ID3D11Texture2D,
        desc: &D3D11_TEXTURE2D_DESC,
    ) {
        let Some((rx, ry, rw, rh)) = self.region_rect else {
            return;
        };
        if rw <= 0 || rh <= 0 {
            return;
        }
        // 拖动期用整屏快照，不覆盖它。
        if self.desktop.is_some() && !self.desktop_is_region {
            return;
        }
        let x = rx - self.mon_ox;
        let y = ry - self.mon_oy;
        if x < 0 || y < 0 || (x + rw) as u32 > desc.Width || (y + rh) as u32 > desc.Height {
            return;
        }
        // v0.12.2：必须比较**快照纹理实际格式**（desktop_format），不能用 frame_format——
        // acquire_region 读帧时已先把 frame_format 改成当前帧格式，拿它比较永远相等，
        // 于是 HDR(FLOAT) ↔ SDR(BGRA) 切换后旧快照不会重建，fill 因格式不一致静默失败 → 动画黑帧。
        let need_new = self.desktop.is_none()
            || region_snapshot_needs_recreate(
                self.desktop_w,
                self.desktop_h,
                self.desktop_format,
                self.desktop_ox,
                self.desktop_oy,
                rw as u32,
                rh as u32,
                desc.Format,
                rx,
                ry,
            );
        if need_new {
            crate::logline!(
                "region snapshot rebuild fmt={} size={}x{} at=({},{}) (old fmt={} size={}x{})",
                desc.Format.0,
                rw,
                rh,
                rx,
                ry,
                self.desktop_format.0,
                self.desktop_w,
                self.desktop_h
            );
            self.release_desktop();
            let mut d = unsafe { std::mem::zeroed::<D3D11_TEXTURE2D_DESC>() };
            d.Width = rw as u32;
            d.Height = rh as u32;
            d.MipLevels = 1;
            d.ArraySize = 1;
            d.Format = desc.Format;
            d.SampleDesc.Count = 1;
            d.Usage = D3D11_USAGE_DEFAULT;
            d.BindFlags = 0;
            let mut dt: Option<ID3D11Texture2D> = None;
            if unsafe { device.CreateTexture2D(&d, None, Some(&mut dt)) }.is_err() {
                return;
            }
            let Some(dt) = dt else { return };
            self.desktop = Some(dt);
            self.desktop_w = rw as u32;
            self.desktop_h = rh as u32;
            self.desktop_ox = rx;
            self.desktop_oy = ry;
            self.desktop_is_region = true;
            self.desktop_format = desc.Format;
            self.frame_format = desc.Format;
        }
        let Some(desktop) = self.desktop.as_ref() else {
            return;
        };
        let bx = D3D11_BOX {
            left: x as u32,
            top: y as u32,
            front: 0,
            right: (x + rw) as u32,
            bottom: (y + rh) as u32,
            back: 1,
        };
        unsafe {
            context.CopySubresourceRegion(desktop, 0, 0, 0, 0, tex, 0, Some(&bx));
        }
        self.desktop_ox = rx;
        self.desktop_oy = ry;
        self.desktop_snapshot_tick = tick64();
        self.stale = true;
        let bytes = (rw as u64) * (rh as u64) * 4;
        self.copy_region_5s += bytes;
        self.copy_region_total += bytes;
    }

    pub fn refresh_desktop_region_via_bitblt(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    ) -> bool {
        if width <= 0 || height <= 0 {
            return false;
        }
        let reuse = self.desktop.is_some()
            && self.desktop_is_region
            && self.desktop_ox == x
            && self.desktop_oy == y
            && self.desktop_w == width as u32
            && self.desktop_h == height as u32
            && self.frame_format == DXGI_FORMAT_B8G8R8A8_UNORM;
        if !reuse {
            return self.seed_desktop_region_via_bitblt(device, context, x, y, width, height);
        }
        let Some(desktop) = self.desktop.as_ref().cloned() else {
            return self.seed_desktop_region_via_bitblt(device, context, x, y, width, height);
        };
        // task-60e：常驻 DIB/DC，只在尺寸变化时重建（每次重建 1.8MB DIB 要 ~20-30ms）。
        let need_new = self.dib_dc.is_none()
            || self.dib_bmp.is_none()
            || self.dib_w != width as u32
            || self.dib_h != height as u32;
        if need_new {
            unsafe {
                if let Some(dc) = self.dib_dc.take() {
                    let _ = DeleteDC(dc);
                }
                if let Some(bmp) = self.dib_bmp.take() {
                    let _ = DeleteObject(bmp);
                }
            }
            let mut bi = unsafe { std::mem::zeroed::<BITMAPINFO>() };
            bi.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: 0,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            };
            let ok = unsafe {
                let screen: HDC = GetDC(None);
                if screen.0.is_null() {
                    return false;
                }
                let mem = CreateCompatibleDC(Some(screen));
                let mut bits: *mut c_void = std::ptr::null_mut();
                let dib = CreateDIBSection(Some(screen), &bi, DIB_RGB_COLORS, &mut bits, None, 0);
                ReleaseDC(None, screen);
                match dib {
                    Ok(dib) => {
                        let _ = SelectObject(mem, HGDIOBJ(dib.0));
                        self.dib_dc = Some(mem);
                        self.dib_bmp = Some(HGDIOBJ(dib.0));
                        self.dib_bits = bits as usize;
                        self.dib_w = width as u32;
                        self.dib_h = height as u32;
                        true
                    }
                    Err(_) => {
                        let _ = DeleteDC(mem);
                        false
                    }
                }
            };
            if !ok {
                return false;
            }
        }
        let Some(mem) = self.dib_dc else {
            return false;
        };
        let bits = self.dib_bits as *mut c_void;
        let screen: HDC = unsafe { GetDC(None) };
        if screen.0.is_null() {
            return false;
        }
        let t_blt = qpc();
        let blt_ok = unsafe {
            BitBlt(
                mem,
                0,
                0,
                width,
                height,
                Some(screen),
                x,
                y,
                SRCCOPY, // task-60e：CAPTUREBLT 会让 BitBlt 等 DWM 合成（动画期实测 30~43ms），去掉
            )
            .is_ok()
        };
        unsafe { ReleaseDC(None, screen) };
        let blt_us = qpc_us(qpc() - t_blt);
        if !blt_ok {
            logline!("refresh desktop region bitblt failed {}x{} at ({},{})", width, height, x, y);
            return false;
        }
        // 传到临时纹理再 Copy 到 desktop：避免直接 UpdateSubresource 正在被上一帧 shader 采样的纹理。
        let t_up = qpc();
        let mut udesc = unsafe { std::mem::zeroed::<D3D11_TEXTURE2D_DESC>() };
        udesc.Width = width as u32;
        udesc.Height = height as u32;
        udesc.MipLevels = 1;
        udesc.ArraySize = 1;
        udesc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
        udesc.SampleDesc.Count = 1;
        udesc.Usage = D3D11_USAGE_DEFAULT;
        udesc.BindFlags = 0;
        let mut up: Option<ID3D11Texture2D> = None;
        if unsafe { device.CreateTexture2D(&udesc, None, Some(&mut up)) }.is_err() {
            return false;
        }
        let Some(up) = up else { return false };
        unsafe {
            context.UpdateSubresource(&up, 0, None, bits, (width * 4) as u32, 0);
            context.CopySubresourceRegion(&desktop, 0, 0, 0, 0, &up, 0, None);
        }
        let up_us = qpc_us(qpc() - t_up);
        self.desktop_snapshot_tick = tick64();
        self.stale = true;
        logline!(
            "refresh desktop=bitblt-region {}x{} origin=({},{}) blt_us={:.0} upload_us={:.0}",
            width,
            height,
            x,
            y,
            blt_us,
            up_us
        );
        true
    }

    /// 抓屏循环里每 5 秒打一次帧数。返回 true 表示这次打了。
    pub fn maybe_log_summary(&mut self) -> bool {
        let now = tick64();
        if now - self.summary_tick >= crate::K_DUP_SUMMARY_MS {
            self.summary_tick = now;
            logline!(
                "capture dupFrames5s={} total={} presentTotal={} excluded={} lagMs={:.1}",
                self.frames_5s,
                self.frames_total,
                self.present_total,
                self.excluded as i32,
                self.last_frame_lag_ms
            );
            // task-59：拷贝量对账（region=每帧区域拷；full=整屏快照尖峰）。
            let region = self.copy_region_5s as f64 / 1e6;
            let full = self.copy_full_5s as f64 / 1e6;
            let total = region + full;
            let ratio = if total > 0.0 {
                region / total * 100.0
            } else {
                100.0
            };
            logline!(
                "capture copy region={:.1}MB/s full={:.1}MB/s (ratio {:.0}% region)",
                region,
                full,
                ratio
            );
            self.copy_region_5s = 0;
            self.copy_full_5s = 0;
            self.frames_5s = 0;
            true
        } else {
            false
        }
    }

    /// --probe-log：把岛区域纹理读回 CPU，算平均色，验证玻璃采样内容是否随桌面变化。
    pub fn probe(&mut self, context: &ID3D11DeviceContext, device: &ID3D11Device) {
        if !self.probe_log {
            return;
        }
        let Some(capture) = self.capture.as_ref() else { return };
        let mut desc = unsafe { std::mem::zeroed::<D3D11_TEXTURE2D_DESC>() };
        unsafe { capture.GetDesc(&mut desc) };
        if self.probe.staging.is_none() || self.probe.w != desc.Width || self.probe.h != desc.Height {
            self.probe.staging = None;
            let mut sd = desc;
            sd.Usage = D3D11_USAGE_STAGING;
            sd.BindFlags = 0;
            sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            sd.MiscFlags = 0;
            let mut staging: Option<ID3D11Texture2D> = None;
            if unsafe { device.CreateTexture2D(&sd, None, Some(&mut staging)) }.is_ok() {
                self.probe.staging = staging;
                self.probe.w = desc.Width;
                self.probe.h = desc.Height;
            }
        }
        let Some(staging) = self.probe.staging.as_ref() else { return };

        unsafe { context.CopyResource(staging, capture) };
        let mut mapped = unsafe { std::mem::zeroed::<D3D11_MAPPED_SUBRESOURCE>() };
        if unsafe { context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }.is_err() {
            return;
        }

        let mut sr: i64 = 0;
        let mut sg: i64 = 0;
        let mut sb: i64 = 0;
        let mut n: i64 = 0;
        unsafe {
            let base = mapped.pData as *const u8;
            let mut y = 2u32;
            while y < self.probe.h {
                let row = base.add(y as usize * mapped.RowPitch as usize);
                let mut x = 2u32;
                while x < self.probe.w {
                    let p = row.add(x as usize * 4);
                    sb += *p as i64;
                    sg += *p.add(1) as i64;
                    sr += *p.add(2) as i64;
                    n += 1;
                    x += 7;
                }
                y += 7;
            }
            context.Unmap(staging, 0);
        }
        if n <= 0 {
            return;
        }
        logline!(
            "probe mean={},{},{} lagMs={:.1} size={}x{}",
            sr / n,
            sg / n,
            sb / n,
            self.last_frame_lag_ms,
            self.probe.w,
            self.probe.h
        );
    }
}

/// v0.5.8 调试：任意纹理 → BMP（staging 读回；只用于排查门禁差异）。
pub(crate) fn debug_dump_texture(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    tex: &ID3D11Texture2D,
    path: &str,
) -> bool {
    let mut desc = unsafe { std::mem::zeroed::<D3D11_TEXTURE2D_DESC>() };
    unsafe { tex.GetDesc(&mut desc) };
    let mut sd = desc;
    sd.Usage = D3D11_USAGE_STAGING;
    sd.BindFlags = 0;
    sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    sd.MiscFlags = 0;
    let mut staging: Option<ID3D11Texture2D> = None;
    if unsafe { device.CreateTexture2D(&sd, None, Some(&mut staging)) }.is_err() {
        return false;
    }
    let Some(staging) = staging else { return false };
    unsafe {
        context.CopyResource(&staging, tex);
    }
    let mut mapped = unsafe { std::mem::zeroed::<D3D11_MAPPED_SUBRESOURCE>() };
    if unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }.is_err() {
        return false;
    }
    let w = desc.Width as usize;
    let h = desc.Height as usize;
    let row = w * 4;
    let image_size = row * h;
    let file_size = 14 + 40 + image_size;
    let mut out: Vec<u8> = Vec::with_capacity(file_size);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(image_size as u32).to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    unsafe {
        let base = mapped.pData as *const u8;
        for y in (0..h).rev() {
            let src = base.add(y * mapped.RowPitch as usize);
            out.extend_from_slice(std::slice::from_raw_parts(src, row));
        }
        context.Unmap(&staging, 0);
    }
    std::fs::write(path, &out).is_ok()
}

/// QPC 差值 → 微秒（--perf-log 埋点用）。
fn qpc_us(delta: i64) -> f64 {    let freq = qpc_freq();
    if freq <= 0 {
        0.0
    } else {
        delta as f64 * 1_000_000.0 / freq as f64
    }
}

fn find_output(adapter: &IDXGIAdapter, mi: &MONITORINFO) -> Option<IDXGIOutput> {
    let mut i = 0u32;
    loop {
        let Ok(output) = (unsafe { adapter.EnumOutputs(i) }) else { break };
        let Ok(od) = (unsafe { output.GetDesc() }) else {
            i += 1;
            continue;
        };
        let _: DXGI_OUTPUT_DESC = od;
        if od.DesktopCoordinates.left == mi.rcMonitor.left
            && od.DesktopCoordinates.top == mi.rcMonitor.top
        {
            return Some(output);
        }
        i += 1;
    }
    None
}

/// 上游 Fly Island 真正用的是未文档化的 SetWindowCompositionAttribute(WCA_EXCLUDED_FROM_DDA=24)：
/// 只把窗口从 Desktop Duplication 里排除，其他截图路径仍然能看到岛。
fn set_wca_exclude(hwnd: HWND, exclude: bool) -> bool {
    unsafe {
        use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
        let Ok(user32) = GetModuleHandleW(PCWSTR::from_raw(
            windows::core::w!("user32.dll").as_ptr(),
        )) else {
            return false;
        };
        let name = windows::core::s!("SetWindowCompositionAttribute");
        let Some(proc) = GetProcAddress(user32, name) else { return false };
        let f: SetWindowCompositionAttributeFn = std::mem::transmute(proc);
        let mut value: BOOL = if exclude { BOOL::from(true) } else { BOOL::from(false) };
        let mut data = CompositionData {
            attribute: WCA_EXCLUDED_FROM_DDA,
            data: &mut value as *mut BOOL as *mut c_void,
            size: std::mem::size_of::<BOOL>(),
        };
        f(hwnd, &mut data).as_bool()
    }
}

// ---------------------------------------------------------------- v0.7.0：失败分类单测

#[cfg(test)]
mod capture_failure_tests {
    use super::*;

    fn hr(code: windows::core::HRESULT) -> u32 {
        code.0 as u32
    }

    #[test]
    fn classify_wait_timeout_is_not_a_failure() {
        // 桌面静止时 AcquireNextFrame 超时是正常路径，绝不能触发恢复。
        assert_eq!(classify_failure(hr(DXGI_ERROR_WAIT_TIMEOUT)), None);
    }

    #[test]
    fn classify_access_lost_and_device_errors() {
        assert_eq!(
            classify_failure(0x887A0026),
            Some(CaptureFailure::AccessLost),
            "ACCESS_LOST（锁屏/会话切换/拓扑变化）"
        );
        assert_eq!(
            classify_failure(0x887A0005),
            Some(CaptureFailure::DeviceRemoved),
            "DEVICE_REMOVED"
        );
        assert_eq!(
            classify_failure(0x887A0007),
            Some(CaptureFailure::DeviceReset),
            "DEVICE_RESET"
        );
        assert_eq!(
            classify_failure(0x887A0006),
            Some(CaptureFailure::DeviceReset),
            "DEVICE_HUNG 归入设备重置"
        );
        assert_eq!(
            classify_failure(0x887A0022),
            Some(CaptureFailure::Busy),
            "NOT_CURRENTLY_AVAILABLE（别的实例占用 duplication）"
        );
        assert_eq!(
            classify_failure(0x887A002B),
            Some(CaptureFailure::Denied),
            "ACCESS_DENIED"
        );
        assert_eq!(
            classify_failure(0x80004005),
            Some(CaptureFailure::Other(0x80004005))
        );
    }

    #[test]
    fn device_errors_require_full_recovery() {
        assert!(CaptureFailure::DeviceRemoved.needs_device_recovery());
        assert!(CaptureFailure::DeviceReset.needs_device_recovery());
        assert!(!CaptureFailure::AccessLost.needs_device_recovery());
        assert!(!CaptureFailure::Busy.needs_device_recovery());
    }

    #[test]
    fn failure_labels_are_stable_for_logs() {
        assert_eq!(CaptureFailure::AccessLost.as_str(), "access_lost");
        assert_eq!(CaptureFailure::DeviceRemoved.as_str(), "device_removed");
        assert_eq!(CaptureFailure::DeviceReset.as_str(), "device_reset");
        assert_eq!(CaptureFailure::Busy.as_str(), "busy");
        assert_eq!(CaptureFailure::Denied.as_str(), "denied");
        assert_eq!(CaptureFailure::Other(1).as_str(), "other");
    }

    #[test]
    fn reopen_backoff_grows_then_caps() {
        assert_eq!(reopen_backoff_ms(0), 100, "attempt 0 按 1 处理");
        assert_eq!(reopen_backoff_ms(1), 100);
        assert_eq!(reopen_backoff_ms(2), 200);
        assert_eq!(reopen_backoff_ms(3), 400);
        assert_eq!(reopen_backoff_ms(4), 800);
        assert_eq!(reopen_backoff_ms(5), 1_600);
        assert_eq!(reopen_backoff_ms(6), 2_000);
        assert_eq!(reopen_backoff_ms(999), 2_000, "封顶 2s，不无限增长");
    }

    #[test]
    fn take_failure_consumes_once() {
        // 直接构造 Capture 太重（需要 D3D device），这里只验证 Option 语义与分类：
        // 恢复状态机每 tick 只消费一次失败，避免同一失败重复触发 reopen。
        let mut f = Some(CaptureFailure::AccessLost);
        assert_eq!(f.take(), Some(CaptureFailure::AccessLost));
        assert_eq!(f.take(), None);
    }

    // ---- v0.12.2：HDR(FLOAT) ↔ SDR(BGRA) 帧格式切换导致动画黑帧的回归测试 ----

    #[test]
    fn region_snapshot_unchanged_when_rect_and_format_same() {
        let bgra = DXGI_FORMAT_B8G8R8A8_UNORM;
        assert!(!region_snapshot_needs_recreate(
            941, 392, bgra, 1450, 0, 941, 392, bgra, 1450, 0
        ));
    }

    #[test]
    fn region_snapshot_rebuilt_on_frame_format_switch() {
        // HDR 抓屏帧是 R16G16B16A16_FLOAT(10)，SDR 是 BGRA8(87)。
        // 切换后旧快照仍为旧格式 → 必须重建（否则 fill_region 的格式检查失败 → 玻璃黑帧）。
        let bgra = DXGI_FORMAT_B8G8R8A8_UNORM;
        let hdr = DXGI_FORMAT_R16G16B16A16_FLOAT;
        assert!(region_snapshot_needs_recreate(
            941, 392, hdr, 1450, 0, 941, 392, bgra, 1450, 0
        ));
        assert!(region_snapshot_needs_recreate(
            941, 392, bgra, 1450, 0, 941, 392, hdr, 1450, 0
        ));
    }

    #[test]
    fn region_snapshot_rebuilt_on_size_or_origin_change() {
        let bgra = DXGI_FORMAT_B8G8R8A8_UNORM;
        // 尺寸变化（如面板/窗口尺寸改动后 region 变化）
        assert!(region_snapshot_needs_recreate(
            941, 392, bgra, 1450, 0, 960, 480, bgra, 1450, 0
        ));
        // 位置变化（拖动/移动后 anchor 改变 → region 原点变化）
        assert!(region_snapshot_needs_recreate(
            941, 392, bgra, 1450, 0, 941, 392, bgra, 1383, 0
        ));
        // 纵向原点变化
        assert!(region_snapshot_needs_recreate(
            941, 392, bgra, 1450, 0, 941, 392, bgra, 1450, 12
        ));
    }

    // ---- v0.12.3：HDR(FLOAT 线性) 帧归一化到 sRGB BGRA ----

    #[test]
    fn hdr_lut_linear_to_srgb_endpoints_and_midtones() {
        let lut = hdr_srgb_lut();
        // half 位模式：0.0=0x0000，0.25=0x3400，0.5=0x3800，1.0=0x3C00，2.0=0x4000，-1.0=0xBC00
        assert_eq!(lut[0x0000], 0, "0 → 0");
        assert_eq!(lut[0x3C00], 255, "1.0 → 255");
        assert_eq!(lut[0xBC00], 0, "负值钳到 0");
        assert_eq!(lut[0x4000], 255, "HDR >1 钳到 255");
        // 中灰：线性 0.5 → sRGB ≈ 0.735 → 188；线性 0.25 → sRGB ≈ 0.537 → 137
        assert_eq!(lut[0x3800], 188, "线性 0.5 → sRGB 188");
        assert_eq!(lut[0x3400], 137, "线性 0.25 → sRGB 137");
    }

    #[test]
    fn hdr_lut_matches_srgb_formula() {
        // 与公式逐项对照（含 NaN / 非规格化值），确认查表实现与定义一致。
        let lut = hdr_srgb_lut();
        for bits in [0x0000u16, 0x0001, 0x1400, 0x3400, 0x3800, 0x3C00, 0x3E00, 0x4000, 0x7BFF, 0x7C00, 0x7E00, 0xBC00, 0xC000] {
            let v = half_to_f32(bits);
            let c = if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) };
            let s = if c <= 0.003_130_8 {
                12.92 * c
            } else {
                1.055 * c.powf(1.0 / 2.4) - 0.055
            };
            let want = (s * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
            assert_eq!(lut[bits as usize], want, "half=0x{bits:04X}");
        }
    }

    #[test]
    fn hdr_roundtrip_srgb_via_half() {
        // 自测钩子路径：sRGB u8 → 线性 half → 正向 LUT 回到 sRGB u8，应逐值误差 ≤1。
        let inv = bgra_to_hdr_lut();
        let fwd = hdr_srgb_lut();
        for i in 0..256usize {
            let back = fwd[inv[i] as usize] as i32;
            assert!(
                (back - i as i32).abs() <= 1,
                "srgb {i} -> half 0x{:04X} -> {back}",
                inv[i]
            );
        }
    }
}
