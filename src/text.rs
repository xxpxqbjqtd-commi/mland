//! 文字层：DirectWrite + Direct2D，在玻璃 pass 之后把时间/电量/标题合成到 swapchain 后缓冲上。
//!
//! 绑定关系：D2D 的 `ID2D1Device` 从同一个 D3D11 设备的 `IDXGIDevice` 创建，
//! 每帧从 `IDXGISwapChain1::GetBuffer(0)` 取当前后缓冲建 D2D target bitmap，画完 `EndDraw` 再
//! `Present`。字号用 DIP 表示、D2D DPI 设为 96×dpiScale，所以 10.5pt / 13.5pt 会随系统 DPI 等比放大。
//!
//! 颜色约定：文字统一白色、90% 不透明（预乘 alpha 交给 DComp）。
//!
//! # task-58：文字层缓存（脏时才重画 + 离屏位图）
//!
//! 改前每个 presentation 帧都完整重画文字层：`GetBuffer → CreateBitmapFromDxgiSurface →
//! BeginDraw → DrawText ×(10×字符串数) → EndDraw`（每个字符串阴影 3×3 共 9 次 + 正文 1 次）。
//! 展开态 6 个字符串 = 60 次 DrawText，每次 DrawText 都要重做文字分析/布局/光栅化，
//! 实测 render_us 中位数 1.15ms（`--no-text` 仅 0.11ms）→ 文字层占整帧 ~90%。
//!
//! 现在：把文字层**只在脏时**画到一张**离屏 D2D 位图**（预乘 alpha、整窗尺寸、DPI = 96×scale），
//! 缓存有效时每帧只做一次 `DrawBitmap` 把整层 1:1 合成到后缓冲（预期 0.1~0.3ms）。
//!
//! ## 缓存失效条件（任一变化才重画；见 `CacheKey::mismatch`）
//! 1. **文字内容**：`time` / `battery`（时钟每分钟一次、电量变化）
//! 2. **面板尺寸**：`width` / `height`（展开↔收起、展开/收起动画每一步；窗口 device px）
//! 3. **DPI 缩放**：`content.scale`（拖动跨显示器、系统缩放变化）
//! 4. **布局**：`expanded`（收起态两段式 / 展开态四行 + 齿轮）
//! 5. **字号缩放 / 字体族**：`set_font_scale()` / `set_font_family()` 重建 DirectWrite 格式
//!    （`format_gen` +1；v0.9.0 字体族只换 family，字号/字重/对齐不变）
//! 6. **齿轮 hover**：`gear_hover`（底色 10% → 18%）
//! 7. **阴影开关** `shadow` / **水平偏移** `offset_x`（验收钩子 `--no-text-shadow` / 兼容参数）
//! 8. **收起胶囊频谱**（v0.14.0）：`spectrum` 5×0..=100 变化 → 重画收起层；展开布局忽略；
//!    展开/收起动画期忽略（冻结目标层，动画结束静态帧补一次）
//!
//! 深/浅色调（tone）**不进缓存键**：文字颜色恒为白色 90%，tone 只影响玻璃 pass，无需重画文字。
//!
//! ## 位图生命周期
//! 离屏位图按 `(device px 尺寸, DPI)` 分配并复用；尺寸或 DPI 变化（动画中每帧都会变）才重建。
//! 位图不引用 swapchain 后缓冲，所以 `Present` / `ResizeBuffers` 前不会成为悬挂引用；
//! 每帧结束时照旧 `SetTarget(None)` 释放后缓冲目标 bitmaps。
//!
//! ## task-58b：动画期间冻结（尺寸逐帧变化不重画）
//! 展开/收起动画中窗口尺寸**每帧都在变**（945×396 → 939×391 → …）。如果按「面板尺寸变化」失效，
//! 就会每帧重画文字（2~2.7ms）+ **每帧重建 1.8MB D2D 位图**（释放旧 target 位图常伴随 GPU 同步），
//! 实测把 60fps 动画打出 48~84ms 的卡顿帧（外部 3ms 采样窗口尺寸序列：37 帧 / >33ms=6）。
//! 现在：尺寸**逐帧变化**时**冻结**——直接用上一张已渲染好的位图 1:1 合成（不重画、不重建位图）；
//! 尺寸**稳定后**（下一帧尺寸与上一帧相同）立刻按最终尺寸重画一次 → 终态画质与改前一致。
//! 动画期间若**布局/内容/字号等非尺寸因素**变化（例如 expanded 在进度 50% 翻转），仍重画一次
//! （单次 2ms，可接受），保证文字布局跟改前一样在 50% 处切换。
//!
//! ## task-58c：合成偏移（Phase 1 stage 支持）
//! 「动画期临时放大 stage」时窗口尺寸恒定、**面板矩形在窗口内逐帧移动**。文字层布局只依赖面板尺寸
//! （与 stage 无关），所以：
//! - 离屏层按**面板尺寸**渲染（布局不变，缓存不失效）；
//! - 每帧只把合成位置平移 `set_composite_offset(dx, dy)`（D2D 世界变换，DIP）→ **零重画**；
//! - 与 `TextContent.offset_x` 的区别：`offset_x` 是烘焙进离屏层的（进缓存键、触发重画），
//!   本偏移只作用于 `DrawBitmap` 的变换，不进缓存键、不动位图内容。
//!
//! ## v0.12.1：展开/收起动画零闪烁（显式动画态 + 目标布局冻结层）
//!
//! 旧实现靠「stage 活跃（窗口 != 面板）或尺寸与上一帧不同」**猜**动画态，有两个结构性缺陷：
//! 1. 收起首帧窗口 == 面板（都是 960×480）且尺寸未变 → 误判成静态 → 把收起布局按 960×480
//!    重画进收起槽，槽被污染；随后各帧复用这张 960×480 层，收起布局的 time/battery
//!    在纵向居中（y=160 DIP）被缩小的面板裁掉 → 空玻璃帧、末帧文字才跳出来。
//! 2. 展开动画期 `panel_radius_dip` 传的是玻璃插值圆角，而展开布局的缓存键含 `panel_radius_cq`
//!    → 每帧 `panel_radius` 整层重画；同时 `card_active()=false` 让展开期只画占位页。
//!
//! 现在：main 显式传 [`AnimTarget`]（目标布局 + 目标稳定尺寸）。动画期文字层总是按**目标布局的
//! 稳定尺寸**渲染/复用（首次展开/收起按目标尺寸画一次，之后冻结；绝不把收起层画进大尺寸）；
//! 合成时按锚定裁剪/居中（展开=左上，收起=居中）。缓存键在收起布局下只保留收起层真正用到的字段，
//! 展开动画期传目标稳定圆角，保证整段动画只有首次必要渲染。每段动画结束打印
//! `text cache anim summary frames/redraws/frozen/reasons` 供验收。
//!
//! ## 每帧复合耗时埋点（`text comp` 日志）
//! 每帧把「GetBuffer → 建后缓冲位图 → 合成 → EndDraw → 释放」拆成 7 段计时（µs），
//! 按「动画帧 / 静态帧」两个累计器各攒满 60 帧打一条 avg/p95/max 日志，
//! 用于定位 D2D 每帧固定开销（创建/释放/EndDraw 是否才是大头）。
//!
//! ## 画质
//! 阴影 9 次（3×3 邻域）+ 正文 1 次**全部保留**（不做任何降质）；离屏层为预乘 alpha 8bit，
//! 合成用 `NEAREST` + 1:1 像素映射，与改前逐像素一致（`--dump` 前后 MAE=0，见 verify/textperf/REPORT.md）。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::Instant;

use windows::core::{w, Interface, BOOL, PCSTR, PCWSTR};
use windows_numerics::{Matrix3x2, Vector2};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_BEZIER_SEGMENT, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
    D2D1_FIGURE_END_CLOSED, D2D1_FILL_MODE_WINDING, D2D1_GRADIENT_STOP,
    D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap1, ID2D1Brush, ID2D1DCRenderTarget, ID2D1DeviceContext,
    ID2D1Factory, ID2D1Factory1, ID2D1Geometry,
    ID2D1GeometrySink, ID2D1LinearGradientBrush, ID2D1PathGeometry1, ID2D1SolidColorBrush,
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_ARC_SEGMENT, D2D1_ARC_SIZE_SMALL, D2D1_COMBINE_MODE,
    D2D1_COMBINE_MODE_EXCLUDE, D2D1_COMBINE_MODE_INTERSECT, D2D1_COMBINE_MODE_UNION,
    D2D1_BITMAP_OPTIONS, D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_NONE,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_BUFFER_PRECISION_8BPC_UNORM,
    D2D1_COLOR_INTERPOLATION_MODE_STRAIGHT, D2D1_COLOR_SPACE_SRGB,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_PRIMITIVE_BLEND_COPY,
    D2D1_PRIMITIVE_BLEND_SOURCE_OVER, D2D1_ROUNDED_RECT, D2D1_SWEEP_DIRECTION_CLOCKWISE,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DCOMPILE_OPTIMIZATION_LEVEL3};
use windows::Win32::Graphics::Direct3D::{D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11BlendState, ID3D11Buffer, ID3D11DepthStencilView, ID3D11Device, ID3D11DeviceContext,
    ID3D11PixelShader, ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11SamplerState,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER,
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BLEND_DESC,
    D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD, D3D11_BUFFER_DESC,
    D3D11_CPU_ACCESS_WRITE, D3D11_CULL_NONE, D3D11_FILL_SOLID, D3D11_FILTER_MIN_MAG_MIP_POINT,
    D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_WRITE_DISCARD, D3D11_RASTERIZER_DESC, D3D11_SAMPLER_DESC,
    D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
    D3D11_VIEWPORT,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_HIT_TEST_METRICS, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGISurface, IDXGISwapChain1};

use crate::media_card::{self, CardData, CardPartialKey, CoverBitmap};

/// 25.4mm / 72pt × 96dpi：pt → DIP 的换算系数。
const PT_TO_DIP: f32 = 96.0 / 72.0;

/// 版本号唯一来源：Cargo.toml 的 `package.version`（编译期写入二进制，随版本自动更新）。
/// 岛展开态与设置窗「版本」行都从这里取，禁止再写死 `v0.3` / `0.3.0` 字面量。
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

/// 岛展开态右上角显示用（带 `v` 前缀，如 `v0.3.0`）。
pub const APP_VERSION_TAG: &str = concat!("v", env!("CARGO_PKG_VERSION"));

/// v0.5.10：功能栏容量不足（`bar.overflow`）的日志只打一次（布局是纯函数，不能在里面打）。
static LOGGED_BAR_OVERFLOW: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// 每帧耗时埋点：每个累计器攒满这么多帧就打一条 avg/p95/max 日志（动画 ~50 帧/段、静态 10~30fps）。
const COMP_LOG_EVERY_FRAMES: u64 = 60;

/// 缓存诊断日志：重画（脏帧）至少隔这么久再打一条（动画中途尺寸每帧变，不能每帧写盘）。
const REDRAW_LOG_MIN_MS: u128 = 500;
/// 缓存诊断日志：命中/重画统计（含命中率）每 10s 打一条（与 app 的 `capture dupFrames5s` 同级量级）。
const STATS_LOG_MIN_MS: u128 = 10_000;

/// 文字层动画目标（由 main 显式给出；`None` = 静态稳定态）。
///
/// - `expanded`：目标布局（与 `TextContent.expanded` 同源；动画一开始就切到目标态）；
/// - `px`：目标布局的**稳定尺寸**（device px）——展开 = 展开面板尺寸；收起 = 胶囊尺寸。
///
/// 动画期不再靠「窗口 != 面板 / 尺寸变化」猜动画态（收起首帧窗口==面板是 v0.12.0 空玻璃帧的根因）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct AnimTarget {
    pub expanded: bool,
    pub px: (i32, i32),
}

/// v0.22：顶部动态功能区的一个真实 tab（内置或插件），由 main 每帧组装。
///
/// `TextContent.bar_tabs` 传**全量** tab（按最终顺序，含被「…」隐藏的；`len() == total_tabs`）。
/// `paint_function_bar` 只画可见前缀 `0..bar.tab_count`：插件图标 `Some` 时按 `icon_gen` 缓存
/// 位图并 24 DIP 居中；`None` 时画 glyph（插件→PluginTile；内置→`GlyphId::for_tab(kind)`）。
#[derive(Clone, Copy, Debug)]
pub struct BarTabView<'a> {
    /// 内置 = 其 `PanelTab`；插件 = `PanelTab::Plugins`。
    pub kind: media_card::PanelTab,
    /// 是否插件 tab（决定 icon=None 时的回退 glyph 与 label 语义）。
    pub plugin: bool,
    /// tab 标签（顺序/标签变化由 main 的 `bar_sig` 进缓存键；顶部只画图标）。
    #[allow(dead_code)]
    pub label: &'a str,
    /// 已解码插件图标（raw 或 auto 烘焙，预乘 BGRA；`None` = 用 glyph）。
    pub icon: Option<&'a CoverBitmap>,
    /// 图标内容代号（全局唯一；变化 → 重画 + 重建位图缓存）。
    pub icon_gen: u64,
    /// v0.26.7（待发布）：插件清单 `slotGlyph` 指定的内置单色字形（如 `"battery"` → 苹果电池 `GlyphId::Battery`）；
    /// 存在时**优先于** PNG `slotIcon`，与左侧内置功能图标同一套字形/主题色（选中 accent、未选中灰白）。
    pub(crate) glyph: Option<GlyphId>,
}

/// 本帧要画的文字内容（由 main 计算，内容不变就不触发重绘）。
pub struct TextContent<'a> {
    pub time: &'a str,
    pub battery: &'a str,
    pub expanded: bool,
    pub scale: f32,
    /// 是否先画一层暗阴影（浅底/深底都能读）。--no-text-shadow 可关掉做 before/after 截图。
    pub shadow: bool,
    /// 文字层整体水平偏移（DIP）：task-55 起窗口 = 面板，偏移恒为 0；D2D 目标仍是整窗后缓冲，
    /// 保留该参数是为兼容旧调用方（LOD / 未来的留白方案）。
    /// 玻璃投影 pass 让窗口变大后加这个字段，面板内排版坐标完全不变。
    pub offset_x: f32,
    /// 面板玻璃圆角（DIP，已含设置里的圆角叠加）：卡片圆角 = 它 − 20 DIP（同心圆角）。
    ///
      /// v0.12.1：**展开动画期必须传目标布局的稳定圆角**（展开完成时的 `u.radius/scale`），
      /// 不能传玻璃的逐帧插值圆角——否则展开布局的 `panel_radius_cq` 缓存键每帧失效、整层重画。
      pub panel_radius_dip: f32,
      /// v0.20.0：**当前帧**玻璃圆角（DIP，逐帧插值；只用于合成时的圆角裁剪，**不进缓存键**）。
      /// 与 `panel_radius_dip`（目标稳定值，供布局/缓存）分开：裁剪必须跟随玻璃的实际轮廓。
      pub glass_radius_dip: f32,
      /// v0.20.0：当前帧玻璃超椭圆指数（与 shader 的 capsule 混合同源；只用于合成裁剪，不进缓存键）。
      pub glass_shape_n: f32,
      /// v0.20.1：当前帧**当前面板**在 stage 内的矩形（DIP：x,y,w,h）→ 圆角裁剪窗口。
      /// 展开动画期内容层固定在目标位置（main 用固定 stage offset 合成），裁剪窗口仍跟随
      /// 当前面板（从中心向四面打开）→ 内容不随面板中心/弹簧晃动，只被圆角窗逐步揭示。
      /// 只用于合成裁剪，不进缓存键。
      pub glass_clip_rect_dip: [f32; 4],
    /// v0.5.1 卡片黑色渐变叠加层档位：`true` = dark（画叠加层，峰值 α 0.55）；
    /// `false` = clear（**不画叠加层**，保持纯白/透明模糊的原观感）。
    ///
    /// 只影响**卡片区域**（媒体页/消息页/待办页同一张卡片）；媒体 tab 的「无会话占位页」不画。
    /// 进缓存的键——tone 变化必须整层重画（有无叠加层不同）。
    pub dark_tone: bool,
    /// v0.5.11 内容颜色自适应：顶部功能区是否用黑字（浅背景）。
    /// 由 main 根据采样/滞回/EMA 决策 + tone 修正后传入；进缓存键（变化只重画一次文字层）。
    pub bar_dark_text: bool,
    /// v0.5.11 内容颜色自适应：下方文字与显示区是否用黑字（浅背景）。
    pub content_dark_text: bool,
    /// 当前选中的功能分区 tab（顶部功能区高亮 + 内容页切换）。
    pub tab: media_card::PanelTab,
    /// 当前 tab 的页面数据：媒体页 = [`media_card::CardData`]；消息/待办 = 列表数据。
    pub tab_content: media_card::TabContent<'a>,
    /// 列表页首行在全部条目里的偏移（滚轮滚动；进缓存键，不改变布局几何）。
    pub list_scroll: usize,
    /// 列表页 hover 目标（待办删除 × 高亮；进缓存键：变化只重画文字层）。
    pub list_hover: media_card::ListHover,
    /// v0.5.9：媒体页歌词区最多显示行数（设置 `lyrics_lines`，1..=7）。
    /// 进缓存键：同一面板高度下改设置也要重画（只改可见行数，不改盒几何）。
    pub lyrics_lines: u32,
    /// 顶部功能区 hover 目标（进缓存键：hover 变化只重画文字层）。
    pub bar_hover: media_card::PanelHover,
    /// v0.22：顶部动态功能区全量 tab（顺序 = 显示顺序；含被隐藏的）。空切片（旧调用/单测回退）→ 4 内置。
    pub bar_tabs: &'a [BarTabView<'a>],
    /// v0.22：当前页在**可见真实 tab** 中的下标（被隐藏/无 → `None`）。
    pub bar_selected: Option<usize>,
    /// v0.22：main 计算的动态 bar 签名（顺序/标签/icon_gen/长度；变化 → 重画）。
    pub bar_sig: u64,
    /// v0.22：当前页是插件且被隐藏（溢出到「…」）→ 「…」高亮。
    pub bar_more_active: bool,
    /// 「恢复默认位置」是否处于二次确认态（图标高亮）。
    pub bar_armed: bool,
    /// 卡片内 Toast（复位确认 / 已恢复 / seek 不支持提示）；`None` = 不显示。
    ///
    /// Toast 是**整层**内容（不进 2Hz 局部重绘键）：布局保证它在进度条上方，
    /// 局部重绘区域不会擦到它。
    pub toast: Option<media_card::ToastView<'a>>,
    /// v0.8：**内容重绘**（歌词块局部重绘）的最小间隔（µs），由 main 按
    /// `min(60, 帧率上限)` 计算后传入。抓屏驱动的渲染帧不把歌词重绘率抬到渲染帧率：
    /// 距上次歌词重绘不足该间隔时，本帧跳过歌词块部分重绘（层里保留上一版歌词，最多晚一帧），
    /// `drawn_card` 不更新 → 下一帧仍视为脏、gap 到点后一次性补齐。
    /// `0.0` = 不限制（v0.7.5 旧行为，用于 A/B 与兜底）。
    pub content_gap_us: f64,
    /// v0.12.1：动画目标（`None` = 静态稳定态）。文字层据此选择目标布局稳定尺寸渲染/冻结，
    /// 并在合成时按锚定放进当前面板（展开=左上裁剪，收起=居中）。详见 [`AnimTarget`]。
    pub anim: Option<AnimTarget>,
    /// v0.14.1：收起胶囊媒体态（播放中：左专辑封面 + 右频谱；替换时钟/电量）。`None` = 经典时钟+电量布局。
    /// 只由 main 在「收起稳定态 && 媒体正在播放 && 未被 --no-spectrum/--no-text 关闭」时传 `Some`；
    /// 展开/动画/贴边/暂停/拖动传 `None`。进收起层缓存键；展开布局忽略；动画期忽略（见 `CacheKey::mismatch`）。
    pub capsule_media: Option<CapsuleMediaView<'a>>,
}

impl<'a> TextContent<'a> {
    /// 当前媒体卡片数据（只有 Media tab 且会话可用时是 Some）。
    pub fn media(&self) -> Option<&'a CardData<'a>> {
        match &self.tab_content {
            media_card::TabContent::Media(card) => *card,
            media_card::TabContent::Messages(_)
            | media_card::TabContent::Todo(_)
            | media_card::TabContent::Clipboard(_) => None,
            | media_card::TabContent::Plugins(_) => None,
        }
    }
}

/// v0.22：顶部动态功能区总 tab 数；空 `bar_tabs`（旧调用/单测）回退 4 个内置 tab。
fn bar_total_tabs(content: &TextContent<'_>) -> usize {
    if content.bar_tabs.is_empty() {
        media_card::K_BUILTIN_TABS
    } else {
        content.bar_tabs.len()
    }
}

/// v0.14.1：收起胶囊媒体态（媒体播放中）——左侧封面 + 右侧频谱（替换电量）；无媒体播放时 `None` → 时钟+电量。
///
/// - `cover`：当前专辑封面（圆角已烘焙；`None` = 画占位封面）；`cover_gen` 变化 → 重建 D2D 位图并重画；
/// - `bars`：5 段条高（0..=100）；`None` = 采集未就绪（右侧回退显示电量，避免空缺）。
#[derive(Clone, Copy)]
pub struct CapsuleMediaView<'a> {
    pub cover: Option<&'a CoverBitmap>,
    pub cover_gen: u32,
    pub bars: Option<[u8; crate::spectrum::K_BARS]>,
}

/// 收起层缓存键里的媒体态投影（`bars` + 封面身份）。
#[derive(Clone, PartialEq, Eq, Debug)]
struct CapsuleMediaKey {
    bars: Option<[u8; crate::spectrum::K_BARS]>,
    cover_gen: u32,
    has_cover: bool,
}

/// 离屏文字层的缓存键：任一字段变化 → 必须重画离屏位图。
///
/// 说明：`font_scale` 不直接存，存 `format_gen`（`set_font_scale` 每次真的改了格式就 +1），
/// 这样「同一个字号重复设置」不会误触发重画。
#[derive(Clone, PartialEq, Eq, Debug)]
struct CacheKey {
    width: i32,
    height: i32,
    /// f32 的位模式（避免 NaN/精度比较问题；scale 来自系统 DPI，值域 1.0~3.0）。
    scale_bits: u32,
    format_gen: u32,
    expanded: bool,
    shadow: bool,
    /// 顶部功能区 hover（编码后）：hover 变化必须重画图标/底色。
    bar_hover: u8,
    /// v0.22：动态顶部功能区内容签名（顺序/标签/icon_gen/长度）+ 选中下标 + 「…」高亮。
    /// 任一项变化 → 重画文字层（选中态/图标位图/「…」高亮都在同一层）。
    bar_sig: u64,
    bar_selected: i32,
    bar_more_active: bool,
    /// 「恢复默认位置」确认态（图标高亮）。
    bar_armed: bool,
    offset_x_bits: u32,
    /// 面板玻璃圆角（0.01 DIP 量化）：卡片圆角由它推导，变了必须重画。
    panel_radius_cq: u32,
    /// v0.5.1 卡片黑色渐变叠加层档位（dark 画 / clear 不画）：tone 变 → 整层重画。
    dark_tone: bool,
    /// v0.5.11 内容颜色自适应（两区分别进键）：变化 → 文字层重画一次。
    bar_dark_text: bool,
    content_dark_text: bool,
    time: String,
    battery: String,
    /// 当前 tab + 列表页数据（消息/待办；媒体页数据在 `card` 里）。
    tab: u8,
    /// v0.9.2：界面语言（0 = zh-CN / 1 = en-US）。岛内静态文案（暂无播放/添加待办/暂无歌词…）
    /// 按全局语言现画，切换语言必须整层重画一次。
    lang: u8,
    /// v0.5.9：媒体页歌词可见行数上限（设置值；同高度下改设置也要重画）。
    lyrics_lines: u8,
    list: Option<ListCacheKey>,
    /// 卡片内 Toast（文案 + α 量化）。
    toast: Option<ToastCacheKey>,
    /// v0.14.1：收起胶囊媒体态（封面身份 + 5×0..=100 条高；展开布局恒 None；动画期不参与比较）。
    capsule_media: Option<CapsuleMediaKey>,
    /// v0.4 卡片**静态**内容（进度不在内：2Hz 走局部重绘）。
    card: Option<CardCacheKey>,
}

/// 列表页（消息/待办）静态内容的缓存键：任一变化 → 整层重画。
///
/// `scroll` / `hover` 也进键：滚动只换可见窗口、删除 × 高亮只改一行，但都是文字层内容变化。
  #[derive(Clone, PartialEq, Eq, Debug, Default)]
  struct ChartKey {
      kind: u8,
      unit: String,
      labels: Vec<String>,
      values: Vec<u32>,
  }

  /// v0.25.0：列表行缓存键（含插件富组件字段）。
  #[derive(Clone, PartialEq, Eq, Debug, Default)]
  struct RowKey {
      kind: u8,
      app: String,
      primary: String,
      secondary: String,
      time: String,
      done: bool,
      chip: String,
      value: String,
      placeholder: String,
      disabled: bool,
      primary_style: bool,
      chart: Option<ChartKey>,
  }

  #[derive(Clone, PartialEq, Eq, Debug)]
  struct ListCacheKey {
      /// 0 = 消息页 / 1 = 待办页 / 2 = 剪贴板页 / 3 = 插件页。
      kind: u8,
      title: String,
      empty_text: String,
      rows: Vec<RowKey>,
      has_add: bool,
      /// v0.26.1：标题行入口（矩形量化 + 文案 + 是否已打开）。
      title_action: Option<(u32, u32, u32, u32, String, bool)>,
      scroll: usize,
      hover: u16,
  }

fn list_cache_key(content: &TextContent<'_>) -> Option<ListCacheKey> {
    let (kind, page) = match &content.tab_content {
        media_card::TabContent::Messages(page) => (0u8, page),
        media_card::TabContent::Todo(page) => (1, page),
        media_card::TabContent::Clipboard(page) => (2, page),
        media_card::TabContent::Plugins(page) => (3, page),
        media_card::TabContent::Media(_) => return None,
    };
    Some(ListCacheKey {
        kind,
        title: page.title.to_string(),
        empty_text: page.empty_text.to_string(),
          rows: page
              .rows
              .iter()
              .map(|r| RowKey {
                  kind: r.kind as u8,
                  app: r.app.to_string(),
                  primary: r.primary.to_string(),
                  secondary: r.secondary.to_string(),
                  time: r.time.to_string(),
                  done: r.done,
                  chip: r.chip.to_string(),
                  value: r.value.to_string(),
                  placeholder: r.placeholder.to_string(),
                  disabled: r.disabled,
                  primary_style: r.primary_style,
                  chart: r.chart.map(|c| ChartKey {
                      kind: if c.kind == crate::plugin::ChartKind::Bar { 0 } else { 1 },
                      unit: c.unit.clone(),
                      labels: c.labels.clone(),
                      values: c.values.iter().map(|v| v.to_bits()).collect(),
                  }),
              })
              .collect(),
          has_add: page.add_button.is_some(),
          title_action: page.title_action.map(|r| {
              (
                  r.left.to_bits(),
                  r.top.to_bits(),
                  r.right.to_bits(),
                  r.bottom.to_bits(),
                  page.title_action_label.to_string(),
                  page.title_action_active,
              )
          }),
          scroll: content.list_scroll,
        hover: content.list_hover.code(),
    })
}

/// Toast 的缓存键：文案 + 透明度量化（0..=1000）。
#[derive(Clone, PartialEq, Eq, Debug)]
struct ToastCacheKey {
    text: String,
    alpha_q: u16,
}

/// 卡片静态内容的缓存键（任一变化 → 整层重画）。
///
/// 注意：`position_ms` **不在**这里 —— 播放中每 500ms 变一次，由 `draw()` 的
/// 「进度局部重绘」分支处理（见 `paint_progress_block`），不触发整层重画。
///
/// v0.5.13：歌词的 **当前行 / 逐字擦除进度 / 滚动动画偏移**也不在这里 ——
/// 换行、擦除、滚动每帧都可能变，全部走**歌词块局部重绘**（`CardPartialKey.lyric`）。
/// 这里只保留「歌词数据本体的结构性变化」（行文本/时间/有无时间轴/有无词级数据）。
#[derive(Clone, PartialEq, Eq, Debug)]
struct CardCacheKey {
    title: String,
    artist: String,
    playing: bool,
    duration_ms: u64,
    has_cover: bool,
    cover_gen: u32,
    /// 歌词（行内容 + 时间轴结构）：行变了才整层重画。
    lyrics: Option<LyricsCacheKey>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
struct LyricsCacheKey {
    synced: bool,
    /// `(start_ms, end_ms, text)`：换行/改时间轴/改文本 → 整层重画。
    lines: Vec<(u64, u64, String)>,
    /// 词级数据总量（词个数 + 词字符数）：行级 ↔ 词级数据切换时也要整层重画。
    words_shape: (usize, usize),
}

impl LyricsCacheKey {
    fn from_view(view: &media_card::LyricsView<'_>) -> LyricsCacheKey {
        let mut words_shape = (0usize, 0usize);
        for line in view.lines {
            words_shape.0 += line.words.len();
            for w in line.words {
                words_shape.1 += w.text.chars().count();
            }
        }
        LyricsCacheKey {
            synced: view.synced,
            lines: view.lines.iter().map(|l| (l.start_ms, l.end_ms, l.text.to_string())).collect(),
            words_shape,
        }
    }
}

impl CardCacheKey {
    fn from_card(card: &CardData<'_>) -> CardCacheKey {
        CardCacheKey {
            title: card.title.to_string(),
            artist: card.artist.to_string(),
            playing: card.playing,
            duration_ms: card.duration_ms,
            has_cover: card.cover.is_some(),
            cover_gen: card.cover_gen,
            lyrics: card.lyrics.as_ref().map(LyricsCacheKey::from_view),
        }
    }
}

/// 当前帧的卡片静态键（None = 无媒体卡片 = 占位页）。
fn card_cache_key(content: &TextContent<'_>) -> Option<CardCacheKey> {
    content.media().map(CardCacheKey::from_card)
}

/// 当前帧的 Toast 键（None = 不显示）。
fn toast_cache_key(content: &TextContent<'_>) -> Option<ToastCacheKey> {
    content.toast.as_ref().map(|t| ToastCacheKey {
        text: t.text.to_string(),
        alpha_q: (t.alpha.clamp(0.0, 1.0) * 1000.0).round() as u16,
    })
}

/// 面板圆角量化到 0.01 DIP（避免 spring 插值产生的末位抖动导致整层重画）。
///
/// ⚠️ 只有**展开态**才进缓存键：展开/收起动画期圆角逐帧插值变化，若收起态也进键，
/// 会让文字层在动画期每帧重画（正是 task-58c 花力气消掉的 p95 尖峰）。
/// v0.12.1：**展开动画期 main 传目标稳定圆角**（= 展开完成时的 `u.radius/scale`），不是玻璃插值
/// 圆角，所以这个键在整段展开动画里恒定；收起布局不画卡片/不用圆角，故恒为 0。
fn card_panel_radius_key(content: &TextContent<'_>) -> u32 {
    if content.expanded {
        quantize_radius(content.panel_radius_dip)
    } else {
        0
    }
}

fn quantize_radius(r: f32) -> u32 {
    if r.is_finite() {
        (r * 100.0).round().clamp(0.0, u32::MAX as f32) as u32
    } else {
        0
    }
}

impl CacheKey {
    fn from(
        width: i32,
        height: i32,
        scale: f32,
        format_gen: u32,
        content: &TextContent<'_>,
    ) -> CacheKey {
        // v0.12.1：收起布局只画 time/battery（+ 阴影/水平偏移），下面这些字段只影响展开布局：
        // 收起时一律归零/None，避免「展开态切过 tab / hover / toast / 圆角」导致收起层无谓重画
        // （用户真实日志里收起第一帧紧邻的 `reason=bar_hover` 就是这类）。展开布局仍全部进键。
        let expanded = content.expanded;
        CacheKey {
            width,
            height,
            scale_bits: scale.to_bits(),
            format_gen,
            expanded,
            shadow: content.shadow,
            bar_hover: if expanded { content.bar_hover.code() } else { 0 },
            bar_sig: if expanded { content.bar_sig } else { 0 },
            bar_selected: if expanded {
                content.bar_selected.map(|i| i as i32).unwrap_or(-1)
            } else {
                -1
            },
            bar_more_active: expanded && content.bar_more_active,
            bar_armed: expanded && content.bar_armed,
            offset_x_bits: content.offset_x.to_bits(),
            panel_radius_cq: card_panel_radius_key(content),
            dark_tone: expanded && content.dark_tone,
            bar_dark_text: expanded && content.bar_dark_text,
            content_dark_text: expanded && content.content_dark_text,
            time: content.time.to_string(),
            battery: content.battery.to_string(),
            tab: if expanded { content.tab.index() as u8 } else { 0 },
            lang: if expanded { crate::i18n::lang() as u8 } else { 0 },
            lyrics_lines: if expanded { content.lyrics_lines.min(255) as u8 } else { 0 },
            list: if expanded { list_cache_key(content) } else { None },
            toast: if expanded { toast_cache_key(content) } else { None },
            card: if expanded { card_cache_key(content) } else { None },
            capsule_media: if expanded {
                None
            } else {
                content.capsule_media.map(|m| CapsuleMediaKey {
                    bars: m.bars,
                    cover_gen: m.cover_gen,
                    has_cover: m.cover.is_some(),
                })
            },
        }
    }

    /// 比较当前帧参数与缓存键：`None` = 缓存有效；`Some(reason)` = 需要重画（reason 用于日志）。
    ///
    /// 检查顺序 = 优先级：开销最大/最上游的项（字号、DPI、尺寸、布局）优先报。
    fn mismatch(
        &self,
        width: i32,
        height: i32,
        scale: f32,
        format_gen: u32,
        content: &TextContent<'_>,
    ) -> Option<&'static str> {
        // 与 `CacheKey::from` 同一套投影：收起布局忽略「只影响展开布局」的字段。
        let expanded = content.expanded;
        if self.format_gen != format_gen {
            return Some("font_scale");
        }
        if self.scale_bits != scale.to_bits() {
            return Some("dpi_scale");
        }
        if self.width != width || self.height != height {
            return Some("panel_size");
        }
        if self.expanded != content.expanded {
            return Some("layout");
        }
        if self.shadow != content.shadow {
            return Some("shadow_toggle");
        }
        if self.bar_hover != if expanded { content.bar_hover.code() } else { 0 } {
            return Some("bar_hover");
        }
        if self.bar_armed != (expanded && content.bar_armed) {
            return Some("bar_armed");
        }
        // v0.22：动态顶部功能区（顺序/标签/icon_gen/长度签名、选中下标、被隐藏页的「…」高亮）。
        if self.bar_sig != if expanded { content.bar_sig } else { 0 } {
            return Some("bar_tabs");
        }
        if self.bar_selected
            != if expanded {
                content.bar_selected.map(|i| i as i32).unwrap_or(-1)
            } else {
                -1
            }
        {
            return Some("bar_selected");
        }
        if self.bar_more_active != (expanded && content.bar_more_active) {
            return Some("bar_more");
        }
        if self.offset_x_bits != content.offset_x.to_bits() {
            return Some("offset_x");
        }
        if self.tab != if expanded { content.tab.index() as u8 } else { 0 } {
            return Some("tab");
        }
        if self.lang != if expanded { crate::i18n::lang() as u8 } else { 0 } {
            return Some("language");
        }
        if self.lyrics_lines != if expanded { content.lyrics_lines.min(255) as u8 } else { 0 } {
            return Some("lyrics_lines");
        }
        if self.list != if expanded { list_cache_key(content) } else { None } {
            return Some("list");
        }
        if self.time != content.time || self.battery != content.battery {
            return Some("content");
        }
        // v0.14.1：收起胶囊媒体态（封面 + 条高；变化才重画收起层）。
        // 展开布局不画；动画期冻结目标层（动画结束后的静态帧再按实际封面/条高重画一次），避免逐帧重画。
        let cur_media = if expanded {
            None
        } else {
            content.capsule_media.map(|m| CapsuleMediaKey {
                bars: m.bars,
                cover_gen: m.cover_gen,
                has_cover: m.cover.is_some(),
            })
        };
        if content.anim.is_none() && self.capsule_media != cur_media {
            return Some("capsule_media");
        }
        if self.toast != if expanded { toast_cache_key(content) } else { None } {
            return Some("toast");
        }
        // v0.4 媒体卡片：无卡片时两边都是 None（走占位页）；有卡片时比静态内容。
        // v0.12.1：收起布局不画卡片/列表，当前卡片按 None 投影（收起槽永不因卡片变化重画）。
        let cur_card = if expanded { content.media() } else { None };
        match (&self.card, cur_card) {
            (None, None) => {}
            (Some(cached), Some(card)) => {
                if cached.title != card.title
                    || cached.artist != card.artist
                    || cached.playing != card.playing
                    || cached.duration_ms != card.duration_ms
                    || cached.has_cover != card.cover.is_some()
                    || cached.cover_gen != card.cover_gen
                    || cached.lyrics != card.lyrics.as_ref().map(LyricsCacheKey::from_view)
                {
                    return Some("card");
                }
            }
            _ => return Some("card"),
        }
        // 卡片圆角（同心圆角）在卡片键之后比：卡片出现/消失要优先报 "card"。
        if self.panel_radius_cq != card_panel_radius_key(content) {
            return Some("panel_radius");
        }
        // v0.5.1 卡片 scrim 强度档位：tone 切换（深色/通透）要重画卡片渐变。
        if self.dark_tone != (expanded && content.dark_tone) {
            return Some("card_scrim_tone");
        }
        // v0.5.11 内容颜色自适应：两区主题变化 → 文字层重画一次（不每帧重画）。
        if self.bar_dark_text != (expanded && content.bar_dark_text) {
            return Some("theme_bar");
        }
        if self.content_dark_text != (expanded && content.content_dark_text) {
            return Some("theme_content");
        }
        None
    }
}


/// 每个布局（0=collapsed / 1=expanded）各缓存一张「按该布局稳定尺寸渲染好」的离屏层。
///
/// task-58e（第二步，动画期零重画）：动画期间窗口/面板尺寸逐帧变化，但**文字层不重排**——
/// 直接用目标布局这张「最终尺寸」的层，按当前面板矩形裁剪合成（fly-island 做法）。
/// 尺寸/内容/字号/布局变化时才重画该布局的层。
struct LayerSlot {
    /// 该层渲染时对应的参数键（尺寸 + 内容 + 字号 + DPI …）。
    key: Option<CacheKey>,
    /// 离屏层（D3D11 纹理 = D2D 渲染目标 + D3D11 采样源）。
    layer: Option<LayerTarget>,
    /// 该层渲染时用的尺寸（device px）= 该布局的稳定尺寸。
    px: Option<(u32, u32)>,
    /// 该层的 DPI 位模式（= f32 of 96*scale）。
    dpi_bits: u32,
    /// v0.4 卡片：该层上**已画出的**进度块状态（进度 + 拖动预览 + 提示透明度）。与当前不同 →
    /// 走 2Hz / 拖动局部重绘（只擦/重画进度块），不整层重画。
    drawn_card: Option<CardPartialKey>,
    /// v0.8：该层上歌词块**上次实际重绘**的时刻（内容重绘封顶用；None = 还没画过）。
    last_lyric_paint: Option<Instant>,
}

impl LayerSlot {
    fn new() -> LayerSlot {
        LayerSlot { key: None, layer: None, px: None, dpi_bits: 0, drawn_card: None, last_lyric_paint: None }
    }
}

// ---------------------------------------------------------------- v0.5.13 逐字擦除测量缓存

/// 当前行歌词的「逐字像素 x 位置」缓存。
///
/// 擦除进度是连续值（词内按时间比例），渲染时把「字符小数位置」换算成像素 x：
/// 每个字的起点 x / 字宽只在**换行 / 改字号 / 改框宽**时用 DWrite 命中测试测一次
/// （`HitTestTextPosition` 每字一次，30 字约几十 µs），同一行内只做浮点插值 → 逐字推进无跳字。
#[derive(Default)]
struct LyricMeasureCache {
    key: Option<LyricMeasureKey>,
    /// 每个字符的起点 x（相对行矩形左边，已含行内对齐）与字符宽。
    char_x: Vec<f32>,
    char_w: Vec<f32>,
    /// 整行文本宽度（所有字宽之和；用于「全亮」快速路径）。
    total_w: f32,
}

#[derive(Clone, PartialEq, Eq)]
struct LyricMeasureKey {
    text: String,
    width_bits: u32,
    height_bits: u32,
    /// v0.9.0：用 `format_gen` 而非字号位模式 —— 字号缩放或**字体族**变化都会自增它，
    /// 换族后逐字像素位置必须重新测量（否则擦除位置按旧族字宽算）。
    format_gen: u32,
}

/// 本帧应该按哪个尺寸渲染/复用文字层（纯函数，单测覆盖）。
///
/// v0.12.1：**动画目标显式传入**（[`AnimTarget`]）——
/// - `anim = Some(a)`：一律用 `a.px`（目标布局的稳定尺寸）。首次展开 = 展开面板尺寸；
///   首次收起 = 胶囊尺寸；已有缓存时它与槽的稳定尺寸相同 → 命中冻结。
///   关键：收起首帧即使窗口 == 面板（都 960×480），也按胶囊尺寸渲染/复用，绝不把收起布局
///   画进 960×480 污染槽（旧实现靠 `stage || size_changed` 猜，首帧误判成静态）。
/// - `anim = None`（静态，或 tuck 等未显式动画目标的路径）：保留旧回退逻辑——
///   静态用当前面板尺寸；`fallback_animating`（stage 活跃或尺寸逐帧变化）时优先复用目标布局
///   上次稳定尺寸，首次展开且 stage 活跃时用 stage 窗口尺寸，否则退回当前面板尺寸。
fn resolve_render_size(
    anim: Option<AnimTarget>,
    fallback_animating: bool,
    stage: bool,
    window_px: (i32, i32),
    panel_px: (i32, i32),
    expanded_layout: bool,
    slot_px: Option<(i32, i32)>,
) -> (i32, i32) {
    if let Some(a) = anim {
        return (a.px.0.max(1), a.px.1.max(1));
    }
    if !fallback_animating {
        return panel_px;
    }
    if let Some(s) = slot_px {
        return s;
    }
    if stage && expanded_layout {
        return window_px;
    }
    panel_px
}

  /// 动画期冻结层的合成锚定（纯函数，单测覆盖）。
  ///
  /// - 展开目标（v0.20.0 起）：**居中**——目标布局在当前面板内水平+垂直居中，面板从中心向
  ///   上下左右**全向（四面）**揭示；不再左上锚定（旧版从左上/左下-右上对角露出，且内容会顶出
  ///   玻璃圆角）。面板长到目标尺寸时恰好 1:1 落在静态位置（末帧=静态）。
  /// - 收起目标：仍居中——收起层（胶囊尺寸的 time/battery）放在缩小中的面板中心：水平/垂直都居中，
  ///   全程可见、不闪没；面板缩到胶囊尺寸时恰好 1:1 落在静态位置（末帧=静态）。
  /// - 静态（无动画目标）：左上 1:1（逐字节不变）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LayerAnchor {
    TopLeft,
    Center,
}

  fn layer_anchor(anim: Option<AnimTarget>) -> LayerAnchor {
      match anim {
          // v0.20.0：展开与收起都居中（全向四面揭示）；静态保持左上 1:1。
          Some(_) => LayerAnchor::Center,
          _ => LayerAnchor::TopLeft,
      }
  }

/// v0.8：内容重绘封顶判定的时间容差（µs）。
///
/// 定时器/抓屏节拍抖动会让「本帧恰好到 gap」的 elapsed 只差 0.1~0.3ms → 判断成"未到"→
/// 隔帧掉一半：实测 30 档内容只剩 13.7/s、120 档只剩 37/s（期望 30 / 60）。加容差后按预期封顶。
const K_CONTENT_GATE_TOLERANCE_US: f64 = 500.0;

/// v0.8：内容（歌词块）局部重绘封顶判定（纯函数，单测覆盖）。
///
/// 距上次歌词重绘 `elapsed_us + 容差` 仍小于 `gap_us` 时**跳过**本帧歌词重绘（层里保留上一版），
/// 由下一帧补齐。`gap_us <= 0` = 不限制（旧行为/A-B 兜底）。
fn content_redraw_gated(elapsed_us: f64, gap_us: f64) -> bool {
    gap_us > 0.0 && elapsed_us + K_CONTENT_GATE_TOLERANCE_US < gap_us
}

/// 文字层的离屏缓存（`RefCell` 内部可变：main 侧调用点仍是 `&self.text`，本次改动不碰 main.rs）。
struct TextCache {
    /// 两种布局各自的离屏层缓存（collapsed / expanded）：动画期用目标布局的层裁剪合成。
    slots: [LayerSlot; 2],
    /// `set_font_scale` 真正改格式时自增；进缓存键。
    format_gen: u32,
    /// 上一帧的面板尺寸（device px）：识别「尺寸正在逐帧变化」（展开/收起动画）。
    last_size: Option<(i32, i32)>,
    /// task-58c：合成偏移（DIP，面板矩形在窗口/stage 内的位置）。只用于每帧 `DrawBitmap` 的平移，
    /// **不进缓存键**——偏移变化不触发重画。
    composite_offset: (f32, f32),
    /// 每帧复合耗时埋点（动画帧 / 静态帧分开累计）。
    comp: CompStats,
    /// 诊断：当前统计窗口内 / 累计被冻结（跳过重画）的帧数。
    frozen_window: u64,
    frozen_total: u64,
    /// 诊断计数：累计命中 / 累计重画。
    hits: u64,
    redraws: u64,
    /// 诊断计数：当前统计窗口内命中 / 重画。
    hits_window: u64,
    redraws_window: u64,
    /// v0.4 卡片：累计/窗口内「进度局部重绘」次数与耗时（µs）；用于验收 2Hz 路径性能与回退判定。
    partials: u64,
    partials_window: u64,
    partial_us_sum: f64,
    /// v0.5.13 歌词块局部重绘：累计/窗口内次数与耗时（µs）——单次 ≤0.6ms 与 30/60fps CPU 增量验收用。
    lyric_partials: u64,
    lyric_partials_window: u64,
    lyric_partial_us_sum: f64,
    /// v0.8 诊断：被内容重绘封顶跳过的歌词局部重绘帧数（窗口/累计）。
    lyric_gate_skips: u64,
    lyric_gate_skips_window: u64,
    /// 诊断日志限频用。
    last_redraw_log: Instant,
    last_redraw_reason: &'static str,
    last_stats_log: Instant,
    /// v0.12.1：单段动画（展开/收起）内的文字层帧数/重画数/冻结数/重画原因统计；
    /// 动画开始重置、动画结束（首个静态帧）打一条 `text cache anim summary` 日志。
    anim_active: bool,
    anim_frames: u64,
    anim_redraws: u64,
    anim_frozen: u64,
    anim_partials: u64,
    anim_reasons: Vec<(&'static str, u32)>,
}

/// 把 `(reason, 次数)` 列表压成 `initialx1,panel_radiusx22` 形式（日志/单测用）。
fn fmt_anim_reasons(reasons: &[(&'static str, u32)]) -> String {
    reasons
        .iter()
        .map(|(r, n)| if *n > 1 { format!("{r}x{n}") } else { (*r).to_string() })
        .collect::<Vec<_>>()
        .join(",")
}

impl TextCache {
    /// 动画态切换维护（纯计数，不碰 GPU）：进入动画时清零；退出时返回上一段动画的汇总串。
    fn anim_observe(&mut self, animating: bool) -> Option<String> {
        if animating {
            if !self.anim_active {
                self.anim_active = true;
                self.anim_frames = 0;
                self.anim_redraws = 0;
                self.anim_frozen = 0;
                self.anim_partials = 0;
                self.anim_reasons.clear();
            }
            self.anim_frames += 1;
            None
        } else if self.anim_active {
            self.anim_active = false;
            Some(format!(
                "frames={} redraws={} frozen={} partials={} reasons={}",
                self.anim_frames,
                self.anim_redraws,
                self.anim_frozen,
                self.anim_partials,
                fmt_anim_reasons(&self.anim_reasons)
            ))
        } else {
            None
        }
    }

    fn anim_note_redraw(&mut self, reason: &'static str) {
        if !self.anim_active {
            return;
        }
        self.anim_redraws += 1;
        if let Some(e) = self.anim_reasons.iter_mut().find(|(r, _)| *r == reason) {
            e.1 += 1;
        } else {
            self.anim_reasons.push((reason, 1));
        }
    }
}

/// v0.5.11 黑字主题画笔（浅背景用）：alpha 与白字主题逐项对应，只把"白"换成"黑"；
/// 歌词框底 / toast 底这类"内容底"在浅背景下必须提亮（黑 30% → 白 60% / 黑 55% → 白 85%）。
struct BlackBrushes {
    primary: ID2D1SolidColorBrush,
    icon66: ID2D1SolidColorBrush,
    bar_tab_selected: ID2D1SolidColorBrush,
    bar_tab_empty: ID2D1SolidColorBrush,
    bar_gear_fill: ID2D1SolidColorBrush,
    bar_gear_fill_hover: ID2D1SolidColorBrush,
    bar_gear_border: ID2D1SolidColorBrush,
    lyrics_dim: ID2D1SolidColorBrush,
    lyrics_active: ID2D1SolidColorBrush,
    lyrics_border: ID2D1SolidColorBrush,
    lyrics_plate: ID2D1SolidColorBrush,
    toast_fill: ID2D1SolidColorBrush,
    toast_border: ID2D1SolidColorBrush,
    list_title: ID2D1SolidColorBrush,
    list_body: ID2D1SolidColorBrush,
    list_time: ID2D1SolidColorBrush,
    list_done: ID2D1SolidColorBrush,
    list_sep: ID2D1SolidColorBrush,
    list_check: ID2D1SolidColorBrush,
    list_remove: ID2D1SolidColorBrush,
    list_remove_hover: ID2D1SolidColorBrush,
    track_bg: ID2D1SolidColorBrush,
    track_fill_drag: ID2D1SolidColorBrush,
    btn_fill: ID2D1SolidColorBrush,
    placeholder_fill: ID2D1SolidColorBrush,
    placeholder_icon: ID2D1SolidColorBrush,
      hint: ID2D1SolidColorBrush,
      hint_shadow: ID2D1SolidColorBrush,
      /// v0.26.4：插件 2 列卡片底色 / 描边（黑字主题：黑 8% / 黑 14%，对应白字主题的 card_fill/border）。
      tile_fill: ID2D1SolidColorBrush,
      tile_border: ID2D1SolidColorBrush,
}

/// v0.10.1：内容卡路径几何缓存键 = 卡片矩形（DIP，已按 device px 对齐）+ 面板玻璃圆角（f32 bits）。
///
/// 卡片只在展开稳定态出现；布局/半径变化才重建（settings 拖半径/尺寸、换 tab 高度变化）。
/// 与文本层 `CacheKey` 的 `panel_radius_cq`（0.01 DIP 量化）不同，这里按 bits 精确比较：
/// 几何重建成本 ~几十 µs 且只在 key 变化时发生；半径相同则必定命中。
#[derive(Clone, Copy, PartialEq)]
struct CardGeomKey {
    rect: [u32; 4],
    radius_bits: u32,
}

impl CardGeomKey {
    fn new(card: media_card::Rect, panel_radius_dip: f32) -> CardGeomKey {
        CardGeomKey {
            rect: [
                card.left.to_bits(),
                card.top.to_bits(),
                card.right.to_bits(),
                card.bottom.to_bits(),
            ],
            radius_bits: panel_radius_dip.to_bits(),
        }
    }
}

struct CardGeomCache {
    key: CardGeomKey,
    geom: ID2D1Geometry,
}

pub struct TextLayer {
    dc: ID2D1DeviceContext,
    /// v0.10.1：D2D 工厂（建内容卡路径几何用；与图标/字形同一个 factory，单线程）。
    factory: ID2D1Factory1,
    dwrite: IDWriteFactory,
    /// 展开态右上角齿轮（8 齿 + 中心圆孔）：功能区「设置」按钮图标。
    gear: ID2D1Geometry,
    /// 按钮/功能槽底色：常态 white 10% / hover 18%；描边 white 25%。
    gear_fill: ID2D1SolidColorBrush,
    gear_fill_hover: ID2D1SolidColorBrush,
    gear_border: ID2D1SolidColorBrush,
    /// 选中 tab 的浅色底（white 16%）/ 保留空位的低透明度底（white 5%）。
    tab_selected_fill: ID2D1SolidColorBrush,
    tab_empty_fill: ID2D1SolidColorBrush,
    /// 未选中图标（white 66%）/ 强调色图标（浅蓝，选中 tab + 复位确认态）。
    bar_icon: ID2D1SolidColorBrush,
    accent: ID2D1SolidColorBrush,
    /// 复位确认态的强调色底（accent 22%）。
    accent_soft: ID2D1SolidColorBrush,
    /// v0.26.12（待发布）：插件设备卡片电量槽状态色（深/浅内容同色；Apple 系统色系）。
    /// 充电=绿；低电量（≤20%）=黄；超低（≤5%）=红；一般=沿用 c_list_title（白 95%/黑 95%）。
    tile_bar_charging: ID2D1SolidColorBrush,
    tile_bar_low: ID2D1SolidColorBrush,
    tile_bar_critical: ID2D1SolidColorBrush,
    /// v0.26.13（待发布）：充电设备电量槽右侧的绿色闪电图标（本地 10.4×16 网格的多边形几何）。
    tile_charge_bolt: ID2D1Geometry,
    /// 歌词：非当前行 white 55% / 当前行 white 100% / 歌词框描边 white 10%。
    lyrics_dim: ID2D1SolidColorBrush,
    lyrics_active: ID2D1SolidColorBrush,
    lyrics_border: ID2D1SolidColorBrush,
    /// 歌词框底色（black 30%）：亮背景（白窗口透过玻璃）上白字歌词仍可读。
    lyrics_plate: ID2D1SolidColorBrush,
    /// Toast 底（black 55%）+ Toast 内高光边（white 12%）。
    toast_fill: ID2D1SolidColorBrush,
    toast_border: ID2D1SolidColorBrush,
    font_scale: f32,
    /// v0.9.0：当前字体族（DWrite family 名；已做缺字体回退，见 `fonts::resolved_name`）。
    /// 进 `format_gen` 失效路径：换族 = 重建全部格式 + 文字层下一帧重画。
    font_family: &'static str,
    brush: ID2D1SolidColorBrush,
    /// 文字阴影：rgba(0,0,0,0.45)，先画在 +1 CSS px 偏移处，再画白色正文。
    shadow_brush: ID2D1SolidColorBrush,
    title_fmt: IDWriteTextFormat,      // 13.5pt 粗体（展开态标题）
    body_fmt: IDWriteTextFormat,       // 10.5pt 左对齐（收起态时间 / 展开态正文）
    body_right_fmt: IDWriteTextFormat, // 10.5pt 右对齐（收起态电量 / 展开态版本号）
    /// 歌词行格式（10.5pt 常规 / 粗体高亮）+ 「暂无时间轴」小字（8pt 右对齐）。
    lyrics_fmt: IDWriteTextFormat,
    lyrics_bold_fmt: IDWriteTextFormat,
    lyrics_hint_fmt: IDWriteTextFormat,
    // ---- v0.5 列表页（消息 / 待办）----
    /// 消息应用名 9pt / 标题 11.5pt 粗 / 正文 10pt / 待办文本 11.5pt；时间复用 8pt 右对齐格式。
    list_app_fmt: IDWriteTextFormat,
    list_title_fmt: IDWriteTextFormat,
    list_body_fmt: IDWriteTextFormat,
    list_todo_fmt: IDWriteTextFormat,
      /// 「＋ 添加待办」按钮文案（10.5pt 居中）。
      list_add_fmt: IDWriteTextFormat,
      /// v0.26.6 / v0.26.8（待发布）：设备卡片右上大号电量数显（14pt 粗体、右对齐；原 16pt 略大 → 用户要求略微缩小）。
      tile_pct_fmt: IDWriteTextFormat,
    /// 列表页文字画笔：标题 95% / 正文 70% / 时间 45% / 完成态文字 38%。
    list_title_brush: ID2D1SolidColorBrush,
    list_body_brush: ID2D1SolidColorBrush,
    list_time_brush: ID2D1SolidColorBrush,
    list_done_brush: ID2D1SolidColorBrush,
    /// 行间分隔线（white 6%）。
    list_sep_brush: ID2D1SolidColorBrush,
    /// 勾选圈描边（white 40%）。
    list_check_brush: ID2D1SolidColorBrush,
    /// 删除 ×：常态 white 45% / hover white 85%。
    list_remove_brush: ID2D1SolidColorBrush,
    list_remove_hover_brush: ID2D1SolidColorBrush,
    /// task-58：离屏文字层缓存（脏了才重画；命中时每帧只做一次 D3D11 quad 合成）。
    cache: RefCell<TextCache>,
    /// v0.5.13：当前行歌词逐字像素位置缓存（换行/字号/宽度变化才重新测量）。
    lyric_measure: RefCell<LyricMeasureCache>,
    /// 是否采集每帧分段耗时（`text comp` 日志）。默认关闭（生产零开销），`--perf-log` 时开启。
    perf_stats: bool,
    /// task-58d：D3D11 合成管线（每帧一次全屏 quad，替代 D2D DrawBitmap/EndDraw）。
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    quad: QuadPipeline,
    // ---- v0.4 媒体卡片（媒体页占位时只有部分资源参与绘制）----
    /// 卡片标题/艺术家格式：带「…」字符级截断（超长不溢出布局框）。
    card_title_fmt: IDWriteTextFormat,
    card_artist_fmt: IDWriteTextFormat,
    /// 卡片内提示格式（12pt 居中：「此播放器不支持拖动」/ Toast）。
    hint_fmt: IDWriteTextFormat,
    /// 卡片底色（white 8%）/ 描边（white 12%）/ 进度轨（white 18%）/ 按钮底（white 14%）。
    card_fill: ID2D1SolidColorBrush,
    card_border: ID2D1SolidColorBrush,
    /// v0.5.1 卡片黑色渐变叠加层（**仅 dark 档**）：顶部黑 → 底部透明，压在卡片白罩之上、
    /// 描边/内容/文字之下。clear 档不画（保持纯白/透明模糊）。只在脏重画/局部重绘时画，每帧零成本。
    card_scrim_dark: ID2D1LinearGradientBrush,
    /// v0.10.1 局部重绘擦底：a=0 的透明刷（COPY 混合把区域清回透明 = 整层重绘的底）。
    erase_brush: ID2D1SolidColorBrush,
    track_bg: ID2D1SolidColorBrush,
    btn_fill: ID2D1SolidColorBrush,
    /// 拖动中进度填充 / 圆点：白 100%（常态是 `brush` 白 90%，拖动时提亮）。
    track_fill_drag: ID2D1SolidColorBrush,
    /// 提示文字（白色，α 每帧按淡入淡出设置）+ 它自己的暗描边（不共用 `shadow_brush`，否则会改到其它文字）。
    hint_brush: ID2D1SolidColorBrush,
    hint_shadow: ID2D1SolidColorBrush,
    /// 占位封面：底（white 10%）+ 音符图标（white 55%）。
    placeholder_fill: ID2D1SolidColorBrush,
    placeholder_icon: ID2D1SolidColorBrush,
    /// 矢量图标（本地坐标，中心 0,0；绘制时平移+缩放）。
    icon_play: ID2D1Geometry,
    icon_pause: ID2D1Geometry,
    icon_prev: ID2D1Geometry,
    icon_next: ID2D1Geometry,
    icon_note_flag: ID2D1Geometry,
    /// v0.5.15：顶部功能栏 6 枚图标字形（3 枚接线 + 3 枚存档；构建一次、永久复用）。
    glyphs: GlyphSet,
    /// v0.5.15 验收钩子：`MLAND_TEST_GLYPH_SHEET=1` → 展开态内容区画「六字形总览」，
    /// 用于证明存档的 Folder/Translate/Battery 已实现（不接槽位）。生产环境变量不存在 = 关。
    glyph_sheet: bool,
    /// 音量组图标（本地坐标 ±9）：喇叭主体（填充）+ 两段声波（描边折线）+ 静音斜线（描边折线）。
    icon_speaker_body: ID2D1Geometry,
    icon_speaker_wave: ID2D1Geometry,
    icon_mute_slash: ID2D1Geometry,
    /// 当前封面的 D2D 位图缓存（`cover_gen` 变化才重建；封面像素已预乘+圆角烘焙）。
    cover_bitmap: RefCell<Option<(u32, ID2D1Bitmap1)>>,
    /// v0.22：插件 tab 图标 D2D 位图缓存（key=`icon_gen`；全局唯一/内容变即递增）。
    /// 与封面缓存分开，避免插件图标挤占专辑封面缓存；上限 64 张（超限整表清空重建）。
    plugin_icon_bitmaps: RefCell<HashMap<u64, ID2D1Bitmap1>>,
    /// v0.10.1 内容卡轮廓 D2D 路径几何缓存（卡 rect / 面板圆角变化才重建；非每帧重建）。
    card_geom: RefCell<Option<CardGeomCache>>,
    /// `--card-no-partial`：禁掉 2Hz 局部重绘 → 进度变化走整层重绘（A/B 验收与运行时回退开关）。
    no_partial: bool,
    /// `--lyric-trace`：歌词块局部重绘每次都打日志（验收逐字擦除/延迟用；默认关，零生产开销）。
    lyric_trace: bool,
    /// v0.5.11：黑字主题画笔（浅背景）。
    blk: BlackBrushes,
    /// v0.5.11 内容颜色自适应：本次重画使用的两区主题（paint 函数是 &self，用 Cell 读取）。
    theme_bar_dark: Cell<bool>,
    theme_content_dark: Cell<bool>,
}

/// 8 齿齿轮路径（本地坐标，中心 0,0；外径 7.2 / 内径 5.0，CSS px）。
fn build_gear_geometry(factory: &ID2D1Factory1) -> Result<ID2D1PathGeometry1, String> {
    let geo = unsafe { factory.CreatePathGeometry() }
        .map_err(|e| format!("CreatePathGeometry: hr=0x{:08X}", e.code().0 as u32))?;
    let sink: ID2D1GeometrySink = unsafe { geo.Open() }
        .map_err(|e| format!("geometry Open: hr=0x{:08X}", e.code().0 as u32))?;
    let r_out = 7.2f32;
    let r_in = 5.0f32;
    let teeth = 8usize;
    let step = std::f32::consts::TAU / teeth as f32;
    let pt = |ang: f32, r: f32| Vector2 { X: ang.cos() * r, Y: ang.sin() * r };
    unsafe {
        let _ = sink.SetFillMode(D2D1_FILL_MODE_WINDING);
        let first = pt(-0.28 * step, r_in);
        sink.BeginFigure(first, D2D1_FIGURE_BEGIN_FILLED);
        for i in 0..teeth {
            let base = i as f32 * step;
            sink.AddLine(pt(base - 0.16 * step, r_out));
            sink.AddLine(pt(base + 0.16 * step, r_out));
            let next = base + step;
            sink.AddLine(pt(next - 0.28 * step, r_in));
        }
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close()
            .map_err(|e| format!("geometry sink Close: hr=0x{:08X}", e.code().0 as u32))?;
    }
    Ok(geo)
}

fn make_format(
    factory: &IDWriteFactory,
    family: &str,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
    align: DWRITE_TEXT_ALIGNMENT,
) -> Result<IDWriteTextFormat, String> {
    // v0.9.0：字体族由设置决定（`fonts::resolved_name` 已做缺字体回退）；大小/字重/对齐/行高不变。
    let family_wide = wide_str(family);
    let fmt = unsafe {
        factory.CreateTextFormat(
            PCWSTR::from_raw(family_wide.as_ptr()),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!("zh-cn"),
        )
    }
    .map_err(|e| {
        format!(
            "CreateTextFormat({size}, family=\"{family}\"): hr=0x{:08X}",
            e.code().0 as u32
        )
    })?;
    unsafe {
        let _ = fmt.SetTextAlignment(align);
        // 单行文字 + 段落居中：把 rect 给满高度就能垂直居中。
        let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
        let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
    }
    Ok(fmt)
}

/// v0.9.0：UTF-16 + NUL（`CreateTextFormat` 的 family 名需要 PCWSTR）。
fn wide_str(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 岛文字层用到的**全部** DirectWrite 文本格式（v0.9.0 起统一由 [`build_text_formats`] 创建）。
///
/// 抽出结构体是为了让 `new()` / [`TextLayer::set_font_scale`] / [`TextLayer::set_font_family`]
/// 共用同一份创建逻辑（族名 + 字号缩放两个维度），避免三处各写 20 个 `make_format` 漂移。
struct TextFormats {
    title: IDWriteTextFormat,
    body: IDWriteTextFormat,
    body_right: IDWriteTextFormat,
    card_title: IDWriteTextFormat,
    card_artist: IDWriteTextFormat,
    hint: IDWriteTextFormat,
    lyrics: IDWriteTextFormat,
    lyrics_bold: IDWriteTextFormat,
    lyrics_hint: IDWriteTextFormat,
    list_app: IDWriteTextFormat,
    list_title: IDWriteTextFormat,
    list_body: IDWriteTextFormat,
      list_todo: IDWriteTextFormat,
      list_add: IDWriteTextFormat,
      tile_pct: IDWriteTextFormat,
}

/// 按「字号缩放 × 字体族」创建全部文本格式。
///
/// v0.9.0 约束：**只换 family** —— 字号（`* PT_TO_DIP`）、字重、对齐、行距（默认）与 v0.8.2
/// 逐项一致，所以默认档 `system`（Segoe UI）的渲染与升级前逐像素相同。
fn build_text_formats(
    dwrite: &IDWriteFactory,
    font_scale: f32,
    family: &str,
) -> Result<TextFormats, String> {
    let s = font_scale.clamp(0.8, 1.5);
    Ok(TextFormats {
        title: make_format(dwrite, family, 13.5 * PT_TO_DIP * s, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        body: make_format(dwrite, family, 10.5 * PT_TO_DIP * s, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        body_right: make_format(dwrite, family, 10.5 * PT_TO_DIP * s, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
        card_title: make_trimmed_format(dwrite, family, 13.5 * PT_TO_DIP * s, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        card_artist: make_trimmed_format(dwrite, family, 10.5 * PT_TO_DIP * s, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        hint: make_format(dwrite, family, 12.0 * PT_TO_DIP * s, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER)?,
        lyrics: make_format(dwrite, family, 10.5 * PT_TO_DIP * s, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        lyrics_bold: make_format(dwrite, family, 10.5 * PT_TO_DIP * s, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        lyrics_hint: make_format(dwrite, family, 8.0 * PT_TO_DIP * s, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
        list_app: make_trimmed_format(dwrite, family, 9.0 * PT_TO_DIP * s, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        list_title: make_trimmed_format(dwrite, family, 11.5 * PT_TO_DIP * s, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        list_body: make_trimmed_format(dwrite, family, 10.0 * PT_TO_DIP * s, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
          list_todo: make_trimmed_format(dwrite, family, 11.5 * PT_TO_DIP * s, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
          list_add: make_format(dwrite, family, 10.5 * PT_TO_DIP * s, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER)?,
          tile_pct: make_format(dwrite, family, 14.0 * PT_TO_DIP * s, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
    })
}

/// 单行文字格式 + 字符级「…」截断（v0.4 卡片标题/艺术家：超长不溢出布局框）。
///
/// 与 [`make_format`] 唯一的区别是 `SetTrimming`：DWrite 在 DrawText 布局时把放不下的尾部
/// 换成省略号（DELIMITER 0x2026 = `…`），不会画出边界把旁边的按钮/封面盖住。
fn make_trimmed_format(
    dwrite: &IDWriteFactory,
    family: &str,
    size: f32,
    weight: DWRITE_FONT_WEIGHT,
    align: DWRITE_TEXT_ALIGNMENT,
) -> Result<IDWriteTextFormat, String> {
    let fmt = make_format(dwrite, family, size, weight, align)?;
    let trim = DWRITE_TRIMMING {
        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
        delimiter: 0x2026,
        delimiterCount: 1,
    };
    let sign = unsafe { dwrite.CreateEllipsisTrimmingSign(&fmt) }
        .map_err(|e| format!("CreateEllipsisTrimmingSign({size}): hr=0x{:08X}", e.code().0 as u32))?;
    unsafe { fmt.SetTrimming(&trim, &sign) }
        .map_err(|e| format!("SetTrimming({size}): hr=0x{:08X}", e.code().0 as u32))?;
    Ok(fmt)
}

/// 用若干闭合顶点序列建一个填充路径几何（图标/占位符；本地坐标，绘制时用 transform 摆放）。
fn build_figures(factory: &ID2D1Factory1, figures: &[&[Vector2]]) -> Result<ID2D1Geometry, String> {
    let geo = unsafe { factory.CreatePathGeometry() }
        .map_err(|e| format!("CreatePathGeometry(icon): hr=0x{:08X}", e.code().0 as u32))?;
    let sink: ID2D1GeometrySink = unsafe { geo.Open() }
        .map_err(|e| format!("geometry Open(icon): hr=0x{:08X}", e.code().0 as u32))?;
    unsafe {
        let _ = sink.SetFillMode(D2D1_FILL_MODE_WINDING);
        for fig in figures {
            let Some((first, rest)) = fig.split_first() else { continue };
            sink.BeginFigure(*first, D2D1_FIGURE_BEGIN_FILLED);
            for p in rest {
                sink.AddLine(*p);
            }
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        }
        sink.Close()
            .map_err(|e| format!("geometry sink Close(icon): hr=0x{:08X}", e.code().0 as u32))?;
    }
    geo.cast::<ID2D1Geometry>()
        .map_err(|e| format!("cast ID2D1Geometry(icon): hr=0x{:08X}", e.code().0 as u32))
}

fn v2(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

/// 用若干**开放**折线建一个可描边路径几何（声波/静音斜线；本地坐标，绘制时用 transform 摆放）。
fn build_polylines(factory: &ID2D1Factory1, lines: &[&[Vector2]]) -> Result<ID2D1Geometry, String> {
    let geo = unsafe { factory.CreatePathGeometry() }
        .map_err(|e| format!("CreatePathGeometry(poly): hr=0x{:08X}", e.code().0 as u32))?;
    let sink: ID2D1GeometrySink = unsafe { geo.Open() }
        .map_err(|e| format!("geometry Open(poly): hr=0x{:08X}", e.code().0 as u32))?;
    unsafe {
        let _ = sink.SetFillMode(D2D1_FILL_MODE_WINDING);
        for line in lines {
            let Some((first, rest)) = line.split_first() else { continue };
            // windows 0.61 只生成了 FILLED/CLOSED 两个常量；HOLLOW/OPEN 用同值枚举构造。
            sink.BeginFigure(
                *first,
                windows::Win32::Graphics::Direct2D::Common::D2D1_FIGURE_BEGIN(1),
            );
            for p in rest {
                sink.AddLine(*p);
            }
            sink.EndFigure(windows::Win32::Graphics::Direct2D::Common::D2D1_FIGURE_END(0));
        }
        sink.Close()
            .map_err(|e| format!("geometry sink Close(poly): hr=0x{:08X}", e.code().0 as u32))?;
    }
    geo.cast::<ID2D1Geometry>()
        .map_err(|e| format!("cast ID2D1Geometry(poly): hr=0x{:08X}", e.code().0 as u32))
}

/// 圆弧采样点（度 → 弧度；用于音量图标的声波折线）。
fn arc_points(cx: f32, cy: f32, r: f32, a0_deg: f32, a1_deg: f32, n: usize) -> Vec<Vector2> {
    let n = n.max(2);
    (0..=n)
        .map(|i| {
            let t = a0_deg + (a1_deg - a0_deg) * (i as f32 / n as f32);
            let a = t.to_radians();
            v2(cx + r * a.cos(), cy + r * a.sin())
        })
        .collect()
}

/// v0.10.1：按 [`media_card::CardOutline`] 建内容卡闭合路径（面板 DIP；顺时针；WINDING）。
///
/// - 上角：`AddArc` **精确圆弧**（与旧 `D2D1_ROUNDED_RECT` 的圆弧同构 → 上角/顶栏像素不变）；
/// - 下角：offset 折线（`K_CARD_BOTTOM_STEPS`=48 段/角；首/末段分别与左右/底直边 C1 连续）；
/// - 下角退化兜底（`offset_corner=false`，h<132 极端面板）时同样以折线画圆形圆弧。
fn build_card_geometry(
    factory: &ID2D1Factory1,
    outline: &media_card::CardOutline,
) -> Result<ID2D1Geometry, String> {
    let card = outline.rect;
    let r = outline.top_radius;
    let geo = unsafe { factory.CreatePathGeometry() }
        .map_err(|e| format!("CreatePathGeometry(card): hr=0x{:08X}", e.code().0 as u32))?;
    let sink: ID2D1GeometrySink = unsafe { geo.Open() }
        .map_err(|e| format!("geometry Open(card): hr=0x{:08X}", e.code().0 as u32))?;
    let arc = |point: Vector2, radius: f32| D2D1_ARC_SEGMENT {
        point,
        size: D2D_SIZE_F { width: radius, height: radius },
        rotationAngle: 0.0,
        sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
        arcSize: D2D1_ARC_SIZE_SMALL,
    };
    let has_arc = r > 0.01;
    let start = if has_arc { v2(card.left + r, card.top) } else { v2(card.left, card.top) };
    unsafe {
        let _ = sink.SetFillMode(D2D1_FILL_MODE_WINDING);
        sink.BeginFigure(start, D2D1_FIGURE_BEGIN_FILLED);
        // 顶边 → 右上角圆弧（精确）→ 右边
        if has_arc {
            sink.AddLine(v2(card.right - r, card.top));
            let a = arc(v2(card.right, card.top + r), r);
            sink.AddArc(&a as *const D2D1_ARC_SEGMENT);
        } else {
            sink.AddLine(v2(card.right, card.top));
        }
        // 右边向下 → 右下角：右切点 → 底切点（offset 折线）
        for p in &outline.bottom_right {
            sink.AddLine(v2(p.0, p.1));
        }
        // 底边向左 → 左下角：底切点 → 左切点（offset 折线逆序）
        for p in outline.bottom_left.iter().rev() {
            sink.AddLine(v2(p.0, p.1));
        }
        // 左边向上 → 左上角圆弧回到起点（闭合）
        let left_top = if has_arc {
            v2(card.left, card.top + r)
        } else {
            v2(card.left, card.top)
        };
        sink.AddLine(left_top);
        if has_arc {
            let a = arc(start, r);
            sink.AddArc(&a as *const D2D1_ARC_SEGMENT);
        }
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close()
            .map_err(|e| format!("geometry sink Close(card): hr=0x{:08X}", e.code().0 as u32))?;
    }
    geo.cast::<ID2D1Geometry>()
        .map_err(|e| format!("cast ID2D1Geometry(card): hr=0x{:08X}", e.code().0 as u32))
}

// ---------------------------------------------------------------- v0.5.15 功能栏图标字形
//
// 用户需求（2026-12-10）：左上功能区换成参考图里的**苹果 SF Symbols 风实心剪影**图标。
// 本版只接线已有功能的 3 枚（消息=铃铛 / 媒体=双八分音符 / 待办=清单），其余 3 枚
// （文件夹 / 翻译 / 电池）完整实现并**存档**（[`GlyphId::ARCHIVE`]），后续加功能 tab 时
// 在 [`GlyphId::for_tab`] 里加一条映射即可直接用上，不需要再画图标。
//
// 实现要点：
// - 全部用 D2D 路径几何（三次贝塞尔）画**实心剪影**，`TextLayer::new` 里构建一次；
//   绘制只做 `SetTransform + FillGeometry`（画笔沿用槽位现有 `accent` / `c_bar_icon()`，
//   深底白 / 浅底黑的主题自适应逻辑零改动）。
// - 统一光学尺寸：每个字形构建后按 `GetBounds` 归一化到 **ink 高 18.0 DIP、中心 (0,0)**；
//   槽位 32×32 默认缩放 `s = 32/32 = 1` → 三枚并排视觉高 18 DIP（光学大小一致）。
// - 负形（电池胶囊 / 翻译字母孔 / 前后气泡间隙）全部在**构建期**用路径反向 / `CombineWithGeometry`
//   生成，运行期没有额外成本；负形即「留白」，玻璃/浅底从孔里透出来。

/// 字形 id（与槽位解耦：槽位 → 字形走 [`GlyphId::for_tab`]）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GlyphId {
    /// 清单（待办）：3 实心圆点 + 3 圆头横线。
    Checklist = 0,
    /// 双八分音符 ♫（媒体）。
    DoubleNote = 1,
    /// 铃铛（消息 / 通知）：钟体 + 铃舌。
    Bell = 2,
    // ---- 以下 3 枚为**存档字形**：已实现、未接槽位；后续加功能 tab 时直接接线 ----
    /// 文件夹。
    Folder = 3,
    /// 翻译：两个气泡（A + 文），字母为负形。
    Translate = 4,
    /// 电池：横向胶囊主体（实心）+ 右侧正极小凸起（无外框/无孔）。
    Battery = 5,
    // ---- v0.6.6：设置窗左栏导航新画 4 枚（判别值追加在 6 之后，旧 6 枚判别值/语义不变）----
    /// 玻璃外观：圆角矩形面板 + 右上角**负形斜高光条**（透明打孔）。
    GlassPanel = 6,
    /// 位置与尺寸：斜 45° 圆头标尺 + 4 条短刻度。
    Ruler = 7,
    /// 展开与收起：上下两个向外的实心 v 形箭头（中间留空）。
    Chevrons = 8,
    /// 贴边行为：U 形磁铁（开口朝下）+ 两极两个**圆形负形孔**。
    Magnet = 9,
    // ---- v0.6.7：设置窗新分区导航 tile（黑白扁平，按用户 3 张参考图构图；判别值追加在 10 之后）----
    /// 外观：圆角方块 + 中央「对比度」圆构图（外环/内盘，左实右空）。
    AppearanceTile = 10,
    /// 操作习惯：圆角方块 + 向上指的手形（负形打孔）。
    GestureTile = 11,
  /// 通知：圆角方块 + 铃铛（负形）+ 右上角圆形时钟徽标（透明孔 + 实心指针）。
  BellClockTile = 12,
    /// 插件中心（v0.18.0）：圆角方块 + 拼图块负形（右侧凸起旋钮 + 顶部凹口）。
    PluginTile = 13,
}

impl GlyphId {
    /// 字形总数。
    pub(crate) const COUNT: usize = 14;
    /// 设计视觉高度（DIP）：绝大多数字形的归一化目标（用户要求 18~20 DIP）。
    pub(crate) const K_INK_H: f32 = 18.0;

    /// 该字形的归一化 ink 高（DIP）。电池是宽扁形态（SF attery.fill），
    /// 按用户给定几何：主体胶囊高 8.6、右侧凸起，整体 ink 高 **8.6**（宽扁才是电池的正确光学形态）。
    fn ink_h(self) -> f32 {
        match self {
            GlyphId::Battery => 8.6,
            _ => Self::K_INK_H,
        }
    }
    /// 全部字形（构建 / 单测 / 字形总览遍历用）。
    /// **顺序 = 判别值顺序**（`GlyphSet` 用 `id as usize` 索引）。
    pub(crate) const ALL: [GlyphId; Self::COUNT] = [
        GlyphId::Checklist,
        GlyphId::DoubleNote,
        GlyphId::Bell,
        GlyphId::Folder,
        GlyphId::Translate,
        GlyphId::Battery,
        GlyphId::GlassPanel,
        GlyphId::Ruler,
        GlyphId::Chevrons,
        GlyphId::Magnet,
        GlyphId::AppearanceTile,
        GlyphId::GestureTile,
          GlyphId::BellClockTile,
          GlyphId::PluginTile,
      ];
    /// **存档字形**：本版未接槽位，绘制/单测/总览钩子均已覆盖。
    /// 后续加功能 tab：`media_card::TABS` 追加一项 + [`GlyphId::for_tab`] 返回下面的 id 即可。
/// v0.16.0：Folder 已接到「剪贴板 / 文件」tab；仍存档未接线的 2 枚（翻译 / 电池）。
pub(crate) const ARCHIVE: [GlyphId; 2] = [GlyphId::Translate, GlyphId::Battery];

    /// v0.6.6：设置窗左栏导航新画的 4 枚（不接功能栏槽位；设置窗通过 `settings_content` 引用）。
    pub(crate) const SETTINGS_NAV_NEW: [GlyphId; 4] =
        [GlyphId::GlassPanel, GlyphId::Ruler, GlyphId::Chevrons, GlyphId::Magnet];

    /// v0.6.7：设置窗新分区导航的 3 枚 **tile 字形**（黑白扁平，尊重用户 3 张参考图构图）。
    pub(crate) const NEW_TILES: [GlyphId; 3] =
        [GlyphId::AppearanceTile, GlyphId::GestureTile, GlyphId::BellClockTile];

    /// 槽位 tab → 字形。**加 tab 时在这里加一条映射**（不需要改绘制代码）。
    fn for_tab(tab: media_card::PanelTab) -> GlyphId {
        match tab {
    media_card::PanelTab::Messages => GlyphId::Bell,
    media_card::PanelTab::Media => GlyphId::DoubleNote,
    media_card::PanelTab::Todo => GlyphId::Checklist,
    // v0.16.0：剪贴板 / 文件页 → 归档的 Folder 字形（v0.4.2 已画好，直接接线）。
    media_card::PanelTab::Clipboard => GlyphId::Folder,
    // v0.21.0：第 5 个槽「插件」→ 已有 PluginTile 字形（拼图块）。
    media_card::PanelTab::Plugins => GlyphId::PluginTile,
        }
    }

    /// 总览图的短标签（英文，避免 3 列排不下）。
    fn label_short(self) -> &'static str {
        match self {
            GlyphId::Checklist => "checklist",
            GlyphId::DoubleNote => "double-note",
            GlyphId::Bell => "bell",
            GlyphId::Folder => "folder",
            GlyphId::Translate => "translate",
            GlyphId::Battery => "battery",
            GlyphId::GlassPanel => "glass panel",
            GlyphId::Ruler => "ruler",
            GlyphId::Chevrons => "chevrons",
            GlyphId::Magnet => "magnet",
            GlyphId::AppearanceTile => "appearance",
            GlyphId::GestureTile => "gesture",
              GlyphId::BellClockTile => "bell-clock",
              GlyphId::PluginTile => "plugin",
          }
    }

    /// 总览图分类标签：wired（功能栏在用）/ archive（DLC 存档）/ new（v0.6.6 设置窗导航新画）。
    fn kind_label(self) -> &'static str {
        if Self::SETTINGS_NAV_NEW.contains(&self) || Self::NEW_TILES.contains(&self) {
            "new"
        } else if Self::ARCHIVE.contains(&self) {
            "archive"
        } else {
            "wired"
        }
    }
}

/// 图标路径段（本地设计坐标 DIP）。
#[derive(Clone, Copy, Debug)]
enum GlyphSeg {
    Move(f32, f32),
    Line(f32, f32),
    /// 三次贝塞尔：控制点 1、控制点 2、终点。
    Cubic(f32, f32, f32, f32, f32, f32),
    Close,
}

/// 图标路径：若干闭合子路径（链式构造，便于按参考图轮廓逐点描述）。
#[derive(Default)]
struct GlyphPath {
    segs: Vec<GlyphSeg>,
}

impl GlyphPath {
    fn new() -> Self {
        Self::default()
    }
    fn m(mut self, x: f32, y: f32) -> Self {
        self.segs.push(GlyphSeg::Move(x, y));
        self
    }
    fn l(mut self, x: f32, y: f32) -> Self {
        self.segs.push(GlyphSeg::Line(x, y));
        self
    }
    fn c(mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) -> Self {
        self.segs.push(GlyphSeg::Cubic(c1x, c1y, c2x, c2y, x, y));
        self
    }
    fn z(mut self) -> Self {
        self.segs.push(GlyphSeg::Close);
        self
    }
}

/// 多条子路径拼成一张图（同向 WINDING 下重叠自然并集）。
fn glyph_union(paths: Vec<GlyphPath>) -> Vec<GlyphSeg> {
    paths.into_iter().flat_map(|p| p.segs).collect()
}

/// 对称字形：给「顶部中点 → 右侧 → 底部中点」的半边路径，镜像出完整闭合轮廓。
/// （只处理 Line/Cubic；Move 必须只有开头一个。）
fn mirrored_closure(half: &[GlyphSeg]) -> Vec<GlyphSeg> {
    let mut ends: Vec<(f32, f32)> = Vec::with_capacity(half.len());
    for seg in half {
        match *seg {
            GlyphSeg::Move(x, y) | GlyphSeg::Line(x, y) => ends.push((x, y)),
            GlyphSeg::Cubic(_, _, _, _, x, y) => ends.push((x, y)),
            GlyphSeg::Close => {}
        }
    }
    let mut out = half.to_vec();
    // 从最后一段反向走回第一段：x 取镜像、Cubic 两个控制点交换。
    for i in (1..half.len()).rev() {
        let (sx, sy) = ends[i - 1];
        match half[i] {
            GlyphSeg::Line(_, _) => out.push(GlyphSeg::Line(-sx, sy)),
            GlyphSeg::Cubic(c1x, c1y, c2x, c2y, _, _) => {
                out.push(GlyphSeg::Cubic(-c2x, c2y, -c1x, c1y, -sx, sy));
            }
            GlyphSeg::Move(_, _) | GlyphSeg::Close => {}
        }
    }
    out.push(GlyphSeg::Close);
    out
}

/// 四分之一圆弧的贝塞尔控制比（kappa）。
const GLYPH_KAPPA: f32 = 0.552_284_8;

/// 旋转椭圆（4 段三次贝塞尔近似；顺时针）。
fn glyph_ellipse(cx: f32, cy: f32, rx: f32, ry: f32, rot_deg: f32) -> GlyphPath {
    let (sin, cos) = rot_deg.to_radians().sin_cos();
    let p = |x: f32, y: f32| (cx + x * cos - y * sin, cy + x * sin + y * cos);
    let (x0, y0) = p(rx, 0.0);
    GlyphPath::new()
        .m(x0, y0)
        .c(
            p(rx, GLYPH_KAPPA * ry).0,
            p(rx, GLYPH_KAPPA * ry).1,
            p(GLYPH_KAPPA * rx, ry).0,
            p(GLYPH_KAPPA * rx, ry).1,
            p(0.0, ry).0,
            p(0.0, ry).1,
        )
        .c(
            p(-GLYPH_KAPPA * rx, ry).0,
            p(-GLYPH_KAPPA * rx, ry).1,
            p(-rx, GLYPH_KAPPA * ry).0,
            p(-rx, GLYPH_KAPPA * ry).1,
            p(-rx, 0.0).0,
            p(-rx, 0.0).1,
        )
        .c(
            p(-rx, -GLYPH_KAPPA * ry).0,
            p(-rx, -GLYPH_KAPPA * ry).1,
            p(-GLYPH_KAPPA * rx, -ry).0,
            p(-GLYPH_KAPPA * rx, -ry).1,
            p(0.0, -ry).0,
            p(0.0, -ry).1,
        )
        .c(
            p(GLYPH_KAPPA * rx, -ry).0,
            p(GLYPH_KAPPA * rx, -ry).1,
            p(rx, -GLYPH_KAPPA * ry).0,
            p(rx, -GLYPH_KAPPA * ry).1,
            x0,
            y0,
        )
        .z()
}

/// 直角矩形（顺时针，用于半平面裁剪）。
fn glyph_rect(x0: f32, y0: f32, x1: f32, y1: f32) -> GlyphPath {
    GlyphPath::new().m(x0, y0).l(x1, y0).l(x1, y1).l(x0, y1).z()
}

/// 圆角矩形（顺时针；圆头端点的胶囊 = 高度一半的圆角）。
fn glyph_rounded_rect(x0: f32, y0: f32, x1: f32, y1: f32, r: f32) -> GlyphPath {
    let w = (x1 - x0).abs();
    let h = (y1 - y0).abs();
    let r = r.max(0.0).min(w * 0.5).min(h * 0.5);
    let k = r * GLYPH_KAPPA;
    GlyphPath::new()
        .m(x0 + r, y0)
        .l(x1 - r, y0)
        .c(x1 - r + k, y0, x1, y0 + r - k, x1, y0 + r)
        .l(x1, y1 - r)
        .c(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1)
        .l(x0 + r, y1)
        .c(x0 + r - k, y1, x0, y1 - r + k, x0, y1 - r)
        .l(x0, y0 + r)
        .c(x0, y0 + r - k, x0 + r - k, y0, x0 + r, y0)
        .z()
}

/// 两端圆头、可带弧度 / 粗细渐变的笔画（图标里的横 / 撇 / 捺 / 点）。
///
/// `bow` 为弧高（正 = 朝屏幕上方法线一侧弯），`w0/w1` 为两端宽度（渐变笔画）。
fn glyph_stroke(p0: (f32, f32), p1: (f32, f32), w0: f32, w1: f32, bow: f32) -> GlyphPath {
    let (dx, dy) = (p1.0 - p0.0, p1.1 - p0.1);
    let len = (dx * dx + dy * dy).sqrt().max(1e-4);
    let (ux, uy) = (dx / len, dy / len);
    // 屏幕坐标（y 向下）里取「上侧」法线：保证子路径顺时针（与其它字形同向并集）。
    let (nx, ny) = (uy, -ux);
    let mid = ((p0.0 + p1.0) * 0.5 + nx * bow, (p0.1 + p1.1) * 0.5 + ny * bow);
    let wm = (w0 + w1) * 0.5;
    let a0 = (p0.0 + nx * w0 * 0.5, p0.1 + ny * w0 * 0.5);
    let a1 = (p1.0 + nx * w1 * 0.5, p1.1 + ny * w1 * 0.5);
    let b0 = (p0.0 - nx * w0 * 0.5, p0.1 - ny * w0 * 0.5);
    let b1 = (p1.0 - nx * w1 * 0.5, p1.1 - ny * w1 * 0.5);
    // 侧边用「经过 mid 的二次曲线」→ 三次曲线等价转换。
    let side = |a: (f32, f32), b: (f32, f32), off: f32| {
        let q = (mid.0 + nx * off, mid.1 + ny * off);
        (
            a.0 + (q.0 - a.0) * 2.0 / 3.0,
            a.1 + (q.1 - a.1) * 2.0 / 3.0,
            b.0 + (q.0 - b.0) * 2.0 / 3.0,
            b.1 + (q.1 - b.1) * 2.0 / 3.0,
        )
    };
    let (sa1x, sa1y, sa2x, sa2y) = side(a0, a1, wm * 0.5);
    let (sb1x, sb1y, sb2x, sb2y) = side(b1, b0, -wm * 0.5);
    // 端帽：以 p1 / p0 为圆心、半径 w/2 的半圆（沿）方向鼓出。
    let k1 = GLYPH_KAPPA * w1 * 0.5;
    let k0 = GLYPH_KAPPA * w0 * 0.5;
    GlyphPath::new()
        .m(a0.0, a0.1)
        .c(sa1x, sa1y, sa2x, sa2y, a1.0, a1.1)
        .c(a1.0 + ux * k1, a1.1 + uy * k1, b1.0 + ux * k1, b1.1 + uy * k1, b1.0, b1.1)
        .c(sb1x, sb1y, sb2x, sb2y, b0.0, b0.1)
        .c(b0.0 - ux * k0, b0.1 - uy * k0, a0.0 - ux * k0, a0.1 - uy * k0, a0.0, a0.1)
        .z()
}

/// 把路径段落成 D2D 几何。
/// 插件中心（v0.18.0）：tile 实心 + 拼图块负形（右侧旋钮、顶部凹口）。
fn build_plugin_tile_glyph(factory: &ID2D1Factory1) -> Result<ID2D1Geometry, String> {
    let tile = build_glyph_path(
        factory,
        &glyph_rounded_rect(-9.0, -9.0, 9.0, 9.0, 4.0).segs,
        D2D1_FILL_MODE_WINDING,
    )?;
    let body = build_glyph_path(
        factory,
        &glyph_rounded_rect(-5.0, -4.4, 3.4, 5.0, 1.6).segs,
        D2D1_FILL_MODE_WINDING,
    )?;
    let knob = build_glyph_path(
        factory,
        &glyph_ellipse(4.0, 0.4, 2.4, 2.4, 0.0).segs,
        D2D1_FILL_MODE_WINDING,
    )?;
    let piece = combine_glyph_geometries(factory, &body, &knob, D2D1_COMBINE_MODE_UNION)?;
    let notch = build_glyph_path(
        factory,
        &glyph_ellipse(-0.9, -4.6, 2.0, 2.0, 0.0).segs,
        D2D1_FILL_MODE_WINDING,
    )?;
    let piece = combine_glyph_geometries(factory, &piece, &notch, D2D1_COMBINE_MODE_EXCLUDE)?;
    combine_glyph_geometries(factory, &tile, &piece, D2D1_COMBINE_MODE_EXCLUDE)
}

fn build_glyph_path(
    factory: &ID2D1Factory1,
    segs: &[GlyphSeg],
    fill_mode: windows::Win32::Graphics::Direct2D::Common::D2D1_FILL_MODE,
) -> Result<ID2D1Geometry, String> {
    let geo = unsafe { factory.CreatePathGeometry() }
        .map_err(|e| format!("CreatePathGeometry(glyph): hr=0x{:08X}", e.code().0 as u32))?;
    let sink: ID2D1GeometrySink = unsafe { geo.Open() }
        .map_err(|e| format!("geometry Open(glyph): hr=0x{:08X}", e.code().0 as u32))?;
    unsafe {
        let _ = sink.SetFillMode(fill_mode);
        for seg in segs {
            match *seg {
                GlyphSeg::Move(x, y) => sink.BeginFigure(v2(x, y), D2D1_FIGURE_BEGIN_FILLED),
                GlyphSeg::Line(x, y) => sink.AddLine(v2(x, y)),
                GlyphSeg::Cubic(c1x, c1y, c2x, c2y, x, y) => sink.AddBezier(&D2D1_BEZIER_SEGMENT {
                    point1: v2(c1x, c1y),
                    point2: v2(c2x, c2y),
                    point3: v2(x, y),
                }),
                GlyphSeg::Close => sink.EndFigure(D2D1_FIGURE_END_CLOSED),
            }
        }
        sink.Close()
            .map_err(|e| format!("geometry sink Close(glyph): hr=0x{:08X}", e.code().0 as u32))?;
    }
    geo.cast::<ID2D1Geometry>()
        .map_err(|e| format!("cast ID2D1Geometry(glyph): hr=0x{:08X}", e.code().0 as u32))
}

/// 几何布尔运算（构建期用：负形孔 / 气泡间隙 / 字母孔）。
fn combine_glyph_geometries(
    factory: &ID2D1Factory1,
    a: &ID2D1Geometry,
    b: &ID2D1Geometry,
    mode: D2D1_COMBINE_MODE,
) -> Result<ID2D1Geometry, String> {
    let geo = unsafe { factory.CreatePathGeometry() }
        .map_err(|e| format!("CreatePathGeometry(combine): hr=0x{:08X}", e.code().0 as u32))?;
    let sink: ID2D1GeometrySink = unsafe { geo.Open() }
        .map_err(|e| format!("geometry Open(combine): hr=0x{:08X}", e.code().0 as u32))?;
    unsafe {
        let simplified = &*sink;
        a.CombineWithGeometry(b, mode, None, 0.02, simplified)
            .map_err(|e| format!("CombineWithGeometry: hr=0x{:08X}", e.code().0 as u32))?;
        sink.Close()
            .map_err(|e| format!("geometry sink Close(combine): hr=0x{:08X}", e.code().0 as u32))?;
    }
    geo.cast::<ID2D1Geometry>()
        .map_err(|e| format!("cast ID2D1Geometry(combine): hr=0x{:08X}", e.code().0 as u32))
}

/// 归一化：把字形 ink 高缩放到 `target_h`（见 [`GlyphId::ink_h`]），并把 ink 中心平移到 (0,0)。
fn normalize_glyph(
    factory: &ID2D1Factory1,
    geo: &ID2D1Geometry,
    target_h: f32,
) -> Result<ID2D1Geometry, String> {
    let b = unsafe { geo.GetBounds(None) }
        .map_err(|e| format!("glyph GetBounds: hr=0x{:08X}", e.code().0 as u32))?;
    let h = (b.bottom - b.top).max(1e-3);
    let cx = (b.left + b.right) * 0.5;
    let cy = (b.top + b.bottom) * 0.5;
    let s = target_h.max(0.01) / h;
    let m = Matrix3x2 { M11: s, M12: 0.0, M21: 0.0, M22: s, M31: -cx * s, M32: -cy * s };
    let transformed = unsafe { factory.CreateTransformedGeometry(geo, &m) }
        .map_err(|e| format!("CreateTransformedGeometry(glyph): hr=0x{:08X}", e.code().0 as u32))?;
    transformed
        .cast::<ID2D1Geometry>()
        .map_err(|e| format!("cast ID2D1Geometry(glyph xf): hr=0x{:08X}", e.code().0 as u32))
}

// ---------------------------------------------------------------- v0.5.15 6 枚字形轮廓

/// 铃铛（消息）：钟体（顶部圆冠 + 肩部 + 外翻下摆 + 平底）+ 下方铃舌（半椭圆，留 ~1.05 DIP 间隙）。
fn glyph_bell_segs() -> Vec<GlyphSeg> {
    let half = GlyphPath::new()
        .m(0.0, -9.0)
        .c(1.0, -9.0, 1.9, -8.85, 2.1, -8.45)
        .c(3.2, -7.6, 4.1, -6.9, 4.8, -5.7)
        .c(5.3, -4.8, 5.7, -2.9, 5.75, -0.6)
        .c(5.8, 1.6, 6.05, 2.85, 6.9, 3.8)
        .c(7.35, 4.4, 7.7, 4.62, 7.7, 4.95)
        .c(7.7, 5.35, 7.25, 5.6, 6.6, 5.6)
        .l(0.0, 5.6);
    let mut segs = mirrored_closure(&half.segs);
    let clapper = GlyphPath::new()
        .m(-2.25, 6.65)
        .c(-2.45, 6.72, -2.5, 6.9, -2.5, 7.15)
        .c(-2.5, 8.22, -1.4, 9.0, 0.0, 9.0)
        .c(1.4, 9.0, 2.5, 8.22, 2.5, 7.15)
        .c(2.5, 6.9, 2.45, 6.72, 2.25, 6.65)
        .z();
    segs.extend(clapper.segs);
    segs
}

/// 双八分音符 ♫（媒体）：两枚 -22° 椭圆符头 + 两条符杆 + 斜面符杠；
/// 符杠下沿与两符杆之间自然留下白色楔形（与参考图一致）。
fn glyph_double_note_segs() -> Vec<GlyphSeg> {
    let beam = GlyphPath::new()
        .m(-3.1, -5.8)
        .l(6.6, -9.0)
        .l(6.6, -6.1)
        .l(-3.1, -2.9)
        .z();
    let left_stem = glyph_rounded_rect(-2.9, -4.8, -1.5, 7.0, 0.15);
    let right_stem = glyph_rounded_rect(5.1, -7.6, 6.5, 3.7, 0.15);
    glyph_union(vec![
        beam,
        left_stem,
        right_stem,
        glyph_ellipse(-4.05, 7.0, 2.7, 1.85, -22.0),
        glyph_ellipse(3.25, 3.7, 2.7, 1.85, -22.0),
    ])
}

/// 清单（待办）：3 实心圆点 + 3 圆头横线（实心圆点 = Apple `list.bullet` 口径）。
fn glyph_checklist_segs() -> Vec<GlyphSeg> {
    let mut paths = Vec::with_capacity(6);
    for y in [-6.7f32, 0.0, 6.7] {
        paths.push(glyph_ellipse(-7.6, y, 2.3, 2.3, 0.0));
        paths.push(glyph_rounded_rect(-4.4, y - 0.95, 9.9, y + 0.95, 0.95));
    }
    glyph_union(paths)
}

/// 文件夹（存档）：SF `folder.fill` 实心轮廓（浅 tab 经 S 曲线并入 body，无白色横缝）。
fn glyph_folder_segs() -> Vec<GlyphSeg> {
    let b = GlyphPath::new()
        .m(-9.8 + 2.4, -9.0)
        .l(-2.6, -9.0)
        .c(-1.2, -9.0, -0.3, -8.55, 0.25, -7.7)
        .c(0.9, -6.6, 1.3, -5.85, 2.2, -5.4)
        .c(2.7, -5.2, 3.2, -5.2, 3.8, -5.2)
        .l(9.8 - 2.6, -5.2)
        .c(9.8 - 0.9, -5.2, 9.8, -5.2 + 0.9, 9.8, -5.2 + 2.6)
        .l(9.8, 9.0 - 2.6)
        .c(9.8, 9.0 - 0.9, 9.8 - 0.9, 9.0, 9.8 - 2.6, 9.0)
        .l(-9.8 + 2.6, 9.0)
        .c(-9.8 + 0.9, 9.0, -9.8, 9.0 - 0.9, -9.8, 9.0 - 2.6)
        .l(-9.8, -9.0 + 2.4)
        .c(-9.8, -9.0 + 0.9, -9.8 + 0.9, -9.0, -9.8 + 2.4, -9.0)
        .z();
    b.segs
}

/// 翻译（存档）：后气泡（A）/ 前气泡（文），尾巴朝下；`inflate` 用于生成前气泡的「间隙环」。
fn glyph_bubble_back(inflate: f32) -> Vec<GlyphSeg> {
    let g = inflate;
    GlyphPath::new()
        .m(-9.9 + 4.0, -9.0 - g)
        .l(2.6 - 4.0, -9.0 - g)
        .c(2.6 - 1.2, -9.0 - g, 2.6 + g, -9.0 - g + 1.2, 2.6 + g, -9.0 - g + 4.0)
        .l(2.6 + g, 1.8 + g - 4.0)
        .c(2.6 + g, 1.8 + g - 1.2, 2.6 + g - 1.2, 1.8 + g, 2.6 + g - 4.0, 1.8 + g)
        .l(-4.6 + g, 1.8 + g)
        .l(-6.0, 4.5 + g)
        .l(-7.4 - g, 1.8 + g)
        .l(-9.9 - g + 4.0, 1.8 + g)
        .c(-9.9 - g + 1.2, 1.8 + g, -9.9 - g, 1.8 + g - 1.2, -9.9 - g, 1.8 + g - 4.0)
        .l(-9.9 - g, -9.0 - g + 4.0)
        .c(-9.9 - g, -9.0 - g + 1.2, -9.9 - g + 1.2, -9.0 - g, -9.9 - g + 4.0, -9.0 - g)
        .z()
        .segs
}

fn glyph_bubble_front(inflate: f32) -> Vec<GlyphSeg> {
    let g = inflate;
    GlyphPath::new()
        .m(-3.2 + 3.8, -2.8 - g)
        .l(9.6 + g - 3.8, -2.8 - g)
        .c(9.6 + g - 1.2, -2.8 - g, 9.6 + g, -2.8 - g + 1.2, 9.6 + g, -2.8 - g + 3.8)
        .l(9.6 + g, 6.0 + g - 3.8)
        .c(9.6 + g, 6.0 + g - 1.2, 9.6 + g - 1.2, 6.0 + g, 9.6 + g - 3.8, 6.0 + g)
        .l(7.8 + g, 6.0 + g)
        .l(7.2 + 0.27 * g, 9.0 + 0.96 * g)
        .l(5.0 - g, 6.0 + g)
        .l(-3.2 + 3.8, 6.0 + g)
        .c(-3.2 + 1.2, 6.0 + g, -3.2 - g, 6.0 + g - 1.2, -3.2 - g, 6.0 + g - 3.8)
        .l(-3.2 - g, -2.8 - g + 3.8)
        .c(-3.2 - g, -2.8 - g + 1.2, -3.2 - g + 1.2, -2.8 - g, -3.2 + 3.8, -2.8 - g)
        .z()
        .segs
}

/// 字母「A」（翻译气泡里的负形）：外轮廓 + 三角字怀孔（反向绕序）。
fn glyph_a_segs(cx: f32, cy: f32, s: f32) -> Vec<GlyphSeg> {
    let t = |x: f32, y: f32| (cx + x * s, cy + y * s);
    let (x0, y0) = t(-2.5, 3.2);
    let mut p = GlyphPath::new().m(x0, y0);
    // 外轮廓（顺时针）：左下 → 左腿外缘 → 圆 apex → 右腿外缘 → 右下 → 内缘/横杠/内缘 → 左下。
    let (x, y) = t(-1.05, -2.4);
    p = p.l(x, y);
    let (c1x, c1y) = t(-0.7, -3.2);
    let (c2x, c2y) = t(0.7, -3.2);
    let (ex, ey) = t(1.05, -2.4);
    p = p.c(c1x, c1y, c2x, c2y, ex, ey);
    let (x, y) = t(2.5, 3.2);
    p = p.l(x, y);
    let (x, y) = t(1.15, 3.2);
    p = p.l(x, y);
    let (x, y) = t(0.6, 1.65);
    p = p.l(x, y);
    let (x, y) = t(-0.6, 1.65);
    p = p.l(x, y);
    let (x, y) = t(-1.15, 3.2);
    p = p.l(x, y);
    p = p.z();
    let mut segs = p.segs;
    // 字怀孔（逆时针）：apex → 左下 → 右下。
    let (x, y) = t(0.0, -1.5);
    let (x1, y1) = t(-0.9, 0.6);
    let (x2, y2) = t(0.9, 0.6);
    let counter = GlyphPath::new().m(x, y).l(x1, y1).l(x2, y2).z();
    segs.extend(counter.segs);
    segs
}

/// 汉字「文」（翻译气泡里的负形）：点 + 横 + 撇 + 捺（手工笔画，不依赖字体）。
fn glyph_wen_segs(cx: f32, cy: f32, s: f32) -> Vec<GlyphSeg> {
    let t = |x: f32, y: f32| (cx + x * s, cy + y * s);
    let mut paths = Vec::with_capacity(4);
    let (ax, ay) = t(-2.35, -1.1);
    let (bx, by) = t(2.35, -1.1);
    paths.push(glyph_stroke((ax, ay), (bx, by), 0.9 * s, 0.9 * s, 0.0)); // 横
    let (ax, ay) = t(0.32, -2.8);
    let (bx, by) = t(0.78, -2.42);
    paths.push(glyph_stroke((ax, ay), (bx, by), 0.5 * s, 0.72 * s, 0.0)); // 点
    let (ax, ay) = t(-0.3, -0.25);
    let (bx, by) = t(-2.35, 2.75);
    paths.push(glyph_stroke((ax, ay), (bx, by), 1.05 * s, 0.4 * s, 0.22 * s)); // 撇
    let (ax, ay) = t(0.18, -0.3);
    let (bx, by) = t(2.3, 2.85);
    paths.push(glyph_stroke((ax, ay), (bx, by), 1.0 * s, 0.42 * s, -0.22 * s)); // 捺
    glyph_union(paths)
}

/// 电池（存档，v0.5.17 用户改稿·第二版参考图精确比例）：SF attery.fill 形态 ——
/// **圆角矩形主体（实心填充，无孔、无外框）+ 右侧电池正极小凸起（紧贴主体，0.42 DIP 间隙）**。
///
/// 按参考图像素量值统一缩放到主体高 8.6 DIP（scale = 8.6 / 28.8 px ≈ 0.2986）：
/// - 主体：圆角矩形 x -9.15..7.36（宽 **16.51** = 8.6×1.92）、高 8.6、圆角 **r=2.3**（≈0.267×高，≤0.28）；
/// - 凸起：x 7.78..9.15（宽 **1.37**）、高 **3.11**（= 0.36×主体高）、圆角 r=0.6（约半宽，右端圆头）；
/// - 间隙：主体右缘 7.36 → 凸起左缘 7.78 = **0.42 DIP**（≤0.5）；
/// - 整体 ink：**18.30 × 8.6 DIP**（比例 2.13），水平/垂直居中。
fn glyph_battery_segs() -> Vec<GlyphSeg> {
    let mut segs = glyph_rounded_rect(-9.15, -4.3, 7.36, 4.3, 2.3).segs; // 主体：圆角矩形（实心）
    segs.extend(glyph_rounded_rect(7.78, -1.555, 9.15, 1.555, 0.6).segs); // 右侧正极凸起（紧贴）
    segs
}


// ---------------------------------------------------------------- v0.6.6 设置窗导航 4 枚新字形
//
// 用户需求（2026-12-11）：设置窗左栏 6 个导航图标与文字语义对不上（当时把 6 个旧字形硬绑到
// 6 个分区）。用户选「语义优先 + 同风格新画 4 枚」：玻璃外观=玻璃面板 / 位置与尺寸=标尺 /
// 展开与收起=上下双箭头 / 贴边行为=磁铁；显示内容复用 Checklist、系统复用 Folder。
//
// 视觉语言与旧 6 枚完全一致：同一套 `GlyphPath` + 三次贝塞尔 → `FillGeometry` 实心剪影、
// 不描边；构建后统一 `normalize_glyph` 到 ink 高 **18.0 DIP** 且中心 (0,0)（`ink_h()` 默认值），
// 设置窗 nav 以 scale=1.0 画 → 与功能栏图标光学大小一致。负形用构建期 `CombineWithGeometry`
// （EXCLUDE/UNION）生成：负形即透明留白（玻璃/浅底透出）。

/// 玻璃外观（新）：圆角矩形"面板" 15×18、r=4 + 右上角**负形高光斜条**（约 -35°，宽 2.4、圆头）。
fn build_glass_panel_glyph(factory: &ID2D1Factory1) -> Result<ID2D1Geometry, String> {
    let panel = build_glyph_path(
        factory,
        &glyph_rounded_rect(-7.5, -9.0, 7.5, 9.0, 4.0).segs,
        D2D1_FILL_MODE_WINDING,
    )?;
    // 高光条：圆头胶囊（从左上到右下斜切右上角），EXCLUDE 打孔 → 玻璃反光留白。
    let glare = build_glyph_path(
        factory,
        &glyph_stroke((1.2, -7.6), (6.2, -2.0), 2.4, 2.4, 0.0).segs,
        D2D1_FILL_MODE_WINDING,
    )?;
    combine_glyph_geometries(factory, &panel, &glare, D2D1_COMBINE_MODE_EXCLUDE)
}

/// 位置与尺寸（新）：斜 45° 圆头标尺（杆厚 3.8）+ 4 条垂直短刻度（长 2.6、厚 1.5、圆头）。
///
/// 选斜标尺而不是横向双箭头：竖排导航里斜标尺归一化后 ink ≈18×18，光学重量与铃铛/玻璃面板一致；
/// 横向双箭头天然 18 宽 × ~7 高，会像电池一样"显小"。
fn glyph_ruler_segs() -> Vec<GlyphSeg> {
    let u = (std::f32::consts::FRAC_1_SQRT_2, -std::f32::consts::FRAC_1_SQRT_2); // 杆方向：左下→右上
    let n = (-std::f32::consts::FRAC_1_SQRT_2, -std::f32::consts::FRAC_1_SQRT_2); // 法线：朝左上
    let mut segs = glyph_stroke((-6.4, 6.4), (6.4, -6.4), 3.8, 3.8, 0.0).segs; // 杆（圆头）
    for t in [-4.4f32, -1.5, 1.5, 4.4] {
        // 刻度：从杆内 1.2 处伸到 4.0 处（圆头端点在归一化后 ≈2.9 DIP 长）。
        let p0 = (u.0 * t + n.0 * 1.2, u.1 * t + n.1 * 1.2);
        let p1 = (u.0 * t + n.0 * 4.0, u.1 * t + n.1 * 4.0);
        segs.extend(glyph_stroke(p0, p1, 1.5, 1.5, 0.0).segs);
    }
    segs
}

/// 展开与收起（新）：上下两个向外的实心 v 形箭头（顶点 (±0,∓8.3)、臂端 (±6.4,∓3.6)、笔画厚 2.8、
/// 圆头端点）；两个箭头之间留 ~5 DIP 空隙（中间负形）。
fn glyph_chevrons_segs() -> Vec<GlyphSeg> {
    let mut segs = Vec::new();
    for dir in [-1.0f32, 1.0] {
        let apex = (0.0f32, dir * -8.3);
        for tip_x in [-6.4f32, 6.4] {
            let tip = (tip_x, dir * -3.6);
            segs.extend(glyph_stroke(apex, tip, 2.8, 2.8, 0.0).segs);
        }
    }
    segs
}

/// 贴边行为（新）：U 形磁铁，开口朝下；顶部半圆环（外 r=8 / 内 r=3.8，中心 (0,-1)）+ 两条腿
/// （厚 4.2，圆头底角）；两极为两个 **圆形负形孔**（r=1.4，中心 (±5.9, 5.8)）→ 透明打孔。
fn build_magnet_glyph(factory: &ID2D1Factory1) -> Result<ID2D1Geometry, String> {
    let k = GLYPH_KAPPA;
    // 半圆环：单条闭合轮廓（外圈从左端绕过顶部到右端，再沿内圈绕回左端）。
    let ring = GlyphPath::new()
        .m(-8.0, -1.0)
        .c(-8.0, -1.0 - 8.0 * k, -8.0 * k, -9.0, 0.0, -9.0)
        .c(8.0 * k, -9.0, 8.0, -1.0 - 8.0 * k, 8.0, -1.0)
        .l(3.8, -1.0)
        .c(3.8, -1.0 - 3.8 * k, 3.8 * k, -4.8, 0.0, -4.8)
        .c(-3.8 * k, -4.8, -3.8, -1.0 - 3.8 * k, -3.8, -1.0)
        .z();
    let ring_geo = build_glyph_path(factory, &ring.segs, D2D1_FILL_MODE_WINDING)?;
    let left_leg = build_glyph_path(
        factory,
        &glyph_rounded_rect(-8.0, -1.0, -3.8, 9.0, 2.0).segs,
        D2D1_FILL_MODE_WINDING,
    )?;
    let right_leg = build_glyph_path(
        factory,
        &glyph_rounded_rect(3.8, -1.0, 8.0, 9.0, 2.0).segs,
        D2D1_FILL_MODE_WINDING,
    )?;
    let body = combine_glyph_geometries(factory, &ring_geo, &left_leg, D2D1_COMBINE_MODE_UNION)?;
    let body = combine_glyph_geometries(factory, &body, &right_leg, D2D1_COMBINE_MODE_UNION)?;
    // 两极圆孔（透明）：两个圆先并集，再整体从磁铁里 EXCLUDE。
    let hole_l = build_glyph_path(
        factory,
        &glyph_ellipse(-5.9, 5.8, 1.4, 1.4, 0.0).segs,
        D2D1_FILL_MODE_WINDING,
    )?;
    let hole_r = build_glyph_path(
        factory,
        &glyph_ellipse(5.9, 5.8, 1.4, 1.4, 0.0).segs,
        D2D1_FILL_MODE_WINDING,
    )?;
    let holes = combine_glyph_geometries(factory, &hole_l, &hole_r, D2D1_COMBINE_MODE_UNION)?;
    combine_glyph_geometries(factory, &body, &holes, D2D1_COMBINE_MODE_EXCLUDE)
}

// ---------------------------------------------------------------- v0.6.7 设置窗导航 3 枚 tile 字形
//
// 用户需求（2026-12-11）：设置窗分区重构（外观/操作习惯/音乐与媒体/通知/系统），3 张彩色参考图
// 转**黑白扁平**并尊重原构图：
//   图1（外观）= 黑 tile + 白色「对比度」圆构图（外环/内盘，左实右空）；
//   图2（操作习惯）= 蓝 tile + 白色向上指的手（负形打孔）；
//   图3（通知）= 红 tile + 白铃铛 + 右上角白色圆形时钟徽标（孔 + 指针）。
//
// 统一：tile 18×18、圆角 r=4.0（参考图等效 r/w≈0.22）；字形 ink 高 = 18.0（`ink_h()` 默认值）；
// 负形用构建期 `CombineWithGeometry`（EXCLUDE/INTERSECT/UNION）生成 → 运行期只 FillGeometry。
// 颜色走调用方画笔（深底白 / 浅底黑 / 选中 accent），负形即透明留白。

/// 外观（图1）：tile 实心 + 中央圆形「对比度」构图负形。
///
/// 参考图量取（tile 80px → 18 DIP，×0.225）：大圆 R=6.30、内盘 r=2.48、右细环内径 5.40（环厚 0.90）。
/// 负形 = ①左半环带 (大圆−内盘)∩左半 ②右细外环 (大圆−中盘)∩右半 ③中心右半圆 内盘∩右半。
fn build_appearance_tile_glyph(factory: &ID2D1Factory1) -> Result<ID2D1Geometry, String> {
    let tile = build_glyph_path(
        factory,
        &glyph_rounded_rect(-9.0, -9.0, 9.0, 9.0, 4.0).segs,
        D2D1_FILL_MODE_WINDING,
    )?;
    let big = build_glyph_path(
        factory,
        &glyph_ellipse(0.0, 0.0, 6.30, 6.30, 0.0).segs,
        D2D1_FILL_MODE_WINDING,
    )?;
    let inner = build_glyph_path(
        factory,
        &glyph_ellipse(0.0, 0.0, 2.48, 2.48, 0.0).segs,
        D2D1_FILL_MODE_WINDING,
    )?;
    let mid = build_glyph_path(
        factory,
        &glyph_ellipse(0.0, 0.0, 5.40, 5.40, 0.0).segs,
        D2D1_FILL_MODE_WINDING,
    )?;
    let left_half = build_glyph_path(
        factory,
        &glyph_rect(-9.0, -9.0, 0.0, 9.0).segs,
        D2D1_FILL_MODE_WINDING,
    )?;
    let right_half = build_glyph_path(
        factory,
        &glyph_rect(0.0, -9.0, 9.0, 9.0).segs,
        D2D1_FILL_MODE_WINDING,
    )?;
    // ① 左半环带
    let a = combine_glyph_geometries(factory, &big, &inner, D2D1_COMBINE_MODE_EXCLUDE)?;
    let a = combine_glyph_geometries(factory, &a, &left_half, D2D1_COMBINE_MODE_INTERSECT)?;
    // ② 右细外环
    let b = combine_glyph_geometries(factory, &big, &mid, D2D1_COMBINE_MODE_EXCLUDE)?;
    let b = combine_glyph_geometries(factory, &b, &right_half, D2D1_COMBINE_MODE_INTERSECT)?;
    // ③ 中心右半圆
    let c = combine_glyph_geometries(factory, &inner, &right_half, D2D1_COMBINE_MODE_INTERSECT)?;
    let white = combine_glyph_geometries(factory, &a, &b, D2D1_COMBINE_MODE_UNION)?;
    let white = combine_glyph_geometries(factory, &white, &c, D2D1_COMBINE_MODE_UNION)?;
    combine_glyph_geometries(factory, &tile, &white, D2D1_COMBINE_MODE_EXCLUDE)
}

/// 操作习惯（图2）：tile 实心 + 向上指的手形负形（食指 / 3 指节 / 掌部 / 左下腕瓣）。
///
/// 参考图量取（tile 84px → 18 DIP，×18/84 = 0.2143）：掌椭圆中心 (0.43,1.80) 半轴 4.00×3.50；
/// 食指胶囊 (-3.43,-4.93)→(-1.29,0.86) 宽 1.29；3 指节圆 r0.80 @(-0.64,-1.50)/(1.29,-1.50)/(3.21,-1.50)；
/// 腕瓣胶囊 (-4.40,0.64)→(-3.00,1.82) 宽 1.20。
fn build_gesture_tile_glyph(factory: &ID2D1Factory1) -> Result<ID2D1Geometry, String> {
    let tile = build_glyph_path(
        factory,
        &glyph_rounded_rect(-9.0, -9.0, 9.0, 9.0, 4.0).segs,
        D2D1_FILL_MODE_WINDING,
    )?;
    let mut hand = glyph_ellipse(0.43, 1.80, 4.00, 3.50, 0.0).segs; // 掌部
    hand.extend(glyph_stroke((-3.43, -4.93), (-1.29, 0.86), 1.29, 1.29, 0.0).segs); // 食指
    for kx in [-0.64f32, 1.29, 3.21] {
        hand.extend(glyph_ellipse(kx, -1.50, 0.80, 0.80, 0.0).segs); // 指节鼓包
    }
    hand.extend(glyph_stroke((-4.40, 0.64), (-3.00, 1.82), 1.20, 1.20, 0.0).segs); // 腕/拇指瓣
    let hand_geo = build_glyph_path(factory, &hand, D2D1_FILL_MODE_WINDING)?;
    combine_glyph_geometries(factory, &tile, &hand_geo, D2D1_COMBINE_MODE_EXCLUDE)
}

/// 通知（图3）：tile 实心 + 铃铛负形 + 右上角圆形时钟徽标（徽标圆孔 + 内部实心指针）。
///
/// 参考图量取（tile 84px → 18 DIP，×0.2143）：铃铛对称轴 x≈0（底边 y=3.21、宽 9.43）；
/// 铃舌半椭圆平顶 y=4.50、rx1.60、ry1.07；徽标圆 r=1.71 @(2.70,-4.07)；
/// 铃铛先 EXCLUDE 以徽标为心的圆环 1.71..2.61 → 保留 **0.90 DIP 实心分隔环**（原图红缝）；
/// 指针：分针竖直向上 1.15、时针右上 0.95/-0.55，宽 0.42 圆头。
fn build_bell_clock_tile_glyph(factory: &ID2D1Factory1) -> Result<ID2D1Geometry, String> {
    let tile = build_glyph_path(
        factory,
        &glyph_rounded_rect(-9.0, -9.0, 9.0, 9.0, 4.0).segs,
        D2D1_FILL_MODE_WINDING,
    )?;
    // 铃铛：对称半边（顶点→肩部→侧壁→下摆→底边圆角→底边中点），镜像闭合。
    let half = GlyphPath::new()
        .m(0.0, -5.80)
        .c(-0.90, -5.70, -1.50, -5.20, -1.80, -4.50)
        .c(-2.20, -3.60, -2.70, -2.60, -3.00, -1.90)
        .c(-3.15, -1.50, -3.20, -0.90, -3.30, -0.20)
        .c(-3.42, 0.60, -3.70, 1.10, -4.30, 1.60)
        .c(-4.60, 1.95, -4.80, 2.40, -4.85, 2.85)
        .c(-4.88, 3.05, -4.75, 3.18, -4.50, 3.20)
        .l(0.0, 3.21);
    let bell = build_glyph_path(factory, &mirrored_closure(&half.segs), D2D1_FILL_MODE_WINDING)?;
    // 铃舌：平顶半椭圆（圆头朝下）。
    let clapper = GlyphPath::new()
        .m(-1.60, 4.50)
        .c(-1.60, 5.09, -0.884, 5.57, 0.0, 5.57)
        .c(0.884, 5.57, 1.60, 5.09, 1.60, 4.50)
        .z();
    let clapper = build_glyph_path(factory, &clapper.segs, D2D1_FILL_MODE_WINDING)?;
    // 徽标：圆心 (2.70,-4.07)，r=1.71；分隔环 = 外盘 2.61 − 内盘 1.71。
    let badge_c = (2.70f32, -4.07f32);
    let badge = build_glyph_path(
        factory,
        &glyph_ellipse(badge_c.0, badge_c.1, 1.71, 1.71, 0.0).segs,
        D2D1_FILL_MODE_WINDING,
    )?;
    let ring_outer = build_glyph_path(
        factory,
        &glyph_ellipse(badge_c.0, badge_c.1, 2.61, 2.61, 0.0).segs,
        D2D1_FILL_MODE_WINDING,
    )?;
    let ring = combine_glyph_geometries(factory, &ring_outer, &badge, D2D1_COMBINE_MODE_EXCLUDE)?;
    let bell_cut = combine_glyph_geometries(factory, &bell, &ring, D2D1_COMBINE_MODE_EXCLUDE)?;
    let cut = combine_glyph_geometries(factory, &bell_cut, &clapper, D2D1_COMBINE_MODE_UNION)?;
    let cut = combine_glyph_geometries(factory, &cut, &badge, D2D1_COMBINE_MODE_UNION)?;
    let body = combine_glyph_geometries(factory, &tile, &cut, D2D1_COMBINE_MODE_EXCLUDE)?;
    // 时钟指针（实心小条，在徽标孔内）。
    let hand_min = glyph_stroke(badge_c, (badge_c.0, badge_c.1 - 1.15), 0.42, 0.42, 0.0);
    let hand_hour = glyph_stroke(badge_c, (badge_c.0 + 0.95, badge_c.1 - 0.55), 0.42, 0.42, 0.0);
    let hands = build_glyph_path(
        factory,
        &glyph_union(vec![hand_min, hand_hour]),
        D2D1_FILL_MODE_WINDING,
    )?;
    combine_glyph_geometries(factory, &body, &hands, D2D1_COMBINE_MODE_UNION)
}

/// 翻译（存档）：两个气泡（后 A / 前 文）+ 前气泡与后气泡之间的 1.1 DIP 空隙环。
fn build_translate_glyph(factory: &ID2D1Factory1) -> Result<ID2D1Geometry, String> {
    let back = build_glyph_path(factory, &glyph_bubble_back(0.0), D2D1_FILL_MODE_WINDING)?;
    let front = build_glyph_path(factory, &glyph_bubble_front(0.0), D2D1_FILL_MODE_WINDING)?;
    let front_inflated =
        build_glyph_path(factory, &glyph_bubble_front(1.1), D2D1_FILL_MODE_WINDING)?;
    // 空隙环 = 外扩前气泡 − 前气泡；只在压到后气泡的地方切出一条 1.1 DIP 的缝。
    let ring = combine_glyph_geometries(
        factory,
        &front_inflated,
        &front,
        D2D1_COMBINE_MODE_EXCLUDE,
    )?;
    let back_cut = combine_glyph_geometries(factory, &back, &ring, D2D1_COMBINE_MODE_EXCLUDE)?;
    let merged = combine_glyph_geometries(factory, &back_cut, &front, D2D1_COMBINE_MODE_UNION)?;
    // 字母负形：A 在后气泡、文 在前气泡（A/文 手工笔画，不依赖字体）。
    let a = build_glyph_path(factory, &glyph_a_segs(-6.0, -4.3, 0.88), D2D1_FILL_MODE_WINDING)?;
    let wen =
        build_glyph_path(factory, &glyph_wen_segs(3.5, 1.45, 1.05), D2D1_FILL_MODE_WINDING)?;
    let letters = combine_glyph_geometries(factory, &a, &wen, D2D1_COMBINE_MODE_UNION)?;
    combine_glyph_geometries(factory, &merged, &letters, D2D1_COMBINE_MODE_EXCLUDE)
}

/// 构建一枚字形（设计轮廓 → 归一化到 ink 高 18 DIP、中心 (0,0)）。
fn build_glyph(factory: &ID2D1Factory1, id: GlyphId) -> Result<ID2D1Geometry, String> {
    let raw = match id {
        GlyphId::Bell => build_glyph_path(factory, &glyph_bell_segs(), D2D1_FILL_MODE_WINDING)?,
        GlyphId::DoubleNote => {
            build_glyph_path(factory, &glyph_double_note_segs(), D2D1_FILL_MODE_WINDING)?
        }
        GlyphId::Checklist => {
            build_glyph_path(factory, &glyph_checklist_segs(), D2D1_FILL_MODE_WINDING)?
        }
        GlyphId::Folder => build_glyph_path(factory, &glyph_folder_segs(), D2D1_FILL_MODE_WINDING)?,
        GlyphId::Translate => build_translate_glyph(factory)?,
        GlyphId::Battery => {
            build_glyph_path(factory, &glyph_battery_segs(), D2D1_FILL_MODE_WINDING)?
        }
        GlyphId::GlassPanel => build_glass_panel_glyph(factory)?,
        GlyphId::Ruler => {
            build_glyph_path(factory, &glyph_ruler_segs(), D2D1_FILL_MODE_WINDING)?
        }
        GlyphId::Chevrons => {
            build_glyph_path(factory, &glyph_chevrons_segs(), D2D1_FILL_MODE_WINDING)?
        }
        GlyphId::Magnet => build_magnet_glyph(factory)?,
        GlyphId::AppearanceTile => build_appearance_tile_glyph(factory)?,
        GlyphId::GestureTile => build_gesture_tile_glyph(factory)?,
  GlyphId::BellClockTile => build_bell_clock_tile_glyph(factory)?,
  GlyphId::PluginTile => build_plugin_tile_glyph(factory)?,
  };
    normalize_glyph(factory, &raw, id.ink_h())
}

/// v0.26.7（待发布）：插件清单 `slotGlyph` 的内置单色字形名 → GlyphId。
/// `battery` → 已有 **Apple 电池字形 `GlyphId::Battery`**（实心胶囊 + 右侧正极，ink 18.3×8.6 DIP；
/// 来自用户先前提供的苹果电池图标，不新造形状）；未知 → None。
pub(crate) fn slot_glyph_for(name: &str) -> Option<GlyphId> {
    match name.trim().to_ascii_lowercase().as_str() {
        "battery" => Some(GlyphId::Battery),
        _ => None,
    }
}

/// 10 枚图标几何（构建一次、永久复用；下标 = `GlyphId as usize`）。
pub(crate) struct GlyphSet {
    geos: Vec<ID2D1Geometry>,
}

impl GlyphSet {
    pub(crate) fn build(factory: &ID2D1Factory1) -> Result<GlyphSet, String> {
        let mut geos = Vec::with_capacity(GlyphId::COUNT);
        for id in GlyphId::ALL {
            geos.push(build_glyph(factory, id)?);
        }
        Ok(GlyphSet { geos })
    }

    pub(crate) fn get(&self, id: GlyphId) -> &ID2D1Geometry {
        &self.geos[id as usize]
    }
}

// ---------------------------------------------------------------- v0.6.4 设置窗图标入口
//
// 用户需求（2026-12-11）：设置窗左侧导航每项加用户自制的 6 枚图标（与 v0.5.15 功能栏同一套
// `GlyphId`：清单/双音符/铃铛/文件夹/翻译/电池）。字形**设计一字不改**，这里只开最小 pub(crate) 接口：
// 构建一次缓存 + 在任意 D2D 目标上按「中心 + 缩放」填充。绘制逻辑与 `TextLayer::paint_glyph_at`
// 完全同源（同一个 `GlyphSet`/`FillGeometry`），颜色由调用方给（设置窗走 accent / text / track）。

/// 为设置窗构建一次全部字形缓存（v0.6.6 起 10 枚；`ID2D1Factory` → `ID2D1Factory1` 失败时返回 None，不阻塞开窗）。
pub(crate) fn settings_glyph_set(factory: &ID2D1Factory) -> Option<GlyphSet> {
    let f1: ID2D1Factory1 = factory.cast().ok()?;
    GlyphSet::build(&f1).ok()
}

/// 在 D2D 目标上按「中心 (cx, cy) + 缩放 s」填充一枚字形（DIP；字形本地 ink 已归一化到中心）。
/// 保存/恢复目标变换，调用方无需关心（与 TextLayer 内部画法一致）。
pub(crate) fn paint_glyph(
    rt: &ID2D1DCRenderTarget,
    set: &GlyphSet,
    id: GlyphId,
    cx: f32,
    cy: f32,
    scale: f32,
    brush: &ID2D1SolidColorBrush,
) {
    let mut old = Matrix3x2::default();
    unsafe {
        rt.GetTransform(&mut old);
        let m = Matrix3x2 {
            M11: scale,
            M12: 0.0,
            M21: 0.0,
            M22: scale,
            M31: cx,
            M32: cy,
        };
        rt.SetTransform(&m);
        let _ = rt.FillGeometry(set.get(id), brush, None::<&ID2D1Brush>);
        rt.SetTransform(&old);
    }
}

/// v0.4 卡片：`media_card::Rect`（DIP）→ D2D 矩形。
/// v0.26.6（待发布）：从卡片 `badge` 解析电量百分比（`"42%"` / `"约100%"` → 42/100；`"未知"` → None）。
/// 仅用于电量槽填充；数显本身直接显示插件给的 `badge` 文本。
fn parse_tile_percent(badge: &str) -> Option<f32> {
    let s = badge.trim().trim_start_matches('约').trim_end_matches('%').trim();
    s.parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(0.0, 100.0))
}


/// v0.26.12（待发布）：设备卡片电量槽填充色档位（纯函数，可单测）。
/// 充电（绿）优先于电量档位；≤5% 红（超低）；≤20% 黄（低）；其余白（一般）。
fn tile_bar_tone(charging: bool, pct: f32) -> &'static str {
    if charging {
        "charging"
    } else if pct <= 5.0 {
        "critical"
    } else if pct <= 20.0 {
        "low"
    } else {
        "normal"
    }
}

/// v0.26.13（待发布）：充电设备电量槽右侧的绿色闪电图标（`charging=true` 才画；颜色 = 充电绿 `#32D74B`）。
/// 本地网格 10.4×16 的 6 点闪电多边形（粗体折线闪电）；绘制时等比缩放到 `TILE_BOLT_H` 高。
const TILE_BOLT_H: f32 = 10.0;
const TILE_BOLT_GRID_W: f32 = 10.4;
const TILE_BOLT_GRID_H: f32 = 16.0;
/// 电量槽右端与闪电图标之间的水平间距（DIP）。
const TILE_BOLT_GAP: f32 = 4.0;
const TILE_BOLT_POLY: [Vector2; 6] = [
    Vector2 { X: 7.8, Y: 0.0 },   // 顶尖
    Vector2 { X: 0.0, Y: 9.0 },   // 左翼
    Vector2 { X: 4.4, Y: 9.0 },   // 下段内凹
    Vector2 { X: 2.0, Y: 16.0 },  // 底尖
    Vector2 { X: 10.4, Y: 6.4 },  // 右翼
    Vector2 { X: 5.8, Y: 6.4 },   // 上段内凹
];

fn tile_bolt_scale() -> f32 {
    TILE_BOLT_H / TILE_BOLT_GRID_H
}

fn tile_bolt_width() -> f32 {
    TILE_BOLT_GRID_W * tile_bolt_scale()
}

/// 电量槽轨道的右端：固定给闪电图标预留槽位（不充电也预留 → 所有卡片电量槽等宽、对齐）。
fn tile_bar_right(x1: f32) -> f32 {
    x1 - (tile_bolt_width() + TILE_BOLT_GAP)
}

/// 闪电图标的左上角（右缘对齐内容右边 `x1`，垂直方向与电量槽同中心）。
fn tile_bolt_pos(bar_top: f32, bar_h: f32, x1: f32) -> (f32, f32) {
    (x1 - tile_bolt_width(), bar_top + bar_h * 0.5 - TILE_BOLT_H * 0.5)
}

fn d2d_rect(r: media_card::Rect) -> D2D_RECT_F {
    D2D_RECT_F { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
}

// ---------------------------------------------------------------- v0.5.1 卡片黑色渐变叠加层
//
// 用户需求（v0.5.1-fix）：卡片背景**不再二次采样/模糊**——卡片就是面板玻璃本身（已模糊/染色），
// 文字层只在上面叠一层「黑色垂直渐变」，曲线与面板自己的黑色渐变同族（顶部深 → 底部透明），
// 让卡片看起来像"面板玻璃本身更深的一段"。只作用于**卡片矩形**，顶部功能区不受影响。
//
// 面板渐变（shader.hlsl:117-124）：
//   grad    = smoothstep(0,1,ty)^uGradPow          （uGradPow = 0.43）
//   tintAmt = uTint * grad * (1-uLight) * materialize（dark: uTint=1.05, uLight=0）
//   ty = vUv.y，0 = 屏幕底部 → 可见坐标：顶部 tint≈1（黑）、底部 tint≈0（透明）。
// 卡片在面板中的高度区间 = [card.top/panel_h, card.bottom/panel_h]（默认 320 高时 [0.1625, 0.9625]）。
// 本叠加层 = 把 tintAmt 曲线在该区间内归一化后 × 峰值强度（dark 0.55），
// 用 5 个 stop 逼近 → 曲线形状与面板同族：卡顶与面板顶同黑，卡底趋透明。
//
// **只有 dark 档画这层**：clear（通透玻璃）保持"纯白/透明模糊"的原观感
// （= 面板玻璃自身的模糊 + 白 8% 底罩），不加黑色渐变（用户 2026-12-08 确认）。
//
// 其它设计不变：
// - 渐变刷在 `TextLayer::new` 建一把（dark），每次绘制只改 `SetStartPoint/SetEndPoint`
//   适配卡片高度 → 无逐帧/每次创建成本；
// - 文字层 D2D DPI = 96×dpiScale，所有矩形/点都是 **DIP**，stop 是 0..1 归一化位置 → 150% 下比例正确；
// - 只在文字层**脏重画**时画（动画期文字层冻结）；2Hz 进度/音量局部重绘在 COPY 擦底后按同样顺序
//   补画 → 与整层重绘逐像素一致（MAE=0）；
// - `--card-scrim=<0..1>`：覆盖**dark 档峰值 α**（按设计曲线比例缩放整条曲线）；clear 下不生效。

/// 卡片内归一化高度（0 = 卡片顶部、1 = 卡片底部）上的 5 个 stop 位置。
const SCRIM_STOPS: [f32; 5] = [0.0, 0.25, 0.50, 0.75, 1.0];

/// dark 档叠加层 alpha 曲线（= 面板 tint 曲线在卡片区间内归一化 × 峰值 0.55）。
/// clear 档不画叠加层，所以没有对应曲线。
pub(crate) const SCRIM_DARK: [f32; 5] = [0.550, 0.496, 0.392, 0.250, 0.0];

/// 建一把卡片黑渐变叠加刷：纯黑，alpha 按 [`SCRIM_STOPS`] 分布（`alphas[0]` = 峰值）。
fn make_scrim_brush(
    dc: &ID2D1DeviceContext,
    alphas: &[f32; 5],
) -> Result<ID2D1LinearGradientBrush, String> {
    let stops: [D2D1_GRADIENT_STOP; 5] = std::array::from_fn(|i| D2D1_GRADIENT_STOP {
        position: SCRIM_STOPS[i],
        color: D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: alphas[i].clamp(0.0, 1.0) },
    });
    let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
        // 占位：真实 start/end 由每次绘制按卡片矩形 `SetStartPoint/SetEndPoint` 设置。
        startPoint: v2(0.0, 0.0),
        endPoint: v2(0.0, 1.0),
    };
    unsafe {
        // 用 DeviceContext 版（6 参，返回 ID2D1GradientStopCollection1）：sRGB 预乘空间、
        // 8bpc、clamp、直通插值（纯黑 + alpha，无颜色插值歧义）。
        let collection = dc
            .CreateGradientStopCollection(
                &stops,
                D2D1_COLOR_SPACE_SRGB,
                D2D1_COLOR_SPACE_SRGB,
                D2D1_BUFFER_PRECISION_8BPC_UNORM,
                D2D1_EXTEND_MODE_CLAMP,
                D2D1_COLOR_INTERPOLATION_MODE_STRAIGHT,
            )
            .map_err(|e| {
                format!("CreateGradientStopCollection(scrim): hr=0x{:08X}", e.code().0 as u32)
            })?;
        dc.CreateLinearGradientBrush(&props, None, &collection)
            .map_err(|e| format!("CreateLinearGradientBrush(scrim): hr=0x{:08X}", e.code().0 as u32))
    }
}

/// `--card-scrim=<0..1>` 验收钩子：覆盖 dark 档叠加层的**峰值 alpha**（缺省 `None` = 用设计曲线）。
/// clear（通透）档不画叠加层，此钩子不生效。
fn card_scrim_override() -> Option<f32> {
    std::env::args().find_map(|a| {
        a.strip_prefix("--card-scrim=")
            .and_then(|v| v.trim().parse::<f32>().ok())
    })
}

/// 离屏文字层纹理的 D2D 渲染目标属性（预乘 alpha、DPI = 96×scale、TARGET|CANNOT_DRAW）。
fn backbuffer_bitmap_props(scale: f32) -> D2D1_BITMAP_PROPERTIES1 {
    let mut props = unsafe { std::mem::zeroed::<D2D1_BITMAP_PROPERTIES1>() };
    props.pixelFormat = D2D1_PIXEL_FORMAT {
        format: DXGI_FORMAT_B8G8R8A8_UNORM,
        alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
    };
    props.dpiX = 96.0 * scale;
    props.dpiY = 96.0 * scale;
    // 经验证（本机 DComp 预乘 swapchain）：TARGET|CANNOT_DRAW 才被 CreateBitmapFromDxgiSurface 接受，
    // 只给 TARGET 会返回 E_INVALIDARG。
    props.bitmapOptions = D2D1_BITMAP_OPTIONS(
        D2D1_BITMAP_OPTIONS_TARGET.0 | D2D1_BITMAP_OPTIONS_CANNOT_DRAW.0,
    );
    props
}

// ---------------------------------------------------------------- D3D11 文字层 / 合成管线
//
// task-58d：文字层合成从 D2D `DrawBitmap` 改成**一次 D3D11 全屏 quad**。
// 依据 `text comp` 埋点实测：D2D 每帧固定开销里 `EndDraw`（批次 flush）≈190µs、占整帧文字复合的
// ~90%，而真正搬像素的 `DrawBitmap` 只有 ~1µs。改成 D3D11 后每帧只剩：
// `GetBuffer + CreateRTV + 一次 Draw(3,0)`（预估 ~20~40µs）。
// **文字渲染本身完全不变**：仍然用 D2D 把文字画进离屏纹理（阴影 9 次+正文都在），
// 只是把「把纹理合成到后缓冲」这一步从 D2D 换成 D3D11。

/// 文字层离屏资源：一张 D3D11 纹理同时充当
/// - D2D 渲染目标（`d2d`，`TARGET|CANNOT_DRAW` 包装；`paint_layer` 往里面画文字）；
/// - D3D11 采样源（`srv`；每帧全屏 quad 采样它做预乘 alpha 合成）。
struct LayerTarget {
    #[allow(dead_code)] // 持有纹理生命周期（SRV/D2D 位图都引用它）
    tex: ID3D11Texture2D,
    srv: ID3D11ShaderResourceView,
    d2d: ID2D1Bitmap1,
}

impl Clone for LayerTarget {
    fn clone(&self) -> Self {
        LayerTarget { tex: self.tex.clone(), srv: self.srv.clone(), d2d: self.d2d.clone() }
    }
}

/// 全屏 quad 的常量缓冲（与内嵌 HLSL 的 cbuffer 逐字段对应，16 字节对齐）。
#[repr(C)]
#[derive(Clone, Copy, Default)]
  struct QuadCb {
      /// 目标矩形：x, y, w, h（device px；x/y 含 stage 偏移）
      dest_px: [f32; 4],
      /// 源 uv：u0, v0, du, dv（0..1）
      src_uv: [f32; 4],
      /// 屏幕尺寸：W, H（device px）
      screen: [f32; 4],
      /// v0.20.0：当前玻璃面板矩形（x, y, w, h；device px，含 stage 偏移）→ 文字层圆角裁剪用。
      shape: [f32; 4],
      /// v0.20.0：当前玻璃圆角半径（device px）、超椭圆指数 n、裁剪开关（1=开）、保留。
      shape2: [f32; 4],
  }

/// 内嵌 quad 着色器（**不碰 `shader.hlsl`**）：3 顶点全屏三角形，point 采样预乘文字纹理，
/// 混合 = 预乘 source-over（SrcBlend=ONE, DestBlend=INV_SRC_ALPHA）。
const TEXT_QUAD_HLSL: &str = r#"
cbuffer QuadCB : register(b0)
{
      float4 g_dest_px;   // x, y, w, h (device px)
      float4 g_src_uv;    // u0, v0, du, dv (0..1)
      float4 g_screen;    // W, H, 0, 0 (device px)
      float4 g_shape;     // panel x, y, w, h (device px)
      float4 g_shape2;    // radius, n, clip_enabled, 0
};
Texture2D g_tex : register(t0);
SamplerState g_smp : register(s0);

struct VSOut
{
    float4 pos : SV_Position;
    float2 uv : TEXCOORD0;
};

VSOut vsMain(uint vid : SV_VertexID)
{
    // 6 顶点 = dest 矩形的两个三角形：0:(0,0) 1:(1,0) 2:(0,1) / 3:(1,0) 4:(1,1) 5:(0,1)。
    float2 q = float2(
        (vid == 1 || vid == 3 || vid == 4) ? 1.0 : 0.0,
        (vid == 2 || vid == 4 || vid == 5) ? 1.0 : 0.0
    );
    float2 px = g_dest_px.xy + q * g_dest_px.zw;
    VSOut o;
    o.pos = float4(px.x / g_screen.x * 2.0 - 1.0, 1.0 - px.y / g_screen.y * 2.0, 0.0, 1.0);
    o.uv = g_src_uv.xy + q * g_src_uv.zw;
    return o;
}

  float4 main(VSOut i) : SV_Target
  {
      float4 c = g_tex.Sample(g_smp, i.uv);
      // v0.20.0：按**当前帧玻璃的 squircle 轮廓**裁剪文字层（与 shader.hlsl 的 sdSquircle 同公式、
      // 同 capsule 混合指数由 CPU 传入；alpha 用与玻璃相同的 smoothstep(1.8,-0.6,d)）。
      // 旧版仅按矩形 dest 裁剪 → 展开动画中封面/右上角按钮会伸出玻璃圆角（左下/右上两角“超出圆角线”）。
      if (g_shape2.z > 0.5)
      {
          float2 hs = g_shape.zw * 0.5;
          float2 p = i.pos.xy - (g_shape.xy + hs);
          float r = max(g_shape2.x, 0.0);
          float n = max(g_shape2.y, 2.0);
          float2 q = abs(p) - (hs - float2(r, r));
          float d;
          if (q.x <= 0.0 && q.y <= 0.0) d = max(q.x, q.y) - r;
          else if (q.x <= 0.0) d = q.y - r;
          else if (q.y <= 0.0) d = q.x - r;
          else d = pow(pow(abs(q.x), n) + pow(abs(q.y), n), 1.0 / n) - r;
          float mask = smoothstep(1.8, -0.6, d);
          c *= mask;
      }
      return c;
  }
"#;

/// 一帧 quad 的几何参数（纯计算，便于单测）：`(dest_px, src_uv)`。
///
/// 统一按「冻结层放在当前面板里的位置」做 1:1 整数像素裁剪，**不缩放、不重采样**：
/// - `LayerAnchor::TopLeft`：层左上角贴面板左上角（静态恒等 / 展开动画，从左上揭示）；
/// - `LayerAnchor::Center`：层在面板内水平+垂直居中（收起动画；层比面板小时居中，大时居中裁剪）；
/// - `stage_offset`（DIP）：只平移 dest，采样 uv 不变 → 位图内容不变。
fn quad_params(
    width: i32,
    height: i32,
    scale: f32,
    layer_px: (u32, u32),
    stage_offset: (f32, f32),
    anchor: LayerAnchor,
) -> ([f32; 4], [f32; 4]) {
    let lw = layer_px.0.max(1) as i32;
    let lh = layer_px.1.max(1) as i32;
    let (w, h) = (width.max(0), height.max(0));
    // 层原点相对面板左上角（device px，整数；负数 = 层比面板大 → 居中裁剪）。
    let (ox, oy) = match anchor {
        LayerAnchor::TopLeft => (0, 0),
        // div_euclid：向下取整，保证奇数差值时也不会把层推出面板（1:1 整数像素）。
        LayerAnchor::Center => ((w - lw).div_euclid(2), (h - lh).div_euclid(2)),
    };
    // 层与面板的交集（层内坐标 [x0,x1) × [y0,y1)）。
    let x0 = (-ox).max(0);
    let y0 = (-oy).max(0);
    let x1 = (w - ox).min(lw);
    let y1 = (h - oy).min(lh);
    if x1 <= x0 || y1 <= y0 {
        return ([0.0, 0.0, 0.0, 0.0], [0.0, 0.0, 0.0, 0.0]);
    }
    let cw = (x1 - x0) as f32;
    let ch = (y1 - y0) as f32;
    let dest_x = stage_offset.0 * scale + (ox + x0) as f32;
    let dest_y = stage_offset.1 * scale + (oy + y0) as f32;
    let tex_w = lw as f32;
    let tex_h = lh as f32;
    (
        [dest_x, dest_y, cw, ch],
        [x0 as f32 / tex_w, y0 as f32 / tex_h, cw / tex_w, ch / tex_h],
    )
}

/// 取 D3DCompile 错误 blob 的文本（失败时带出编译器原话，便于定位）。
fn blob_text(blob: &ID3DBlob) -> String {
    unsafe {
        let ptr = blob.GetBufferPointer() as *const u8;
        let len = blob.GetBufferSize();
        if ptr.is_null() || len == 0 {
            return String::new();
        }
        let bytes = std::slice::from_raw_parts(ptr, len);
        let end = bytes.iter().position(|&c| c == 0).unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..end]).into_owned()
    }
}

/// D3DCompile 一个内嵌着色器。
fn compile_shader(src: &str, entry: &'static [u8], target: &'static [u8]) -> Result<ID3DBlob, String> {
    let mut code: Option<ID3DBlob> = None;
    let mut err: Option<ID3DBlob> = None;
    unsafe {
        D3DCompile(
            src.as_ptr() as *const std::ffi::c_void,
            src.len(),
            PCSTR::null(),
            None,
            None::<&windows::Win32::Graphics::Direct3D::ID3DInclude>,
            PCSTR::from_raw(entry.as_ptr()),
            PCSTR::from_raw(target.as_ptr()),
            D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &mut code,
            Some(&mut err),
        )
    }
    .map_err(|e| {
        let msg = err.as_ref().map(blob_text).unwrap_or_default();
        if msg.is_empty() {
            format!("D3DCompile(text quad) failed: {e}")
        } else {
            msg
        }
    })?;
    code.ok_or_else(|| "D3DCompile(text quad) produced no blob".to_string())
}

/// 文字层合成用的 D3D11 管线（设备级、与尺寸无关，创建一次复用）。
struct QuadPipeline {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    cb: ID3D11Buffer,
    sampler: ID3D11SamplerState,
    blend: ID3D11BlendState,
    raster: ID3D11RasterizerState,
}

fn create_quad_pipeline(device: &ID3D11Device) -> Result<QuadPipeline, String> {
    let vs_blob = compile_shader(TEXT_QUAD_HLSL, b"vsMain\0", b"vs_5_0\0")?;
    let ps_blob = compile_shader(TEXT_QUAD_HLSL, b"main\0", b"ps_5_0\0")?;
    let mut vs: Option<ID3D11VertexShader> = None;
    let mut ps: Option<ID3D11PixelShader> = None;
    unsafe {
        let code = std::slice::from_raw_parts(
            vs_blob.GetBufferPointer() as *const u8,
            vs_blob.GetBufferSize(),
        );
        device.CreateVertexShader(code, None, Some(&mut vs))
    }
    .map_err(|e| format!("CreateVertexShader(text quad): hr=0x{:08X}", e.code().0 as u32))?;
    unsafe {
        let code = std::slice::from_raw_parts(
            ps_blob.GetBufferPointer() as *const u8,
            ps_blob.GetBufferSize(),
        );
        device.CreatePixelShader(code, None, Some(&mut ps))
    }
    .map_err(|e| format!("CreatePixelShader(text quad): hr=0x{:08X}", e.code().0 as u32))?;

    // 采样器：point + clamp（1:1 像素映射，不引入任何重采样/模糊）。
    let mut sd = unsafe { std::mem::zeroed::<D3D11_SAMPLER_DESC>() };
    sd.Filter = D3D11_FILTER_MIN_MAG_MIP_POINT;
    sd.AddressU = D3D11_TEXTURE_ADDRESS_CLAMP;
    sd.AddressV = D3D11_TEXTURE_ADDRESS_CLAMP;
    sd.AddressW = D3D11_TEXTURE_ADDRESS_CLAMP;
    sd.ComparisonFunc = windows::Win32::Graphics::Direct3D11::D3D11_COMPARISON_NEVER;
    let mut sampler: Option<ID3D11SamplerState> = None;
    unsafe { device.CreateSamplerState(&sd, Some(&mut sampler)) }
        .map_err(|e| format!("CreateSamplerState(text quad): hr=0x{:08X}", e.code().0 as u32))?;

    // 常量缓冲（dynamic / CPU write）。
    let mut bd = unsafe { std::mem::zeroed::<D3D11_BUFFER_DESC>() };
    bd.ByteWidth = std::mem::size_of::<QuadCb>() as u32;
    bd.Usage = D3D11_USAGE_DYNAMIC;
    bd.BindFlags = D3D11_BIND_CONSTANT_BUFFER.0 as u32;
    bd.CPUAccessFlags = D3D11_CPU_ACCESS_WRITE.0 as u32;
    let mut cb: Option<ID3D11Buffer> = None;
    unsafe { device.CreateBuffer(&bd, None, Some(&mut cb)) }
        .map_err(|e| format!("CreateBuffer(text quad cb): hr=0x{:08X}", e.code().0 as u32))?;

    // 预乘 alpha 的 source-over 混合：out = src + dst*(1-srcA)。
    let mut bld = unsafe { std::mem::zeroed::<D3D11_BLEND_DESC>() };
    bld.RenderTarget[0].BlendEnable = BOOL::from(true);
    bld.RenderTarget[0].SrcBlend = D3D11_BLEND_ONE;
    bld.RenderTarget[0].DestBlend = D3D11_BLEND_INV_SRC_ALPHA;
    bld.RenderTarget[0].BlendOp = D3D11_BLEND_OP_ADD;
    bld.RenderTarget[0].SrcBlendAlpha = D3D11_BLEND_ONE;
    bld.RenderTarget[0].DestBlendAlpha = D3D11_BLEND_INV_SRC_ALPHA;
    bld.RenderTarget[0].BlendOpAlpha = D3D11_BLEND_OP_ADD;
    bld.RenderTarget[0].RenderTargetWriteMask = 0x0F;
    let mut blend: Option<ID3D11BlendState> = None;
    unsafe { device.CreateBlendState(&bld, Some(&mut blend)) }
        .map_err(|e| format!("CreateBlendState(text quad): hr=0x{:08X}", e.code().0 as u32))?;

    // 光栅器：solid / 不裁 / 不做深度裁剪（3 顶点全屏三角形）。
    let mut rd = unsafe { std::mem::zeroed::<D3D11_RASTERIZER_DESC>() };
    rd.FillMode = D3D11_FILL_SOLID;
    rd.CullMode = D3D11_CULL_NONE;
    rd.DepthClipEnable = BOOL::from(true);
    let mut raster: Option<ID3D11RasterizerState> = None;
    unsafe { device.CreateRasterizerState(&rd, Some(&mut raster)) }
        .map_err(|e| format!("CreateRasterizerState(text quad): hr=0x{:08X}", e.code().0 as u32))?;

    Ok(QuadPipeline {
        vs: vs.ok_or_else(|| "null text quad vs".to_string())?,
        ps: ps.ok_or_else(|| "null text quad ps".to_string())?,
        cb: cb.ok_or_else(|| "null text quad cb".to_string())?,
        sampler: sampler.ok_or_else(|| "null text quad sampler".to_string())?,
        blend: blend.ok_or_else(|| "null text quad blend".to_string())?,
        raster: raster.ok_or_else(|| "null text quad raster".to_string())?,
    })
}

/// 一帧合成的分段耗时（µs）：用于定位每帧固定开销。
#[derive(Default, Clone, Copy)]
struct CompositeTimings {
    /// `swap.GetBuffer(0)` + `GetDesc`
    getbuffer_us: f64,
    /// `CreateRenderTargetView`（每帧建后缓冲 RTV；缓存会持有后缓冲引用、阻塞 ResizeBuffers，故不缓存）
    create_target_us: f64,
    /// 绑管线：Map/写常量缓冲 + 所有 Set* 状态
    bind_us: f64,
    /// `Draw(3, 0)` 本身（像素填充）
    draw_us: f64,
    /// 解绑：SRV 置空 + OMSetRenderTargets(None) + 释放 RTV
    unbind_us: f64,
}

/// 一组耗时样本的 `(avg, p95, max)`；空样本返回全 0。
fn stat3_us(v: &[f64]) -> (f64, f64, f64) {
    if v.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    let avg = v.iter().sum::<f64>() / v.len() as f64;
    let mut sorted = v.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let idx = ((sorted.len() - 1) as f64 * 0.95).round() as usize;
    (avg, sorted[idx.min(sorted.len() - 1)], sorted[sorted.len() - 1])
}

/// 每帧文字复合耗时的累计器（攒满一批打一条日志后清空）。
struct CompAcc {
    getbuffer_us: Vec<f64>,
    create_target_us: Vec<f64>,
    bind_us: Vec<f64>,
    draw_us: Vec<f64>,
    unbind_us: Vec<f64>,
    total_us: Vec<f64>,
    redraw_us: Vec<f64>,
    frames: u64,
    frozen_frames: u64,
}

impl CompAcc {
    fn new() -> CompAcc {
        let cap = COMP_LOG_EVERY_FRAMES as usize;
        CompAcc {
            getbuffer_us: Vec::with_capacity(cap),
            create_target_us: Vec::with_capacity(cap),
            bind_us: Vec::with_capacity(cap),
            draw_us: Vec::with_capacity(cap),
            unbind_us: Vec::with_capacity(cap),
            total_us: Vec::with_capacity(cap),
            redraw_us: Vec::with_capacity(cap),
            frames: 0,
            frozen_frames: 0,
        }
    }

    fn push(&mut self, timings: &CompositeTimings, total_us: f64, redraw_us: f64, frozen: bool) {
        self.getbuffer_us.push(timings.getbuffer_us);
        self.create_target_us.push(timings.create_target_us);
        self.bind_us.push(timings.bind_us);
        self.draw_us.push(timings.draw_us);
        self.unbind_us.push(timings.unbind_us);
        self.total_us.push(total_us);
        self.redraw_us.push(redraw_us);
        self.frames += 1;
        if frozen {
            self.frozen_frames += 1;
        }
    }

    /// 打印本批样本的 avg/p95/max 并清空。`label` = `anim` / `static`。
    fn log_and_reset(&mut self, label: &'static str) {
        if self.frames == 0 {
            return;
        }
        let (g_a, g_p, g_x) = stat3_us(&self.getbuffer_us);
        let (c_a, c_p, c_x) = stat3_us(&self.create_target_us);
        let (b_a, b_p, b_x) = stat3_us(&self.bind_us);
        let (d_a, d_p, d_x) = stat3_us(&self.draw_us);
        let (u_a, u_p, u_x) = stat3_us(&self.unbind_us);
        let (t_a, t_p, t_x) = stat3_us(&self.total_us);
        let (w_a, w_p, w_x) = stat3_us(&self.redraw_us);
        crate::logline!(
            "text comp {} n={} frozen={} getbuffer=({:.1}/{:.1}/{:.1}) create_target=({:.1}/{:.1}/{:.1}) bind=({:.1}/{:.1}/{:.1}) draw=({:.1}/{:.1}/{:.1}) unbind=({:.1}/{:.1}/{:.1}) total=({:.1}/{:.1}/{:.1}) redraw=({:.1}/{:.1}/{:.1})",
            label,
            self.frames,
            self.frozen_frames,
            g_a, g_p, g_x,
            c_a, c_p, c_x,
            b_a, b_p, b_x,
            d_a, d_p, d_x,
            u_a, u_p, u_x,
            t_a, t_p, t_x,
            w_a, w_p, w_x
        );
        self.getbuffer_us.clear();
        self.create_target_us.clear();
        self.bind_us.clear();
        self.draw_us.clear();
        self.unbind_us.clear();
        self.total_us.clear();
        self.redraw_us.clear();
        self.frames = 0;
        self.frozen_frames = 0;
    }
}

/// 每帧复合耗时埋点：动画帧 / 静态帧分开累计。
struct CompStats {
    anim: CompAcc,
    stat: CompAcc,
}

impl CompStats {
    fn new() -> CompStats {
        CompStats { anim: CompAcc::new(), stat: CompAcc::new() }
    }
}

impl TextLayer {
    /// 创建文字层。`family` = DWrite family 名（由 `fonts::resolved_name` 按设置做回退后的结果）。
    pub fn new(device: &ID3D11Device, family: &'static str) -> Result<TextLayer, String> {
        let dxgi_device: IDXGIDevice = device
            .cast()
            .map_err(|e| format!("cast IDXGIDevice for D2D: hr=0x{:08X}", e.code().0 as u32))?;
        let factory: ID2D1Factory1 = unsafe {
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
        }
        .map_err(|e| format!("D2D1CreateFactory: hr=0x{:08X}", e.code().0 as u32))?;
        let d2d_device = unsafe { factory.CreateDevice(&dxgi_device) }
            .map_err(|e| format!("D2D CreateDevice: hr=0x{:08X}", e.code().0 as u32))?;
        let dc = unsafe { d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE) }
            .map_err(|e| format!("CreateDeviceContext: hr=0x{:08X}", e.code().0 as u32))?;
        let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }
            .map_err(|e| format!("DWriteCreateFactory: hr=0x{:08X}", e.code().0 as u32))?;

        // v0.9.0：全部文本格式按「字体族 × 字号缩放」一次创建（默认字体族 = system = Segoe UI，
        // 与 v0.8.2 完全一致）。字号/字重/对齐/行距参数逐项未变，只把硬编码族名换成参数。
        let formats = build_text_formats(&dwrite, 1.0, family)?;

        // 白色 90% 不透明（预乘 alpha）。
        let color = D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.9 };
        let brush = unsafe { dc.CreateSolidColorBrush(&color, None) }
            .map_err(|e| format!("CreateSolidColorBrush: hr=0x{:08X}", e.code().0 as u32))?;

        // 文字阴影：rgba(0,0,0,0.45) 做 1px 模糊（9 次叠加，每次 0.10 → 合成约 0.61），
        // 让白色文字四个方向都有暗边，浅底/深底都清晰。
        let shadow_color = D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.10 };
        let shadow_brush = unsafe { dc.CreateSolidColorBrush(&shadow_color, None) }
            .map_err(|e| format!("CreateShadowBrush: hr=0x{:08X}", e.code().0 as u32))?;

        // 展开态右上角「设置」齿轮按钮：底色 rgba(255,255,255,0.10)，hover 0.18，描边 0.25。
        let mk = |a: f32| -> Result<ID2D1SolidColorBrush, String> {
            let c = D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a };
            unsafe { dc.CreateSolidColorBrush(&c, None) }
                .map_err(|e| format!("CreateGearBrush: hr=0x{:08X}", e.code().0 as u32))
        };
        let gear_fill = mk(0.10)?;
        let gear_fill_hover = mk(0.18)?;
        let gear_border = mk(0.25)?;
        let gear = build_gear_geometry(&factory)?
            .cast::<ID2D1Geometry>()
            .map_err(|e| format!("cast ID2D1Geometry: hr=0x{:08X}", e.code().0 as u32))?;

        // v0.4.1 顶部功能区：选中 tab 浅底 / 空槽低透明度底 / 未选中图标 / 强调色图标 / 确认态底。
        let tab_selected_fill = mk(0.16)?;
        let tab_empty_fill = mk(0.05)?;
        let bar_icon = mk(0.66)?;
        // 强调色：浅蓝（深色玻璃上可读，且与设置窗 Apple 蓝同族）。
        let accent_color = D2D1_COLOR_F { r: 0.435, g: 0.765, b: 1.0, a: 1.0 };
        let accent = unsafe { dc.CreateSolidColorBrush(&accent_color, None) }
            .map_err(|e| format!("CreateAccentBrush: hr=0x{:08X}", e.code().0 as u32))?;
        let accent_soft_color = D2D1_COLOR_F { r: 0.435, g: 0.765, b: 1.0, a: 0.22 };
        let accent_soft = unsafe { dc.CreateSolidColorBrush(&accent_soft_color, None) }
            .map_err(|e| format!("CreateAccentSoftBrush: hr=0x{:08X}", e.code().0 as u32))?;

        // v0.26.12（待发布）：电量槽状态色（绿=充电中 / 黄=低电量≤20% / 红=超低≤5%；一般仍白 95%）。
        let mk_bar = |r: f32, g: f32, b: f32, a: f32| -> Result<ID2D1SolidColorBrush, String> {
            let c = D2D1_COLOR_F { r, g, b, a };
            unsafe { dc.CreateSolidColorBrush(&c, None) }
                .map_err(|e| format!("CreateTileBarBrush: hr=0x{:08X}", e.code().0 as u32))
        };
        let tile_bar_charging = mk_bar(0.196, 0.843, 0.294, 1.0)?; // #32D74B
        let tile_bar_low = mk_bar(1.0, 0.839, 0.039, 1.0)?; // #FFD60A
        let tile_bar_critical = mk_bar(1.0, 0.271, 0.227, 1.0)?; // #FF453A
        // v0.26.13（待发布）：充电设备的绿色闪电图标几何（本地 10.4×16 网格；绘制时按 TILE_BOLT_H 缩放）。
        let tile_charge_bolt = build_figures(&factory, &[&TILE_BOLT_POLY[..]])?;

        // v0.4.1 歌词：非当前行 white 55% / 当前行 white 100% / 歌词框描边 white 10%。
        let lyrics_dim = mk(0.55)?;
        let lyrics_active = mk(1.0)?;
        let lyrics_border = mk(0.10)?;
        let lyrics_plate = {
            let c = D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.30 };
            unsafe { dc.CreateSolidColorBrush(&c, None) }
                .map_err(|e| format!("CreateLyricsPlateBrush: hr=0x{:08X}", e.code().0 as u32))?
        };
        // Toast 底（black 55%）+ 高光边（white 12%）。
        let toast_fill = {
            let c = D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.55 };
            unsafe { dc.CreateSolidColorBrush(&c, None) }
                .map_err(|e| format!("CreateToastBrush: hr=0x{:08X}", e.code().0 as u32))?
        };
        let toast_border = mk(0.12)?;

        // v0.4.1 歌词行 / v0.5 列表页格式：已并入 `build_text_formats`（v0.9.0）。

        // v0.4 卡片：底色/描边/进度轨/按钮底/占位封面（白色不同透明度；与文字同色系）。
        let mk_card = |a: f32| -> Result<ID2D1SolidColorBrush, String> {
            let c = D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a };
            unsafe { dc.CreateSolidColorBrush(&c, None) }
                .map_err(|e| format!("CreateCardBrush(a={a}): hr=0x{:08X}", e.code().0 as u32))
        };
        // 白罩 8%（v0.5.1-fix）：卡片背景 = 面板玻璃本身（已去掉二次模糊 pass），不再需要
        // 旧版 10% 的"提亮磨砂"；8% 只做极轻的材质浮层，保持和面板可区分（用户确认）。
        let card_fill = mk_card(0.08)?;
        // 描边 12% → 14%：磨砂背板变糊后，卡片与面板玻璃的分层靠这条边收住（用户要“明显程度提高”）。
        let card_border = mk_card(0.14)?;
        let track_bg = mk_card(0.18)?;
        let btn_fill = mk_card(0.14)?;
        let placeholder_fill = mk_card(0.14)?;
        let placeholder_icon = mk_card(0.70)?;
        // v0.5 列表页文字/控件画笔（白系不同透明度，与卡片/歌词同一色系）。
        let list_title_brush = mk_card(0.95)?;
        let list_body_brush = mk_card(0.70)?;
        let list_time_brush = mk_card(0.45)?;
        let list_done_brush = mk_card(0.38)?;
        let list_sep_brush = mk_card(0.06)?;
        let list_check_brush = mk_card(0.40)?;
        let list_remove_brush = mk_card(0.45)?;
        let list_remove_hover_brush = mk_card(0.85)?;
        // v0.5.1 卡片黑渐变叠加层（**仅 dark 档**）：建一把刷子（stop 曲线固定 = 面板同族，
        // 绘制时只改 start/end 适配卡片高度）。`--card-scrim=<0..1>` 覆盖峰值 alpha（仅 dark 生效）。
        let scrim_peak = card_scrim_override().map(|v| v.clamp(0.0, 1.0));
        let mut dark_curve = SCRIM_DARK;
        if let Some(peak) = scrim_peak {
            let k = peak / SCRIM_DARK[0];
            for a in dark_curve.iter_mut() {
                *a = (*a * k).clamp(0.0, 1.0);
            }
        }
        let card_scrim_dark = make_scrim_brush(&dc, &dark_curve)?;
        // v0.10.1：局部重绘擦底用的透明刷（a=0；COPY 混合把区域清回透明 = 整层重绘的底）。
        let erase_brush = {
            let c = D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };
            unsafe { dc.CreateSolidColorBrush(&c, None) }
                .map_err(|e| format!("CreateEraseBrush: hr=0x{:08X}", e.code().0 as u32))?
        };
        crate::logline!(
            "text card scrim curve=panel-family stops=5 mode=dark-only peak_dark={:.3} override={:?}",
            dark_curve[0],
            scrim_peak
        );
        // 拖动中：填充/圆点提到白 100%（常态 `brush` 是 90%）→ 一眼睛能看出「正在拖」。
        let track_fill_drag = mk_card(1.0)?;
        // 提示文字：白 90%（α 每帧乘淡入淡出系数，见 paint_progress_block）+ 黑 30% 单次描边。
        let hint_brush = mk_card(0.90)?;
        let hint_shadow = {
            let c = D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.30 };
            unsafe { dc.CreateSolidColorBrush(&c, None) }
                .map_err(|e| format!("CreateHintShadowBrush: hr=0x{:08X}", e.code().0 as u32))?
        };
        // v0.5.11 黑字主题画笔：alpha 与白字主题逐项对应；"内容底"按允许清单翻转
        // （歌词框黑 30% → 白 60%，toast 底黑 55% → 白 85%）。面板/卡片/玻璃画笔不在此列。
        let mk_black = |a: f32| -> Result<ID2D1SolidColorBrush, String> {
            let c = D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a };
            unsafe { dc.CreateSolidColorBrush(&c, None) }
                .map_err(|e| format!("CreateBlackBrush(a={a}): hr=0x{:08X}", e.code().0 as u32))
        };
        let mk_white_a = |a: f32| -> Result<ID2D1SolidColorBrush, String> {
            let c = D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a };
            unsafe { dc.CreateSolidColorBrush(&c, None) }
                .map_err(|e| format!("CreateWhiteBrush(a={a}): hr=0x{:08X}", e.code().0 as u32))
        };
        let blk = BlackBrushes {
            primary: mk_black(0.90)?,
            icon66: mk_black(0.66)?,
            bar_tab_selected: mk_black(0.16)?,
            bar_tab_empty: mk_black(0.05)?,
            bar_gear_fill: mk_black(0.10)?,
            bar_gear_fill_hover: mk_black(0.18)?,
            bar_gear_border: mk_black(0.25)?,
            lyrics_dim: mk_black(0.55)?,
            lyrics_active: mk_black(1.0)?,
            lyrics_border: mk_black(0.10)?,
            lyrics_plate: mk_white_a(0.60)?,
            toast_fill: mk_white_a(0.85)?,
            toast_border: mk_black(0.15)?,
            list_title: mk_black(0.95)?,
            list_body: mk_black(0.70)?,
            list_time: mk_black(0.45)?,
            list_done: mk_black(0.38)?,
            list_sep: mk_black(0.06)?,
            list_check: mk_black(0.40)?,
            list_remove: mk_black(0.45)?,
            list_remove_hover: mk_black(0.85)?,
            track_bg: mk_black(0.18)?,
            track_fill_drag: mk_black(1.0)?,
            btn_fill: mk_black(0.14)?,
            placeholder_fill: mk_black(0.14)?,
            placeholder_icon: mk_black(0.70)?,
              hint: mk_black(0.90)?,
              hint_shadow: mk_white_a(0.30)?,
              tile_fill: mk_black(0.08)?,
              tile_border: mk_black(0.14)?,
        };

        // 图标：播放/暂停/上一首/下一首/音符旗（本地坐标 ~±7，绘制时按按钮尺寸缩放）。
        let icon_play = build_figures(&factory, &[&[v2(-5.5, -7.0), v2(-5.5, 7.0), v2(7.0, 0.0)]])?;
        let icon_pause = build_figures(
            &factory,
            &[
                &[v2(-5.0, -6.5), v2(-1.8, -6.5), v2(-1.8, 6.5), v2(-5.0, 6.5)],
                &[v2(1.8, -6.5), v2(5.0, -6.5), v2(5.0, 6.5), v2(1.8, 6.5)],
            ],
        )?;
        let icon_prev = build_figures(
            &factory,
            &[
                &[v2(-0.5, -6.5), v2(-0.5, 6.5), v2(-7.0, 0.0)],
                &[v2(4.5, -6.5), v2(7.0, -6.5), v2(7.0, 6.5), v2(4.5, 6.5)],
            ],
        )?;
        let icon_next = build_figures(
            &factory,
            &[
                &[v2(0.5, -6.5), v2(0.5, 6.5), v2(7.0, 0.0)],
                &[v2(-7.0, -6.5), v2(-4.5, -6.5), v2(-4.5, 6.5), v2(-7.0, 6.5)],
            ],
        )?;
        // 占位封面音符：旗（三角）+ 符杆/符头用基础图元画。
        let icon_note_flag = build_figures(&factory, &[&[v2(-1.0, -9.0), v2(5.0, -5.5), v2(5.0, -2.5), v2(-1.0, -6.0)]])?;
        // 功能栏「消息」tab 气泡尾巴已由 v0.5.15 字形（GlyphId::Bell）取代。
        // v0.5.15：6 枚苹果风实心剪影图标（3 枚接线 + 3 枚存档）——构建一次、永久复用。
        let glyphs = GlyphSet::build(&factory)?;
        // 音量组图标（本地坐标 ±9）：喇叭主体（填充）+ 两段声波（开放折线描边）+ 静音斜线。
        let icon_speaker_body = build_figures(
            &factory,
            &[&[
                v2(-7.0, -3.2),
                v2(-3.0, -3.2),
                v2(2.0, -8.0),
                v2(2.0, 8.0),
                v2(-3.0, 3.2),
                v2(-7.0, 3.2),
            ]],
        )?;
        let wave_a = arc_points(1.6, 0.0, 3.8, -50.0, 50.0, 6);
        let wave_b = arc_points(1.6, 0.0, 6.6, -50.0, 50.0, 6);
        let icon_speaker_wave = build_polylines(&factory, &[&wave_a, &wave_b])?;
        let icon_mute_slash = build_polylines(&factory, &[&[v2(-6.2, 6.2), v2(6.2, -6.2)]])?;

        // task-58d：D3D11 合成管线（一次创建，永久复用）。
        let ctx = unsafe { device.GetImmediateContext() }
            .map_err(|e| format!("GetImmediateContext: hr=0x{:08X}", e.code().0 as u32))?;
        let quad = create_quad_pipeline(device)?;

        // 每帧分段耗时埋点：默认关闭；`--perf-log` 时开启（与 app 的 perf 埋点同一个开关）。
        let perf_stats = std::env::args().any(|a| a == "--perf-log");
        // v0.4 卡片：`--card-no-partial` = 进度变化走整层重绘（局部重绘 A/B 验收 / 运行时回退）。
        let no_partial = std::env::args().any(|a| a == "--card-no-partial");
        // v0.5.13：歌词块局部重绘逐次日志（验收；默认关）。
        let lyric_trace = std::env::args().any(|a| a == "--lyric-trace");
        let now = Instant::now();
        Ok(TextLayer {
            perf_stats,
            device: device.clone(),
            ctx,
            quad,
            dc,
            factory: factory.clone(),
            dwrite,
            gear,
            gear_fill,
            gear_fill_hover,
            gear_border,
            tab_selected_fill,
            tab_empty_fill,
            bar_icon,
            accent,
            accent_soft,
            tile_bar_charging,
            tile_bar_low,
            tile_bar_critical,
            tile_charge_bolt,
            lyrics_dim,
            lyrics_active,
            lyrics_border,
        lyrics_plate,
            toast_fill,
            toast_border,
            font_scale: 1.0,
            font_family: family,
            brush,
            shadow_brush,
            title_fmt: formats.title,
            body_fmt: formats.body,
            body_right_fmt: formats.body_right,
            lyrics_fmt: formats.lyrics,
            lyrics_bold_fmt: formats.lyrics_bold,
            lyrics_hint_fmt: formats.lyrics_hint,
            list_app_fmt: formats.list_app,
            list_title_fmt: formats.list_title,
            list_body_fmt: formats.list_body,
              list_todo_fmt: formats.list_todo,
              list_add_fmt: formats.list_add,
              tile_pct_fmt: formats.tile_pct,
            list_title_brush,
            list_body_brush,
            list_time_brush,
            list_done_brush,
            list_sep_brush,
            list_check_brush,
            list_remove_brush,
            list_remove_hover_brush,
            card_title_fmt: formats.card_title,
            card_artist_fmt: formats.card_artist,
            hint_fmt: formats.hint,
            card_fill,
            card_border,
            card_scrim_dark,
            erase_brush,
            track_bg,
            btn_fill,
            track_fill_drag,
            hint_brush,
            hint_shadow,
            blk,
            theme_bar_dark: Cell::new(false),
            theme_content_dark: Cell::new(false),
            placeholder_fill,
            placeholder_icon,
            icon_play,
            icon_pause,
            icon_prev,
            icon_next,
            icon_note_flag,
            glyphs,
            glyph_sheet: std::env::var_os("MLAND_TEST_GLYPH_SHEET").is_some(),
            icon_speaker_body,
            icon_speaker_wave,
            icon_mute_slash,
            cover_bitmap: RefCell::new(None),
            plugin_icon_bitmaps: RefCell::new(HashMap::new()),
            card_geom: RefCell::new(None),
            no_partial,
            lyric_trace,
            lyric_measure: RefCell::new(LyricMeasureCache::default()),
            cache: RefCell::new(TextCache {
                slots: [LayerSlot::new(), LayerSlot::new()],
                format_gen: 0,
                last_size: None,
                composite_offset: (0.0, 0.0),
                comp: CompStats::new(),
                frozen_window: 0,
                frozen_total: 0,
                hits: 0,
                redraws: 0,
                hits_window: 0,
                redraws_window: 0,
                partials: 0,
                partials_window: 0,
                partial_us_sum: 0.0,
                lyric_partials: 0,
                lyric_partials_window: 0,
                lyric_partial_us_sum: 0.0,
                lyric_gate_skips: 0,
                lyric_gate_skips_window: 0,
                last_redraw_log: now,
                last_redraw_reason: "",
                last_stats_log: now,
                anim_active: false,
                anim_frames: 0,
                anim_redraws: 0,
                anim_frozen: 0,
                anim_partials: 0,
                anim_reasons: Vec::new(),
            }),
        })
    }

    /// 把 [`build_text_formats`] 的结果写回各字段。
    fn assign_formats(&mut self, f: TextFormats) {
        self.title_fmt = f.title;
        self.body_fmt = f.body;
        self.body_right_fmt = f.body_right;
        self.card_title_fmt = f.card_title;
        self.card_artist_fmt = f.card_artist;
        self.hint_fmt = f.hint;
        self.lyrics_fmt = f.lyrics;
        self.lyrics_bold_fmt = f.lyrics_bold;
        self.lyrics_hint_fmt = f.lyrics_hint;
        self.list_app_fmt = f.list_app;
        self.list_title_fmt = f.list_title;
        self.list_body_fmt = f.list_body;
          self.list_todo_fmt = f.list_todo;
          self.list_add_fmt = f.list_add;
          self.tile_pct_fmt = f.tile_pct;
        // 格式变了 → `format_gen` +1，下一次 `draw` 必然重画文字层（缓存键里带它）。
        let cache = self.cache.get_mut();
        cache.format_gen = cache.format_gen.wrapping_add(1);
    }

    /// 字号缩放（0.8..1.5；设置窗热生效）：按「当前字体族 × 新缩放」重建全部文本格式。
    /// 格式真的变了 → `format_gen` +1，下一次 `draw` 必然重画文字层（字号立即生效）。
    pub fn set_font_scale(&mut self, scale: f32) -> Result<(), String> {
        let s = scale.clamp(0.8, 1.5);
        if (s - self.font_scale).abs() < 1e-3 {
            return Ok(());
        }
        let formats = build_text_formats(&self.dwrite, s, self.font_family)?;
        self.assign_formats(formats);
        self.font_scale = s;
        Ok(())
    }

    /// v0.9.0 字体族热生效：按「新族 × 当前字号缩放」重建全部文本格式。
    ///
    /// `family` 必须是 `fonts::resolved_name(...)` 的返回值（缺字体回退已做）；
    /// 相同族重复设置直接返回（避免无谓重建/整层重画）。
    pub fn set_font_family(&mut self, family: &'static str) -> Result<(), String> {
        if self.font_family == family {
            return Ok(());
        }
        let formats = build_text_formats(&self.dwrite, self.font_scale, family)?;
        self.assign_formats(formats);
        self.font_family = family;
        Ok(())
    }

    /// 分配离屏文字层资源：D3D11 纹理（RENDER_TARGET|SHADER_RESOURCE）+ SRV + D2D 渲染目标包装。
    ///
    /// 纹理格式 BGRA8 / 预乘 alpha、尺寸 = 面板 device px、D2D DPI = 96×scale；
    /// D2D 文字渲染与旧版完全一致，只是「最终合成」改由 D3D11 quad 从 SRV 采样。
    fn create_layer_resources(
        &self,
        width: i32,
        height: i32,
        scale: f32,
    ) -> Result<LayerTarget, String> {
        let mut desc = unsafe { std::mem::zeroed::<D3D11_TEXTURE2D_DESC>() };
        desc.Width = width.max(1) as u32;
        desc.Height = height.max(1) as u32;
        desc.MipLevels = 1;
        desc.ArraySize = 1;
        desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
        desc.SampleDesc.Count = 1;
        desc.Usage = D3D11_USAGE_DEFAULT;
        desc.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32 | D3D11_BIND_SHADER_RESOURCE.0 as u32;
        let mut tex: Option<ID3D11Texture2D> = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut tex)) }
            .map_err(|e| format!("CreateTexture2D(layer {}x{}): hr=0x{:08X}", desc.Width, desc.Height, e.code().0 as u32))?;
        let tex = tex.ok_or_else(|| "null layer texture".to_string())?;
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        unsafe { self.device.CreateShaderResourceView(&tex, None, Some(&mut srv)) }
            .map_err(|e| format!("CreateShaderResourceView(layer): hr=0x{:08X}", e.code().0 as u32))?;
        let srv = srv.ok_or_else(|| "null layer srv".to_string())?;
        // D2D 渲染目标包装：TARGET|CANNOT_DRAW（本机 CreateBitmapFromDxgiSurface 只接受这个组合）。
        let surface: IDXGISurface = tex
            .cast()
            .map_err(|e| format!("cast layer IDXGISurface: hr=0x{:08X}", e.code().0 as u32))?;
        let props = backbuffer_bitmap_props(scale);
        let d2d = unsafe { self.dc.CreateBitmapFromDxgiSurface(&surface, Some(&props)) }
            .map_err(|e| format!("CreateBitmapFromDxgiSurface(layer): hr=0x{:08X}", e.code().0 as u32))?;
        Ok(LayerTarget { tex, srv, d2d })
    }

    /// v0.4 卡片：DIP → D2D 矩形。
    fn set_panel_transform(&self, offset_x: f32) {
        unsafe { self.dc.SetTransform(&Matrix3x2::translation(offset_x, 0.0)) };
    }

    /// v0.4 卡片：封面（预乘 BGRA + 圆角已烘焙）→ D2D 位图，按 `cover_gen` 缓存（换歌才重建）。
    fn ensure_cover_bitmap(&self, cover: &CoverBitmap, gen: u32) -> Result<ID2D1Bitmap1, String> {
        if let Some((cached_gen, bmp)) = self.cover_bitmap.borrow().as_ref() {
            if *cached_gen == gen {
                return Ok(bmp.clone());
            }
        }
        let w = cover.width.max(1);
        let h = cover.height.max(1);
        let mut props = unsafe { std::mem::zeroed::<D2D1_BITMAP_PROPERTIES1>() };
        props.pixelFormat = D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        };
        props.dpiX = 96.0;
        props.dpiY = 96.0;
        props.bitmapOptions = D2D1_BITMAP_OPTIONS_NONE;
        let bmp = unsafe {
            self.dc.CreateBitmap(
                D2D_SIZE_U { width: w, height: h },
                Some(cover.bgra.as_ptr() as *const core::ffi::c_void),
                w * 4,
                &props,
            )
        }
        .map_err(|e| format!("CreateBitmap(cover {w}x{h}): hr=0x{:08X}", e.code().0 as u32))?;
        *self.cover_bitmap.borrow_mut() = Some((gen, bmp.clone()));
        Ok(bmp)
    }

    /// v0.22：插件 tab 图标（已解码预乘 BGRA）→ D2D 位图缓存，按全局唯一 `icon_gen` 索引。
    ///
    /// 属性与封面位图一致（96 DPI、预乘 BGRA、无圆角烘焙）；绘制端按 24×24 DIP 居中缩放。
    /// 上限 64 张（超限整表清空重建；icon_gen 不应无界增长——main 只在图标内容变化时递增）。
    fn ensure_plugin_icon_bitmap(&self, icon: &CoverBitmap, gen: u64) -> Result<ID2D1Bitmap1, String> {
        if let Some(bmp) = self.plugin_icon_bitmaps.borrow().get(&gen) {
            return Ok(bmp.clone());
        }
        let w = icon.width.max(1);
        let h = icon.height.max(1);
        let need = (w as usize).saturating_mul(h as usize).saturating_mul(4);
        if icon.bgra.len() < need {
            return Err(format!(
                "plugin icon gen={gen}: bgra too short ({} < {need})",
                icon.bgra.len()
            ));
        }
        let mut props = unsafe { std::mem::zeroed::<D2D1_BITMAP_PROPERTIES1>() };
        props.pixelFormat = D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        };
        props.dpiX = 96.0;
        props.dpiY = 96.0;
        props.bitmapOptions = D2D1_BITMAP_OPTIONS_NONE;
        let bmp = unsafe {
            self.dc.CreateBitmap(
                D2D_SIZE_U { width: w, height: h },
                Some(icon.bgra.as_ptr() as *const core::ffi::c_void),
                w * 4,
                &props,
            )
        }
        .map_err(|e| format!("CreateBitmap(plugin icon {w}x{h}): hr=0x{:08X}", e.code().0 as u32))?;
        let mut map = self.plugin_icon_bitmaps.borrow_mut();
        if map.len() >= 64 {
            map.clear();
        }
        map.insert(gen, bmp.clone());
        Ok(bmp)
    }

    /// 与 `paint_layer` 里原有 `draw_text` 闭包**逐行一致**的「阴影 3×3 + 正文」绘制。
    ///
    // ---- v0.5.11 内容颜色主题（白字 / 黑字）----
    // 面板/卡片/玻璃底一律不受影响；这里只挑"内容颜色"画笔：
    // - 顶栏组（tab/复位/设置/低透明度底）看 	heme_bar_dark；
    // - 内容组（卡片/歌词/列表/进度/音量/占位/收起态时间电量）看 	heme_content_dark。
    #[inline]
    fn dark_bar(&self) -> bool {
        self.theme_bar_dark.get()
    }
    #[inline]
    fn dark_content(&self) -> bool {
        self.theme_content_dark.get()
    }
    /// 黑字模式关阴影（黑字黑阴影会发灰；hint/toast 用白描边替代）。
    #[inline]
    fn shadow_on(&self, shadow: bool) -> bool {
        shadow && !self.dark_content()
    }
    #[inline]
    fn c_primary(&self) -> &ID2D1SolidColorBrush {
        if self.dark_content() { &self.blk.primary } else { &self.brush }
    }
    #[inline]
    fn c_bar_primary(&self) -> &ID2D1SolidColorBrush {
        if self.dark_bar() { &self.blk.primary } else { &self.brush }
    }
    #[inline]
    fn c_icon66(&self) -> &ID2D1SolidColorBrush {
        if self.dark_content() { &self.blk.icon66 } else { &self.bar_icon }
    }
    #[inline]
    fn c_bar_icon(&self) -> &ID2D1SolidColorBrush {
        if self.dark_bar() { &self.blk.icon66 } else { &self.bar_icon }
    }
    #[inline]
    fn c_bar_tab_selected(&self) -> &ID2D1SolidColorBrush {
        if self.dark_bar() { &self.blk.bar_tab_selected } else { &self.tab_selected_fill }
    }
    #[inline]
    fn c_bar_tab_empty(&self) -> &ID2D1SolidColorBrush {
        if self.dark_bar() { &self.blk.bar_tab_empty } else { &self.tab_empty_fill }
    }
    #[inline]
    fn c_bar_gear_fill(&self) -> &ID2D1SolidColorBrush {
        if self.dark_bar() { &self.blk.bar_gear_fill } else { &self.gear_fill }
    }
    #[inline]
    fn c_bar_gear_fill_hover(&self) -> &ID2D1SolidColorBrush {
        if self.dark_bar() { &self.blk.bar_gear_fill_hover } else { &self.gear_fill_hover }
    }
    #[inline]
    fn c_bar_gear_border(&self) -> &ID2D1SolidColorBrush {
        if self.dark_bar() { &self.blk.bar_gear_border } else { &self.gear_border }
    }
    #[inline]
    fn c_lyrics_dim(&self) -> &ID2D1SolidColorBrush {
        if self.dark_content() { &self.blk.lyrics_dim } else { &self.lyrics_dim }
    }
    #[inline]
    fn c_lyrics_active(&self) -> &ID2D1SolidColorBrush {
        if self.dark_content() { &self.blk.lyrics_active } else { &self.lyrics_active }
    }
    #[inline]
    fn c_lyrics_border(&self) -> &ID2D1SolidColorBrush {
        if self.dark_content() { &self.blk.lyrics_border } else { &self.lyrics_border }
    }
    #[inline]
    fn c_lyrics_plate(&self) -> &ID2D1SolidColorBrush {
        if self.dark_content() { &self.blk.lyrics_plate } else { &self.lyrics_plate }
    }
    #[inline]
    fn c_toast_fill(&self) -> &ID2D1SolidColorBrush {
        if self.dark_content() { &self.blk.toast_fill } else { &self.toast_fill }
    }
    #[inline]
    fn c_toast_border(&self) -> &ID2D1SolidColorBrush {
        if self.dark_content() { &self.blk.toast_border } else { &self.toast_border }
    }
    #[inline]
    fn c_list_title(&self) -> &ID2D1SolidColorBrush {
        if self.dark_content() { &self.blk.list_title } else { &self.list_title_brush }
    }
    #[inline]
    fn c_list_body(&self) -> &ID2D1SolidColorBrush {
        if self.dark_content() { &self.blk.list_body } else { &self.list_body_brush }
    }
    #[inline]
    fn c_list_time(&self) -> &ID2D1SolidColorBrush {
        if self.dark_content() { &self.blk.list_time } else { &self.list_time_brush }
    }
    #[inline]
    fn c_list_done(&self) -> &ID2D1SolidColorBrush {
        if self.dark_content() { &self.blk.list_done } else { &self.list_done_brush }
    }
    #[inline]
      fn c_list_sep(&self) -> &ID2D1SolidColorBrush {
          if self.dark_content() { &self.blk.list_sep } else { &self.list_sep_brush }
      }
      /// v0.26.4：插件 2 列设备卡片底色（白字主题=白 8%，黑字主题=黑 8%）。
      #[inline]
      fn c_tile_fill(&self) -> &ID2D1SolidColorBrush {
          if self.dark_content() { &self.blk.tile_fill } else { &self.card_fill }
      }
      /// v0.26.4：插件 2 列设备卡片描边（白字主题=白 14%，黑字主题=黑 14%）。
      #[inline]
      fn c_tile_border(&self) -> &ID2D1SolidColorBrush {
          if self.dark_content() { &self.blk.tile_border } else { &self.card_border }
      }
    #[inline]
    fn c_list_check(&self) -> &ID2D1SolidColorBrush {
        if self.dark_content() { &self.blk.list_check } else { &self.list_check_brush }
    }
    #[inline]
    fn c_list_remove(&self) -> &ID2D1SolidColorBrush {
        if self.dark_content() { &self.blk.list_remove } else { &self.list_remove_brush }
    }
    #[inline]
    fn c_list_remove_hover(&self) -> &ID2D1SolidColorBrush {
        if self.dark_content() { &self.blk.list_remove_hover } else { &self.list_remove_hover_brush }
    }
    #[inline]
    fn c_track_bg(&self) -> &ID2D1SolidColorBrush {
        if self.dark_content() { &self.blk.track_bg } else { &self.track_bg }
    }
    #[inline]
    fn c_track_fill_drag(&self) -> &ID2D1SolidColorBrush {
        if self.dark_content() { &self.blk.track_fill_drag } else { &self.track_fill_drag }
    }
    #[inline]
    fn c_btn_fill(&self) -> &ID2D1SolidColorBrush {
        if self.dark_content() { &self.blk.btn_fill } else { &self.btn_fill }
    }
    #[inline]
    fn c_placeholder_fill(&self) -> &ID2D1SolidColorBrush {
        if self.dark_content() { &self.blk.placeholder_fill } else { &self.placeholder_fill }
    }
    #[inline]
    fn c_placeholder_icon(&self) -> &ID2D1SolidColorBrush {
        if self.dark_content() { &self.blk.placeholder_icon } else { &self.placeholder_icon }
    }
    #[inline]
    fn c_hint(&self) -> &ID2D1SolidColorBrush {
        if self.dark_content() { &self.blk.hint } else { &self.hint_brush }
    }
    #[inline]
    fn c_hint_shadow(&self) -> &ID2D1SolidColorBrush {
        if self.dark_content() { &self.blk.hint_shadow } else { &self.hint_shadow }
    }

    /// 卡片文字复用同一风格（白 90% + 黑阴影），避免浅色玻璃上读不清；无卡片时不会走到这里。
    fn draw_text_shadowed(
        &self,
        text: &str,
        fmt: &IDWriteTextFormat,
        rect: D2D_RECT_F,
        shadow: bool,
    ) {
        let utf16: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            if self.shadow_on(shadow) {
                for (dx, dy) in [
                    (-1.0f32, -1.0),
                    (0.0, -1.0),
                    (1.0, -1.0),
                    (-1.0, 0.0),
                    (0.0, 0.0),
                    (1.0, 0.0),
                    (-1.0, 1.0),
                    (0.0, 1.0),
                    (1.0, 1.0),
                ] {
                    let sr = D2D_RECT_F {
                        left: rect.left + 1.0 + dx,
                        top: rect.top + 1.0 + dy,
                        right: rect.right + 1.0 + dx,
                        bottom: rect.bottom + 1.0 + dy,
                    };
                    self.dc.DrawText(
                        &utf16,
                        fmt,
                        &sr,
                        &self.shadow_brush,
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                }
            }
            self.dc.DrawText(
                &utf16,
                fmt,
                &rect,
                self.c_primary(),
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }


    /// 画一个矢量图标（本地坐标 ±7 → 按目标按钮尺寸等比缩放并居中）。
    fn paint_icon(&self, icon: &ID2D1Geometry, rect: media_card::Rect, offset_x: f32) {
        let s = (rect.width() / 36.0).clamp(0.45, 1.2);
        let m = Matrix3x2 {
            M11: s,
            M12: 0.0,
            M21: 0.0,
            M22: s,
            M31: rect.center_x() + offset_x,
            M32: rect.center_y(),
        };
        unsafe {
            self.dc.SetTransform(&m);
            let _ = self.dc.FillGeometry(icon, self.c_primary(), None::<&ID2D1Brush>);
        }
        self.set_panel_transform(offset_x);
    }

    /// 占位封面中央的音符（无封面会话：不回落时间/电量，画音符）。
    fn paint_placeholder_note(&self, cover: media_card::Rect, offset_x: f32) {
        // 音符整体按封面尺寸缩放（120 DIP 封面 → ~2.2×：符头 r≈9、符杆高≈37，视觉上撑满封面）。
        let s = (cover.width() / 120.0 * 2.2).clamp(1.0, 3.0);
        let cx = cover.center_x() + offset_x - 1.0 * s;
        let cy = cover.center_y();
        let m = Matrix3x2 { M11: s, M12: 0.0, M21: 0.0, M22: s, M31: cx, M32: cy };
        unsafe {
            self.dc.SetTransform(&m);
            let head = D2D1_ELLIPSE {
                point: Vector2 { X: -3.2, Y: 5.0 },
                radiusX: 4.0,
                radiusY: 3.1,
            };
            self.dc.FillEllipse(&head, self.c_placeholder_icon());
            let stem = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: -1.2, top: -8.0, right: 0.6, bottom: 5.0 },
                radiusX: 0.9,
                radiusY: 0.9,
            };
            self.dc.FillRoundedRectangle(&stem, self.c_placeholder_icon());
            let _ = self.dc.FillGeometry(&self.icon_note_flag, self.c_placeholder_icon(), None::<&ID2D1Brush>);
        }
        self.set_panel_transform(offset_x);
    }

    /// 用指定画笔画一行文字（阴影偏移 +1,+1 一次）。给「提示文字」这种需要**可变 α** 的
    /// 文字用：不共用 `brush`/`shadow_brush`，避免改到别的文字的透明度。
    fn draw_text_tinted(
        &self,
        text: &str,
        fmt: &IDWriteTextFormat,
        rect: D2D_RECT_F,
        brush: &ID2D1SolidColorBrush,
        shadow_brush: &ID2D1SolidColorBrush,
        shadow: bool,
    ) {
        let utf16: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            if self.shadow_on(shadow) {
                let sr = D2D_RECT_F {
                    left: rect.left + 1.0,
                    top: rect.top + 1.0,
                    right: rect.right + 1.0,
                    bottom: rect.bottom + 1.0,
                };
                self.dc.DrawText(
                    &utf16,
                    fmt,
                    &sr,
                    shadow_brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
            self.dc.DrawText(
                &utf16,
                fmt,
                &rect,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    /// 进度块（轨道 + 已播放填充 + 拖动圆点）：整层重绘与局部重绘**共用**，
    /// 保证像素一致（card2 的 MAE=0 性质）。
    ///
    /// 拖动中（`preview_ms = Some`）：轨道上下各加粗 1 DIP、填充/圆点提亮到白 100%。
    fn paint_progress_block(&self, layout: &media_card::CardLayout, card: &CardData<'_>) {
        let dragging = card.preview_ms.is_some();
        // 拖动中轨道加粗（4→6 DIP / 紧凑 3→5 DIP），填充跟着加粗后的轨道走。
        let track = if dragging {
            media_card::Rect::new(
                layout.progress.left,
                layout.progress.top - 1.0,
                layout.progress.right,
                layout.progress.bottom + 1.0,
            )
        } else {
            layout.progress
        };
        let h = track.height().max(1.0);
        let track_rr = D2D1_ROUNDED_RECT {
            rect: d2d_rect(track),
            radiusX: (h * 0.5).min(track.width() * 0.5),
            radiusY: (h * 0.5).min(track.width() * 0.5),
        };
        unsafe { self.dc.FillRoundedRectangle(&track_rr, self.c_track_bg()) };
        let fill = media_card::progress_fill_in(track, card.display_position_ms(), card.duration_ms);
        if fill.width() > 0.05 {
            let fill_rr = D2D1_ROUNDED_RECT {
                rect: d2d_rect(fill),
                radiusX: (h * 0.5).min(fill.width() * 0.5),
                radiusY: (h * 0.5).min(fill.width() * 0.5),
            };
            let brush = if dragging { self.c_track_fill_drag() } else { self.c_primary() };
            unsafe { self.dc.FillRoundedRectangle(&fill_rr, brush) };
        }
        // 拖动圆点（3.5 DIP）：进度条「可拖动」的视觉抓手。垂直居中于（加粗后的）轨道。
        if dragging {
            let knob = D2D1_ELLIPSE {
                point: Vector2 { X: fill.right, Y: track.center_y() },
                radiusX: 3.5,
                radiusY: 3.5,
            };
            unsafe { self.dc.FillEllipse(&knob, self.c_track_fill_drag()) };
        }
    }

    /// 三个控制按钮（圆底播放键 + 上一首/下一首图标）。
    fn paint_controls(&self, layout: &media_card::CardLayout, card: &CardData<'_>, offset_x: f32) {
        let play = layout.btn_play;
        let ellipse = D2D1_ELLIPSE {
            point: Vector2 { X: play.center_x(), Y: play.center_y() },
            radiusX: play.width() * 0.5,
            radiusY: play.height() * 0.5,
        };
        unsafe { self.dc.FillEllipse(&ellipse, self.c_btn_fill()) };
        let icon = if card.playing { &self.icon_pause } else { &self.icon_play };
        self.paint_icon(icon, play, offset_x);
        self.paint_icon(&self.icon_prev, layout.btn_prev, offset_x);
        self.paint_icon(&self.icon_next, layout.btn_next, offset_x);
    }

    /// 右侧应用音量组：喇叭/静音图标 + 滑轨（底/记忆音量填充）+ knob。
    ///
    /// 状态见 [`media_card::VolumeView`]：
    /// - `available=false`（无匹配音频会话）→ 图标/填充/knob 全部画成 `lyrics_dim` 灰（**置灰不隐藏**；
    ///   「不显示数值」由 main 保证：音量条本身不画数字）；
    /// - `muted` → 喇叭带斜线、滑轨填充画成"记忆音量"灰轨（取消静音时恢复白轨）；
    /// - `dragging` → 轨道上下各加粗 1 DIP、填充/knob 提亮到白 100%、knob 半径 +1（与进度条拖动同一套视觉语言）。
    ///
    /// 局部重绘与整层重绘**共用**本函数（MAE=0 性质）。
    fn paint_volume(&self, layout: &media_card::CardLayout, card: &CardData<'_>, offset_x: f32) {
        let v = card.volume;
        // 颜色：可用 = 白 90%（拖动/静音时按状态提亮或转灰）；不可用 = 统一 55% 灰。
        let (fill_brush, icon_brush): (&ID2D1SolidColorBrush, &ID2D1SolidColorBrush) = if !v.available {
            (self.c_lyrics_dim(), self.c_lyrics_dim())
        } else if v.dragging {
            (self.c_track_fill_drag(), self.c_primary())
        } else if v.muted {
            (self.c_lyrics_dim(), self.c_primary())
        } else {
            (self.c_primary(), self.c_primary())
        };
        // 1) 喇叭 / 静音图标（本地坐标 ±9，按图标矩形缩放 → 18/14 DIP 两档通用）。
        let icon = layout.btn_mute;
        let s = (icon.width() / 18.0).max(0.01);
        let m = Matrix3x2 {
            M11: s,
            M12: 0.0,
            M21: 0.0,
            M22: s,
            M31: icon.center_x() + offset_x,
            M32: icon.center_y(),
        };
        unsafe {
            self.dc.SetTransform(&m);
            let _ = self.dc.FillGeometry(&self.icon_speaker_body, icon_brush, None::<&ID2D1Brush>);
            if v.muted {
                let _ = self.dc.DrawGeometry(&self.icon_mute_slash, icon_brush, 1.8, None);
            } else {
                let _ = self.dc.DrawGeometry(&self.icon_speaker_wave, icon_brush, 1.5, None);
            }
        }
        self.set_panel_transform(offset_x);
        // 2) 滑轨：拖动中上下各加粗 1 DIP（填充跟着加粗后的轨道走）。
        let track = if v.dragging {
            media_card::Rect::new(
                layout.volume_track.left,
                layout.volume_track.top - 1.0,
                layout.volume_track.right,
                layout.volume_track.bottom + 1.0,
            )
        } else {
            layout.volume_track
        };
        let h = track.height().max(1.0);
        let track_rr = D2D1_ROUNDED_RECT {
            rect: d2d_rect(track),
            radiusX: (h * 0.5).min(track.width() * 0.5),
            radiusY: (h * 0.5).min(track.width() * 0.5),
        };
        unsafe { self.dc.FillRoundedRectangle(&track_rr, self.c_track_bg()) };
        let fill = media_card::volume_fill_in(track, v.volume);
        if fill.width() > 0.05 {
            let fill_rr = D2D1_ROUNDED_RECT {
                rect: d2d_rect(fill),
                radiusX: (h * 0.5).min(fill.width() * 0.5),
                radiusY: (h * 0.5).min(fill.width() * 0.5),
            };
            unsafe { self.dc.FillRoundedRectangle(&fill_rr, fill_brush) };
        }
        // 3) knob：常态 4.5/3.5 DIP，拖动中 +1 并提亮；0% 贴左端、100% 贴右端。
        let (kx, ky) = media_card::volume_knob_center(track, v.volume);
        let r = media_card::volume_knob_radius(layout.compact, v.dragging);
        let knob = D2D1_ELLIPSE {
            point: Vector2 { X: kx + offset_x, Y: ky },
            radiusX: r,
            radiusY: r,
        };
        unsafe { self.dc.FillEllipse(&knob, icon_brush) };
    }

    /// 画一个功能 tab 的字形（v0.5.15 苹果风实心剪影；本地坐标 ink 高 18 DIP、中心 (0,0)）。
    ///
    /// `index` = [`media_card::TABS`] 下标；槽位 → 字形走 [`GlyphId::for_tab`]
    /// （加 tab 时只加一条映射，不需要改绘制代码）。
    fn paint_function_icon(
        &self,
        index: usize,
        rect: media_card::Rect,
        brush: &ID2D1SolidColorBrush,
        offset_x: f32,
    ) {
        let Some((tab, _)) = media_card::TABS.get(index) else { return };
        let s = (rect.width() / 32.0).clamp(0.6, 2.5);
        self.paint_glyph_at(
            GlyphId::for_tab(*tab),
            rect.center_x(),
            rect.center_y(),
            s,
            brush,
            offset_x,
        );
    }

    /// 在 (cx, cy) 处按 `s` 倍缩放填充一枚字形（中心对齐；字形本地 ink 高 = 18 DIP）。
    fn paint_glyph_at(
        &self,
        id: GlyphId,
        cx: f32,
        cy: f32,
        s: f32,
        brush: &ID2D1SolidColorBrush,
        offset_x: f32,
    ) {
        let m = Matrix3x2 {
            M11: s,
            M12: 0.0,
            M21: 0.0,
            M22: s,
            M31: cx + offset_x,
            M32: cy,
        };
        unsafe {
            self.dc.SetTransform(&m);
            let _ = self.dc.FillGeometry(self.glyphs.get(id), brush, None::<&ID2D1Brush>);
        }
        self.set_panel_transform(offset_x);
    }

    /// v0.5.15 验收钩子（`MLAND_TEST_GLYPH_SHEET=1`）：展开态内容区画字形总览。
    ///
    /// v0.6.7 起 `GlyphId` 共 13 枚（wired 3 / archive 3 / new 7）→ **4 列 × 4 行**；每格
    /// 「图标 + 右侧短标签」横向排布（标签带 [wired]/[archive]/[new]），行高 64 DIP 不挤。
    /// 只用于验收出图；生产环境变量不存在时 `glyph_sheet=false`，本函数根本不会被调用（零开销）。
    fn paint_glyph_sheet(&self, wd: f32, hd: f32, offset_x: f32) {
        let left = media_card::K_CONTENT_INSET_X;
        let top = media_card::K_CONTENT_TOP;
        let right = wd - media_card::K_CONTENT_INSET_X;
        let bottom = hd - media_card::K_CONTENT_BOTTOM_PAD;
        let cols = 4usize;
        let rows = GlyphId::COUNT.div_ceil(cols); // 10 → 4 行
        let cw = ((right - left) / cols as f32).max(1.0);
        let ch = ((bottom - top) / rows as f32).max(1.0);
        // 2.2 倍 → ink 高 ≈39.6 DIP：总览图要看清楚曲线，不是生产尺寸；横向排标签省高度。
        let s = 2.0f32;
        // 总览画在**内容区**，颜色跟随内容区主题（浅底黑 / 深底白）；不能用顶栏主题。
        let brush = self.c_primary();
        for (i, id) in GlyphId::ALL.iter().enumerate() {
            let col = (i % cols) as f32;
            let row = (i / cols) as f32;
            let cell_left = left + cw * col;
            let cell_right = cell_left + cw;
            let cy = top + ch * (row + 0.5) - 2.0;
            let icon_cx = cell_left + 18.0;
            self.paint_glyph_at(*id, icon_cx, cy, s, brush, offset_x);
            let label = format!("{}  [{}]", id.label_short(), id.kind_label());
            let utf16: Vec<u16> = label.encode_utf16().collect();
            let rect = D2D_RECT_F {
                left: icon_cx + 34.0,
                top: cy - 11.0,
                right: cell_right - 4.0,
                bottom: cy + 11.0,
            };
            unsafe {
                self.dc.DrawText(
                    &utf16,
                    &self.list_add_fmt,
                    &rect,
                    brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
        }
        self.set_panel_transform(offset_x);
    }

    /// v0.22：画一个动态 tab 图标：`icon` 有 → PNG 位图 24 DIP 居中（按 `icon_gen` 缓存，原样不染色）；
    /// 无 icon / 解码失败 → glyph（插件→PluginTile；内置→`GlyphId::for_tab(kind)`；选中→accent）。
    fn paint_tab_view_icon(
        &self,
        view: &BarTabView<'_>,
        slot: media_card::Rect,
        selected: bool,
        offset_x: f32,
    ) {
        if view.glyph.is_none() {
            if let Some(icon) = view.icon {
            if let Ok(bmp) = self.ensure_plugin_icon_bitmap(icon, view.icon_gen) {
                // 视觉 24 DIP（slot 恒 32 DIP；极端 pitch 压缩导致 slot 变窄时按 24/32 等比缩小），居中。
                let side = slot.width() * (24.0 / 32.0);
                let dest = media_card::Rect::new(
                    slot.center_x() - side * 0.5,
                    slot.center_y() - side * 0.5,
                    slot.center_x() + side * 0.5,
                    slot.center_y() + side * 0.5,
                );
                unsafe {
                    self.dc.DrawBitmap(
                        &bmp,
                        Some(&d2d_rect(dest) as *const D2D_RECT_F),
                        1.0,
                        D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                        None,
                        None,
                    );
                }
                return;
            }
        }
        }
        let glyph = if let Some(g) = view.glyph {
            g
        } else if view.plugin {
            GlyphId::PluginTile
        } else {
            GlyphId::for_tab(view.kind)
        };
        let s = (slot.width() / 32.0).clamp(0.6, 2.5);
        let brush = if selected { &self.accent } else { self.c_bar_icon() };
        self.paint_glyph_at(glyph, slot.center_x(), slot.center_y(), s, brush, offset_x);
    }

    /// 顶部功能区（动态 tab 槽 + 溢出「…」 + 复位 + 设置）：替换旧的 MLand/v0.4.1/齿轮标题栏。
    ///
    /// v0.22：按 `bar.tab_count`（可见真实 tab）遍历，图标来自 `content.bar_tabs[i]`；
    /// `bar_tabs` 为空（旧调用/单测回退）时按 `TABS` 静态表画前 `tab_count` 个。
    /// 溢出时末尾画 `bar.more` 圆角底 +「…」；`bar_more_active`（当前页被隐藏）或 hover 时高亮。
    fn paint_function_bar(&self, bar: &media_card::FunctionBarLayout, content: &TextContent<'_>) {
        let offset_x = content.offset_x;
        // 选中下标：main 给的 bar_selected（当前页在可见真实 tab 中的位置；隐藏/无 → None）。
        // 旧调用/单测（bar_tabs 空）回退为 content.tab.index()（仅当它在可见范围内）。
        let selected: Option<usize> = match content.bar_selected {
            Some(i) => Some(i),
            None if content.bar_tabs.is_empty() => {
                let i = content.tab.index();
                if i < bar.tab_count {
                    Some(i)
                } else {
                    None
                }
            }
            None => None,
        };
        // 极端窄高（容量触底仍放不下）才 overflow；正常容量公式不会触发。
        if bar.overflow
            && !LOGGED_BAR_OVERFLOW.swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            crate::logline!(
                "bar overflow: slot_count={} tab_gap={:.1} left_inset={:.1} right_inset={:.1} (controls kept non-overlapping)",
                bar.slot_count,
                bar.tab_gap,
                bar.left_inset,
                bar.right_inset
            );
        }
        for i in 0..bar.tab_count.min(media_card::K_TAB_SLOTS) {
            let slot = bar.tabs[i];
            let rr = D2D1_ROUNDED_RECT { rect: d2d_rect(slot), radiusX: 8.0, radiusY: 8.0 };
            let is_selected = selected == Some(i);
            let is_hover = content.bar_hover == media_card::PanelHover::Tab(i);
            let fill = if is_selected {
                self.c_bar_tab_selected()
            } else if is_hover {
                self.c_bar_gear_fill()
            } else {
                self.c_bar_tab_empty()
            };
            unsafe { self.dc.FillRoundedRectangle(&rr, fill) };
            if let Some(view) = content.bar_tabs.get(i) {
                self.paint_tab_view_icon(view, slot, is_selected, offset_x);
            } else {
                // 兼容回退：旧调用没有 bar_tabs → 与 v0.21 相同，按 TABS 静态表画 glyph。
                let icon = if is_selected { &self.accent } else { self.c_bar_icon() };
                self.paint_function_icon(i, slot, icon, offset_x);
            }
        }
        // v0.22：溢出「…」占 1 槽（32×32，与 tab 同 top）。
        if bar.has_more {
            let rr = D2D1_ROUNDED_RECT { rect: d2d_rect(bar.more), radiusX: 8.0, radiusY: 8.0 };
            let hover = content.bar_hover == media_card::PanelHover::More;
            let active = content.bar_more_active;
            let fill = if active {
                self.c_bar_tab_selected()
            } else if hover {
                self.c_bar_gear_fill()
            } else {
                self.c_bar_tab_empty()
            };
            unsafe { self.dc.FillRoundedRectangle(&rr, fill) };
            let brush = if active {
                &self.accent
            } else if hover {
                self.c_bar_primary()
            } else {
                self.c_bar_icon()
            };
            self.draw_text_brush(
                "…",
                &self.list_add_fmt,
                d2d_rect(bar.more),
                brush,
                content.shadow,
            );
        }
        // 右上角动作按钮：复位（左）/ 设置（右）。
        let reset_hover = content.bar_hover == media_card::PanelHover::Reset;
        let reset_rr =
            D2D1_ROUNDED_RECT { rect: d2d_rect(bar.btn_reset), radiusX: 8.0, radiusY: 8.0 };
        let reset_fill = if content.bar_armed {
            &self.accent_soft
        } else if reset_hover {
            self.c_bar_gear_fill_hover()
        } else {
            self.c_bar_gear_fill()
        };
        let settings_hover = content.bar_hover == media_card::PanelHover::Settings;
        let settings_rr =
            D2D1_ROUNDED_RECT { rect: d2d_rect(bar.btn_settings), radiusX: 8.0, radiusY: 8.0 };
        unsafe {
            self.dc.FillRoundedRectangle(&reset_rr, reset_fill);
            self.dc.DrawRoundedRectangle(&reset_rr, self.c_bar_gear_border(), 1.0, None);
            self.dc.FillRoundedRectangle(
                &settings_rr,
                if settings_hover { self.c_bar_gear_fill_hover() } else { self.c_bar_gear_fill() },
            );
            self.dc.DrawRoundedRectangle(&settings_rr, self.c_bar_gear_border(), 1.0, None);
        }
        self.paint_reset_icon(bar.btn_reset, content.bar_armed, offset_x);
        // 设置：齿轮几何（与旧标题栏同一个图标，只是换了位置）。
        let cx = bar.btn_settings.center_x() + offset_x;
        let cy = bar.btn_settings.center_y();
        unsafe {
            self.dc.SetTransform(&Matrix3x2::translation(cx, cy));
            self.dc.DrawGeometry(&self.gear, self.c_bar_primary(), 1.4, None);
            let hole = D2D1_ELLIPSE { point: Vector2 { X: 0.0, Y: 0.0 }, radiusX: 2.6, radiusY: 2.6 };
            self.dc.DrawEllipse(&hole, self.c_bar_primary(), 1.4, None);
        }
        self.set_panel_transform(offset_x);
    }

    /// 「恢复默认位置」图标：十字准星（瞄准/定位语义）；确认态高亮强调色。
    fn paint_reset_icon(&self, rect: media_card::Rect, armed: bool, offset_x: f32) {
        let cx = rect.center_x() + offset_x;
        let cy = rect.center_y();
        let brush = if armed { &self.accent } else { self.c_bar_primary() };
        let r = 5.6f32;
        unsafe {
            let ring = D2D1_ELLIPSE { point: Vector2 { X: cx, Y: cy }, radiusX: r, radiusY: r };
            self.dc.DrawEllipse(&ring, brush, 1.5, None);
            for (dx, dy) in [(1.0f32, 0.0f32), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
                let _ = self.dc.DrawLine(
                    Vector2 { X: cx + dx * (r + 0.8), Y: cy + dy * (r + 0.8) },
                    Vector2 { X: cx + dx * (r + 3.2), Y: cy + dy * (r + 3.2) },
                    brush,
                    1.5,
                    None,
                );
            }
            let dot = D2D1_ELLIPSE { point: Vector2 { X: cx, Y: cy }, radiusX: 1.4, radiusY: 1.4 };
            self.dc.FillEllipse(&dot, brush);
        }
    }

    /// 下角分带线（DIP，device 像素对齐）：offset 下角的左切点 y 向下取整到 device 像素边界。
    ///
    /// 切点以上（y ≤ 切点）旧 rounded-rect 与新路径完全重合 → 上带用旧原语（上角像素不变）；
    /// 退化兜底（`offset_corner=false`，旧圆形下角）或切点落在卡外时返回 None → 整卡旧原语。
    fn card_split_y(outline: &media_card::CardOutline, scale: f32) -> Option<f32> {
        if !outline.offset_corner {
            return None;
        }
        let t = outline.bottom_left.first()?.1;
        let s = if scale > 0.01 { scale } else { 1.0 };
        let sy = (t * s).floor() / s;
        if sy > outline.rect.top + 0.01 && sy < outline.rect.bottom - 0.01 {
            Some(sy)
        } else {
            None
        }
    }

    /// v0.10.1：取内容卡路径几何（缓存在 `card_geom`；键 = 卡片矩形 + 面板圆角）。
    ///
    /// 只在布局/半径变化时重建（`media_card::card_outline` → 单 figure 路径：上角 AddArc 精确圆弧、
    /// 下角 offset 折线）。**只有下角切点以下**用它；切点以上的上角/直边仍用旧 D2D rounded-rect
    /// 原语画（水平分带，见 [`Self::paint_panel_card`] / [`Self::begin_partial_region`]）：
    /// 实测 FillGeometry+AddArc 与旧 FillRoundedRectangle 在圆角 AA 上有 ±1~5/255 的亚像素差，
    /// 分带后上角/顶栏/左右直边与 v0.10.0 逐像素相同，只有下角区域变化。
    fn card_geometry(
        &self,
        outline: &media_card::CardOutline,
        panel_radius_dip: f32,
    ) -> Result<ID2D1Geometry, String> {
        let key = CardGeomKey::new(outline.rect, panel_radius_dip);
        if let Some(c) = self.card_geom.borrow().as_ref() {
            if c.key == key {
                return Ok(c.geom.clone());
            }
        }
        let geom = build_card_geometry(&self.factory, outline)?;
        *self.card_geom.borrow_mut() = Some(CardGeomCache { key, geom: geom.clone() });
        Ok(geom)
    }

    /// 旧版圆角卡片（上角/直边用）：整层/局部重绘的「切点以上」分带与退化兜底共用。
    fn paint_card_scrim_rounded(&self, card: media_card::Rect, radius: f32) {
        let brush = &self.card_scrim_dark;
        let rr = D2D1_ROUNDED_RECT { rect: d2d_rect(card), radiusX: radius, radiusY: radius };
        unsafe {
            brush.SetStartPoint(v2(card.center_x(), card.top));
            brush.SetEndPoint(v2(card.center_x(), card.bottom));
            self.dc.FillRoundedRectangle(&rr, brush);
        }
    }

    /// v0.5.1 卡片黑色渐变**叠加层**（仅 dark 档）：在内容卡轮廓内画「顶部黑 → 底部透明」的垂直渐变。
    ///
    /// 曲线与面板自己的黑色渐变同族（见模块上方 `SCRIM_*` 注释）：卡片背景就是面板玻璃本身
    /// （v0.5.1-fix 起不再有卡片二次模糊 pass），这层只负责把卡片压成"面板玻璃更深的一段"。
    /// **clear（通透）档不调用本函数**：保持纯白/透明模糊的原观感。
    ///
    /// - start/end **每次按当前卡片矩形**（DIP）设置 → 任意面板高度下渐变都贴合卡片
    ///   （150% DPI 下矩形与点都是 DIP，D2D 按 `SetDpi(96*scale)` 换算；stop 是 0..1 归一化位置，
    ///   与像素尺寸/DPI 无关）；
    /// - 轮廓 = 卡片白罩/描边**同一个路径几何**（v0.10.1：下角 offset 曲线也一致）。
    ///
    /// 只在文字层脏重画（整层）或 2Hz 进度/音量局部重绘（被 clip 到区域）时调用。
    fn paint_card_scrim(&self, geom: &ID2D1Geometry, card: media_card::Rect) {
        let brush = &self.card_scrim_dark;
        unsafe {
            brush.SetStartPoint(v2(card.center_x(), card.top));
            brush.SetEndPoint(v2(card.center_x(), card.bottom));
            self.dc.FillGeometry(geom, brush, None::<&ID2D1Brush>);
        }
    }

    /// 内容卡整块绘制（卡片底/描边 + 当前 tab 的页面）。
    fn paint_panel_card(
        &self,
        layout: &media_card::CardLayout,
        content: &TextContent<'_>,
        panel_w: f32,
        panel_h: f32,
        scale: f32,
    ) -> Result<(), String> {
        // 1) 卡片底 + 描边（v0.10.1 水平分带）：
        //    - 上带（y ≤ 下角切点）：旧 D2D rounded-rect 原语（上角 = card_radius_dip，与 v0.10.0 完全相同）；
        //    - 下带（y ≥ 切点）：新路径（下角 = 面板 squircle 的 20 DIP 等距内缩曲线，与左右/底部留白一致）。
        //    两带在切点 y 处按 device 像素边界切开（切点以上两形状完全重合），所以只有下角弧区像素变化；
        //    卡片背景 = 面板玻璃本身（无第二次模糊采样 pass）。
        let card = layout.card;
        let outline = media_card::card_outline(
            card,
            panel_w,
            panel_h,
            content.panel_radius_dip,
            media_card::K_CARD_BOTTOM_STEPS,
        );
        let geom = self.card_geometry(&outline, content.panel_radius_dip)?;
        let dark = content.dark_tone
            && !matches!(&content.tab_content, media_card::TabContent::Media(None));
        let card_r = media_card::card_radius_dip(content.panel_radius_dip);
        let card_rr =
            D2D1_ROUNDED_RECT { rect: d2d_rect(card), radiusX: card_r, radiusY: card_r };
        let split_y = Self::card_split_y(&outline, scale);
        match split_y {
            Some(sy) => {
                // 上带：旧 rounded-rect 原语（切点以上两形状完全重合 → 像素与 v0.10.0 相同）。
                let top = D2D_RECT_F {
                    left: card.left - 2.0,
                    top: card.top - 2.0,
                    right: card.right + 2.0,
                    bottom: sy,
                };
                // 下带：新路径（下角 offset 曲线 + 底边）。
                let bottom = D2D_RECT_F {
                    left: card.left - 2.0,
                    top: sy,
                    right: card.right + 2.0,
                    bottom: card.bottom + 2.0,
                };
                unsafe {
                    let _ = self
                        .dc
                        .PushAxisAlignedClip(&top as *const D2D_RECT_F, D2D1_ANTIALIAS_MODE_ALIASED);
                    self.dc.FillRoundedRectangle(&card_rr, &self.card_fill);
                    if dark {
                        self.paint_card_scrim_rounded(card, card_r);
                    }
                    self.dc.DrawRoundedRectangle(&card_rr, &self.card_border, 1.0, None);
                    self.dc.PopAxisAlignedClip();
                    let _ = self.dc.PushAxisAlignedClip(
                        &bottom as *const D2D_RECT_F,
                        D2D1_ANTIALIAS_MODE_ALIASED,
                    );
                    self.dc.FillGeometry(&geom, &self.card_fill, None::<&ID2D1Brush>);
                    if dark {
                        self.paint_card_scrim(&geom, card);
                    }
                    self.dc.DrawGeometry(&geom, &self.card_border, 1.0, None);
                    self.dc.PopAxisAlignedClip();
                }
            }
            None => {
                // 退化兜底（h<131 的旧圆形下角）：整卡旧原语，行为与 v0.10.0 完全一致。
                unsafe {
                    self.dc.FillRoundedRectangle(&card_rr, &self.card_fill);
                    if dark {
                        self.paint_card_scrim_rounded(card, card_r);
                    }
                    self.dc.DrawRoundedRectangle(&card_rr, &self.card_border, 1.0, None);
                }
            }
        }
        // 2) 当前 tab 的页面。
        match &content.tab_content {
            media_card::TabContent::Media(Some(card)) => self.paint_media_card(layout, card, content)?,
            media_card::TabContent::Media(None) => self.paint_media_empty(layout, content),
            media_card::TabContent::Messages(page)
            | media_card::TabContent::Todo(page)
            | media_card::TabContent::Clipboard(page)
            | media_card::TabContent::Plugins(page) => {
                self.paint_list_page(layout, content, page)
            }
        }
        Ok(())
    }

    /// 媒体页（有会话）：封面 / 标题 / 艺术家 / 歌词框 / 进度条 / 三控制按钮。
    fn paint_media_card(
        &self,
        layout: &media_card::CardLayout,
        card: &CardData<'_>,
        content: &TextContent<'_>,
    ) -> Result<(), String> {
        let offset_x = content.offset_x;
        // 1) 封面（圆角已烘焙）或占位封面（无封面会话）。
        if let Some(cover) = card.cover {
            let bmp = self.ensure_cover_bitmap(cover, card.cover_gen)?;
            let dest = d2d_rect(layout.cover);
            unsafe {
                self.dc.DrawBitmap(
                    &bmp,
                    Some(&dest as *const D2D_RECT_F),
                    1.0,
                    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                    None,
                    None,
                );
            }
        } else {
            self.paint_placeholder_cover(layout.cover, offset_x);
        }
        // 2) 标题 / 艺术家（阴影 9 次 + 正文；超长由 DWrite 截断成「…」）。
        self.draw_text_shadowed(card.title, &self.card_title_fmt, d2d_rect(layout.title), content.shadow);
        self.draw_text_shadowed(card.artist, &self.card_artist_fmt, d2d_rect(layout.artist), content.shadow);
        // 3) 歌词框（含当前行高亮 + 自动滚动）。
        self.paint_lyrics(layout, card, content);
        // 4) 进度 + 三控制按钮 + 右侧应用音量组。
        self.paint_progress_block(layout, card);
        self.paint_controls(layout, card, offset_x);
        self.paint_volume(layout, card, offset_x);
        Ok(())
    }

    /// 占位封面（无封面会话 / 无媒体）：圆角底 + 描边 + 中央音符。
    fn paint_placeholder_cover(&self, cover: media_card::Rect, offset_x: f32) {
        // 占位封面圆角与真实封面**同一个比例**（封面位图的圆角是解码时按
        // K_COVER_CORNER_RATIO 烘焙的，这里必须用同一条公式，否则有/无封面换歌会跳变）。
        let ph_r = cover.width() * media_card::K_COVER_CORNER_RATIO;
        let ph_rr =
            D2D1_ROUNDED_RECT { rect: d2d_rect(cover), radiusX: ph_r, radiusY: ph_r };
        unsafe {
            self.dc.FillRoundedRectangle(&ph_rr, self.c_placeholder_fill());
            self.dc.DrawRoundedRectangle(&ph_rr, &self.card_border, 1.0, None);
        }
        self.paint_placeholder_note(cover, offset_x);
    }

    /// 媒体页（无会话）：占位封面 + 标题槽显示「现在 HH:mm」/ 艺术家槽显示「电源 xx%」，
    /// 歌词框显示「暂无播放」，进度与控制按钮隐藏。
    ///
    /// 选择这个（而不是沿用旧的两行「现在/电源」裸文字）：面板结构在无媒体时保持不变
    /// （功能区 + 内容卡），时间/电量信息不丢失，且切到消息/待办页时视觉一致。
    fn paint_media_empty(&self, layout: &media_card::CardLayout, content: &TextContent<'_>) {
        let offset_x = content.offset_x;
        self.paint_placeholder_cover(layout.cover, offset_x);
        // v0.9.2：静态标签按当前语言现取（动态时间/电量本身不翻译）。
        let title =
            crate::i18n::fill(crate::i18n::t(crate::i18n::K_ISLAND_MEDIA_NOW), &[content.time]);
        let artist = crate::i18n::fill(
            crate::i18n::t(crate::i18n::K_ISLAND_MEDIA_BATTERY),
            &[content.battery],
        );
        self.draw_text_shadowed(&title, &self.card_title_fmt, d2d_rect(layout.title), content.shadow);
        self.draw_text_shadowed(&artist, &self.card_artist_fmt, d2d_rect(layout.artist), content.shadow);
        self.paint_lyrics_box_outline(layout);
        self.draw_text_centered(
            crate::i18n::t(crate::i18n::K_ISLAND_MEDIA_EMPTY),
            layout.lyrics,
            self.c_lyrics_dim(),
            content.shadow,
        );
    }

    /// 列表页（消息 / 待办共用）：空列表 = 占位图标 + 居中 `empty_text`；有数据 = 标题 + 行列表 + 底部按钮。
    ///
    /// 行区域按 [`media_card::layout_list_page`] 布局（可见行数/行高由卡片高度决定）；
    /// `page.rows` 已由 main 按滚动偏移切成「可见窗口」，这里不再做滚动计算。
      /// v0.26.1：标题行右侧入口（剪贴板扩展打开/返回）；`active` = 当前已打开（高亮描边）。
      fn paint_title_action_if(&self, page: &media_card::ListPage<'_>, content: &TextContent<'_>) {
          let Some(rect) = page.title_action else { return };
          let active = page.title_action_active;
          let hover = content.list_hover == media_card::ListHover::TitleAction;
          let rr = D2D1_ROUNDED_RECT {
              rect: d2d_rect(rect),
              radiusX: rect.height() * 0.5,
              radiusY: rect.height() * 0.5,
          };
          let fill = if active || hover { self.c_bar_tab_selected() } else { self.c_btn_fill() };
          unsafe {
              let _ = self.dc.FillRoundedRectangle(&rr, fill);
              if active {
                  let _ = self.dc.DrawRoundedRectangle(&rr, self.c_list_check(), 1.0, None);
              } else {
                  let _ = self.dc.DrawRoundedRectangle(&rr, &self.card_border, 1.0, None);
              }
          }
          self.draw_text_brush(
              page.title_action_label,
              &self.list_add_fmt,
              d2d_rect(rect),
              self.c_list_title(),
              false,
          );
      }

      fn paint_list_page(
        &self,
        layout: &media_card::CardLayout,
        content: &TextContent<'_>,
        page: &media_card::ListPage<'_>,
    ) {
          let offset_x = content.offset_x;
          let list = media_card::layout_list_page(layout.card, content.scale.max(0.01), page.rows.len());
          let draw_title = list.title.width() > 0.0 && !page.title.is_empty();
          if page.rows.is_empty() {
              // v0.26.1：剪贴板扩展入口（标题行右上角）在空列表时也要可见（空态占位仍居中）。
              if draw_title && page.title_action.is_some() {
                  self.draw_text_brush(
                      page.title,
                      &self.body_fmt,
                      d2d_rect(list.title),
                      self.c_lyrics_dim(),
                      content.shadow,
                  );
                  self.paint_title_action_if(page, content);
              }
              // 占位：大号 tab 图标 + 文案，整体在卡片内垂直居中（沿用 v0.4.2 风格）。
            let cx = layout.card.center_x();
            let icon_rect = media_card::Rect::new(
                cx - 24.0,
                layout.card.center_y() - 40.0,
                cx + 24.0,
                layout.card.center_y() + 8.0,
            );
            self.paint_function_icon(content.tab.index(), icon_rect, self.c_icon66(), offset_x);
            let text_rect = media_card::Rect::new(
                layout.card.left + 20.0,
                layout.card.center_y() + 16.0,
                layout.card.right - 20.0,
                layout.card.center_y() + 44.0,
            );
            self.draw_text_centered(page.empty_text, text_rect, self.c_lyrics_dim(), content.shadow);
            return;
          }
          // 页面标题（紧凑档 title 为零面积 → 不画）。
          if draw_title {
              self.draw_text_brush(
                  page.title,
                  &self.body_fmt,
                  d2d_rect(list.title),
                  self.c_lyrics_dim(),
                  content.shadow,
              );
          }
          // v0.26.1：标题行右侧入口按钮（剪贴板增强入口）。
          self.paint_title_action_if(page, content);
        // 行区域裁剪：半行/超长文本绝不画到标题或「＋」按钮上。
        let visible = page.rows.len().min(list.visible_rows);
        let clip = d2d_rect(list.list);
        unsafe {
            let _ = self
                .dc
                .PushAxisAlignedClip(&clip as *const D2D_RECT_F, D2D1_ANTIALIAS_MODE_ALIASED);
        }
        for i in 0..visible {
            let row = list.row_rect(i);
            let data = &page.rows[i];
            match data.kind {
                media_card::ListRowKind::Notice => {
                    // v0.6.9：可点击消息行 hover 轻微高亮（6% 白/黑，复用分隔线刷子；进 hover 缓存键）。
                    if content.list_hover == media_card::ListHover::Notice(i) {
                        let rr = D2D1_ROUNDED_RECT {
                            rect: d2d_rect(row),
                            radiusX: 8.0,
                            radiusY: 8.0,
                        };
                        unsafe { self.dc.FillRoundedRectangle(&rr, self.c_list_sep()) };
                    }
                    self.paint_notice_row(row, data, content);
                }
                media_card::ListRowKind::Todo => {
                    self.paint_todo_row(&list, i, row, data, content);
                }
                  media_card::ListRowKind::ClipText
                  | media_card::ListRowKind::ClipFiles
                  | media_card::ListRowKind::ClipDrop => {
                    if content.list_hover == media_card::ListHover::Notice(i) {
                        let rr = D2D1_ROUNDED_RECT {
                            rect: d2d_rect(row),
                            radiusX: 8.0,
                            radiusY: 8.0,
                        };
                        unsafe { self.dc.FillRoundedRectangle(&rr, self.c_list_sep()) };
                      }
                      self.paint_clip_row(&list, i, row, data, content);
                  }
                  // v0.25.0：插件原生页富组件。
                  media_card::ListRowKind::PluginButton => {
                      self.paint_plugin_chip_row(row, data, content, i, false);
                  }
                  media_card::ListRowKind::PluginLink => {
                      self.paint_plugin_chip_row(row, data, content, i, true);
                  }
                  media_card::ListRowKind::PluginInput => {
                      self.paint_plugin_input_row(row, data, content, i);
                  }
                  media_card::ListRowKind::PluginChart => {
                      self.paint_plugin_chart_row(row, data, content);
                  }
                    // v0.26.0：增强插件区段头（剪贴板页内嵌的扩展区）。
                    media_card::ListRowKind::ExtHeader => {
                        self.paint_ext_header_row(row, data, content);
                    }
                    // v0.26.4：插件页 2 列圆角设备卡片（一行最多 2 张）。
                    media_card::ListRowKind::PluginTiles => {
                        self.paint_plugin_tiles_row(&list, i, row, data, content);
                    }
              }
              // 行间极淡分隔线（最后一行不画）。
              // v0.25.0：插件富组件自带胶囊/图表留白，不画行分隔线；插件文本行仍画。
              if i + 1 < visible
                  && !matches!(
                      data.kind,
                      media_card::ListRowKind::PluginButton
                          | media_card::ListRowKind::PluginInput
                            | media_card::ListRowKind::PluginChart
                            | media_card::ListRowKind::PluginLink
                            | media_card::ListRowKind::ExtHeader
                            | media_card::ListRowKind::PluginTiles
                    )
              {
                let sep = d2d_rect(media_card::Rect::new(
                    row.left,
                    row.bottom - 1.0,
                    row.right,
                    row.bottom,
                ));
                unsafe { self.dc.FillRectangle(&sep, self.c_list_sep()) };
            }
        }
        unsafe { self.dc.PopAxisAlignedClip() };
        // 待办页底部「＋ 添加待办」（消息页 None → 只留布局空隙，不画）。
        if let Some(add) = page.add_button {
            let rr = D2D1_ROUNDED_RECT {
                rect: d2d_rect(add),
                radiusX: 8.0,
                radiusY: 8.0,
            };
            unsafe {
                self.dc.FillRoundedRectangle(&rr, &self.card_fill);
                self.dc.DrawRoundedRectangle(&rr, &self.card_border, 1.0, None);
            }
            self.draw_text_brush(
                if page.add_label.is_empty() {
                    crate::i18n::t(crate::i18n::K_ISLAND_ADD_TODO)
                } else {
                    page.add_label
                },
                &self.list_add_fmt,
                d2d_rect(add),
                self.c_hint(),
                content.shadow,
            );
        }
    }

      // ------------------------------------------------------------ v0.25.0 插件原生页富组件

      /// 插件整行 hover 底（仅可点组件）。
      /// v0.26.0：增强插件区段头（只读）：小圆点 + 插件页标题 + 右侧「扩展」标签。
      fn paint_ext_header_row(
          &self,
          row: media_card::Rect,
          data: &media_card::ListRow<'_>,
          content: &TextContent<'_>,
      ) {
          let cy = (row.top + row.bottom) * 0.5;
          let dot = D2D1_ELLIPSE {
              point: Vector2 { X: row.left + 6.0, Y: cy },
              radiusX: 2.6,
              radiusY: 2.6,
          };
          unsafe {
              self.dc.FillEllipse(&dot, self.c_list_check());
          }
          let tr = media_card::Rect::new(row.left + 16.0, row.top, row.right - 70.0, row.bottom);
          self.draw_text_brush(data.primary, &self.list_title_fmt, d2d_rect(tr), self.c_list_title(), content.shadow);
          if !data.chip.is_empty() {
              let cr = media_card::Rect::new(row.right - 64.0, row.top, row.right, row.bottom);
              self.draw_text_brush(data.chip, &self.list_add_fmt, d2d_rect(cr), self.c_list_time(), false);
          }
      }

        fn paint_plugin_hover_row(&self, row: media_card::Rect, active: bool) {
          if !active {
              return;
          }
          let rr = D2D1_ROUNDED_RECT {
              rect: d2d_rect(row),
              radiusX: 10.0,
              radiusY: 10.0,
          };
          unsafe {
              let _ = self.dc.FillRoundedRectangle(&rr, self.c_list_sep());
          }
      }

        /// v0.26.4 / v0.26.6（待发布）：插件页 2 列设备卡片（`ListRowKind::PluginTiles`）。
        ///
        /// 圆角框（12 DIP，底色 8% / 描边 14%，hover 16% + 40%）内 3 行：
        /// - 第 1 行：左上连接方式(9pt 灰) + 右上**大号电量数显**(14pt bold、95% 高对比；v0.26.8 由 16pt 缩小)；
        /// - 第 2 行：**设备种类抽象图**(15×15 DIP：mouse/keyboard/headset/phone/other) + 设备名(11.5pt bold 95%)；
        /// - 第 3 行：**横向电量槽**（轨道 40%、填充 95%；按 `badge` 解析 0~100；「未知」/无数字只画空槽）；v0.26.9 起上移 2 屏幕像素（1.5× → 1.333 DIP），离卡片底边更远。
        ///   v0.26.13：槽右端固定预留闪电槽位；`charging=true` 时在槽右侧画绿色闪电（同充电绿 `#32D74B`）。
        /// **不画 `detail`**（设备名下方小字已去掉；字段保留兼容旧插件/旧宿主）。
        /// 卡片矩形由 [`media_card::ListLayout::tile_rect`] 给出（与命中/`tile_col_at` 同源）。
        fn paint_plugin_tiles_row(
            &self,
            list: &media_card::ListLayout,
            i: usize,
            _row: media_card::Rect,
            data: &media_card::ListRow<'_>,
            content: &TextContent<'_>,
        ) {
            for (col, tile) in data.tiles.iter().take(2).enumerate() {
                let tr = list.tile_rect(i, col);
                if tr.width() < 12.0 || tr.height() < 12.0 {
                    continue;
                }
                let hovered = content.list_hover == media_card::ListHover::Tile(i, col as u8);
                let rr = D2D1_ROUNDED_RECT {
                    rect: d2d_rect(tr),
                    radiusX: media_card::K_LIST_TILE_RADIUS,
                    radiusY: media_card::K_LIST_TILE_RADIUS,
                };
                unsafe {
                    if hovered {
                        self.dc.FillRoundedRectangle(&rr, self.c_bar_tab_selected());
                        self.dc.DrawRoundedRectangle(&rr, self.c_list_check(), 1.0, None);
                    } else {
                        self.dc.FillRoundedRectangle(&rr, self.c_tile_fill());
                        self.dc.DrawRoundedRectangle(&rr, self.c_tile_border(), 1.0, None);
                    }
                }
                let x0 = tr.left + 11.0;
                let x1 = tr.right - 11.0;
                if x1 - x0 < 12.0 {
                    continue;
                }
                // 3 行布局：数显 24 / 设备名 17 / 电量槽 4，行距 2（卡高 52，上下各约 2 DIP 留白）。
                let y0 = tr.top + 1.5;
                let pct = parse_tile_percent(&tile.badge);
                // 第 1 行右：大号电量数显（14pt 粗体、右对齐、95% 高对比；16pt 略大 → 略微缩小）。
                self.draw_text_brush(
                    &tile.badge,
                    &self.tile_pct_fmt,
                    D2D_RECT_F { left: (x0 + 70.0).min(x1), top: y0 + 0.5, right: x1, bottom: y0 + 23.5 },
                    self.c_list_title(),
                    content.shadow,
                );
                // 第 1 行左：连接方式小字灰，底部与数显基线大致对齐。
                self.draw_text_brush(
                    &tile.app,
                    &self.list_app_fmt,
                    D2D_RECT_F { left: x0, top: y0 + 8.0, right: (x1 - 96.0).max(x0), bottom: y0 + 21.5 },
                    self.c_list_body(),
                    content.shadow,
                );
                // 第 2 行：设备种类抽象图 + 设备名（单行省略）。
                let title_top = y0 + 23.5;
                self.paint_device_kind_icon(&tile.kind, x0, title_top + 0.5, 15.0, self.c_list_title());
                self.draw_text_brush(
                    &tile.title,
                    &self.list_title_fmt,
                    D2D_RECT_F { left: x0 + 20.0, top: title_top, right: x1, bottom: title_top + 17.0 },
                    self.c_list_title(),
                    content.shadow,
                );
                // 第 3 行：横向电量槽（圆角轨道 + 按百分比填充；未知/无数字只画空槽）。
                // v0.26.9（待发布）：电量槽上移 2 屏幕像素（当前 1.5× 缩放 → 1.333 DIP），给框底多留空间。
                let bar_top = title_top + 17.0 + 2.5 - (2.0 / 1.5);
                let bar_h = 5.0;
                // v0.26.13（待发布）：右端固定预留闪电槽位（不充电也预留 → 所有卡片电量槽等宽）；
                // 仅充电中（tile.charging）才在该槽位画绿色闪电，颜色与充电绿条同色 #32D74B。
                let bar_right = tile_bar_right(x1);
                let track = D2D1_ROUNDED_RECT {
                    rect: D2D_RECT_F { left: x0, top: bar_top, right: bar_right, bottom: bar_top + bar_h },
                    radiusX: bar_h * 0.5,
                    radiusY: bar_h * 0.5,
                };
                unsafe {
                    self.dc.FillRoundedRectangle(&track, self.c_list_check());
                }
                if let Some(pct) = pct {
                    let full_w = bar_right - x0;
                    let fw = if pct <= 0.0 { 0.0 } else { ((full_w * pct / 100.0).max(bar_h)).min(full_w) };
                    if fw > 0.0 {
                        let fill = D2D1_ROUNDED_RECT {
                            rect: D2D_RECT_F { left: x0, top: bar_top, right: x0 + fw, bottom: bar_top + bar_h },
                            radiusX: bar_h * 0.5,
                            radiusY: bar_h * 0.5,
                        };
                        // v0.26.12：按充电/低电量档位选择电量槽填充色（绿/黄/红；一般白 95%）。
                        let fill_brush = match tile_bar_tone(tile.charging, pct) {
                            "charging" => &self.tile_bar_charging,
                            "critical" => &self.tile_bar_critical,
                            "low" => &self.tile_bar_low,
                            _ => self.c_list_title(),
                        };
                        unsafe {
                            self.dc.FillRoundedRectangle(&fill, fill_brush);
                        }
                    }
                }
                if tile.charging {
                    // v0.26.13（待发布）：充电中 → 电量槽右侧绿色闪电图标（填充多边形；仅图标本身着色）。
                    let (bx, by) = tile_bolt_pos(bar_top, bar_h, x1);
                    let s = tile_bolt_scale();
                    let m = Matrix3x2 {
                        M11: s,
                        M12: 0.0,
                        M21: 0.0,
                        M22: s,
                        M31: bx + content.offset_x,
                        M32: by,
                    };
                    unsafe {
                        self.dc.SetTransform(&m);
                        let _ = self.dc.FillGeometry(
                            &self.tile_charge_bolt,
                            &self.tile_bar_charging,
                            None::<&ID2D1Brush>,
                        );
                    }
                    // 恢复整层绘制用的面板变换（offset_x 平移）。
                    self.set_panel_transform(content.offset_x);
                }
            }
        }

        /// v0.26.6（待发布）：设备种类抽象图（14×14 DIP 网格按 `size` 缩放，单色细线/实心几何）。
        /// `mouse` / `keyboard` / `headset` / `phone`；空串与 `other` 画通用设备方块。
        fn paint_device_kind_icon(
            &self,
            kind: &str,
            x: f32,
            y: f32,
            size: f32,
            brush: &ID2D1SolidColorBrush,
        ) {
            let k = kind.trim().to_ascii_lowercase();
            let s = (size / 14.0).max(0.4);
            let p = |px: f32, py: f32| Vector2 { X: x + px * s, Y: y + py * s };
            let rect = |l: f32, t: f32, r: f32, b: f32| D2D_RECT_F {
                left: x + l * s,
                top: y + t * s,
                right: x + r * s,
                bottom: y + b * s,
            };
            unsafe {
                match k.as_str() {
                    "mouse" => {
                        let body = D2D1_ROUNDED_RECT {
                            rect: rect(3.0, 1.0, 11.0, 13.2),
                            radiusX: 4.0 * s,
                            radiusY: 4.0 * s,
                        };
                        self.dc.DrawRoundedRectangle(&body, brush, 1.35 * s, None);
                        let wheel = D2D1_ROUNDED_RECT {
                            rect: rect(6.4, 2.4, 7.6, 5.1),
                            radiusX: 0.6 * s,
                            radiusY: 0.6 * s,
                        };
                        self.dc.FillRoundedRectangle(&wheel, brush);
                        // 按键分界线：让抽象图更像鼠标
                        self.dc.DrawLine(p(3.3, 5.7), p(10.7, 5.7), brush, 1.1 * s, None);
                    }
                    "keyboard" => {
                        let body = D2D1_ROUNDED_RECT {
                            rect: rect(0.6, 3.2, 13.4, 10.8),
                            radiusX: 1.8 * s,
                            radiusY: 1.8 * s,
                        };
                        self.dc.DrawRoundedRectangle(&body, brush, 1.35 * s, None);
                        for &(cx, cy, r) in &[
                            (3.2, 5.8, 0.6), (5.5, 5.8, 0.6), (7.8, 5.8, 0.6), (10.1, 5.8, 0.6),
                            (4.2, 8.2, 0.6), (6.8, 8.2, 0.6), (9.4, 8.2, 0.6),
                        ] {
                            let dot = D2D1_ELLIPSE { point: p(cx, cy), radiusX: r * s, radiusY: r * s };
                            self.dc.FillEllipse(&dot, brush);
                        }
                    }
                    "headset" => {
                        let band = D2D1_ROUNDED_RECT {
                            rect: rect(2.4, 1.0, 11.6, 3.0), radiusX: 1.0 * s, radiusY: 1.0 * s,
                        };
                        let left = D2D1_ROUNDED_RECT {
                            rect: rect(1.0, 4.4, 4.2, 11.2), radiusX: 1.5 * s, radiusY: 1.5 * s,
                        };
                        let right = D2D1_ROUNDED_RECT {
                            rect: rect(9.8, 4.4, 13.0, 11.2), radiusX: 1.5 * s, radiusY: 1.5 * s,
                        };
                        self.dc.FillRoundedRectangle(&band, brush);
                        self.dc.FillRoundedRectangle(&left, brush);
                        self.dc.FillRoundedRectangle(&right, brush);
                        self.dc.DrawLine(p(11.2, 11.6), p(9.7, 12.9), brush, 1.15 * s, None);
                    }
                    "phone" => {
                        let body = D2D1_ROUNDED_RECT {
                            rect: rect(3.8, 0.9, 10.2, 13.1), radiusX: 1.8 * s, radiusY: 1.8 * s,
                        };
                        self.dc.DrawRoundedRectangle(&body, brush, 1.35 * s, None);
                        let ear = D2D1_ROUNDED_RECT {
                            rect: rect(6.2, 2.4, 7.8, 3.0), radiusX: 0.3 * s, radiusY: 0.3 * s,
                        };
                        let home = D2D1_ELLIPSE { point: p(7.0, 11.6), radiusX: 0.65 * s, radiusY: 0.65 * s };
                        self.dc.FillRoundedRectangle(&ear, brush);
                        self.dc.FillEllipse(&home, brush);
                    }
                    _ => {
                        let body = D2D1_ROUNDED_RECT {
                            rect: rect(2.4, 2.4, 11.6, 11.6), radiusX: 2.2 * s, radiusY: 2.2 * s,
                        };
                        self.dc.DrawRoundedRectangle(&body, brush, 1.35 * s, None);
                        let dot = D2D1_ELLIPSE { point: p(7.0, 7.0), radiusX: 1.6 * s, radiusY: 1.6 * s };
                        self.dc.FillEllipse(&dot, brush);
                    }
                }
            }
        }

      /// 插件按钮 / 链接行：primary 实心胶囊或次胶囊；`primary/detail` 为空时整行大按钮。
      fn paint_plugin_chip_row(
          &self,
          row: media_card::Rect,
          data: &media_card::ListRow<'_>,
          content: &TextContent<'_>,
          i: usize,
          is_link: bool,
      ) {
          let clickable = !data.disabled;
          let hover = clickable && content.list_hover == media_card::ListHover::Notice(i);
          self.paint_plugin_hover_row(row, hover);
          let chip = if data.chip.is_empty() {
              if is_link { "打开链接" } else { "运行" }
          } else {
              data.chip
          };
          let primary = !is_link && data.primary_style;
          let fill = if data.disabled {
              self.c_btn_fill()
          } else if primary {
              self.c_lyrics_active()
          } else if hover {
              self.c_bar_tab_selected()
          } else {
              self.c_btn_fill()
          };
            let border = if primary && !data.disabled { None } else { Some(&self.card_border) };
          let text_brush = if data.disabled {
              self.c_list_done()
          } else if primary {
              if self.dark_content() { &self.brush } else { &self.blk.primary }
          } else {
              self.c_list_title()
          };
          let full = data.primary.is_empty() && data.secondary.is_empty();
          if full {
              let pill = media_card::Rect::new(row.left + 2.0, row.top + 5.0, row.right - 2.0, row.bottom - 5.0);
              let rr = D2D1_ROUNDED_RECT {
                  rect: d2d_rect(pill),
                  radiusX: pill.height() * 0.5,
                  radiusY: pill.height() * 0.5,
              };
              unsafe {
                  let _ = self.dc.FillRoundedRectangle(&rr, fill);
                  if let Some(b) = border {
                      let _ = self.dc.DrawRoundedRectangle(&rr, b, 1.0, None);
                  }
              }
              self.draw_text_brush(chip, &self.list_add_fmt, d2d_rect(pill), text_brush, false);
              return;
          }
          // 左侧 title/detail + 右侧胶囊。
          let pw = (row.width() * 0.38).clamp(88.0, 132.0);
          let pill = media_card::Rect::new(
              (row.right - 4.0 - pw).max(row.left + 150.0),
              row.top + 6.0,
              row.right - 4.0,
              row.bottom - 6.0,
          );
          let left = media_card::Rect::new(row.left + 6.0, row.top + 3.0, pill.left - 10.0, row.bottom - 3.0);
          if !data.primary.is_empty() {
              let tr = media_card::Rect::new(left.left, left.top, left.right, left.top + 20.0);
              self.draw_text_brush(data.primary, &self.list_title_fmt, d2d_rect(tr), self.c_list_title(), content.shadow);
              if !data.secondary.is_empty() {
                  let dr = media_card::Rect::new(left.left, left.top + 19.0, left.right, left.bottom);
                  self.draw_text_brush(data.secondary, &self.list_body_fmt, d2d_rect(dr), self.c_list_body(), content.shadow);
              }
          } else if !data.secondary.is_empty() {
              self.draw_text_brush(data.secondary, &self.list_body_fmt, d2d_rect(left), self.c_list_body(), content.shadow);
          }
          let rr = D2D1_ROUNDED_RECT {
              rect: d2d_rect(pill),
              radiusX: pill.height() * 0.5,
              radiusY: pill.height() * 0.5,
          };
          unsafe {
              let _ = self.dc.FillRoundedRectangle(&rr, fill);
              if let Some(b) = border {
                  let _ = self.dc.DrawRoundedRectangle(&rr, b, 1.0, None);
              }
          }
          self.draw_text_brush(chip, &self.list_add_fmt, d2d_rect(pill), text_brush, false);
      }

      /// 插件输入框行：左侧 label + 右侧字段（当前值/占位）；点击弹出宿主输入窗。
      fn paint_plugin_input_row(
          &self,
          row: media_card::Rect,
          data: &media_card::ListRow<'_>,
          content: &TextContent<'_>,
          i: usize,
      ) {
          let hover = content.list_hover == media_card::ListHover::Notice(i);
          self.paint_plugin_hover_row(row, hover);
          let has_label = !data.primary.is_empty();
          let label_w = if has_label { (row.width() * 0.34).clamp(90.0, 190.0) } else { 0.0 };
          if has_label {
              let lr = media_card::Rect::new(row.left + 6.0, row.top, row.left + label_w, row.bottom);
              self.draw_text_brush(data.primary, &self.list_title_fmt, d2d_rect(lr), self.c_list_title(), content.shadow);
          }
          let field = if has_label {
              media_card::Rect::new(row.left + label_w + 6.0, row.top + 6.0, row.right - 4.0, row.bottom - 6.0)
          } else {
              media_card::Rect::new(row.left + 4.0, row.top + 6.0, row.right - 4.0, row.bottom - 6.0)
          };
          let rr = D2D1_ROUNDED_RECT {
              rect: d2d_rect(field),
              radiusX: 10.0,
              radiusY: 10.0,
          };
            let border = if hover { self.c_list_check() } else { &self.card_border };
          unsafe {
              let _ = self.dc.FillRoundedRectangle(&rr, self.c_btn_fill());
              let _ = self.dc.DrawRoundedRectangle(&rr, border, 1.0, None);
          }
          let (text, brush) = if data.value.is_empty() {
              (data.placeholder, self.c_list_time())
          } else {
              (data.value, self.c_list_title())
          };
          let inner = media_card::Rect::new(field.left + 12.0, field.top, field.right - 12.0, field.bottom);
          self.draw_text_brush(text, &self.list_body_fmt, d2d_rect(inner), brush, false);
      }

      /// 插件图表行：左侧标题+单位，右侧柱状/折线（含标签）；只读。
      fn paint_plugin_chart_row(
          &self,
          row: media_card::Rect,
          data: &media_card::ListRow<'_>,
          content: &TextContent<'_>,
      ) {
          let Some(chart) = data.chart else { return };
          let n = chart.values.len();
          if n == 0 {
              return;
          }
          let has_left = !data.primary.is_empty() || !chart.unit.is_empty();
          let left_w = if has_left { (row.width() * 0.24).clamp(84.0, 140.0) } else { 0.0 };
          if !data.primary.is_empty() {
              let tr = media_card::Rect::new(row.left + 6.0, row.top + 4.0, row.left + left_w - 6.0, row.top + 23.0);
              self.draw_text_brush(data.primary, &self.list_title_fmt, d2d_rect(tr), self.c_list_title(), content.shadow);
          }
          if !chart.unit.is_empty() {
              let ur = if data.primary.is_empty() {
                  media_card::Rect::new(row.left + 6.0, row.top, row.left + left_w - 6.0, row.bottom)
              } else {
                  media_card::Rect::new(row.left + 6.0, row.top + 22.0, row.left + left_w - 6.0, row.bottom - 4.0)
              };
                self.draw_text_brush(&chart.unit, &self.list_body_fmt, d2d_rect(ur), self.c_list_time(), content.shadow);
          }
          let area = media_card::Rect::new(row.left + left_w, row.top + 4.0, row.right - 4.0, row.bottom - 4.0);
          if area.width() < 24.0 {
              return;
          }
          let max_v = chart.values.iter().cloned().fold(0.0f32, f32::max);
          let denom = max_v.max(1e-6);
          let has_labels = chart.labels.iter().any(|l| !l.is_empty());
          let label_h = if has_labels { 13.0 } else { 0.0 };
          let plot_top = area.top + 2.0;
          let plot_bottom = (area.bottom - label_h - 1.0).max(plot_top + 6.0);
          let plot_h = plot_bottom - plot_top;
          let slot_w = area.width() / n as f32;
          // 图表用 95% 文字色（比纯白柔和），柱宽随槽位但限制在 8..36 DIP。
          let active = self.c_list_title();
          if chart.kind == crate::plugin::ChartKind::Line {
              let mut pts: Vec<(f32, f32)> = Vec::with_capacity(n);
              for (i, v) in chart.values.iter().enumerate() {
                  let x = area.left + slot_w * (i as f32 + 0.5);
                  let y = plot_bottom - ((*v / denom).clamp(0.0, 1.0) * plot_h);
                  pts.push((x, y));
              }
              if pts.len() >= 2 {
                  for w in pts.windows(2) {
                      unsafe {
                          let _ = self.dc.DrawLine(
                              Vector2 { X: w[0].0, Y: w[0].1 },
                              Vector2 { X: w[1].0, Y: w[1].1 },
                              active,
                              1.8,
                              None,
                          );
                      }
                  }
              }
              for (x, y) in &pts {
                  let e = D2D1_ELLIPSE { point: Vector2 { X: *x, Y: *y }, radiusX: 2.2, radiusY: 2.2 };
                  unsafe {
                      self.dc.FillEllipse(&e, active);
                  }
              }
          } else {
              let bar_w = (slot_w * 0.58).clamp(8.0, 36.0);
              for (i, v) in chart.values.iter().enumerate() {
                  let h = ((*v / denom).clamp(0.0, 1.0) * plot_h).max(0.0);
                  if h <= 0.0 {
                      continue;
                  }
                  let x = area.left + slot_w * i as f32 + (slot_w - bar_w) * 0.5;
                  let r = media_card::Rect::new(x, plot_bottom - h.max(2.0), x + bar_w, plot_bottom);
                  let rr = D2D1_ROUNDED_RECT {
                      rect: d2d_rect(r),
                      radiusX: (bar_w * 0.22).clamp(2.0, 6.0),
                      radiusY: (bar_w * 0.22).clamp(2.0, 6.0),
                  };
                  unsafe {
                      let _ = self.dc.FillRoundedRectangle(&rr, active);
                  }
              }
          }
          let ar = d2d_rect(area);
          let base = D2D_RECT_F { left: ar.left, top: plot_bottom, right: ar.right, bottom: plot_bottom + 1.0 };
          unsafe {
              self.dc.FillRectangle(&base, self.c_list_sep());
          }
          for (i, l) in chart.labels.iter().enumerate().take(n) {
              if l.is_empty() {
                  continue;
              }
              let lr = media_card::Rect::new(
                  area.left + slot_w * i as f32,
                  area.bottom - label_h,
                  area.left + slot_w * (i as f32 + 1.0),
                  area.bottom,
              );
              self.draw_text_brush(l, &self.list_add_fmt, d2d_rect(lr), self.c_list_time(), false);
          }
      }

      /// 消息行：未读圆点 + 应用名(9pt/55%) / 标题(11.5pt 粗/95%) / 正文(10pt/70%) / 时间(8pt 右对齐)。
    fn paint_notice_row(
        &self,
        row: media_card::Rect,
        data: &media_card::ListRow<'_>,
        content: &TextContent<'_>,
    ) {
        const LINE_APP: f32 = 13.0;
        const LINE_TITLE: f32 = 17.0;
        const LINE_BODY: f32 = 14.0;
        const BLOCK_H: f32 = LINE_APP + LINE_TITLE + LINE_BODY;
        let top = row.top + ((row.height() - BLOCK_H) * 0.5).max(0.0);
        // 未读圆点（消息页 done = 已读）：贴在应用名左侧。
        if !data.done {
            let dot = D2D1_ELLIPSE {
                point: Vector2 { X: row.left + 5.0, Y: top + LINE_APP * 0.5 },
                radiusX: 2.4,
                radiusY: 2.4,
            };
            unsafe { self.dc.FillEllipse(&dot, &self.accent) };
        }
        let x0 = row.left + 12.0;
        let x1 = row.right - 2.0;
        // 第 1 行：应用名（左）+ 时间（右，8pt 右对齐）。
        self.draw_text_brush(
            data.app,
            &self.list_app_fmt,
            D2D_RECT_F { left: x0, top, right: (x1 - 76.0).max(x0), bottom: top + LINE_APP },
            self.c_lyrics_dim(),
            content.shadow,
        );
        if !data.time.is_empty() {
            self.draw_text_brush(
                data.time,
                &self.lyrics_hint_fmt,
                D2D_RECT_F { left: (x1 - 110.0).max(x0), top, right: x1, bottom: top + LINE_APP },
                self.c_list_time(),
                content.shadow,
            );
        }
        // 第 2 行：标题（11.5pt 粗，95% 白）。
        let title_top = top + LINE_APP;
        self.draw_text_brush(
            data.primary,
            &self.list_title_fmt,
            D2D_RECT_F { left: x0, top: title_top, right: x1, bottom: title_top + LINE_TITLE },
            self.c_list_title(),
            content.shadow,
        );
        // 第 3 行：正文（10pt，70% 白，单行「…」截断）。
        let body_top = title_top + LINE_TITLE;
        self.draw_text_brush(
            data.secondary,
            &self.list_body_fmt,
            D2D_RECT_F { left: x0, top: body_top, right: x1, bottom: body_top + LINE_BODY },
            self.c_list_body(),
            content.shadow,
        );
    }

    /// v0.16.0：剪贴板 / 文件暂存行（无未读点）：
    /// 第 1 行 = 类型/数量小字（左）+ 相对时间（右）；第 2 行 = 文本预览 / 文件名；第 3 行 = 所在目录（文件行）。
    /// 右侧删除 ×（与待办一致：常态 45% 白，hover 85% 白）；行 hover 高亮沿用 `ListHover::Notice(i)`。
    fn paint_clip_row(
        &self,
        list: &media_card::ListLayout,
        i: usize,
        row: media_card::Rect,
        data: &media_card::ListRow<'_>,
        content: &TextContent<'_>,
    ) {
        const LINE_APP: f32 = 13.0;
        const LINE_TITLE: f32 = 17.0;
        const LINE_BODY: f32 = 14.0;
        const BLOCK_H: f32 = LINE_APP + LINE_TITLE + LINE_BODY;
        let top = row.top + ((row.height() - BLOCK_H) * 0.5).max(0.0);
        let remove = list.remove_rect(i);
        let x0 = row.left + 4.0;
        let x1 = (remove.left - 8.0).max(x0 + 40.0);
        // 第 1 行：类型/数量（左）+ 时间（右）。
        self.draw_text_brush(
            data.app,
            &self.list_app_fmt,
            D2D_RECT_F { left: x0, top, right: (x1 - 70.0).max(x0), bottom: top + LINE_APP },
            self.c_lyrics_dim(),
            content.shadow,
        );
        if !data.time.is_empty() {
            self.draw_text_brush(
                data.time,
                &self.lyrics_hint_fmt,
                D2D_RECT_F { left: (x1 - 96.0).max(x0), top, right: x1, bottom: top + LINE_APP },
                self.c_list_time(),
                content.shadow,
            );
        }
        // 第 2 行：文本预览 / 文件名（11.5pt 粗，95% 白；单行「…」截断）。
        let title_top = top + LINE_APP;
        self.draw_text_brush(
            data.primary,
            &self.list_title_fmt,
            D2D_RECT_F { left: x0, top: title_top, right: x1, bottom: title_top + LINE_TITLE },
            self.c_list_title(),
            content.shadow,
        );
        // 第 3 行：所在目录 / 文本次要信息（10pt，70% 白）。
        let body_top = title_top + LINE_TITLE;
        self.draw_text_brush(
            data.secondary,
            &self.list_body_fmt,
            D2D_RECT_F { left: x0, top: body_top, right: x1, bottom: body_top + LINE_BODY },
            self.c_list_body(),
            content.shadow,
        );
        // 删除 ×。
        let hovered = content.list_hover == media_card::ListHover::Remove(i);
        let brush = if hovered { self.c_list_remove_hover() } else { self.c_list_remove() };
        let (rx, ry) = (remove.center_x(), remove.center_y());
        let d = 4.5f32;
        unsafe {
            let _ = self.dc.DrawLine(
                Vector2 { X: rx - d, Y: ry - d },
                Vector2 { X: rx + d, Y: ry + d },
                brush,
                1.4,
                None,
            );
            let _ = self.dc.DrawLine(
                Vector2 { X: rx + d, Y: ry - d },
                Vector2 { X: rx - d, Y: ry + d },
                brush,
                1.4,
                None,
            );
        }
    }

    /// 待办行：勾选圈（完成 = accent 实心 + 白勾，文字降透明度）+ 文本 + 右侧删除 ×。
    fn paint_todo_row(
        &self,
        list: &media_card::ListLayout,
        i: usize,
        row: media_card::Rect,
        data: &media_card::ListRow<'_>,
        content: &TextContent<'_>,
    ) {
        let toggle = list.toggle_rect(i);
        let cx = toggle.center_x();
        let cy = toggle.center_y();
        let r = 8.5f32;
        let ring =
            D2D1_ELLIPSE { point: Vector2 { X: cx, Y: cy }, radiusX: r, radiusY: r };
        unsafe {
            if data.done {
                self.dc.FillEllipse(&ring, &self.accent);
                // 白勾：两段线（accent 圆内）。
                let _ = self.dc.DrawLine(
                    Vector2 { X: cx - 3.8, Y: cy + 0.2 },
                    Vector2 { X: cx - 1.0, Y: cy + 3.2 },
                    self.c_lyrics_active(),
                    1.8,
                    None,
                );
                let _ = self.dc.DrawLine(
                    Vector2 { X: cx - 1.0, Y: cy + 3.2 },
                    Vector2 { X: cx + 4.2, Y: cy - 3.0 },
                    self.c_lyrics_active(),
                    1.8,
                    None,
                );
            } else {
                self.dc.DrawEllipse(&ring, self.c_list_check(), 1.4, None);
            }
        }

        let text_left = toggle.right + 8.0;
        let text_right = (list.remove_rect(i).left - 6.0).max(text_left);
        let text_rect = D2D_RECT_F {
            left: text_left,
            top: row.top,
            right: text_right,
            bottom: row.bottom,
        };
        if data.done {
            self.draw_text_brush(data.primary, &self.list_todo_fmt, text_rect, self.c_list_done(), content.shadow);
        } else {
            self.draw_text_brush(data.primary, &self.list_todo_fmt, text_rect, self.c_primary(), content.shadow);
        }
        // 删除 ×：常态 45% 白，hover 时 85% 白（明显）。
        let remove = list.remove_rect(i);
        let hovered = content.list_hover == media_card::ListHover::Remove(i);
        let brush = if hovered { self.c_list_remove_hover() } else { self.c_list_remove() };
        let (rx, ry) = (remove.center_x(), remove.center_y());
        let d = 4.5f32;
        unsafe {
            let _ = self.dc.DrawLine(
                Vector2 { X: rx - d, Y: ry - d },
                Vector2 { X: rx + d, Y: ry + d },
                brush,
                1.4,
                None,
            );
            let _ = self.dc.DrawLine(
                Vector2 { X: rx + d, Y: ry - d },
                Vector2 { X: rx - d, Y: ry + d },
                brush,
                1.4,
                None,
            );
        }
    }

    /// 用指定画笔画一行文字（单次 +1,+1 暗阴影 + 正文）；列表页各段透明度不同，不能用共享 `brush`。
    fn draw_text_brush(
        &self,
        text: &str,
        fmt: &IDWriteTextFormat,
        rect: D2D_RECT_F,
        brush: &ID2D1SolidColorBrush,
        shadow: bool,
    ) {
        if text.is_empty() {
            return;
        }
        let utf16: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            if self.shadow_on(shadow) {
                let sr = D2D_RECT_F {
                    left: rect.left + 1.0,
                    top: rect.top + 1.0,
                    right: rect.right + 1.0,
                    bottom: rect.bottom + 1.0,
                };
                self.dc.DrawText(
                    &utf16,
                    fmt,
                    &sr,
                    &self.shadow_brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
            self.dc.DrawText(
                &utf16,
                fmt,
                &rect,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    /// 歌词框：30% 黑底 + 浅描边（white 10%），圆角 12 DIP。
    fn paint_lyrics_box_outline(&self, layout: &media_card::CardLayout) {
        let rr = D2D1_ROUNDED_RECT {
            rect: d2d_rect(layout.lyrics),
            radiusX: media_card::K_LYRICS_RADIUS,
            radiusY: media_card::K_LYRICS_RADIUS,
        };
        unsafe {
            self.dc.FillRoundedRectangle(&rr, self.c_lyrics_plate());
            self.dc.DrawRoundedRectangle(&rr, self.c_lyrics_border(), 1.0, None);
        }
    }

    /// 歌词区：当前行「暗色全文 + 亮色已唱部分」逐字擦除，其余行 55% 透明；
    /// 平滑滚动使当前行居中（`center_row` 由 main 的 120ms 缓动驱动，可为小数）。
    ///
    /// - `synced=false`（纯文本歌词）：静态显示前 N−1 行 + 右下角小字「暂无时间轴」；
    /// - 无歌词：居中「暂无歌词」。
    ///
    /// ⚠️ 整层重画与歌词块局部重绘**共用本函数**（同一 layout、同一画笔、同一 clip 顺序），
    /// 这是「局部 vs 整层 MAE=0」验收成立的前提。
    fn paint_lyrics(
        &self,
        layout: &media_card::CardLayout,
        card: &CardData<'_>,
        content: &TextContent<'_>,
    ) {
        self.paint_lyrics_box_outline(layout);
        let visible = layout.lyrics_visible.max(1);
        let line_h = layout.lyrics_line_h;
        let Some(view) = card.lyrics else {
        self.draw_text_centered(
            crate::i18n::t(crate::i18n::K_ISLAND_LYRICS_EMPTY),
            layout.lyrics,
            self.c_lyrics_dim(),
            content.shadow,
        );
            return;
        };
        if view.lines.is_empty() {
        self.draw_text_centered(
            crate::i18n::t(crate::i18n::K_ISLAND_LYRICS_EMPTY),
            layout.lyrics,
            self.c_lyrics_dim(),
            content.shadow,
        );
            return;
        }
        let inner_left = layout.lyrics.left + 10.0;
        let inner_right = layout.lyrics.right - 10.0;
        if !view.synced {
            // 纯文本：静态显示前 N 行，最后留一行给「暂无时间轴」小字（空间不够就不留）。
            // v0.5.13：无时间轴不做擦除/滚动（与 v0.5.12 逐像素一致）。
            let text_rows = if visible > 1 { visible - 1 } else { visible };
            let n = text_rows.min(view.lines.len());
            let block_h = n as f32 * line_h;
            let block_top = layout.lyrics.top + (layout.lyrics.height() - block_h).max(0.0) * 0.5;
            for row in 0..n {
                let top = block_top + row as f32 * line_h;
                let r = D2D_RECT_F {
                    left: inner_left,
                    top,
                    right: inner_right,
                    bottom: top + line_h,
                };
                let utf16: Vec<u16> = view.lines[row].text.encode_utf16().collect();
                unsafe {
                    self.dc.DrawText(
                        &utf16,
                        &self.lyrics_fmt,
                        &r,
                        self.c_lyrics_dim(),
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                }
            }
            if visible > 1 {
                let r = D2D_RECT_F {
                    left: inner_left,
                    top: layout.lyrics.bottom - 16.0,
                    right: inner_right,
                    bottom: layout.lyrics.bottom - 2.0,
                };
        let utf16: Vec<u16> = crate::i18n::t(crate::i18n::K_ISLAND_LYRICS_NO_TIMELINE)
            .encode_utf16()
            .collect();
                unsafe {
                    self.dc.DrawText(
                        &utf16,
                        &self.lyrics_hint_fmt,
                        &r,
                        self.c_lyrics_dim(),
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                }
            }
            return;
        }

        // ---- 有逐句时间轴：连续滚动 + 当前行逐字擦除 ----
        let n = view.lines.len();
        let active = view.active.min(n - 1);
        if std::env::args().any(|a| a == "--lyric-trace") {
            // 验收取证：本帧歌词几何 + 擦除进度（analyze_dumps.py 用它算亮色前缀宽度/裁图）。
            crate::logline!(
                "lyric paint pos={} active={} center={:.3} visible={} box=({:.2},{:.2},{:.2},{:.2}) wipe={:.2}",
                view.pos_ms,
                active,
                view.effective_center_row(visible),
                visible,
                layout.lyrics.left,
                layout.lyrics.top,
                layout.lyrics.right,
                layout.lyrics.bottom,
                view.active_wipe_chars()
            );
        }        // 中心行可为小数（滚动动画中间帧）；夹到「刚好看得见首/末行」的范围，防异常数据画飞。
        let center = view
            .effective_center_row(visible)
            .clamp(-(visible as f32), n as f32 + visible as f32);
        let half = (visible - 1) as f32 * 0.5;
        let first = (center - half).floor() as i64;
        let last = (center + half).ceil() as i64;
        // 歌词盒 clip：滚动动画期行会跨出盒边界，必须裁住（也不能画到 artist/进度上）。
        let clip = d2d_rect(layout.lyrics);
        let clipped = clip.bottom > clip.top && clip.right > clip.left;
        if clipped {
            unsafe {
                let _ = self
                    .dc
                    .PushAxisAlignedClip(&clip as *const D2D_RECT_F, D2D1_ANTIALIAS_MODE_ALIASED);
            }
        }
        for idx in first..=last {
            if idx < 0 || idx as usize >= n {
                continue;
            }
            let idx = idx as usize;
            let top = layout.lyrics.center_y() - line_h * 0.5 + (idx as f32 - center) * line_h;
            let r = D2D_RECT_F {
                left: inner_left,
                top,
                right: inner_right,
                bottom: top + line_h,
            };
            if idx == active {
                self.paint_lyric_line_active(&view.lines[idx], r, &view, content.shadow);
            } else {
                let utf16: Vec<u16> = view.lines[idx].text.encode_utf16().collect();
                unsafe {
                    self.dc.DrawText(
                        &utf16,
                        &self.lyrics_fmt,
                        &r,
                        self.c_lyrics_dim(),
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                        DWRITE_MEASURING_MODE_NATURAL,
                    );
                }
            }
        }
        if clipped {
            unsafe { self.dc.PopAxisAlignedClip() };
        }
    }

    /// 当前行（v0.5.13 逐字擦除）：先整行暗色（未唱部分，含一次阴影），再在
    /// `x ≤ 行左 + 已唱宽度` 的 clip 内画亮色（已唱部分）。
    ///
    /// 亮色 pass **不重复画阴影**（暗色 pass 已经画过）→ 全亮时像素 = 阴影 + 亮色，
    /// 与 v0.5.12 的「当前行 100% 白 + 加粗」逐像素一致（MAE=0 的验收前提）。
    fn paint_lyric_line_active(
        &self,
        line: &media_card::LyricRenderLine<'_>,
        r: D2D_RECT_F,
        view: &media_card::LyricsView<'_>,
        shadow: bool,
    ) {
        if line.text.is_empty() {
            return;
        }
        // 1) 暗色整行（未唱部分 = 暗色，仍用粗体：当前行保持最亮/加粗的视觉语言）。
        self.draw_text_tinted(
            line.text,
            &self.lyrics_bold_fmt,
            r,
            self.c_lyrics_dim(),
            &self.shadow_brush,
            shadow,
        );
        // 2) 亮色已唱部分（clip 到已唱像素宽度）。
        let total_chars = line.char_count();
        if total_chars == 0 {
            return;
        }
        let chars = media_card::line_wipe_chars(line, view.pos_ms);
        if chars <= 0.0 {
            return;
        }
        let utf16: Vec<u16> = line.text.encode_utf16().collect();
        let full = chars >= total_chars as f32 - 1e-4;
        if full {
            // 全亮快速路径：不裁剪（也避免 clip 边界抗锯齿差异）。
            unsafe {
                self.dc.DrawText(
                    &utf16,
                    &self.lyrics_bold_fmt,
                    &r,
                    self.c_lyrics_active(),
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
            return;
        }
        let wipe_x = self.lyric_wipe_x(
            line.text,
            r.right - r.left,
            r.bottom - r.top,
            chars,
            total_chars,
        );
        if wipe_x < 0.25 {
            return;
        }
        let clip = D2D_RECT_F {
            left: r.left,
            top: r.top - 2.0,
            right: r.left + wipe_x,
            bottom: r.bottom + 2.0,
        };
        unsafe {
            let _ = self
                .dc
                .PushAxisAlignedClip(&clip as *const D2D_RECT_F, D2D1_ANTIALIAS_MODE_ALIASED);
            self.dc.DrawText(
                &utf16,
                &self.lyrics_bold_fmt,
                &r,
                self.c_lyrics_active(),
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
            self.dc.PopAxisAlignedClip();
        }
    }

    /// 「已唱字符小数位置」→ 行内像素 x（相对行矩形左边）。
    ///
    /// 首次（换行/改字号/改框宽）用 `IDWriteTextLayout::HitTestTextPosition` 逐字测出每个字的
    /// 起点 x 与字宽（缓存），之后同一行内只做浮点插值 → 擦除逐字推进、无跳字。
    /// 测量失败时退化为「按字符比例 × 整行宽度」，永不 panic。
    fn lyric_wipe_x(&self, text: &str, width: f32, height: f32, chars: f32, total_chars: usize) -> f32 {
        let mut cache = self.lyric_measure.borrow_mut();
        let key = LyricMeasureKey {
            text: text.to_string(),
            width_bits: width.to_bits(),
            height_bits: height.to_bits(),
            format_gen: self.cache.borrow().format_gen,
        };
        if cache.key.as_ref() != Some(&key) {
            let utf16: Vec<u16> = text.encode_utf16().collect();
            let measured = unsafe {
                self.dwrite
                    .CreateTextLayout(&utf16, &self.lyrics_bold_fmt, width.max(1.0), height.max(1.0))
            };
            let mut fresh = LyricMeasureCache { key: Some(key), ..Default::default() };
            if let Ok(layout) = measured {
                let mut u16_idx = 0u32;
                let mut total_w = 0.0f32;
                for ch in text.chars() {
                    let (mut hx, mut hy) = (0.0f32, 0.0f32);
                    let mut metrics = DWRITE_HIT_TEST_METRICS::default();
                    let ok = unsafe {
                        layout.HitTestTextPosition(
                            u16_idx,
                            false.into(),
                            &mut hx,
                            &mut hy,
                            &mut metrics,
                        )
                    };
                    if ok.is_err() {
                        break;
                    }
                    fresh.char_x.push(hx);
                    fresh.char_w.push(metrics.width.max(0.0));
                    total_w = total_w.max(hx + metrics.width.max(0.0));
                    u16_idx += ch.len_utf16() as u32;
                }
                fresh.total_w = total_w;
            }
            *cache = fresh;
        }
        if total_chars == 0 {
            return 0.0;
        }
        if chars >= total_chars as f32 {
            return cache.total_w;
        }
        let i = chars.floor().max(0.0) as usize;
        let frac = (chars - i as f32).clamp(0.0, 1.0);
        match (cache.char_x.get(i), cache.char_w.get(i)) {
            (Some(&x), Some(&w)) => x + w * frac,
            _ => cache.total_w * (chars / total_chars as f32),
        }
    }

    /// 歌词局部重绘区域 → 整 device 像素向外取整（DIP 坐标）。
///
/// D2D 的 `PushAxisAlignedClip` 在 ALIASED 模式下按整像素吸附；如果 clip/填充边界落在半像素上，
/// 边界那一行会「擦掉一半、补回一半」→ 与整层重绘产生 1px 色差（A/B MAE≠0）。
/// 向外取整后边界像素被完整覆盖/完整重画，局部与整层像素一致。
fn snap_out_device(r: D2D_RECT_F, scale: f32) -> D2D_RECT_F {
    let s = if scale > 0.01 { scale } else { 1.0 };
    D2D_RECT_F {
        left: (r.left * s).floor() / s,
        top: (r.top * s).floor() / s,
        right: (r.right * s).ceil() / s,
        bottom: (r.bottom * s).ceil() / s,
    }
}

/// 在任意矩形内居中画一行文字（占位页 / Toast / 占位提示共用）。
    fn draw_text_centered(
        &self,
        text: &str,
        rect: media_card::Rect,
        brush: &ID2D1SolidColorBrush,
        shadow: bool,
    ) {
        let utf16: Vec<u16> = text.encode_utf16().collect();
        let r = d2d_rect(rect);
        unsafe {
            if self.shadow_on(shadow) {
                let sr = D2D_RECT_F {
                    left: r.left + 1.0,
                    top: r.top + 1.0,
                    right: r.right + 1.0,
                    bottom: r.bottom + 1.0,
                };
                self.dc.DrawText(
                    &utf16,
                    &self.hint_fmt,
                    &sr,
                    &self.shadow_brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
            self.dc.DrawText(
                &utf16,
                &self.hint_fmt,
                &r,
                brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    /// 卡片内 Toast（复位确认 / 已恢复默认位置 / seek 不支持提示）：深色圆角底 + 居中白字。
    fn paint_toast(&self, layout: &media_card::CardLayout, content: &TextContent<'_>) {
        let Some(toast) = content.toast else { return };
        let a = toast.alpha.clamp(0.0, 1.0);
        if a <= 0.001 {
            return;
        }
        let rr = D2D1_ROUNDED_RECT {
            rect: d2d_rect(layout.toast),
            radiusX: layout.toast.height() * 0.5,
            radiusY: layout.toast.height() * 0.5,
        };
        // v0.5.11 内容底翻转：白字模式 = 黑 55% 底 + 白 12% 边 + 白字；
        // 黑字模式 = 白 85% 底 + 黑 15% 边 + 黑字（否则黑字压黑底不可读）。
        let dark = self.dark_content();
        let (fill, border, text, shadow) = (
            self.c_toast_fill(),
            self.c_toast_border(),
            self.c_hint(),
            self.c_hint_shadow(),
        );
        unsafe {
            if dark {
                fill.SetColor(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.85 * a });
                border.SetColor(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.15 * a });
                text.SetColor(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.96 * a });
                shadow.SetColor(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.30 * a });
            } else {
                fill.SetColor(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.55 * a });
                border.SetColor(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.12 * a });
                text.SetColor(&D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 0.96 * a });
                shadow.SetColor(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.35 * a });
            }
            self.dc.FillRoundedRectangle(&rr, fill);
            self.dc.DrawRoundedRectangle(&rr, border, 1.0, None);
        }
        self.draw_text_tinted(
            toast.text,
            &self.hint_fmt,
            d2d_rect(layout.toast),
            text,
            shadow,
            content.shadow,
        );
    }

    /// v0.10.1：局部重绘单个区域的「清底 + 按整层重绘同序重建卡片底色/描边」。
    ///
    /// 顺序（与 `paint_layer` 整层重绘完全一致）：
    ///   ① `PushAxisAlignedClip(region)`（region 已 `snap_out_device` 到 device 像素）；
    ///   ② `COPY` + 透明刷把区域清成透明（= 整层 `Clear(0,0,0,0)` 的底）。**不再**用
    ///      `FillRectangle(card_fill)` 把区域矩形全刷成白罩——区域矩形（如 "both" 的
    ///      `card_partial_region`）在底角会越出卡片轮廓，旧做法会在玻璃上留 8% 白块并擦掉描边弧段；
    ///   ③ `SOURCE_OVER` 按整层同样的**水平分带**重建卡片：
    ///      - 上带（y ≤ 切点）：旧 rounded-rect 原语（上角/直边，与整层上带同像素）；
    ///      - 下带（y ≥ 切点）：新路径 `FillGeometry` / `DrawGeometry`（下角 offset 曲线；
    ///        被区域切到的描边弧段在这里补回）；
    ///   ④ dark 档补画 scrim（同一渐变；上带 rounded / 下带路径；= 整层第 2 步）。
    /// 之后由调用方画内容（进度/按钮/音量/歌词），最后 `PopAxisAlignedClip`。
    ///
    /// 因为整层的底是透明、且区域内所有图层都按同序重建，所以**任何区域形状 / 任何卡片轮廓**下
    /// 局部重绘都与整层重绘逐像素一致（MAE=0）。
    fn begin_partial_region(
        &self,
        rect: &D2D_RECT_F,
        card: media_card::Rect,
        card_r: f32,
        geom: &ID2D1Geometry,
        split_y: Option<f32>,
        scrim: bool,
    ) {
        let card_rr = D2D1_ROUNDED_RECT { rect: d2d_rect(card), radiusX: card_r, radiusY: card_r };
        unsafe {
            let _ = self.dc.PushAxisAlignedClip(rect as *const D2D_RECT_F, D2D1_ANTIALIAS_MODE_ALIASED);
            let _ = self.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_COPY);
            self.dc.FillRectangle(rect, &self.erase_brush);
            let _ = self.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
            // ---- 上带（y ≤ split_y，或退化兜底的整区域）：旧 rounded-rect 原语 ----
            let top_band: Option<D2D_RECT_F> = match split_y {
                Some(sy) => {
                    let bottom = sy.min(rect.bottom);
                    if bottom > rect.top + 0.001 {
                        Some(D2D_RECT_F {
                            left: rect.left,
                            top: rect.top,
                            right: rect.right,
                            bottom,
                        })
                    } else {
                        None
                    }
                }
                None => Some(*rect),
            };
            if let Some(clip) = top_band {
                let _ = self
                    .dc
                    .PushAxisAlignedClip(&clip as *const D2D_RECT_F, D2D1_ANTIALIAS_MODE_ALIASED);
                self.dc.FillRoundedRectangle(&card_rr, &self.card_fill);
                if scrim {
                    self.paint_card_scrim_rounded(card, card_r);
                }
                self.dc.DrawRoundedRectangle(&card_rr, &self.card_border, 1.0, None);
                self.dc.PopAxisAlignedClip();
            }
            // ---- 下带（y ≥ split_y）：新路径（下角 offset 曲线）----
            if let Some(sy) = split_y {
                let top = sy.max(rect.top);
                if rect.bottom > top + 0.001 {
                    let clip = D2D_RECT_F {
                        left: rect.left,
                        top,
                        right: rect.right,
                        bottom: rect.bottom,
                    };
                    let _ = self.dc.PushAxisAlignedClip(
                        &clip as *const D2D_RECT_F,
                        D2D1_ANTIALIAS_MODE_ALIASED,
                    );
                    self.dc.FillGeometry(geom, &self.card_fill, None::<&ID2D1Brush>);
                    if scrim {
                        self.paint_card_scrim(geom, card);
                    }
                    self.dc.DrawGeometry(geom, &self.card_border, 1.0, None);
                    self.dc.PopAxisAlignedClip();
                }
            }
        }
    }

    /// 卡片**局部**重绘：只擦/重画发生变化的那块。
    ///
    /// 支持**同帧多个独立区域**（v0.5.13 起歌词块加入）：
    /// - 进度/音量按变化字段选 `progress_region` / `volume_paint_region` / `card_partial_region`（旧行为）；
    /// - 歌词擦除/滚动变化 → `lyrics_paint_region`（歌词盒）；
    /// - 两者同时变 → 同一 `BeginDraw` 内对两个互不重叠的区域各做一次「清底→重建卡片底色/描边→重画内容」。
    ///
    /// v0.10.1 擦底：`begin_partial_region`（clip → COPY 清透明 → 卡片路径 fill → dark scrim →
    /// 卡片描边）→ 用与整层重绘**同一个** paint 函数画内容。区域越大（"both"）也安全。
    fn paint_card_partial(
        &self,
        layer: &ID2D1Bitmap1,
        width: i32,
        height: i32,
        scale: f32,
        content: &TextContent<'_>,
        prev: Option<CardPartialKey>,
    ) -> Result<&'static str, String> {
        let Some(card) = content.media() else { return Ok("none") };
        // v0.5.11：局部重绘与整层重绘用同一主题（否则局部块会变成白字/黑字混排）。
        self.theme_bar_dark.set(content.bar_dark_text);
        self.theme_content_dark.set(content.content_dark_text);
        let wd = width as f32 / scale;
        let hd = height as f32 / scale;
        // v0.5.10：布局按面板玻璃圆角做自适应（与整层重绘用同一个半径，保证局部/整层一致）。
        // v0.5.13：歌词可见行数也必须按设置夹一次（与整层重绘同一份布局，否则滚动窗口不一致）。
        let layout = media_card::cap_lyrics_visible(
            media_card::layout_tabs(
                wd,
                hd,
                scale,
                content.panel_radius_dip,
                bar_total_tabs(content),
            )
            .card,
            content.lyrics_lines as usize,
        );
        let key = card.partial_key();
        let progress_changed = prev.map_or(true, |p| {
            p.position_ms != key.position_ms
                || p.duration_ms != key.duration_ms
                || p.preview_ms != key.preview_ms
        });
        let volume_changed = prev.map_or(true, |p| {
            p.volume_q != key.volume_q
                || p.volume_available != key.volume_available
                || p.volume_muted != key.volume_muted
                || p.volume_dragging != key.volume_dragging
        });
        let lyric_synced = card.lyrics.map_or(false, |v| v.synced && !v.lines.is_empty());
        let lyric_changed = lyric_synced && prev.map_or(true, |p| p.lyric != key.lyric);
        // 进度/音量区域：沿用旧的三选一。
        let (pv_region, pv_kind): (Option<media_card::Rect>, &'static str) =
            if progress_changed && volume_changed {
                (Some(media_card::card_partial_region(&layout)), "both")
            } else if progress_changed {
                (Some(media_card::progress_region(&layout)), "progress")
            } else if volume_changed {
                (Some(media_card::volume_paint_region(&layout)), "volume")
            } else {
                (None, "")
            };
        let lyric_region =
            if lyric_changed { Some(media_card::lyrics_paint_region(&layout)) } else { None };
        // 返回区域种类给调用方写日志（验收要证明「音量拖动只擦 volume 窄区域」「歌词擦除只擦歌词盒」）。
        let region_kind: &'static str = match (pv_region.is_some(), lyric_region.is_some()) {
            (true, true) => match pv_kind {
                "both" => "both+lyrics",
                "progress" => "progress+lyrics",
                _ => "volume+lyrics",
            },
            (true, false) => pv_kind,
            (false, true) => "lyrics",
            (false, false) => return Ok("none"),
        };
        // v0.5.13：歌词局部重绘单独计数（验收「单次耗时 / 30·60fps CPU 增量」）。
        let mut lyric_partial_us = 0.0f64;
        let mut lyric_partial = false;
        // v0.10.1：局部重绘与整层重绘共用同一份内容卡轮廓/路径几何 + 同一分带线。
        let outline = media_card::card_outline(
            layout.card,
            wd,
            hd,
            content.panel_radius_dip,
            media_card::K_CARD_BOTTOM_STEPS,
        );
        let geom = self.card_geometry(&outline, content.panel_radius_dip)?;
        let card_r = media_card::card_radius_dip(content.panel_radius_dip);
        let split_y = Self::card_split_y(&outline, scale);
        unsafe {
            self.dc.SetTarget(layer);
            self.dc.SetDpi(96.0 * scale, 96.0 * scale);
            let _ = self.dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let _ = self.dc.BeginDraw();
            self.dc.SetTransform(&Matrix3x2::translation(content.offset_x, 0.0));
            let scrim = content.dark_tone;
            // ---- 区域 1：进度带 / 音量组（可选）----
            if let Some(region) = pv_region {
                // v0.10.1：clip/擦底边界一律 snap_out_device（与歌词区域同规），避免边界半像素色差。
                let rect = Self::snap_out_device(d2d_rect(region), scale);
                self.begin_partial_region(&rect, layout.card, card_r, &geom, split_y, scrim);
                if progress_changed {
                    self.paint_progress_block(&layout, card);
                }
                if volume_changed {
                    // 「两者都变」时区域包含控制行 → 按钮也被擦掉了，必须一起补画（顺序同整层重绘）。
                    if progress_changed {
                        self.paint_controls(&layout, card, content.offset_x);
                    }
                    self.paint_volume(&layout, card, content.offset_x);
                }
                self.dc.PopAxisAlignedClip();
            }
            // ---- 区域 2：歌词块（可选；与进度/音量区域不重叠）----
            if let Some(region) = lyric_region {
                let t0 = self.perf_stats.then(Instant::now);
                // v0.5.13：clip/擦底的边界必须落在整 device 像素上——否则边界那 1 行/列会出现
                // 「擦了一半、补了一半」的色差（局部 vs 整层 MAE≠0）。向外取整保证边界像素被完整覆盖。
                let rect = Self::snap_out_device(d2d_rect(region), scale);
                if std::env::args().any(|a| a == "--lyric-trace") {
                    crate::logline!(
                        "lyric partial region=({:.2},{:.2},{:.2},{:.2}) lyrics=({:.2},{:.2},{:.2},{:.2})",
                        region.left,
                        region.top,
                        region.right,
                        region.bottom,
                        layout.lyrics.left,
                        layout.lyrics.top,
                        layout.lyrics.right,
                        layout.lyrics.bottom
                    );
                }
                self.begin_partial_region(&rect, layout.card, card_r, &geom, split_y, scrim);
                self.paint_lyrics(&layout, card, content);
                self.dc.PopAxisAlignedClip();
                lyric_partial = true;
                lyric_partial_us = t0.map(|t| t.elapsed().as_secs_f64() * 1e6).unwrap_or(0.0);
            }
            let end = self.dc.EndDraw(None, None);
            self.dc.SetTarget(None::<&windows::Win32::Graphics::Direct2D::ID2D1Image>);
            end.map_err(|e| format!("D2D EndDraw(card partial): hr=0x{:08X}", e.code().0 as u32))?;
        }
        if lyric_partial {
            if let Ok(mut c) = self.cache.try_borrow_mut() {
                c.lyric_partials += 1;
                c.lyric_partials_window += 1;
                c.lyric_partial_us_sum += lyric_partial_us;
            }
        }
        Ok(region_kind)
    }


    /// v0.14.1：收起胶囊媒体态右侧的频谱（5 根圆头竖线，**右对齐**，右内边距 16 DIP；替换电量）。
    /// 高度 = min_h + (max_h-min_h)*level；level=0 仍留 2.4 DIP 小圆点（播放中静音段也可见）；
    /// 与文字同款 3×3 暗阴影（`--no-text-shadow` 时一并关掉）。
    fn paint_capsule_bars(
        &self,
        wd: f32,
        hd: f32,
        levels: &[u8; crate::spectrum::K_BARS],
        shadow: bool,
    ) {
        let n = crate::spectrum::K_BARS;
        let bar_w = 2.6f32;
        let gap = 2.1f32;
        let total = n as f32 * bar_w + (n - 1) as f32 * gap;
        let right_pad = 16.0f32;
        let x0 = wd - right_pad - total;
        let cy = hd * 0.5;
        let min_h = 2.4f32;
        let max_h = (hd * 0.40).clamp(6.0, 14.0);
        let bars: Vec<(f32, f32, f32)> = levels
            .iter()
            .enumerate()
            .map(|(i, lv)| {
                let t = (*lv as f32 / 100.0).clamp(0.0, 1.0);
                let h = min_h + (max_h - min_h) * t;
                (x0 + i as f32 * (bar_w + gap), cy - h * 0.5, h)
            })
            .collect();
        let rr = |x: f32, y: f32, h: f32| D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: x,
                top: y,
                right: x + bar_w,
                bottom: y + h,
            },
            radiusX: bar_w * 0.5,
            radiusY: bar_w * 0.5,
        };
        if self.shadow_on(shadow) {
            unsafe {
                for (x, y, h) in &bars {
                    for (dx, dy) in [
                        (-1.0f32, -1.0),
                        (0.0, -1.0),
                        (1.0, -1.0),
                        (-1.0, 0.0),
                        (0.0, 0.0),
                        (1.0, 0.0),
                        (-1.0, 1.0),
                        (0.0, 1.0),
                        (1.0, 1.0),
                    ] {
                        let s = rr(x + 1.0 + dx, y + 1.0 + dy, *h);
                        self.dc.FillRoundedRectangle(&s, &self.shadow_brush);
                    }
                }
            }
        }
        unsafe {
            for (x, y, h) in &bars {
                let r = rr(*x, *y, *h);
                self.dc.FillRoundedRectangle(&r, self.c_primary());
            }
        }
    }

    /// 把文字层（阴影 9× + 正文 + 齿轮；v0.4 起展开态可含媒体卡片）画进离屏位图。
    /// 清成透明后重画，等价于改前画在后缓冲上。
    ///
    /// 这里的内容与 task-58 之前 `draw()` 里的绘制段逐行一致（坐标/字号/阴影次数都没动），
    /// 只把 target 从「swapchain 后缓冲」换成「离屏位图」、并在 BeginDraw 后先 Clear 成透明。
    fn paint_layer(
        &self,
        layer: &ID2D1Bitmap1,
        width: i32,
        height: i32,
        scale: f32,
        content: &TextContent<'_>,
    ) -> Result<(), String> {
        // v0.5.11：本层重画使用的两区主题（黑字/白字）——所有 paint 函数按它选刷子。
        self.theme_bar_dark.set(content.bar_dark_text);
        self.theme_content_dark.set(content.content_dark_text);
        // DIP 坐标系：panel 的 CSS 尺寸 = device px / dpiScale。
        let wd = width as f32 / scale;
        let hd = height as f32 / scale;

        unsafe {
            self.dc.SetTarget(layer);
            self.dc.SetDpi(96.0 * scale, 96.0 * scale);
            let _ = self.dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let _ = self.dc.BeginDraw();
            // 底透明：阴影/文字从零开始累积（与改前直接叠加到后缓冲不同，只差 8bit 舍入）。
            let clear = D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };
            self.dc.Clear(Some(&clear as *const D2D1_COLOR_F));
            // 面板内坐标 → 窗口坐标：整体右移 offset_x（DIP）。offset_x=0 时与旧版完全一致。
            self.dc.SetTransform(&Matrix3x2::translation(content.offset_x, 0.0));
        }

        let draw_text = |text: &str, fmt: &IDWriteTextFormat, rect: D2D_RECT_F| {
            let utf16: Vec<u16> = text.encode_utf16().collect();
            unsafe {
                if self.shadow_on(content.shadow) {
                    // 阴影整体偏移 +1 CSS px（DIP +1.0，D2D DPI 已按 dpiScale 设置 →
                    // 设备像素偏移 = dpiScale × 1，随 DPI 缩放），再在 3×3 邻域做 1px 模糊。
                    for (dx, dy) in [
                        (-1.0f32, -1.0),
                        (0.0, -1.0),
                        (1.0, -1.0),
                        (-1.0, 0.0),
                        (0.0, 0.0),
                        (1.0, 0.0),
                        (-1.0, 1.0),
                        (0.0, 1.0),
                        (1.0, 1.0),
                    ] {
                        let sr = D2D_RECT_F {
                            left: rect.left + 1.0 + dx,
                            top: rect.top + 1.0 + dy,
                            right: rect.right + 1.0 + dx,
                            bottom: rect.bottom + 1.0 + dy,
                        };
                        self.dc.DrawText(
                            &utf16,
                            fmt,
                            &sr,
                            &self.shadow_brush,
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                            DWRITE_MEASURING_MODE_NATURAL,
                        );
                    }
                }
                self.dc.DrawText(
                    &utf16,
                    fmt,
                    &rect,
                    self.c_primary(),
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
        };

        if content.expanded {
            // v0.4.1 功能分区：顶部功能区（替换旧的 MLand/版本号/齿轮标题栏）+ 内容卡。
            // v0.5.10：传面板玻璃圆角 → 功能栏/底部控制行按圆角自适应内缩（与命中测试同一份布局）。
            // v0.22：动态 tab 数 = bar_tabs.len()（空切片回退 4 内置）；与 main 的 layout_tabs 同源。
            let panel = media_card::layout_tabs(
                wd,
                hd,
                scale,
                content.panel_radius_dip,
                bar_total_tabs(content),
            );
            // v0.5.9 自适应界面：歌词可见行数再按设置（`lyricsLines`）夹一次——
            // 盒几何由面板高度决定（高度已按 required 自适应），这里只决定画几行；
            // 容量比设置值大时多余空间留空（占位/列表页用不到这个字段，夹了也无副作用）。
            let card = media_card::cap_lyrics_visible(panel.card, content.lyrics_lines as usize);
            self.paint_function_bar(&panel.bar, content);
            if self.glyph_sheet {
                // v0.5.15 验收钩子：`MLAND_TEST_GLYPH_SHEET=1` → 内容区换成六字形总览
                //（不画卡片/列表，出图干净；生产默认不画）。
                self.paint_glyph_sheet(wd, hd, content.offset_x);
            } else {
                self.paint_panel_card(&card, content, wd, hd, scale)?;
                self.paint_toast(&card, content);
            }
        } else {
            // 收起态：v0.14.1 媒体播放中 → 左侧专辑封面 + 右侧频谱（替换时钟/电量）；
            // 无媒体播放 → 经典布局：左侧 HH:mm，右侧电量，垂直居中。
            let pad = 18.0f32;
            if let Some(cm) = content.capsule_media {
                // 左侧封面：圆角已烘焙进封面位图（比例同卡片封面）；无封面/位图失败 → 占位封面（圆角底+描边+音符）。
                let side = (hd - 8.0).clamp(16.0, 32.0);
                let top = (hd - side) * 0.5;
                let cover = media_card::Rect::new(10.0, top, 10.0 + side, top + side);
                match cm.cover {
                    Some(cov) => match self.ensure_cover_bitmap(cov, cm.cover_gen) {
                        Ok(bmp) => {
                            let dest = d2d_rect(cover);
                            unsafe {
                                self.dc.DrawBitmap(
                                    &bmp,
                                    Some(&dest as *const D2D_RECT_F),
                                    1.0,
                                    D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC,
                                    None,
                                    None,
                                );
                            }
                        }
                        Err(_) => self.paint_placeholder_cover(cover, content.offset_x),
                    },
                    None => self.paint_placeholder_cover(cover, content.offset_x),
                }
                // 右侧：频谱（采集就绪）或回退电量（采集未就绪/失败 → 不出现空缺）。
                if let Some(levels) = cm.bars {
                    self.paint_capsule_bars(wd, hd, &levels, content.shadow);
                } else {
                    draw_text(
                        content.battery,
                        &self.body_right_fmt,
                        D2D_RECT_F { left: wd - 200.0 - pad, top: 0.0, right: wd - pad, bottom: hd },
                    );
                }
            } else {
                draw_text(
                    content.time,
                    &self.body_fmt,
                    D2D_RECT_F { left: pad, top: 0.0, right: wd * 0.5, bottom: hd },
                );
                draw_text(
                    content.battery,
                    &self.body_right_fmt,
                    D2D_RECT_F { left: wd - 200.0 - pad, top: 0.0, right: wd - pad, bottom: hd },
                );
            }
        }

        let end = unsafe { self.dc.EndDraw(None, None) };
        unsafe {
            self.dc.SetTarget(None::<&windows::Win32::Graphics::Direct2D::ID2D1Image>);
        }
        end.map_err(|e| format!("D2D EndDraw(layer): hr=0x{:08X}", e.code().0 as u32))
    }

    /// task-58c：设置文字层的**合成偏移**（DIP）——面板矩形在窗口/stage 内的位置。
    ///
    /// 只作用于每帧 `DrawBitmap` 的世界变换：**不改位图内容、不进缓存键、不触发重画**。
    /// 静态态传 (0,0) 时与旧行为逐像素一致。动画期（stage 内面板移动）每帧调用即可让冻结的文字层
    /// 跟随面板位置。
    #[allow(dead_code)] // Phase 1（stage）接入前 main.rs 尚未调用；接线即用。
    pub fn set_composite_offset(&self, dx: f32, dy: f32) {
        self.cache.borrow_mut().composite_offset = (dx, dy);
    }

    /// v0.4 卡片验收钩子（`--test-card-progress-nudge`）：把所有层记录的「已画进度块键」改成哨兵值，
    /// 让下一次 `draw()` 即使进度值没变也走一次**局部进度重绘**——用于「局部 vs 整层」逐像素 A/B。
    pub fn test_nudge_progress(&self) {
        let mut cache = self.cache.borrow_mut();
        for slot in cache.slots.iter_mut() {
            slot.drawn_card = Some(CardPartialKey {
                position_ms: u64::MAX,
                duration_ms: 0,
                preview_ms: None,
                // 音量字段也设成「不可能出现的值」→ 强制走「进度+音量都变」的整条区域，
                // 保证 A/B 覆盖音量块的绘制路径（局部 vs 整层 MAE=0 的验收对象）。
                volume_q: u16::MAX,
                volume_available: false,
                volume_muted: true,
                volume_dragging: true,
                // 歌词键保持与当前内容一致：本钩子只强制进度/音量重画（歌词 A/B 见 test_nudge_lyrics）。
                lyric: None,
            });
        }
    }

    /// v0.5.13 歌词验收钩子（`--test-lyric-nudge`）：把「已画歌词键」改成哨兵值，
    /// 让下一次 `draw()` 在**内容没变**的情况下也走一次**歌词块局部重绘** →
    /// 与整层重绘（`--card-no-partial`）逐像素 A/B，验证局部/整层 MAE=0。
    ///
    /// 只影响歌词键：进度/音量键保持 "None" 会让它们不匹配 → 这里用哨兵 `lyric` +
    /// 把进度/音量设为「与当前不可能相同的哨兵」都可能导致多区域；所以只换 lyric 字段：
    /// 调用方需保证本次 draw 的进度/音量未变（dump 验收场景就是静止帧）。
    pub fn test_nudge_lyrics(&self) {
        let mut cache = self.cache.borrow_mut();
        for slot in cache.slots.iter_mut() {
            if let Some(prev) = slot.drawn_card.as_mut() {
                prev.lyric = Some(media_card::LyricPaintKey {
                    active: usize::MAX,
                    wipe_cq: u32::MAX,
                    scroll_cq: i32::MIN,
                    synced: true,
                });
            } else {
                // 还没有整层重画记录（首帧）→ 造一个「进度/音量与当前无关」的哨兵：
                // position/duration 用 0；音量用当前值不可知 → 用 0 会让 volume_available=false
                // 与真实值不同，从而多画一次音量区（仍 MAE=0，只是区域大一点）。
                slot.drawn_card = Some(CardPartialKey {
                    position_ms: u64::MAX,
                    duration_ms: 0,
                    preview_ms: None,
                    volume_q: 0,
                    volume_available: false,
                    volume_muted: false,
                    volume_dragging: false,
                    lyric: Some(media_card::LyricPaintKey {
                        active: usize::MAX,
                        wipe_cq: u32::MAX,
                        scroll_cq: i32::MIN,
                        synced: true,
                    }),
                });
            }
        }
    }

    /// v0.4 卡片：换歌解码完成后**提前**创建 D2D 位图（~0.3-1ms 一次性成本挪到换歌的 poll 帧，
    /// 避免卡片首次出现的 settle 帧额外变重）。失败只记日志（绘制时还会再试一次）。
    pub fn prefetch_cover(&self, cover: &CoverBitmap, gen: u32) -> Result<(), String> {
        self.ensure_cover_bitmap(cover, gen).map(|_| ())
    }

    /// 缓存有效时：把离屏文字层用**一次 D3D11 全屏 quad** 合成到后缓冲（预乘 source-over）。
    ///
    /// task-58d：替代 D2D `DrawBitmap + EndDraw`（实测每帧 ~200µs，其中 EndDraw ~190µs）。
    /// 位置/裁剪语义与旧 D2D 路径完全一致（由 [`quad_params`] 决定），point 采样 + 1:1 映射，
    /// 不引入任何重采样：
    /// - 位图尺寸 == 面板尺寸 → 整面板 1:1；
    /// - 动画冻结（尺寸不一致）→ 按锚定取交集，1:1 裁剪/居中、不缩放；
    /// - `stage_offset`（DIP）→ 只平移 dest，采样 uv 不变。
    fn composite_layer(
        &self,
        swap: &IDXGISwapChain1,
        layer: &LayerTarget,
        width: i32,
        height: i32,
        scale: f32,
          layer_px: (u32, u32),
          stage_offset: (f32, f32),
          anchor: LayerAnchor,
          // v0.20.0：当前玻璃圆角（device px）与超椭圆指数，用于把文字层裁进玻璃轮廓。
          glass_clip: (f32, f32),
          glass_rect: [f32; 4],
          perf: bool,
        timings: &mut CompositeTimings,
    ) -> Result<(), String> {
        // 1) 后缓冲 + 屏幕尺寸（stage 期窗口比面板大，NDC 必须按窗口尺寸算）
        let t_get = perf.then(Instant::now);
        let back: ID3D11Texture2D = unsafe { swap.GetBuffer(0) }
            .map_err(|e| format!("GetBuffer(0): hr=0x{:08X}", e.code().0 as u32))?;
        let mut back_desc = unsafe { std::mem::zeroed::<D3D11_TEXTURE2D_DESC>() };
        unsafe { back.GetDesc(&mut back_desc) };
        let screen_w = back_desc.Width.max(1) as f32;
        let screen_h = back_desc.Height.max(1) as f32;
        timings.getbuffer_us = t_get.map(|t| t.elapsed().as_secs_f64() * 1e6).unwrap_or(0.0);

        // 2) 后缓冲 RTV。
        //    为什么不缓存：RTV 会持有后缓冲纹理引用，跨帧缓存会让下一次 ResizeBuffers 失败
        //    （stage 进出 / 窗口缩放都会 ResizeBuffers）；每帧新建实测只有个位数 µs。
        let t_rtv = perf.then(Instant::now);
        let mut rtv: Option<ID3D11RenderTargetView> = None;
        unsafe { self.device.CreateRenderTargetView(&back, None, Some(&mut rtv)) }
            .map_err(|e| format!("CreateRenderTargetView(backbuffer): hr=0x{:08X}", e.code().0 as u32))?;
        let rtv = rtv.ok_or_else(|| "null backbuffer rtv".to_string())?;
        timings.create_target_us = t_rtv.map(|t| t.elapsed().as_secs_f64() * 1e6).unwrap_or(0.0);

        // 3) 常量缓冲 + 管线状态
        let t_bind = perf.then(Instant::now);
        let (dest_px, src_uv) = quad_params(width, height, scale, layer_px, stage_offset, anchor);
        if dest_px[2] <= 0.0 || dest_px[3] <= 0.0 {
            timings.bind_us = t_bind.map(|t| t.elapsed().as_secs_f64() * 1e6).unwrap_or(0.0);
            return Ok(());
        }
          let cb = QuadCb {
              dest_px,
              src_uv,
              screen: [screen_w, screen_h, 0.0, 0.0],
              // v0.20.1：裁剪窗口 = 当前面板（main 传入 glass_clip_rect_dip；不再从 dest/width 推断）。
              shape: glass_rect,
              shape2: [glass_clip.0, glass_clip.1, 1.0, 0.0],
          };
        let mut mapped = unsafe { std::mem::zeroed::<D3D11_MAPPED_SUBRESOURCE>() };
        unsafe {
            self.ctx
                .Map(&self.quad.cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                .map_err(|e| format!("Map(text quad cb): hr=0x{:08X}", e.code().0 as u32))?;
            std::ptr::copy_nonoverlapping(
                &cb as *const QuadCb as *const u8,
                mapped.pData as *mut u8,
                std::mem::size_of::<QuadCb>(),
            );
            self.ctx.Unmap(&self.quad.cb, 0);
        }
        let rtvs = [Some(rtv.clone())];
        let srvs = [Some(layer.srv.clone())];
        let cbs = [Some(self.quad.cb.clone())];
        let samplers = [Some(self.quad.sampler.clone())];
        let vp = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: screen_w,
            Height: screen_h,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        unsafe {
            self.ctx.OMSetRenderTargets(Some(&rtvs), None);
            self.ctx.OMSetBlendState(&self.quad.blend, None, 0xFFFF_FFFF);
            self.ctx.RSSetViewports(Some(&[vp]));
            self.ctx.RSSetState(&self.quad.raster);
            self.ctx.IASetInputLayout(None);
            self.ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            // VS 与 PS 都读 QuadCb：两个槽都要绑（只绑 PS 时 VS 读到全 0 → 退化三角形、什么都不画）。
            self.ctx.VSSetConstantBuffers(0, Some(&cbs));
            self.ctx.PSSetConstantBuffers(0, Some(&cbs));
            self.ctx.PSSetSamplers(0, Some(&samplers));
            self.ctx.PSSetShaderResources(0, Some(&srvs));
            self.ctx.VSSetShader(&self.quad.vs, None);
            self.ctx.PSSetShader(&self.quad.ps, None);
        }
        timings.bind_us = t_bind.map(|t| t.elapsed().as_secs_f64() * 1e6).unwrap_or(0.0);

        // 4) 6 顶点 = dest 矩形的两个三角形（一次 Draw 调用）
        let t_draw = perf.then(Instant::now);
        unsafe { self.ctx.Draw(6, 0) };
        timings.draw_us = t_draw.map(|t| t.elapsed().as_secs_f64() * 1e6).unwrap_or(0.0);

        // 5) 解绑：SRV 置空 + 解绑 RTV 并释放（否则后缓冲引用会阻塞下一次 ResizeBuffers）
        let t_unbind = perf.then(Instant::now);
        unsafe {
            self.ctx.PSSetShaderResources(0, Some(&[None]));
            self.ctx.OMSetRenderTargets(None, None::<&ID3D11DepthStencilView>);
        }
        drop(rtv);
        timings.unbind_us = t_unbind.map(|t| t.elapsed().as_secs_f64() * 1e6).unwrap_or(0.0);
        Ok(())
    }

    /// 在玻璃 pass 之后画文字。调用前 D3D11 的 RTV 已解绑（main 负责）。
    ///
    /// task-58：只有缓存失效（文字/尺寸/DPI/布局/字号/hover 变化）才重画离屏层；
    /// 缓存有效时本函数只做一次 `DrawBitmap` 合成。
    /// task-58b：**尺寸逐帧变化（展开/收起动画）时冻结**，不重画/不重建位图（见模块文档）。
    pub fn draw(
        &self,
        swap: &IDXGISwapChain1,
        width: i32,
        height: i32,
        content: &TextContent<'_>,
    ) -> Result<(), String> {
        if width <= 0 || height <= 0 {
            return Ok(());
        }
        let scale = if content.scale > 0.01 { content.scale } else { 1.0 };

        // ---- 1. 目标尺寸 + 缓存判定（不碰 swapchain 的绘制，先做便宜的事）----
        let mut cache = self.cache.borrow_mut();
        // 尺寸是否在逐帧变化（动画中）：与上一帧面板尺寸比较。
        let size_changed = match cache.last_size {
            Some(s) => s != (width, height),
            None => false,
        };
        cache.last_size = Some((width, height));
        // stage 活跃 = 后缓冲（stage 窗口）比面板大（task-60 Phase 1：动画期临时放大窗口）。
        let window_px = match unsafe { swap.GetDesc1() } {
            Ok(d) => (d.Width as i32, d.Height as i32),
            Err(_) => (width, height),
        };
        let stage = window_px != (width, height);
        // v0.12.1：动画态以 main 显式传入的 `anim` 为准（展开/收起）；`anim=None` 时保留旧的
        // `stage || size_changed` 回退（tuck 等未显式传动画目标的路径不回归；tuck 过渡期 main
        // 本来就不画文字层）。
        debug_assert!(
            content.anim.map_or(true, |a| a.expanded == content.expanded),
            "AnimTarget.expanded 必须与 TextContent.expanded（目标布局）一致"
        );
        let fallback_animating = stage || size_changed;
        let animating = content.anim.is_some() || fallback_animating;
        // 每段动画（展开/收起）的帧数/重画数/原因统计；动画结束的首个静态帧打 summary。
        if let Some(summary) = cache.anim_observe(animating) {
            crate::logline!("text cache anim summary {summary}");
        }
        let layout_idx = usize::from(content.expanded);
        let slot_px = cache.slots[layout_idx]
            .px
            .map(|(w, h)| (w as i32, h as i32));
        // 显式动画目标 → 目标布局稳定尺寸（首次按目标尺寸画一次，之后冻结复用）；
        // 无显式目标时走旧回退（同 task-58e）。
        let (render_w, render_h) = resolve_render_size(
            content.anim,
            fallback_animating,
            stage,
            window_px,
            (width, height),
            content.expanded,
            slot_px,
        );
        // 合成锚定：展开=左上（内容从左上揭示）；收起=居中（time/battery 在缩小面板里始终居中）；
        // 静态=左上 1:1（逐字节不变）。
        let anchor = layer_anchor(content.anim);
        let mut reason = match &cache.slots[layout_idx].key {
            None => Some("initial"),
            Some(key) => key.mismatch(render_w, render_h, scale, cache.format_gen, content),
        };
        // v0.4 卡片：缓存键命中、**只有进度块变了**（播放进度 / 拖动预览 / 提示淡入淡出）→
        // 局部重绘（默认）或整层重绘（--card-no-partial）。动画期离屏层被冻结复用，不碰它。
        let mut progress_only = false;
        if reason.is_none() {
            if let Some(card) = content.media() {
                if cache.slots[layout_idx].drawn_card != Some(card.partial_key()) {
                    if animating {
                        // 冻结帧：跳过进度更新（保证动画期零重画）。
                    } else if self.no_partial {
                        reason = Some("card_progress_full");
                    } else {
                        progress_only = true;
                    }
                }
            }
        }
        // v0.8：内容重绘独立封顶（`content_gap_us` = 1e6/min(60, 帧率上限)）——抓屏驱动的渲染帧
        // 不把歌词块重绘率抬到渲染帧率（实测 120 档时歌词重绘 108/s，白烧 ~2x CPU）。
        // 仅当本次差异**包含歌词键**、且距上次歌词重绘不足 gap 时跳过**整次部分重绘**：
        // 层内容保持上一版歌词（最多晚一帧），drawn_card 不更新 → 下一帧仍判定为脏，
        // gap 到点后一次性补齐；进度/音量都是 2Hz 级，最多晚一帧无感。
        let mut lyric_gate_skip = false;
        if progress_only && content.content_gap_us > 0.0 {
            let prev = cache.slots[layout_idx].drawn_card;
            let key = content.media().map(|c| c.partial_key());
            let lyric_changed = match (prev, key) {
                (Some(p), Some(k)) => p.lyric != k.lyric,
                _ => false,
            };
            if lyric_changed {
                if let Some(last) = cache.slots[layout_idx].last_lyric_paint {
                    if content_redraw_gated(last.elapsed().as_secs_f64() * 1e6, content.content_gap_us) {
                        lyric_gate_skip = true;
                        cache.lyric_gate_skips += 1;
                        cache.lyric_gate_skips_window += 1;
                    }
                }
            }
        }
        if lyric_gate_skip {
            // 按"缓存命中"处理：不重画、不改 drawn_card，合成照常（层里是上一版歌词）。
            progress_only = false;
        }
        // 复合耗时埋点用：脏帧的重画耗时（命中帧为 0）。
        let mut redraw_us = 0.0f64;
        if progress_only {
            let t0 = self.perf_stats.then(Instant::now);
            let d2d = match cache.slots[layout_idx].layer.as_ref() {
                Some(l) => l.d2d.clone(),
                None => return Err("text cache layer resources missing".to_string()),
            };
            // 局部重绘要按「哪个字段变了」选 clip 区域（进度带 / 音量组窄区 / 两者）。
            let prev_key = cache.slots[layout_idx].drawn_card;
            drop(cache);
            let res = self.paint_card_partial(&d2d, render_w, render_h, scale, content, prev_key);
            let partial_us = t0.map(|t| t.elapsed().as_secs_f64() * 1e6).unwrap_or(0.0);
            cache = self.cache.borrow_mut();
            match res {
                Ok(region_kind) => {
                    cache.slots[layout_idx].drawn_card = content.media().map(|c| c.partial_key());
                    // v0.8：只有真的重画了歌词块才更新时间戳（内容重绘封顶的计时基准）。
                    if region_kind.contains("lyrics") {
                        cache.slots[layout_idx].last_lyric_paint = Some(Instant::now());
                    }
                    cache.hits += 1;
                    cache.hits_window += 1;
                    cache.partials += 1;
                    cache.partials_window += 1;
                    cache.partial_us_sum += partial_us;
                    if cache.anim_active {
                        cache.anim_partials += 1;
                    }
                    // 前几次打日志（后续靠 stats 汇总，避免 2Hz 刷屏）。
                    // v0.5.1：音量拖动中每次都打（~1s 的短窗口，验收要看到「只擦窄区域」与耗时）。
                    // v0.5.13：`--lyric-trace` 时歌词局部重绘每次都打（验收延迟/耗时用）。
                    let dragging = content.media().map_or(false, |c| c.volume.dragging);
                    let lyric_trace = self.lyric_trace && region_kind.contains("lyrics");
                    if cache.partials <= 3 || dragging || lyric_trace {
                        let (pos, dur) = content.media().map(|c| c.progress()).unwrap_or((0, 0));
                        let preview = content.media().and_then(|c| c.preview_ms);
                        let vol = content.media().map(|c| c.volume).unwrap_or_default();
                        let (lpos, lact, lwipe) = content
                            .media()
                            .and_then(|c| c.lyrics)
                            .map(|v| (v.pos_ms, v.active, v.active_wipe_chars()))
                            .unwrap_or((0, 0, 0.0));
                        let n = cache.partials;
                        crate::logline!(
                            "text card partial region={} progress={}ms/{}ms preview={:?} volume={:.3} muted={} avail={} dragging={} lyric_pos={} lyric_active={} lyric_wipe={:.2} us={:.0} n={}",
                            region_kind,
                            pos,
                            dur,
                            preview,
                            vol.volume,
                            vol.muted as i32,
                            vol.available as i32,
                            vol.dragging as i32,
                            lpos,
                            lact,
                            lwipe,
                            partial_us,
                            n
                        );
                    }
                }
                Err(e) => {
                    // 局部重绘失败（D2D 混合/裁剪异常）→ 作废该层缓存键，下一帧整层重画（安全回退）。
                    cache.slots[layout_idx].key = None;
                    cache.slots[layout_idx].drawn_card = None;
                    cache.redraws += 1;
                    cache.redraws_window += 1;
                    drop(cache);
                    crate::logline!("text card partial failed -> full redraw fallback: {e}");
                    return Err(e);
                }
            }
        } else if let Some(reason) = reason {
            let t0 = self.perf_stats.then(Instant::now);
            let (rw, rh) = (render_w.max(1) as u32, render_h.max(1) as u32);
            let dpi_bits = (96.0f32 * scale).to_bits();
            let need_new = match cache.slots[layout_idx].px {
                Some((w, h)) => w != rw || h != rh || cache.slots[layout_idx].dpi_bits != dpi_bits,
                None => true,
            };
            if need_new {
                cache.slots[layout_idx].layer =
                    Some(self.create_layer_resources(render_w, render_h, scale)?);
                cache.slots[layout_idx].px = Some((rw, rh));
                cache.slots[layout_idx].dpi_bits = dpi_bits;
            }
            let d2d = match cache.slots[layout_idx].layer.as_ref() {
                Some(l) => l.d2d.clone(),
                None => return Err("text cache layer resources missing".to_string()),
            };
            drop(cache);
            // 重画 + 记录键（期间不持有 RefCell 借用，paint 里不会再碰 cache）。
            self.paint_layer(&d2d, render_w, render_h, scale, content)?;
            redraw_us = t0.map(|t| t.elapsed().as_secs_f64() * 1e6).unwrap_or(0.0);
            cache = self.cache.borrow_mut();
            cache.slots[layout_idx].key =
                Some(CacheKey::from(render_w, render_h, scale, cache.format_gen, content));
            // 整层重绘时卡片进度块也一起画好了 → 记录已画进度块键（局部重绘基准）。
            cache.slots[layout_idx].drawn_card = content.media().map(|c| c.partial_key());
            // v0.8：整层重画也包含了歌词块 → 刷新内容重绘封顶的计时基准。
            cache.slots[layout_idx].last_lyric_paint = Some(Instant::now());
            cache.redraws += 1;
            cache.redraws_window += 1;
            // v0.12.1：逐段动画汇总（只统计动画帧内的整层重画；本地层重绘不会在动画期发生）。
            cache.anim_note_redraw(reason);
            // 脏帧日志（限频：动画期间尺寸每帧变，不能每帧写盘）。
            let now = Instant::now();
            let due = now.duration_since(cache.last_redraw_log).as_millis() >= REDRAW_LOG_MIN_MS
                || reason != cache.last_redraw_reason;
            if due {
                cache.last_redraw_log = now;
                cache.last_redraw_reason = reason;
                let hits = cache.hits;
                let redraws = cache.redraws;
                crate::logline!(
                    "text cache redraw reason={} render={}x{} panel={}x{} window={}x{} scale={:.2} us={:.0} hits={} redraws={}",
                    reason,
                    render_w,
                    render_h,
                    width,
                    height,
                    window_px.0,
                    window_px.1,
                    scale,
                    redraw_us,
                    hits,
                    redraws
                );
            }
        } else {
            cache.hits += 1;
            cache.hits_window += 1;
            if animating {
                cache.frozen_window += 1;
                cache.frozen_total += 1;
                cache.anim_frozen += 1;
            }
        }
        let slot = &cache.slots[layout_idx];
        let layer_px = slot
            .px
            .unwrap_or((render_w.max(1) as u32, render_h.max(1) as u32));
        // task-58c：stage 内面板位置（DIP）。只影响合成位置，不进缓存键、不触发重画。
        let composite_offset = cache.composite_offset;
        let layer = match slot.layer.as_ref() {
            Some(l) => l.clone(),
            None => return Err("text cache layer resources missing".to_string()),
        };
        drop(cache);

        // ---- 2. 合成（缓存命中路径 = 一次 D3D11 全屏 quad；task-58d）----
          let perf = self.perf_stats;
          let t_frame = perf.then(Instant::now);
          let mut timings = CompositeTimings::default();
          // v0.20.0：当前帧玻璃圆角/指数（device px / 同源指数）→ 文字层按玻璃 squircle 轮廓裁剪。
          let glass_clip = (content.glass_radius_dip * scale, content.glass_shape_n);
          let glass_rect = [
              content.glass_clip_rect_dip[0] * scale,
              content.glass_clip_rect_dip[1] * scale,
              content.glass_clip_rect_dip[2] * scale,
              content.glass_clip_rect_dip[3] * scale,
          ];
          self.composite_layer(
            swap,
            &layer,
            width,
            height,
            scale,
            layer_px,
              composite_offset,
              anchor,
              glass_clip,
              glass_rect,
              perf,
            &mut timings,
        )?;
        drop(layer);
        let total_us = t_frame.map(|t| t.elapsed().as_secs_f64() * 1e6).unwrap_or(0.0);

        // ---- 4. 统计日志：复合分段耗时（每 60 帧一条）+ 缓存命中率（10s 一条）----
        let mut cache = self.cache.borrow_mut();
        // 动画帧 = 显式动画目标或旧回退（stage 活跃/尺寸逐帧变化）；其余算静态帧。
        let animated_frame = animating;
        if perf && animated_frame {
            cache.comp.anim.push(&timings, total_us, redraw_us, animating);
            if cache.comp.anim.frames >= COMP_LOG_EVERY_FRAMES {
                cache.comp.anim.log_and_reset("anim");
            }
        } else if perf {
            cache.comp.stat.push(&timings, total_us, redraw_us, false);
            if cache.comp.stat.frames >= COMP_LOG_EVERY_FRAMES {
                cache.comp.stat.log_and_reset("static");
            }
        }
        let now = Instant::now();
        if now.duration_since(cache.last_stats_log).as_millis() >= STATS_LOG_MIN_MS {
            let window_ms = now.duration_since(cache.last_stats_log).as_millis();
            let h = cache.hits_window;
            let r = cache.redraws_window;
            let fr = cache.frozen_window;
            let p = cache.partials_window;
            let p_avg = if p > 0 { cache.partial_us_sum / p as f64 } else { 0.0 };
            let lp = cache.lyric_partials_window;
            let lp_avg = if lp > 0 { cache.lyric_partial_us_sum / lp as f64 } else { 0.0 };
            // v0.8：被内容重绘封顶跳过的歌词重绘帧数（抓屏驱动的渲染帧不该把歌词重绘拉满）。
            let lgs = cache.lyric_gate_skips_window;
            let ratio = if h + r > 0 { h as f64 * 100.0 / (h + r) as f64 } else { 0.0 };
            crate::logline!(
                "text cache stats window_ms={} hits={} redraws={} frozen={} partials={} partial_avg_us={:.1} lyric_partials={} lyric_partial_avg_us={:.1} lyric_gated={} hit_ratio={:.1}% total_hits={} total_redraws={} total_frozen={} total_partials={} total_lyric_partials={} total_lyric_gated={}",
                window_ms,
                h,
                r,
                fr,
                p,
                p_avg,
                lp,
                lp_avg,
                lgs,
                ratio,
                cache.hits,
                cache.redraws,
                cache.frozen_total,
                cache.partials,
                cache.lyric_partials,
                cache.lyric_gate_skips
            );
            cache.hits_window = 0;
            cache.redraws_window = 0;
            cache.frozen_window = 0;
            cache.partials_window = 0;
            cache.partial_us_sum = 0.0;
            cache.lyric_partials_window = 0;
            cache.lyric_partial_us_sum = 0.0;
            cache.lyric_gate_skips_window = 0;
            cache.last_stats_log = now;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- 单测：缓存失效逻辑（不需要 GPU）

#[cfg(test)]
mod cache_tests {
    use super::*;

    /// 测试用的面板玻璃圆角（DIP）：参考展开面板 627×261 CSS → 55 × 261/250 ≈ 57.4。
    const DEFAULT_TEST_PANEL_RADIUS_DIP: f32 = 57.42;

    /// 构造一份固定的文字内容（测试里用字面量，避免依赖时钟/电量）。
    fn content<'a>(
        time: &'a str,
        battery: &'a str,
        expanded: bool,
        scale: f32,
        bar_hover: media_card::PanelHover,
    ) -> TextContent<'a> {
        TextContent {
            time,
            battery,
            expanded,
            scale,
            shadow: true,
              offset_x: 0.0,
              panel_radius_dip: DEFAULT_TEST_PANEL_RADIUS_DIP,
              glass_radius_dip: DEFAULT_TEST_PANEL_RADIUS_DIP,
              glass_shape_n: crate::params::K_SQUIRCLE,
              glass_clip_rect_dip: [0.0; 4],
              dark_tone: false,
            bar_dark_text: false,
            content_dark_text: false,
            tab: media_card::PanelTab::Media,
            tab_content: media_card::TabContent::Media(None),
            list_scroll: 0,
            list_hover: media_card::ListHover::None,
            lyrics_lines: 3,
            bar_hover,
            bar_tabs: &[],
            bar_selected: None,
            bar_sig: 0,
            bar_more_active: false,
            bar_armed: false,
            toast: None,
            // 单测默认不封顶内容重绘（与 v0.7.5 行为一致；封顶逻辑另有专门单测）。
            content_gap_us: 0.0,
            // 单测默认静态；动画路径用 `AnimTarget` 显式构造。
            anim: None,
            // v0.14.1：默认经典收起布局（媒体态键/动画冻结另有专门单测）。
            capsule_media: None,
        }
    }

      fn notice_row(title: &str) -> media_card::ListRow<'_> {
          media_card::ListRow {
              kind: media_card::ListRowKind::Notice,
              app: "微信",
              primary: title,
              secondary: "正文",
              time: "刚刚",
              done: false,
              hit: media_card::Rect::default(),
              ..Default::default()
          }
      }

    fn message_page<'a>(rows: &'a [media_card::ListRow<'a>]) -> media_card::TabContent<'a> {
        media_card::TabContent::Messages(media_card::ListPage {
            title: "消息",
            rows,
              empty_text: "暂无消息",
              add_button: None,
              add_label: "",
              title_action: None,
              title_action_label: "",
              title_action_active: false,
          })
    }

    fn none() -> media_card::PanelHover {
        media_card::PanelHover::None
    }

    fn key(c: &TextContent<'_>, w: i32, h: i32, scale: f32, gen: u32) -> CacheKey {
        CacheKey::from(w, h, scale, gen, c)
    }

    #[test]
    fn cache_key_hits_when_nothing_changes() {
        let c = content("12:34", "电源", true, 1.5, none());
        let k = key(&c, 960, 480, 1.5, 0);
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &c), None, "参数完全一致必须命中");
        // 再按一次同样的内容（新对象）也必须命中（不能因字符串指针不同而误判）。
        let c2 = content("12:34", "电源", true, 1.5, none());
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &c2), None);
    }

    #[test]
    fn cache_key_invalidates_on_time_change() {
        let a = content("12:34", "电源", true, 1.5, none());
        let k = key(&a, 960, 480, 1.5, 0);
        let b = content("12:35", "电源", true, 1.5, none());
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &b), Some("content"));
    }

    #[test]
    fn cache_key_invalidates_on_battery_change() {
        let a = content("12:34", "电源", true, 1.5, none());
        let k = key(&a, 960, 480, 1.5, 0);
        let b = content("12:34", "87%", true, 1.5, none());
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &b), Some("content"));
    }

    #[test]
    fn cache_key_invalidates_on_panel_size() {
        let a = content("12:34", "电源", true, 1.5, none());
        let k = key(&a, 960, 480, 1.5, 0);
        assert_eq!(k.mismatch(961, 480, 1.5, 0, &a), Some("panel_size"));
        assert_eq!(k.mismatch(960, 481, 1.5, 0, &a), Some("panel_size"));
        // 收起/展开切换时尺寸一定变 → 会同时报 panel_size（尺寸优先级高于 layout）。
        assert_eq!(k.mismatch(525, 53, 1.5, 0, &a), Some("panel_size"));
    }

    #[test]
    fn cache_key_invalidates_on_dpi_scale() {
        let a = content("12:34", "电源", true, 1.5, none());
        let k = key(&a, 960, 480, 1.5, 0);
        assert_eq!(k.mismatch(960, 480, 1.25, 0, &a), Some("dpi_scale"));
    }

    #[test]
    fn cache_key_invalidates_on_layout_and_hover_and_shadow_and_offset() {
        let a = content("12:34", "电源", true, 1.5, none());
        let k = key(&a, 960, 480, 1.5, 0);
        // layout（尺寸相同时才轮到 layout 报，例如动画中同一 device 尺寸下的 expanded 标志翻转）
        let mut b = content("12:34", "电源", false, 1.5, none());
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &b), Some("layout"));
        // 功能区 hover（tab / 复位 / 设置）
        b = content("12:34", "电源", true, 1.5, media_card::PanelHover::Settings);
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &b), Some("bar_hover"));
        b = content("12:34", "电源", true, 1.5, media_card::PanelHover::Tab(1));
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &b), Some("bar_hover"));
        // 复位确认态（图标高亮）
        b = content("12:34", "电源", true, 1.5, none());
        b.bar_armed = true;
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &b), Some("bar_armed"));
        // 阴影开关（--no-text-shadow）
        b = content("12:34", "电源", true, 1.5, none());
        b.shadow = false;
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &b), Some("shadow_toggle"));
        // 水平偏移（兼容参数）
        b = content("12:34", "电源", true, 1.5, none());
        b.offset_x = 8.0;
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &b), Some("offset_x"));
    }

    /// v0.22：动态顶部（顺序/标签/icon_gen/长度签名、选中下标、被隐藏页的「…」高亮）进缓存键。
    #[test]
    fn cache_key_invalidates_on_dynamic_bar_state() {
        let a = content("12:34", "电源", true, 1.5, none());
        let k = key(&a, 960, 480, 1.5, 0);
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &a), None);
        // 顺序/标签/icon_gen/长度变化 → main 的 bar_sig 变 → 整层重画。
        let mut sig = content("12:34", "电源", true, 1.5, none());
        sig.bar_sig = 0xABCD;
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &sig), Some("bar_tabs"));
        // 选中下标 None(-1) → Some(2) → bar_selected；2 → 3 也失效。
        let mut sel = content("12:34", "电源", true, 1.5, none());
        sel.bar_selected = Some(2);
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &sel), Some("bar_selected"));
        let ksel = key(&sel, 960, 480, 1.5, 0);
        let mut sel2 = content("12:34", "电源", true, 1.5, none());
        sel2.bar_selected = Some(3);
        assert_eq!(ksel.mismatch(960, 480, 1.5, 0, &sel2), Some("bar_selected"));
        // 当前页被隐藏 → 「…」高亮 → bar_more。
        let mut more = content("12:34", "电源", true, 1.5, none());
        more.bar_more_active = true;
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &more), Some("bar_more"));
        // hover=More 走既有 bar_hover 键；None 时恢复命中。
        let mut hm = content("12:34", "电源", true, 1.5, media_card::PanelHover::More);
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &hm), Some("bar_hover"));
        hm.bar_hover = media_card::PanelHover::None;
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &hm), None, "恢复后应命中");
    }

    /// v0.5.1：卡片 scrim 档位（dark/clear 强度不同）必须使缓存失效 → 整层重画。
    #[test]
    fn cache_key_invalidates_on_card_scrim_tone() {
        let a = content("12:34", "电源", true, 1.5, none());
        let k = key(&a, 960, 480, 1.5, 0);
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &a), None);
        let mut b = content("12:34", "电源", true, 1.5, none());
        b.dark_tone = true;
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &b), Some("card_scrim_tone"));
        // 反向：dark 键对 clear 内容同样失效。
        let kd = key(&b, 960, 480, 1.5, 0);
        assert_eq!(kd.mismatch(960, 480, 1.5, 0, &a), Some("card_scrim_tone"));
    }

    #[test]
    fn cache_key_invalidates_on_tab_and_toast() {
        let a = content("12:34", "电源", true, 1.5, none());
        let k = key(&a, 960, 480, 1.5, 0);
        // 切 tab → 整层重画（页面内容完全不同）。
        let rows_a = [notice_row("标题 A")];
        let mut b = content("12:34", "电源", true, 1.5, none());
        b.tab = media_card::PanelTab::Messages;
        b.tab_content = message_page(&rows_a);
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &b), Some("tab"));
        // 列表数据变化 → 重画。
        let k2 = key(&b, 960, 480, 1.5, 0);
        let rows_b = [notice_row("标题 B")];
        let mut b2 = content("12:34", "电源", true, 1.5, none());
        b2.tab = media_card::PanelTab::Messages;
        b2.tab_content = message_page(&rows_b);
        assert_eq!(k2.mismatch(960, 480, 1.5, 0, &b2), Some("list"));
        // 滚动偏移 / 删除 × hover 变化 → 重画（可见窗口或高亮变化）。
        let k_msg = key(&b, 960, 480, 1.5, 0);
        let mut b3 = content("12:34", "电源", true, 1.5, none());
        b3.tab = media_card::PanelTab::Messages;
        b3.tab_content = message_page(&rows_a);
        b3.list_scroll = 1;
        assert_eq!(k_msg.mismatch(960, 480, 1.5, 0, &b3), Some("list"), "滚动偏移必须进缓存键");
        let mut b4 = content("12:34", "电源", true, 1.5, none());
        b4.tab = media_card::PanelTab::Messages;
        b4.tab_content = message_page(&rows_a);
        b4.list_hover = media_card::ListHover::Remove(1);
        assert_eq!(k_msg.mismatch(960, 480, 1.5, 0, &b4), Some("list"), "hover 必须进缓存键");
        // 同样的列表内容（新对象）→ 命中。
        let rows_same = [notice_row("标题 A")];
        let mut b5 = content("12:34", "电源", true, 1.5, none());
        b5.tab = media_card::PanelTab::Messages;
        b5.tab_content = message_page(&rows_same);
        let k5 = key(&b5, 960, 480, 1.5, 0);
        assert_eq!(k5.mismatch(960, 480, 1.5, 0, &b5), None, "相同列表内容必须命中");
        // Toast 文案 / 淡入淡出 α 变化 → 重画；同 α 同文案 → 命中。
        let mut t = content("12:34", "电源", true, 1.5, none());
        t.toast = Some(media_card::ToastView { text: "再点一次确认", alpha: 1.0 });
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &t), Some("toast"));
        let kt = key(&t, 960, 480, 1.5, 0);
        assert_eq!(kt.mismatch(960, 480, 1.5, 0, &t), None, "同一 Toast 不得重复重画");
        let mut t2 = content("12:34", "电源", true, 1.5, none());
        t2.toast = Some(media_card::ToastView { text: "再点一次确认", alpha: 0.5 });
        assert_eq!(kt.mismatch(960, 480, 1.5, 0, &t2), Some("toast"), "α 变化必须重画");
        let mut t3 = content("12:34", "电源", true, 1.5, none());
        t3.toast = Some(media_card::ToastView { text: "已恢复默认位置", alpha: 1.0 });
        assert_eq!(kt.mismatch(960, 480, 1.5, 0, &t3), Some("toast"), "文案变化必须重画");
    }

    #[test]
    fn cache_key_invalidates_on_font_scale_generation() {
        let a = content("12:34", "电源", true, 1.5, none());
        let k = key(&a, 960, 480, 1.5, 0);
        assert_eq!(k.mismatch(960, 480, 1.5, 1, &a), Some("font_scale"));
        // 同一字号重复 set_font_scale 不会涨 generation（set_font_scale 里的 1e-3 提前返回保证）。
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &a), None);
    }

    #[test]
    fn cache_key_mismatch_priority() {
        // 多个变化同时发生 → 报优先级最高的（字号 > DPI > 尺寸 > ...）。
        let a = content("12:34", "电源", true, 1.5, none());
        let k = key(&a, 960, 480, 1.5, 0);
        let b = content("12:35", "87%", false, 2.0, media_card::PanelHover::Settings);
        assert_eq!(k.mismatch(961, 481, 2.0, 3, &b), Some("font_scale"));
        assert_eq!(k.mismatch(961, 481, 2.0, 0, &b), Some("dpi_scale"));
        assert_eq!(k.mismatch(961, 481, 1.5, 0, &b), Some("panel_size"));
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &b), Some("layout"));
    }

    // ---------------- v0.4.1 卡片：缓存键（进度不进键，静态内容进键） ----------------

    fn test_cover() -> CoverBitmap {
        CoverBitmap { width: 2, height: 2, bgra: vec![0u8; 16] }
    }

    fn card<'a>(
        cover: Option<&'a CoverBitmap>,
        title: &'a str,
        artist: &'a str,
        playing: bool,
        position_ms: u64,
        duration_ms: u64,
        cover_gen: u32,
    ) -> CardData<'a> {
        CardData {
            title,
            artist,
            playing,
            position_ms,
            duration_ms,
            cover,
            cover_gen,
            preview_ms: None,
            lyrics: None,
            volume: media_card::VolumeView::default(),
        }
    }

    /// 带卡片内容的 TextContent（返回 (content, card) 让 card 活到断言结束）。
    fn with_card<'a>(base: &'a TextContent<'a>, card_data: &'a CardData<'a>) -> TextContent<'a> {
        TextContent {
            time: base.time,
            battery: base.battery,
            expanded: true,
            scale: base.scale,
            shadow: base.shadow,
              offset_x: base.offset_x,
              panel_radius_dip: base.panel_radius_dip,
              glass_radius_dip: base.glass_radius_dip,
              glass_shape_n: base.glass_shape_n,
              glass_clip_rect_dip: base.glass_clip_rect_dip,
              dark_tone: base.dark_tone,
            bar_dark_text: base.bar_dark_text,
            content_dark_text: base.content_dark_text,
            tab: media_card::PanelTab::Media,
            tab_content: media_card::TabContent::Media(Some(card_data)),
            list_scroll: base.list_scroll,
            list_hover: base.list_hover,
            lyrics_lines: base.lyrics_lines,
            bar_hover: base.bar_hover,
            bar_tabs: base.bar_tabs,
            bar_selected: base.bar_selected,
            bar_sig: base.bar_sig,
            bar_more_active: base.bar_more_active,
            bar_armed: base.bar_armed,
            toast: base.toast,
            content_gap_us: base.content_gap_us,
            anim: base.anim,
            capsule_media: None,
        }
    }

    /// v0.5.11：两区内容主题（黑字/白字）变化必须让文字层重画一次。
    #[test]
    fn cache_key_invalidates_on_content_theme() {
        let a = content("12:34", "电源", true, 1.5, none());
        let k = key(&a, 960, 480, 1.5, 0);
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &a), None);
        // 顶栏区黑字 → theme_bar
        let mut b = content("12:34", "电源", true, 1.5, none());
        b.bar_dark_text = true;
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &b), Some("theme_bar"));
        // 内容区黑字 → theme_content
        let mut c = content("12:34", "电源", true, 1.5, none());
        c.content_dark_text = true;
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &c), Some("theme_content"));
        // 反向：任意一侧差异都能检出。
        let kb = key(&b, 960, 480, 1.5, 0);
        assert_eq!(kb.mismatch(960, 480, 1.5, 0, &a), Some("theme_bar"));
        let kc = key(&c, 960, 480, 1.5, 0);
        assert_eq!(kc.mismatch(960, 480, 1.5, 0, &a), Some("theme_content"));
    }

    #[test]
    fn card_key_none_equals_placeholder_page() {
        // 无媒体：媒体 tab 走占位页（card=None），同一组参数必须命中（无谓的重画要避免）。
        let c = content("12:34", "电源", true, 1.0, none());
        let k = key(&c, 640, 320, 1.0, 0);
        assert_eq!(k.mismatch(640, 320, 1.0, 0, &c), None);
        assert!(k.card.is_none(), "无媒体时卡片键必须是 None");
    }

    #[test]
    fn card_key_ignores_progress_only() {
        let base = content("12:34", "电源", true, 1.0, none());
        let cover = test_cover();
        let c1 = card(Some(&cover), "歌名", "艺术家", true, 1_000, 180_000, 7);
        let c2 = card(Some(&cover), "歌名", "艺术家", true, 2_500, 180_000, 7);
        let a = with_card(&base, &c1);
        let b = with_card(&base, &c2);
        let k = key(&a, 640, 320, 1.0, 0);
        assert_eq!(
            k.mismatch(640, 320, 1.0, 0, &b),
            None,
            "只有播放进度变化时不得整层重画（由 2Hz 局部重绘处理）"
        );
    }

    #[test]
    fn card_key_invalidates_on_static_changes() {
        let base = content("12:34", "电源", true, 1.0, none());
        let cover = test_cover();
        let orig = card(Some(&cover), "歌名", "艺术家", true, 1_000, 180_000, 7);
        let a = with_card(&base, &orig);
        let k = key(&a, 640, 320, 1.0, 0);
        let cases: Vec<CardData<'_>> = vec![
            card(Some(&cover), "歌名2", "艺术家", true, 1_000, 180_000, 7), // 换标题
            card(Some(&cover), "歌名", "艺术家2", true, 1_000, 180_000, 7), // 换艺术家
            card(Some(&cover), "歌名", "艺术家", false, 1_000, 180_000, 7), // 状态切播放/暂停（图标）
            card(Some(&cover), "歌名", "艺术家", true, 1_000, 200_000, 7), // 时长变
            card(None, "歌名", "艺术家", true, 1_000, 180_000, 7),          // 有封面→占位
            card(Some(&cover), "歌名", "艺术家", true, 1_000, 180_000, 8), // 换封面（代数）
        ];
        for c in &cases {
            let b = with_card(&base, c);
            assert_eq!(k.mismatch(640, 320, 1.0, 0, &b), Some("card"), "静态变化必须整层重画: {c:?}");
        }
    }

    #[test]
    fn card_key_invalidates_on_lyrics_data_but_not_on_active_line() {
        // v0.5.13：**当前行/擦除/滚动**走歌词块局部重绘（`CardPartialKey.lyric`），
        // 只有「歌词数据本体」变化（行文本/时间/有无时间轴/有无词级数据）才整层重画。
        let lines = vec![
            crate::media_card::LyricRenderLine {
                start_ms: 0,
                end_ms: 4_000,
                text: "第一行",
                words: &[],
            },
            crate::media_card::LyricRenderLine {
                start_ms: 4_000,
                end_ms: 8_000,
                text: "第二行",
                words: &[],
            },
            crate::media_card::LyricRenderLine {
                start_ms: 8_000,
                end_ms: 12_000,
                text: "第三行",
                words: &[],
            },
        ];
        let mk = |active: usize, synced: bool, pos: u64, center: f32| media_card::LyricsView {
            lines: &lines,
            active,
            synced,
            pos_ms: pos,
            center_row: center,
        };
        let mut c0 = card(None, "歌名", "艺术家", true, 4_200, 180_000, 1);
        c0.lyrics = Some(mk(1, true, 4_200, 1.0));
        let base = content("12:34", "电源", true, 1.0, none());
        let a = with_card(&base, &c0);
        let k = key(&a, 640, 320, 1.0, 0);
        // 同一歌词同一行 → 命中。
        let mut same = card(None, "歌名", "艺术家", true, 4_400, 180_000, 1);
        same.lyrics = Some(mk(1, true, 4_400, 1.0));
        assert_eq!(k.mismatch(640, 320, 1.0, 0, &with_card(&base, &same)), None);
        // 当前行变化（换行）→ **不再整层重画**（走歌词局部），但局部键必须变。
        let mut next = card(None, "歌名", "艺术家", true, 8_200, 180_000, 1);
        next.lyrics = Some(mk(2, true, 8_200, 2.0));
        assert_eq!(
            k.mismatch(640, 320, 1.0, 0, &with_card(&base, &next)),
            None,
            "换行走歌词块局部重绘，不得整层重画"
        );
        assert_ne!(c0.partial_key(), next.partial_key(), "换行必须让局部键变化");
        // 逐字擦除推进 → 局部键变（同上）。
        let mut wipe = card(None, "歌名", "艺术家", true, 4_400, 180_000, 1);
        wipe.lyrics = Some(mk(1, true, 5_200, 1.0));
        assert_eq!(k.mismatch(640, 320, 1.0, 0, &with_card(&base, &wipe)), None);
        assert_ne!(c0.partial_key(), wipe.partial_key(), "擦除推进必须让局部键变化");
        // synced 变化 → 整层重画（静态/滚动是两种完全不同的画法）。
        let mut plain = card(None, "歌名", "艺术家", true, 4_200, 180_000, 1);
        plain.lyrics = Some(mk(1, false, 4_200, 1.0));
        assert_eq!(k.mismatch(640, 320, 1.0, 0, &with_card(&base, &plain)), Some("card"));
        // 歌词出现/消失 → 重画。
        let no_lyrics = card(None, "歌名", "艺术家", true, 4_200, 180_000, 1);
        assert_eq!(k.mismatch(640, 320, 1.0, 0, &with_card(&base, &no_lyrics)), Some("card"));
        // 行文本变了 → 重画。
        let changed_lines = vec![crate::media_card::LyricRenderLine {
            start_ms: 0,
            end_ms: 4_000,
            text: "改了",
            words: &[],
        }];
        let mut changed = card(None, "歌名", "艺术家", true, 4_200, 180_000, 1);
        changed.lyrics = Some(media_card::LyricsView {
            lines: &changed_lines,
            active: 0,
            synced: true,
            pos_ms: 0,
            center_row: 0.0,
        });
        assert_eq!(k.mismatch(640, 320, 1.0, 0, &with_card(&base, &changed)), Some("card"));
    }

    #[test]
    fn lyric_paint_key_quantizes_wipe_and_scroll() {
        let words = [
            crate::media_card::LyricRenderWord { start_ms: 0, end_ms: 1_000, text: "一二三四" },
        ];
        let lines = vec![crate::media_card::LyricRenderLine {
            start_ms: 0,
            end_ms: 1_000,
            text: "一二三四",
            words: &words,
        }];
        let mk = |pos: u64, center: f32| {
            let mut c = card(None, "歌名", "艺术家", true, 0, 180_000, 1);
            c.lyrics = Some(media_card::LyricsView {
                lines: &lines,
                active: 0,
                synced: true,
                pos_ms: pos,
                center_row: center,
            });
            c
        };
        let a = mk(100, 1.0);
        let b = mk(500, 1.0);
        assert_ne!(a.partial_key(), b.partial_key(), "擦除进度变化 → 局部键变化");
        // 量化：0.01 字符以内的抖动不触发重绘（1 字符=1000ms → 1ms 远小于 0.01 字符）。
        assert_eq!(mk(500, 1.0).partial_key(), mk(501, 1.0).partial_key(), "1ms 抖动不重绘");
        // 滚动：中心行 0.01 行以内不重绘。
        assert_ne!(mk(500, 1.0).partial_key(), mk(500, 2.0).partial_key());
        assert_eq!(mk(500, 1.0001).partial_key(), mk(500, 1.0).partial_key(), "0.0001 行不重绘");
        // 无 synced 歌词 → lyric 键为 None（不吃歌词局部重绘）。
        let mut plain = card(None, "歌名", "艺术家", true, 0, 180_000, 1);
        plain.lyrics = Some(media_card::LyricsView {
            lines: &lines,
            active: 0,
            synced: false,
            pos_ms: 500,
            center_row: 0.0,
        });
        assert_eq!(plain.partial_key().lyric, None);
        // 无歌词 → None。
        assert_eq!(card(None, "歌名", "艺术家", true, 0, 180_000, 1).partial_key().lyric, None);
    }

    #[test]
    fn card_key_invalidates_on_panel_radius() {
        // 卡片圆角由面板玻璃圆角推导（同心圆角）→ 展开态圆角变了必须整层重画，
        // 否则 D2D 白罩/描边与 D3D 磨砂背板的圆角会错开。
        let cover = test_cover();
        let cd = card(Some(&cover), "歌名", "艺术家", true, 1_000, 180_000, 7);
        let base = content("12:34", "电源", true, 1.0, none());
        let a = with_card(&base, &cd);
        let k = key(&a, 640, 320, 1.0, 0);
        let mut wider_base = content("12:34", "电源", true, 1.0, none());
        wider_base.panel_radius_dip = DEFAULT_TEST_PANEL_RADIUS_DIP + 5.0;
        let wider = with_card(&wider_base, &cd);
        assert_eq!(k.mismatch(640, 320, 1.0, 0, &wider), Some("panel_radius"));
        // 小于 0.01 DIP 的末位抖动不算变化（spring 插值的浮点噪声不该触发重画）。
        let mut same_base = content("12:34", "电源", true, 1.0, none());
        same_base.panel_radius_dip = DEFAULT_TEST_PANEL_RADIUS_DIP + 0.004;
        let same = with_card(&same_base, &cd);
        assert_eq!(k.mismatch(640, 320, 1.0, 0, &same), None);
        // **收起态圆角不进键**：展开/收起动画期圆角逐帧插值，否则文字层每帧重画。
        let collapsed = content("12:34", "电源", false, 1.0, none());
        let k_nocard = key(&collapsed, 640, 320, 1.0, 0);
        let mut anim_radius = content("12:34", "电源", false, 1.0, none());
        anim_radius.panel_radius_dip = 20.0;
        assert_eq!(k_nocard.mismatch(640, 320, 1.0, 0, &anim_radius), None);
    }

    #[test]
    fn card_key_appears_and_disappears() {
        let base = content("12:34", "电源", true, 1.0, none());
        let cover = test_cover();
        let c = card(Some(&cover), "歌名", "艺术家", true, 0, 180_000, 7);
        let placeholder = key(&base, 640, 320, 1.0, 0);
        let with = with_card(&base, &c);
        // 占位页 → 有媒体卡片必须重画（展开动画结束后第一帧卡片出现）。
        assert_eq!(placeholder.mismatch(640, 320, 1.0, 0, &with), Some("card"));
        // 卡片 → 占位页也必须重画（会话消失）。
        let k = key(&with, 640, 320, 1.0, 0);
        assert_eq!(k.mismatch(640, 320, 1.0, 0, &base), Some("card"));
    }

    #[test]
    fn card_progress_tuple_is_what_partial_path_uses() {
        let cover = test_cover();
        let c = card(Some(&cover), "歌名", "艺术家", true, 42_000, 180_000, 1);
        assert_eq!(c.progress(), (42_000, 180_000));
        // 常态：局部键 = 真实进度，不含预览。
        let k = c.partial_key();
        assert_eq!((k.position_ms, k.duration_ms), (42_000, 180_000));
        assert_eq!(k.preview_ms, None);
    }

    #[test]
    fn partial_key_tracks_preview_only() {
        let cover = test_cover();
        let base = card(Some(&cover), "歌名", "艺术家", true, 42_000, 180_000, 1);
        // 拖动预览：只改 preview → 局部键必须变（但静态缓存键不变 → 只走局部重绘）。
        let mut drag = card(Some(&cover), "歌名", "艺术家", true, 42_000, 180_000, 1);
        drag.preview_ms = Some(120_000);
        assert_ne!(base.partial_key(), drag.partial_key());
        assert_eq!(drag.display_position_ms(), 120_000, "拖动中画预览值");
        assert_eq!(base.display_position_ms(), 42_000);
        // 同一预览值重复帧 → 键相同（不刷帧）。
        let mut drag2 = card(Some(&cover), "歌名", "艺术家", true, 42_000, 180_000, 1);
        drag2.preview_ms = Some(120_000);
        assert_eq!(drag2.partial_key(), drag.partial_key());
    }

    #[test]
    fn card_key_ignores_preview() {
        // 拖动预览**不得**进整层缓存键：否则拖动期间每帧整层重画（2.5ms/帧）。
        let cover = test_cover();
        let base = content("12:34", "电源", true, 1.0, none());
        let c0 = card(Some(&cover), "歌名", "艺术家", true, 42_000, 180_000, 1);
        let k = key(&with_card(&base, &c0), 640, 320, 1.0, 0);
        let mut c1 = card(Some(&cover), "歌名", "艺术家", true, 42_000, 180_000, 1);
        c1.preview_ms = Some(120_000);
        let with = with_card(&base, &c1);
        assert_eq!(k.mismatch(640, 320, 1.0, 0, &with), None, "拖动只走局部重绘，不整层重画");
    }

    // ---------------- task-58e / v0.12.1：动画期零重画（显式动画目标 + 目标尺寸选择）----------------

    fn target(expanded: bool, px: (i32, i32)) -> Option<AnimTarget> {
        Some(AnimTarget { expanded, px })
    }

    #[test]
    fn render_size_static_uses_panel() {
        // 静态：目标=当前面板尺寸（无论槽里是什么）。
        assert_eq!(
            resolve_render_size(None, false, false, (780, 250), (780, 250), false, Some((511, 58))),
            (780, 250)
        );
        assert_eq!(
            resolve_render_size(None, false, false, (960, 480), (960, 480), true, None),
            (960, 480)
        );
    }

    #[test]
    fn render_size_explicit_collapse_first_frame_uses_capsule_target() {
        // **v0.12.0 空玻璃帧根因回归**：收起首帧窗口==面板（960×480）且尺寸未变，旧逻辑
        // `stage || size_changed` 误判成静态 → 把收起布局画成 960×480 并污染收起槽。
        // 现在显式目标直接给出胶囊尺寸 510×57：首帧就按目标槽渲染/复用，绝不画 960×480。
        assert_eq!(
            resolve_render_size(
                target(false, (510, 57)),
                false, // 无旧回退
                false, // stage=false（窗口==面板）
                (960, 480),
                (960, 480),
                false,
                None, // 首次收起、槽为空
            ),
            (510, 57)
        );
        // 槽被历史脏数据污染成 960×480 时，显式目标仍压回 510×57（随后缓存键 panel_size 失配 → 重画）。
        assert_eq!(
            resolve_render_size(
                target(false, (510, 57)),
                false,
                true,
                (960, 480),
                (700, 300),
                false,
                Some((960, 480)),
            ),
            (510, 57)
        );
        // 被污染的收起槽（键 960×480）在目标 510×57 下必须报 panel_size → 按 510×57 重画一次。
        let collapsed = content("12:34", "电源", false, 1.5, none());
        let polluted = key(&collapsed, 960, 480, 1.5, 0);
        assert_eq!(polluted.mismatch(510, 57, 1.5, 0, &collapsed), Some("panel_size"));
    }

    #[test]
    fn render_size_explicit_expand_first_frame_uses_target_size() {
        // 首次展开（槽为空）：显式目标 = 展开目标尺寸（= stage 窗口），首帧就按目标渲染带卡片的层。
        assert_eq!(
            resolve_render_size(
                target(true, (960, 480)),
                false,
                true,
                (960, 480),
                (511, 58),
                true,
                None,
            ),
            (960, 480)
        );
        // 后续帧即使面板仍在变，渲染尺寸恒为 960×480 → 缓存命中冻结。
        for (w, h) in [(520, 66), (700, 300), (960, 480)] {
            assert_eq!(
                resolve_render_size(
                    target(true, (960, 480)),
                    false,
                    true,
                    (960, 480),
                    (w, h),
                    true,
                    Some((960, 480)),
                ),
                (960, 480)
            );
        }
    }

    #[test]
    fn render_size_fallback_without_anim_target_keeps_old_behavior() {
        // `anim=None`（tuck 等路径）：保留旧回退——复用目标布局上次稳定尺寸。
        assert_eq!(
            resolve_render_size(None, true, true, (966, 485), (700, 300), true, Some((966, 485))),
            (966, 485)
        );
        // 首次展开：stage 窗口 = 展开态最大尺寸 → 按窗口尺寸。
        assert_eq!(
            resolve_render_size(None, true, true, (966, 485), (511, 58), true, None),
            (966, 485)
        );
        // 未知目标（首次收起且未传 anim）→ 退回当前面板尺寸（旧行为，动画结束再修正）。
        assert_eq!(
            resolve_render_size(None, true, true, (966, 485), (700, 300), false, None),
            (700, 300)
        );
        // 静态但 fallback_animating=false：直接用面板尺寸。
        assert_eq!(
            resolve_render_size(None, false, false, (700, 300), (700, 300), true, Some((960, 480))),
            (700, 300)
        );
    }

    // ---------------- task-58c/58d + v0.12.1：合成参数与锚定（纯计算，不需要 GPU）----------------

    #[test]
      fn layer_anchor_expand_and_collapse_center_static_top_left() {
          // v0.20.0：静态 1:1；展开/收起动画都居中 → 展开时内容从中心向四面揭示，不再左上锚定。
          assert_eq!(layer_anchor(None), LayerAnchor::TopLeft);
          assert_eq!(layer_anchor(target(true, (960, 480))), LayerAnchor::Center);
          // 收起动画：居中（time/battery 在缩小面板里始终居中可见）。
          assert_eq!(layer_anchor(target(false, (510, 57))), LayerAnchor::Center);
    }

    #[test]
    fn quad_params_identity_when_offset_zero() {
        // 静态路径（stage offset=0）：整面板 1:1、uv 覆盖整张纹理 → 与旧 D2D 路径同语义。
        let (dest, uv) = quad_params(960, 480, 1.5, (960, 480), (0.0, 0.0), LayerAnchor::TopLeft);
        assert_eq!(dest, [0.0, 0.0, 960.0, 480.0]);
        assert_eq!(uv, [0.0, 0.0, 1.0, 1.0]);
    }

    #[test]
    fn quad_params_translates_dest_only() {
        // stage offset（DIP）只平移 dest（×scale 转 device px），采样 uv 不变 → 位图内容不变。
        let (dest, uv) = quad_params(960, 480, 1.5, (960, 480), (8.0, -2.0), LayerAnchor::TopLeft);
        assert_eq!(dest, [12.0, -3.0, 960.0, 480.0]);
        assert_eq!(uv, [0.0, 0.0, 1.0, 1.0], "offset 不得改变采样区域");
        // 不同 offset 之间：uv 完全一致，只有 dest 平移。
        let (dest2, uv2) = quad_params(960, 480, 1.5, (960, 480), (0.0, 0.0), LayerAnchor::TopLeft);
        assert_eq!(uv, uv2);
        assert_eq!((dest2[2], dest2[3]), (dest[2], dest[3]));
    }

    #[test]
    fn quad_params_top_left_clamps_to_intersection_of_layer_and_panel() {
        // 动画冻结（左上锚定）：位图尺寸 ≠ 面板尺寸 → dest/uv 都只取交集像素（1:1 裁剪、不缩放）。
        // 位图 786×253、面板 780×250 → dest=780×250，uv = (780/786, 250/253)。
        let (dest, uv) = quad_params(780, 250, 1.0, (786, 253), (0.0, 0.0), LayerAnchor::TopLeft);
        assert_eq!(dest, [0.0, 0.0, 780.0, 250.0]);
        assert!((uv[2] - 780.0 / 786.0).abs() < 1e-6);
        assert!((uv[3] - 250.0 / 253.0).abs() < 1e-6);
        // offset 只平移 dest。
        let (dest_off, uv_off) =
            quad_params(780, 250, 1.0, (786, 253), (5.0, 7.0), LayerAnchor::TopLeft);
        assert_eq!((dest_off[0], dest_off[1]), (5.0, 7.0));
        assert_eq!(uv, uv_off);
    }

    #[test]
    fn quad_params_center_keeps_collapsed_layer_centered_and_fixed_on_screen() {
        // 收起动画：510×57 胶囊层在缩小中的面板里水平+垂直居中。
        // 面板 960×480 @(0,0)：层在 (225, 211)，整层可见。
        let (dest, uv) = quad_params(960, 480, 1.5, (510, 57), (0.0, 0.0), LayerAnchor::Center);
        assert_eq!(dest, [225.0, 211.0, 510.0, 57.0]);
        assert_eq!(uv, [0.0, 0.0, 1.0, 1.0]);
        // 面板 700×300，stage 内偏移 130 device（=130/1.5 DIP）：层中心仍贴屏幕中心（x=225 起）。
        // 水平：130 + (700-510)/2 = 225；垂直：(300-57)/2 = 121。
        let (dest, uv) = quad_params(700, 300, 1.5, (510, 57), (130.0 / 1.5, 0.0), LayerAnchor::Center);
        assert_eq!(dest, [225.0, 121.0, 510.0, 57.0]);
        assert_eq!(uv, [0.0, 0.0, 1.0, 1.0]);
        // 奇数差：面板 701×301 → ox=95、oy=122（div_euclid 向下取整，仍 1:1 整数像素）。
        let (dest, _) = quad_params(701, 301, 1.5, (510, 57), (129.5 / 1.5, 0.0), LayerAnchor::Center);
        assert_eq!(dest, [129.5 + 95.0, 122.0, 510.0, 57.0]);
    }

    #[test]
    fn quad_params_center_crops_when_layer_larger_than_panel() {
        // 层比面板大（理论上只在异常尺寸出现）：居中裁剪、1:1 不缩放。
        let (dest, uv) = quad_params(500, 40, 1.0, (510, 57), (0.0, 0.0), LayerAnchor::Center);
        assert_eq!(dest, [0.0, 0.0, 500.0, 40.0]);
        assert!((uv[0] - 5.0 / 510.0).abs() < 1e-6, "左边裁 5px");
        assert!((uv[1] - 9.0 / 57.0).abs() < 1e-6, "上边裁 9px");
        assert!((uv[2] - 500.0 / 510.0).abs() < 1e-6);
        assert!((uv[3] - 40.0 / 57.0).abs() < 1e-6);
    }

    #[test]
    fn quad_params_collapse_end_matches_static_collapsed_exactly() {
        // 收起末帧（面板缩到胶囊 510×57）与静态收起帧：dest/uv 完全一致 → 末帧=静态、无跳变。
        let stage_offset = (225.0 / 1.5, 0.0); // 胶囊在 960×480 stage 内的偏移（DIP）
        let (dest_anim, uv_anim) = quad_params(510, 57, 1.5, (510, 57), stage_offset, LayerAnchor::Center);
        let (dest_static, uv_static) = quad_params(510, 57, 1.5, (510, 57), stage_offset, LayerAnchor::TopLeft);
        assert_eq!(dest_anim, dest_static);
        assert_eq!(uv_anim, uv_static);
        assert_eq!(dest_anim, [225.0, 0.0, 510.0, 57.0]);
        assert_eq!(uv_anim, [0.0, 0.0, 1.0, 1.0]);
    }

    #[test]
    fn quad_params_empty_when_panel_zero() {
        // 面板 0 尺寸：返回空 quad（合成层会直接跳过，不画）。
        let (dest, uv) = quad_params(0, 0, 1.5, (510, 57), (0.0, 0.0), LayerAnchor::Center);
        assert_eq!(dest, [0.0, 0.0, 0.0, 0.0]);
        assert_eq!(uv, [0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn composite_offset_does_not_invalidate_cache() {
        // task-58c 的关键不变量：合成偏移变化不能让文字层重画。
        // 缓存键只含烘焙参数（offset_x 等），composite_offset 是每帧合成参数 → 命中。
        let a = content("12:34", "电源", true, 1.5, none());
        let k = key(&a, 960, 480, 1.5, 0);
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &a), None, "偏移变化不影响缓存键");
        // 动画中目标尺寸 = 显式目标尺寸 → key 命中（零重画），合成偏移只改位置。
        let (rw, rh) = resolve_render_size(
            target(true, (960, 480)),
            false,
            true,
            (966, 485),
            (700, 300),
            true,
            Some((960, 480)),
        );
        assert_eq!((rw, rh), (960, 480));
        assert_eq!(k.mismatch(rw, rh, 1.5, 0, &a), None);
    }

    // ---------------- v0.12.1：动画期缓存键（目标圆角稳定 + 收起布局键裁剪）----------------

    #[test]
    fn expand_animation_with_target_radius_is_cache_hit_on_every_frame() {
        // 展开动画期 main 传**目标稳定圆角**（70.4 DIP）；整段动画 panel 逐帧变、render 尺寸恒为
        // 目标 960×480、圆角恒定 → 第一帧建键后其余帧全部命中（旧实现传插值圆角 → 每帧 panel_radius 重画）。
        let mut frame0 = content("12:34", "电源", true, 1.5, none());
        frame0.panel_radius_dip = 70.4;
        frame0.anim = target(true, (960, 480));
        let cover = test_cover();
        let cd = card(Some(&cover), "逐字擦除验收曲目", "MLand 验收", true, 37_000, 240_000, 1);
        let frame0 = with_card(&frame0, &cd);
        let k = key(&frame0, 960, 480, 1.5, 0);
        for panel in [(511, 58), (520, 66), (700, 300), (900, 440), (960, 480)] {
            let mut c = content("12:34", "电源", true, 1.5, none());
            c.panel_radius_dip = 70.4; // 目标稳定圆角（不随 panel/spring 变）
            c.anim = target(true, (960, 480));
            let c = with_card(&c, &cd);
            let (rw, rh) = resolve_render_size(
                c.anim,
                false,
                true,
                (960, 480),
                panel,
                true,
                Some((960, 480)),
            );
            assert_eq!((rw, rh), (960, 480));
            assert_eq!(
                k.mismatch(rw, rh, 1.5, 0, &c),
                None,
                "panel={panel:?}：动画帧不得因圆角/尺寸重画"
            );
        }
        // 反例（旧实现）：若误传玻璃插值圆角（如 20 DIP）→ 立刻 panel_radius 失配（每帧重画）。
        let mut interp = content("12:34", "电源", true, 1.5, none());
        interp.panel_radius_dip = 20.0;
        interp.anim = target(true, (960, 480));
        let interp = with_card(&interp, &cd);
        assert_eq!(k.mismatch(960, 480, 1.5, 0, &interp), Some("panel_radius"));
    }

    #[test]
    fn collapsed_key_ignores_expanded_only_fields() {
        // 收起布局只画 time/battery（+ 阴影/水平偏移）；以下字段变化都不得让收起层重画
        // （用户日志里收起紧邻的 reason=bar_hover、以及展开态切过 tab/列表/卡片/主题都属于这类）。
        let base = content("12:34", "电源", false, 1.5, none());
        let k = key(&base, 510, 57, 1.5, 0);
        assert_eq!(k.mismatch(510, 57, 1.5, 0, &base), None);

        let cover = test_cover();
        let cd = card(Some(&cover), "歌名", "艺术家", true, 1_000, 180_000, 7);
        let rows = [notice_row("标题 A")];
        let mut m = content("12:34", "电源", false, 1.5, none());
        m.bar_hover = media_card::PanelHover::Settings;
        // v0.22：动态顶部签名/选中/「…」高亮只影响展开层，收起层必须忽略。
        m.bar_sig = 0xDEAD_BEEF;
        m.bar_selected = Some(2);
        m.bar_more_active = true;
        m.bar_armed = true;
        m.tab = media_card::PanelTab::Messages;
        m.tab_content = message_page(&rows);
        m.list_scroll = 2;
        m.list_hover = media_card::ListHover::Remove(1);
        m.toast = Some(media_card::ToastView { text: "再点一次确认", alpha: 0.5 });
        m.dark_tone = true;
        m.bar_dark_text = true;
        m.content_dark_text = true;
        m.lyrics_lines = 7;
        m.panel_radius_dip = 12.0; // 收起/展开动画里圆角逐帧插值，也不能进收起键
        m.tab_content = media_card::TabContent::Media(Some(&cd));
        m.anim = target(false, (510, 57));
        assert_eq!(
            k.mismatch(510, 57, 1.5, 0, &m),
            None,
            "收起层不得因展开态专属字段（hover/tab/list/card/toast/theme/radius）重画"
        );
        // 收起层真正用到的字段仍必须失效：
        let mut t = content("12:35", "电源", false, 1.5, none());
        t.anim = target(false, (510, 57));
        assert_eq!(k.mismatch(510, 57, 1.5, 0, &t), Some("content"), "分钟跳变 → 允许 1 次重画");
        let mut b = content("12:34", "87%", false, 1.5, none());
        assert_eq!(k.mismatch(510, 57, 1.5, 0, &b), Some("content"), "电量变化 → 1 次重画");
        let mut sh = content("12:34", "电源", false, 1.5, none());
        sh.shadow = false;
        assert_eq!(k.mismatch(510, 57, 1.5, 0, &sh), Some("shadow_toggle"));
        let mut ox = content("12:34", "电源", false, 1.5, none());
        ox.offset_x = 8.0;
        assert_eq!(k.mismatch(510, 57, 1.5, 0, &ox), Some("offset_x"));
        // 尺寸/DPI/字号/布局仍按原优先级失效。
        assert_eq!(k.mismatch(511, 57, 1.5, 0, &base), Some("panel_size"));
        assert_eq!(k.mismatch(510, 57, 1.25, 0, &base), Some("dpi_scale"));
        assert_eq!(k.mismatch(510, 57, 1.5, 9, &base), Some("font_scale"));
        let mut exp = content("12:34", "电源", true, 1.5, none());
        exp.anim = target(true, (960, 480));
        assert_eq!(k.mismatch(510, 57, 1.5, 0, &exp), Some("layout"));
    }

    /// v0.14.1：收起媒体态（封面 + 频谱）只进「静态收起层」缓存键——
    /// 条高/封面变化重画收起层；展开布局忽略；展开/收起动画期忽略（冻结目标层，动画结束静态帧再补一次）。
    #[test]
    fn capsule_media_key_only_affects_static_collapsed_layer() {
        fn media_view<'a>(
            c: Option<&'a CoverBitmap>,
            gen: u32,
            bars: Option<[u8; 5]>,
        ) -> CapsuleMediaView<'a> {
            CapsuleMediaView {
                cover: c,
                cover_gen: gen,
                bars,
            }
        }
        let cov = test_cover();
        let mut a = content("12:34", "电源", false, 1.5, none());
        a.capsule_media = Some(media_view(Some(&cov), 7, Some([0, 10, 20, 30, 40])));
        let ka = key(&a, 510, 57, 1.5, 0);
        assert_eq!(ka.mismatch(510, 57, 1.5, 0, &a), None);

        // 任一条高变化 → reason=capsule_media（收起层需重画）。
        let mut b = content("12:34", "电源", false, 1.5, none());
        b.capsule_media = Some(media_view(Some(&cov), 7, Some([0, 10, 25, 30, 40])));
        assert_eq!(ka.mismatch(510, 57, 1.5, 0, &b), Some("capsule_media"));
        // 换歌：cover_gen 变化（即使条高相同）→ 重画。
        let mut g = content("12:34", "电源", false, 1.5, none());
        g.capsule_media = Some(media_view(Some(&cov), 8, Some([0, 10, 20, 30, 40])));
        assert_eq!(ka.mismatch(510, 57, 1.5, 0, &g), Some("capsule_media"));
        // 封面到位（占位 → 真封面）：has_cover 变化 → 重画。
        let mut hc = content("12:34", "电源", false, 1.5, none());
        hc.capsule_media = Some(media_view(None, 7, Some([0, 10, 20, 30, 40])));
        assert_eq!(ka.mismatch(510, 57, 1.5, 0, &hc), Some("capsule_media"));
        // 采集就绪（电量回退 → 频谱）：bars None→Some → 重画。
        let mut ready = content("12:34", "电源", false, 1.5, none());
        ready.capsule_media = Some(media_view(Some(&cov), 7, Some([0, 10, 20, 30, 40])));
        let k_nobars = key(
            &{
                let mut x = content("12:34", "电源", false, 1.5, none());
                x.capsule_media = Some(media_view(Some(&cov), 7, None));
                x
            },
            510,
            57,
            1.5,
            0,
        );
        assert_eq!(k_nobars.mismatch(510, 57, 1.5, 0, &ready), Some("capsule_media"));
        // 有 → 无（暂停/展开/--no-spectrum）：回退时钟+电量，需重画一次。
        let mut none_c = content("12:34", "电源", false, 1.5, none());
        none_c.capsule_media = None;
        assert_eq!(ka.mismatch(510, 57, 1.5, 0, &none_c), Some("capsule_media"));
        // 无 → 有（恢复播放）：需重画一次画上封面+频谱。
        let kn = key(&none_c, 510, 57, 1.5, 0);
        assert_eq!(kn.mismatch(510, 57, 1.5, 0, &a), Some("capsule_media"));

        // 展开布局忽略媒体态：有/无都不重画展开层。
        let mut e1 = content("12:34", "电源", true, 1.5, none());
        e1.capsule_media = Some(media_view(Some(&cov), 7, Some([1, 2, 3, 4, 5])));
        let ke = key(&e1, 960, 480, 1.5, 0);
        let mut e2 = content("12:34", "电源", true, 1.5, none());
        e2.capsule_media = None;
        assert_eq!(ke.mismatch(960, 480, 1.5, 0, &e2), None);
        assert_eq!(ke.mismatch(960, 480, 1.5, 0, &e1), None);

        // 收起动画期（anim 显式给出）：忽略媒体态（冻结目标层 → 动画期零媒体态重画）。
        let mut anim_frame = content("12:34", "电源", false, 1.5, none());
        anim_frame.anim = target(false, (510, 57));
        anim_frame.capsule_media = None;
        assert_eq!(ka.mismatch(510, 57, 1.5, 0, &anim_frame), None);
        // 反过来：动画帧渲染出的层（键 capsule_media=None）在动画结束静态帧需按实际媒体态补画一次。
        let mut static_bars = content("12:34", "电源", false, 1.5, none());
        static_bars.capsule_media = Some(media_view(Some(&cov), 7, Some([5, 5, 5, 5, 5])));
        assert_eq!(kn.mismatch(510, 57, 1.5, 0, &static_bars), Some("capsule_media"));
    }

    #[test]
    fn anim_summary_reasons_format() {
        // 动画汇总日志的 reason 列表：单次不写次数，多次压成 `reasonxN`。
        assert_eq!(fmt_anim_reasons(&[]), "");
        assert_eq!(fmt_anim_reasons(&[("initial", 1), ("card", 1)]), "initial,card");
        assert_eq!(
            fmt_anim_reasons(&[("initial", 1), ("panel_radius", 22), ("content", 1)]),
            "initial,panel_radiusx22,content"
        );
    }

    // ---------------- task-59：每帧复合耗时埋点 ----------------

    #[test]
    fn comp_stat3_avg_p95_max() {
        let v = [10.0, 20.0, 30.0, 40.0, 50.0];
        let (avg, p95, max) = stat3_us(&v);
        assert!((avg - 30.0).abs() < 1e-9);
        assert_eq!(p95, 50.0, "p95 = round((n-1)*0.95) 位置");
        assert_eq!(max, 50.0);
        assert_eq!(stat3_us(&[]), (0.0, 0.0, 0.0));
    }

    // ---------------- v0.8：内容重绘封顶（歌词块重绘率不随渲染帧率放大） ----------------

    /// 纯函数判定：距上次歌词重绘 < gap 时跳过；gap<=0 = 不限制（旧行为）。
    #[test]
    fn content_redraw_gate_respects_gap() {
        // 120 档：内容封顶 60fps → gap=16.667ms。抓屏驱动 120fps 渲染时，间隔 8.33ms 的
        // 帧应被跳过、16.7ms 的帧应放行 → 歌词重绘率被压到 ~60/s。
        let gap = 16_666.67;
        assert!(content_redraw_gated(8_333.0, gap), "8.33ms（+容差仍差很多）→ 跳过");
        assert!(content_redraw_gated(0.0, gap), "同一帧重复触发 → 跳过");
        assert!(
            !content_redraw_gated(16_600.0, gap),
            "16.6ms + 0.5ms 容差 → 放行（否则 120fps 节拍下只剩 37/s）"
        );
        assert!(!content_redraw_gated(16_666.67, gap), "恰好到 gap → 放行");
        assert!(!content_redraw_gated(20_000.0, gap), "超过 gap → 放行");
        // 30 档：内容也是 30fps → gap=33.3ms；33.3ms 节拍（±抖动）必须每帧都放行。
        let gap30 = 33_333.33;
        assert!(content_redraw_gated(16_666.0, gap30), "30 档下 16.7ms 帧不重画歌词");
        assert!(!content_redraw_gated(33_000.0, gap30), "33.0ms + 容差 → 放行（30fps 节拍）");
        assert!(!content_redraw_gated(33_333.33, gap30));
        // gap<=0：不限制（旧行为 / A-B 兜底）。
        assert!(!content_redraw_gated(0.0, 0.0));
        assert!(!content_redraw_gated(1.0, -1.0));
    }

    /// v0.8：`TextContent.content_gap_us == 0` 时单测内容构造不封顶（旧行为）；
    /// 生产路径由 main 传入 >0 的 gap（120 档 = 16.667ms）。这里断言构造器默认值口径。
    #[test]
    fn test_content_defaults_to_no_content_gate() {
        let c = content("12:34", "电源", true, 1.5, none());
        assert_eq!(c.content_gap_us, 0.0, "单测默认不封顶（与 v0.7.5 行为一致）");
        let mut gated = content("12:34", "电源", true, 1.5, none());
        gated.content_gap_us = 16_666.67;
        assert!(content_redraw_gated(8_000.0, gated.content_gap_us));
    }

}


// ---------------------------------------------------------------- 单测：图标字形（不需要 GPU / D3D）

#[cfg(test)]
mod glyph_tests {
    use super::*;
    use windows::Win32::System::Com::CoIncrementMTAUsage;

    /// D2D1Factory（纯 CPU 对象）：构建路径几何 / 布尔运算不需要 D3D 设备。
    fn factory() -> ID2D1Factory1 {
        // 与 media_card 的 WIC 解码同口径：本线程进 MTA（重复初始化无害）。
        unsafe {
            let _ = CoIncrementMTAUsage();
        }
        unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
            .expect("D2D1CreateFactory 应可用（D2D 工厂不需要 GPU）")
    }

    fn glyphs() -> GlyphSet {
        GlyphSet::build(&factory()).expect("6 枚字形都应能构建")
    }

    fn bounds(g: &ID2D1Geometry) -> D2D_RECT_F {
        unsafe { g.GetBounds(None) }.expect("GetBounds")
    }

    fn contains(g: &ID2D1Geometry, x: f32, y: f32) -> bool {
        unsafe { g.FillContainsPoint(v2(x, y), None, 0.01) }
            .expect("FillContainsPoint")
            .as_bool()
    }

    /// v0.5.15：现有 tab 必须映射到「已接线」字形；存档字形不得被误接。
    /// v0.16.0：新增第 4 个 tab「剪贴板」→ Folder；archive 剩 Translate / Battery。
    #[test]
    fn wired_glyphs_map_to_current_tabs() {
        assert_eq!(GlyphId::for_tab(media_card::PanelTab::Messages), GlyphId::Bell);
        assert_eq!(GlyphId::for_tab(media_card::PanelTab::Media), GlyphId::DoubleNote);
        assert_eq!(GlyphId::for_tab(media_card::PanelTab::Todo), GlyphId::Checklist);
        assert_eq!(GlyphId::for_tab(media_card::PanelTab::Clipboard), GlyphId::Folder);
        assert_eq!(GlyphId::for_tab(media_card::PanelTab::Plugins), GlyphId::PluginTile);
        // v0.21.0：TABS 表共 5 项（消息/媒体/待办/剪贴板/插件），每项都映射到非存档字形。
        assert_eq!(media_card::TABS.len(), 5);
        for (tab, _) in media_card::TABS {
            let id = GlyphId::for_tab(*tab);
            assert!(!GlyphId::ARCHIVE.contains(&id), "{id:?} 是存档字形，不应被接线");
        }
        assert_eq!(
            GlyphId::ARCHIVE,
            [GlyphId::Translate, GlyphId::Battery],
            "存档清单 = 仍未接线的 2 枚（Folder 已接剪贴板 tab）"
        );
    }

    /// v0.5.15：全部字形归一化后 ink 高 = 各自目标高（默认 18.0 DIP；电池 = 8.6 DIP 宽扁形态）、
    /// ink 中心 = (0,0)（±0.02）。
    #[test]
    fn all_glyphs_normalize_to_design_height_and_center() {
        let gs = glyphs();
        for id in GlyphId::ALL {
            let b = bounds(gs.get(id));
            let h = b.bottom - b.top;
            let w = b.right - b.left;
            let cx = (b.left + b.right) * 0.5;
            let cy = (b.top + b.bottom) * 0.5;
            let want = id.ink_h();
            assert!((h - want).abs() <= 0.02, "{id:?}: ink 高 {h} ≠ {want}");
            assert!(cx.abs() <= 0.02, "{id:?}: ink 水平中心 {cx} ≠ 0");
            assert!(cy.abs() <= 0.02, "{id:?}: ink 垂直中心 {cy} ≠ 0");
            assert!((10.0..=21.0).contains(&w), "{id:?}: 宽度 {w} 超出 10~21 DIP");
        }
    }

    /// 采样几何在水平方向的 ink 连续段（0.01 DIP 网格；用于直接从几何量 body / gap / nub）。
    fn runs_x(g: &ID2D1Geometry, y: f32) -> Vec<(f32, f32)> {
        let mut runs = Vec::new();
        let mut start: Option<f32> = None;
        let mut prev = 0.0f32;
        let mut x = -10.0f32;
        while x <= 10.0 {
            if contains(g, x, y) {
                if start.is_none() {
                    start = Some(x);
                }
                prev = x;
            } else if let Some(s) = start.take() {
                runs.push((s, prev));
            }
            x += 0.01;
        }
        if let Some(s) = start {
            runs.push((s, prev));
        }
        runs
    }

    /// 采样几何在垂直方向的 ink 范围（0.01 DIP 网格）。
    fn span_y(g: &ID2D1Geometry, x: f32) -> Option<(f32, f32)> {
        let mut lo: Option<f32> = None;
        let mut hi: Option<f32> = None;
        let mut y = -10.0f32;
        while y <= 10.0 {
            if contains(g, x, y) {
                if lo.is_none() {
                    lo = Some(y);
                }
                hi = Some(y);
            }
            y += 0.01;
        }
        lo.zip(hi)
    }

    /// v0.5.17 电池（存档，用户第二版参考图精确比例）：**圆角矩形主体**（不是全圆端胶囊）
    /// + 右侧正极小凸起（紧贴，间隙 0.42 DIP）。整体 ink 18.30×8.6 DIP（比例 2.13）。
    ///
    /// 参考量值（px）：body 55.3×28.8、nub 4.6×10.4、gap 1.4、bbox 61×28.8；scale = 8.6/28.8。
    #[test]
    fn battery_is_rounded_rect_with_tight_nub() {
        let gs = glyphs();
        let g = gs.get(GlyphId::Battery);
        let b = bounds(g);
        let (w, h) = (b.right - b.left, b.bottom - b.top);
        // 整体 ink：18.30 × 8.6（比例 2.13±0.05），水平/垂直居中。
        assert!((h - 8.6).abs() <= 0.05, "ink 高应为 8.6 DIP，实际 {h}");
        assert!((w - 18.30).abs() <= 0.06, "ink 宽应为 18.30 DIP，实际 {w}");
        assert!((w / h - 2.13).abs() <= 0.05, "ink 宽高比应 ≈2.13，实际 {}", w / h);
        assert!(((b.left + b.right) * 0.5).abs() <= 0.02, "整体水平居中");
        assert!(((b.top + b.bottom) * 0.5).abs() <= 0.02, "整体垂直居中");

        // 中心行两段：主体 / 间隙 / 凸起（0.01 DIP 网格，端点 ±0.01 量化）。
        let runs = runs_x(g, 0.0);
        assert_eq!(runs.len(), 2, "中心行应为 主体+凸起 两段，实际 {runs:?}");
        let body_w = runs[0].1 - runs[0].0;
        let gap = runs[1].0 - runs[0].1;
        let nub_w = runs[1].1 - runs[1].0;
        // 主体：圆角矩形 16.51 宽 × 8.6 高（比例 1.92±0.04）。
        let (body_top, body_bottom) = span_y(g, 0.0).expect("主体应有 y 向 ink");
        let body_h = body_bottom - body_top;
        assert!((body_w - 16.51).abs() <= 0.06, "主体宽应 16.51 DIP，实际 {body_w}");
        assert!((body_h - 8.6).abs() <= 0.06, "主体高应 8.6 DIP，实际 {body_h}");
        assert!(
            (body_w / body_h - 1.92).abs() <= 0.04,
            "主体宽高比应 1.92±0.04，实际 {}",
            body_w / body_h
        );
        // 凸起：宽 1.37（=0.083±0.01×主体宽）、高 3.11（=0.36±0.02×主体高），间隙 0.42±0.06。
        assert!((nub_w - 1.37).abs() <= 0.06, "凸起宽应 1.37 DIP，实际 {nub_w}");
        assert!((gap - 0.42).abs() <= 0.06, "间隙应 0.42±0.06 DIP，实际 {gap}");
        assert!(gap <= 0.5, "间隙必须 ≤0.5 DIP，实际 {gap}");
        let (nub_top, nub_bottom) = span_y(g, 8.4).expect("凸起应有 y 向 ink");
        let nub_h = nub_bottom - nub_top;
        assert!((nub_h - 3.11).abs() <= 0.08, "凸起高应 3.11 DIP，实际 {nub_h}");
        assert!(
            (nub_h / body_h - 0.36).abs() <= 0.02,
            "凸起高应 0.36±0.02×主体高，实际 {}",
            nub_h / body_h
        );
        assert!(
            (nub_w / body_w - 0.083).abs() <= 0.01,
            "凸起宽应 0.083±0.01×主体宽，实际 {}",
            nub_w / body_w
        );
        // 主体中心为实心填充（不是旧版负形孔），且无外框/大底块。
        assert!(contains(g, 0.0, 0.0), "主体中心必须是实心填充");
        assert!(!contains(g, 0.0, 4.6), "主体上方不应有外框/底块");
        assert!(!contains(g, 0.0, -4.6), "主体下方不应有外框/底块");

        // 圆角半径：主体顶边下 1.0 DIP 处水平内缩 inset，解 r−√(r²−(r−dy)²)=inset。
        // 设计 r=2.3（0.267×高，≤0.28）；全圆端胶囊 r=4.3 会被这条断言排除。
        let body_left = runs[0].0;
        let inset = runs_x(g, body_top + 1.0)[0].0 - body_left;
        let t = inset + 1.0;
        let disc = t * t - (inset * inset + 1.0);
        assert!(disc >= 0.0, "圆角拟合判别式 {disc}（inset={inset}）");
        let r = t + disc.sqrt();
        assert!((r - 2.3).abs() <= 0.3, "圆角半径拟合 {r} 应 ≈2.3 DIP（inset={inset}）");
        assert!(r / body_h <= 0.28, "圆角 {r} 应 ≤0.28×主体高（{}）", r / body_h);
    }

    /// v0.5.15 翻译（存档）：字母为负形（打孔），前后气泡之间有空隙（缝）。
    #[test]
    fn translate_letters_are_negative_and_bubbles_have_gap() {
        let gs = glyphs();
        let g = gs.get(GlyphId::Translate);
        // 设计坐标 → 归一化坐标：translate 设计 ink 高恰 18、x 中心 -0.15 → x 平移 +0.15。
        let x = |dx: f32| dx + 0.15;
        // 「A」左腿笔画 / 横杠是负形（打孔）；字怀（字母内部空隙）仍是气泡实体。
        // A 放置：局部 (±2.5, ±3.2) × 0.88，中心 (-6.0, -4.3)。
        assert!(!contains(g, x(-6.84), -4.3), "A 左腿应为负形（打孔）");
        assert!(!contains(g, x(-5.85), -3.33), "A 横杠应为负形（打孔）");
        assert!(contains(g, x(-5.85), -4.3), "A 字怀应仍是气泡实体");
        // 「文」横笔画 / 点为负形。
        assert!(!contains(g, x(3.5), 0.35), "文横笔画应为负形（打孔）");
        assert!(!contains(g, x(4.05), -1.1), "文点画应为负形（打孔）");
        // 前气泡左上实体（远离字母）。
        assert!(contains(g, x(0.0), -1.0), "前气泡左上应为实体");
        // 后气泡与前气泡之间的 1.1 DIP 空隙：前气泡左边界外一圈是负形。
        assert!(!contains(g, x(-3.7), 1.2), "前后气泡之间应为负形（缝）");
        // 后气泡本体（缝左侧）仍是实体。
        assert!(contains(g, x(-5.2), 1.2), "后气泡缝左侧应为实体");
    }

    /// v0.5.15 铃铛：钟体与铃舌之间留 1.05 DIP 间隙（负形），且左右对称。
    #[test]
    fn bell_body_and_clapper_are_separated() {
        let gs = glyphs();
        let g = gs.get(GlyphId::Bell);
        assert!(contains(g, 0.0, -6.0), "钟体顶部应为实体");
        assert!(contains(g, 0.0, 4.5), "钟体底部应为实体");
        assert!(!contains(g, 0.0, 6.1), "钟体与铃舌之间应留白（间隙）");
        assert!(contains(g, 0.0, 7.8), "铃舌应为实体");
        let b = bounds(g);
        assert!(((b.left + b.right) * 0.5).abs() <= 0.02, "铃铛应左右对称");
    }

    /// v0.5.15 双八分音符：符杠下沿与两符杆之间自然留白（参考图特征）。
    #[test]
    fn double_note_beam_wedge_is_negative() {
        let gs = glyphs();
        let g = gs.get(GlyphId::DoubleNote);
        assert!(contains(g, 1.0, -5.2), "符杠应为实体");
        assert!(!contains(g, 1.0, -4.0), "符杠下沿与符杆之间应留白（楔形）");
        assert!(contains(g, -4.05, 7.0), "左符头应为实体");
        assert!(contains(g, 3.25, 3.7), "右符头应为实体");
        assert!(!contains(g, 0.0, 7.0), "两符头之间应留白");
    }

    /// v0.5.15 文件夹（存档）：实心剪影（无外轮廓线框），tab 只到左半、右侧留白。
    #[test]
    fn folder_is_solid_silhouette() {
        let gs = glyphs();
        let g = gs.get(GlyphId::Folder);
        assert!(contains(g, -8.0, -8.3), "tab 顶部应为实体");
        assert!(contains(g, 0.0, 0.0), "body 中心应为实体");
        assert!(!contains(g, -9.6, -8.6), "tab 左上圆角外应留白");
        assert!(!contains(g, 8.5, -6.0), "tab 右侧（body 上方）应留白");
        assert!(contains(g, 8.5, -3.0), "body 右上应为实体");
    }

    /// v0.6.6 注册关系：新 4 枚在 `ALL` 里、判别值追加在 6..9；`ARCHIVE`/`for_tab` 不受影响。
    /// v0.18.0：追加第 14 枚 `PluginTile = 13`（插件中心导航；旧 0..12 判别值不变）。
    #[test]
    fn settings_nav_glyphs_are_registered_without_touching_legacy_mapping() {
        assert_eq!(GlyphId::COUNT, 14);
        assert_eq!(GlyphId::ALL.len(), 14);
        for id in GlyphId::SETTINGS_NAV_NEW {
            assert!(GlyphId::ALL.contains(&id), "{id:?} 必须在 ALL 里");
            assert!(!GlyphId::ARCHIVE.contains(&id), "{id:?} 不应进 ARCHIVE");
            assert!(!GlyphId::ARCHIVE.contains(&id));
        }
        assert_eq!(GlyphId::GlassPanel as usize, 6);
        assert_eq!(GlyphId::Ruler as usize, 7);
        assert_eq!(GlyphId::Chevrons as usize, 8);
        assert_eq!(GlyphId::Magnet as usize, 9);
        // 旧 6 枚判别值不变（`GlyphSet` 索引依赖）。
        assert_eq!(GlyphId::Checklist as usize, 0);
        assert_eq!(GlyphId::DoubleNote as usize, 1);
        assert_eq!(GlyphId::Bell as usize, 2);
        assert_eq!(GlyphId::Folder as usize, 3);
        assert_eq!(GlyphId::Translate as usize, 4);
        assert_eq!(GlyphId::Battery as usize, 5);
        // 顶部功能区映射不变（Bell / DoubleNote / Checklist）。
        assert_eq!(GlyphId::for_tab(media_card::PanelTab::Messages), GlyphId::Bell);
        assert_eq!(GlyphId::for_tab(media_card::PanelTab::Media), GlyphId::DoubleNote);
        assert_eq!(GlyphId::for_tab(media_card::PanelTab::Todo), GlyphId::Checklist);
    }

    /// v0.6.6 旧 4 枚字形零变化：bounds 与 v0.6.5 实测快照逐项一致（±0.02 DIP）。
    ///
    /// 快照值（v0.6.5 实测，2026-12-11）：Bell 15.4×18、DoubleNote 13.2544×18、
    /// Translate 19.5×18、Battery 18.3×8.6。
    #[test]
    fn legacy_glyph_bounds_unchanged() {
        let gs = glyphs();
        let cases = [
            (GlyphId::Bell, 15.4f32),
            (GlyphId::DoubleNote, 13.2544),
            (GlyphId::Translate, 19.5),
        ];
        for (id, w) in cases {
            let b = bounds(gs.get(id));
            assert!(((b.right - b.left) - w).abs() <= 0.02, "{id:?} 宽度变化: {}", b.right - b.left);
            assert!(((b.bottom - b.top) - 18.0).abs() <= 0.02, "{id:?} 高度变化");
        }
        let b = bounds(gs.get(GlyphId::Battery));
        assert!(((b.right - b.left) - 18.3).abs() <= 0.02, "电池宽度变化: {}", b.right - b.left);
        assert!(((b.bottom - b.top) - 8.6).abs() <= 0.02, "电池高度变化");
    }

    /// v0.6.6 玻璃面板：圆角矩形 15×18 + 右上角负形高光斜条（透明打孔）。
    #[test]
    fn glass_panel_glare_is_negative() {
        let gs = glyphs();
        let g = gs.get(GlyphId::GlassPanel);
        let b = bounds(g);
        assert!(((b.right - b.left) - 15.0).abs() <= 0.05, "宽度应 15");
        assert!(((b.bottom - b.top) - 18.0).abs() <= 0.05, "高度应 18");
        // 面板本体 / 四角圆润处：实心。
        assert!(contains(g, -5.0, 0.0), "面板左中部应为实心");
        assert!(contains(g, 0.0, 6.0), "面板下部应为实心");
        assert!(contains(g, 0.0, -4.8), "高光条左侧应为实心");
        // 高光条中心 = 负形（透明打孔）。
        assert!(!contains(g, 3.7, -4.8), "高光斜条应为负形（打孔）");
        // 面板外侧：留白。
        assert!(!contains(g, -7.6, 8.6), "面板左下圆角外应留白");
        assert!(!contains(g, 0.0, 9.6), "面板上方应留白");
    }

    /// v0.6.6 标尺：斜 45° 圆头粗杆 + 左上侧 4 条短刻度（可一眼读出"尺寸/位置"）。
    #[test]
    fn ruler_is_diagonal_with_ticks() {
        let gs = glyphs();
        let g = gs.get(GlyphId::Ruler);
        let b = bounds(g);
        assert!(((b.right - b.left) - 18.0).abs() <= 0.05, "宽度应 ≈18（填满方形光学盒）");
        assert!(((b.bottom - b.top) - 18.0).abs() <= 0.05, "高度应 18");
        // 杆中心线（左下→右上）：实心。
        assert!(contains(g, -4.5, 4.5), "杆左下段应为实心");
        assert!(contains(g, 0.0, 0.0), "杆中心应为实心");
        assert!(contains(g, 4.5, -4.5), "杆右上段应为实心");
        // 另一条对角线（杆外）与角落：留白。
        assert!(!contains(g, -4.5, -4.5), "另一条对角线应为留白");
        assert!(!contains(g, 6.5, 6.5), "右下角应为留白");
        // 刻度（朝左上伸出）：实心。
        assert!(contains(g, -2.1, -4.2), "左上侧刻度应为实心");
    }

    /// v0.6.6 双箭头：上下两个向外 chevron，中间 (0,0) 为负形空隙。
    #[test]
    fn chevrons_have_center_gap() {
        let gs = glyphs();
        let g = gs.get(GlyphId::Chevrons);
        let b = bounds(g);
        assert!(((b.bottom - b.top) - 18.0).abs() <= 0.05, "高度应 18");
        assert!((10.0..=16.0).contains(&(b.right - b.left)), "宽度应 ≈14");
        // 上箭头：顶点 / 臂；下箭头镜像。
        assert!(contains(g, 0.0, -7.0), "上 chevron 顶点应为实心");
        assert!(contains(g, 3.7, -4.98), "上 chevron 右臂应为实心");
        assert!(contains(g, 0.0, 7.0), "下 chevron 顶点应为实心");
        assert!(contains(g, -3.7, 4.98), "下 chevron 左臂应为实心");
        // 中间空隙。
        assert!(!contains(g, 0.0, 0.0), "两个 chevron 之间应为负形空隙");
    }

    /// v0.6.6 磁铁：U 形（开口朝下）+ 两极两个圆形负形孔。
    #[test]
    fn magnet_pole_holes_are_negative() {
        let gs = glyphs();
        let g = gs.get(GlyphId::Magnet);
        let b = bounds(g);
        assert!(((b.right - b.left) - 16.0).abs() <= 0.05, "宽度应 16");
        assert!(((b.bottom - b.top) - 18.0).abs() <= 0.05, "高度应 18");
        // 顶部半圆环 / 两腿：实心。
        assert!(contains(g, 0.0, -8.0), "磁铁顶部应为实心");
        assert!(contains(g, 4.0, -6.5), "顶部环带右侧应为实心");
        assert!(contains(g, 6.5, 3.0), "右腿应为实心");
        assert!(contains(g, -6.5, 3.0), "左腿应为实心");
        // 内腔（开口朝下）：负形留白。
        assert!(!contains(g, 0.0, 3.0), "开口内腔应为留白");
        // 两极圆孔：负形；孔与底边之间的极靴：实心。
        assert!(!contains(g, 5.9, 5.8), "右极圆孔应为负形（打孔）");
        assert!(!contains(g, -5.9, 5.8), "左极圆孔应为负形（打孔）");
        assert!(contains(g, 5.9, 8.4), "右极靴底部应为实心");
        // 外侧留白。
        assert!(!contains(g, 8.6, 0.0), "磁铁右侧外部应留白");
    }

    /// v0.6.7 注册关系：3 枚新 tile 在 `ALL` 里、判别值 10..12；旧 10 枚判别值/`for_tab`/`ARCHIVE` 不变。
    /// v0.18.0：追加第 14 枚 `PluginTile = 13`。
    #[test]
    fn new_tiles_are_registered_without_touching_legacy_mapping() {
        assert_eq!(GlyphId::COUNT, 14);
        assert_eq!(GlyphId::ALL.len(), 14);
        assert_eq!(GlyphId::AppearanceTile as usize, 10);
        assert_eq!(GlyphId::GestureTile as usize, 11);
        assert_eq!(GlyphId::BellClockTile as usize, 12);
        for (i, id) in GlyphId::ALL.iter().enumerate() {
            assert_eq!(*id as usize, i, "ALL 顺序 = 判别值顺序（{id:?}）");
        }
        for id in GlyphId::NEW_TILES {
            assert!(GlyphId::ALL.contains(&id));
            assert!(!GlyphId::ARCHIVE.contains(&id));
        }
        // 旧 10 枚判别值不变（GlyphSet 索引依赖）。
        assert_eq!(GlyphId::Checklist as usize, 0);
        assert_eq!(GlyphId::Battery as usize, 5);
        assert_eq!(GlyphId::Magnet as usize, 9);
        // 顶部功能区映射不变（Bell / DoubleNote / Checklist）。
        assert_eq!(GlyphId::for_tab(media_card::PanelTab::Messages), GlyphId::Bell);
        assert_eq!(GlyphId::for_tab(media_card::PanelTab::Media), GlyphId::DoubleNote);
        assert_eq!(GlyphId::for_tab(media_card::PanelTab::Todo), GlyphId::Checklist);
    }

    /// v0.6.7 外观 tile（图1 忠实版）：tile 18×18 r4；左半环带 / 右细外环 / 中心右半圆为负形。
    #[test]
    fn appearance_tile_has_contrast_negative() {
        let gs = glyphs();
        let g = gs.get(GlyphId::AppearanceTile);
        let b = bounds(g);
        assert!(((b.right - b.left) - 18.0).abs() <= 0.05, "宽度应 18");
        assert!(((b.bottom - b.top) - 18.0).abs() <= 0.05, "高度应 18");
        assert!(((b.left + b.right) * 0.5).abs() <= 0.02, "水平居中");
        assert!(((b.top + b.bottom) * 0.5).abs() <= 0.02, "垂直居中");
        // 实体：中心左侧小半圆（r<2.48 左）、右侧环带（2.48..5.40）、tile 圆外区域。
        assert!(contains(g, -1.0, 0.0), "中心左侧应为实体");
        assert!(contains(g, 3.5, 0.0), "右侧环带（2.48..5.40）应为实体");
        assert!(contains(g, 8.0, 0.0), "tile 右缘（圆外）应为实体");
        assert!(contains(g, 6.8, 6.8), "tile 圆角内应为实体");
        // 负形：左半环带 / 右细外环 / 中心右半圆。
        assert!(!contains(g, -3.0, 0.0), "左半环带应为负形（打孔）");
        assert!(!contains(g, -4.5, 0.0), "左半环带外段应为负形");
        assert!(!contains(g, 5.8, 0.0), "右细外环（5.40..6.30）应为负形");
        assert!(!contains(g, 1.2, -0.6), "中心右半圆应为负形");
        // tile 圆角外留白。
        assert!(!contains(g, 8.6, 8.6), "圆角外应留白");
    }

    /// v0.6.7 操作习惯 tile（图2）：tile 18×18；向上指的手形为负形（掌心/食指/指节打孔）。
    #[test]
    fn gesture_tile_has_hand_negative() {
        let gs = glyphs();
        let g = gs.get(GlyphId::GestureTile);
        let b = bounds(g);
        assert!(((b.right - b.left) - 18.0).abs() <= 0.05, "宽度应 18");
        assert!(((b.bottom - b.top) - 18.0).abs() <= 0.05, "高度应 18");
        // 负形：掌部 / 食指 / 指节。
        assert!(!contains(g, 0.43, 1.80), "掌心应为负形（打孔）");
        assert!(!contains(g, -2.9, -3.6), "食指中段应为负形");
        assert!(!contains(g, 1.3, -1.8), "指节鼓包应为负形");
        // 实体：tile 四角/边缘、食指与指节之间的缝。
        assert!(contains(g, -6.0, 6.0), "tile 左下应为实体");
        assert!(contains(g, 6.0, 6.0), "tile 右下应为实体");
        assert!(contains(g, -1.6, -2.1), "食指与指节之间的缝应为实体");
        assert!(!contains(g, 9.5, 0.0), "tile 外应留白");
    }

    /// v0.6.7 通知 tile（图3）：铃铛/铃舌/徽标圆为负形；徽标与铃铛之间 0.90 DIP 分隔环 + 指针为实体。
    #[test]
    fn bell_clock_tile_has_bell_and_badge_negative() {
        let gs = glyphs();
        let g = gs.get(GlyphId::BellClockTile);
        let b = bounds(g);
        assert!(((b.right - b.left) - 18.0).abs() <= 0.05, "宽度应 18");
        assert!(((b.bottom - b.top) - 18.0).abs() <= 0.05, "高度应 18");
        // 负形：铃铛内部 / 铃舌 / 徽标圆心。
        assert!(!contains(g, -1.0, 0.0), "铃铛内部应为负形（打孔）");
        assert!(!contains(g, 0.0, 5.0), "铃舌应为负形");
        assert!(!contains(g, 2.10, -3.47), "徽标孔（避开指针）应为负形（透明孔）");
        assert!(contains(g, 2.70, -4.07), "徽标圆心是指针起点 → 实体");
        // 实体：徽标与铃铛之间的分隔环；两条指针；tile 实体区。
        assert!(contains(g, 0.6, -2.8), "徽标与铃铛之间的分隔环应为实体（0.90 DIP）");
        assert!(contains(g, 2.70, -4.90), "分针（竖直向上）应为实体");
        assert!(contains(g, 3.30, -4.30), "时针（右上）应为实体");
        assert!(contains(g, 6.5, 6.5), "tile 圆角内应为实体");
        assert!(!contains(g, 9.5, 0.0), "tile 外应留白");
    }

    /// v0.6.7 旧 10 枚字形 bounds 快照不变（v0.6.6 实测值；新增 3 枚 tile 只追加，不动旧字形）。
    #[test]
    fn legacy_ten_glyph_bounds_unchanged() {
        let gs = glyphs();
        let cases = [
            (GlyphId::Checklist, 19.8f32, 18.0f32),
            (GlyphId::DoubleNote, 13.2544, 18.0),
            (GlyphId::Bell, 15.4, 18.0),
            (GlyphId::Folder, 19.6, 18.0),
            (GlyphId::Translate, 19.5, 18.0),
            (GlyphId::Battery, 18.3, 8.6),
            (GlyphId::GlassPanel, 15.0, 18.0),
            (GlyphId::Ruler, 18.0, 18.0),
            (GlyphId::Chevrons, 13.9732, 18.0),
            (GlyphId::Magnet, 16.0, 18.0),
        ];
        for (id, w, h) in cases {
            let b = bounds(gs.get(id));
            assert!(((b.right - b.left) - w).abs() <= 0.02, "{id:?} 宽度变化: {}", b.right - b.left);
            assert!(((b.bottom - b.top) - h).abs() <= 0.02, "{id:?} 高度变化: {}", b.bottom - b.top);
            assert!(((b.left + b.right) * 0.5).abs() <= 0.02, "{id:?} 水平中心变化");
            assert!(((b.top + b.bottom) * 0.5).abs() <= 0.02, "{id:?} 垂直中心变化");
        }
    }

}

#[cfg(test)]
mod tile_percent_tests {
    use super::parse_tile_percent;

    /// v0.26.6（待发布）：电量槽百分比解析（badge → 0..100；未知/非数字 → None）。
    #[test]
    fn parses_badge_percent_for_bar() {
        assert_eq!(parse_tile_percent("42%"), Some(42.0));
        assert_eq!(parse_tile_percent("约100%"), Some(100.0));
        assert_eq!(parse_tile_percent(" 7% "), Some(7.0));
        assert_eq!(parse_tile_percent("未知"), None);
        assert_eq!(parse_tile_percent(""), None);
        assert_eq!(parse_tile_percent("150%"), Some(100.0));
        assert_eq!(parse_tile_percent("-5%"), Some(0.0));
    }
}

#[cfg(test)]
mod tile_bar_tone_tests {
    use super::{parse_tile_percent, tile_bar_tone};

    /// v0.26.12（待发布）：电量槽颜色档位——充电绿优先；≤5% 红；≤20% 黄；其余白（一般）。
    #[test]
    fn tone_thresholds_and_charging_priority() {
        assert_eq!(tile_bar_tone(true, 3.0), "charging", "充电优先于超低电量");
        assert_eq!(tile_bar_tone(true, 50.0), "charging");
        assert_eq!(tile_bar_tone(false, 0.0), "critical");
        assert_eq!(tile_bar_tone(false, 5.0), "critical", "≤5% 含 5");
        assert_eq!(tile_bar_tone(false, 5.01), "low");
        assert_eq!(tile_bar_tone(false, 20.0), "low", "≤20% 含 20");
        assert_eq!(tile_bar_tone(false, 20.01), "normal");
        assert_eq!(tile_bar_tone(false, 100.0), "normal");
        assert_eq!(parse_tile_percent("约100%"), Some(100.0));
        assert_eq!(parse_tile_percent("未知"), None);
    }
}

#[cfg(test)]
mod tile_charge_bolt_tests {
    use super::*;

    /// v0.26.13（待发布）：充电设备的绿色闪电图标位于电量槽右侧（固定槽位、与槽同中心、
    /// 右缘对齐内容右边）；本地多边形铺满 10.4×16 网格且非退化。
    #[test]
    fn bolt_slot_layout_and_polygon_bounds() {
        let x1 = 200.0_f32;
        let bar_top = 40.0_f32;
        let bar_h = 5.0_f32;
        let bar_right = tile_bar_right(x1);
        let bw = tile_bolt_width();
        assert!((bw - 10.4 * 10.0 / 16.0).abs() < 1e-5, "bolt width {bw}");
        assert!(
            (x1 - bar_right - bw - TILE_BOLT_GAP).abs() < 1e-4,
            "槽右端到图标左缘 = TILE_BOLT_GAP"
        );
        let (bx, by) = tile_bolt_pos(bar_top, bar_h, x1);
        assert!((bx - bar_right - TILE_BOLT_GAP).abs() < 1e-4, "图标紧挨槽右侧");
        assert!((bx + bw - x1).abs() < 1e-4, "右缘对齐内容右边");
        assert!(
            (by + TILE_BOLT_H * 0.5 - (bar_top + bar_h * 0.5)).abs() < 1e-4,
            "与电量槽同一垂直中心"
        );
        assert!((by - (bar_top - 2.5)).abs() < 1e-4, "10 高 − 5 槽高 → 上下各伸出 2.5 DIP");
        assert!(
            TILE_BOLT_POLY
                .iter()
                .all(|p| p.X >= 0.0 && p.X <= TILE_BOLT_GRID_W && p.Y >= 0.0 && p.Y <= TILE_BOLT_GRID_H),
            "多边形在本地网格内"
        );
        let minx = TILE_BOLT_POLY.iter().map(|p| p.X).fold(f32::INFINITY, f32::min);
        let maxx = TILE_BOLT_POLY.iter().map(|p| p.X).fold(f32::NEG_INFINITY, f32::max);
        let miny = TILE_BOLT_POLY.iter().map(|p| p.Y).fold(f32::INFINITY, f32::min);
        let maxy = TILE_BOLT_POLY.iter().map(|p| p.Y).fold(f32::NEG_INFINITY, f32::max);
        assert_eq!((minx, maxx, miny, maxy), (0.0, 10.4, 0.0, 16.0), "闪电铺满本地网格");
        let mut area2 = 0.0_f32;
        for i in 0..TILE_BOLT_POLY.len() {
            let a = TILE_BOLT_POLY[i];
            let b = TILE_BOLT_POLY[(i + 1) % TILE_BOLT_POLY.len()];
            area2 += a.X * b.Y - b.X * a.Y;
        }
        assert!(area2.abs() > 80.0, "电荷多边形不能退化（并足够粗/实心）；area2={area2}");
        // 只对充电中的设备显示闪电（绘制处 `if tile.charging`）；常规/档位色逻辑不受影响。
        assert_eq!(tile_bar_tone(true, 45.0), "charging");
        assert_eq!(tile_bar_tone(false, 45.0), "normal");
    }
}

#[cfg(test)]
mod battery_glyph_map_tests {
    use super::*;

    /// v0.26.7（待发布）：`slotGlyph: "battery"` 映射到**已有的 Apple 电池字形** `GlyphId::Battery`
    ///（实心胶囊 + 正极；非自创线条/三格）；判别值 5 与 COUNT 14 不变；未知值忽略。
    #[test]
    fn slot_glyph_uses_existing_apple_battery_glyph() {
        assert_eq!(GlyphId::COUNT, 14);
        assert_eq!(GlyphId::ALL.len(), 14);
        assert_eq!(GlyphId::Battery as usize, 5);
        assert_eq!(slot_glyph_for("battery"), Some(GlyphId::Battery));
        assert_eq!(slot_glyph_for("BATTERY"), Some(GlyphId::Battery));
        assert_eq!(slot_glyph_for("battery-line"), None, "不自创线条电池别名");
        assert_eq!(slot_glyph_for("toaster"), None);
        assert_eq!(slot_glyph_for(""), None);
        assert_eq!(GlyphId::for_tab(media_card::PanelTab::Plugins), GlyphId::PluginTile);
    }
}
