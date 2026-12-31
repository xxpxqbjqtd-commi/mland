//! v0.5.12：内容颜色自适应（面板上方内容的颜色，不改面板/卡片/玻璃外观）+ **200ms 内响应**。
//!
//! 采样岛背后屏幕亮度 `Y = 0.2126R + 0.7152G + 0.0722B`（sRGB 0..255），分「顶部功能区」与
//! 「下方文字与显示区」两区独立决策：背景过深 → 白字；背景过浅 → 黑字。
//!
//! 速度（v0.5.12）：可见态 25Hz 采样（40ms）——大跳变（|Δ|>60）**第 1 次采样即切且绕过 dwell**；
//! 渐变跨阈值需连续 2 次采样（≤80ms）；最短保持 100ms。EMA 只做日志显示，不参与判定。
//! dark tone（深色玻璃）由 main 强制白字，不经过本模块。

use crate::media_card::{PanelLayout, Rect};

// ---------------------------------------------------------------- 判定参数

/// 黑字进入阈值：原始 Y **高于** 它才允许 白字 → 黑字（浅背景）。
pub const K_LIGHT_ENTER: f32 = 165.0;
/// 黑字退出阈值：原始 Y **低于** 它才允许 黑字 → 白字（深背景）。
pub const K_DARK_ENTER: f32 = 120.0;
/// 大跳变快速通道阈值（LSB）：方向相反一侧阈值之差超过它 → 第 1 次采样直接切换。
pub const K_FAST_JUMP: f32 = 60.0;
/// 渐变跨阈值需要的连续采样次数（40ms × 2 = 80ms）。
pub const K_CONSECUTIVE: u32 = 2;
/// 决策最短保持时间（渐变/抖动用；**大跳变快速通道绕过它**）。
pub const K_MIN_DWELL_MS: u64 = 100;
/// 可见态采样间隔（25Hz）。
pub const K_SAMPLE_INTERVAL_VISIBLE_MS: u64 = 40;
/// 收起/空闲采样间隔（5Hz）。
pub const K_SAMPLE_INTERVAL_IDLE_MS: u64 = 200;
/// EMA 平滑系数（**只用于日志/显示**，不参与切换判定）。
pub const K_EMA_ALPHA: f32 = 0.5;

// ---------------------------------------------------------------- 采样区域

/// 采样 patch 边长（DIP）。
pub const K_PATCH_DIP: f32 = 10.0;
/// 每个区域 3 块 patch（左 / 中 / 右，v0.5.12 由 4 块减为 3 块：25Hz 下控制 CPU）。
pub const K_PATCHES_PER_AREA: usize = 3;

/// 一次采样的两区原始亮度（0..255）。`None` = 本帧该区没有有效采样。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LumaSample {
    pub bar: Option<f32>,
    pub content: Option<f32>,
}

/// 两区的最终文字颜色决策：`true` = 黑字（浅背景），`false` = 白字（深背景）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ThemeDecision {
    pub bar_dark_text: bool,
    pub content_dark_text: bool,
}

impl ThemeDecision {
    /// 初始/深色玻璃档：全部白字（v0.5.11 及以前的行为）。
    pub const WHITE: ThemeDecision = ThemeDecision { bar_dark_text: false, content_dark_text: false };
}

/// 单区域状态：决策 + 连续采样计数 + 首样本时刻（进度用）。
#[derive(Clone, Copy, Debug)]
struct AreaState {
    dark_text: bool,
    last_switch_ms: u64,
    /// 连续满足"想切"的采样次数（用于渐变：≥K_CONSECUTIVE 才切）。
    streak: u32,
    /// 本轮"想切"的第一个采样时刻（日志里算 app 侧延迟用）。
    first_want_ms: Option<u64>,
    /// EMA（仅日志显示）。
    ema_display: Option<f32>,
}

impl AreaState {
    const fn new() -> AreaState {
        AreaState {
            dark_text: false,
            last_switch_ms: 0,
            streak: 0,
            first_want_ms: None,
            ema_display: None,
        }
    }

    /// 喂入一次原始亮度；返回本区当前是否黑字。返回 `(dark_text, switched, first_want_ms)`。
    fn update(&mut self, raw: Option<f32>, now_ms: u64) -> (bool, bool, u64) {
        let Some(y) = raw.filter(|v| v.is_finite()) else {
            return (self.dark_text, false, now_ms);
        };
        let y = y.clamp(0.0, 255.0);
        // EMA 只做显示（不参与判定）。
        self.ema_display = Some(match self.ema_display {
            Some(prev) => prev + (y - prev) * K_EMA_ALPHA,
            None => y,
        });
        // 滞回：白字态只认"够亮"，黑字态只认"够暗"。
        let (want, big) = if !self.dark_text {
            (y > K_LIGHT_ENTER, y - K_DARK_ENTER > K_FAST_JUMP)
        } else {
            (y < K_DARK_ENTER, K_LIGHT_ENTER - y > K_FAST_JUMP)
        };
        if !want {
            self.streak = 0;
            self.first_want_ms = None;
            return (self.dark_text, false, now_ms);
        }
        if self.first_want_ms.is_none() {
            self.first_want_ms = Some(now_ms);
        }
        // 快速通道：大幅突变 → 第 1 次采样即切，且**绕过 dwell**（刚切完再突变也不拖）。
        if big {
            let first = self.first_want_ms.unwrap_or(now_ms);
            self.dark_text = !self.dark_text;
            self.last_switch_ms = now_ms;
            self.streak = 0;
            self.first_want_ms = None;
            return (self.dark_text, true, first);
        }
        // 渐变：连续 K_CONSECUTIVE 次才切，且满足最短保持。
        self.streak = self.streak.saturating_add(1);
        if self.streak >= K_CONSECUTIVE
            && now_ms.saturating_sub(self.last_switch_ms) >= K_MIN_DWELL_MS
        {
            let first = self.first_want_ms.unwrap_or(now_ms);
            self.dark_text = !self.dark_text;
            self.last_switch_ms = now_ms;
            self.streak = 0;
            self.first_want_ms = None;
            return (self.dark_text, true, first);
        }
        (self.dark_text, false, now_ms)
    }
}

/// 上一次 `update` 里某区发生切换的信息（日志用）。
#[derive(Clone, Copy, Debug, Default)]
pub struct SwitchInfo {
    /// 本区是否切换了。
    pub changed: bool,
    /// 本轮"想切"从第一个采样到真正切换的时刻（app 侧检测延迟，0 = 首个采样即切）。
    pub app_latency_ms: u64,
}

/// 两区决策状态机（每次采样喂一次）。
#[derive(Clone, Copy, Debug)]
pub struct ThemeState {
    bar: AreaState,
    content: AreaState,
    /// 上一次 update 的切换信息（bar, content）。
    last_switch: (SwitchInfo, SwitchInfo),
}

impl ThemeState {
    pub fn new() -> ThemeState {
        ThemeState { bar: AreaState::new(), content: AreaState::new(), last_switch: Default::default() }
    }

    /// 喂入一次采样，返回两区决策。`dark_text = true` 表示黑字（浅背景）。
    pub fn update(&mut self, sample: LumaSample, now_ms: u64) -> ThemeDecision {
        let (bar_before, _, bar_want) = (self.bar.dark_text, 0, self.bar.first_want_ms);
        let (content_before, _, content_want) =
            (self.content.dark_text, 0, self.content.first_want_ms);
        let (bar_dark, bar_changed, bar_first) = self.bar.update(sample.bar, now_ms);
        let (content_dark, content_changed, content_first) =
            self.content.update(sample.content, now_ms);
        let _ = (bar_want, content_want);
        self.last_switch = (
            SwitchInfo {
                changed: bar_changed,
                app_latency_ms: if bar_changed { now_ms.saturating_sub(bar_first) } else { 0 },
            },
            SwitchInfo {
                changed: content_changed,
                app_latency_ms: if content_changed {
                    now_ms.saturating_sub(content_first)
                } else {
                    0
                },
            },
        );
        let _ = (bar_before, content_before);
        ThemeDecision { bar_dark_text: bar_dark, content_dark_text: content_dark }
    }

    /// 上一次 update 的切换信息：(bar, content)。
    pub fn last_switch(&self) -> (SwitchInfo, SwitchInfo) {
        self.last_switch
    }

    /// 最近一次 EMA 平滑值（日志/验收显示用）。
    pub fn smoothed(&self) -> (Option<f32>, Option<f32>) {
        (self.bar.ema_display, self.content.ema_display)
    }
}

impl Default for ThemeState {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------- 采样区域几何（DIP）

/// 两区各 3 块 patch 的窗口内 DIP 矩形（不含 device 换算）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SampleRects {
    pub bar: [Rect; K_PATCHES_PER_AREA],
    pub content: [Rect; K_PATCHES_PER_AREA],
}

fn patch_rect(cx: f32, cy: f32) -> Rect {
    let h = K_PATCH_DIP * 0.5;
    Rect::new(cx - h, cy - h, cx + h, cy + h)
}

/// 3 块 patch：在 `[x0,x1] × [y0,y1]` 内按左/中/右分布（v0.5.12）。
fn triple_patches(x0: f32, x1: f32, y0: f32, y1: f32) -> [Rect; K_PATCHES_PER_AREA] {
    let (x0, x1) = (x0.min(x1), x0.max(x1));
    let (y0, y1) = (y0.min(y1), y0.max(y1));
    let cy = (y0 + y1) * 0.5;
    let mut out = [Rect::default(); K_PATCHES_PER_AREA];
    for (i, slot) in out.iter_mut().enumerate() {
        let fx = [0.2f32, 0.5, 0.8][i.min(2)];
        *slot = patch_rect(x0 + (x1 - x0) * fx, cy);
    }
    out
}

/// 按当前布局生成两区采样矩形（DIP，窗口内坐标）。
pub fn sample_rects(panel_w: f32, panel_h: f32, layout: Option<&PanelLayout>) -> SampleRects {
    let (w, h) = (panel_w.max(1.0), panel_h.max(1.0));
    match layout {
        Some(p) => {
            let bar = &p.bar;
            let bx0 = bar.left_inset + 4.0;
            let bx1 = (w - bar.right_inset - 4.0).max(bx0 + K_PATCH_DIP);
            let card = p.card.card;
            // 内容区：卡内 35% 高度处一行（文字带），左/中/右三点。
            let inner_left = card.left + 8.0;
            let inner_right = (card.right - 8.0).max(inner_left + K_PATCH_DIP);
            let cy = card.top + card.height() * 0.35;
            let content = triple_patches(inner_left, inner_right, cy, cy);
            SampleRects { bar: triple_patches(bx0, bx1, 6.0, 38.0), content }
        }
        None => {
            let inner = Rect::new(6.0, 6.0, (w - 6.0).max(12.0), (h - 6.0).max(12.0));
            let p = triple_patches(inner.left, inner.right, inner.top, inner.bottom);
            SampleRects { bar: p, content: p }
        }
    }
}

/// 把 3 块 DIP patch 转成抓屏纹理 device 像素盒 `[x, y, w, h]`（长边夹到 24 device px）。
pub fn patch_boxes(rects: &[Rect; K_PATCHES_PER_AREA], scale: f32) -> [[u32; 4]; K_PATCHES_PER_AREA] {
    let s = if scale.is_finite() && scale > 0.01 { scale } else { 1.0 };
    let side = (K_PATCH_DIP * s).round().clamp(2.0, 24.0);
    let mut out = [[0u32; 4]; K_PATCHES_PER_AREA];
    for (i, r) in rects.iter().enumerate() {
        let cx = (r.left + r.right) * 0.5 * s;
        let cy = (r.top + r.bottom) * 0.5 * s;
        let x = (cx - side * 0.5).round().max(0.0) as u32;
        let y = (cy - side * 0.5).round().max(0.0) as u32;
        out[i] = [x, y, side as u32, side as u32];
    }
    out
}

// ---------------------------------------------------------------- 亮度换算（纯函数）

/// sRGB 0..255 三通道 → 相对亮度 Y（0..255）。
#[inline]
pub fn luma_rgb(r: u8, g: u8, b: u8) -> f32 {
    0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32
}

/// 线性 0..1 → sRGB 0..1（HDR 抓屏帧转回显示器亮度用）。
#[inline]
pub fn srgb_from_linear(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        12.92 * c
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// 线性 RGB（0..1，可能 >1 的 HDR）→ sRGB 0..255 的 Y。
#[inline]
pub fn luma_linear(r: f32, g: f32, b: f32) -> f32 {
    luma_rgb(
        (srgb_from_linear(r) * 255.0).round().clamp(0.0, 255.0) as u8,
        (srgb_from_linear(g) * 255.0).round().clamp(0.0, 255.0) as u8,
        (srgb_from_linear(b) * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media_card;

    fn sample(bar: Option<f32>, content: Option<f32>) -> LumaSample {
        LumaSample { bar, content }
    }

    /// 模拟 40ms 采样序列：返回 (决策序列, 首次切换的采样序号)。
    fn run_seq(state: &mut ThemeState, ys: &[f32]) -> (Vec<bool>, Option<usize>) {
        let mut out = Vec::new();
        let mut first = None;
        for (i, y) in ys.iter().enumerate() {
            let d = state.update(sample(Some(*y), Some(*y)), (i as u64) * K_SAMPLE_INTERVAL_VISIBLE_MS);
            out.push(d.bar_dark_text);
            if first.is_none() && d.bar_dark_text {
                first = Some(i);
            }
        }
        (out, first)
    }

    #[test]
    fn initial_is_white() {
        let mut s = ThemeState::new();
        assert_eq!(s.update(sample(None, None), 0), ThemeDecision::WHITE);
        assert_eq!(s.update(sample(None, None), 10_000), ThemeDecision::WHITE);
    }

    #[test]
    fn big_jump_switches_on_first_sample() {
        // 深→浅（30→210）：第 1 次采样即切（≤40ms）。
        let mut s = ThemeState::new();
        let (seq, first) = run_seq(&mut s, &[30.0, 30.0, 210.0, 210.0]);
        assert_eq!(first, Some(2), "序列={seq:?}");
        // 浅→深同理（新建状态，避免沿用上一条序列的黑字状态）。
        let mut s2 = ThemeState::new();
        let (seq2, _) = run_seq(&mut s2, &[210.0, 210.0, 30.0, 30.0]);
        // 第一采样即亮 → 黑字；第三次采样回到深 → 第 1 次采样即切回白（index=2）。
        assert_eq!(seq2, vec![true, true, false, false], "序列={seq2:?}");
    }

    #[test]
    fn gradual_crossing_switches_within_3_samples() {
        // 从深底缓慢变亮：170 连续两次才切（第 2 次采样 = 80ms，≤3 次=120ms）。
        let mut s = ThemeState::new();
        let (seq, first) = run_seq(&mut s, &[30.0, 30.0, 170.0, 170.0, 170.0]);
        assert_eq!(first, Some(3), "序列={seq:?}");
        // 单次尖峰不切（170 只出现 1 次）。
        let mut s = ThemeState::new();
        let (seq, first) = run_seq(&mut s, &[30.0, 170.0, 30.0, 170.0, 30.0]);
        assert_eq!(first, None, "单次尖峰不应切换: {seq:?}");
    }

    #[test]
    fn big_jump_bypasses_dwell() {
        let mut s = ThemeState::new();
        // t=0 大跳变切黑；t=40 立刻再大跳变 → 绕过 100ms dwell 立即切回白。
        let d0 = s.update(sample(Some(30.0), Some(30.0)), 0);
        assert!(!d0.bar_dark_text);
        let d1 = s.update(sample(Some(210.0), Some(210.0)), 40);
        assert!(d1.bar_dark_text, "大跳变应第 1 次采样即切");
        let d2 = s.update(sample(Some(30.0), Some(30.0)), 80);
        assert!(!d2.bar_dark_text, "大跳变应绕过 dwell");
    }

    #[test]
    fn dwell_blocks_gradual_switch() {
        let mut s = ThemeState::new();
        // t=0 大跳变切黑；t=40 起渐变想切回白（raw 100 <120? 用 110 不触发 big：
        // black 态 big = 165-110=55 <60 → 渐变），但 dwell 100ms 内不允许。
        let d = s.update(sample(Some(30.0), Some(30.0)), 0);
        assert!(!d.bar_dark_text);
        let d = s.update(sample(Some(210.0), Some(210.0)), 20);
        assert!(d.bar_dark_text, "大跳变（绕过 dwell）应切黑");
        // 110：黑字态 want=true（<120），但 big = 165-110 = 55 < 60 → 走渐变 + dwell。
        let d = s.update(sample(Some(110.0), Some(110.0)), 60);
        assert!(d.bar_dark_text, "dwell 内渐变不得切: {d:?}");
        let d = s.update(sample(Some(110.0), Some(110.0)), 100);
        assert!(d.bar_dark_text, "dwell 未满（100-20=80ms）仍不得切: {d:?}");
        let d = s.update(sample(Some(110.0), Some(110.0)), 120);
        assert!(!d.bar_dark_text, "dwell 满(100ms)+连续 2 次 → 应切回白: {d:?}");
    }

    #[test]
    fn hysteresis_band_never_switches() {
        let mut s = ThemeState::new();
        // 初始白字：130/150/160 均未过 165 → 保持白字（快通道也不触发：160-120=40<60）。
        for (i, y) in [130.0f32, 150.0, 160.0, 140.0, 160.0, 150.0].iter().enumerate() {
            let d = s.update(sample(Some(*y), Some(*y)), i as u64 * 40);
            assert!(!d.bar_dark_text, "i={i} y={y}");
        }
    }

    #[test]
    fn flicker_150_180_switches_at_most_twice() {
        // 阈值附近抖动 5s：150↔180 每 250ms 交替（约 6 个采样/侧）。
        let mut s = ThemeState::new();
        let mut prev = ThemeDecision::WHITE;
        let mut switches = 0;
        for i in 0..125u64 {
            let y = if (i / 6) % 2 == 0 { 150.0 } else { 180.0 };
            let d = s.update(sample(Some(y), Some(y)), i * 40);
            if d != prev {
                switches += 1;
                prev = d;
            }
        }
        assert!(switches <= 2, "150↔180 抖动切换 {switches} 次（目标 ≤2）");
    }

    #[test]
    fn flicker_120_165_switches_zero() {
        // 120↔165 抖动：白字态永远不 >165、黑字态永远不 <120 → 0 次切换。
        let mut s = ThemeState::new();
        let mut prev = ThemeDecision::WHITE;
        let mut switches = 0;
        for i in 0..125u64 {
            let y = if (i / 6) % 2 == 0 { 120.0 } else { 165.0 };
            let d = s.update(sample(Some(y), Some(y)), i * 40);
            if d != prev {
                switches += 1;
                prev = d;
            }
        }
        assert_eq!(switches, 0, "120↔165 抖动不应切换");
    }

    #[test]
    fn areas_decide_independently() {
        let mut s = ThemeState::new();
        let mut d = ThemeDecision::WHITE;
        for i in 0..5u64 {
            d = s.update(sample(Some(30.0), Some(210.0)), i * 40);
        }
        assert!(!d.bar_dark_text, "顶栏深底应白字");
        assert!(d.content_dark_text, "内容浅底应黑字");
        for i in 5..10u64 {
            d = s.update(sample(Some(210.0), Some(30.0)), i * 40);
        }
        assert!(d.bar_dark_text);
        assert!(!d.content_dark_text);
    }

    #[test]
    fn app_latency_reported_for_gradual() {
        let mut s = ThemeState::new();
        s.update(sample(Some(30.0), Some(30.0)), 0);
        s.update(sample(Some(170.0), Some(170.0)), 120); // want #1
        let d = s.update(sample(Some(170.0), Some(170.0)), 160); // want #2 + dwell 满 → 切
        assert!(d.bar_dark_text);
        let (bar, _) = s.last_switch();
        assert!(bar.changed);
        assert_eq!(bar.app_latency_ms, 40, "渐变检测延迟 = 第 2 次采样 - 第 1 次 = 40ms");
    }

    #[test]
    fn non_finite_ignored() {
        let mut s = ThemeState::new();
        assert_eq!(s.update(sample(Some(f32::NAN), Some(f32::INFINITY)), 0), ThemeDecision::WHITE);
    }

    #[test]
    fn luma_and_srgb_conversion() {
        assert!((luma_rgb(0, 0, 0) - 0.0).abs() < 1e-6);
        assert!((luma_rgb(255, 255, 255) - 255.0).abs() < 1e-3);
        assert!((luma_rgb(255, 0, 0) - 54.213).abs() < 0.01);
        assert!((luma_rgb(0, 255, 0) - 182.376).abs() < 0.01);
        assert!((luma_rgb(0, 0, 255) - 18.411).abs() < 0.01);
        assert!(srgb_from_linear(0.0) < 1e-6);
        assert!((srgb_from_linear(1.0) - 1.0).abs() < 1e-6);
        assert!((luma_linear(1.0, 1.0, 1.0) - 255.0).abs() < 1e-3);
    }

    fn rect_inside(r: Rect, w: f32, h: f32) -> bool {
        r.left >= 0.0 && r.top >= 0.0 && r.right <= w && r.bottom <= h
    }

    #[test]
    fn sample_rects_inside_panel_matrix() {
        let widths = [400.0f32, 627.0, 640.0, 1200.0];
        let heights = [160.0f32, 234.0, 308.0, 420.0, 520.0];
        for w in widths {
            for h in heights {
                let radius = crate::params::make_expanded_for(h, 1.0).radius;
                let layout = media_card::layout(w, h, 1.0, radius);
                let rects = sample_rects(w, h, Some(&layout));
                for (i, r) in rects.bar.iter().enumerate() {
                    assert!(rect_inside(*r, w, h), "bar patch {i} 越界 {w}x{h}: {r:?}");
                    assert!(r.top >= 0.0 && r.bottom <= 44.0, "bar patch {i} 不在顶栏带");
                    assert!(r.left >= layout.bar.left_inset - 0.01, "bar patch {i} 压左圆角");
                    assert!(r.right <= w - layout.bar.right_inset + 0.01, "bar patch {i} 压右圆角");
                }
                let card = layout.card.card;
                for (i, r) in rects.content.iter().enumerate() {
                    assert!(rect_inside(*r, w, h), "content patch {i} 越界 {w}x{h}: {r:?}");
                    assert!(r.left >= card.left && r.right <= card.right, "content patch {i} 超出卡片横向");
                    assert!(r.top >= card.top && r.bottom <= card.bottom, "content patch {i} 超出卡片纵向");
                }
                for b in rects.bar.iter() {
                    for c in rects.content.iter() {
                        let overlap =
                            b.left < c.right && c.left < b.right && b.top < c.bottom && c.top < b.bottom;
                        assert!(!overlap, "顶栏/内容 patch 重叠 {w}x{h}");
                    }
                }
            }
        }
    }

    #[test]
    fn collapsed_sample_rects_inside_pill() {
        for (w, h) in [(340.0f32, 38.0f32), (510.0, 57.0)] {
            let rects = sample_rects(w, h, None);
            for r in rects.content.iter() {
                assert!(r.left >= 0.0 && r.top >= 0.0 && r.right <= w && r.bottom <= h, "{r:?}");
            }
        }
    }

    #[test]
    fn patch_boxes_three_per_area() {
        let layout = media_card::layout(
            640.0,
            320.0,
            1.0,
            crate::params::make_expanded_for(320.0, 1.0).radius,
        );
        let rects = sample_rects(640.0, 320.0, Some(&layout));
        assert_eq!(K_PATCHES_PER_AREA, 3);
        for scale in [1.0f32, 1.5, 2.0, 3.0] {
            for b in patch_boxes(&rects.bar, scale).iter() {
                let [_, _, w, h] = *b;
                assert!(w >= 2 && h >= 2 && w <= 24 && h <= 24, "scale={scale}: {b:?}");
            }
            for b in patch_boxes(&rects.content, scale).iter() {
                let [x, y, w, h] = *b;
                assert!(w >= 2 && h >= 2 && w <= 24 && h <= 24, "scale={scale}: {b:?}");
                if scale == 1.5 {
                    assert!(x + w <= 960 && y + h <= 480, "scale={scale}: {b:?}");
                }
            }
        }
        // 左/中/右分布：x 递增。
        let xs: Vec<f32> = rects.bar.iter().map(|r| (r.left + r.right) * 0.5).collect();
        assert!(xs[0] < xs[1] && xs[1] < xs[2], "3 patch 应左→中→右: {xs:?}");
        assert!(xs[0] < 320.0 && xs[2] > 320.0, "应覆盖左右: {xs:?}");
    }
}
