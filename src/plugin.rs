//! v0.18.0 外接插件（插件中心 + 插件接口）。
//!
//! 设计目标（用户：在设置里做一个外接插件的接口，让使用者能自己写插件；再做插件中心面板，可导入/开关/下载）：
//! - **插件 = 文件夹**（`%APPDATA%\MLand\plugins\<id>\`）：`plugin.json` 清单 + 入口脚本/程序；
//!   用户自己写好后放进插件目录（或从文件夹导入 / 导入 `.mlplug`/`.zip` 包 / 从插件源下载）。
//! - **接口（API v2；v0.21.0 起，向后兼容 v1）**：MLand 启动启用中的插件进程，走 stdin/stdout 的 **JSON 行协议**：
//!   宿主 → 插件：`start` / `command` / `tick` / `stop` / `activate`（v0.21.0，点开功能区插件页）；
//!   插件 → 宿主：`notify`（进消息列表/自动弹出，可点 URL）/ `status`（插件中心显示）/ `log`（写 mland.log）/
//!   `view`（v0.21.0，原生插件页的行数据，见 `SlotPage`）。
//! - **原生功能区挂载（v0.21.0；v0.22.0 多插件槽）**：`plugin.json` 里 `"slot": true` → 插件参与功能区 tab；
//!   点击进入原生列表页，显示插件 `view` 行或自动列出的命令；点行可触发 command。
//!   v0.22.0：所有启用 slot 插件自动占槽（`ordered_tabs()`），4 内置 + 插件共用 `tabOrder` 统一顺序，
//!   可在插件中心「功能区顺序」上/下移；顺序与 `iconAdapt` 存 `plugins/state.json`。
//!   可选 `"slotIcon": "icon.png"`（相对插件目录，≤160，无 `..`，PNG）→ 功能区 PNG 图标；
//!   `iconAdapt` 列表决定是否对该图标做自动深浅主题适配（缺省=原图）。
//!   环境变量：`MLAND_PLUGIN_ID` / `MLAND_PLUGIN_DIR` / `MLAND_PLUGIN_DATA` / `MLAND_PUSH_URL` / `MLAND_PLUGIN_API`。
//! - **插件中心**（设置左栏「插件中心」）：已安装插件开关/命令/移除、可下载插件列表（内置示例 + 自定义源）、
//!   导入插件包/文件夹、打开目录/开发模板/接口文档、导出模板、重新扫描。
//! - 插件源：内置 `<exe目录>\plugins-catalog\catalog.json`（相对 url）+ 可选 `%APPDATA%\MLand\plugins\sources.json`
//!   （本地路径或 http(s) URL；http(s) 下载用系统 `curl.exe`，并校验 sha256/大小）。
//!
//! 安全边界：插件以当前用户权限运行（和普通脚本一样，可做用户能做的一切）；因此导入/下载只应在信任来源时进行。
//! 协议只把 `notify` 交给消息中心；不提供任意内网/文件访问 API（插件自己用 OS 能力是另一回事）。

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use windows::core::PCWSTR;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::i18n::Lang;
use crate::lyrics::{parse_json_text, Json};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

/// 插件接口版本（v0.26.0 起为 4：新增 `enhances` 插件角色 / 剪贴板增强插件并入剪贴板页；
/// 向后兼容 API v1/v2/v3 插件）。
pub const K_PLUGIN_API: i32 = 4;

/// v0.21.0：`view` 一次最多接受的行数。
pub const K_MAX_VIEW_ROWS: usize = 12;
/// v0.25.0：`view.components` 一次最多接受的富组件数。
pub const K_MAX_VIEW_COMPONENTS: usize = 8;
/// v0.25.0：图表最多数据点。
pub const K_MAX_CHART_POINTS: usize = 12;
const K_MAX_PLUGINS: usize = 40;
const K_MAX_COMMANDS: usize = 12;
const K_MAX_ZIP_FILES: usize = 400;
const K_MAX_ZIP_BYTES: u64 = 24 * 1024 * 1024;
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// v0.22.0：4 个内置功能区 tab 的固定 token（顺序 = 缺省顺序）。
/// 插件 token = `plugin:<id>`；内置 token 恒定，不可从顺序表移除（只能被移动/与插件交错）。
pub const BUILTIN_TAB_TOKENS: [&str; 4] =
    ["builtin:messages", "builtin:media", "builtin:todo", "builtin:clipboard"];

/// 内置 tab 的显示名（与 `media_card::TABS` 的中文标签一致；TabEntry / 插件中心用）。
const BUILTIN_TAB_LABELS: [&str; 4] = ["消息", "媒体", "待办", "剪贴板"];

/// v0.22.0：`state.json` 中 tabOrder 的防御性上限（正常最多 4 + 40 个插件）。
const K_MAX_TAB_ORDER: usize = 256;
/// v0.22.0：单个 tab token 的最大字节数（builtin 17；`plugin:`+40 字符 id = 47）。
const K_MAX_TAB_TOKEN_BYTES: usize = 96;

// ---------------------------------------------------------------- 界面文案（插件中心；不新增设置键/i18n 表负担）

#[derive(Clone, Copy, Debug)]
pub enum UiText {
    SecTitle,
    GroupInstalled,
    GroupDownload,
    GroupDev,
    GroupManage,
    Import,
    ImportDesc,
    ImportFolder,
    ImportFolderDesc,
    OpenDocs,
    OpenDocsDesc,
    OpenSdk,
    OpenSdkDesc,
    ExportTpl,
    ExportTplDesc,
    OpenDir,
    OpenDirDesc,
    Rescan,
    RescanDesc,
    Download,
    Remove,
    RemoveDesc,
    RunCmd,
    EmptyInstalled,
    EmptyCatalog,
    InfoDir,
    InfoApi,
    InfoApiValue,
    InfoSource,
    NoSource,
    StatusRunning,
    StatusDisabled,
    StatusExited,
    StatusFailed,
    StatusUnknown,
    ErrNotEnabled,
    ExportDone,
    ExportFail,
    ImportDone,
    ImportFail,
    DownloadDone,
    DownloadFail,
    RemoveDone,
    RemoveFail,
    RemoveConfirm,
    Tip,
    ShortOpen,
    ShortImport,
    ShortRescan,
    ShortExport,
    RescanDone,
    /// v0.21.0：插件功能区行的右侧小标签 / 命令行顶部小字。
    SlotRun,
      SlotCommand,
      SlotBadge,
      /// v0.26.0：插件中心「增强 · 剪贴板」徽标（不占独立 tab，内容并入剪贴板页）。
      EnhanceClipboard,
    /// v0.22.0：插件中心「功能区顺序」组（全部 tab：4 内置 + 已启用 slot 插件）。
    GroupTabOrder,
    TabUp,
    TabDown,
    /// v0.22.0：slotIcon 的自动主题适配开关。
    IconAdaptLabel,
    IconAdaptAuto,
    IconAdaptOriginal,
    IconAdaptHint,
    IconAdaptAsk,
}

/// 插件中心静态文案（中/英；动态名称/描述由行构造时格式化）。
pub fn ui(lang: Lang, t: UiText) -> &'static str {
    use UiText::*;
    let en = lang == Lang::En;
    match t {
        SecTitle => if en { "Plugins" } else { "插件中心" },
        GroupInstalled => if en { "Installed plugins" } else { "已安装插件" },
        GroupDownload => if en { "Available for download" } else { "可下载插件" },
        GroupDev => if en { "Plugin development" } else { "插件开发" },
        GroupManage => if en { "Manage" } else { "管理" },
        Import => if en { "Import plugin package…" } else { "导入插件包…" },
        ImportDesc => if en { "Choose a .mlplug or .zip plugin package" } else { "选择 .mlplug 或 .zip 插件包" },
        ImportFolder => if en { "Import from folder…" } else { "从文件夹导入…" },
        ImportFolderDesc => if en { "Copy a self-written plugin folder into the plugins directory" } else { "把自己写好的插件文件夹复制进插件目录" },
        OpenDocs => if en { "Plugin API docs" } else { "查看插件接口文档" },
        OpenDocsDesc => if en { "plugin-api.md: manifest, JSON protocol, examples" } else { "plugin-api.md：清单、协议、示例" },
        OpenSdk => if en { "Open plugin SDK folder" } else { "打开插件开发模板" },
        OpenSdkDesc => if en { "plugins-sdk: template + example sources" } else { "plugins-sdk：template 与本机示例源码" },
        ExportTpl => if en { "Export plugin template…" } else { "导出插件开发模板…" },
        ExportTplDesc => if en { "Copy the template to a folder you choose" } else { "把 template 复制到你选择的文件夹" },
        OpenDir => if en { "Open plugins folder" } else { "打开插件目录" },
        OpenDirDesc => if en { "Where your own plugins live (plugin.json + entry)" } else { "自己写的插件放这里（plugin.json + 入口）" },
        Rescan => if en { "Rescan plugins" } else { "重新扫描插件" },
        RescanDesc => if en { "Pick up plugins you added by hand and start them" } else { "发现手动放进目录的新插件并启动" },
        Download => if en { "Download" } else { "下载" },
        Remove => if en { "Remove" } else { "移除" },
        RemoveDesc => if en { "Stop and delete this plugin folder (cannot be undone)" } else { "停止并删除这个插件目录（不可恢复）" },
        RunCmd => if en { "Run" } else { "运行" },
        EmptyInstalled => if en { "No plugins yet — import a package or download one below." } else { "还没有插件——点下方「导入插件包…」或从「可下载插件」里下载示例" },
        EmptyCatalog => if en { "No plugins available (catalog missing or all up to date)." } else { "暂无可下载插件（内置目录缺失或已全部安装）" },
        InfoDir => if en { "Plugins folder" } else { "插件目录" },
        InfoApi => if en { "Plugin API" } else { "插件接口" },
          InfoApiValue => "v4 · stdin/stdout JSON",
        InfoSource => if en { "Catalog sources" } else { "插件源" },
        NoSource => if en { "none" } else { "无" },
        StatusRunning => if en { "Running" } else { "运行中" },
        StatusDisabled => if en { "Disabled" } else { "已停用" },
        StatusExited => if en { "Exited" } else { "已退出" },
        StatusFailed => if en { "Failed to start" } else { "启动失败" },
        StatusUnknown => if en { "Not running" } else { "未运行" },
        ErrNotEnabled => if en { "Plugin is disabled — enable it first." } else { "插件未启用，请先打开开关" },
        ExportDone => if en { "Plugin template exported to:\n{}" } else { "插件开发模板已导出到：\n{}" },
        ExportFail => if en { "Failed to export template: {}" } else { "导出模板失败：{}" },
        ImportDone => if en { "Plugin imported: {} (enabled)" } else { "插件已导入：{}（已启用）" },
        ImportFail => if en { "Failed to import plugin: {}" } else { "导入插件失败：{}" },
        DownloadDone => if en { "Plugin downloaded & installed: {}" } else { "插件已下载并安装：{}" },
        DownloadFail => if en { "Failed to download plugin: {}" } else { "下载插件失败：{}" },
        RemoveDone => if en { "Plugin removed: {}" } else { "插件已移除：{}" },
        RemoveFail => if en { "Failed to remove plugin: {}" } else { "移除插件失败：{}" },
        RemoveConfirm => if en { "Remove plugin \"{}\"?\n\nThis stops it and deletes its folder (cannot be undone)." } else { "移除插件「{}」？\n\n会停止并删除它的目录（不可恢复）。" },
        Tip => if en { "Tip" } else { "提示" },
        ShortOpen => if en { "Open" } else { "打开" },
        ShortImport => if en { "Import" } else { "导入" },
        ShortRescan => if en { "Rescan" } else { "重扫" },
        ShortExport => if en { "Export" } else { "导出" },
        RescanDone => if en { "Rescan finished: {} plugin(s)." } else { "已重新扫描：{} 个插件" },
        SlotRun => if en { "Run" } else { "运行" },
        SlotCommand => if en { "Command" } else { "命令" },
          SlotBadge => if en { "Function slot" } else { "功能区" },
          EnhanceClipboard => if en { "Clipboard add-on" } else { "剪贴板增强" },
        GroupTabOrder => if en { "Function bar order" } else { "功能区顺序" },
        TabUp => if en { "Move up" } else { "上移" },
        TabDown => if en { "Move down" } else { "下移" },
        IconAdaptLabel => if en { "Icon theme adaptation" } else { "图标主题适配" },
        IconAdaptAuto => if en { "Auto" } else { "自动" },
        IconAdaptOriginal => if en { "Original" } else { "原图" },
        IconAdaptHint => if en {
            "Auto adapts to light/dark and may look slightly off; off = original image"
        } else {
            "自动适配深浅主题（可能失准）；关闭=原图"
        },
        IconAdaptAsk => if en {
            "Plugin \"{}\" declares a function-bar icon (slotIcon).\n\nEnable automatic icon theme adaptation?\nAuto adaptation adjusts the icon for light/dark themes and may look slightly off. Choose No to keep the original image."
        } else {
            "插件「{}」带有功能区图标（slotIcon）。\n\n是否开启「图标主题适配」？\n自动适配会按深浅主题调整图标，但可能使图标显示失准。选「否」= 保持原图。"
        },
    }
}

fn escape_json(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn chars_take(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

// ---------------------------------------------------------------- 清单 / 安装 / 状态

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginCommand {
    pub id: String,
    pub name: String,
    pub desc: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub entry: String,
    pub runtime: String,
    pub permissions: Vec<String>,
    pub commands: Vec<PluginCommand>,
    pub interval_secs: u64,
      /// v0.21.0：`"slot": true` → 挂到展开界面左上角功能区第 5 个（预留）槽位。
      pub slot: bool,
      /// v0.26.0：`"enhances": "clipboard"` → 增强插件：不占功能区 tab，内容合并进目标内置页
      /// （当前仅支持 `clipboard`）；与 `slot: true` 互斥（清单校验会拒绝）。
      pub enhances: Option<String>,
      /// v0.26.0：旧版内置示例（clipboard-stats ≤1.2.0，`slot:true`）自动归类为剪贴板增强（兼容，不弹提醒）。
      pub enhances_legacy: bool,
      /// v0.22.0：`"slotIcon"` 可选 PNG 相对路径（相对插件目录；≤160 字节、无 NUL、无 `..`、`.png` 大小写不敏感）。
    /// 非法值忽略为 `None`，**不会拒绝整个插件**。
    pub slot_icon: Option<String>,
    /// v0.26.7（待发布）：可选内置单色字形名（当前仅 `battery` → 已有 Apple 电池字形 `GlyphId::Battery`），
    /// 用于顶部功能区 tab（优先于 PNG slotIcon；与左侧功能图标同套字形/主题色）；非法/未知名忽略。
    pub slot_glyph: Option<String>,
}

/// v0.21.0：原生插件页的一行（`view` 消息或自动命令列表；`main.rs` 转成列表行绘制）。
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SlotRow {
    /// 顶部小字（≤20 字符；自定义 view 可用 `app` 提供，例如分类/状态）。
    pub app: String,
    /// 主标题（≤60 字符；必填）。
    pub title: String,
    /// 副标题/说明（≤120 字符）。
    pub detail: String,
    /// 点击该行要发送给插件的 `command` id（必须在 manifest.commands 里声明；None = 只读行）。
    pub command: Option<String>,
      /// 右侧小标签（≤8 字符；如「运行」/「刷新」）。
      pub badge: String,
      /// v0.26.6（待发布）：设备种类（仅 `tiles` 使用）——`mouse` / `keyboard` / `headset` / `phone` / `other`；
      /// 空 = 未指定（宿主画通用图标）。旧插件不发该字段 → 空串，完全兼容。
      pub kind: String,
      /// v0.26.12（待发布）：充电状态（仅 `tiles` 使用）——true = 正在充电（plugin State 为 charging/slow/almost_full）；
      /// 宿主据此把电量槽填充画成绿色。旧插件不发 / 旧视图无该键 → false，完全兼容。
      pub charging: bool,
  }

/// v0.25.0：图表类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChartKind {
    Bar,
    Line,
}

/// v0.25.0：图表数据（≤12 点；labels 可与 values 不等长，按短的截断）。
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ChartData {
    pub kind: ChartKind,
    pub labels: Vec<String>,
    pub values: Vec<f32>,
    pub unit: String,
}

impl Default for ChartKind {
    fn default() -> Self {
        ChartKind::Bar
    }
}

/// v0.25.0：原生插件页富组件（`view.components`；旧 `rows` 完全兼容）。
#[derive(Clone, Debug, PartialEq)]
pub enum ViewComponent {
    /// 按钮：点击 → 给插件发 `command`（带当前输入值 `values`）；`title/detail` 为空时整行大按钮。
    Button {
        id: String,
        label: String,
        title: String,
        detail: String,
        command: Option<String>,
        primary: bool,
        disabled: bool,
    },
    /// 输入框：行右侧显示当前值/占位；点击打开宿主文本输入窗；确认后保存值并按需发 command。
    Input {
        id: String,
        label: String,
        value: String,
        placeholder: String,
        max_len: usize,
        command: Option<String>,
    },
    /// 柱状/折线小图表（44 DIP 行内：左侧标题+单位，右侧图）。
    Chart { id: String, title: String, data: ChartData },
    /// 链接：点击用系统默认浏览器打开（http/https/mailto）；代替内嵌网页。
    Link { id: String, label: String, title: String, detail: String, url: String },
}

impl ViewComponent {
    /// 是否可点（按钮禁用时不点；图表只读）。
    pub fn is_clickable(&self) -> bool {
        match self {
            ViewComponent::Button { disabled, command, .. } => !*disabled && command.is_some(),
            ViewComponent::Input { .. } | ViewComponent::Link { .. } => true,
            ViewComponent::Chart { .. } => false,
        }
    }

}

/// v0.21.0：插件通过 stdout `{"type":"view",...}` 提供的原生页（标题 + 行 + v0.25.0 富组件）。
#[derive(Clone, Debug, PartialEq, Default)]
  pub struct SlotPage {
      pub title: String,
      pub rows: Vec<SlotRow>,
      /// v0.25.0：富组件（显示在 rows 之前；旧插件为空）。
      pub components: Vec<ViewComponent>,
      /// v0.26.4：2 列卡片（`view.tiles`；显示在 components/rows 之前；一行 2 张圆角框）。
      /// 仅独立 `slot:true` 页使用；增强插件（enhances）忽略 tiles。
      pub tiles: Vec<SlotRow>,
  }

/// v0.21.0：当前挂载功能区槽位的插件视图（`plugin::slot_plugin()`；main 缓存并渲染）。
#[derive(Clone, Debug, PartialEq)]
pub struct SlotView {
    pub id: String,
    pub title: String,
      pub rows: Vec<SlotRow>,
      /// v0.25.0：富组件（旧插件为空）。
      pub components: Vec<ViewComponent>,
      /// v0.26.4：2 列卡片（旧插件为空；增强插件强制为空）。
      pub tiles: Vec<SlotRow>,
      /// true = 行来自插件 `view`；false = 自动生成（状态 + 命令）。
      pub custom: bool,
  }
  
  impl SlotView {
      /// v0.26.4：卡片占用多少「行」（2 列，向上取整）。与 components/rows 一样计入块下标。
      pub fn tile_row_count(&self) -> usize {
          self.tiles.len().div_ceil(2)
      }
      pub fn block_count(&self) -> usize {
          self.tile_row_count() + self.components.len() + self.rows.len()
      }
      pub fn block_clickable(&self, idx: usize) -> bool {
          let grid = self.tile_row_count();
          if idx < grid {
              let a = idx * 2;
              let b = (a + 2).min(self.tiles.len());
              self.tiles[a..b].iter().any(|t| t.command.is_some())
          } else if idx < grid + self.components.len() {
              self.components[idx - grid].is_clickable()
          } else {
              self.rows
                  .get(idx - grid - self.components.len())
                  .map(|r| r.command.is_some())
                  .unwrap_or(false)
          }
      }
  }

#[derive(Clone, Debug)]
pub struct InstalledPlugin {
    pub manifest: Manifest,
    pub dir: PathBuf,
}

#[derive(Clone, Debug)]
pub struct CatalogEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    /// 已解析：本地绝对路径 或 http(s) URL。
    pub url: String,
    pub sha256: String,
    pub size: u64,
    pub source: String,
}

#[derive(Clone, Debug)]
pub struct PluginView {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub enabled: bool,
    pub status: &'static str,
    pub status_extra: String,
    pub commands: Vec<PluginCommand>,
      /// v0.21.0：是否声明占用功能区预留槽。
      pub slot: bool,
      /// v0.26.0：增强目标（`Some("clipboard")` = 剪贴板增强，不占 tab；旧版内置示例自动映射也在内）。
      pub enhances: Option<String>,
    /// v0.22.0：manifest 是否有合法 `slotIcon`（决定插件中心是否显示「图标主题适配」行）。
    pub has_slot_icon: bool,
    /// v0.22.0：当前是否开启自动主题适配（= `has_slot_icon && state.iconAdapt.contains(id)`）。
    pub icon_adapt: bool,
}

/// 插件中心动态行 → 动作。
#[derive(Clone, Debug)]
pub enum RowAction {
    Toggle(String),
    /// v0.22.0：切换「图标主题适配」（不要与启用/停用 `Toggle` 混用；只改 `iconAdapt`）。
    ToggleIconAdapt(String),
    /// v0.22.0：功能区顺序上/下移（`dir=-1` 上移、`+1` 下移；token 见 [`TabEntry::token`]）。
    /// v0.26.3：功能区顺序「上移/下移」合并为一行双按钮；`on_row_changed` 的 value 1=上移、2=下移。
    TabMove { token: String },
    RunCommand(String, String),
    Remove(String),
    Import,
    ImportFolder,
    Download(CatalogEntry),
    OpenDir,
    OpenSdk,
    OpenDocs,
    ExportTemplate,
    Rescan,
}

/// v0.22.0：功能区一个**可见 tab**（4 内置 + 已启用 slot 插件，按统一 `tabOrder` 排序）。
///
/// - `token`：`builtin:messages|media|todo|clipboard` 或 `plugin:<id>`（与 state.json 的 `tabOrder` 同款）。
/// - `label`：内置 = 中文名（消息/媒体/待办/剪贴板）；插件 = manifest.name。
/// - `slot_icon` / `slot_icon_path`：仅插件且 manifest 有合法 `slotIcon` 时 Some；
///   路径 = `installed.dir.join(slotIcon)`（实际插件目录，未 canonicalize）。
/// - `icon_adapt`：仅当有 slotIcon 且 `state.iconAdapt` 含该 id 时为 true（默认原图）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabEntry {
    pub token: String,
    pub label: String,
    pub plugin_id: Option<String>,
    pub slot_icon: Option<String>,
    pub slot_icon_path: Option<PathBuf>,
    pub icon_adapt: bool,
    /// v0.26.7（待发布）：清单 `slotGlyph`（内置单色字形；`battery` → 已有 Apple 电池字形）——功能区 tab 优先使用。
    pub slot_glyph: Option<String>,
}

pub fn is_valid_id(id: &str) -> bool {
    let b = id.as_bytes();
    if b.len() < 2 || b.len() > 40 {
        return false;
    }
    if !(b[0].is_ascii_lowercase() || b[0].is_ascii_digit()) {
        return false;
    }
    b.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'.' || *c == b'_' || *c == b'-')
}

fn valid_rel_entry(entry: &str) -> bool {
    if entry.is_empty() || entry.len() > 160 || entry.contains('\0') {
        return false;
    }
    let p = Path::new(entry);
    if p.is_absolute() {
        return false;
    }
    p.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

/// v0.22.0：`slotIcon` 合法相对路径校验（非法 → 忽略为 None，**不**拒绝插件）。
///
/// 规则：非空、≤160 字节、无 NUL、无 `..`（按 `/` 与 `\` 分段显式拒绝 + 组件只允许 Normal/CurDir）、
/// 非绝对路径/不带盘符、扩展名 `.png`（大小写不敏感）。不要求文件此时存在（安装后由 UI 读图时兜底）。
fn valid_slot_icon_rel(rel: &str) -> bool {
    if rel.is_empty() || rel.len() > 160 || rel.contains('\0') {
        return false;
    }
    if rel.split(['/', '\\']).any(|seg| seg == "..") {
        return false;
    }
    let p = Path::new(rel);
    if p.is_absolute() {
        return false;
    }
    if !p.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir)) {
        return false;
    }
    p.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("png"))
        .unwrap_or(false)
}

fn infer_runtime(entry: &str) -> String {
    let ext = Path::new(entry)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "ps1" => "powershell".to_string(),
        "exe" => "exe".to_string(),
        "cmd" | "bat" => "cmd".to_string(),
        "py" => "python".to_string(),
        _ => String::new(),
    }
}

/// 解析并校验 `plugin.json` 文本。`dir` 用于校验 entry 文件存在（可传 None 跳过文件存在检查）。
pub fn parse_manifest(text: &str, dir: Option<&Path>) -> Result<Manifest, String> {
    let j = parse_json_text(text.trim_start_matches('\u{feff}')).map_err(|e| format!("bad json: {}", e.0))?;
    let s = |k: &str| j.get(k).and_then(|v| v.as_str()).map(|v| v.trim().to_string());
    let id = s("id").unwrap_or_default();
    if !is_valid_id(&id) {
        return Err(format!("invalid id (2-40 chars a-z0-9._-): {:?}", id));
    }
    let name = s("name").filter(|v| !v.is_empty()).ok_or("missing name")?;
    if name.chars().count() > 40 {
        return Err("name too long (>40 chars)".into());
    }
    let version = s("version").unwrap_or_else(|| "0.0.0".to_string());
    if version.chars().count() > 16 {
        return Err("version too long".into());
    }
    let description = s("description").unwrap_or_default();
    let author = s("author").unwrap_or_default();
    let entry = s("entry").ok_or("missing entry")?;
    if !valid_rel_entry(&entry) {
        return Err(format!("invalid entry (must be relative, no ..): {:?}", entry));
    }
    let runtime = {
        let r = s("runtime").unwrap_or_default().to_ascii_lowercase();
        if r.is_empty() { infer_runtime(&entry) } else { r }
    };
    if !matches!(runtime.as_str(), "powershell" | "pwsh" | "exe" | "cmd" | "python") {
        return Err(format!("unsupported runtime {:?} (powershell|pwsh|exe|cmd|python)", runtime));
    }
    if runtime.is_empty() {
        return Err("cannot infer runtime from entry extension; set runtime".into());
    }
    let mut permissions = Vec::new();
    if let Some(Json::Arr(arr)) = j.get("permissions") {
        for v in arr {
            if let Some(p) = v.as_str() {
                if p == "notify" {
                    if !permissions.iter().any(|x| x == p) {
                        permissions.push(p.to_string());
                    }
                } else {
                    return Err(format!("unknown permission {:?} (supported: notify)", p));
                }
            }
        }
    }
    let mut commands = Vec::new();
    if let Some(Json::Arr(arr)) = j.get("commands") {
        for v in arr.iter().take(K_MAX_COMMANDS + 1) {
            if commands.len() >= K_MAX_COMMANDS {
                return Err(format!("too many commands (max {})", K_MAX_COMMANDS));
            }
            let cid = v.get("id").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            if !is_valid_id(&cid) {
                return Err(format!("invalid command id {:?}", cid));
            }
            if commands.iter().any(|c: &PluginCommand| c.id == cid) {
                return Err(format!("duplicate command id {:?}", cid));
            }
            let cname = v.get("name").and_then(|x| x.as_str()).unwrap_or(&cid).trim().to_string();
            let cdesc = v.get("desc").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            commands.push(PluginCommand {
                id: cid,
                name: chars_take(&cname, 30),
                desc: chars_take(&cdesc, 60),
            });
        }
    }
    let interval_secs = j
        .get("intervalSecs")
        .and_then(|v| v.as_f64())
        .map(|f| f.max(0.0) as u64)
        .unwrap_or(0)
        .min(3600);
      // v0.21.0：`"slot": true` → 挂到展开界面左上角功能区预留槽（只接受 bool；其它值忽略 = false）。
      let slot_raw = matches!(j.get("slot"), Some(Json::Bool(true)));
      // v0.26.0：插件角色判定（增强 vs 独立）。`enhances` = 增强目标内置页；只支持 clipboard。
      //  - 显式 `enhances` → 增强；与 `slot: true` 互斥（拒绝清单，避免「既想独立又想增强」歧义）。
      //  - 旧内置示例 clipboard-stats ≤1.2.0（slot:true、无 enhances）→ 兼容映射为 clipboard 增强。
      //  - 其它 `slot:true` → 独立 tab（旧规则不变）；`slot:false` 且无 enhances → 后台/命令插件。
      let mut enhances: Option<String> = None;
      let mut enhances_legacy = false;
      let mut slot = slot_raw;
      if let Some(raw) = j.get("enhances") {
          let target = match raw {
              Json::Str(s) => s.trim().to_ascii_lowercase(),
              _ => return Err("invalid \"enhances\": expected a string target (supported: clipboard)".into()),
          };
          if target.is_empty() {
              return Err("invalid \"enhances\": empty target (supported: clipboard)".into());
          }
          if target != "clipboard" {
              return Err(format!("unsupported \"enhances\" target {:?} (supported: clipboard)", target));
          }
          if slot_raw {
              return Err("\"enhances\" conflicts with \"slot\": true (an enhancement attaches to an existing tab; remove \"slot\")".into());
          }
          enhances = Some(target);
      } else if slot_raw && legacy_clipboard_stats(&id, &version) {
          // v0.26.0：内置示例 clipboard-stats ≤1.2.0 的旧清单自动归为剪贴板增强（用户已安装的旧版无需重装）。
          enhances = Some("clipboard".to_string());
          enhances_legacy = true;
          slot = false;
      }
      // v0.22.0：`"slotIcon"` 可选 PNG 相对路径；非字符串/非法路径/非 png → None（不拒插件）。
      // v0.26.0：增强插件不占 tab，不读取/不再提示 slotIcon（无功能区图标）；其它情况保持旧解析口径
      // （slot=false 的独立/后台插件仍原样保存 slotIcon，是否显示图标由 slot 决定）。
      let slot_icon = if enhances.is_some() { None } else { s("slotIcon").filter(|rel| valid_slot_icon_rel(rel)) };
      // v0.26.7（待发布）：`slotGlyph` 内置单色字形（仅 battery → 已有 Apple 电池字形；非法/未知名忽略，不拒插件）。
      let slot_glyph = if enhances.is_some() {
          None
      } else {
          s("slotGlyph")
              .map(|x| x.trim().to_ascii_lowercase())
              .filter(|x| x == "battery")
      };
    if let Some(dir) = dir {
        let ep = dir.join(&entry);
        if !ep.is_file() {
            return Err(format!("entry file not found: {}", ep.display()));
        }
    }
    Ok(Manifest {
        id,
        name: chars_take(&name, 40),
        version,
        description: chars_take(&description, 160),
        author: chars_take(&author, 40),
        entry,
        runtime,
        permissions,
        commands,
          interval_secs,
          slot,
          enhances,
          enhances_legacy,
          slot_icon,
          slot_glyph,
      })
  }

  /// v0.26.0：旧内置示例 clipboard-stats v1.0.0–1.2.0 的 `slot:true` 清单识别（仅该示例 id + 主/次版本）。
  fn legacy_clipboard_stats(id: &str, version: &str) -> bool {
      if id != "clipboard-stats" {
          return false;
      }
      let mut it = version.split('.');
      let major: u32 = it.next().and_then(|s| s.parse().ok()).unwrap_or(999);
      let minor: u32 = it.next().and_then(|s| s.parse().ok()).unwrap_or(999);
      major == 1 && minor <= 2
  }

pub fn plugins_root() -> PathBuf {
    crate::config::app_dirs()
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("plugins")
}

fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn sdk_dir() -> PathBuf {
    exe_dir().join("plugins-sdk")
}

pub fn docs_path() -> PathBuf {
    let a = exe_dir().join("plugin-api.md");
    if a.is_file() {
        return a;
    }
    let b = exe_dir().join("..").join("docs").join("plugin-api.md");
    if b.is_file() {
        return b;
    }
    a
}

pub fn catalog_dir() -> PathBuf {
    exe_dir().join("plugins-catalog")
}

/// 扫描插件目录（纯函数，便于单测）。无效插件跳过并返回 (installed, errors)。
pub fn scan_installed(root: &Path) -> (Vec<InstalledPlugin>, Vec<String>) {
    let mut out = Vec::new();
    let mut errs = Vec::new();
    let Ok(rd) = fs::read_dir(root) else {
        return (out, errs);
    };
    let mut names: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    names.sort();
    for path in names {
        if !path.is_dir() {
            continue;
        }
        let fname = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if fname.starts_with('.') {
            continue;
        }
        let mf = path.join("plugin.json");
        let Ok(text) = fs::read_to_string(&mf) else {
            continue; // 不是插件目录（容忍普通文件夹）
        };
        match parse_manifest(&text, Some(&path)) {
            Ok(m) => {
                if out.iter().any(|p: &InstalledPlugin| p.manifest.id == m.id) {
                    errs.push(format!("duplicate plugin id {} (dir {})", m.id, fname));
                    continue;
                }
                if out.len() >= K_MAX_PLUGINS {
                    errs.push(format!("too many plugins (max {})", K_MAX_PLUGINS));
                    break;
                }
                out.push(InstalledPlugin { manifest: m, dir: path });
            }
            Err(e) => errs.push(format!("{}: {}", fname, e)),
        }
    }
    // 稳定排序：名称不区分大小写
    out.sort_by(|a, b| a.manifest.name.to_lowercase().cmp(&b.manifest.name.to_lowercase()));
    (out, errs)
}

fn state_path(root: &Path) -> PathBuf {
    root.join("state.json")
}

/// v0.22.0：`plugins/state.json` 的完整持久化内容。
///
/// 兼容旧文件：缺字段 = 空；非 JSON / 非对象 → 全部空。
/// `tabOrder` 是全量顺序（内置 `builtin:*` + 插件 `plugin:<id>`，可含 disabled/暂不可见 token）；
/// `iconAdapt` 是开启自动主题适配的插件 id 列表（默认不在列表 = 原图）。
#[derive(Clone, Debug, Default)]
struct PersistState {
    disabled: HashSet<String>,
    tab_order: Vec<String>,
    icon_adapt: HashSet<String>,
}

fn read_state(root: &Path) -> PersistState {
    let mut st = PersistState::default();
    let Ok(text) = fs::read_to_string(state_path(root)) else {
        return st;
    };
    let Ok(j) = parse_json_text(&text) else {
        return st;
    };
    if let Some(Json::Arr(arr)) = j.get("disabled") {
        for v in arr {
            if let Some(s) = v.as_str() {
                st.disabled.insert(s.to_string());
            }
        }
    }
    if let Some(Json::Arr(arr)) = j.get("tabOrder") {
        for v in arr {
            let Some(t) = v.as_str() else { continue };
            let t = t.trim();
            if t.is_empty() || t.len() > K_MAX_TAB_TOKEN_BYTES {
                continue;
            }
            if !st.tab_order.iter().any(|x| x == t) {
                st.tab_order.push(t.to_string());
            }
            if st.tab_order.len() >= K_MAX_TAB_ORDER {
                break;
            }
        }
    }
    if let Some(Json::Arr(arr)) = j.get("iconAdapt") {
        for v in arr {
            if let Some(s) = v.as_str() {
                st.icon_adapt.insert(s.to_string());
            }
        }
    }
    st
}

fn state_json_strings(items: &[String]) -> String {
    items.iter().map(|s| format!("\"{}\"", escape_json(s))).collect::<Vec<_>>().join(", ")
}

/// 写完整 state（disabled / tabOrder / iconAdapt 三字段一起；调用方负责传入完整顺序）。
fn write_state(
    root: &Path,
    disabled: &HashSet<String>,
    tab_order: &[String],
    icon_adapt: &HashSet<String>,
) -> Result<(), String> {
    fs::create_dir_all(root).map_err(|e| format!("create plugins dir: {e}"))?;
    let mut ids: Vec<&String> = disabled.iter().collect();
    ids.sort();
    let dbody: Vec<String> = ids.iter().map(|s| (*s).clone()).collect();
    let mut iids: Vec<&String> = icon_adapt.iter().collect();
    iids.sort();
    let ibody: Vec<String> = iids.iter().map(|s| (*s).clone()).collect();
    let text = format!(
        "{{\n  \"disabled\": [{}],\n  \"tabOrder\": [{}],\n  \"iconAdapt\": [{}]\n}}\n",
        state_json_strings(&dbody),
        state_json_strings(tab_order),
        state_json_strings(&ibody)
    );
    fs::write(state_path(root), text).map_err(|e| format!("write state.json: {e}"))
}

/// 旧接口（单测/兼容）：只取 disabled。
#[cfg_attr(not(test), allow(dead_code))]
fn read_disabled(root: &Path) -> HashSet<String> {
    read_state(root).disabled
}

/// 旧接口（单测/兼容）：改 disabled，但**保留** tabOrder / iconAdapt 等其它字段。
#[cfg_attr(not(test), allow(dead_code))]
fn write_disabled(root: &Path, disabled: &HashSet<String>) -> Result<(), String> {
    let mut st = read_state(root);
    st.disabled = disabled.clone();
    write_state(root, &st.disabled, &st.tab_order, &st.icon_adapt)
}

// ---------------------------------------------------------------- 运行中进程 + 事件

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotifyEvent {
    pub plugin_id: String,
    pub app: String,
    pub title: String,
    pub body: String,
    pub url: Option<String>,
    pub silent: bool,
}

#[derive(Debug)]
enum Output {
    Notify { plugin_id: String, app: Option<String>, title: String, body: String, url: Option<String>, silent: bool },
    Status { plugin_id: String, text: String },
    Log { plugin_id: String, text: String },
    Exited { plugin_id: String },
      /// v0.21.0/v0.25.0：插件推送的原生页数据（标题 + 行 + 富组件）。
      View {
          plugin_id: String,
          title: String,
          rows: Vec<SlotRow>,
          components: Vec<ViewComponent>,
          /// v0.26.4：2 列卡片（可选；旧插件为空）。
          tiles: Vec<SlotRow>,
      },
}

struct Running {
    child: Child,
    stdin: Option<ChildStdin>,
    interval_ms: u64,
    next_tick_ms: u64,
    seq: u64,
    status: Option<String>,
}

struct Runtime {
    root: PathBuf,
    installed: Vec<InstalledPlugin>,
    disabled: HashSet<String>,
    /// v0.22.0：功能区全量顺序（builtin:* + plugin:<id>；可含 disabled/暂不可见 token）。
    tab_order: Vec<String>,
    /// v0.22.0：开启自动主题适配的插件 id（默认空 = 原图）。
    icon_adapt: HashSet<String>,
    running: HashMap<String, Running>,
    errors: HashMap<String, String>,
    last_exit: HashSet<String>,
    /// v0.21.0：每个插件最近一次 `view`（自定义原生页）；没有则自动列状态+命令。
    pages: HashMap<String, SlotPage>,
    rx: Receiver<Output>,
    tx: Sender<Output>,
}

impl Runtime {
    fn new() -> Runtime {
        let (tx, rx) = mpsc::channel::<Output>();
        Runtime {
            root: plugins_root(),
            installed: Vec::new(),
            disabled: HashSet::new(),
            tab_order: Vec::new(),
            icon_adapt: HashSet::new(),
            running: HashMap::new(),
            errors: HashMap::new(),
            last_exit: HashSet::new(),
            pages: HashMap::new(),
            rx,
            tx,
        }
    }

    /// 重新扫描已安装插件（不动 state 内存字段；保留已有 pages 中仍安装的插件）。
    fn refresh_installed(&mut self) {
        let (installed, errs) = scan_installed(&self.root);
        for e in errs {
            crate::logline!("plugin invalid: {}", chars_take(&e, 180));
        }
        self.installed = installed;
        let ids: HashSet<&str> = self.installed.iter().map(|p| p.manifest.id.as_str()).collect();
        self.pages.retain(|id, _| ids.contains(id.as_str()));
    }

    /// 重新扫描 + 从磁盘重读完整 state（disabled / tabOrder / iconAdapt）。
    fn rescan(&mut self) {
        self.refresh_installed();
        self.load_state();
        self.load_views();
    }

    fn load_state(&mut self) {
        let st = read_state(&self.root);
        self.disabled = st.disabled;
        self.tab_order = st.tab_order;
        self.icon_adapt = st.icon_adapt;
    }

    /// v0.25.0：从 `plugins/views.json` 恢复每个插件最后一次 view（仅已安装且未禁用的插件；
    /// 命令白名单/行数/组件限制再次校验）。供 init/rescan/refresh 调用。
    fn load_views(&mut self) {
        let entries = read_views(&self.root);
        let mut n = 0usize;
        for (id, page) in entries {
            let Some(inst) = self.installed.iter().find(|p| p.manifest.id == id) else { continue };
            if self.disabled.contains(&id) {
                continue;
            }
            let valid: HashSet<String> = inst.manifest.commands.iter().map(|c| c.id.clone()).collect();
              let page = sanitize_page(&id, page.title, page.rows, page.tiles, page.components, &valid);
            self.pages.insert(id, page);
            n += 1;
        }
        crate::logline!("plugin views loaded n={}", n);
    }

    /// v0.25.0：把当前所有插件页写入 `plugins/views.json`（含输入框值）。
    fn save_views(&self) -> Result<(), String> {
        write_views(&self.root, &self.pages)
    }

    /// 持久化完整 state：`tabOrder` 先规范化成“全量”（内置 + 所有已安装 slot 插件；隐藏/未知 token 保留原位置）。
    /// **同时回写内存 `tab_order`**：refresh/install 等新发现的插件 token 才能立刻被后续 move/断言看到。
    fn write_persist(&mut self) -> Result<(), String> {
        let order = normalize_tab_order(self);
        let res = write_state(&self.root, &self.disabled, &order, &self.icon_adapt);
        self.tab_order = order;
        res
    }

    fn spawn_one(&mut self, id: &str) -> Result<(), String> {
        let Some(inst) = self.installed.iter().find(|p| p.manifest.id == id).cloned() else {
            return Err(format!("plugin not found: {id}"));
        };
        if self.running.contains_key(id) {
            return Ok(());
        }
        let m = &inst.manifest;
        let entry_abs = inst.dir.join(&m.entry);
        let mut cmd = match m.runtime.as_str() {
            "powershell" => {
                let mut c = Command::new("powershell.exe");
                c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"]).arg(&entry_abs);
                c
            }
            "pwsh" => {
                let mut c = Command::new("pwsh.exe");
                c.args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"]).arg(&entry_abs);
                c
            }
            "exe" => Command::new(&entry_abs),
            "cmd" => {
                let mut c = Command::new("cmd.exe");
                c.args(["/D", "/C"]).arg(&entry_abs);
                c
            }
            "python" => {
                let mut c = Command::new("python.exe");
                c.arg("-u").arg(&entry_abs);
                c
            }
            other => return Err(format!("unsupported runtime: {other}")),
        };
        let data_dir = inst.dir.join("data");
        let _ = fs::create_dir_all(&data_dir);
          cmd.current_dir(&inst.dir)
              .env("MLAND_PLUGIN_ID", &m.id)
              .env("MLAND_PLUGIN_DIR", &inst.dir)
              .env("MLAND_PLUGIN_DATA", &data_dir)
              .env("MLAND_PUSH_URL", format!("http://127.0.0.1:{}/push", crate::push::push_port()))
              .env("MLAND_PLUGIN_API", K_PLUGIN_API.to_string())
              // v0.26.4：可选能力（逗号分隔）。旧宿主不设该变量；插件据此回退旧 rows 布局。
              // 当前能力：`tiles` = 宿主支持 view.tiles 两列圆角卡片。
              .env("MLAND_PLUGIN_CAPS", "tiles")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        cmd.creation_flags(CREATE_NO_WINDOW);
        let mut child = cmd.spawn().map_err(|e| format!("spawn {}: {e}", m.entry))?;
        let pid = child.id();
        let mut stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        // 启动握手
        if let Some(si) = stdin.as_mut() {
            let line = format!(
                "{{\"type\":\"start\",\"api\":{},\"id\":\"{}\",\"name\":\"{}\",\"version\":\"{}\"}}\n",
                K_PLUGIN_API,
                escape_json(&m.id),
                escape_json(&m.name),
                escape_json(&m.version)
            );
            if let Err(e) = si.write_all(line.as_bytes()).and_then(|_| si.flush()) {
                crate::logline!("plugin start write failed id={} err={}", m.id, e);
            }
        }
        {
            let tx = self.tx.clone();
            let pid_s = m.id.clone();
            let name_s = m.name.clone();
            std::thread::Builder::new()
                .name(format!("plugin-out-{pid_s}"))
                .spawn(move || {
                    if let Some(so) = stdout {
                        let mut r = BufReader::new(so);
                        let mut buf = Vec::new();
                        loop {
                            buf.clear();
                            match r.read_until(b'\n', &mut buf) {
                                Ok(0) => break,
                                Ok(_) => {
                                    let line = String::from_utf8_lossy(&buf).trim().to_string();
                                    if line.is_empty() {
                                        continue;
                                    }
                                    forward_stdout_line(&tx, &pid_s, &name_s, &line);
                                }
                                Err(_) => break,
                            }
                        }
                    }
                    let _ = tx.send(Output::Exited { plugin_id: pid_s });
                })
                .ok();
        }
        {
            let tx = self.tx.clone();
            let pid_s = m.id.clone();
            std::thread::Builder::new()
                .name(format!("plugin-err-{pid_s}"))
                .spawn(move || {
                    if let Some(se) = stderr {
                        let mut r = BufReader::new(se);
                        let mut buf = Vec::new();
                        let mut n = 0usize;
                        loop {
                            buf.clear();
                            match r.read_until(b'\n', &mut buf) {
                                Ok(0) => break,
                                Ok(_) => {
                                    n += 1;
                                    if n > 40 && n % 100 != 0 {
                                        continue;
                                    }
                                    let line = String::from_utf8_lossy(&buf).trim().to_string();
                                    if !line.is_empty() {
                                        let _ = tx.send(Output::Log {
                                            plugin_id: pid_s.clone(),
                                            text: format!("stderr: {}", chars_take(&line, 240)),
                                        });
                                    }
                                }
                                Err(_) => break,
                            }
                        }
                    }
                })
                .ok();
        }
        let now = mono_ms();
        let interval_ms = m.interval_secs.saturating_mul(1000);
        self.running.insert(
            m.id.clone(),
            Running {
                child,
                stdin,
                interval_ms,
                next_tick_ms: if interval_ms > 0 { now + interval_ms } else { 0 },
                seq: 0,
                status: None,
            },
        );
        self.errors.remove(&m.id);
        self.last_exit.remove(&m.id);
        crate::logline!(
            "plugin start id={} pid={} name='{}' runtime={} interval_secs={}",
            m.id,
            pid,
            chars_take(&m.name, 40),
            m.runtime,
            m.interval_secs
        );
        Ok(())
    }

    fn stop_one(&mut self, id: &str, reason: &str) {
        if let Some(mut r) = self.running.remove(id) {
            if let Some(si) = r.stdin.as_mut() {
                let _ = si.write_all(b"{\"type\":\"stop\"}\n");
                let _ = si.flush();
            }
            drop(r.stdin.take());
            let _ = r.child.kill();
            let _ = r.child.wait();
            crate::logline!("plugin stop id={} reason={}", id, reason);
        }
    }

    fn tick_loop(&mut self) {
        let now = mono_ms();
        let mut ids: Vec<String> = self.running.keys().cloned().collect();
        ids.sort();
        for id in ids {
            let Some(r) = self.running.get_mut(&id) else { continue };
            if r.interval_ms == 0 || now < r.next_tick_ms {
                continue;
            }
            r.seq = r.seq.wrapping_add(1);
            let line = format!("{{\"type\":\"tick\",\"seq\":{},\"timeMs\":{}}}\n", r.seq, unix_ms());
            let mut failed = None;
            if let Some(si) = r.stdin.as_mut() {
                if let Err(e) = si.write_all(line.as_bytes()).and_then(|_| si.flush()) {
                    failed = Some(e.to_string());
                }
            } else {
                failed = Some("stdin closed".into());
            }
            r.next_tick_ms = now.saturating_add(r.interval_ms);
            if let Some(e) = failed {
                crate::logline!("plugin tick write failed id={} err={}", id, chars_take(&e, 120));
                self.stop_one(&id, "tick-write-failed");
            }
        }
    }
}

fn mono_ms() -> u64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

fn unix_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

// ---------------------------------------------------------------- v0.25.0 原生页富组件 / view 持久化

fn q(s: &str) -> String {
    format!("\"{}\"", escape_json(s))
}

fn valid_component_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.')
}

fn allowed_link_url(u: &str) -> bool {
    let u = u.trim();
    !u.is_empty()
        && u.len() <= 300
        && (u.starts_with("http://") || u.starts_with("https://") || u.starts_with("mailto:"))
}

  /// v0.26.6（待发布）：设备种类白名单（`tiles[].kind`）；别名归一，未知 → 空串。
  fn normalize_device_kind(raw: &str) -> &'static str {
      match raw.trim().to_ascii_lowercase().as_str() {
          "mouse" | "mice" => "mouse",
          "keyboard" | "kb" => "keyboard",
          "headset" | "headphones" | "headphone" | "earphone" | "audio" => "headset",
          "phone" | "mobile" | "smartphone" => "phone",
          "other" => "other",
          _ => "",
      }
  }

  /// v0.26.4：rows/tiles 共用的行字段解析（app/title/detail/command/badge/kind + 上限截断）。
  fn parse_slot_rows(j: &Json, key: &str, max: usize) -> Vec<SlotRow> {
      let mut rows: Vec<SlotRow> = Vec::new();
      if let Some(Json::Arr(arr)) = j.get(key) {
          for v in arr.iter().take(max) {
            let title = v
                .get("title")
                .or_else(|| v.get("text"))
                .or_else(|| v.get("label"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if title.is_empty() {
                continue;
            }
            let detail = v
                .get("detail")
                .or_else(|| v.get("body"))
                .or_else(|| v.get("desc"))
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let app = v.get("app").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            let command = v
                .get("command")
                .and_then(|x| x.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
              let badge = v.get("badge").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
              let kind = normalize_device_kind(
                  v.get("kind").and_then(|x| x.as_str()).unwrap_or(""),
              );
              // v0.26.12：可选充电标志（仅 tiles 有语义；rows 忽略）；缺省 false。
              let charging = v.get("charging").and_then(|x| x.as_bool()).unwrap_or(false);
              rows.push(SlotRow {
                  app: chars_take(&app, 20),
                  title: chars_take(&title, 60),
                  detail: chars_take(&detail, 120),
                  command,
                  badge: chars_take(&badge, 8),
                  kind: kind.to_string(),
                  charging,
              });
        }
      }
      rows
  }

  fn parse_view_rows(j: &Json) -> Vec<SlotRow> {
      parse_slot_rows(j, "rows", K_MAX_VIEW_ROWS)
  }

  /// v0.26.4：`view.tiles`（2 列卡片；字段与 rows 相同，最多 [`crate::media_card::K_MAX_VIEW_TILES`] 张）。
  fn parse_view_tiles(j: &Json) -> Vec<SlotRow> {
      parse_slot_rows(j, "tiles", crate::media_card::K_MAX_VIEW_TILES)
  }

/// 解析 `view.components`（v0.25.0）；非法项跳过并写日志（不拒绝整个 view）。
fn parse_view_components(plugin_id: &str, j: &Json) -> Vec<ViewComponent> {
    let mut out: Vec<ViewComponent> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let Some(Json::Arr(arr)) = j.get("components") else { return out };
    for v in arr.iter().take(K_MAX_VIEW_COMPONENTS) {
        let ty = v.get("type").and_then(|x| x.as_str()).unwrap_or("").trim().to_ascii_lowercase();
        let id = v.get("id").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
        if !valid_component_id(&id) {
            crate::logline!(
                "plugin[{}] view component type='{}' invalid/missing id -> ignored",
                plugin_id,
                chars_take(&ty, 16)
            );
            continue;
        }
        if !seen.insert(id.clone()) {
            crate::logline!(
                "plugin[{}] view component duplicate id='{}' -> ignored",
                plugin_id,
                chars_take(&id, 32)
            );
            continue;
        }
        let text = |keys: &[&str]| -> String {
            for k in keys {
                if let Some(s) = v.get(k).and_then(|x| x.as_str()) {
                    let t = s.trim();
                    if !t.is_empty() {
                        return t.to_string();
                    }
                }
            }
            String::new()
        };
        match ty.as_str() {
            "button" => {
                // label = 按钮胶囊文字；title/detail 是行左侧说明（可选；都没有时画整行大按钮）。
                let title_raw = text(&["title"]);
                let label_raw = text(&["label", "text"]).if_empty_then(&title_raw);
                if label_raw.is_empty() {
                    crate::logline!("plugin[{}] view button '{}' missing label -> ignored", plugin_id, chars_take(&id, 32));
                    continue;
                }
                let title = if title_raw == label_raw { String::new() } else { title_raw };
                let detail = text(&["detail", "desc", "body"]);
                let command = v.get("command").and_then(|x| x.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
                let primary = v.get("style").and_then(|x| x.as_str()).map(|s| s.eq_ignore_ascii_case("primary")).unwrap_or(false);
                let disabled = v.get("disabled").and_then(|x| x.as_bool()).unwrap_or(false);
                out.push(ViewComponent::Button {
                    id,
                    label: chars_take(&label_raw, 24),
                    title: chars_take(&title, 40),
                    detail: chars_take(&detail, 80),
                    command,
                    primary,
                    disabled,
                });
            }
            "input" => {
                let label_raw = text(&["label", "title", "text"]);
                let label = if label_raw.is_empty() { "输入".to_string() } else { label_raw };
                let max_len = v
                    .get("maxLength")
                    .or_else(|| v.get("max_length"))
                    .and_then(|x| x.as_f64())
                    .map(|n| n.round() as i64)
                    .unwrap_or(60)
                    .clamp(1, 120) as usize;
                let raw_value = v.get("value").and_then(|x| x.as_str()).unwrap_or("");
                let placeholder = text(&["placeholder"]);
                let command = v.get("command").and_then(|x| x.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
                out.push(ViewComponent::Input {
                    id,
                    label: chars_take(&label, 30),
                    value: chars_take(raw_value, max_len),
                    placeholder: chars_take(&placeholder, 40),
                    max_len,
                    command,
                });
            }
            "chart" => {
                let values: Vec<f32> = v
                    .get("values")
                    .and_then(|x| match x {
                        Json::Arr(a) => Some(a),
                        _ => None,
                    })
                    .map(|a| {
                        a.iter()
                            .take(K_MAX_CHART_POINTS)
                            .filter_map(|x| x.as_f64())
                            .filter(|n| n.is_finite())
                            .map(|n| n.clamp(0.0, 1_000_000_000.0) as f32)
                            .collect()
                    })
                    .unwrap_or_default();
                if values.is_empty() {
                    crate::logline!("plugin[{}] view chart '{}' empty values -> ignored", plugin_id, chars_take(&id, 32));
                    continue;
                }
                let mut labels: Vec<String> = v
                    .get("labels")
                    .and_then(|x| match x {
                        Json::Arr(a) => Some(a),
                        _ => None,
                    })
                    .map(|a| {
                        a.iter()
                            .take(K_MAX_CHART_POINTS)
                            .filter_map(|x| x.as_str())
                            .map(|s| chars_take(s.trim(), 8))
                            .collect()
                    })
                    .unwrap_or_default();
                labels.truncate(values.len());
                let kind = if v.get("kind").and_then(|x| x.as_str()).map(|s| s.eq_ignore_ascii_case("line")).unwrap_or(false) {
                    ChartKind::Line
                } else {
                    ChartKind::Bar
                };
                let title = text(&["title", "label"]);
                let unit = text(&["unit"]);
                out.push(ViewComponent::Chart {
                    id,
                    title: chars_take(&title, 30),
                    data: ChartData {
                        kind,
                        labels,
                        values,
                        unit: chars_take(&unit, 8),
                    },
                });
            }
            "link" => {
                let title_raw = text(&["title"]);
                let label_raw = text(&["label", "text"]).if_empty_then(&title_raw);
                let label = if label_raw.is_empty() { "打开链接".to_string() } else { label_raw };
                let url_raw = v.get("url").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
                if !allowed_link_url(&url_raw) {
                    crate::logline!(
                        "plugin[{}] view link '{}' url not allowed (http/https/mailto only) -> ignored",
                        plugin_id,
                        chars_take(&id, 32)
                    );
                    continue;
                }
                let title = if title_raw == label { String::new() } else { title_raw };
                let detail = text(&["detail", "desc", "body"]);
                out.push(ViewComponent::Link {
                    id,
                    label: chars_take(&label, 24),
                    title: chars_take(&title, 40),
                    detail: chars_take(&detail, 80),
                    url: url_raw,
                });
            }
            other => {
                crate::logline!(
                    "plugin[{}] view component type='{}' unknown -> ignored",
                    plugin_id,
                    chars_take(other, 16)
                );
            }
        }
    }
    out
}

trait IfEmptyThen {
    fn if_empty_then(self, other: &str) -> String;
}
impl IfEmptyThen for String {
    fn if_empty_then(self, other: &str) -> String {
        if self.is_empty() { other.to_string() } else { self }
    }
}

/// 校验/清洗 view（rows 的 command 白名单、button 的 command 白名单、input 的 command）；
/// 输出与自动页共用的 SlotPage。Output::View 与 views.json 恢复共用。
  fn sanitize_page(
      plugin_id: &str,
      title: String,
      rows: Vec<SlotRow>,
      tiles: Vec<SlotRow>,
      mut components: Vec<ViewComponent>,
      valid: &HashSet<String>,
  ) -> SlotPage {
      let clean = |rows: Vec<SlotRow>| -> Vec<SlotRow> {
          rows.into_iter()
              .map(|mut row| {
              match row.command.as_deref() {
                  Some(cmd) if valid.contains(cmd) => {}
                  Some(cmd) => {
                    crate::logline!(
                        "plugin[{}] view row '{}' command '{}' not declared -> read-only",
                        plugin_id,
                        chars_take(&row.title, 30),
                        chars_take(cmd, 40)
                    );
                    row.command = None;
                    row.badge.clear();
                }
                None => row.badge.clear(),
              }
              row
              })
              .collect()
      };
      let cleaned = clean(rows);
      let cleaned_tiles = clean(tiles);
    for c in components.iter_mut() {
        match c {
            ViewComponent::Button { id, command, disabled, .. } => {
                let ok = command.as_deref().map(|x| valid.contains(x)).unwrap_or(false);
                if !ok {
                    if let Some(cmd) = command.take() {
                        crate::logline!(
                            "plugin[{}] view button '{}' command '{}' not declared -> disabled",
                            plugin_id,
                            chars_take(id, 32),
                            chars_take(&cmd, 40)
                        );
                    } else {
                        crate::logline!(
                            "plugin[{}] view button '{}' missing command -> disabled",
                            plugin_id,
                            chars_take(id, 32)
                        );
                    }
                    *disabled = true;
                }
            }
            ViewComponent::Input { command, .. } => {
                if let Some(cmd) = command.as_deref() {
                    if !valid.contains(cmd) {
                        crate::logline!(
                            "plugin[{}] view input command '{}' not declared -> submit read-only",
                            plugin_id,
                            chars_take(cmd, 40)
                        );
                        *command = None;
                    }
                }
            }
            ViewComponent::Chart { .. } | ViewComponent::Link { .. } => {}
        }
    }
      SlotPage { title, rows: cleaned, components, tiles: cleaned_tiles }
  }

  fn page_to_json(page: &SlotPage) -> String {
      // v0.26.6（待发布）：行 JSON 共用；`kind` 非空才写（旧 rows/旧 views.json 字节保持兼容）。
      let row_json = |r: &SlotRow| -> String {
          let kind = if r.kind.is_empty() {
              String::new()
          } else {
              format!(",\"kind\":{}", q(&r.kind))
          };
          let charging = if r.charging { ",\"charging\":true".to_string() } else { String::new() };
          format!(
              "{{\"app\":{},\"title\":{},\"detail\":{},\"command\":{},\"badge\":{}{}{}}}",
              q(&r.app),
              q(&r.title),
              q(&r.detail),
              r.command.as_ref().map(|c| q(c)).unwrap_or_else(|| "null".into()),
              q(&r.badge),
              kind,
              charging
          )
      };
      let mut s = String::from("{\"title\":");
      s.push_str(&q(&page.title));
      s.push_str(",\"rows\":[");
      for (i, r) in page.rows.iter().enumerate() {
          if i > 0 { s.push(','); }
          s.push_str(&row_json(r));
    }
    s.push_str("],\"components\":[");
    for (i, c) in page.components.iter().enumerate() {
        if i > 0 { s.push(','); }
        match c {
            ViewComponent::Button { id, label, title, detail, command, primary, disabled } => {
                s.push_str(&format!(
                    "{{\"type\":\"button\",\"id\":{},\"label\":{},\"title\":{},\"detail\":{},\"command\":{},\"style\":{},\"disabled\":{}}}",
                    q(id), q(label), q(title), q(detail),
                    command.as_ref().map(|c| q(c)).unwrap_or_else(|| "null".into()),
                    if *primary { "\"primary\"" } else { "\"secondary\"" }, disabled
                ));
            }
            ViewComponent::Input { id, label, value, placeholder, max_len, command } => {
                s.push_str(&format!(
                    "{{\"type\":\"input\",\"id\":{},\"label\":{},\"value\":{},\"placeholder\":{},\"maxLength\":{},\"command\":{}}}",
                    q(id), q(label), q(value), q(placeholder), max_len,
                    command.as_ref().map(|c| q(c)).unwrap_or_else(|| "null".into())
                ));
            }
            ViewComponent::Chart { id, title, data } => {
                let labels: Vec<String> = data.labels.iter().map(|x| q(x)).collect();
                let vals: Vec<String> = data.values.iter().map(|v| format!("{:.4}", v)).collect();
                s.push_str(&format!(
                    "{{\"type\":\"chart\",\"id\":{},\"title\":{},\"kind\":{},\"unit\":{},\"labels\":[{}],\"values\":[{}]}}",
                    q(id), q(title),
                    if data.kind == ChartKind::Line { "\"line\"" } else { "\"bar\"" },
                    q(&data.unit), labels.join(","), vals.join(",")
                ));
            }
            ViewComponent::Link { id, label, title, detail, url } => {
                s.push_str(&format!(
                    "{{\"type\":\"link\",\"id\":{},\"label\":{},\"title\":{},\"detail\":{},\"url\":{}}}",
                    q(id), q(label), q(title), q(detail), q(url)
                ));
            }
        }
    }
      s.push_str("]");
      // v0.26.4：tiles 非空才写（旧 views.json 字节保持兼容；旧宿主读新文件时忽略该字段）。
      if !page.tiles.is_empty() {
          s.push_str(",\"tiles\":[");
          for (i, r) in page.tiles.iter().enumerate() {
              if i > 0 { s.push(','); }
              s.push_str(&row_json(r));
          }
          s.push(']');
      }
      s.push('}');
      s
  }

fn views_path(root: &Path) -> PathBuf {
    root.join("views.json")
}

/// 写 `plugins/views.json`：插件 id → 最后一次 view（含输入框当前值；用于重启/重扫恢复）。
fn write_views(root: &Path, pages: &HashMap<String, SlotPage>) -> Result<(), String> {
    fs::create_dir_all(root).map_err(|e| format!("create plugins dir: {e}"))?;
    let mut ids: Vec<&String> = pages.keys().collect();
    ids.sort();
    let mut body = String::from("{\n  \"version\": 1,\n  \"views\": {");
    for (i, id) in ids.iter().enumerate() {
        if i > 0 { body.push(','); }
        body.push_str(&format!("\n    {}: {}", q(id), page_to_json(&pages[*id])));
    }
    if !ids.is_empty() { body.push('\n'); }
    body.push_str("  }\n}\n");
    fs::write(views_path(root), body).map_err(|e| format!("write views.json: {e}"))
}

fn read_views(root: &Path) -> Vec<(String, SlotPage)> {
    let Ok(text) = fs::read_to_string(views_path(root)) else { return Vec::new(); };
    let Ok(j) = parse_json_text(&text) else { return Vec::new(); };
    let Some(Json::Obj(views)) = j.get("views") else { return Vec::new(); };
    let mut out = Vec::new();
    for (id, obj) in views {
          let title = chars_take(obj.get("title").and_then(|x| x.as_str()).unwrap_or("").trim(), 40);
          let rows = parse_view_rows(obj);
          let tiles = parse_view_tiles(obj);
          let components = parse_view_components(id, obj);
          out.push((id.clone(), SlotPage { title, rows, components, tiles }));
    }
    out
}

/// 打开外部链接（系统默认浏览器/邮件；仅 http/https/mailto，调用方已校验）。
pub fn open_url(url: &str) -> Result<(), String> {
    if !allowed_link_url(url) {
        return Err("url scheme not allowed".into());
    }
    std::process::Command::new("rundll32.exe")
        .arg("url.dll,FileProtocolHandler")
        .arg(url)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("open url: {e}"))
}

/// 把插件 stdout 的一行变成事件（纯函数，单测友好）。
fn forward_stdout_line(tx: &Sender<Output>, plugin_id: &str, plugin_name: &str, line: &str) {
    let Ok(j) = parse_json_text(line) else {
        let _ = tx.send(Output::Log {
            plugin_id: plugin_id.to_string(),
            text: format!("stdout: {}", chars_take(line, 240)),
        });
        return;
    };
    let ty = j.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match ty {
        "notify" => {
            let title = j.get("title").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            if title.is_empty() {
                let _ = tx.send(Output::Log {
                    plugin_id: plugin_id.to_string(),
                    text: "notify ignored: empty title".into(),
                });
                return;
            }
            let body = j.get("body").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let app = j.get("app").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let url = j.get("url").and_then(|v| v.as_str()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
            let silent = j.get("silent").and_then(|v| v.as_bool()).unwrap_or(false);
            let _ = tx.send(Output::Notify {
                plugin_id: plugin_id.to_string(),
                app: if app.is_empty() { None } else { Some(app) },
                title,
                body,
                url,
                silent,
            });
        }
        "log" => {
            let msg = j.get("message").or_else(|| j.get("text")).and_then(|v| v.as_str()).unwrap_or("");
            let _ = tx.send(Output::Log {
                plugin_id: plugin_id.to_string(),
                text: chars_take(msg, 240),
            });
        }
        "status" => {
            let text = j.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let _ = tx.send(Output::Status {
                plugin_id: plugin_id.to_string(),
                text: chars_take(text.trim(), 60),
            });
        }
        // v0.21.0/v0.25.0：原生插件页数据（rows：title/detail/app/command/badge + components 富组件）。
          "view" => {
              let title = j.get("title").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
              let rows = parse_view_rows(&j);
              let tiles = parse_view_tiles(&j);
              let components = parse_view_components(plugin_id, &j);
              let _ = tx.send(Output::View {
                  plugin_id: plugin_id.to_string(),
                  title: chars_take(&title, 40),
                  rows,
                  components,
                  tiles,
              });
          }
        other => {
            let _ = tx.send(Output::Log {
                plugin_id: plugin_id.to_string(),
                text: format!("unknown type '{}' from plugin '{}'", chars_take(other, 20), chars_take(plugin_name, 30)),
            });
        }
    }
}

// ---------------------------------------------------------------- v0.22.0 功能区顺序（tabOrder）

fn plugin_token(id: &str) -> String {
    format!("plugin:{id}")
}

fn builtin_index(token: &str) -> Option<usize> {
    BUILTIN_TAB_TOKENS.iter().position(|t| *t == token)
}

/// v0.22.0：卸载时的 state 清理（移除 disabled / iconAdapt / tabOrder token，并刷新 installed）。
fn forget_plugin_state(r: &mut Runtime, id: &str) {
    r.disabled.remove(id);
    r.icon_adapt.remove(id);
    let token = plugin_token(id);
    r.tab_order.retain(|t| t != &token);
    r.refresh_installed();
}

/// 规范化成“全量顺序”：保留 `tabOrder` 现有项（含 disabled/未知隐藏 token 的原位置），
/// 补齐缺失的内置 token（按默认相对顺序插在下一个内置前/末尾），再按扫描序 append 缺失的已安装 slot 插件。
///
/// 注意：`tabOrder` 缺省时 → 4 内置默认在前、插件按 `installed`（scan 的 name 序）在后。
fn normalize_tab_order(r: &Runtime) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for t in &r.tab_order {
        let t = t.trim();
        if t.is_empty() || t.len() > K_MAX_TAB_TOKEN_BYTES {
            continue;
        }
        if seen.insert(t.to_string()) {
            out.push(t.to_string());
        }
    }
    // 缺的内置：插在“默认顺序上排在它后面的第一个已存在内置”之前；没有则放末尾。
    for (i, tok) in BUILTIN_TAB_TOKENS.iter().enumerate() {
        if seen.contains(*tok) {
            continue;
        }
        let pos = out
            .iter()
            .position(|t| builtin_index(t).map_or(false, |j| j > i))
            .unwrap_or(out.len());
        out.insert(pos, (*tok).to_string());
        seen.insert((*tok).to_string());
    }
    // 已安装 slot 插件缺 token → 按扫描序 append 末尾（新装 append；更新已有 id 留原位）。
    for p in &r.installed {
        if !p.manifest.slot {
            continue;
        }
        let tok = plugin_token(&p.manifest.id);
        if seen.insert(tok.clone()) {
            out.push(tok);
        }
    }
    out
}

/// 当前**可见** tabs（4 内置 + 已启用 slot 插件），按 `tabOrder` 统一顺序交错。
/// disabled / 非 slot / 已卸载 / 未知 token 不出现。
fn tab_entries_locked(r: &Runtime) -> Vec<TabEntry> {
    let mut out: Vec<TabEntry> = Vec::new();
    for token in normalize_tab_order(r) {
        if let Some(bi) = builtin_index(&token) {
            out.push(TabEntry {
                token,
                label: BUILTIN_TAB_LABELS[bi].to_string(),
                plugin_id: None,
                slot_icon: None,
                slot_icon_path: None,
                icon_adapt: false,
                slot_glyph: None,
            });
            continue;
        }
        let Some(id) = token.strip_prefix("plugin:").map(str::to_string) else { continue };
        if r.disabled.contains(&id) {
            continue;
        }
        let Some(p) = r.installed.iter().find(|p| p.manifest.id == id && p.manifest.slot) else {
            continue;
        };
        let slot_icon = p.manifest.slot_icon.clone();
        let slot_icon_path = slot_icon.as_ref().map(|rel| p.dir.join(rel));
        let icon_adapt = slot_icon.is_some() && r.icon_adapt.contains(&id);
        let slot_glyph = p.manifest.slot_glyph.clone();
        out.push(TabEntry {
            token,
            label: p.manifest.name.clone(),
            plugin_id: Some(id),
            slot_icon,
            slot_icon_path,
            icon_adapt,
            slot_glyph,
        });
    }
    out
}

/// v0.22.0：功能区可见 tabs（4 内置 + 已启用 slot 插件），统一 `tabOrder` 顺序。
///
/// 内置 4 个可被排到插件之后（用户可任意上下移）；disabled 的插件不出现但 `state.json` 保留位置。
pub fn ordered_tabs() -> Vec<TabEntry> {
    let r = lock_rt();
    tab_entries_locked(&r)
}

/// 在“当前可见 tabs”里与相邻可见项交换（`dir=-1` 上移、`+1` 下移）。
/// 重写 state 时保留隐藏 token（disabled 等）的原位置；边界/隐藏/未知 token → Err。
fn move_tab_locked(r: &mut Runtime, token: &str, dir: i32) -> Result<(), String> {
    if dir != -1 && dir != 1 {
        return Err(format!("invalid tab move direction {dir} (expected -1=up / +1=down)"));
    }
    let entries = tab_entries_locked(r);
    let Some(pos) = entries.iter().position(|e| e.token == token) else {
        return Err(format!("tab not movable (unknown or hidden): {token}"));
    };
    let target = pos as i32 + dir;
    if target < 0 || target as usize >= entries.len() {
        return Err(if dir < 0 { "already first tab".to_string() } else { "already last tab".to_string() });
    }
    let other = entries[target as usize].token.clone();
    let mut order = normalize_tab_order(r);
    let (Some(a), Some(b)) = (
        order.iter().position(|t| t == token),
        order.iter().position(|t| t == &other),
    ) else {
        return Err(format!("tab order internal error: {token} / {other}"));
    };
    order.swap(a, b);
    r.tab_order = order;
    r.write_persist()
}

/// v0.22.0：插件中心「上移/下移」。
///
/// - 只在**当前可见 tabs**（4 内置 + 已启用 slot 插件）中相邻交换；
/// - `dir = -1` 上移、`dir = +1` 下移；其它值 / 首项上移 / 末项下移 / token 不可见 → `Err`；
/// - 交换后写回 `state.json` 的 `tabOrder`；隐藏 token（disabled 等）保持原索引位置。
pub fn move_tab(token: &str, dir: i32) -> Result<(), String> {
    let mut r = lock_rt();
    let res = move_tab_locked(&mut r, token, dir);
    drop(r);
    if res.is_ok() {
        crate::logline!("plugin tab move token='{}' dir={} ok", token, dir);
        crate::settings_ui::request_content_refresh();
    }
    res
}

static RUNTIME: OnceLock<Mutex<Runtime>> = OnceLock::new();

fn rt() -> &'static Mutex<Runtime> {
    RUNTIME.get_or_init(|| Mutex::new(Runtime::new()))
}

fn lock_rt() -> std::sync::MutexGuard<'static, Runtime> {
    rt().lock().unwrap_or_else(|e| e.into_inner())
}

/// 启动时调用一次：扫描插件目录、启动所有启用插件。
pub fn init() {
    let mut r = lock_rt();
    let _ = fs::create_dir_all(&r.root);
    r.rescan();
    // v0.22.0：把 `tabOrder` 规范化为全量（补齐内置 token / 手动放入的新 slot 插件 append；旧文件首次写回）。
    if let Err(e) = r.write_persist() {
        crate::logline!("plugin state init write failed err={}", chars_take(&e, 120));
    }
    let ids: Vec<String> = r.installed.iter().map(|p| p.manifest.id.clone()).collect();
    for id in &ids {
        if r.disabled.contains(id) {
            continue;
        }
        if let Err(e) = r.spawn_one(id) {
            crate::logline!("plugin start failed id={} err={}", id, chars_take(&e, 160));
            r.errors.insert(id.clone(), e);
        }
    }
    crate::logline!(
        "plugin init root='{}' installed={} running={} disabled={}",
        r.root.display(),
        r.installed.len(),
        r.running.len(),
        r.disabled.len()
    );
    // 设置窗可能已先打开（--open-settings）：启动后刷新插件中心行（运行中/已就绪）。
    drop(r);
    crate::settings_ui::request_content_refresh();
}

/// 主循环每次 tick 调用：收插件事件、发 tick；返回要进消息列表的通知。
pub fn pump() -> Vec<NotifyEvent> {
    let mut r = lock_rt();
    let mut out: Vec<NotifyEvent> = Vec::new();
    let mut refresh = false;
    loop {
        match r.rx.try_recv() {
              Ok(Output::Notify { plugin_id, app, title, body, url, silent }) => {
                  let name = r
                      .installed
                      .iter()
                      .find(|p| p.manifest.id == plugin_id)
                      .map(|p| p.manifest.name.clone())
                      .unwrap_or_else(|| plugin_id.clone());
                  // v0.26.0：旧版内置示例 clipboard-stats（≤1.2.0）自动归为剪贴板增强：它的 notify
                  // 只是「统计结果」的重复播报，合并后已在剪贴板页内联显示 → 不再弹出/入消息页。
                  if r.installed.iter().any(|p| {
                      p.manifest.id == plugin_id && p.manifest.enhances_legacy && p.manifest.enhances.is_some()
                  }) {
                      crate::logline!(
                          "plugin[{}] notify suppressed (legacy clipboard enhancement shown inline) title='{}'",
                          plugin_id,
                          chars_take(&title, 40)
                      );
                      continue;
                  }
                  let allowed = r
                    .installed
                    .iter()
                    .find(|p| p.manifest.id == plugin_id)
                    .map(|p| p.manifest.permissions.iter().any(|x| x == "notify"))
                    .unwrap_or(false);
                if !allowed {
                    crate::logline!("plugin[{}] notify ignored: manifest lacks permission 'notify'", plugin_id);
                    continue;
                }
                let app_name = app.unwrap_or_else(|| name.clone());
                out.push(NotifyEvent {
                    plugin_id,
                    app: crate::push::sanitize_text(&app_name, 30),
                    title: crate::push::sanitize_text(&title, 80),
                    body: crate::push::sanitize_text(&body, 400),
                    url,
                    silent,
                });
                refresh = true;
            }
            Ok(Output::Status { plugin_id, text }) => {
                if let Some(run) = r.running.get_mut(&plugin_id) {
                    run.status = if text.is_empty() { None } else { Some(text.clone()) };
                }
                crate::logline!("plugin status id={} text='{}'", plugin_id, chars_take(&text, 60));
                refresh = true;
            }
                Ok(Output::View { plugin_id, title, rows, components, tiles }) => {
                  if !r.installed.iter().any(|p| p.manifest.id == plugin_id) {
                      crate::logline!(
                          "plugin view ignored id='{}' (not installed)",
                          chars_take(&plugin_id, 40)
                      );
                      continue;
                  }
                  let valid: HashSet<String> = r
                      .installed
                      .iter()
                      .find(|p| p.manifest.id == plugin_id)
                      .map(|p| p.manifest.commands.iter().map(|c| c.id.clone()).collect())
                      .unwrap_or_default();
                    let page = sanitize_page(&plugin_id, title.clone(), rows, tiles, components, &valid);
                    let count = page.rows.len();
                    let ntiles = page.tiles.len();
                    let ncomp = page.components.len();
                  r.pages.insert(plugin_id.clone(), page);
                  if let Err(e) = r.save_views() {
                      crate::logline!(
                          "plugin[{}] views save failed err='{}'",
                          chars_take(&plugin_id, 40),
                          chars_take(&e, 120)
                      );
                  }
                    crate::logline!(
                        "plugin view id={} title='{}' rows={} components={} custom=1{}",
                        plugin_id,
                        chars_take(&title, 40),
                        count,
                        ncomp,
                        if ntiles > 0 { format!(" tiles={}", ntiles) } else { String::new() }
                    );
                  refresh = true;
              }
            Ok(Output::Log { plugin_id, text }) => {
                crate::logline!("plugin[{}] {}", plugin_id, chars_take(&text, 240));
            }
            Ok(Output::Exited { plugin_id }) => {
                r.running.remove(&plugin_id);
                r.last_exit.insert(plugin_id.clone());
                crate::logline!("plugin exited id={}", plugin_id);
                refresh = true;
            }
            Err(_) => break,
        }
    }
    r.tick_loop();
    if refresh {
        crate::settings_ui::request_content_refresh();
    }
    out
}

/// 重新扫描：手动放进目录的插件会被发现并启动；删掉的插件停止。
pub fn refresh() -> (usize, String) {
    let mut r = lock_rt();
    let (installed, errs) = scan_installed(&r.root);
    // v0.22.0：state 的三个字段一起重读（disabled / tabOrder / iconAdapt），避免只读 disabled 丢顺序。
    let st = read_state(&r.root);
    r.disabled = st.disabled;
    r.tab_order = st.tab_order;
    r.icon_adapt = st.icon_adapt;
    let new_ids: HashSet<String> = installed.iter().map(|p| p.manifest.id.clone()).collect();
    let removed: Vec<String> = r.running.keys().filter(|id| !new_ids.contains(*id)).cloned().collect();
    for id in removed {
        r.stop_one(&id, "rescanned-removed");
    }
    r.installed = installed;
      {
          let ids: HashSet<String> = r.installed.iter().map(|p| p.manifest.id.clone()).collect();
          r.pages.retain(|id, _| ids.contains(id));
      }
      // v0.25.0：重扫后恢复各插件最后一次 view（views.json）。
      r.load_views();
    // 手动放进目录的启用 slot 插件 → 缺 token 的按扫描序 append 末尾；同时把旧 state 补全为全量。
    if let Err(e) = r.write_persist() {
        crate::logline!("plugin state rescan write failed err={}", chars_take(&e, 120));
    }
    let ids: Vec<String> = r.installed.iter().map(|p| p.manifest.id.clone()).collect();
    let mut started = 0;
    for id in &ids {
        if r.disabled.contains(id) || r.running.contains_key(id) {
            continue;
        }
        match r.spawn_one(id) {
            Ok(()) => started += 1,
            Err(e) => {
                crate::logline!("plugin start failed id={} err={}", id, chars_take(&e, 160));
                r.errors.insert(id.clone(), e);
            }
        }
    }
    let msg = if errs.is_empty() { String::new() } else { errs.join("; ") };
    crate::logline!(
        "plugin rescan installed={} started={} errors={} root='{}'",
        r.installed.len(),
        started,
        errs.len(),
        r.root.display()
    );
    let n = r.installed.len();
    drop(r);
    crate::settings_ui::request_content_refresh();
    (n, msg)
}

/// 开关插件：持久化 disabled 列表；启用=启动进程，停用=停止进程。
pub fn set_enabled(id: &str, on: bool) -> Result<(), String> {
    let mut r = lock_rt();
    if !r.installed.iter().any(|p| p.manifest.id == id) {
        return Err(format!("plugin not found: {id}"));
    }
    if on {
        r.disabled.remove(id);
    } else {
        r.disabled.insert(id.to_string());
    }
    // v0.22.0：写完整 state。启用 slot 插件时 normalize 会把缺的 `plugin:<id>` append 到末尾；
    // 停用不移除 token → 保留位置，重新启用回原位。
    let res = r.write_persist();
    if on {
        if let Err(e) = r.spawn_one(id) {
            r.errors.insert(id.to_string(), e.clone());
            let _ = res;
            return Err(e);
        }
      } else {
          // v0.25.0：禁用时清除该插件的 view 缓存（重新启用后先显示自动页，等插件再发 view）。
          r.pages.remove(id);
          if let Err(e) = r.save_views() {
              crate::logline!("plugin views save (disable) failed err='{}'", chars_take(&e, 120));
          }
          r.stop_one(id, "disabled");
      }
    res?;
    crate::logline!("plugin enabled id={} on={}", id, on as i32);
    drop(r);
    crate::settings_ui::request_content_refresh();
    Ok(())
}

/// 向运行中的插件发送命令；未启用/未运行返回错误。
pub fn run_command(plugin_id: &str, cmd_id: &str) -> Result<(), String> {
    let mut r = lock_rt();
    let Some(inst) = r.installed.iter().find(|p| p.manifest.id == plugin_id) else {
        return Err(format!("plugin not found: {plugin_id}"));
    };
    if !inst.manifest.commands.iter().any(|c| c.id == cmd_id) {
        return Err(format!("command not found: {plugin_id}/{cmd_id}"));
    }
    if r.disabled.contains(plugin_id) {
        return Err("plugin disabled".into());
    }
    if !r.running.contains_key(plugin_id) {
        r.spawn_one(plugin_id)?;
    }
      // v0.25.0：command 始终带上当前输入框值（旧插件忽略未知字段；新插件从 values 读取）。
      let mut values: Vec<(String, String)> = Vec::new();
      if let Some(page) = r.pages.get(plugin_id) {
          for c in &page.components {
              if let ViewComponent::Input { id, value, .. } = c {
                  values.push((id.clone(), value.clone()));
              }
          }
      }
      let vbody = values
          .iter()
          .map(|(k, v)| format!("{}:{}", q(k), q(v)))
          .collect::<Vec<_>>()
          .join(",");
      let line = format!("{{\"type\":\"command\",\"id\":{},\"values\":{{{}}}}}\n", q(cmd_id), vbody);
      let Some(run) = r.running.get_mut(plugin_id) else {
          return Err("plugin not running".into());
      };
      let Some(si) = run.stdin.as_mut() else {
          return Err("plugin stdin closed".into());
      };
    si.write_all(line.as_bytes()).and_then(|_| si.flush()).map_err(|e| format!("send command: {e}"))?;
      crate::logline!("plugin command sent id={} cmd={}", plugin_id, cmd_id);
      Ok(())
  }

#[cfg(test)]
mod rich_tests {
    use super::*;
    use std::sync::mpsc;

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("mland-rich-{}-{}-{}", name, std::process::id(), mono_ms()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn view_components_parse_limits_and_sanitize_commands() {
        let (tx, rx) = mpsc::channel::<Output>();
        let line = r#"{"type":"view","title":"富组件","rows":[{"title":"旧行","command":"refresh"}],"components":[{"type":"button","id":"refresh","label":"刷新","command":"refresh","style":"primary"},{"type":"button","id":"bad","label":"未声明","command":"nope"},{"type":"input","id":"note","label":"备注","value":"你好","placeholder":"写点什么","maxLength":10,"command":"apply"},{"type":"chart","id":"week","title":"近七天","kind":"line","unit":"次","labels":["一","二","三"],"values":[1,2.5,3]},{"type":"link","id":"docs","label":"打开","url":"https://example.com/doc"},{"type":"link","id":"badlink","label":"坏链接","url":"javascript:alert(1)"},{"type":"button","id":"refresh","label":"重复id","command":"refresh"}]}"#;
        forward_stdout_line(&tx, "p1", "Plugin One", line);
        let Output::View { title, rows, components, .. } = rx.recv().unwrap() else { panic!("expected view") };
        assert_eq!(title, "富组件");
        assert_eq!(rows.len(), 1);
        // 重复 id / javascript: 链接被丢弃 → 5 个组件
        assert_eq!(components.len(), 5);
        match &components[0] {
            ViewComponent::Button { id, label, command, primary, disabled, .. } => {
                assert_eq!(id, "refresh");
                assert_eq!(label, "刷新");
                assert_eq!(command.as_deref(), Some("refresh"));
                assert!(*primary);
                assert!(!*disabled);
            }
            other => panic!("unexpected: {other:?}"),
        }
        match &components[2] {
            ViewComponent::Input { label, value, placeholder, max_len, command, .. } => {
                assert_eq!(label, "备注");
                assert_eq!(value, "你好");
                assert_eq!(placeholder, "写点什么");
                assert_eq!(*max_len, 10);
                assert_eq!(command.as_deref(), Some("apply"));
            }
            other => panic!("unexpected: {other:?}"),
        }
        match &components[3] {
            ViewComponent::Chart { title, data, .. } => {
                assert_eq!(title, "近七天");
                assert_eq!(data.kind, ChartKind::Line);
                assert_eq!(data.unit, "次");
                assert_eq!(data.labels, vec!["一", "二", "三"]);
                assert_eq!(data.values, vec![1.0, 2.5, 3.0]);
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert!(matches!(&components[4], ViewComponent::Link { url, .. } if url == "https://example.com/doc"));
        // 未声明 command：button 禁用、input 的 command 清空；合法 refresh 保留。
        let valid: HashSet<String> = ["refresh", "apply"].iter().map(|s| s.to_string()).collect();
          let page = sanitize_page("p1", title, rows, vec![], components, &valid);
        assert_eq!(page.components.len(), 5);
        assert_eq!(page.rows[0].command.as_deref(), Some("refresh"));
        match &page.components[1] {
            ViewComponent::Button { command, disabled, .. } => {
                assert!(command.is_none());
                assert!(*disabled);
            }
            other => panic!("unexpected: {other:?}"),
        }
        assert!(page.components[0].is_clickable(), "合法按钮可点");
        assert!(!page.components[1].is_clickable(), "禁用按钮不可点");
        assert!(page.components[2].is_clickable(), "输入框可点");
        assert!(!page.components[3].is_clickable(), "图表只读");
        assert!(page.components[4].is_clickable(), "链接可点");
    }

    #[test]
    fn views_json_roundtrip_keeps_components_rows_and_input_values() {
        let root = tmp("views");
          let page = SlotPage {
              title: "富组件页".into(),
              tiles: vec![],
              rows: vec![SlotRow {
                app: "旧".into(),
                title: "旧式行".into(),
                  detail: "仍兼容".into(),
                  command: Some("refresh".into()),
                  badge: "运行".into(),
                  kind: String::new(),
                  charging: false,
            }],
            components: vec![
                ViewComponent::Button {
                    id: "refresh".into(),
                    label: "刷新".into(),
                    title: "数据".into(),
                    detail: "重新生成".into(),
                    command: Some("refresh".into()),
                    primary: true,
                    disabled: false,
                },
                ViewComponent::Input {
                    id: "note".into(),
                    label: "备注".into(),
                    value: "已保存的输入".into(),
                    placeholder: "写点什么".into(),
                    max_len: 40,
                    command: Some("apply".into()),
                },
                ViewComponent::Chart {
                    id: "week".into(),
                    title: "近七天".into(),
                    data: ChartData {
                        kind: ChartKind::Bar,
                        labels: vec!["一".into(), "二".into(), "三".into()],
                        values: vec![1.0, 2.5, 3.0],
                        unit: "次".into(),
                    },
                },
                ViewComponent::Link {
                    id: "docs".into(),
                    label: "打开文档".into(),
                    title: "API".into(),
                    detail: "外部浏览器".into(),
                    url: "https://example.com/doc".into(),
                },
            ],
        };
        let mut pages = HashMap::new();
        pages.insert("rich-demo".to_string(), page.clone());
        write_views(&root, &pages).unwrap();
        let text = fs::read_to_string(views_path(&root)).unwrap();
        assert!(text.contains("\"components\""), "views.json 必须保存 components");
        assert!(text.contains("已保存的输入"), "输入框值必须持久化");
        let got = read_views(&root);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, "rich-demo");
        assert_eq!(got[0].1, page, "写入→读回应保持 title/rows/components 值一致");
        let valid: HashSet<String> = ["refresh", "apply"].iter().map(|s| s.to_string()).collect();
          let p = sanitize_page("rich-demo", got[0].1.title.clone(), got[0].1.rows.clone(), got[0].1.tiles.clone(), got[0].1.components.clone(), &valid);
        assert!(p.components[0].is_clickable());
        assert!(p.rows[0].command.is_some());
      let _ = fs::remove_dir_all(&root);
  }
  
      /// v0.26.12（待发布）：`tiles[].charging` 解析、缺省 false、views.json 仅 true 才写；
      /// 旧插件/旧视图不写键 → 默认白（一般），完全兼容。
      #[test]
      fn tile_charging_parsed_and_persisted() {
          let (tx, rx) = mpsc::channel::<Output>();
          let line = r#"{"type":"view","title":"设备","tiles":[{"title":"充电中","charging":true},{"title":"使用中","charging":false},{"title":"缺省"},{"title":"字符串不算","charging":"true"}]}"#;
          forward_stdout_line(&tx, "p1", "P", line);
          let Output::View { title, rows, components, tiles, .. } = rx.recv().unwrap() else {
              panic!("expected view");
          };
          let valid: HashSet<String> = HashSet::new();
          let page = sanitize_page("p1", title, rows, tiles, components, &valid);
          assert_eq!(page.tiles.iter().map(|t| t.charging).collect::<Vec<_>>(), vec![true, false, false, false]);
          let root = std::env::temp_dir().join(format!("mland-charging-{}-{}", std::process::id(), mono_ms()));
          let _ = fs::remove_dir_all(&root);
          let mut pages = HashMap::new();
          pages.insert("p1".to_string(), page.clone());
          write_views(&root, &pages).unwrap();
          let text = fs::read_to_string(views_path(&root)).unwrap();
          assert!(text.contains("\"charging\":true"));
          assert_eq!(text.matches("\"charging\":true").count(), 1, "仅 true 才写，false/缺省不写");
          let got = read_views(&root);
          assert_eq!(got.len(), 1);
          assert_eq!(got[0].1, page, "charging 写入→读回一致");
          let _ = fs::remove_dir_all(&root);
      }
}

#[cfg(test)]
mod tiles_tests {
    use super::*;
    use std::collections::{HashMap, HashSet};
    use std::sync::mpsc;

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "mland-tiles-{}-{}-{}",
            name,
            std::process::id(),
            mono_ms()
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("p.ps1"), "x").unwrap();
        p
    }

    fn tile(app: &str, title: &str, cmd: Option<&str>) -> SlotRow {
        SlotRow {
            app: app.into(),
            title: title.into(),
              detail: "紧凑详情".into(),
              command: cmd.map(|s| s.to_string()),
              badge: "42%".into(),
              kind: String::new(),
              charging: false,
        }
    }

    /// v0.26.4：`view.tiles` 解析/白名单/上限；SlotView 块顺序 = 卡片行 → 富组件 → 文本行；
    /// 卡片行的可点判定（任一卡有合法 command 即可点；全只读行不可点）。
    #[test]
    fn view_tiles_parse_sanitize_and_block_order() {
        let (tx, rx) = mpsc::channel::<Output>();
        let line = r#"{"type":"view","title":"外设电量","tiles":[{"app":"USB","title":"G703","detail":"已充满","badge":"约100%","command":"refresh"},{"app":"蓝牙","title":"手机","detail":"未知","badge":"未知","command":"nope"},{"app":"2.4G","title":"G517","detail":"使用中","badge":"42%","command":"refresh"}],"rows":[{"app":"操作","title":"刷新电量","command":"refresh","badge":"刷新"}]}"#;
        forward_stdout_line(&tx, "device-battery", "外设电量", line);
        let Output::View { title, rows, components, tiles, .. } = rx.recv().unwrap() else {
            panic!("expected view");
        };
        assert_eq!(title, "外设电量");
        assert_eq!(tiles.len(), 3);
        assert_eq!(rows.len(), 1);
        assert!(components.is_empty());
        let valid: HashSet<String> = ["refresh"].iter().map(|s| s.to_string()).collect();
        let page = sanitize_page("device-battery", title, rows, tiles, components, &valid);
        assert_eq!(page.rows.len(), 1, "rows 只保留操作行");
        assert!(page.tiles.iter().all(|t| t.title != "G703" || t.command.as_deref() == Some("refresh")));
        assert_eq!(page.tiles[0].badge, "约100%", "合法 command 保留 badge");
        assert_eq!(page.tiles[1].command, None, "未声明 command → 只读");
        assert_eq!(page.tiles[1].badge, "", "只读卡片 badge 清空");
        assert_eq!(page.tiles[2].command.as_deref(), Some("refresh"));

        let d = tmp("order");
        let m = parse_manifest(
            r#"{"id":"device-battery","name":"外设电量","version":"1.1.0","entry":"p.ps1","runtime":"powershell","slot":true}"#,
            Some(&d),
        )
        .unwrap();
        let v = compose_slot_view(&m, "running", "", Some(&page), Lang::Zh);
        assert_eq!(v.tile_row_count(), 2, "3 张卡 → 2 行（2+1）");
        assert_eq!(v.block_count(), 3, "2 卡片行 + 0 富组件 + 1 文本行");
        assert!(v.block_clickable(0), "第 1 行：两张都有 command");
        assert!(v.block_clickable(1), "第 2 行：G517 可点");
        assert!(v.block_clickable(2), "第 3 块 = 操作行（刷新）");
        // 全只读卡片行不可点；只读行也不可点。
        let ro = vec![tile("USB", "A", None), tile("USB", "B", None)];
        let ro_page = sanitize_page("p", "t".into(), vec![], ro, vec![], &valid);
        let ro_v = compose_slot_view(&m, "running", "", Some(&ro_page), Lang::Zh);
        assert_eq!(ro_v.block_count(), 1);
        assert!(!ro_v.block_clickable(0));
        // 上限：9 张 → 只保留 8 张（4 行）。
        let many = format!(
            "{{\"tiles\":[{}]}}",
            (0..9).map(|i| format!("{{\"title\":\"设备{}\"}}", i)).collect::<Vec<_>>().join(",")
        );
        let j = parse_json_text(&many).unwrap();
        assert_eq!(parse_view_tiles(&j).len(), crate::media_card::K_MAX_VIEW_TILES);
        let _ = fs::remove_dir_all(&d);
    }

    /// v0.26.4：views.json 写入→读回保留 tiles；`tiles` 为空时不写该键（旧文件字节兼容）；
    /// 增强插件（enhances）强制忽略 tiles，不影响剪贴板内嵌块下标。
    #[test]
    fn tiles_json_roundtrip_and_enhancement_ignores_tiles() {
        let root = tmp("json");
        let page = SlotPage {
            title: "外设电量".into(),
            rows: vec![tile("操作", "刷新电量", Some("refresh"))],
            tiles: vec![
                tile("USB", "G703 LIGHTSPEED", Some("refresh")),
                tile("蓝牙", "大满哥のHUAWEI Mate 90 RS", Some("refresh")),
            ],
            components: vec![],
        };
        let mut pages = HashMap::new();
        pages.insert("device-battery".to_string(), page.clone());
        write_views(&root, &pages).unwrap();
        let text = fs::read_to_string(views_path(&root)).unwrap();
        assert!(text.contains("\"tiles\":["), "views.json 必须保存 tiles");
        let got = read_views(&root);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].0, "device-battery");
        assert_eq!(got[0].1, page, "tiles/rows/title 读回一致");

        // 无 tiles 的旧页面：序列化不含 "tiles" 键（旧 views.json 字节保持兼容）。
        let legacy = SlotPage {
            title: "旧页".into(),
            rows: vec![tile("操作", "刷新", Some("refresh"))],
            tiles: vec![],
            components: vec![],
        };
        let mut old_pages = HashMap::new();
        old_pages.insert("old".to_string(), legacy.clone());
        let old_root = tmp("json-old");
        write_views(&old_root, &old_pages).unwrap();
        let old_text = fs::read_to_string(views_path(&old_root)).unwrap();
        assert!(!old_text.contains("\"tiles\""), "空 tiles 不写键");
        assert_eq!(read_views(&old_root)[0].1, legacy);

        // 增强插件：即使 view 带 tiles 也忽略（block_count 只含 components/rows）。
        let enh = parse_manifest(
            r#"{"id":"demo-enh","name":"增强","version":"1.0.0","entry":"p.ps1","runtime":"powershell","enhances":"clipboard"}"#,
            Some(&root),
        )
        .unwrap();
        let v = compose_slot_view(&enh, "running", "", Some(&page), Lang::Zh);
        assert!(v.tiles.is_empty(), "增强插件强制忽略 tiles");
        assert_eq!(v.tile_row_count(), 0);
        assert_eq!(v.block_count(), page.components.len() + page.rows.len());
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&old_root);
    }
}

#[cfg(test)]
mod role_tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("mland-role-{}-{}-{}", name, std::process::id(), mono_ms()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("p.ps1"), "x").unwrap();
        p
    }

    fn manifest(id: &str, version: &str, extra: &str) -> String {
        format!(
            "{{\"id\":\"{}\",\"name\":\"T\",\"version\":\"{}\",\"entry\":\"p.ps1\",\"runtime\":\"powershell\"{}}}",
            id, version, extra
        )
    }

    #[test]
    fn plugin_role_explicit_enhancement_vs_standalone() {
        let d = tmp("role");
        // 显式 enhances → 增强，slot=false；slotIcon 不再读取（无 tab 图标）。
        let m = parse_manifest(&manifest("demo-enh", "1.0.0", ",\"enhances\":\"clipboard\",\"slotIcon\":\"icon.png\""), Some(&d)).unwrap();
        assert_eq!(m.enhances.as_deref(), Some("clipboard"));
        assert!(!m.slot, "增强插件不得占独立 tab");
        assert!(!m.enhances_legacy);
        assert!(m.slot_icon.is_none(), "增强插件不读取 slotIcon");
        // 独立 slot 插件：无 enhances → slot=true 仍是独立 tab。
        let m = parse_manifest(&manifest("demo-tab", "1.0.0", ",\"slot\":true,\"slotIcon\":\"icon.png\""), Some(&d)).unwrap();
        assert_eq!(m.enhances, None);
        assert!(m.slot);
        assert!(!m.enhances_legacy);
        assert_eq!(m.slot_icon.as_deref(), Some("icon.png"));
        // 后台/命令插件：既不 slot 也不 enhances。
        let m = parse_manifest(&manifest("demo-bg", "1.0.0", ""), Some(&d)).unwrap();
        assert_eq!(m.enhances, None);
        assert!(!m.slot);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn legacy_clipboard_stats_is_mapped_but_new_versions_are_not() {
        let d = tmp("legacy");
        for v in ["1.0.0", "1.1.0", "1.2.0", "1.2.9"] {
            let m = parse_manifest(&manifest("clipboard-stats", v, ",\"slot\":true,\"slotIcon\":\"icon.png\""), Some(&d)).unwrap();
            assert_eq!(m.enhances.as_deref(), Some("clipboard"), "v{v} 旧清单兼容映射");
            assert!(m.enhances_legacy, "v{v} 标记 legacy");
            assert!(!m.slot);
            assert!(m.slot_icon.is_none());
        }
        // 1.3.0 起必须显式 enhances；旧的 slot:true 不再被当作增强（按独立 tab 处理，避免误判新版本）。
        let m = parse_manifest(&manifest("clipboard-stats", "1.3.0", ",\"slot\":true"), Some(&d)).unwrap();
        assert_eq!(m.enhances, None);
        assert!(m.slot);
        assert!(!m.enhances_legacy);
        // 别的 id 即使 slot:true 也不会被模糊匹配成增强。
        let m = parse_manifest(&manifest("my-clipboard-stats", "1.2.0", ",\"slot\":true"), Some(&d)).unwrap();
        assert_eq!(m.enhances, None);
        assert!(m.slot);
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn enhances_conflicts_and_invalid_targets_are_rejected() {
        let d = tmp("bad-role");
        let conflict = parse_manifest(&manifest("demo", "1.0.0", ",\"enhances\":\"clipboard\",\"slot\":true"), Some(&d)).unwrap_err();
        assert!(conflict.contains("conflicts with \"slot\": true"), "{conflict}");
        let unsupported = parse_manifest(&manifest("demo", "1.0.0", ",\"enhances\":\"todo\""), Some(&d)).unwrap_err();
        assert!(unsupported.contains("unsupported \"enhances\" target"), "{unsupported}");
        let non_str = parse_manifest(&manifest("demo", "1.0.0", ",\"enhances\":3"), Some(&d)).unwrap_err();
        assert!(non_str.contains("invalid \"enhances\""), "{non_str}");
        let empty = parse_manifest(&manifest("demo", "1.0.0", ",\"enhances\":\"  \""), Some(&d)).unwrap_err();
        assert!(empty.contains("invalid \"enhances\""), "{empty}");
        let _ = fs::remove_dir_all(&d);
    }
}

  /// v0.25.0：更新某插件 input 组件的当前值（点击输入行 → 宿主输入窗确认后调用）；
  /// 保存到 views.json，并返回该输入组件的提交 command（若有；由 main 随后 run_command 触发）。
  pub fn set_input_value(plugin_id: &str, comp_id: &str, value: &str) -> Result<Option<String>, String> {
      let mut r = lock_rt();
      let Some(page) = r.pages.get(plugin_id) else {
          return Err("plugin view not found".into());
      };
      let mut found: Option<(String, Option<String>)> = None;
      for c in &page.components {
          if let ViewComponent::Input { id, max_len, command, .. } = c {
              if id == comp_id {
                  found = Some((chars_take(value.trim(), *max_len), command.clone()));
                  break;
              }
          }
      }
      let Some((new_value, cmd)) = found else {
          return Err(format!("input not found: {plugin_id}/{comp_id}"));
      };
      if let Some(page) = r.pages.get_mut(plugin_id) {
          for c in page.components.iter_mut() {
              if let ViewComponent::Input { id, value: cur, .. } = c {
                  if id == comp_id {
                      *cur = new_value.clone();
                  }
              }
          }
      }
      r.save_views()?;
      crate::logline!(
          "plugin input set id={} field={} len={} command={}",
          plugin_id,
          chars_take(comp_id, 32),
          new_value.chars().count(),
          cmd.as_deref().map(|c| chars_take(c, 40)).unwrap_or_else(|| "-".into())
      );
      Ok(cmd)
  }

/// 停止所有插件并清理（退出时调用；幂等）。
pub fn shutdown_all() {
    let mut r = lock_rt();
    let ids: Vec<String> = r.running.keys().cloned().collect();
    for id in ids {
        r.stop_one(&id, "shutdown");
    }
    crate::logline!("plugin shutdown done running={}", r.running.len());
}

/// v0.21.0：插件运行状态（插件中心与功能区视图共用）。
fn runtime_status(r: &Runtime, id: &str) -> (&'static str, String) {
    if r.disabled.contains(id) {
        ("disabled", String::new())
    } else if let Some(run) = r.running.get(id) {
        ("running", run.status.clone().unwrap_or_default())
    } else if let Some(e) = r.errors.get(id) {
        ("failed", chars_take(e, 50))
    } else if r.last_exit.contains(id) {
        ("exited", String::new())
    } else {
        ("stopped", String::new())
    }
}

/// v0.21.0：由 manifest + 状态 +（可选）自定义页组合出功能区插件页视图（纯函数，单测覆盖）。
pub fn compose_slot_view(
    m: &Manifest,
    status: &'static str,
    status_extra: &str,
    page: Option<&SlotPage>,
    lang: Lang,
) -> SlotView {
    if let Some(page) = page {
        let title = if page.title.trim().is_empty() { m.name.clone() } else { page.title.clone() };
          return SlotView {
              id: m.id.clone(),
              title,
              rows: page.rows.clone(),
              components: page.components.clone(),
              // v0.26.4：tiles 仅独立功能区页使用；增强插件（剪贴板内嵌）忽略，避免破坏内嵌块下标。
              tiles: if m.enhances.is_none() { page.tiles.clone() } else { Vec::new() },
              custom: true,
          };
    }
    let mut rows: Vec<SlotRow> = Vec::new();
    let state_text = match status {
        "running" => ui(lang, UiText::StatusRunning),
        "disabled" => ui(lang, UiText::StatusDisabled),
        "failed" => ui(lang, UiText::StatusFailed),
        "exited" => ui(lang, UiText::StatusExited),
        _ => ui(lang, UiText::StatusUnknown),
    };
    let mut meta: Vec<String> = Vec::new();
    if !m.version.is_empty() {
        meta.push(format!("v{}", m.version));
    }
    if !m.author.is_empty() {
        meta.push(m.author.clone());
    }
    let extra = status_extra.trim();
    rows.push(SlotRow {
        app: chars_take(&meta.join(" · "), 28),
        title: if extra.is_empty() { state_text.to_string() } else { extra.to_string() },
          detail: m.description.clone(),
          command: None,
          badge: String::new(),
          kind: String::new(),
          charging: false,
    });
    let run_label = ui(lang, UiText::SlotRun).to_string();
    let cmd_label = ui(lang, UiText::SlotCommand).to_string();
    for c in &m.commands {
        rows.push(SlotRow {
            app: cmd_label.clone(),
            title: c.name.clone(),
              detail: c.desc.clone(),
              command: Some(c.id.clone()),
              badge: run_label.clone(),
              kind: String::new(),
              charging: false,
        });
    }
      SlotView {
          id: m.id.clone(),
              title: m.name.clone(),
              rows,
              components: Vec::new(),
              tiles: Vec::new(),
              custom: false,
      }
}

/// 指定已启用 slot 插件的原生页视图（纯内部：调用方持锁）。
fn slot_view_locked(r: &Runtime, id: &str, lang: Lang) -> Option<SlotView> {
    if r.disabled.contains(id) {
        return None;
    }
    let p = r.installed.iter().find(|p| p.manifest.id == id && p.manifest.slot)?;
    let (status, extra) = runtime_status(r, id);
    Some(compose_slot_view(&p.manifest, status, &extra, r.pages.get(id), lang))
}

/// 全部已启用 slot 插件的视图（纯内部：调用方持锁）。
fn slot_views_locked(r: &Runtime, lang: Lang) -> Vec<SlotView> {
    let mut out = Vec::new();
    for t in tab_entries_locked(r) {
        let Some(id) = t.plugin_id else { continue };
        if let Some(v) = slot_view_locked(r, &id, lang) {
            out.push(v);
        }
    }
    out
}

/// v0.22.0：**所有**已启用且 `slot:true` 的插件视图（含因宽度/上限被隐藏的），按 `ordered_tabs` 插件顺序。
/// 不重新扫描磁盘（用 init/refresh/installed_views 的缓存）；每帧比较结果可感知 view/status/开关/排序变化。
pub fn slot_plugins() -> Vec<SlotView> {
    let r = lock_rt();
    slot_views_locked(&r, crate::i18n::lang())
}

/// v0.22.0：指定已启用 slot 插件的视图；未安装 / 非 slot / 已停用 → None（含因宽度被隐藏的）。
#[allow(dead_code)]
pub fn slot_view(id: &str) -> Option<SlotView> {
    let r = lock_rt();
    slot_view_locked(&r, id, crate::i18n::lang())
}

/// v0.21.0 兼容：当前功能区第一个已启用 slot 插件（= `slot_plugins().into_iter().next()`）。
#[allow(dead_code)]
  pub fn slot_plugin() -> Option<SlotView> {
      slot_plugins().into_iter().next()
  }

  /// v0.26.0：指定内置页（当前仅 `clipboard`）的**增强插件**视图，按安装扫描顺序。
  /// 不占功能区 tab；已禁用/无 `enhances` → 不返回。页面来自 `views.json` 缓存或插件 `view`
  /// （未发过 view 时回退自动页：状态行 + 命令）。
  pub fn enhancement_views(target: &str) -> Vec<SlotView> {
      let r = lock_rt();
      let lang = crate::i18n::lang();
      let mut out = Vec::new();
      for p in &r.installed {
          if p.manifest.enhances.as_deref() != Some(target) || r.disabled.contains(&p.manifest.id) {
              continue;
          }
          let (status, extra) = runtime_status(&r, &p.manifest.id);
          out.push(compose_slot_view(
              &p.manifest,
              status,
              &extra,
              r.pages.get(&p.manifest.id),
              lang,
          ));
      }
      out
  }

  /// v0.26.0：切到增强目标内置页（或再次点击该页）时，给该目标的增强插件发 `activate`
  /// （插件可刷新 view/status）。旧版内置示例 clipboard-stats ≤1.2.0 的 activate 会发通知；
  /// 该通知在 pump 中按 `enhances_legacy` 抑制（统计结果已在剪贴板页内联显示），view 照常刷新。
  pub fn activate_enhancements(target: &str) -> usize {
      let ids: Vec<String> = {
          let r = lock_rt();
          r.installed
              .iter()
              .filter(|p| {
                  p.manifest.enhances.as_deref() == Some(target)
                      && !r.disabled.contains(&p.manifest.id)
              })
              .map(|p| p.manifest.id.clone())
              .collect()
      };
      let mut n = 0usize;
      for id in ids {
          match activate_slot(&id) {
              Ok(()) => {
                  n += 1;
                  crate::logline!("plugin enhancement activated id={} target={}", id, target);
              }
              Err(e) => crate::logline!(
                  "plugin enhancement activate failed id={} target={} err='{}'",
                  id,
                  target,
                  chars_take(&e, 100)
              ),
          }
      }
      n
  }

/// v0.22.0：开启/关闭某插件的 slotIcon 自动主题适配（写 `state.iconAdapt`；保留其它 state 字段）。
/// 只改偏好，不重启/不刷新图标；调用方（插件中心）随后会刷新行与重绘。`installed` 中不存在 → Err。
fn set_icon_adapt_locked(r: &mut Runtime, id: &str, on: bool) -> Result<(), String> {
    if !r.installed.iter().any(|p| p.manifest.id == id) {
        return Err(format!("plugin not found: {id}"));
    }
    if on {
        r.icon_adapt.insert(id.to_string());
    } else {
        r.icon_adapt.remove(id);
    }
    r.write_persist()
}

/// v0.22.0：设置「图标主题适配」（`true`=自动、`false`=原图）；默认原图。
pub fn set_icon_adapt(id: &str, on: bool) -> Result<(), String> {
    let mut r = lock_rt();
    let res = set_icon_adapt_locked(&mut r, id, on);
    drop(r);
    if res.is_ok() {
        crate::logline!("plugin iconAdapt id={} on={}", id, on as i32);
        crate::settings_ui::request_content_refresh();
    }
    res
}

/// v0.22.0：某插件是否登记了自动主题适配（state.iconAdapt 成员；是否实际生效还看是否有 slotIcon）。
#[allow(dead_code)]
pub fn icon_adapt_enabled(id: &str) -> bool {
    lock_rt().icon_adapt.contains(id)
}

/// v0.21.0：用户点开功能区插件槽 → 给插件发 `activate`（可回复 `view` 刷新原生页）。
pub fn activate_slot(id: &str) -> Result<(), String> {
    let mut r = lock_rt();
    let Some(inst) = r.installed.iter().find(|p| p.manifest.id == id) else {
        return Err(format!("plugin not found: {id}"));
    };
      if !inst.manifest.slot && inst.manifest.enhances.is_none() {
          return Err("plugin is not a function-bar slot or enhancement plugin".into());
    }
    if r.disabled.contains(id) {
        return Err("plugin disabled".into());
    }
      if !r.running.contains_key(id) {
          r.spawn_one(id)?;
      }
      // v0.25.0：activate 也带当前输入框值（重启后插件可回填上次输入，再回 view 不会把它清空）。
      let mut values: Vec<(String, String)> = Vec::new();
      if let Some(page) = r.pages.get(id) {
          for c in &page.components {
              if let ViewComponent::Input { id: fid, value, .. } = c {
                  values.push((fid.clone(), value.clone()));
              }
          }
      }
      let vbody = values.iter().map(|(k, v)| format!("{}:{}", q(k), q(v))).collect::<Vec<_>>().join(",");
      let Some(run) = r.running.get_mut(id) else {
          return Err("plugin not running".into());
      };
    let Some(si) = run.stdin.as_mut() else {
        return Err("plugin stdin closed".into());
    };
      let line = format!("{{\"type\":\"activate\",\"values\":{{{}}}}}\n", vbody);
      si.write_all(line.as_bytes())
        .and_then(|_| si.flush())
        .map_err(|e| format!("send activate: {e}"))?;
    crate::logline!("plugin activate sent id={}", id);
    Ok(())
}

/// 插件中心列表视图。
pub fn installed_views() -> Vec<PluginView> {
    let mut r = lock_rt();
    // 每次取视图时顺手重新扫描（手动放进目录的插件无需重启即可看到；启动交给「重新扫描」/开关）。
    let (installed, errs) = scan_installed(&r.root);
    for e in errs {
        crate::logline!("plugin invalid: {}", chars_take(&e, 180));
    }
    r.installed = installed;
    r.installed
        .iter()
        .map(|p| {
            let id = &p.manifest.id;
            let enabled = !r.disabled.contains(id);
            let (status, extra) = runtime_status(&r, id);
            PluginView {
                id: id.clone(),
                name: p.manifest.name.clone(),
                version: p.manifest.version.clone(),
                description: p.manifest.description.clone(),
                author: p.manifest.author.clone(),
                enabled,
                status,
                status_extra: extra,
                  commands: p.manifest.commands.clone(),
                  slot: p.manifest.slot,
                  enhances: p.manifest.enhances.clone(),
                  has_slot_icon: p.manifest.slot && p.manifest.slot_icon.is_some(),
                  icon_adapt: p.manifest.slot && p.manifest.slot_icon.is_some() && r.icon_adapt.contains(id),
            }
        })
        .collect()
}

// ---------------------------------------------------------------- 安装 / 导入 / 卸载（zip + 文件夹）

fn copy_dir_tree(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("mkdir {}: {e}", dst.display()))?;
    let rd = fs::read_dir(src).map_err(|e| format!("read dir {}: {e}", src.display()))?;
    for ent in rd {
        let ent = ent.map_err(|e| format!("read entry: {e}"))?;
        let p = ent.path();
        let name = ent.file_name();
        let name_s = name.to_string_lossy();
        if name_s == ".git" || name_s == "data" || name_s == "node_modules" {
            continue;
        }
        let to = dst.join(&name);
        if p.is_dir() {
            copy_dir_tree(&p, &to)?;
        } else if p.is_file() {
            fs::copy(&p, &to).map_err(|e| format!("copy {}: {e}", p.display()))?;
        }
    }
    Ok(())
}

fn tmp_root(root: &Path) -> PathBuf {
    let n = unix_ms();
    let mut p = root.join(format!(".import-{}-{}", std::process::id(), n));
    let mut i = 0;
    while p.exists() {
        i += 1;
        p = root.join(format!(".import-{}-{}-{}", std::process::id(), n, i));
    }
    p
}

/// 从 zip 字节/文件解压到临时目录并找到插件根（root 有 plugin.json 或唯一一级子目录有）。
fn extract_zip(archive_path: &Path, dst: &Path) -> Result<(), String> {
    let f = File::open(archive_path).map_err(|e| format!("open package: {e}"))?;
    let mut zip = zip::ZipArchive::new(f).map_err(|e| format!("not a valid zip/.mlplug: {e}"))?;
    if zip.len() > K_MAX_ZIP_FILES {
        return Err(format!("too many files in package ({})", zip.len()));
    }
    let mut total: u64 = 0;
    fs::create_dir_all(dst).map_err(|e| format!("mkdir temp: {e}"))?;
    for i in 0..zip.len() {
        let mut zf = zip.by_index(i).map_err(|e| format!("zip entry {i}: {e}"))?;
        if zf.is_dir() {
            continue;
        }
        total = total.saturating_add(zf.size());
        if total > K_MAX_ZIP_BYTES {
            return Err(format!("package too large (>{K_MAX_ZIP_BYTES} bytes)"));
        }
        let Some(rel) = zf.enclosed_name() else {
            return Err(format!("unsafe path in package: {:?}", zf.name()));
        };
        let out = dst.join(&rel);
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        let mut w = File::create(&out).map_err(|e| format!("create {}: {e}", out.display()))?;
        std::io::copy(&mut zf, &mut w).map_err(|e| format!("extract {}: {e}", out.display()))?;
    }
    Ok(())
}

fn find_plugin_root(dir: &Path) -> Result<PathBuf, String> {
    if dir.join("plugin.json").is_file() {
        return Ok(dir.to_path_buf());
    }
    let mut subdirs: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| format!("read dir: {e}"))?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    subdirs.sort();
    let with_manifest: Vec<PathBuf> = subdirs.iter().filter(|p| p.join("plugin.json").is_file()).cloned().collect();
    if with_manifest.len() == 1 {
        return Ok(with_manifest[0].clone());
    }
    Err("plugin.json not found (must be at package root or in a single top-level folder)".into())
}

/// 安装一个已解压的插件目录到 `root/<id>`（覆盖旧版；停掉旧进程；默认启用；启动）。
pub fn install_from_dir(root: &Path, src_dir: &Path, log_tag: &str) -> Result<Manifest, String> {
    let text = fs::read_to_string(src_dir.join("plugin.json")).map_err(|e| format!("read plugin.json: {e}"))?;
    let m = parse_manifest(&text, Some(src_dir))?;
    let dest = root.join(&m.id);
    let mut r = lock_rt();
    r.stop_one(&m.id, "upgrade");
    if dest.exists() {
        // 若 dest 与 src_dir 相同（从文件夹导入即插件目录本身）→ 不删除
        let same = fs::canonicalize(src_dir).ok() == fs::canonicalize(&dest).ok();
        if !same {
            fs::remove_dir_all(&dest).map_err(|e| format!("remove old plugin dir: {e}"))?;
        }
    }
    if !dest.exists() {
        fs::create_dir_all(root).map_err(|e| format!("create plugins dir: {e}"))?;
        copy_dir_tree(src_dir, &dest)?;
    }
    let mf = dest.join("plugin.json");
    let final_text = fs::read_to_string(&mf).map_err(|e| format!("read installed plugin.json: {e}"))?;
    let fm = parse_manifest(&final_text, Some(&dest))?;
    r.disabled.remove(&fm.id);
    // v0.22.0：先刷新 installed（新插件/新版本），再写完整 state：
    // 更新已有 id 保留 tabOrder 位置与 iconAdapt；全新 slot 插件缺 token → normalize append 末尾。
    r.refresh_installed();
    if let Err(e) = r.write_persist() {
        crate::logline!("plugin state install write failed err={}", chars_take(&e, 120));
    }
    let _ = fs::create_dir_all(&r.root);
    if let Err(e) = r.spawn_one(&fm.id) {
        crate::logline!("plugin start failed id={} err={}", fm.id, chars_take(&e, 160));
        r.errors.insert(fm.id.clone(), e);
    }
    crate::logline!(
        "plugin install id={} version={} tag={} dir='{}'",
        fm.id,
        fm.version,
        log_tag,
        dest.display()
    );
    Ok(fm)
}

/// 导入 `.mlplug` / `.zip` 插件包。
pub fn import_archive(path: &Path) -> Result<Manifest, String> {
    let root = plugins_root();
    let _ = fs::create_dir_all(&root);
    let tmp = tmp_root(&root);
    let res = (|| -> Result<Manifest, String> {
        extract_zip(path, &tmp)?;
        let root_dir = find_plugin_root(&tmp)?;
        let m = install_from_dir(&root, &root_dir, "archive")?;
        Ok(m)
    })();
    let _ = fs::remove_dir_all(&tmp);
    res
}

/// 从文件夹导入（复制进插件目录）。
pub fn import_folder(folder: &Path) -> Result<Manifest, String> {
    let root = plugins_root();
    let _ = fs::create_dir_all(&root);
    let src_root = find_plugin_root(folder)?;
    let src_canon = fs::canonicalize(&src_root).map_err(|e| format!("resolve folder: {e}"))?;
    let root_canon = fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    if src_canon.starts_with(&root_canon) && src_canon != root_canon {
        // 已经是插件目录里的文件夹：原地刷新/启用即可（不能 copy 到自己）
        let m = install_from_dir(&root, &src_canon, "inplace")?;
        return Ok(m);
    }
    install_from_dir(&root, &src_root, "folder")
}

/// 卸载插件：停进程、删目录、清 disabled 记录。
pub fn uninstall(id: &str) -> Result<(), String> {
    if !is_valid_id(id) {
        return Err("invalid id".into());
    }
    let root = plugins_root();
    let mut r = lock_rt();
    r.stop_one(id, "uninstall");
    let dest = root.join(id);
    if dest.exists() {
        fs::remove_dir_all(&dest).map_err(|e| format!("remove plugin dir: {e}"))?;
    }
    r.errors.remove(id);
    r.last_exit.remove(id);
      // v0.22.0：卸载移除 tabOrder 里的 `plugin:<id>` 与 iconAdapt；随后刷新 installed 再写 state。
      forget_plugin_state(&mut r, id);
      // v0.25.0：卸载同时删除 view 缓存。
      r.pages.remove(id);
      if let Err(e) = r.save_views() {
          crate::logline!("plugin views save (uninstall) failed err='{}'", chars_take(&e, 120));
      }
      if let Err(e) = r.write_persist() {
        crate::logline!("plugin state uninstall write failed err={}", chars_take(&e, 120));
    }
    crate::logline!("plugin uninstall id={} ok", id);
    Ok(())
}

// ---------------------------------------------------------------- 插件源 / 下载

fn fetch_text(src: &str) -> Result<String, String> {
    if src.starts_with("http://") || src.starts_with("https://") {
        fetch_http_text(src)
    } else {
        let p = local_from_url(src);
        fs::read_to_string(&p).map_err(|e| format!("read {}: {e}", p.display()))
    }
}

fn local_from_url(u: &str) -> PathBuf {
    if let Some(rest) = u.strip_prefix("file:///") {
        PathBuf::from(rest.replace('/', "\\"))
    } else {
        PathBuf::from(u)
    }
}

fn resolve_url(base: &str, url: &str) -> String {
    let url = url.trim();
    if url.starts_with("http://") || url.starts_with("https://") || url.starts_with("file://") {
        return url.to_string();
    }
    if base.starts_with("http://") || base.starts_with("https://") {
        // base = 目录 URL（以 / 结尾）或 catalog.json 的 URL（取其所在目录）。
        let dir = if base.ends_with('/') {
            base.trim_end_matches('/')
        } else {
            base.rsplit_once('/').map(|(d, _)| d).unwrap_or(base)
        };
        return format!("{}/{}", dir, url.trim_start_matches('/'));
    }
    let b = Path::new(base).parent().unwrap_or_else(|| Path::new("."));
    b.join(url).display().to_string()
}

fn run_curl(args: &[&str]) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new("curl.exe");
    cmd.args(["-fsSL", "--connect-timeout", "8", "--max-time", "30"]);
    cmd.args(args);
    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);
    let out = cmd.output().map_err(|e| format!("curl.exe unavailable: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("download failed ({}): {}", out.status.code().unwrap_or(-1), chars_take(err.trim(), 120)));
    }
    Ok(out.stdout)
}

fn fetch_http_text(url: &str) -> Result<String, String> {
    // 用系统 curl.exe（Win10 1803+ 自带）以支持 https/重定向；避免引入 TLS 依赖。
    let args = [url];
    let bytes = run_curl(&args)?;
    Ok(String::from_utf8_lossy(&bytes).trim_start_matches('\u{feff}').to_string())
}

fn fetch_to_file(url: &str, dest: &Path) -> Result<(), String> {
    if url.starts_with("http://") || url.starts_with("https://") {
        let ds = dest.to_string_lossy().to_string();
        let args = ["-o", &ds, url];
        let _ = run_curl(&args)?;
        Ok(())
    } else {
        let p = local_from_url(url);
        fs::copy(&p, dest).map(|_| ()).map_err(|e| format!("copy {}: {e}", p.display()))
    }
}

fn read_sources(root: &Path) -> Vec<String> {
    let mut sources = Vec::new();
    // 自定义来源在前（同 id 时覆盖内置示例——方便自建源 / HTTP 下载）；内置目录兜底在后。
    let sp = root.join("sources.json");
    if let Ok(text) = fs::read_to_string(&sp) {
        if let Ok(j) = parse_json_text(text.trim_start_matches('\u{feff}')) {
            let arr = if let Some(Json::Arr(a)) = j.get("sources") {
                Some(a)
            } else if let Json::Arr(a) = &j {
                Some(a)
            } else {
                None
            };
            if let Some(arr) = arr {
                for v in arr {
                    if let Some(s) = v.as_str() {
                        let s = s.trim();
                        if !s.is_empty() {
                            sources.push(s.to_string());
                        }
                    }
                }
            }
        } else {
            crate::logline!("plugin sources.json invalid (ignored)");
        }
    }
    let builtin = catalog_dir().join("catalog.json");
    if builtin.is_file() {
        sources.push(builtin.display().to_string());
    }
    sources
}

/// 读取所有插件源里的目录（内置 + 自定义）；单源失败不致命。
pub fn catalog_entries() -> Vec<CatalogEntry> {
    let root = plugins_root();
    let sources = read_sources(&root);
    let mut out: Vec<CatalogEntry> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for src in &sources {
        let text = match fetch_text(src) {
            Ok(t) => t,
            Err(e) => {
                crate::logline!("plugin catalog load failed source='{}' err={}", chars_take(src, 100), chars_take(&e, 120));
                continue;
            }
        };
        let Ok(j) = parse_json_text(&text) else {
            crate::logline!("plugin catalog bad json source='{}'", chars_take(src, 100));
            continue;
        };
        let source_name = j
            .get("name")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| {
                if src.starts_with("http") {
                    "remote".to_string()
                } else {
                    "local".to_string()
                }
            });
        let Some(Json::Arr(arr)) = j.get("plugins") else {
            continue;
        };
        for v in arr {
            let id = v.get("id").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            if !is_valid_id(&id) || seen.contains(&id) {
                continue;
            }
            let name = v.get("name").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            let url = v.get("url").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            if name.is_empty() || url.is_empty() {
                continue;
            }
            let version = v.get("version").and_then(|x| x.as_str()).unwrap_or("0.0.0").trim().to_string();
            let description = v.get("description").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            let author = v.get("author").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
            let sha256 = v.get("sha256").and_then(|x| x.as_str()).unwrap_or("").trim().to_ascii_lowercase();
            let size = v.get("size").and_then(|x| x.as_f64()).unwrap_or(0.0).max(0.0) as u64;
            seen.insert(id.clone());
            out.push(CatalogEntry {
                id,
                name: chars_take(&name, 40),
                version,
                description: chars_take(&description, 120),
                author: chars_take(&author, 40),
                url: resolve_url(src, &url),
                sha256,
                size,
                source: source_name.clone(),
            });
        }
    }
    out
}

pub fn sources_summary() -> String {
    let root = plugins_root();
    let srcs = read_sources(&root);
    let mut parts: Vec<String> = Vec::new();
    for s in srcs {
        let shown = if s.starts_with("http") {
            chars_take(&s, 36)
        } else {
            Path::new(&s)
                .parent()
                .and_then(|p| p.file_name())
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| chars_take(&s, 28))
        };
        parts.push(shown);
    }
    if parts.is_empty() { ui(Lang::Zh, UiText::NoSource).to_string() } else { parts.join(" + ") }
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| format!("open for sha256: {e}"))?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("read for sha256: {e}"))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(format!("{:x}", h.finalize()))
}

/// 从插件源目录项下载并安装：下载到临时文件 → 校验大小/sha256 → 按 zip 包导入。
pub fn download_install(entry: &CatalogEntry) -> Result<Manifest, String> {
    let root = plugins_root();
    let _ = fs::create_dir_all(&root);
    let tmp = root.join(format!(".download-{}-{}.mlplug", entry.id, unix_ms()));
    let res = (|| -> Result<Manifest, String> {
        fetch_to_file(&entry.url, &tmp)?;
        let meta = fs::metadata(&tmp).map_err(|e| format!("download missing: {e}"))?;
        if entry.size > 0 && meta.len() != entry.size {
            return Err(format!("size mismatch: got {} expected {}", meta.len(), entry.size));
        }
        if !entry.sha256.is_empty() {
            let got = sha256_file(&tmp)?;
            if got != entry.sha256 {
                return Err(format!("sha256 mismatch: got {} expected {}", &got[..12.min(got.len())], &entry.sha256[..12.min(entry.sha256.len())]));
            }
        }
        let m = import_archive(&tmp)?;
        crate::logline!(
            "plugin download ok id={} version={} author='{}' source='{}' bytes={} sha256={}",
            m.id,
            m.version,
            chars_take(&entry.author, 30),
            chars_take(&entry.source, 30),
            meta.len(),
            if entry.sha256.is_empty() { "-" } else { &entry.sha256[..12.min(entry.sha256.len())] }
        );
        Ok(m)
    })();
    let _ = fs::remove_file(&tmp);
    res
}

// ---------------------------------------------------------------- 开发者辅助：打开目录/文档、导出模板

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn open_with_shell(path: &Path) {
    let op = wide("open");
    let p = wide(&path.to_string_lossy());
    unsafe {
        let _ = ShellExecuteW(None, PCWSTR::from_raw(op.as_ptr()), PCWSTR::from_raw(p.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL);
    }
}

pub fn open_plugins_dir() {
    let root = plugins_root();
    let _ = fs::create_dir_all(&root);
    open_with_shell(&root);
}

pub fn open_sdk_dir() {
    let d = sdk_dir();
    if d.exists() {
        open_with_shell(&d);
    } else {
        crate::logline!("plugin sdk dir missing: {}", d.display());
    }
}

pub fn open_docs() {
    let p = docs_path();
    if p.is_file() {
        open_with_shell(&p);
    } else {
        crate::logline!("plugin docs missing: {}", p.display());
    }
}

/// 导出插件开发模板到用户选的文件夹：`<dest>\mland-plugin-template\...`。
pub fn export_template(dest_dir: &Path) -> Result<PathBuf, String> {
    let tpl = sdk_dir().join("template");
    if !tpl.is_dir() {
        return Err(format!("template not found: {}", tpl.display()));
    }
    let out = dest_dir.join("mland-plugin-template");
    if out.exists() {
        fs::remove_dir_all(&out).map_err(|e| format!("remove old template copy: {e}"))?;
    }
    copy_dir_tree(&tpl, &out)?;
    crate::logline!("plugin template exported to='{}'", out.display());
    Ok(out)
}

/// 以设置窗为 owner 弹信息/错误/确认框（避免各调用点重复拼样式）。
pub fn show_info(text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONINFORMATION, MB_OK};
    let _ = crate::file_pick::message_box(crate::settings_ui::window_handle(), text, "MLand", MB_OK | MB_ICONINFORMATION);
}

pub fn show_error(text: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK};
    let _ = crate::file_pick::message_box(crate::settings_ui::window_handle(), text, "MLand", MB_OK | MB_ICONERROR);
}

pub fn confirm(text: &str) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONQUESTION, MB_YESNO};
    crate::file_pick::message_box(crate::settings_ui::window_handle(), text, "MLand", MB_YESNO | MB_ICONQUESTION) == IDYES.0
}

/// 测试钩子用：解析 `<id>:<cmd>` 之类。无。

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("mland-plugin-test-{}-{}-{}", std::process::id(), unix_ms(), tag));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn manifest_json(id: &str, entry: &str) -> String {
        format!(
            "{{\"id\":\"{}\",\"name\":\"Test {}\",\"version\":\"1.2.3\",\"description\":\"desc\",\"author\":\"me\",\"entry\":\"{}\",\"runtime\":\"powershell\",\"permissions\":[\"notify\"],\"commands\":[{{\"id\":\"hello\",\"name\":\"Hello\",\"desc\":\"say hi\"}}]}}",
            id, id, entry
        )
    }

    #[test]
    fn manifest_parse_ok_and_defaults() {
        let d = tmpdir("manifest");
        fs::write(d.join("plugin.ps1"), "Write-Output hi").unwrap();
        let text = "{\"id\":\"com.test.hello\",\"name\":\"Hello 插件\",\"version\":\"1.0.0\",\"description\":\"示例\",\"author\":\"MXM\",\"entry\":\"plugin.ps1\",\"permissions\":[\"notify\"],\"commands\":[{\"id\":\"greet\",\"name\":\"打个招呼\",\"desc\":\"发送问候\"}]}";
        let m = parse_manifest(text, Some(&d)).unwrap();
        assert_eq!(m.id, "com.test.hello");
        assert_eq!(m.runtime, "powershell");
        assert_eq!(m.commands.len(), 1);
        assert_eq!(m.commands[0].name, "打个招呼");
        assert_eq!(m.permissions, vec!["notify".to_string()]);
        assert!(!m.slot, "slot 缺省 false");
        // v0.21.0：slot=true 解析 + 自动页（状态行 + 命令行）+ 自定义 view 行覆盖
        let slot_text = manifest_json("slot-demo", "plugin.ps1")
            .replace("\"permissions\":[\"notify\"]", "\"slot\":true,\"permissions\":[\"notify\"]");
        let sm = parse_manifest(&slot_text, Some(&d)).unwrap();
        assert!(sm.slot);
        let auto = compose_slot_view(&sm, "running", "已就绪", None, Lang::Zh);
        assert_eq!(auto.title, "Test slot-demo");
        assert_eq!(auto.rows.len(), 2, "状态行 + 1 条命令");
        assert!(auto.rows[0].command.is_none());
        assert_eq!(auto.rows[1].command.as_deref(), Some("hello"));
        assert_eq!(auto.rows[1].badge, "运行");
            let page = SlotPage {
                title: "我的面板".into(),
                tiles: vec![],
                  rows: vec![SlotRow { app: "天气".into(), title: "北京 22°C".into(), detail: "晴".into(), command: Some("hello".into()), badge: "刷新".into(), kind: String::new(), charging: false }],
              components: vec![],
          };
        let custom = compose_slot_view(&sm, "running", "", Some(&page), Lang::Zh);
        assert!(custom.custom);
        assert_eq!(custom.title, "我的面板");
        assert_eq!(custom.rows[0].title, "北京 22°C");
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn manifest_rejects_bad_inputs() {
        let d = tmpdir("manifest-bad");
        fs::write(d.join("p.ps1"), "x").unwrap();
        assert!(parse_manifest("not json", Some(&d)).is_err());
        assert!(parse_manifest(&manifest_json("Bad ID", "p.ps1"), Some(&d)).is_err());
        assert!(parse_manifest(&manifest_json("ok-id", "../evil.ps1"), Some(&d)).is_err());
        assert!(parse_manifest(&manifest_json("ok-id", "missing.ps1"), Some(&d)).is_err());
        assert!(parse_manifest(&manifest_json("ok-id", "p.ps1").replace("powershell", "ruby"), Some(&d)).is_err());
        assert!(parse_manifest(&manifest_json("ok-id", "p.ps1").replace("notify", "root"), Some(&d)).is_err());
        assert!(parse_manifest(&manifest_json("a", "p.ps1"), Some(&d)).is_err());
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn scan_installed_sorts_and_skips_invalid() {
        let root = tmpdir("scan");
        for (id, name) in [("b-plugin", "Beta"), ("a-plugin", "Alpha")] {
            let d = root.join(id);
            fs::create_dir_all(&d).unwrap();
            fs::write(d.join("p.ps1"), "x").unwrap();
            fs::write(d.join("plugin.json"), manifest_json(id, "p.ps1").replace("Test ", name)).unwrap();
        }
        let bad = root.join("bad");
        fs::create_dir_all(&bad).unwrap();
        fs::write(bad.join("plugin.json"), "{broken").unwrap();
        let (list, errs) = scan_installed(&root);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].manifest.id, "a-plugin");
        assert_eq!(list[1].manifest.id, "b-plugin");
        assert_eq!(errs.len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn zip_package_extract_and_import() {
        let root = tmpdir("zip");
        let plugins = root.join("plugins");
        fs::create_dir_all(&plugins).unwrap();
        let zip_path = root.join("demo.mlplug");
        {
            let f = File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opt = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            zw.start_file("demo-plugin/plugin.json", opt).unwrap();
            zw.write_all(manifest_json("demo-plugin", "plugin.ps1").as_bytes()).unwrap();
            zw.start_file("demo-plugin/plugin.ps1", opt).unwrap();
            zw.write_all(b"Write-Output hi").unwrap();
            zw.finish().unwrap();
        }
        let tmp = tmp_root(&plugins);
        extract_zip(&zip_path, &tmp).unwrap();
        let src = find_plugin_root(&tmp).unwrap();
        assert!(src.join("plugin.json").is_file());
        let m = parse_manifest(&fs::read_to_string(src.join("plugin.json")).unwrap(), Some(&src)).unwrap();
        assert_eq!(m.id, "demo-plugin");
        // 直接测试目录复制到目标（不走全局运行态，避免测试里真的启动进程）
        let dest = plugins.join(&m.id);
        copy_dir_tree(&src, &dest).unwrap();
        assert!(dest.join("plugin.ps1").is_file());
        assert!(dest.join("plugin.json").is_file());
        let _ = fs::remove_dir_all(&tmp);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn zip_rejects_path_traversal() {
        let root = tmpdir("zip-evil");
        let zip_path = root.join("evil.zip");
        {
            let f = File::create(&zip_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opt = zip::write::SimpleFileOptions::default();
            // zip crate 可能在写入时拒绝 .. 名称；无论写入是否成功，只要解压出来不存在逃逸文件即可。
            let _ = zw.start_file("../evil.txt", opt);
            let _ = zw.write_all(b"x");
            let _ = zw.start_file("ok.txt", opt);
            let _ = zw.write_all(b"ok");
            let _ = zw.finish();
        }
        let tmp = root.join("out");
        let r = extract_zip(&zip_path, &tmp);
        // 若 zip 写成功，则带 .. 的条目必须被拒绝；若写入阶段就失败也无害。
        assert!(!root.join("evil.txt").exists());
        if r.is_ok() {
            assert!(!root.join("..").join("evil.txt").exists());
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn delimited_state_roundtrip() {
        let root = tmpdir("state");
        let mut s = HashSet::new();
        s.insert("b".to_string());
        s.insert("a".to_string());
        write_disabled(&root, &s).unwrap();
        let got = read_disabled(&root);
        assert_eq!(got, s);
        fs::write(state_path(&root), "garbage").unwrap();
        assert!(read_disabled(&root).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn catalog_resolution_and_fetch_local() {
        let root = tmpdir("catalog");
        let cat_dir = root.join("cat");
        fs::create_dir_all(&cat_dir).unwrap();
        fs::write(cat_dir.join("hello.mlplug"), b"PK").unwrap();
        let cat = cat_dir.join("catalog.json");
        fs::write(
            &cat,
            "{\"schema\":1,\"name\":\"Test Catalog\",\"plugins\":[{\"id\":\"hello-one\",\"name\":\"Hello One\",\"version\":\"1.0.0\",\"description\":\"d\",\"author\":\"a\",\"url\":\"hello.mlplug\",\"sha256\":\"\",\"size\":2}]}",
        )
        .unwrap();
        let src = cat.display().to_string();
        let text = fetch_text(&src).unwrap();
        let j = parse_json_text(&text).unwrap();
        let arr = match j.get("plugins") { Some(Json::Arr(a)) => a, _ => panic!() };
        let url = arr[0].get("url").and_then(|v| v.as_str()).unwrap();
        let resolved = resolve_url(&src, url);
        assert!(resolved.ends_with("hello.mlplug"));
        assert!(Path::new(&resolved).is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn notify_protocol_requires_title_and_carries_fields() {
        let (tx, rx) = mpsc::channel::<Output>();
        forward_stdout_line(&tx, "p1", "Plugin One", "{\"type\":\"notify\",\"title\":\"Hi\",\"body\":\"There\",\"url\":\"https://example.com\",\"silent\":true}");
        match rx.recv().unwrap() {
            Output::Notify { plugin_id, app, title, body, url, silent } => {
                assert_eq!(plugin_id, "p1");
                assert_eq!(app, None);
                assert_eq!(title, "Hi");
                assert_eq!(body, "There");
                assert_eq!(url.as_deref(), Some("https://example.com"));
                assert!(silent);
            }
            other => panic!("unexpected: {other:?}"),
        }
        forward_stdout_line(&tx, "p1", "Plugin One", "{\"type\":\"notify\",\"body\":\"no title\"}");
        assert!(matches!(rx.recv().unwrap(), Output::Log { .. }));
        forward_stdout_line(&tx, "p1", "Plugin One", "plain log line");
        assert!(matches!(rx.recv().unwrap(), Output::Log { .. }));
        forward_stdout_line(&tx, "p1", "Plugin One", "{\"type\":\"status\",\"text\":\"ready\"}");
        assert!(matches!(rx.recv().unwrap(), Output::Status { .. }));
        // v0.21.0：view 消息解析（行字段/限制/命令/badge）
        forward_stdout_line(&tx, "p1", "Plugin One", "{\"type\":\"view\",\"title\":\"我的插件\",\"rows\":[{\"app\":\"状态\",\"title\":\"正常\",\"detail\":\"一切就绪\"},{\"title\":\"刷新\",\"detail\":\"重新读取\",\"command\":\"greet\",\"badge\":\"运行\"}]}");
        match rx.recv().unwrap() {
                Output::View { plugin_id, title, rows, components, tiles } => {
                  assert_eq!(plugin_id, "p1");
                  assert_eq!(title, "我的插件");
                    assert_eq!(rows.len(), 2);
                    assert!(components.is_empty());
                    assert!(tiles.is_empty());
                assert_eq!(rows[0].title, "正常");
                assert_eq!(rows[0].detail, "一切就绪");
                assert!(rows[0].command.is_none());
                assert_eq!(rows[1].command.as_deref(), Some("greet"));
                assert_eq!(rows[1].badge, "运行");
            }
            other => panic!("unexpected: {other:?}"),
        }
        forward_stdout_line(&tx, "p1", "Plugin One", "{\"type\":\"weird\"}");
        assert!(matches!(rx.recv().unwrap(), Output::Log { .. }));
    }

    #[test]
    fn ui_text_bilingual() {
        for t in [
            UiText::SecTitle,
            UiText::Import,
            UiText::EmptyInstalled,
            UiText::StatusRunning,
            UiText::GroupTabOrder,
            UiText::TabUp,
            UiText::TabDown,
            UiText::IconAdaptLabel,
            UiText::IconAdaptAuto,
            UiText::IconAdaptOriginal,
            UiText::IconAdaptHint,
            UiText::IconAdaptAsk,
        ] {
            assert_ne!(ui(Lang::Zh, t), ui(Lang::En, t));
        }
        assert_eq!(ui(Lang::Zh, UiText::InfoApiValue), ui(Lang::En, UiText::InfoApiValue));
        assert!(ui(Lang::Zh, UiText::IconAdaptAsk).contains("{}"), "确认文案带插件名占位符");
    }

    // ---------------------------------------------------------- v0.22.0 多槽后端：tabOrder / slotIcon / iconAdapt

    fn slot_manifest_json(id: &str, name: &str, slot: bool, icon: Option<&str>) -> String {
        let extra = match icon {
            Some(ic) => format!(",\"slotIcon\":\"{}\"", ic),
            None => String::new(),
        };
        format!(
            "{{\"id\":\"{}\",\"name\":\"{}\",\"version\":\"1.0.0\",\"entry\":\"p.ps1\",\"runtime\":\"powershell\",\"commands\":[{{\"id\":\"ping\",\"name\":\"Ping\",\"desc\":\"\"}}],\"slot\":{}{}}}",
            id, name, slot, extra
        )
    }

    fn write_plugin(root: &Path, id: &str, name: &str, slot: bool, icon: Option<&str>) {
        let d = root.join(id);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("p.ps1"), "Write-Output hi").unwrap();
        fs::write(d.join("plugin.json"), slot_manifest_json(id, name, slot, icon)).unwrap();
    }

    /// 本地 Runtime（不碰全局 rt / 用户 APPDATA），用于纯函数式测试。
    fn local_rt(root: &Path) -> Runtime {
        let mut r = Runtime::new();
        r.root = root.to_path_buf();
        r.installed = scan_installed(root).0;
        r
    }

    fn tokens(e: &[TabEntry]) -> Vec<String> {
        e.iter().map(|x| x.token.clone()).collect()
    }

    #[test]
    fn slot_icon_manifest_validation() {
        let d = tmpdir("slot-icon");
        fs::write(d.join("p.ps1"), "x").unwrap();
        let base = |icon: &str| {
            format!(
                "{{\"id\":\"icon-demo\",\"name\":\"Icon Demo\",\"entry\":\"p.ps1\",\"runtime\":\"powershell\",\"slot\":true,\"slotIcon\":{}}}",
                icon
            )
        };
        let cases: [(&str, Option<&str>); 10] = [
            ("\"icon.png\"", Some("icon.png")),
            ("\"ICON.PNG\"", Some("ICON.PNG")),
            ("\"assets/tab.png\"", Some("assets/tab.png")),
            ("\"../evil.png\"", None),
            ("\"a/../../evil.png\"", None),
            ("\"/abs/icon.png\"", None),
            ("\"C:\\\\evil.png\"", None),
            ("\"icon.jpg\"", None),
            ("\"icon.png.txt\"", None),
            ("123", None),
        ];
        for (expr, want) in cases {
            let m = parse_manifest(&base(expr), Some(&d)).unwrap_or_else(|e| panic!("expr={expr} err={e}"));
            assert_eq!(m.slot_icon.as_deref(), want, "expr={expr}");
            assert!(m.slot, "非法 slotIcon 不能改 slot / 不能拒插件: {expr}");
        }
        // 非字符串 / 缺省 → None
        for expr in ["true", "null", "{}", "[]"] {
            let m = parse_manifest(&base(expr), Some(&d)).unwrap_or_else(|e| panic!("expr={expr} err={e}"));
            assert_eq!(m.slot_icon, None, "expr={expr}");
        }
        let m = parse_manifest(
            "{\"id\":\"icon-demo\",\"name\":\"Icon Demo\",\"entry\":\"p.ps1\",\"runtime\":\"powershell\",\"slot\":true}",
            Some(&d),
        )
        .unwrap();
        assert_eq!(m.slot_icon, None);
        // 有合法 slotIcon 但 slot=false：仍解析（是否上栏由 slot 决定）
        let m = parse_manifest(&base("\"icon.png\"").replace("\"slot\":true", "\"slot\":false"), Some(&d)).unwrap();
        assert!(!m.slot);
        assert_eq!(m.slot_icon.as_deref(), Some("icon.png"));
        // helper 边界：NUL / 反斜杠 .. / 大小写 png / 目录 / 160 字节边界
        assert!(!valid_slot_icon_rel("a\u{0}b.png"));
        assert!(!valid_slot_icon_rel("assets\\..\\x.png"));
        assert!(valid_slot_icon_rel("assets\\x.PNG"));
        assert!(!valid_slot_icon_rel("dir/"));
        assert!(!valid_slot_icon_rel("dir\\"));
        let ok160 = format!("{}.png", "a".repeat(156));
        assert_eq!(ok160.len(), 160);
        assert!(valid_slot_icon_rel(&ok160));
        let too_long = format!("{}.png", "a".repeat(157));
        assert_eq!(too_long.len(), 161);
        assert!(!valid_slot_icon_rel(&too_long));
        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn state_roundtrip_with_tab_order_and_icon_adapt() {
        let root = tmpdir("state-v22");
        let mut disabled = HashSet::new();
        disabled.insert("dis".to_string());
        let order: Vec<String> = [
            "builtin:messages",
            "builtin:media",
            "builtin:todo",
            "builtin:clipboard",
            "plugin:a",
            "plugin:b",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let mut adapt = HashSet::new();
        adapt.insert("a".to_string());
        write_state(&root, &disabled, &order, &adapt).unwrap();
        let raw = fs::read_to_string(state_path(&root)).unwrap();
        assert!(raw.contains("\"disabled\"") && raw.contains("\"tabOrder\"") && raw.contains("\"iconAdapt\""));
        let st = read_state(&root);
        assert_eq!(st.disabled, disabled);
        assert_eq!(st.tab_order, order);
        assert_eq!(st.icon_adapt, adapt);
        // 旧文件：只有 disabled → tabOrder/iconAdapt 为空（旧文件兼容）
        fs::write(state_path(&root), "{\n  \"disabled\": [\"x\"]\n}\n").unwrap();
        let st = read_state(&root);
        assert_eq!(st.disabled, ["x".to_string()].into_iter().collect::<HashSet<_>>());
        assert!(st.tab_order.is_empty(), "旧文件缺 tabOrder = 空");
        assert!(st.icon_adapt.is_empty(), "旧文件缺 iconAdapt = 空");
        // 垃圾 / 空数组 / 非字符串项 → 容错
        fs::write(state_path(&root), "garbage").unwrap();
        let st = read_state(&root);
        assert!(st.disabled.is_empty() && st.tab_order.is_empty() && st.icon_adapt.is_empty());
        fs::write(state_path(&root), "{\"disabled\":null,\"tabOrder\":[1,\"builtin:messages\",\"builtin:messages\"],\"iconAdapt\":\"x\"}").unwrap();
        let st = read_state(&root);
        assert!(st.disabled.is_empty());
        assert_eq!(st.tab_order, vec!["builtin:messages".to_string()], "去重 + 忽略非字符串");
        assert!(st.icon_adapt.is_empty());
        // write_disabled（兼容接口）必须保留 tabOrder / iconAdapt 等其它字段
        write_state(&root, &disabled, &order, &adapt).unwrap();
        let mut d2 = HashSet::new();
        d2.insert("y".to_string());
        write_disabled(&root, &d2).unwrap();
        let st = read_state(&root);
        assert_eq!(st.disabled, d2);
        assert_eq!(st.tab_order, order);
        assert_eq!(st.icon_adapt, adapt);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ordered_tabs_defaults_disabled_keeps_position() {
        let root = tmpdir("tabs-default");
        write_plugin(&root, "z-dir", "Alpha", true, None);
        write_plugin(&root, "m-dir", "Mid", true, None);
        write_plugin(&root, "a-dir", "Zeta", true, None);
        write_plugin(&root, "plain", "Plain", false, None);
        let mut r = local_rt(&root);
        let e = tab_entries_locked(&r);
        let t = tokens(&e);
        assert_eq!(t[..4].iter().map(String::as_str).collect::<Vec<_>>(), BUILTIN_TAB_TOKENS.to_vec());
        assert_eq!(
            &t[4..],
            &["plugin:z-dir".to_string(), "plugin:m-dir".to_string(), "plugin:a-dir".to_string()],
            "tabOrder 缺省：内置在前，插件按 scan 的 name 序（Alpha/Mid/Zeta），非 slot 不出现"
        );
        assert_eq!(e[4].label, "Alpha");
        assert_eq!(e[4].plugin_id.as_deref(), Some("z-dir"));
        assert!(e[..4]
            .iter()
            .all(|x| x.plugin_id.is_none() && x.slot_icon.is_none() && x.slot_icon_path.is_none() && !x.icon_adapt));
        assert!(e.iter().all(|x| x.token != "plugin:plain"));

        // 停用 m-dir：可见列表隐藏；写入 state 的全量顺序仍保留 m-dir 的原位置
        r.disabled.insert("m-dir".to_string());
        r.write_persist().unwrap();
        let st = read_state(&root);
        assert_eq!(
            st.tab_order,
            [
                "builtin:messages",
                "builtin:media",
                "builtin:todo",
                "builtin:clipboard",
                "plugin:z-dir",
                "plugin:m-dir",
                "plugin:a-dir"
            ]
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
        );
        let t2 = tokens(&tab_entries_locked(&r));
        assert_eq!(&t2[4..], &["plugin:z-dir".to_string(), "plugin:a-dir".to_string()]);

        // 重新启用：回原位（z-dir, m-dir, a-dir）
        r.disabled.remove("m-dir");
        r.write_persist().unwrap();
        let t3 = tokens(&tab_entries_locked(&r));
        assert_eq!(
            &t3[4..],
            &["plugin:z-dir".to_string(), "plugin:m-dir".to_string(), "plugin:a-dir".to_string()]
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn tab_order_interleaves_builtins_and_plugins() {
        let root = tmpdir("tabs-custom");
        write_plugin(&root, "pa", "Alpha", true, None);
        write_plugin(&root, "pb", "Beta", true, None);
        write_plugin(&root, "pc", "Gamma", true, None);
        let mut r = local_rt(&root);
        r.tab_order = [
            "builtin:todo",
            "plugin:pb",
            "builtin:messages",
            "builtin:media",
            "plugin:pa",
            "builtin:clipboard",
            "plugin:pc",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let e = tab_entries_locked(&r);
        assert_eq!(tokens(&e), r.tab_order, "统一顺序：内置与插件交错");
        assert_eq!(e[0].token, "builtin:todo");
        assert_eq!(e[0].label, "待办");
        assert_eq!(e[1].label, "Beta");

        // 内置可以排到插件后面：内置“待办”下移 1 = 与相邻可见项 plugin:pb 交换
        move_tab_locked(&mut r, "builtin:todo", 1).unwrap();
        assert_eq!(
            tokens(&tab_entries_locked(&r)),
            [
                "plugin:pb",
                "builtin:todo",
                "builtin:messages",
                "builtin:media",
                "plugin:pa",
                "builtin:clipboard",
                "plugin:pc"
            ]
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>()
        );
        // 再上移回去
        move_tab_locked(&mut r, "builtin:todo", -1).unwrap();
        assert_eq!(tokens(&tab_entries_locked(&r)), r.tab_order);
        assert_eq!(read_state(&root).tab_order, r.tab_order);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn move_tab_boundaries_and_hidden_token_position() {
        let root = tmpdir("tabs-hidden");
        write_plugin(&root, "pa", "Alpha", true, None);
        write_plugin(&root, "pb", "Beta", true, None);
        write_plugin(&root, "pc", "Gamma", true, None);
        let mut r = local_rt(&root);
        r.tab_order = [
            "builtin:messages",
            "builtin:media",
            "builtin:todo",
            "builtin:clipboard",
            "plugin:pa",
            "plugin:pb",
            "plugin:pc",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        r.disabled.insert("pb".to_string()); // visible: 4 builtin + pa + pc（pb 在 state 索引 5 隐藏）
        r.write_persist().unwrap(); // 先把当前全量顺序落盘（之后失败的操作不得改盘）
        assert_eq!(tokens(&tab_entries_locked(&r)).len(), 6);
        // 边界 / 非法方向 / 隐藏 token → Err
        assert!(move_tab_locked(&mut r, "builtin:messages", -1).is_err(), "首项上移");
        assert!(move_tab_locked(&mut r, "plugin:pc", 1).is_err(), "末项下移");
        assert!(move_tab_locked(&mut r, "plugin:pa", 0).is_err(), "非法 dir");
        assert!(move_tab_locked(&mut r, "plugin:pb", -1).is_err(), "隐藏/disabled token");
        assert!(move_tab_locked(&mut r, "plugin:nope", -1).is_err(), "未知 token");
        assert_eq!(read_state(&root).tab_order, r.tab_order, "失败不写盘");
        // pc 上移：与可见相邻项 pa 交换；隐藏 pb 仍留原索引 5
        move_tab_locked(&mut r, "plugin:pc", -1).unwrap();
        assert_eq!(
            &r.tab_order[4..],
            &["plugin:pc".to_string(), "plugin:pb".to_string(), "plugin:pa".to_string()]
        );
        assert!(r.tab_order.iter().any(|t| t == "plugin:pb"), "隐藏 token 保留");
        let st = read_state(&root);
        assert_eq!(
            &st.tab_order[4..],
            &["plugin:pc".to_string(), "plugin:pb".to_string(), "plugin:pa".to_string()],
            "隐藏 token 的索引位置保留"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn install_appends_update_keeps_uninstall_removes_and_icon_adapt_state() {
        let root = tmpdir("tabs-install");
        write_plugin(&root, "pa", "Alpha", true, Some("icon.png"));
        write_plugin(&root, "pb", "Beta", true, None);
        let mut r = local_rt(&root);
        r.tab_order = [
            "builtin:messages",
            "builtin:media",
            "builtin:todo",
            "builtin:clipboard",
            "plugin:pb",
            "plugin:pa",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        r.write_persist().unwrap();
        let base: Vec<String> = r.tab_order.clone();

        // 新装 slot 插件 pd（名字 Aardvark = scan 序最前）→ 仍 append 末尾，不按 scan 插队
        write_plugin(&root, "pd", "Aardvark", true, Some("tab.png"));
        r.refresh_installed();
        r.write_persist().unwrap();
        assert_eq!(&r.tab_order[4..], &["plugin:pb".to_string(), "plugin:pa".to_string(), "plugin:pd".to_string()]);

        // 更新已存在 id：即使改名/换 icon，位置保持
        let pos_pa = r.tab_order.iter().position(|t| t == "plugin:pa").unwrap();
        write_plugin(&root, "pa", "Aardvark", true, Some("new.png"));
        r.refresh_installed();
        r.write_persist().unwrap();
        assert_eq!(r.tab_order.iter().position(|t| t == "plugin:pa"), Some(pos_pa), "更新已有 id 保持位置");
        assert_eq!(&r.tab_order[4..], &["plugin:pb".to_string(), "plugin:pa".to_string(), "plugin:pd".to_string()]);

        // iconAdapt：开启 → state.iconAdapt 记录；TabEntry.icon_adapt / slot_icon_path 生效；再写 state 不丢
        set_icon_adapt_locked(&mut r, "pa", true).unwrap();
        let st = read_state(&root);
        assert!(st.icon_adapt.contains("pa"));
        assert_eq!(&st.tab_order[4..], &["plugin:pb".to_string(), "plugin:pa".to_string(), "plugin:pd".to_string()]);
        let e = tab_entries_locked(&r);
        let pa = e.iter().find(|x| x.token == "plugin:pa").unwrap();
        assert_eq!(pa.slot_icon.as_deref(), Some("new.png"));
        let want_path = root.join("pa").join("new.png");
        assert_eq!(pa.slot_icon_path.as_deref(), Some(want_path.as_path()), "slot_icon_path = installed.dir.join(slotIcon)");
        assert!(pa.icon_adapt);
        let pb = e.iter().find(|x| x.token == "plugin:pb").unwrap();
        assert_eq!(pb.slot_icon, None);
        assert_eq!(pb.slot_icon_path, None);
        assert!(!pb.icon_adapt);

        // 卸载 pa：token + iconAdapt 移除；其它顺序保留
        fs::remove_dir_all(root.join("pa")).unwrap();
        forget_plugin_state(&mut r, "pa");
        r.write_persist().unwrap();
        assert_eq!(&r.tab_order[4..], &["plugin:pb".to_string(), "plugin:pd".to_string()]);
        let st = read_state(&root);
        assert_eq!(&st.tab_order[4..], &["plugin:pb".to_string(), "plugin:pd".to_string()]);
        assert!(!st.tab_order.iter().any(|t| t == "plugin:pa"));
        assert!(st.icon_adapt.is_empty(), "卸载移除 iconAdapt");
        assert_ne!(base, r.tab_order, "原顺序确实被新装/卸载改变过");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn slot_plugins_and_slot_view_follow_tab_order() {
        let root = tmpdir("tabs-slotviews");
        write_plugin(&root, "pa", "Alpha", true, None);
        write_plugin(&root, "pb", "Beta", true, None);
        write_plugin(&root, "plain", "Plain", false, None);
        let mut r = local_rt(&root);
        r.tab_order = [
            "builtin:messages",
            "plugin:pb",
            "builtin:media",
            "builtin:todo",
            "plugin:pa",
            "builtin:clipboard",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let views = slot_views_locked(&r, Lang::Zh);
        assert_eq!(views.iter().map(|v| v.id.as_str()).collect::<Vec<_>>(), vec!["pb", "pa"], "按 ordered_tabs 插件顺序");
        assert_eq!(views[0].title, "Beta");
        assert_eq!(views[0].rows.len(), 2, "自动页：状态行 + 1 条命令");
        assert_eq!(slot_view_locked(&r, "pa", Lang::Zh).unwrap().id, "pa");
        assert!(slot_view_locked(&r, "plain", Lang::Zh).is_none(), "非 slot → None");
        assert!(slot_view_locked(&r, "nope", Lang::Zh).is_none(), "未安装 → None");
        r.disabled.insert("pa".to_string());
        assert!(slot_view_locked(&r, "pa", Lang::Zh).is_none(), "disabled → None");
        let ids: Vec<String> = slot_views_locked(&r, Lang::Zh).into_iter().map(|v| v.id).collect();
        assert_eq!(ids, vec!["pb".to_string()]);
        let _ = fs::remove_dir_all(&root);
    }

    /// 全局 rt 只在本测试内临时指向 temp 目录（不读写用户 APPDATA）；与其它全局测试串行。
    static TEST_RT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn public_tab_api_move_icon_adapt_and_slot_views_roundtrip() {
        let _g = TEST_RT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = tmpdir("tabs-public");
        write_plugin(&root, "pa", "Alpha", true, Some("icon.png"));
        write_plugin(&root, "pb", "Beta", true, None);
        let order: Vec<String> = [
            "builtin:messages",
            "plugin:pb",
            "builtin:media",
            "builtin:todo",
            "builtin:clipboard",
            "plugin:pa",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        write_state(&root, &HashSet::new(), &order, &HashSet::new()).unwrap();
        {
            let mut r = lock_rt();
            r.root = root.clone();
            r.installed = scan_installed(&root).0;
            r.disabled.clear();
            r.tab_order.clear();
            r.icon_adapt.clear();
            r.pages.clear();
            r.load_state();
        }

        // ordered_tabs：统一顺序 + slotIcon/absolute path + 默认原图
        let tabs = ordered_tabs();
        assert_eq!(tabs.iter().map(|t| t.token.as_str()).collect::<Vec<_>>(), vec![
            "builtin:messages",
            "plugin:pb",
            "builtin:media",
            "builtin:todo",
            "builtin:clipboard",
            "plugin:pa"
        ]);
        let pa = tabs.iter().find(|t| t.token == "plugin:pa").unwrap();
        assert_eq!(pa.plugin_id.as_deref(), Some("pa"));
        assert_eq!(pa.slot_icon.as_deref(), Some("icon.png"));
        let want_path = root.join("pa").join("icon.png");
        assert_eq!(pa.slot_icon_path.as_deref(), Some(want_path.as_path()));
        assert!(!pa.icon_adapt, "默认原图");
        let pb = tabs.iter().find(|t| t.token == "plugin:pb").unwrap();
        assert_eq!(pb.plugin_id.as_deref(), Some("pb"));
        assert_eq!(pb.slot_icon, None);
        assert_eq!(pb.slot_icon_path, None);

        // move_tab：pb 下移 1 → 与 builtin:media 交换；写 state；边界 Err
        move_tab("plugin:pb", 1).unwrap();
        assert_eq!(ordered_tabs().iter().map(|t| t.token.as_str()).collect::<Vec<_>>(), vec![
            "builtin:messages",
            "builtin:media",
            "plugin:pb",
            "builtin:todo",
            "builtin:clipboard",
            "plugin:pa"
        ]);
        assert_eq!(read_state(&root).tab_order, tokens(&ordered_tabs()));
        assert!(move_tab("builtin:messages", -1).is_err());
        // 当前可见序：messages, media, pb, todo, clipboard, pa → 末项是 plugin:pa
        assert!(move_tab("plugin:pa", 1).is_err(), "末项下移");
        assert!(move_tab("plugin:pb", 0).is_err(), "非法 dir");

        // 图标主题适配：默认关 → set true → state / TabEntry / icon_adapt_enabled / PluginView 同步 → 关
        assert!(!icon_adapt_enabled("pa"));
        set_icon_adapt("pa", true).unwrap();
        assert!(icon_adapt_enabled("pa"));
        assert!(read_state(&root).icon_adapt.contains("pa"));
        assert!(ordered_tabs().iter().find(|t| t.token == "plugin:pa").unwrap().icon_adapt);
        let views = installed_views();
        let va = views.iter().find(|v| v.id == "pa").unwrap();
        assert!(va.has_slot_icon && va.icon_adapt);
        let vb = views.iter().find(|v| v.id == "pb").unwrap();
        assert!(!vb.has_slot_icon && !vb.icon_adapt);
        assert_eq!(slot_plugins().iter().map(|v| v.id.as_str()).collect::<Vec<_>>(), vec!["pb", "pa"]);
        assert_eq!(slot_view("pa").unwrap().id, "pa");
        assert!(slot_view("pb").is_some());
        assert!(slot_view("nope").is_none());
        set_icon_adapt("pa", false).unwrap();
        assert!(!icon_adapt_enabled("pa"));
        assert!(!ordered_tabs().iter().find(|t| t.token == "plugin:pa").unwrap().icon_adapt);

        // 还原全局 rt（避免影响其它测试/不触碰用户目录）
        {
            let mut r = lock_rt();
            r.root = plugins_root();
            r.installed.clear();
            r.disabled.clear();
            r.tab_order.clear();
            r.icon_adapt.clear();
            r.pages.clear();
        }
        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod tile_kind_tests {
    use super::*;
    use std::collections::{HashMap, HashSet};
    use std::sync::mpsc;

    /// v0.26.6（待发布）：`tiles[].kind` 白名单归一（别名/大小写/非法值）、views.json 持久化；
    /// 旧行/旧插件缺省 kind 不写键（旧字节兼容）。
    #[test]
    fn tile_kind_normalized_and_persisted() {
        let (tx, rx) = mpsc::channel::<Output>();
        let line = r#"{"type":"view","title":"设备","tiles":[{"title":"鼠标","kind":"Mouse"},{"title":"耳机","kind":"headphones"},{"title":"手机","kind":"phone"},{"title":"未知种类","kind":"toaster"},{"title":"缺省"}]}"#;
        forward_stdout_line(&tx, "p1", "P", line);
        let Output::View { title, rows, components, tiles, .. } = rx.recv().unwrap() else {
            panic!("expected view");
        };
        let valid: HashSet<String> = HashSet::new();
        let page = sanitize_page("p1", title, rows, tiles, components, &valid);
        assert_eq!(page.tiles.iter().map(|t| t.kind.as_str()).collect::<Vec<_>>(), vec!["mouse", "headset", "phone", "", ""]);
        let root = std::env::temp_dir().join(format!("mland-kind-{}-{}", std::process::id(), mono_ms()));
        let _ = fs::remove_dir_all(&root);
        let mut pages = HashMap::new();
        pages.insert("p1".to_string(), page.clone());
        write_views(&root, &pages).unwrap();
        let text = fs::read_to_string(views_path(&root)).unwrap();
        assert!(text.contains("\"kind\":\"mouse\""));
        assert!(text.contains("\"kind\":\"headset\""));
        assert!(text.contains("\"kind\":\"phone\""));
        let got = read_views(&root);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].1, page, "kind 写入→读回一致");
        let _ = fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod slot_glyph_tests {
    use super::*;

    /// v0.26.7（待发布）：manifest `slotGlyph` 仅接受 battery（→ 已有 Apple 电池字形；其余忽略不拒插件；增强插件不读）。
    #[test]
    fn manifest_slot_glyph_battery_only() {
        let base = r#"{"id":"device-battery","name":"外设电量","version":"1.3.0","entry":"plugin.ps1","runtime":"powershell","slot":true,"slotGlyph":"battery"}"#;
        let m = parse_manifest(base, None).unwrap();
        assert!(m.slot);
        assert_eq!(m.slot_glyph.as_deref(), Some("battery"));
        let m = parse_manifest(&base.replace("\"battery\"", "\"battery-line\""), None).unwrap();
        assert!(m.slot_glyph.is_none(), "不自创 battery-line 别名");
        let m = parse_manifest(&base.replace("\"battery\"", "\"toaster\""), None).unwrap();
        assert!(m.slot_glyph.is_none(), "未知名忽略，不拒插件");
        let enh = base.replace("\"slot\":true", "\"enhances\":\"clipboard\"");
        let m = parse_manifest(&enh, None).unwrap();
        assert!(m.slot_glyph.is_none(), "增强插件不读 slotGlyph");
        let plain = r#"{"id":"demo-tab","name":"T","version":"1.0.0","entry":"p.ps1","runtime":"powershell","slot":true}"#;
        assert!(parse_manifest(plain, None).unwrap().slot_glyph.is_none());
    }
}
