//! v0.4 媒体卡片（展开态）——**纯逻辑层**：封面解码（WIC）+ 解码缓存（LRU）+ 卡片布局 + 命中测试。
//!
//! 本模块**不做任何 GPU 绘制**（D2D 绘制在 `text.rs`），也不做 SMTC 轮询（在 `media.rs`）：
//! - [`decode_cover`]：JPEG/PNG（WIC 能解的任意格式）原始字节 → **正方形** BGRA8（预乘 alpha，
//!   四角已按圆角烘焙好）像素，短边缩到 ≤320px（永不放大）；
//! - [`CoverCache`]：按 `track_key` 缓存解码结果（LRU ≤8 张，上限 8×320×320×4 = 3.2MB）；
//! - [`layout`]：给定面板 DIP 尺寸 + DPI 缩放 → 卡片各元素矩形（DIP，已按 device px 对齐）；
//! - [`hit`]：命中测试（播放/上一首/下一首按钮 + 进度条；进度条按下进入拖动态，见 `main.rs`）。
//!
//! # WIC / COM 初始化
//! WIC 不走 WinRT，`CoCreateInstance` 要求线程在某个 apartment 里。v0.4 的 app 没有显式
//! `CoInitializeEx`（`media.rs` 走 WinRT 时由 `windows-core` 自动 `CoIncrementMTAUsage()` 进入隐式 MTA，
//! 见 `verify/v040-media/PROBE.md` §3）。`cargo test` 的测试线程/paint 之外的线程没有那层副作用，
//! 所以解码入口自己保证：**本线程首次解码时 `CoIncrementMTAUsage()`**（Windows 8+ 语义：进程有 MTA
//! 之后未初始化线程都算隐式 MTA，`CoCreateInstance` 可用）；失败再退回显式
//! `CoInitializeEx(COINIT_MULTITHREADED)`。每线程只做一次，成本 ~10µs；WIC factory 也每线程缓存。
//!
//! # 布局（与 lead 确认，见 verify/v040-card/ACCEPTANCE.md）
//! 面板内容区：header（MLand/版本/齿轮，text.rs 原有）不动；有媒体时卡片**替换**「现在/电源」两行。
//! 卡片矩形 = `(24, 60, panel_w-24, panel_h-16)` DIP，元素：
//! ```text
//! ┌──────────────────────────────────────────────┐
//! │ ╭──────╮ 标题 13.5pt bold（超长省略号）       │
//! │ │ 封面 │ 艺术家 10.5pt（超长省略号）          │
//! │ ╰──────╯ ━━━━━━●───────────  （4 DIP 圆角轨） │
//! │          0:42 / 3:45          14:35          │  ← 左：已播放/总时长；右：当前时间
//! │              ◀◀    ▶/⏸    ▶▶                │
//! └──────────────────────────────────────────────┘
//! ```
//! - 标准档（卡高 ≥148 DIP）：封面 120×120，右列 = 标题/艺术家/进度/时间/三按钮；
//! - 紧凑档（卡高 <148 DIP，小面板如 400×160）：封面 48~100、按钮靠右横排、文字列夹在中间；
//! - 所有矩形都按 `round(v*scale)/scale` 对齐到 device px（D2D DPI=96*scale，绘制时 1:1 不模糊）。

use std::collections::VecDeque;
use std::sync::Arc;

use windows::core::Interface;
use windows::Win32::Graphics::Imaging::{
    IWICBitmapDecoder, IWICBitmapSource, IWICFormatConverter, IWICImagingFactory, CLSID_WICImagingFactory,
    GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, WICBitmapInterpolationModeHighQualityCubic,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoIncrementMTAUsage, COINIT_MULTITHREADED,
    CLSCTX_INPROC_SERVER, IStream,
};

/// 封面解码后的短边上限（px）。正方形结果 320×320×4 = 400KB/张，8 张 = 3.2MB（lead 给的硬上限）。
pub const K_COVER_MAX_PX: u32 = 320;
/// 封面烘焙圆角 = 封面边长 × 该比例。
///
/// 解码阶段就把封面四角裁成圆角：这样 `text.rs` 只需一次 `DrawBitmap`（预乘 alpha 直接合成），
/// 不需要 D2D `PushLayer` 几何遮罩，圆角永远精确、零每帧开销；代价是解码时一次 ~0.2ms 的
/// CPU 预处理（只在换歌时）。
///
/// 校准点：参考展开面板 640×320 CSS（scale 无关，DIP 口径）→ 卡片圆角 46.4 DIP
/// → 封面圆角 = 46.4 × 0.55 = 25.5 DIP；标准档封面 120 DIP → 25.5/120 = 0.2126。
/// 旧值 1/12（=10 DIP，与卡片 18 DIP 各画各的）已废弃，见模块顶部「同心圆角」。
pub const K_COVER_CORNER_RATIO: f32 = 0.2126;
/// 封面缓存张数上限（LRU）。
pub const K_COVER_CACHE_MAX: usize = 8;
/// 封面缓存字节上限 = 8 × 320 × 320 × 4。
pub const K_COVER_CACHE_BYTES: usize = K_COVER_CACHE_MAX * (K_COVER_MAX_PX as usize) * (K_COVER_MAX_PX as usize) * 4;
/// 防御：WIC 解出来的原始图尺寸上限（避免异常大图先解压爆内存，正常封面 ≤ 2000px）。
const K_SOURCE_MAX_PX: u32 = 4096;

// ---------------------------------------------------------------- 解码

/// 解码后的封面位图：**正方形 BGRA8、预乘 alpha**（与 D2D `B8G8R8A8_UNORM` + PREMULTIPLIED 一致，
/// 圆角外的像素 alpha=0，四角已烘焙好圆角，`text.rs` 直接 `DrawBitmap`）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CoverBitmap {
    pub width: u32,
    pub height: u32,
    /// `width * height * 4` 字节，行序 BGRA、无 padding；RGB 已按 alpha 预乘。
    pub bgra: Vec<u8>,
}

impl CoverBitmap {
    pub fn byte_len(&self) -> usize {
        self.bgra.len()
    }

    /// 长边（单测断言缩放规则用；非测试构建不调用）。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn long_side(&self) -> u32 {
        self.width.max(self.height)
    }
}

thread_local! {
    /// 每线程一份 WIC factory（COM 对象不是 Send/Sync，不能跨线程共享）。
    static WIC_FACTORY: std::cell::RefCell<Option<IWICImagingFactory>> = const { std::cell::RefCell::new(None) };
    /// 本线程是否已做过 COM apartment 保证（每次解码只做一次）。
    static COM_READY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// 保证**本线程**能安全调用 `CoCreateInstance`（每线程一次）。
///
/// 优先 `CoIncrementMTAUsage`（Windows 8+：进程有 MTA 后，未初始化线程算隐式 MTA；
/// 与 `windows-core` 激活 WinRT 时的做法一致，见 PROBE.md §3）；失败退回显式 MTA 初始化。
fn ensure_com_for_thread() {
    COM_READY.with(|ready| {
        if ready.get() {
            return;
        }
        unsafe {
            if CoIncrementMTAUsage().is_err() {
                // 老系统 / 极端环境：显式进 MTA。S_FALSE（重复初始化）也算可用。
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
        }
        ready.set(true);
    });
}

/// 取本线程的 WIC factory（首次创建并缓存）。失败返回 None（调用方按「解不出封面」处理）。
fn with_wic_factory<R>(f: impl FnOnce(&IWICImagingFactory) -> Option<R>) -> Option<R> {
    ensure_com_for_thread();
    WIC_FACTORY.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            let factory: IWICImagingFactory = unsafe {
                CoCreateInstance(&CLSID_WICImagingFactory, None::<&windows::core::IUnknown>, CLSCTX_INPROC_SERVER)
            }
            .ok()?;
            *slot = Some(factory);
        }
        f(slot.as_ref()?)
    })
}

/// WIC 解码 + 缩放：任意 WIC 可解格式（JPEG/PNG/BMP…）→ BGRA8，长边 ≤320。
///
/// 失败（坏数据/格式不支持/尺寸异常/COM 不可用）统一返回 `None`——上层据此画占位封面。
pub fn decode_cover(bytes: &[u8]) -> Option<CoverBitmap> {
    if bytes.is_empty() {
        return None;
    }
    with_wic_factory(|factory| unsafe {
        // 1) 内存流 → decoder。`InitializeFromMemory` 不拷贝，bytes 生命周期覆盖整个解码过程即可。
        let stream = factory.CreateStream().ok()?;
        stream.InitializeFromMemory(bytes).ok()?;
        let istream: IStream = stream.cast().ok()?;
        let decoder: IWICBitmapDecoder =
            factory.CreateDecoderFromStream(&istream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = decoder.GetFrame(0).ok()?;

        // 2) 原始尺寸（防御异常大图：先拒绝再解码像素）。
        let (mut src_w, mut src_h) = (0u32, 0u32);
        frame.GetSize(&mut src_w, &mut src_h).ok()?;
        if src_w == 0 || src_h == 0 || src_w > K_SOURCE_MAX_PX || src_h > K_SOURCE_MAX_PX {
            return None;
        }

        // 3) 短边 >320 才缩放（永不放大；短边 = 裁剪后的正方形边长，保证最终封面分辨率最高）。
        let short = src_w.min(src_h);
        let (dst_w, dst_h) = if short > K_COVER_MAX_PX {
            let f = K_COVER_MAX_PX as f64 / short as f64;
            (
                ((src_w as f64 * f).round() as u32).max(1),
                ((src_h as f64 * f).round() as u32).max(1),
            )
        } else {
            (src_w, src_h)
        };
        let source: IWICBitmapSource = if (dst_w, dst_h) != (src_w, src_h) {
            let scaler = factory.CreateBitmapScaler().ok()?;
            scaler
                .Initialize(&frame, dst_w, dst_h, WICBitmapInterpolationModeHighQualityCubic)
                .ok()?;
            scaler.cast().ok()?
        } else {
            frame.cast().ok()?
        };

        // 4) 统一转 BGRA8（JPEG 是 24bpp BGR / PNG 可能带 alpha/palette）。
        let converter: IWICFormatConverter = factory.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &source,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapDitherTypeNone,
                None::<&windows::Win32::Graphics::Imaging::IWICPalette>,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;

        let (mut px_w, mut px_h) = (0u32, 0u32);
        converter.GetSize(&mut px_w, &mut px_h).ok()?;
        if px_w == 0 || px_h == 0 || px_w > K_SOURCE_MAX_PX || px_h > K_SOURCE_MAX_PX {
            return None;
        }
        let stride = px_w * 4;
        let mut bgra = vec![0u8; stride as usize * px_h as usize];
        converter.CopyPixels(std::ptr::null(), stride, &mut bgra).ok()?;
        Some(finalize_cover(px_w, px_h, &bgra))
    })
}

/// 裁剪成正方形 + 四角圆角烘焙 + 预乘 alpha。
///
/// - 从解码结果中心裁一个正方形（`side = min(w, h)`）；
/// - 圆角半径 = `side × K_COVER_CORNER_RATIO`（0.2126 → 120 DIP 封面 / 25.5 DIP 圆角）；
/// - 圆角外 alpha=0、RGB 也清零（预乘）；边缘像素按覆盖率线性抗锯齿并预乘 RGB。
fn finalize_cover(w: u32, h: u32, bgra: &[u8]) -> CoverBitmap {
    let side = w.min(h).max(1);
    let ox = (w - side) / 2;
    let oy = (h - side) / 2;
    let row_bytes = side as usize * 4;
    let mut out = vec![0u8; row_bytes * side as usize];
    for y in 0..side as usize {
        let src = (((oy as usize + y) * w as usize) + ox as usize) * 4;
        let dst = y * row_bytes;
        out[dst..dst + row_bytes].copy_from_slice(&bgra[src..src + row_bytes]);
    }
    let radius = (side as f32 * K_COVER_CORNER_RATIO).clamp(1.0, side as f32 * 0.5);
    if radius >= 1.0 {
        for y in 0..side as usize {
            for x in 0..side as usize {
                let cov = corner_coverage(x as f32 + 0.5, y as f32 + 0.5, side as f32, radius);
                if cov >= 0.999 {
                    continue;
                }
                let i = (y * side as usize + x) * 4;
                let a = (cov * 255.0).round() as u8;
                if a == 0 {
                    out[i] = 0;
                    out[i + 1] = 0;
                    out[i + 2] = 0;
                } else {
                    for c in 0..3 {
                        out[i + c] = ((out[i + c] as f32) * cov).round() as u8;
                    }
                }
                out[i + 3] = a;
            }
        }
    }
    CoverBitmap { width: side, height: side, bgra: out }
}

/// 圆角矩形在像素中心 `(x, y)` 处的覆盖率（1=完全在内，0=完全在外，边缘线性抗锯齿）。
fn corner_coverage(x: f32, y: f32, side: f32, radius: f32) -> f32 {
    let qx = if x < radius {
        x - radius
    } else if x > side - radius {
        x - (side - radius)
    } else {
        0.0
    };
    let qy = if y < radius {
        y - radius
    } else if y > side - radius {
        y - (side - radius)
    } else {
        0.0
    };
    if qx == 0.0 || qy == 0.0 {
        return 1.0;
    }
    let d = (qx * qx + qy * qy).sqrt();
    (radius + 0.5 - d).clamp(0.0, 1.0)
}

// ---------------------------------------------------------------- 封面缓存（LRU）

/// 按 track key 缓存**解码后**的封面（LRU，≤8 张 / ≤3.2MB）。
///
/// 像素用 `Arc` 共享：App 当前封面直接持有缓存里的同一个 `Arc`，不做第二份拷贝
/// （否则「缓存 3.2MB + 当前副本 400KB」会突破 lead 给的内存上限）。
#[derive(Debug, Default)]
pub struct CoverCache {
    /// 前 = 最久未用（淘汰端），后 = 最近使用。
    entries: VecDeque<(String, Arc<CoverBitmap>)>,
    bytes: usize,
    hits: u64,
    misses: u64,
    evictions: u64,
}

impl CoverCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// 命中则返回共享像素并把该 key 移到 LRU 尾部；未命中返回 None（调用方去解码）。
    pub fn get(&mut self, key: &str) -> Option<Arc<CoverBitmap>> {
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == key) {
            let entry = self.entries.remove(pos)?;
            let cover = entry.1.clone();
            self.entries.push_back(entry);
            self.hits += 1;
            return Some(cover);
        }
        self.misses += 1;
        None
    }

    /// 插入（已存在的 key 覆盖并移到尾部）；超张数或超字节上限时从头部淘汰。
    pub fn insert(&mut self, key: String, cover: Arc<CoverBitmap>) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| *k == key) {
            let (_, old) = self.entries.remove(pos).expect("position from iter must exist");
            self.bytes = self.bytes.saturating_sub(old.byte_len());
        }
        self.bytes += cover.byte_len();
        self.entries.push_back((key, cover));
        while self.entries.len() > K_COVER_CACHE_MAX || self.bytes > K_COVER_CACHE_BYTES {
            let Some((_, old)) = self.entries.pop_front() else { break };
            self.bytes = self.bytes.saturating_sub(old.byte_len());
            self.evictions += 1;
        }
    }

    /// 当前缓存张数（单测/验收内存断言用；非测试构建不调用）。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 缓存是否为空（单测用）。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 当前缓存像素总字节数（验收：≤ K_COVER_CACHE_BYTES = 3.2MB）。
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    /// `(hits, misses, evictions)`（单测用）。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn stats(&self) -> (u64, u64, u64) {
        (self.hits, self.misses, self.evictions)
    }

    /// 换会话 / 退出时清空（释放 ~3.2MB；单测用）。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }
}

// ---------------------------------------------------------------- 功能分区（tab）

/// 面板顶部功能区的 tab 类型。
///
/// v0.22 起 `TABS` 仍是静态 5 项（4 个内置 + `Plugins` 作为插件类的 glyph/label 回退），
/// **不再代表启用数**：可见 tab 顺序/总数由 main 每帧传给 [`layout_tabs`] 的 `total_tabs` 决定
/// （0 个插件时只有 4 个内置 tab；有 N 个启用插件时在其后追加 N 个插件 tab）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelTab {
    Messages,
    Media,
    Todo,
    /// v0.16.0：剪贴板 / 文件暂存页（「剪贴板与文件」新功能）。
    Clipboard,
    /// v0.21.0：插件原生页 —— 启用后占用展开界面左上角功能区第 5 个（预留）槽位。
    Plugins,
}

/// tab 静态回退表：`(tab, 名称)`。前 [`K_BUILTIN_TABS`] 项 = 内置 tab；第 5 项 `Plugins` 是
/// 插件类的占位/回退 glyph（`GlyphId::PluginTile`），不再固定占一个可见槽。
/// 显示顺序/总数由 main 的 `bar_tabs` 决定；`layout()` 包装按 [`K_BUILTIN_TABS`] 布局（旧测试用）。
pub const TABS: &[(PanelTab, &str)] = &[
    (PanelTab::Messages, "消息"),
    (PanelTab::Media, "媒体"),
    (PanelTab::Todo, "待办"),
    (PanelTab::Clipboard, "剪贴板"),
    // v0.21.0：第 5 个（原预留）槽位 = 插件原生页；由 "slot": true 的插件挂载。
    (PanelTab::Plugins, "插件"),
];

/// v0.22：顶部功能区 `tabs` 数组与动态容量的保护上限（数组长 32）。
///
/// 实际可见数由容量公式 + `total_tabs` 决定，不再是固定 5 槽；溢出时末尾「…」占 1 槽。
pub const K_TAB_SLOTS: usize = 32;
/// v0.22：内置 tab 数（消息 / 媒体 / 待办 / 剪贴板）；`layout()` 包装按它布局（旧测试用）。
/// `Plugins` 不占固定槽：有启用插件时由 main 追加到 `bar_tabs` 末尾。
pub const K_BUILTIN_TABS: usize = 4;

impl PanelTab {
    /// 该 tab 在 [`TABS`] 里的下标（= 功能槽位序号）。
    pub fn index(self) -> usize {
        TABS.iter().position(|(t, _)| *t == self).unwrap_or(0)
    }

    /// 名称（与 [`TABS`] 同源）。
    pub fn label(self) -> &'static str {
        TABS.get(self.index()).map(|(_, l)| *l).unwrap_or("")
    }
}

impl Default for PanelTab {
    fn default() -> Self {
        PanelTab::Media
    }
}

// ---------------------------------------------------------------- 列表页（消息 / 待办共用）

/// 列表行的种类（决定 `text.rs` 的绘制样式与 `list_hit` 的命中分支）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListRowKind {
    /// 消息：未读圆点 + 应用名(9pt) / 标题(11.5pt) / 正文(10pt) / 时间(8pt 右对齐)。
    Notice,
    /// 待办：勾选圈 + 文本(11.5pt) + 右侧删除 ×。
    Todo,
    /// v0.16.0：剪贴板文本（类型+字数 / 单行预览 / 时间 + 删除 ×；点行 = 复制回剪贴板）。
    ClipText,
    /// v0.16.0：资源管理器复制的文件（文件名 / 所在目录 / 时间 + 删除 ×；点行 = 复制回剪贴板）。
    ClipFiles,
      /// v0.16.0：拖入岛里的暂存文件（文件名 / 所在目录 / 时间 + 删除 ×；点行 = 打开）。
      ClipDrop,
      /// v0.25.0：插件富组件 —— 按钮（整行可点，发 command）。
      PluginButton,
      /// v0.25.0：插件富组件 —— 输入框（整行可点，打开宿主文本输入窗）。
      PluginInput,
      /// v0.25.0：插件富组件 —— 图表（柱状/折线，只读）。
      PluginChart,
      /// v0.25.0：插件富组件 —— 链接（整行可点，外部浏览器打开）。
      PluginLink,
      /// v0.26.0：增强插件区段头（并入内置页，如剪贴板页里的「剪贴板统计」；只读、不占 tab）。
      ExtHeader,
      /// v0.26.4：插件页 2 列圆角设备卡片行（一行最多 2 张；`tiles` 里最多 2 项，超出由宿主分下一行）。
      /// 每张卡片带 `command` 时可单独点击（`ListHit::Tile(row, col)`）；只读卡片不响应。
      PluginTiles,
}

/// 列表页的一行（`main.rs` 每帧按数据组装，`text.rs` 只读绘制）。
#[derive(Clone, Copy, Debug)]
pub struct ListRow<'a> {
    pub kind: ListRowKind,
    /// 消息：应用名（9pt 小字，55% 白）；待办页留空。
    pub app: &'a str,
    /// 消息：标题（11.5pt，95% 白）；待办：待办文本（11.5pt）。
    pub primary: &'a str,
    /// 消息：正文（10pt，70% 白，单行「…」截断）；待办页留空。
    pub secondary: &'a str,
    /// 消息：时间（8pt 右对齐，已格式化）；待办页留空。
    pub time: &'a str,
    /// 待办 = 完成（文字降透明度）；消息 = 已读（`false` 画未读圆点）。
    pub done: bool,
      /// 行内勾选圈**命中**矩形（22×22，`ListLayout::toggle_rect`）；消息页为默认零矩形。
      pub hit: Rect,
      /// v0.25.0：插件 button/link 的胶囊文字（空 = 不适用）。
      pub chip: &'a str,
      /// v0.25.0：插件 input 当前值 / 占位。
      pub value: &'a str,
      pub placeholder: &'a str,
      /// v0.25.0：插件 button 禁用态。
      pub disabled: bool,
      /// v0.25.0：插件 button 的 primary 样式（白/黑实心胶囊）。
      pub primary_style: bool,
      /// v0.25.0：插件 chart 数据（只读行）。
      pub chart: Option<&'a crate::plugin::ChartData>,
      /// v0.26.4：`PluginTiles` 行里的卡片（1 或 2 项；来自插件 `view.tiles` 的当前两列切片）。
      pub tiles: &'a [crate::plugin::SlotRow],
}

impl<'a> Default for ListRow<'a> {
    fn default() -> Self {
        ListRow {
            kind: ListRowKind::Notice,
            app: "",
            primary: "",
            secondary: "",
            time: "",
            done: false,
            hit: Rect::default(),
            chip: "",
            value: "",
            placeholder: "",
            disabled: false,
              primary_style: false,
              chart: None,
              tiles: &[],
        }
    }
}

/// 列表页数据（`main.rs` 组装，`text.rs` 绘制）。
#[derive(Clone, Copy, Debug)]
  pub struct ListPage<'a> {
    /// 页面标题（「消息」/「待办」，列表区上方的 16 DIP 小标题；紧凑档不画）。
    pub title: &'a str,
    /// 当前可见窗口的行（main 已按 `list_scroll` 切好；下标 = 可见行号）。
    pub rows: &'a [ListRow<'a>],
    /// 空列表占位文案（「暂无消息」/「暂无待办」）。
    pub empty_text: &'a str,
    /// 待办页底部「＋ 添加待办」按钮矩形；消息页 `None`（不画按钮，但布局仍预留空间）。
    pub add_button: Option<Rect>,
      /// v0.16.0：底部按钮文案（待办「＋ 添加待办」/ 剪贴板「清空剪贴板」；`None` 时忽略）。
      pub add_label: &'a str,
      /// v0.26.1：标题行右侧入口按钮（剪贴板扩展入口「剪贴板统计」/「返回剪贴板」）；其它页 None。
      pub title_action: Option<Rect>,
      pub title_action_label: &'a str,
      /// 入口当前是否处于「已打开扩展视图」态（高亮）。
      pub title_action_active: bool,
  }

/// 列表页 hover 目标（进文字层缓存键：hover 变化只重画文字层）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ListHover {
    #[default]
    None,
    /// 第 i 个**可见行**的删除 ×（待办页；`i` 是 page.rows 的下标，不是全局偏移）。
    Remove(usize),
      /// v0.6.9：第 i 个**可见消息行**（可点击跳转）→ 行底轻微高亮 + 手型光标。
      Notice(usize),
        /// v0.26.1：剪贴板页标题行右上角的扩展入口（悬停渐变/手型）。
        TitleAction,
        /// v0.26.4：插件 2 列卡片行里的第 `col` 张卡（`i` 是**可见行**下标；0=左 / 1=右）。
        Tile(usize, u8),
}

impl ListHover {
        /// 缓存键里的紧凑编码（0 = 无 hover；`Remove` 1..=1001，`Notice` 2001..=3001，
        /// `TitleAction` 4001，`Tile` 6001..=8000，互不冲突）。
        pub fn code(self) -> u16 {
            match self {
                ListHover::None => 0,
                ListHover::Remove(i) => 1u16.saturating_add(i.min(1000) as u16),
                  ListHover::Notice(i) => 2001u16.saturating_add(i.min(1000) as u16),
                  ListHover::TitleAction => 4001,
                  ListHover::Tile(i, col) => {
                      6001u16.saturating_add(i.min(999) as u16 * 2 + (col.min(1) as u16))
                  }
            }
        }
}

/// 每个 tab 的页面数据（`main.rs` 构造，`text.rs` 绘制）。
#[derive(Clone, Copy, Debug)]
pub enum TabContent<'a> {
    /// 媒体页：`None` = 无媒体会话（占位封面 + 「暂无播放」，进度/控制隐藏）。
    Media(Option<&'a CardData<'a>>),
    /// 消息页（应用通知列表）。
    Messages(ListPage<'a>),
/// 待办页（勾选 + 删除 + 添加）。
Todo(ListPage<'a>),
/// v0.16.0：剪贴板 / 文件暂存页（历史列表 + 清空）。
Clipboard(ListPage<'a>),
/// v0.21.0：插件原生页（插件 view 行 / 自动状态+命令行）。
Plugins(ListPage<'a>),
}

/// 卡片内 Toast（复位确认态 / 已恢复默认位置 / seek 不支持提示）。
///
/// 布局位置见 [`CardLayout::toast`]：在进度条上方，不进 2Hz 局部重绘区域。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToastView<'a> {
    pub text: &'a str,
    /// 透明度 0..1（seek 提示淡入淡出用；复位 Toast 恒 1.0）。
    pub alpha: f32,
}


/// 顶部功能区的 hover 目标（进文字层缓存键：hover 变化只重画这一层，不动玻璃）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PanelHover {
    #[default]
    None,
    Reset,
    Settings,
    /// 「…」溢出菜单（`total_tabs > capacity` 时占 1 槽）。
    More,
    /// 第 i 个**可见真实**功能槽（`i < bar.tab_count` 才可能是 hover）。
    Tab(usize),
}

impl PanelHover {
    /// 缓存键里的紧凑编码。
    pub fn code(self) -> u8 {
        match self {
            PanelHover::None => 0,
            PanelHover::Reset => 1,
            PanelHover::Settings => 2,
            PanelHover::More => 3,
            PanelHover::Tab(i) => 10u8.saturating_add(i.min(200) as u8),
        }
    }
}

/// 顶部功能区的可点目标。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelHit {
    /// 第 i 个**可见真实**功能槽（`0..bar.tab_count`；被隐藏的 tab 不可点）。
    Tab(usize),
    /// 「…」溢出菜单（`bar.has_more` 时在末尾占 1 槽）。
    More,
    /// 恢复默认位置（第一次点击进入确认态，第二次执行）。
    Reset,
    /// 打开设置窗。
    Settings,
}

impl PanelHit {
    pub fn as_str(self) -> &'static str {
        match self {
            PanelHit::Tab(i) => TABS.get(i).map(|(t, _)| t.label()).unwrap_or("empty"),
            PanelHit::More => "more",
            PanelHit::Reset => "reset-pos",
            PanelHit::Settings => "settings",
        }
    }
}

// ---------------------------------------------------------------- main → text 的卡片内容

/// 渲染侧的一个词/字（v0.5.13 逐字擦除）。
///
/// `main.rs` 每帧从 `crate::lyrics::LyricLine::words` 转换成本结构；`text.rs` 只依赖它，
/// 不随数据层的结构演进（词级/行级同一套渲染路径）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LyricRenderWord<'a> {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: &'a str,
}

/// 渲染侧的一行歌词（v0.5.13）。
///
/// - `end_ms` = 本行结束毫秒（`lyrics::line_end_ms`：下一行 start，最后一行 +8000ms 兜底）；
/// - `words` 为空 = 只有行级时间轴（普通 LRC）→ 擦除按行内字符比例；
/// - `words` 非空 = 逐字/逐词时间轴 → 擦除按词时间推进（词内按时间比例）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LyricRenderLine<'a> {
    pub start_ms: u64,
    pub end_ms: u64,
    pub text: &'a str,
    pub words: &'a [LyricRenderWord<'a>],
}

impl LyricRenderLine<'_> {
    /// 本行字符数（擦除按「字符」推进，与 DWrite 的 UTF-16 无关：中文/emoji 都按 user-perceived char）。
    pub fn char_count(&self) -> usize {
        self.text.chars().count()
    }
}

/// 播放中要显示的歌词视图（`main.rs` 从歌词数据 + 外推播放位置构造）。
///
/// 只做渲染，不碰网络/时间轴：`active` / `pos_ms` / `center_row` 都由 main 算好。
#[derive(Clone, Copy, Debug)]
pub struct LyricsView<'a> {
    /// 已带时间戳的歌词行（渲染侧视图，见 [`LyricRenderLine`]）。
    pub lines: &'a [LyricRenderLine<'a>],
    /// 当前行下标（`lines[active]` 高亮 + 逐字擦除）。
    pub active: usize,
    /// true = 有逐句时间戳（滚动高亮 + 逐字擦除）；false = 纯文本（静态显示 + 「暂无时间轴」小字）。
    pub synced: bool,
    /// 用于擦除的播放位置（毫秒）——**本地外推后的值**，不是 SMTC 原始值（v0.5.13 延迟修复）。
    pub pos_ms: u64,
    /// 可见窗口的**连续**中心行（可为小数）：平滑滚动动画由 main 驱动，这里只按它摆行。
    /// `f32::NAN` 表示「没给动画状态」→ 退化为静态贴边居中（[`Self::target_center_row`]）。
    pub center_row: f32,
}

impl LyricsView<'_> {
    /// 目标中心行（连续坐标，静态居中时用）：让 `active` 尽量居中，首尾不够时贴边；
    /// 行数不足一屏时整体居中（不抖动）。
    pub fn target_center_row(&self, visible: usize) -> f32 {
        lyric_target_center_row(self.lines.len(), self.active, visible)
    }

    /// 本帧实际使用的中心行：`center_row` 是有限值时用 main 的动画值，否则用静态目标。
    pub fn effective_center_row(&self, visible: usize) -> f32 {
        if self.center_row.is_finite() {
            self.center_row
        } else {
            self.target_center_row(visible)
        }
    }

    /// 当前行（擦除/高亮对象）；空歌词返回 None。
    pub fn active_line(&self) -> Option<&LyricRenderLine<'_>> {
        if self.lines.is_empty() {
            None
        } else {
            self.lines.get(self.active.min(self.lines.len() - 1))
        }
    }

    /// 当前行的「已唱字符位置」（小数，0..=char_count）：v0.5.13 逐字擦除的进度。
    ///
    /// - `words` 非空：按词时间累加字符数，词内按 `(pos-start)/(end-start)` 取小数比例；
    ///   词字符总数与行文本字符数不一致（数据异常）→ 退化行级比例，永不 panic；
    /// - `words` 为空（普通 LRC）：按 `[line.start_ms, line.end_ms)` 线性映射字符数。
    pub fn active_wipe_chars(&self) -> f32 {
        let Some(line) = self.active_line() else { return 0.0 };
        line_wipe_chars(line, self.pos_ms)
    }
}

/// 一行的已唱字符位置（纯函数，单测覆盖；0..=行字符数）。
///
/// 词内按时间比例给出**小数**字符位置（渲染时用 DWrite 命中测试把「字符小数位置」换算成像素 x，
/// 视觉上是连续擦除，但每个字的边界精确对齐字形）。
pub fn line_wipe_chars(line: &LyricRenderLine<'_>, pos_ms: u64) -> f32 {
    let total = line.char_count() as f32;
    if total <= 0.0 {
        return 0.0;
    }
    if line.words.is_empty() {
        return (total * line_progress(line, pos_ms)).clamp(0.0, total);
    }
    // 词表校验：词字符数必须恰好覆盖整行（否则数据有问题 → 保守退化成行级比例）。
    let mut word_chars = 0usize;
    for w in line.words {
        word_chars += w.text.chars().count();
    }
    if word_chars != line.char_count() {
        return (total * line_progress(line, pos_ms)).clamp(0.0, total);
    }
    let mut before = 0.0f32;
    for w in line.words {
        let wc = w.text.chars().count() as f32;
        if pos_ms < w.start_ms {
            return before.clamp(0.0, total);
        }
        if pos_ms < w.end_ms {
            let span = (w.end_ms - w.start_ms) as f32;
            let frac = if span > 0.0 { (pos_ms - w.start_ms) as f32 / span } else { 1.0 };
            return (before + wc * frac.clamp(0.0, 1.0)).clamp(0.0, total);
        }
        before += wc;
    }
    total
}

/// 行级时间进度（0..=1）：`(pos - start) / (end - start)`；`end <= start`（时间轴缺失/退化）时
/// 按「已开始即唱完」处理（不除零、不卡在 0%）。
pub fn line_progress(line: &LyricRenderLine<'_>, pos_ms: u64) -> f32 {
    if line.end_ms <= line.start_ms {
        return if pos_ms >= line.start_ms { 1.0 } else { 0.0 };
    }
    if pos_ms <= line.start_ms {
        return 0.0;
    }
    if pos_ms >= line.end_ms {
        return 1.0;
    }
    ((pos_ms - line.start_ms) as f32 / (line.end_ms - line.start_ms) as f32).clamp(0.0, 1.0)
}

/// 歌词局部重绘键（v0.5.13）：擦除进度量化到 0.01 字符、滚动量化到 0.01 行。
///
/// 进 `CardPartialKey` 而不是整层 `CacheKey`：逐字擦除/滚动动画只触发**歌词块局部重绘**。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct LyricPaintKey {
    /// 当前行下标（换行 → 高亮/擦除对象变了）。
    pub active: usize,
    /// 当前行已唱字符位置 ×100（0..=行字符数×100）。
    pub wipe_cq: u32,
    /// 可见窗口中心行 ×100（滚动动画中间帧）。
    pub scroll_cq: i32,
    /// 是否有时间轴（synced=false 是静态展示，不吃擦除/滚动）。
    pub synced: bool,
}

impl CardData<'_> {
    /// 歌词局部重绘键（None = 无歌词 → 不参与歌词局部重绘）。
    pub fn lyric_paint_key(&self) -> Option<LyricPaintKey> {
        let view = self.lyrics?;
        if !view.synced || view.lines.is_empty() {
            return None;
        }
        let visible = 1usize; // 行数只影响中心行夹取；量化时用 main 给的 center_row（已在 main 侧夹取）
        let wipe_cq = (view.active_wipe_chars() * 100.0).round().clamp(0.0, u32::MAX as f32) as u32;
        let center = view.effective_center_row(visible);
        let scroll_cq = (center * 100.0).round().clamp(i32::MIN as f32, i32::MAX as f32) as i32;
        Some(LyricPaintKey { active: view.active.min(view.lines.len() - 1), wipe_cq, scroll_cq, synced: true })
    }
}

/// 媒体卡片右侧「应用音量」的渲染视图（`main.rs` 每帧构造；`text.rs` 只负责画）。
///
/// 数据来源：`volume::VolumeController::state()`（后台 worker 轮询）+ 拖动中的本地预览（`main.rs`）。
/// 状态机在 `main.rs`（按下/拖/松手），这里只描述「这一帧画成什么样」。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VolumeView {
    /// 有可用音频会话（false = 置灰、不显示数值、点击/拖动无效）。
    pub available: bool,
    /// 0..1（主会话记忆音量；拖动中 = 本地预览值，未静音时生效）。
    pub volume: f32,
    /// 静音（与音量独立：静音时 `volume` 仍是记忆值，滑轨画灰色）。
    pub muted: bool,
    /// 正在拖滑轨（轨道加粗 + knob 放大提亮）。
    pub dragging: bool,
}

/// 一帧的卡片内容（`main.rs` 构造，`text.rs` 绘制；生命周期 = 一帧，字符串/封面都借用）。
///
/// 只含**绘制所需**字段：进度/音量变化不重建卡片（局部重绘），静态内容变化才进缓存键。
#[derive(Debug)]
pub struct CardData<'a> {
    pub title: &'a str,
    pub artist: &'a str,
    pub playing: bool,
    pub position_ms: u64,
    pub duration_ms: u64,
    /// 已解码封面；`None` = 有媒体但没封面/解不出 → 画占位封面（不回落时间/电量）。
    pub cover: Option<&'a CoverBitmap>,
    /// 封面代数：换歌/解码完成时 main 递增；`text.rs` 用它决定是否重建 D2D 位图。
    pub cover_gen: u32,
    /// 进度条拖动预览位置（ms）；`None` = 不在拖动 → 显示 `position_ms`。
    ///
    /// 拖动中**用预览值代替 SMTC 真实值**绘制：2Hz 轮询照旧更新 `position_ms`，
    /// 但不会覆盖预览（等价于「暂停 2Hz 进度重绘」，不需要额外的轮询状态机）。
    pub preview_ms: Option<u64>,
    /// 歌词（本任务只做渲染；数据由 `lyrics.rs` 提供，`None` = 暂无歌词）。
    pub lyrics: Option<LyricsView<'a>>,
    /// 右侧应用音量组（喇叭 + 滑轨 + knob）的渲染视图。
    pub volume: VolumeView,
}

impl CardData<'_> {
    /// `(position_ms, duration_ms)`：历史口径（日志/单测用），**不含**拖动预览。
    pub fn progress(&self) -> (u64, u64) {
        (self.position_ms, self.duration_ms)
    }

    /// 实际要画的播放位置：拖动中 = 预览值，否则 = SMTC 真实值。
    pub fn display_position_ms(&self) -> u64 {
        self.preview_ms.unwrap_or(self.position_ms)
    }

    /// 进度块**局部重绘键**：进度 / 拖动预览 / 音量 / 歌词擦除任一变化 → 只擦画局部区域。
    ///
    /// ⚠️ 拖动预览与音量必须进这个键：整层重绘与局部重绘共用同一批 paint 函数，
    /// 两条路径像素才会一致（局部 vs 整层的 MAE=0 性质）。
    /// 提示/Toast 是**整层**内容（不进局部键）：局部重绘区域只覆盖进度/控制行。
    pub fn partial_key(&self) -> CardPartialKey {
        CardPartialKey {
            position_ms: self.position_ms,
            duration_ms: self.duration_ms,
            preview_ms: self.preview_ms,
            volume_q: volume_quantize(self.volume.volume),
            volume_available: self.volume.available,
            volume_muted: self.volume.muted,
            volume_dragging: self.volume.dragging,
            lyric: self.lyric_paint_key(),
        }
    }
}

/// 音量量化到 0..=1000（f32 像素级抖动不触发重绘；0.001 的 UI 精度足够）。
fn volume_quantize(v: f32) -> u16 {
    if v.is_finite() {
        (v.clamp(0.0, 1.0) * 1000.0).round() as u16
    } else {
        0
    }
}

/// 卡片局部重绘键（2Hz 进度 / 拖动预览 / 音量组 / 歌词逐字擦除与滚动）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CardPartialKey {
    pub position_ms: u64,
    pub duration_ms: u64,
    /// 拖动预览位置；`None` = 不在拖动。
    pub preview_ms: Option<u64>,
    /// 音量（0..=1000 量化）。
    pub volume_q: u16,
    /// 音量是否可用（置灰态切换要重绘）。
    pub volume_available: bool,
    /// 静音态（喇叭斜线 + 灰轨）。
    pub volume_muted: bool,
    /// 滑轨拖动中（轨道加粗 / knob 高亮）。
    pub volume_dragging: bool,
    /// v0.5.13 歌词擦除/滚动键（`None` = 无 synced 歌词，不吃歌词局部重绘）。
    pub lyric: Option<LyricPaintKey>,
}

// ---------------------------------------------------------------- 矩形 / 布局

/// DIP 矩形（左/上/右/下）。与 D2D `D2D_RECT_F` 同序，绘制时直接取字段。
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Rect {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl Rect {
    pub const fn new(left: f32, top: f32, right: f32, bottom: f32) -> Rect {
        Rect { left, top, right, bottom }
    }

    pub fn width(&self) -> f32 {
        self.right - self.left
    }

    pub fn height(&self) -> f32 {
        self.bottom - self.top
    }

    pub fn center_x(&self) -> f32 {
        (self.left + self.right) * 0.5
    }

    pub fn center_y(&self) -> f32 {
        (self.top + self.bottom) * 0.5
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.left && x <= self.right && y >= self.top && y <= self.bottom
    }

    /// 四边外扩（按钮/功能槽命中区用；负数 = 内缩）。
    pub fn inflate(&self, d: f32) -> Rect {
        Rect::new(self.left - d, self.top - d, self.right + d, self.bottom + d)
    }

    /// 两个矩形是否有正面积交集（贴边不算重叠；单测断言布局不重叠用）。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn overlaps(&self, other: &Rect) -> bool {
        self.left < other.right && other.left < self.right && self.top < other.bottom && other.top < self.bottom
    }
}

// ---------------------------------------------------------------- 功能栏 / 卡片：布局常量（DIP）

/// 顶部功能区高度（DIP）。
pub const K_FUNC_BAR_H: f32 = 44.0;
/// 功能区左右内边距。
const K_FUNC_PAD_X: f32 = 16.0;
/// 功能槽边长 + 槽间距。
const K_TAB_SIZE: f32 = 32.0;
const K_TAB_GAP: f32 = 10.0;
/// 右上角动作按钮（复位 / 设置）边长 + 间距。
const K_ACTION_SIZE: f32 = 28.0;
const K_ACTION_GAP: f32 = 8.0;
/// 内容卡相对面板的左右 inset / 顶部起点 / 底部留白（DIP）。
///
/// 顶部 52 = 功能区 44 + 8 间距；内容卡 = `y 52 .. panel_h−20`、`x 20 .. panel_w−20`。
/// v0.10.0：底部留白与左右 inset 统一为 20 DIP（此前底 12、左右 20，下边距偏窄）。
pub const K_CONTENT_INSET_X: f32 = 20.0;
pub const K_CONTENT_TOP: f32 = 52.0;
pub const K_CONTENT_BOTTOM_PAD: f32 = 20.0;
/// 卡片内距（标准 / 紧凑）。
const K_CARD_PAD: f32 = 14.0;
const K_CARD_PAD_COMPACT: f32 = 6.0;
/// 标准档阈值：卡片高度 ≥ 此值用标准布局（否则紧凑档）。
const K_STANDARD_MIN_CARD_H: f32 = 150.0;
/// 封面：标准档边长 = min(卡高 × 0.52, 104)，且不能压到进度条。
const K_COVER_H_RATIO: f32 = 0.52;
const K_COVER_STANDARD_MAX: f32 = 104.0;
/// 紧凑档封面：min((卡高−2内距)×0.6, 84)，且不能压到进度条。
const K_COVER_COMPACT_H_RATIO: f32 = 0.6;
const K_COVER_COMPACT_MAX: f32 = 84.0;
const K_COVER_MIN: f32 = 36.0;
/// 封面右列起点间距（标准 / 紧凑）。
const K_COL_GAP: f32 = 16.0;
const K_COL_GAP_COMPACT: f32 = 12.0;
/// 标题行 / 艺术家行高度（标准 / 紧凑）。
const K_TITLE_H: f32 = 20.0;
const K_ARTIST_H: f32 = 16.0;
const K_TITLE_H_COMPACT: f32 = 14.0;
const K_ARTIST_H_COMPACT: f32 = 12.0;
/// 艺术家行与歌词框的间距。
const K_LYRICS_GAP: f32 = 4.0;
/// 大圆角歌词框：圆角半径（DIP）。
pub const K_LYRICS_RADIUS: f32 = 12.0;
/// 歌词行高（标准 / 紧凑）与框内上下留白。
const K_LYRIC_LINE_H: f32 = 19.0;
const K_LYRIC_LINE_H_COMPACT: f32 = 13.0;
const K_LYRIC_PAD: f32 = 4.0;
const K_LYRIC_PAD_COMPACT: f32 = 2.0;
/// 歌词框最多显示行数（v0.5.9 起上限 7，与设置的 `lyrics_lines` 预设 1..=7 对齐）。
///
/// 实际显示行数还要再被「设置值」夹一次（见 [`cap_lyrics_visible`]）；几何容量由框高决定。
pub const K_LYRIC_MAX_LINES: usize = 7;
/// 控制按钮尺寸 / 间距（标准：36 + 32/32，左对齐，按钮间距 10；紧凑：24 + 22/22，间距 8）。
const K_BTN_PLAY_STANDARD: f32 = 36.0;
const K_BTN_SIDE_STANDARD: f32 = 32.0;
const K_BTN_GAP_STANDARD: f32 = 10.0;
const K_BTN_PLAY_COMPACT: f32 = 24.0;
const K_BTN_SIDE_COMPACT: f32 = 22.0;
const K_BTN_GAP_COMPACT: f32 = 8.0;
/// 控制行左内距（标准 = 卡片内距 14；紧凑 = 紧凑内距 6）：⏮ 贴左，不再居中。
pub const K_CTRL_LEFT_PAD: f32 = 14.0;
pub const K_CTRL_LEFT_PAD_COMPACT: f32 = 6.0;
/// 按钮命中区外扩（DIP）：视觉 32/36，命中 40/44，小面板 3。
pub const K_BTN_HIT_PAD: f32 = 4.0;
/// 进度条高度（标准 4 / 紧凑 3）。
const K_PROGRESS_H: f32 = 4.0;
const K_PROGRESS_H_COMPACT: f32 = 3.0;
/// 进度条 → 控制按钮 / 进度条 → 歌词框的间距。
const K_PROGRESS_GAP: f32 = 8.0;
const K_PROGRESS_GAP_COMPACT: f32 = 10.0;
const K_LYRICS_PROGRESS_GAP: f32 = 8.0;
/// 卡片底部留白（标准 / 紧凑）。
const K_CONTROLS_BOTTOM_PAD: f32 = 8.0;
const K_CONTROLS_BOTTOM_PAD_COMPACT: f32 = 6.0;
/// 卡片内 Toast（复位确认 / 已恢复 / seek 提示）高度与最大宽度。
const K_TOAST_H: f32 = 26.0;
const K_TOAST_MAX_W: f32 = 260.0;
/// 进度条命中区外扩（DIP）：轨道只有 3~4 DIP 高，不外扩太难点到。
pub const K_PROGRESS_HIT_PAD: f32 = 4.0;

// ---------------------------------------------------------------- 应用音量组（媒体卡片右侧）
//
// v0.5.1：控制行 = 左「⏮ ▶/⏸ ⏭」（左对齐）+ 右「喇叭图标 + 应用音量滑轨」。
// 音量条宽度 = 卡宽 × 比例，且 ≥ 90 DIP；右侧内距与卡片内距一致（标准 14 / 紧凑 6）。
// knob 半径见 [`volume_knob_radius`]；绘制/命中/局部重绘的几何都由本节的纯函数给出。

/// 滑轨右侧内距（标准 / 紧凑）。
pub const K_VOL_RIGHT_PAD: f32 = 14.0;
pub const K_VOL_RIGHT_PAD_COMPACT: f32 = 6.0;
/// 喇叭/静音图标边长（标准 / 紧凑）。
pub const K_VOL_ICON: f32 = 18.0;
pub const K_VOL_ICON_COMPACT: f32 = 14.0;
/// 喇叭图标与滑轨的间距（标准 / 紧凑）。
pub const K_VOL_ICON_GAP: f32 = 10.0;
pub const K_VOL_ICON_GAP_COMPACT: f32 = 6.0;
/// 滑轨宽度 = 卡宽 × 比例（标准 25% / 紧凑 24%），下限 [`K_VOL_TRACK_W_MIN`]（"期望宽"下限）。
pub const K_VOL_TRACK_W_RATIO: f32 = 0.25;
pub const K_VOL_TRACK_W_RATIO_COMPACT: f32 = 0.24;
/// v0.6.2：用户要求滑轨缩短到**现行有效宽的 4/5**（右端锚定不动）。
/// v0.6.4：喇叭图标随缩短后的滑轨一起右移，图标↔滑轨间距保持不变。
pub const K_VOL_TRACK_LEN_SCALE: f32 = 0.8;
/// v0.6.2：绝对最小可用宽（极端窄面板下"4/5"不能把它压到更短）。
pub const K_VOL_TRACK_W_HARD_MIN: f32 = 24.0;
pub const K_VOL_TRACK_W_MIN: f32 = 90.0;
/// 滑轨高度（标准 4 / 紧凑 3，与进度条同量级）。
pub const K_VOL_TRACK_H: f32 = 4.0;
pub const K_VOL_TRACK_H_COMPACT: f32 = 3.0;
/// knob 半径（标准 4.5 / 紧凑 3.5；拖动中 +1 DIP 高亮）。
pub const K_VOL_KNOB_R: f32 = 4.5;
pub const K_VOL_KNOB_R_COMPACT: f32 = 3.5;
/// 音量组命中区外扩（DIP）：滑轨只有 3~4 DIP 高，竖直必须外扩。
pub const K_VOL_HIT_PAD: f32 = 4.0;

// ---------------------------------------------------------------- 同心圆角（concentric）
//
// 卡片圆角与面板玻璃圆角**同心**：卡片 inset 多少，圆角就小多少。
//   卡片圆角 = 面板玻璃圆角 − K_CARD_INSET_DIP（20 DIP，= 内容卡左右 inset）
//   封面圆角 = 卡片圆角 × K_COVER_RADIUS_RATIO（0.55）
//
// 用户参考展开面板 627×261 CSS：面板 radius = 55 × (261/250) ≈ 57.4 DIP
//   → 卡片圆角 ≈ 37.4 DIP → 封面圆角 ≈ 20.6 DIP（104 DIP 封面）。

/// 卡片相对面板玻璃的内缩量（DIP）——与内容卡左右 inset [`K_CONTENT_INSET_X`] 同一个数。
pub const K_CARD_INSET_DIP: f32 = K_CONTENT_INSET_X;
/// 卡片圆角下限（DIP）：inset 再大也不能让卡片变方角。
pub const K_CARD_RADIUS_MIN_DIP: f32 = 12.0;
/// 封面圆角 / 卡片圆角。
pub const K_COVER_RADIUS_RATIO: f32 = 0.55;

/// 卡片圆角（DIP）= 面板玻璃圆角 − inset，夹到 ≥ [`K_CARD_RADIUS_MIN_DIP`]。
pub fn card_radius_dip(panel_radius_dip: f32) -> f32 {
    (panel_radius_dip - K_CARD_INSET_DIP).max(K_CARD_RADIUS_MIN_DIP)
}

/// 封面/占位封面圆角（DIP）= 卡片圆角 × [`K_COVER_RADIUS_RATIO`]。
pub fn cover_radius_dip(card_radius_dip: f32) -> f32 {
    card_radius_dip * K_COVER_RADIUS_RATIO
}

// ---------------------------------------------------------------- v0.10.1 内容卡下角：面板 squircle 的等距内缩曲线
//
// 用户反馈：「调整的时候，里面的框和外面的框在左右两个下角曲率不一致，看着很难受」。
// 面板玻璃轮廓 = 连续圆角超椭圆（n = params::K_SQUIRCLE，与 shader `sdSquircle` / 命中测试同形），
// 旧内容卡下角是**圆形**圆角（半径 card_radius_dip = R − 20）：
//   - 45° 方向内外间隙 = 0.1252·R + 20（R=46.98 时 25.9 DIP，沿直边才是 20）→ 间隙不匀；
//   - 圆形角 vs 超椭圆角「外满内圆」→ 曲率不同心。
// v0.10.1：内框下角改为外框 squircle 的 d = 20 DIP **等距内缩曲线**（offset curve），沿下角
// 法向间隙恒 20；**上角仍是圆形 card_radius_dip**（远离面板上角，不动）；封面/占位封面不动。
//
// 几何（面板 DIP；x 向右、y_b 自面板底边向上）：
//   外框左下角：角心 (R, R)，轮廓 (u/R)^n + (v/R)^n = 1，u = R − x、v = R − y_b；
//   参数化 u = R·cos^(2/n)θ、v = R·sin^(2/n)θ（θ∈[0,π/2]），内法向 (u^(n−1), v^(n−1))；
//   内点 u′ = u − d·u^(n−1)/N、v′ = v − d·v^(n−1)/N，N = √(u^(2n−2)+v^(2n−2))；
//   **面板坐标 (x_p, y_b) = (R − u′, R − v′)**（不再加第二遍 inset：d=20 时左切点 (20,R)、
//   底切点 (R,20)，正好落在卡片 left=20 / bottom=panel_h−20 的内缩 20 线上）。
//   n=2 时退化为半径 R−d 的圆弧 → 与旧 D2D 圆角逐点重合（单测对照）。
//
// 小半径：squircle 在 45° 的曲率半径 ρ_min ≈ 0.554·R；d=20 的平行曲线要凸、单调且留在卡片
// 矩形内需 R ≳ 36.1（实测 R=30：x/y_b 最小 19.63/19.64，越出卡边 0.37 DIP 且回摆 ±0.75 DIP，
// 此时「法向距离恒 20」与「单调/在卡内」不可兼得）。因此 **R < 36.5 统一按 R_eff = 36.5 生成**
// （凸、在卡内、切点 (20,36.5)/(36.5,20)、间隙 20→45° 约 20.5~21.6、C1 连续）；仅当 radius
// 设置 <~35（R=h/250·radius < 36.5）时触发，默认/用户实际 R（41.76~46.98）均走精确 offset。

/// 下角精确 20-offset 的最小外半径（DIP）。R < 此值时按 R_eff = 此值生成（见上方说明）。
pub const K_CARD_BOTTOM_OFFSET_MIN_RADIUS: f32 = 36.5;
/// 下角 offset 折线每角的采样段数（48 段；150% 下段长 ~1 device px、弦高误差 <0.01 DIP）。
pub const K_CARD_BOTTOM_STEPS: usize = 48;

/// 下角曲线实际采用的外框圆角半径（DIP）：R_eff = max(R, [`K_CARD_BOTTOM_OFFSET_MIN_RADIUS`])。
pub fn effective_outer_radius(panel_radius_dip: f32) -> f32 {
    let r = if panel_radius_dip.is_finite() { panel_radius_dip.max(0.0) } else { 0.0 };
    r.max(K_CARD_BOTTOM_OFFSET_MIN_RADIUS)
}

/// 下角内缩曲线对应的「内角半径」（DIP）= R_eff − 20（切点距卡边）。
pub fn card_bottom_radius_dip(panel_radius_dip: f32) -> f32 {
    effective_outer_radius(panel_radius_dip) - K_CARD_INSET_DIP
}

/// 精确平行曲线（左下角，面板局部 `(x_p, y_b)`；x 向右、y_b 自底边向上）。
///
/// `outer_radius` = 外框 squircle 半径 R；`inset` = 内缩距离 d；`n` = 超椭圆指数。
/// 返回 `steps + 1` 个点：从**左切点 (d, R)** 到**底切点 (R, d)**（含两端点）。
/// `n = 2` 时恒等于圆心 `(R, R)`、半径 `R − d` 的圆弧（与旧圆形圆角一致）。
pub fn bottom_corner_offset_points(
    outer_radius: f32,
    inset: f32,
    n: f32,
    steps: usize,
) -> Vec<(f32, f32)> {
    let r = outer_radius.max(0.0);
    let d = inset.max(0.0);
    let n = n.max(0.01);
    let steps = steps.max(2);
    let mut out = Vec::with_capacity(steps + 1);
    for i in 0..=steps {
        let theta = (i as f32 / steps as f32) * std::f32::consts::FRAC_PI_2;
        let c = theta.cos().max(0.0);
        let s = theta.sin().max(0.0);
        let (up, vp) = if i == 0 {
            // 左切点：法向水平，内缩后 u′ = R − d、v′ = 0（避免端点浮点误差）。
            (r - d, 0.0)
        } else if i == steps {
            // 底切点：法向竖直，内缩后 u′ = 0、v′ = R − d。
            (0.0, r - d)
        } else {
            let u = r * c.powf(2.0 / n);
            let v = r * s.powf(2.0 / n);
            let um = u.powf(n - 1.0);
            let vm = v.powf(n - 1.0);
            let norm = (um * um + vm * vm).sqrt();
            if norm > 1e-9 {
                (u - d * um / norm, v - d * vm / norm)
            } else {
                (u, v)
            }
        };
        out.push((r - up, r - vp));
    }
    out
}

/// v0.10.1 内容卡轮廓几何（面板 DIP，y 向下）。
///
/// - 上角：圆形圆角 [`card_radius_dip`]（与旧 D2D rounded rect 相同的圆弧，D2D 侧用 AddArc 精确画）；
/// - 下角：外框 squircle 的 20 DIP 等距内缩曲线（[`bottom_corner_offset_points`]），切于卡片
///   左边/底边 → 与直边 C1 连续；左右镜像；
/// - 正常展开（h≥160）时 `card.bottom == panel_h − 20`、`panel_w == card.left + card.right`
///   （content_card_rect 对称）；若 `card.left > 20`（仅 radius 设置极大、R ≳ 167 时才发生：
///   `corner_cut_x(R, 52) > 20`），offset 曲线 x 夹到 `≥ card.left`（前段贴实际卡左边，其余段
///   仍法向 20），端点仍连续；
/// - 退化兜底：`card.bottom` 不在 panel_h−20（h<132 的 `.max(top+60)`）或左右不对称时，
///   下角退回旧圆形圆角 `card_radius_dip`（正常展开不会走到）。
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Clone, Debug)]
pub struct CardOutline {
    /// 卡片矩形（DIP）。
    pub rect: Rect,
    /// 上角圆形圆角半径（DIP）= min(card_radius_dip(R), 卡宽/2, 卡高/2)。
    pub top_radius: f32,
    /// 下角切点距卡边（DIP）：左切点 `(card.left, card.bottom − bottom_radius)`、底切点
    /// `(R_span, card.bottom)`（card.left=20 时 R_span = card.left + bottom_radius）。
    pub bottom_radius: f32,
    /// 下角是否使用精确 offset 曲线（false = 退化兜底：旧圆形圆角）。
    pub offset_corner: bool,
    /// 左下：左切点 → 底切点（面板 DIP，y 向下）。
    pub bottom_left: Vec<(f32, f32)>,
    /// 右下：右切点 → 底切点（面板 DIP，y 向下；左下关于卡片中线 `card.left+card.right` 的镜像）。
    pub bottom_right: Vec<(f32, f32)>,
}

/// 由卡片矩形 + 面板尺寸 + 面板玻璃圆角生成内容卡轮廓（纯函数；D2D 路径与单测共用）。
pub fn card_outline(
    card: Rect,
    panel_w: f32,
    panel_h: f32,
    panel_radius_dip: f32,
    steps: usize,
) -> CardOutline {
    let w = card.width().max(0.0);
    let h = card.height().max(0.0);
    let panel_w = panel_w.max(1.0);
    let panel_h = panel_h.max(1.0);
    let steps = steps.max(2);
    let top_radius = card_radius_dip(panel_radius_dip).min(w * 0.5).min(h * 0.5).max(0.0);
    let bottom_inset = panel_h - card.bottom;
    let r_nat = card_bottom_radius_dip(panel_radius_dip);
    // 与旧 D2D rounded rect 相同的夹取：角不超出卡宽/卡高的一半；下角切点不与上角弧相交。
    // 底边两切点 (R_span, …) 与 (card.left+card.right−R_span, …) 不相交 → r ≤ 卡宽/2。
    let r_max_x = ((card.left + card.right) * 0.5 - K_CARD_INSET_DIP).max(0.0);
    let r_max_y = (h - top_radius).max(0.0);
    let r = r_nat.min(r_max_x).min(r_max_y).max(0.0);
    let r_span = r + K_CARD_INSET_DIP;
    // 正常展开左右 inset 都是 20；snap 到 device px 后允许 ≤1 DIP 的合成误差（如 627×261@1.5）。
    let symmetric = (panel_w - card.left - card.right).abs() <= 1.0;
    // 正常展开：card.bottom 按 device px 对齐后与 panel_h−20 最多差半个 device px
    // （非对齐的合成尺寸，如 627×261@1.5：card.bottom=241.333、panel_h=261 → inset 19.667）。
    // 此时仍走 offset 曲线，只把 y 夹到 card.bottom（不越过卡片底边）；h<131 的真退化才回退圆角。
    let normal = bottom_inset >= K_CARD_INSET_DIP - 0.75
        && bottom_inset <= K_CARD_INSET_DIP + 0.05
        && symmetric
        && r > 0.05
        && r_span > card.left + 0.01;
    if normal {
        let raw = bottom_corner_offset_points(
            r_span,
            K_CARD_INSET_DIP,
            crate::params::K_SQUIRCLE,
            steps,
        );
        let bl: Vec<(f32, f32)> = raw
            .iter()
            .map(|&(xp, yb)| (xp.max(card.left), (panel_h - yb).min(card.bottom)))
            .collect();
        // 右下 = 左下关于**卡片中线**镜像（正常面板卡中线 = 面板中线；合成非对称时也贴住 card.right）。
        let mirror_x = card.left + card.right;
        let br: Vec<(f32, f32)> = bl.iter().map(|&(x, y)| (mirror_x - x, y)).collect();
        CardOutline {
            rect: card,
            top_radius,
            bottom_radius: r,
            offset_corner: true,
            bottom_left: bl,
            bottom_right: br,
        }
    } else {
        // 退化兜底：旧圆形下角（左侧切点 → 底切点；右侧镜像用 card.right 直接算，兼容不对称）。
        let rc = card_radius_dip(panel_radius_dip).min(r_max_x).min(r_max_y).max(0.0);
        let mut bl = Vec::with_capacity(steps + 1);
        let mut br = Vec::with_capacity(steps + 1);
        for i in 0..=steps {
            let a = (i as f32 / steps as f32) * std::f32::consts::FRAC_PI_2;
            let (ca, sa) = (a.cos(), a.sin());
            bl.push((card.left + rc - rc * ca, card.bottom - rc + rc * sa));
            br.push((card.right - rc + rc * ca, card.bottom - rc + rc * sa));
        }
        CardOutline {
            rect: card,
            top_radius,
            bottom_radius: rc,
            offset_corner: false,
            bottom_left: bl,
            bottom_right: br,
        }
    }
}

/// 整卡闭合轮廓折线（面板 DIP，y 向下；顺时针；首尾点重合）——单测/几何核对用。
///
/// 上角圆弧按 `arc_steps` 采样（仅测试用；D2D 实际路径上角用 AddArc 精确画，保证像素不变）。
#[cfg_attr(not(test), allow(dead_code))]
pub fn card_outline_points(
    card: Rect,
    panel_w: f32,
    panel_h: f32,
    panel_radius_dip: f32,
    arc_steps: usize,
) -> Vec<(f32, f32)> {
    let o = card_outline(card, panel_w, panel_h, panel_radius_dip, K_CARD_BOTTOM_STEPS);
    let r = o.top_radius;
    let arc_steps = arc_steps.max(2);
    let mut pts: Vec<(f32, f32)> = Vec::new();
    pts.push((card.left + r, card.top));
    pts.push((card.right - r, card.top));
    for i in 1..=arc_steps {
        let a = -std::f32::consts::FRAC_PI_2
            + (i as f32 / arc_steps as f32) * std::f32::consts::FRAC_PI_2;
        pts.push((card.right - r + r * a.cos(), card.top + r + r * a.sin()));
    }
    pts.push(o.bottom_right[0]);
    for p in o.bottom_right.iter().skip(1) {
        pts.push(*p);
    }
    if let Some(last) = o.bottom_left.last() {
        pts.push(*last);
    }
    for p in o.bottom_left.iter().rev().skip(1) {
        pts.push(*p);
    }
    for i in 1..=arc_steps {
        let a = std::f32::consts::PI
            + (i as f32 / arc_steps as f32) * std::f32::consts::FRAC_PI_2;
        pts.push((card.left + r + r * a.cos(), card.top + r + r * a.sin()));
    }
    pts
}

// ---------------------------------------------------------------- 布局结构

/// 顶部功能区布局（DIP）：左 = 动态功能槽（`0..tab_count` 为可见真实 tab，`has_more` 时末尾「…」占 1 槽），
/// 右 = 复位 + 设置。
#[derive(Clone, Debug, PartialEq)]
pub struct FunctionBarLayout {
    /// 功能区整体矩形。
    pub bar: Rect,
    /// 真实 tab 的矩形：只填 `0..tab_count`（可见真实 tab）；其余为 `Rect::default()`。
    /// v0.22 起它**不含**「…」槽（「…」单独在 [`Self::more`]）。
    pub tabs: [Rect; K_TAB_SLOTS],
    /// 可见真实 tab 数（`= visible_real`；渲染/命中真实 tab 按它截断）。
    /// 溢出时 `= capacity - 1`；不溢出时 `= total_tabs`。
    pub tab_count: usize,
    /// 实际占用的槽位数（`= tab_count + has_more`）：容量公式按它校验可用宽度。
    pub slot_count: usize,
    /// v0.22：总 tab 数（内置 + 启用插件；由 main 传入；`tab_count < total_tabs` 时有被隐藏的 tab）。
    pub total_tabs: usize,
    /// v0.22：`total_tabs > capacity` → 末尾用「…」占 1 槽（`tab_count = capacity - 1`）。
    pub has_more: bool,
    /// v0.22：「…」槽矩形（`has_more` 时 = `left_inset + tab_count*pitch`，32×32、与 tab 同 top；
    /// 否则 `Rect::default()`）。
    pub more: Rect,
    /// v0.5.10 左侧功能槽的横向安全内距（= max(原 16, 圆角内缩 + gap)）。
    pub left_inset: f32,
    /// v0.5.10 右侧动作键的横向安全内距（同上）。
    pub right_inset: f32,
    /// 名义槽间距（v0.22 起恒为 [`K_TAB_GAP`]=10 DIP，**不再缩到 6**）。
    /// 仅在极端放不下（`overflow=true`）时内部 `pitch` 压缩，字段仍报 10。
    pub tab_gap: f32,
    /// 容量内槽 + 动作键在可用宽度内放不下（仅极端窄高；布局用压缩 pitch 兜底，日志提示）。
    pub overflow: bool,
    pub btn_reset: Rect,
    pub btn_settings: Rect,
}

/// 一帧的面板布局（DIP；已按当前 DPI 对齐到 device px）。
#[derive(Clone, Debug, PartialEq)]
pub struct PanelLayout {
    /// 顶部功能区（tab / 复位 / 设置）。
    pub bar: FunctionBarLayout,
    /// 内容卡（媒体页 / 消息页 / 待办页共用同一张卡片）。
    pub card: CardLayout,
}

/// 内容卡布局（DIP）。
///
/// `title/artist/lyrics/progress` 是文字/歌词框/进度块的布局框；
/// `btn_*` 是**视觉**矩形（36/32 DIP），命中区由 [`hit`] 再外扩 [`K_BTN_HIT_PAD`]。
#[derive(Clone, Debug, PartialEq)]
pub struct CardLayout {
    /// 紧凑档（面板太小，见模块文档）。
    pub compact: bool,
    /// 卡片整体矩形（画圆角底/描边/磨砂背板用）。
    pub card: Rect,
    pub cover: Rect,
    /// 标题（13.5pt bold 单行，右侧列顶部）。
    pub title: Rect,
    /// 艺术家（10.5pt 单行）。
    pub artist: Rect,
    /// 大圆角歌词框（浅描边、无填充）。
    pub lyrics: Rect,
    /// 歌词行高（DIP）。
    pub lyrics_line_h: f32,
    /// 歌词框内可见行数（1..=[`K_LYRIC_MAX_LINES`]）。
    pub lyrics_visible: usize,
    /// 进度轨道（圆角 4 DIP 高的整条，跨卡片内宽）。
    pub progress: Rect,
    pub btn_prev: Rect,
    pub btn_play: Rect,
    pub btn_next: Rect,
    /// 喇叭/静音图标（右侧音量组；视觉 18/14 DIP，命中区由 [`hit`] 再外扩 [`K_VOL_HIT_PAD`]）。
    pub btn_mute: Rect,
    /// 应用音量滑轨（右侧音量组；knob 半径见 [`volume_knob_radius`]，命中区见 [`volume_hit_rect`]）。
    pub volume_track: Rect,
    /// 卡片内 Toast 的位置（复位确认 / 已恢复 / seek 提示共用）。
    pub toast: Rect,
}

/// 可点击的卡片元素。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardHit {
    Prev,
    PlayPause,
    Next,
    /// 进度条（按下进入拖动态，松手 seek；见 `main.rs::on_lbutton_down`）。
    Progress,
    /// 应用音量滑轨（按下进入音量拖动态；拖动即提交，松手结束）。
    Volume,
    /// 喇叭/静音图标（单击 toggle 静音）。
    Mute,
}

impl CardHit {
    pub fn as_str(self) -> &'static str {
        match self {
            CardHit::Prev => "prev",
            CardHit::PlayPause => "play",
            CardHit::Next => "next",
            CardHit::Progress => "progress",
            CardHit::Volume => "volume",
            CardHit::Mute => "mute",
        }
    }
}

/// 对齐到 device px：保证 D2D（DPI=96*scale）绘制时矩形边界落在整像素上，不出现半像素糊边。
fn snap(v: f32, scale: f32) -> f32 {
    if scale > 0.01 {
        (v * scale).round() / scale
    } else {
        v
    }
}

fn rect_snap(r: Rect, scale: f32) -> Rect {
    Rect::new(snap(r.left, scale), snap(r.top, scale), snap(r.right, scale), snap(r.bottom, scale))
}

/// 歌词框内可见行数（按框高/行高算，夹到 1..=[`K_LYRIC_MAX_LINES`]）。
pub fn lyric_visible_lines(box_h: f32, line_h: f32, pad: f32) -> usize {
    if line_h <= 0.5 {
        return 1;
    }
    let n = ((box_h - 2.0 * pad) / line_h).floor();
    (n.max(1.0) as usize).clamp(1, K_LYRIC_MAX_LINES)
}

// ---------------------------------------------------------------- v0.5.9 自适应展开高度
//
// 语义（用户口径）：展开高 `expanded_h` 是**下限**；当前 tab 的内容需要更高时才加长，
// 内容不足时留空、绝不缩小。公式全部由现有布局常量反推，保证「按 required 高度渲染时
// 恰好显示 rows_shown / lines_shown」，且默认设置下 required 不超过 320 → 面板尺寸与 v0.5.8 一致。

/// 展开面板高度的设置滑块下限（DIP），与 `settings.rs` 的 `expanded_h.clamp(160, 520)` 一致。
pub const K_PANEL_MIN_H: f32 = 160.0;
/// 展开面板高度的设置滑块上限（DIP）。
pub const K_PANEL_MAX_H: f32 = 520.0;

/// 媒体页显示 `lines_shown` 行歌词所需的展开面板高度（DIP）；`0` → 0（用 `expanded_h` 兜底）。
///
/// 由 [`layout_standard`] 的固定结构反推：
/// 面板高 = 顶栏/底留白（[`K_CONTENT_TOP`]+[`K_CONTENT_BOTTOM_PAD`]）
///        + 卡片固定结构（内距/标题/艺术家/间隔，见下方 `fixed`）
///        + 歌词框高（`lines_shown × K_LYRIC_LINE_H + 2×K_LYRIC_PAD`）。
/// 同时不低于标准档最小卡片高度（[`K_STANDARD_MIN_CARD_H`]），否则会切紧凑档、行高变化。
pub fn required_height_media(_panel_w: f32, lines_shown: usize, _scale: f32) -> f32 {
    if lines_shown == 0 {
        return 0.0;
    }
    // 面板顶栏 + 底部留白 + 卡片内距（上）+ 标题 + 艺术家 + 艺术家→歌词间距
    let top_fixed = K_CONTENT_TOP
        + K_CARD_PAD
        + K_TITLE_H
        + K_ARTIST_H
        + K_LYRICS_GAP;
    // 歌词底部 → 面板底部：歌词↔进度间距 + 进度条 + 进度↔控制行间距 + 控制行高 + 控制行下留白 + 面板底留白
    let bottom_fixed = K_LYRICS_PROGRESS_GAP
        + K_PROGRESS_H
        + K_PROGRESS_GAP
        + K_BTN_PLAY_STANDARD
        + K_CONTROLS_BOTTOM_PAD
        + K_CONTENT_BOTTOM_PAD;
    let lyrics_h = lines_shown as f32 * K_LYRIC_LINE_H + 2.0 * K_LYRIC_PAD;
    let structural_min = K_CONTENT_TOP + K_STANDARD_MIN_CARD_H + K_CONTENT_BOTTOM_PAD;
    (top_fixed + lyrics_h + bottom_fixed).max(structural_min)
}

/// 消息列表显示 `rows_shown` 行所需的展开面板高度（DIP）；`0` → 0（用 `expanded_h` 兜底）。
///
/// 由 [`layout_list_page`] 的标准档结构反推：
/// 面板高 = 顶栏/底留白 + 卡片内距 + 标题 + 间距 + `rows_shown × K_LIST_ROW_H`
///        + 间距 + 「＋ 添加」按钮区（消息页不画但布局预留，两页行高一致）+ 卡片内距。
/// 同时不低于 [`K_LIST_COMPACT_CARD_H`] 对应的面板高，否则会切紧凑档（标题隐藏、行高 44）。
pub fn required_height_list(_panel_w: f32, rows_shown: usize, _scale: f32) -> f32 {
    if rows_shown == 0 {
        return 0.0;
    }
    let fixed = K_CONTENT_TOP
        + K_CONTENT_BOTTOM_PAD
        + K_LIST_PAD_Y
        + K_LIST_TITLE_H
        + K_LIST_GAP
        + K_LIST_GAP
        + K_LIST_ADD_H
        + K_LIST_PAD_Y;
    let structural_min = K_CONTENT_TOP + K_LIST_COMPACT_CARD_H + K_CONTENT_BOTTOM_PAD;
    (fixed + rows_shown as f32 * K_LIST_ROW_H).max(structural_min)
}

/// 自适应展开高度（DIP）= `clamp(max(设置里的 expanded_h, 内容所需高度), 160, 520)`。
///
/// `required_h = 0`（内容为空）时等于 `base_h`（只做 160..=520 的 clamp），即「内容为 0 不缩小」。
pub fn adaptive_expanded_h(base_h: f32, required_h: f32) -> f32 {
    base_h.max(required_h).clamp(K_PANEL_MIN_H, K_PANEL_MAX_H)
}

/// 按设置把歌词可见行数压到上限（只改 `lyrics_visible`，歌词框几何不变；多余空间留空）。
pub fn cap_lyrics_visible(mut card: CardLayout, max_lines: usize) -> CardLayout {
    card.lyrics_visible = card.lyrics_visible.min(max_lines.max(1));
    card
}

/// 当前面板尺寸下歌词区可显示的行数（与 `text.rs` 绘制时用的同一条布局链：
/// `layout() → cap_lyrics_visible(设置值)`）。
///
/// `main.rs` 的滚动动画要用它算「目标中心行」，必须与渲染侧完全一致（否则动画会多滚/少滚一行）。
pub fn visible_lyric_rows(
    panel_w_dip: f32,
    panel_h_dip: f32,
    scale: f32,
    panel_radius_dip: f32,
    max_lines: usize,
) -> usize {
    let card = layout(panel_w_dip, panel_h_dip, scale, panel_radius_dip).card;
    cap_lyrics_visible(card, max_lines).lyrics_visible.max(1)
}

/// 歌词滚动窗口的**目标中心行**（连续坐标，纯函数）：
/// 让 `active` 尽量居中，首/末行贴边；行数不足一屏时整体居中（不抖动）。
pub fn lyric_target_center_row(n_lines: usize, active: usize, visible: usize) -> f32 {
    let visible = visible.max(1);
    if n_lines == 0 {
        return 0.0;
    }
    let active = active.min(n_lines - 1) as f32;
    let half = (visible - 1) as f32 * 0.5;
    if (n_lines as f32) <= visible as f32 {
        return (n_lines as f32 - 1.0) * 0.5;
    }
    active.clamp(half, (n_lines as f32 - 1.0) - half)
}

// ---------------------------------------------------------------- v0.5.10 圆角自适应
//
// 面板轮廓 = **连续圆角超椭圆**（`params::K_SQUIRCLE` ≈ 3.0314，与 shader `sdSquircle` /
// main 的命中测试是同一个形状），圆角半径随面板高缩放（radius_css = 55 × h/250，再乘设置倍率、
// 夹半高）→ 高度越大，四角"切掉"的水平范围越大，固定在窄 inset 上的顶部功能栏按钮/设置键就会
// 画到面板圆角外的透明区。
//
// 这里按**真实 squircle 轮廓**给出「距某条边 distance 处的水平内缩量」，布局层把控件推进面板内：
// - 默认/收起等半径较小时 `max(原内缩, cut+gap)` 取原值 → 输出与 v0.5.9 逐位一致；
// - 半径大时按曲线内缩，保证控件矩形四角都在面板形状内（单测用 [`panel_contains`] 断言）。
//
// 卡片矩形**不做底部内缩**：卡片自身圆角 = radius − 20、左右内缩 20（与面板侧面同心相切），
// 底边内缩 12 时 8 + (r−20) ≤ r 恒成立，顶角用 squircle SDF 核验也始终在面板内（见单测）。

/// 控件与圆角曲线之间保留的最小视觉间隙（DIP）。
pub const K_CORNER_GAP_DIP: f32 = 6.0;

/// 面板轮廓（超椭圆指数 `n`）在「距该边 distance」处的水平内缩量（DIP）。
///
/// 局部坐标：角心 (radius, radius)，轮廓 `|u/r|^n + |v/r|^n = 1`（u = r − x，v = r − distance）。
/// - `n = 2` 退化为圆弧公式 `r − √(r² − (r−d)²)`（单测对照固件）；
/// - 面板真实轮廓 `n = params::K_SQUIRCLE`（≈3.03，比圆弧更"满"，内缩更小、观感更准）。
fn corner_cut_with(radius: f32, distance: f32, n: f32) -> f32 {
    let r = radius.max(0.0);
    if r <= 0.001 {
        return 0.0;
    }
    let d = distance.clamp(0.0, r);
    let n = n.max(0.01);
    let ratio = (r - d) / r;
    let u = r * (1.0 - ratio.powf(n)).max(0.0).powf(1.0 / n);
    (r - u).clamp(0.0, r)
}

/// 上边缘距边 `y_from_top` 处、面板圆角造成的水平内缩量（真实 squircle 轮廓）。
pub fn corner_cut_x(radius: f32, y_from_top: f32) -> f32 {
    corner_cut_with(radius, y_from_top, crate::params::K_SQUIRCLE)
}

/// 下边缘距边 `y_from_bottom` 处的水平内缩量（与上边缘对称）。
pub fn corner_cut_bottom(radius: f32, y_from_bottom: f32) -> f32 {
    corner_cut_with(radius, y_from_bottom, crate::params::K_SQUIRCLE)
}

/// 某横向带（距上边缘 `band_top`）需要的横向内距 = `max(base_inset, corner_cut_x + gap)`。
pub fn control_inset_x(radius: f32, band_top: f32, base_inset: f32, gap: f32) -> f32 {
    base_inset.max(corner_cut_x(radius, band_top) + gap)
}

/// 点是否在面板（连续圆角超椭圆）内。与 shader `sdSquircle` / main 命中测试同一形状，
/// 用于单测断言控件矩形四角不越界（v0.5.10 圆角自适应验收）。
#[cfg_attr(not(test), allow(dead_code))] // 生产路径由 main 的命中测试做形状判定；这里只给几何单测用
pub fn panel_contains(panel_w: f32, panel_h: f32, radius: f32, x: f32, y: f32) -> bool {
    let hsx = panel_w.max(1.0) * 0.5;
    let hsy = panel_h.max(1.0) * 0.5;
    let r = radius.max(0.0).min(hsx.min(hsy));
    let qx = (x - hsx).abs() - (hsx - r);
    let qy = (y - hsy).abs() - (hsy - r);
    let n = crate::params::K_SQUIRCLE;
    let d = if qx <= 0.0 && qy <= 0.0 {
        qx.max(qy) - r
    } else if qx <= 0.0 {
        qy - r
    } else if qy <= 0.0 {
        qx - r
    } else {
        (qx.abs().powf(n) + qy.abs().powf(n)).powf(1.0 / n) - r
    };
    d <= 0.0
}

/// 一帧面板的圆角几何（布局函数共用；radius 已夹到半高以内与 shader 一致）。
#[derive(Clone, Copy, Debug)]
struct CornerFit {
    panel_w: f32,
    panel_h: f32,
    radius: f32,
}

impl CornerFit {
    fn new(panel_w: f32, panel_h: f32, panel_radius_dip: f32) -> CornerFit {
        let w = panel_w.max(1.0);
        let h = panel_h.max(1.0);
        CornerFit {
            panel_w: w,
            panel_h: h,
            radius: panel_radius_dip.max(0.0).min(w.min(h) * 0.5),
        }
    }

    /// 底边某矩形（按 `rect.bottom` 距面板底的距离）需要的左右安全界。
    fn bottom_limits(&self, rect_bottom: f32, gap: f32) -> (f32, f32) {
        let inset = corner_cut_bottom(self.radius, self.panel_h - rect_bottom) + gap;
        (inset, self.panel_w - inset)
    }
}

/// 功能槽组与右侧动作键组之间的最小间距（v0.5.10）。
const K_BAR_GROUP_GAP: f32 = 8.0;
/// v0.22：动态容量公式的可用宽度占比（其余留给右侧动作键/呼吸空间）。
const K_TAB_CAPACITY_RATIO: f32 = 0.62;
/// v0.22：容量收敛的允许超出量（DIP）。
const K_TAB_CAPACITY_SLACK: f32 = 3.0;

/// 一维槽列所需宽度（`slots` 个 32 DIP 槽 + `gap` 间距）。
fn bar_needed(slots: usize, gap: f32) -> f32 {
    if slots == 0 {
        0.0
    } else {
        slots as f32 * K_TAB_SIZE + (slots - 1) as f32 * gap
    }
}

/// v0.22：动态 tab 容量（可占的总槽数，含溢出时的「…」）。
///
/// `usable = avail × 0.62`；`capacity = round((usable + gap) / pitch)`（`pitch = 32 + 10`），
/// 再 `while needed(capacity) > usable + 3.0 { capacity -= 1 }`；最后夹到 `1..=K_TAB_SLOTS`。
/// 实测（radius=40、h≈260）：627→8、400→4、700→9、800→10。
fn tab_capacity(avail: f32) -> usize {
    let usable = avail.max(0.0) * K_TAB_CAPACITY_RATIO;
    let pitch = K_TAB_SIZE + K_TAB_GAP;
    let mut cap = ((usable + K_TAB_GAP) / pitch).round() as i64;
    while cap > 1 && bar_needed(cap as usize, K_TAB_GAP) > usable + K_TAB_CAPACITY_SLACK {
        cap -= 1;
    }
    (cap.max(1) as usize).min(K_TAB_SLOTS)
}

/// 顶部功能区布局（v0.22：按 `total_tabs` 动态布局 + 容量公式 + 溢出「…」占 1 槽；间距恒 10）。
///
/// - 不溢出（`total_tabs <= capacity`）：全部为真实 tab，`tab_count = slot_count = total_tabs`；
/// - 溢出（`total_tabs > capacity`）：`tab_count = capacity - 1`，末尾「…」占 1 槽，
///   `slot_count = capacity`，`has_more = true`，`more = left_inset + tab_count * pitch`；
/// - 可见真实 tab 的 rect 写进 `tabs[0..tab_count]`，其余 `Rect::default()`（「…」不在 `tabs` 里）；
/// - 容量公式用 `avail`（`left_inset → reset_left − 8` 口径）；只有极端窄高（容量触底仍放不下）
///   才走 `overflow` + pitch 压缩兜底，`tab_gap` 字段始终报 10。
fn layout_function_bar(
    panel_w: f32,
    scale: f32,
    fit: CornerFit,
    total_tabs: usize,
) -> FunctionBarLayout {
    let bar = rect_snap(Rect::new(0.0, 0.0, panel_w.max(1.0), K_FUNC_BAR_H), scale);
    let tab_top = (K_FUNC_BAR_H - K_TAB_SIZE) * 0.5;
    let action_top = (K_FUNC_BAR_H - K_ACTION_SIZE) * 0.5;
    // 功能槽顶边在 y=6、动作键顶边在 y=8：左右都按上圆角在该高度的内缩量推进面板内。
    let left_inset = control_inset_x(fit.radius, tab_top, K_FUNC_PAD_X, K_CORNER_GAP_DIP);
    let right_inset = control_inset_x(fit.radius, action_top, K_FUNC_PAD_X, K_CORNER_GAP_DIP);
    // 右侧动作键组贴右侧安全界。
    let settings_left = (panel_w - right_inset - K_ACTION_SIZE).max(K_TAB_SIZE);
    let btn_settings = rect_snap(
        Rect::new(
            settings_left,
            action_top,
            settings_left + K_ACTION_SIZE,
            action_top + K_ACTION_SIZE,
        ),
        scale,
    );
    let reset_left = settings_left - K_ACTION_GAP - K_ACTION_SIZE;
    let btn_reset = rect_snap(
        Rect::new(
            reset_left,
            action_top,
            reset_left + K_ACTION_SIZE,
            action_top + K_ACTION_SIZE,
        ),
        scale,
    );
    // 功能槽可用横向范围：左 = 左安全内距；右 = min(上圆角右安全界, 复位键左侧 − 组间距)。
    let right_tab_inset = control_inset_x(fit.radius, tab_top, K_FUNC_PAD_X, K_CORNER_GAP_DIP);
    let tabs_right_limit = (panel_w - right_tab_inset)
        .min(reset_left - K_BAR_GROUP_GAP)
        .max(left_inset);
    let avail = (tabs_right_limit - left_inset).max(0.0);
    let active = total_tabs;
    let capacity = tab_capacity(avail);
    // 溢出：total > capacity → 末尾「…」占 1 槽，真实 tab 只显示 capacity-1 个；否则全部显示。
    let has_more = active > capacity;
    let visible_real = if has_more { capacity - 1 } else { active.min(K_TAB_SLOTS) };
    let tab_count = visible_real;
    let slot_count = visible_real + usize::from(has_more);
    let tab_gap = K_TAB_GAP;
    let overflow = bar_needed(slot_count, tab_gap) > avail;
    // 极端窄高：容量触底仍放不下 → pitch 在可用宽度内压缩（不与右侧动作键组重叠）；
    // 正常容量由公式保证已放进 avail，pitch = 32 + 10（间距恒 10）。
    let pitch = if overflow && slot_count > 1 {
        ((avail - K_TAB_SIZE) / (slot_count - 1) as f32)
            .clamp(0.0, K_TAB_SIZE + K_TAB_GAP)
    } else {
        K_TAB_SIZE + tab_gap
    };
    let mut tabs = [Rect::default(); K_TAB_SLOTS];
    for (i, slot) in tabs.iter_mut().enumerate().take(visible_real.min(K_TAB_SLOTS)) {
        let left = left_inset + i as f32 * pitch;
        *slot = rect_snap(
            Rect::new(left, tab_top, left + K_TAB_SIZE, tab_top + K_TAB_SIZE),
            scale,
        );
    }
    let more = if has_more {
        let left = left_inset + visible_real as f32 * pitch;
        rect_snap(
            Rect::new(left, tab_top, left + K_TAB_SIZE, tab_top + K_TAB_SIZE),
            scale,
        )
    } else {
        Rect::default()
    };
    FunctionBarLayout {
        bar,
        tabs,
        tab_count,
        slot_count,
        total_tabs: active,
        has_more,
        more,
        left_inset,
        right_inset,
        tab_gap,
        overflow,
        btn_reset,
        btn_settings,
    }
}

/// 内容卡矩形：`x 20 .. w−20`、`y 52 .. h−12`（太小的面板兜底保证有正面积）。
///
/// v0.5.10：若面板上圆角在卡片顶边高度已有内缩（`cut > 20`，仅极端参数可能出现），
/// 左右再让到圆角曲线内；当前支持的高度范围（160~520）该值恒 < 20 → 卡片矩形与 v0.5.9 完全一致。
fn content_card_rect(panel_w: f32, panel_h: f32, fit: CornerFit) -> Rect {
    let inset = K_CONTENT_INSET_X.max(corner_cut_x(fit.radius, K_CONTENT_TOP));
    let left = inset;
    let right = (panel_w - inset).max(left + 120.0);
    let top = K_CONTENT_TOP;
    let bottom = (panel_h - K_CONTENT_BOTTOM_PAD).max(top + 60.0);
    Rect::new(left, top, right, bottom)
}

fn toast_rect(card: Rect, progress_top: f32, scale: f32) -> Rect {
    let h = K_TOAST_H.min((progress_top - card.top - 8.0).max(18.0));
    let w = (card.width() * 0.6).min(K_TOAST_MAX_W).max(120.0);
    let cx = card.center_x();
    let cy = (card.top + progress_top) * 0.5;
    rect_snap(Rect::new(cx - w * 0.5, cy - h * 0.5, cx + w * 0.5, cy + h * 0.5), scale)
}

/// 计算一帧的面板布局（v0.22：动态 tab 数，main 调用）。
///
/// - `panel_w` / `panel_h`：**DIP** 面板尺寸（device px / scale，与 text.rs 的 D2D 坐标系一致）；
/// - `scale`：DPI 缩放（1.0 / 1.25 / 1.5 / 2.0…），只用于把矩形对齐到 device px；
/// - `panel_radius_dip`：面板玻璃圆角（DIP，**与渲染同源**：`make_expanded_for(h).radius / scale`，
///   已含设置倍率与半高夹）；v0.5.10 起顶部功能栏/底部控制行按它做圆角自适应内缩；
/// - `total_tabs`：全部 tab 数（4 内置 + 启用插件数；0 个插件时传 4）。溢出时末尾「…」占 1 槽；
/// - 返回的矩形全部是 DIP，device 坐标 = `rect * scale`（整数）。
///
/// 卡高 < [`K_STANDARD_MIN_CARD_H`]（150 DIP）自动切紧凑档；再小也不会让元素互相重叠（单测覆盖）。
pub fn layout_tabs(
    panel_w: f32,
    panel_h: f32,
    scale: f32,
    panel_radius_dip: f32,
    total_tabs: usize,
) -> PanelLayout {
    let fit = CornerFit::new(panel_w, panel_h, panel_radius_dip);
    let bar = layout_function_bar(panel_w, scale, fit, total_tabs);
    let card_rect = content_card_rect(panel_w, panel_h, fit);
    let card = if card_rect.height() < K_STANDARD_MIN_CARD_H {
        layout_compact(card_rect, scale, fit)
    } else {
        layout_standard(card_rect, scale, fit)
    };
    PanelLayout { bar, card }
}

/// 兼容包装：v0.22 起按 [`K_BUILTIN_TABS`]（4 个内置 tab）布局（旧测试/旧调用用）；
/// 动态 tab（含插件）请用 [`layout_tabs`]。
pub fn layout(panel_w: f32, panel_h: f32, scale: f32, panel_radius_dip: f32) -> PanelLayout {
    layout_tabs(panel_w, panel_h, scale, panel_radius_dip, K_BUILTIN_TABS)
}

/// 控制行几何（下锚；未 `rect_snap`）：左 = `⏮ ▶/⏸ ⏭`（左对齐），右 = 喇叭图标 + 应用音量滑轨。
///
/// 返回 `(prev, play, next, mute, volume_track)`：
/// - 按钮从 `card.left + 左内距` 开始向右排（不再居中）；
/// - 滑轨贴右内距，宽度 = `max(卡宽 × 比例, 90)`，并夹到「不与 ⏭ 相碰」的可用宽度（至少留 12 DIP）；
/// - 喇叭图标在滑轨左侧，间距 `K_VOL_ICON_GAP*`；三者垂直居中于控制行。
fn layout_ctrl_row(card: Rect, compact: bool, fit: CornerFit) -> (Rect, Rect, Rect, Rect, Rect) {
    let (play_h, side_h, gap, left_pad, right_pad, icon, icon_gap, track_h, ratio) = if compact {
        (
            K_BTN_PLAY_COMPACT,
            K_BTN_SIDE_COMPACT,
            K_BTN_GAP_COMPACT,
            K_CTRL_LEFT_PAD_COMPACT,
            K_VOL_RIGHT_PAD_COMPACT,
            K_VOL_ICON_COMPACT,
            K_VOL_ICON_GAP_COMPACT,
            K_VOL_TRACK_H_COMPACT,
            K_VOL_TRACK_W_RATIO_COMPACT,
        )
    } else {
        (
            K_BTN_PLAY_STANDARD,
            K_BTN_SIDE_STANDARD,
            K_BTN_GAP_STANDARD,
            K_CTRL_LEFT_PAD,
            K_VOL_RIGHT_PAD,
            K_VOL_ICON,
            K_VOL_ICON_GAP,
            K_VOL_TRACK_H,
            K_VOL_TRACK_W_RATIO,
        )
    };
    let bottom_pad = if compact {
        K_CONTROLS_BOTTOM_PAD_COMPACT
    } else {
        K_CONTROLS_BOTTOM_PAD
    };
    let cy = card.bottom - bottom_pad - play_h * 0.5;
    // v0.5.10：底部圆角在该行高度处的左右安全界（行内最靠下的矩形是播放/侧键，取它作基准）。
    // 半径不够时 bl/br 会比卡内距更靠外 → 下面的 max/min 取原值，输出与 v0.5.9 完全一致。
    let row_bottom = cy + play_h * 0.5; // = card.bottom − bottom_pad
    let (bl, br) = fit.bottom_limits(row_bottom, K_CORNER_GAP_DIP);
    // 左：prev < play < next（左对齐，按钮之间等距）。
    let prev_left = (card.left + left_pad).max(bl);
    let prev = Rect::new(prev_left, cy - side_h * 0.5, prev_left + side_h, cy + side_h * 0.5);
    let play_left = prev.right + gap;
    let play = Rect::new(play_left, cy - play_h * 0.5, play_left + play_h, cy + play_h * 0.5);
    let next_left = play.right + gap;
    let next = Rect::new(next_left, cy - side_h * 0.5, next_left + side_h, cy + side_h * 0.5);
    // 右：滑轨贴右内距；喇叭图标在滑轨左侧。
    let track_right = (card.right - right_pad).min(br);
    let available = (track_right - icon_gap - icon - 12.0) - next.right;
    // v0.6.2：滑轨缩短到旧有效宽的 4/5；右端（track_right）不动，左端右移 20%。
    // v0.6.4：喇叭图标随新滑轨左端一起右移（图标↔滑轨间距保持 K_VOL_ICON_GAP 不变）。
    let (_old_w, track_w) = volume_track_widths(card.width(), ratio, available);
    let track = Rect::new(
        track_right - track_w,
        cy - track_h * 0.5,
        track_right,
        cy + track_h * 0.5,
    );
    let icon_left = track.left - icon_gap - icon;
    let mute = Rect::new(icon_left, cy - icon * 0.5, icon_left + icon, cy + icon * 0.5);
    (prev, play, next, mute, track)
}

/// 进度条在底部圆角处的横向守卫（半径小时 max/min 取原值 → 与 v0.5.9 逐位一致）。
fn clamp_progress_bottom(fit: CornerFit, progress: Rect, min_left: f32, max_right: f32) -> Rect {
    let (bl, br) = fit.bottom_limits(progress.bottom, K_CORNER_GAP_DIP);
    Rect::new(
        progress.left.max(min_left.max(bl)),
        progress.top,
        progress.right.min(max_right.min(br)),
        progress.bottom,
    )
}

/// 标准档：封面左上对齐；右列 = 标题/艺术家/歌词框；底部 = 进度条 + 控制行（左按钮 / 右音量组）。
fn layout_standard(card: Rect, scale: f32, fit: CornerFit) -> CardLayout {
    let pad = K_CARD_PAD;
    // 控制按钮行（底部锚定）→ 进度条 → 歌词框（自下而上排，保证任何高度都不重叠）。
    let play_h = K_BTN_PLAY_STANDARD;
    let controls_cy = card.bottom - K_CONTROLS_BOTTOM_PAD - play_h * 0.5;
    let progress_bottom = controls_cy - play_h * 0.5 - K_PROGRESS_GAP;
    let progress_top = progress_bottom - K_PROGRESS_H;
    // 封面左上对齐，边长受「进度条上方可用高度」约束（矮面板也不会压到进度条）。
    let cover_top = card.top + pad;
    let cover_max = (progress_top - K_LYRICS_PROGRESS_GAP - cover_top).max(K_COVER_MIN);
    let side = (card.height() * K_COVER_H_RATIO)
        .min(K_COVER_STANDARD_MAX)
        .min(cover_max)
        .clamp(K_COVER_MIN, K_COVER_STANDARD_MAX);
    let cover = Rect::new(card.left + pad, cover_top, card.left + pad + side, cover_top + side);
    // 右列：标题 / 艺术家 / 歌词框。
    let x0 = cover.right + K_COL_GAP;
    let x1 = card.right - pad;
    let title = Rect::new(x0, cover_top, x1, cover_top + K_TITLE_H);
    let artist = Rect::new(x0, title.bottom, x1, title.bottom + K_ARTIST_H);
    let lyrics_top = artist.bottom + K_LYRICS_GAP;
    let lyrics_bottom = (progress_top - K_LYRICS_PROGRESS_GAP).max(lyrics_top + 10.0);
    let lyrics = Rect::new(x0, lyrics_top, x1, lyrics_bottom);
    let lyrics_visible = lyric_visible_lines(lyrics.height(), K_LYRIC_LINE_H, K_LYRIC_PAD);
    // 进度条：跨卡片内宽（含封面下方）；v0.5.10 按底部圆角做横向守卫（半径小时原值不变）。
    let progress = clamp_progress_bottom(
        fit,
        Rect::new(card.left + pad, progress_top, card.right - pad, progress_bottom),
        card.left + pad,
        card.right - pad,
    );
    // 控制行：左 = ⏮ ▶ ⏭（左对齐），右 = 喇叭 + 应用音量滑轨。
    let (btn_prev, btn_play, btn_next, btn_mute, volume_track) = layout_ctrl_row(card, false, fit);
    CardLayout {
        compact: false,
        card: rect_snap(card, scale),
        cover: rect_snap(cover, scale),
        title: rect_snap(title, scale),
        artist: rect_snap(artist, scale),
        lyrics: rect_snap(lyrics, scale),
        lyrics_line_h: K_LYRIC_LINE_H,
        lyrics_visible,
        progress: rect_snap(progress, scale),
        btn_prev: rect_snap(btn_prev, scale),
        btn_play: rect_snap(btn_play, scale),
        btn_next: rect_snap(btn_next, scale),
        btn_mute: rect_snap(btn_mute, scale),
        volume_track: rect_snap(volume_track, scale),
        toast: toast_rect(card, progress_top, scale),
    }
}

/// 紧凑档：封面缩小、行高压缩；歌词框只剩 1~3 行；按钮更小（小面板也不重叠）。
fn layout_compact(card: Rect, scale: f32, fit: CornerFit) -> CardLayout {
    let pad = K_CARD_PAD_COMPACT;
    let play_h = K_BTN_PLAY_COMPACT;
    let controls_cy = card.bottom - K_CONTROLS_BOTTOM_PAD_COMPACT - play_h * 0.5;
    let progress_bottom = controls_cy - play_h * 0.5 - K_PROGRESS_GAP_COMPACT;
    let progress_top = progress_bottom - K_PROGRESS_H_COMPACT;
    let cover_top = card.top + pad;
    let cover_max = (progress_top - 6.0 - cover_top).max(K_COVER_MIN);
    let side = ((card.height() - 2.0 * pad) * K_COVER_COMPACT_H_RATIO)
        .min(K_COVER_COMPACT_MAX)
        .min(cover_max)
        .clamp(K_COVER_MIN, K_COVER_COMPACT_MAX);
    let cover = Rect::new(card.left + pad, cover_top, card.left + pad + side, cover_top + side);
    let x0 = cover.right + K_COL_GAP_COMPACT;
    let x1 = card.right - pad;
    let title = Rect::new(x0, cover_top, x1, cover_top + K_TITLE_H_COMPACT);
    let artist = Rect::new(x0, title.bottom, x1, title.bottom + K_ARTIST_H_COMPACT);
    let lyrics_top = artist.bottom + K_LYRICS_GAP;
    let lyrics_bottom = (progress_top - 4.0).max(lyrics_top + 10.0);
    let lyrics = Rect::new(x0, lyrics_top, x1, lyrics_bottom);
    let lyrics_visible = lyric_visible_lines(lyrics.height(), K_LYRIC_LINE_H_COMPACT, K_LYRIC_PAD_COMPACT);
    let progress = clamp_progress_bottom(
        fit,
        Rect::new(card.left + pad, progress_top, card.right - pad, progress_bottom),
        card.left + pad,
        card.right - pad,
    );
    // 控制行：左 = ⏮ ▶ ⏭（左对齐），右 = 喇叭 + 应用音量滑轨。
    let (btn_prev, btn_play, btn_next, btn_mute, volume_track) = layout_ctrl_row(card, true, fit);
    CardLayout {
        compact: true,
        card: rect_snap(card, scale),
        cover: rect_snap(cover, scale),
        title: rect_snap(title, scale),
        artist: rect_snap(artist, scale),
        lyrics: rect_snap(lyrics, scale),
        lyrics_line_h: K_LYRIC_LINE_H_COMPACT,
        lyrics_visible,
        progress: rect_snap(progress, scale),
        btn_prev: rect_snap(btn_prev, scale),
        btn_play: rect_snap(btn_play, scale),
        btn_next: rect_snap(btn_next, scale),
        btn_mute: rect_snap(btn_mute, scale),
        volume_track: rect_snap(volume_track, scale),
        toast: toast_rect(card, progress_top, scale),
    }
}

/// 顶部功能区命中测试：返回可点目标（只命中可见真实 tab / 「…」/ 复位 / 设置）。
pub fn panel_hit(layout: &PanelLayout, x: f32, y: f32) -> Option<PanelHit> {
    let bar = &layout.bar;
    // 右列动作按钮优先（两者不重叠，顺序只影响日志）。
    if bar.btn_settings.inflate(2.0).contains(x, y) {
        return Some(PanelHit::Settings);
    }
    if bar.btn_reset.inflate(2.0).contains(x, y) {
        return Some(PanelHit::Reset);
    }
    for i in 0..bar.tab_count.min(K_TAB_SLOTS) {
        if bar.tabs[i].inflate(2.0).contains(x, y) {
            return Some(PanelHit::Tab(i));
        }
    }
    if bar.has_more && bar.more.inflate(2.0).contains(x, y) {
        return Some(PanelHit::More);
    }
    None
}

/// 指针命中测试：返回命中的卡片元素（未命中 = None = 卡片背景，不收起、保留拖拽）。
///
/// `x` / `y` 是**面板内 DIP** 坐标（= 光标 device px / scale）。
pub fn hit(layout: &CardLayout, x: f32, y: f32) -> Option<CardHit> {
    let pad = if layout.compact { 3.0 } else { K_BTN_HIT_PAD };
    // 顺序：play 先（中间最大），左右各外扩后不会重叠（间距 10/8 > 2*4 的按钮命中区）。
    if layout.btn_play.inflate(pad).contains(x, y) {
        return Some(CardHit::PlayPause);
    }
    if layout.btn_prev.inflate(pad).contains(x, y) {
        return Some(CardHit::Prev);
    }
    if layout.btn_next.inflate(pad).contains(x, y) {
        return Some(CardHit::Next);
    }
    // 右侧音量组：静音图标优先（命中区小且在滑轨左侧，不与滑轨命中区重叠）。
    if mute_hit_rect(layout).contains(x, y) {
        return Some(CardHit::Mute);
    }
    if volume_hit_rect(layout).contains(x, y) {
        return Some(CardHit::Volume);
    }
    // 进度条：按钮之后（两者矩形不相交），外扩后也不与按钮命中区相交。
    if progress_hit_rect(layout).contains(x, y) {
        return Some(CardHit::Progress);
    }
    None
}

/// 进度条命中矩形（DIP）= 轨道四边外扩 [`K_PROGRESS_HIT_PAD`]。
pub fn progress_hit_rect(layout: &CardLayout) -> Rect {
    layout.progress.inflate(K_PROGRESS_HIT_PAD)
}

/// 进度条 x 坐标（面板 DIP）→ 目标播放位置（ms）。
///
/// 纯函数（单测覆盖）：`x` 夹到轨道左右边界，结果四舍五入并夹到 `0..=duration_ms`；
/// `duration_ms == 0`（直播/无时间轴）或轨道宽度非正 → `0`。
pub fn position_from_x(track: Rect, x: f32, duration_ms: u64) -> u64 {
    if duration_ms == 0 || track.width() <= 0.0 {
        return 0;
    }
    let ratio = ((x - track.left) / track.width()).clamp(0.0, 1.0) as f64;
    let ms = (ratio * duration_ms as f64).round();
    ms.clamp(0.0, duration_ms as f64) as u64
}

/// 进度条已播放部分的矩形（宽度按 position/duration 比例；duration=0 时为空矩形）。
///
/// 绘制路径统一用 [`progress_fill_in`]（拖动中轨道会加粗）；本函数是「按布局取轨道」的便捷包装，
/// 主程序不调用，仅单测/后续调用方使用。
#[cfg_attr(not(test), allow(dead_code))]
pub fn progress_fill(layout: &CardLayout, position_ms: u64, duration_ms: u64) -> Rect {
    progress_fill_in(layout.progress, position_ms, duration_ms)
}

/// 在任意轨道矩形内按比例算已播放填充（拖动中轨道会加粗 → 需要传入加粗后的轨道）。
pub fn progress_fill_in(track: Rect, position_ms: u64, duration_ms: u64) -> Rect {
    if duration_ms == 0 {
        return Rect::new(track.left, track.top, track.left, track.bottom);
    }
    let ratio = (position_ms.min(duration_ms) as f64 / duration_ms as f64) as f32;
    Rect::new(track.left, track.top, track.left + track.width() * ratio, track.bottom)
}

/// 进度块的**局部重绘区域**：2Hz 进度 / 拖动预览只擦画这一块。
///
/// 外扩规则：
/// - 垂直 3 DIP：拖动轨道加粗 1 DIP + 圆点半径 3.5（超出加粗轨道 ≤0.5 DIP）；
/// - 水平 **4 DIP**：拖到 0%/100% 时圆点会超出轨道左右边界 3.5 DIP，不能被裁掉。
///
/// 区域仍在卡片内距以内（左右/上下都不碰描边/歌词框/按钮），不会擦到别的元素（单测断言）。
pub fn progress_region(layout: &CardLayout) -> Rect {
    let p = layout.progress;
    Rect::new(p.left - 4.0, p.top - 3.0, p.right + 4.0, p.bottom + 3.0)
}

/// v0.6.2：音量滑轨宽度计算（纯函数；布局与单测共用）。
///
/// 返回 `(old_w, new_w)`：
/// - `old_w` = 旧版（v0.6.1）有效宽度 = `min(max(卡宽×ratio, 90), max(available,24)).max(24)`
///   （**右端锚点**按它换算：滑轨右端不动）；
/// - `new_w` = 展示/命中用新宽度 = `clamp(0.8×old_w, 24, old_w)`（只缩不涨、不短于 24）；
/// - v0.6.4：喇叭图标贴**新**滑轨左端，图标↔滑轨间距保持 `K_VOL_ICON_GAP` 不变，
///   图标整体右移 `old_w − new_w`。
pub fn volume_track_widths(card_width: f32, ratio: f32, available: f32) -> (f32, f32) {
    let want = (card_width * ratio).max(K_VOL_TRACK_W_MIN);
    let old_w = want
        .min(available.max(K_VOL_TRACK_W_HARD_MIN))
        .max(K_VOL_TRACK_W_HARD_MIN);
    let new_w = (old_w * K_VOL_TRACK_LEN_SCALE)
        .max(K_VOL_TRACK_W_HARD_MIN)
        .min(old_w);
    (old_w, new_w)
}

// ---------------------------------------------------------------- 应用音量组：命中 / 比例 / 局部重绘

/// 应用音量滑轨命中矩形（DIP）：竖直四边外扩 [`K_VOL_HIT_PAD`]，水平各 1.5（knob 边沿余量）。
///
/// 与三个按钮命中区、进度条命中区**不重叠**（单测在 5 面板 × 3 scale 全矩阵断言）。
pub fn volume_hit_rect(layout: &CardLayout) -> Rect {
    let t = layout.volume_track;
    Rect::new(t.left - 1.5, t.top - K_VOL_HIT_PAD, t.right + 1.5, t.bottom + K_VOL_HIT_PAD)
}

/// 喇叭/静音图标命中矩形（DIP）= 图标四边外扩 [`K_VOL_HIT_PAD`]。
pub fn mute_hit_rect(layout: &CardLayout) -> Rect {
    layout.btn_mute.inflate(K_VOL_HIT_PAD)
}

/// 滑轨 x 坐标（面板 DIP）→ 音量 0..1（纯函数，单测覆盖）。
///
/// `x` 夹到滑轨左右边界；滑轨宽度非正 → `0.0`（不除零、不 panic）。
pub fn volume_from_x(track: Rect, x: f32) -> f32 {
    if track.width() <= 0.0 {
        return 0.0;
    }
    ((x - track.left) / track.width()).clamp(0.0, 1.0)
}

/// 音量已填充部分的矩形：宽度 = 音量（0..1，越界/NaN 按 0） × 滑轨宽度。
pub fn volume_fill_in(track: Rect, volume: f32) -> Rect {
    let v = if volume.is_finite() { volume.clamp(0.0, 1.0) } else { 0.0 };
    Rect::new(track.left, track.top, track.left + track.width() * v, track.bottom)
}

/// knob 中心点：x 随音量（0..1，越界/NaN 按 0），y 恒为滑轨中线。
pub fn volume_knob_center(track: Rect, volume: f32) -> (f32, f32) {
    let v = if volume.is_finite() { volume.clamp(0.0, 1.0) } else { 0.0 };
    (track.left + track.width() * v, track.center_y())
}

/// knob 半径（DIP）：拖动中 +1 DIP 高亮；紧凑档更小。
pub fn volume_knob_radius(compact: bool, dragging: bool) -> f32 {
    match (compact, dragging) {
        (true, true) => K_VOL_KNOB_R_COMPACT + 1.0,
        (true, false) => K_VOL_KNOB_R_COMPACT,
        (false, true) => K_VOL_KNOB_R + 1.0,
        (false, false) => K_VOL_KNOB_R,
    }
}

/// 音量组（喇叭图标 + 滑轨 + knob 最坏外扩）的绘制/重绘范围（DIP）。
///
/// knob 半径按「拖动中」算最坏值；滑轨拖动时上下各加粗 1 DIP 也包含在内。
pub fn volume_region(layout: &CardLayout) -> Rect {
    let t = layout.volume_track;
    let r = volume_knob_radius(layout.compact, true) + 1.0;
    Rect::new(
        (t.left - r).min(layout.btn_mute.left),
        (t.top - r).min(layout.btn_mute.top),
        (t.right + r).max(layout.btn_mute.right),
        (t.bottom + r).max(layout.btn_mute.bottom),
    )
}

/// 卡片**局部重绘区域**（DIP）：覆盖「进度带 + 控制行整条」，不含标题/歌词/Toast/卡片描边。
///
/// 进度块（2Hz/拖动预览）与应用音量（8Hz/拖动）任一变化都只擦画这一块；
/// 该区域与整层重绘使用**同一批** paint 函数，保证像素一致（局部 vs 整层 MAE=0）。
pub fn card_partial_region(layout: &CardLayout) -> Rect {    let pr = progress_region(layout);
    let vr = volume_region(layout);
    let ctrl_top = [
        layout.btn_prev.top,
        layout.btn_play.top,
        layout.btn_next.top,
        layout.btn_mute.top,
    ]
    .into_iter()
    .fold(f32::INFINITY, f32::min)
        - 2.0;
    let ctrl_bottom = [
        layout.btn_prev.bottom,
        layout.btn_play.bottom,
        layout.btn_next.bottom,
        layout.btn_mute.bottom,
        layout.volume_track.bottom,
    ]
    .into_iter()
    .fold(f32::NEG_INFINITY, f32::max)
        + 2.0;
    Rect::new(
        pr.left.min(vr.left).min(layout.card.left + 2.0),
        pr.top.min(vr.top).min(ctrl_top),
        pr.right.max(vr.right).max(layout.card.right - 2.0),
        pr.bottom
            .max(vr.bottom)
            .max(ctrl_bottom)
            .min(layout.card.bottom - 2.0),
    )
}

/// **仅音量组变化**时的窄局部重绘区域（DIP）：只覆盖音量组（喇叭+滑轨+knob），
/// 不碰进度带与左侧按钮 → 拖动音量时重画面积比 [`card_partial_region`] 小 ~7 倍。
///
/// 音频会话音量在拖动态每 30ms 变一次；用这个窄区域可把单次重画成本压到 ~0.1ms 量级。
pub fn volume_paint_region(layout: &CardLayout) -> Rect {
    let vr = volume_region(layout);
    Rect::new(
        (vr.left - 2.0).max(layout.card.left + 2.0),
        (vr.top - 2.0).max(layout.card.top + 2.0),
        // 100% 时 knob 会越过滑轨右端（紧凑档右内距只有 6 DIP）→ 贴到卡片内边但不压描边。
        (vr.right + 2.0).min(layout.card.right - 0.5),
        (vr.bottom + 2.0).min(layout.card.bottom - 2.0),
    )
}

/// **仅歌词块变化**时的局部重绘区域（DIP）：歌词框 + 1.5 DIP 外扩（描边/抗锯齿余量）。
///
/// 布局保证歌词框与上方 artist 行间隔 [`K_LYRICS_GAP`]（4 DIP）、与下方进度条间隔
/// [`K_LYRICS_PROGRESS_GAP`]（8 DIP，紧凑档 4 DIP），外扩 1.5 DIP 不会碰任何别的元素；
/// 这里再按相邻矩形夹一次（纯防御，几何异常时也不会擦到 artist/进度）。
/// v0.5.13：逐字擦除/换行滚动动画只擦画这一块（~150×75 DIP @1.5x ≈ 0.1MP）。
pub fn lyrics_paint_region(layout: &CardLayout) -> Rect {
    let l = layout.lyrics;
    let mut r = l.inflate(1.5);
    // 防御性夹取：不压 artist（上）、不碰进度带（下，按进度带的外扩区域算）、不出卡片描边（左右）。
    r.top = r.top.max(layout.artist.bottom + 0.25);
    r.bottom = r.bottom.min(progress_region(layout).top - 0.25);
    r.left = r.left.max(layout.card.left + 1.0);
    r.right = r.right.min(layout.card.right - 1.0);
    // 区域必须完整覆盖歌词盒（否则描边/文字会留残影）。
    Rect::new(r.left.min(l.left), r.top.min(l.top), r.right.max(l.right), r.bottom.max(l.bottom))
}

/// 毫秒 → 「m:ss」（≥1h 用「h:mm:ss」）。
#[cfg_attr(not(test), allow(dead_code))]
pub fn format_elapsed(ms: u64) -> String {
    let total_s = ms / 1000;
    let (h, m, s) = (total_s / 3600, (total_s / 60) % 60, total_s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

// ---------------------------------------------------------------- 列表页布局 / 命中（消息 + 待办共用）

/// 列表行高（标准档，DIP）：消息 3 行文案（9/11.5/10pt）+ 行内留白。
pub const K_LIST_ROW_H: f32 = 56.0;
/// 列表行高（紧凑档，DIP）。
pub const K_LIST_ROW_H_COMPACT: f32 = 44.0;
/// 列表页左右内距（DIP）。
pub const K_LIST_PAD_X: f32 = 16.0;
/// 列表页上下内距（标准档，DIP）。
pub const K_LIST_PAD_Y: f32 = 12.0;
/// 列表页上下内距（紧凑档，DIP）。
pub const K_LIST_PAD_Y_COMPACT: f32 = 8.0;
/// 页面标题行高（标准档；紧凑档隐藏标题）。
pub const K_LIST_TITLE_H: f32 = 16.0;
/// 「＋ 添加待办」按钮高（标准档，DIP）。
pub const K_LIST_ADD_H: f32 = 28.0;
/// 「＋ 添加待办」按钮高（紧凑档，DIP）。
pub const K_LIST_ADD_H_COMPACT: f32 = 20.0;
/// 标题与列表 / 列表与按钮之间的间距（DIP）。
pub const K_LIST_GAP: f32 = 4.0;
  /// 卡片高度低于它切紧凑档（标题隐藏、行高压缩）。
  pub const K_LIST_COMPACT_CARD_H: f32 = 170.0;
  /// v0.26.4：插件页 2 列卡片（`ListRowKind::PluginTiles`）的格距 / 行内上下留白 / 圆角（DIP）。
  pub const K_LIST_TILE_GAP: f32 = 8.0;
  pub const K_LIST_TILE_INSET_Y: f32 = 2.0;
  pub const K_LIST_TILE_RADIUS: f32 = 12.0;
  /// v0.26.4：`view.tiles` 最多卡片数（超过忽略；与 K_MAX_VIEW_ROWS 同量级）。
  pub const K_MAX_VIEW_TILES: usize = 8;
/// 行内勾选圈命中尺寸（DIP，视觉圈半径 8.5 居中其中）。
pub const K_LIST_TOGGLE_HIT: f32 = 22.0;
/// 行内删除 × 命中宽度（DIP，贴列表右边缘）。
pub const K_LIST_REMOVE_W: f32 = 24.0;

/// 列表页布局（DIP；已按当前 DPI 对齐到 device px）。
///
/// 行区域 = 卡片内距以内、标题之下、「＋」按钮之上的矩形；可见行数 = `floor(行区域高 / 行高)`。
/// 消息/待办**共用同一套**布局（消息页不画按钮，但同样预留按钮区域，保证两页行高/行数一致）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ListLayout {
    /// 紧凑档（卡片矮：无标题、行高 44）。
    pub compact: bool,
    /// 卡片整体矩形。
    pub card: Rect,
    /// 页面标题（紧凑档为零面积矩形）。
    pub title: Rect,
    /// 行区域（可见行的裁剪/命中范围）。
    pub list: Rect,
    /// 「＋ 添加待办」按钮矩形（消息页不画，但布局仍保留）。
    pub add_button: Rect,
    /// 行高（DIP）。
    pub row_h: f32,
    /// 可见行数（不含半行）。
    pub visible_rows: usize,
    /// 最大首行偏移 = `row_count - visible_rows`（0 = 不需要滚动）。
    pub max_scroll: usize,
    /// 当前 DPI 缩放（行矩形对齐 device px 用）。
    pub scale: f32,
}

impl ListLayout {
    /// 第 i 个**可见行**矩形（i 从列表区顶部算；行与行不重叠）。
    pub fn row_rect(&self, i: usize) -> Rect {
        let top = snap(self.list.top + i as f32 * self.row_h, self.scale);
        rect_snap(Rect::new(self.list.left, top, self.list.right, top + self.row_h), self.scale)
    }

    /// 行内勾选圈**命中**矩形（22×22，左对齐、垂直居中）。
    pub fn toggle_rect(&self, i: usize) -> Rect {
        let row = self.row_rect(i);
        let cx = row.left + 12.0;
        let cy = row.center_y();
        rect_snap(
            Rect::new(
                cx - K_LIST_TOGGLE_HIT * 0.5,
                cy - K_LIST_TOGGLE_HIT * 0.5,
                cx + K_LIST_TOGGLE_HIT * 0.5,
                cy + K_LIST_TOGGLE_HIT * 0.5,
            ),
            self.scale,
        )
    }

    /// 行内删除 × 命中矩形（贴右边缘，整行高）。
      pub fn remove_rect(&self, i: usize) -> Rect {
          let row = self.row_rect(i);
          rect_snap(
              Rect::new((row.right - K_LIST_REMOVE_W).max(row.left), row.top, row.right, row.bottom),
              self.scale,
          )
      }

      /// v0.26.4：`PluginTiles` 行第 `col` 张卡（0 左 / 1 右）的圆角框矩形（DIP）。
      ///
      /// 两张等宽卡片并排：宽 = `(行宽 − K_LIST_TILE_GAP) / 2`，上下各缩 `K_LIST_TILE_INSET_Y`
      /// （标准档 56 高行 → 52 高卡片；两行之间自然留 4 DIP）。`col` 只取 0/1。
      pub fn tile_rect(&self, i: usize, col: usize) -> Rect {
          let row = self.row_rect(i);
          let w = ((row.width() - K_LIST_TILE_GAP) * 0.5).max(1.0);
          let left = row.left + col.min(1) as f32 * (w + K_LIST_TILE_GAP);
          let top = row.top + K_LIST_TILE_INSET_Y;
          let bottom = (row.bottom - K_LIST_TILE_INSET_Y).max(top + 1.0);
          rect_snap(Rect::new(left, top, left + w, bottom), self.scale)
      }

      /// v0.26.4：命中哪张卡片（只看几何；`None` = 落在按钮间隙/行空白）。
      pub fn tile_col_at(&self, i: usize, x: f32, y: f32) -> Option<u8> {
          for col in 0..2usize {
              if self.tile_rect(i, col).contains(x, y) {
                  return Some(col as u8);
              }
          }
          None
      }
  }

/// 列表页布局（纯函数）：`card` = [`layout`] 的内容卡矩形，`row_count` = 全部条目数。
pub fn layout_list_page(card: Rect, scale: f32, row_count: usize) -> ListLayout {
    layout_list_page_capped(card, scale, row_count, usize::MAX)
}

/// 列表页布局（带显示条数上限）：`visible_rows = min(按卡高算出的容量, max_rows)`。
///
/// v0.5.9 消息页用它落实「最多显示 N 条」：即使 base 展开高给的空间更大，也只显示 N 行，
/// 下方留空；`max_rows` 传 [`usize::MAX`] 时等价于 [`layout_list_page`]（待办页保持旧行为）。
pub fn layout_list_page_capped(
    card: Rect,
    scale: f32,
    row_count: usize,
    max_rows: usize,
) -> ListLayout {
    let compact = card.height() < K_LIST_COMPACT_CARD_H;
    let pad_y = if compact { K_LIST_PAD_Y_COMPACT } else { K_LIST_PAD_Y };
    let title_h = if compact { 0.0 } else { K_LIST_TITLE_H };
    let add_h = if compact { K_LIST_ADD_H_COMPACT } else { K_LIST_ADD_H };
    let row_h = if compact { K_LIST_ROW_H_COMPACT } else { K_LIST_ROW_H };
    let inner_left = snap(card.left + K_LIST_PAD_X, scale);
    let inner_right = snap((card.right - K_LIST_PAD_X).max(card.left + K_LIST_PAD_X + 40.0), scale);
    let title_top = snap(card.top + pad_y, scale);
    let title = if title_h > 0.0 {
        rect_snap(Rect::new(inner_left, title_top, inner_right, title_top + title_h), scale)
    } else {
        Rect::new(inner_left, title_top, inner_left, title_top)
    };
    let add_bottom = snap((card.bottom - pad_y).max(title_top), scale);
    let add_top = snap((add_bottom - add_h).max(title_top).max(card.top + pad_y), scale);
    let add_button = rect_snap(Rect::new(inner_left, add_top, inner_right, add_bottom), scale);
    let list_top = snap(title.bottom + if title_h > 0.0 { K_LIST_GAP } else { 0.0 }, scale);
    let list_bottom = snap((add_button.top - K_LIST_GAP).max(list_top), scale);
    let list = rect_snap(Rect::new(inner_left, list_top, inner_right, list_bottom), scale);
    let capacity = ((list.height() / row_h.max(1.0)).floor().max(0.0)) as usize;
    let visible_rows = capacity.min(max_rows);
    let max_scroll = row_count.saturating_sub(visible_rows);
    ListLayout {
        compact,
        card: rect_snap(card, scale),
        title,
        list,
        add_button,
        row_h,
        visible_rows,
        max_scroll,
        scale,
    }
}

/// 列表页可点目标（`None` = 未命中列表控件）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListHit {
    /// 行本身（消息行 = 无操作；待办行详情后续再做）。
    Row(usize),
    /// 待办行内勾选圈 → `todo.toggle(id)`。
    Toggle(usize),
    /// 待办行内删除 × → `todo.remove(id)`。
    Remove(usize),
    /// 「＋ 添加待办」→ 打开输入窗。
      Add,
        /// v0.26.1：剪贴板页标题行右上角扩展入口（打开/关闭扩展视图）。
        TitleAction,
        /// v0.26.4：插件 2 列卡片行里的某张卡（`row` = 可见行下标，`col` = 0 左 / 1 右）。
        Tile(usize, u8),
}

impl ListHit {
    pub fn as_str(self) -> &'static str {
        match self {
            ListHit::Row(_) => "row",
            ListHit::Toggle(_) => "toggle",
            ListHit::Remove(_) => "remove",
                ListHit::Add => "add",
                ListHit::TitleAction => "action",
                ListHit::Tile(_, _) => "tile",
        }
    }

    /// 行号（可见行下标；`Add` = None）。日志用。
    pub fn index(self) -> Option<usize> {
        match self {
              ListHit::Row(i) | ListHit::Toggle(i) | ListHit::Remove(i) | ListHit::Tile(i, _) => Some(i),
            ListHit::Add => None,
            ListHit::TitleAction => None,
        }
    }
}

/// 列表页命中测试（`x`/`y` = 面板内 DIP；`page.rows` 是已按滚动偏移切好的可见行）。
  pub fn list_hit(layout: &ListLayout, page: &ListPage<'_>, x: f32, y: f32) -> Option<ListHit> {
      if let Some(a) = page.title_action {
          if a.inflate(2.0).contains(x, y) {
              return Some(ListHit::TitleAction);
          }
      }
      if let Some(add) = page.add_button {
        if add.inflate(2.0).contains(x, y) {
            return Some(ListHit::Add);
        }
    }
    if !layout.list.contains(x, y) {
        return None;
    }
    let idx = ((y - layout.list.top) / layout.row_h.max(1.0)).floor().max(0.0) as usize;
    let row = page.rows.get(idx)?;
    match row.kind {
      ListRowKind::Notice => Some(ListHit::Row(idx)),
        ListRowKind::PluginButton
        | ListRowKind::PluginInput
        | ListRowKind::PluginChart
        | ListRowKind::PluginLink => Some(ListHit::Row(idx)),
        ListRowKind::ExtHeader => None,
        // v0.26.4：2 列设备卡片 —— 只有落在可点卡片内才命中（间隙/空位不产生事件）。
        ListRowKind::PluginTiles => {
            let col = layout.tile_col_at(idx, x, y)?;
            if row.tiles.get(col as usize).map(|t| t.command.is_some()).unwrap_or(false) {
                Some(ListHit::Tile(idx, col))
            } else {
                None
            }
        }
    ListRowKind::ClipText | ListRowKind::ClipFiles | ListRowKind::ClipDrop => {
        if layout.remove_rect(idx).inflate(2.0).contains(x, y) {
            Some(ListHit::Remove(idx))
        } else {
            Some(ListHit::Row(idx))
        }
    }
    ListRowKind::Todo => {
            if layout.remove_rect(idx).inflate(2.0).contains(x, y) {
                Some(ListHit::Remove(idx))
            } else if row.hit.contains(x, y) {
                Some(ListHit::Toggle(idx))
            } else {
                Some(ListHit::Row(idx))
            }
        }
    }
}

/// 消息时间的相对格式化（纯函数；`now_ms`/`time_ms` 都是 unix ms）。
///
/// 刚刚（<1 分钟）→ N 分钟前 → N 小时前 → 昨天（24~48h）→ N 天前。
/// 未来时间/0 也按「刚刚」处理（时钟回拨不显示负数）。
pub fn format_relative_time(time_ms: u64, now_ms: u64, lang: crate::i18n::Lang) -> String {
    use crate::i18n;
    let age = now_ms.saturating_sub(time_ms);
    const MIN: u64 = 60_000;
    const HOUR: u64 = 60 * MIN;
    const DAY: u64 = 24 * HOUR;
    if age < MIN {
        i18n::t_in(lang, i18n::K_TIME_JUST_NOW).to_string()
    } else if age < HOUR {
        i18n::fill(
            i18n::t_in(lang, i18n::K_TIME_MIN_AGO),
            &[&(age / MIN).to_string()],
        )
    } else if age < DAY {
        i18n::fill(
            i18n::t_in(lang, i18n::K_TIME_HOUR_AGO),
            &[&(age / HOUR).to_string()],
        )
    } else if age < 2 * DAY {
        i18n::t_in(lang, i18n::K_TIME_YESTERDAY).to_string()
    } else {
        i18n::fill(
            i18n::t_in(lang, i18n::K_TIME_DAY_AGO),
            &[&(age / DAY).to_string()],
        )
    }
}

// ---------------------------------------------------------------- 单测（不需要 GPU）

#[cfg(test)]
mod tests {
    use super::*;

    /// v0.5.10：按 v0.5.9 同一半径公式（radius_css = min(55×h/250, h/2)）跑布局。
    fn layout_r(w: f32, h: f32, scale: f32) -> PanelLayout {
        let radius_dip = crate::params::make_expanded_for(h, 1.0).radius;
        layout(w, h, scale, radius_dip)
    }

    // 测试资源：真实 JPEG 封面（探针用的 256×256 蓝底白图，4921B），仓库内持久保存。
    const TEST_COVER_JPEG: &[u8] = include_bytes!("../verify/v040-card/assets/test-cover.jpg");

    /// 运行时构造 32bpp BI_RGB BMP（WIC 可解；用于缩放测试，避免在源码里塞大图字节）。
    fn make_bmp(w: u32, h: u32, bgra: [u8; 4]) -> Vec<u8> {
        let row = w * 4;
        let data_len = row * h;
        let file_len = 14 + 40 + data_len;
        let mut v = Vec::with_capacity(file_len as usize);
        // BITMAPFILEHEADER
        v.extend_from_slice(b"BM");
        v.extend_from_slice(&file_len.to_le_bytes());
        v.extend_from_slice(&[0, 0, 0, 0]);
        v.extend_from_slice(&(14u32 + 40).to_le_bytes());
        // BITMAPINFOHEADER
        v.extend_from_slice(&40u32.to_le_bytes());
        v.extend_from_slice(&(w as i32).to_le_bytes());
        v.extend_from_slice(&(h as i32).to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&32u16.to_le_bytes());
        v.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
        v.extend_from_slice(&data_len.to_le_bytes());
        v.extend_from_slice(&2835i32.to_le_bytes());
        v.extend_from_slice(&2835i32.to_le_bytes());
        v.extend_from_slice(&0u32.to_le_bytes());
        v.extend_from_slice(&0u32.to_le_bytes());
        for _ in 0..(w * h) {
            v.extend_from_slice(&bgra);
        }
        v
    }

    // ---------------------------------------------------------- WIC 解码

    #[test]
    fn decode_empty_and_bad_data_return_none() {
        assert!(decode_cover(&[]).is_none(), "空字节必须 None");
        assert!(decode_cover(&[0u8; 64]).is_none(), "全 0 不是图片，必须 None");
        let mut garbage = vec![0xFFu8; 256];
        garbage[0] = 0xD8; // JPEG 头两字节有了，后面是垃圾
        garbage[1] = 0xFF;
        assert!(decode_cover(&garbage).is_none(), "损坏 JPEG 必须 None（不能 panic）");
    }

    #[test]
    fn decode_real_jpeg_cover() {
        let cover = decode_cover(TEST_COVER_JPEG).expect("探针 JPEG 应可解码");
        assert_eq!((cover.width, cover.height), (256, 256), "256×256 原图不放大");
        assert_eq!(cover.bgra.len(), 256 * 256 * 4, "BGRA8 无 padding");
        // 内部像素：不透明、蓝底（B≈255 G≈144 R≈30，JPEG 有损 ±12）。
        let i = (128 * 256 + 10) * 4;
        let (b, g, r, a) = (cover.bgra[i], cover.bgra[i + 1], cover.bgra[i + 2], cover.bgra[i + 3]);
        assert_eq!(a, 255, "内部像素必须完全不透明");
        assert!((b as i32 - 255).abs() <= 12, "B={b}");
        assert!((g as i32 - 144).abs() <= 12, "G={g}");
        assert!((r as i32 - 30).abs() <= 12, "R={r}");
        // 中心是白色图案（证明不是纯色图，dump 里能看出图案）。
        let c = (128 * 256 + 128) * 4;
        assert!(cover.bgra[c] as i32 > 200 && cover.bgra[c + 1] as i32 > 200, "中心应接近白色");
        // 四角已烘焙成圆角：左上角像素 alpha=0 且 RGB 也已预乘清零。
        assert_eq!(&cover.bgra[0..4], &[0, 0, 0, 0], "左上角必须在圆角外（预乘后全 0）");
    }

    #[test]
    fn decode_crops_center_square_without_upscale() {
        // 600×300：短边 300 ≤320 → 不缩放，中心裁正方形 300×300。
        let cover = decode_cover(&make_bmp(600, 300, [10, 20, 30, 255])).expect("BMP 应可解码");
        assert_eq!((cover.width, cover.height), (300, 300), "600×300 → 中心裁 300×300");
        assert_eq!(cover.long_side(), 300);
        // 中心像素：BGRA（B=10 G=20 R=30）、不透明。
        let i = (150 * 300 + 150) * 4;
        assert_eq!((cover.bgra[i], cover.bgra[i + 1], cover.bgra[i + 2]), (10, 20, 30));
        assert_eq!(cover.bgra[i + 3], 255);
    }

    #[test]
    fn decode_portrait_crop_and_small_images() {
        // 200×800 → 中心裁 200×200（不放大）。
        let cover = decode_cover(&make_bmp(200, 800, [1, 2, 3, 255])).expect("竖图应可解码");
        assert_eq!((cover.width, cover.height), (200, 200), "200×800 → 200×200");
        // 小图：64×48 → 裁 48×48（不放大）。
        let small = decode_cover(&make_bmp(64, 48, [9, 8, 7, 255])).expect("小图应可解码");
        assert_eq!((small.width, small.height), (48, 48));
    }

    #[test]
    fn decode_scales_only_when_short_side_over_320() {
        // 800×1600：短边 800 >320 → 缩到短边 320（320×640），再裁 320×320。
        let cover = decode_cover(&make_bmp(800, 1600, [5, 6, 7, 255])).expect("大图应可解码");
        assert_eq!((cover.width, cover.height), (320, 320), "短边降到 320 后裁正方形");
        assert_eq!(cover.long_side(), K_COVER_MAX_PX);
        // 1000×1000 → 320×320；字节数正好 400KB（缓存上限口径）。
        let square = decode_cover(&make_bmp(1000, 1000, [1, 1, 1, 255])).expect("大图应可解码");
        assert_eq!((square.width, square.height), (320, 320));
        assert_eq!(square.byte_len(), 320 * 320 * 4);
    }

    #[test]
    fn decode_bakes_rounded_corners_and_premultiplied_alpha() {
        let cover = decode_cover(&make_bmp(240, 240, [255, 255, 255, 255])).expect("白图应可解码");
        assert_eq!((cover.width, cover.height), (240, 240));
        // 4 个角点：圆角外 → alpha 0（预乘 RGB 也为 0）。
        for (x, y) in [(0u32, 0u32), (239, 0), (0, 239), (239, 239)] {
            let i = ((y * 240 + x) * 4) as usize;
            assert_eq!(cover.bgra[i + 3], 0, "角点({x},{y}) alpha 必须 0");
            assert_eq!(&cover.bgra[i..i + 3], &[0, 0, 0], "圆角外 RGB 必须预乘成 0");
        }
        // 角点内侧（远离圆角）不透明；边长 240、半径 240×0.2126 ≈ 51 → (64,64) 在圆角内
        // （距角圆心 (51,51) 约 18.4 < 51）。旧的 (30,30) 在新半径下已落在圆角外。
        let i = ((64 * 240 + 64) * 4) as usize;
        assert_eq!(cover.bgra[i + 3], 255, "角内侧必须不透明");
        // 边中点（圆角带之外）不透明。
        let i = ((120 * 240) * 4) as usize;
        assert_eq!(cover.bgra[i + 3], 255, "上边中点必须不透明");
    }

    // ---------------------------------------------------------- LRU 缓存

    fn cover(w: u32, h: u32) -> Arc<CoverBitmap> {
        Arc::new(CoverBitmap { width: w, height: h, bgra: vec![0u8; (w * h * 4) as usize] })
    }

    #[test]
    fn cache_hit_and_miss() {
        let mut c = CoverCache::new();
        assert!(c.get("k1").is_none());
        c.insert("k1".into(), cover(2, 2));
        let got = c.get("k1").expect("插入后必须命中");
        assert_eq!((got.width, got.height), (2, 2));
        assert_eq!(c.stats().0, 1);
        assert_eq!(c.stats().1, 1);
    }

    #[test]
    fn cache_evicts_oldest_beyond_8() {
        let mut c = CoverCache::new();
        for i in 0..9 {
            c.insert(format!("k{i}"), cover(4, 4));
        }
        assert_eq!(c.len(), K_COVER_CACHE_MAX, "上限 8 张");
        assert!(c.get("k0").is_none(), "最久未用的 k0 应被淘汰");
        assert!(c.get("k8").is_some());
        assert_eq!(c.stats().2, 1);
    }

    #[test]
    fn cache_get_touches_lru_order() {
        let mut c = CoverCache::new();
        for i in 0..8 {
            c.insert(format!("k{i}"), cover(2, 2));
        }
        // 访问 k0 → 变成最近使用；再插入 k8 应淘汰 k1（而不是 k0）。
        assert!(c.get("k0").is_some());
        c.insert("k8".into(), cover(2, 2));
        assert!(c.get("k0").is_some(), "k0 刚用过，不能被淘汰");
        assert!(c.get("k1").is_none(), "k1 才是最久未用");
    }

    #[test]
    fn cache_same_key_replaces_and_keeps_bytes() {
        let mut c = CoverCache::new();
        c.insert("k".into(), cover(4, 4));
        assert_eq!(c.bytes(), 64);
        c.insert("k".into(), cover(8, 8));
        assert_eq!(c.len(), 1, "同 key 覆盖不新增条目");
        assert_eq!(c.bytes(), 256, "字节数按新封面重算（不能重复累加）");
    }

    #[test]
    fn cache_respects_byte_cap() {
        let mut c = CoverCache::new();
        // 9 张 320×320 全尺寸封面 = 3.6MB > 3.2MB → 必须提前淘汰到 ≤3.2MB。
        c.insert("a".into(), cover(320, 320));
        for i in 0..8 {
            c.insert(format!("k{i}"), cover(100, 100));
        }
        assert!(c.bytes() <= K_COVER_CACHE_BYTES, "总字节 ≤ {}", K_COVER_CACHE_BYTES);
        // 再加一张全尺寸 → 淘汰后仍在字节上限内。
        c.insert("z".into(), cover(320, 320));
        assert!(c.bytes() <= K_COVER_CACHE_BYTES);
        assert!(c.len() <= K_COVER_CACHE_MAX);
    }

    #[test]
    fn cache_clear_releases_bytes() {
        let mut c = CoverCache::new();
        c.insert("k".into(), cover(100, 100));
        assert!(c.bytes() > 0);
        c.clear();
        assert_eq!(c.bytes(), 0);
        assert!(c.is_empty());
    }

    // ---------------------------------------------------------- 布局

    /// 展开面板档位（含用户实际 627×261 与设置里可调的最小 400×160）。
    const PANELS: [(f32, f32); 5] = [(400.0, 160.0), (400.0, 213.0), (627.0, 261.0), (640.0, 320.0), (1200.0, 520.0)];
    const SCALES: [f32; 3] = [1.0, 1.5, 2.0];

    /// 媒体页面板的最小可布局高度（DIP）：顶栏 52 + 紧凑卡最小高 96 + 底部留白 20。
    ///
    /// v0.10.0 底部留白由 12→20 后，400×160 的面板卡片只剩 88 DIP，放不下媒体页的
    /// 封面/标题/歌词/进度/控制五层（会重叠）。真实运行中媒体页的展开高度由
    /// `required_height_media`（≥ 52+150+20 = 222 DIP）兜底，不会出现 160 高的媒体面板；
    /// 因此媒体布局测试跳过低于该下限的面板（列表页仍覆盖 400×160，见 LIST_PANELS 测试）。
    const MEDIA_MIN_PANEL_H: f32 = K_CONTENT_TOP + 96.0 + K_CONTENT_BOTTOM_PAD;

    fn content_rects(l: &CardLayout) -> Vec<(&'static str, Rect)> {
        vec![
            ("cover", l.cover),
            ("title", l.title),
            ("artist", l.artist),
            ("lyrics", l.lyrics),
            ("progress", l.progress),
            ("btn_prev", l.btn_prev),
            ("btn_play", l.btn_play),
            ("btn_next", l.btn_next),
            ("btn_mute", l.btn_mute),
            ("volume_track", l.volume_track),
        ]
    }

    fn bar_rects(bar: &FunctionBarLayout) -> Vec<(&'static str, Rect)> {
        let mut v = Vec::new();
        for i in 0..bar.tab_count.min(K_TAB_SLOTS) {
            v.push(("tab", bar.tabs[i]));
        }
        if bar.has_more {
            v.push(("more", bar.more));
        }
        v.push(("btn_reset", bar.btn_reset));
        v.push(("btn_settings", bar.btn_settings));
        v
    }

    #[test]
    fn layout_rects_never_overlap_at_any_supported_panel() {
        for (w, h) in PANELS {
            if h < MEDIA_MIN_PANEL_H {
                continue;
            }
            for scale in SCALES {
                let p = layout_r(w, h, scale);
                let l = &p.card;
                // 1) 卡片与功能栏都在面板内。
                assert!(
                    l.card.left >= 0.0 && l.card.top >= 44.0 && l.card.right <= w + 0.01 && l.card.bottom <= h + 0.01,
                    "{}×{}@{scale}: 卡片超出面板 {:?}",
                    w,
                    h,
                    l.card
                );
                for (name, r) in bar_rects(&p.bar) {
                    assert!(
                        r.left >= 0.0 && r.top >= 0.0 && r.right <= w + 0.01 && r.bottom <= K_FUNC_BAR_H + 0.01,
                        "{}×{}@{scale}: 功能栏 {name} 超出区 {:?}",
                        w,
                        h,
                        r
                    );
                }
                // 2) 内容 rect 全部在卡片内（卡片底/描边不能被内容盖住）。
                for (name, r) in content_rects(l) {
                    assert!(
                        r.left >= l.card.left - 0.01
                            && r.top >= l.card.top - 0.01
                            && r.right <= l.card.right + 0.01
                            && r.bottom <= l.card.bottom + 0.01,
                        "{}×{}@{scale}: {name} 超出卡片 {:?} / {:?}",
                        w,
                        h,
                        l.card,
                        r
                    );
                }
                // 3) 内容 rect 两两不重叠（Toast 是覆盖层，不参与）。
                let rects = content_rects(l);
                for i in 0..rects.len() {
                    for j in (i + 1)..rects.len() {
                        let (na, ra) = rects[i];
                        let (nb, rb) = rects[j];
                        assert!(
                            !ra.overlaps(&rb),
                            "{}×{}@{scale}: {na}={:?} 与 {nb}={:?} 重叠",
                            w,
                            h,
                            ra,
                            rb
                        );
                    }
                }
                // 4) 功能栏内部不重叠（含空槽位之间的间隙）。
                let bar = bar_rects(&p.bar);
                for i in 0..bar.len() {
                    for j in (i + 1)..bar.len() {
                        assert!(
                            !bar[i].1.overlaps(&bar[j].1),
                            "{}×{}@{scale}: 功能栏 {} 与 {} 重叠",
                            w,
                            h,
                            bar[i].0,
                            bar[j].0
                        );
                    }
                }
                // 5) 功能栏在卡片上方（不压内容）。
                assert!(p.bar.btn_settings.bottom <= l.card.top, "功能栏与卡片纵向重叠");
                // 6) 封面正方形 + 尺寸合理。
                assert!((l.cover.width() - l.cover.height()).abs() <= 0.01, "封面必须正方形");
                assert!(l.cover.width() >= K_COVER_MIN - 0.01, "封面不能小于 {} DIP（{}×{}）", K_COVER_MIN, w, h);
                // 7) 全部 rect 有正面积；歌词行数 1..=5。
                for (name, r) in content_rects(l) {
                    assert!(r.width() > 0.5 && r.height() > 0.5, "{}×{}: {name} 面积非正 {:?}", w, h, r);
                }
                assert!(
                    (1..=K_LYRIC_MAX_LINES).contains(&l.lyrics_visible),
                    "{}×{}: 歌词可见行数 {} 非法",
                    w,
                    h,
                    l.lyrics_visible
                );
                // 8) Toast 在卡片内、且在进度条上方（局部重绘区域不会擦到它）。
                assert!(l.toast.left >= l.card.left && l.toast.right <= l.card.right);
                assert!(l.toast.top >= l.card.top && l.toast.bottom <= l.card.bottom);
                assert!(l.toast.bottom < l.progress.top, "Toast 不能压到进度条（否则局部重绘会擦掉它）");
                // 9) 按钮命中区外扩后不互相串。
                let pad = if l.compact { 3.0 } else { K_BTN_HIT_PAD };
                assert!(!l.btn_play.inflate(pad).overlaps(&l.btn_prev.inflate(pad)), "{}×{}: 按钮命中区重叠", w, h);
                assert!(!l.btn_play.inflate(pad).overlaps(&l.btn_next.inflate(pad)));
            }
        }
    }

    #[test]
    fn layout_snaps_to_device_pixels() {
        for (w, h) in PANELS {
            for scale in SCALES {
                let p = layout_r(w, h, scale);
                let mut all: Vec<(&'static str, Rect)> = content_rects(&p.card);
                all.extend(bar_rects(&p.bar));
                all.push(("card", p.card.card));
                all.push(("toast", p.card.toast));
                for (name, r) in all {
                    for v in [r.left, r.top, r.right, r.bottom] {
                        let dev = v * scale;
                        assert!(
                            (dev - dev.round()).abs() < 1e-3,
                            "{}×{}@{scale}: {name} 边界 {v} → device {dev} 不是整数",
                            w,
                            h
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn layout_compact_toggle_follows_card_height() {
        // 卡高 = panel_h − 52 − 12：627×261 → 197（标准）；400×213 → 149（紧凑）；400×160 → 96（紧凑）。
        assert!(!layout_r(627.0, 261.0, 1.0).card.compact);
        assert!(!layout_r(640.0, 320.0, 1.0).card.compact);
        assert!(layout_r(400.0, 213.0, 1.0).card.compact);
        assert!(layout_r(400.0, 160.0, 1.0).card.compact);
    }

    #[test]
    fn layout_standard_geometry_627x261() {
        let p = layout_r(627.0, 261.0, 1.0);
        let l = &p.card;
        // 卡片 = 内容区（左右 inset 20 / 顶 52 / 底 20，三边统一）。
        assert_eq!(l.card, Rect::new(20.0, 52.0, 607.0, 241.0));
        // 封面：边长 = min(卡高 × 0.52, 104)，左上对齐。
        assert!((l.cover.width() - 98.0).abs() < 0.01, "cover={}（189×0.52=98.28 → scale 1 对齐到 98）", l.cover.width());
        assert!((l.cover.left - 34.0).abs() < 0.01 && (l.cover.top - 66.0).abs() < 0.01);
        // 右列：标题/艺术家在封面顶部，歌词框在两者下方、进度条上方。
        assert!((l.title.left - (l.cover.right + 16.0)).abs() < 0.01);
        assert!((l.title.top - 66.0).abs() < 0.01);
        assert!((l.artist.top - 86.0).abs() < 0.01);
        assert!(l.lyrics.top > l.artist.bottom);
        assert_eq!(l.lyrics_visible, 3, "627×261 应显示 3 行歌词");
        // 进度条：4 DIP 高、跨卡片内宽；控制行在它下方。
        assert!((l.progress.height() - 4.0).abs() < 0.01);
        assert!((l.progress.left - 34.0).abs() < 0.01 && (l.progress.right - 593.0).abs() < 0.01);
        assert!(l.progress.bottom < l.btn_play.top);
        // 控制行：左 = ⏮ ▶ ⏭（左对齐，间距 10），右 = 喇叭 + 音量滑轨。
        let cy = l.btn_play.center_y();
        assert!((l.btn_prev.width() - 32.0).abs() < 0.01);
        assert!((l.btn_play.width() - 36.0).abs() < 0.01);
        assert!((l.btn_next.width() - 32.0).abs() < 0.01);
        // 左内距 14：⏮ 贴卡片左内距。
        assert!((l.btn_prev.left - (l.card.left + K_CTRL_LEFT_PAD)).abs() < 0.01);
        // 间距 10（rect_snap 取整容差 0.75）。
        assert!((l.btn_play.left - (l.btn_prev.right + K_BTN_GAP_STANDARD)).abs() < 0.76);
        assert!((l.btn_next.left - (l.btn_play.right + K_BTN_GAP_STANDARD)).abs() < 0.76);
        // **不再居中**：play 中心明显在卡片中心左侧。
        assert!(
            l.btn_play.center_x() < l.card.center_x() - 100.0,
            "控制按钮必须左对齐 (play={} card={})",
            l.btn_play.center_x(),
            l.card.center_x()
        );
        // v0.6.2 音量组：滑轨贴右内距；宽度 = 旧有效宽的 4/5（627×261 → 卡宽 25%=146.75 → 117.4）。
        assert!((l.volume_track.right - (l.card.right - K_VOL_RIGHT_PAD)).abs() < 0.01);
        let (old_w, new_w) = volume_track_widths(l.card.width(), K_VOL_TRACK_W_RATIO, f32::INFINITY);
        assert!((old_w - 146.75).abs() < 1.0, "旧宽={old_w}（卡宽 25%=146.75）");
        assert!((new_w - 0.8 * old_w).abs() < 0.01);
        assert!(
            (l.volume_track.width() - new_w).abs() < 1.0,
            "滑轨宽={}（4/5 旧宽={new_w}）",
            l.volume_track.width()
        );
        assert!(l.volume_track.width() >= K_VOL_TRACK_W_HARD_MIN);
        assert!((l.volume_track.height() - K_VOL_TRACK_H).abs() < 0.01);
        // v0.6.4 喇叭图标随新滑轨右移，图标↔滑轨间距保持 K_VOL_ICON_GAP 不变。
        assert!((l.btn_mute.width() - K_VOL_ICON).abs() < 0.76);
        assert!(
            (l.volume_track.left - l.btn_mute.right - K_VOL_ICON_GAP).abs() < 1.0,
            "图标/滑轨间距={}（期望 gap={}）",
            l.volume_track.left - l.btn_mute.right,
            K_VOL_ICON_GAP
        );
        // 图标中心右移量 == old_w − new_w（snap 容差 1.0）。
        let old_icon_center = (l.volume_track.right - old_w) - K_VOL_ICON_GAP - K_VOL_ICON * 0.5;
        assert!(
            (l.btn_mute.center_x() - old_icon_center - (old_w - new_w)).abs() < 1.0,
            "图标右移 {} 期望 {}",
            l.btn_mute.center_x() - old_icon_center,
            old_w - new_w
        );
        assert!((l.btn_mute.center_y() - cy).abs() < 0.01);
        assert!((l.volume_track.center_y() - cy).abs() < 0.01);
        // 命中：按钮中心必须命中；音量组命中区不与按钮/进度条相碰。
        assert_eq!(media_hit(l, l.btn_play.center_x(), l.btn_play.center_y()), Some(CardHit::PlayPause));
        assert_eq!(media_hit(l, l.btn_prev.center_x(), l.btn_prev.center_y()), Some(CardHit::Prev));
        assert_eq!(
            media_hit(l, l.volume_track.center_x(), l.volume_track.center_y()),
            Some(CardHit::Volume),
            "滑轨中心必须命中 Volume"
        );
        assert_eq!(
            media_hit(l, l.btn_mute.center_x(), l.btn_mute.center_y()),
            Some(CardHit::Mute),
            "喇叭图标中心必须命中 Mute"
        );
        assert!(!volume_hit_rect(l).overlaps(&progress_hit_rect(l)), "音量命中区与进度命中区不能重叠");
        assert!(!volume_hit_rect(l).overlaps(&l.btn_next.inflate(K_BTN_HIT_PAD)));
    }

    #[test]
    fn layout_compact_geometry_small_panel() {
        // v0.10.0：底留白 20 后，紧凑卡高 96 对应面板高 52+96+20 = 168（旧值 160 对应旧底留白 12）。
        let l = layout_r(400.0, 168.0, 1.0).card;
        assert!(l.compact);
        // 卡高 96：封面缩小、歌词只剩 1 行、控制按钮 24/22（间距 8，左内距 6）。
        assert!((l.cover.width() - 41.0).abs() < 0.01, "cover={}（受进度条上方可用高度约束）", l.cover.width());
        assert_eq!(l.lyrics_visible, 1);
        assert!((l.btn_play.width() - 24.0).abs() < 0.01);
        assert!((l.btn_prev.width() - 22.0).abs() < 0.01);
        assert!((l.progress.height() - 3.0).abs() < 0.01);
        assert!((l.btn_prev.left - (l.card.left + K_CTRL_LEFT_PAD_COMPACT)).abs() < 0.01);
        assert!((l.btn_play.left - (l.btn_prev.right + K_BTN_GAP_COMPACT)).abs() < 0.76);
        // 紧凑档音量组：喇叭 14、轨高 3、右内距 6；宽度 = 旧有效宽(90)的 4/5 = 72。
        assert!((l.btn_mute.width() - K_VOL_ICON_COMPACT).abs() < 0.76);
        assert!((l.volume_track.right - (l.card.right - K_VOL_RIGHT_PAD_COMPACT)).abs() < 0.01);
        assert!((l.volume_track.height() - K_VOL_TRACK_H_COMPACT).abs() < 0.76);
        let (old_w, new_w) = volume_track_widths(l.card.width(), K_VOL_TRACK_W_RATIO_COMPACT, f32::INFINITY);
        assert!(old_w >= K_VOL_TRACK_W_MIN, "旧有效宽 {old_w}");
        assert!((new_w - 0.8 * old_w).abs() < 0.01);
        assert!(
            (l.volume_track.width() - new_w).abs() < 1.0,
            "小面板滑轨宽={}（4/5 旧宽={new_w}）",
            l.volume_track.width()
        );
        assert!(l.volume_track.width() >= K_VOL_TRACK_W_HARD_MIN);
        assert!(!volume_hit_rect(&l).overlaps(&l.btn_next.inflate(3.0)));
        assert!(!volume_hit_rect(&l).overlaps(&progress_hit_rect(&l)));
        assert_eq!(
            media_hit(&l, l.volume_track.center_x(), l.volume_track.center_y()),
            Some(CardHit::Volume)
        );
        assert_eq!(media_hit(&l, l.btn_mute.center_x(), l.btn_mute.center_y()), Some(CardHit::Mute));
        // 音量组整体在卡片内（不会被圆角描边裁掉）。
        assert!(l.btn_mute.left > l.card.left && l.volume_track.right < l.card.right);
        assert!(l.btn_mute.top > l.card.top && l.btn_mute.bottom < l.card.bottom);
    }

    // ---------------------------------------------------------- 应用音量组：纯函数

    /// v0.6.2：新宽度 = 旧有效宽的 4/5，右端不动、图标不动、不短于 24。
    #[test]
    fn volume_track_is_4_5_of_old_and_right_anchored() {
        for (w, h) in PANELS {
            for scale in SCALES {
                let l = layout_r(w, h, scale).card;
                let ratio = if l.compact { K_VOL_TRACK_W_RATIO_COMPACT } else { K_VOL_TRACK_W_RATIO };
                let (old_w, new_w) = volume_track_widths(l.card.width(), ratio, f32::INFINITY);
                // 4/5 关系（±1.0 DIP：rect_snap 取整 + 布局约束余量）。
                assert!(
                    (l.volume_track.width() - new_w).abs() < 1.0,
                    "{}×{}@{scale}: 新宽 {} vs 4/5 旧宽 {}",
                    w,
                    h,
                    l.volume_track.width(),
                    new_w
                );
                assert!((l.volume_track.width() - 0.8 * old_w).abs() < 1.0);
                // 右端锚定：与旧右端公式完全一致。
                let right_pad = if l.compact { K_VOL_RIGHT_PAD_COMPACT } else { K_VOL_RIGHT_PAD };
                assert!((l.volume_track.right - (l.card.right - right_pad)).abs() < 0.01);
                // 左端 = 右端 − 新宽（从左端检查 4/5 长度）。
                assert!((l.volume_track.left - (l.volume_track.right - new_w)).abs() < 1.0);
                // v0.6.4：喇叭图标贴新滑轨左端（间距不变）；图标右移量 == old_w − new_w。
                let icon = if l.compact { K_VOL_ICON_COMPACT } else { K_VOL_ICON };
                let gap = if l.compact { K_VOL_ICON_GAP_COMPACT } else { K_VOL_ICON_GAP };
                assert!(
                    (l.volume_track.left - l.btn_mute.right - gap).abs() < 1.0,
                    "{}×{}@{scale}: 图标/滑轨间距={} 期望 {gap}",
                    w,
                    h,
                    l.volume_track.left - l.btn_mute.right
                );
                let old_icon_center = (l.volume_track.right - old_w) - gap - icon * 0.5;
                assert!(
                    (l.btn_mute.center_x() - old_icon_center - (old_w - new_w)).abs() < 1.0,
                    "{}×{}@{scale}: 图标右移 {} 期望 {}",
                    w,
                    h,
                    l.btn_mute.center_x() - old_icon_center,
                    old_w - new_w
                );
                // 硬下限 24；不压 ⏭（新 track 只会更靠右）。
                assert!(l.volume_track.width() >= K_VOL_TRACK_W_HARD_MIN - 0.01);
                assert!(l.volume_track.left - l.btn_next.right > 20.0);
                assert!(!volume_hit_rect(&l).overlaps(&l.btn_next.inflate(K_BTN_HIT_PAD)));
            }
        }
        // 默认展开 640×320 @scale1.5（device 960×480）：卡宽 600，旧宽=150，新宽=120 DIP。
        let l = layout_r(640.0, 320.0, 1.5).card;
        let (old_w, new_w) = volume_track_widths(l.card.width(), K_VOL_TRACK_W_RATIO, f32::INFINITY);
        assert!((old_w - 150.0).abs() < 0.51, "默认旧宽={old_w}");
        assert!((new_w - 120.0).abs() < 0.51, "默认新宽={new_w}");
        assert!((l.volume_track.width() - 120.0).abs() < 1.0, "默认实际宽={}", l.volume_track.width());
    }

    /// 极端窄面板 / 圆角安全界夹取：新宽不短于 24，右端仍锚定，图标仍不动。
    #[test]
    fn volume_track_extreme_narrow_clamps_at_24() {
        // 构造 available 很小的极端情形（直接调纯函数）：旧宽被夹到 24 → 新宽仍 24（不再缩）。
        let (old_w, new_w) = volume_track_widths(400.0, K_VOL_TRACK_W_RATIO, 24.0);
        assert!((old_w - 24.0).abs() < 1e-3, "旧宽={old_w}");
        assert!((new_w - 24.0).abs() < 1e-3, "新宽={new_w}");
        // 400 宽极窄面板（低导航栏）实测布局：宽度 >=24 且右端贴内距。
        for h in [160.0f32, 213.0] {
            let l = layout_r(400.0, h, 1.0).card;
            assert!(l.volume_track.width() >= K_VOL_TRACK_W_HARD_MIN - 0.01);
            let right_pad = if l.compact { K_VOL_RIGHT_PAD_COMPACT } else { K_VOL_RIGHT_PAD };
            assert!((l.volume_track.right - (l.card.right - right_pad)).abs() < 0.01);
        }
    }

    /// v0.6.2：右端锚定逻辑在「圆角安全界 br < 右内距」的极端面板下也成立（2 例）。
    #[test]
    fn volume_track_right_end_anchors_to_corner_limit() {
        // 大圆角 + 窄/宽面板各一例（radius 由设置倍率放大后可出现；单测直接传合成 radius）。
        for &(w, h, radius) in &[(400.0f32, 520.0f32, 150.0f32), (1200.0, 520.0, 150.0)] {
            let l = layout(w, h, 1.0, radius).card;
            assert!(!l.compact);
            let ratio = K_VOL_TRACK_W_RATIO;
            let (old_w, new_w) = volume_track_widths(l.card.width(), ratio, f32::INFINITY);
            // 预期右端 = min(卡片右内距端点, 底部圆角安全界 br)。
            let pad_end = l.card.right - K_VOL_RIGHT_PAD;
            let row_bottom = l.card.bottom - K_CONTROLS_BOTTOM_PAD;
            let br = CornerFit::new(w, h, radius)
                .bottom_limits(row_bottom, K_CORNER_GAP_DIP)
                .1;
            let expect_right = pad_end.min(br);
            assert!(
                (l.volume_track.right - expect_right).abs() < 0.51,
                "{w}×{h} r={radius}: right={} 期望 {expect_right}（pad_end={pad_end} br={br}）",
                l.volume_track.right
            );
            // 被 br 限制（不是右内距）的案例要能真的出现。
            if w < 500.0 {
                assert!(br < pad_end, "{w}×{h} r={radius}: 该案例应被圆角限制 br={br} pad={pad_end}");
            }
            // 宽度仍为旧有效宽的 4/5，左端 = 右端 − 新宽。
            assert!((l.volume_track.width() - new_w).abs() < 0.51);
            assert!((l.volume_track.width() - 0.8 * old_w).abs() < 0.51);
            assert!((l.volume_track.left - (l.volume_track.right - new_w)).abs() < 0.51);
        }
    }

    /// 命中/拖动：新滑轨左右端映射 0/100%，中点 50%，越界 clamp。
    #[test]
    fn volume_track_ends_map_to_0_and_100() {
        let l = layout_r(640.0, 320.0, 1.0).card;
        let t = l.volume_track;
        assert!((volume_from_x(t, t.left) - 0.0).abs() < 1e-6);
        assert!((volume_from_x(t, t.right) - 1.0).abs() < 1e-6);
        assert!((volume_from_x(t, t.center_x()) - 0.5).abs() < 1e-3);
        assert_eq!(volume_from_x(t, t.left - 50.0), 0.0);
        assert_eq!(volume_from_x(t, t.right + 50.0), 1.0);
        // knob 位置随音量单调，且 0/100% 在滑轨两端（clamp 不变）。
        let (x0, _) = volume_knob_center(t, 0.0);
        let (xm, _) = volume_knob_center(t, 0.5);
        let (x1, _) = volume_knob_center(t, 1.0);
        assert!((x0 - t.left).abs() < 1e-6);
        assert!((x1 - t.right).abs() < 1e-6);
        assert!(x0 < xm && xm < x1);
        // 填充宽度 = 音量 × 新长度。
        assert!((volume_fill_in(t, 0.5).width() - t.width() * 0.5).abs() < 1e-3);
        // 命中区跟随新 track：两端都命中 Volume，且不压 ⏭。
        assert_eq!(media_hit(&l, t.left + 0.5, t.center_y()), Some(CardHit::Volume));
        assert_eq!(media_hit(&l, t.right - 0.5, t.center_y()), Some(CardHit::Volume));
        assert!(!volume_hit_rect(&l).overlaps(&l.btn_next.inflate(K_BTN_HIT_PAD)));
    }

    #[test]
    fn lyrics_paint_region_isolated_from_neighbors() {
        for (w, h) in PANELS {
            if h < MEDIA_MIN_PANEL_H {
                continue;
            }
            for scale in SCALES {
                let l = layout_r(w, h, scale).card;
                let r = lyrics_paint_region(&l);
                assert!(
                    r.left >= l.card.left && r.right <= l.card.right,
                    "{}×{}@{scale}: 歌词重绘区出卡片左右 {:?}",
                    w,
                    h,
                    r
                );
                assert!(r.top >= l.card.top && r.bottom <= l.card.bottom);
                // 必须完整覆盖歌词盒（否则描边/文字残影）。
                assert!(
                    r.left <= l.lyrics.left && r.top <= l.lyrics.top && r.right >= l.lyrics.right && r.bottom >= l.lyrics.bottom,
                    "{}×{}@{scale}: 重绘区未覆盖歌词盒 {:?} vs {:?}",
                    w,
                    h,
                    r,
                    l.lyrics
                );
                // 不碰 artist / title / cover / 进度带。
                assert!(!r.overlaps(&l.artist), "{}×{}@{scale}: 压到 artist", w, h);
                assert!(!r.overlaps(&l.title), "{}×{}@{scale}: 压到 title", w, h);
                assert!(!r.overlaps(&l.cover), "{}×{}@{scale}: 压到封面", w, h);
                assert!(!r.overlaps(&progress_region(&l)), "{}×{}@{scale}: 压到进度带", w, h);
            }
        }
    }

    #[test]
    fn volume_from_x_maps_and_clamps() {        let l = layout_r(627.0, 261.0, 1.0).card;
        let track = l.volume_track;
        assert!((volume_from_x(track, track.left) - 0.0).abs() < 1e-6);
        assert!((volume_from_x(track, track.right) - 1.0).abs() < 1e-6);
        assert!((volume_from_x(track, track.center_x()) - 0.5).abs() < 1e-3);
        assert_eq!(volume_from_x(track, track.left - 500.0), 0.0, "左越界 → 0");
        assert_eq!(volume_from_x(track, track.right + 500.0), 1.0, "右越界 → 1");
        // 宽度非正 → 0（不除零/不 panic）。
        assert_eq!(volume_from_x(Rect::new(10.0, 0.0, 10.0, 4.0), 10.0), 0.0);
        // 单调不降（拖动跟手）。
        let mut prev = -1.0f32;
        for i in 0..=10 {
            let x = track.left + track.width() * (i as f32 / 10.0);
            let v = volume_from_x(track, x);
            assert!(v >= prev - 1e-6, "x 增大时音量不能倒退");
            prev = v;
        }
    }

    #[test]
    fn volume_fill_and_knob_geometry() {
        let l = layout_r(627.0, 261.0, 1.0).card;
        let track = l.volume_track;
        // 0 / 50 / 100%。
        assert!((volume_fill_in(track, 0.0).width() - 0.0).abs() < 0.01);
        assert!((volume_fill_in(track, 0.5).width() - track.width() * 0.5).abs() < 0.51);
        assert!((volume_fill_in(track, 1.0).width() - track.width()).abs() < 0.01);
        // 越界/NaN 夹住（NaN 当 0）。
        assert!((volume_fill_in(track, 2.0).width() - track.width()).abs() < 0.01);
        assert_eq!(volume_fill_in(track, f32::NAN).width(), 0.0);
        // 填充高度 = 轨道高。
        assert!((volume_fill_in(track, 0.5).height() - track.height()).abs() < 0.01);
        // knob 中心：0% 在左端、100% 在右端、50% 在中点；y 恒为轨道中线。
        let (x0, y0) = volume_knob_center(track, 0.0);
        let (x1, _) = volume_knob_center(track, 1.0);
        let (xm, _) = volume_knob_center(track, 0.5);
        assert!((x0 - track.left).abs() < 0.01 && (x1 - track.right).abs() < 0.01);
        assert!((xm - track.center_x()).abs() < 0.51);
        assert!((y0 - track.center_y()).abs() < 0.01);
        // knob 半径：标准 4.5 / 拖动 5.5；紧凑 3.5 / 4.5。
        assert_eq!(volume_knob_radius(false, false), K_VOL_KNOB_R);
        assert_eq!(volume_knob_radius(false, true), K_VOL_KNOB_R + 1.0);
        assert_eq!(volume_knob_radius(true, false), K_VOL_KNOB_R_COMPACT);
        assert_eq!(volume_knob_radius(true, true), K_VOL_KNOB_R_COMPACT + 1.0);
    }

    /// 音量/静音命中区与按钮命中区、进度条命中区在全部面板×缩放下互不重叠。
    #[test]
    fn volume_hit_rects_do_not_steal_buttons_or_progress() {
        for (w, h) in PANELS {
            for scale in SCALES {
                let l = layout_r(w, h, scale).card;
                let pad = if l.compact { 3.0 } else { K_BTN_HIT_PAD };
                let vh = volume_hit_rect(&l);
                let mh = mute_hit_rect(&l);
                for (name, btn) in [
                    ("prev", l.btn_prev),
                    ("play", l.btn_play),
                    ("next", l.btn_next),
                ] {
                    assert!(!vh.overlaps(&btn.inflate(pad)), "{}×{}@{scale}: 音量命中区与 {name} 重叠", w, h);
                    assert!(!mh.overlaps(&btn.inflate(pad)), "{}×{}@{scale}: 静音命中区与 {name} 重叠", w, h);
                }
                assert!(!vh.overlaps(&progress_hit_rect(&l)), "{}×{}@{scale}: 音量命中区与进度条重叠", w, h);
                assert!(!mh.overlaps(&progress_hit_rect(&l)), "{}×{}@{scale}: 静音命中区与进度条重叠", w, h);
                assert!(!vh.overlaps(&mh), "{}×{}@{scale}: 音量与静音命中区不能互相压", w, h);
                // 命中区仍在卡片内（不会抢到卡片外的面板拖拽/收起）。
                assert!(
                    vh.left > l.card.left && vh.right < l.card.right && vh.top > l.card.top && vh.bottom < l.card.bottom,
                    "{}×{}@{scale}: 音量命中区出卡片 {:?}",
                    w,
                    h,
                    vh
                );
                assert!(
                    mh.left > l.card.left && mh.right < l.card.right,
                    "{}×{}@{scale}: 静音命中区出卡片 {:?}",
                    w,
                    h,
                    mh
                );
            }
        }
    }

    /// 局部重绘区域：覆盖进度带 + 控制行整条（含音量组），不碰标题/歌词/Toast/卡片描边。
    #[test]
    fn card_partial_region_covers_progress_and_controls_only() {
        for (w, h) in PANELS {
            if h < MEDIA_MIN_PANEL_H {
                continue;
            }
            for scale in SCALES {
                let l = layout_r(w, h, scale).card;
                let r = card_partial_region(&l);
                // 1) 在卡片内、不碰描边。
                assert!(r.left > l.card.left && r.right < l.card.right, "{}×{}@{scale}: {:?}", w, h, r);
                assert!(r.top > l.card.top && r.bottom < l.card.bottom);
                // 2) 覆盖进度块与整条控制行（按钮 + 音量组）。
                for (name, rect) in [
                    ("progress_region", progress_region(&l)),
                    ("btn_prev", l.btn_prev),
                    ("btn_play", l.btn_play),
                    ("btn_next", l.btn_next),
                    ("btn_mute", l.btn_mute),
                    ("volume_track", l.volume_track),
                    ("volume_region", volume_region(&l)),
                ] {
                    assert!(
                        rect.left >= r.left - 0.01
                            && rect.right <= r.right + 0.01
                            && rect.top >= r.top - 0.01
                            && rect.bottom <= r.bottom + 0.01,
                        "{}×{}@{scale}: 局部区域未覆盖 {name} {:?} / {:?}",
                        w,
                        h,
                        rect,
                        r
                    );
                }
                // 3) 不擦到文字/封面/歌词框/Toast（它们不在局部重绘区域内）。
                for (name, other) in [
                    ("cover", l.cover),
                    ("title", l.title),
                    ("artist", l.artist),
                    ("lyrics", l.lyrics),
                    ("toast", l.toast),
                ] {
                    assert!(!r.overlaps(&other), "{}×{}@{scale}: 局部区域与 {name} 重叠", w, h);
                }
                // 4) 歌词框在区域上方（局部重绘不能擦掉歌词）。
                assert!(l.lyrics.bottom <= r.top + 0.01, "{}×{}@{scale}: 歌词框压到局部区域", w, h);
            }
        }
    }

    /// 音量组绘制范围：在控制行内、不与进度条/歌词/按钮相碰（局部重绘的保守外扩量）。
    #[test]
    fn volume_region_stays_inside_controls_row() {
        for (w, h) in PANELS {
            let l = layout_r(w, h, 1.0).card;
            let vr = volume_region(&l);
            assert!(vr.left > l.card.left && vr.right < l.card.right, "{}×{}: {:?}", w, h, vr);
            assert!(vr.top > l.card.top && vr.bottom < l.card.bottom);
            assert!(!vr.overlaps(&l.progress), "{}×{}: 音量绘制范围与进度条重叠", w, h);
            assert!(!vr.overlaps(&l.lyrics), "{}×{}: 音量绘制范围与歌词框重叠", w, h);
            // 喇叭/滑轨都在范围内。
            for (name, rect) in [("mute", l.btn_mute), ("track", l.volume_track)] {
                assert!(
                    rect.left >= vr.left - 0.01 && rect.right <= vr.right + 0.01,
                    "{}×{}: 音量范围未覆盖 {name}",
                    w,
                    h
                );
            }
            // 按钮在范围左侧（不会互相擦）。
            assert!(!vr.overlaps(&l.btn_next), "{}×{}: 音量范围与 ⏭ 重叠", w, h);
        }
    }

    /// 局部重绘键必须跟踪音量组的全部可视状态（音量/静音/置灰/拖动），且 f32 抖动要量化掉。
    #[test]
    fn partial_key_tracks_volume_group_state() {
        fn card(vol: VolumeView) -> CardData<'static> {
            CardData {
                title: "t",
                artist: "a",
                playing: false,
                position_ms: 0,
                duration_ms: 0,
                cover: None,
                cover_gen: 0,
                preview_ms: None,
                lyrics: None,
                volume: vol,
            }
        }
        let view = |volume: f32, muted: bool, available: bool, dragging: bool| VolumeView {
            available,
            volume,
            muted,
            dragging,
        };
        let base = card(view(0.5, false, true, false));
        assert_eq!(base.partial_key(), card(view(0.5, false, true, false)).partial_key());
        assert_ne!(base.partial_key(), card(view(0.6, false, true, false)).partial_key(), "音量变化");
        assert_ne!(base.partial_key(), card(view(0.5, true, true, false)).partial_key(), "静音切换");
        assert_ne!(base.partial_key(), card(view(0.5, false, false, false)).partial_key(), "置灰切换");
        assert_ne!(base.partial_key(), card(view(0.5, false, true, true)).partial_key(), "拖动高亮");
        // 量化：0.5001 ≈ 0.5（不因浮点抖动每帧重绘）；NaN 当 0。
        assert_eq!(
            base.partial_key(),
            card(view(0.5001, false, true, false)).partial_key(),
            "0.001 内的抖动不应触发重绘"
        );
        assert_eq!(card(view(f32::NAN, false, true, false)).partial_key().volume_q, 0);
    }

    /// 音量窄区域：在卡内、覆盖音量组、不碰进度/按钮/歌词/Toast，且显著小于整条区域。
    #[test]
    fn volume_paint_region_is_narrow_and_covers_volume_only() {
        for (w, h) in PANELS {
            for scale in SCALES {
                let l = layout_r(w, h, scale).card;
                let r = volume_paint_region(&l);
                let full = card_partial_region(&l);
                assert!(
                    r.left > l.card.left && r.right < l.card.right && r.top > l.card.top && r.bottom < l.card.bottom,
                    "{}×{}@{scale}: 窄区域出卡片 {:?}",
                    w,
                    h,
                    r
                );
                // 覆盖整个音量组（喇叭 + 滑轨 + knob 最坏外扩）。
                let vr = volume_region(&l);
                assert!(
                    vr.left >= r.left - 0.01
                        && vr.right <= r.right + 0.01
                        && vr.top >= r.top - 0.01
                        && vr.bottom <= r.bottom + 0.01,
                    "{}×{}@{scale}: 窄区域未覆盖音量组 {:?} / {:?}",
                    w,
                    h,
                    vr,
                    r
                );
                // 不碰进度条 / 左按钮 / 歌词 / Toast。
                assert!(!r.overlaps(&l.progress), "{}×{}@{scale}: 窄区域压到进度条", w, h);
                for (name, b) in [("prev", l.btn_prev), ("play", l.btn_play), ("next", l.btn_next)] {
                    assert!(!r.overlaps(&b), "{}×{}@{scale}: 窄区域压到 {name}", w, h);
                }
                assert!(!r.overlaps(&l.lyrics), "{}×{}@{scale}: 窄区域压到歌词框", w, h);
                assert!(!r.overlaps(&l.toast), "{}×{}@{scale}: 窄区域压到 Toast", w, h);
                // 面积至少比整条区域小 3 倍（否则没起到省成本的作用）。
                assert!(
                    r.width() * r.height() * 3.0 < full.width() * full.height(),
                    "{}×{}@{scale}: 窄区域 {:?} 不够窄（整条 {:?}）",
                    w,
                    h,
                    r,
                    full
                );
            }
        }
    }

    #[test]
    fn lyric_visible_lines_counts() {
        assert_eq!(lyric_visible_lines(73.0, 19.0, 4.0), 3, "627×261 的歌词框 → 3 行");
        assert_eq!(lyric_visible_lines(400.0, 19.0, 4.0), K_LYRIC_MAX_LINES, "大框最多 7 行（v0.5.9）");
        assert_eq!(lyric_visible_lines(17.0, 13.0, 2.0), 1, "小框至少 1 行");
        assert_eq!(lyric_visible_lines(60.0, 19.0, 4.0), 2);
        assert_eq!(lyric_visible_lines(0.0, 19.0, 4.0), 1, "零高度也返回 1（不 panic）");
    }

    // ------------------------------------------------------------ v0.5.9 自适应展开高度

    /// 媒体页：required 高度随歌词行数单调增长；按 required 高度布局后容量恰好 = 请求行数。
    #[test]
    fn required_height_media_fits_requested_lines() {
        let mut last = 0.0f32;
        for n in 1..=7usize {
            let h = required_height_media(640.0, n, 1.0);
            assert!(h > last, "required 高度必须随行数单调增长: n={n} h={h} last={last}");
            last = h;
            // 按 required 高度布局：标准档（非紧凑）且歌词框容量 >= n。
            let card = layout_r(640.0, h, 1.0).card;
            assert!(!card.compact, "required 高度不能落进紧凑档: n={n} h={h}");
            assert!(
                card.lyrics_visible >= n,
                "required 高度必须放得下 n 行: n={n} h={h} visible={}",
                card.lyrics_visible
            );
            // 再多 1 DIP 也不该突变（公式是精确反推的）。
            let fitted = layout_r(640.0, h + 1.0, 1.0).card;
            assert!(fitted.lyrics_visible >= n);
        }
        // 0 行 = 用 expanded_h 兜底（不缩小）。
        assert_eq!(required_height_media(640.0, 0, 1.0), 0.0);
        // 默认设置（3 行）的 required 低于默认展开高 320 → 默认面板尺寸不变。
        assert!(required_height_media(640.0, 3, 1.0) <= 320.0);
    }

    /// 消息页：required 高度随条数单调增长；按 required 高度布局后 visible_rows 恰好 = 请求条数。
    #[test]
    fn required_height_list_fits_requested_rows() {
        let mut last = 0.0f32;
        for n in 1..=5usize {
            let h = required_height_list(627.0, n, 1.0);
            assert!(h > last, "required 高度必须随条数单调增长: n={n} h={h} last={last}");
            last = h;
            let card = layout_r(627.0, h, 1.0).card.card;
            let l = layout_list_page(card, 1.0, 10);
            assert!(!l.compact, "required 高度不能落进紧凑档（否则标题隐藏）: n={n} h={h}");
            assert_eq!(l.visible_rows, n, "required 高度必须恰好显示 n 行: h={h}");
        }
        assert_eq!(required_height_list(627.0, 0, 1.0), 0.0);
        // 默认设置（3 条）的 required 低于默认展开高 320 → 默认面板尺寸不变。
        assert!(required_height_list(627.0, 3, 1.0) <= 320.0);
    }

    /// 自适应高度公式：base 是下限、required 只有更大才加长、整体 clamp 160..=520。
    #[test]
    fn adaptive_expanded_h_is_base_floor_and_clamped() {
        assert_eq!(adaptive_expanded_h(320.0, 0.0), 320.0, "内容为空 → base");
        assert_eq!(adaptive_expanded_h(320.0, 308.0), 320.0, "required 更小 → base（下限）");
        assert_eq!(adaptive_expanded_h(320.0, 420.0), 420.0, "required 更大 → 加长");
        assert_eq!(adaptive_expanded_h(160.0, 259.0), 259.0, "base 160 时按 required 加长");
        assert_eq!(adaptive_expanded_h(100.0, 0.0), K_PANEL_MIN_H, "下限 clamp 160");
        assert_eq!(adaptive_expanded_h(600.0, 0.0), K_PANEL_MAX_H, "上限 clamp 520");
        assert_eq!(adaptive_expanded_h(160.0, 900.0), K_PANEL_MAX_H, "required 超上限也 clamp");
    }

    /// 默认设置回归锚点：messages 3 / lyrics 3 / expanded_h 320 → 三个 tab 的自适应高度都 = 320，
    /// 面板尺寸必须与 v0.5.8 完全一致（玻璃门禁的前提）。
    #[test]
    fn default_settings_keep_v058_expanded_height() {
        let base = 320.0f32;
        // 消息页：3 条（--test-notices-demo 恰好 3 条假数据）。
        assert_eq!(adaptive_expanded_h(base, required_height_list(640.0, 3, 1.0)), 320.0);
        // 媒体页：3 行歌词。
        assert_eq!(adaptive_expanded_h(base, required_height_media(640.0, 3, 1.0)), 320.0);
        // 待办/空列表：不参与自适应 → required 0。
        assert_eq!(adaptive_expanded_h(base, required_height_list(640.0, 0, 1.0)), 320.0);
        // 媒体页无媒体会话 / 无歌词：同样 required 0。
        assert_eq!(adaptive_expanded_h(base, required_height_media(640.0, 0, 1.0)), 320.0);
    }

    /// 歌词可见行数按设置上限收紧（几何不变，多余空间留空）。
    #[test]
    fn cap_lyrics_visible_honors_setting() {
        // 默认展开面板（640×320）的歌词容量在 5 行以上；设置 3 → 只显示 3。
        let card = layout_r(640.0, 320.0, 1.0).card;
        assert!(card.lyrics_visible >= 3);
        let capped = cap_lyrics_visible(card.clone(), 3);
        assert_eq!(capped.lyrics_visible, 3);
        assert_eq!(capped.lyrics, card.lyrics, "裁行数不改歌词框几何");
        // 设置比容量大 → 保持容量（面板已经按 required 加长，容量 >= 设置值）。
        let tall = layout_r(640.0, required_height_media(640.0, 7, 1.0), 1.0).card;
        assert_eq!(cap_lyrics_visible(tall, 7).lyrics_visible, 7);
        // 越界（0）兜底为 1，不 panic。
        assert_eq!(cap_lyrics_visible(card, 0).lyrics_visible, 1);
    }

    #[test]
    fn lyrics_window_centers_active_line() {
        let lines: Vec<LyricRenderLine<'_>> = (0..10)
            .map(|i| LyricRenderLine {
                start_ms: i * 1000,
                end_ms: (i + 1) * 1000,
                text: "line",
                words: &[],
            })
            .collect();
        let view = |active: usize| LyricsView {
            lines: &lines,
            active,
            synced: true,
            pos_ms: 0,
            center_row: f32::NAN,
        };
        assert_eq!(view(0).target_center_row(3), 1.0, "首行贴顶：中心行 = half");
        assert_eq!(view(1).target_center_row(3), 1.0);
        assert_eq!(view(5).target_center_row(3), 5.0, "中间行居中");
        assert_eq!(view(9).target_center_row(3), 8.0, "末行贴底");
        assert_eq!(view(0).target_center_row(5), 2.0);
        assert_eq!(view(5).target_center_row(5), 5.0);
        // 内容不足一屏：整体居中（不抖动）。
        let two: Vec<LyricRenderLine<'_>> = (0..2)
            .map(|i| LyricRenderLine {
                start_ms: i * 1000,
                end_ms: (i + 1) * 1000,
                text: "x",
                words: &[],
            })
            .collect();
        let v2 = LyricsView { lines: &two, active: 0, synced: true, pos_ms: 0, center_row: f32::NAN };
        assert_eq!(v2.target_center_row(7), 0.5, "2 行在 7 行窗口里整体居中");
        assert_eq!(v2.target_center_row(1), 0.0, "窗口 1 行时中心行 = 当前行（无法居中）");
        // 空歌词 / 越界 active 不 panic。
        let empty: Vec<LyricRenderLine<'_>> = Vec::new();
        let v = LyricsView { lines: &empty, active: 99, synced: false, pos_ms: 0, center_row: f32::NAN };
        assert_eq!(v.target_center_row(3), 0.0);
        assert_eq!(v.effective_center_row(3), 0.0);
        assert!(v.active_line().is_none());
        assert_eq!(v.active_wipe_chars(), 0.0);
    }

    /// v0.5.13 逐字擦除：词级 / 行级两种数据都要按时间正确推进。
    #[test]
    fn lyrics_wipe_chars_word_and_line_level() {
        let w = |s: u64, e: u64, t: &'static str| LyricRenderWord { start_ms: s, end_ms: e, text: t };
        // 行级：字符 4 个（"一二三四"），时间 1000..3000 → 2000ms = 50% → 2 字符。
        let line = LyricRenderLine {
            start_ms: 1000,
            end_ms: 3000,
            text: "一二三四",
            words: &[],
        };
        assert_eq!(line_wipe_chars(&line, 0), 0.0);
        assert_eq!(line_wipe_chars(&line, 1000), 0.0);
        assert!((line_wipe_chars(&line, 2000) - 2.0).abs() < 1e-4, "50% → 2 字符");
        assert!((line_wipe_chars(&line, 2500) - 3.0).abs() < 1e-4, "75% → 3 字符");
        assert_eq!(line_wipe_chars(&line, 3000), 4.0);
        assert_eq!(line_wipe_chars(&line, 99_999), 4.0, "过行尾 → 全亮");
        // end<=start 的兜底：已开始即全亮（不除零）。
        let zero = LyricRenderLine { start_ms: 1000, end_ms: 1000, text: "ab", words: &[] };
        assert_eq!(line_wipe_chars(&zero, 1000), 2.0);
        // 词级："一二"/"三四" 各 2 字符，0..1000 / 1000..2000。
        let words = [w(0, 1000, "一二"), w(1000, 2000, "三四")];
        let wl = LyricRenderLine { start_ms: 0, end_ms: 2000, text: "一二三四", words: &words };
        assert_eq!(line_wipe_chars(&wl, 0), 0.0);
        assert!((line_wipe_chars(&wl, 500) - 1.0).abs() < 1e-4, "第 1 词 50% → 1 字符");
        assert!((line_wipe_chars(&wl, 1000) - 2.0).abs() < 1e-4, "第 2 词开始 → 2 字符");
        assert!((line_wipe_chars(&wl, 1500) - 3.0).abs() < 1e-4, "第 2 词 50% → 3 字符");
        assert_eq!(line_wipe_chars(&wl, 2000), 4.0);
        assert_eq!(line_wipe_chars(&wl, 2500), 4.0);
        // 数据异常（词字符数 ≠ 行字符数）→ 退化行级比例，不 panic。
        let bad_words = [w(0, 1000, "一二三")];
        let bad = LyricRenderLine { start_ms: 0, end_ms: 1000, text: "一二三四", words: &bad_words };
        assert!((line_wipe_chars(&bad, 500) - 2.0).abs() < 1e-4, "退化行级 50%");
        // 空行文本：0。
        let empty = LyricRenderLine { start_ms: 0, end_ms: 100, text: "", words: &[] };
        assert_eq!(line_wipe_chars(&empty, 50), 0.0);
        // 词 start/end 逆序（数据异常）→ 该词按瞬间完成处理，不 panic、不倒退。
        let rev = [w(500, 400, "ab")];
        let rl = LyricRenderLine { start_ms: 0, end_ms: 1000, text: "ab", words: &rev };
        assert!((0.0..=2.0).contains(&line_wipe_chars(&rl, 450)));
    }

    /// v0.12.0 逐字滚动回归（真实 QRC 样本《蒙娜丽莎的眼泪》第 14136ms 行）：
    /// 1) 词时间不均匀（莎 1959ms / 笑 1100ms，而前面单字 140~270ms）；
    /// 2) 同一句内不同词切换（15000 在「蒙」、17000 在「莎」→ 擦除位置不同）；
    /// 3) 行末收尾（到 end_ms / 过行尾 → 全亮，不越界）；
    /// 4) 词覆盖不匹配 → 退化行级平均（旧行为），不 panic。
    #[test]
    fn lyrics_wipe_chars_uneven_word_times_switch_and_line_end() {
        let w = |s: u64, e: u64, t: &'static str| LyricRenderWord { start_ms: s, end_ms: e, text: t };
        // 时间取自真实 QRC（QQ 音乐《蒙娜丽莎的眼泪》）：text = Σ词文本 = "你看到了蒙娜丽莎的微笑"。
        let words = [
            w(14_136, 14_276, "你"),
            w(14_276, 14_446, "看"),
            w(14_446, 14_676, "到"),
            w(14_676, 14_946, "了"),
            w(14_946, 15_166, "蒙"),
            w(15_166, 15_416, "娜"),
            w(15_416, 15_676, "丽"),
            w(15_676, 17_635, "莎"),
            w(17_635, 17_835, "的"),
            w(17_835, 18_545, "微"),
            w(18_545, 19_645, "笑"),
        ];
        let line = LyricRenderLine { start_ms: 14_136, end_ms: 19_645, text: "你看到了蒙娜丽莎的微笑", words: &words };

        // 词切换：15000 在「蒙」(14946..15166)：前 4 字 + (15000-14946)/220 = 4.245；
        // 17000 在「莎」(15676..17635)：前 7 字 + (17000-15676)/1959 = 7.676。
        let a = line_wipe_chars(&line, 15_000);
        let b = line_wipe_chars(&line, 17_000);
        assert!((a - 4.245).abs() < 0.01, "15000ms → wipe={a}（应 4.25，词级精确）");
        assert!((b - 7.676).abs() < 0.01, "17000ms → wipe={b}（应 7.68，词级精确）");
        assert!(b > a + 3.0, "同一句内不同词：擦除位置必须明显推进");

        // 同一长词「莎」内；词级按词时长推进（7.164），不同于行级平均（(16000-14136)/5509*11=3.72）。
        let mid = line_wipe_chars(&line, 16_000);
        assert!((mid - 7.164).abs() < 0.01, "16000ms → wipe={mid}");
        let line_only = LyricRenderLine { start_ms: 14_136, end_ms: 19_645, text: "你看到了蒙娜丽莎的微笑", words: &[] };
        let avg = line_wipe_chars(&line_only, 16_000);
        assert!((avg - 3.72).abs() < 0.05, "行级平均 → wipe={avg}（旧行为）");
        assert!((mid - avg).abs() > 3.0, "词级 7.16 vs 行级 3.72：两帧肉眼可见差异");

        // 词边界：正好在「莎」开始 → 前 7 字整；正好在「的」开始 → 8 字整。
        assert!((line_wipe_chars(&line, 15_676) - 7.0).abs() < 1e-4);
        assert!((line_wipe_chars(&line, 17_635) - 8.0).abs() < 1e-4);
        // 行末收尾：行尾 / 过行尾 / 远超 → 全部 11 字；非法 end<=start 不除零。
        assert!((line_wipe_chars(&line, 19_645) - 11.0).abs() < 1e-4);
        assert!((line_wipe_chars(&line, 99_999) - 11.0).abs() < 1e-4);
        let degenerate = LyricRenderLine { start_ms: 0, end_ms: 0, text: "一二", words: &[] };
        assert_eq!(line_wipe_chars(&degenerate, 1), 2.0, "end<=start 的异常行不能卡在 0");

        // 词覆盖不匹配（故意少一个词「笑」）→ 退化行级平均，不 panic、不越界。
        let bad = LyricRenderLine { start_ms: 14_136, end_ms: 19_645, text: "你看到了蒙娜丽莎的微笑", words: &words[..10] };
        let bad_avg = line_wipe_chars(&bad, 16_000);
        assert!((bad_avg - avg).abs() < 1e-3, "词覆盖不全 → 行级平均 {}（实际 {bad_avg}）", avg);
    }

    // ---------------------------------------------------------- 功能栏命中

    #[test]
    fn function_bar_geometry_and_hit() {
        let p = layout_r(627.0, 261.0, 1.0);
        let bar = &p.bar;
        // v0.22：wrapper 按 4 个内置 tab 布局；TABS 仍为 5 项静态回退表（Plugins 不固定占槽）。
        assert_eq!(bar.tab_count, K_BUILTIN_TABS, "可见真实 tab 数 = 4 内置");
        assert_eq!(bar.total_tabs, K_BUILTIN_TABS);
        assert!(!bar.has_more);
        // v0.5.10：按面板圆角自适应内缩（627×261 → radius 57.42 DIP）。
        let r = crate::params::make_expanded_for(261.0, 1.0).radius;
        let left_inset = control_inset_x(r, 6.0, K_FUNC_PAD_X, K_CORNER_GAP_DIP);
        let right_inset = control_inset_x(r, 8.0, K_FUNC_PAD_X, K_CORNER_GAP_DIP);
        assert!((left_inset - 25.49).abs() < 0.02, "left_inset={left_inset}");
        assert!((right_inset - 22.24).abs() < 0.02, "right_inset={right_inset}");
        assert!((bar.left_inset - left_inset).abs() < 1e-3);
        assert!((bar.right_inset - right_inset).abs() < 1e-3);
        assert_eq!(bar.slot_count, K_BUILTIN_TABS, "默认容量够，4 个内置 tab 全显示");
        assert!(!bar.overflow);
        assert_eq!(bar.tab_gap, K_TAB_GAP, "v0.22：间距恒 10，不再缩到 6");
        assert!((bar.tabs[0].left - 25.0).abs() < 0.01, "tab0 left={}", bar.tabs[0].left);
        assert!((bar.tabs[3].left - 151.0).abs() < 0.01, "tab3 left={}", bar.tabs[3].left);
        assert_eq!(bar.tabs[4], Rect::default(), "第 5 槽不再固定占位（TABS 第 5 项仅回退 glyph）");
        assert_eq!(bar.more, Rect::default());
        assert!(
            (bar.btn_settings.right - (627.0 - right_inset)).abs() < 0.51,
            "settings right={}",
            bar.btn_settings.right
        );
        assert!((bar.btn_reset.right - (bar.btn_settings.left - 8.0)).abs() < 0.01);
        // v0.22：4 个内置真实 tab 全部可命中；没有「…」也没有空槽。
        for i in 0..K_BUILTIN_TABS {
            assert_eq!(
                panel_hit(&p, bar.tabs[i].center_x(), bar.tabs[i].center_y()),
                Some(PanelHit::Tab(i)),
                "槽 {i} 必须可点"
            );
        }
        for i in K_BUILTIN_TABS..K_TAB_SLOTS {
            assert_eq!(bar.tabs[i], Rect::default());
            assert_eq!(
                panel_hit(&p, bar.tabs[i].center_x(), bar.tabs[i].center_y()),
                None,
                "未布局槽 {i} 不可点"
            );
        }
        assert_eq!(
            panel_hit(&p, bar.btn_settings.center_x(), bar.btn_settings.center_y()),
            Some(PanelHit::Settings)
        );
        assert_eq!(panel_hit(&p, bar.btn_reset.center_x(), bar.btn_reset.center_y()), Some(PanelHit::Reset));
        // 功能区空白处 → None（不会误触发）。
        assert_eq!(panel_hit(&p, bar.tabs[2].right + 5.0, bar.tabs[2].center_y()), None);
        assert_eq!(panel_hit(&p, bar.btn_reset.center_x(), bar.bar.bottom + 4.0), None);
        // 命中区外扩 2 DIP。
        assert_eq!(
            panel_hit(&p, bar.tabs[0].right + 1.0, bar.tabs[0].center_y()),
            Some(PanelHit::Tab(0)),
            "槽位命中区外扩 2 DIP"
        );
    }

    #[test]
    fn panel_hit_never_returns_empty_slots_or_overlaps_actions() {
        for (w, h) in PANELS {
            let p = layout_r(w, h, 1.0);
            let bar = &p.bar;
            for i in bar.tab_count..K_TAB_SLOTS {
                let r = bar.tabs[i];
                // 未布局槽（含被隐藏的真实 tab）中心/四角都不可点。
                for (x, y) in [(r.left, r.top), (r.right, r.bottom), (r.center_x(), r.center_y())] {
                    assert_eq!(panel_hit(&p, x, y), None, "{}×{}: 未布局槽不可点", w, h);
                }
            }
            // wrapper total=4：PANELS 的尺寸都容得下 4 个内置 tab（无「…」）。
            assert_eq!(bar.tab_count, K_BUILTIN_TABS, "{w}×{h}");
            assert!(!bar.has_more, "{w}×{h}");
            assert_eq!(panel_hit(&p, bar.btn_settings.center_x(), bar.btn_settings.center_y()), Some(PanelHit::Settings));
            assert_eq!(panel_hit(&p, bar.btn_reset.center_x(), bar.btn_reset.center_y()), Some(PanelHit::Reset));
        }
    }

    /// v0.22：动态容量公式实测表（radius=40、h≈260；用户口径 627→8 / 400→4 / 700→9 / 800→10）。
    #[test]
    fn dynamic_tab_capacity_formula_matches_user_table() {
        for (w, capacity) in [(627.0f32, 8usize), (400.0, 4), (700.0, 9), (800.0, 10)] {
            // total=32 强制溢出：slot_count = capacity，tab_count = capacity-1。
            let p = layout_tabs(w, 260.0, 1.0, 40.0, K_TAB_SLOTS);
            let bar = &p.bar;
            assert_eq!(bar.slot_count, capacity, "{w} DIP：capacity");
            assert_eq!(bar.tab_count, capacity - 1, "{w} DIP：visible_real = capacity-1");
            assert!(bar.has_more, "{w} DIP：32 tabs 必溢出");
            assert_eq!(bar.total_tabs, K_TAB_SLOTS);
            assert_eq!(bar.tab_gap, 10.0, "{w} DIP：间距恒 10");
            assert!(!bar.overflow, "{w} DIP：容量公式保证放得下");
            // 「…」紧接最后一个可见真实 tab：left = left_inset + visible_real*42（DIP，允许 snap ±0.51）。
            assert!(
                (bar.more.left - (bar.left_inset + bar.tab_count as f32 * 42.0)).abs() <= 0.51,
                "{w} DIP：more.left={} tab_count={} left_inset={}",
                bar.more.left,
                bar.tab_count,
                bar.left_inset
            );
            assert!((bar.more.width() - 32.0).abs() < 0.01);
            assert_eq!(bar.more.top, bar.tabs[0].top, "{w} DIP：more 与 tab 同 top");
            // total == capacity → 不溢出，全部真实 tab 显示，无「…」。
            let exact = layout_tabs(w, 260.0, 1.0, 40.0, capacity);
            assert!(!exact.bar.has_more, "{w} DIP：total=capacity 不 more");
            assert_eq!(exact.bar.tab_count, capacity);
            assert_eq!(exact.bar.slot_count, capacity);
            assert_eq!(exact.bar.more, Rect::default());
            // total == capacity+1 → 溢出：capacity-1 真实 + 1 个「…」。
            let over = layout_tabs(w, 260.0, 1.0, 40.0, capacity + 1);
            assert!(over.bar.has_more, "{w} DIP：total=capacity+1 → more");
            assert_eq!(over.bar.tab_count, capacity - 1);
            assert_eq!(over.bar.slot_count, capacity);
            assert_eq!(over.bar.tabs[capacity - 1], Rect::default(), "隐藏的真实 tab 不布局");
            // 可见真实 tab 的间距 = 10（不缩到 6；pitch 42）。
            for i in 0..over.bar.tab_count.saturating_sub(1) {
                let gap = over.bar.tabs[i + 1].left - over.bar.tabs[i].right;
                assert!((gap - 10.0).abs() < 0.01, "{w} DIP：tab {i}→{} gap={gap}", i + 1);
            }
            assert_eq!(
                panel_hit(&over, over.bar.more.center_x(), over.bar.more.center_y()),
                Some(PanelHit::More),
                "{w} DIP：「…」可点"
            );
        }
        assert_eq!(PanelHit::More.as_str(), "more");
        assert_eq!(PanelHover::More.code(), 3);
        assert_eq!(PanelHover::Tab(0).code(), 10);
    }

    /// v0.22：radius（随面板高变化）会改变可用宽度→容量；627 在 radius=40 为 8，在默认 57.42 为 7。
    #[test]
    fn dynamic_capacity_depends_on_radius_and_total_4_is_legacy_wrapper() {
        let r40 = layout_tabs(627.0, 260.0, 1.0, 40.0, K_TAB_SLOTS);
        assert_eq!(r40.bar.slot_count, 8);
        let r_default = crate::params::make_expanded_for(261.0, 1.0).radius;
        assert!((r_default - 57.42).abs() < 0.02);
        let r57 = layout_tabs(627.0, 261.0, 1.0, r_default, K_TAB_SLOTS);
        assert_eq!(r57.bar.slot_count, 7, "radius 变大 → 可用宽度变小 → 容量 8→7");
        assert_eq!(r57.bar.tab_count, 6);
        assert!(r57.bar.has_more);
        // 0 个插件：main 传 total=4 → 只有 4 个内置 tab，不出现「…」，不显示空插件占位。
        for w in [400.0f32, 627.0, 640.0, 800.0, 1200.0] {
            let p4 = layout_tabs(w, 260.0, 1.0, 40.0, K_BUILTIN_TABS);
            assert_eq!(p4.bar.tab_count, 4, "{w}: 4 内置");
            assert_eq!(p4.bar.slot_count, 4, "{w}: 无空占位");
            assert!(!p4.bar.has_more, "{w}");
            assert_eq!(p4.bar.total_tabs, 4);
            assert_eq!(p4.bar.more, Rect::default());
            // wrapper total=4 与旧 layout 逐位一致。
            assert_eq!(layout(w, 260.0, 1.0, 40.0), p4, "{w}: layout() == layout_tabs(...,4)");
            // 4 内置 + 1 插件：400 只有容量 4 → 3 真实 +「…」；更宽处容量≥5 → 5 个全显示。
            let p5 = layout_tabs(w, 260.0, 1.0, 40.0, 5);
            assert_eq!(p5.bar.total_tabs, 5);
            if w < 401.0 {
                assert!(p5.bar.has_more);
                assert_eq!((p5.bar.tab_count, p5.bar.slot_count), (3, 4), "400：4 内置+1 插件 → 3+…");
            } else {
                assert_eq!(p5.bar.tab_count, 5, "{w}: 容量≥5 时 4 内置+1 插件全显示");
                assert!(!p5.bar.has_more);
            }
        }
    }

    // ---------------------------------------------------------- 命中测试

    /// 卡片命中包装（与 `media_card::hit` 同名，避免测试里与 `CardHit` 混淆）。
    fn media_hit(l: &CardLayout, x: f32, y: f32) -> Option<CardHit> {
        hit(l, x, y)
    }

    #[test]
    fn hit_buttons_and_background() {
        for (w, h) in PANELS {
            if h < MEDIA_MIN_PANEL_H {
                continue;
            }
            let l = layout_r(w, h, 1.0).card;
            assert_eq!(
                media_hit(&l, l.btn_play.center_x(), l.btn_play.center_y()),
                Some(CardHit::PlayPause),
                "{}×{}: 播放按钮中心必须命中",
                w,
                h
            );
            assert_eq!(media_hit(&l, l.btn_prev.center_x(), l.btn_prev.center_y()), Some(CardHit::Prev));
            assert_eq!(media_hit(&l, l.btn_next.center_x(), l.btn_next.center_y()), Some(CardHit::Next));
            // 按钮间隙 / 卡片背景 / 封面 / 歌词框 / 面板外 → None（不收起、可拖拽）。
            let gap_x = (l.btn_prev.right + l.btn_play.left) * 0.5;
            let gap_y = l.btn_play.center_y();
            assert_eq!(media_hit(&l, gap_x, gap_y), None, "{}×{}: 按钮间隙不命中", w, h);
            // 按钮与右侧音量组之间的空白 → None（不误命中音量/静音）。
            let vol_gap_x = (l.btn_next.right + l.btn_mute.left) * 0.5;
            assert_eq!(
                media_hit(&l, vol_gap_x, l.btn_mute.center_y()),
                None,
                "{}×{}: 按钮与音量组间隙不命中",
                w,
                h
            );
            assert_eq!(media_hit(&l, l.cover.center_x(), l.cover.center_y()), None, "封面是卡片背景");
            assert_eq!(media_hit(&l, l.title.center_x(), l.title.center_y()), None, "标题是卡片背景");
            assert_eq!(media_hit(&l, l.lyrics.center_x(), l.lyrics.center_y()), None, "歌词框是卡片背景");
            assert_eq!(media_hit(&l, 0.0, 0.0), None, "面板外不命中");
        }
    }

    #[test]
    fn hit_covers_hit_pad_but_not_neighbors() {
        let l = layout_r(627.0, 261.0, 1.0).card;
        // 视觉边界外 3 DIP（在 4 DIP 命中区内）→ 仍命中。
        assert_eq!(media_hit(&l, l.btn_play.right + 3.0, l.btn_play.center_y()), Some(CardHit::PlayPause));
        // 超出命中区 → None。
        assert_eq!(media_hit(&l, l.btn_play.right + K_BTN_HIT_PAD + 1.0, l.btn_play.center_y()), None);
        // 放大后的命中区也不能互相串（间距 10/8 > 2×4 的按钮命中区）。
        assert_eq!(
            media_hit(&l, (l.btn_play.right + l.btn_next.left) * 0.5, l.btn_play.center_y()),
            None,
            "play/next 命中区之间必须留空"
        );
    }

    // ---------------------------------------------------------- 进度

    #[test]
    fn progress_fill_ratio_and_clamp() {
        let l = layout_r(627.0, 261.0, 1.0).card;
        let track = l.progress;
        let zero = progress_fill(&l, 0, 180_000);
        assert!((zero.width() - 0.0).abs() < 0.01);
        let half = progress_fill(&l, 90_000, 180_000);
        assert!((half.width() - track.width() * 0.5).abs() < 0.51);
        let full = progress_fill(&l, 180_000, 180_000);
        assert!((full.width() - track.width()).abs() < 0.01);
        // 越界（position > duration）夹住；duration=0（直播）画空。
        let over = progress_fill(&l, 999_000, 180_000);
        assert!((over.width() - track.width()).abs() < 0.01);
        assert_eq!(progress_fill(&l, 5000, 0).width(), 0.0);
        // 填充高度 = 轨道高度。
        assert!((half.height() - track.height()).abs() < 0.01);
    }

    #[test]
    fn progress_region_covers_track_without_touching_neighbors() {
        for (w, h) in PANELS {
            if h < MEDIA_MIN_PANEL_H {
                continue;
            }
            let l = layout_r(w, h, 1.0).card;
            let r = progress_region(&l);
            assert!(r.left <= l.progress.left - 3.5 && r.right >= l.progress.right + 3.5, "圆点不被裁");
            assert!(r.top <= l.progress.top - 1.0 && r.bottom >= l.progress.bottom + 1.0, "拖动加粗轨道不被裁");
            // 区域必须在卡片内（不能擦到圆角描边）。
            assert!(r.left > l.card.left && r.right < l.card.right, "{}×{}: {:?}", w, h, r);
            assert!(r.top > l.card.top && r.bottom < l.card.bottom);
            // 不能擦到其它元素（局部重绘只重画进度块）。
            for (name, other) in content_rects(&l) {
                if name == "progress" {
                    continue;
                }
                assert!(!r.overlaps(&other), "{}×{}: 进度局部重绘区域与 {name} 重叠", w, h);
            }
            assert!(!r.overlaps(&l.toast), "{}×{}: 进度局部重绘区域与 Toast 重叠", w, h);
        }
    }

    #[test]
    fn progress_region_covers_hint() {
        // 提示/Toast 在进度条上方 → 与局部重绘区域不重叠（提示不会在 2Hz 局部重绘里被擦掉）。
        for (w, h) in PANELS {
            if h < MEDIA_MIN_PANEL_H {
                continue;
            }
            let l = layout_r(w, h, 1.0).card;
            let r = progress_region(&l);
            assert!(l.toast.bottom <= r.top, "{}×{}: Toast {:?} 与进度区域 {:?} 重叠", w, h, l.toast, r);
            assert!(l.lyrics.bottom <= r.top, "{}×{}: 歌词框与进度区域重叠", w, h);
        }
    }

    #[test]
    fn hit_progress_track_and_pad() {
        for (w, h) in PANELS {
            let l = layout_r(w, h, 1.0).card;
            assert_eq!(
                media_hit(&l, l.progress.center_x(), l.progress.center_y()),
                Some(CardHit::Progress),
                "{}×{}: 进度条中心必须命中",
                w,
                h
            );
            // 上下各外扩 4 DIP 仍命中（轨道只有 3~4 DIP 高）。
            assert_eq!(
                media_hit(&l, l.progress.center_x(), l.progress.top - K_PROGRESS_HIT_PAD + 0.5),
                Some(CardHit::Progress)
            );
            assert_eq!(
                media_hit(&l, l.progress.center_x(), l.progress.bottom + K_PROGRESS_HIT_PAD - 0.5),
                Some(CardHit::Progress)
            );
            // 再远 → 不能还是进度条（新布局进度条离控制按钮更近，可能命中按钮的
            // 外扩命中区；关键性质是"不再被进度条抢走"）。
            assert_ne!(
                media_hit(&l, l.progress.center_x(), l.progress.bottom + K_PROGRESS_HIT_PAD + 2.0),
                Some(CardHit::Progress),
                "{}×{}: 进度条外扩之外不应命中进度条",
                w,
                h
            );
            // 按钮仍然优先，不会被进度条抢走。
            assert_eq!(media_hit(&l, l.btn_play.center_x(), l.btn_play.center_y()), Some(CardHit::PlayPause));
        }
    }

    #[test]
    fn position_from_x_clamps_and_maps() {
        let l = layout_r(627.0, 261.0, 1.0).card;
        let track = l.progress;
        assert_eq!(position_from_x(track, track.left - 50.0, 180_000), 0, "左越界 → 0");
        assert_eq!(position_from_x(track, track.right + 50.0, 180_000), 180_000, "右越界 → duration");
        assert_eq!(position_from_x(track, track.center_x(), 180_000), 90_000, "中点 → 50%");
        assert_eq!(position_from_x(track, track.left, 180_000), 0);
        assert_eq!(position_from_x(track, track.right, 180_000), 180_000);
        // duration=0（直播/无时间轴）→ 0；轨道宽度 0 → 0（不 panic、不除零）。
        assert_eq!(position_from_x(track, track.center_x(), 0), 0);
        assert_eq!(position_from_x(Rect::new(10.0, 0.0, 10.0, 4.0), 10.0, 180_000), 0);
        // 单调：x 越大目标越大（拖动跟手）。
        let mut prev = 0;
        for i in 0..=10 {
            let x = track.left + track.width() * (i as f32 / 10.0);
            let ms = position_from_x(track, x, 180_000);
            assert!(ms >= prev, "x 增大时目标不能倒退: {ms} < {prev}");
            prev = ms;
        }
    }

    #[test]
    fn card_radius_is_concentric_with_panel() {
        // 用户实际 627×261：面板 radius = 55 × 261/250 = 57.42 DIP → 卡片 = 57.42 − 20 = 37.42。
        assert!((card_radius_dip(57.42) - 37.42).abs() < 1e-3);
        // 参考默认 640×320 CSS：面板 radius 70.4 DIP → 卡片 50.4 DIP。
        assert!((card_radius_dip(70.4) - 50.4).abs() < 1e-3);
        // 小面板也不会低于下限（12 DIP）。
        assert_eq!(card_radius_dip(30.0), K_CARD_RADIUS_MIN_DIP);
        assert_eq!(card_radius_dip(0.0), K_CARD_RADIUS_MIN_DIP);
        // 1.5 倍 DPI 只是 device 缩放，DIP 口径不变。
        assert!((card_radius_dip(57.42).to_bits()) == (37.42f32).to_bits());
    }

    #[test]
    fn cover_radius_is_fraction_of_card_radius() {
        let card = card_radius_dip(57.42); // 37.42
        let cover = cover_radius_dip(card);
        assert!((cover - 20.581).abs() < 1e-3);
        // 封面烘焙常量校准点：104 DIP 标准封面 × 0.2126 ≈ 22.1 DIP（与布局圆角同一量级）。
        assert!((104.0 * K_COVER_CORNER_RATIO - cover).abs() < 2.0);
        // 圆角不能超过封面半边长（否则四角弧相交）。
        assert!(cover < K_COVER_STANDARD_MAX * 0.5);
    }

    // ---------------------------------------------------------- v0.10.1 下角 offset 曲线 / 整卡轮廓

    /// 外框 squircle 左下角上一点（θ=0 左切点 → θ=π/2 底切点；面板局部 (x_p, y_b)）。
    fn outer_squircle_point(radius: f32, n: f32, theta: f32) -> (f32, f32) {
        let u = radius * theta.cos().max(0.0).powf(2.0 / n);
        let v = radius * theta.sin().max(0.0).powf(2.0 / n);
        (radius - u, radius - v)
    }

    /// 点 (x_p, y_b) 到面板左下角外轮廓（squircle 角弧 + 左直边 + 底直边）的最近距离。
    fn dist_to_panel_corner(radius: f32, n: f32, x: f32, y_b: f32) -> f32 {
        let mut best = f32::INFINITY;
        const M: usize = 4000;
        for i in 0..=M {
            let th = (i as f32 / M as f32) * std::f32::consts::FRAC_PI_2;
            let (ox, oy) = outer_squircle_point(radius, n, th);
            let d = ((x - ox).powi(2) + (y_b - oy).powi(2)).sqrt();
            if d < best {
                best = d;
            }
        }
        // 左直边 x = 0（y_b ≥ R）：最近点 (0, max(y_b, R))。
        let left_y = y_b.max(radius);
        best = best.min(((x - 0.0).powi(2) + (y_b - left_y).powi(2)).sqrt());
        // 底直边 y_b = 0（x ≥ R）：最近点 (max(x, R), 0)。
        let bot_x = x.max(radius);
        best = best.min(((x - bot_x).powi(2) + (y_b - 0.0).powi(2)).sqrt());
        best
    }

    #[test]
    fn bottom_corner_offset_endpoints_distance_and_monotonic() {
        let n = crate::params::K_SQUIRCLE;
        for r in [36.5f32, 41.76, 46.98, 47.0, 57.42, 70.4, 100.0] {
            let pts = bottom_corner_offset_points(r, K_CARD_INSET_DIP, n, K_CARD_BOTTOM_STEPS);
            assert_eq!(pts.len(), K_CARD_BOTTOM_STEPS + 1);
            assert!(K_CARD_BOTTOM_STEPS >= 48, "下角折线每角至少 48 段");
            // 端点：左切点 (20, R)、底切点 (R, 20)（映射不加第二遍 inset）。
            assert!(
                (pts[0].0 - 20.0).abs() < 1e-4 && (pts[0].1 - r).abs() < 1e-4,
                "R={r} start={:?}",
                pts[0]
            );
            let last = *pts.last().unwrap();
            assert!(
                (last.0 - r).abs() < 1e-4 && (last.1 - 20.0).abs() < 1e-4,
                "R={r} end={last:?}"
            );
            // 法向距离 ≡ 20 DIP（多处采样；最近距离，容差 0.06 DIP）。
            for k in 0..=32 {
                let p = pts[k * K_CARD_BOTTOM_STEPS / 32];
                let d = dist_to_panel_corner(r, n, p.0, p.1);
                assert!((d - 20.0).abs() < 0.06, "R={r} k={k} p={p:?} d={d}");
            }
            // 单调：x 递增、y_b 递减（无回摆）。
            for w in pts.windows(2) {
                assert!(w[1].0 >= w[0].0 - 1e-5, "R={r} x 回摆: {:?} -> {:?}", w[0], w[1]);
                assert!(w[1].1 <= w[0].1 + 1e-5, "R={r} y_b 回摆: {:?} -> {:?}", w[0], w[1]);
            }
            // 凸弧（相邻线段叉积同号）→ 无自交。
            for w in pts.windows(3) {
                let (a, b, c) = (w[0], w[1], w[2]);
                let cross = (b.0 - a.0) * (c.1 - b.1) - (b.1 - a.1) * (c.0 - b.0);
                assert!(cross >= -1e-4, "R={r} 凹/回摆: {a:?} {b:?} {c:?} cross={cross}");
            }
        }
    }

    #[test]
    fn bottom_corner_offset_n2_equals_old_circle_corner() {
        // n=2 时 offset 必须逐点等于旧 D2D 圆形圆角（圆心 (R,R)、半径 R−d）。
        for r in [36.5f32, 46.98, 57.42, 70.4, 100.0] {
            let d = 20.0f32;
            let steps = K_CARD_BOTTOM_STEPS;
            let pts = bottom_corner_offset_points(r, d, 2.0, steps);
            for (i, p) in pts.iter().enumerate() {
                let th = (i as f32 / steps as f32) * std::f32::consts::FRAC_PI_2;
                let exp = (r - (r - d) * th.cos(), r - (r - d) * th.sin());
                assert!(
                    (p.0 - exp.0).abs() < 1e-3 && (p.1 - exp.1).abs() < 1e-3,
                    "R={r} i={i}: {p:?} vs {exp:?}"
                );
            }
        }
    }

    #[test]
    fn small_radius_uses_effective_radius_fallback() {
        // R<36.5 → R_eff=36.5；R≥36.5 保持原值（用户实际 41.76/46.98 均走精确 offset）。
        assert_eq!(effective_outer_radius(30.0), K_CARD_BOTTOM_OFFSET_MIN_RADIUS);
        assert_eq!(effective_outer_radius(0.0), K_CARD_BOTTOM_OFFSET_MIN_RADIUS);
        assert!((effective_outer_radius(36.5) - 36.5).abs() < 1e-6);
        assert!((effective_outer_radius(46.98) - 46.98).abs() < 1e-6);
        // 记录 R=30 为什么不能直接用精确 20-offset：回摆并越出卡片矩形（x/y_b 最小 ≈19.63/19.64）。
        let n = crate::params::K_SQUIRCLE;
        let raw = bottom_corner_offset_points(30.0, K_CARD_INSET_DIP, n, 64);
        let min_x = raw.iter().map(|p| p.0).fold(f32::INFINITY, f32::min);
        let min_y = raw.iter().map(|p| p.1).fold(f32::INFINITY, f32::min);
        assert!(min_x < 19.8 && min_x > 19.4, "R=30 精确 offset x 最小 {min_x}（预期 ≈19.63）");
        assert!(min_y < 19.8 && min_y > 19.4, "R=30 精确 offset y_b 最小 {min_y}（预期 ≈19.64）");
        // 回退（R_eff=36.5）后曲线全部在卡内，且对真实 R=30 外框的间隙 ∈[20, 21.6]。
        let pts = bottom_corner_offset_points(36.5, K_CARD_INSET_DIP, n, K_CARD_BOTTOM_STEPS);
        let mut lo = f32::INFINITY;
        let mut hi = 0.0f32;
        for p in &pts {
            assert!(p.0 >= 20.0 - 1e-4 && p.1 >= 20.0 - 1e-4, "回退曲线越出卡边 {p:?}");
            let d = dist_to_panel_corner(30.0, n, p.0, p.1);
            lo = lo.min(d);
            hi = hi.max(d);
        }
        assert!(lo >= 19.95, "回退曲线对真实外框间隙最小 {lo} 应 ≥20");
        assert!(hi <= 21.7, "回退曲线对真实外框间隙最大 {hi} 应 ≤21.7");
    }

    #[test]
    fn card_outline_bottom_corner_is_offset_and_c1_at_tangents() {
        let n = crate::params::K_SQUIRCLE;
        for (w, h) in PANELS {
            for scale in SCALES {
                for &panel_r in &[30.0f32, 36.5, 41.76, 46.98, 57.42, 70.4, 100.0] {
                    let l = layout(w, h, scale, panel_r).card;
                    let card = l.card;
                    let o = card_outline(card, w, h, panel_r, K_CARD_BOTTOM_STEPS);
                    assert!(
                        o.offset_corner,
                        "{}x{}@{scale} R={panel_r}: 正常展开面板应走精确 offset",
                        w, h
                    );
                    // 上角半径 = card_radius_dip（受卡宽/高一半夹取，与旧 D2D rounded rect 一致）。
                    let want_top =
                        card_radius_dip(panel_r).min(card.width() * 0.5).min(card.height() * 0.5);
                    assert!((o.top_radius - want_top).abs() < 1e-4);
                    // 下角切点：左切点 (card.left, card.bottom−r)、底切点 (R_span, card.bottom)。
                    let r = o.bottom_radius;
                    let r_span = r + K_CARD_INSET_DIP;
                    let p0 = o.bottom_left[0];
                    let pn = *o.bottom_left.last().unwrap();
                    // 左切点 y = panel_h − R_span（device 对齐时 = card.bottom − r）；
                    // 非对齐的合成面板（如 627×261@1.5）card.bottom 被 snap 抬高 ≤0.5 px，
                    // 左切点仍由曲线几何决定，底切点 y 夹到 card.bottom。
                    let want_y0 = (h - r_span).min(card.bottom);
                    assert!(
                        (p0.0 - card.left).abs() < 1e-4 && (p0.1 - want_y0).abs() < 1e-4,
                        "{}x{}@{scale} R={panel_r}: 左切点 {p0:?}",
                        w, h
                    );
                    let want_bottom_y = (h - K_CARD_INSET_DIP).min(card.bottom);
                    assert!(
                        (pn.0 - r_span).abs() < 1e-4 && (pn.1 - want_bottom_y).abs() < 1e-4,
                        "{}x{}@{scale} R={panel_r}: 底切点 {pn:?}",
                        w, h
                    );
                    // 左右镜像（关于卡片中线 card.left+card.right）。
                    for (p, q) in o.bottom_left.iter().zip(o.bottom_right.iter()) {
                        assert!(
                            (p.0 + q.0 - (card.left + card.right)).abs() < 1e-4
                                && (p.1 - q.1).abs() < 1e-4,
                            "{}x{}@{scale} R={panel_r}: 镜像失配 {p:?} / {q:?}",
                            w, h
                        );
                    }
                    // 曲线点在卡片矩形内（±0.01）。
                    for p in o.bottom_left.iter().chain(o.bottom_right.iter()) {
                        assert!(
                            p.0 >= card.left - 0.01
                                && p.0 <= card.right + 0.01
                                && p.1 >= card.top - 0.01
                                && p.1 <= card.bottom + 0.01,
                            "{}x{}@{scale} R={panel_r}: 曲线点 {p:?} 越出卡片矩形 {:?}",
                            w, h,
                            card
                        );
                    }
                    // 与直边 C1 相切：首段近竖直、末段近水平（切点处切线方向与直边一致）。
                    let a = o.bottom_left[0];
                    let b = o.bottom_left[1];
                    assert!(
                        (b.0 - a.0).abs() <= (b.1 - a.1).abs() * 0.05 + 1e-4,
                        "{}x{}@{scale} R={panel_r}: 左切点处首段不竖直 {a:?}->{b:?}",
                        w, h
                    );
                    let a = o.bottom_left[K_CARD_BOTTOM_STEPS - 1];
                    let b = o.bottom_left[K_CARD_BOTTOM_STEPS];
                    assert!(
                        (b.1 - a.1).abs() <= (b.0 - a.0).abs() * 0.05 + 1e-4,
                        "{}x{}@{scale} R={panel_r}: 底切点处末段不水平 {a:?}->{b:?}",
                        w, h
                    );
                    // 间隙：
                    // - 未夹取且 R≥36.5（card.left=20）→ 到真实外框法向距离 ≡ 20；
                    // - R<36.5 回退 → 到真实外框间隙 ∈[20, 21.7]。
                    let unclamped = (r_span - effective_outer_radius(panel_r)).abs() < 1e-3;
                    let aligned = ((card.bottom + K_CARD_INSET_DIP) - h).abs() < 0.01;
                    if (card.left - 20.0).abs() < 0.01 && unclamped && aligned {
                        let panel_h = card.bottom + K_CONTENT_BOTTOM_PAD;
                        for p in o.bottom_left.iter().step_by(6) {
                            let x_p = p.0;
                            let y_b = panel_h - p.1;
                            if panel_r >= K_CARD_BOTTOM_OFFSET_MIN_RADIUS {
                                let d = dist_to_panel_corner(panel_r, n, x_p, y_b);
                                assert!(
                                    (d - 20.0).abs() < 0.08,
                                    "{}x{}@{scale} R={panel_r}: 间隙 {d} ≠ 20 @ ({x_p},{y_b})",
                                    w, h
                                );
                            } else {
                                let d = dist_to_panel_corner(panel_r, n, x_p, y_b);
                                assert!(
                                    (20.0..=21.7).contains(&d),
                                    "{}x{}@{scale} R={panel_r}: 回退间隙 {d} ∉ [20,21.7]",
                                    w, h
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn card_outline_handles_large_radius_pushed_in_left_edge() {
        // radius 设置极大（R≈200~250）时 content_card_rect 把左右 inset 撑到 >20：
        // 曲线 x 必须夹到 card.left（前段贴实际卡左边），其余段仍法向 20，端点/切点连续。
        let n = crate::params::K_SQUIRCLE;
        for (w, h, panel_r) in [(1200.0f32, 520.0f32, 200.0f32), (1200.0, 520.0, 249.6)] {
            let l = layout(w, h, 1.0, panel_r).card;
            let card = l.card;
            assert!(card.left > 20.5, "R={panel_r}: 期望 card.left>20（实际 {}）", card.left);
            let o = card_outline(card, w, h, panel_r, K_CARD_BOTTOM_STEPS);
            assert!(o.offset_corner, "R={panel_r}: 大半径仍应走 offset");
            let r = o.bottom_radius;
            let r_span = r + K_CARD_INSET_DIP;
            let unclamped = (r_span - effective_outer_radius(panel_r)).abs() < 1e-3;
            assert!((o.bottom_left[0].0 - card.left).abs() < 1e-4);
            assert!((o.bottom_left[0].1 - (card.bottom - r)).abs() < 1e-4);
            assert!((o.bottom_left.last().unwrap().0 - r_span).abs() < 1e-4);
            // 所有点 x ∈ [card.left, card.right]（右半是镜像）。
            for p in o.bottom_left.iter().chain(o.bottom_right.iter()) {
                assert!(p.0 >= card.left - 0.01 && p.0 <= card.right + 0.01, "R={panel_r} {p:?}");
                assert!(p.1 >= card.top - 0.01 && p.1 <= card.bottom + 0.01, "R={panel_r} {p:?}");
            }
            // 前段被夹成竖直贴边 → 首段竖直；末段近水平。
            let a = o.bottom_left[0];
            let b = o.bottom_left[1];
            assert!((b.0 - a.0).abs() < 1e-3, "R={panel_r}: 前段应为竖直贴边 {a:?}->{b:?}");
            let a = o.bottom_left[K_CARD_BOTTOM_STEPS - 1];
            let b = o.bottom_left[K_CARD_BOTTOM_STEPS];
            assert!((b.1 - a.1).abs() <= (b.0 - a.0).abs() * 0.05 + 1e-4);
            // 未夹取（r_span = R）时：保留段（x 未被夹取的部分）到真实外框的法向距离仍 = 20。
            // 极端半径被卡高夹取（R=249.6 → r_span=244）时曲线是「虚拟 R_span=244」的 offset，
            // 到真实 R=249.6 外框的间隙略 <20（≈18.4，仅 radius 设置极大时才出现，此处只核在卡内）。
            if unclamped {
                for p in o.bottom_left.iter() {
                    if p.0 > card.left + 0.5 && p.1 < card.bottom - 6.0 {
                        let d = dist_to_panel_corner(panel_r, n, p.0, h - p.1);
                        assert!((d - 20.0).abs() < 0.1, "R={panel_r}: 保留段间隙 {d} @ {p:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn card_outline_points_closed_inside_rect_and_top_arc_radius() {
        for (w, h) in PANELS {
            for &panel_r in &[30.0f32, 46.98, 57.42, 100.0] {
                for scale in [1.0f32, 1.5] {
                    let card = layout(w, h, scale, panel_r).card.card;
                    let o = card_outline(card, w, h, panel_r, K_CARD_BOTTOM_STEPS);
                    let pts = card_outline_points(card, w, h, panel_r, 24);
                    assert!(pts.len() > 20);
                    let first = pts[0];
                    let last = *pts.last().unwrap();
                    assert!(
                        (first.0 - last.0).abs() < 1e-3 && (first.1 - last.1).abs() < 1e-3,
                        "{}x{}@{scale} R={panel_r}: 轮廓未闭合 {first:?} / {last:?}",
                        w, h
                    );
                    for p in &pts {
                        assert!(
                            p.0 >= card.left - 0.02
                                && p.0 <= card.right + 0.02
                                && p.1 >= card.top - 0.02
                                && p.1 <= card.bottom + 0.02,
                            "{}x{}@{scale} R={panel_r}: 路径点 {p:?} 越出卡片矩形 {card:?}",
                            w, h
                        );
                    }
                    // 上角圆弧半径 = top_radius（右上弧内部点都在半径 r 的圆上）。
                    let r = o.top_radius;
                    assert!(r > 1.0, "正常面板 top_radius 应 >1");
                    let mut checked = 0;
                    for p in &pts {
                        if p.0 > card.right - r + 0.05 && p.0 < card.right - 0.05
                            && p.1 > card.top + 0.05 && p.1 < card.top + r - 0.05
                        {
                            let cx = card.right - r;
                            let cy = card.top + r;
                            let d = ((p.0 - cx).powi(2) + (p.1 - cy).powi(2)).sqrt();
                            assert!(
                                (d - r).abs() < 0.02,
                                "{}x{}@{scale} R={panel_r}: 上角点 {p:?} 到角心距 {d} ≠ {r}",
                                w, h
                            );
                            checked += 1;
                        }
                    }
                    assert!(checked >= 5, "{}x{}@{scale} R={panel_r}: 未采到足够上角弧点", w, h);
                }
            }
        }
    }

    #[test]
    fn card_outline_falls_back_to_old_circle_for_tiny_panel() {
        // h<132 时 content_card_rect 的 `.max(top+60)` 让 card.bottom 不再等于 panel_h−20 →
        // 下角退回旧圆形圆角（正常展开 h≥160 不会走到）。
        let card = Rect::new(20.0, 52.0, 380.0, 112.0);
        let o = card_outline(card, 400.0, 120.0, 30.0, K_CARD_BOTTOM_STEPS);
        assert!(!o.offset_corner, "退化面板应走旧圆形兜底");
        let r = o.bottom_radius;
        assert!((r - 12.0).abs() < 1e-4, "r={r}");
        let p0 = o.bottom_left[0];
        let pn = *o.bottom_left.last().unwrap();
        assert!((p0.0 - card.left).abs() < 1e-4 && (p0.1 - (card.bottom - r)).abs() < 1e-4);
        assert!((pn.0 - (card.left + r)).abs() < 1e-4 && (pn.1 - card.bottom).abs() < 1e-4);
        for p in o.bottom_left.iter().chain(o.bottom_right.iter()) {
            assert!(p.0 >= card.left - 0.01 && p.0 <= card.right + 0.01);
            assert!(p.1 >= card.top - 0.01 && p.1 <= card.bottom + 0.01);
        }
    }

    #[test]
    fn card_outline_top_band_coincides_with_old_rounded_rect() {
        // v0.10.1 水平分带的几何前提：切点 y=T 以上，新路径与旧 D2D rounded rect 形状完全重合
        // （T ≤ card.bottom − old_r → 旧矩形在 y≤T 是「上圆角 + 左右直边」；新曲线在 y≤T 也是直边，
        //  且上角半径相同）。因此上带可继续用旧原语画 → 上角/顶栏/左右直边像素与 v0.10.0 相同，
        //  只有下角切点以下（y≥T）换成新曲线。
        for (w, h) in PANELS {
            for &panel_r in &[30.0f32, 36.5, 41.76, 46.98, 57.42, 70.4, 100.0] {
                for scale in SCALES {
                    let card = layout(w, h, scale, panel_r).card.card;
                    let o = card_outline(card, w, h, panel_r, K_CARD_BOTTOM_STEPS);
                    assert!(o.offset_corner, "{}x{}@{scale} R={panel_r}", w, h);
                    let old_r = card_radius_dip(panel_r)
                        .min(card.width() * 0.5)
                        .min(card.height() * 0.5);
                    assert!(
                        (o.top_radius - old_r).abs() < 1e-4,
                        "{}x{}@{scale} R={panel_r}: 上角半径 {} 应等于旧 rounded rect 半径 {old_r}",
                        w, h,
                        o.top_radius
                    );
                    let t = o.bottom_left[0].1; // 切点 y
                    assert!(
                        t <= card.bottom - old_r + 1e-4,
                        "{}x{}@{scale} R={panel_r}: 切点 y={t} 必须不高于旧圆角切点 {}",
                        w, h,
                        card.bottom - old_r
                    );
                    // 切点处新曲线左/右端点 = 卡左右边（旧 rounded rect 在 y≤T 也是整卡宽）。
                    assert!((o.bottom_left[0].0 - card.left).abs() < 1e-4);
                    assert!((o.bottom_right[0].0 - card.right).abs() < 1e-4);
                    // 切点以上没有下角曲线点（所有曲线点 y ≥ T）→ 上方由直边/上角构成。
                    for p in o.bottom_left.iter().chain(o.bottom_right.iter()) {
                        assert!(p.1 >= t - 1e-4, "{}x{}@{scale} R={panel_r}: 曲线点 {p:?} 在切点 T={t} 上方", w, h);
                    }
                }
            }
        }
    }

    #[test]
    fn card_partial_region_crosses_card_corner_so_erase_must_follow_card_path() {
        // v0.10.1 局部重绘改为「清透明 + 按卡路径重画」的几何依据：
        // "both" 区域（card_partial_region）的底边在 card.bottom−6（y_b=26）、左边 card.left+2；
        // 在较大面板半径下，卡片左下角曲线在 y_b=26 处仍明显在区域左边右侧 → 区域矩形越出卡片轮廓。
        // 旧 `FillRectangle(COPY, card_fill)` 会在玻璃上刷 8% 白块、并把该处描边弧段擦掉。
        let (w, h, panel_r) = (640.0f32, 320.0f32, 70.4f32);
        let l = layout(w, h, 1.0, panel_r).card;
        let reg = card_partial_region(&l);
        let y_b = h - reg.bottom;
        assert!((y_b - 26.0).abs() < 0.01, "区域底应在 y_b=26（实际 {y_b}）");
        assert!((reg.left - (l.card.left + 2.0)).abs() < 0.01);
        let o = card_outline(l.card, w, h, panel_r, K_CARD_BOTTOM_STEPS);
        let boundary_x = o
            .bottom_left
            .iter()
            .filter(|p| (p.1 - reg.bottom).abs() < 1.2)
            .map(|p| p.0)
            .fold(f32::INFINITY, f32::min);
        assert!(boundary_x.is_finite());
        assert!(
            boundary_x > reg.left + 1.0,
            "R={panel_r}: 新曲线在区域底边处 x={boundary_x} 仍 > 区域左边 {}（区域越出卡片轮廓）",
            reg.left
        );
        // 旧圆形下角（r = R−20）在同一高度的卡边 x：越界更大（约 8~24 DIP）。
        let old_r = card_radius_dip(panel_r);
        let dy = old_r - (y_b - K_CONTENT_BOTTOM_PAD);
        let old_x = l.card.left + old_r - (old_r * old_r - dy * dy).max(0.0).sqrt();
        assert!(
            old_x - reg.left > 4.0,
            "R={panel_r}: 旧圆角在 y_b={y_b} 卡边 x={old_x} 应远超区域左边 {}",
            reg.left
        );
        // 记录数值（R=70.4：旧圆角 46.55 / 新曲线 ≈29.5 / 区域左边 22）。
        assert!((old_x - 46.55).abs() < 0.1, "old_x={old_x}");
        assert!((boundary_x - 29.5).abs() < 1.5, "boundary_x={boundary_x}");
    }

    #[test]
    fn progress_fill_in_matches_track_geometry() {
        let l = layout_r(627.0, 261.0, 1.0).card;
        // 拖动中轨道加粗 1 DIP（上下各 1）：填充必须跟着加粗后的轨道走。
        let fat = Rect::new(l.progress.left, l.progress.top - 1.0, l.progress.right, l.progress.bottom + 1.0);
        let f = progress_fill_in(fat, 90_000, 180_000);
        assert!((f.top - fat.top).abs() < 0.01 && (f.bottom - fat.bottom).abs() < 0.01);
        assert!((f.width() - fat.width() * 0.5).abs() < 0.51);
        // 与 `progress_fill(layout,..)` 在同一轨道上完全一致。
        let g = progress_fill(&l, 90_000, 180_000);
        assert_eq!(g, progress_fill_in(l.progress, 90_000, 180_000));
    }

    #[test]
    fn format_elapsed_examples() {
        assert_eq!(format_elapsed(0), "0:00");
        assert_eq!(format_elapsed(999), "0:00");
        assert_eq!(format_elapsed(42_000), "0:42");
        assert_eq!(format_elapsed(3_600_000), "1:00:00");
        assert_eq!(format_elapsed(3_725_000), "1:02:05");
        assert_eq!(format_elapsed(59_999), "0:59");
    }

    // ------------------------------------------------------------ 列表页（消息/待办）布局 / 命中

    const LIST_PANELS: [(f32, f32); 5] =
        [(400.0, 160.0), (400.0, 213.0), (627.0, 261.0), (640.0, 320.0), (1200.0, 520.0)];

    fn list_layout_r(panel: (f32, f32), scale: f32, rows: usize) -> ListLayout {
        let card = layout_r(panel.0, panel.1, scale).card.card;
        layout_list_page(card, scale, rows)
    }

    fn notice_row<'a>(app: &'a str, title: &'a str, body: &'a str, time: &'a str) -> ListRow<'a> {
      ListRow {
          kind: ListRowKind::Notice,
            app,
            primary: title,
            secondary: body,
            time,
            done: false,
          hit: Rect::default(),
          chip: "",
          value: "",
          placeholder: "",
            disabled: false,
            primary_style: false,
            chart: None,
            tiles: &[],
          }
    }

    fn todo_row<'a>(text: &'a str, done: bool, hit: Rect) -> ListRow<'a> {
      ListRow {
          kind: ListRowKind::Todo,
            app: "",
            primary: text,
            secondary: "",
            time: "",
            done,
          hit,
          chip: "",
          value: "",
          placeholder: "",
            disabled: false,
            primary_style: false,
            chart: None,
            tiles: &[],
          }
    }

    fn page<'a>(rows: &'a [ListRow<'a>], add: Option<Rect>) -> ListPage<'a> {
        ListPage {
            title: "待办",
            rows,
              empty_text: "暂无待办",
              add_button: add,
              add_label: "+ 添加待办",
              title_action: None,
              title_action_label: "",
              title_action_active: false,
          }
    }

    /// 可见行数：面板越小行越少；行高随档位切换（标准 56 / 紧凑 44）。
    #[test]
    fn list_layout_visible_rows_per_panel() {
        let cases = [
            ((400.0, 160.0), 1usize, true),  // 卡片高 96 → 紧凑档
            ((400.0, 213.0), 2, true),       // 卡片高 149 → 紧凑档
            ((627.0, 261.0), 2, false),      // 卡片高 197 → 标准档
            ((640.0, 320.0), 3, false),      // 默认展开面板 → 3 行
            ((1200.0, 520.0), 6, false),
        ];
        for (panel, expect_rows, expect_compact) in cases {
            let l = list_layout_r(panel, 1.0, 10);
            assert_eq!(l.compact, expect_compact, "panel={panel:?} 紧凑档判定");
            assert_eq!(
                l.visible_rows, expect_rows,
                "panel={panel:?} 可见行数 (card_h={:.1})",
                l.card.height()
            );
            assert_eq!(l.row_h, if expect_compact { K_LIST_ROW_H_COMPACT } else { K_LIST_ROW_H });
            assert_eq!(l.max_scroll, 10 - expect_rows, "max_scroll = row_count - visible");
        }
    }

    /// 0/1/5/更多行：行矩形互不重叠，且都在列表区内；标题/列表/按钮三者不重叠。
    #[test]
    fn list_layout_rects_never_overlap() {
        for panel in LIST_PANELS {
            for scale in SCALES {
                for row_count in [0usize, 1, 5, 10, 50] {
                    let l = list_layout_r(panel, scale, row_count);
                    assert!(l.row_h >= 40.0, "行高不能小到画不下文案");
                    assert!(l.list.height() >= 0.0);
                    assert!(l.list.width() > 0.0);
                    // 标题 / 列表 / 按钮互不重叠。
                    if l.title.width() > 0.0 {
                        assert!(!l.title.overlaps(&l.list), "title 与 list 重叠 panel={panel:?}");
                        assert!(
                            !l.title.overlaps(&l.add_button),
                            "title 与 add 重叠 panel={panel:?}"
                        );
                    }
                    assert!(!l.list.overlaps(&l.add_button), "list 与 add 重叠 panel={panel:?}");
                    // 各行：在 list 内、互不重叠、勾选圈/删除 × 都在行内且互不重叠。
                    let n = l.visible_rows.min(row_count.max(l.visible_rows));
                    for i in 0..n {
                        let r = l.row_rect(i);
                        assert!(r.left >= l.list.left - 0.01 && r.right <= l.list.right + 0.01);
                        assert!(r.top >= l.list.top - 0.01 && r.bottom <= l.list.bottom + 0.01 + 0.01);
                        assert!((r.height() - l.row_h).abs() < 0.01);
                        if i > 0 {
                            assert!(!r.overlaps(&l.row_rect(i - 1)), "相邻行重叠 panel={panel:?}");
                        }
                        let toggle = l.toggle_rect(i);
                        assert!(toggle.left >= r.left - 0.01 && toggle.right <= r.right + 0.01);
                        assert!(toggle.top >= r.top - 0.01 && toggle.bottom <= r.bottom + 0.01);
                        let remove = l.remove_rect(i);
                        assert!(remove.left >= r.left - 0.01 && remove.right <= r.right + 0.01);
                        assert!(!toggle.overlaps(&remove), "勾选圈与删除 × 命中区不能重叠");
                    }
                }
            }
        }
    }

    #[test]
    fn list_layout_max_scroll() {
        let l = list_layout_r((640.0, 320.0), 1.0, 0);
        assert_eq!(l.visible_rows, 3);
        assert_eq!(l.max_scroll, 0, "0 行 → 不需要滚动");
        assert_eq!(list_layout_r((640.0, 320.0), 1.0, 1).max_scroll, 0, "1 行可见 → 0");
        assert_eq!(list_layout_r((640.0, 320.0), 1.0, 5).max_scroll, 2);
        assert_eq!(list_layout_r((640.0, 320.0), 1.0, 11).max_scroll, 8, "11 条 → 最大首行偏移 8");
    }

    /// 命中：Row / Toggle / Remove / Add / None 各分支；行号 = 可见行下标。
    /// v0.6.9：消息行 hover 与待办删除 hover 的缓存键编码互不冲突（0 / 1..=1001 / 2001..=3001）。
    #[test]
    fn list_hover_codes_are_disjoint() {
        assert_eq!(ListHover::None.code(), 0);
        assert_eq!(ListHover::Remove(0).code(), 1);
        assert_eq!(ListHover::Notice(0).code(), 2001);
        assert_eq!(ListHover::Notice(7).code(), 2008);
        assert_ne!(ListHover::Remove(1000).code(), ListHover::Notice(0).code());
        assert_ne!(ListHover::Remove(3).code(), ListHover::Notice(3).code());
    }

    #[test]
    fn list_hit_branches() {
        let l = list_layout_r((640.0, 320.0), 1.0, 5);
        assert_eq!(l.visible_rows, 3);
        let adds = l.add_button;
        // 消息页：整行都是 Row。
        let notices: Vec<ListRow<'_>> =
            (0..5).map(|_| notice_row("微信", "标题", "正文", "刚刚")).collect();
        let notice_page = page(&notices[..3], None);
        assert_eq!(
            list_hit(&l, &notice_page, l.list.center_x(), l.row_rect(0).center_y()),
            Some(ListHit::Row(0))
        );
        assert_eq!(
            list_hit(&l, &notice_page, l.list.center_x(), l.row_rect(2).center_y()),
            Some(ListHit::Row(2))
        );
        // 消息页 add_button = None：点按钮区域（列表下方）不命中任何控件。
        assert_eq!(list_hit(&l, &notice_page, adds.center_x(), adds.center_y()), None);
        // 待办页：勾选圈 / 删除 × / 行体 / 添加按钮。
        let toggle = l.toggle_rect(1);
        let rows: Vec<ListRow<'_>> = (0..5).map(|i| todo_row("买牛奶", i == 1, toggle)).collect();
        let todo_page = page(&rows[..3], Some(adds));
        assert_eq!(
            list_hit(&l, &todo_page, toggle.center_x(), toggle.center_y()),
            Some(ListHit::Toggle(1))
        );
        let remove = l.remove_rect(2);
        assert_eq!(
            list_hit(&l, &todo_page, remove.center_x(), remove.center_y()),
            Some(ListHit::Remove(2))
        );
        assert_eq!(
            list_hit(&l, &todo_page, l.list.center_x(), l.row_rect(0).center_y()),
            Some(ListHit::Row(0))
        );
        assert_eq!(list_hit(&l, &todo_page, adds.center_x(), adds.center_y()), Some(ListHit::Add));
        // 列表区外 / 行数之外 → None。
        assert_eq!(list_hit(&l, &todo_page, l.list.center_x(), l.list.top - 8.0), None);
        let empty_page = page(&[], Some(adds));
        assert_eq!(list_hit(&l, &empty_page, l.list.center_x(), l.list.center_y()), None);
        // 空页点 + 仍命中 Add。
        assert_eq!(list_hit(&l, &empty_page, adds.center_x(), adds.center_y()), Some(ListHit::Add));
    }

    /// 滚动后的 page.rows 是切片：命中下标是可见行号（0 = 列表区第一行）。
    #[test]
    fn list_hit_indices_are_visible_row_indices() {
        let l = list_layout_r((640.0, 320.0), 1.0, 10);
        let rows: Vec<ListRow<'_>> = (0..10).map(|_| todo_row("x", false, l.toggle_rect(0))).collect();
        let visible = page(&rows[7..], Some(l.add_button));
        assert_eq!(visible.rows.len(), 3);
        assert_eq!(
            list_hit(&l, &visible, l.list.center_x(), l.row_rect(0).center_y()),
            Some(ListHit::Row(0))
        );
        assert_eq!(
            list_hit(&l, &visible, l.list.center_x(), l.row_rect(2).center_y()),
            Some(ListHit::Row(2))
        );
    }

      /// v0.26.4：2 列设备卡片几何（8 DIP 间距 / 上下 3 DIP / 等宽 / 圆角 12）与逐卡命中；
      /// 只读卡、奇数行空位、按钮间隙不命中；hover 编码与 Notice 等互不冲突。
      #[test]
      fn plugin_tiles_geometry_hover_and_hit() {
          let l = list_layout_r((640.0, 320.0), 1.0, 5);
          let mk = |title: &str, cmd: Option<&str>| crate::plugin::SlotRow {
              app: "USB".into(),
              title: title.into(),
                detail: "充电中 · 4204 mV 估算".into(),
                command: cmd.map(|s| s.to_string()),
                badge: "约100%".into(),
                kind: "mouse".into(),
                charging: false,
            };
          let tiles = vec![mk("G703 LIGHTSPEED", Some("refresh")), mk("大满哥のHUAWEI Mate 90 RS", Some("refresh"))];
          let rows = vec![
              ListRow { kind: ListRowKind::PluginTiles, tiles: &tiles, ..Default::default() },
              ListRow { kind: ListRowKind::Notice, primary: "第二行", ..Default::default() },
          ];
          let pg = page(&rows, None);
          let row = l.row_rect(0);
          let a = l.tile_rect(0, 0);
          let b = l.tile_rect(0, 1);
          // 等宽、并排、间距 8、上下各缩 3、贴列表左右边；不重叠且完整在行内。
          assert!((a.width() - b.width()).abs() < 0.02);
          assert!(a.width() > 200.0, "640 宽面板两列卡各约 240+ DIP: {}", a.width());
          assert!((a.left - row.left).abs() < 0.02);
          assert!((b.right - row.right).abs() < 0.02);
          assert!((b.left - a.right - K_LIST_TILE_GAP).abs() < 0.02);
          assert!((a.top - (row.top + K_LIST_TILE_INSET_Y)).abs() < 0.02);
          assert!((a.height() - (row.height() - 2.0 * K_LIST_TILE_INSET_Y)).abs() < 0.02);
          assert!(!a.overlaps(&b));
          assert_eq!(K_LIST_TILE_RADIUS, 12.0);
          // 逐卡命中：左卡 / 右卡分别返回 Tile(row, col)；间隙 / 行外 / 只读卡 → None。
          assert_eq!(list_hit(&l, &pg, a.center_x(), a.center_y()), Some(ListHit::Tile(0, 0)));
          assert_eq!(list_hit(&l, &pg, b.center_x(), b.center_y()), Some(ListHit::Tile(0, 1)));
          assert_eq!(list_hit(&l, &pg, (a.right + b.left) * 0.5, a.center_y()), None, "卡片间隙不命中");
          assert_eq!(list_hit(&l, &pg, a.center_x(), row.top + 1.0), None, "卡片上留白不命中");
          let ro = vec![mk("只读", None), mk("也只读", None)];
          let ro_rows = vec![ListRow { kind: ListRowKind::PluginTiles, tiles: &ro, ..Default::default() }];
          let ro_pg = page(&ro_rows, None);
          assert_eq!(list_hit(&l, &ro_pg, a.center_x(), a.center_y()), None, "只读卡不命中");
          // 奇数张：第二行只剩左卡，右侧空位不命中。
          let one = vec![mk("单卡", Some("refresh"))];
          let one_rows = vec![ListRow { kind: ListRowKind::PluginTiles, tiles: &one, ..Default::default() }];
          let one_pg = page(&one_rows, None);
          assert_eq!(list_hit(&l, &one_pg, a.center_x(), a.center_y()), Some(ListHit::Tile(0, 0)));
          assert_eq!(list_hit(&l, &one_pg, b.center_x(), b.center_y()), None, "空卡位不命中");
          // hover：tile_col_at 与 tile_rect 同源；code 与 Notice/Remove/TitleAction 不冲突。
          assert_eq!(l.tile_col_at(0, a.center_x(), a.center_y()), Some(0));
          assert_eq!(l.tile_col_at(0, b.center_x(), b.center_y()), Some(1));
          assert_eq!(l.tile_col_at(0, (a.right + b.left) * 0.5, a.center_y()), None);
          assert_eq!(ListHover::Tile(0, 0).code(), 6001);
          assert_eq!(ListHover::Tile(0, 1).code(), 6002);
          assert_eq!(ListHover::Tile(1, 0).code(), 6003);
          for other in [ListHover::None, ListHover::Remove(0), ListHover::Notice(0), ListHover::TitleAction] {
              assert_ne!(ListHover::Tile(0, 0).code(), other.code());
          }
          assert_eq!(ListHit::Tile(2, 1).as_str(), "tile");
          assert_eq!(ListHit::Tile(2, 1).index(), Some(2));
      }

      /// v0.5.9：消息页显示条数上限（base 展开高很富余时也只显示 N 行，下方留空 + 可滚动）。
      #[test]
      fn list_layout_capped_rows_follow_setting() {
        // 640×320（默认展开）容量 3：cap 1 → 只显示 1 行，max_scroll 变多；cap 5 → 仍 3（容量上限）。
        let card = layout_r(640.0, 320.0, 1.0).card.card;
        let cap1 = layout_list_page_capped(card, 1.0, 10, 1);
        assert_eq!(cap1.visible_rows, 1);
        assert_eq!(cap1.max_scroll, 9);
        assert_eq!(cap1.list, layout_list_page(card, 1.0, 10).list, "行区域几何不变");
        let cap5 = layout_list_page_capped(card, 1.0, 10, 5);
        assert_eq!(cap5.visible_rows, 3, "显示条数上限大于容量时仍按容量");
        assert_eq!(cap5.visible_rows, layout_list_page(card, 1.0, 10).visible_rows);
        // usize::MAX = 旧行为（待办页）。
        assert_eq!(
            layout_list_page_capped(card, 1.0, 10, usize::MAX),
            layout_list_page(card, 1.0, 10)
        );
        // cap = 实际条数（内容不足）：字段仍是容量上限，调用方拿 visible_rows.min(实际) 取行。
        let cap7 = layout_list_page_capped(card, 1.0, 2, 5);
        assert_eq!(cap7.visible_rows, 3);
        assert_eq!(cap7.max_scroll, 0, "2 条 ≤ 容量 → 不需要滚动");
    }

    #[test]
    fn relative_time_formatting() {
        use crate::i18n::Lang;
        let now = 100 * 86_400_000u64;
        let zh = |t: u64| format_relative_time(t, now, Lang::Zh);
        let en = |t: u64| format_relative_time(t, now, Lang::En);
        assert_eq!(zh(now + 5_000), "刚刚", "未来时间按刚刚");
        assert_eq!(zh(now), "刚刚");
        assert_eq!(zh(now - 59_999), "刚刚");
        assert_eq!(zh(now - 60_000), "1 分钟前");
        assert_eq!(zh(now - 3_599_999), "59 分钟前");
        assert_eq!(zh(now - 3_600_000), "1 小时前");
        assert_eq!(zh(now - 86_399_999), "23 小时前");
        assert_eq!(zh(now - 86_400_000), "昨天");
        assert_eq!(zh(now - 172_799_999), "昨天");
        assert_eq!(zh(now - 172_800_000), "2 天前");
        // v0.9.2：英文界面相对时间（数值本身不翻译，单位/词条翻译）。
        assert_eq!(en(now), "Just now");
        assert_eq!(en(now - 60_000), "1 min ago");
        assert_eq!(en(now - 3_600_000), "1 hr ago");
        assert_eq!(en(now - 86_400_000), "Yesterday");
        assert_eq!(en(now - 172_800_000), "2 days ago");
    }

    // ---------------------------------------------------------- v0.5.10 圆角自适应

    /// 面板圆角（DIP）= v0.5.9 同一公式：min(55×h/250, h/2)。
    fn radius_for_h(h: f32) -> f32 {
        crate::params::make_expanded_for(h, 1.0).radius
    }

    fn r4(l: f32, t: f32, rr: f32, b: f32) -> Rect {
        Rect::new(l, t, rr, b)
    }

    /// 控件矩形的四个角都必须在面板（连续圆角超椭圆）内。
    fn assert_rect_inside(panel_w: f32, panel_h: f32, radius: f32, name: &str, r: Rect) {
        for (x, y) in [
            (r.left, r.top),
            (r.right, r.top),
            (r.left, r.bottom),
            (r.right, r.bottom),
        ] {
            assert!(
                panel_contains(panel_w, panel_h, radius, x, y),
                "{name} 角点 ({x},{y}) 在圆角面板外（panel {panel_w}x{panel_h}, radius={radius}）"
            );
        }
    }

    #[test]
    fn corner_cut_math_pins_circle_and_squircle() {
        // 真实 squircle（n=K_SQUIRCLE）在关键高度的内缩量（v0.5.9 半径公式下的固件值）。
        assert!((corner_cut_x(70.4, 6.0) - 26.6372).abs() < 0.01, "{}", corner_cut_x(70.4, 6.0));
        assert!((corner_cut_x(92.4, 6.0) - 39.5225).abs() < 0.01);
        assert!((corner_cut_x(114.4, 6.0) - 53.1255).abs() < 0.01);
        assert!((corner_cut_x(70.4, 8.0) - 22.7513).abs() < 0.01);
        assert!((corner_cut_bottom(70.4, 20.0) - 9.7343).abs() < 0.01);
        // 端点行为：distance=0 → 内缩 = radius（顶边只有中间可用）；distance≥radius → 0。
        assert!((corner_cut_x(70.4, 0.0) - 70.4).abs() < 1e-3);
        assert!(corner_cut_x(70.4, 70.4) < 1e-3);
        assert!(corner_cut_x(70.4, 900.0) < 1e-3);
        assert_eq!(corner_cut_x(0.0, 6.0), 0.0);
        // n=2 必须退化为用户给的圆弧公式（两者都测）。
        for (radius, y) in [(70.4f32, 6.0f32), (92.4, 20.0), (35.2, 3.0), (114.4, 50.0)] {
            let dy = (radius - y).max(0.0);
            let circle = radius - (radius * radius - dy * dy).max(0.0).sqrt();
            let got = corner_cut_with(radius, y, 2.0);
            assert!((got - circle).abs() < 1e-3, "r={radius} y={y}: {got} vs {circle}");
        }
    }

    #[test]
    fn control_inset_pins() {
        // 默认 640×320（radius=70.4）：tab 顶边 y=6 / 动作键 y=8，gap=6。
        assert!((control_inset_x(70.4, 6.0, K_FUNC_PAD_X, K_CORNER_GAP_DIP) - 32.6372).abs() < 0.01);
        assert!((control_inset_x(70.4, 8.0, K_FUNC_PAD_X, K_CORNER_GAP_DIP) - 28.7513).abs() < 0.01);
        // 半径小（收起态 15.3 / 最矮展开 35.2）时 max() 取原 16 → 输出与 v0.5.9 一致。
        assert_eq!(control_inset_x(15.26, 6.0, K_FUNC_PAD_X, K_CORNER_GAP_DIP), K_FUNC_PAD_X);
        assert_eq!(control_inset_x(35.2, 6.0, K_FUNC_PAD_X, K_CORNER_GAP_DIP), K_FUNC_PAD_X);
    }

    /// v0.5.9 golden：radius=0 时布局必须与旧实现逐位一致（`max()` 分支的回归保护）。
    #[test]
    fn golden_v059_layout_when_radius_zero() {
        // 640×320：卡片 + 卡内控件（v0.5.9 实测值固化）
        let expect_640 = CardLayout {
            compact: false,
            // v0.10.0：底部留白 12→20（与左右 20 统一），卡片底 320−20=300。
            card: r4(20.0, 52.0, 620.0, 300.0),
            cover: r4(34.0, 66.0, 138.0, 170.0),
            title: r4(154.0, 66.0, 606.0, 86.0),
            artist: r4(154.0, 86.0, 606.0, 102.0),
            lyrics: r4(154.0, 106.0, 606.0, 236.0),
            lyrics_line_h: K_LYRIC_LINE_H,
            lyrics_visible: 6,
            progress: r4(34.0, 244.0, 606.0, 248.0),
            btn_prev: r4(34.0, 258.0, 66.0, 290.0),
            btn_play: r4(76.0, 256.0, 112.0, 292.0),
            btn_next: r4(122.0, 258.0, 154.0, 290.0),
            // v0.6.4：图标随滑轨右移 30 DIP（old_w 150 → new_w 120）。
            btn_mute: r4(458.0, 265.0, 476.0, 283.0),
            // v0.6.2：滑轨缩短到旧有效宽(150)的 4/5 = 120 -> 左端 486（右端 606 不动）。
            volume_track: r4(486.0, 272.0, 606.0, 276.0),
            toast: r4(190.0, 135.0, 450.0, 161.0),
        };
        assert_eq!(layout(640.0, 320.0, 1.0, 0.0).card, expect_640);
        // 默认半径（70.4）下卡片区域也必须不变（圆角只影响功能栏/控制行）。
        assert_eq!(layout(640.0, 320.0, 1.0, radius_for_h(320.0)).card, expect_640);
        // v0.22.0：无插件时仅 4 个内置 tab（旧第 5 个预留槽不再占位）；layout() 包装 = 4 内置。
        let old_bar = layout(640.0, 320.0, 1.0, 0.0).bar;
        for (i, left) in [16.0f32, 58.0, 100.0, 142.0].iter().enumerate() {
            assert_eq!(old_bar.tabs[i], r4(*left, 6.0, left + 32.0, 38.0), "old tab {i}");
        }
        assert_eq!(old_bar.tab_count, 4, "v0.22: 无插件 = 4 内置 tab");
        assert_eq!(old_bar.tabs[4], Rect::default(), "第 5 槽不再有预留占位");
        assert_eq!(old_bar.btn_reset, r4(560.0, 8.0, 588.0, 36.0));
        assert_eq!(old_bar.btn_settings, r4(596.0, 8.0, 624.0, 36.0));

        // 627×261 golden。
        let expect_627 = CardLayout {
            compact: false,
            // v0.10.0：底部留白 12→20（与左右统一），卡片底 261−20=241；封面/歌词随卡高收缩。
            card: r4(20.0, 52.0, 607.0, 241.0),
            cover: r4(34.0, 66.0, 132.0, 164.0),
            title: r4(148.0, 66.0, 593.0, 86.0),
            artist: r4(148.0, 86.0, 593.0, 102.0),
            lyrics: r4(148.0, 106.0, 593.0, 177.0),
            lyrics_line_h: K_LYRIC_LINE_H,
            lyrics_visible: 3,
            progress: r4(34.0, 185.0, 593.0, 189.0),
            btn_prev: r4(34.0, 199.0, 66.0, 231.0),
            btn_play: r4(76.0, 197.0, 112.0, 233.0),
            btn_next: r4(122.0, 199.0, 154.0, 231.0),
            // v0.6.4：图标右移 29.35 DIP（old_w 146.75 → new_w 117.4）。
            btn_mute: r4(448.0, 206.0, 466.0, 224.0),
            // v0.6.2：旧有效宽 146.75 -> 4/5 = 117.4 -> 左端 475.6 snap 到 476（右端 593 不动）。
            volume_track: r4(476.0, 213.0, 593.0, 217.0),
            toast: r4(184.0, 106.0, 444.0, 132.0),
        };
        assert_eq!(layout(627.0, 261.0, 1.0, 0.0).card, expect_627);
        assert_eq!(layout(627.0, 261.0, 1.0, radius_for_h(261.0)).card, expect_627);
    }

    /// 默认 640×320：顶部功能栏的变化量（验收要的 DIP 数字）。
    #[test]
    fn default_640x320_bar_shifted_by_corner() {
        let p = layout(640.0, 320.0, 1.0, radius_for_h(320.0));
        let bar = &p.bar;
        // v0.22：wrapper total=4（无插件）；640×320@radius70.4 容量 7 ≥ 4 → 无「…」。
        assert_eq!(bar.slot_count, K_BUILTIN_TABS);
        assert_eq!(bar.tab_count, K_BUILTIN_TABS);
        assert_eq!(bar.total_tabs, K_BUILTIN_TABS);
        assert!(!bar.has_more);
        assert!(!bar.overflow);
        // 设计值（未 snap）：左 32.637 / 右 28.751。
        assert!((bar.left_inset - 32.6372).abs() < 0.01);
        assert!((bar.right_inset - 28.7513).abs() < 0.01);
        // snap 后（scale=1 取整）：tab0 16→33（右移 16.64 DIP）；设置键 596→583（左移 12.75 DIP）。
        assert_eq!(bar.tabs[0].left, 33.0);
        assert_eq!(bar.tabs[3].left, 159.0);
        assert_eq!(bar.tabs[4], Rect::default(), "第 5 项 TABS 仅回退，不固定占槽");
        assert_eq!(bar.more, Rect::default());
        assert_eq!(bar.btn_settings.left, 583.0);
        assert_eq!(bar.btn_settings.right, 611.0);
        assert_eq!(bar.btn_reset.left, 547.0);
        assert!((bar.tabs[0].left - 16.0 - (bar.left_inset - 16.0)).abs() < 0.51);
        // 每个 tab/动作键都在面板内；tab 顶边与圆角曲线间距 ≥ gap（设计值）。
        for i in 0..bar.slot_count {
            assert_rect_inside(640.0, 320.0, radius_for_h(320.0), "tab", bar.tabs[i]);
        }
        assert_rect_inside(640.0, 320.0, radius_for_h(320.0), "settings", bar.btn_settings);
        assert!((bar.tabs[0].left - corner_cut_x(radius_for_h(320.0), 6.0)) >= K_CORNER_GAP_DIP - 0.01);
    }

    /// 420 高（用户报的明显溢出档）：左/右内距与曲线间隙数字。
    #[test]
    fn bar_inset_at_420() {
        let h = 420.0f32;
        let radius = radius_for_h(h); // 92.4
        let p = layout(640.0, h, 1.0, radius);
        let bar = &p.bar;
        assert!((radius - 92.4).abs() < 1e-3);
        assert!((bar.left_inset - 45.5225).abs() < 0.01, "left_inset={}", bar.left_inset);
        assert!((bar.right_inset - 40.6891).abs() < 0.01, "right_inset={}", bar.right_inset);
        assert_eq!(bar.tabs[0].left, 46.0); // snap
        assert_eq!(bar.btn_settings.right, 599.0);
        // 与 squircle 边界的间隙（设计值）：左 45.52−39.52=6.0；右 40.69−34.69=6.0。
        assert!((bar.left_inset - corner_cut_x(radius, 6.0) - K_CORNER_GAP_DIP).abs() < 1e-3);
        assert!((bar.right_inset - corner_cut_x(radius, 8.0) - K_CORNER_GAP_DIP).abs() < 1e-3);
        for i in 0..bar.slot_count {
            assert_rect_inside(640.0, h, radius, "tab", bar.tabs[i]);
        }
        assert_rect_inside(640.0, h, radius, "reset", bar.btn_reset);
        assert_rect_inside(640.0, h, radius, "settings", bar.btn_settings);
    }

    /// 尺寸矩阵：所有功能栏/底部控件四角都在圆角面板内；组间不重叠。
    #[test]
    fn rounded_controls_inside_panel_matrix() {
        let widths = [400.0f32, 627.0, 640.0, 1200.0];
        let heights = [160.0f32, 234.0, 308.0, 420.0, 520.0];
        for w in widths {
            for h in heights {
                for scale in [1.0f32, 1.5] {
                    let radius = radius_for_h(h);
                    let p = layout(w, h, scale, radius);
                    let bar = &p.bar;
                    assert_eq!(
                        bar.slot_count,
                        bar.tab_count + usize::from(bar.has_more),
                        "{w}x{h} s{scale}"
                    );
                    assert!(bar.slot_count <= K_TAB_SLOTS);
                    assert_eq!(bar.tab_gap, 10.0, "{w}x{h} s{scale}: 间距恒 10");
                    assert_eq!(bar.total_tabs, K_BUILTIN_TABS, "{w}x{h} s{scale}");
                    for i in 0..bar.tab_count {
                        assert_rect_inside(w, h, radius, "tab", bar.tabs[i]);
                    }
                    for i in bar.tab_count..K_TAB_SLOTS {
                        assert_eq!(bar.tabs[i], Rect::default(), "{w}x{h} s{scale}: 未布局槽");
                    }
                    if bar.has_more {
                        assert_rect_inside(w, h, radius, "more", bar.more);
                    } else {
                        assert_eq!(bar.more, Rect::default());
                    }
                    assert_rect_inside(w, h, radius, "btn_reset", bar.btn_reset);
                    assert_rect_inside(w, h, radius, "btn_settings", bar.btn_settings);
                    if !bar.overflow {
                        let last_right = if bar.has_more {
                            bar.more.right
                        } else if bar.tab_count > 0 {
                            bar.tabs[bar.tab_count - 1].right
                        } else {
                            0.0
                        };
                        assert!(
                            last_right <= bar.btn_reset.left - K_BAR_GROUP_GAP + 0.6,
                            "{w}x{h} s{scale}: tabs 与动作键重叠"
                        );
                    }
                    let c = &p.card;
                    for (name, rc) in [
                        ("cover", c.cover),
                        ("title", c.title),
                        ("artist", c.artist),
                        ("lyrics", c.lyrics),
                        ("progress", c.progress),
                        ("btn_prev", c.btn_prev),
                        ("btn_play", c.btn_play),
                        ("btn_next", c.btn_next),
                        ("btn_mute", c.btn_mute),
                        ("volume_track", c.volume_track),
                        ("toast", c.toast),
                    ] {
                        assert_rect_inside(w, h, radius, name, rc);
                    }
                    // 底部行内部不重叠。
                    assert!(c.btn_next.right <= c.btn_mute.left + 0.6, "{w}x{h} s{scale}: next/mute");
                    assert!(
                        c.btn_mute.right <= c.volume_track.left + 0.6,
                        "{w}x{h} s{scale}: mute/track"
                    );
                }
            }
        }
    }

    /// 极端窄高：容量公式触底（300×520、radius 被夹到 150 → 容量 1）→ total=4 溢出时
    /// 只显示 1 个「…」槽（`tab_count=0, has_more=true`），无真实 tab；「…」可点、不压右侧动作键。
    #[test]
    fn hidden_slots_when_narrow_tall() {
        let p = layout(300.0, 520.0, 1.0, 200.0);
        let bar = &p.bar;
        assert_eq!(bar.tab_gap, 10.0, "间距字段恒 10（只有 pitch 兜底压缩）");
        assert_eq!(bar.total_tabs, K_BUILTIN_TABS);
        assert!(bar.has_more, "300×520 容量=1 < 4 → 溢出");
        assert_eq!(bar.tab_count, 0, "visible_real = capacity-1 = 0");
        assert_eq!(bar.slot_count, 1, "只剩 1 个「…」槽");
        assert!(!bar.overflow, "1 个「…」仍放进 avail（不需要 pitch 压缩）");
        assert!(bar.more.width() > 0.0, "「…」有布局矩形");
        assert_eq!(
            panel_hit(&p, bar.more.center_x(), bar.more.center_y()),
            Some(PanelHit::More),
            "「…」可点"
        );
        for i in 0..K_TAB_SLOTS {
            assert_eq!(bar.tabs[i], Rect::default(), "隐藏槽位不布局");
            assert_eq!(
                panel_hit(&p, bar.tabs[i].center_x(), bar.tabs[i].center_y()),
                None,
                "隐藏槽位不可点"
            );
        }
        // 可见的最后槽（这里是「…」）不与复位键重叠。
        assert!(
            bar.more.right <= bar.btn_reset.left + 0.51,
            "more right={} reset left={}",
            bar.more.right,
            bar.btn_reset.left
        );
        // 没有任何真实 tab 被布局/可点。
        assert_eq!(panel_hit(&p, bar.left_inset + 1.0, 20.0), Some(PanelHit::More));
    }

    /// 收起态（半径很小）布局逐位不变：与 radius=0 的旧公式输出完全相等。
    #[test]
    fn collapsed_layout_unchanged() {
        let pill_radius = crate::params::make_pill_for(35.0, 1.0).radius;
        let with_radius = layout(510.0, 57.0, 1.0, pill_radius);
        let old = layout(510.0, 57.0, 1.0, 0.0);
        assert_eq!(with_radius, old, "收起态/小半径必须与 v0.5.9 输出逐位一致");
    }
}
