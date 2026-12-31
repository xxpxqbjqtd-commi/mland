//! `--show-glass-demo`：在岛的下方铺一张全屏无边框窗口，显示定稿预览页那张「彩虹条纹」背景，
//! 方便在浅色桌面上直观看到玻璃的折射/色散。默认关闭，不影响正常使用。
//!
//! 彩虹算法照搬 `liquid-glass-定稿/preview.js` 的 `RAINBOW_FRAGMENT`（tests/regression/wallFragments.ts）：
//! 整块是圆角矩形、内部按等宽条带换色（绿→黄→橙→红→紫→蓝），条带沿法线方向循环平移。
//! 这里在 CPU 上按同一公式把图像生成到 DIB，再用 StretchDIBits 贴满窗口（静态，几乎不耗 CPU）。

use std::ffi::c_void;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateDIBSection, DeleteObject, EndPaint, GetDC, GetMonitorInfoW, InvalidateRect,
    MonitorFromWindow, ReleaseDC, StretchDIBits, UpdateWindow, BITMAPINFO, BITMAPINFOHEADER,
    DIB_RGB_COLORS, HGDIOBJ, MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetClientRect, LoadCursorW, RegisterClassExW, ShowWindow,
    IDC_ARROW,
    SHOW_WINDOW_CMD, WINDOW_EX_STYLE, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT, WS_POPUP,
};

#[derive(Clone, Copy, PartialEq)]
pub enum DemoMode {
    /// --show-glass-demo：定稿预览页彩虹条纹
    Rainbow,
    /// --show-light-demo（验收钩子）：浅色渐变，验证浅底文字可读性
    Light,
}

struct DemoState {
    info: BITMAPINFO,
    img_w: i32,
    img_h: i32,
    bits: *mut c_void,
}

static mut DEMO: *mut DemoState = std::ptr::null_mut();

fn demo_state() -> *mut DemoState {
    unsafe { DEMO }
}

/// 定稿预览页的六色（绿 黄 橙 红 紫 蓝）。
const STRIPE_COLORS: [(f32, f32, f32); 6] = [
    (0.24, 0.90, 0.26),
    (1.00, 0.90, 0.05),
    (1.00, 0.55, 0.03),
    (1.00, 0.14, 0.07),
    (0.46, 0.05, 0.90),
    (0.05, 0.42, 1.00),
];

/// 按 RAINBOW_FRAGMENT 的公式把图写进 BGRA（自顶向下）像素缓冲。
fn paint_rainbow(bits: *mut u8, w: i32, h: i32) {
    let (wf, hf) = (w as f32, h as f32);
    let aspect = wf / hf;
    // dir = normalize(vec2(1.0, 0.58)); per = (-dir.y, dir.x)
    let d = (1.0f32 * 1.0 + 0.58 * 0.58).sqrt();
    let dir = (1.0 / d, 0.58 / d);
    let per = (-dir.1, dir.0);

    let band_w = 0.2333f32;
    let q0 = 0.30f32;
    let q1 = q0 + 6.0 * band_w;
    let a0 = -1.55f32;
    let a1 = a0 + 5.0;
    let radius = 0.24f32;
    let centre = (0.5 * (a0 + a1), 0.5 * (q0 + q1));
    let hsize = (0.5 * (a1 - a0) - radius, 0.5 * (q1 - q0) - radius);
    let period = 6.0 * band_w;

    for y in 0..h {
        for x in 0..w {
            let vx = (x as f32 + 0.5) / wf;
            let vy = (y as f32 + 0.5) / hf;
            // p = vec2(vUv.x * uRes.x / uRes.y, vUv.y) * 2.8 - vec2(1.4, 0.0)
            let px = vx * aspect * 2.8 - 1.4;
            // 相对预览页把图案整体下移 1.2：岛默认在屏幕顶部居中（y≈0..480），
            // 预览页原坐标那里是黑底；下移后默认位置正好压在彩虹条带上，方便直观看到折射。
            let py = vy * 2.8 + 1.2;
            let along = px * dir.0 + py * dir.1;
            let across = px * per.0 + py * per.1;

            let ddx = (along - centre.0).abs() - hsize.0;
            let ddy = (across - centre.1).abs() - hsize.1;
            let d = (ddx.max(0.0) * ddx.max(0.0) + ddy.max(0.0) * ddy.max(0.0)).sqrt()
                + ddx.max(ddy).min(0.0)
                - radius;

            let (r, g, b) = if d < 0.0 {
                // phase = mod(across - q0 - uTime*0.06, 6*bandW)，这里静态 uTime=0
                let mut phase = (across - q0).rem_euclid(period);
                if phase < 0.0 {
                    phase += period;
                }
                let idx = ((phase / band_w).floor() as i32).clamp(0, 5) as usize;
                STRIPE_COLORS[idx]
            } else {
                (0.012, 0.012, 0.016)
            };

            let ofs = ((y * w + x) * 4) as usize;
            unsafe {
                *bits.add(ofs) = (b * 255.0).round().clamp(0.0, 255.0) as u8;
                *bits.add(ofs + 1) = (g * 255.0).round().clamp(0.0, 255.0) as u8;
                *bits.add(ofs + 2) = (r * 255.0).round().clamp(0.0, 255.0) as u8;
                *bits.add(ofs + 3) = 255;
            }
        }
    }
}

/// 浅色渐变（模拟白底网页）：上 #fafafa → 下 #e6e9ee。
fn paint_light(bits: *mut u8, w: i32, h: i32) {
    for y in 0..h {
        let t = (y as f32 + 0.5) / h as f32;
        let r = 250.0 + (230.0 - 250.0) * t;
        let g = 250.0 + (233.0 - 250.0) * t;
        let b = 250.0 + (238.0 - 250.0) * t;
        for x in 0..w {
            let ofs = ((y * w + x) * 4) as usize;
            unsafe {
                *bits.add(ofs) = b.round().clamp(0.0, 255.0) as u8;
                *bits.add(ofs + 1) = g.round().clamp(0.0, 255.0) as u8;
                *bits.add(ofs + 2) = r.round().clamp(0.0, 255.0) as u8;
                *bits.add(ofs + 3) = 255;
            }
        }
    }
}

unsafe extern "system" fn demo_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        windows::Win32::UI::WindowsAndMessaging::WM_PAINT => {
            let st = demo_state();
            if !st.is_null() {
                let st = unsafe { &*st };
                let mut ps = unsafe { std::mem::zeroed::<PAINTSTRUCT>() };
                let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
                let mut rc = windows::Win32::Foundation::RECT::default();
                let _ = unsafe { GetClientRect(hwnd, &mut rc) };
                unsafe {
                    let _ = StretchDIBits(
                        hdc,
                        0,
                        0,
                        rc.right - rc.left,
                        rc.bottom - rc.top,
                        0,
                        0,
                        st.img_w,
                        st.img_h,
                        Some(st.bits as *const c_void),
                        &st.info,
                        DIB_RGB_COLORS,
                        SRCCOPY,
                    );
                    let _ = EndPaint(hwnd, &ps);
                }
            }
            LRESULT(0)
        }
        windows::Win32::UI::WindowsAndMessaging::WM_ERASEBKGND => LRESULT(1),
        // 全屏演示窗口不挡鼠标：命中测试直接返回 HTTRANSPARENT，让点击落到下面的窗口。
        windows::Win32::UI::WindowsAndMessaging::WM_NCHITTEST => LRESULT(-1), // HTTRANSPARENT
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// 在 owner 所在显示器上铺满彩虹背景窗口。重复调用只保留第一个。
pub fn show(owner: HWND, mode: DemoMode) -> Result<(), String> {
    if !demo_state().is_null() {
        return Ok(());
    }
    unsafe {
        // 显示器矩形
        let mon = MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST);
        let mut mi = std::mem::zeroed::<MONITORINFO>();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut mi).0 == 0 {
            return Err("GetMonitorInfoW failed".into());
        }
        let rc = mi.rcMonitor;
        let win_w = rc.right - rc.left;
        let win_h = rc.bottom - rc.top;

        // 生成半分辨率彩虹 DIB（贴图时拉伸到全屏，省内存/生成时间）
        let img_w = (win_w / 2).max(320);
        let img_h = (win_h / 2).max(180);
        let mut info = std::mem::zeroed::<BITMAPINFO>();
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: img_w,
            biHeight: -img_h, // 自顶向下
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0, // BI_RGB
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let screen = GetDC(None);
        let dib = match CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(h) => h,
            Err(e) => {
                ReleaseDC(None, screen);
                return Err(format!("CreateDIBSection: hr=0x{:08X}", e.code().0 as u32));
            }
        };
        ReleaseDC(None, screen);
        if bits.is_null() {
            let _ = DeleteObject(HGDIOBJ(dib.0));
            return Err("CreateDIBSection returned null bits".into());
        }
        match mode {
            DemoMode::Rainbow => paint_rainbow(bits as *mut u8, img_w, img_h),
            DemoMode::Light => paint_light(bits as *mut u8, img_w, img_h),
        }

        // 窗口类 + 窗口（无边框、不激活、点击穿透）
        let class_name = w!("MLandRainbowDemo");
        let hmodule: HINSTANCE = GetModuleHandleW(PCWSTR::null())
            .map_err(|e| format!("GetModuleHandleW: hr=0x{:08X}", e.code().0 as u32))?
            .into();
        let mut wc = std::mem::zeroed::<WNDCLASSEXW>();
        wc.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
        wc.lpfnWndProc = Some(demo_wndproc);
        wc.hInstance = hmodule;
        wc.hCursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        wc.lpszClassName = class_name;
        if RegisterClassExW(&wc) == 0 {
            // 若类已存在（不应发生），继续尝试建窗口
        }
        let ex_style = WINDOW_EX_STYLE(
            WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0 | WS_EX_TRANSPARENT.0,
        );
        let hwnd = CreateWindowExW(
            ex_style,
            class_name,
            w!("MLand Glass Demo"),
            WS_POPUP,
            rc.left,
            rc.top,
            win_w,
            win_h,
            None,
            None,
            Some(hmodule),
            None,
        )
        .map_err(|e| format!("CreateWindowExW(demo): hr=0x{:08X}", e.code().0 as u32))?;
        let state = Box::into_raw(Box::new(DemoState { info, img_w, img_h, bits }));
        DEMO = state;
        let _ = ShowWindow(hwnd, SHOW_WINDOW_CMD(4)); // SW_SHOWNOACTIVATE
        // 关键：同步画一次，保证岛 prime 抓首帧时彩虹已经在屏幕上（否则 backdrop 会冻结成桌面）。
        let _ = InvalidateRect(Some(hwnd), None, false);
        let _ = UpdateWindow(hwnd);

        crate::logline!(
            "glass demo: {} {}x{} -> {}x{} (monitor {},{} {}x{})",
            if mode == DemoMode::Rainbow { "rainbow" } else { "light" },
            img_w,
            img_h,
            win_w,
            win_h,
            rc.left,
            rc.top,
            win_w,
            win_h
        );
        Ok(())
    }
}
