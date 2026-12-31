//! Windows.Graphics.Capture（WGC）抓屏后端（v0.5.8）。
//!
//! 与 `capture.rs`（DXGI Desktop Duplication）**接口语义对齐**：
//!   - `acquire_region(device, ctx, hwnd, w, h, timeout_ms)`：把"岛窗口当前区域"的桌面内容
//!     更新进内部 capture 纹理（玻璃 shader 采样它）；区域裁剪/贴边规则与 capture.rs 完全一致。
//!   - `srv()`：给玻璃 pass 采样；`ensure_capture`：窗口尺寸变化时重建纹理。
//!   - `invalidate()/retry_due()/maybe_log_summary()`：断流恢复/重试/日志。
//!
//! 线程模型：`CreateFreeThreaded` 帧池（不需要消息泵），全部操作在 UI 线程 tick 里做；
//! 每 tick 把池里的帧 drain 到最新一帧再拷贝（WGC 帧按合成节拍到达，drain 可避免拿到排队旧帧）。
//! 失败时由 main.rs 回退到 DDA（低完整性进程 / WGC 不可用 / cursor 属性设置失败等）。
//!
//! 玻璃外观纪律：本模块只负责"桌面内容来源"，输出纹理格式（BGRA8）、尺寸、区域取整规则
//! 与 capture.rs 保持一致；不参与任何 shader/参数/混合/裁剪逻辑。

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use windows::core::{factory, Interface};
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
    GraphicsCaptureSession,
};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::DirectX::Direct3D11::{IDirect3DDevice, IDirect3DSurface};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11ShaderResourceView, ID3D11Texture2D,
    D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

use crate::logline;
use crate::util::{qpc, qpc_freq, tick64};

/// WGC 帧池 buffer 数：2 个足够（每个 buffer 是整屏 BGRA，4K 约 33MB，2 个 ≈ 63MB VRAM）。
const K_WGC_FRAME_BUFFERS: i32 = 2;
const K_WGC_FAIL_LOG_MS: u64 = 30_000;

fn qpc_us(delta: i64) -> f64 {
    let f = qpc_freq();
    if f <= 0 {
        0.0
    } else {
        delta as f64 * 1_000_000.0 / f as f64
    }
}

fn qpc_to_100ns(ticks: i64) -> i64 {
    let f = qpc_freq();
    if f <= 0 {
        ticks
    } else {
        (ticks as i128 * 10_000_000i128 / f as i128) as i64
    }
}

pub struct WgcCapture {
    item: Option<GraphicsCaptureItem>,
    pool: Option<Direct3D11CaptureFramePool>,
    session: Option<GraphicsCaptureSession>,
    rt_device: Option<IDirect3DDevice>,
    capture: Option<ID3D11Texture2D>,
    srv: Option<ID3D11ShaderResourceView>,
    frame_format: DXGI_FORMAT,
    /// duplication/capture 所在 output 的屏幕原点（区域裁剪用；与 capture.rs 同语义）。
    mon_ox: i32,
    mon_oy: i32,
    frame_w: u32,
    frame_h: u32,
    stale: bool,
    pub frames_5s: i64,
    pub frames_total: i64,
    pub last_acquire_us: f64,
    pub last_copy_us: f64,
    pub last_frame_age_ms: f64,
    pub last_err: u32,
    summary_tick: u64,
    last_fail_log_tick: u64,
    probe_log: bool,
    probe_staging: Option<ID3D11Texture2D>,
    /// v0.5.8：WGC 自己的"区域桌面快照"（动画/拖动/dump 时按新窗口矩形重填；内容来自 WGC 合成帧，
    /// 与 DDA 的 BitBlt 快照同源但不会因为 WGC session 导致 GDI 抓不到岛窗口）。
    snap: Option<ID3D11Texture2D>,
    snap_x: i32,
    snap_y: i32,
    snap_w: u32,
    snap_h: u32,
    snap_tick: u64,
    /// FrameArrived 回调把"最新一帧"放这里（drain 旧帧），UI 线程 stall 时不会因 frame pool
    /// backpressure 让 WGC 停止产帧 → 避免动画/渲染卡顿时帧龄飙到 100ms+。
    slot: Arc<Mutex<Option<(Direct3D11CaptureFrame, i64)>>>,
    slot_stop: Arc<AtomicBool>,
    token: Option<i64>,
    probe_w: u32,
    probe_h: u32,
    logged_bad_format: bool,
    /// v0.7.0：最近一次成功取到帧的 tick64 ms（0 = 还没取到过）；停摆检测用。
    last_frame_tick: u64,
    /// v0.7.0 测试钩子：暂停供帧（模拟 FrameArrived 停摆/设备丢失），验证 stall→恢复。
    debug_freeze: bool,
}

/// v0.7.0 纯函数：WGC 帧流是否停摆（超过阈值没新帧）。`last=0`（还没首帧）不算停摆。
pub fn frame_stall_due(now: u64, last_frame_tick: u64, threshold_ms: u64) -> bool {
    last_frame_tick != 0 && now.saturating_sub(last_frame_tick) >= threshold_ms
}

impl WgcCapture {
    pub fn new(probe_log: bool) -> WgcCapture {
        WgcCapture {
            item: None,
            pool: None,
            session: None,
            rt_device: None,
            capture: None,
            srv: None,
            frame_format: DXGI_FORMAT_B8G8R8A8_UNORM,
            mon_ox: 0,
            mon_oy: 0,
            frame_w: 0,
            frame_h: 0,
            stale: true,
            frames_5s: 0,
            frames_total: 0,
            last_acquire_us: 0.0,
            last_copy_us: 0.0,
            last_frame_age_ms: 0.0,
            last_err: 0,
            summary_tick: 0,
            last_fail_log_tick: 0,
            probe_log,
            probe_staging: None,
            snap: None,
            snap_x: 0,
            snap_y: 0,
            snap_w: 0,
            snap_h: 0,
            snap_tick: 0,
            slot: Arc::new(Mutex::new(None)),
            slot_stop: Arc::new(AtomicBool::new(false)),
            token: None,
            probe_w: 0,
            probe_h: 0,
            logged_bad_format: false,
            last_frame_tick: 0,
            debug_freeze: false,
        }
    }

    pub fn srv(&self) -> Option<&ID3D11ShaderResourceView> {
        self.srv.as_ref()
    }

    /// 岛区域 capture 纹理（WGC 后端在 --freeze-backdrop/动画结束等场景，由 DDA 侧 desktop
    /// 快照（BitBlt seed）填充它，保证玻璃内容与 DDA 基线逐像素一致）。
    pub fn texture(&self) -> Option<&ID3D11Texture2D> {
        self.capture.as_ref()
    }

    pub fn is_open(&self) -> bool {
        self.pool.is_some() && self.session.is_some()
    }

    /// 打开 WGC：monitor item → 自由线程帧池 → session（关光标/边框）→ StartCapture。
    /// 返回 false 时 main.rs 回退 DDA。
    pub fn open(&mut self, device: &ID3D11Device, hwnd: HWND) -> bool {
        self.shutdown();
        let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
        let mut mi = unsafe { std::mem::zeroed::<MONITORINFO>() };
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        unsafe {
            let _ = GetMonitorInfoW(mon, &mut mi);
        }
        self.mon_ox = mi.rcMonitor.left;
        self.mon_oy = mi.rcMonitor.top;

        let dxgi: IDXGIDevice = match device.cast() {
            Ok(v) => v,
            Err(e) => {
                logline!("wgc open: no IDXGIDevice hr=0x{:08X}", e.code().0 as u32);
                return false;
            }
        };
        let rt: IDirect3DDevice = match unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) } {
            Ok(insp) => match insp.cast() {
                Ok(v) => v,
                Err(e) => {
                    logline!("wgc open: cast IDirect3DDevice hr=0x{:08X}", e.code().0 as u32);
                    return false;
                }
            },
            Err(e) => {
                logline!("wgc open: CreateDirect3D11DeviceFromDXGIDevice hr=0x{:08X}", e.code().0 as u32);
                return false;
            }
        };
        let interop: IGraphicsCaptureItemInterop =
            match factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>() {
                Ok(v) => v,
                Err(e) => {
                    logline!("wgc open: factory hr=0x{:08X}", e.code().0 as u32);
                    return false;
                }
            };
        let item: GraphicsCaptureItem = match unsafe { interop.CreateForMonitor(mon) } {
            Ok(v) => v,
            Err(e) => {
                let code = e.code().0 as u32;
                self.last_err = code;
                let now = tick64();
                if now - self.last_fail_log_tick >= K_WGC_FAIL_LOG_MS {
                    self.last_fail_log_tick = now;
                    logline!(
                        "wgc CreateForMonitor failed hr=0x{:08X} (low integrity/unsupported -> fallback DDA)",
                        code
                    );
                }
                return false;
            }
        };
        let size = match item.Size() {
            Ok(v) => v,
            Err(e) => {
                logline!("wgc item.Size failed hr=0x{:08X}", e.code().0 as u32);
                return false;
            }
        };
        let pool = match Direct3D11CaptureFramePool::CreateFreeThreaded(
            &rt,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            K_WGC_FRAME_BUFFERS,
            size,
        ) {
            Ok(v) => v,
            Err(e) => {
                logline!("wgc CreateFreeThreaded failed hr=0x{:08X}", e.code().0 as u32);
                return false;
            }
        };
        let session = match pool.CreateCaptureSession(&item) {
            Ok(v) => v,
            Err(e) => {
                logline!("wgc CreateCaptureSession failed hr=0x{:08X}", e.code().0 as u32);
                let _ = pool.Close();
                return false;
            }
        };
        // 光标必须关：否则 WGC 会把鼠标指针画进抓屏帧，玻璃输入与 DDA 不一致（见 PROBE §6）。
        if let Err(e) = session.SetIsCursorCaptureEnabled(false) {
            logline!(
                "wgc SetIsCursorCaptureEnabled failed hr=0x{:08X} -> fallback DDA (cursor mismatch)",
                e.code().0 as u32
            );
            let _ = session.Close();
            let _ = pool.Close();
            return false;
        }
        // 边框：显示器抓取本机不画边框（PROBE §7），但仍显式关闭；Win10 老版本属性不存在则忽略。
        let border_disabled = session.SetIsBorderRequired(false).is_ok();
        if let Err(e) = session.StartCapture() {
            logline!("wgc StartCapture failed hr=0x{:08X}", e.code().0 as u32);
            let _ = session.Close();
            let _ = pool.Close();
            return false;
        }
        // 自由线程帧池 + FrameArrived：回调里把池 drain 到"最新一帧"存 slot。
        // 目的：UI 线程渲染/动画卡顿 >1 帧时，frame pool 不会因 buffer 用满而**停止产帧**
        //（否则恢复时拿到的帧龄会飙到 100ms+，与 DDA "always latest" 行为不一致）。
        self.slot = Arc::new(Mutex::new(None));
        self.slot_stop = Arc::new(AtomicBool::new(false));
        let slot = self.slot.clone();
        let stop = self.slot_stop.clone();
        let pool2 = pool.clone();
        let handler =
            TypedEventHandler::<Direct3D11CaptureFramePool, windows::core::IInspectable>::new(
                move |_sender, _args| {
                    if stop.load(Ordering::Relaxed) {
                        return Ok(());
                    }
                    loop {
                        match pool2.TryGetNextFrame() {
                            Ok(frame) => {
                                let arrive = qpc_to_100ns(qpc());
                                if let Ok(mut g) = slot.lock() {
                                    if let Some((old, _)) = g.take() {
                                        let _ = old.Close();
                                    }
                                    *g = Some((frame, arrive));
                                }
                            }
                            Err(_) => break,
                        }
                    }
                    Ok(())
                },
            );
        self.token = pool.FrameArrived(&handler).ok();
        self.frame_w = size.Width.max(0) as u32;
        self.frame_h = size.Height.max(0) as u32;
        self.item = Some(item);
        self.pool = Some(pool);
        self.session = Some(session);
        self.rt_device = Some(rt);
        self.stale = true;
        self.last_err = 0;
        // v0.7.0：刚打开时先记「现在」，若 2s 内一帧都收不到由 stall 检测触发恢复。
        self.last_frame_tick = tick64();
        logline!(
            "capture backend=wgc monitor=({},{}) frame={}x{} buffers={} cursorOff=1 borderOff={}",
            self.mon_ox,
            self.mon_oy,
            self.frame_w,
            self.frame_h,
            K_WGC_FRAME_BUFFERS,
            border_disabled as i32
        );
        true
    }

    pub fn shutdown(&mut self) {
        self.slot_stop.store(true, Ordering::Relaxed);
        if let Some(token) = self.token.take() {
            if let Some(p) = self.pool.as_ref() {
                let _ = p.RemoveFrameArrived(token);
            }
        }
        if let Ok(mut g) = self.slot.lock() {
            if let Some((f, _)) = g.take() {
                let _ = f.Close();
            }
        }
        if let Some(s) = self.session.take() {
            let _ = s.Close();
        }
        if let Some(p) = self.pool.take() {
            let _ = p.Close();
        }
        self.item = None;
        self.rt_device = None;
    }

    /// v0.7.0：距离上一帧的毫秒数；从没取到帧返回 0（不触发停摆恢复）。
    pub fn frame_stalled_ms(&self, now: u64) -> u64 {
        if self.last_frame_tick == 0 {
            0
        } else {
            now.saturating_sub(self.last_frame_tick)
        }
    }

    /// v0.7.0：最近一次取到帧的 tick64 ms（0 = 还没取到过）。
    pub fn last_frame_tick(&self) -> u64 {
        self.last_frame_tick
    }

    /// v0.7.0：**只关 session/停止供帧，保留 `capture` 最后一帧底图**（恢复期间玻璃不黑）。
    pub fn drop_session_keep_backdrop(&mut self) {
        self.shutdown();
        self.drop_snapshot();
        self.stale = true;
        // 恢复开始 = 测试钩子的「停摆」结束，重开后能正常收帧。
        self.debug_freeze = false;
    }

    /// v0.7.0 测试钩子：暂停供帧（模拟 FrameArrived 停摆）——等 stall 检测触发恢复。
    pub fn debug_freeze_frames(&mut self) {
        self.debug_freeze = true;
    }

    /// 确保岛区域纹理尺寸/格式正确（BGRA8，与 DDA SDR 路径一致）。
    /// 重建时把旧纹理的重叠区域 GPU 拷贝进新纹理：动画结束窗口从 stage 缩回面板时，
    /// 旧内容仍覆盖左上角同位置区域，避免重建纹理后第一帧画黑（DDA 用 desktop 快照重填，WGC 用这个保住）。
    pub fn ensure_capture(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        width: i32,
        height: i32,
    ) -> bool {
        if width <= 0 || height <= 0 {
            return false;
        }
        if self.capture.is_some() && self.cur_w() == width && self.cur_h() == height {
            return true;
        }
        let old = self.capture.take();
        let old_w = old
            .as_ref()
            .map(|t| unsafe {
                let mut d = std::mem::zeroed::<D3D11_TEXTURE2D_DESC>();
                t.GetDesc(&mut d);
                d.Width
            })
            .unwrap_or(0);
        let old_h = old
            .as_ref()
            .map(|t| unsafe {
                let mut d = std::mem::zeroed::<D3D11_TEXTURE2D_DESC>();
                t.GetDesc(&mut d);
                d.Height
            })
            .unwrap_or(0);
        self.srv = None;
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
        // 旧内容重叠区域先拷进来（没有旧纹理就跳过）。
        if let Some(old) = old.as_ref() {
            let cw = old_w.min(desc.Width);
            let ch = old_h.min(desc.Height);
            if cw > 0 && ch > 0 {
                let bx = D3D11_BOX {
                    left: 0,
                    top: 0,
                    front: 0,
                    right: cw,
                    bottom: ch,
                    back: 1,
                };
                unsafe {
                    context.CopySubresourceRegion(&tex, 0, 0, 0, 0, old, 0, Some(&bx));
                }
            }
        }
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        if unsafe { device.CreateShaderResourceView(&tex, None, Some(&mut srv)) }.is_err() {
            return false;
        }
        self.srv = srv;
        self.capture = Some(tex);
        self.stale = true;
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

    /// 取"最新一帧"：把帧池 drain 空，只用最后一帧（WGC 会按合成节拍排队，取最旧会平白多一帧延迟）。
    /// 取"最新一帧"：优先用 FrameArrived 回调 slot（回调已经把池 drain 到最新），
    /// 事件路径不可用时退化为直接 poll 帧池（保底）。
    fn poll_latest(&mut self, timeout_ms: u32) -> Option<(ID3D11Texture2D, i64, i64, u32, u32)> {
        // v0.7.0 测试钩子：模拟 FrameArrived 停摆（不取帧 → 由 stall 检测触发恢复）。
        if self.debug_freeze {
            return None;
        }
        let t0 = qpc();
        let deadline = if timeout_ms == 0 {
            0
        } else {
            qpc() + (qpc_freq() as f64 * timeout_ms as f64 / 1000.0) as i64
        };
        let take_slot = |this: &WgcCapture| -> Option<(Direct3D11CaptureFrame, i64)> {
            this.slot.lock().ok().and_then(|mut g| g.take())
        };
        let mut picked = take_slot(self);
        if picked.is_none() {
            // 兜底：直接 poll 帧池（事件可能还没到/不可用）。
            if let Some(pool) = self.pool.clone() {
                loop {
                    match pool.TryGetNextFrame() {
                        Ok(frame) => {
                            let arrive = qpc_to_100ns(qpc());
                            if let Some((old, _)) = picked.take() {
                                let _ = old.Close();
                            }
                            picked = Some((frame, arrive));
                        }
                        Err(_) => break,
                    }
                }
            }
        }
        while picked.is_none() && deadline != 0 && qpc() < deadline {
            let rem_ms = (deadline - qpc()) as f64 / qpc_freq() as f64 * 1000.0;
            std::thread::sleep(std::time::Duration::from_micros(
                (rem_ms.min(1.0) * 1000.0) as u64,
            ));
            picked = take_slot(self);
        }
        let (frame, arrive) = picked?;
        self.last_frame_tick = tick64();
        let ts = frame.SystemRelativeTime().map(|t| t.Duration).unwrap_or(0);
        let content = frame.ContentSize().map(|s| (s.Width, s.Height)).unwrap_or((0, 0));
        let tex = (|| -> windows::core::Result<ID3D11Texture2D> {
            let surface: IDirect3DSurface = frame.Surface()?;
            let access: IDirect3DDxgiInterfaceAccess = surface.cast()?;
            unsafe { access.GetInterface() }
        })();
        let _ = frame.Close();
        self.last_acquire_us = qpc_us(qpc() - t0);
        let tex = tex.ok()?;
        let mut fw = content.0.max(0) as u32;
        let mut fh = content.1.max(0) as u32;
        if fw == 0 || fh == 0 {
            let mut d = unsafe { std::mem::zeroed::<D3D11_TEXTURE2D_DESC>() };
            unsafe { tex.GetDesc(&mut d) };
            fw = d.Width;
            fh = d.Height;
        }
        Some((tex, arrive, ts, fw, fh))
    }

    /// v0.5.8 调试：把当前 capture 纹理存 BMP。
    pub fn debug_dump_capture(
        &self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        path: &str,
    ) -> bool {
        match self.capture.as_ref() {
            Some(t) => crate::capture::debug_dump_texture(device, context, t, path),
            None => false,
        }
    }

    /// 把岛窗口当前区域从 WGC 帧拷进 capture 纹理。返回 true = 内容已更新。
    pub fn acquire_region(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        hwnd: HWND,
        width: i32,
        height: i32,
        timeout_ms: u32,
    ) -> bool {
        if !self.is_open() {
            return false;
        }
        let got = self.poll_latest(timeout_ms);
        let Some((tex, arrive_100ns, ts_100ns, fw, fh)) = got else {
            return false;
        };
        if fw == 0 || fh == 0 {
            return false;
        }
        if ts_100ns > 0 {
            self.last_frame_age_ms = (arrive_100ns - ts_100ns) as f64 / 10_000.0;
        }
        let mut desc = unsafe { std::mem::zeroed::<D3D11_TEXTURE2D_DESC>() };
        unsafe { tex.GetDesc(&mut desc) };
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            if !self.logged_bad_format {
                self.logged_bad_format = true;
                logline!("wgc unexpected frame format={} (only BGRA8 supported)", desc.Format.0);
            }
            self.last_err = 0x8000_4000; // 仅供诊断
            return false;
        }
        if !self.ensure_capture(device, context, width, height) {
            return false;
        }
        let ok = self.window_rect_box(hwnd, width, height, desc.Width, desc.Height);
        let Some((dx, dy, bx, bytes)) = ok else { return false };
        let Some(capture) = self.capture.as_ref() else { return false };
        let t_copy = qpc();
        unsafe {
            context.CopySubresourceRegion(capture, 0, dx, dy, 0, &tex, 0, Some(&bx));
        }
        self.last_copy_us = qpc_us(qpc() - t_copy);
        self.frames_5s += 1;
        self.frames_total += 1;
        self.last_err = 0;
        let _ = bytes;
        self.stale = false;
        true
    }

    /// 窗口矩形 → (capture 目标偏移 dx,dy, 帧源 box, 拷贝字节数)。
    /// **与 capture.rs 的 window_rect_box 完全同一套整数取整/裁剪规则**（玻璃外观一致性的关键）。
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
        let (left, top) = (wr.left, wr.top);
        let (right, bottom) = (left + width, top + height);
        let (ox, oy) = (self.mon_ox, self.mon_oy);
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

    // ---------------------------------------------------- v0.5.8 区域桌面快照（WGC 版）
    // DDA 用 BitBlt/DDA 帧维护 desktop 快照供动画/拖动重填；WGC 模式不能再用 BitBlt（WGC session
    // 存在时 GDI 截屏可能抓不到 DComp 岛窗口），改用 WGC 合成帧截取同一区域，内容与 DDA 的
    // 启动快照等价（--freeze-backdrop / --dump 门禁与基线逐像素一致）。

    pub fn snapshot_rect(&self) -> (i32, i32, u32, u32) {
        (self.snap_x, self.snap_y, self.snap_w, self.snap_h)
    }

    pub fn snapshot_age_ms(&self) -> u64 {
        if self.snap.is_none() {
            return u64::MAX;
        }
        tick64().saturating_sub(self.snap_tick)
    }

    pub fn has_snapshot(&self) -> bool {
        self.snap.is_some()
    }

    pub fn drop_snapshot(&mut self) {
        self.snap = None;
        self.snap_w = 0;
        self.snap_h = 0;
        self.snap_tick = 0;
    }

    /// 从最新 WGC 帧截取屏幕区域 (sx,sy,sw,sh) 作为区域桌面快照。
    pub fn snapshot_region(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        sx: i32,
        sy: i32,
        sw: i32,
        sh: i32,
    ) -> bool {
        if sw <= 0 || sh <= 0 {
            return false;
        }
        let (fw, fh) = (self.frame_w as i32, self.frame_h as i32);
        if fw <= 0 || fh <= 0 {
            return false;
        }
        let x1 = sx.max(self.mon_ox);
        let y1 = sy.max(self.mon_oy);
        let x2 = (sx + sw).min(self.mon_ox + fw);
        let y2 = (sy + sh).min(self.mon_oy + fh);
        if x2 <= x1 || y2 <= y1 {
            return false;
        }
        let got = self.poll_latest(80);
        let Some((tex, _arrive, _ts, _fw, _fh)) = got else {
            logline!("wgc snapshot_region: no frame");
            return false;
        };
        let rw = (x2 - x1) as u32;
        let rh = (y2 - y1) as u32;
        let mut desc = unsafe { std::mem::zeroed::<D3D11_TEXTURE2D_DESC>() };
        desc.Width = rw;
        desc.Height = rh;
        desc.MipLevels = 1;
        desc.ArraySize = 1;
        desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
        desc.SampleDesc.Count = 1;
        desc.Usage = D3D11_USAGE_DEFAULT;
        desc.BindFlags = 0;
        let mut dst: Option<ID3D11Texture2D> = None;
        if unsafe { device.CreateTexture2D(&desc, None, Some(&mut dst)) }.is_err() {
            return false;
        }
        let Some(dst) = dst else { return false };
        let bx = D3D11_BOX {
            left: (x1 - self.mon_ox) as u32,
            top: (y1 - self.mon_oy) as u32,
            front: 0,
            right: (x2 - self.mon_ox) as u32,
            bottom: (y2 - self.mon_oy) as u32,
            back: 1,
        };
        unsafe {
            context.CopySubresourceRegion(&dst, 0, 0, 0, 0, &tex, 0, Some(&bx));
        }
        self.snap = Some(dst);
        self.snap_x = x1;
        self.snap_y = y1;
        self.snap_w = rw;
        self.snap_h = rh;
        self.snap_tick = tick64();
        true
    }

    /// 用区域快照按窗口当前矩形重填 capture 纹理（与 capture.rs::fill_region 同规则）。
    pub fn copy_snapshot_to_capture(
        &self,
        context: &ID3D11DeviceContext,
        hwnd: HWND,
        width: i32,
        height: i32,
    ) -> bool {
        let (Some(snap), Some(capture)) = (self.snap.as_ref(), self.capture.as_ref()) else {
            return false;
        };
        if width <= 0 || height <= 0 {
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
        let (ox, oy) = (self.snap_x, self.snap_y);
        let (dx1, dy1) = (ox + self.snap_w as i32, oy + self.snap_h as i32);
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
                capture,
                0,
                (sx - left) as u32,
                (sy - top) as u32,
                0,
                snap,
                0,
                Some(&bx),
            );
        }
        true
    }

    /// 首帧填充：等最多 ~200ms（4×50ms）；纯静态桌面 WGC 也会持续交付帧，通常第一轮就成功。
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
            if self.acquire_region(
                device,
                context,
                hwnd,
                width,
                height,
                crate::K_PRIME_WAIT_MS,
            ) {
                logline!(
                    "backdrop firstFrame=wgc waited={}ms size={}x{}",
                    tick64() - t0,
                    width,
                    height
                );
                return true;
            }
        }
        logline!("backdrop firstFrame=wgc failed waited={}ms", tick64() - t0);
        false
    }

    /// 每 5 秒打一次 WGC 统计（帧数/帧龄/错误）。
    pub fn maybe_log_summary(&mut self) -> bool {
        let now = tick64();
        if now - self.summary_tick >= crate::K_DUP_SUMMARY_MS {
            self.summary_tick = now;
            logline!(
                "capture backend=wgc wgcFrames5s={} total={} frameAgeMs={:.1} lastErr=0x{:08X} open={}",
                self.frames_5s,
                self.frames_total,
                self.last_frame_age_ms,
                self.last_err,
                self.is_open() as i32
            );
            self.frames_5s = 0;
            true
        } else {
            false
        }
    }

    /// --probe-log：把岛区域纹理读回 CPU，算平均色（与 capture.rs::probe 同格式日志）。
    pub fn probe(&mut self, context: &ID3D11DeviceContext, device: &ID3D11Device) {
        if !self.probe_log {
            return;
        }
        let Some(capture) = self.capture.as_ref() else { return };
        let mut desc = unsafe { std::mem::zeroed::<D3D11_TEXTURE2D_DESC>() };
        unsafe { capture.GetDesc(&mut desc) };
        if self.probe_staging.is_none() || self.probe_w != desc.Width || self.probe_h != desc.Height {
            self.probe_staging = None;
            let mut sd = desc;
            sd.Usage = D3D11_USAGE_STAGING;
            sd.BindFlags = 0;
            sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            sd.MiscFlags = 0;
            let mut staging: Option<ID3D11Texture2D> = None;
            if unsafe { device.CreateTexture2D(&sd, None, Some(&mut staging)) }.is_ok() {
                self.probe_staging = staging;
                self.probe_w = desc.Width;
                self.probe_h = desc.Height;
            }
        }
        let Some(staging) = self.probe_staging.as_ref() else { return };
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
            while y < self.probe_h {
                let row = base.add(y as usize * mapped.RowPitch as usize);
                let mut x = 2u32;
                while x < self.probe_w {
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
            "probe mean={},{},{} lagMs={:.1} size={}x{} backend=wgc",
            sr / n,
            sg / n,
            sb / n,
            self.last_frame_age_ms,
            self.probe_w,
            self.probe_h
        );
    }
}

impl Drop for WgcCapture {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// 防止 unused 警告（保留给后续可能的窗口抓取路径）。
#[allow(dead_code)]
fn _keep(_c: *mut c_void) {}

// ---------------------------------------------------------------- v0.7.0：停摆检测单测

#[cfg(test)]
mod wgc_stall_tests {
    use super::frame_stall_due;

    #[test]
    fn no_frame_yet_is_not_stall() {
        // 刚打开（还没首帧）不能立刻判停摆，否则会与首帧预热打架。
        assert!(!frame_stall_due(10_000, 0, 2_000));
    }

    #[test]
    fn stall_due_after_threshold() {
        assert!(!frame_stall_due(11_999, 10_000, 2_000));
        assert!(frame_stall_due(12_000, 10_000, 2_000), "恰好到阈值即判停摆");
        assert!(frame_stall_due(60_000, 10_000, 2_000));
    }

    #[test]
    fn fresh_frame_resets_stall() {
        let now = 20_000;
        assert!(!frame_stall_due(now, now, 2_000));
        assert!(!frame_stall_due(now, now - 1_999, 2_000));
    }
}
