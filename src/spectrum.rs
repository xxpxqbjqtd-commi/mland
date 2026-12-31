//! v0.14.0：胶囊音频频谱（音频响应条）——WASAPI loopback 采集系统默认输出 → FFT → 5 条竖线。
//!
//! 设计（详见 `verify/v0140-spectrum/REPORT.md`）：
//! - **采集**：`IMMDeviceEnumerator::GetDefaultAudioEndpoint(eRender, eConsole)` → `IAudioClient`
//!   共享模式 + `AUDCLNT_STREAMFLAGS_LOOPBACK`（环回捕获，不改变播放；不需要虚拟声卡）。
//!   后台线程 `mland-spectrum`；懒启动（首次发现 SMTC 媒体会话时 `ensure_started`）；失败限频重试
//!   （3s），设备切换（默认端点 id 变化）时自动重开；不阻塞 UI。
//! - **分析**：2048 点 Hann 窗 FFT（hop 1024，约 47Hz 更新）→ 5 个对数频段（50–150 / 150–400 /
//!   400–1100 / 1100–3000 / 3000–9000 Hz）→ 每段幅度 dB → **全局 AGC**（跟踪全频段峰值、慢衰减，
//!   保留段间相对差与段内节拍起伏；另有绝对噪声门防泄漏/底噪被放大）+ 快起慢落平滑 → 0..1 的条高。
//!   静音/无包时按时间衰减（~0.6s 归零），不会停在最后一帧。
//! - **共享**：`SpectrumController` 用原子量暴露 `bars`（f32 位模式）/`capture_ok`/`audio_ms`
//!   （最近一次可听音频时刻，供 main 做「音频驱动快速媒体轮询」：播放/暂停检测 ≤ ~0.3s）。
//! - **显示门控在 main**：仅在「收起胶囊稳定态 && 媒体正在播放 && 采集就绪」时把条高传给文字层；
//!   展开/动画/贴边/暂停一律不显示（`text.rs` 收起层绘制，进折叠缓存键，30fps 重绘；动画期不参与）。
//!
//! 安全/健壮性：只读环回（不写音频）；采样格式只接受共享混音常见 32-bit float / 16-bit PCM，
//! 其它格式报错并隐藏频谱（不影响主功能）；线程内所有 COM 失败都转日志（限频）后重试，不 panic。

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::core::PWSTR;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};

/// 频谱竖线条数（与 `text.rs` 收起层绘制、main 传键一致）。
pub const K_BARS: usize = 5;

/// FFT 窗口（样本数）：2048 @ 48kHz = 42.7ms；相邻 hop 1024 → 约 47 次/秒更新。
pub const K_FFT: usize = 2048;
/// 相邻两次分析的步进。
pub const K_HOP: usize = 1024;

/// 5 个对数频段的边界（Hz）：低→高 = 左→右。
/// 低频（50–150）在 48kHz/2048 点下约 4 个 bin（分辨率 23.4Hz）；高频段容纳更多 bin。
pub const K_BAND_EDGES_HZ: [f32; K_BARS + 1] = [50.0, 150.0, 400.0, 1100.0, 3000.0, 9000.0];

/// **全局** AGC（不是每段各自 AGC——每段独立 AGC 会把段内泄漏/底噪也归一化到满格）：
/// - 跟踪「全频段最大幅度」的慢衰减峰值 `peak_db`（快攻慢落，时间常数 ~1.5s）；
/// - 增益 = `K_CEIL_DB - peak_db`（夹在 [-6, +24] dB）→ 把最近最响的频段顶到约 -8dB；
///   **段与段之间的相对差、同段内随节拍的起伏都保留**（条高随音乐动态变化，而不是持续满格）；
/// - 再按固定窗口 [-48dB, -8dB] 线性映射到 0..1；低于绝对噪声门（-60→-48dB 淡入）的段直接 0
///   （纯 100Hz 正弦在相邻频段的 -44dB 泄漏只会有 ~0.04，不会把 5 根条全带高）。
const K_CEIL_DB: f32 = -8.0;
const K_FLOOR_DB: f32 = -48.0;
const K_PEAK_INIT_DB: f32 = -18.0;
/// 每分析帧峰值回落比例（0.985 → 约 1.5s 时间常数；响歌切安静歌/战斗音效后不会长期踏平）。
const K_PEAK_DECAY: f32 = 0.985;
const K_GAIN_MIN: f32 = -6.0;
const K_GAIN_MAX: f32 = 24.0;
/// 条高平滑：快起（0.65）/稍慢落（0.18）——节拍上有弹性，不闪烁。
const K_ATTACK: f32 = 0.65;
const K_RELEASE: f32 = 0.18;
/// 绝对噪声门（dB）：低于 -60dB 的段视为无信号（gate=0）；-60→-48dB 线性淡入。
const K_NOISE_FLOOR_DB: f32 = -60.0;
const K_GATE_RANGE_DB: f32 = 12.0;
/// 静音衰减：每 ~25ms 乘 0.82（约 0.4s 归零）。
const K_DECAY_FACTOR: f32 = 0.82;
/// 静音衰减触发：最近一次可听音频超过 120ms 前。
const K_SILENCE_AFTER_MS: u64 = 120;
/// 判定「有可听音频」的频段幅度阈值（线性，≈ -60dBFS）——用于快速媒体轮询与 `audio_ms`。
pub const K_ACTIVE_AMP: f32 = 0.001;
/// `audio_ms` 的「最近有音频」窗口：音乐起/停后约 0.9s 内保持快速媒体轮询（pause/play 检测 ≤ ~0.3s）。
pub const K_AUDIO_RECENT_MS: u64 = 900;

// ====================================================================== 格式解析（纯函数，可单测）

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleKind {
    F32,
    I16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FmtInfo {
    pub rate: u32,
    pub channels: usize,
    pub block_align: usize,
    pub kind: SampleKind,
}

/// 从 WAVEFORMATEX 原始指针读采样格式（32-bit float / 16-bit PCM；含 WAVE_FORMAT_EXTENSIBLE）。
///
/// `0xFFFE` 时 SubFormat GUID 的 data1（偏移 24 字节）就是实际格式 tag（1=PCM / 3=IEEE float）。
unsafe fn parse_format_ptr(p: *const WAVEFORMATEX) -> Result<FmtInfo, String> {
    if p.is_null() {
        return Err("mix format pointer is null".to_string());
    }
    let wf = *p;
    let tag = if wf.wFormatTag == 0xFFFE && wf.cbSize >= 22 {
        let b = p as *const u8;
        u32::from_le_bytes([*b.add(24), *b.add(25), *b.add(26), *b.add(27)])
    } else {
        wf.wFormatTag as u32
    };
    parse_format_fields(
        tag,
        wf.wBitsPerSample as u32,
        wf.nChannels as u32,
        wf.nSamplesPerSec,
        wf.nBlockAlign as u32,
    )
}

fn parse_format_fields(
    tag: u32,
    bits: u32,
    channels: u32,
    rate: u32,
    block_align: u32,
) -> Result<FmtInfo, String> {
    if channels == 0 || channels > 8 {
        return Err(format!("unsupported channel count {channels}"));
    }
    if !(8_000..=192_000).contains(&rate) {
        return Err(format!("unsupported sample rate {rate}"));
    }
    let kind = match (tag, bits) {
        (3, 32) => SampleKind::F32,
        (1, 16) => SampleKind::I16,
        _ => {
            return Err(format!(
                "unsupported mix format (tag=0x{tag:04X}, bits={bits}; only 32f/16pcm supported)"
            ))
        }
    };
    let expect_align = (bits / 8) as usize * channels as usize;
    if block_align as usize != expect_align {
        return Err(format!(
            "unexpected block_align={block_align} (expect {expect_align} for {channels}ch {bits}bit)"
        ));
    }
    Ok(FmtInfo {
        rate,
        channels: channels as usize,
        block_align: block_align as usize,
        kind,
    })
}

/// 把一段交错 PCM 帧混成单声道（各声道平均）追加到 `out`。
unsafe fn decode_frames(info: &FmtInfo, data: *const u8, frames: u32, out: &mut Vec<f32>) {
    let ch = info.channels;
    let inv = 1.0 / ch as f32;
    match info.kind {
        SampleKind::F32 => {
            for f in 0..frames as usize {
                let base = data.add(f * info.block_align) as *const f32;
                let mut s = 0.0f32;
                for c in 0..ch {
                    let v = base.add(c).read_unaligned();
                    s += if v.is_finite() { v } else { 0.0 };
                }
                out.push(s * inv);
            }
        }
        SampleKind::I16 => {
            for f in 0..frames as usize {
                let base = data.add(f * info.block_align) as *const i16;
                let mut s = 0.0f32;
                for c in 0..ch {
                    s += base.add(c).read_unaligned() as f32;
                }
                out.push(s * inv / 32768.0);
            }
        }
    }
}

// ====================================================================== FFT / 频段 / AGC（纯函数，可单测）

fn hann_window() -> &'static [f32; K_FFT] {
    static W: OnceLock<[f32; K_FFT]> = OnceLock::new();
    W.get_or_init(|| {
        let mut w = [0.0f32; K_FFT];
        for (i, v) in w.iter_mut().enumerate() {
            let x = std::f32::consts::PI * 2.0 * i as f32 / (K_FFT as f32 - 1.0);
            *v = 0.5 - 0.5 * x.cos();
        }
        w
    })
}

/// 原地 radix-2 FFT（N = [`K_FFT`]，2 的幂）。
fn fft_in_place(re: &mut [f32; K_FFT], im: &mut [f32; K_FFT]) {
    let n = K_FFT;
    // bit-reversal 置换
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2usize;
    while len <= n {
        let ang = -2.0 * std::f32::consts::PI / len as f32;
        let (wlen_re, wlen_im) = (ang.cos(), ang.sin());
        let half = len >> 1;
        let mut start = 0usize;
        while start < n {
            let mut w_re = 1.0f32;
            let mut w_im = 0.0f32;
            for k in 0..half {
                let u_re = re[start + k];
                let u_im = im[start + k];
                let v_re = re[start + k + half] * w_re - im[start + k + half] * w_im;
                let v_im = re[start + k + half] * w_im + im[start + k + half] * w_re;
                re[start + k] = u_re + v_re;
                im[start + k] = u_im + v_im;
                re[start + k + half] = u_re - v_re;
                im[start + k + half] = u_im - v_im;
                let nw_re = w_re * wlen_re - w_im * wlen_im;
                let nw_im = w_re * wlen_im + w_im * wlen_re;
                w_re = nw_re;
                w_im = nw_im;
            }
            start += len;
        }
        len <<= 1;
    }
}

/// 5 个频段的线性幅度（0..1+；满幅正弦 ≈ 0.5；宽带噪声按段内能量和开方）。
pub fn band_amps(samples: &[f32; K_FFT], rate: u32) -> [f32; K_BARS] {
    let w = hann_window();
    let mut re = [0.0f32; K_FFT];
    let mut im = [0.0f32; K_FFT];
    let mut wsum = 0.0f32;
    for i in 0..K_FFT {
        let s = if samples[i].is_finite() { samples[i] } else { 0.0 };
        re[i] = s * w[i];
        wsum += w[i];
    }
    fft_in_place(&mut re, &mut im);
    let scale = 2.0 / wsum.max(1e-9);
    let bin_hz = rate as f32 / K_FFT as f32;
    let max_bin = K_FFT / 2; // inclusive = 1024
    let mut out = [0.0f32; K_BARS];
    for b in 0..K_BARS {
        let lo = ((K_BAND_EDGES_HZ[b] / bin_hz).ceil() as usize).max(1);
        let mut hi = ((K_BAND_EDGES_HZ[b + 1] / bin_hz).ceil() as usize).min(max_bin);
        if hi <= lo {
            hi = (lo + 1).min(max_bin + 1);
        }
        let mut p = 0.0f32;
        for k in lo..hi {
            p += re[k] * re[k] + im[k] * im[k];
        }
        out[b] = p.max(0.0).sqrt() * scale;
    }
    out
}

/// 全局 AGC + 平滑状态（只在音频线程内使用）。
#[derive(Clone)]
pub struct Analyzer {
    /// 全频段最大幅度的慢衰减峰值（dB）。
    peak_db: f32,
    smooth: [f32; K_BARS],
}

impl Analyzer {
    pub fn new() -> Self {
        Analyzer {
            peak_db: K_PEAK_INIT_DB,
            smooth: [0.0; K_BARS],
        }
    }

    /// 喂一帧 2048 样本（已混单声道）；返回 (条高 0..1, 本帧最大频段幅度)。
    pub fn process(&mut self, samples: &[f32; K_FFT], rate: u32) -> ([f32; K_BARS], f32) {
        let amps = band_amps(samples, rate);
        let mut bars = [0.0f32; K_BARS];
        let mut max_amp = 0.0f32;
        let mut db = [0.0f32; K_BARS];
        let mut frame_peak = -140.0f32;
        for i in 0..K_BARS {
            let a = amps[i].max(0.0);
            if a > max_amp {
                max_amp = a;
            }
            db[i] = 20.0 * a.max(1e-7).log10();
            if db[i] > frame_peak {
                frame_peak = db[i];
            }
        }
        // 全局峰值：快攻慢落。
        if frame_peak > self.peak_db {
            self.peak_db = frame_peak;
        } else {
            self.peak_db = (self.peak_db * K_PEAK_DECAY + frame_peak * (1.0 - K_PEAK_DECAY))
                .max(-80.0);
        }
        let gain = (K_CEIL_DB - self.peak_db).clamp(K_GAIN_MIN, K_GAIN_MAX);
        let span = (K_CEIL_DB - K_FLOOR_DB).max(1.0);
        for i in 0..K_BARS {
            let adj = db[i] + gain;
            let gate = ((db[i] - K_NOISE_FLOOR_DB) / K_GATE_RANGE_DB).clamp(0.0, 1.0);
            let raw = ((adj - K_FLOOR_DB) / span).clamp(0.0, 1.0) * gate;
            let prev = self.smooth[i];
            let next = if raw > prev {
                prev + (raw - prev) * K_ATTACK
            } else {
                prev + (raw - prev) * K_RELEASE
            };
            self.smooth[i] = next.clamp(0.0, 1.0);
            bars[i] = self.smooth[i];
        }
        (bars, max_amp)
    }

    /// 无音频包时的静音衰减（每 ~25ms 调一次）；返回衰减后的条高。
    pub fn decay(&mut self) -> [f32; K_BARS] {
        for i in 0..K_BARS {
            let v = self.smooth[i] * K_DECAY_FACTOR;
            self.smooth[i] = if v < 0.008 { 0.0 } else { v };
        }
        self.peak_db = (self.peak_db - 0.5).max(-80.0);
        self.smooth
    }
}

impl Default for Analyzer {
    fn default() -> Self {
        Self::new()
    }
}

// ====================================================================== 控制器（共享原子量 + 后台线程）

struct Shared {
    /// 每段条高（f32 位模式；0..1）。
    bars: [AtomicU32; K_BARS],
    /// 环回采集是否已就绪（Start 成功后 true；会话结束/失败 false）。
    capture_ok: AtomicBool,
    /// 最近一次「可听音频」的 tick64 毫秒（0 = 从未）。
    audio_ms: AtomicU64,
    stop: AtomicBool,
}

fn clear_bars(shared: &Shared) {
    for b in &shared.bars {
        b.store(0, Ordering::Relaxed);
    }
}

fn write_bars(shared: &Shared, bars: &[f32; K_BARS]) {
    for (b, v) in shared.bars.iter().zip(bars.iter()) {
        let x = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
        b.store(x.to_bits(), Ordering::Relaxed);
    }
}

/// 胶囊频谱控制器（主线程持有；无锁读取；线程懒启动，Drop 时停止并 join）。
pub struct SpectrumController {
    shared: Arc<Shared>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl SpectrumController {
    pub fn new() -> Self {
        SpectrumController {
            shared: Arc::new(Shared {
                bars: std::array::from_fn(|_| AtomicU32::new(0)),
                capture_ok: AtomicBool::new(false),
                audio_ms: AtomicU64::new(0),
                stop: AtomicBool::new(false),
            }),
            handle: Mutex::new(None),
        }
    }

    /// 懒启动采集线程（幂等；线程意外退出可重启）。由 main 在发现媒体会话时调用。
    pub fn ensure_started(&self) {
        let mut guard = match self.handle.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if let Some(h) = guard.as_ref() {
            if !h.is_finished() {
                return;
            }
        }
        let shared = self.shared.clone();
        match std::thread::Builder::new()
            .name("mland-spectrum".to_string())
            .spawn(move || capture_thread(shared))
        {
            Ok(h) => {
                *guard = Some(h);
                crate::logline!("spectrum capture thread started");
            }
            Err(e) => {
                crate::logline!("spectrum capture thread spawn failed: {e} (bars hidden)");
            }
        }
    }

    /// 采集是否就绪（Start 成功后 true）。
    pub fn capture_ok(&self) -> bool {
        self.shared.capture_ok.load(Ordering::Relaxed)
    }

    /// 5 段条高（0..1）。
    pub fn bars(&self) -> [f32; K_BARS] {
        std::array::from_fn(|i| {
            let v = f32::from_bits(self.shared.bars[i].load(Ordering::Relaxed));
            if v.is_finite() {
                v.clamp(0.0, 1.0)
            } else {
                0.0
            }
        })
    }

    /// 量化到 0..100（进文字层缓存键；避免浮点抖动造成无谓重画）。
    pub fn levels_u8(&self) -> [u8; K_BARS] {
        let b = self.bars();
        std::array::from_fn(|i| (b[i] * 100.0).round().clamp(0.0, 100.0) as u8)
    }

    /// 最近 `K_AUDIO_RECENT_MS` 内是否有可听音频（供 main 快速媒体轮询）。
    pub fn audio_recent(&self, now_ms: u64) -> bool {
        if !self.capture_ok() {
            return false;
        }
        let last = self.shared.audio_ms.load(Ordering::Relaxed);
        last != 0 && now_ms.saturating_sub(last) <= K_AUDIO_RECENT_MS
    }

    /// 停止并 join 采集线程（Drop 自动调用；也可显式提前停）。
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        let mut guard = match self.handle.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if let Some(h) = guard.take() {
            let _ = h.join();
        }
    }
}

impl Default for SpectrumController {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for SpectrumController {
    fn drop(&mut self) {
        self.stop();
    }
}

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

fn capture_thread(shared: Arc<Shared>) {
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if hr.is_err() {
        crate::logline!(
            "spectrum capture: CoInitializeEx failed hr=0x{:08X} (bars hidden)",
            hr.0 as u32
        );
        return;
    }
    let mut last_err_log = 0u64;
    while !shared.stop.load(Ordering::Relaxed) {
        match capture_session(&shared) {
            Ok(reason) => {
                crate::logline!("spectrum capture session ended reason={}", reason);
            }
            Err(e) => {
                let now = crate::util::tick64();
                if now.saturating_sub(last_err_log) >= 30_000 {
                    last_err_log = now;
                    crate::logline!(
                        "spectrum capture unavailable: {} (retry in 3s; bars hidden)",
                        e
                    );
                }
            }
        }
        shared.capture_ok.store(false, Ordering::Relaxed);
        clear_bars(&shared);
        // 3s 重试等待（100ms 片，便于快速退出）。
        let mut waited = 0u64;
        while waited < 3000 && !shared.stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(100));
            waited += 100;
        }
    }
    shared.capture_ok.store(false, Ordering::Relaxed);
    clear_bars(&shared);
    crate::logline!("spectrum capture thread stopped");
    unsafe { CoUninitialize() };
}

/// 一次环回采集会话（成功返回 = 正常结束/设备切换；Err = 失败，外层重试）。
fn capture_session(shared: &Shared) -> Result<&'static str, String> {
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|e| format!("MMDeviceEnumerator: 0x{:08X}", e.code().0 as u32))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| format!("GetDefaultAudioEndpoint: 0x{:08X}", e.code().0 as u32))?;
        let device_id = take_pwstr(
            device
                .GetId()
                .map_err(|e| format!("device.GetId: 0x{:08X}", e.code().0 as u32))?,
        );
        let client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| format!("IAudioClient.Activate: 0x{:08X}", e.code().0 as u32))?;
        let fmt_ptr = client
            .GetMixFormat()
            .map_err(|e| format!("GetMixFormat: 0x{:08X}", e.code().0 as u32))?;
        let info = match parse_format_ptr(fmt_ptr) {
            Ok(i) => i,
            Err(e) => {
                CoTaskMemFree(Some(fmt_ptr as *const core::ffi::c_void));
                return Err(e);
            }
        };
        let init = client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_LOOPBACK,
            1_000_000, // 100ms 缓冲（100ns 单位）
            0,
            fmt_ptr,
            None,
        );
        CoTaskMemFree(Some(fmt_ptr as *const core::ffi::c_void));
        init.map_err(|e| {
            format!(
                "IAudioClient.Initialize(loopback): 0x{:08X}",
                e.code().0 as u32
            )
        })?;
        let cap: IAudioCaptureClient = client
            .GetService()
            .map_err(|e| format!("GetService(IAudioCaptureClient): 0x{:08X}", e.code().0 as u32))?;
        client
            .Start()
            .map_err(|e| format!("IAudioClient.Start: 0x{:08X}", e.code().0 as u32))?;

        shared.capture_ok.store(true, Ordering::Relaxed);
        let short_id: String = device_id.chars().take(28).collect();
        crate::logline!(
            "spectrum capture started rate={} channels={} kind={:?} endpoint={}",
            info.rate,
            info.channels,
            info.kind,
            short_id
        );

        let mut analyzer = Analyzer::new();
        let mut pending: Vec<f32> = Vec::with_capacity(K_FFT * 2);
        let mut last_endpoint_check = crate::util::tick64();
        let mut last_decay_ms = 0u64;
        let end_reason: &'static str;
        loop {
            if shared.stop.load(Ordering::Relaxed) {
                end_reason = "stop";
                break;
            }
            // 默认输出设备热切换（蓝牙/DAC）：id 变了 → 重开（外层循环重建会话）。
            let now = crate::util::tick64();
            if now.saturating_sub(last_endpoint_check) >= 5000 {
                last_endpoint_check = now;
                let cur = enumerator
                    .GetDefaultAudioEndpoint(eRender, eConsole)
                    .ok()
                    .and_then(|d| d.GetId().ok())
                    .map(|p| take_pwstr(p));
                if cur.as_deref() != Some(device_id.as_str()) {
                    end_reason = "endpoint-changed";
                    break;
                }
            }

            let mut got_packet = false;
            loop {
                let next = match cap.GetNextPacketSize() {
                    Ok(n) => n,
                    Err(e) => {
                        let _ = client.Stop();
                        return Err(format!(
                            "GetNextPacketSize: 0x{:08X}",
                            e.code().0 as u32
                        ));
                    }
                };
                if next == 0 {
                    break;
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames: u32 = 0;
                let mut flags: u32 = 0;
                if let Err(e) = cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None) {
                    let _ = client.Stop();
                    return Err(format!("GetBuffer: 0x{:08X}", e.code().0 as u32));
                }
                if frames == 0 {
                    break;
                }
                got_packet = true;
                let silent =
                    (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0 || data.is_null();
                if silent {
                    pending.resize(pending.len() + frames as usize, 0.0);
                } else {
                    decode_frames(&info, data, frames, &mut pending);
                }
                let _ = cap.ReleaseBuffer(frames);

                // 攒够一个窗口就分析（hop 1024）。
                let mut any_audio = false;
                while pending.len() >= K_FFT {
                    let mut win = [0.0f32; K_FFT];
                    win.copy_from_slice(&pending[..K_FFT]);
                    let (bars, max_amp) = analyzer.process(&win, info.rate);
                    write_bars(shared, &bars);
                    if max_amp > K_ACTIVE_AMP {
                        any_audio = true;
                    }
                    pending.drain(..K_HOP);
                }
                // 防御：异常积压时只保留最近一个窗口。
                if pending.len() > K_FFT * 8 {
                    let cut = pending.len() - K_FFT;
                    pending.drain(..cut);
                }
                if any_audio {
                    shared.audio_ms.store(crate::util::tick64(), Ordering::Relaxed);
                }
            }

            // 静音衰减：超过 120ms 没有可听音频（无包或静音包）→ 每 ~25ms 衰减一次，避免停在最后一帧。
            let now2 = crate::util::tick64();
            let last_audio = shared.audio_ms.load(Ordering::Relaxed);
            let audible_recent =
                last_audio != 0 && now2.saturating_sub(last_audio) <= K_SILENCE_AFTER_MS;
            if !audible_recent && now2.saturating_sub(last_decay_ms) >= 25 {
                last_decay_ms = now2;
                let bars = analyzer.decay();
                write_bars(shared, &bars);
            }
            if !got_packet {
                std::thread::sleep(Duration::from_millis(8));
            }
        }

        let _ = client.Stop();
        shared.capture_ok.store(false, Ordering::Relaxed);
        clear_bars(shared);
        crate::logline!(
            "spectrum capture stopped reason={} rate={} channels={}",
            end_reason,
            info.rate,
            info.channels
        );
        Ok(end_reason)
    }
}

// ====================================================================== 单测（纯逻辑；不碰真实音频设备）

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, freq: f32, amp: f32) -> [f32; K_FFT] {
        let mut s = [0.0f32; K_FFT];
        for (i, v) in s.iter_mut().enumerate() {
            let t = i as f32 / rate as f32;
            *v = (2.0 * std::f32::consts::PI * freq * t).sin() * amp;
        }
        s
    }

    fn argmax(a: &[f32; K_BARS]) -> usize {
        let mut idx = 0;
        for i in 1..K_BARS {
            if a[i] > a[idx] {
                idx = i;
            }
        }
        idx
    }

    #[test]
    fn format_parse_accepts_float32_and_i16_and_rejects_others() {
        let f = parse_format_fields(3, 32, 2, 48_000, 8).unwrap();
        assert_eq!(f.kind, SampleKind::F32);
        assert_eq!((f.rate, f.channels, f.block_align), (48_000, 2, 8));
        let i = parse_format_fields(1, 16, 2, 44_100, 4).unwrap();
        assert_eq!(i.kind, SampleKind::I16);
        assert_eq!((i.rate, i.channels, i.block_align), (44_100, 2, 4));
        // 24-bit / 32-bit PCM / 单声道 float 等不支持 → Err（隐藏频谱，不影响主功能）
        assert!(parse_format_fields(1, 24, 2, 48_000, 6).is_err());
        assert!(parse_format_fields(1, 32, 2, 48_000, 8).is_err());
        assert!(parse_format_fields(3, 32, 2, 48_000, 4).is_err(), "block_align 不一致");
        assert!(parse_format_fields(3, 32, 0, 48_000, 0).is_err());
        assert!(parse_format_fields(3, 32, 2, 0, 8).is_err());
    }

    #[test]
    fn fft_bands_map_tones_to_expected_bar() {
        // 5 个频段分别用典型频率激励：100 / 250 / 700 / 2000 / 6000 Hz。
        let cases: [(f32, usize); 5] = [
            (100.0, 0),
            (250.0, 1),
            (700.0, 2),
            (2000.0, 3),
            (6000.0, 4),
        ];
        for (freq, want_band) in cases {
            let s = tone(48_000, freq, 0.5);
            let amps = band_amps(&s, 48_000);
            assert_eq!(
                argmax(&amps),
                want_band,
                "freq={freq}Hz 应落在频段 {want_band}；amps={amps:?}"
            );
            assert!(
                amps[want_band] > 0.15,
                "freq={freq}Hz 目标频段幅度应明显（满幅正弦≈0.5）：amps={amps:?}"
            );
            // 目标频段应显著强于其它段（Hann 旁瓣泄漏很小）
            for (i, a) in amps.iter().enumerate() {
                if i != want_band {
                    assert!(
                        *a < amps[want_band] * 0.25,
                        "freq={freq}Hz 频段 {i} 泄漏过大：amps={amps:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn silence_gives_near_zero_band_amps() {
        let amps = band_amps(&[0.0f32; K_FFT], 48_000);
        for a in amps {
            assert!(a < 1e-4, "静音应接近 0：{amps:?}");
        }
        // 直流也不应把条打高（Hann 窗抑制 + 频段从 50Hz 起）
        let dc = [0.5f32; K_FFT];
        let amps = band_amps(&dc, 48_000);
        assert!(amps.iter().all(|a| *a < 0.05), "DC 不应显著激励：{amps:?}");
    }

    #[test]
    fn analyzer_reacts_to_tone_and_decays_on_silence() {
        let mut an = Analyzer::new();
        let mut bars = [0.0f32; K_BARS];
        for _ in 0..12 {
            let (b, max_amp) = an.process(&tone(48_000, 700.0, 0.4), 48_000);
            bars = b;
            assert!(max_amp > K_ACTIVE_AMP, "可听音频应可触发快速轮询");
        }
        assert!(bars[2] > 0.6, "700Hz 连续激励后第 3 段（index 2）应高：{bars:?}");
        for (i, v) in bars.iter().enumerate() {
            if i != 2 {
                assert!(
                    *v < 0.08,
                    "纯 700Hz 不应把其它段带高（AGC 底噪门）：bars={bars:?}"
                );
            }
        }
        // 静音窗口：快起慢落 + 静音衰减 → 明显下降；多次衰减后归零。
        let mut b = bars;
        for _ in 0..6 {
            let (nb, _) = an.process(&[0.0f32; K_FFT], 48_000);
            b = nb;
        }
        assert!(b[2] < bars[2] * 0.6, "静音几帧后应明显回落：{bars:?} -> {b:?}");
        for _ in 0..40 {
            b = an.decay();
        }
        assert!(b.iter().all(|v| *v <= 0.01), "持续静音应归零：{b:?}");
    }

    #[test]
    fn analyzer_agc_adapts_to_quiet_and_loud_signals() {
        // 先给一个很响的低频，再切到安静的中频：AGC 参考回落，安静信号最终仍可见。
        let mut an = Analyzer::new();
        for _ in 0..20 {
            let _ = an.process(&tone(48_000, 250.0, 0.9), 48_000);
        }
        let mut bars = [0.0f32; K_BARS];
        for _ in 0..200 {
            let (b, _) = an.process(&tone(48_000, 700.0, 0.02), 48_000);
            bars = b;
        }
        assert!(
            bars[2] > 0.15,
            "AGC 应让安静 (0.02) 的中频在 ~4s 内可见：{bars:?}"
        );
    }

    #[test]
    fn controller_is_lazy_and_safe_without_audio() {
        let c = SpectrumController::new();
        assert!(!c.capture_ok(), "未启动采集前 capture_ok=false（条隐藏）");
        assert!(!c.audio_recent(crate::util::tick64()), "无采集 → 无音频近期");
        assert_eq!(c.bars(), [0.0; K_BARS]);
        assert_eq!(c.levels_u8(), [0; K_BARS]);
        // 幂等 stop（未启动也不 panic）；Drop 再 stop 一次也安全。
        c.stop();
        c.stop();
    }

    #[test]
    fn levels_quantize_0_to_100() {
        let c = SpectrumController::new();
        write_bars(&c.shared, &[0.0, 0.004, 0.5, 0.99, 1.0]);
        assert_eq!(c.levels_u8(), [0, 0, 50, 99, 100]);
        write_bars(&c.shared, &[1.5, -1.0, f32::NAN, 0.123, 0.876]);
        let l = c.levels_u8();
        assert_eq!(l, [100, 0, 0, 12, 88]);
        assert!(c.bars().iter().all(|v| (0.0..=1.0).contains(v)));
    }

    #[test]
    fn i16_decode_mixes_channels_and_normalizes() {
        let info = FmtInfo {
            rate: 48_000,
            channels: 2,
            block_align: 4,
            kind: SampleKind::I16,
        };
        // 2 帧：L/R = 16384/0, -32768/-32768
        let raw: [i16; 4] = [16384, 0, -32768, -32768];
        let mut out = Vec::new();
        unsafe {
            decode_frames(&info, raw.as_ptr() as *const u8, 2, &mut out);
        }
        assert_eq!(out.len(), 2);
        assert!((out[0] - 0.25).abs() < 1e-4, "{out:?}");
        assert!((out[1] + 1.0).abs() < 1e-4, "{out:?}");
    }
}
