//! 用户设置：`%APPDATA%\MLand\settings.json`（沿用 position.json 的回退链）。
//!
//! 字段全部热生效：尺寸 / 圆角 / 带宽 / 色散 / 色调 / 字号缩放 / 字体族 / 开机自启。
//! 不引入 serde：JSON 手工读写；文件损坏（缺字段/解析失败/值非法）→ 回退默认并记日志。

use std::path::PathBuf;

pub const AUTOSTART_RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
pub const AUTOSTART_VALUE: &str = "MLand";
/// task-18：旧值名（仅用于一次性迁移）。
pub const AUTOSTART_VALUE_OLD: &str = "FlyDark";

/// 展开方式（v0.5.3，对齐 fly-island 的 `expandTrigger`）：
/// - `Click`：点收起胶囊才展开；展开后只有点顶栏 collapse 区/ESC/托盘才收起；**绝不自动收回**；
/// - `Hover`：光标在收起胶囊上停留 `hover_expand_secs` 秒自动展开（默认 2 秒；0 = 碰到就展开）。
///
/// 自动收起只属于 Hover 模式（`auto_collapse_secs`，0 = 移出立即收起）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpandMode {
    Click,
    Hover,
}

impl ExpandMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ExpandMode::Click => "click",
            ExpandMode::Hover => "hover",
        }
    }

    /// 从 JSON 字符串解析；未知值 → 默认 Hover（旧配置/手改文件不能弄坏手感）。
    fn from_json(value: Option<&str>) -> ExpandMode {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("click") => ExpandMode::Click,
            Some("hover") => ExpandMode::Hover,
            _ => ExpandMode::Hover,
        }
    }
}

impl Default for ExpandMode {
    fn default() -> Self {
        ExpandMode::Hover
    }
}

/// v0.9.1「色调跟随系统」的色调模式：
/// - `Clear`：通透（定稿默认，与 v0.9.0 行为一致）；
/// - `Dark`：深色玻璃；
/// - `System`：跟随 Windows「应用模式」（`AppsUseLightTheme`：浅色 → 通透，深色 → 深色）。
///
/// 玻璃外观冻结：本枚举只决定**选择哪个既有 tone**（`params.rs` 的 tint/light 常量），
/// 不引入任何新玻璃参数。持久化 JSON 键 `toneMode`（字符串）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToneMode {
    Clear,
    Dark,
    System,
}

impl ToneMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ToneMode::Clear => "clear",
            ToneMode::Dark => "dark",
            ToneMode::System => "system",
        }
    }

    /// 从 JSON 字符串解析（大小写无关）；未知值返回 `None`（调用方按回退链处理）。
    pub fn parse_json(value: &str) -> Option<ToneMode> {
        match value.trim().to_ascii_lowercase().as_str() {
            "clear" => Some(ToneMode::Clear),
            "dark" => Some(ToneMode::Dark),
            "system" => Some(ToneMode::System),
            _ => None,
        }
    }

    /// Choice 下标（0=通透 / 1=深色 / 2=跟随系统；与 settings_content 的 options 顺序一致）。
    pub fn index(self) -> i32 {
        match self {
            ToneMode::Clear => 0,
            ToneMode::Dark => 1,
            ToneMode::System => 2,
        }
    }

    /// Choice 下标 → 模式；越界值回落通透（壳只会给 0/1/2，这里兜底防手改）。
    pub fn from_index(value: i32) -> ToneMode {
        match value {
            1 => ToneMode::Dark,
            2 => ToneMode::System,
            _ => ToneMode::Clear,
        }
    }
}

impl Default for ToneMode {
    fn default() -> Self {
        ToneMode::Clear
    }
}

/// 解析出**实际生效**的 tone（唯一有效值入口）：
/// `System` 模式 → 取反系统浅色标记（`system_light = true` 表示 Windows 当前浅色 → 通透）。
///
/// 纯函数，单测覆盖；启动 / 设置热应用 / `WM_SETTINGCHANGE` 三处共用，保证只有一条解析口径。
pub fn resolve_dark_tone(mode: ToneMode, system_light: bool) -> bool {
    match mode {
        ToneMode::Clear => false,
        ToneMode::Dark => true,
        ToneMode::System => !system_light,
    }
}

/// v0.11.0 设置窗界面主题（与岛玻璃 `ToneMode` **正交**：只决定设置窗的明暗配色）：
/// - `System`：跟随 Windows「应用模式」（`AppsUseLightTheme`：浅色 → 浅色界面，深色 → 深色界面）；
/// - `Light`：固定浅色；
/// - `Dark`：固定深色。
///
/// 持久化 JSON 键 `uiTheme`（字符串 `system` / `light` / `dark`）；旧配置缺键 / 非法值 → `System`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiTheme {
    System,
    Light,
    Dark,
}

impl UiTheme {
    pub fn as_str(self) -> &'static str {
        match self {
            UiTheme::System => "system",
            UiTheme::Light => "light",
            UiTheme::Dark => "dark",
        }
    }

    /// 从 JSON 字符串解析（大小写无关）；未知值返回 `None`（调用方按回退链处理）。
    pub fn parse_json(value: &str) -> Option<UiTheme> {
        match value.trim().to_ascii_lowercase().as_str() {
            "system" => Some(UiTheme::System),
            "light" => Some(UiTheme::Light),
            "dark" => Some(UiTheme::Dark),
            _ => None,
        }
    }

    /// 宽松解析（settings.json 缺键/非法值用）：缺失或未知 → `System`。
    pub fn from_json(value: Option<&str>) -> UiTheme {
        value.and_then(UiTheme::parse_json).unwrap_or(UiTheme::System)
    }

    /// Choice 下标（0=跟随系统 / 1=浅色 / 2=深色；与 `UI_THEME_OPTIONS` 顺序一致）。
    pub fn index(self) -> i32 {
        match self {
            UiTheme::System => 0,
            UiTheme::Light => 1,
            UiTheme::Dark => 2,
        }
    }

    /// Choice 下标 → 模式；越界值回落 `System`（壳只会给 0/1/2，这里兜底防手改）。
    pub fn from_index(value: i32) -> UiTheme {
        match value {
            1 => UiTheme::Light,
            2 => UiTheme::Dark,
            _ => UiTheme::System,
        }
    }
}

impl Default for UiTheme {
    fn default() -> Self {
        UiTheme::System
    }
}

/// 解析出**实际生效**的界面深浅（唯一有效值入口）：`true` = 深色设置界面。
///
/// - `Light` → 恒浅色；`Dark` → 恒深色；`System` → 取反系统浅色标记（与 `resolve_dark_tone` 同口径）。
/// - 纯函数，单测覆盖；启动 / 设置热应用 / `WM_SETTINGCHANGE` 三处共用这一条口径。
/// - **与 `toneMode` 无关**：岛玻璃色调不会影响设置窗明暗，反之亦然。
  pub fn resolve_ui_theme(mode: UiTheme, system_light: bool) -> bool {
      match mode {
          UiTheme::System => !system_light,
          UiTheme::Light => false,
          UiTheme::Dark => true,
      }
  }

  /// v0.19.0 主题图标（托盘图标用哪套底板；两套图标都随 exe 内嵌）：
  /// - `Dark`（默认）：黑色底板 + 中空液态玻璃环（v0.18.9）；
  /// - `Light`：白色底板 + 中空液态玻璃环（v0.18.8）。
  ///
  /// 持久化 JSON 键 `iconTheme`（字符串 `dark` / `light`）；旧配置缺键 / 非法值 → `Dark`。
  #[derive(Clone, Copy, Debug, PartialEq, Eq)]
  pub enum IconTheme {
      Dark,
      Light,
  }

  impl IconTheme {
      pub fn as_str(self) -> &'static str {
          match self {
              IconTheme::Dark => "dark",
              IconTheme::Light => "light",
          }
      }

      pub fn parse_json(value: &str) -> Option<IconTheme> {
          match value.trim().to_ascii_lowercase().as_str() {
              "dark" => Some(IconTheme::Dark),
              "light" => Some(IconTheme::Light),
              _ => None,
          }
      }

      pub fn from_json(value: Option<&str>) -> IconTheme {
          value.and_then(IconTheme::parse_json).unwrap_or(IconTheme::Dark)
      }

      /// Choice 下标（0=深色 / 1=浅色；与 `ICON_THEME_OPTIONS` 顺序一致）。
      pub fn index(self) -> i32 {
          match self {
              IconTheme::Dark => 0,
              IconTheme::Light => 1,
          }
      }

      /// Choice 下标 → 模式；越界值回落深色（壳只会给 0/1，这里兜底防手改）。
      pub fn from_index(value: i32) -> IconTheme {
          match value {
              1 => IconTheme::Light,
              _ => IconTheme::Dark,
          }
      }

      /// 是否使用浅色底板图标（true = 白底 `app-light.ico`；false = 黑底 `app.ico`）。
      pub fn is_light(self) -> bool {
          matches!(self, IconTheme::Light)
      }
  }

  impl Default for IconTheme {
      fn default() -> Self {
          IconTheme::Dark
      }
  }

#[derive(Clone, Debug)]
pub struct Settings {
    pub collapsed_w: i32,
    pub collapsed_h: i32,
    pub expanded_w: i32,
    pub expanded_h: i32,
    /// 圆角：参考面板（780×250）上的 CSS px，0..120，默认 55。
    pub radius: f32,
    /// 带宽：参考面板上的 CSS px，4..100，默认 45。
    pub band: f32,
    /// 色散倍率，0..24，默认 7。
    pub ca: f32,
    /// v0.9.1 色调模式：通透（默认）/ 深色 / 跟随系统。JSON 键 `toneMode`；
    /// 旧配置的 `tone` 字符串 / 更旧的 `darkTone` bool 在 [`parse`] 里自动迁移。
    /// 实际生效值由 [`resolve_dark_tone`] 结合系统浅色标记算出（玻璃参数定义不变）。
    pub tone_mode: ToneMode,
    /// 字号缩放 0.8..1.5（80%..150%）。
    pub font_scale: f32,
    /// v0.9.0 字体族（[`crate::fonts::FontFamily`]）：默认 `System` = Segoe UI
    /// （= v0.8.2 的现行为，升级不改外观）；`Yahei` = 显式微软雅黑；`SourceHan` = 思源黑体
    /// （系统未安装则设置窗置灰不可选，实际回退链见 `fonts.rs`）。JSON 键 `fontFamily`；
    /// 旧配置缺键 → `system`。
    pub font_family: crate::fonts::FontFamily,
    /// 开机自启（HKCU Run）。
    pub autostart: bool,
    /// 贴边等待秒数，2..=10（默认 5）：tuck 拉出后鼠标离开多久收回顶部细线。
    pub tuck_delay_secs: u32,
    /// 永不贴边：true 时拖到顶边松手也不缩成细线（默认 false）。
    pub tuck_never: bool,
    /// 展开方式（v0.5.3）：点击展开 / 悬停展开，默认 Hover。
    pub expand_mode: ExpandMode,
    /// 悬停展开延迟秒数，..=8（默认 2；**0 = 碰到立即展开**；仅 Hover 模式生效）。
    pub hover_expand_secs: u32,
    /// 展开后自动收起秒数，0..=15（默认 3；**0 = 移出立即收起**；仅 Hover 模式生效）。
    pub auto_collapse_secs: u32,
    /// 消息页最多显示条数，1..=5（默认 3；v0.5.9 自适应界面）。
    ///
    /// 语义：展开面板高度会按 `min(本值, 实际通知数)` 自适应加长；内容不足时留空，
    /// 面板不低于 `expanded_h`。JSON 键 `messagesRows`。
    pub messages_rows: u32,
    /// v0.6.8：收到新通知时自动弹出展示（**默认开**；旧配置缺键 = 开）。
    ///
    /// 语义：开启时通知 worker 在「岛收起且可见」时后台慢轮询发现新通知 → 自动切「消息」tab 并展开，
    /// 停留 6s 后自动收起并恢复原 tab；用户一动手就取消自动收起。JSON 键 `autoPopNotifications`。
    pub auto_pop_notifications: bool,
    /// v0.6.9：自动弹出停留时长（秒），1..=10，默认 **6**。JSON 键 `autoPopSecs`；旧配置缺键=6。
    ///
    /// 只对**下一次**弹出生效（正在弹出的这一轮保持原 deadline，避免中途跳变）。
    pub auto_pop_secs: u32,
    /// 媒体页歌词区最多显示行数，1..=7（默认 3；v0.5.9 自适应界面）。
    ///
    /// 语义：展开面板高度会按 `min(本值, 实际歌词行数)` 自适应加长；内容不足时留空，
    /// 面板不低于 `expanded_h`。JSON 键 `lyricsLines`。
    pub lyrics_lines: u32,
    /// v0.6.13：QQ 独立消息通道（默认开）。
    pub qq_channel_enabled: bool,
    /// v0.6.13：微信独立消息通道（默认开；实验特性，Qt 辅助功能可能影响稳定性/账号限制）。
    pub wechat_channel_enabled: bool,
    /// v0.6.13：通道 5s 轮询兜底（默认开；闪动丢失时补消息）。
    pub channel_poll_fallback: bool,
    /// v0.13.0：本地推送服务（默认开；仅监听 `127.0.0.1:47891` 回环）。JSON 键 `pushEnabled`。
    ///
    /// 关闭后释放回环端口（外部推送连接被拒）；设置窗「通知 → 本地推送」可开关 / 发测试通知。
    pub push_enabled: bool,
    /// v0.6.1 歌词偏移微调（秒）：-6.0..=6.0，默认 0.0，吸附到 0.5 步进。
    ///
    /// 语义：渲染位置 = `clamp(播放位置 + 本值, 0, duration)`。KRC 逐字歌词与
    /// Apple Music 等播放器版本可能整体偏移（同一首歌时长不同），用户用它手动对齐。
    /// JSON 键 `lyricsOffsetSecs`；旧配置缺键 → 0.0。
    pub lyrics_offset_secs: f32,
    /// v0.8 帧率上限（外观设置）：`0` = 无上限（跟随岛所在显示器刷新率）；否则 30 / 60 / 120。
    ///
    /// 语义：
    /// - **动画 present 频率 + 抓屏采样频率**都按本值封顶（120 在 <118Hz 显示器上回退 60，见 main 侧）；
    /// - **内容重绘**（歌词擦除/滚动、进度等局部重绘）另有独立上限 = `min(60, 本值有效帧率)`，
    ///   避免 120 档把歌词块重绘率拉到渲染帧率（实测会白烧 2 倍 CPU）；
    /// - 收起空闲的 5fps 慢档不受影响（本来低于任何上限）。
    ///
    /// JSON 键 `frameRateCap`；旧配置缺键 → 60（保持 v0.7.5 行为）。
    pub frame_rate_cap: u32,
    /// v0.9.2 界面语言（[`crate::i18n::Lang`]）：`zh-CN`（默认）/ `en-US`。
    ///
    /// 只影响**用户可见静态文案**（设置窗/托盘/岛内静态标签/MessageBox），不影响日志/动态内容。
    /// JSON 键 `language`；旧配置缺键 / 非法值 → `zh-CN`（不判整份损坏）。
    pub language: crate::i18n::Lang,
    /// v0.11.0 设置窗界面主题：跟随系统（默认）/ 浅色 / 深色。JSON 键 `uiTheme`；
    /// 旧配置缺键 / 非法值 → `System`（不判整份损坏）。实际深浅由 [`resolve_ui_theme`] 结合
      /// 系统浅色标记算出；与 `tone_mode` 正交，不影响岛玻璃。
      pub ui_theme: UiTheme,
      /// v0.19.0 主题图标：托盘图标底板（`dark` 黑底默认 / `light` 白底）。JSON 键 `iconTheme`；
      /// 旧配置缺键 / 非法值 → `Dark`（保持当前外观，不判整份损坏）。两套 ICO 都嵌在 exe 里。
      pub icon_theme: IconTheme,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            collapsed_w: 340,
            collapsed_h: 38,
            expanded_w: 640,
            expanded_h: 320,
            radius: 55.0,
            band: 45.0,
            ca: 7.0,
            tone_mode: ToneMode::Clear,
            font_scale: 1.0,
            font_family: crate::fonts::FontFamily::System,
            autostart: false,
            tuck_delay_secs: 5,
            tuck_never: false,
            expand_mode: ExpandMode::Hover,
            hover_expand_secs: 2,
            auto_collapse_secs: 3,
            messages_rows: 3,
            auto_pop_notifications: true,
            auto_pop_secs: 6,
            qq_channel_enabled: true,
            wechat_channel_enabled: true,
            channel_poll_fallback: true,
            push_enabled: true,
            lyrics_lines: 3,
            lyrics_offset_secs: 0.0,
            frame_rate_cap: 60,
              language: crate::i18n::Lang::Zh,
              ui_theme: UiTheme::System,
              icon_theme: IconTheme::Dark,
        }
    }
}

impl Settings {
    /// 把每个字段夹到任务规定的范围内。
    pub fn clamp(&mut self) {
        self.collapsed_w = self.collapsed_w.clamp(160, 720);
        self.collapsed_h = self.collapsed_h.clamp(26, 60);
        self.expanded_w = self.expanded_w.clamp(400, 1200);
        self.expanded_h = self.expanded_h.clamp(160, 520);
        self.radius = self.radius.clamp(0.0, 120.0);
        self.band = self.band.clamp(4.0, 100.0);
        self.ca = self.ca.clamp(0.0, 24.0);
        self.font_scale = self.font_scale.clamp(0.8, 1.5);
        self.tuck_delay_secs = self.tuck_delay_secs.clamp(2, 10);
        self.hover_expand_secs = self.hover_expand_secs.clamp(0, 8);
        self.auto_collapse_secs = self.auto_collapse_secs.clamp(0, 15);
        // v0.5.9 自适应界面：显示条数/行数的预设范围（1..=5 / 1..=7）。
        self.messages_rows = self.messages_rows.clamp(1, 5);
        // v0.6.9：自动弹出停留 1..=10 秒。
        self.auto_pop_secs = self.auto_pop_secs.clamp(1, 10);
        self.lyrics_lines = self.lyrics_lines.clamp(1, 7);
        // v0.6.1 歌词偏移：-6..=6 秒 + 吸附到 0.5 步进（NaN → 0；±Inf 由 clamp 夹到边界）。
        if self.lyrics_offset_secs.is_nan() {
            self.lyrics_offset_secs = 0.0;
        }
        let clamped = self.lyrics_offset_secs.clamp(-6.0, 6.0);
        let snapped = (clamped * 2.0).round() / 2.0;
        // 归一化 -0.0 → 0.0，避免 JSON 写出 "-0.0" / 值文本判断走错分支。
        self.lyrics_offset_secs = if snapped == 0.0 { 0.0 } else { snapped };
        // v0.8 帧率上限：只允许 0（无上限）/ 30 / 60 / 120，非法值回落 60（= v0.7.5 行为）。
        if !matches!(self.frame_rate_cap, 0 | 30 | 60 | 120) {
            self.frame_rate_cap = 60;
        }
    }

    /// 贴边等待毫秒数（= tuck_delay_secs × 1000；clamp 后必在 2000..=10000）。
    pub fn tuck_delay_ms(&self) -> i32 {
        (self.tuck_delay_secs.clamp(2, 10) as i32) * 1000
    }

    /// 悬停展开阈值毫秒数（= hover_expand_secs × 1000；clamp 后必在 0..=8000；0 = 碰到立即展开）。
    pub fn hover_expand_ms(&self) -> i32 {
        (self.hover_expand_secs.clamp(0, 8) as i32) * 1000
    }

    /// 展开后自动收起毫秒数（= auto_collapse_secs × 1000；0 = 移出立即收起）。
    pub fn auto_collapse_ms(&self) -> i32 {
        (self.auto_collapse_secs.clamp(0, 15) as i32) * 1000
    }

    /// v0.6.1 歌词偏移毫秒数（= clamp 后的 lyrics_offset_secs × 1000；-6000..=6000）。
    pub fn lyrics_offset_ms(&self) -> i64 {
        (self.lyrics_offset_secs.clamp(-6.0, 6.0) as f64 * 1000.0).round() as i64
    }
}

// ---------------------------------------------------------------- JSON（手工读写）

pub(crate) fn json_int(text: &str, key: &str) -> Option<i32> {
    let needle = format!("\"{key}\"");
    let idx = text.find(&needle)? + needle.len();
    let rest = text[idx..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let end = rest
        .find(|c: char| !(c == '-' || c.is_ascii_digit()))
        .unwrap_or(rest.len());
    rest[..end].parse::<i32>().ok()
}

pub(crate) fn json_float(text: &str, key: &str) -> Option<f32> {
    let needle = format!("\"{key}\"");
    let idx = text.find(&needle)? + needle.len();
    let rest = text[idx..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let end = rest
        .find(|c: char| !(c == '-' || c == '.' || c.is_ascii_digit()))
        .unwrap_or(rest.len());
    rest[..end].parse::<f32>().ok()
}

pub(crate) fn json_bool(text: &str, key: &str) -> Option<bool> {
    let needle = format!("\"{key}\"");
    let idx = text.find(&needle)? + needle.len();
    let rest = text[idx..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

pub(crate) fn json_string(text: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let idx = text.find(&needle)? + needle.len();
    let rest = text[idx..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn parse(text: &str) -> Option<Settings> {
    let mut s = Settings {
        collapsed_w: json_int(text, "collapsedW")?,
        collapsed_h: json_int(text, "collapsedH")?,
        expanded_w: json_int(text, "expandedW")?,
        expanded_h: json_int(text, "expandedH")?,
        radius: json_float(text, "radius")?,
        band: json_float(text, "band")?,
        ca: json_float(text, "ca")?,
        // v0.9.1 色调模式迁移：新键 toneMode 优先；旧键 tone 字符串；更旧 darkTone bool；
        // 缺键/非法值一律回落通透（与 v0.9.0 默认一致）。注意 tone 不再用 `?`：
        // 只有 darkTone 的旧文件不能被当成「整份损坏」。
        tone_mode: {
            let from_mode = json_string(text, "toneMode").and_then(|v| ToneMode::parse_json(&v));
            let from_tone = json_string(text, "tone").map(|v| {
                if v.trim().eq_ignore_ascii_case("dark") {
                    ToneMode::Dark
                } else {
                    ToneMode::Clear
                }
            });
            let from_legacy = json_bool(text, "darkTone")
                .map(|dark| if dark { ToneMode::Dark } else { ToneMode::Clear });
            from_mode.or(from_tone).or(from_legacy).unwrap_or_default()
        },
        font_scale: json_int(text, "fontPercent")? as f32 / 100.0,
        // v0.9.0 字体族：旧配置没有该键 → 默认 system（= v0.8.2 的 Segoe UI 外观，升级不变）。
        // 未知/非法值同样回落 system（缺字段不能让整份配置失效）。
        font_family: crate::fonts::FontFamily::from_json(json_string(text, "fontFamily").as_deref()),
        autostart: json_bool(text, "autostart")?,
        // 新字段：旧配置没有这两个键 → 用默认值（缺少它们不能让整份配置失效）；
        // 值非法/为负时同样回落默认，范围夹取交给 clamp()。
        tuck_delay_secs: json_int(text, "tuck_delay_secs")
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(5),
        tuck_never: json_bool(text, "tuck_never").unwrap_or(false),
        // v0.5.3 展开方式：旧配置没有这三个键 → 用默认值（Hover / 2s / 3s），
        // 缺字段不能让整份配置失效；未知/非法值同理回落默认，范围夹取交给 clamp()。
        expand_mode: ExpandMode::from_json(json_string(text, "expandMode").as_deref()),
        hover_expand_secs: json_int(text, "hoverExpandSecs")
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(2),
        auto_collapse_secs: json_int(text, "autoCollapseSecs")
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(3),
        // v0.5.9 自适应界面：旧配置没有这两个键 → 用默认 3/3（缺字段不能让整份配置失效）；
        // 负数/非法值同样回落默认，范围（1..=5 / 1..=7）夹取交给 clamp()。
        messages_rows: json_int(text, "messagesRows")
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(3),
        // v0.6.8 自动弹出：旧配置没有该键 → 默认**开**；非法值同样回落开
        // （不能用 `?`：缺键不能让整份配置失效）。
        auto_pop_notifications: json_bool(text, "autoPopNotifications").unwrap_or(true),
        qq_channel_enabled: json_bool(text, "qqChannelEnabled").unwrap_or(true),
        wechat_channel_enabled: json_bool(text, "wechatChannelEnabled").unwrap_or(true),
        channel_poll_fallback: json_bool(text, "channelPollFallback").unwrap_or(true),
        push_enabled: json_bool(text, "pushEnabled").unwrap_or(true),
        // v0.6.9 弹出停留秒数：旧配置没有该键 → 默认 6；非数字/负数同样回落 6，
        // 范围 1..=10 交给 clamp()。
        auto_pop_secs: json_int(text, "autoPopSecs")
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(6),
        lyrics_lines: json_int(text, "lyricsLines")
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(3),
        // v0.6.1 歌词偏移：旧配置没有该键 → 默认 0.0；非法值回落默认；
        // 范围（-6..=6）与 0.5 吸附统一交给 clamp()。
        lyrics_offset_secs: json_float(text, "lyricsOffsetSecs").unwrap_or(0.0),
        // v0.8 帧率上限：旧配置没有该键 → 默认 60（保持 v0.7.5 行为）；非法值回落 60，
        // 合法集合（0/30/60/120）由 clamp() 统一兜底（负数/其它值 → 60）。
        frame_rate_cap: json_int(text, "frameRateCap")
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(60),
        // v0.9.2 界面语言：旧配置没有该键 → 默认 zh-CN；非法值同样回落 zh-CN
        // （不能用 `?`：缺键不能让整份配置失效）。
        language: crate::i18n::Lang::parse(json_string(text, "language").as_deref()),
          // v0.11.0 界面主题：旧配置缺键 → 跟随系统；非法值同样回落 System（同样不能用 `?`）。
          ui_theme: UiTheme::from_json(json_string(text, "uiTheme").as_deref()),
          // v0.19.0 主题图标：旧配置缺键 → 深色（默认）；非法值回落深色。
          icon_theme: IconTheme::from_json(json_string(text, "iconTheme").as_deref()),
    };
    s.clamp();
    Some(s)
}

/// 全部已知 JSON 键数量（= 导出文件 `settings` 对象的键数）。
///
/// 用途：导出成功提示里的「N 项设置」以及单测对账；新增字段时必须同步 `render`/`parse`/
/// [`parse_lenient`] 与这个常量（单测 `known_key_count_matches_render` 守护）。
///
/// v0.9.1：25 → 26。新增 `toneMode` 的同时仍保留写 `tone`（旧版本回滚读取兼容），
/// 所以键数 = 字段数 + 1；`parse_lenient` 对两个键**分别计数**（旧文件只有 `tone` 时识别数正确）。
/// v0.9.2：26 → 27（新增 `language`）。
/// v0.11.0：27 → 28（新增 `uiTheme`）。
  /// v0.13.0：28 → 29（新增 `pushEnabled`）。
  /// v0.19.0：29 → 30（新增 `iconTheme`）。
  pub(crate) const KNOWN_KEY_COUNT: usize = 30;

pub(crate) fn render(s: &Settings) -> String {
    format!(
        "{{\n  \"collapsedW\": {},\n  \"collapsedH\": {},\n  \"expandedW\": {},\n  \"expandedH\": {},\n  \"radius\": {:.2},\n  \"band\": {:.2},\n  \"ca\": {:.2},\n  \"tone\": \"{}\",\n  \"toneMode\": \"{}\",\n  \"fontPercent\": {},\n  \"fontFamily\": \"{}\",\n  \"autostart\": {},\n  \"tuck_delay_secs\": {},\n  \"tuck_never\": {},\n  \"expandMode\": \"{}\",\n  \"hoverExpandSecs\": {},\n  \"autoCollapseSecs\": {},\n  \"messagesRows\": {},\n  \"autoPopNotifications\": {},\n  \"autoPopSecs\": {},\n  \"lyricsLines\": {},\n  \"lyricsOffsetSecs\": {:.1},\n  \"frameRateCap\": {},\n  \"qqChannelEnabled\": {},\n  \"wechatChannelEnabled\": {},\n  \"channelPollFallback\": {},\n  \"pushEnabled\": {},\n  \"language\": \"{}\",\n  \"uiTheme\": \"{}\",\n  \"iconTheme\": \"{}\"\n}}\n",
        s.collapsed_w,
        s.collapsed_h,
        s.expanded_w,
        s.expanded_h,
        s.radius,
        s.band,
        s.ca,
        // 旧键 `tone`：仅供 v0.9.0 等旧版本回滚读取（深色才写 dark；system 写 clear）。
        if s.tone_mode == ToneMode::Dark { "dark" } else { "clear" },
        // 新键 `toneMode`：本版本及以后读取的唯一权威来源。
        s.tone_mode.as_str(),
        (s.font_scale * 100.0).round() as i32,
        s.font_family.as_str(),
        if s.autostart { "true" } else { "false" },
        s.tuck_delay_secs,
        if s.tuck_never { "true" } else { "false" },
        s.expand_mode.as_str(),
        s.hover_expand_secs,
        s.auto_collapse_secs,
        s.messages_rows,
        if s.auto_pop_notifications { "true" } else { "false" },
        s.auto_pop_secs,
        s.lyrics_lines,
        s.lyrics_offset_secs,
        s.frame_rate_cap,
        if s.qq_channel_enabled { "true" } else { "false" },
        if s.wechat_channel_enabled { "true" } else { "false" },
        if s.channel_poll_fallback { "true" } else { "false" },
        if s.push_enabled { "true" } else { "false" },
        s.language.as_str(),
        s.ui_theme.as_str(),
        s.icon_theme.as_str()
    )
}

/// 宽松解析（v0.9.0 设置导入专用，**不改变 `settings.json` 自身加载的严格语义**）。
///
/// 语义（lead 确认）：未知字段忽略；每个已知字段**缺键 / 非法值 → 该字段默认值**；
/// 数值越界交给 [`Settings::clamp`] 夹取。永不失败，返回 `(Settings, 识别到的已知键数)`——
/// 键数用于导入成功提示「已应用 N 项设置」。
///
/// 与 [`parse`] 的区别：`parse` 要求 10 个老键齐全（缺一即整份损坏），用于 settings.json；
/// 导入外部文件时按字段容错，避免用户从旧版/手改文件导入时整份被拒。
pub(crate) fn parse_lenient(text: &str) -> (Settings, usize) {
    let mut s = Settings::default();
    let mut found = 0usize;

    macro_rules! set_int {
        ($key:literal, $field:expr) => {
            if let Some(v) = json_int(text, $key) {
                $field = v;
                found += 1;
            }
        };
    }
    macro_rules! set_u32 {
        ($key:literal, $field:expr) => {
            if let Some(v) = json_int(text, $key).and_then(|v| u32::try_from(v).ok()) {
                $field = v;
                found += 1;
            }
        };
    }
    macro_rules! set_float {
        ($key:literal, $field:expr) => {
            if let Some(v) = json_float(text, $key) {
                $field = v;
                found += 1;
            }
        };
    }
    macro_rules! set_bool {
        ($key:literal, $field:expr) => {
            if let Some(v) = json_bool(text, $key) {
                $field = v;
                found += 1;
            }
        };
    }

    set_int!("collapsedW", s.collapsed_w);
    set_int!("collapsedH", s.collapsed_h);
    set_int!("expandedW", s.expanded_w);
    set_int!("expandedH", s.expanded_h);
    set_float!("radius", s.radius);
    set_float!("band", s.band);
    set_float!("ca", s.ca);
    // v0.9.1 色调：toneMode 优先于同文件旧键 tone（Dark→dark，其余→clear），更旧 darkTone 兜底。
    // 两个键**分别计数**（render 双写；旧导出文件只有 tone 时识别数仍正确）；非法值不计数。
    let tone_mode = json_string(text, "toneMode").and_then(|v| ToneMode::parse_json(&v));
    if tone_mode.is_some() {
        found += 1;
    }
    let legacy_tone = json_string(text, "tone").map(|v| {
        if v.trim().eq_ignore_ascii_case("dark") {
            ToneMode::Dark
        } else {
            ToneMode::Clear
        }
    });
    if legacy_tone.is_some() {
        found += 1;
    }
    let legacy_dark_tone = json_bool(text, "darkTone")
        .map(|dark| if dark { ToneMode::Dark } else { ToneMode::Clear });
    if legacy_dark_tone.is_some() {
        found += 1;
    }
    s.tone_mode = tone_mode
        .or(legacy_tone)
        .or(legacy_dark_tone)
        .unwrap_or_default();
    if let Some(v) = json_int(text, "fontPercent") {
        s.font_scale = v as f32 / 100.0;
        found += 1;
    }
    if let Some(v) = json_string(text, "fontFamily") {
        s.font_family = crate::fonts::FontFamily::from_json(Some(&v));
        found += 1;
    }
    set_bool!("autostart", s.autostart);
    set_u32!("tuck_delay_secs", s.tuck_delay_secs);
    set_bool!("tuck_never", s.tuck_never);
    if let Some(v) = json_string(text, "expandMode") {
        s.expand_mode = ExpandMode::from_json(Some(&v));
        found += 1;
    }
    set_u32!("hoverExpandSecs", s.hover_expand_secs);
    set_u32!("autoCollapseSecs", s.auto_collapse_secs);
    set_u32!("messagesRows", s.messages_rows);
    set_bool!("autoPopNotifications", s.auto_pop_notifications);
    set_u32!("autoPopSecs", s.auto_pop_secs);
    set_u32!("lyricsLines", s.lyrics_lines);
    set_float!("lyricsOffsetSecs", s.lyrics_offset_secs);
    set_u32!("frameRateCap", s.frame_rate_cap);
    // v0.9.0：3 个通道开关此前只解析不落盘（用户可见设置重启丢失）→ 本次修复写盘 + 导入。
    set_bool!("qqChannelEnabled", s.qq_channel_enabled);
    set_bool!("wechatChannelEnabled", s.wechat_channel_enabled);
    set_bool!("channelPollFallback", s.channel_poll_fallback);
    // v0.13.0：本地推送开关（缺键/非法值不计入识别数，导入后回落默认开）。
    set_bool!("pushEnabled", s.push_enabled);
    // v0.9.2：界面语言（缺键/非法值不计数，导入后回落 zh-CN）。
    if let Some(v) = crate::i18n::Lang::parse_opt(json_string(text, "language").as_deref()) {
        s.language = v;
        found += 1;
    }
    // v0.11.0：界面主题（缺键/非法值不计数，导入后回落 System）。
      if let Some(v) = json_string(text, "uiTheme").and_then(|v| UiTheme::parse_json(&v)) {
          s.ui_theme = v;
          found += 1;
      }
      // v0.19.0：主题图标（缺键/非法值不计数，导入后回落深色）。
      if let Some(v) = json_string(text, "iconTheme").and_then(|v| IconTheme::parse_json(&v)) {
          s.icon_theme = v;
          found += 1;
      }

    s.clamp();
    (s, found)
}

/// settings.json 的加载结果（用于日志区分：正常 / 不存在 / 损坏）。
pub enum LoadOutcome {
    Loaded(Settings, PathBuf),
    Missing,
    Corrupt(PathBuf),
}

pub fn load() -> LoadOutcome {
    for dir in crate::config::app_dirs() {
        let path = dir.join("settings.json");
        let Ok(text) = std::fs::read_to_string(&path) else { continue };
        return match parse(&text) {
            Some(s) => LoadOutcome::Loaded(s, path),
            None => LoadOutcome::Corrupt(path),
        };
    }
    LoadOutcome::Missing
}

/// 依次尝试回退目录写入；返回实际写入路径。
pub fn save(s: &Settings) -> std::io::Result<PathBuf> {
    let text = render(s);
    let mut last_err: Option<std::io::Error> = None;
    for dir in crate::config::app_dirs() {
        let path = dir.join("settings.json");
        let attempt = (|| -> std::io::Result<()> {
            std::fs::create_dir_all(&dir)?;
            std::fs::write(&path, &text)
        })();
        match attempt {
            Ok(()) => return Ok(path),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "no config dir")
    }))
}

// ---------------------------------------------------------------- 开机自启（HKCU Run）

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 读 HKCU Run 下指定值名（REG_SZ），不存在/读取失败返回 None。
fn read_run_value(name: &str) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
    let sub = wide(AUTOSTART_RUN_KEY);
    let name_wide = wide(name);
    let mut buf = [0u16; 2048];
    let mut size = (buf.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR::from_raw(sub.as_ptr()),
            PCWSTR::from_raw(name_wide.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            Some(&mut size),
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]))
}

/// 写 HKCU Run 下指定值名（REG_SZ）。
fn write_run_value(name: &str, value: &str) -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ,
    };
    let sub = wide(AUTOSTART_RUN_KEY);
    let name_wide = wide(name);
    let mut data: Vec<u8> = value.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    data.extend_from_slice(&[0, 0]);
    unsafe {
        let mut key = HKEY::default();
        let status = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR::from_raw(sub.as_ptr()),
            None,
            PCWSTR::null(),
            windows::Win32::System::Registry::REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        );
        if status != ERROR_SUCCESS {
            return Err(format!("RegCreateKeyExW failed status={}", status.0));
        }
        let result = RegSetValueExW(
            key,
            PCWSTR::from_raw(name_wide.as_ptr()),
            None,
            REG_SZ,
            Some(&data),
        );
        let _ = RegCloseKey(key);
        if result == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(format!("registry write failed status={}", result.0))
        }
    }
}

/// 删除 HKCU Run 下指定值名（不存在视为成功）。
fn delete_run_value(name: &str) -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{RegCloseKey, RegOpenKeyExW, RegDeleteValueW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE};
    let sub = wide(AUTOSTART_RUN_KEY);
    let name_wide = wide(name);
    unsafe {
        let mut key = HKEY::default();
        let status = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR::from_raw(sub.as_ptr()),
            None,
            KEY_SET_VALUE,
            &mut key,
        );
        if status != ERROR_SUCCESS {
            // 键都不存在 → 没有值可删
            return Ok(());
        }
        let result = RegDeleteValueW(key, PCWSTR::from_raw(name_wide.as_ptr()));
        let _ = RegCloseKey(key);
        if result == ERROR_SUCCESS || result == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(format!("registry delete failed status={}", result.0))
        }
    }
}

/// task-18：注册表自启值迁移 FlyDark → MLand（只做一次）。
/// 新值不存在、旧值存在时：读旧值 → 写新值（原样保留路径）→ 删旧值，日志记一行。
pub fn migrate_autostart() {
    let new_exists = read_run_value(AUTOSTART_VALUE).is_some();
    if new_exists {
        return;
    }
    let Some(old_value) = read_run_value(AUTOSTART_VALUE_OLD) else {
        return;
    };
    match write_run_value(AUTOSTART_VALUE, &old_value) {
        Ok(()) => match delete_run_value(AUTOSTART_VALUE_OLD) {
            Ok(()) => crate::logline!(
                "migrated autostart FlyDark->MLand value=\"{}\" (旧值已删除)",
                old_value
            ),
            Err(e) => crate::logline!(
                "migrated autostart FlyDark->MLand value=\"{}\" but delete old failed: {e}",
                old_value
            ),
        },
        Err(e) => crate::logline!("migrate autostart FlyDark->MLand failed: {e}"),
    }
}

/// 读注册表：当前是否已把本 exe 写进 HKCU Run（值名 MLand）。
pub fn autostart_registered() -> bool {
    read_run_value(AUTOSTART_VALUE).is_some()
}

/// 写入 / 删除 HKCU Run 里的 MLand 值。
pub fn set_autostart_registered(enabled: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let value = format!("\"{}\"", exe.display());
    if enabled {
        write_run_value(AUTOSTART_VALUE, &value)
    } else {
        delete_run_value(AUTOSTART_VALUE)
    }
}
// ---------------------------------------------------------------- 设置窗内容接线（角色 B）

/// 角色 B 的内容装配点：B 在 settings_content.rs 里用
/// `crate::settings_ui::{set_sections, set_rows, set_project_name, on_row_changed}` 填数据，
/// 然后把这里改成 `crate::settings_content::install();` 即可（A 阶段是空实现 → 用占位数据）。
pub fn install_ui_content() {
    crate::settings_content::install();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 老版本 settings.json（没有 tuck_delay_secs / tuck_never 两个键）。
    const OLD_CONFIG: &str = r#"{
  "collapsedW": 340,
  "collapsedH": 38,
  "expandedW": 640,
  "expandedH": 320,
  "radius": 55.00,
  "band": 45.00,
  "ca": 7.00,
  "tone": "clear",
  "fontPercent": 100,
  "autostart": true
}"#;

    #[test]
    fn defaults_tuck_fields() {
        let s = Settings::default();
        assert_eq!(s.tuck_delay_secs, 5, "贴边等待默认 5 秒");
        assert!(!s.tuck_never, "默认允许贴边");
        assert_eq!(s.tuck_delay_ms(), 5000);
    }

    /// 验收 #1：clamp 边界 1→2 / 99→10 / 6→6。
    #[test]
    fn clamp_tuck_delay_bounds() {
        let mut s = Settings::default();
        s.tuck_delay_secs = 1;
        s.clamp();
        assert_eq!(s.tuck_delay_secs, 2);
        s.tuck_delay_secs = 99;
        s.clamp();
        assert_eq!(s.tuck_delay_secs, 10);
        s.tuck_delay_secs = 6;
        s.clamp();
        assert_eq!(s.tuck_delay_secs, 6);
        assert_eq!(s.tuck_delay_ms(), 6000);
    }

    /// 验收 #4：旧配置没有这两个键时不能失效，用默认值，其它字段原样保留。
    #[test]
    fn old_config_without_tuck_keys_uses_defaults() {
        let s = parse(OLD_CONFIG).expect("旧配置必须仍能解析（缺新键不能失效）");
        assert_eq!(s.collapsed_w, 340);
        assert_eq!(s.expanded_h, 320);
        assert!(s.autostart);
        assert_eq!(s.tuck_delay_secs, 5);
        assert!(!s.tuck_never);
        assert_eq!(s.tuck_delay_ms(), 5000);
    }

    /// 新键非法值：非数字 → 默认 5；超范围 → clamp（99→10）。
    #[test]
    fn invalid_tuck_delay_falls_back_or_clamps() {
        let text = OLD_CONFIG.replace(
            "\"autostart\": true",
            "\"autostart\": false, \"tuck_delay_secs\": 99, \"tuck_never\": true,",
        );
        let s = parse(&text).expect("带新键的配置必须能解析");
        assert_eq!(s.tuck_delay_secs, 10, "99 应夹到 10");
        assert!(s.tuck_never);

        // tuck_delay_secs 是非数字 → 回落默认 5，且不影响其它字段。
        let text = OLD_CONFIG.replace(
            "\"autostart\": true",
            "\"autostart\": false, \"tuck_delay_secs\": \"oops\",",
        );
        let s = parse(&text).expect("非法 tuck 值不能让整份配置失效");
        assert_eq!(s.tuck_delay_secs, 5);
        assert!(!s.tuck_never);
    }

    /// 渲染 → 解析往返保留两个 tuck 字段（写盘格式含新键）。
    #[test]
    fn render_roundtrip_keeps_tuck_fields() {
        let mut s = Settings::default();
        s.tuck_delay_secs = 8;
        s.tuck_never = true;
        let text = render(&s);
        assert!(text.contains("\"tuck_delay_secs\": 8"), "render 必须写 tuck_delay_secs: {text}");
        assert!(text.contains("\"tuck_never\": true"), "render 必须写 tuck_never: {text}");
        let back = parse(&text).expect("roundtrip parse");
        assert_eq!(back.tuck_delay_secs, 8);
        assert!(back.tuck_never);
    }

    /// v0.5.3：展开方式三字段默认值（对齐 fly-island：Hover / 2s / 3s）。
    #[test]
    fn defaults_expand_fields() {
        let s = Settings::default();
        assert_eq!(s.expand_mode, ExpandMode::Hover, "默认悬停展开（保持旧手感）");
        assert_eq!(s.hover_expand_secs, 2);
        assert_eq!(s.auto_collapse_secs, 3);
        assert_eq!(s.hover_expand_ms(), 2_000);
        assert_eq!(s.auto_collapse_ms(), 3_000);
        assert_eq!(ExpandMode::default(), ExpandMode::Hover);
        assert_eq!(ExpandMode::Click.as_str(), "click");
        assert_eq!(ExpandMode::Hover.as_str(), "hover");
    }

    /// v0.5.5：clamp 边界 0→0（碰到立即展开）/ 99→8（悬停展开），99→15 / 0→0（自动收起）。
    #[test]
    fn clamp_expand_fields_bounds() {
        let mut s = Settings::default();
        s.hover_expand_secs = 0;
        s.auto_collapse_secs = 99;
        s.clamp();
        assert_eq!(s.hover_expand_secs, 0, "0 = 碰到立即展开，必须保留");
        assert_eq!(s.auto_collapse_secs, 15, "99 应夹到 15");
        s.hover_expand_secs = 99;
        s.auto_collapse_secs = 0;
        s.clamp();
        assert_eq!(s.hover_expand_secs, 8);
        assert_eq!(s.auto_collapse_secs, 0, "0 = 移出立即收起，必须保留");
        s.hover_expand_secs = 5;
        s.auto_collapse_secs = 7;
        s.clamp();
        assert_eq!(s.hover_expand_ms(), 5_000);
        assert_eq!(s.auto_collapse_ms(), 7_000);
        // 0 秒档 → 阈值 0（运行时按「碰到立即展开」处理）。
        s.hover_expand_secs = 0;
        s.clamp();
        assert_eq!(s.hover_expand_ms(), 0);
    }

    /// v0.5.3：旧配置没有三个新键 → 全部回落默认，其它字段原样保留。
    #[test]
    fn old_config_without_expand_keys_uses_defaults() {
        let s = parse(OLD_CONFIG).expect("旧配置必须仍能解析（缺新键不能失效）");
        assert_eq!(s.expand_mode, ExpandMode::Hover);
        assert_eq!(s.hover_expand_secs, 2);
        assert_eq!(s.auto_collapse_secs, 3);
        // 旧字段不受影响。
        assert_eq!(s.collapsed_w, 340);
        assert_eq!(s.tuck_delay_secs, 5);
    }

    /// v0.5.3：新键写入 / 解析往返（"expandMode": "click"|"hover"）。
    #[test]
    fn render_roundtrip_keeps_expand_fields() {
        let mut s = Settings::default();
        s.expand_mode = ExpandMode::Click;
        s.hover_expand_secs = 8;
        s.auto_collapse_secs = 0;
        let text = render(&s);
        assert!(text.contains("\"expandMode\": \"click\""), "render 必须写 expandMode: {text}");
        assert!(text.contains("\"hoverExpandSecs\": 8"), "render 必须写 hoverExpandSecs: {text}");
        assert!(text.contains("\"autoCollapseSecs\": 0"), "render 必须写 autoCollapseSecs: {text}");
        let back = parse(&text).expect("roundtrip parse");
        assert_eq!(back.expand_mode, ExpandMode::Click);
        assert_eq!(back.hover_expand_secs, 8);
        assert_eq!(back.auto_collapse_secs, 0);
    }

    /// v0.5.3：新键非法值不能弄坏整份配置。
    #[test]
    fn invalid_expand_values_fall_back_or_clamp() {
        // expandMode 未知字符串 → Hover 默认；秒数非法/超范围 → 默认或 clamp。
        let text = OLD_CONFIG.replace(
            "\"autostart\": true",
            "\"autostart\": false, \"expandMode\": \"banana\", \"hoverExpandSecs\": \"oops\", \"autoCollapseSecs\": 99,",
        );
        let s = parse(&text).expect("非法新键不能让整份配置失效");
        assert_eq!(s.expand_mode, ExpandMode::Hover);
        assert_eq!(s.hover_expand_secs, 2);
        assert_eq!(s.auto_collapse_secs, 15);
        // 其它字段仍在。
        assert_eq!(s.expanded_h, 320);

        // 大小写/空格容错： "Click" 也认。
        let text = OLD_CONFIG.replace(
            "\"autostart\": true",
            "\"autostart\": false, \"expandMode\": \" Click \", \"hoverExpandSecs\": 7, \"autoCollapseSecs\": 4,",
        );
        let s = parse(&text).expect("大小写/空格容错");
        assert_eq!(s.expand_mode, ExpandMode::Click);
        assert_eq!(s.hover_expand_secs, 7);
        assert_eq!(s.auto_collapse_secs, 4);
    }

    // ---------------------------------------------------------------- v0.5.9 自适应界面

    /// v0.5.9：显示条数/行数默认值（消息 3 条 / 歌词 3 行）。
    #[test]
    fn defaults_adaptive_rows() {
        let s = Settings::default();
        assert_eq!(s.messages_rows, 3, "消息默认 3 条");
        assert_eq!(s.lyrics_lines, 3, "歌词默认 3 行");
    }

    /// v0.5.9：clamp 边界（消息 0→1 / 99→5；歌词 0→1 / 99→7；范围内原样保留）。
    #[test]
    fn clamp_adaptive_rows_bounds() {
        let mut s = Settings::default();
        s.messages_rows = 0;
        s.lyrics_lines = 0;
        s.clamp();
        assert_eq!(s.messages_rows, 1, "下限 1 条");
        assert_eq!(s.lyrics_lines, 1, "下限 1 行");
        s.messages_rows = 99;
        s.lyrics_lines = 99;
        s.clamp();
        assert_eq!(s.messages_rows, 5, "上限 5 条");
        assert_eq!(s.lyrics_lines, 7, "上限 7 行");
        s.messages_rows = 4;
        s.lyrics_lines = 6;
        s.clamp();
        assert_eq!(s.messages_rows, 4);
        assert_eq!(s.lyrics_lines, 6);
    }

    /// v0.5.9：旧配置没有 messagesRows / lyricsLines → 回落默认 3/3，其它字段原样。
    #[test]
    fn old_config_without_adaptive_keys_uses_defaults() {
        let s = parse(OLD_CONFIG).expect("旧配置必须仍能解析（缺新键不能失效）");
        assert_eq!(s.messages_rows, 3);
        assert_eq!(s.lyrics_lines, 3);
        assert_eq!(s.expanded_h, 320, "旧字段不受影响");
    }

    /// v0.5.9：JSON 键 messagesRows / lyricsLines 写入 + 解析往返。
    #[test]
    fn render_roundtrip_keeps_adaptive_rows() {
        let mut s = Settings::default();
        s.messages_rows = 5;
        s.lyrics_lines = 7;
        let text = render(&s);
        assert!(text.contains("\"messagesRows\": 5"), "render 必须写 messagesRows: {text}");
        assert!(text.contains("\"lyricsLines\": 7"), "render 必须写 lyricsLines: {text}");
        let back = parse(&text).expect("roundtrip parse");
        assert_eq!(back.messages_rows, 5);
        assert_eq!(back.lyrics_lines, 7);
    }

    /// v0.5.9：非法/超范围值 → 回落默认或 clamp，不影响整份配置。
    #[test]
    fn invalid_adaptive_values_fall_back_or_clamp() {
        let text = OLD_CONFIG.replace(
            "\"autostart\": true",
            "\"autostart\": false, \"messagesRows\": \"oops\", \"lyricsLines\": 99,",
        );
        let s = parse(&text).expect("非法新键不能让整份配置失效");
        assert_eq!(s.messages_rows, 3, "非数字回落默认 3");
        assert_eq!(s.lyrics_lines, 7, "99 夹到 7");
        assert_eq!(s.expanded_h, 320);
    }

    // ---------------------------------------------------------------- v0.6.8 自动弹出开关

    /// v0.6.8：默认开；旧配置缺键 = 开（升级后默认开启自动弹出）。
    #[test]
    fn auto_pop_defaults_on_when_key_missing() {
        let s = Settings::default();
        assert!(s.auto_pop_notifications, "默认开");
        let old = parse(OLD_CONFIG).expect("旧配置必须仍能解析（缺新键不能失效）");
        assert!(old.auto_pop_notifications, "旧配置缺键 → 开");
    }

    /// v0.6.8：显式 false 能解析；render 写入 `autoPopNotifications` 并可往返。
    #[test]
    fn auto_pop_false_parses_and_renders() {
        let text = OLD_CONFIG.replace(
            "\"autostart\": true",
            "\"autostart\": true, \"autoPopNotifications\": false,",
        );
        let s = parse(&text).expect("显式 false 必须能解析");
        assert!(!s.auto_pop_notifications);
        let rendered = render(&s);
        assert!(
            rendered.contains("\"autoPopNotifications\": false"),
            "render 必须写 autoPopNotifications: {rendered}"
        );
        let back = parse(&rendered).expect("roundtrip parse");
        assert!(!back.auto_pop_notifications);
    }

    /// v0.6.8：非法值回落开（不能让整份配置失效）。
    #[test]
    fn auto_pop_invalid_value_falls_back_on() {
        let text = OLD_CONFIG.replace(
            "\"autostart\": true",
            "\"autostart\": true, \"autoPopNotifications\": \"oops\",",
        );
        let s = parse(&text).expect("非法值不能让整份配置失效");
        assert!(s.auto_pop_notifications);
    }

    // ---------------------------------------------------------------- v0.6.9 弹出停留时长

    /// v0.6.9：停留默认 6s；旧配置缺键=6。
    #[test]
    fn auto_pop_secs_defaults_to_six() {
        let s = Settings::default();
        assert_eq!(s.auto_pop_secs, 6, "默认 6 秒");
        let old = parse(OLD_CONFIG).expect("旧配置必须仍能解析（缺新键不能失效）");
        assert_eq!(old.auto_pop_secs, 6, "旧配置缺 autoPopSecs → 6");
    }

    /// v0.6.9：clamp 1..=10；显式值往返 + render 写入。
    #[test]
    fn auto_pop_secs_clamps_and_roundtrips() {
        let mut s = Settings::default();
        for (input, want) in [(0u32, 1u32), (1, 1), (6, 6), (10, 10), (99, 10)] {
            s.auto_pop_secs = input;
            s.clamp();
            assert_eq!(s.auto_pop_secs, want, "autoPopSecs {input} → {want}");
        }
        let text = OLD_CONFIG.replace("\"autostart\": true", "\"autostart\": true, \"autoPopSecs\": 3,");
        let s = parse(&text).expect("显式 autoPopSecs 必须能解析");
        assert_eq!(s.auto_pop_secs, 3);
        let rendered = render(&s);
        assert!(
            rendered.contains("\"autoPopSecs\": 3"),
            "render 必须写 autoPopSecs: {rendered}"
        );
        let back = parse(&rendered).expect("roundtrip parse");
        assert_eq!(back.auto_pop_secs, 3);
    }

    /// v0.6.9：非法/负数回落 6（不能让整份配置失效）。
    #[test]
    fn auto_pop_secs_invalid_falls_back() {
        for raw in ["\"oops\"", "-3", "true"] {
            let text = OLD_CONFIG.replace(
                "\"autostart\": true",
                &format!("\"autostart\": true, \"autoPopSecs\": {raw},"),
            );
            let s = parse(&text).expect("非法 autoPopSecs 不能让整份配置失效");
            assert_eq!(s.auto_pop_secs, 6, "非法 {raw} → 6");
        }
    }

    // ---------------------------------------------------------------- v0.6.1 歌词偏移

    /// v0.6.1：歌词偏移默认 0.0。
    #[test]
    fn defaults_lyrics_offset() {
        let s = Settings::default();
        assert_eq!(s.lyrics_offset_secs, 0.0);
        assert_eq!(s.lyrics_offset_ms(), 0);
    }

    /// v0.6.1：范围 -6..=6 秒 + 吸附 0.5 步进（非法/NaN → 0）。
    #[test]
    fn clamp_lyrics_offset_bounds_and_snap() {
        let mut s = Settings::default();

        // 越界夹取（先 clamp 再吸附）。
        s.lyrics_offset_secs = 99.0;
        s.clamp();
        assert_eq!(s.lyrics_offset_secs, 6.0, "99 → +6.0");
        s.lyrics_offset_secs = -99.0;
        s.clamp();
        assert_eq!(s.lyrics_offset_secs, -6.0, "-99 → -6.0");

        // 0.5 步进吸附（最近半秒；.25/.75 为边界，round 远离 0）。
        for (raw, want) in [
            (0.24, 0.0),
            (0.26, 0.5),
            (0.74, 0.5),
            (0.76, 1.0),
            (-0.26, -0.5),
            (-0.74, -0.5),
            (-0.76, -1.0),
            (1.25, 1.5),
            (1.24, 1.0),
            (2.0, 2.0),
            (5.9, 6.0),
            (-5.9, -6.0),
        ] {
            s.lyrics_offset_secs = raw;
            s.clamp();
            assert_eq!(s.lyrics_offset_secs, want, "raw={raw} 应吸附到 {want}");
        }

        // 非法/NaN → 0（不 panic）。
        s.lyrics_offset_secs = f32::NAN;
        s.clamp();
        assert_eq!(s.lyrics_offset_secs, 0.0, "NaN → 0");
        s.lyrics_offset_secs = f32::INFINITY;
        s.clamp();
        assert_eq!(s.lyrics_offset_secs, 6.0, "Inf 先被 clamp 到 6.0");
        s.lyrics_offset_secs = f32::NEG_INFINITY;
        s.clamp();
        assert_eq!(s.lyrics_offset_secs, -6.0);

        // -0.0 归一化为 0.0（JSON/值文本都不出现 "-0.0"）。
        s.lyrics_offset_secs = -0.0;
        s.clamp();
        assert_eq!(s.lyrics_offset_secs.to_bits(), 0.0f32.to_bits());

        // 毫秒换算：±6s 边界、0.5 步进。
        s.lyrics_offset_secs = 1.5;
        s.clamp();
        assert_eq!(s.lyrics_offset_ms(), 1500);
        s.lyrics_offset_secs = -6.0;
        s.clamp();
        assert_eq!(s.lyrics_offset_ms(), -6000);
    }

    /// v0.6.1：旧配置缺 lyricsOffsetSecs → 0.0，其它字段不受影响。
    #[test]
    fn old_config_without_lyrics_offset_uses_default() {
        let s = parse(OLD_CONFIG).expect("旧配置必须仍能解析（缺新键不能失效）");
        assert_eq!(s.lyrics_offset_secs, 0.0);
        assert_eq!(s.expanded_h, 320);
    }

    /// v0.6.1：JSON 键 lyricsOffsetSecs 写入/解析往返（负数、0.5 步进）。
    #[test]
    fn render_roundtrip_keeps_lyrics_offset() {
        let mut s = Settings::default();
        s.lyrics_offset_secs = 1.5;
        let text = render(&s);
        assert!(
            text.contains("\"lyricsOffsetSecs\": 1.5"),
            "render 必须写 lyricsOffsetSecs: {text}"
        );
        let back = parse(&text).expect("roundtrip parse");
        assert_eq!(back.lyrics_offset_secs, 1.5);

        s.lyrics_offset_secs = -6.0;
        let text = render(&s);
        assert!(text.contains("\"lyricsOffsetSecs\": -6.0"), "{text}");
        assert_eq!(parse(&text).expect("roundtrip parse").lyrics_offset_secs, -6.0);
    }

    /// v0.6.1：非法/超范围 JSON → 回落默认或 clamp（不弄坏整份配置）。
    #[test]
    fn invalid_lyrics_offset_falls_back_or_clamps() {
        let text = OLD_CONFIG.replace(
            "\"autostart\": true",
            "\"autostart\": false, \"lyricsOffsetSecs\": \"oops\",",
        );
        let s = parse(&text).expect("非法新键不能让整份配置失效");
        assert_eq!(s.lyrics_offset_secs, 0.0, "非数字回落默认 0.0");
        assert_eq!(s.expanded_h, 320);

        let text = OLD_CONFIG.replace(
            "\"autostart\": true",
            "\"autostart\": false, \"lyricsOffsetSecs\": 99.0,",
        );
        let s = parse(&text).expect("超范围值能解析");
        assert_eq!(s.lyrics_offset_secs, 6.0, "99 夹到 +6.0");

        let text = OLD_CONFIG.replace(
            "\"autostart\": true",
            "\"autostart\": false, \"lyricsOffsetSecs\": -2.3,",
        );
        let s = parse(&text).expect("超范围值能解析");
        assert_eq!(s.lyrics_offset_secs, -2.5, "-2.3 吸附到 -2.5");
    }

    // ---------------------------------------------------------------- v0.8 帧率上限

    /// v0.8：默认 60（= v0.7.5 行为）；旧配置缺键回落 60。
    #[test]
    fn defaults_frame_rate_cap() {
        let s = Settings::default();
        assert_eq!(s.frame_rate_cap, 60, "帧率上限默认 60（保持 v0.7.5 行为）");
        let parsed = parse(OLD_CONFIG).expect("旧配置（无 frameRateCap）可解析");
        assert_eq!(parsed.frame_rate_cap, 60, "旧配置缺键 → 默认 60");
    }

    /// v0.8：只允许 0/30/60/120；其它值 clamp 回 60。
    #[test]
    fn clamp_frame_rate_cap_whitelist() {
        let mut s = Settings::default();
        for ok in [0u32, 30, 60, 120] {
            s.frame_rate_cap = ok;
            s.clamp();
            assert_eq!(s.frame_rate_cap, ok, "{ok} 是合法档位");
        }
        for bad in [1u32, 24, 45, 90, 144, 240, 999] {
            s.frame_rate_cap = bad;
            s.clamp();
            assert_eq!(s.frame_rate_cap, 60, "{bad} 非法 → 回落 60");
        }
    }

    /// v0.8：JSON 键 frameRateCap 写入/解析往返（0=无上限 / 120 都保留）。
    #[test]
    fn render_roundtrip_keeps_frame_rate_cap() {
        let mut s = Settings::default();
        s.frame_rate_cap = 120;
        let text = render(&s);
        assert!(text.contains("\"frameRateCap\": 120"), "render 必须写 frameRateCap: {text}");
        assert_eq!(parse(&text).expect("roundtrip parse").frame_rate_cap, 120);

        s.frame_rate_cap = 0;
        let text = render(&s);
        assert!(text.contains("\"frameRateCap\": 0"), "{text}");
        assert_eq!(parse(&text).expect("roundtrip parse").frame_rate_cap, 0);

        // 非法值（例如 999 / 负数）解析后由 clamp 兜底到 60，不弄坏整份配置。
        let text = OLD_CONFIG.replace(
            "\"autostart\": true",
            "\"autostart\": false, \"frameRateCap\": 999,",
        );
        let s = parse(&text).expect("非法 frameRateCap 不能让整份配置失效");
        assert_eq!(s.frame_rate_cap, 60, "999 → 60");
        let text = OLD_CONFIG.replace(
            "\"autostart\": true",
            "\"autostart\": false, \"frameRateCap\": -30,",
        );
        assert_eq!(parse(&text).expect("负数能解析").frame_rate_cap, 60, "-30 被 u32 过滤 → 60");
    }

    // ---------------------------------------------------------------- v0.9.0 字体族 + 通道开关持久化

    /// v0.9.0：字体族默认 `system`（= v0.8.2 的 Segoe UI 外观，升级不变）；旧配置缺键同默认。
    #[test]
    fn defaults_font_family_is_system() {
        let s = Settings::default();
        assert_eq!(s.font_family, crate::fonts::FontFamily::System, "默认 system");
        let parsed = parse(OLD_CONFIG).expect("旧配置（无 fontFamily）可解析");
        assert_eq!(parsed.font_family, crate::fonts::FontFamily::System, "旧配置缺键 → system");
    }

    /// v0.9.0：JSON 键 fontFamily 写入/解析往返（三档都保留）。
    #[test]
    fn render_roundtrip_keeps_font_family() {
        for family in crate::fonts::FontFamily::ALL {
            let mut s = Settings::default();
            s.font_family = family;
            let text = render(&s);
            assert!(
                text.contains(&format!("\"fontFamily\": \"{}\"", family.as_str())),
                "render 必须写 fontFamily={}: {text}",
                family.as_str()
            );
            assert_eq!(parse(&text).expect("roundtrip parse").font_family, family);
        }
        // 未知值 → 默认 system（不能让整份配置失效）。
        let text = OLD_CONFIG.replace(
            "\"autostart\": true",
            "\"autostart\": true, \"fontFamily\": \"banana\",",
        );
        assert_eq!(
            parse(&text).expect("未知 fontFamily 不能让整份配置失效").font_family,
            crate::fonts::FontFamily::System
        );
    }

    /// v0.9.0 顺手修复：3 个通道开关此前只解析不写盘（重启丢设置）→ 现在必须持久化往返。
    /// （lead 确认：属用户可见设置却不落盘 = bug，本版修掉。）
    #[test]
    fn render_roundtrip_keeps_channel_toggles() {
        let mut s = Settings::default();
        s.qq_channel_enabled = false;
        s.wechat_channel_enabled = false;
        s.channel_poll_fallback = false;
        let text = render(&s);
        assert!(text.contains("\"qqChannelEnabled\": false"), "render 必须写 qqChannelEnabled: {text}");
        assert!(text.contains("\"wechatChannelEnabled\": false"), "render 必须写 wechatChannelEnabled: {text}");
        assert!(text.contains("\"channelPollFallback\": false"), "render 必须写 channelPollFallback: {text}");
        let back = parse(&text).expect("通道开关 roundtrip parse");
        assert!(!back.qq_channel_enabled);
        assert!(!back.wechat_channel_enabled);
        assert!(!back.channel_poll_fallback);
        // 默认仍全开（旧配置缺键 → 开，与 v0.6.13 一致）。
        let old = parse(OLD_CONFIG).expect("旧配置可解析");
        assert!(old.qq_channel_enabled && old.wechat_channel_enabled && old.channel_poll_fallback);
    }

    /// `KNOWN_KEY_COUNT` 必须等于 render 实际写出的键数（新增字段时守护对账）。
    #[test]
    fn known_key_count_matches_render() {
        let text = render(&Settings::default());
        let keys = text.matches("\":").count();
        assert_eq!(keys, KNOWN_KEY_COUNT, "render 键数 {keys} != KNOWN_KEY_COUNT {KNOWN_KEY_COUNT}\n{text}");
        // 每个键都在 parse_lenient 里被识别（宽松解析识别数 = 全量）。
        let (_, found) = parse_lenient(&text);
        assert_eq!(found, KNOWN_KEY_COUNT, "parse_lenient 识别键数 {found} != {KNOWN_KEY_COUNT}");
    }

    // ---------------------------------------------------------------- v0.9.0 parse_lenient（导入用）

    /// 缺字段 → 该字段默认（与 parse 的严格语义不同；导入按字段容错）。
    #[test]
    fn parse_lenient_missing_fields_use_defaults() {
        let mut s = Settings::default();
        s.collapsed_w = 500;
        let text = render(&s).replace("  \"collapsedW\": 500,\n", "");
        let (parsed, found) = parse_lenient(&text);
        assert_eq!(parsed.collapsed_w, 340, "缺键 → 字段默认 340");
        assert_eq!(found, KNOWN_KEY_COUNT - 1, "识别键数 = 全量-1");
        // 其余字段仍按文件内容解析。
        assert_eq!(parsed.expanded_w, s.expanded_w);
    }

    /// 非法值 → 该字段默认（其它字段不受影响，永不失败）。
    #[test]
    fn parse_lenient_invalid_values_fall_back_per_field() {
        let mut s = Settings::default();
        s.radius = 66.0;
        s.collapsed_h = 42;
        let text = render(&s)
            .replace("\"radius\": 66.00", "\"radius\": \"oops\"")
            .replace("\"collapsedH\": 42", "\"collapsedH\": true");
        let (parsed, found) = parse_lenient(&text);
        assert_eq!(parsed.radius, 55.0, "非法 radius → 默认 55");
        assert_eq!(parsed.collapsed_h, 38, "非法 collapsedH → 默认 38");
        assert_eq!(found, KNOWN_KEY_COUNT - 2, "两个非法键不计入识别数");
        assert_eq!(parsed.expanded_w, s.expanded_w, "其它字段正常");
    }

    /// 越界值 → clamp 夹取（复用设置自身规则）。
    #[test]
    fn parse_lenient_clamps_out_of_range() {
        let mut s = Settings::default();
        s.radius = 999.0;
        s.messages_rows = 99;
        s.frame_rate_cap = 999;
        let (parsed, found) = parse_lenient(&render(&s));
        assert_eq!(parsed.radius, 120.0, "radius 999 → 120");
        assert_eq!(parsed.messages_rows, 5, "messagesRows 99 → 5");
        assert_eq!(parsed.frame_rate_cap, 60, "frameRateCap 999 → 60");
        assert_eq!(found, KNOWN_KEY_COUNT, "数值可解析 → 计入识别数");
    }

    /// 未知字段忽略 + 完全不认识的文本不 panic。
    #[test]
    fn parse_lenient_ignores_unknown_fields() {
        let text = format!(
            "{}\n# 末尾注释不该影响解析\n",
            render(&Settings::default()).replace("\"radius\": 55.00", "\"radius\": 55.00, \"whatever\": [1,2,3]")
        );
        let (parsed, found) = parse_lenient(&text);
        assert_eq!(parsed.radius, 55.0);
        assert_eq!(found, KNOWN_KEY_COUNT);
        let (empty, found) = parse_lenient("");
        assert_eq!(found, 0);
        assert_eq!(render(&empty), render(&Settings::default()), "空文本 → 全默认");
    }

    /// 宽松解析覆盖全部 `Settings` 字段（与 render 键一一对应，防漏字段）。
    #[test]
    fn parse_lenient_roundtrips_all_fields() {
        let mut s = Settings::default();
        s.collapsed_w = 400;
        s.collapsed_h = 44;
        s.expanded_w = 700;
        s.expanded_h = 360;
        s.radius = 66.0;
        s.band = 50.0;
        s.ca = 9.0;
        s.tone_mode = ToneMode::System;
        s.font_scale = 1.2;
        s.font_family = crate::fonts::FontFamily::Yahei;
        s.autostart = true;
        s.tuck_delay_secs = 8;
        s.tuck_never = true;
        s.expand_mode = ExpandMode::Click;
        s.hover_expand_secs = 7;
        s.auto_collapse_secs = 9;
        s.messages_rows = 5;
        s.auto_pop_notifications = false;
        s.auto_pop_secs = 3;
        s.lyrics_lines = 7;
        s.lyrics_offset_secs = -1.5;
        s.frame_rate_cap = 120;
        s.qq_channel_enabled = false;
        s.wechat_channel_enabled = false;
        s.channel_poll_fallback = false;
        s.ui_theme = UiTheme::Dark;
        s.clamp();
        let (parsed, found) = parse_lenient(&render(&s));
        assert_eq!(found, KNOWN_KEY_COUNT);
        assert_eq!(render(&parsed), render(&s), "宽松解析往返必须逐字段一致");
    }

    // ---------------------------------------------------------------- v0.9.1 色调跟随系统

    /// 默认仍为通透（与 v0.9.0 行为一致）；旧配置缺 tone/toneMode/darkTone → 通透。
    #[test]
    fn defaults_tone_mode_is_clear() {
        assert_eq!(Settings::default().tone_mode, ToneMode::Clear);
        // 旧配置（只有 tone:"clear"）→ 通透。
        assert_eq!(parse(OLD_CONFIG).expect("旧配置可解析").tone_mode, ToneMode::Clear);
        // 三个色调键都缺失也不能让整份配置失效。
        let text = OLD_CONFIG
            .replace("  \"tone\": \"clear\",\n", "")
            .replace("\"tone\": \"clear\",", "");
        assert_eq!(
            parse(&text).expect("缺 tone 不能判损坏").tone_mode,
            ToneMode::Clear
        );
    }

    /// `resolve_dark_tone` 真值表：clear/dark 与系统无关；system 取反系统浅色标记。
    #[test]
    fn resolve_dark_tone_truth_table() {
        for system_light in [false, true] {
            assert!(!resolve_dark_tone(ToneMode::Clear, system_light), "clear 恒通透");
            assert!(resolve_dark_tone(ToneMode::Dark, system_light), "dark 恒深色");
            assert_eq!(
                resolve_dark_tone(ToneMode::System, system_light),
                !system_light,
                "system 跟随系统（light={system_light}）"
            );
        }
    }

    /// Choice 下标 ↔ ToneMode roundtrip（0/1/2；越界回落通透）。
    #[test]
    fn tone_mode_choice_index_roundtrip() {
        for mode in [ToneMode::Clear, ToneMode::Dark, ToneMode::System] {
            assert_eq!(ToneMode::from_index(mode.index()), mode, "index roundtrip");
        }
        assert_eq!(ToneMode::from_index(-1), ToneMode::Clear, "负下标 → 通透");
        assert_eq!(ToneMode::from_index(99), ToneMode::Clear, "越界 → 通透");
        // 字符串 ↔ 模式 roundtrip + 未知值 None（parse 回退链由调用方处理）。
        for mode in [ToneMode::Clear, ToneMode::Dark, ToneMode::System] {
            assert_eq!(ToneMode::parse_json(mode.as_str()), Some(mode));
        }
        assert_eq!(ToneMode::parse_json("BANANA"), None);
        assert_eq!(ToneMode::parse_json(" Dark "), Some(ToneMode::Dark));
    }

    /// v0.9.1 新键 `toneMode`：三档都能读；无效值回落通透。
    #[test]
    fn parse_tone_mode_new_key() {
        for mode in [ToneMode::Clear, ToneMode::Dark, ToneMode::System] {
            let text = OLD_CONFIG.replace(
                "\"tone\": \"clear\"",
                &format!("\"toneMode\": \"{}\"", mode.as_str()),
            );
            assert_eq!(parse(&text).expect("新键可解析").tone_mode, mode);
        }
        let text = OLD_CONFIG.replace("\"tone\": \"clear\"", "\"toneMode\": \"banana\"");
        assert_eq!(
            parse(&text).expect("非法 toneMode 不能让整份配置失效").tone_mode,
            ToneMode::Clear
        );
    }

    /// 迁移链：toneMode > tone(字符串) > darkTone(bool)；旧 `tone` 与更旧 `darkTone` 都要能读。
    #[test]
    fn parse_tone_mode_legacy_keys_and_precedence() {
        // v0.9.0 格式：只有 tone 字符串。
        for (value, want) in [("dark", ToneMode::Dark), ("clear", ToneMode::Clear), ("DARK", ToneMode::Dark)] {
            let text = OLD_CONFIG.replace("\"tone\": \"clear\"", &format!("\"tone\": \"{value}\""));
            assert_eq!(parse(&text).expect("旧 tone 可解析").tone_mode, want, "tone={value}");
        }
        // 更旧格式：只有 darkTone bool（替换掉 tone 行）。
        for (value, want) in [("true", ToneMode::Dark), ("false", ToneMode::Clear)] {
            let text = OLD_CONFIG.replace(
                "\"tone\": \"clear\",",
                &format!("\"darkTone\": {value},"),
            );
            assert_eq!(parse(&text).expect("旧 darkTone 可解析").tone_mode, want, "darkTone={value}");
        }
        // 三个键同时存在：toneMode 胜出。
        let text = OLD_CONFIG.replace(
            "\"tone\": \"clear\"",
            "\"tone\": \"dark\", \"darkTone\": true, \"toneMode\": \"system\"",
        );
        assert_eq!(parse(&text).expect("三键并存可解析").tone_mode, ToneMode::System, "toneMode 优先");
        // toneMode 非法时回退到 tone，再回退 darkTone。
        let text = OLD_CONFIG.replace(
            "\"tone\": \"clear\"",
            "\"tone\": \"dark\", \"toneMode\": \"banana\"",
        );
        assert_eq!(parse(&text).expect("非法 toneMode 回退 tone").tone_mode, ToneMode::Dark);
        let text = OLD_CONFIG.replace(
            "\"tone\": \"clear\",",
            "\"darkTone\": true, \"toneMode\": \"banana\",",
        );
        assert_eq!(parse(&text).expect("非法 toneMode 回退 darkTone").tone_mode, ToneMode::Dark);
    }

    /// render：双写 toneMode + 旧 tone（Dark→dark，Clear/System→clear），解析往返三档一致。
    #[test]
    fn render_roundtrip_keeps_tone_mode() {
        for mode in [ToneMode::Clear, ToneMode::Dark, ToneMode::System] {
            let mut s = Settings::default();
            s.tone_mode = mode;
            let text = render(&s);
            assert!(
                text.contains(&format!("\"toneMode\": \"{}\"", mode.as_str())),
                "render 必须写 toneMode={}: {text}",
                mode.as_str()
            );
            let legacy = if mode == ToneMode::Dark { "dark" } else { "clear" };
            assert!(
                text.contains(&format!("\"tone\": \"{legacy}\"")),
                "旧键 tone 必须按模式映射（回滚兼容）: {text}"
            );
            assert_eq!(parse(&text).expect("roundtrip parse").tone_mode, mode);
        }
    }

    /// render 键数 = KNOWN_KEY_COUNT（v0.13.0：29 = 原 25 键 + toneMode + language + uiTheme + pushEnabled）；`parse_lenient` 双键分别计数。
    #[test]
    fn tone_mode_keeps_key_count_in_sync() {
        let text = render(&Settings::default());
        assert_eq!(text.matches("\":").count(), KNOWN_KEY_COUNT);
        assert_eq!(KNOWN_KEY_COUNT, 30, "原 25 键 + toneMode + language + uiTheme + pushEnabled + iconTheme = 30");
        assert!(text.contains("\"language\": \"zh-CN\""), "render 必写 language: {text}");
        assert!(text.contains("\"uiTheme\": \"system\""), "render 必写 uiTheme: {text}");
        let (parsed, found) = parse_lenient(&text);
        assert_eq!(found, KNOWN_KEY_COUNT);
        assert_eq!(parsed.tone_mode, ToneMode::Clear);
    }

    /// 导入（宽松解析）：只有旧 `tone` 的 v0.9.0 导出文件仍能正确解析；toneMode 覆盖同文件 tone。
    #[test]
    fn parse_lenient_legacy_tone_and_new_tone_mode() {
        // 旧导出：只有 tone 键（删掉 toneMode 行）。
        let mut s = Settings::default();
        s.tone_mode = ToneMode::Dark;
        let old_export = render(&s).replace("  \"toneMode\": \"dark\",\n", "");
        let (parsed, found) = parse_lenient(&old_export);
        assert_eq!(parsed.tone_mode, ToneMode::Dark, "旧文件 tone=dark 迁移");
        assert_eq!(found, KNOWN_KEY_COUNT - 1, "旧文件少 toneMode 一键");
        // 只有 darkTone bool 的更旧文件。
        let legacy = OLD_CONFIG.replace("\"tone\": \"clear\",", "\"darkTone\": true,");
        let (parsed, _) = parse_lenient(&legacy);
        assert_eq!(parsed.tone_mode, ToneMode::Dark, "darkTone=true 迁移");
        // toneMode 覆盖同文件 tone。
        let text = render(&Settings::default())
            .replace("\"tone\": \"clear\"", "\"tone\": \"dark\"")
            .replace("\"toneMode\": \"clear\"", "\"toneMode\": \"system\"");
        let (parsed, _) = parse_lenient(&text);
        assert_eq!(parsed.tone_mode, ToneMode::System, "toneMode 覆盖同文件 tone");
    }

    // ---------------------------------------------------------------- v0.9.2 界面语言

    /// 默认语言 = zh-CN（需求：缺键/非法 → 中文；默认中文）。
    #[test]
    fn language_defaults_to_zh_cn() {
        assert_eq!(Settings::default().language, crate::i18n::Lang::Zh);
        assert_eq!(Settings::default().language.as_str(), "zh-CN");
    }

    /// strict parse：合法值读取；缺键/非法值都回落 zh-CN（不判整份损坏）。
    #[test]
    fn parse_language_valid_and_invalid_fallback() {
        let base = render(&Settings::default());
        // 合法 en-US
        let en = base.replace("\"language\": \"zh-CN\"", "\"language\": \"en-US\"");
        assert_eq!(parse(&en).expect("parse en").language, crate::i18n::Lang::En);
        // 大小写/简写也接受
        for raw in ["EN-us", "en"] {
            let t = base.replace(
                "\"language\": \"zh-CN\"",
                &format!("\"language\": \"{raw}\""),
            );
            assert_eq!(parse(&t).expect("parse shorthand").language, crate::i18n::Lang::En, "raw={raw}");
        }
        // 非法值 → zh-CN
        let bad = base.replace("\"language\": \"zh-CN\"", "\"language\": \"fr-FR\"");
        assert_eq!(parse(&bad).expect("parse invalid").language, crate::i18n::Lang::Zh);
        // 缺键 → zh-CN（旧 v0.9.1 settings.json 不能判损坏）
        let missing = base.replace(",\n  \"language\": \"zh-CN\"", "");
        assert_eq!(parse(&missing).expect("parse missing key").language, crate::i18n::Lang::Zh);
    }

    /// render/parse 往返保持语言；render 写规范值 zh-CN/en-US。
    #[test]
    fn render_roundtrip_keeps_language() {
        for lang in crate::i18n::Lang::ALL {
            let mut s = Settings::default();
            s.language = lang;
            let text = render(&s);
            assert!(
                text.contains(&format!("\"language\": \"{}\"", lang.as_str())),
                "render 写规范值: {text}"
            );
            assert_eq!(parse(&text).expect("roundtrip").language, lang);
            let (lenient, found) = parse_lenient(&text);
            assert_eq!(lenient.language, lang, "parse_lenient 保留语言");
            assert_eq!(found, KNOWN_KEY_COUNT, "全量键计数含 language");
        }
        // 非法 language 在宽松解析里不计数（回落 zh-CN）。
        let bad = render(&Settings::default())
            .replace("\"language\": \"zh-CN\"", "\"language\": \"xx-YY\"");
        let (s, found) = parse_lenient(&bad);
        assert_eq!(s.language, crate::i18n::Lang::Zh);
        assert_eq!(found, KNOWN_KEY_COUNT - 1, "非法 language 不计入识别数");
    }

    // ---------------------------------------------------------------- v0.11.0 界面主题

    /// 默认 = 跟随系统；旧配置缺 uiTheme 键 → System（不判整份损坏）。
    #[test]
    fn ui_theme_defaults_to_system() {
        assert_eq!(Settings::default().ui_theme, UiTheme::System);
        assert_eq!(Settings::default().ui_theme.as_str(), "system");
        assert_eq!(UiTheme::default(), UiTheme::System);
        // OLD_CONFIG 是 v0.8 之前的老格式（没有 uiTheme 键）→ System。
        assert_eq!(parse(OLD_CONFIG).expect("旧配置可解析").ui_theme, UiTheme::System);
    }

    /// 严格 parse：合法值读取（大小写无关）；缺键/非法值回落 System。
    #[test]
    fn parse_ui_theme_valid_and_invalid_fallback() {
        let base = render(&Settings::default());
        for raw in ["system", "light", "dark", "DARK", " Light "] {
            let want = UiTheme::parse_json(raw).unwrap();
            let text = base.replace(
                "\"uiTheme\": \"system\"",
                &format!("\"uiTheme\": \"{raw}\""),
            );
            assert_eq!(parse(&text).expect("parse uiTheme").ui_theme, want, "raw={raw:?}");
        }
        // 非法值 → System（不判整份损坏）。
        let bad = base.replace("\"uiTheme\": \"system\"", "\"uiTheme\": \"banana\"");
        assert_eq!(parse(&bad).expect("非法 uiTheme 不能判损坏").ui_theme, UiTheme::System);
        // 缺键 → System（旧 v0.10.1 settings.json 兼容）。
        let missing = base.replace(",\n  \"uiTheme\": \"system\"", "");
        assert_eq!(parse(&missing).expect("缺 uiTheme 键").ui_theme, UiTheme::System);
        // 非字符串值 → System。
        let nonstr = base.replace("\"uiTheme\": \"system\"", "\"uiTheme\": 2");
        assert_eq!(parse(&nonstr).expect("非字符串 uiTheme").ui_theme, UiTheme::System);
    }

    /// render/parse 往返保持三档；render 写规范值；parse_lenient 计数正确。
    #[test]
    fn render_roundtrip_keeps_ui_theme() {
        for mode in [UiTheme::System, UiTheme::Light, UiTheme::Dark] {
            let mut s = Settings::default();
            s.ui_theme = mode;
            let text = render(&s);
            assert!(
                text.contains(&format!("\"uiTheme\": \"{}\"", mode.as_str())),
                "render 写规范值: {text}"
            );
            assert_eq!(parse(&text).expect("roundtrip").ui_theme, mode);
            let (lenient, found) = parse_lenient(&text);
            assert_eq!(lenient.ui_theme, mode, "parse_lenient 保留 uiTheme");
            assert_eq!(found, KNOWN_KEY_COUNT, "全量键计数含 uiTheme");
        }
        // 非法 uiTheme 在宽松解析里不计数（回落 System）。
        let bad = render(&Settings::default())
            .replace("\"uiTheme\": \"system\"", "\"uiTheme\": \"xx\"");
        let (s, found) = parse_lenient(&bad);
        assert_eq!(s.ui_theme, UiTheme::System);
        assert_eq!(found, KNOWN_KEY_COUNT - 1, "非法 uiTheme 不计入识别数");
        // 缺键的旧导出：uiTheme 不计数，其余键全识别。
          let missing = render(&Settings::default()).replace("  \"uiTheme\": \"system\",\n", "");
        let (s, found) = parse_lenient(&missing);
        assert_eq!(s.ui_theme, UiTheme::System, "缺键回落 System");
        assert_eq!(found, KNOWN_KEY_COUNT - 1, "缺 uiTheme 键少识别 1");
    }

    /// `resolve_ui_theme` 真值表：light/dark 与系统无关；system 取反系统浅色标记。
    #[test]
    fn resolve_ui_theme_truth_table() {
        for system_light in [false, true] {
            assert!(!resolve_ui_theme(UiTheme::Light, system_light), "light 恒浅色");
            assert!(resolve_ui_theme(UiTheme::Dark, system_light), "dark 恒深色");
            assert_eq!(
                resolve_ui_theme(UiTheme::System, system_light),
                !system_light,
                "system 跟随系统（light={system_light}）"
            );
        }
        // 与 toneMode 完全正交：同一 (tone_mode, system_light) 下 ui 主题不受 tone 影响。
        for tone in [ToneMode::Clear, ToneMode::Dark, ToneMode::System] {
            for system_light in [false, true] {
                for mode in [UiTheme::System, UiTheme::Light, UiTheme::Dark] {
                    let want = match mode {
                        UiTheme::System => !system_light,
                        UiTheme::Light => false,
                        UiTheme::Dark => true,
                    };
                    assert_eq!(
                        resolve_ui_theme(mode, system_light),
                        want,
                        "ui 主题不能受 toneMode={tone:?} 影响（mode={mode:?} light={system_light}）"
                    );
                }
            }
        }
    }

      /// v0.19.0：主题图标（`iconTheme`）默认深色 / 旧配置缺键回落深色 / 非法值回落 / render-parse roundtrip /
      /// 与 uiTheme 相互独立 / Choice 下标 roundtrip。
      #[test]
      fn icon_theme_roundtrip_and_fallback() {
          use super::IconTheme;
          assert_eq!(Settings::default().icon_theme, IconTheme::Dark, "默认深色");
          assert_eq!(IconTheme::default(), IconTheme::Dark);
          assert_eq!(parse(OLD_CONFIG).expect("旧配置可解析").icon_theme, IconTheme::Dark, "旧配置缺键 → 深色");
          for mode in [IconTheme::Dark, IconTheme::Light] {
              let text = render(&Settings { icon_theme: mode, ..Settings::default() });
              assert!(text.contains(&format!("\"iconTheme\": \"{}\"", mode.as_str())));
              assert_eq!(parse(&text).expect("parse iconTheme").icon_theme, mode);
              let (lenient, found) = parse_lenient(&text);
              assert_eq!(lenient.icon_theme, mode);
              assert_eq!(found, KNOWN_KEY_COUNT, "全量键计数含 iconTheme");
              assert_eq!(IconTheme::from_index(mode.index()), mode, "下标 roundtrip");
          }
          assert_eq!(IconTheme::Dark.index(), 0);
          assert_eq!(IconTheme::Light.index(), 1);
          assert_eq!(IconTheme::from_index(-1), IconTheme::Dark);
          assert_eq!(IconTheme::from_index(99), IconTheme::Dark);
          assert_eq!(IconTheme::parse_json("light"), Some(IconTheme::Light));
          assert_eq!(IconTheme::parse_json("DARK"), Some(IconTheme::Dark));
          assert_eq!(IconTheme::parse_json("banana"), None);
          assert_eq!(IconTheme::from_json(None), IconTheme::Dark);
          assert_eq!(IconTheme::from_json(Some("bogus")), IconTheme::Dark);
          let bad = render(&Settings::default()).replace("\"iconTheme\": \"dark\"", "\"iconTheme\": \"banana\"");
          assert_eq!(parse(&bad).expect("非法 iconTheme 不判损坏").icon_theme, IconTheme::Dark);
          let (s, found) = parse_lenient(&bad);
          assert_eq!(s.icon_theme, IconTheme::Dark);
          assert_eq!(found, KNOWN_KEY_COUNT - 1, "非法 iconTheme 不计入识别数");
          let missing = render(&Settings::default()).replace("  \"iconTheme\": \"dark\"\n", "");
          let (s, found) = parse_lenient(&missing);
          assert_eq!(s.icon_theme, IconTheme::Dark);
          assert_eq!(found, KNOWN_KEY_COUNT - 1, "缺 iconTheme 少识别 1");
          // 与 uiTheme 独立：只改 iconTheme。
          let s = Settings { icon_theme: IconTheme::Light, ..Settings::default() };
          assert_eq!(s.ui_theme, UiTheme::System, "改 iconTheme 不影响 uiTheme");
          assert!(s.icon_theme.is_light());
          assert!(!IconTheme::Dark.is_light());
      }

      /// Choice 下标 ↔ UiTheme roundtrip（0=System / 1=Light / 2=Dark；越界回落 System）。
    #[test]
    fn ui_theme_choice_index_roundtrip() {
        for mode in [UiTheme::System, UiTheme::Light, UiTheme::Dark] {
            assert_eq!(UiTheme::from_index(mode.index()), mode, "index roundtrip");
        }
        assert_eq!(UiTheme::System.index(), 0, "0=跟随系统");
        assert_eq!(UiTheme::Light.index(), 1, "1=浅色");
        assert_eq!(UiTheme::Dark.index(), 2, "2=深色");
        assert_eq!(UiTheme::from_index(-1), UiTheme::System, "负下标 → System");
        assert_eq!(UiTheme::from_index(99), UiTheme::System, "越界 → System");
        for mode in [UiTheme::System, UiTheme::Light, UiTheme::Dark] {
            assert_eq!(UiTheme::parse_json(mode.as_str()), Some(mode));
        }
        assert_eq!(UiTheme::parse_json("BANANA"), None);
        assert_eq!(UiTheme::from_json(None), UiTheme::System);
        assert_eq!(UiTheme::from_json(Some("bogus")), UiTheme::System);
        assert_eq!(UiTheme::from_json(Some(" Dark ")), UiTheme::Dark);
    }
}
