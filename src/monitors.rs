//! 显示器拓扑 / 坐标 / DPI 助手（v0.7.0）。
//!
//! 多显示器 + 混合 DPI 的所有**决策逻辑**都在这里，且是纯函数（显示器列表可注入）——
//! 本机只有一块屏也能把「选屏 / 每屏位置记忆 key / 拓扑 diff / tuck 边界 / DPI 换算」
//! 全部单测覆盖；Win32 枚举只在 [`enumerate`] 一个入口。
//!
//! 坐标约定（与 main.rs 一致）：
//! - 全部是 **device px**（物理像素，进程 Per-Monitor-V2 aware）；
//! - `rect` = 显示器物理矩形，`work` = 去掉任务栏后的工作区；
//! - `scale = dpi / 96`；CSS/DIP ↔ device 的换算统一走 [`px_from_css`] / [`css_from_px`]
//!   （`ceil` 口径与 main.rs 现有 `(css * scale).ceil()` 完全一致，保证单屏 150% 零回归）。
//!
//! `--test-monitors <json>` 的解析也在本模块（[`parse_test_monitors`]），格式见函数注释。

use windows::core::BOOL;
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

// ---------------------------------------------------------------- 基础矩形

/// 显示器/工作区矩形（device px；`w/h > 0`）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct MonRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl MonRect {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> MonRect {
        MonRect { x, y, w, h }
    }

    pub fn right(&self) -> i32 {
        self.x.saturating_add(self.w)
    }

    pub fn bottom(&self) -> i32 {
        self.y.saturating_add(self.h)
    }

    /// 点是否在矩形内（左闭右开，与 Win32 命中测试一致）。
    pub fn contains(&self, pt: (i32, i32)) -> bool {
        pt.0 >= self.x && pt.0 < self.right() && pt.1 >= self.y && pt.1 < self.bottom()
    }

    /// 点到矩形最近点的平方距离（在矩形内为 0）——用于「落在显示器缝隙里选最近屏」。
    pub fn distance2(&self, pt: (i32, i32)) -> i64 {
        let dx = if pt.0 < self.x {
            (self.x - pt.0) as i64
        } else if pt.0 >= self.right() {
            (pt.0 - self.right() + 1) as i64
        } else {
            0
        };
        let dy = if pt.1 < self.y {
            (self.y - pt.1) as i64
        } else if pt.1 >= self.bottom() {
            (pt.1 - self.bottom() + 1) as i64
        } else {
            0
        };
        dx * dx + dy * dy
    }

    pub fn from_rect(r: &RECT) -> MonRect {
        MonRect::new(r.left, r.top, (r.right - r.left).max(0), (r.bottom - r.top).max(0))
    }

    pub fn to_rect(self) -> RECT {
        RECT {
            left: self.x,
            top: self.y,
            right: self.right(),
            bottom: self.bottom(),
        }
    }
}

// ---------------------------------------------------------------- 显示器

/// 一块显示器的静态描述（枚举/注入两种来源共用）。
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct MonitorInfo {
    /// 设备名，如 `\\.\DISPLAY1`（可能为空——某些虚拟/注入列表）。
    pub device: String,
    pub rect: MonRect,
    pub work: MonRect,
    pub primary: bool,
    /// 有效 DPI（96 = 100%，144 = 150%）。
    pub dpi: u32,
}

impl MonitorInfo {
    /// 位置记忆的**显示器 key**：优先设备名；空设备名退化为几何 key。
    ///
    /// 说明：`\\.\DISPLAYn` 在热插拔/重排后可能变化，因此 `position.json` 里同时存
    /// rect/work 并在恢复时做几何回退（见 [`crate::config`] 与 main.rs 的恢复逻辑）。
    pub fn key(&self) -> String {
        if !self.device.is_empty() {
            self.device.clone()
        } else {
            rect_key(&self.rect)
        }
    }

    pub fn scale(&self) -> f32 {
        scale_from_dpi(self.dpi)
    }
}

/// 几何 key（设备名缺失时的回退）：`rect:x,y,w,h`。
pub fn rect_key(rect: &MonRect) -> String {
    format!("rect:{},{},{},{}", rect.x, rect.y, rect.w, rect.h)
}

// ---------------------------------------------------------------- DPI 换算（纯函数）

/// DPI → 缩放（96→1.0，120→1.25，144→1.5，192→2.0）。dpi=0 时按 96 处理。
pub fn scale_from_dpi(dpi: u32) -> f32 {
    let d = if dpi == 0 { 96 } else { dpi };
    (d as f32) / 96.0
}

/// 缩放 → DPI（四舍五入，96→96，1.5→144）。
pub fn dpi_from_scale(scale: f32) -> u32 {
    (scale.max(0.0) * 96.0).round() as u32
}

/// CSS/DIP → device px（**与 main.rs 现有 `.ceil()` 口径一致**，单屏 150% 零回归）。
pub fn px_from_css(css: f32, scale: f32) -> i32 {
    (css as f64 * scale.max(0.01) as f64).ceil() as i32
}

/// device px → CSS/DIP。
///
/// 保留为「坐标转换统一 helper」的另一半：v0.7.0 的布局/命中都以 device px 为主，
/// 目前只有单测与后续窗口/命中换算会用；`#[allow(dead_code)]` 避免 release 告警。
#[allow(dead_code)]
pub fn css_from_px(px: i32, scale: f32) -> f32 {
    px as f32 / scale.max(0.01)
}

/// 位置记忆里的 device 坐标在**显示器 DPI 变化后**按「工作区相对 DIP 位置」换算。
///
/// `saved_work` = 保存时该显示器的工作区（device px），`new_work` = 当前工作区。
/// 例：同屏 150%→100%（工作区 0,0,3840,2160 不变）：device x 从 1665 → 约 1110，
/// 保证 DIP 位置（相对屏幕左边）不变。
pub fn rescale_position(
    saved: (i32, i32),
    saved_scale: f32,
    new_scale: f32,
    saved_work: &MonRect,
    new_work: &MonRect,
) -> (i32, i32) {
    let old = saved_scale.max(0.01) as f64;
    let new = new_scale.max(0.01) as f64;
    let ox = (saved.0 - saved_work.x) as f64 / old;
    let oy = (saved.1 - saved_work.y) as f64 / old;
    (
        new_work.x.saturating_add((ox * new).round() as i32),
        new_work.y.saturating_add((oy * new).round() as i32),
    )
}

// ---------------------------------------------------------------- 选屏 / 位置校验 / tuck

/// 点 → 显示器：优先 work 包含 → 次选 rect 包含 → 最近矩形（几何缝隙/负坐标都安全）。
/// `list` 为空返回 None。多条命中时优先 primary（主屏重叠场景）。
pub fn pick_monitor<'a>(list: &'a [MonitorInfo], pt: (i32, i32)) -> Option<&'a MonitorInfo> {
    if list.is_empty() {
        return None;
    }
    if let Some(m) = list.iter().find(|m| m.work.contains(pt)) {
        return Some(m);
    }
    if let Some(m) = list.iter().find(|m| m.rect.contains(pt)) {
        return Some(m);
    }
    let mut best: Option<&MonitorInfo> = None;
    let mut best_d = i64::MAX;
    for m in list {
        let d = m.rect.distance2(pt);
        // 距离相同优先主屏（`<=` + 主屏检查，保证重叠/缝隙两侧确定性）。
        let better = d < best_d
            || (d == best_d && m.primary && !best.map(|b| b.primary).unwrap_or(false));
        if better {
            best = Some(m);
            best_d = d;
        }
    }
    best
}

/// 点是否落在**任一**显示器的工作区内（位置记忆恢复校验，替代旧的
/// `MonitorFromPoint(MONITOR_DEFAULTTONULL)`；可用注入列表单测）。
pub fn position_in_work(list: &[MonitorInfo], x: i32, y: i32) -> bool {
    list.iter().any(|m| m.work.contains((x, y)))
}

/// 按 key 找显示器（设备名或几何 key）。
pub fn find_by_key<'a>(list: &'a [MonitorInfo], key: &str) -> Option<&'a MonitorInfo> {
    list.iter().find(|m| m.key() == key)
}

/// 默认位置：显示器工作区顶部正中（anchor = 收起态窗口水平中心 + 窗口顶部 y）。
pub fn default_anchor(mon: &MonitorInfo, collapsed_w: i32) -> (i32, i32) {
    let cx = mon.work.x.saturating_add(mon.work.w / 2);
    // 岛比工作区还宽时中心允许偏移（与 clamp 规则一致：至少贴左）。
    let cx = cx.max(mon.work.x.saturating_add(collapsed_w / 2));
    (cx, mon.work.y)
}

/// tuck 边界：当前显示器工作区顶边（贴边永远贴**当前屏**顶边，不是主屏）。
pub fn tuck_top(mon: &MonitorInfo) -> i32 {
    mon.work.y
}

/// 贴边判定：窗口顶 y 距离工作区顶边 < edge_px（与 main.rs 现有严格 `<` 一致）。
pub fn near_top(anchor_y: i32, work_top: i32, edge_px: i32) -> bool {
    anchor_y.saturating_sub(work_top) < edge_px
}

// ---------------------------------------------------------------- 拓扑 diff

/// 拓扑变化摘要（数量/分辨率/工作区/主屏）。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TopologyDiff {
    /// 新增显示器 key（排序）。
    pub added: Vec<String>,
    /// 移除显示器 key（排序）。
    pub removed: Vec<String>,
    /// 同一 key 但 rect/work/dpi 变化的 key（排序）。
    pub changed: Vec<String>,
    /// 主屏是否变化（primary 标记所在的 key 变了，或主屏几何变了）。
    pub primary_changed: bool,
}

impl TopologyDiff {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty() && self.changed.is_empty() && !self.primary_changed
    }

    /// 一行日志（验收 grep 用）。
    pub fn log_line(&self) -> String {
        format!(
            "added=[{}] removed=[{}] changed=[{}] primary_changed={}",
            self.added.join(","),
            self.removed.join(","),
            self.changed.join(","),
            self.primary_changed as i32
        )
    }
}

/// 拓扑 diff：按 key 对齐比较数量/几何/DPI/主屏。
pub fn topology_diff(old: &[MonitorInfo], new: &[MonitorInfo]) -> TopologyDiff {
    let mut d = TopologyDiff::default();
    for m in new {
        let key = m.key();
        match old.iter().find(|o| o.key() == key) {
            None => d.added.push(key),
            Some(o) => {
                if o.rect != m.rect || o.work != m.work || o.dpi != m.dpi {
                    d.changed.push(key);
                }
            }
        }
    }
    for o in old {
        let key = o.key();
        if !new.iter().any(|n| n.key() == key) {
            d.removed.push(key);
        }
    }
    // 主屏判定：主屏 key 迁移 / 或主屏几何变化都算。
    let old_primary = old.iter().find(|m| m.primary).map(|m| m.key());
    let new_primary = new.iter().find(|m| m.primary).map(|m| m.key());
    d.primary_changed = old_primary != new_primary
        || match (old_primary, new_primary) {
            (Some(a), Some(b)) => match (find_by_key(old, &a), find_by_key(new, &b)) {
                (Some(x), Some(y)) => x.rect != y.rect || x.work != y.work,
                _ => true,
            },
            _ => false,
        };
    d.added.sort();
    d.removed.sort();
    d.changed.sort();
    d
}

// ---------------------------------------------------------------- Win32 枚举

extern "system" fn enum_monitor_cb(
    hmon: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    // SAFETY: lparam 来自 enumerate() 里传的 &mut Vec<MonitorInfo>，回调期间有效。
    let list = unsafe { &mut *(lparam.0 as *mut Vec<MonitorInfo>) };
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if unsafe { GetMonitorInfoW(hmon, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO) }.as_bool() {
        let n = mi
            .szDevice
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(mi.szDevice.len());
        let device = String::from_utf16_lossy(&mi.szDevice[..n]);
        let mut dx = 0u32;
        let mut dy = 0u32;
        let dpi = match unsafe { GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) } {
            Ok(()) if dx > 0 => dx,
            _ => 96,
        };
        list.push(MonitorInfo {
            device,
            rect: MonRect::from_rect(&mi.monitorInfo.rcMonitor),
            work: MonRect::from_rect(&mi.monitorInfo.rcWork),
            primary: mi.monitorInfo.dwFlags & 1 != 0,
            dpi,
        });
    }
    BOOL::from(true)
}

/// 枚举当前所有显示器（主屏在前，其余按 x/y 排序，保证日志/测试确定性）。
/// 失败时至少返回一个「虚拟主屏」（从 `SPI_GETWORKAREA` 兜底）。
pub fn enumerate() -> Vec<MonitorInfo> {
    let mut list: Vec<MonitorInfo> = Vec::new();
    let lp = LPARAM(&mut list as *mut Vec<MonitorInfo> as isize);
    unsafe {
        let _ = EnumDisplayMonitors(None::<HDC>, None, Some(enum_monitor_cb), lp);
    }
    if list.is_empty() {
        list.push(fallback_primary());
    }
    list.sort_by_key(|m| (!m.primary, m.rect.x, m.rect.y));
    list
}

/// 枚举失败的兜底：用 SPI_GETWORKAREA（主屏工作区）+ 96 DPI。
fn fallback_primary() -> MonitorInfo {
    let mut work = RECT::default();
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SystemParametersInfoW(
            windows::Win32::UI::WindowsAndMessaging::SPI_GETWORKAREA,
            0,
            Some(&mut work as *mut RECT as *mut std::ffi::c_void),
            windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    MonitorInfo {
        device: String::new(),
        rect: MonRect::from_rect(&work),
        work: MonRect::from_rect(&work),
        primary: true,
        dpi: 96,
    }
}

// ---------------------------------------------------------------- 日志格式化

/// 一行列出所有显示器（启动/拓扑变化日志用）。
pub fn format_monitors(list: &[MonitorInfo]) -> String {
    list.iter()
        .map(|m| {
            format!(
                "{}:rect({},{},{}x{})work({},{},{}x{})dpi={}{}",
                m.key(),
                m.rect.x,
                m.rect.y,
                m.rect.w,
                m.rect.h,
                m.work.x,
                m.work.y,
                m.work.w,
                m.work.h,
                m.dpi,
                if m.primary { ":primary" } else { "" }
            )
        })
        .collect::<Vec<_>>()
        .join(";")
}

// ---------------------------------------------------------------- 测试钩子：--test-monitors 解析

/// `--test-monitors <json>` 的解析（本机只有一块屏时用注入列表做逻辑验收）。
///
/// 接受的 JSON 子集：
/// ```json
/// [
///   {"device":"\\\\.\\DISPLAY1","rect":[0,0,1920,1080],"work":[0,0,1920,1040],"dpi":144,"primary":true},
///   {"device":"\\\\.\\DISPLAY2","rect":[1920,0,1920,1080],"work":[1920,0,1920,1080],"dpi":96}
/// ]
/// ```
/// 缺省：`work`=rect、`dpi`=96、`primary`=false、`device`=""（key 退化为 rect）。
/// 只支持对象数组 + 字符串/数字/布尔/数字数组（不引入 JSON 依赖，手写小解析器）。
pub fn parse_test_monitors(json: &str) -> Result<Vec<MonitorInfo>, String> {
    let mut p = JsonParser::new(json);
    p.skip_ws();
    p.expect(b'[')?;
    let mut out: Vec<MonitorInfo> = Vec::new();
    p.skip_ws();
    if p.peek() == Some(b']') {
        return Err("显示器列表为空".to_string());
    }
    loop {
        p.skip_ws();
        p.expect(b'{')?;
        let mut m = MonitorInfo::default();
        let mut have_rect = false;
        loop {
            p.skip_ws();
            if p.peek() == Some(b'}') {
                p.pos += 1;
                break;
            }
            let key = p.parse_string()?;
            p.skip_ws();
            p.expect(b':')?;
            p.skip_ws();
            match key.as_str() {
                "device" => m.device = p.parse_string()?,
                "rect" => {
                    let v = p.parse_i32_array()?;
                    if v.len() != 4 {
                        return Err("rect 需要 4 个整数".to_string());
                    }
                    m.rect = MonRect::new(v[0], v[1], v[2], v[3]);
                    m.work = m.rect;
                    have_rect = true;
                }
                "work" => {
                    let v = p.parse_i32_array()?;
                    if v.len() != 4 {
                        return Err("work 需要 4 个整数".to_string());
                    }
                    m.work = MonRect::new(v[0], v[1], v[2], v[3]);
                }
                "dpi" => {
                    let f = p.parse_number()?;
                    let d = if f > 0.0 { f.round() as u32 } else { 96 };
                    m.dpi = d;
                }
                "primary" => m.primary = p.parse_bool()?,
                // 未知字段：跳过对应值（向前兼容）
                _ => p.skip_value()?,
            }
            p.skip_ws();
            match p.peek() {
                Some(b',') => {
                    p.pos += 1;
                }
                Some(b'}') => {}
                _ => return Err(format!("对象内期望 ',' 或 '}}'（pos={}）", p.pos)),
            }
        }
        if !have_rect {
            return Err("缺少 rect".to_string());
        }
        if m.dpi == 0 {
            m.dpi = 96;
        }
        out.push(m);
        p.skip_ws();
        match p.peek() {
            Some(b',') => {
                p.pos += 1;
            }
            Some(b']') => {
                p.pos += 1;
                break;
            }
            _ => return Err(format!("数组内期望 ',' 或 ']'（pos={}）", p.pos)),
        }
    }
    p.skip_ws();
    if p.pos != json.len() {
        return Err(format!("JSON 尾部有多余内容（pos={}）", p.pos));
    }
    if out.is_empty() {
        return Err("显示器列表为空".to_string());
    }
    Ok(out)
}

/// 极简 JSON 解析器（只覆盖 `--test-monitors` 的 schema）。
struct JsonParser<'a> {
    s: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(s: &'a str) -> JsonParser<'a> {
        JsonParser { s: s.as_bytes(), pos: 0 }
    }

    fn peek(&self) -> Option<u8> {
        self.s.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(b' ') | Some(b'\t') | Some(b'\r') | Some(b'\n')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, b: u8) -> Result<(), String> {
        self.skip_ws();
        if self.peek() == Some(b) {
            self.pos += 1;
            Ok(())
        } else {
            Err(format!("期望 '{}'（pos={}）", b as char, self.pos))
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        self.expect(b'"')?;
        let mut out = String::new();
        while let Some(c) = self.peek() {
            self.pos += 1;
            match c {
                b'"' => return Ok(out),
                b'\\' => {
                    let e = self.peek().ok_or_else(|| "字符串转义不完整".to_string())?;
                    self.pos += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'n' => out.push('\n'),
                        b't' => out.push('\t'),
                        b'r' => out.push('\r'),
                        b'u' => {
                            // \uXXXX（只处理 BMP；显示器名用不到代理对）
                            let hex = self
                                .s
                                .get(self.pos..self.pos + 4)
                                .ok_or_else(|| "\\u 转义不完整".to_string())?;
                            self.pos += 4;
                            let hex = std::str::from_utf8(hex).map_err(|_| "\\u 非 UTF-8".to_string())?;
                            let v = u32::from_str_radix(hex, 16).map_err(|_| "\\u 非十六进制".to_string())?;
                            out.push(char::from_u32(v).unwrap_or('\u{fffd}'));
                        }
                        other => return Err(format!("未知转义 '\\{}'", other as char)),
                    }
                }
                _ => {
                    // UTF-8 多字节：把原始字节按字符重新解码。
                    let start = self.pos - 1;
                    let ch = std::str::from_utf8(&self.s[start..])
                        .ok()
                        .and_then(|s| s.chars().next());
                    match ch {
                        Some(ch) => {
                            out.push(ch);
                            self.pos = start + ch.len_utf8();
                        }
                        None => return Err("字符串含非法 UTF-8".to_string()),
                    }
                }
            }
        }
        Err("字符串未闭合".to_string())
    }

    fn parse_number(&mut self) -> Result<f64, String> {
        let start = self.pos;
        while matches!(self.peek(), Some(c) if c == b'-' || c == b'+' || c == b'.' || c.is_ascii_digit() || c == b'e' || c == b'E') {
            self.pos += 1;
        }
        let text = std::str::from_utf8(&self.s[start..self.pos]).map_err(|_| "数字非法".to_string())?;
        text.parse::<f64>()
            .map_err(|_| format!("非法数字 '{text}'"))
    }

    fn parse_i32_array(&mut self) -> Result<Vec<i32>, String> {
        self.expect(b'[')?;
        let mut v = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(v);
            }
            let n = self.parse_number()?;
            v.push(n.round() as i32);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(v);
                }
                _ => return Err("数组内期望 ',' 或 ']'".to_string()),
            }
        }
    }

    fn parse_bool(&mut self) -> Result<bool, String> {
        if self.s[self.pos..].starts_with(b"true") {
            self.pos += 4;
            Ok(true)
        } else if self.s[self.pos..].starts_with(b"false") {
            self.pos += 5;
            Ok(false)
        } else {
            Err(format!("期望 true/false（pos={}）", self.pos))
        }
    }

    /// 跳过任意值（未知字段向前兼容）；只支持本 schema 用到的类型。
    fn skip_value(&mut self) -> Result<(), String> {
        self.skip_ws();
        match self.peek() {
            Some(b'"') => {
                self.parse_string()?;
                Ok(())
            }
            Some(b'[') => {
                self.parse_i32_array()?;
                Ok(())
            }
            Some(b't') | Some(b'f') => {
                self.parse_bool()?;
                Ok(())
            }
            Some(c) if c == b'-' || c.is_ascii_digit() => {
                self.parse_number()?;
                Ok(())
            }
            _ => Err(format!("无法跳过的 JSON 值（pos={}）", self.pos)),
        }
    }
}

// ---------------------------------------------------------------- 单测

#[cfg(test)]
mod monitor_tests {
    use super::*;

    fn mon(device: &str, rect: (i32, i32, i32, i32), work: (i32, i32, i32, i32), dpi: u32, primary: bool) -> MonitorInfo {
        MonitorInfo {
            device: device.to_string(),
            rect: MonRect::new(rect.0, rect.1, rect.2, rect.3),
            work: MonRect::new(work.0, work.1, work.2, work.3),
            primary,
            dpi,
        }
    }

    /// 本机同构：主屏 150% 3840×2160 + 右侧副屏 100% 1920×1080。
    fn two_screens() -> Vec<MonitorInfo> {
        vec![
            mon(r"\\.\DISPLAY1", (0, 0, 3840, 2160), (0, 0, 3840, 2160), 144, true),
            mon(r"\\.\DISPLAY2", (3840, 0, 1920, 1080), (3840, 0, 1920, 1040), 96, false),
        ]
    }

    #[test]
    fn monrect_contains_and_distance() {
        let r = MonRect::new(0, 0, 100, 50);
        assert!(r.contains((0, 0)));
        assert!(r.contains((99, 49)));
        assert!(!r.contains((100, 0)), "右边界开区间");
        assert!(!r.contains((0, 50)), "下边界开区间");
        assert_eq!(r.distance2((10, 10)), 0);
        // 右侧缝隙：最近点 x=100（+1 像素口径）→ 51^2
        assert_eq!(MonRect::new(0, 0, 100, 50).distance2((150, 10)), 51 * 51);
        assert_eq!(MonRect::new(0, 0, 100, 50).distance2((0, 100)), 51 * 51);
    }

    #[test]
    fn dpi_scale_and_css_px_roundtrip() {
        assert!((scale_from_dpi(96) - 1.0).abs() < 1e-6);
        assert!((scale_from_dpi(144) - 1.5).abs() < 1e-6);
        assert!((scale_from_dpi(192) - 2.0).abs() < 1e-6);
        assert!((scale_from_dpi(0) - 1.0).abs() < 1e-6, "dpi=0 按 96 兜底");
        assert_eq!(dpi_from_scale(1.25), 120);
        assert_eq!(dpi_from_scale(1.5), 144);
        // px_from_css 与 main.rs 现有 ceil 口径一致：308 * 1.5 = 462；627*1.5=940.5→941
        assert_eq!(px_from_css(308.0, 1.5), 462);
        assert_eq!(px_from_css(627.0, 1.5), 941);
        assert_eq!(px_from_css(308.0, 1.0), 308);
        assert_eq!(px_from_css(35.0, 2.0), 70);
        assert!((css_from_px(462, 1.5) - 308.0).abs() < 1e-3);
    }

    #[test]
    fn pick_monitor_prefers_work_then_rect_then_nearest() {
        let list = two_screens();
        // 主屏工作区
        assert_eq!(pick_monitor(&list, (100, 100)).unwrap().device, r"\\.\DISPLAY1");
        // 副屏工作区（y=1000 在副屏 rect 内但 work 高 1040 内）
        assert_eq!(pick_monitor(&list, (3900, 1000)).unwrap().device, r"\\.\DISPLAY2");
        // 副屏任务栏区域（y=1060 > work.bottom=1040，但仍在 rect 内）→ 仍选副屏
        assert_eq!(pick_monitor(&list, (3900, 1060)).unwrap().device, r"\\.\DISPLAY2");
        // 两屏下方缝隙（y=3000）：距主屏最近 → 主屏
        assert_eq!(pick_monitor(&list, (100, 3000)).unwrap().device, r"\\.\DISPLAY1");
        // 副屏右侧远处：副屏
        assert_eq!(pick_monitor(&list, (9000, 0)).unwrap().device, r"\\.\DISPLAY2");
        // 空列表
        assert!(pick_monitor(&[], (0, 0)).is_none());
    }

    #[test]
    fn pick_monitor_negative_coordinates() {
        // 副屏在主屏左侧（负坐标）——多显示器常见布局。
        let list = vec![
            mon(r"\\.\DISPLAY1", (0, 0, 1920, 1080), (0, 0, 1920, 1040), 96, true),
            mon(r"\\.\DISPLAY2", (-1280, 0, 1280, 1024), (-1280, 0, 1280, 1024), 120, false),
        ];
        assert_eq!(pick_monitor(&list, (-100, 100)).unwrap().device, r"\\.\DISPLAY2");
        assert_eq!(pick_monitor(&list, (100, 100)).unwrap().device, r"\\.\DISPLAY1");
    }

    #[test]
    fn position_in_work_matches_any_monitor() {
        let list = two_screens();
        assert!(position_in_work(&list, 0, 0));
        assert!(position_in_work(&list, 3900, 30));
        assert!(!position_in_work(&list, 3900, 1060), "副屏任务栏区域不算工作区");
        assert!(!position_in_work(&list, 9999, 9999));
    }

    #[test]
    fn default_anchor_and_tuck_use_given_monitor() {
        let list = two_screens();
        let m1 = find_by_key(&list, r"\\.\DISPLAY1").unwrap();
        let m2 = find_by_key(&list, r"\\.\DISPLAY2").unwrap();
        assert_eq!(default_anchor(m1, 462), (1920, 0));
        assert_eq!(default_anchor(m2, 308), (4800, 0));
        assert_eq!(tuck_top(m1), 0);
        let m2_work_top = m2.work.y;
        assert_eq!(tuck_top(m2), m2_work_top);
        // 贴边阈值：严格 < edge（与现有代码一致）
        assert!(near_top(0, 0, 9));
        assert!(near_top(8, 0, 9));
        assert!(!near_top(9, 0, 9));
        assert!(near_top(4, 0, 9));
    }

    #[test]
    fn rescale_position_keeps_dip_offset_when_dpi_changes() {
        let work = MonRect::new(0, 0, 3840, 2160);
        // 150% 下 x=1665（= 1110 DIP），回到 100% → 1110
        assert_eq!(rescale_position((1665, 4), 1.5, 1.0, &work, &work), (1110, 3));
        // 100% → 150%：x=1110 → 1665
        assert_eq!(rescale_position((1110, 3), 1.0, 1.5, &work, &work), (1665, 5));
        // DPI 不变：原样返回
        assert_eq!(rescale_position((1665, 4), 1.5, 1.5, &work, &work), (1665, 4));
        // 工作区原点变化（例如副屏在左侧）：按相对偏移换算
        let old_work = MonRect::new(1920, 0, 1920, 1080);
        let new_work = MonRect::new(-1920, 0, 1920, 1080);
        assert_eq!(
            rescale_position((1920 + 960, 10), 1.0, 1.0, &old_work, &new_work),
            (-1920 + 960, 10)
        );
    }

    #[test]
    fn topology_diff_empty_when_unchanged() {
        let a = two_screens();
        assert!(topology_diff(&a, &a).is_empty());
        // 顺序变化不算变化（按 key 对齐）
        let mut b = a.clone();
        b.reverse();
        assert!(topology_diff(&a, &b).is_empty());
    }

    #[test]
    fn topology_diff_detects_add_remove_resize_primary() {
        let a = two_screens();
        // 分辨率变化
        let mut b = a.clone();
        b[1].rect.w = 2560;
        b[1].work.w = 2560;
        let d = topology_diff(&a, &b);
        assert_eq!(d.changed, vec![r"\\.\DISPLAY2".to_string()]);
        assert!(d.added.is_empty() && d.removed.is_empty());
        // DPI 变化也算 changed
        let mut c = a.clone();
        c[1].dpi = 120;
        assert_eq!(topology_diff(&a, &c).changed, vec![r"\\.\DISPLAY2".to_string()]);
        // 移除副屏
        let d2 = topology_diff(&a, &a[..1].to_vec());
        assert_eq!(d2.removed, vec![r"\\.\DISPLAY2".to_string()]);
        assert!(!d2.is_empty());
        // 新增屏
        let mut e = a.clone();
        e.push(mon(r"\\.\DISPLAY3", (5760, 0, 1280, 1024), (5760, 0, 1280, 1024), 96, false));
        assert_eq!(topology_diff(&a, &e).added, vec![r"\\.\DISPLAY3".to_string()]);
        // 主屏变化
        let mut f = a.clone();
        f[0].primary = false;
        f[1].primary = true;
        assert!(topology_diff(&a, &f).primary_changed);
    }

    #[test]
    fn monitor_key_uses_device_or_rect() {
        let m = two_screens();
        assert_eq!(m[0].key(), r"\\.\DISPLAY1");
        // 空设备名 → 几何 key
        let mut n = m[0].clone();
        n.device.clear();
        assert_eq!(n.key(), "rect:0,0,3840,2160");
        // key 不含反斜杠以外的 JSON 特殊字符
        assert!(n.key().chars().all(|c| c != '"' && c != '\n'));
    }

    #[test]
    fn format_monitors_contains_all_fields() {
        let s = format_monitors(&two_screens());
        assert!(s.contains(r"\\.\DISPLAY1:rect(0,0,3840x2160)work(0,0,3840x2160)dpi=144:primary"));
        assert!(s.contains(r"\\.\DISPLAY2:rect(3840,0,1920x1080)work(3840,0,1920x1040)dpi=96"));
    }

    #[test]
    fn parse_test_monitors_two_screens_with_escaped_backslashes() {
        let json = r#"[
            {"device":"\\\\.\\DISPLAY1","rect":[0,0,1920,1080],"work":[0,0,1920,1040],"dpi":144,"primary":true},
            {"device":"\\\\.\\DISPLAY2","rect":[1920,0,1920,1080],"dpi":96}
        ]"#;
        let list = parse_test_monitors(json).expect("应解析成功");
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].device, r"\\.\DISPLAY1");
        assert_eq!(list[0].rect, MonRect::new(0, 0, 1920, 1080));
        assert_eq!(list[0].work, MonRect::new(0, 0, 1920, 1040));
        assert_eq!(list[0].dpi, 144);
        assert!(list[0].primary);
        assert_eq!(list[1].device, r"\\.\DISPLAY2");
        // 缺省 work=rect、primary=false
        assert_eq!(list[1].work, MonRect::new(1920, 0, 1920, 1080));
        assert!(!list[1].primary);
    }

    #[test]
    fn parse_test_monitors_accepts_unknown_fields_and_float_dpi() {
        let json = r#"[{"device":"D1","rect":[0,0,100,100],"dpi":120.0,"extra":"x","primary":false}]"#;
        let list = parse_test_monitors(json).expect("应解析成功");
        assert_eq!(list[0].dpi, 120);
    }

    #[test]
    fn parse_test_monitors_rejects_bad_input() {
        assert!(parse_test_monitors("").is_err());
        assert!(parse_test_monitors("[]").is_err(), "空列表拒绝");
        assert!(parse_test_monitors(r#"[{"rect":[0,0,1]}]"#).is_err(), "rect 长度错");
        assert!(parse_test_monitors(r#"[{"rect":[0,0,100,100]}"#).is_err(), "未闭合");
        assert!(parse_test_monitors(r#"[{"rect":[0,0,100,100]}] tail"#).is_err(), "尾部垃圾");
        assert!(parse_test_monitors(r#"[{"dpi":96}]"#).is_err(), "缺 rect");
    }
}
