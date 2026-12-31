//! 设置窗的**内容与选项**（角色 B）：两个分项、每行的标签/范围/步长/单位/值文本、色调选项、
//! 开机自启开关，以及「改动 → 热生效」的接线。
//!
//! 设计原则：
//! - **只加数据不改布局**：分项/行全部来自本文件的 `SECTIONS` 静态表；`settings_ui.rs`（角色 A
//!   的版面/绘制代码）只按 `Section`/`Row` 数据绘制，不写死任何文案与范围。
//! - 新增分项 = 在 `SECTIONS` 里加一条 `SectionDef`；新增一行 = 在对应 `rows` 里加一条 `RowDef`。
//! - 值文本：可编辑行 `value_text` 留空，靠 `unit` 兜底显示（`unit` 对 pt/%/s 带**前导空格**，
//!   这样壳的 `format!("{value}{unit}")` 正好输出 `340 pt` / `100 %` / `5 s`）；v0.6.1 起可编辑行
//!   还可指定 `format: RowFormat::HalfSec`（半秒步进 → `+1.5 s` / `0.0 s`）；只读行（`RowKind::Info`）
//!   用 `value_text` 给静态文本，超长由壳做中间省略号截断。
//!
//! 单位约定（与 params.rs / settings.rs 一致）：
//! - 尺寸行 = **逻辑像素**，界面写作 `pt`（本产品的约定写法：1 pt ≡ 1 DIP = 1/96 英寸；
//!   150% 缩放下 340 pt 实际占 340×1.5 = 510 device px，**不是**传统 1/72 英寸的磅）。
//! - 材质行（圆角/带宽/色散）是参考面板上的 CSS px / 倍率，数值本身不显示单位，改用标签内的短说明：
//!   `随高` = 该值会随**当前面板高度**等比缩放（参考面板 780×250 / 430×78，见 params.rs）；
//!   `>63仅展开` = 圆角超过 63 后收起胶囊半径被半高夹住、不再变化，只有展开态继续生效
//!   （见 main.rs::apply_material_overrides 与 docs/settings-content-review.md §P2-4）。
//! - 字号缩放以百分比显示（内部 `Settings::font_scale` 是 0.8–1.5）。
//! - 贴边等待以秒显示（`Settings::tuck_delay_secs` 是 2–10，界面 `5 s`；`tuck_delay_ms()` 供岛用）；
//!   永不贴边是开关（`tuck_never`，true = 拖到顶边松手也不缩成顶部细线）。
//!
//! 文案宽度预算（改文案前先量，见文件末尾 `text_fits_slots` 单测 + README §13 实测日志）：
//! v0.10.0 起设置窗改为「双栏卡片 + 紧凑行高」，所有槽位是**字面 DIP**（1 DIP = 1 逻辑像素）：
//! - 卡片内宽 377 DIP（右栏 824 − 两列 + 间距）；行高 44 DIP；
//! - 标签槽 161（Slider）/ 173/109/237（Choice 3/4/2 选项）/ 241（Action）/ 317（Toggle）/ 169（Info）；
//! - 每行新增一行 11 DIP 描述（`desc.*` i18n key），槽位 = 标签同宽（Info 行占满 377−8）；
//! - value 槽 = 56 DIP（Slider）、Info 值槽 = 192 DIP；
//! - 超了壳会把**只读行**做中间省略号截断，普通行直接画不下（被裁掉），所以只能写短句。

use std::sync::{Mutex, OnceLock};

use crate::i18n::{self, Lang};
use crate::plugin::{self, RowAction as PluginRowAction, UiText as PT};
  use crate::settings::{ExpandMode, IconTheme, Settings, UiTheme};
use crate::settings_ui::{self, Row, RowFormat, RowKind, Section};

/// 版本（只读信息行）：唯一来源是 `text::APP_VERSION`（= Cargo.toml 的 `package.version`，
/// 编译期由 `env!("CARGO_PKG_VERSION")` 写入），岛展开态与设置窗共用，**不再写死字面量**，
/// 避免再出现「岛 v0.3 / 设置页 0.3.0」不一致（见 docs/settings-content-review.md §P2-5）。
pub const APP_VERSION: &str = crate::text::APP_VERSION;

// ---------------------------------------------------------------- 字段映射

/// 可编辑行对应的 `Settings` 字段。
/// （`PartialEq/Debug` 只给单测断言行顺序用，不改变行为。）
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Param {
    CollapsedW,
    CollapsedH,
    ExpandedW,
    ExpandedH,
    Radius,
    Band,
    Ca,
    Tone,
    FontPercent,
    /// v0.9.0 字体族（`Settings::font_family`）：Choice 下标 0=系统默认 / 1=微软雅黑 /
    /// 2=思源黑体（未安装置灰）。默认系统默认（= v0.8.2 的 Segoe UI 外观）。
    FontFamily,
    Autostart,
    /// 贴边等待秒数（`Settings::tuck_delay_secs`，2–10）。
    TuckDelay,
    /// 永不贴边开关（`Settings::tuck_never`）。
    TuckNever,
    /// 展开方式（v0.5.3）：0 = 点击展开，1 = 悬停展开（`Settings::expand_mode`）。
    ExpandMode,
    /// 悬停展开延迟秒数（`Settings::hover_expand_secs`，0–8；0 = 碰到立即展开；仅 Hover 模式可操作）。
    HoverExpand,
    /// 展开后自动收起秒数（`Settings::auto_collapse_secs`，0–15；0 = 移出立即收起）。
    AutoCollapse,
    /// v0.5.9：消息页最多显示条数（`Settings::messages_rows`，1–5，默认 3）。
    MessagesRows,
    /// v0.6.8：新消息自动弹出开关（`Settings::auto_pop_notifications`，默认开）。
    AutoPopNotifications,
    /// v0.6.9：自动弹出停留时长秒数（`Settings::auto_pop_secs`，1–10，默认 6）。
    AutoPopSecs,
    /// v0.5.9：媒体页歌词区最多显示行数（`Settings::lyrics_lines`，1–7，默认 3）。
    LyricsLines,
    /// v0.6.13：QQ 独立消息通道（默认开）。
    QqChannel,
    /// v0.6.13：微信独立消息通道（默认开；实验）。
    WeChatChannel,
    /// v0.6.13：通道轮询兜底（默认开）。
    ChannelPollFallback,
    /// v0.6.1：歌词偏移微调（`Settings::lyrics_offset_secs`，-6.0..=6.0 秒，0.5 步进，默认 0）。
    ///
    /// 壳内的参数值是**半秒单位** i32（-12..=12，step 1）；`RowFormat::HalfSec` 显示成
    /// `+1.5 s` / `-2.0 s` / `0.0 s`，写回 Settings 时 ÷2。
    LyricsOffset,
    /// v0.8：帧率上限（`Settings::frame_rate_cap`，外观分区）。
    ///
    /// 壳内是 Choice 下标 i32：0=30 / 1=60 / 2=120 / 3=无上限（跟随岛所在显示器刷新率）；
    /// 写回 Settings 时映射成 `30 / 60 / 120 / 0`。120 档在刷新率 <118Hz 的显示器上置灰不可选
    /// （`choices_disabled` bit2），此时显示值回落 60（与 main 侧实际生效值一致）。
    FrameRate,
    /// v0.9.2 界面语言（`Settings::language`）：Choice 下标 0 = zh-CN / 1 = en-US。
    ///
    /// 切换后**热生效**：全局 `i18n` 语言更新（`main::apply_settings_impl`）→ 设置窗延迟重装
    /// 行数据 + 重绘、岛文字层缓存键 `lang` 变化下一帧重画、托盘菜单每次右键现取。
    Language,
    /// v0.11.0 设置窗界面主题（`Settings::ui_theme`）：Choice 下标 0 = 跟随系统 / 1 = 浅色 / 2 = 深色。
    ///
    /// 只影响设置窗明暗（与岛 `toneMode` 正交）；切换后**热生效**：`main::apply_settings_impl`
    /// 延迟 `settings_ui::request_ui_theme` → 设置窗立即重绘，不丢焦点/滚动位置并落盘。
      UiTheme,
      /// v0.19.0 主题图标（`Settings::icon_theme`）：Choice 下标 0 = 深色（黑底玻璃环）/ 1 = 浅色（白底玻璃环）。
      IconTheme,
      /// v0.13.0：本地推送服务开关（`Settings::push_enabled`，默认开；仅 `127.0.0.1:47891` 回环）。
    PushEnabled,
}

impl Param {
    fn get(self, s: &Settings) -> i32 {
        match self {
            Param::CollapsedW => s.collapsed_w,
            Param::CollapsedH => s.collapsed_h,
            Param::ExpandedW => s.expanded_w,
            Param::ExpandedH => s.expanded_h,
            Param::Radius => s.radius.round() as i32,
            Param::Band => s.band.round() as i32,
            Param::Ca => s.ca.round() as i32,
            // v0.9.1：Choice 下标 0=通透 / 1=深色 / 2=跟随系统（`ToneMode::index`）。
            Param::Tone => s.tone_mode.index(),
            Param::FontPercent => (s.font_scale * 100.0).round() as i32,
            Param::FontFamily => s.font_family.index(),
            Param::Autostart => i32::from(s.autostart),
            Param::TuckDelay => s.tuck_delay_secs as i32,
            Param::TuckNever => i32::from(s.tuck_never),
            // Choice 选中下标：0 = 点击展开，1 = 悬停展开（与 EXPAND_ROWS 的 options 顺序一致）。
            Param::ExpandMode => match s.expand_mode {
                ExpandMode::Click => 0,
                ExpandMode::Hover => 1,
            },
            Param::HoverExpand => s.hover_expand_secs as i32,
            Param::AutoCollapse => s.auto_collapse_secs as i32,
            Param::MessagesRows => s.messages_rows as i32,
            Param::AutoPopNotifications => i32::from(s.auto_pop_notifications),
            Param::AutoPopSecs => s.auto_pop_secs as i32,
            Param::QqChannel => i32::from(s.qq_channel_enabled),
            Param::WeChatChannel => i32::from(s.wechat_channel_enabled),
            Param::ChannelPollFallback => i32::from(s.channel_poll_fallback),
            Param::LyricsLines => s.lyrics_lines as i32,
            // v0.6.1：秒 → 半秒单位（-12..=12），保证 0.5 步进可编辑。
            Param::LyricsOffset => (s.lyrics_offset_secs * 2.0).round() as i32,
            // v0.8：frame_rate_cap（30/60/120/0）→ Choice 下标（0/1/2/3）。
            Param::FrameRate => frame_cap_to_choice(s.frame_rate_cap),
            // v0.9.2：界面语言（`Lang::index` 0/1，与 LANGUAGE_OPTIONS 顺序一致）。
            Param::Language => s.language.index(),
            // v0.11.0：界面主题（`UiTheme::index` 0/1/2，与 UI_THEME_OPTIONS 顺序一致）。
              Param::UiTheme => s.ui_theme.index(),
              // v0.19.0：主题图标（`IconTheme::index` 0/1，与 ICON_THEME_OPTIONS 顺序一致）。
              Param::IconTheme => s.icon_theme.index(),
              Param::PushEnabled => i32::from(s.push_enabled),
        }
    }

    /// 写回 `Settings`（范围夹取由 `main.rs::apply_settings_impl` 统一做）。
    fn set(self, s: &mut Settings, v: i32) {
        match self {
            Param::CollapsedW => s.collapsed_w = v,
            Param::CollapsedH => s.collapsed_h = v,
            Param::ExpandedW => s.expanded_w = v,
            Param::ExpandedH => s.expanded_h = v,
            Param::Radius => s.radius = v as f32,
            Param::Band => s.band = v as f32,
            Param::Ca => s.ca = v as f32,
            Param::Tone => s.tone_mode = crate::settings::ToneMode::from_index(v),
            Param::FontPercent => s.font_scale = v as f32 / 100.0,
            Param::FontFamily => s.font_family = crate::fonts::FontFamily::from_index(v),
            Param::Autostart => s.autostart = v != 0,
            // u32 字段：滑块只会给 2..=10 的非负值，这里再兜一层防负数回绕；
            // 2..=10 的夹取由 Settings::clamp() 统一做。
            Param::TuckDelay => s.tuck_delay_secs = v.max(0) as u32,
            Param::TuckNever => s.tuck_never = v != 0,
            // Choice 只会给 0/1；越界值按「非 0 = Hover」兜底，范围夹取交给 Settings::clamp()。
            Param::ExpandMode => {
                s.expand_mode = if v == 0 { ExpandMode::Click } else { ExpandMode::Hover }
            }
            Param::HoverExpand => s.hover_expand_secs = v.max(0) as u32,
            Param::AutoCollapse => s.auto_collapse_secs = v.max(0) as u32,
            // v0.5.9：u32 字段，滑块只给 1..=5 / 1..=7；范围夹取由 Settings::clamp() 统一做。
            Param::MessagesRows => s.messages_rows = v.max(0) as u32,
            Param::AutoPopNotifications => s.auto_pop_notifications = v != 0,
            Param::AutoPopSecs => s.auto_pop_secs = v.max(0) as u32,
            Param::QqChannel => s.qq_channel_enabled = v != 0,
            Param::WeChatChannel => s.wechat_channel_enabled = v != 0,
            Param::ChannelPollFallback => s.channel_poll_fallback = v != 0,
            Param::LyricsLines => s.lyrics_lines = v.max(0) as u32,
            // v0.6.1：壳内半秒单位 i32 → 秒；范围 -6..=6 与 0.5 吸附由 Settings::clamp() 统一做。
            Param::LyricsOffset => s.lyrics_offset_secs = v as f32 / 2.0,
            // v0.8：Choice 下标（0/1/2/3）→ frame_rate_cap（30/60/120/0）。
            Param::FrameRate => s.frame_rate_cap = choice_to_frame_cap(v),
            // v0.9.2：Choice 下标（0/1）→ 界面语言；越界由 `Lang::from_index` 回落中文。
            Param::Language => s.language = Lang::from_index(v),
            // v0.11.0：Choice 下标（0/1/2）→ 界面主题；越界由 `UiTheme::from_index` 回落 System。
              Param::UiTheme => s.ui_theme = UiTheme::from_index(v),
              // v0.19.0：Choice 下标（0/1）→ 主题图标；越界由 `IconTheme::from_index` 回落深色。
              Param::IconTheme => s.icon_theme = IconTheme::from_index(v),
              Param::PushEnabled => s.push_enabled = v != 0,
        }
    }
}

// ---------------------------------------------------------------- v0.8 帧率档位（纯函数，单测覆盖）

// v0.9.2：Choice / Action 行的中英选项统一放在 `src/i18n.rs` 的 OptionSet 里
// （`i18n::TONE_OPTIONS` / `FONT_OPTIONS` / `FRAME_RATE_OPTIONS` / `EXPAND_OPTIONS` /
// `LANGUAGE_OPTIONS` / `ACTION_*`）。每个 OptionSet 的 zh/en 等长并列，`settings_content` 按
// `Settings::language` 取整片；`text_fits_slots` 双语断言守护宽度（Choice 胶囊可用 56 设计 px：
// 中文「跟随系统」54 px；英文 `Auto` / `No cap` / `Source` 均 <56，`English` 恰好卡满故用 `EN`）。

/// 选项组（Choice / Action 行）；具体文案在 [`crate::i18n::OptionSet`]。
#[derive(Clone, Copy)]
enum RowOptions {
    /// 无选项（Slider / Toggle / Info / Header）。
    None,
    /// Choice / Action 的选项组（按当前语言取 zh/en 整片）。
    Set(&'static i18n::OptionSet),
}

impl RowOptions {
    fn get(self, lang: Lang) -> &'static [&'static str] {
        match self {
            RowOptions::None => &[],
            RowOptions::Set(set) => set.get(lang),
        }
    }

    /// Action 行的动作 key（`options[2]`，中英一致）；非 Action 组返回 None。
    fn action_key(self) -> Option<&'static str> {
        match self {
            RowOptions::Set(set) => set.action_key(),
            RowOptions::None => None,
        }
    }
}

/// `Settings::frame_rate_cap`（30/60/120/0）→ Choice 下标（0/1/2/3）。
///
/// 未知值按 60（下标 1）兜底——`Settings::clamp()` 已把非法值归一，这里只做防御。
fn frame_cap_to_choice(cap: u32) -> i32 {
    match cap {
        30 => 0,
        60 => 1,
        120 => 2,
        0 => 3,
        _ => 1,
    }
}

/// Choice 下标（0/1/2/3）→ `Settings::frame_rate_cap`（30/60/120/0）；越界按 60 兜底。
fn choice_to_frame_cap(choice: i32) -> u32 {
    match choice {
        0 => 30,
        1 => 60,
        2 => 120,
        3 => 0,
        _ => 60,
    }
}

/// 显示器刷新率 < 本值（Hz）时 120 档不可用。
///
/// 用 118 而不是 120：Windows 对 119.88Hz 之类的实际模式会报 119/120 附近的值（避免误判不可用）。
pub(crate) const K_FRAME_RATE_120_MIN_HZ: f64 = 118.0;

/// 当前显示器是否支持 120 档（纯函数，单测可用注入刷新率覆盖）。
pub(crate) fn frame_rate_120_supported(refresh_hz: f64) -> bool {
    refresh_hz >= K_FRAME_RATE_120_MIN_HZ
}

/// 当前（最近一次探测的）岛所在显示器刷新率（Hz）。
///
/// 由 main 在启动 / 显示器拓扑或模式变化时写入；设置窗每次 `install()` 读它生成行数据。
static DISPLAY_REFRESH_CENTIHZ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(12_000);

/// main 侧探测到岛所在显示器刷新率后写入（centi-Hz，便于无锁读写；clamp 到合理范围）。
pub fn set_display_refresh_hz(hz: f64) {
    use std::sync::atomic::Ordering;
    let centi = if hz.is_finite() { (hz * 100.0).round().clamp(0.0, 100_000.0) as u32 } else { 0 };
    DISPLAY_REFRESH_CENTIHZ.store(centi, Ordering::Relaxed);
}

/// 最近一次探测的岛所在显示器刷新率（Hz；0 = 未知）。
pub(crate) fn display_refresh_hz() -> f64 {
    use std::sync::atomic::Ordering;
    DISPLAY_REFRESH_CENTIHZ.load(Ordering::Relaxed) as f64 / 100.0
}

/// 「帧率」行的选项置灰掩码：bit i = 第 i 个选项不可选（见 `Row.choices_disabled`）。
fn frame_rate_choices_disabled(refresh_hz: f64) -> u8 {
    if frame_rate_120_supported(refresh_hz) {
        0
    } else {
        // index 2 = 120
        1u8 << 2
    }
}

/// 「显示器刷新率」只读行的值文本（运行时来源，设置窗每次开窗/热更新时刷新）。
///
/// 静态字符串池按常见刷新率枚举（无法在 `fn() -> &'static str` 里格式化）；
/// 未知值按「是否 ≥118Hz」给通用提示。
fn display_refresh_text(lang: Lang) -> &'static str {
    let hz = display_refresh_hz();
    let centi = (hz * 100.0).round() as i64;
    let key = match centi {
        3_000 => i18n::K_INFO_HZ_30,
        5_000 => i18n::K_INFO_HZ_50,
        6_000 => i18n::K_INFO_HZ_60,
        7_200 => i18n::K_INFO_HZ_72,
        7_500 => i18n::K_INFO_HZ_75,
        9_000 => i18n::K_INFO_HZ_90,
        10_000 => i18n::K_INFO_HZ_100,
        12_000 => i18n::K_INFO_HZ_120,
        14_400 => i18n::K_INFO_HZ_144,
        16_500 => i18n::K_INFO_HZ_165,
        18_000 => i18n::K_INFO_HZ_180,
        24_000 => i18n::K_INFO_HZ_240,
        36_000 => i18n::K_INFO_HZ_360,
        _ if hz >= K_FRAME_RATE_120_MIN_HZ => i18n::K_INFO_HZ_HIGH,
        _ => i18n::K_INFO_HZ_LOW,
    };
    i18n::t_in(lang, key)
}

// ---------------------------------------------------------------- 行/分项定义（纯数据）

/// 一行定义：`param` 为 `None` 且 `kind == RowKind::Info` 时是只读信息行。
#[derive(Clone, Copy)]
pub struct RowDef {
    /// 行标签的 i18n key（v0.9.2 起不再硬编码中文；`rows_for` 按当前语言解析）。
    label: &'static str,
/// v0.10.0：卡片内次要小字描述的 i18n key（11 DIP 灰字；全部 37 行都必须有）。
    desc: &'static str,
    kind: RowKind,
    param: Option<Param>,
    min: i32,
    max: i32,
    step: i32,
    /// 单位文案的 i18n key（pt/%/s 带前导空格；无单位 = `""`）。
    unit: &'static str,
    /// v0.6.1：数值区格式（旧行 `Auto` 保持 `format!("{value}{unit}")` 逐字节不变；
    /// 歌词偏移行用 `HalfSec` 显示 `+1.5 s` / `0.0 s`）。
    format: RowFormat,
    /// 仅 Choice / Action 用；其它行传 [`RowOptions::None`]。
    options: RowOptions,
    /// 仅 Info 用：值文本的运行时来源。
    info: Option<fn(Lang) -> &'static str>,
}

impl RowDef {
    const fn slider(
        param: Param,
        label: &'static str,
        desc: &'static str,
        min: i32,
        max: i32,
        step: i32,
        unit: &'static str,
    ) -> RowDef {
        RowDef {
            label,
            desc,
            kind: RowKind::Slider,
            param: Some(param),
            min,
            max,
            step,
            unit,
            format: RowFormat::Auto,
            options: RowOptions::None,
            info: None,
        }
    }

    /// v0.6.1：半秒步进滑块（壳内参数值 = 0.5 秒单位；显示 `+1.5 s` / `0.0 s`）。
    const fn slider_half_sec(
        param: Param,
        label: &'static str,
        desc: &'static str,
        min: i32,
        max: i32,
        step: i32,
        unit: &'static str,
    ) -> RowDef {
        RowDef {
            label,
            desc,
            kind: RowKind::Slider,
            param: Some(param),
            min,
            max,
            step,
            unit,
            format: RowFormat::HalfSec,
            options: RowOptions::None,
            info: None,
        }
    }
}

/// 分区内小标题分组（v0.6.4，参考 fly-island 设置窗）：
/// 右栏在真实设置行之间插入**非交互小标题行**做分组，不改变行归属、不增删设置项。
#[derive(Clone, Copy)]
pub struct GroupDef {
    /// 小标题的 i18n key（如 `group.material` / `group.position` / `group.about`）。
    pub title: &'static str,
    /// 本组第一行在 `SectionDef::rows` 里的下标（组内行连续）。
    pub start: usize,
}

/// 一个分项定义。
pub struct SectionDef {
    id: &'static str,
    /// 分区标题的 i18n key（左栏导航 + 右栏标题共用）。
    title: &'static str,
    /// 左栏导航图标（v0.6.6：**语义优先** —— 玻璃面板/标尺/上下双箭头/清单/磁铁/文件夹；新 4 枚与旧字形同一套视觉语言，见 `text.rs` v0.6.6 字形段）。
    pub icon: crate::text::GlyphId,
    /// 分区内小标题分组（v0.6.4；按 `start` 升序，覆盖全部行）。
    pub groups: &'static [GroupDef],
    rows: &'static [RowDef],
}

// ================================================================ v0.6.7 行定义（按新 5 分区组织）
//
// 用户需求（2026-12-11）：设置窗合并/重排为 5 个分区（外观 / 操作习惯 / 音乐与媒体 / 通知 / 系统），
// **21 行只搬家、不增删**（v0.6.7）；v0.6.8 新增「新消息自动弹出」、v0.6.9 新增「弹出停留」（共 23 行）。

// ---------------- 1. 外观（材质参数 4 + 尺寸 4 + 位置 1 + 文字 1 = 10 行） ----------------
// 「材质参数」= 原玻璃外观 4 行（直接作用于玻璃 shader 参数：圆角/带宽/色散/色调）。
// 「尺寸」= 原位置与尺寸的 4 个尺寸滑杆；「位置」= 恢复默认位置动作行；「文字」= 字号缩放。
// v0.9.0：「文字」组新增「字体族」Choice（字体族 + 字号缩放 = 2 行）。
  // v0.11.0：「界面」组新增「界面主题」Choice；v0.19.0：新增「主题图标（深色/浅色）」（外观共 15 行）。
static APPEARANCE_ROWS: &[RowDef] = &[
    RowDef::slider(Param::Radius, i18n::K_ROW_RADIUS, i18n::K_DESC_RADIUS, 0, 120, 1, ""),
    RowDef::slider(Param::Band, i18n::K_ROW_BAND, i18n::K_DESC_BAND, 4, 100, 1, ""),
    RowDef::slider(Param::Ca, i18n::K_ROW_CA, i18n::K_DESC_CA, 0, 24, 1, ""),
    RowDef {
        // 「浅色桌面较淡」= 通透档只折射不加色，在浅色背景上几乎隐形（user-guide §10 Q2 的成因）。
        label: i18n::K_ROW_TONE,
        desc: i18n::K_DESC_TONE,
        kind: RowKind::Choice,
        param: Some(Param::Tone),
        min: 0,
        max: 2,
        step: 1,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::Set(&i18n::TONE_OPTIONS),
        info: None,
    },
    RowDef::slider(Param::CollapsedW, i18n::K_ROW_COLLAPSED_W, i18n::K_DESC_COLLAPSED_W, 160, 720, 4, i18n::K_UNIT_PT),
    RowDef::slider(Param::CollapsedH, i18n::K_ROW_COLLAPSED_H, i18n::K_DESC_COLLAPSED_H, 26, 60, 1, i18n::K_UNIT_PT),
    RowDef::slider(Param::ExpandedW, i18n::K_ROW_EXPANDED_W, i18n::K_DESC_EXPANDED_W, 400, 1200, 8, i18n::K_UNIT_PT),
    RowDef::slider(Param::ExpandedH, i18n::K_ROW_EXPANDED_H, i18n::K_DESC_EXPANDED_H, 160, 520, 8, i18n::K_UNIT_PT),
    // v0.4.0 用户需求：一键回到当前显示器工作区顶部正中（防止岛被调乱）。
    // 动作行不映射 `Settings` 字段（param=None）：点击先进入确认态，第二次点击经
    // `on_row_changed(value=1)` 派发；`options` 固定三项 = [待命文字, 确认文字, 动作 key]。
    RowDef {
        label: i18n::K_ROW_RESET,
        desc: i18n::K_DESC_RESET,
        kind: RowKind::Action,
        param: None,
        min: 0,
        max: 0,
        step: 0,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::Set(&i18n::ACTION_RESET),
        info: None,
    },
    // v0.9.0 字体族（「文字」组）：三档 —— 系统默认（默认，= v0.8.2 的 Segoe UI 外观）/
    // 微软雅黑 / 思源黑体。思源黑体未安装时该**单选项置灰**（`Row.choices_disabled` bit2，
    // 见 rows_for 与 fonts::disabled_mask），选项仍显示、点不中、键盘跳过。
    // 文案 4 个汉字（= 54 设计 px < Choice 胶囊可用 56 px），shell 不做自动缩小/换行。
    RowDef {
        label: i18n::K_ROW_FONT_FAMILY,
        desc: i18n::K_DESC_FONT_FAMILY,
        kind: RowKind::Choice,
        param: Some(Param::FontFamily),
        min: 0,
        max: 2,
        step: 1,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::Set(&i18n::FONT_OPTIONS),
        info: None,
    },
    // 字号缩放影响岛内所有文字（原「显示内容」第 1 行，v0.6.7 起归入「文字」组）。
    RowDef::slider(Param::FontPercent, i18n::K_ROW_FONT_SCALE, i18n::K_DESC_FONT_SCALE, 80, 150, 1, i18n::K_UNIT_PERCENT),
    // v0.8 帧率上限（「显示」组）：动画 present 频率 + 抓屏采样频率都按它封顶；
    // 内容重绘另有独立封顶 min(60, 本档)，避免 120 档白烧 CPU（见 main.rs 实现说明）。
    // 120 档在刷新率 <118Hz 的显示器上置灰（choices_disabled bit2）并回落显示 60。
    RowDef {
        label: i18n::K_ROW_FRAME_RATE,
        desc: i18n::K_DESC_FRAME_RATE,
        kind: RowKind::Choice,
        param: Some(Param::FrameRate),
        min: 0,
        max: 3,
        step: 1,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::Set(&i18n::FRAME_RATE_OPTIONS),
        info: None,
    },
    // 只读：当前岛所在显示器刷新率 + 120 档可用性（用户要求「不支持 120Hz」提示可见）。
    RowDef {
        label: i18n::K_ROW_DISPLAY_REFRESH,
        desc: i18n::K_DESC_DISPLAY_REFRESH,
        kind: RowKind::Info,
        param: None,
        min: 0,
        max: 0,
        step: 0,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::None,
        info: Some(display_refresh_text),
    },
    // v0.11.0 界面主题（「界面」组）：只作用于设置窗本身的明暗（与岛玻璃「色调」正交）。
    // 三档：跟随系统（默认；随 Windows 应用模式实时切换）/ 浅色 / 深色；切换热生效并落盘。
      RowDef {
          label: i18n::K_ROW_UI_THEME,
        desc: i18n::K_DESC_UI_THEME,
        kind: RowKind::Choice,
        param: Some(Param::UiTheme),
        min: 0,
        max: 2,
        step: 1,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::Set(&i18n::UI_THEME_OPTIONS),
          info: None,
      },
      // v0.19.0 主题图标（「界面」组）：两套图标都内嵌（深色黑底 v0.18.9 / 浅色白底 v0.18.8）；
      // 只切换托盘图标底板；默认深色（保持升级前外观）；热生效并落盘（JSON `iconTheme`）。
      RowDef {
          label: i18n::K_ROW_ICON_THEME,
          desc: i18n::K_DESC_ICON_THEME,
          kind: RowKind::Choice,
          param: Some(Param::IconTheme),
          min: 0,
          max: 1,
          step: 1,
          unit: "",
          format: RowFormat::Auto,
          options: RowOptions::Set(&i18n::ICON_THEME_OPTIONS),
          info: None,
      },
  ];

/// 外观分组：材质参数(0) / 尺寸(4) / 位置(8) / 文字(9=字体族+字号) / 显示(11=帧率+刷新率) /
  /// 界面(13=界面主题、14=主题图标；v0.11.0 新增界面主题，v0.19.0 新增主题图标)。
static APPEARANCE_GROUPS: &[GroupDef] = &[
    GroupDef { title: i18n::K_GROUP_MATERIAL, start: 0 },
    GroupDef { title: i18n::K_GROUP_SIZE, start: 4 },
    GroupDef { title: i18n::K_GROUP_POSITION, start: 8 },
    GroupDef { title: i18n::K_GROUP_TEXT, start: 9 },
    GroupDef { title: i18n::K_GROUP_DISPLAY, start: 11 },
    GroupDef { title: i18n::K_GROUP_INTERFACE, start: 13 },
];

// ---------------- 2. 操作习惯（展开 2 + 收起 1 + 贴边 2 = 5 行） ----------------
// 「展开」= 展开方式 + 悬停展开延迟（悬停延迟仅 Hover 模式可操作，Click 模式置灰）；
// 「收起」= 展开后自动收起（仅 Hover 模式生效，Click 模式置灰）；
// 「贴边」= 贴边等待 + 永不贴边。
static HABITS_ROWS: &[RowDef] = &[
    RowDef {
        label: i18n::K_ROW_EXPAND_MODE,
        desc: i18n::K_DESC_EXPAND_MODE,
        kind: RowKind::Choice,
        param: Some(Param::ExpandMode),
        min: 0,
        max: 1,
        step: 1,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::Set(&i18n::EXPAND_OPTIONS),
        info: None,
    },
    RowDef::slider(Param::HoverExpand, i18n::K_ROW_HOVER_DELAY, i18n::K_DESC_HOVER_DELAY, 0, 8, 1, i18n::K_UNIT_SEC),
    RowDef::slider(Param::AutoCollapse, i18n::K_ROW_AUTO_COLLAPSE, i18n::K_DESC_AUTO_COLLAPSE, 0, 15, 1, i18n::K_UNIT_SEC),
    // 贴边等待：tuck 拉出后鼠标离开多少秒收回顶部细线（默认 5）；范围 2–10、步长 1。
    RowDef::slider(Param::TuckDelay, i18n::K_ROW_TUCK_DELAY, i18n::K_DESC_TUCK_DELAY, 2, 10, 1, i18n::K_UNIT_SEC),
    // 永不贴边：打开后拖到顶边松手也不缩成顶部细线（默认关）。
    RowDef {
        label: i18n::K_ROW_TUCK_NEVER,
        desc: i18n::K_DESC_TUCK_NEVER,
        kind: RowKind::Toggle,
        param: Some(Param::TuckNever),
        min: 0,
        max: 1,
        step: 1,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::None,
        info: None,
    },
];

/// 操作习惯分组：展开(0) / 收起(2) / 贴边(3)。
static HABITS_GROUPS: &[GroupDef] = &[
    GroupDef { title: i18n::K_GROUP_EXPAND, start: 0 },
    GroupDef { title: i18n::K_GROUP_COLLAPSE, start: 2 },
    GroupDef { title: i18n::K_GROUP_TUCK, start: 3 },
];

// ---------------- 3. 音乐与媒体（歌词 2 行） ----------------
// 歌词区最多显示行数（1..=7，默认 3）+ 歌词偏移（半秒单位 -12..=12，步进 1，显示 ±6.0 s）。
static MEDIA_ROWS: &[RowDef] = &[
    RowDef::slider(Param::LyricsLines, i18n::K_ROW_LYRIC_LINES, i18n::K_DESC_LYRIC_LINES, 1, 7, 1, i18n::K_UNIT_ROWS),
    RowDef::slider_half_sec(Param::LyricsOffset, i18n::K_ROW_LYRIC_OFFSET, i18n::K_DESC_LYRIC_OFFSET, -12, 12, 1, i18n::K_UNIT_SEC),
];

/// 音乐与媒体分组：歌词(0)。
static MEDIA_GROUPS: &[GroupDef] = &[GroupDef { title: i18n::K_GROUP_LYRICS, start: 0 }];

// ---------------- 4. 通知（消息 6 行 + 本地推送 3 行，v0.13.0） ----------------
// 消息页最多显示条数：1..=5，默认 3（Settings::messages_rows）。
// 新消息自动弹出（v0.6.8）：Toggle，默认开（Settings::auto_pop_notifications）。
// 弹出停留（v0.6.9）：1..=10 秒步进 1，默认 6（Settings::auto_pop_secs）；开关关时置灰。
// 展开高仍是**下限**：内容需要更多行时面板才加长；内容不足时留空、不缩小。
static NOTICE_ROWS: &[RowDef] = &[
    RowDef::slider(Param::MessagesRows, i18n::K_ROW_MESSAGE_ROWS, i18n::K_DESC_MESSAGE_ROWS, 1, 5, 1, i18n::K_UNIT_MSGS),
    RowDef {
        label: i18n::K_ROW_AUTO_POP,
        desc: i18n::K_DESC_AUTO_POP,
        kind: RowKind::Toggle,
        param: Some(Param::AutoPopNotifications),
        min: 0,
        max: 1,
        step: 1,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::None,
        info: None,
    },
    RowDef::slider(Param::AutoPopSecs, i18n::K_ROW_POP_STAY, i18n::K_DESC_POP_STAY, 1, 10, 1, i18n::K_UNIT_SEC),
    RowDef {
        label: i18n::K_ROW_QQ_CHANNEL,
        desc: i18n::K_DESC_QQ_CHANNEL,
        kind: RowKind::Toggle,
        param: Some(Param::QqChannel),
        min: 0,
        max: 1,
        step: 1,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::None,
        info: None,
    },
    RowDef {
        label: i18n::K_ROW_WECHAT_CHANNEL,
        desc: i18n::K_DESC_WECHAT_CHANNEL,
        kind: RowKind::Toggle,
        param: Some(Param::WeChatChannel),
        min: 0,
        max: 1,
        step: 1,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::None,
        info: None,
    },
    RowDef {
        label: i18n::K_ROW_CHANNEL_FALLBACK,
        desc: i18n::K_DESC_CHANNEL_FALLBACK,
        kind: RowKind::Toggle,
        param: Some(Param::ChannelPollFallback),
        min: 0,
        max: 1,
        step: 1,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::None,
        info: None,
    },
    // v0.13.0 本地推送 / 扩展接入：开关 + 地址（只读）+ 发送测试通知（单击动作）。
    // 接口：`POST http://127.0.0.1:47891/notify`（详见 `src/push.rs` 与 user-guide「本地推送」）。
    RowDef {
        label: i18n::K_ROW_PUSH_ENABLED,
        desc: i18n::K_DESC_PUSH_ENABLED,
        kind: RowKind::Toggle,
        param: Some(Param::PushEnabled),
        min: 0,
        max: 1,
        step: 1,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::None,
        info: None,
    },
    RowDef {
        label: i18n::K_ROW_PUSH_ADDR,
        desc: i18n::K_DESC_PUSH_ADDR,
        kind: RowKind::Info,
        param: None,
        min: 0,
        max: 0,
        step: 0,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::None,
        info: Some(push_addr_text),
    },
    RowDef {
        label: i18n::K_ROW_PUSH_TEST,
        desc: i18n::K_DESC_PUSH_TEST,
        kind: RowKind::Action,
        param: None,
        min: 0,
        max: 0,
        step: 0,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::Set(&i18n::ACTION_PUSH_TEST),
        info: None,
    },
];

/// 通知分组：消息(0) / 本地推送(6)（v0.13.0）。
static NOTICE_GROUPS: &[GroupDef] = &[
    GroupDef { title: i18n::K_GROUP_MESSAGES, start: 0 },
    GroupDef { title: i18n::K_GROUP_PUSH, start: 6 },
];

// ---------------- 5. 系统（v0.9.2：语言 + 开机自启 + 三条只读/日志 + 导出日志 + 导出设置 + 导入设置，7 行） ----------------

/// 开机自启的注册表值名（`HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run\\MLand`）。
const SYSTEM_ROWS: &[RowDef] = &[
    // v0.9.2 设置个性化（第三批）：界面语言（「通用」组第一行）。
    // 需求：`language` JSON 键、zh-CN 默认 / en-US；切换热生效（设置窗/托盘/岛内静态文案）。
    RowDef {
        label: i18n::K_ROW_LANGUAGE,
        desc: i18n::K_DESC_LANGUAGE,
        kind: RowKind::Choice,
        param: Some(Param::Language),
        min: 0,
        max: 1,
        step: 1,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::Set(&i18n::LANGUAGE_OPTIONS),
        info: None,
    },
    RowDef {
        label: i18n::K_ROW_AUTOSTART,
        desc: i18n::K_DESC_AUTOSTART,
        kind: RowKind::Toggle,
        param: Some(Param::Autostart),
        min: 0,
        max: 1,
        step: 1,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::None,
        info: None,
    },
    RowDef {
        label: i18n::K_ROW_VERSION,
        desc: i18n::K_DESC_VERSION,
        kind: RowKind::Info,
        param: None,
        min: 0,
        max: 0,
        step: 0,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::None,
        info: Some(version_text),
    },
    RowDef {
        label: i18n::K_ROW_LOG_FILE,
        desc: i18n::K_DESC_LOG_FILE,
        kind: RowKind::Info,
        param: None,
        min: 0,
        max: 0,
        step: 0,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::None,
        info: Some(log_path_text),
    },
    // v0.8.2 用户需求：「给我在设置界面里做一个能够导出日志的按钮」——把 mland.log 系列、
    // crash.log 系列、恢复标记、settings.json 与系统信息打成诊断包，并可选择打开导出目录。
    //
    // 动作行契约（见 settings_ui::RowKind::Action）：`options[2]` 是动作 key，内容层在
    // `on_row_changed` 里派发。该 key 属于**单击动作**（`settings_ui::action_is_immediate`），
    // 点一次直接弹文件夹选择框，不需要「再点一次确认」；`options[1]` 仅占位（不显示）。
    RowDef {
        label: i18n::K_ROW_EXPORT_LOGS,
        desc: i18n::K_DESC_EXPORT_LOGS,
        kind: RowKind::Action,
        param: None,
        min: 0,
        max: 0,
        step: 0,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::Set(&i18n::ACTION_EXPORT_LOGS),
        info: None,
    },
    // v0.9.0 设置个性化（第一批 B）：设置导入/导出（JSON）。两行都是**单击动作**
    // （`settings_ui::action_is_immediate` 白名单）——只弹文件选择框，用户可随时取消，
    // 点错无破坏，因此不需要「再点一次确认」；仍归入「关于」组（系统分区仍只有启动/关于两组）。
    RowDef {
        label: i18n::K_ROW_EXPORT_SETTINGS,
        desc: i18n::K_DESC_EXPORT_SETTINGS,
        kind: RowKind::Action,
        param: None,
        min: 0,
        max: 0,
        step: 0,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::Set(&i18n::ACTION_EXPORT_SETTINGS),
        info: None,
    },
    RowDef {
        label: i18n::K_ROW_IMPORT_SETTINGS,
        desc: i18n::K_DESC_IMPORT_SETTINGS,
        kind: RowKind::Action,
        param: None,
        min: 0,
        max: 0,
        step: 0,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::Set(&i18n::ACTION_IMPORT_SETTINGS),
        info: None,
    },
    // v0.27.0：应用内在线更新（状态 Info + 动作按钮；按钮点击后后台检查/下载并弹确认框）。
    RowDef {
        label: i18n::K_ROW_UPDATE_STATUS,
        desc: i18n::K_DESC_UPDATE_STATUS,
        kind: RowKind::Info,
        param: None,
        min: 0,
        max: 0,
        step: 0,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::None,
        info: Some(updater_status_text),
    },
    RowDef {
        label: i18n::K_ROW_UPDATE_NOW,
        desc: i18n::K_DESC_UPDATE_NOW,
        kind: RowKind::Action,
        param: None,
        min: 0,
        max: 0,
        step: 0,
        unit: "",
        format: RowFormat::Auto,
        options: RowOptions::Set(&i18n::ACTION_UPDATE_NOW),
        info: None,
    },
];

/// 系统分组：通用(0=语言) / 启动(1=开机自启) / 关于(2=版本/日志/导出日志/导出设置/导入设置)。
static SYSTEM_GROUPS: &[GroupDef] = &[
    GroupDef { title: i18n::K_GROUP_GENERAL, start: 0 },
    GroupDef { title: i18n::K_GROUP_STARTUP, start: 1 },
    GroupDef { title: i18n::K_GROUP_ABOUT, start: 2 },
];

// ---------------- 分项总表（v0.6.7：5 个独立导航分区 + 3 个 DLC 占位） ----------------

/// 左栏分项（v0.6.7 起 **5 项**）：外观 / 操作习惯 / 音乐与媒体 / 通知 / 系统。
///
/// 用户需求：玻璃外观+位置与尺寸+显示内容(字号) 合并为「外观」；展开与收起+贴边行为 合并为
/// 「操作习惯」；新起「音乐与媒体」（歌词 2 行）与「通知」（v0.6.9 起消息行；v0.13.0 增「本地推送」3 行）。
///
/// `id` 的用途与影响面（不变）：
/// - `settings_ui::set_rows(id, …)` 用它把行数据挂到分项上；
/// - `settings_ui::on_row_changed(section_id, …)` 回调把 `id` 原样传回，本文件据此查 `SECTIONS`
///   再经 `def_row_index`（显示下标→rows 下标）找 `Param`；
/// - 日志 `settings section="…"` 里打印它（便于排查）；
/// - **不参与持久化**：`settings.json` 存的是参数字段，不存分项 id/行序号。
pub static SECTIONS: &[SectionDef] = &[
    // v0.6.7：语义优先 + 黑白扁平 tile 图标（用户 3 张参考图）：
    // 外观=对比度 tile、操作习惯=手势 tile、音乐与媒体=音符、通知=铃铛时钟 tile、系统=文件夹。
    SectionDef {
        id: "appearance",
        title: i18n::K_SEC_APPEARANCE,
        icon: crate::text::GlyphId::AppearanceTile,
        groups: APPEARANCE_GROUPS,
        rows: APPEARANCE_ROWS,
    },
    SectionDef {
        id: "habits",
        title: i18n::K_SEC_HABITS,
        icon: crate::text::GlyphId::GestureTile,
        groups: HABITS_GROUPS,
        rows: HABITS_ROWS,
    },
    SectionDef {
        id: "media",
        title: i18n::K_SEC_MEDIA,
        icon: crate::text::GlyphId::DoubleNote,
        groups: MEDIA_GROUPS,
        rows: MEDIA_ROWS,
    },
    SectionDef {
        id: "notice",
        title: i18n::K_SEC_NOTICE,
        icon: crate::text::GlyphId::BellClockTile,
        groups: NOTICE_GROUPS,
        rows: NOTICE_ROWS,
    },
    SectionDef {
        id: "system",
        title: i18n::K_SEC_SYSTEM,
        icon: crate::text::GlyphId::Folder,
        groups: SYSTEM_GROUPS,
        rows: SYSTEM_ROWS,
    },
];

/// 左栏顶部项目名。
pub const PROJECT_NAME: &str = "MLand";

// ---------------------------------------------------------------- 只读信息行的值

fn version_text(_lang: Lang) -> &'static str {
    APP_VERSION
}

fn updater_status_text(lang: Lang) -> &'static str {
    crate::updater::status_text(lang)
}

/// 日志文件路径：`<exe 所在目录>\mland.log`（与 util::init_log 一致）。
/// 只在第一次取用时算一次并常驻；壳用中间省略号截断显示。
fn log_path_text(_lang: Lang) -> &'static str {
    static PATH: OnceLock<String> = OnceLock::new();
    PATH.get_or_init(|| {
        let dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .unwrap_or_default();
        dir.join("mland.log").display().to_string()
    })
    .as_str()
}

/// 本地推送地址（v0.13.0）：仅回环；默认 `127.0.0.1:47891`，`MLAND_PUSH_PORT` 覆盖时显示实际端口
/// （与 `push server listening` 日志 / `GET /health` 的 `port` 一致；首次取值后缓存）。
fn push_addr_text(_lang: Lang) -> &'static str {
    if crate::push::push_port() == crate::push::K_PUSH_PORT {
        return crate::push::K_PUSH_ADDR;
    }
    static ADDR: OnceLock<String> = OnceLock::new();
    ADDR.get_or_init(|| format!("127.0.0.1:{}", crate::push::push_port()))
        .as_str()
}

// ---------------------------------------------------------------- 数据 → 壳

/// 右栏显示项（v0.6.4）：小标题行 or 真实设置行（真实行带它在 `def.rows` 里的下标）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DisplayItem {
    /// 分区内小标题（非交互行；壳里是 `RowKind::Header`）。
    Header(&'static str),
    /// 真实设置行：`SectionDef::rows` 下标。
    Row(usize),
}

/// 某分区的「显示顺序」：按 `groups` 把用 `GroupDef::start` 声明的小标题插到对应行之前。
///
/// 这是 `rows_for`（生成壳行）与 `on_row_changed`（显示下标 → `RowDef` 下标）**共用的唯一映射源**，
/// 保证「加小标题后侧值回调仍落到正确行」。
fn display_items(def: &SectionDef) -> Vec<DisplayItem> {
    let mut out = Vec::with_capacity(def.rows.len() + def.groups.len());
    let mut g = 0usize;
    for i in 0..def.rows.len() {
        while g < def.groups.len() && def.groups[g].start == i {
            out.push(DisplayItem::Header(def.groups[g].title));
            g += 1;
        }
        out.push(DisplayItem::Row(i));
    }
    // 末尾 group（start == rows.len()）理论上不存在；防御性输出，避免静默丢标题。
    while g < def.groups.len() {
        out.push(DisplayItem::Header(def.groups[g].title));
        g += 1;
    }
    out
}

/// 壳行下标（含小标题行）→ `SectionDef::rows` 下标；小标题行返回 None。
fn def_row_index(def: &SectionDef, display_index: usize) -> Option<usize> {
    match display_items(def).get(display_index) {
        Some(DisplayItem::Row(i)) => Some(*i),
        _ => None,
    }
}

/// 按当前 `Settings` 生成某个分项的 `Row` 列表（v0.6.4：小标题行以 `RowKind::Header` 插入，
/// 显示下标与 `def.rows` 下标通过 [`def_row_index`] 映射）。
fn rows_for(def: &SectionDef, s: &Settings) -> Vec<Row> {
    // v0.9.2：按当前语言解析所有文案（header/标签/单位/选项）；不依赖全局 `i18n::lang()`，
    // 保证单测可用 `Settings::language` 注入两种语言（纯函数）。
    let lang = s.language;
    display_items(def)
        .into_iter()
        .map(|item| match item {
            DisplayItem::Header(title) => Row {
                kind: RowKind::Header,
                label: i18n::t_in(lang, title),
                desc: "",
                unit: "",
                min: 0,
                max: 0,
                step: 0,
                value: 0,
                value_text: "",
                format: RowFormat::Auto,
                options: &[],
                disabled: false,
                choices_disabled: 0,
            },
            DisplayItem::Row(i) => {
                let r = &def.rows[i];
                // v0.8：帧率行——120 档在刷新率 <118Hz 的显示器上置灰不可选；若配置里存的是 120
                // 而当前显示器不支持，显示值回落 60（= main 侧实际生效值，避免"显示 120 实际 60"）。
                let mut value = r.param.map(|p| p.get(s)).unwrap_or(0);
                let mut choices_disabled = 0u8;
                if r.param == Some(Param::FrameRate) {
                    let hz = display_refresh_hz();
                    choices_disabled = frame_rate_choices_disabled(hz);
                    if value == 2 && !frame_rate_120_supported(hz) {
                        value = 1;
                    }
                }
                // v0.9.0 字体族：思源黑体未安装 → bit2 置灰（选项保留，点不中/键盘跳过）；
                // 存储档位在本机不可用（例如配置来自装过思源的机器）→ 显示回退后的实际档位，
                // 避免「显示思源黑体、实际回退雅黑」的错位（同 v0.8 帧率 120 的显示回落）。
                if r.param == Some(Param::FontFamily) {
                    choices_disabled = crate::fonts::disabled_mask();
                    value = crate::fonts::display_index(s.font_family);
                }
                Row {
                    kind: r.kind,
                    label: i18n::t_in(lang, r.label),
                    desc: i18n::t_in(lang, r.desc),
                    unit: unit_text(r, lang),
                    min: r.min,
                    max: r.max,
                    step: r.step,
                    value,
                    value_text: r
                        .info
                        .map(|f| f(lang))
                        .unwrap_or_else(|| value_text_for(r, s)),
                    format: r.format,
                    options: r.options.get(lang),
                    disabled: row_disabled(r, s),
                    choices_disabled,
                }
            }
        })
        .collect()
}

/// 依据当前设置决定某行是否置灰不可操作（v0.5.3）：
/// Click 展开模式下「悬停展开延迟」没有意义 → 置灰（保持布局稳定，不隐藏）；
/// 「展开后自动收起」只在 Hover 模式有意义（Click 模式不做自动收回）→ Click 下同样置灰。
fn row_disabled(r: &RowDef, s: &Settings) -> bool {
    if matches!(r.param, Some(Param::AutoPopSecs)) {
        // v0.6.9：自动弹出关闭时「弹出停留」无意义 → 置灰（保持布局稳定，不隐藏）。
        return !s.auto_pop_notifications;
    }
    matches!(r.param, Some(Param::HoverExpand) | Some(Param::AutoCollapse))
        && s.expand_mode == ExpandMode::Click
}

/// 行值文本：默认空串（壳用 `value + unit` 兜底）。
/// - 「悬停展开延迟」= 0 时显示「立即」（0 = 碰到立即展开，不是 0 秒）；
/// - 「展开后自动收起」= 0 时显示「立即」（0 = 移出立即收，不是「不收起」）。
fn value_text_for(r: &RowDef, s: &Settings) -> &'static str {
    match r.param {
        Some(Param::HoverExpand) if s.hover_expand_secs == 0 => {
            i18n::t_in(s.language, i18n::K_VAL_NOW)
        }
        Some(Param::AutoCollapse) if s.auto_collapse_secs == 0 => {
            i18n::t_in(s.language, i18n::K_VAL_NOW)
        }
        _ => "",
    }
}

/// 单位文案（RowDef 里存 i18n key；无单位 = `""`）。
fn unit_text(r: &RowDef, lang: Lang) -> &'static str {
    if r.unit.is_empty() {
        ""
    } else {
        i18n::t_in(lang, r.unit)
    }
}

// ---------------------------------------------------------------- 对外入口

/// 内容装配入口（`settings.rs::install_ui_content()` 调用；`settings_ui::open()` 每次开窗前都会先调）。
///
/// 每次开窗都按当前 `Settings` 重铺分项与行、重装 `on_row_changed` 回调：
/// `settings_ui::open()` 会把回调从 PENDING 里 `take()`，窗口销毁后回调随之释放，
/// 关窗再开必须重装（known issue，见 README §13）。
pub fn install() {
    let s = crate::app_settings();
    let lang = s.language;
    settings_ui::set_project_name(PROJECT_NAME);
    // v0.9.0 字体族：设置窗所有文字跟随「设置 → 外观 → 文字 → 字体族」（缺字体回退链见 fonts.rs）。
    // 开窗前调用 = 只存 PENDING（窗口创建时消费）；窗口已开着 = 立即重建格式（导入设置后的刷新路径）。
    settings_ui::set_font_family(crate::fonts::resolved_name(s.font_family));
    let sections: Vec<Section> = SECTIONS
        .iter()
        .map(|d| Section { id: d.id, title: i18n::t_in(lang, d.title), icon: d.icon })
        .chain(std::iter::once(Section {
            id: "plugins",
            title: plugin::ui(lang, PT::SecTitle),
            icon: crate::text::GlyphId::PluginTile,
        }))
        .collect();
    // v0.11.0：批量重铺（set_sections + 5×set_rows）期间不逐次重绘——否则一次刷新会触发 6 次全量
    // D2D 帧（语言切换/置灰刷新时会卡 ~100ms 并把正在进行的开关/Choice 过渡挤掉）；批量结束统一重绘 1 次。
    settings_ui::begin_content_batch();
    settings_ui::set_sections(sections);
    for def in SECTIONS {
        settings_ui::set_rows(def.id, rows_for(def, &s));
    }
    // v0.18.0：第 6 个分区「插件中心」——动态行（已安装/可下载/开发/管理）。
    let (p_rows, p_actions) = plugin_center_rows(lang);
    if let Ok(mut g) = PLUGIN_ACTIONS.lock() {
        *g = p_actions;
    }
    settings_ui::set_rows("plugins", p_rows);
    settings_ui::end_content_batch();
    settings_ui::on_row_changed(on_row_changed);
}

/// 壳回调：某行被用户改动 → 写回 Settings → 既有热生效路径（clamp + 存盘 + 岛重排/材质/字号/色调/自启）。
fn on_row_changed(section_id: &str, row_index: usize, new_value: i32) {
    if section_id == "plugins" {
        handle_plugin_row(row_index, new_value);
        return;
    }
    let Some(def) = SECTIONS.iter().find(|d| d.id == section_id) else {
        crate::logline!("settings content: unknown section id={section_id}");
        return;
    };
    // v0.6.4：壳发来的是**显示下标**（含小标题行）。小标题行非交互、壳不会为它发事件；
    // 这里再兜一层，并映射到 `SectionDef::rows` 的真实下标（侧值回调/动作行定位与拆分组前一致）。
    let Some(def_index) = def_row_index(def, row_index) else {
        crate::logline!(
            "settings content: section={} display_index={} is header (ignored)",
            section_id,
            row_index
        );
        return;
    };
    let Some(row) = def.rows.get(def_index) else {
        crate::logline!(
            "settings content: section={} row_index={} out of range",
            section_id,
            row_index
        );
        return;
    };
    // 动作行（v0.4.0「恢复默认位置」）：不写 Settings 字段，按 options[2] 的动作 key 派发。
    // 壳保证只有用户完成「第二次点击确认」才会发这条事件（value 固定 1）；第一次点击只 arm、不回调。
    if row.kind == RowKind::Action {
        let key = row.options.action_key().unwrap_or("");
        crate::logline!(
            "settings action fired key={} section={} id={} index={} def_index={}",
            key,
            i18n::t_in(Lang::Zh, def.title),
            section_id,
            row_index,
            def_index
        );
        match key {
            "reset-pos" => reset_position_to_default(),
            "export-logs" => crate::log_export::run_export_ui(crate::settings_ui::window_handle()),
            "export-settings" => crate::settings_io::run_export_ui(crate::settings_ui::window_handle()),
            "import-settings" => crate::settings_io::run_import_ui(crate::settings_ui::window_handle()),
            "push-test" => crate::push::send_test_push(),
            "update-now" => crate::updater::manual_update_action(),
            other => crate::logline!("settings action unknown key={:?} (ignored)", other),
        }
        return;
    }
    let Some(param) = row.param else {
        // Info 行只读：壳不会为它发事件；这里再兜一层，保证不会误改。
        return;
    };
    // v0.8：帧率行 120 档在 <118Hz 显示器上置灰不可选——壳已在命中/键盘层拦截，这里再兜一层
    // （配置/测试直接派发也拒绝），避免存进一个当前无法生效的档位。
    if param == Param::FrameRate && new_value == 2 && !frame_rate_120_supported(display_refresh_hz()) {
        crate::logline!(
            "settings frame rate ignored (120 unsupported on display {:.0}Hz) value={}",
            display_refresh_hz(),
            new_value
        );
        return;
    }
    // v0.9.0 字体族：思源黑体未安装时壳已置灰点不中，这里再兜一层（测试/直接派发也拒绝），
    // 避免存进一个本机无法生效的档位。
    if param == Param::FontFamily
        && (new_value < 0 || new_value > 2)
    {
        crate::logline!("settings font family ignored (invalid index) value={}", new_value);
        return;
    }
    if param == Param::FontFamily
        && (crate::fonts::disabled_mask() & (1u8 << new_value)) != 0
    {
        crate::logline!(
            "settings font family ignored (unavailable on this machine) value={} mask=0x{:02X}",
            new_value,
            crate::fonts::disabled_mask()
        );
        return;
    }
    let mut s = crate::app_settings();
    if param.get(&s) == new_value {
        // 松手时壳会补发一次最终值：值没变就跳过，避免重复写盘/重复日志。
        return;
    }
    param.set(&mut s, new_value);
    crate::apply_settings_from_ui(s);
}

/// 动作行「恢复默认位置」的实现（按钮第二次点击 → on_row_changed 派发到这里的唯一入口）：
/// 把岛移到**当前显示器工作区顶部正中**并保存位置；具体动作/日志在 main.rs（那里才能拿到 anchor
/// 与显示器工作区）。做一层函数包装是为了让 `SECTIONS` 保持纯数据 + key 派发，便于以后加动作。
fn reset_position_to_default() {
    crate::reset_position_to_default();
}

/// v0.10.0 验收钩子（debug only）：`--test-settings-rows <section>:<n>` 给该分区追加 n 行滑杆。
///
/// 只用于截「滚动到底 / 滚动条」图（正常 5 个分区在 1088×672 视口内一屏放下、无滚动条）；
/// release 构建不编译此函数（main 侧也只在 debug 分支调用，并记 ignored 日志）。
#[cfg(debug_assertions)]
pub fn inject_test_rows(section_id: &str, extra: usize) {
    let Some(def) = SECTIONS.iter().find(|d| d.id == section_id) else {
        crate::logline!("test hook: --test-settings-rows unknown section={section_id}");
        return;
    };
    let mut rows = Vec::with_capacity(extra);
    for k in 0..extra {
        rows.push(Row {
            kind: RowKind::Slider,
            label: "滚动验证行",
            desc: "仅验收用（debug only）",
            unit: "",
            min: 0,
            max: 100,
            step: 1,
            value: ((k * 7) % 100) as i32,
            value_text: "",
            format: RowFormat::Auto,
            options: &[],
            disabled: false,
            choices_disabled: 0,
        });
    }
    crate::logline!(
        "test hook: --test-settings-rows section={} injected={} (debug only)",
        def.id,
        extra
    );
    crate::settings_ui::append_test_rows(def.id, rows);
}

// ================================================================ v0.18.0 插件中心（第 6 分区，动态行）

/// 插件中心动态行 → 动作映射（下标 = 显示行下标，含 Header/Info 占位 None）。
static PLUGIN_ACTIONS: Mutex<Vec<Option<PluginRowAction>>> = Mutex::new(Vec::new());

fn leak_static(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

fn clip_chars(s: &str, n: usize) -> String {
    let mut out: String = s.chars().take(n).collect();
    if s.chars().count() > n {
        out.push('…');
    }
    out
}

fn human_size(n: u64) -> String {
    if n == 0 {
        "-".to_string()
    } else if n < 1024 {
        format!("{} B", n)
    } else {
        format!("{:.1} KB", n as f64 / 1024.0)
    }
}

fn p_row(
    kind: RowKind,
    label: &'static str,
    desc: &'static str,
    value: i32,
    value_text: &'static str,
    options: &'static [&'static str],
    disabled: bool,
) -> Row {
    Row {
        kind,
        label,
        desc,
        unit: "",
        min: 0,
        max: 0,
        step: 0,
        value,
        value_text,
        format: RowFormat::Auto,
        options,
        disabled,
        choices_disabled: 0,
    }
}

fn p_header(lang: Lang, t: PT) -> Row {
    p_row(RowKind::Header, plugin::ui(lang, t), "", 0, "", &[], false)
}

fn p_info(lang: Lang, label: PT, value: String) -> Row {
    p_row(RowKind::Info, plugin::ui(lang, label), "", 0, leak_static(value), &[], false)
}

fn p_toggle(_lang: Lang, label: String, desc: String, on: bool) -> Row {
    p_row(
        RowKind::Toggle,
        leak_static(clip_chars(&label, 22)),
        leak_static(clip_chars(&desc, 28)),
        on as i32,
        "",
        &[],
        false,
    )
}

  fn p_action(btn: &'static str, label: String, desc: String, key: String, disabled: bool) -> Row {
      // options 必须是 &'static [&'static str]（壳的 Row 设计）；键含插件 id → 泄漏少量短字符串。
      let opts: &'static [&'static str] = Box::leak(vec![btn, btn, leak_static(key)].into_boxed_slice());
      p_row(
          RowKind::Action,
          leak_static(clip_chars(&label, 22)),
          leak_static(clip_chars(&desc, 30)),
          0,
          "",
          opts,
          disabled,
      )
  }

  /// v0.26.3：并排双动作按钮行（插件中心「功能区顺序」的上移/下移合并到一行）。
  /// `options = [上移文字, 下移文字, 上移 key, 下移 key]`；`choices_disabled` bit0/bit1 分别置灰。
  fn p_action_pair(
      first_label: &'static str,
      second_label: &'static str,
      label: String,
      desc: String,
      first_key: String,
      second_key: String,
      first_disabled: bool,
      second_disabled: bool,
  ) -> Row {
      let opts: &'static [&'static str] = Box::leak(
          vec![
              first_label,
              second_label,
              leak_static(first_key),
              leak_static(second_key),
          ]
          .into_boxed_slice(),
      );
      let mut row = p_row(
          RowKind::ActionPair,
          leak_static(clip_chars(&label, 20)),
          leak_static(clip_chars(&desc, 24)),
          0,
          "",
          opts,
          false,
      );
      row.choices_disabled =
          (if first_disabled { 1 } else { 0 }) | (if second_disabled { 2 } else { 0 });
      row
  }

fn plugin_status_text(lang: Lang, v: &plugin::PluginView) -> String {
    let base = match v.status {
        "running" => plugin::ui(lang, PT::StatusRunning),
        "disabled" => plugin::ui(lang, PT::StatusDisabled),
        "exited" => plugin::ui(lang, PT::StatusExited),
        "failed" => plugin::ui(lang, PT::StatusFailed),
        _ => plugin::ui(lang, PT::StatusUnknown),
    };
    if v.status_extra.is_empty() {
        base.to_string()
    } else {
        format!("{} · {}", base, clip_chars(&v.status_extra, 22))
    }
}

/// 生成「插件中心」动态行 + 动作映射（与显示行下标一一对应；Header/Info 为 None）。
fn plugin_center_rows(lang: Lang) -> (Vec<Row>, Vec<Option<PluginRowAction>>) {
    let views = plugin::installed_views();
    let catalog = plugin::catalog_entries();
    let mut rows: Vec<Row> = Vec::new();
    let mut acts: Vec<Option<PluginRowAction>> = Vec::new();
    macro_rules! add {
        ($r:expr, $a:expr) => {{
            rows.push($r);
            acts.push($a);
        }};
    }

      // ---- v0.22.0：功能区顺序（4 内置 + 已启用 slot 插件，统一顺序；每项上移/下移，边界置灰）
      // v0.26.3：上移/下移合并到同一行（RowKind::ActionPair：右侧两个并排胶囊；首项上移置灰、末项下移置灰）。
      // 每项只占一行：标签为「序号/总数 名称」，描述为「功能区顺序 序号/总数」。
      add!(p_header(lang, PT::GroupTabOrder), None);
      let tabs = plugin::ordered_tabs();
      let ntabs = tabs.len();
      for (i, t) in tabs.iter().enumerate() {
          // 列宽：两个 84 DIP 胶囊 + 6 DIP 间距后，标签/描述槽约 187 DIP → tab 名最多 8 字符（超出 …）。
          let short = clip_chars(&t.label, 8);
          let label = format!("{}/{} {}", i + 1, ntabs, short);
          let desc = format!("{} {}/{}", plugin::ui(lang, PT::GroupTabOrder), i + 1, ntabs);
          add!(
              p_action_pair(
                  plugin::ui(lang, PT::TabUp),
                  plugin::ui(lang, PT::TabDown),
                  label,
                  desc,
                  format!("plugin:tab-up:{}", t.token),
                  format!("plugin:tab-down:{}", t.token),
                  i == 0,
                  i + 1 == ntabs
              ),
              Some(PluginRowAction::TabMove { token: t.token.clone() })
          );
      }

    // ---- 已安装插件
    add!(p_header(lang, PT::GroupInstalled), None);
    if views.is_empty() {
        add!(p_info(lang, PT::Tip, plugin::ui(lang, PT::EmptyInstalled).to_string()), None);
    }
    for v in &views {
        let label = format!("{}  v{}", v.name, v.version);
        // 状态放最前（否则描述截断后状态被挤掉）：运行中 · 描述 · 作者
        let mut parts: Vec<String> = Vec::new();
        parts.push(plugin_status_text(lang, v));
          // v0.26.0：角色徽标 —— 增强（并入内置页，不占 tab）/ 独立（功能区 tab）。
          if let Some(target) = &v.enhances {
              parts.push(if target == "clipboard" {
                  plugin::ui(lang, PT::EnhanceClipboard).to_string()
              } else {
                  plugin::ui(lang, PT::SlotBadge).to_string()
              });
          } else if v.slot {
              parts.push(plugin::ui(lang, PT::SlotBadge).to_string());
          }
        if !v.description.is_empty() {
            parts.push(clip_chars(&v.description, 20));
        }
        if !v.author.is_empty() {
            parts.push(clip_chars(&v.author, 10));
        }
        add!(
            p_toggle(lang, label, parts.join(" · "), v.enabled),
            Some(PluginRowAction::Toggle(v.id.clone()))
        );
        // v0.22.0：带 slotIcon 的插件 → 「图标主题适配：自动/原图」开关（独立 RowAction，不改启用状态）。
        if v.has_slot_icon {
            let ilabel = format!(
                "{}：{}",
                plugin::ui(lang, PT::IconAdaptLabel),
                if v.icon_adapt {
                    plugin::ui(lang, PT::IconAdaptAuto)
                } else {
                    plugin::ui(lang, PT::IconAdaptOriginal)
                }
            );
            add!(
                p_toggle(
                    lang,
                    ilabel,
                    plugin::ui(lang, PT::IconAdaptHint).to_string(),
                    v.icon_adapt
                ),
                Some(PluginRowAction::ToggleIconAdapt(v.id.clone()))
            );
        }
        for c in &v.commands {
            let clabel = format!("{}：{}", plugin::ui(lang, PT::RunCmd), clip_chars(&c.name, 16));
            let cdesc = if c.desc.is_empty() {
                v.name.clone()
            } else {
                format!("{} · {}", clip_chars(&v.name, 10), c.desc)
            };
            add!(
                p_action(
                    plugin::ui(lang, PT::RunCmd),
                    clabel,
                    cdesc,
                    format!("plugin:run:{}:{}", v.id, c.id),
                    !v.enabled
                ),
                Some(PluginRowAction::RunCommand(v.id.clone(), c.id.clone()))
            );
        }
        let rlabel = format!("{}「{}」", plugin::ui(lang, PT::Remove), clip_chars(&v.name, 16));
        add!(
            p_action(
                plugin::ui(lang, PT::Remove),
                rlabel,
                plugin::ui(lang, PT::RemoveDesc).to_string(),
                format!("plugin:remove:{}", v.id),
                false
            ),
            Some(PluginRowAction::Remove(v.id.clone()))
        );
    }

    // ---- 可下载插件
    add!(p_header(lang, PT::GroupDownload), None);
    let mut any_cat = false;
    for e in catalog.iter().take(16) {
        if let Some(v) = views.iter().find(|v| v.id == e.id) {
            if v.version == e.version {
                continue; // 同版本已安装：不再占一行
            }
        }
        any_cat = true;
        let label = format!("{} {} v{}", plugin::ui(lang, PT::Download), clip_chars(&e.name, 18), e.version);
        // 动作行按钮占右侧；描述只放「一句短描述 · 大小」，来源见「插件源」信息行 / 日志。
        let mut parts: Vec<String> = Vec::new();
        if !e.description.is_empty() {
            parts.push(clip_chars(&e.description, 18));
        }
        parts.push(human_size(e.size));
        add!(
            p_action(
                plugin::ui(lang, PT::Download),
                label,
                parts.join(" · "),
                format!("plugin:download:{}", e.id),
                false
            ),
            Some(PluginRowAction::Download(e.clone()))
        );
    }
    if !any_cat {
        add!(p_info(lang, PT::Tip, plugin::ui(lang, PT::EmptyCatalog).to_string()), None);
    }

    // ---- 插件开发
    add!(p_header(lang, PT::GroupDev), None);
    add!(
        p_action(
            plugin::ui(lang, PT::ShortImport),
            plugin::ui(lang, PT::Import).to_string(),
            plugin::ui(lang, PT::ImportDesc).to_string(),
            "plugin:import".to_string(),
            false
        ),
        Some(PluginRowAction::Import)
    );
    add!(
        p_action(
            plugin::ui(lang, PT::ShortImport),
            plugin::ui(lang, PT::ImportFolder).to_string(),
            plugin::ui(lang, PT::ImportFolderDesc).to_string(),
            "plugin:import-folder".to_string(),
            false
        ),
        Some(PluginRowAction::ImportFolder)
    );
    add!(
        p_action(
            plugin::ui(lang, PT::ShortOpen),
            plugin::ui(lang, PT::OpenDocs).to_string(),
            plugin::ui(lang, PT::OpenDocsDesc).to_string(),
            "plugin:open-docs".to_string(),
            false
        ),
        Some(PluginRowAction::OpenDocs)
    );
    add!(
        p_action(
            plugin::ui(lang, PT::ShortOpen),
            plugin::ui(lang, PT::OpenSdk).to_string(),
            plugin::ui(lang, PT::OpenSdkDesc).to_string(),
            "plugin:open-sdk".to_string(),
            false
        ),
        Some(PluginRowAction::OpenSdk)
    );
    add!(
        p_action(
            plugin::ui(lang, PT::ShortExport),
            plugin::ui(lang, PT::ExportTpl).to_string(),
            plugin::ui(lang, PT::ExportTplDesc).to_string(),
            "plugin:export-template".to_string(),
            false
        ),
        Some(PluginRowAction::ExportTemplate)
    );
    add!(p_info(lang, PT::InfoDir, plugin::plugins_root().display().to_string()), None);
    add!(p_info(lang, PT::InfoApi, plugin::ui(lang, PT::InfoApiValue).to_string()), None);
    add!(p_info(lang, PT::InfoSource, plugin::sources_summary()), None);

    // ---- 管理
    add!(p_header(lang, PT::GroupManage), None);
    add!(
        p_action(
            plugin::ui(lang, PT::ShortRescan),
            plugin::ui(lang, PT::Rescan).to_string(),
            plugin::ui(lang, PT::RescanDesc).to_string(),
            "plugin:rescan".to_string(),
            false
        ),
        Some(PluginRowAction::Rescan)
    );
    add!(
        p_action(
            plugin::ui(lang, PT::ShortOpen),
            plugin::ui(lang, PT::OpenDir).to_string(),
            plugin::ui(lang, PT::OpenDirDesc).to_string(),
            "plugin:open-dir".to_string(),
            false
        ),
        Some(PluginRowAction::OpenDir)
    );

    (rows, acts)
}

fn fill1(tpl: &str, arg: &str) -> String {
    tpl.replace("{}", arg)
}

/// v0.22.0：导入/文件夹导入/下载成功后，若新装的是带 `slotIcon` 的 slot 插件，
/// 询问是否开启「图标主题适配」（`plugin::confirm` 是/否；否 = 原图）。失败只记日志，不打断安装流程。
fn ask_icon_adapt_after_install(lang: Lang, m: &plugin::Manifest) {
    if !m.slot || m.slot_icon.is_none() {
        return;
    }
    let msg = fill1(plugin::ui(lang, PT::IconAdaptAsk), &m.name);
    let on = plugin::confirm(&msg);
    if let Err(e) = plugin::set_icon_adapt(&m.id, on) {
        crate::logline!("plugin iconAdapt after install failed id={} err='{}'", m.id, e);
    }
}

/// 插件中心行回调：开关直接生效；动作行（首击即触发）走文件选择/下载/移除等。
fn handle_plugin_row(row_index: usize, new_value: i32) {
    let action = PLUGIN_ACTIONS
        .lock()
        .ok()
        .and_then(|g| g.get(row_index).cloned().flatten());
    let Some(action) = action else {
        return;
    };
    let lang = crate::app_settings().language;
    let owner = crate::settings_ui::window_handle();
    crate::logline!("plugin center action row={} kind={:?}", row_index, std::mem::discriminant(&action));
    match action {
        PluginRowAction::Toggle(id) => {
            let on = new_value != 0;
            if let Err(e) = plugin::set_enabled(&id, on) {
                plugin::show_error(&format!("{}: {}", id, e));
            }
        }
        PluginRowAction::ToggleIconAdapt(id) => {
            let on = new_value != 0;
            if let Err(e) = plugin::set_icon_adapt(&id, on) {
                plugin::show_error(&format!("{}: {}", id, e));
            }
        }
          PluginRowAction::TabMove { token } => {
              // v0.26.3：ActionPair 同一行两个按钮；value=1 → 上移(dir=-1)，value=2 → 下移(dir=+1)。
              let dir = if new_value == 2 { 1 } else { -1 };
              if let Err(e) = plugin::move_tab(&token, dir) {
                  // 边界项在 UI 已置灰；这里只兜底记录（未知/隐藏 token 等），不弹破坏流程的模态框。
                  crate::logline!("plugin tab move failed token='{}' dir={} err='{}'", token, dir, e);
              }
          }
        PluginRowAction::RunCommand(id, cmd) => {
            if let Err(e) = plugin::run_command(&id, &cmd) {
                if e.contains("disabled") {
                    plugin::show_error(plugin::ui(lang, PT::ErrNotEnabled));
                } else {
                    plugin::show_error(&e);
                }
            }
        }
        PluginRowAction::Remove(id) => {
            let name = plugin::installed_views()
                .into_iter()
                .find(|v| v.id == id)
                .map(|v| v.name)
                .unwrap_or_else(|| id.clone());
            if plugin::confirm(&fill1(plugin::ui(lang, PT::RemoveConfirm), &name)) {
                match plugin::uninstall(&id) {
                    Ok(()) => plugin::show_info(&fill1(plugin::ui(lang, PT::RemoveDone), &name)),
                    Err(e) => plugin::show_error(&fill1(plugin::ui(lang, PT::RemoveFail), &e)),
                }
            } else {
                crate::logline!("plugin remove cancelled id={}", id);
            }
        }
        PluginRowAction::Import => {
            let fname = if lang == Lang::En {
                "MLand plugin package (*.mlplug; *.zip)"
            } else {
                "MLand 插件包 (*.mlplug; *.zip)"
            };
            match crate::file_pick::pick_open_file(owner, plugin::ui(lang, PT::Import), fname, "*.mlplug;*.zip") {
                Ok(None) => crate::logline!("plugin import cancelled"),
                Ok(Some(p)) => match plugin::import_archive(&p) {
                    Ok(m) => {
                        ask_icon_adapt_after_install(lang, &m);
                        plugin::show_info(&fill1(plugin::ui(lang, PT::ImportDone), &m.name));
                    }
                    Err(e) => plugin::show_error(&fill1(plugin::ui(lang, PT::ImportFail), &e)),
                },
                Err(e) => plugin::show_error(&fill1(plugin::ui(lang, PT::ImportFail), &e)),
            }
        }
        PluginRowAction::ImportFolder => match crate::file_pick::pick_folder(owner) {
            Ok(None) => crate::logline!("plugin import folder cancelled"),
            Ok(Some(dir)) => match plugin::import_folder(&dir) {
                Ok(m) => {
                    ask_icon_adapt_after_install(lang, &m);
                    plugin::show_info(&fill1(plugin::ui(lang, PT::ImportDone), &m.name));
                }
                Err(e) => plugin::show_error(&fill1(plugin::ui(lang, PT::ImportFail), &e)),
            },
            Err(e) => plugin::show_error(&fill1(plugin::ui(lang, PT::ImportFail), &e)),
        },
        PluginRowAction::Download(entry) => match plugin::download_install(&entry) {
            Ok(m) => {
                ask_icon_adapt_after_install(lang, &m);
                plugin::show_info(&fill1(plugin::ui(lang, PT::DownloadDone), &m.name));
            }
            Err(e) => plugin::show_error(&fill1(plugin::ui(lang, PT::DownloadFail), &e)),
        },
        PluginRowAction::OpenDir => plugin::open_plugins_dir(),
        PluginRowAction::OpenSdk => plugin::open_sdk_dir(),
        PluginRowAction::OpenDocs => plugin::open_docs(),
        PluginRowAction::ExportTemplate => match crate::file_pick::pick_folder(owner) {
            Ok(None) => crate::logline!("plugin template export cancelled"),
            Ok(Some(dir)) => match plugin::export_template(&dir) {
                Ok(out) => plugin::show_info(&fill1(plugin::ui(lang, PT::ExportDone), &out.display().to_string())),
                Err(e) => plugin::show_error(&fill1(plugin::ui(lang, PT::ExportFail), &e)),
            },
            Err(e) => plugin::show_error(&fill1(plugin::ui(lang, PT::ExportFail), &e)),
        },
        PluginRowAction::Rescan => {
            let (n, errs) = plugin::refresh();
            if errs.is_empty() {
                plugin::show_info(&fill1(plugin::ui(lang, PT::RescanDone), &n.to_string()));
            } else {
                plugin::show_error(&errs);
            }
        }
    }
    // 行数据（状态/已安装/可下载列表）延迟刷新（与设置导入/语言切换同一路径，避免回调内重入）。
    crate::settings_ui::request_content_refresh();
}

// ---------------------------------------------------------------- 自检（不参与 release 构建的行为）

#[cfg(test)]
mod tests {
//! settings_content 单测（v0.9.2：双语）。
//!
//! 原则：
//! - **中文断言逐字节保留**（v0.9.1 视觉/文案不回归）——所有行标签/选项/单位断言都先经
//!   [`zh`] 取中文；
//! - 英文断言走同一批纯函数（[`label_in`]/[`unit_in`]/[`options_in`] + `rows_for`），
//!   `text_fits_slots` 对两种语言都验证不溢出；
//! - 不修改全局 `i18n::lang()`（测试并行安全）：`rows_for` 从 `Settings::language` 取语言。

use super::*;
use crate::i18n::{self, Lang};

// ---------------------------------------------------------------- 双语取词辅助

fn zh(key: &'static str) -> &'static str {
    i18n::t_in(Lang::Zh, key)
}

fn label(r: &RowDef) -> &'static str {
    zh(r.label)
}

fn label_in(r: &RowDef, lang: Lang) -> &'static str {
    i18n::t_in(lang, r.label)
}

/// v0.10.0：行描述的 i18n key → 指定语言文案。
fn desc_in(r: &RowDef, lang: Lang) -> &'static str {
    i18n::t_in(lang, r.desc)
}

fn unit_in(r: &RowDef, lang: Lang) -> &'static str {
    unit_text(r, lang)
}

fn options_in(r: &RowDef, lang: Lang) -> &'static [&'static str] {
    r.options.get(lang)
}

fn settings_with_lang(lang: Lang) -> Settings {
    let mut s = Settings::default();
    s.language = lang;
    s
}

fn def_by_id(id: &str) -> &'static SectionDef {
    SECTIONS.iter().find(|d| d.id == id).expect(id)
}

fn rows_of(id: &str, s: &Settings) -> Vec<Row> {
    rows_for(def_by_id(id), s)
}

/// 断言文本不含 CJK（英文文案用）。
fn assert_no_cjk(text: &str, what: &str) {
    if let Some(c) = text.chars().find(|c| {
        matches!(*c as u32, 0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0xFE30..=0xFE4F | 0xFF00..=0xFFEF)
    }) {
        panic!("{what} 含中文/全角字符: {text:?} char={c:?}");
    }
}

#[test]
fn sections_are_ordered_and_complete() {
    // v0.6.7：5 个功能分区独立成左侧导航项；v0.9.2 系统分区新增「语言」行。
    let titles: Vec<&str> = SECTIONS.iter().map(|d| zh(d.title)).collect();
    assert_eq!(titles, vec!["外观", "操作习惯", "音乐与媒体", "通知", "系统"]);
    let ids: Vec<&str> = SECTIONS.iter().map(|d| d.id).collect();
    assert_eq!(ids, vec!["appearance", "habits", "media", "notice", "system"]);
    assert_eq!(SECTIONS.len(), 5, "v0.6.7 起左栏 5 项；v0.10.0 删除 3 个 DLC 占位方框");
    let counts: Vec<usize> = SECTIONS.iter().map(|d| d.rows.len()).collect();
    assert_eq!(
        counts,
        vec![15, 5, 2, 9, 9],
        "外观15 + 操作习惯5 + 音乐媒体2 + 通知9 + 系统9（v0.27.0 +更新状态/检查更新）"
    );
    let total: usize = counts.iter().sum();
    assert_eq!(total, 40, "5 分区共 40 行（v0.27.0：38 + 更新状态/检查更新 2 行）");
    // 外观 = 材质 / 尺寸 / 位置 / 文字 / 显示 / 界面（v0.11.0 新增「界面」组）。
    let app_groups: Vec<&str> = def_by_id("appearance").groups.iter().map(|g| zh(g.title)).collect();
    assert_eq!(app_groups, vec!["材质参数", "尺寸", "位置", "文字", "显示", "界面"]);
    // 分组：系统 = 通用 / 启动 / 关于（v0.9.2 新增「通用」组放语言行）。
    let sys_groups: Vec<&str> = def_by_id("system").groups.iter().map(|g| zh(g.title)).collect();
    assert_eq!(sys_groups, vec!["通用", "启动", "关于"]);
    // 通知 = 消息 / 本地推送（v0.13.0 新增「本地推送」组）。
    let notice_groups: Vec<&str> = def_by_id("notice").groups.iter().map(|g| zh(g.title)).collect();
    assert_eq!(notice_groups, vec!["消息", "本地推送"]);
}

#[test]
fn per_section_row_order_is_stable() {
    let labels: Vec<Vec<&str>> = SECTIONS
        .iter()
        .map(|d| d.rows.iter().map(label).collect())
        .collect();
    assert_eq!(
        labels[0],
        vec![
            "圆角（随高·>63仅展开）",
            "带宽（随高）",
            "色散",
            "色调（浅色桌面较淡）",
            "收起宽",
            "收起高",
            "展开宽",
            "展开高",
            "恢复默认位置",
            "字体族",
            "字号缩放",
              "帧率",
              "显示器刷新率",
              "界面主题",
              "主题图标（深色/浅色）"
        ],
        "外观 = 材质参数 + 尺寸 + 位置 + 文字 + 显示 + 界面（v0.11.0）"
    );
    assert_eq!(
        labels[1],
        vec!["展开方式", "悬停展开延迟", "展开后自动收起", "贴边等待", "永不贴边"],
        "操作习惯 = 展开 + 收起 + 贴边"
    );
    assert_eq!(labels[2], vec!["歌词显示行数", "歌词偏移"], "音乐与媒体 = 歌词 2 行");
    assert_eq!(
        labels[3],
        vec![
            "消息显示条数",
            "新消息自动弹出",
            "弹出停留",
            "QQ 独立消息通道",
            "微信通道（实验）",
            "通道轮询兜底",
            "启用本地推送",
            "推送地址",
            "发送测试通知"
        ],
        "通知 = 消息 6 行 + 本地推送 3 行（v0.13.0）"
    );
    assert_eq!(
        labels[4],
        vec![
            "语言", "开机自启", "版本", "日志文件", "导出日志", "导出设置", "导入设置",
            "更新状态", "检查更新"
        ],
        "系统 9 行（v0.27.0 +更新状态/检查更新；语言在「通用」组第一行）"
    );
}

/// v0.6.3：每行归属对照表（旧 3 区 → 新 5 区）+ 不增不删。防搬家搬错行。
#[test]
fn row_attribution_old_to_new() {
    let old_appearance = [
        "收起宽", "收起高", "展开宽", "展开高", "圆角（随高·>63仅展开）", "带宽（随高）",
        "色散", "色调（浅色桌面较淡）", "字号缩放", "贴边等待", "永不贴边",
        "消息显示条数", "歌词显示行数", "歌词偏移",
    ];
    let old_expand = ["展开方式", "悬停展开延迟", "展开后自动收起"];
    let old_system = ["开机自启", "恢复默认位置", "版本", "日志文件"];
    let new_v068 = ["新消息自动弹出", "弹出停留"];
    let new_v0613 = ["QQ 独立消息通道", "微信通道（实验）", "通道轮询兜底"];
    let new_v08 = ["帧率", "显示器刷新率"];
    let new_v082 = ["导出日志"];
    let new_v090 = ["字体族", "导出设置", "导入设置"];
    // v0.9.2 新增「语言」（设置个性化第三批：中英双语）。
    let new_v092 = ["语言"];
      // v0.11.0 新增「界面主题」（设置窗深色界面；外观 → 界面组）。
      let new_v0111 = ["界面主题"];
      // v0.19.0 新增「主题图标（深色/浅色）」（外观 → 界面组）。
      let new_v0190 = ["主题图标（深色/浅色）"];
    // v0.13.0 新增「本地推送」3 行（通知 → 本地推送组：开关 / 地址 / 发送测试通知）。
    let new_v0130 = ["启用本地推送", "推送地址", "发送测试通知"];
    // v0.27.0 新增应用内更新 2 行（系统 → 关于组：状态 / 检查更新）。
    let new_v0270 = ["更新状态", "检查更新"];

    let expected: [(&str, &str); 40] = [
        ("appearance", "圆角（随高·>63仅展开）"),
        ("appearance", "带宽（随高）"),
        ("appearance", "色散"),
        ("appearance", "色调（浅色桌面较淡）"),
        ("appearance", "收起宽"),
        ("appearance", "收起高"),
        ("appearance", "展开宽"),
        ("appearance", "展开高"),
        ("appearance", "恢复默认位置"),
        ("appearance", "字体族"),
        ("appearance", "字号缩放"),
        ("appearance", "帧率"),
          ("appearance", "显示器刷新率"),
          ("appearance", "界面主题"),
          ("appearance", "主题图标（深色/浅色）"),
          ("habits", "展开方式"),
        ("habits", "悬停展开延迟"),
        ("habits", "展开后自动收起"),
        ("habits", "贴边等待"),
        ("habits", "永不贴边"),
        ("media", "歌词显示行数"),
        ("media", "歌词偏移"),
        ("notice", "消息显示条数"),
        ("notice", "新消息自动弹出"),
        ("notice", "弹出停留"),
        ("notice", "QQ 独立消息通道"),
        ("notice", "微信通道（实验）"),
        ("notice", "通道轮询兜底"),
        ("notice", "启用本地推送"),
        ("notice", "推送地址"),
        ("notice", "发送测试通知"),
        ("system", "语言"),
        ("system", "开机自启"),
        ("system", "版本"),
        ("system", "日志文件"),
        ("system", "导出日志"),
        ("system", "导出设置"),
        ("system", "导入设置"),
        ("system", "更新状态"),
        ("system", "检查更新"),
    ];

    let actual: Vec<(&str, &str)> = SECTIONS
        .iter()
        .flat_map(|d| d.rows.iter().map(move |r| (d.id, label(r))))
        .collect();
    assert_eq!(actual, expected.to_vec(), "每行归属必须与对照表一致");

    let mut old_all: Vec<&str> = old_appearance
        .iter()
        .copied()
        .chain(old_expand.iter().copied())
        .chain(old_system.iter().copied())
        .chain(new_v068.iter().copied())
        .chain(new_v0613.iter().copied())
        .chain(new_v08.iter().copied())
        .chain(new_v082.iter().copied())
        .chain(new_v090.iter().copied())
        .chain(new_v092.iter().copied())
          .chain(new_v0111.iter().copied())
          .chain(new_v0190.iter().copied())
          .chain(new_v0130.iter().copied())
          .chain(new_v0270.iter().copied())
        .collect();
    let mut new_all: Vec<&str> = actual.iter().map(|(_, l)| *l).collect();
    old_all.sort_unstable();
    new_all.sort_unstable();
    assert_eq!(new_all, old_all, "设置项集合 = 旧集合 + 各版本新增项（含 v0.9.2 语言 / v0.11.0 界面主题 / v0.13.0 本地推送）");
}

/// v0.6.3：每行的 Param 必须跟着该行走（防止搬家时 label/param 错配）。
#[test]
fn row_params_follow_their_rows() {
    let expected: Vec<Option<Param>> = vec![
        Some(Param::Radius),
        Some(Param::Band),
        Some(Param::Ca),
        Some(Param::Tone),
        Some(Param::CollapsedW),
        Some(Param::CollapsedH),
        Some(Param::ExpandedW),
        Some(Param::ExpandedH),
        None, // 恢复默认位置（Action 行）
        Some(Param::FontFamily),
        Some(Param::FontPercent),
        Some(Param::FrameRate),
        None, // 显示器刷新率（Info 只读）
          Some(Param::UiTheme), // v0.11.0 界面主题
          Some(Param::IconTheme), // v0.19.0 主题图标
          Some(Param::ExpandMode),
        Some(Param::HoverExpand),
        Some(Param::AutoCollapse),
        Some(Param::TuckDelay),
        Some(Param::TuckNever),
        Some(Param::LyricsLines),
        Some(Param::LyricsOffset),
        Some(Param::MessagesRows),
        Some(Param::AutoPopNotifications),
        Some(Param::AutoPopSecs),
        Some(Param::QqChannel),
        Some(Param::WeChatChannel),
        Some(Param::ChannelPollFallback),
        Some(Param::PushEnabled), // v0.13.0 本地推送开关
        None,                     // 推送地址（Info 只读）
        None,                     // 发送测试通知（Action 行）
        Some(Param::Language), // v0.9.2 语言
        Some(Param::Autostart),
        None, // 版本（Info）
        None, // 日志文件（Info）
        None, // 导出日志（Action 行）
        None, // 导出设置（Action 行）
        None, // 导入设置（Action 行）
        None, // 更新状态（Info 行）
        None, // 检查更新（Action 行）
    ];
    let actual: Vec<Option<Param>> = SECTIONS
        .iter()
        .flat_map(|d| d.rows.iter().map(|r| r.param))
        .collect();
    assert_eq!(actual, expected, "每行 Param 顺序必须与行一致");
}

#[test]
fn default_value_text_has_units() {
    let s = Settings::default();
    let text = |sec: usize, i: usize, lang: Lang| {
        let row = &SECTIONS[sec].rows[i];
        let v = row.param.map(|p| p.get(&s)).unwrap_or(0);
        row.format.text(v, unit_in(row, lang))
    };
    // 外观
    assert_eq!(text(0, 0, Lang::Zh), "55", "圆角默认 55");
    assert_eq!(text(0, 1, Lang::Zh), "45", "带宽默认 45");
    assert_eq!(text(0, 2, Lang::Zh), "7", "色散默认 7");
    assert_eq!(text(0, 3, Lang::Zh), "0", "色调默认通透（Choice 走 format! 兜底）");
    assert_eq!(text(0, 4, Lang::Zh), "340 pt");
    assert_eq!(text(0, 5, Lang::Zh), "38 pt");
    assert_eq!(text(0, 6, Lang::Zh), "640 pt");
    assert_eq!(text(0, 7, Lang::Zh), "320 pt");
    assert_eq!(text(0, 9, Lang::Zh), "0", "字体族默认系统默认（Choice 下标 0）");
    assert_eq!(text(0, 10, Lang::Zh), "100 %", "字号缩放默认 100%");
      assert_eq!(text(0, 13, Lang::Zh), "0", "界面主题默认跟随系统（Choice 下标 0）");
      assert_eq!(text(0, 14, Lang::Zh), "0", "主题图标默认深色（Choice 下标 0）");
    // 操作习惯
    assert_eq!(text(1, 0, Lang::Zh), "1", "展开方式默认悬停（Choice 下标 1）");
    assert_eq!(text(1, 1, Lang::Zh), "2 s");
    assert_eq!(text(1, 2, Lang::Zh), "3 s");
    assert_eq!(text(1, 3, Lang::Zh), "5 s");
    assert_eq!(text(1, 4, Lang::Zh), "0");
    // 音乐与媒体
    assert_eq!(text(2, 0, Lang::Zh), "3 行");
    assert_eq!(text(2, 1, Lang::Zh), "0.0 s");
    // 通知
    assert_eq!(text(3, 0, Lang::Zh), "3 条");
    assert_eq!(text(3, 1, Lang::Zh), "1");
    assert_eq!(text(3, 2, Lang::Zh), "6 s");
    // 系统（v0.9.2：语言行在 0，开机自启 1）
    assert_eq!(text(4, 0, Lang::Zh), "0", "语言默认 zh-CN（Choice 下标 0）");
    assert_eq!(text(4, 1, Lang::Zh), "0", "开机自启默认关");
    // 英文单位：行/条翻成 rows/msgs（其余 pt/%/s 不变）；数值文本同宽可见。
    assert_eq!(text(2, 0, Lang::En), "3 rows");
    assert_eq!(text(3, 0, Lang::En), "3 msgs");
    assert_eq!(text(0, 4, Lang::En), "340 pt");
    assert_eq!(text(0, 10, Lang::En), "100 %");
}

/// v0.6.9：「弹出停留」行的参数映射 / clamp / 置灰规则（自动弹出关 → 置灰）。
#[test]
fn notice_stay_row_contract_and_grey_rule() {
    let mut s = Settings::default();
    assert!(!row_disabled(&SECTIONS[3].rows[2], &s), "开关开 → 停留行可操作");
    s.auto_pop_notifications = false;
    assert!(row_disabled(&SECTIONS[3].rows[2], &s), "开关关 → 停留行置灰");
    assert!(!row_disabled(&SECTIONS[3].rows[0], &s), "消息条数行不受影响");
    assert!(!row_disabled(&SECTIONS[3].rows[1], &s), "开关行本身永远可操作");

    let row = &SECTIONS[3].rows[2];
    assert_eq!(label(row), "弹出停留");
    assert_eq!(row.kind, RowKind::Slider);
    assert_eq!((row.min, row.max, row.step), (1, 10, 1), "1..=10 秒步进 1");
    assert_eq!(unit_in(row, Lang::Zh), " s");

    Param::AutoPopSecs.set(&mut s, 10);
    assert_eq!(Param::AutoPopSecs.get(&s), 10);
    Param::AutoPopSecs.set(&mut s, 0);
    s.clamp();
    assert_eq!(s.auto_pop_secs, 1, "下限 1 秒");
    Param::AutoPopSecs.set(&mut s, 99);
    s.clamp();
    assert_eq!(s.auto_pop_secs, 10, "上限 10 秒");
}

/// v0.6.1：歌词偏移行契约（半秒单位 -12..=12、step 1、HalfSec 格式、±6.0s 端点、0.5 吸附）。
#[test]
fn lyrics_offset_row_contract() {
    let mut s = Settings::default();
    assert_eq!(Param::LyricsOffset.get(&s), 0, "默认 0 半秒 = 0.0s");

    let row = &SECTIONS[2].rows[1];
    assert_eq!(label(row), "歌词偏移");
    assert_eq!(row.kind, RowKind::Slider);
    assert_eq!((row.min, row.max, row.step), (-12, 12, 1), "半秒单位 -12..=12，步进 1");
    assert_eq!(unit_in(row, Lang::Zh), " s");
    assert_eq!(row.format, RowFormat::HalfSec, "显示 +1.5 s / -2.0 s / 0.0 s");
    assert_eq!(row.max - row.min, 24 * row.step, "-6.0s→+6.0s 共 24 个 0.5s 步");

    assert_eq!(row.format.text(row.min, unit_in(row, Lang::Zh)), "-6.0 s");
    assert_eq!(row.format.text(row.max, unit_in(row, Lang::Zh)), "+6.0 s");
    assert_eq!(row.format.text(0, unit_in(row, Lang::Zh)), "0.0 s");

    for (half, secs) in [(0, 0.0f32), (1, 0.5), (3, 1.5), (12, 6.0), (-1, -0.5), (-4, -2.0), (-12, -6.0)] {
        Param::LyricsOffset.set(&mut s, half);
        assert_eq!(s.lyrics_offset_secs, secs, "half={half}");
        assert_eq!(Param::LyricsOffset.get(&s), half, "往返 half={half}");
    }

    Param::LyricsOffset.set(&mut s, -99);
    s.clamp();
    assert_eq!(s.lyrics_offset_secs, -6.0);
    Param::LyricsOffset.set(&mut s, 99);
    s.clamp();
    assert_eq!(s.lyrics_offset_secs, 6.0);
}

/// v0.6.1：只有「歌词偏移」行用 HalfSec；其余行一律 Auto（旧行显示逐字节不变）。
#[test]
fn only_lyrics_offset_uses_half_sec_format() {
    for def in SECTIONS {
        for row in def.rows {
            if matches!(row.param, Some(Param::LyricsOffset)) {
                assert_eq!(row.format, RowFormat::HalfSec, "歌词偏移行必须是 HalfSec");
            } else {
                assert_eq!(row.format, RowFormat::Auto, "旧行格式必须保持 Auto: {}", label(row));
            }
        }
    }
}

/// v0.5.3：展开方式 3 行 → Settings 映射 / 端点 / Click 模式置灰规则 / 0 秒显示「立即」。
#[test]
fn expand_rows_map_params_and_grey_rule() {
    let mut s = Settings::default();
    assert_eq!(Param::ExpandMode.get(&s), 1, "默认悬停 = 下标 1");
    assert_eq!(Param::HoverExpand.get(&s), 2);
    assert_eq!(Param::AutoCollapse.get(&s), 3);

    let hov = &SECTIONS[1].rows[1];
    assert_eq!(hov.kind, RowKind::Slider);
    assert_eq!((hov.min, hov.max, hov.step), (0, 8, 1));
    assert_eq!(unit_in(hov, Lang::Zh), " s");
    assert_eq!(hov.max - hov.min, 8 * hov.step, "0→8 必须能按整数步到达");
    let auto = &SECTIONS[1].rows[2];
    assert_eq!(auto.kind, RowKind::Slider);
    assert_eq!((auto.min, auto.max, auto.step), (0, 15, 1));
    assert_eq!(unit_in(auto, Lang::Zh), " s");

    let mode = &SECTIONS[1].rows[0];
    assert_eq!(mode.kind, RowKind::Choice);
    assert_eq!(options_in(mode, Lang::Zh), &["点击展开", "悬停展开"]);
    assert_eq!(options_in(mode, Lang::En), &["Click", "Hover"]);
    Param::ExpandMode.set(&mut s, 0);
    assert_eq!(s.expand_mode, ExpandMode::Click);
    Param::ExpandMode.set(&mut s, 1);
    assert_eq!(s.expand_mode, ExpandMode::Hover);

    s.expand_mode = ExpandMode::Click;
    assert!(row_disabled(&SECTIONS[1].rows[1], &s), "Click 模式悬停延迟必须置灰");
    assert!(!row_disabled(&SECTIONS[1].rows[0], &s), "展开方式行永远可操作");
    assert!(row_disabled(&SECTIONS[1].rows[2], &s), "Click 模式不做自动收回 → 自动收起行也置灰");
    s.expand_mode = ExpandMode::Hover;
    for row in SECTIONS[1].rows {
        assert!(!row_disabled(row, &s), "Hover 模式没有置灰行");
    }

    s.auto_collapse_secs = 0;
    assert_eq!(value_text_for(&SECTIONS[1].rows[2], &s), "立即");
    s.auto_collapse_secs = 9;
    assert_eq!(value_text_for(&SECTIONS[1].rows[2], &s), "");
    s.hover_expand_secs = 0;
    assert_eq!(value_text_for(&SECTIONS[1].rows[1], &s), "立即");
    s.hover_expand_secs = 2;
    assert_eq!(value_text_for(&SECTIONS[1].rows[1], &s), "");
    // 英文界面：「立即」→ «Now»。
    s.language = Lang::En;
    s.hover_expand_secs = 0;
    assert_eq!(value_text_for(&SECTIONS[1].rows[1], &s), "Now");

    Param::HoverExpand.set(&mut s, 8);
    Param::AutoCollapse.set(&mut s, 0);
    s.clamp();
    assert_eq!((s.hover_expand_secs, s.hover_expand_ms()), (8, 8_000));
    assert_eq!((s.auto_collapse_secs, s.auto_collapse_ms()), (0, 0));
    Param::HoverExpand.set(&mut s, -3);
    Param::AutoCollapse.set(&mut s, 99);
    s.clamp();
    assert_eq!(s.hover_expand_secs, 0, "负值夹到 0 = 碰到立即展开");
    assert_eq!(s.auto_collapse_secs, 15);
}

/// v0.5.9 自适应界面：两行的字段映射 / 范围 / 端点 / clamp 兜底。
#[test]
fn adaptive_rows_map_params_and_reach_endpoints() {
    let mut s = Settings::default();
    assert_eq!(Param::MessagesRows.get(&s), 3);
    assert_eq!(Param::LyricsLines.get(&s), 3);

    let msg = &SECTIONS[3].rows[0];
    assert_eq!(label(msg), "消息显示条数");
    assert_eq!(msg.kind, RowKind::Slider);
    assert_eq!((msg.min, msg.max, msg.step), (1, 5, 1), "1..=5，步长 1");
    assert_eq!(unit_in(msg, Lang::Zh), " 条");
    assert_eq!(unit_in(msg, Lang::En), " msgs");
    assert_eq!(msg.max - msg.min, 4 * msg.step, "1→5 必须能按整数步到达");

    let lyr = &SECTIONS[2].rows[0];
    assert_eq!(label(lyr), "歌词显示行数");
    assert_eq!(lyr.kind, RowKind::Slider);
    assert_eq!((lyr.min, lyr.max, lyr.step), (1, 7, 1), "1..=7，步长 1");
    assert_eq!(unit_in(lyr, Lang::Zh), " 行");
    assert_eq!(unit_in(lyr, Lang::En), " rows");
    assert_eq!(lyr.max - lyr.min, 6 * lyr.step, "1→7 必须能按整数步到达");

    Param::MessagesRows.set(&mut s, 5);
    Param::LyricsLines.set(&mut s, 7);
    s.clamp();
    assert_eq!((s.messages_rows, s.lyrics_lines), (5, 7));
    Param::MessagesRows.set(&mut s, -3);
    Param::LyricsLines.set(&mut s, 99);
    s.clamp();
    assert_eq!(s.messages_rows, 1, "负值夹到 1 条");
    assert_eq!(s.lyrics_lines, 7, "99 夹到 7 行");
}

#[test]
fn tuck_rows_map_params_and_reach_endpoints() {
    let mut s = Settings::default();
    assert_eq!(Param::TuckDelay.get(&s), 5);
    assert_eq!(Param::TuckNever.get(&s), 0);

    let d = &SECTIONS[1].rows[3];
    assert_eq!(d.kind, RowKind::Slider);
    assert_eq!((d.min, d.max, d.step), (2, 10, 1));
    assert_eq!(unit_in(d, Lang::Zh), " s");
    assert_eq!(d.max - 2, 8 * d.step, "2→10 必须能按整数步到达");

    let n = &SECTIONS[1].rows[4];
    assert_eq!(n.kind, RowKind::Toggle);
    assert_eq!((n.min, n.max, n.step), (0, 1, 1));

    Param::TuckDelay.set(&mut s, 2);
    assert_eq!((s.tuck_delay_secs, s.tuck_delay_ms()), (2, 2_000));
    Param::TuckDelay.set(&mut s, 10);
    assert_eq!((s.tuck_delay_secs, s.tuck_delay_ms()), (10, 10_000));
    Param::TuckNever.set(&mut s, 1);
    assert!(s.tuck_never);
    Param::TuckNever.set(&mut s, 0);
    assert!(!s.tuck_never);

    Param::TuckDelay.set(&mut s, -3);
    s.clamp();
    assert_eq!(s.tuck_delay_secs, 2);
    Param::TuckDelay.set(&mut s, 99);
    s.clamp();
    assert_eq!(s.tuck_delay_secs, 10);
}

// ---------------------------------------------------------------- 文案宽度（双语）

/// 估算文案宽度（**字面 DIP**，v0.10.0 双栏卡片口径）。
///
/// 系数按 DWrite 实测取保守上限：汉字按整字宽（em），ASCII 按偏宽值；`·` / 比较符单独给系数。
/// 槽位真源在 `settings_ui`（`label_slot_dip` / `desc_slot_dip` 等），这里只负责宽度估算。
fn est_dip_width(text: &str, cjk: f32, ascii: f32) -> f32 {
    text.chars()
        .map(|c| match c {
            '·' => ascii * 0.62,
            '>' | '<' | '=' => ascii * 1.05,
            c if (c as u32) >= 0x2E80 => cjk,
            _ => ascii,
        })
        .sum()
}

/// 13 DIP 行标签（常规）。
fn est_label_dip(text: &str) -> f32 {
    est_dip_width(text, 13.0, 7.6)
}

/// 11 DIP 行描述（灰字，常规）。
fn est_desc_dip(text: &str) -> f32 {
    est_dip_width(text, 11.0, 6.5)
}

/// 13 DIP 数值（半粗，含单位）。
fn est_value_dip(text: &str) -> f32 {
    est_dip_width(text, 13.0, 7.8)
}

/// 11.5 DIP 胶囊/按钮文字（半粗）。
fn est_pill_dip(text: &str) -> f32 {
    est_dip_width(text, 11.5, 6.8)
}

/// 13.5 DIP 左栏导航文字。
fn est_nav_dip(text: &str) -> f32 {
    est_dip_width(text, 13.5, 7.8)
}

#[test]
fn text_fits_slots() {
    use crate::settings_ui as ui;

    // 窗口标题（v0.11.0：22 DIP bold）+ 右栏分区标题（22 DIP bold）+ 左栏 5 分区标题（13.5 DIP）：
    // 两种语言都不溢出。
      for lang in [Lang::Zh, Lang::En] {
        let title = i18n::t_in(lang, i18n::K_WINDOW_TITLE);
        assert!(
            est_dip_width(title, 22.0, 11.5) < 900.0,
            "窗口标题超宽({lang:?}): {title}"
        );
        for def in SECTIONS {
            let t = i18n::t_in(lang, def.title);
            assert!(
                est_nav_dip(t) < ui::NAV_TEXT_SLOT_W,
                "左栏分区标题超宽({lang:?}): {t} ({:.1})",
                est_nav_dip(t)
            );
            // 右栏大标题：22 DIP bold，可用宽 = 824 − 左右内边距 24 − 色条缩进 12 = 788。
            assert!(
                est_dip_width(t, 22.0, 12.0) < 788.0,
                "右栏分区标题超宽({lang:?}): {t} ({:.1})",
                est_dip_width(t, 22.0, 12.0)
            );
        }
    }

    for lang in [Lang::Zh, Lang::En] {
        for def in SECTIONS {
            // 卡片标题（组名，13 DIP 半粗；卡内可用宽 = 377）
            for g in def.groups {
                let t = i18n::t_in(lang, g.title);
                assert!(
                    est_label_dip(t) < ui::CARD_TITLE_SLOT_W,
                    "卡片标题超宽({lang:?}): {t} ({:.1})",
                    est_label_dip(t)
                );
            }
            for row in def.rows {
                let n_opt = options_in(row, lang).len();
                let label_slot = ui::label_slot_dip(row.kind, n_opt);
    // 37 行标签
                let lw = est_label_dip(label_in(row, lang));
                assert!(
                    lw < label_slot,
                    "标签超宽({lang:?}): {:.1} >= {:.0} DIP: {}",
                    lw,
                    label_slot,
                    label_in(row, lang)
                );
    // v0.10.0：37 行描述（11 DIP 灰字）——槽位按控件类型（Info 行占满整行）
                let dslot = ui::desc_slot_dip(row.kind, n_opt);
                let dw = est_desc_dip(desc_in(row, lang));
                assert!(
                    dw < dslot,
                    "描述超宽({lang:?}): {:.1} >= {:.0} DIP: {} (label={})",
                    dw,
                    dslot,
                    desc_in(row, lang),
                    label_in(row, lang)
                );
                if row.kind == RowKind::Action {
                    // Action 行不显示 value，检查两个按钮文字都放得下。
                    for txt in options_in(row, lang).iter().take(2) {
                        let tw = est_pill_dip(txt);
                        assert!(
                            tw < ui::ACTION_TEXT_SLOT_W,
                            "动作按钮文字超宽({lang:?}): {:.1} >= {:.0}: {} (label={})",
                            tw,
                            ui::ACTION_TEXT_SLOT_W,
                            txt,
                            label_in(row, lang)
                        );
                    }
                    continue;
                }
                if row.kind == RowKind::Choice {
                    for txt in options_in(row, lang) {
                        let tw = est_pill_dip(txt);
                        assert!(
                            tw < ui::PILL_TEXT_SLOT_W,
                            "选项文字超宽({lang:?}): {:.1} >= {:.0}: {} (label={})",
                            tw,
                            ui::PILL_TEXT_SLOT_W,
                            txt,
                            label_in(row, lang)
                        );
                    }
                }
                // value 槽按满量程估（滑块拖到 min/max 时都不能截断；半秒行还要带符号）。
                for v in [row.min, row.max] {
                    let worst = row.format.text(v, unit_in(row, lang));
                    let vw = est_value_dip(&worst);
                    assert!(
                        vw < ui::VALUE_SLOT_W,
                        "值文本超宽({lang:?}): {:.1} >= {:.0}: {} (label={})",
                        vw,
                        ui::VALUE_SLOT_W,
                        worst,
                        label_in(row, lang)
                    );
                }
            }
        }
    }

    // Info 行（显示器刷新率）：常见刷新率两种语言都 < Info 值槽 192 DIP（不会中间省略）。
    for hz in [120.0f64, 60.0, 144.0, 59.94] {
        set_display_refresh_hz(hz);
        for lang in [Lang::Zh, Lang::En] {
            let txt = display_refresh_text(lang);
            assert!(
                est_dip_width(txt, 11.5, 6.8) < ui::INFO_VALUE_SLOT_W,
                "显示器刷新率文案超宽({hz}Hz {lang:?}): {:.1} >= {}: {txt}",
                est_dip_width(txt, 11.5, 6.8),
                ui::INFO_VALUE_SLOT_W
            );
        }
    }
    set_display_refresh_hz(120.0);
}

/// v0.10.0：全部行都有中英双语描述（卡片内 11 DIP 灰字）；英文不含 CJK、中英不同。
#[test]
fn every_row_has_description() {
    let mut total = 0usize;
    for def in SECTIONS {
        for row in def.rows {
            total += 1;
            assert!(!row.desc.is_empty(), "缺描述 key: {}", label(row));
            let zh = i18n::t_in(Lang::Zh, row.desc);
            let en = i18n::t_in(Lang::En, row.desc);
            assert!(!zh.is_empty(), "中文描述为空: {}", label(row));
            assert!(!en.is_empty(), "英文描述为空: {}", label(row));
            assert_ne!(zh, en, "中英描述相同（疑似漏翻）: {}", label(row));
            assert_no_cjk(en, "行描述");
            assert!(!zh.contains('\n') && !en.contains('\n'), "描述不能换行: {}", label(row));
        }
    }
    assert_eq!(total, 40, "5 分区共 40 行，每行都要有描述（v0.27.0 +更新状态/检查更新 2 行）");
}

#[test]
fn version_has_single_source() {
    assert_eq!(APP_VERSION, crate::text::APP_VERSION);
    assert_eq!(APP_VERSION, env!("CARGO_PKG_VERSION"));
    assert_eq!(version_text(Lang::Zh), APP_VERSION);
    assert_eq!(version_text(Lang::En), APP_VERSION, "版本号不翻译");
}

#[test]
fn tone_choice_and_info_rows() {
    let tone = &SECTIONS[0].rows[3];
    assert_eq!(tone.kind, RowKind::Choice);
    assert_eq!(options_in(tone, Lang::Zh), &["通透", "深色", "跟随系统"]);
    assert_eq!(options_in(tone, Lang::En), &["Clear", "Dark", "Auto"]);
    assert_eq!((tone.min, tone.max, tone.step), (0, 2, 1), "三档可点/可达");
    assert_eq!(tone.param.map(|p| p.get(&Settings::default())), Some(0), "默认通透");
    for row in SYSTEM_ROWS.iter().filter(|r| r.kind == RowKind::Info) {
        assert!(row.info.is_some());
        for lang in [Lang::Zh, Lang::En] {
            let txt = (row.info.unwrap())(lang);
            assert!(!txt.is_empty(), "Info 行 {lang:?} 值为空: {}", label(row));
        }
    }
    assert!(log_path_text(Lang::Zh).ends_with("mland.log"));
    assert!(log_path_text(Lang::En).ends_with("mland.log"));
}

/// v0.9.1：色调 Choice 三档 → `Settings::tone_mode` 写回/读回 roundtrip（0/1/2）。
#[test]
fn tone_choice_maps_three_tone_modes_roundtrip() {
    use crate::settings::ToneMode;
    let mut s = Settings::default();
    for (idx, mode) in [(0, ToneMode::Clear), (1, ToneMode::Dark), (2, ToneMode::System)] {
        Param::Tone.set(&mut s, idx);
        assert_eq!(s.tone_mode, mode, "下标 {idx} → {mode:?}");
        assert_eq!(Param::Tone.get(&s), idx, "{mode:?} → 下标 {idx}");
    }
    Param::Tone.set(&mut s, 9);
    assert_eq!(s.tone_mode, ToneMode::Clear);
    let tone = &SECTIONS[0].rows[3];
    for mode in [ToneMode::Clear, ToneMode::Dark, ToneMode::System] {
        Param::Tone.set(&mut s, mode.index());
        assert_eq!(s.tone_mode, mode);
        assert!(options_in(tone, Lang::Zh).get(mode.index() as usize).is_some());
    }
}

/// v0.11.0：界面主题行契约（外观 → 界面组；三档顺序 = `UiTheme::index`；写回/读回/越界兜底）。
#[test]
fn ui_theme_row_contract_and_roundtrip() {
    use crate::settings::UiTheme;
    let row = &SECTIONS[0].rows[13];
    assert_eq!(label(row), "界面主题");
    assert_eq!(label_in(row, Lang::En), "UI theme");
    assert_eq!(desc_in(row, Lang::Zh), "设置窗口的明暗主题");
    assert_eq!(desc_in(row, Lang::En), "Theme for this window");
    assert_eq!(row.kind, RowKind::Choice);
    assert_eq!(row.param, Some(Param::UiTheme));
    assert_eq!((row.min, row.max, row.step), (0, 2, 1), "三档可点/可达");
    assert_eq!(options_in(row, Lang::Zh), &["跟随系统", "浅色", "深色"]);
    assert_eq!(options_in(row, Lang::En), &["Auto", "Light", "Dark"]);
    assert_eq!(row.param.map(|p| p.get(&Settings::default())), Some(0), "默认跟随系统");
    // 组：外观第 6 组 =「界面」，start 指向界面主题行。
    let g = def_by_id("appearance").groups.last().expect("外观至少一组");
    assert_eq!(zh(g.title), "界面");
    assert_eq!(i18n::t_in(Lang::En, g.title), "Interface");
    assert_eq!(g.start, 13, "界面组从界面主题行开始");
    // 下标 ↔ UiTheme roundtrip；越界回落 System。
    let mut s = Settings::default();
    for (idx, mode) in [(0, UiTheme::System), (1, UiTheme::Light), (2, UiTheme::Dark)] {
        Param::UiTheme.set(&mut s, idx);
        assert_eq!(s.ui_theme, mode, "下标 {idx} → {mode:?}");
        assert_eq!(Param::UiTheme.get(&s), idx, "{mode:?} → 下标 {idx}");
    }
    Param::UiTheme.set(&mut s, 9);
    assert_eq!(s.ui_theme, UiTheme::System, "越界下标 → 跟随系统");
    // 设置项与色调行相互独立：改 uiTheme 不动 tone_mode，反之亦然。
    let mut s = Settings::default();
    Param::UiTheme.set(&mut s, 2);
    assert_eq!(s.ui_theme, UiTheme::Dark);
    assert_eq!(s.tone_mode, crate::settings::ToneMode::Clear, "改 uiTheme 不影响 toneMode");
    Param::Tone.set(&mut s, 2);
    assert_eq!(s.tone_mode, crate::settings::ToneMode::System);
    assert_eq!(s.ui_theme, UiTheme::Dark, "改 toneMode 不影响 uiTheme");
}

  /// v0.19.0：主题图标行契约（外观 → 界面组第 2 行；两档 = IconTheme::index；写回/读回/越界兜底）。
  #[test]
  fn icon_theme_row_contract_and_roundtrip() {
      use crate::settings::IconTheme;
      let row = &SECTIONS[0].rows[14];
      assert_eq!(label(row), "主题图标（深色/浅色）");
      assert_eq!(label_in(row, Lang::En), "Icon theme (dark/light)");
      assert_eq!(desc_in(row, Lang::Zh), "托盘与桌面图标：深色黑底 / 浅色白底");
      assert_eq!(desc_in(row, Lang::En), "Tray & desktop icon: black / white");
      assert_eq!(row.kind, RowKind::Choice);
      assert_eq!(row.param, Some(Param::IconTheme));
      assert_eq!((row.min, row.max, row.step), (0, 1, 1), "两档可点/可达");
      assert_eq!(options_in(row, Lang::Zh), &["深色", "浅色"]);
      assert_eq!(options_in(row, Lang::En), &["Dark", "Light"]);
      assert_eq!(row.param.map(|p| p.get(&Settings::default())), Some(0), "默认深色");
      // 下标 ↔ IconTheme roundtrip；越界回落 Dark。
      let mut s = Settings::default();
      for (idx, mode) in [(0, IconTheme::Dark), (1, IconTheme::Light)] {
          Param::IconTheme.set(&mut s, idx);
          assert_eq!(s.icon_theme, mode, "下标 {idx} → {mode:?}");
          assert_eq!(Param::IconTheme.get(&s), idx, "{mode:?} → 下标 {idx}");
      }
      Param::IconTheme.set(&mut s, 9);
      assert_eq!(s.icon_theme, IconTheme::Dark, "越界下标 → 深色");
      // 与 uiTheme / toneMode 相互独立。
      let mut s = Settings::default();
      Param::IconTheme.set(&mut s, 1);
      assert_eq!(s.icon_theme, IconTheme::Light);
      assert_eq!(s.ui_theme, UiTheme::System, "改 iconTheme 不影响 uiTheme");
      assert_eq!(s.tone_mode, crate::settings::ToneMode::Clear, "改 iconTheme 不影响 toneMode");
  }

  #[test]
  fn every_editable_row_maps_to_a_param() {
    for def in SECTIONS {
        for row in def.rows {
            match row.kind {
                RowKind::Info => assert!(row.param.is_none(), "Info 行不能带 param: {}", label(row)),
                RowKind::Action => {
                    assert!(row.param.is_none(), "Action 行不能带 param: {}", label(row));
                    let opts = options_in(row, Lang::Zh);
                    assert_eq!(opts.len(), 3, "Action 行 options 必须三项: {}", label(row));
                    assert!(
                        matches!(
                            opts[2],
                            "reset-pos"
                                | "export-logs"
                                | "export-settings"
                                | "import-settings"
                                | "push-test"
                                | "update-now"
                        ),
                        "未知动作 key={:?}（label={}）",
                        opts[2],
                        label(row)
                    );
                    assert_eq!(row.options.action_key(), Some(opts[2]), "action_key 与 options[2] 同源");
                }
                _ => assert!(row.param.is_some(), "可编辑行 {} 缺 param", label(row)),
            }
        }
    }
}

#[test]
fn action_rows_contract() {
    // v0.4.0「恢复默认位置」
    let row = &SECTIONS[0].rows[8];
    assert_eq!(label(row), "恢复默认位置");
    assert_eq!(label_in(row, Lang::En), "Reset position");
    assert_eq!(row.kind, RowKind::Action);
    assert!(row.param.is_none());
    assert_eq!(options_in(row, Lang::Zh), &["恢复", "再点一次确认", "reset-pos"]);
    assert_eq!(options_in(row, Lang::En), &["Reset", "Confirm again", "reset-pos"]);
    assert_eq!(row.options.action_key(), Some("reset-pos"));

    // v0.8.2「导出日志」：系统分区（v0.9.2 起 7 行，导出日志 index 4）
    assert_eq!(SECTIONS[4].rows.len(), 9, "系统 = 语言 + 开机自启 + 版本 + 日志文件 + 导出日志 + 导出设置 + 导入设置 + 更新状态 + 检查更新");
    let export = &SECTIONS[4].rows[4];
    assert_eq!(label(export), "导出日志");
    assert_eq!(label_in(export, Lang::En), "Export logs");
    assert_eq!(export.kind, RowKind::Action);
    assert!(export.param.is_none(), "动作行不能映射 Settings 字段");
    assert_eq!(options_in(export, Lang::Zh), &["导出…", "请稍候…", "export-logs"]);
    assert_eq!(options_in(export, Lang::En), &["Export…", "Please wait…", "export-logs"]);
    assert_eq!(export.options.action_key(), Some("export-logs"));
    assert_eq!(
        SECTIONS[4].groups.last().map(|g| (zh(g.title), g.start)),
        Some(("关于", 2)),
        "导出日志在「关于」组（组内行 2..=6）"
    );

    // v0.9.0「导出设置」「导入设置」
    for (idx, (label_zh, label_en, key)) in [
        (5usize, ("导出设置", "Export settings", "export-settings")),
        (6usize, ("导入设置", "Import settings", "import-settings")),
    ] {
        let row = &SECTIONS[4].rows[idx];
        assert_eq!(label(row), label_zh);
        assert_eq!(label_in(row, Lang::En), label_en);
        assert_eq!(row.kind, RowKind::Action);
        assert!(row.param.is_none(), "动作行不能映射 Settings 字段");
        assert_eq!(options_in(row, Lang::Zh)[2], key);
        assert_eq!(options_in(row, Lang::En)[2], key, "动作 key 中英一致");
        assert_eq!(row.options.action_key(), Some(key));
        assert!(
            crate::settings_ui::action_is_immediate(key),
            "{} 必须属于单击动作白名单",
            label(row)
        );
        assert!(idx >= SECTIONS[4].groups[2].start, "{} 必须在「关于」组内", label(row));
    }

    // v0.13.0「发送测试通知」：通知分区第 9 行（本地推送组最后一行），单击动作。
    assert_eq!(SECTIONS[3].rows.len(), 9, "通知 = 消息 6 行 + 本地推送 3 行");
    let push_test = &SECTIONS[3].rows[8];
    assert_eq!(label(push_test), "发送测试通知");
    assert_eq!(label_in(push_test, Lang::En), "Send test notification");
    assert_eq!(push_test.kind, RowKind::Action);
    assert!(push_test.param.is_none(), "动作行不能映射 Settings 字段");
    assert_eq!(options_in(push_test, Lang::Zh), &["发送测试", "请稍候…", "push-test"]);
    assert_eq!(options_in(push_test, Lang::En), &["Test push", "Please wait…", "push-test"]);
    assert_eq!(push_test.options.action_key(), Some("push-test"));
    assert!(
        crate::settings_ui::action_is_immediate("push-test"),
        "发送测试通知必须属于单击动作白名单"
    );
    assert_eq!(
        SECTIONS[3].groups.last().map(|g| (zh(g.title), g.start)),
        Some(("本地推送", 6)),
        "本地推送组从第 6 行开始（启用 / 地址 / 发送测试）"
    );
}

// ---------------------------------------------------------------- v0.6.4 图标 + 小标题分组

#[test]
fn sections_carry_icons_and_groups() {
    use crate::text::GlyphId;
    let icons: Vec<GlyphId> = SECTIONS.iter().map(|d| d.icon).collect();
    assert_eq!(
        icons,
        vec![
            GlyphId::AppearanceTile,
            GlyphId::GestureTile,
            GlyphId::DoubleNote,
            GlyphId::BellClockTile,
            GlyphId::Folder,
        ],
        "分区↔图标绑定必须与用户口径一一对应"
    );
    let expected: [&[(&str, usize)]; 5] = [
        &[
            ("材质参数", 0),
            ("尺寸", 4),
            ("位置", 8),
            ("文字", 9),
            ("显示", 11),
            ("界面", 13),
        ],
        &[("展开", 0), ("收起", 2), ("贴边", 3)],
        &[("歌词", 0)],
        &[("消息", 0), ("本地推送", 6)],
        &[("通用", 0), ("启动", 1), ("关于", 2)],
    ];
    for (i, def) in SECTIONS.iter().enumerate() {
        let got: Vec<(&str, usize)> = def.groups.iter().map(|g| (zh(g.title), g.start)).collect();
        assert_eq!(got, expected[i], "分区 {} 的分组定义", def.id);
        assert_eq!(def.groups.first().map(|g| g.start), Some(0), "{} 第一组必须从第 0 行开始", def.id);
        for w in def.groups.windows(2) {
            assert!(w[0].start < w[1].start, "{} 分组 start 必须升序", def.id);
        }
        for g in def.groups {
            assert!(g.start < def.rows.len(), "{} 分组 start 越界", def.id);
        }
        // 英文分组标题都不含中文。
        for g in def.groups {
            assert_no_cjk(i18n::t_in(Lang::En, g.title), "分组标题");
        }
    }
}

#[test]
fn display_rows_and_def_index_mapping() {
    for def in SECTIONS {
        let items = display_items(def);
        assert_eq!(items.len(), def.rows.len() + def.groups.len(), "{} 显示行数", def.id);
        let mut data_seen = 0usize;
        let mut group_idx = 0usize;
        for (di, item) in items.iter().enumerate() {
            match item {
                DisplayItem::Header(title) => {
                    assert!(group_idx < def.groups.len(), "{} 小标题过多", def.id);
                    assert_eq!(*title, def.groups[group_idx].title, "{} 小标题 key/顺序", def.id);
                    assert_eq!(
                        data_seen, def.groups[group_idx].start,
                        "{} 小标题必须插在第 {} 行之前",
                        def.id, data_seen
                    );
                    assert_eq!(def_row_index(def, di), None, "小标题显示下标必须映射为 None");
                    group_idx += 1;
                }
                DisplayItem::Row(i) => {
                    assert_eq!(*i, data_seen, "{} 真实行顺序", def.id);
                    assert_eq!(def_row_index(def, di), Some(*i));
                    data_seen += 1;
                }
            }
        }
        assert_eq!(data_seen, def.rows.len(), "{} 真实行必须全部出现且顺序不变", def.id);
        assert_eq!(group_idx, def.groups.len());
    }
}

#[test]
fn every_interactive_display_row_maps_to_correct_param() {
    use std::collections::BTreeSet;
    let mut seen: BTreeSet<&'static str> = BTreeSet::new();
    for def in SECTIONS {
        for (di, item) in display_items(def).iter().enumerate() {
            let DisplayItem::Row(def_i) = item else { continue };
            let row = &def.rows[*def_i];
            assert_eq!(def_row_index(def, di), Some(*def_i), "{} display {} 映射", def.id, di);
            let Some(param) = row.param else {
                continue;
            };
            assert!(seen.insert(row.label), "行 key {} 重复映射", row.label);
            let mut st = Settings::default();
            param.set(&mut st, row.min);
            assert_eq!(param.get(&st), row.min, "{} 改 min 未落到字段", label(row));
            param.set(&mut st, row.max);
            assert_eq!(param.get(&st), row.max, "{} 改 max 未落到字段", label(row));
        }
    }
      assert_eq!(seen.len(), 29, "29 个可编辑行必须全部覆盖（v0.19.0 起 +主题图标）");
}

#[test]
fn rows_for_contains_header_rows_in_order() {
    for lang in [Lang::Zh, Lang::En] {
        let s = settings_with_lang(lang);
        for def in SECTIONS {
            let rows = rows_for(def, &s);
            assert_eq!(rows.len(), def.rows.len() + def.groups.len(), "{} 显示行数", def.id);
            let headers: Vec<&str> = rows
                .iter()
                .filter(|r| r.kind == RowKind::Header)
                .map(|r| r.label)
                .collect();
            let want: Vec<&str> = def.groups.iter().map(|g| i18n::t_in(lang, g.title)).collect();
            assert_eq!(headers, want, "{} 小标题行文案/顺序({lang:?})", def.id);
            for r in rows.iter().filter(|r| r.kind == RowKind::Header) {
                assert!(r.options.is_empty() && !r.disabled);
                assert!(!r.label.is_empty());
            }
        }
    }
}

// ---------------------------------------------------------------- v0.8 帧率上限

#[test]
fn frame_rate_choice_mapping_roundtrip() {
    assert_eq!(frame_cap_to_choice(30), 0);
    assert_eq!(frame_cap_to_choice(60), 1);
    assert_eq!(frame_cap_to_choice(120), 2);
    assert_eq!(frame_cap_to_choice(0), 3);
    assert_eq!(choice_to_frame_cap(0), 30);
    assert_eq!(choice_to_frame_cap(1), 60);
    assert_eq!(choice_to_frame_cap(2), 120);
    assert_eq!(choice_to_frame_cap(3), 0);
    assert_eq!(frame_cap_to_choice(144), 1);
    assert_eq!(choice_to_frame_cap(99), 60);
    for cap in [30u32, 60, 120, 0] {
        assert_eq!(choice_to_frame_cap(frame_cap_to_choice(cap)), cap, "cap={cap} 往返");
    }
    let mut s = Settings::default();
    assert_eq!(Param::FrameRate.get(&s), 1, "默认 60 → 下标 1");
    Param::FrameRate.set(&mut s, 2);
    assert_eq!(s.frame_rate_cap, 120);
    assert_eq!(Param::FrameRate.get(&s), 2);
    Param::FrameRate.set(&mut s, 3);
    assert_eq!(s.frame_rate_cap, 0, "无上限 = 0");
}

#[test]
fn frame_rate_120_supported_threshold() {
    assert!(!frame_rate_120_supported(0.0));
    assert!(!frame_rate_120_supported(59.94));
    assert!(!frame_rate_120_supported(60.0));
    assert!(!frame_rate_120_supported(100.0));
    assert!(!frame_rate_120_supported(117.9));
    assert!(frame_rate_120_supported(118.0));
    assert!(frame_rate_120_supported(119.0), "119/119.88 类模式必须视为支持");
    assert!(frame_rate_120_supported(119.88));
    assert!(frame_rate_120_supported(120.0));
    assert!(frame_rate_120_supported(144.0));
    assert!(frame_rate_120_supported(240.0));
    assert_eq!(frame_rate_choices_disabled(120.0), 0);
    assert_eq!(frame_rate_choices_disabled(144.0), 0);
    assert_eq!(frame_rate_choices_disabled(60.0), 1 << 2);
    assert_eq!(frame_rate_choices_disabled(59.94), 1 << 2);
}

#[test]
fn rows_for_frame_rate_row_reflects_display_refresh() {
    set_display_refresh_hz(120.0);
    for lang in [Lang::Zh, Lang::En] {
        let def = def_by_id("appearance");
        let s = settings_with_lang(lang);
        let rows = rows_for(def, &s);
        let idx = rows
            .iter()
            .position(|r| r.label == i18n::t_in(lang, i18n::K_ROW_FRAME_RATE))
            .expect("帧率行存在");
        assert_eq!(rows[idx].kind, RowKind::Choice);
        assert_eq!(rows[idx].value, 1, "默认 60 → 下标 1");
        assert_eq!(rows[idx].choices_disabled, 0, "120Hz 屏 → 120 档可选");
        let info = &rows[idx + 1];
        assert_eq!(info.kind, RowKind::Info, "紧跟一行只读「显示器刷新率」");
        assert_eq!(
            info.value_text,
            i18n::t_in(lang, i18n::K_INFO_HZ_120),
            "120Hz 屏刷新率只读文案({lang:?})"
        );
    }

    set_display_refresh_hz(60.0);
    let mut s120 = Settings::default();
    s120.frame_rate_cap = 120;
    let rows = rows_for(def_by_id("appearance"), &s120);
    let idx = rows.iter().position(|r| r.label == "帧率").expect("帧率行存在");
    assert_eq!(rows[idx].choices_disabled, 1 << 2, "60Hz 屏 → 120 档置灰");
    assert_eq!(rows[idx].value, 1, "存的 120 不可用 → 显示 60");
    assert_eq!(rows[idx + 1].value_text, "60 Hz（不支持 120 档）");
    set_display_refresh_hz(120.0);
}

#[test]
fn display_refresh_text_known_and_fallback() {
    set_display_refresh_hz(144.0);
    assert_eq!(display_refresh_text(Lang::Zh), "144 Hz（120 档可用）");
    assert_eq!(display_refresh_text(Lang::En), "144 Hz (120 mode available)");
    set_display_refresh_hz(59.94);
    assert_eq!(display_refresh_text(Lang::Zh), "低于 120 Hz（不支持 120 档）");
    assert_eq!(display_refresh_text(Lang::En), "Below 120 Hz (no 120 mode)");
    set_display_refresh_hz(117.0);
    assert_eq!(display_refresh_text(Lang::Zh), "低于 120 Hz（不支持 120 档）");
    set_display_refresh_hz(120.0);
    assert_eq!(display_refresh_text(Lang::Zh), "120 Hz（120 档可用）");
    assert_eq!(display_refresh_text(Lang::En), "120 Hz (120 mode available)");
    // 常见档位两语言都有对应串（30/50/60/72/75/90/100 不支持；120+ 支持）。
    for hz in [30.0f64, 50.0, 60.0, 72.0, 75.0, 90.0, 100.0] {
        set_display_refresh_hz(hz);
        let zh_txt = display_refresh_text(Lang::Zh);
        let en_txt = display_refresh_text(Lang::En);
        assert!(zh_txt.contains("不支持 120 档"), "{hz}Hz: {zh_txt}");
        assert!(en_txt.contains("no 120 mode"), "{hz}Hz: {en_txt}");
    }
    set_display_refresh_hz(120.0);
}

// ---------------------------------------------------------------- v0.9.0 字体族

#[test]
fn font_family_row_contract() {
    let row = &SECTIONS[0].rows[9];
    assert_eq!(label(row), "字体族");
    assert_eq!(row.kind, RowKind::Choice);
    assert_eq!((row.min, row.max, row.step), (0, 2, 1), "三档：0=系统默认/1=微软雅黑/2=思源黑体");
    assert_eq!(options_in(row, Lang::Zh), i18n::FONT_OPTIONS.zh);
    // 中文选项文案必须与 fonts 的档位标签一一对应（防两处漂移）。
    let labels: Vec<&str> = crate::fonts::FontFamily::ALL.iter().map(|f| f.label()).collect();
    assert_eq!(options_in(row, Lang::Zh), labels.as_slice(), "中文选项/顺序必须与 fonts::FontFamily::ALL 一致");
    assert_eq!(options_in(row, Lang::En), &["System", "YaHei", "Source"]);

    let mut s = Settings::default();
    assert_eq!(s.font_family, crate::fonts::FontFamily::System);
    assert_eq!(Param::FontFamily.get(&s), 0);
    for family in crate::fonts::FontFamily::ALL {
        Param::FontFamily.set(&mut s, family.index());
        assert_eq!(s.font_family, family, "下标 {} → {:?}", family.index(), family);
        assert_eq!(Param::FontFamily.get(&s), family.index(), "往返");
    }
    Param::FontFamily.set(&mut s, 99);
    assert_eq!(s.font_family, crate::fonts::FontFamily::System);
    Param::FontFamily.set(&mut s, -1);
    assert_eq!(s.font_family, crate::fonts::FontFamily::System);
}

#[test]
fn rows_for_font_family_reflects_availability() {
    let def = def_by_id("appearance");
    let rows = rows_for(def, &Settings::default());
    let idx = rows.iter().position(|r| r.label == "字体族").expect("字体族行存在");
    let row = &rows[idx];
    assert_eq!(row.kind, RowKind::Choice);
    assert_eq!(row.choices_disabled, crate::fonts::disabled_mask(), "置灰位来自真实探测");
    assert_eq!(
        row.value,
        crate::fonts::display_index(Settings::default().font_family),
        "默认档显示下标"
    );
    let mask = crate::fonts::disabled_mask();
    if let Some(unavailable) = crate::fonts::FontFamily::ALL
        .iter()
        .copied()
        .find(|f| mask & (1u8 << f.index()) != 0)
    {
        let mut s = Settings::default();
        s.font_family = unavailable;
        let rows = rows_for(def, &s);
        let row = rows.iter().find(|r| r.label == "字体族").expect("字体族行存在");
        let shown = crate::fonts::FontFamily::from_index(row.value);
        assert_ne!(shown, unavailable, "不可用档不能显示为选中");
        assert_eq!(mask & (1u8 << row.value), 0, "显示档必须可选（回退到实际生效档）");
    }
}

// ---------------------------------------------------------------- v0.9.2 中英双语

/// 语言行契约：系统分区第一行、Choice 两档、Param 往返、选项双语。
#[test]
fn language_row_contract() {
    let row = &SECTIONS[4].rows[0];
    assert_eq!(label(row), "语言");
    assert_eq!(label_in(row, Lang::En), "Language");
    assert_eq!(row.kind, RowKind::Choice);
    assert_eq!(row.param, Some(Param::Language));
    assert_eq!((row.min, row.max, row.step), (0, 1, 1), "两档 0=zh-CN / 1=en-US");
    assert_eq!(options_in(row, Lang::Zh), &["中文", "英文"]);
    assert_eq!(options_in(row, Lang::En), &["ZH", "EN"]);
    assert!(!row_disabled(row, &Settings::default()), "语言行永远可操作");

    let mut s = Settings::default();
    assert_eq!(s.language, Lang::Zh, "默认 zh-CN");
    assert_eq!(Param::Language.get(&s), 0);
    Param::Language.set(&mut s, 1);
    assert_eq!(s.language, Lang::En);
    assert_eq!(Param::Language.get(&s), 1);
    Param::Language.set(&mut s, 0);
    assert_eq!(s.language, Lang::Zh, "切回中文");
    // 越界防御：壳只会给 0/1，其余值回落中文。
    Param::Language.set(&mut s, 9);
    assert_eq!(s.language, Lang::Zh);
    Param::Language.set(&mut s, -1);
    assert_eq!(s.language, Lang::Zh);
}

/// `rows_for` 双语快照：标签/单位/选项/值全部按 `Settings::language` 解析，且英文不含 CJK。
#[test]
fn rows_for_language_bilingual_snapshot() {
    for lang in [Lang::Zh, Lang::En] {
        let s = settings_with_lang(lang);
        let mut row_count = 0usize;
        for def in SECTIONS {
            let rows = rows_for(def, &s);
            assert_eq!(rows.len(), def.rows.len() + def.groups.len());
            for r in &rows {
                assert!(!r.label.is_empty(), "空标签({lang:?}) section={}", def.id);
                if r.kind == RowKind::Header {
                    assert_eq!(r.unit, "", "Header 行无单位");
                }
                row_count += 1;
            }
            // 逐条 real row：与 RowDef 的解析结果一致。
            for (i, drow) in def.rows.iter().enumerate() {
                let display_idx = display_items(def)
                    .iter()
                    .position(|it| matches!(it, DisplayItem::Row(j) if *j == i))
                    .expect("real row 必在显示项里");
                let r = &rows[display_idx];
                assert_eq!(r.label, i18n::t_in(lang, drow.label), "标签({lang:?})");
                assert_eq!(r.desc, i18n::t_in(lang, drow.desc), "描述({lang:?})");
                assert_eq!(r.unit, unit_in(drow, lang), "单位({lang:?})");
                assert_eq!(r.options, options_in(drow, lang), "选项({lang:?})");
                if lang == Lang::En {
                    assert_no_cjk(r.label, "行标签");
                    assert_no_cjk(r.desc, "行描述");
                    for opt in r.options {
                        assert_no_cjk(opt, "选项");
                    }
                    if !r.unit.trim().is_empty() {
                        assert_no_cjk(r.unit, "单位");
                    }
                    if r.kind != RowKind::Info && !r.value_text.is_empty() {
                        assert_no_cjk(r.value_text, "值文本");
                    }
                }
            }
        }
        assert!(row_count > 0);
    }
    // 关键样本：同一行两种语言。
    let zh_rows = rows_of("habits", &settings_with_lang(Lang::Zh));
    let en_rows = rows_of("habits", &settings_with_lang(Lang::En));
    // habits 显示项：header(0) 展开方式(1) 悬停延迟(2) header(3) 自动收起(4) header(5) 贴边等待(6)…
    assert_eq!(zh_rows[2].label, "悬停展开延迟");
    assert_eq!(en_rows[2].label, "Hover delay");
    assert_eq!(zh_rows[6].unit, " s");
    assert_eq!(en_rows[6].unit, " s");
    assert_eq!(zh_rows[2].value_text, "", "非 0 秒无值文本");
    assert_eq!(en_rows[2].value_text, "");
    // 系统分区：语言行 + 启动/关于 组标题英文。
    let en_sys = rows_of("system", &settings_with_lang(Lang::En));
    assert_eq!(en_sys[0].label, "General");
    assert_eq!(en_sys[1].label, "Language");
    assert_eq!(en_sys[2].label, "Startup");
    assert_eq!(en_sys[3].label, "Launch at login");
    assert_eq!(en_sys[4].label, "About");
    assert_eq!(en_sys[5].label, "Version");
    assert_eq!(en_sys[6].label, "Log file");
    assert_eq!(en_sys[7].label, "Export logs");
    assert_eq!(en_sys[8].label, "Export settings");
    assert_eq!(en_sys[9].label, "Import settings");
    assert_eq!(en_sys[9].kind, RowKind::Action);
    assert_eq!(en_sys[9].options, &["Import…", "Please wait…", "import-settings"]);
}

/// 所有可编辑行（含语言行）中英都有非空标签/选项/单位（缺 key 会触发 debug 断言或空串）。
#[test]
fn every_row_has_bilingual_text() {
    for lang in [Lang::Zh, Lang::En] {
        for def in SECTIONS {
            for row in def.rows {
                assert!(!i18n::t_in(lang, row.label).is_empty(), "缺标签 key: {}", row.label);
                assert!(!i18n::t_in(lang, row.desc).is_empty(), "缺描述 key: {}", row.desc);
                if !row.unit.is_empty() {
                    assert!(!i18n::t_in(lang, row.unit).is_empty(), "缺单位 key: {}", row.unit);
                }
                for opt in row.options.get(lang) {
                    assert!(!opt.is_empty());
                }
            }
          }
      }
  }

  /// v0.26.3：plugin_center 的「上移+下移」合并行（ActionPair）字段契约：
  /// options 四项 = [上移, 下移, 上移 key, 下移 key]；首项禁上移（bit0）、末项禁下移（bit1）；行本身不禁用。
  #[test]
  fn action_pair_row_contract() {
      let r = p_action_pair(
          plugin::ui(Lang::Zh, PT::TabUp),
          plugin::ui(Lang::Zh, PT::TabDown),
          "2/5 媒体".into(),
          "功能区顺序 2/5".into(),
          "plugin:tab-up:builtin:media".into(),
          "plugin:tab-down:builtin:media".into(),
          true,
          false,
      );
      assert_eq!(r.kind, RowKind::ActionPair);
      assert_eq!(r.label, "2/5 媒体");
      assert_eq!(r.desc, "功能区顺序 2/5");
      assert_eq!(
          r.options,
          &["上移", "下移", "plugin:tab-up:builtin:media", "plugin:tab-down:builtin:media"]
      );
      assert_eq!(r.choices_disabled, 0b01, "首项：仅上移置灰");
      assert!(!r.disabled, "整行仍可操作（下移可用）");
      // 末项：仅下移置灰；中间项两个都可用
      let last = p_action_pair("上移", "下移", "5/5 剪贴板".into(), "".into(), "k-up".into(), "k-down".into(), false, true);
      assert_eq!(last.choices_disabled, 0b10);
      let mid = p_action_pair("Move up", "Move down", "3/5 待办".into(), "".into(), "k-up".into(), "k-down".into(), false, false);
      assert_eq!(mid.choices_disabled, 0);
      assert_eq!(mid.options[0], "Move up");
      assert_eq!(mid.options[1], "Move down");
      // 标签超长时截断到 20 字符以内（列宽 187 DIP 能容纳「序号 名称」）
      let long = p_action_pair("上移", "下移", "2/5 这是一个特别特别特别长的插件名称".into(), "".into(), "u".into(), "d".into(), false, false);
      assert!(long.label.chars().count() <= 20, "label chars={}", long.label.chars().count());
  }
  
  }
