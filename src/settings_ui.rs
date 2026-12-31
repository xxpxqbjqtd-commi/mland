//! 原生 Win32 + Direct2D 自绘设置窗（角色 A：版面与绘制）。
//!
//! ============================ 数据接口（角色 B 填充）============================
//! 版面只按数据画，**不要**在布局代码里写死任何文案/范围/默认值。B 通过：
//!
//!   ```ignore
//!   use crate::settings_ui::{Section, Row, RowKind, set_sections, set_rows, on_row_changed};
//!   set_project_name("MLand");
//!   set_sections(vec![Section { id: "glass", title: "玻璃外观" }, ...]);  // v0.6.3：6 个分区
//!   set_rows("size", vec![Row { kind: RowKind::Slider, label: "收起宽", unit: "pt",
//!                               min: 160, max: 720, step: 4, value: 340,
//!                               value_text: "340 pt", options: &[] }, ...]);
//!   on_row_changed(|section_id, row_index, new_value| { /* 热生效 */ });
//!   ```
//!
//! 字段：
//! - `Section { id, title }`：左栏一个分项；`id` 用于 `set_rows` 定位。
//! - `RowKind { Slider, Choice, Toggle, Info, Action }`：滑杆 / 分段选项 / 开关 / 只读信息 / 动作按钮。
//! - `Row { kind, label, unit, min, max, step, value, value_text, format, options }`：
//!   `value` 是当前值（Slider 画滑块位置、Choice 是选中下标、Toggle 0/1；Action 由壳内部占用确认态）；
//!   `value_text` 是右侧数值区显示文本（B 给，如 "340 pt"；留空则按 `format` 兜底：
//!   `RowFormat::Auto` = value+unit（旧行逐字节不变），`RowFormat::HalfSec` = `+1.5 s` / `0.0 s`）；
//!   `options` 是 Choice 的选项文本；**Action 行必填 3 项** `[待命文字, 确认文字, 动作 key]`
//!   （见 `RowKind::Action`）；其它 kind 给 `&[]`。
//!
//! 未设置数据时壳会用占位数据（3 分项 × 3 行）自测，见 `set_placeholder_data`。
//! ================================================================================
//!
//! v0.23.0（只换 Windows 原生外壳，自绘内容保留）：
//!   - 顶层 = 标准 `WS_OVERLAPPEDWINDOW | WS_VISIBLE` + `WS_EX_APPWINDOW`（无 LAYERED/POPUP/TOPMOST），
//!     系统标题栏/可缩放/最大化/最小化/关闭；类名仍 `MLandSettings`，DWM ROUND + 标题栏深浅随 `u.dark`；
//!   - 内容仍全量 D2D 自绘到 32bpp DIB（尺寸 = 实际 client，随窗口缩放动态重分配），
//!     `WM_PAINT` 里 BitBlt 到窗口 DC（不再 UpdateLayeredWindow；不再创建阴影窗口 B）；
//!   - 背景 = 整 client 不透明渐变（window_top→window_bottom）+ noise；保留左右 squircle 容器/卡片/阴影；
//!     自绘标题行/最小化/关闭按钮已去掉（title_h=0；内容顶 = PANEL_INSET 12）；
//!   - 几何记忆 `%APPDATA%\MLand\settings-window.txt`（normal rect + maximized；最小化不存）；
//!   - 默认 client 1088×672 DIP，最小 client 900×600 DIP（WM_GETMINMAXINFO）；WM_DPICHANGED 用系统建议 RECT。
//! 旧内容布局：左 12..212（宽 200 DIP）、间距 16、右 228..(W−12)；容器 R=40，内部 pad 12 → 内部元素 28。

#![allow(dead_code)]

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::time::Instant;
use std::path::PathBuf;
use crate::settings_shape::{
    concentric_inner, superellipse_rect_path, superellipse_rect_path_corners, ShapeSpec,
    SETTINGS_EXPONENT,
};
use windows::core::{w, Interface, PCWSTR};
use windows_numerics::{Matrix3x2, Vector2};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_GRADIENT_STOP,
    D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D1_PIXEL_FORMAT,
    D2D_SIZE_U,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_BITMAP_BRUSH_PROPERTIES,
    D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
    D2D1_BITMAP_PROPERTIES,
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE,
    D2D1_EXTEND_MODE_CLAMP, D2D1_EXTEND_MODE_WRAP, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_FEATURE_LEVEL_DEFAULT, D2D1_GAMMA_2_2,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE, ID2D1Brush, ID2D1DCRenderTarget,
    ID2D1Factory, ID2D1Geometry, ID2D1GeometrySink, ID2D1PathGeometry,
    ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
    DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS,
    DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetObjectW,
    InvalidateRect,
    GetMonitorInfoW, MonitorFromPoint, MonitorFromRect, ScreenToClient, ValidateRect, MONITORINFO,
    MONITOR_DEFAULTTONEAREST,
    ReleaseDC, SelectObject, UpdateWindow, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, HDC,
    HBITMAP, HGDIOBJ, AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, DIB_RGB_COLORS, SRCCOPY,
    MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForMonitor, GetDpiForWindow, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetCursorPos, GetWindowRect,
    GetWindowPlacement, IsIconic, IsWindow, IsWindowVisible, IsZoomed, LoadIconW,
    GetWindowLongPtrW, GWL_EXSTYLE, GWL_STYLE, KillTimer, LoadCursorW, PostMessageW, RegisterClassExW, SetForegroundWindow,
    SetTimer, SetWindowPos, SetWindowTextW, ShowWindow,
    SystemParametersInfoW, UpdateLayeredWindow, IDC_ARROW, HTTRANSPARENT,
    SPI_GETCLIENTAREAANIMATION, SPI_GETWORKAREA,
    HWND_TOPMOST, SW_HIDE, SW_MINIMIZE, SW_RESTORE, SW_SHOW, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_NOMOVE,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    ULW_ALPHA, WINDOW_EX_STYLE, WINDOW_STYLE, WM_ACTIVATE, WM_CLOSE, WM_DESTROY, WM_DPICHANGED,
    WM_ERASEBKGND, WM_EXITSIZEMOVE, WM_GETMINMAXINFO, WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_SHOWWINDOW, WM_SIZE, WM_WINDOWPOSCHANGED,
    WM_NCHITTEST, WM_PAINT, WM_PRINT, WM_PRINTCLIENT, WM_SETFOCUS, WM_SYSKEYDOWN, WM_TIMER, WNDCLASSEXW,
    WM_SETTINGCHANGE,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
    WS_EX_APPWINDOW, WS_POPUP, WS_VISIBLE, WS_OVERLAPPEDWINDOW,
    SW_SHOWMAXIMIZED, MINMAXINFO, WINDOWPLACEMENT,
};

/// v0.9.0：设置窗内部消息——**延迟**应用字体族。
///
/// 为什么不能直接改：`on_row_changed` 回调是在 `emit_change(&mut Ui)` 借用 `Ui` 期间调用的，
/// 回调里再 `with_ui` 会二次可变借用（UB）。PostMessage 排到当前事件处理之后执行，安全。
const WM_SETTINGS_FONT: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x51;
/// v0.9.0：设置窗内部消息——**延迟**重装内容层行数据（设置导入成功后用，同样避开重入借用）。
const WM_SETTINGS_REFRESH: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x52;
/// v0.11.0：设置窗内部消息——**延迟**应用界面主题（`uiTheme` 切换 / 系统主题热切换用；
/// 与字体/内容刷新同理，避开 `on_row_changed` 回调期间的二次可变借用）。
const WM_SETTINGS_THEME: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 0x53;

// ---------------------------------------------------------------- 数据接口（B 填充）

/// 左栏一个分项。
#[derive(Clone, Copy)]
pub struct Section {
    /// 分项 id（`set_rows` 用它定位；也是 `on_row_changed` 回调的第一个参数）。
    pub id: &'static str,
    /// 左栏文字 / 右栏顶部标题。
    pub title: &'static str,
    /// v0.6.4 左栏图标：用户自制的 6 枚 `GlyphId`（与岛功能栏同一套字形，设计不改）。
    pub icon: crate::text::GlyphId,
}

/// 数值区的显示格式（v0.6.1）。
///
/// 旧行一律 `Auto`（`value_text` 非空优先，否则 `format!("{value}{unit}")`），保证
/// `340 pt` / `100 %` / `5 s` / `1 条` / `3 行` 等**逐字节不变**；新行可用 `HalfSec`
/// 把半秒步进的整数参数值（i32，单位 0.5s）显示成 `+1.5 s` / `-2.0 s` / `0.0 s`。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum RowFormat {
    /// 旧行为：`value_text` 非空用它，否则 `value` + `unit` 直接拼接（整数）。
    #[default]
    Auto,
    /// 半秒步进：`value` 以 0.5 秒为单位（如 -12..=12），显示 `+0.5 s` / `-6.0 s`；
    /// 0 显示 `0.0 s`（不带正号）。
    HalfSec,
}

impl RowFormat {
    /// 数值区文本：`Auto` = 旧行为；`HalfSec` = 带符号 + 一位小数的秒。
    pub fn text(self, value: i32, unit: &str) -> String {
        match self {
            RowFormat::Auto => format!("{}{}", value, unit),
            RowFormat::HalfSec => {
                // 用 i64 取绝对值，即使传入 i32::MIN 也不会溢出 panic。
                let half = (value as i64).abs();
                let frac = if half % 2 == 0 { '0' } else { '5' };
                if value == 0 {
                    format!("0.0{}", unit)
                } else if value > 0 {
                    format!("+{}.{}{}", half / 2, frac, unit)
                } else {
                    format!("-{}.{}{}", half / 2, frac, unit)
                }
            }
        }
    }
}

/// 一行控件的类型。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RowKind {
    /// 滑杆：轨道 + 滑块，右侧显示 `value_text`。
    Slider,
    /// 分段选项：按 `options` 画胶囊按钮，`value` 是选中下标。
    Choice,
    /// 开关：`value` 0/1。
    Toggle,
    /// 只读信息行：`label` + `value_text`，**只读，不产生事件**。
    /// 不可拖动、不可聚焦（键盘上下/Tab 跳过）、不参与键盘左右微调、不触发 `on_row_changed`。
    /// value 超长时中间省略号截断（`D:\...\mland.log` → `D:\Docu…mland.log`），
    /// 不溢出容器、不换行；视觉上比可编辑行弱一档（value 用 60% 不透明度）。
    /// `min/max/step/value/options` 对 Info 无意义，传 0 / `&[]` 即可。
    Info,
    /// 动作按钮行（v0.4.0「恢复默认位置」）：整行可点，但**点击不会直接执行动作**。
    /// 交互（防误触的「一次确定」，用户明确要求）：
    ///   1. 第一次点击 → 进入**确认态**（行底色 accent_soft、右侧胶囊变 accent 底白字），
    ///      **不**触发 `on_row_changed`；
    ///   2. 3s 内再点**同一行** → 真正执行：清确认态 + `emit_change(value=1)` 一次；
    ///   3. 3s 超时 / 鼠标移出该行 / 切分项 / 点别的行 / 失焦 / 关窗 → 自动取消（只打日志）。
    /// `options` 对 Action 行是**必填三项**：`[待命按钮文字, 确认态按钮文字, 动作 key]`，
    /// 例如 `["恢复", "再点一次确认", "reset-pos"]`。动作 key 只用于日志（`settings <key> confirm-arm`），
    /// 壳不解释含义；内容层在 `on_row_changed` 里按 key 派发具体动作。
    ///
    /// v0.8.2 例外：**单击动作**（`action_is_immediate(key)` 为真，如 `export-logs`）不进入确认态，
    /// 第一次点击就 `emit_change(value=1)`；`options[1]` 在这种行里不显示（仅占位/宽度校验）。
      /// `min/max/step/unit/value_text` 对 Action 无意义（value 由壳内部占用：0=待命 / 1=确认态）。
      Action,
      /// 并排双动作按钮行（v0.26.3：插件中心「功能区顺序」把上移/下移合并到同一行）。
      ///
      /// 两个胶囊按钮贴行右缘**并排**（先 `options[0]`，后 `options[1]`），每个都**单击立即触发**
      /// （不进入 [`RowKind::Action`] 的「第一次 arm / 第二次确认」流程；只用于无破坏性的快捷动作，
      /// 当前唯一使用处 = 插件 tab 上移/下移）。
      /// - `options` 固定四项：`[第一按钮文字, 第二按钮文字, 第一动作 key, 第二动作 key]`；
      /// - `choices_disabled` 复用为**逐按钮置灰**：bit0 = 第一按钮（上移）、bit1 = 第二按钮（下移）；
      ///   首项上移置灰、末项下移置灰（行仍可操作另一个按钮，所以 `Row.disabled` 保持 false）；
      /// - 命中第 `n` 个按钮（0 起）→ `emit_change(value = n + 1)`；点按钮之外的标签区/间隙不产出事件。
      /// - 键盘不触发（与 Action 一致，避免误触）；鼠标 hover/press 按 `CtlHover.part` 分别高亮/缩放。
      ActionPair,
      /// v0.6.4：分区内小标题行（参考 fly-island 设置窗的分组小标题）。
    ///
    /// **非交互行**：只画小标题文字，无行底色 / hover / 聚焦高亮；不可点、不可聚焦（键盘上下/Tab
    /// 跳过）、不进入 `on_row_changed` 索引（内容层用「显示下标 → RowDef 下标」映射，
    /// 小标题下标映射为 None）。行高比普通行矮（布局按 `GROUP_H_CSS` 处理）。
    Header,
}

/// 右栏一行。
#[derive(Clone, Copy)]
pub struct Row {
    pub kind: RowKind,
    pub label: &'static str,
    /// v0.10.0：卡片内次要小字描述（11 DIP 灰字，显示在标签下一行；Header 行传 `""`）。
    /// 文案 i18n key 由内容层解析；壳只负责排版，不做换行/自动缩小（`text_fits_slots` 守护宽度）。
    pub desc: &'static str,
    pub unit: &'static str,
    pub min: i32,
    pub max: i32,
    pub step: i32,
    /// 当前值（Slider: 实际值；Choice: 选中下标；Toggle: 0/1）。
    pub value: i32,
    /// 数值区文本（B 给；留空则由 `format` 按 `value`+`unit` 生成）。
    pub value_text: &'static str,
    /// v0.6.1：数值区格式（旧行 `Auto` 保持逐字节不变；`HalfSec` 显示 `+1.5 s` / `0.0 s`）。
    pub format: RowFormat,
    /// Choice 的选项文本；其它 kind 传 `&[]`。
    pub options: &'static [&'static str],
    /// v0.5.3：置灰不可操作（例如「点击展开」模式下「悬停展开延迟」没有意义）。
    /// 置灰行仍然绘制（保持布局稳定），但：不响应点击/拖动/键盘、不进入聚焦链、
    /// 不画 hover/聚焦高亮；标签/数值/控件统一降一档灰。
    pub disabled: bool,
      /// v0.8：Choice 行里**单个选项**置灰（bit i = 第 i 个选项不可选；其它 kind 传 0）。
      /// v0.26.3：`ActionPair` 行复用为逐按钮置灰（bit0 = 第一按钮 / bit1 = 第二按钮）。
    ///
    /// 与 `disabled` 的区别：`disabled` 是整行不可操作；这里只禁用某个分段选项并仍显示它
    /// （用于「120 档在 <118Hz 显示器上不支持」——选项保留在列表里但点不中、键盘跳过、
    /// 文字降一档灰）。绘制/命中/键盘都要跳过被禁选项。
    pub choices_disabled: u8,
}

impl Row {
    fn text(&self) -> String {
        if self.value_text.is_empty() {
            self.format.text(self.value, self.unit)
        } else {
            self.value_text.to_string()
        }
    }
}

/// 设置分项列表（打开窗之前或之后调用都行）。
pub fn set_sections(sections: Vec<Section>) {
    PENDING.with(|p| p.borrow_mut().sections = Some(sections.clone()));
    with_ui(|u| {
        // v0.11.0：分项数据未变（语言/导入/置灰刷新都会重装内容）→ 保留焦点/滚动/动效/hover，
        // 只更新数据；分项标题/图标/id 变了（切语言）才整体重置（跨语言重建布局是预期）。
        let same = u.sections.len() == sections.len()
            && u.sections
                .iter()
                .zip(sections.iter())
                .all(|(a, b)| a.id == b.id && a.title == b.title && a.icon == b.icon);
        u.sections = sections;
        if !same {
            // 分项数据整体变化：进行中的动作行确认态立即作废（行 index 可能已失效）。
            cancel_action(u, "sections_changed");
            anim_clear(u, "sections_changed");
            u.hover_sec = None;
            u.hover_row = None;
            u.hover_ctl = None;
            u.press_ctl = None;
        }
        if u.selected >= u.sections.len() {
            u.selected = 0;
        }
        u.rows.resize(u.sections.len(), Vec::new());
        u.scroll_target.resize(u.sections.len(), 0.0);
        u.scroll_current.resize(u.sections.len(), 0.0);
        if !same {
            scroll_snap_all(u, "sections_changed");
        }
        u.layout_log_key = None;
        if !u.batch {
            repaint(u.hwnd);
        }
    });
}

/// 设置某个分项的行数据（按 `section_id` 定位；B 在数据变化时重传即可刷新数值文本）。
pub fn set_rows(section_id: &'static str, rows: Vec<Row>) {
    PENDING.with(|p| {
        let mut p = p.borrow_mut();
        if let Some(existing) = p.rows.iter_mut().find(|(id, _)| *id == section_id) {
            existing.1 = rows.clone();
        } else {
            p.rows.push((section_id, rows.clone()));
        }
    });
    with_ui(|u| {
        if let Some(i) = u.sections.iter().position(|s| s.id == section_id) {
            if i >= u.rows.len() {
                u.rows.resize(i + 1, Vec::new());
            }
            u.rows[i] = rows;
            // 行数据整体重铺：进行中的动作行确认态立即作废（index 可能已失效）。
            cancel_action(u, "rows_changed");
            // v0.11.0：行下标/kind 在刷新中不变 → 对账而不是清空（保留进行中的开关/Choice 动画与 hover；
            // 导入改值/行置灰时由对账清掉失效项）。
            anim_reconcile_rows(u, i);
            if i >= u.scroll_target.len() {
                u.scroll_target.resize(i + 1, 0.0);
            }
            if i >= u.scroll_current.len() {
                u.scroll_current.resize(i + 1, 0.0);
            }
            // 行数/内容高可能变化（B 热更新数值行）：按新度量重新钳制该分项 target/current。
            clamp_section_scroll(u, i);
            u.layout_log_key = None;
            if !u.batch {
                repaint(u.hwnd);
            }
        }
    });
}

/// v0.11.0：内容层批量重铺开始/结束（`settings_content::install` 用）。
/// 批量期间 `set_sections`/`set_rows` 不逐次重绘；`end_content_batch` 统一重绘 1 次。
/// 目的：语言切换/导入/置灰刷新不再触发 6 次全量帧（避免卡顿与动画被挤掉）。
pub fn begin_content_batch() {
    with_ui(|u| {
        u.batch = true;
    });
}

/// 结束批量重铺并统一重绘 1 次（见 [`begin_content_batch`]）。
pub fn end_content_batch() {
    with_ui(|u| {
        u.batch = false;
        u.layout_log_key = None;
        repaint(u.hwnd);
    });
}

/// v0.10.0 验收钩子（debug only）：给某分区**追加**合成行，用于截「滚动到底」图。
///
/// 正常数据下 5 个分区都一屏放下（无滚动条）；验收滚动机制时用 `--test-settings-rows
/// <section>:<n>` 追加 n 行滑杆，走与正常行完全相同的绘制/命中/滚动路径。
#[cfg(debug_assertions)]
pub(crate) fn append_test_rows(section_id: &'static str, extra: Vec<Row>) {
    let mut merged: Option<Vec<Row>> = None;
    with_ui(|u| {
        if let Some(i) = u.sections.iter().position(|s| s.id == section_id) {
            let mut rows = u.rows.get(i).cloned().unwrap_or_default();
            rows.extend(extra);
            merged = Some(rows);
        }
    });
    if let Some(rows) = merged {
        set_rows(section_id, rows);
    }
}

/// 安装「某行被用户改动」回调：`(section_id, row_index, new_value)`。
/// 拖动滑杆时会连续回调；B 在回调里走热生效路径即可。
pub fn on_row_changed<F: FnMut(&str, usize, i32) + 'static>(f: F) {
    let mut cb: Option<Box<dyn FnMut(&str, usize, i32)>> = Some(Box::new(f));
    let installed = with_ui(|u| {
        u.on_change = cb.take();
    });
    if installed.is_none() {
        PENDING.with(|p| p.borrow_mut().cb = cb);
    }
}

/// 左栏顶部项目名槽位（默认 "MLand"）。
pub fn set_project_name(name: &'static str) {
    PENDING.with(|p| p.borrow_mut().project = name);
    with_ui(|u| {
        u.project = name;
        repaint(u.hwnd);
    });
}

// ---------------------------------------------------------------- v0.9.0 字体族

/// 设置窗字体族：安装数据时写入 PENDING（开窗时消费），窗已存在时**立即**重建文本格式。
///
/// 只在安全上下文调用：`settings_content::install()`（开窗前 / WM_SETTINGS_REFRESH 处理器里）
/// 与 `WM_SETTINGS_FONT` 处理器。**不要**从 `on_row_changed` 回调里直接调（借用重入）。
pub(crate) fn set_font_family(family: &'static str) {
    PENDING.with(|p| p.borrow_mut().family = Some(family));
    with_ui(|u| apply_font_family(u, family));
}

/// 热切换字体族（设置行点击/设置导入用）：**延迟**到消息循环执行，避免回调期间重入借用。
pub(crate) fn request_font_family(family: &'static str) {
    PENDING.with(|p| p.borrow_mut().family = Some(family));
    if let Some(hwnd) = window_handle() {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_SETTINGS_FONT, WPARAM(0), LPARAM(0));
        }
    }
}

/// 延迟重装设置行（设置导入成功后调用，让设置窗立即显示导入后的值）。
pub(crate) fn request_content_refresh() {
    if let Some(hwnd) = window_handle() {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_SETTINGS_REFRESH, WPARAM(0), LPARAM(0));
        }
    }
}

// ---------------------------------------------------------------- v0.11.0 界面主题 / 减少动画

/// 设置窗界面主题（`true` = 深色）：安装数据/启动解析时写入 PENDING（开窗时消费），
/// 窗已存在时**立即**应用并重绘。只在安全上下文调用（启动 / `WM_SETTINGS_THEME` 处理器）。
pub(crate) fn set_ui_theme(dark: bool) {
    PENDING.with(|p| p.borrow_mut().theme = Some(dark));
    with_ui(|u| apply_ui_theme(u, dark));
}

/// 热切换界面主题（设置行点击 / 系统主题变化 / 设置导入用）：**延迟**到消息循环执行，
/// 避免 `on_row_changed` 回调期间二次可变借用（与字体/内容刷新同一模式）。
pub(crate) fn request_ui_theme(dark: bool) {
    PENDING.with(|p| p.borrow_mut().theme = Some(dark));
    if let Some(hwnd) = window_handle() {
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_SETTINGS_THEME, WPARAM(0), LPARAM(0));
        }
    }
}

/// 把有效主题应用到已存在的设置窗：换调色板 + 清布局日志键 + 重绘（行数据/焦点/滚动位置不动）。
fn apply_ui_theme(u: &mut Ui, dark: bool) {
    if u.dark == dark {
        return;
    }
    u.dark = dark;
    u.layout_log_key = None;
    crate::logline!(
        "settings theme apply dark={} palette={} (window repaint)",
        if dark { 1 } else { 0 },
        if dark { "dark" } else { "light" }
    );
    // v0.23.0：原生标题栏深色随 u.dark（DWM 属性；旧系统失败忽略）。
    apply_dwm_theme(u.hwnd, dark);
    repaint(u.hwnd);
}

/// 读取系统「客户端区域动画」开关（`SPI_GETCLIENTAREAANIMATION`：`false` = 减少动画）。
/// 读取失败 → `None`（按不减少动画处理，保持现有观感）。
fn read_client_area_animation() -> Option<bool> {
    let mut enabled: i32 = 1;
    let r = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut enabled as *mut i32 as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    r.ok().map(|_| enabled != 0)
}

/// 纯映射（单测覆盖）：`SPI_GETCLIENTAREAANIMATION` 的读取结果 → 是否减少动画。
/// 只有明确读到 0（关闭动画）才减少；读取失败/未知 → 正常动画。
fn reduced_from_client_area_animation(value: Option<bool>) -> bool {
    matches!(value, Some(false))
}

/// 当前是否启用「减少动画」（读失败 → false）。
fn system_reduced_motion() -> bool {
    reduced_from_client_area_animation(read_client_area_animation())
}

/// 把字体族应用到已存在的设置窗（重建全部文本格式 + 清布局日志键）。
fn apply_font_family(u: &mut Ui, family: &'static str) {
    if u.family == family {
        return;
    }
    match make_formats(&u.dwrite, family) {
        Ok(formats) => {
            u.formats = formats;
            u.family = family;
            // 字体变了 → 行宽/数值宽度会变，下次布局重新打一次 `settings row_fit`。
            u.layout_log_key = None;
            crate::logline!(
                "settings font family applied family=\"{}\" index={} (hot apply)",
                family,
                family_index(family)
            );
        }
        Err(e) => {
            crate::logline!("settings font family apply failed family=\"{}\": {e}", family);
        }
    }
}

/// A 自测用占位数据：3 个分项 × (1 张卡片 + 3 行)（不含任何真实文案/参数，B 会覆盖）。
pub fn set_placeholder_data() {
    set_project_name("MLand");
    set_sections(vec![
        Section { id: "sec_a", title: "分区一", icon: crate::text::GlyphId::Checklist },
        Section { id: "sec_b", title: "分区二", icon: crate::text::GlyphId::DoubleNote },
        Section { id: "sec_c", title: "分区三", icon: crate::text::GlyphId::Bell },
    ]);
    // 每个分项 1 个卡片标题 + 3 行；四类控件（Slider/Choice/Toggle/Info）都要在占位数据里出现。
    // sec_b 的第 2 行故意放一条 60+ 字符的长路径，用于验收 Info 的中间省略号截断。
    const LONG_PATH: &str = "D:\\Documents\\deepseek-harness\\default-workspace\\island-rs\\target\\release\\mland.log";
    for (sid, base) in [("sec_a", 0), ("sec_b", 1), ("sec_c", 2)] {
        let mut rows = vec![
            Row {
                kind: RowKind::Header,
                label: "示例分组",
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
            Row {
                kind: RowKind::Slider,
                label: "示例滑杆",
                desc: "拖动调整示例数值",
                unit: "px",
                min: 0,
                max: 100,
                step: 1,
                value: 30 + base * 10,
                value_text: "",
                format: RowFormat::Auto,
                options: &[],
                disabled: false,
                choices_disabled: 0,
            },
            Row {
                kind: RowKind::Choice,
                label: "示例选项",
                desc: "点击切换选项",
                unit: "",
                min: 0,
                max: 1,
                step: 1,
                value: 0,
                value_text: "",
                format: RowFormat::Auto,
                options: &["选项甲", "选项乙"],
                disabled: false,
                choices_disabled: 0,
            },
            Row {
                kind: RowKind::Toggle,
                label: "示例开关",
                desc: "点击开关示例",
                unit: "",
                min: 0,
                max: 1,
                step: 1,
                value: base % 2,
                value_text: "",
                format: RowFormat::Auto,
                options: &[],
                disabled: false,
                choices_disabled: 0,
            },
        ];
        if sid == "sec_b" {
            rows[2] = Row {
                kind: RowKind::Info,
                label: "日志路径",
                desc: "诊断日志文件位置",
                unit: "",
                min: 0,
                max: 0,
                step: 1,
                value: 0,
                value_text: LONG_PATH,
                format: RowFormat::Auto,
                options: &[],
                disabled: false,
                choices_disabled: 0,
            };
            rows[3] = Row {
                kind: RowKind::Toggle,
                label: "示例开关",
                desc: "点击开关示例",
                unit: "",
                min: 0,
                max: 1,
                step: 1,
                value: base % 2,
                value_text: "",
                format: RowFormat::Auto,
                options: &[],
                disabled: false,
                choices_disabled: 0,
            };
        }
        set_rows(sid, rows);
    }
    // 回调自测：壳只负责通知；角色 B 会用 on_row_changed 接热生效路径。
    on_row_changed(|sid, i, v| {
        crate::logline!(
            "settings row_changed placeholder section={} index={} value={}",
            sid,
            i,
            v
        );
    });
}

// ---------------------------------------------------------------- 常量

/// 自绘标题行 / 原生窗口标题文字：v0.9.2 起按当前界面语言现取（热切换后由
/// `WM_SETTINGS_REFRESH` 处理器重设原生标题并重绘）。
fn window_title() -> &'static str {
    crate::i18n::t(crate::i18n::K_WINDOW_TITLE)
}

/// 重设原生窗口标题（Alt-Tab/任务栏兜底；自绘标题行由重绘刷新）。
fn update_native_title(hwnd: HWND) {
    let wide: Vec<u16> = window_title().encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR::from_raw(wide.as_ptr()));
    }
}

// ---- v0.23.0：Windows 原生窗口外壳（只换外壳，自绘内容保留）----
/// 默认客户区 DIP（沿用旧设计稿；外层 NC 由 AdjustWindowRectExForDpi 加上）。
pub(crate) const NATIVE_DEFAULT_CLIENT_DIP: (f32, f32) = (1088.0, 672.0);
/// 最小客户区 DIP（WM_GETMINMAXINFO 的 tracking 下限）。
pub(crate) const NATIVE_MIN_CLIENT_DIP: (f32, f32) = (900.0, 600.0);
/// 原生顶层窗口 style / ex-style（测试断言用；open() 也直接用这两个常量）。
pub(crate) const NATIVE_STYLE: WINDOW_STYLE = WS_OVERLAPPEDWINDOW;
pub(crate) const NATIVE_EXSTYLE: WINDOW_EX_STYLE = WS_EX_APPWINDOW;

/// v0.23.0：DWM 圆角（Win11 ROUND）+ 标题栏深色跟随 `u.dark`；失败只忽略（旧系统无此属性）。
fn apply_dwm_theme(hwnd: HWND, dark: bool) {
    unsafe {
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const core::ffi::c_void,
            std::mem::size_of_val(&corner) as u32,
        );
        let dark_i: i32 = if dark { 1 } else { 0 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_i as *const i32 as *const core::ffi::c_void,
            4,
        );
    }
}

// ---- task-24（B 方案）：无边框自绘 squircle 面板 ----
    /// 面板圆角 R（CSS px）；v0.23.1：整面板/左右容器/卡片/导航项统一为 12 DIP（150% 下 18 device px），
    /// 仍为 n=4.6 超椭圆；原生 DWM 外框保持系统 8 DIP（150% 下 12 device px，无法自定义更大）。
    const PANEL_R: f32 = 12.0;
/// 容器相对面板的内缩（CSS px）。
const PANEL_INSET: f32 = 12.0;
/// 自绘标题行高度（CSS px）。
const TITLE_H: f32 = 34.0;
/// 标题文字左内边距（CSS px）。
const TITLE_LEFT: f32 = 20.0;
/// 自绘窗口按钮：32×32，间距 8，距面板右 14（CSS px）。
const BTN_SIZE: f32 = 32.0;
const BTN_GAP: f32 = 8.0;
const BTN_RIGHT: f32 = 14.0;
    /// 容器内部元素的内边距（CSS px）；v0.23.1 起容器圆角直接跟随 PANEL_R=12，不再做 40→28 的内缩派生。
    const CONT_PAD: f32 = 12.0;
/// 右栏容器内分项标题占位高度（CSS px）。
/// v0.10.0：分区标题改 17 DIP bold，占位带 34 DIP（原 40）。
const SECTION_TITLE_H: f32 = 34.0;

// ---- task-39：面板外 Apple 风格投影（参数真源：docs/apple-shadow-spec.md）----
/// 面板四周留白 PAD（CSS px）：客户区 = 面板 + 2*PAD；面板原点 = (PAD, PAD)。
/// 56 CSS @1.5x = 84 device → 窗口 1800×1176 device；窗口边界截断残差 α=0.00134（<2/255）。
const PANEL_PAD: f32 = 56.0;
/// 每层圈数：spec §4 验证 20 圈/层误差 0.0177 已达标；这里取 **40 圈/层**（不改任何阴影参数：
/// dy/blur/density 完全一致），把近似误差降到 0.0059，并让 `α_bottom/α_top(8)` 从 5.39 更贴近
/// 目标 6.2（20 圈时圆环量化使近边上/下比例被压）。圈参数由 spec 真源脚本
/// `render_reference.py --rings 40` 的 `build_ring()` 反解生成（expand CSS px / 每圈 alpha）。
const SHADOW_RINGS: usize = 40;
/// ambient（远场）层：dy=+10 CSS，blur=40 CSS（σ=20），density α=0.12。
const SHADOW_AMBIENT_DY: f32 = 10.0;
const SHADOW_AMBIENT_EXPAND: [f32; SHADOW_RINGS] = [
    -9.0, -7.0, -5.0, -3.0, -1.0, 1.0, 3.0, 5.0, 7.0, 9.0, 11.0, 13.0, 15.0, 17.0, 19.0, 21.0,
    23.0, 25.0, 27.0, 29.0, 31.0, 33.0, 35.0, 37.0, 39.0, 41.0, 43.0, 45.0, 47.0, 49.0, 51.0, 53.0,
    55.0, 57.0, 59.0, 61.0, 63.0, 65.0, 67.0, 69.0,
];
const SHADOW_AMBIENT_ALPHA: [f32; SHADOW_RINGS] = [
    0.004694, 0.004862, 0.004985, 0.005060, 0.005084, 0.005059, 0.004983, 0.004861, 0.004695,
    0.004491, 0.004254, 0.003991, 0.003707, 0.003411, 0.003108, 0.002804, 0.002506, 0.002218,
    0.001944, 0.001687, 0.001450, 0.001235, 0.001041, 0.000869, 0.000718, 0.000588, 0.000476,
    0.000382, 0.000303, 0.000239, 0.000186, 0.000143, 0.000109, 0.000083, 0.000062, 0.000046,
    0.000034, 0.000024, 0.000018, 0.000013,
];
/// key（近场）层：dy=+6 CSS，blur=16 CSS（σ=8），density α=0.50（Apple CGS 窗口默认值）。
const SHADOW_KEY_DY: f32 = 6.0;
const SHADOW_KEY_EXPAND: [f32; SHADOW_RINGS] = [
    -5.5, -4.7, -3.8, -2.9, -1.9, -1.1, -0.1, 0.8, 1.6, 2.5, 3.5, 4.3, 5.2, 6.2, 7.0, 8.0, 8.8,
    9.8, 10.7, 11.6, 12.4, 13.3, 14.2, 15.2, 16.1, 16.9, 17.9, 18.8, 19.6, 20.6, 21.4, 22.4, 23.2,
    24.1, 25.1, 25.9, 26.9, 27.8, 28.6, 29.6,
];
const SHADOW_KEY_ALPHA: [f32; SHADOW_RINGS] = [
    0.027952, 0.029152, 0.029996, 0.030463, 0.030545, 0.030252, 0.029604, 0.028636, 0.027386,
    0.025901, 0.024231, 0.022424, 0.020532, 0.018599, 0.016670, 0.014781, 0.012966, 0.011250,
    0.009654, 0.008192, 0.006874, 0.005702, 0.004675, 0.003788, 0.003034, 0.002400, 0.001876,
    0.001449, 0.001105, 0.000833, 0.000619, 0.000455, 0.000330, 0.000237, 0.000168, 0.000117,
    0.000081, 0.000055, 0.000037, 0.000025,
];

// ---- v0.10.0：右栏「双栏卡片 + 紧凑行高」----------------------------------------
//
// 全部字面 DIP（1 DIP = 1 逻辑像素），不再走 s() 的 ×2.1 设计放大。
// 几何真源：面板 1088×672 DIP；左栏 200 + 间距 16；右容器内宽 824 → 两列 405、列距 14
// → 卡片内宽 377。行高 44（13 DIP 标签 + 11 DIP 描述两行），卡片内边距 14、标题带 22、圆角 16。

/// 卡片内宽（两列布局推导值；文案槽位测试直接引用）。
pub(crate) const CARD_INNER_W: f32 = 377.0;
/// 卡片内行高（标签 + 描述两行）。
pub(crate) const ROW_H: f32 = 44.0;
/// 行标签/描述与右侧控件之间的水平间距。
const LABEL_GAP: f32 = 8.0;
/// 行内两行文字的竖直排版：标签（第一行）与描述（第二行）。
/// 行内容左内缩：给焦点竖条留位（焦点条 2 DIP 在 +3，文字从 +8 开始，互不重叠）。
const ROW_INSET: f32 = 8.0;
const ROW_LABEL_TOP: f32 = 5.0;
const ROW_LABEL_H: f32 = 17.0;
const ROW_DESC_TOP: f32 = 22.0;
const ROW_DESC_H: f32 = 15.0;
/// 卡片：内边距 / 标题带 / 圆角 / 同列卡片间距 / 两列间距。
const CARD_PAD: f32 = 14.0;
const CARD_TITLE_H: f32 = 22.0;
      /// v0.23.1：卡片圆角与面板/容器/导航统一 12 DIP（原 16）。
      const CARD_R: f32 = 12.0;
  /// v0.25.1：卡片阴影（6 层外扩 + y 偏移）参数与**同心**几何；
  /// 半径必须随外扩量同步 `+spread`（旧版 `+spread*0.5` 会让角部光晕向外鼓成「耳朵」，
  /// 与卡片/面板 squircle 轮廓错位）。纯函数便于单测。
  const CARD_SHADOW_LAYERS: usize = 6;
  const CARD_SHADOW_STEP: f32 = 1.6;
  const CARD_SHADOW_DY: f32 = 2.0;
  /// 阴影绘制裁剪窗相对卡片可视区的外扩量（= 容器内边距 CONT_PAD；最大阴影外扩 9.6+2=11.6 DIP 可完整容纳）。
  const CARD_SHADOW_CLIP_PAD: f32 = 12.0;
  /// 第 k 层（0 起）阴影：矩形外扩 spread、圆角 `rad + spread`、整体下移 CARD_SHADOW_DY。
  fn card_shadow_layer(rect: D2D_RECT_F, rad: f32, k: usize) -> (D2D_RECT_F, f32) {
      let spread = (k as f32 + 1.0) * CARD_SHADOW_STEP;
      (
          D2D_RECT_F {
              left: rect.left - spread,
              top: rect.top + CARD_SHADOW_DY - spread,
              right: rect.right + spread,
              bottom: rect.bottom + CARD_SHADOW_DY + spread,
          },
          rad + spread,
      )
  }
  const CARD_GAP: f32 = 14.0;
const COL_GAP: f32 = 14.0;
/// 左栏宽度 / 左右栏容器间距 / 导航项高度与间距 / 选中胶囊圆角 / footer 预留高度。
const LEFT_COL_W: f32 = 200.0;
const LEFT_RIGHT_GAP: f32 = 16.0;
const NAV_ITEM_H: f32 = 44.0;
const NAV_ITEM_GAP: f32 = 6.0;
const NAV_R: f32 = 12.0;
const NAV_FOOTER_H: f32 = 30.0;
/// 控件尺寸（全部贴行右缘；标签槽由 [`label_slot_dip`] 从这些常量推导）。
const VALUE_W: f32 = 56.0; // Slider 数值槽
const VALUE_GAP: f32 = 4.0; // 数值与轨道间距
const TRACK_W: f32 = 140.0; // Slider 轨道
const PILL_W: f32 = 60.0; // Choice 单个胶囊
const PILL_H: f32 = 24.0;
const PILL_GAP: f32 = 4.0;
const TOGGLE_W: f32 = 44.0;
const TOGGLE_H: f32 = 24.0;
  const ACTION_W: f32 = 120.0;
  const ACTION_H: f32 = 26.0;
  /// v0.26.3：ActionPair 单个胶囊宽 / 两个胶囊间距（两按钮并排贴行右缘）。
  const ACTION_PAIR_W: f32 = 84.0;
  const ACTION_PAIR_GAP: f32 = 6.0;
  const INFO_VALUE_W: f32 = 192.0;
/// 鼠标滚轮一格滚动几行（1.8 × 44 = 79.2 DIP/格）。
const WHEEL_ROWS: f32 = 1.8;
/// 滚动条宽度 / 距容器右边缘内距 / 滑块最短长度（v0.10.0：更细更淡）。
const SCROLLBAR_W: f32 = 2.0;
const SCROLLBAR_RIGHT_PAD: f32 = 4.0;
const SCROLLBAR_MIN_H: f32 = 20.0;

// ---- 文案槽位（绘制/命中/测试同源；`settings_content::text_fits_slots` 直接引用）----
/// Slider 数值槽宽。
pub(crate) const VALUE_SLOT_W: f32 = VALUE_W;
/// Info 行 value 槽宽（超长走中间省略）。
pub(crate) const INFO_VALUE_SLOT_W: f32 = INFO_VALUE_W;
  /// Action 行胶囊按钮内可用宽（按钮宽 − 左右各 6 DIP 内边距）。
  pub(crate) const ACTION_TEXT_SLOT_W: f32 = ACTION_W - 12.0;
  /// ActionPair 行单个胶囊内可用宽（每个按钮宽 − 左右各 6 DIP 内边距）。
  pub(crate) const ACTION_PAIR_TEXT_SLOT_W: f32 = ACTION_PAIR_W - 12.0;
/// Choice 胶囊内可用宽（胶囊宽 − 左右各 2 DIP）。
#[cfg(test)]
pub(crate) const PILL_TEXT_SLOT_W: f32 = PILL_W - 4.0;
/// 左栏导航项文字可用宽：item_w(176) − 图标左内距 12 − 图标 20 − 间距 10 − 右内距 8 = 126。
/// （v0.11.0：图标保持 v0.10.1 原样——同一套 `GlyphId` 字形、20 DIP、纯色；槽位与 v0.10.1 相同。）
#[cfg(test)]
pub(crate) const NAV_TEXT_SLOT_W: f32 =
    LEFT_COL_W - 2.0 * CONT_PAD - NAV_ICON_LEFT - NAV_ICON_DIP - NAV_ICON_GAP - 8.0;
/// 卡片标题可用宽（整张卡内宽）。
#[cfg(test)]
pub(crate) const CARD_TITLE_SLOT_W: f32 = CARD_INNER_W;

/// 行内控件本体总宽（不含与标签的 [`LABEL_GAP`]）。
fn control_width(kind: RowKind, options_n: usize) -> f32 {
    match kind {
        RowKind::Slider => VALUE_W + VALUE_GAP + TRACK_W,
        RowKind::Choice => {
            let n = options_n as f32;
            n * PILL_W + (n - 1.0).max(0.0) * PILL_GAP
        }
          RowKind::Toggle => TOGGLE_W,
          RowKind::Action => ACTION_W,
          RowKind::ActionPair => 2.0 * ACTION_PAIR_W + ACTION_PAIR_GAP,
          RowKind::Info => INFO_VALUE_W,
        RowKind::Header => 0.0,
    }
}

/// 行标签槽宽（DIP）：控件从行右缘往左排，标签/描述占剩余宽度（再扣掉行左内缩）。Header 行无槽位（返回 0）。
pub(crate) fn label_slot_dip(kind: RowKind, options_n: usize) -> f32 {
    if kind == RowKind::Header {
        return 0.0;
    }
    (CARD_INNER_W - ROW_INSET - control_width(kind, options_n) - LABEL_GAP).max(0.0)
}

/// 行描述槽宽（DIP）：Info 行的值只占标签行右侧，描述可占满整行；其余行与标签同宽。
pub(crate) fn desc_slot_dip(kind: RowKind, options_n: usize) -> f32 {
    match kind {
        RowKind::Header => 0.0,
        RowKind::Info => CARD_INNER_W - ROW_INSET,
        _ => label_slot_dip(kind, options_n),
    }
}

// ---- v0.4.0（task-31）：滚轮平滑动画 ----
/// 动画定时器：约 60fps。
const SCROLL_TIMER_MS: u32 = 16;
/// 定时器 ID（设置窗只有一个定时器，用完即 KillTimer）。
const SCROLL_TIMER_ID: usize = 1;
/// v0.4.0「恢复默认位置」动作行确认态定时器 ID（第二个定时器：1=滚动，2=动作确认超时）。
const ACTION_TIMER_ID: usize = 2;
/// 动作行确认态超时（ms）：用户明确要求「经过一次确定」；超时/移出/切分项/点别处都自动取消。
const ACTION_CONFIRM_MS: u32 = 3000;
/// 指数平滑系数：每帧收敛剩余距离的 25%。
const SCROLL_EASE_K: f32 = 0.25;
/// 收敛阈值（DIP）：|target-current| < 0.5 → snap。
const SCROLL_SETTLE_EPS: f32 = 0.5;
/// 动画时长上限（ms）：纯 0.25 指数平滑对 311 DIP 的长尾约 23 帧（≈370ms），
/// 这里 250ms 后直接吸附（剩余 <5 DIP，肉眼不可见），保证收敛落在 150–300ms。
const SCROLL_ANIM_MAX_MS: f32 = 250.0;

// ---- v0.11.0 调色板：浅色 / 深色两套（`SettingsPalette`）---------------------------------
//
// 设计口径（macOS 风格：彩色图标 + 精致卡片）：
// - 窗口底 = 顶部淡渐变（window_top → window_bottom）；左栏容器 = sidebar；右栏容器 = panel；
//   卡片 = card_bg + 1 device px 描边 + 轻阴影（深色改用「描边 + 顶部高光」替代可见阴影）；
// - 文字四级：text（主）/ muted（次：描述、组标题、未选胶囊）/ tertiary（只读值、页脚）/
//   disabled（置灰不可操作，WCAG 豁免）；
// - 强调：accent（环/竖条/光标）、accent_text（柔底上的文字）、fill_top→fill_bottom（选中胶囊/
//   确认按钮的白字渐变，白字对比度 ≥4.5）、accent_soft（选中导航柔底/待命动作胶囊）；
// - 分区 5 色：**只用于非图标元素**（右栏分区标题左侧色条 + 卡片标题圆点）；左侧图标保持
//   v0.10.1 的纯色 `GlyphId` 字形（用户最新要求：图标不改动），选中导航胶囊用全局强调色柔底。
// - 对比度表见 `ui_tests::palette_tests` 与 verify/v0111-beauty/REPORT.md（主文字 ≥7、次/三级/
//   accent_text/白字/选中墨色 ≥4.5）。

/// 纯白（白字/白图标/高光叠加用；两套主题共用）。
const C_WHITE: u32 = 0xFFFFFF;
/// 聚焦行左侧竖条宽度（DIP）。
const FOCUS_BAR_W: f32 = 2.0;
/// 左侧导航图标（**保持 v0.10.1 原样**：纯色 `GlyphId` 字形，20 DIP，不换形/不加彩色底片）。
/// 用户最新要求（优先级最高）：「图标不要改动，左侧的图标就用我给出的那个图标，依旧用纯色」。
const NAV_ICON_DIP: f32 = 20.0;
/// 图标左内距（v0.10.1 值：12 DIP）与到文字的间距（10 DIP）。
const NAV_ICON_LEFT: f32 = 12.0;
const NAV_ICON_GAP: f32 = 10.0;
/// 卡片标题前分区色圆点直径（DIP）。
const CARD_DOT_DIP: f32 = 6.0;
/// 右栏分区标题左侧色条（DIP）：宽 4 × 高 18。
const SECTION_BAR_W: f32 = 4.0;
const SECTION_BAR_H: f32 = 18.0;
/// 右栏分区标题相对色条的左移量（DIP）。
const SECTION_TITLE_INDENT: f32 = 12.0;

/// 一个分区的强调配色（5 分区各一组；**只用于非图标元素**：右栏分区标题左侧色条 + 卡片标题圆点）。
/// 图标保持纯色字形，不参与分区色（用户要求：图标不改动、依旧纯色）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SectionAccent {
    /// 分区标题色条渐变上端 / 下端。
    pub tile_top: u32,
    pub tile_bottom: u32,
    /// 卡片标题圆点色。
    pub dot: u32,
}

/// 设置窗调色板（浅色 / 深色两套；`palette(dark)` 取用）。
#[derive(Clone, Copy, Debug)]
#[allow(dead_code)] // 完整 token 表供绘制/单测/报告对账；个别 token 仅测试引用
pub(crate) struct SettingsPalette {
    pub dark: bool,
    /// 窗口底顶部 / 底部（面板 squircle 的淡垂直渐变）。
    pub window_top: u32,
    pub window_bottom: u32,
    /// 面板外轮廓 1 device px 边框。
    pub window_border: u32,
    /// 左/右容器 1 device px 描边。
    pub container_border: u32,
    /// 左栏容器底（侧栏）。
    pub sidebar_bg: u32,
    /// 右栏内容容器底（面板）。
    pub panel_bg: u32,
    /// 分组卡片底 / 描边 / 卡内行分隔线 / 阴影 alpha / 顶部高光 alpha。
    pub card_bg: u32,
    pub card_border: u32,
    pub card_sep: u32,
    pub card_shadow_alpha: f32,
    pub card_highlight_alpha: f32,
    /// 行 hover 底（按动画进度叠加）/ 焦点行底。
    pub row_hover: u32,
    pub row_focus_bg: u32,
    /// 文字四级。
    pub text: u32,
    pub muted: u32,
    pub tertiary: u32,
    pub disabled: u32,
    /// 强调：环/竖条/光标；柔底上的文字；柔底；柔底 hover；白字渐变端点。
    pub accent: u32,
    pub accent_text: u32,
    pub accent_soft: u32,
    pub accent_soft_hover: u32,
    /// 选中导航胶囊 1 device px 描边。
    pub accent_soft_border: u32,
    pub fill_top: u32,
    pub fill_bottom: u32,
    /// 轨道（开关关闭态、滑块未填充段）/ 轨道描边 / 未选胶囊 / 胶囊 hover / 手柄。
    pub track: u32,
    pub track_border: u32,
    pub pill_bg: u32,
    pub pill_hover: u32,
    pub knob: u32,
    pub knob_shadow_alpha: f32,
    /// 左栏未选导航项 hover 底。
    pub nav_hover: u32,
    /// 标题栏最小化 hover / 关闭 hover（含 alpha）。
    pub btn_hover_rgb: u32,
    pub btn_hover_alpha: f32,
    pub close_hover_rgb: u32,
    pub close_hover_alpha: f32,
    /// 滚动条（rgb + 静止/hover alpha）。
    pub scroll_thumb_rgb: u32,
    pub scroll_thumb_alpha: f32,
    pub scroll_thumb_hover_alpha: f32,
    /// 滑块填充渐变 / 开关 ON 渐变。
    pub slider_top: u32,
    pub slider_bottom: u32,
    pub toggle_top: u32,
    pub toggle_bottom: u32,
    /// 5 分区强调色（顺序 = 分区下标：外观/操作习惯/音乐与媒体/通知/系统）。
    pub sections: [SectionAccent; 5],
}

/// 浅色主题（macOS 浅色：冷灰窗口底 + 近白侧栏 + 纯白内容 + 浅灰卡片）。
pub(crate) const PALETTE_LIGHT: SettingsPalette = SettingsPalette {
    dark: false,
    window_top: 0xF5F6FA,
    window_bottom: 0xEFF1F5,
    window_border: 0xCFD3DC,
    container_border: 0xE8EAF0,
    sidebar_bg: 0xF7F7FA,
    panel_bg: 0xFFFFFF,
    card_bg: 0xF7F8FA,
    card_border: 0xE8EAF0,
    card_sep: 0xECEEF2,
    card_shadow_alpha: 0.07,
    card_highlight_alpha: 0.0,
    row_hover: 0xEDF1F7,
    row_focus_bg: 0xFFFFFF,
    text: 0x1D1D1F,
    muted: 0x636366,
    tertiary: 0x6C6C71,
    disabled: 0x86868B,
    accent: 0x0A84FF,
    accent_text: 0x0A63CC,
    accent_soft: 0xE8F2FF,
    accent_soft_hover: 0xDCEBFF,
    accent_soft_border: 0xC4DDFF,
    fill_top: 0x1072DF,
    fill_bottom: 0x0A63CC,
    track: 0xE5E5EA,
    track_border: 0xD9D9DE,
    pill_bg: 0xECEFF3,
    pill_hover: 0xE1E5EB,
    knob: 0xFFFFFF,
    knob_shadow_alpha: 0.18,
    nav_hover: 0xEEF0F5,
    btn_hover_rgb: 0x000000,
    btn_hover_alpha: 0.07,
    close_hover_rgb: 0xFF3B30,
    close_hover_alpha: 0.16,
    scroll_thumb_rgb: 0x000000,
    scroll_thumb_alpha: 0.16,
    scroll_thumb_hover_alpha: 0.28,
    slider_top: 0x2E9BFF,
    slider_bottom: 0x0A84FF,
    toggle_top: 0x2E9BFF,
    toggle_bottom: 0x0A84FF,
    sections: [
        SectionAccent { tile_top: 0x2E9BFF, tile_bottom: 0x0A6FE0, dot: 0x2E9BFF },
        SectionAccent { tile_top: 0x8A6BFF, tile_bottom: 0x5B3FE0, dot: 0x8A6BFF },
        SectionAccent { tile_top: 0xF54A6B, tile_bottom: 0xD9264F, dot: 0xF54A6B },
        SectionAccent { tile_top: 0xE87700, tile_bottom: 0xD06A00, dot: 0xE87700 },
        SectionAccent { tile_top: 0x22A947, tile_bottom: 0x168A36, dot: 0x22A947 },
    ],
};

/// 深色主题（macOS 深色：近黑窗口底 + 炭灰侧栏/内容 + 亮一档卡片 + 高光上边）。
pub(crate) const PALETTE_DARK: SettingsPalette = SettingsPalette {
    dark: true,
    window_top: 0x1E1E22,
    window_bottom: 0x19191C,
    window_border: 0x42424A,
    container_border: 0x34343A,
    sidebar_bg: 0x1F1F23,
    panel_bg: 0x26262A,
    card_bg: 0x2E2E33,
    card_border: 0x3A3A40,
    card_sep: 0x38383E,
    card_shadow_alpha: 0.30,
    card_highlight_alpha: 0.06,
    row_hover: 0x35353B,
    row_focus_bg: 0x3A3A42,
    text: 0xF5F5F7,
    muted: 0xA1A1A6,
    tertiary: 0x9E9EA3,
    disabled: 0x7A7A80,
    accent: 0x409CFF,
    accent_text: 0x7FBFFF,
    accent_soft: 0x23364F,
    accent_soft_hover: 0x2B4260,
    accent_soft_border: 0x35557A,
    fill_top: 0x1F6FE0,
    fill_bottom: 0x1459C4,
    track: 0x3A3A40,
    track_border: 0x4A4A52,
    pill_bg: 0x37373D,
    pill_hover: 0x43434A,
    knob: 0xFFFFFF,
    knob_shadow_alpha: 0.45,
    nav_hover: 0x2A2A2F,
    btn_hover_rgb: 0xFFFFFF,
    btn_hover_alpha: 0.09,
    close_hover_rgb: 0xFF453A,
    close_hover_alpha: 0.24,
    scroll_thumb_rgb: 0xFFFFFF,
    scroll_thumb_alpha: 0.22,
    scroll_thumb_hover_alpha: 0.38,
    slider_top: 0x5FB0FF,
    slider_bottom: 0x2F8AF0,
    toggle_top: 0x5FB0FF,
    toggle_bottom: 0x2F8AF0,
    sections: [
        SectionAccent { tile_top: 0x2E9BFF, tile_bottom: 0x0A6FE0, dot: 0x2E9BFF },
        SectionAccent { tile_top: 0x8A6BFF, tile_bottom: 0x5B3FE0, dot: 0x8A6BFF },
        SectionAccent { tile_top: 0xF54A6B, tile_bottom: 0xD9264F, dot: 0xF54A6B },
        SectionAccent { tile_top: 0xE87700, tile_bottom: 0xD06A00, dot: 0xE87700 },
        SectionAccent { tile_top: 0x22A947, tile_bottom: 0x168A36, dot: 0x22A947 },
    ],
};

/// 取有效调色板：`true` = 深色。纯函数（单测/绘制同源）。
pub(crate) fn palette(dark: bool) -> &'static SettingsPalette {
    if dark {
        &PALETTE_DARK
    } else {
        &PALETTE_LIGHT
    }
}

/// 分区强调色：按分区下标取（5 色循环；占位数据/未来分区也稳定）。
pub(crate) fn section_accent(pal: &SettingsPalette, section_index: usize) -> &SectionAccent {
    &pal.sections[section_index % pal.sections.len()]
}

// ---- v0.11.0 控件过渡动效（轻量动画引擎）-----------------------------------------------
//
// 设计要点：
// - 只做「轻量过渡」（120–160ms）：hover 淡入、按压缩放、开关滑块、Choice 选中、滑块拖动放大；
// - 生命周期：只在有活动 tween 时跑 16ms 定时器（`ANIM_TIMER_ID=3`），全部收敛后立即 KillTimer
//   并记 `settings anim settled … timer=off`（静止时 0 定时器，不空转）；
// - 命中/落盘完全不走动画：`hit_row_at`/`value_from_x`/`set_row_value`/`emit_change` 仍用最终布局
//   与最终值，动画只改绘制变换/透明度；
// - 结束态 = 静态：`t≥dur` 时值精确吸附 `to`；toggle 结束=`row.value`、choice 结束 `t=1/scale=1`
//   走静态分支、press/drag 归 0、hover 收敛到 1.0（同位置静态参考一致）；
// - 减少动画：`SPI_GETCLIENTAREAANIMATION == 0` 时所有 tween 直接落终态（不起定时器），
//   滚动动画也直接吸附（见 `ensure_scroll_anim`）。

/// 动效定时器 tick（约 60fps）。
const ANIM_TICK_MS: u32 = 16;
/// 动效定时器 ID（1=滚动、2=动作确认、3=控件动效）。
const ANIM_TIMER_ID: usize = 3;
const ANIM_HOVER_MS: u32 = 120;
const ANIM_PRESS_DOWN_MS: u32 = 80;
const ANIM_PRESS_UP_MS: u32 = 120;
const ANIM_TOGGLE_MS: u32 = 140;
const ANIM_CHOICE_MS: u32 = 150;
/// v0.11.0 液态玻璃滑块头：按压缩放 spring（ease-out-back 轻微过冲）170ms / 松开回弹 180ms。
const SLIDER_PRESS_DOWN_MS: u32 = 170;
const SLIDER_PRESS_UP_MS: u32 = 180;
/// 按压缩放幅度（Action 0.97；Choice 胶囊同样 0.96；滑块/开关手柄按各自公式）。
const PRESS_SCALE_ACTION: f32 = 0.97;
const PRESS_SCALE_PILL: f32 = 0.96;
/// 开关手柄 hover 放大 / 按下微缩（相乘：hover 1.06 × press 0.90 ≈ 0.954）。
const TOGGLE_HOVER_SCALE: f32 = 0.06;
const TOGGLE_PRESS_SCALE: f32 = 0.10;

/// 当前 DPI 缩放 ×1000（150% → 1500）。
static SCALE_MILLI: AtomicU32 = AtomicU32::new(1500);

fn dpi_scale() -> f32 {
    SCALE_MILLI.load(Ordering::Relaxed) as f32 / 1000.0
}

// ---------------------------------------------------------------- 超椭圆几何（task-20：接入 settings_shape）
//
// 设置窗的容器/内部元素/行卡片统一用指数 n=4.6 的超椭圆圆角矩形：
// 点序列全部来自 `settings_shape::superellipse_rect_path`（纯数学模块，32 段/角），
// 这里只负责把点喂给 D2D 的 PathGeometry Sink，不重写形状数学。

/// 用 `settings_shape::superellipse_rect_path` 的点序列构建 D2D 路径（闭合）。
fn superellipse_geometry(
    factory: &ID2D1Factory,
    rect: D2D_RECT_F,
    radius: f32,
) -> Option<ID2D1Geometry> {
    superellipse_geometry_corners(factory, rect, [radius; 4])
}

/// 四角独立半径版本（顺序：[右上, 右下, 左下, 左上]）。
/// 贴到窗口边缘的那两个底角传 0，交给 Windows 的窗口圆角去裁。
fn superellipse_geometry_corners(
    factory: &ID2D1Factory,
    rect: D2D_RECT_F,
    radii: [f32; 4],
) -> Option<ID2D1Geometry> {
    let spec = ShapeSpec {
        rect: (rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top),
        radius: radii[0],
        exponent: SETTINGS_EXPONENT,
    };
    let pts = if radii[0] == radii[1] && radii[1] == radii[2] && radii[2] == radii[3] {
        superellipse_rect_path(&spec, 32)
    } else {
        superellipse_rect_path_corners(&spec, 32, radii)
    };
    if pts.len() < 4 {
        return None;
    }
    let geo: ID2D1PathGeometry = unsafe { factory.CreatePathGeometry() }.ok()?;
    let sink: ID2D1GeometrySink = unsafe { geo.Open() }.ok()?;
    unsafe {
        let first = pts[0];
        sink.BeginFigure(Vector2 { X: first.0, Y: first.1 }, D2D1_FIGURE_BEGIN_FILLED);
        for p in &pts[1..] {
            sink.AddLine(Vector2 { X: p.0, Y: p.1 });
        }
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        if sink.Close().is_err() {
            return None;
        }
    }
    geo.cast::<ID2D1Geometry>().ok()
}

/// Win11 原生面板：圆角 + 浅色标题栏 + 标题栏跟随面板底色（不支持则日志说明）。

// ---------------------------------------------------------------- 布局

struct Layout {
    w: f32,
    h: f32,
    /// 面板（整窗）squircle 圆角，CSS px。
    panel_r: f32,
    /// 自绘标题行高度。
    title_h: f32,
    left_cont: D2D_RECT_F,
    right_cont: D2D_RECT_F,
    /// 高亮/选中态在容器内的内边距（CSS px）。
    cont_pad: f32,
    item_x: f32,
    item_w: f32,
    item_h: f32,
    item_gap: f32,
    row_x: f32,
    row_w: f32,
    row_h: f32,
    row_gap: f32,
    /// 右栏容器内分项标题区域高度。
    section_title_h: f32,
    /// 参数行可视区（行绘制裁剪 + 命中测试都限制在这里；DIP）。
    row_view: D2D_RECT_F,
    /// 当前分项的纵向滚动偏移（DIP，0..=rows.scroll_max）。
    row_scroll: f32,
    /// v0.10.0：分组卡片矩形（已含滚动偏移）。
    cards: Vec<CardBox>,
    /// v0.10.0：每行矩形（已含滚动偏移；Header 行 = 卡片标题带）。
    row_rects: Vec<D2D_RECT_F>,
    /// 行区度量（行高/间距/内容高/可视高/最大滚动量）。
    rows: RowMetrics,
    /// 自绘标题行按钮（CSS/DIP）。
    min_btn: D2D_RECT_F,
    close_btn: D2D_RECT_F,
}

/// v0.10.0：一张分组卡片。
#[derive(Clone, Debug)]
struct CardBox {
    /// 0 = 左列 / 1 = 右列。
    #[cfg_attr(not(test), allow(dead_code))]
    col: usize,
    /// 卡片标题（Header 显示行下标）；无 Header 的防御数据为 None（卡内无标题带）。
    header: Option<usize>,
    /// 卡内真实行的显示下标区间 `first..end`。
    first: usize,
    end: usize,
    /// 卡片矩形（已含当前滚动偏移；DIP）。
    rect: D2D_RECT_F,
}

/// 卡片总高：上下内边距 + 标题带（有 Header 时）+ n 行。
fn card_height(has_header: bool, rows_n: usize) -> f32 {
    let title = if has_header { CARD_TITLE_H } else { 0.0 };
    CARD_PAD * 2.0 + title + rows_n as f32 * ROW_H
}

/// 右栏行区度量：纯几何，不依赖 Ui，便于单元测试滚动数学。
#[derive(Clone, Copy, Debug, Default)]
struct RowMetrics {
    row_h: f32,
    row_gap: f32,
    content_h: f32,
    view_h: f32,
    scroll_max: f32,
}

/// 边界钳制：0 ≤ offset ≤ max(0, content_h - view_h)。
fn clamp_scroll(offset: f32, scroll_max: f32) -> f32 {
    if scroll_max <= 0.0 {
        0.0
    } else {
        offset.clamp(0.0, scroll_max)
    }
}

/// 布局入口（单元测试用）：按行数据（含 Header）计算双栏卡片几何。
#[cfg(test)]
fn layout(dip_w: f32, dip_h: f32, rows: &[Row], scroll: f32) -> Layout {
    layout_rows(dip_w, dip_h, rows, scroll)
}

/// v0.10.0 实际布局：右栏 = **双栏分组卡片**。
///
/// - 每个 `RowKind::Header` 行开启一张新卡片（卡片标题），其后连续的非 Header 行是卡内行；
/// - 卡片高度 = `CARD_PAD*2 + CARD_TITLE_H + n*ROW_H`；
/// - **两列均衡**：按组顺序把卡片放进当前累计高度较小的列（平局放左列），列内保持组顺序；
/// - 行矩形（`row_rects`）与卡片矩形（`cards`）在构造时已减滚动偏移，绘制/命中/滚动条共用。
fn layout_rows(dip_w: f32, dip_h: f32, rows: &[Row], scroll: f32) -> Layout {
    let inset = PANEL_INSET;
    // v0.23.0：原生标题栏由 Windows 提供；自绘内容不再留标题行（title_h=0）。
    let title_h = 0.0f32;
    let content_top = title_h + inset; // 原生外壳：内容顶 = PANEL_INSET 12
    let content_bottom = dip_h - inset;
    let left_cont = D2D_RECT_F {
        left: inset,
        top: content_top,
        right: inset + LEFT_COL_W,
        bottom: content_bottom,
    };
    let right_cont = D2D_RECT_F {
        left: left_cont.right + LEFT_RIGHT_GAP,
        top: content_top,
        right: dip_w - inset,
        bottom: content_bottom,
    };
    let cont_pad = CONT_PAD;
    let row_x = right_cont.left + cont_pad;
    let row_w = (right_cont.right - right_cont.left) - 2.0 * cont_pad;
    // 分项标题占 SECTION_TITLE_H，其下到容器底部内边距之间就是卡片区可视窗口。
    let row_view = D2D_RECT_F {
        left: row_x,
        top: right_cont.top + cont_pad + SECTION_TITLE_H,
        right: row_x + row_w,
        bottom: right_cont.bottom - cont_pad,
    };
    let col_w = ((row_w - COL_GAP) * 0.5).max(80.0);
    let view_h = (row_view.bottom - row_view.top).max(0.0);

    // ---- 1) 按 Header 切卡：`(header 下标, first, end)` ----
    let mut spans: Vec<(Option<usize>, usize, usize)> = Vec::new();
    let mut cur: Option<(Option<usize>, usize)> = None;
    for (i, row) in rows.iter().enumerate() {
        if row.kind == RowKind::Header {
            if let Some((h, first)) = cur.take() {
                spans.push((h, first, i));
            }
            cur = Some((Some(i), i + 1));
        } else if cur.is_none() {
            // 防御：首个 Header 之前的行归入隐式卡（无标题带）。
            cur = Some((None, i));
        }
    }
    if let Some((h, first)) = cur.take() {
        spans.push((h, first, rows.len()));
    }

    // ---- 2) 列分配：列高均衡（最优子集；组数 > 12 时退化为贪心最短列）----
    //
    // 评分字典序：① 较高列高度最小 ② 两列高度差最小 ③ 首选首张卡在左列（稳定、自然阅读起点）。
    // 列内保持组顺序；这样「系统」3 组（1/1/5 行）不会被贪心算法堆成 378 vs 94，
    // 而是 270 vs 202 的均衡两列。
    let heights: Vec<f32> = spans
        .iter()
        .map(|&(header, first, end)| card_height(header.is_some(), end.saturating_sub(first)))
        .collect();
    let n_cards = heights.len();
    let column_of: Vec<usize> = if n_cards <= 12 {
        let mut best_key = (f32::INFINITY, f32::INFINITY, 1.0f32);
        let mut best_mask = 0u32;
        for mask in 0u32..(1u32 << n_cards) {
            let mut h = [0.0f32; 2];
            let mut count = [0u32; 2];
            for (i, &ch) in heights.iter().enumerate() {
                let col = if mask & (1 << i) != 0 { 0 } else { 1 };
                h[col] += ch + if count[col] > 0 { CARD_GAP } else { 0.0 };
                count[col] += 1;
            }
            let max_h = h[0].max(h[1]);
            let diff = (h[0] - h[1]).abs();
            // ③ 首张卡在左列 = 0，否则 1。
            let starts_left = if mask & 1 == 0 { 1.0 } else { 0.0 };
            let key = (max_h, diff, starts_left);
            if key < best_key {
                best_key = key;
                best_mask = mask;
            }
        }
        (0..n_cards)
            .map(|i| if best_mask & (1 << i) != 0 { 0 } else { 1 })
            .collect()
    } else {
        // 防御：组数过多时贪心最短列（O(n)，结果仍确定）。
        let mut h = [0.0f32; 2];
        let mut out = Vec::with_capacity(n_cards);
        for &ch in &heights {
            let col = if h[0] <= h[1] { 0 } else { 1 };
            h[col] += ch + CARD_GAP;
            out.push(col);
        }
        out
    };
    let mut col_heights = [0.0f32; 2];
    let mut placed: Vec<(usize, f32)> = Vec::with_capacity(spans.len());
    for (i, &col) in column_of.iter().enumerate() {
        let y = if col_heights[col] <= 0.0 { 0.0 } else { col_heights[col] + CARD_GAP };
        placed.push((col, y));
        col_heights[col] = y + heights[i];
    }
    let content_h = col_heights[0].max(col_heights[1]);
    let rows_metrics = RowMetrics {
        row_h: ROW_H,
        row_gap: 0.0,
        content_h,
        view_h,
        scroll_max: (content_h - view_h).max(0.0),
    };
    let row_scroll = clamp_scroll(scroll, rows_metrics.scroll_max);

    // ---- 3) 卡片/行矩形（含滚动偏移）----
    let empty = D2D_RECT_F { left: 0.0, top: 0.0, right: 0.0, bottom: 0.0 };
    let mut cards: Vec<CardBox> = Vec::with_capacity(spans.len());
    let mut row_rects: Vec<D2D_RECT_F> = vec![empty; rows.len()];
    for (span_i, &(header, first, end)) in spans.iter().enumerate() {
        let (col, y) = placed[span_i];
        let n = end.saturating_sub(first);
        let x = row_view.left + col as f32 * (col_w + COL_GAP);
        let top = row_view.top + y - row_scroll;
        let rect = D2D_RECT_F {
            left: x,
            top,
            right: x + col_w,
            bottom: top + card_height(header.is_some(), n),
        };
        if let Some(h) = header {
            row_rects[h] = D2D_RECT_F {
                left: x + CARD_PAD,
                top: top + CARD_PAD,
                right: x + col_w - CARD_PAD,
                bottom: top + CARD_PAD + CARD_TITLE_H,
            };
        }
        let rows_top = top + CARD_PAD + if header.is_some() { CARD_TITLE_H } else { 0.0 };
        for (k, i) in (first..end).enumerate() {
            let ry = rows_top + k as f32 * ROW_H;
            row_rects[i] =
                D2D_RECT_F { left: x + CARD_PAD, top: ry, right: x + col_w - CARD_PAD, bottom: ry + ROW_H };
        }
        cards.push(CardBox { col, header, first, end, rect });
    }

    // v0.23.0：不再有自绘最小化/关闭按钮；给一个永不命中的哨兵矩形（避免 (0,0) 误命中）。
    let (min_btn, close_btn) = if title_h > 0.0 {
        let close_left = dip_w - BTN_RIGHT - BTN_SIZE;
        let btn_top = (title_h - BTN_SIZE) * 0.5;
        (
            D2D_RECT_F {
                left: close_left - BTN_GAP - BTN_SIZE,
                top: btn_top,
                right: close_left - BTN_GAP,
                bottom: btn_top + BTN_SIZE,
            },
            D2D_RECT_F {
                left: close_left,
                top: btn_top,
                right: close_left + BTN_SIZE,
                bottom: btn_top + BTN_SIZE,
            },
        )
    } else {
        let off = D2D_RECT_F { left: -10000.0, top: -10000.0, right: -9999.0, bottom: -9999.0 };
        (off, off)
    };
    Layout {
        w: dip_w,
        h: dip_h,
        panel_r: PANEL_R,
        title_h,
        left_cont,
        right_cont,
        cont_pad,
        item_x: left_cont.left + cont_pad,
        item_w: (left_cont.right - left_cont.left) - 2.0 * cont_pad,
        item_h: NAV_ITEM_H,
        item_gap: NAV_ITEM_GAP,
        row_x,
        row_w,
        row_h: rows_metrics.row_h,
        row_gap: rows_metrics.row_gap,
        section_title_h: SECTION_TITLE_H,
        row_view,
        row_scroll,
        cards,
        row_rects,
        rows: rows_metrics,
        min_btn,
        close_btn,
    }
}

fn item_rect(l: &Layout, i: usize) -> D2D_RECT_F {
    let top = l.left_cont.top + l.cont_pad + i as f32 * (l.item_h + l.item_gap);
    D2D_RECT_F { left: l.item_x, top, right: l.item_x + l.item_w, bottom: top + l.item_h }
}

/// 行矩形（已含当前滚动偏移；调用方再按 `row_view` 裁剪/命中）。
///
/// v0.10.0：行 y/高由卡片布局预计算（`row_rects`）；Header 行的矩形 = 卡片标题带。
fn row_rect(l: &Layout, i: usize) -> D2D_RECT_F {
    match l.row_rects.get(i) {
        Some(rect) => *rect,
        // 兜底（理论上不会走到）：按统一行高估算，保证不 panic。
        None => {
            let top = l.row_view.top + i as f32 * (l.row_h + l.row_gap) - l.row_scroll;
            D2D_RECT_F { left: l.row_x, top, right: l.row_x + l.row_w, bottom: top + l.row_h }
        }
    }
}

/// 导航项与底部 footer 之间保留的间距（DIP）。
const NAV_FOOTER_GAP: f32 = 10.0;

/// 左侧导航项几何自适应：分区变多时把行高**只缩小不放大**，保证全部项落在 footer 之上。
///
/// v0.10.0：基准行高 44 DIP（原 `s(56)`≈78.4）；下限 28 DIP；底部预留 footer 30 + 间距 10。
/// 5 个分区时 fit ≥ 44 → 行高不动（44 DIP）。
fn adapt_nav_items(l: &mut Layout, sections_n: usize) {
    if sections_n == 0 {
        return;
    }
    let n = sections_n as f32;
    let avail = (l.left_cont.bottom - NAV_FOOTER_H - NAV_FOOTER_GAP)
        - (l.left_cont.top + l.cont_pad);
    let fit = (avail - (n - 1.0) * l.item_gap) / n;
    let min_h = 28.0f32;
    l.item_h = l.item_h.min(fit.max(min_h));
}

/// 左栏导航命中：坐标落在第几个分区导航项上（0..sections_n；未命中 None）。
///
/// 绘制/命中都走同一个 [`item_rect`]（已含 v0.6.3 自适应行高），保证「看到哪一项就点到哪一项」。
fn section_at(l: &Layout, sections_n: usize, x: f32, y: f32) -> Option<usize> {
    (0..sections_n).find(|&i| inside(item_rect(l, i), x, y))
}

/// v0.6.3：切分区时把目标分区的滚动位置**重置到顶**（当前值与目标值都归零）。
///
/// 需求：「切换导航时右侧只显示该分区的行、滚动位置重置到顶」。调用前壳会先
/// [`scroll_snap_all`] 收掉旧分区的滚动动画（timer 已停），这里再把目标分区归零即可。
fn reset_section_scroll_to_top(u: &mut Ui, section: usize) {
    if let Some(t) = u.scroll_target.get_mut(section) {
        *t = 0.0;
    }
    if let Some(c) = u.scroll_current.get_mut(section) {
        *c = 0.0;
    }
}

/// 命中测试：把 (x,y) 映射到行号（**已减滚动偏移**；视区外返回 None）。
/// 绘制与命中都走同一个 row_rect + row_scroll，保证「看到哪一行就点到哪一行」。
fn hit_row_at(l: &Layout, rows_n: usize, x: f32, y: f32) -> Option<usize> {
    if !inside(l.row_view, x, y) {
        return None;
    }
    (0..rows_n).find(|&i| inside(row_rect(l, i), x, y))
}

/// 细滚动条滑块矩形（仅内容超出时返回；长度按 view/content 比例）。
fn scroll_thumb(l: &Layout) -> Option<D2D_RECT_F> {
    if l.rows.scroll_max <= 0.5 || l.rows.content_h <= 0.0 || l.rows.view_h <= 0.0 {
        return None;
    }
    let w = SCROLLBAR_W;
    let track_h = l.rows.view_h;
    let ratio = (l.rows.view_h / l.rows.content_h).clamp(0.0, 1.0);
    let min_h = SCROLLBAR_MIN_H.min(track_h);
    let thumb_h = (track_h * ratio).clamp(min_h, track_h);
    let travel = (track_h - thumb_h).max(0.0);
    let t = if l.rows.scroll_max > 0.0 {
        (l.row_scroll / l.rows.scroll_max).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let top = l.row_view.top + travel * t;
    let right = l.right_cont.right - SCROLLBAR_RIGHT_PAD;
    Some(D2D_RECT_F { left: right - w, top, right, bottom: top + thumb_h })
}

/// 面板 squircle 命中测试（CSS/DIP 坐标）：四角为 n=4.6 超椭圆。
fn panel_contains(l: &Layout, x: f32, y: f32) -> bool {
    if x < 0.0 || y < 0.0 || x > l.w || y > l.h {
        return false;
    }
    let r = l.panel_r;
    let cx = x.clamp(r, l.w - r);
    let cy = y.clamp(r, l.h - r);
    let dx = (x - cx).abs() / r;
    let dy = (y - cy).abs() / r;
    dx.powf(SETTINGS_EXPONENT) + dy.powf(SETTINGS_EXPONENT) <= 1.0
}

/// 面板 squircle 的 D2D 路径（整块面板）。
fn panel_geometry(factory: &ID2D1Factory, dip_w: f32, dip_h: f32) -> Option<ID2D1Geometry> {
    superellipse_geometry(factory, r(0.0, 0.0, dip_w, dip_h), PANEL_R)
}

/// 面板外轮廓描边宽度（task-36）：固定 **1 device px**（发丝线），换算成 DIP。
/// `1.0/scale * scale == 1.0` 对任意 dpiScale（1.0/1.25/1.5/2.0/2.5/3.0…）都成立。
fn panel_border_width(scale: f32) -> f32 {
    1.0 / scale.max(0.01)
}

/// 边框描边路径几何（DIP）：返回 (路径中心矩形, 圆角, 线宽)。
///
/// 路径中心 = 面板矩形**内缩半个线宽（0.5 device px）**，1 device px 描边外沿正好贴面板轮廓；
/// 抗锯齿（PER_PRIMITIVE）下外沿最多产生 <0.5 device px 的亚像素 alpha，不会出现实色污染。
fn panel_border_stroke(dip_w: f32, dip_h: f32, scale: f32) -> (D2D_RECT_F, f32, f32) {
    let bw = panel_border_width(scale);
    let inset = bw * 0.5;
    let rect = D2D_RECT_F {
        left: inset,
        top: inset,
        right: dip_w - inset,
        bottom: dip_h - inset,
    };
    let rad = (PANEL_R - inset).max(0.0);
    (rect, rad, bw)
}

// ---------------------------------------------------------------- 面板外投影（task-39）

/// 8×8 Bayer 阈值（0..63）：阴影 alpha 的 1 LSB ordered dither（spec §5）。
const BAYER8: [[u8; 8]; 8] = [
    [0, 32, 8, 40, 2, 34, 10, 42],
    [48, 16, 56, 24, 50, 18, 58, 26],
    [12, 44, 4, 36, 14, 46, 6, 38],
    [60, 28, 52, 20, 62, 30, 54, 22],
    [3, 35, 11, 43, 1, 33, 9, 41],
    [51, 19, 59, 27, 49, 17, 57, 25],
    [15, 47, 7, 39, 13, 45, 5, 37],
    [63, 31, 55, 23, 61, 29, 53, 21],
];

/// 一层阴影的 40 圈参数（CSS px；由 spec 真源脚本 `build_ring` 反解，阴影参数不变）。
struct ShadowLayer {
    dy: f32,
    expands: &'static [f32; SHADOW_RINGS],
    alphas: &'static [f32; SHADOW_RINGS],
}

const SHADOW_LAYERS: [ShadowLayer; 2] = [
    ShadowLayer {
        dy: SHADOW_AMBIENT_DY,
        expands: &SHADOW_AMBIENT_EXPAND,
        alphas: &SHADOW_AMBIENT_ALPHA,
    },
    ShadowLayer {
        dy: SHADOW_KEY_DY,
        expands: &SHADOW_KEY_EXPAND,
        alphas: &SHADOW_KEY_ALPHA,
    },
];

/// 单层阴影的预计算：每圈 `T=(r+e)^n`（device）、α、以及"从该圈到最外圈的 (1-α) 连乘"，
/// 外加 device 空间的 dx^n/dy^n 查找表（2×2 子采样各一张）。
struct ShadowLayerTable {
    /// 每圈阈值 T 升序：子样本 `dx^n+dy^n <= T` ⇔ 落在该圈形状内。
    ts: Vec<f32>,
    /// 与 ts 对齐的圈 alpha。
    alphas: Vec<f32>,
    /// suffix_full[i] = Π_{j>=i}(1-α_j)：m=1 的整圈部分可 O(1) 取乘积。
    suffix_full: Vec<f32>,
    /// dxn[x * 2 + ox_idx] = dx^n（x 为 device 像素列，ox 子采样 0.25/0.75）。
    dxn: Vec<f32>,
    /// dyn_v[y * 2 + oy_idx] = dy^n（y 为 device 像素行）。
    dyn_v: Vec<f32>,
}

/// device 空间 dx^n / dy^n 查找表（2×2 子采样各一张）。`dy_dev` 是该层遮罩的垂直偏移；
/// 形状是 **squircle**（rect + 圆角 r，与面板同一套超椭圆），不是矩形。
fn axis_dn(
    dev_w: usize,
    dev_h: usize,
    pad: f32,
    pw: f32,
    ph: f32,
    r: f32,
    dy_dev: f32,
) -> (Vec<f32>, Vec<f32>) {
    let n = SETTINGS_EXPONENT;
    // 角心 = 遮罩原点 + r（水平 dx=0，垂直 dy_dev）。
    let ox0 = pad;
    let oy0 = pad + dy_dev;
    let cx0 = ox0 + r;
    let cx1 = ox0 + pw - r;
    let cy0 = oy0 + r;
    let cy1 = oy0 + ph - r;
    let mut dxn = vec![0.0f32; dev_w * 2];
    for x in 0..dev_w {
        for (oi, os) in [0.25f32, 0.75f32].iter().enumerate() {
            let xs = x as f32 + os;
            let dx = if xs < cx0 {
                cx0 - xs
            } else if xs > cx1 {
                xs - cx1
            } else {
                0.0
            };
            dxn[x * 2 + oi] = dx.powf(n);
        }
    }
    let mut dyn_v = vec![0.0f32; dev_h * 2];
    for y in 0..dev_h {
        for (oi, os) in [0.25f32, 0.75f32].iter().enumerate() {
            let ys = y as f32 + os;
            let dy = if ys < cy0 {
                cy0 - ys
            } else if ys > cy1 {
                ys - cy1
            } else {
                0.0
            };
            dyn_v[y * 2 + oi] = dy.powf(n);
        }
    }
    (dxn, dyn_v)
}

fn shadow_layer_table(
    lay: &ShadowLayer,
    dev_w: usize,
    dev_h: usize,
    pad: f32,
    pw: f32,
    ph: f32,
    r: f32,
    scale: f32,
) -> ShadowLayerTable {
    let n = SETTINGS_EXPONENT;
    let (dxn, dyn_v) = axis_dn(dev_w, dev_h, pad, pw, ph, r, lay.dy * scale);
    // 圈按 e 升序（表格本身升序），阈值 T=(r+e*scale)^n 也升序。
    let mut ts = Vec::with_capacity(SHADOW_RINGS);
    let mut alphas = Vec::with_capacity(SHADOW_RINGS);
    for i in 0..SHADOW_RINGS {
        let a = lay.alphas[i];
        if a <= 0.0 {
            continue;
        }
        let re = (r + lay.expands[i] * scale).max(0.0);
        ts.push(re.powf(n));
        alphas.push(a);
    }
    let mut suffix_full = vec![1.0f32; ts.len() + 1];
    for i in (0..ts.len()).rev() {
        suffix_full[i] = suffix_full[i + 1] * (1.0 - alphas[i]);
    }
    ShadowLayerTable { ts, alphas, suffix_full, dxn, dyn_v }
}

/// 按 spec §4 方案 A 的圈近似模型（40 圈/层），在 **CPU** 上生成整块阴影 alpha 场（预乘黑 BGRA）。
///
/// 为什么用 CPU 而不是 D2D 逐圈填充：`ID2D1DCRenderTarget` 上 40 次几何填充的 AA 覆盖率
/// 与 spec 的 2×2 超采样 mask 模型有系统性偏差（实测 4 个验收点超 ±0.02）；CPU 直接复用
/// spec 的 mask 模型（2×2 超采样 + source-over 合成 + 1 LSB ordered dither）才能逐点对齐。
/// 只算一次（尺寸/DPI 变化才重建）。
fn build_shadow_bgra(
    dev_w: i32,
    dev_h: i32,
    scale: f32,
    dip_w: f32,
    dip_h: f32,
) -> Vec<u8> {
    let w = dev_w.max(1) as usize;
    let h = dev_h.max(1) as usize;
    let mut data = vec![0u8; w * h * 4]; // 预乘黑：RGB=0，A=alpha
    let pad = PANEL_PAD * scale;
    let pw = dip_w * scale;
    let ph = dip_h * scale;
    let r = PANEL_R * scale;
    let n = SETTINGS_EXPONENT;
    let tables: Vec<ShadowLayerTable> = SHADOW_LAYERS
        .iter()
        .map(|lay| shadow_layer_table(lay, w, h, pad, pw, ph, r, scale))
        .collect();
    // task-41：阴影必须按 **squircle 遮罩** 覆盖整个窗口（面板矩形内的角部镂空区也要有阴影），
    // 不能只在"面板矩形之外"生成——否则圆角外会留一块直角空洞。
    // 只跳过"4 个子样本都完全落在面板 squircle 内"的像素（那些随后会被不透明面板完全盖住）。
    let (panel_dxn, panel_dyn) = axis_dn(w, h, pad, pw, ph, r, 0.0);
    let rn = r.powf(n);
    let mut compose_px = |x: usize, y: usize| {
        // 面板内（完全被面板盖住）→ 阴影不可见，直接 0。
        {
            let dx0 = panel_dxn[x * 2];
            let dx1 = panel_dxn[x * 2 + 1];
            let dy0 = panel_dyn[y * 2];
            let dy1 = panel_dyn[y * 2 + 1];
            if dx0 + dy0 <= rn
                && dx0 + dy1 <= rn
                && dx1 + dy0 <= rn
                && dx1 + dy1 <= rn
            {
                return;
            }
        }
        // 总体合成 = 1 - Π_rings (1 - α_i·m_i)（同色 source-over 连乘式）；
        // 圈按 e 升序且互相嵌套：对每个子样本，覆盖的圈是一段后缀。
        let mut prod = 1.0f32;
        for t in tables.iter() {
            let dx0 = t.dxn[x * 2];
            let dx1 = t.dxn[x * 2 + 1];
            let dy0 = t.dyn_v[y * 2];
            let dy1 = t.dyn_v[y * 2 + 1];
            let s00 = dx0 + dy0;
            let s01 = dx0 + dy1;
            let s10 = dx1 + dy0;
            let s11 = dx1 + dy1;
            let min_s = s00.min(s01).min(s10).min(s11);
            let max_s = s00.max(s01).max(s10).max(s11);
            // 阈值 T >= max_s 的圈：4 个子样本全在圈内 → m=1，可整段用后缀乘积。
            let idx_full = t.ts.partition_point(|v| *v < max_s);
            // 阈值 T < min_s 的圈：m=0，忽略；中间圈才需要逐圈算 m。
            let idx_min = t.ts.partition_point(|v| *v < min_s);
            let mut p = if idx_full < t.ts.len() {
                t.suffix_full[idx_full]
            } else {
                1.0
            };
            for i in idx_min..idx_full {
                let tn = t.ts[i];
                let mut count = 0u32;
                if s00 <= tn {
                    count += 1;
                }
                if s01 <= tn {
                    count += 1;
                }
                if s10 <= tn {
                    count += 1;
                }
                if s11 <= tn {
                    count += 1;
                }
                // count>0（由 idx_min/idx_full 区间保证，至少一个子样本覆盖）
                let m = count as f32 * 0.25;
                p *= 1.0 - t.alphas[i] * m;
            }
            prod *= p;
        }
        let alpha_acc = 1.0 - prod;
        if alpha_acc > 0.0 {
            let bayer = BAYER8[y & 7][x & 7] as f32;
            let a8 = (alpha_acc * 255.0 + (bayer + 0.5) / 64.0).floor();
            let a8 = a8.clamp(0.0, 255.0) as u8;
            let i = (y * w + x) * 4;
            data[i + 3] = a8; // B=G=R=0（预乘黑）
        }
    };
    // 整个客户区逐像素（面板内由上面提前 return 跳过）。
    for y in 0..h {
        for x in 0..w {
            compose_px(x, y);
        }
    }
    data
}

/// 行内控件区左边界（= 标签/描述区右边界 + [`LABEL_GAP`]）。
///
/// 控件一律贴行右缘右对齐，标签/描述占左侧剩余宽度 —— 保证「控件靠近标签」而不是隔半屏。
fn control_left(l: &Layout, i: usize, row: &Row) -> f32 {
    let r = row_rect(l, i);
    r.right - control_width(row.kind, row.options.len()) - LABEL_GAP
}

/// 行内标签矩形（第一行 13 DIP 文字）。
fn label_rect(l: &Layout, i: usize, row: &Row) -> D2D_RECT_F {
    let r = row_rect(l, i);
    D2D_RECT_F {
        left: r.left + ROW_INSET,
        top: r.top + ROW_LABEL_TOP,
        right: control_left(l, i, row),
        bottom: r.top + ROW_LABEL_TOP + ROW_LABEL_H,
    }
}

/// 行内描述矩形（第二行 11 DIP 灰字）。Info 行的值只占标签行右侧 → 描述可占满整行。
fn desc_rect(l: &Layout, i: usize, row: &Row) -> D2D_RECT_F {
    let r = row_rect(l, i);
    let right = if row.kind == RowKind::Info { r.right } else { control_left(l, i, row) };
    D2D_RECT_F {
        left: r.left + ROW_INSET,
        top: r.top + ROW_DESC_TOP,
        right,
        bottom: r.top + ROW_DESC_TOP + ROW_DESC_H,
    }
}

/// Slider 数值槽矩形（贴行右缘）。
fn value_rect(l: &Layout, i: usize) -> D2D_RECT_F {
    let r = row_rect(l, i);
    let cy = (r.top + r.bottom) * 0.5;
    D2D_RECT_F {
        left: r.right - VALUE_W,
        top: cy - ROW_LABEL_H * 0.5,
        right: r.right,
        bottom: cy + ROW_LABEL_H * 0.5,
    }
}

/// 行内滑杆轨道（x, 宽, 中心 y）：轨道在数值槽左侧，整体右对齐。
fn track_rects(l: &Layout, i: usize) -> (f32, f32, f32) {
    let r = row_rect(l, i);
    let tw = TRACK_W;
    let tx = r.right - VALUE_W - VALUE_GAP - tw;
    (tx, tw, (r.top + r.bottom) * 0.5)
}

/// Choice 每个选项的矩形（胶囊 60×24、间距 4，整组贴行右缘）。
fn choice_rects(l: &Layout, i: usize, n: usize) -> Vec<D2D_RECT_F> {
    let r = row_rect(l, i);
    let total = n as f32 * PILL_W + (n as f32 - 1.0).max(0.0) * PILL_GAP;
    let mut x = r.right - total;
    let y = (r.top + r.bottom) * 0.5 - PILL_H * 0.5;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        out.push(D2D_RECT_F { left: x, top: y, right: x + PILL_W, bottom: y + PILL_H });
        x += PILL_W + PILL_GAP;
    }
    out
}

/// Toggle 轨道矩形（44×24，贴行右缘）。
fn toggle_rect(l: &Layout, i: usize) -> D2D_RECT_F {
    let r = row_rect(l, i);
    let x = r.right - TOGGLE_W;
    let y = (r.top + r.bottom) * 0.5 - TOGGLE_H * 0.5;
    D2D_RECT_F { left: x, top: y, right: x + TOGGLE_W, bottom: y + TOGGLE_H }
}

  /// 动作行右侧胶囊按钮矩形（固定宽度，待命/确认两种文字切换时按钮不跳动）。
  fn action_button_rect(l: &Layout, i: usize) -> D2D_RECT_F {
      let r = row_rect(l, i);
      let right = r.right;
      let top = (r.top + r.bottom) * 0.5 - ACTION_H * 0.5;
      D2D_RECT_F { left: right - ACTION_W, top, right, bottom: top + ACTION_H }
  }

  /// v0.26.3：ActionPair 行的两个胶囊按钮矩形 `[第一(上移), 第二(下移)]`，贴行右缘并排。
  fn action_pair_rects(l: &Layout, i: usize) -> [D2D_RECT_F; 2] {
      let r = row_rect(l, i);
      let right = r.right;
      let top = (r.top + r.bottom) * 0.5 - ACTION_H * 0.5;
      let second = D2D_RECT_F { left: right - ACTION_PAIR_W, top, right, bottom: top + ACTION_H };
      let first = D2D_RECT_F {
          left: second.left - ACTION_PAIR_GAP - ACTION_PAIR_W,
          top,
          right: second.left - ACTION_PAIR_GAP,
          bottom: top + ACTION_H,
      };
      [first, second]
  }

/// Info 行 value 矩形（与标签同一行、贴行右缘；超长走中间省略）。
fn info_value_rect(l: &Layout, i: usize) -> D2D_RECT_F {
    let r = row_rect(l, i);
    D2D_RECT_F {
        left: r.right - INFO_VALUE_W,
        top: r.top + ROW_LABEL_TOP,
        right: r.right,
        bottom: r.top + ROW_LABEL_TOP + ROW_LABEL_H,
    }
}

/// 聚焦行左侧 accent 竖条矩形（v0.10.0：浅灰卡上比灰底填充更显眼）。
fn focus_bar_rect(rect: D2D_RECT_F) -> D2D_RECT_F {
    let bar_h = (rect.bottom - rect.top - 16.0).max(8.0);
    r(rect.left + 3.0, rect.top + 8.0, FOCUS_BAR_W, bar_h)
}

// ---------------------------------------------------------------- 状态

struct Formats {
    /// 窗口标题（v0.11.0：22 DIP bold，更醒目的「MLand 设置」）。
    title: IDWriteTextFormat,
    /// 右栏分区标题（v0.11.0：22 DIP bold + 左侧分区色条）。
    section: IDWriteTextFormat,
    /// 左栏导航项（13.5 DIP normal）。
    nav: IDWriteTextFormat,
    /// 左栏选中导航项（13.5 DIP semibold；选中态更稳）。
    nav_sel: IDWriteTextFormat,
    /// 卡片标题 / 组名（13 DIP semibold）。
    card: IDWriteTextFormat,
    /// 行标签（13 DIP normal）。
    label: IDWriteTextFormat,
    /// 行描述（11 DIP normal，灰字）。
    desc: IDWriteTextFormat,
    /// 数值（13 DIP semibold，右对齐）。
    value: IDWriteTextFormat,
    /// Info 值（11.5 DIP normal，右对齐）。
    info_value: IDWriteTextFormat,
    /// 胶囊/按钮文字（11.5 DIP semibold，居中）。
    center: IDWriteTextFormat,
    /// 左栏 footer 版本小字（10.5 DIP normal，左对齐）。
    footer: IDWriteTextFormat,
}

// ---------------------------------------------------------------- v0.11.0 控件动效状态

/// 动效 key：按分项+行定位（切分区/重铺行时清空，避免跨分区残留）。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum AnimKey {
    NavHover(usize),
    RowHover(usize, usize),
    CtrlHover(usize, usize),
    Press(usize, usize),
    Toggle(usize, usize),
    Choice(usize, usize),
}

impl AnimKey {
    /// 日志短名（验收 grep 用）。
    fn tag(self) -> String {
        match self {
            AnimKey::NavHover(i) => format!("nav_hover({i})"),
            AnimKey::RowHover(s, r) => format!("row_hover({s},{r})"),
            AnimKey::CtrlHover(s, r) => format!("ctrl_hover({s},{r})"),
            AnimKey::Press(s, r) => format!("press({s},{r})"),
            AnimKey::Toggle(s, r) => format!("toggle({s},{r})"),
            AnimKey::Choice(s, r) => format!("choice({s},{r})"),
        }
    }
}

/// 缓动曲线（仅新增控件动效用；滚动动画仍走既有指数平滑 `anim_step` 不动）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ease {
    OutCubic,
    OutQuad,
    /// v0.11.0：ease-out-back（轻微过冲；滑块按压缩放用，c1=1.4 → 峰值 ≈1.06）。
    OutBack,
}

/// 缓动函数：ease-out cubic（t∈[0,1] → [0,1]，无过冲）。
fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t) * (1.0 - t) * (1.0 - t)
}

/// 缓动函数：ease-out quad（按下反馈用，起步更快）。
fn ease_out_quad(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t) * (1.0 - t)
}

fn ease_value(ease: Ease, t: f32) -> f32 {
    match ease {
        Ease::OutCubic => ease_out_cubic(t),
        Ease::OutQuad => ease_out_quad(t),
        Ease::OutBack => crate::liquid_thumb::ease_out_back(t),
    }
}

/// 纯 tween 采样：`elapsed_ms >= dur_ms` → **精确返回 `to`**（结束态=静态的关键）；
/// `elapsed<=0` → `from`；中间线性插值 × 缓动。`dur_ms==0` 视作瞬时。
fn tween_value(from: f32, to: f32, elapsed_ms: f32, dur_ms: u32, ease: Ease) -> f32 {
    if dur_ms == 0 || elapsed_ms >= dur_ms as f32 {
        return to;
    }
    if elapsed_ms <= 0.0 {
        return from;
    }
    from + (to - from) * ease_value(ease, elapsed_ms / dur_ms as f32)
}

/// Choice 选中胶囊的缩放曲线：`0.94 → 1.03 → 1.00`（轻微回弹；t=0 为 0.94、t=1 精确 1.0）。
fn choice_pop_scale(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    const PEAK: f32 = 0.62;
    const LOW: f32 = 0.94;
    const HIGH: f32 = 1.03;
    if t <= PEAK {
        LOW + (HIGH - LOW) * ease_out_cubic(t / PEAK)
    } else {
        HIGH + (1.0 - HIGH) * ease_out_cubic((t - PEAK) / (1.0 - PEAK))
    }
}

/// 鼠标当前悬停的控件局部（`part`：Choice=胶囊下标，其余=0）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct CtlHover {
    row: usize,
    part: u8,
}

/// 一条 tween：起点/终点/开始时刻/时长/缓动/当前值（每 tick 更新）。
#[derive(Clone, Copy, Debug)]
struct Tween {
    from: f32,
    to: f32,
    start: Instant,
    dur_ms: u32,
    ease: Ease,
    value: f32,
}

impl Tween {
    fn new(from: f32, to: f32, dur_ms: u32, ease: Ease) -> Self {
        Tween { from, to, start: Instant::now(), dur_ms, ease, value: from }
    }
}

/// 动效存储：`values` 保留已收敛的终值（hover 1.0 等，减少新建 tween 时跳变），
/// `tweens` 只放进行中的；`choice_from` 记录 Choice 过渡起点下标。
#[derive(Default)]
struct AnimStore {
    values: std::collections::HashMap<AnimKey, f32>,
    tweens: std::collections::HashMap<AnimKey, Tween>,
    choice_from: std::collections::HashMap<(usize, usize), i32>,
}

impl AnimStore {
    fn get(&self, key: AnimKey) -> Option<f32> {
        self.tweens.get(&key).map(|t| t.value).or_else(|| self.values.get(&key).copied())
    }
    fn value_or(&self, key: AnimKey, default: f32) -> f32 {
        self.get(key).unwrap_or(default)
    }
    fn clear(&mut self) {
        self.values.clear();
        self.tweens.clear();
        self.choice_from.clear();
    }
}

/// hover 淡入进度（v0.11.0 不变量）：**只有当前 hover 目标，或该行正在淡出（有 tween）时才计入**。
/// 这样即使目标切换被真实鼠标事件/行重铺打断、旧行残留 1.0 收敛值，也不会把旧行永久画成 hover 底。
fn hover_amt(u: &Ui, key: AnimKey, active: bool) -> f32 {
    if active || u.anim.tweens.contains_key(&key) {
        u.anim.value_or(key, 0.0)
    } else {
        0.0
    }
}

/// v0.11.3 液态玻璃滑块头缓存（像素级；key 变化即重算；CPU 合成回 DIB，不再建 D2D 位图）。
struct ThumbCache {
    key: crate::liquid_thumb::ThumbKey,
    /// BGRA 预乘位图（与 render_liquid_thumb 输出一致）。
    pixels: Vec<u8>,
    w: u32,
    h: u32,
    origin_dev: (i32, i32),
}

/// v0.11.3：延后到 EndDraw 之后处理的滑块头任务（这样能从 DIB 回读**当前帧真实像素**作背景；
/// 若在行循环中读 DIB，D2D 尚未 flush → 会读到上一帧的 thumb，产生"折射旧 thumb"的伪影）。
struct ThumbTask {
    sel: usize,
    row: usize,
    params: crate::liquid_thumb::ThumbParams,
    opacity: f32,
}

struct Ui {
    hwnd: HWND,
    dpi: u32,
    scale: f32,
    factory: ID2D1Factory,
    dwrite: IDWriteFactory,
    dc_rt: Option<ID2D1DCRenderTarget>,
    formats: Formats,
    /// v0.6.4：左栏图标字形缓存（与岛功能栏同一套 `GlyphSet`，构建一次复用）。
    glyphs: Option<crate::text::GlyphSet>,
    // ---- 背景资源（task-34：纯色底，只保留噪点 dither；懒创建，尺寸变化重建）----
    noise_brush: Option<ID2D1Brush>,
    /// 创建噪点资源时的 DIP 尺寸；变化则重建。
    bg_dip: (f32, f32),
    /// 实际选中的字体族（回退链结果；DPI 变化重建格式时复用）。
    family: &'static str,
    project: &'static str,
    sections: Vec<Section>,
    rows: Vec<Vec<Row>>,
    on_change: Option<Box<dyn FnMut(&str, usize, i32)>>,
    /// 窗口是否有键盘焦点；只有聚焦时才画当前行描边（被游戏遮挡/截图时干净）。
    focused: bool,
    selected: usize,
    row: usize,
    drag_row: Option<usize>,
    hover_sec: Option<usize>,
    hover_row: Option<usize>,
    /// v0.11.0：鼠标悬停的控件局部（滑块轨道区/开关本体/Choice 胶囊/动作按钮）。
    hover_ctl: Option<CtlHover>,
    /// v0.11.0：当前按下中的控件（按下 → 松开做缩放反馈）。
    press_ctl: Option<CtlHover>,
    // ---- v0.11.0：界面主题 + 控件动效 ----
    /// 当前有效主题（`true` = 深色；由 `main` 启动/设置/系统主题变化时下发）。
    dark: bool,
    /// 控件动效状态（tween + 收敛值 + Choice 起点）。
    anim: AnimStore,
    /// 系统「减少动画」：`true` 时所有 tween 直接落终态、滚动直接吸附（不跑动画定时器）。
    reduced_motion: bool,
    /// 动效定时器是否在跑（静止必须为 false）。
    anim_timer_on: bool,
    /// 本轮动效已跑帧数 / 开始时刻（`anim settled` 日志用）。
    anim_frames: u32,
    anim_start: Option<Instant>,
    /// v0.11.0：内容层批量重铺中（`begin_content_batch`/`end_content_batch`）；期间不逐次重绘。
    batch: bool,
    // ---- v0.11.0：液态玻璃滑块头缓存（按 (分区,行) 各存一项）+ 性能计数（验收：render ms / hit / miss）----
    thumb_cache: std::collections::HashMap<(usize, usize), ThumbCache>,
    thumb_hit: u64,
    thumb_miss: u64,
    thumb_last_hit: bool,
    thumb_ms_max: f32,
    thumb_ms_sum: f64,
    thumb_render_n: u32,
    // ---- v0.4.0：右栏纵向滚动（target → current 平滑动画）----
    /// 每个分项的**目标**滚动偏移（输入只改它；切走再切回保留）。
    scroll_target: Vec<f32>,
    /// 每个分项的**当前**滚动偏移（绘制/滚动条/命中一律用它，定时器逐帧逼近 target）。
    scroll_current: Vec<f32>,
    /// 动画定时器是否在跑（静止必须为 false，否则空闲 CPU 空转）。
    scroll_anim: bool,
    /// 本次动画已跑帧数（日志/上限）。
    scroll_anim_frames: u32,
    /// 本次动画开始时间（收敛时长日志/时长上限）。
    scroll_anim_start: Option<Instant>,
    /// 光标是否压在滚动条滑块上（hover 加深）。
    scroll_hover: bool,
    /// 上一次打印 `settings rows …` 布局日志的键（sel, rows, view_h*10, scroll_max*10）。
    layout_log_key: Option<(usize, usize, i32, i32)>,
    // ---- task-24（B 方案）：分层窗口离屏缓冲 / 自绘按钮 / 窗口拖动 ----
    mem_dc: Option<HDC>,
    mem_bitmap: Option<HBITMAP>,
    /// v0.11.3：分层 DIB 像素指针（top-down BGRA 预乘；`CreateDIBSection` 的 bits）。
    /// 仅用于滑块头的「真实背景采样」与验收探针；0 = 不可用（回退解析背景）。
    mem_bits: usize,
    layered_size: (i32, i32),
    hover_min: bool,
    hover_close: bool,
    /// 0=none, 1=min, 2=close（按下后松手生效）。
    pressed_btn: u8,
    /// 拖动标题行状态（**全部用屏幕坐标**，避免窗口移动导致客户区坐标反馈回路）。
    drag_win: Option<DragWin>,
    /// v0.4.0「恢复默认位置」动作行确认态（同一时刻最多一个 Action 行处于确认态）。
    action_arm: Option<ActionArm>,
    // task-42：面板外投影搬到独立窗口 B（ShadowWin），面板窗口不再持有阴影位图。
}

/// 动作行确认态：哪个分项/哪一行在等待「第二次点击」，以及进入确认态的时刻（日志算耗时）。
#[derive(Clone, Copy)]
struct ActionArm {
    section: usize,
    row: usize,
    armed_at: Instant,
}

/// 标题行拖动状态（task-32：屏幕坐标增量，无反馈回路）。
#[derive(Clone, Copy)]
struct DragWin {
    /// 拖动开始时的光标屏幕坐标。
    cursor_start: (i32, i32),
    /// 拖动开始时的窗口左上角（屏幕坐标）。
    win_start: (i32, i32),
    /// 上一次已应用的窗口左上角（屏幕坐标，避免重复 SetWindowPos）。
    last: (i32, i32),
    /// 拖动开始时的内容重绘累计计数（drag end 时算差值，证明拖动期间没有全量重绘）。
    repaint_base: u64,
}

/// 拖动目标窗口位置：起始窗口位置 + (当前屏幕光标 − 起始屏幕光标)。
/// 只用屏幕坐标计算，窗口移动不会反过来改变这个增量。
fn drag_target_pos(win_start: (i32, i32), cursor_start: (i32, i32), cursor_now: (i32, i32)) -> (i32, i32) {
    (
        win_start.0 + cursor_now.0 - cursor_start.0,
        win_start.1 + cursor_now.1 - cursor_start.1,
    )
}

static mut UI: *mut Ui = std::ptr::null_mut();
/// v0.9.0：窗口句柄的**无锁副本**。
///
/// `window_handle()` 不能走 `with_ui`：动作行/字体等回调是在 `emit_change(&mut Ui)` 借用期间
/// 调用的，回调里再 `&mut *UI` 会形成别名可变借用。这里用 AtomicIsize 存一份副本，回调路径只读它。
static LIVE_HWND: AtomicIsize = AtomicIsize::new(0);
static PLACEHOLDER_DONE: AtomicBool = AtomicBool::new(false);
/// Info 行第一次真正发生截断时记一条日志（验收证据；不刷屏）。
static INFO_TRUNC_LOGGED: AtomicBool = AtomicBool::new(false);
/// 每行「文本宽度/槽位余量」只记一次：**每分项一个 u64 位图**（位 = 显示行下标；≤64 行/分区）。
/// v0.11.0 修复：旧实现是单个 `u64`、位 = `sec_index * 16 + i`，外观 20 个显示行（6 组 + 14 行）
/// 会与后续分区撞位导致若干行漏记；分表后 37 行全部可审计（`settings row_fit` 唯一记录 = 37）。
static ROW_FIT_LOGGED: [std::sync::atomic::AtomicU64; 8] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 8];
static FIRST_LAYER_FRAME: AtomicBool = AtomicBool::new(true);
static RENDERING: AtomicBool = AtomicBool::new(false);
/// 内容重绘累计次数（验收用：拖动全程必须 0 次内容重绘——分层窗口移动无需重绘）。
static REPAINT_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// 是否正在拖动窗口（拖动期间任何重绘都会记一条日志，用于证明没有全量重绘）。
static DRAG_ACTIVE: AtomicBool = AtomicBool::new(false);

/// B 在窗口打开前调用 set_* 时的暂存（单线程 UI，用 thread_local 避免 static mut 引用）。
struct Pending {
    sections: Option<Vec<Section>>,
    rows: Vec<(&'static str, Vec<Row>)>,
    cb: Option<Box<dyn FnMut(&str, usize, i32)>>,
    project: &'static str,
    /// v0.9.0：设置窗字体族（由 `settings_content::install` 注入的**实际生效族名**；
    /// 开窗时消费；同时作为热切换的待应用值）。
    family: Option<&'static str>,
    /// v0.11.0：设置窗有效主题（`true` = 深色；由 `main` 启动解析/热切换下发；开窗时消费）。
    theme: Option<bool>,
}

impl Default for Pending {
    fn default() -> Self {
        Pending {
            sections: None,
            rows: Vec::new(),
            cb: None,
            project: "MLand",
            family: None,
            theme: None,
        }
    }
}

thread_local! {
    static PENDING: std::cell::RefCell<Pending> = std::cell::RefCell::new(Pending::default());
    /// v0.26.22：当前线程持有 `&mut Ui` 的嵌套深度。`repaint()` 同步 `UpdateWindow`
    /// 会立刻派发 WM_PAINT；若此时仍在 `with_ui` 闭包内，WM_PAINT 的
    /// `draw_layered_frame → with_ui` 会通过裸 `UI` 指针构造第二个 `&mut Ui`（Rust 别名 UB，
    /// 可导致状态破坏/卡死/原生崩溃）。因此借用内只标记失效，由消息循环在借用结束后绘制。
    /// 用 Cell 而非 RefCell：深度计数不参与业务状态借用，且 Drop guard 在 panic 时也能复位。
    static WITH_UI_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

fn ui() -> *mut Ui {
    unsafe { UI }
}

fn ui_borrow_depth() -> u32 {
    WITH_UI_DEPTH.with(|d| d.get())
}

/// v0.26.22：进入一次 `&mut Ui` 借用；Drop 时减少深度（panic 展开也会执行）。
fn enter_ui_borrow() -> UiBorrowGuard {
    WITH_UI_DEPTH.with(|d| d.set(d.get().saturating_add(1)));
    UiBorrowGuard
}

/// v0.26.22：只有不在 `with_ui` 借用内时才允许同步 `UpdateWindow`。
fn repaint_sync_allowed() -> bool {
    ui_borrow_depth() == 0
}

/// v0.26.22：`with_ui` 的 RAII 计数守卫。放在模块级而非泛型函数局部，
/// 避免触发 rustc 1.99.1 borrowck 对该局部 Drop 类型的 ICE（本轮实际遇到）。
struct UiBorrowGuard;

impl Drop for UiBorrowGuard {
    fn drop(&mut self) {
        WITH_UI_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

/// v0.26.22：先在计数上拒绝嵌套（不构造第二个 `&mut Ui`），再建立一次借用。
/// 正常路径（含本轮压力路径）不会嵌套；即使其他同步消息处理路径意外嵌套，
/// 也只返回 `None`，不再通过裸 `UI` 指针制造别名未定义行为。
fn with_ui_borrow<R>(f: impl FnOnce() -> R) -> Option<R> {
    let depth = ui_borrow_depth();
    if depth > 0 {
        static UI_REENTRY_LOGGED: AtomicBool = AtomicBool::new(false);
        if !UI_REENTRY_LOGGED.swap(true, Ordering::Relaxed) {
            crate::logline!("settings with_ui reentrant rejected depth={}", depth);
        }
        return None;
    }
    let _borrow = enter_ui_borrow();
    Some(f())
}

fn with_ui<R>(f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    let p = ui();
    if p.is_null() {
        return None;
    }
    with_ui_borrow(|| unsafe { f(&mut *p) })
}

fn repaint(hwnd: HWND) {
    let n = REPAINT_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    if DRAG_ACTIVE.load(Ordering::Relaxed) {
        // 拖动期间出现内容重绘 = 性能问题（每次都是 1632×1008 全量 D2D + ULW）。
        crate::logline!("settings drag repaint n={} during_drag=1", n);
    }
    // v0.26.22：`UpdateWindow` 是同步派发 WM_PAINT。若调用方正在 `with_ui` 内持有 `&mut Ui`
    // （如 anim_tick / scroll_anim_tick / set_sections / apply_ui_theme），同步重入会让
    // draw_layered_frame 通过裸 UI 指针再取一个 `&mut Ui` → 别名 UB。借用内仅 InvalidateRect，
    // 让 WM_PAINT 在本条消息处理返回、借用 guard 释放后再由消息循环派发；借用外保持原同步语义。
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
        if repaint_sync_allowed() {
            let _ = UpdateWindow(hwnd);
        }
    }
}

fn repaint_count() -> u64 {
    REPAINT_COUNT.load(Ordering::Relaxed)
}

// ---------------------------------------------------------------- 画笔

fn color(hex: u32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: ((hex >> 16) & 0xFF) as f32 / 255.0,
        g: ((hex >> 8) & 0xFF) as f32 / 255.0,
        b: (hex & 0xFF) as f32 / 255.0,
        a: 1.0,
    }
}

fn color_a(hex: u32, a: f32) -> D2D1_COLOR_F {
    let mut c = color(hex);
    c.a = a;
    c
}

/// `0xRRGGBB` → 0..1 RGB（液态玻璃头解析背景/动态轨道色用）。
fn rgb01(hex: u32) -> [f32; 3] {
    [
        ((hex >> 16) & 0xFF) as f32 / 255.0,
        ((hex >> 8) & 0xFF) as f32 / 255.0,
        (hex & 0xFF) as f32 / 255.0,
    ]
}

struct Ctx<'a> {
    rt: &'a ID2D1DCRenderTarget,
    /// 当前调色板（窗口渐变端点、分区 tile 渐变、内部/磁贴阴影等比色可直接取）。
    pal: &'static SettingsPalette,
    /// 纯白（白字/白图标/高光叠加）。
    white: ID2D1SolidColorBrush,
    /// 左栏容器（侧栏）/ 右栏容器（面板）/ 容器描边。
    sidebar: ID2D1SolidColorBrush,
    panel: ID2D1SolidColorBrush,
    container_border: ID2D1SolidColorBrush,
    /// 分组卡片底 / 卡内行分隔线 / 卡片描边。
    card_bg: ID2D1SolidColorBrush,
    card_sep: ID2D1SolidColorBrush,
    card_border: ID2D1SolidColorBrush,
    row_hover: ID2D1SolidColorBrush,
    row_focus_bg: ID2D1SolidColorBrush,
    text: ID2D1SolidColorBrush,
    muted: ID2D1SolidColorBrush,
    tertiary: ID2D1SolidColorBrush,
    disabled: ID2D1SolidColorBrush,
    accent: ID2D1SolidColorBrush,
    accent_text: ID2D1SolidColorBrush,
    accent_soft: ID2D1SolidColorBrush,
    accent_soft_hover: ID2D1SolidColorBrush,
    accent_soft_border: ID2D1SolidColorBrush,
    track: ID2D1SolidColorBrush,
    track_border: ID2D1SolidColorBrush,
    pill_bg: ID2D1SolidColorBrush,
    pill_hover: ID2D1SolidColorBrush,
    knob: ID2D1SolidColorBrush,
    nav_hover: ID2D1SolidColorBrush,
    /// 卡片落影（alpha=1，实际透明度按层用 SetOpacity 分配）。
    shadow: ID2D1SolidColorBrush,
    /// 滑块/开关手柄落影。
    knob_shadow: ID2D1SolidColorBrush,
    /// 标题栏按钮 hover / 关闭 hover。
    btn_hover: ID2D1SolidColorBrush,
    close_hover: ID2D1SolidColorBrush,
    /// 右栏细滚动条（静止 / hover）。
    scroll_thumb: ID2D1SolidColorBrush,
    scroll_thumb_hover: ID2D1SolidColorBrush,
    /// 面板外轮廓 1 device px 边框。
    window_border: ID2D1SolidColorBrush,
    /// 分区色（5）：仅用于非图标元素（右栏分区标题色条 + 卡片标题圆点）。
    sec_dot: [ID2D1SolidColorBrush; 5],
}

fn make_ctx<'a>(rt: &'a ID2D1DCRenderTarget, pal: &'static SettingsPalette) -> Option<Ctx<'a>> {
    let b = |c: D2D1_COLOR_F| unsafe { rt.CreateSolidColorBrush(&c, None).ok() };
    let sec = pal.sections;
    Some(Ctx {
        rt,
        pal,
        white: b(color(C_WHITE))?,
        sidebar: b(color(pal.sidebar_bg))?,
        panel: b(color(pal.panel_bg))?,
        container_border: b(color(pal.container_border))?,
        card_bg: b(color(pal.card_bg))?,
        card_sep: b(color(pal.card_sep))?,
        card_border: b(color(pal.card_border))?,
        row_hover: b(color(pal.row_hover))?,
        row_focus_bg: b(color(pal.row_focus_bg))?,
        text: b(color(pal.text))?,
        muted: b(color(pal.muted))?,
        tertiary: b(color(pal.tertiary))?,
        disabled: b(color(pal.disabled))?,
        accent: b(color(pal.accent))?,
        accent_text: b(color(pal.accent_text))?,
        accent_soft: b(color(pal.accent_soft))?,
        accent_soft_hover: b(color(pal.accent_soft_hover))?,
        accent_soft_border: b(color(pal.accent_soft_border))?,
        track: b(color(pal.track))?,
        track_border: b(color(pal.track_border))?,
        pill_bg: b(color(pal.pill_bg))?,
        pill_hover: b(color(pal.pill_hover))?,
        knob: b(color(pal.knob))?,
        nav_hover: b(color(pal.nav_hover))?,
        // alpha=1：实际透明度由 card_shadow 逐层 SetOpacity 分配（避免与色 alpha 相乘后过淡）。
        shadow: b(color_a(0x000000, 1.0))?,
        knob_shadow: b(color_a(0x000000, pal.knob_shadow_alpha))?,
        btn_hover: b(color_a(pal.btn_hover_rgb, pal.btn_hover_alpha))?,
        close_hover: b(color_a(pal.close_hover_rgb, pal.close_hover_alpha))?,
        scroll_thumb: b(color_a(pal.scroll_thumb_rgb, pal.scroll_thumb_alpha))?,
        scroll_thumb_hover: b(color_a(
            pal.scroll_thumb_rgb,
            pal.scroll_thumb_hover_alpha,
        ))?,
        window_border: b(color(pal.window_border))?,
        sec_dot: [
            b(color(sec[0].dot))?,
            b(color(sec[1].dot))?,
            b(color(sec[2].dot))?,
            b(color(sec[3].dot))?,
            b(color(sec[4].dot))?,
        ],
    })
}

fn r(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }
}

impl Ctx<'_> {
    fn fill_rr(&self, rect: D2D_RECT_F, rad: f32, b: &ID2D1SolidColorBrush) {
        let rr = D2D1_ROUNDED_RECT { rect, radiusX: rad, radiusY: rad };
        unsafe {
            let _ = self.rt.FillRoundedRectangle(&rr, b);
        }
    }

    /// 以指定透明度填圆角矩形（用后把画笔 opacity 复位 1.0；hover 淡入/高光叠加用）。
    fn fill_rr_a(&self, rect: D2D_RECT_F, rad: f32, b: &ID2D1SolidColorBrush, alpha: f32) {
        if alpha <= 0.001 {
            return;
        }
        let rr = D2D1_ROUNDED_RECT { rect, radiusX: rad, radiusY: rad };
        unsafe {
            let _ = b.SetOpacity(alpha.clamp(0.0, 1.0));
            let _ = self.rt.FillRoundedRectangle(&rr, b);
            let _ = b.SetOpacity(1.0);
        }
    }

    /// 垂直渐变圆角矩形（顶色 → 底色；`opacity` 用于 Choice 选中交叉淡入）。
    fn fill_rr_grad(
        &self,
        rect: D2D_RECT_F,
        rad: f32,
        top: u32,
        bottom: u32,
        opacity: f32,
    ) {
        if opacity <= 0.001 {
            return;
        }
        let stops = [
            D2D1_GRADIENT_STOP { position: 0.0, color: color(top) },
            D2D1_GRADIENT_STOP { position: 1.0, color: color(bottom) },
        ];
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: Vector2 { X: rect.left, Y: rect.top },
            endPoint: Vector2 { X: rect.left, Y: rect.bottom },
        };
        unsafe {
            let Ok(coll) =
                self.rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
            else {
                return;
            };
            let Ok(br) = self.rt.CreateLinearGradientBrush(&props, None, &coll) else {
                return;
            };
            let _ = br.SetOpacity(opacity.clamp(0.0, 1.0));
            let rr = D2D1_ROUNDED_RECT { rect, radiusX: rad, radiusY: rad };
            let _ = self.rt.FillRoundedRectangle(&rr, &br);
        }
    }

    /// 面板 squircle 的垂直渐变填充（窗口底：顶部淡渐变 → 底部）。
    fn fill_geo_grad(&self, geo: &ID2D1Geometry, top: u32, bottom: u32, y1: f32) {
        let stops = [
            D2D1_GRADIENT_STOP { position: 0.0, color: color(top) },
            D2D1_GRADIENT_STOP { position: 1.0, color: color(bottom) },
        ];
        let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
            startPoint: Vector2 { X: 0.0, Y: 0.0 },
            endPoint: Vector2 { X: 0.0, Y: y1.max(1.0) },
        };
        unsafe {
            let Ok(coll) =
                self.rt.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP)
            else {
                return;
            };
            let Ok(br) = self.rt.CreateLinearGradientBrush(&props, None, &coll) else {
                return;
            };
            let _ = self.rt.FillGeometry(geo, &br, None);
        }
    }

    /// 用 0..1 RGB + alpha 现建纯色刷填圆角矩形（滑块轨道/外发光等动态颜色用；一次性刷，开销极小）。
    fn fill_rr_rgb(&self, rect: D2D_RECT_F, rad: f32, rgb: [f32; 3], alpha: f32) {
        if alpha <= 0.001 {
            return;
        }
        let c = D2D1_COLOR_F {
            r: rgb[0].clamp(0.0, 1.0),
            g: rgb[1].clamp(0.0, 1.0),
            b: rgb[2].clamp(0.0, 1.0),
            a: alpha.clamp(0.0, 1.0),
        };
        let Ok(b) = (unsafe { self.rt.CreateSolidColorBrush(&c, None) }) else {
            return;
        };
        let rr = D2D1_ROUNDED_RECT { rect, radiusX: rad, radiusY: rad };
        unsafe {
            let _ = self.rt.FillRoundedRectangle(&rr, &b);
        }
    }

    /// 以指定透明度画文本（Choice 选中文字交叉淡入用；用后复位 opacity）。
    fn text_a(
        &self,
        fmt: &IDWriteTextFormat,
        b: &ID2D1SolidColorBrush,
        text: &str,
        rect: D2D_RECT_F,
        alpha: f32,
    ) {
        if alpha <= 0.001 {
            return;
        }
        let utf16: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let _ = b.SetOpacity(alpha.clamp(0.0, 1.0));
            let _ = self.rt.DrawText(
                &utf16,
                fmt,
                &rect,
                b,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
            let _ = b.SetOpacity(1.0);
        }
    }

    /// 以 (cx, cy) 为中心按 `s` 缩放绘制（Choice 胶囊回弹 / Action 按压缩放用；
    /// s≈1 时不做变换，保证静态帧逐像素等于无变换路径）。
    fn scaled(&self, cx: f32, cy: f32, s: f32, f: impl FnOnce(&Self)) {
        if (s - 1.0).abs() < 1e-4 {
            f(self);
            return;
        }
        let mut old = Matrix3x2::default();
        unsafe {
            self.rt.GetTransform(&mut old);
            let m = Matrix3x2 {
                M11: s,
                M12: 0.0,
                M21: 0.0,
                M22: s,
                M31: cx * (1.0 - s),
                M32: cy * (1.0 - s),
            };
            self.rt.SetTransform(&m);
            f(self);
            self.rt.SetTransform(&old);
        }
    }

    fn fill_rect(&self, rect: D2D_RECT_F, b: &ID2D1SolidColorBrush) {
        unsafe {
            let _ = self.rt.FillRectangle(&rect, b);
        }
    }

    fn circle(&self, cx: f32, cy: f32, rad: f32, b: &ID2D1SolidColorBrush) {
        let e = D2D1_ELLIPSE { point: Vector2 { X: cx, Y: cy }, radiusX: rad, radiusY: rad };
        unsafe {
            let _ = self.rt.FillEllipse(&e, b);
        }
    }

    fn line(&self, x0: f32, y0: f32, x1: f32, y1: f32, b: &ID2D1SolidColorBrush, width: f32) {
        unsafe {
            let _ = self.rt.DrawLine(
                Vector2 { X: x0, Y: y0 },
                Vector2 { X: x1, Y: y1 },
                b,
                width,
                None,
            );
        }
    }


    /// v0.6.4：在设置窗画一枚用户自制图标（与岛功能栏同一套 `GlyphSet`，设计不改）。
    fn glyph(
        &self,
        set: &crate::text::GlyphSet,
        id: crate::text::GlyphId,
        cx: f32,
        cy: f32,
        scale: f32,
        b: &ID2D1SolidColorBrush,
    ) {
        crate::text::paint_glyph(self.rt, set, id, cx, cy, scale, b);
    }

    /// 圆角矩形描边（v0.6.4 DLC 占位「线框图标」用）。
    fn stroke_rr(&self, rect: D2D_RECT_F, rad: f32, b: &ID2D1SolidColorBrush, width: f32) {
        let rr = D2D1_ROUNDED_RECT { rect, radiusX: rad, radiusY: rad };
        unsafe {
            let _ = self.rt.DrawRoundedRectangle(&rr, b, width, None);
        }
    }

    /// 以指定透明度描边圆角矩形（焦点行的 accent 细环用；用后复位 opacity）。
    fn stroke_rr_a(
        &self,
        rect: D2D_RECT_F,
        rad: f32,
        b: &ID2D1SolidColorBrush,
        width: f32,
        alpha: f32,
    ) {
        if alpha <= 0.001 {
            return;
        }
        let rr = D2D1_ROUNDED_RECT { rect, radiusX: rad, radiusY: rad };
        unsafe {
            let _ = b.SetOpacity(alpha.clamp(0.0, 1.0));
            let _ = self.rt.DrawRoundedRectangle(&rr, b, width, None);
            let _ = b.SetOpacity(1.0);
        }
    }

    fn text(&self, fmt: &IDWriteTextFormat, b: &ID2D1SolidColorBrush, text: &str, rect: D2D_RECT_F) {
        let utf16: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            self.rt.DrawText(
                &utf16,
                fmt,
                &rect,
                b,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }


    /// 超椭圆圆角矩形填充（n=4.6；容器/选中态/行卡片统一用它）。
    fn fill_super_rr(
        &self,
        factory: &ID2D1Factory,
        rect: D2D_RECT_F,
        rad: f32,
        b: &ID2D1SolidColorBrush,
    ) {
        if let Some(geo) = superellipse_geometry(factory, rect, rad) {
            unsafe {
                let _ = self.rt.FillGeometry(&geo, b, None);
            }
        }
    }



    fn stroke_super_rr(
        &self,
        factory: &ID2D1Factory,
        rect: D2D_RECT_F,
        rad: f32,
        width: f32,
        b: &ID2D1SolidColorBrush,
    ) {
        if let Some(geo) = superellipse_geometry(factory, rect, rad) {
            unsafe {
                let _ = self.rt.DrawGeometry(&geo, b, width, None);
            }
        }
    }

    /// 1px 发丝描边（stroke 宽 = 1 device px，向内收半像素保持外边缘在容器轮廓上）。
    fn stroke_hairline(
        &self,
        factory: &ID2D1Factory,
        rect: D2D_RECT_F,
        rad: f32,
        scale: f32,
        b: &ID2D1SolidColorBrush,
    ) {
        let w = 1.0 / scale; // 1 device px
        let inset = w * 0.5;
        let r2 = D2D_RECT_F {
            left: rect.left + inset,
            top: rect.top + inset,
            right: rect.right - inset,
            bottom: rect.bottom - inset,
        };
        self.stroke_super_rr(factory, r2, (rad - inset).max(0.0), w, b);
    }

      /// 卡片阴影：y+2、blur 8、alpha 6% 的近似（D2D 无 blur API，用 6 层外扩低 alpha 叠加）。
      ///
      /// v0.10.0：外扩量改成字面 DIP（1.6 / 2.0），不再随 s() 缩放。
      /// v0.11.0：alpha 按调色板 `card_shadow_alpha` 逐层分配（浅色 7% / 深色 30%）；
      /// 阴影画笔基础 alpha=1，避免旧实现「色 alpha × SetOpacity」把落影乘成近乎不可见。
      /// 深色卡片额外有顶部高光（`card_highlight_alpha`），不依赖阴影体现层次。
      fn card_shadow(&self, factory: &ID2D1Factory, rect: D2D_RECT_F, rad: f32, scale: f32) {
          let total = self.pal.card_shadow_alpha;
          if total <= 0.001 {
              return;
          }
          for k in 0..CARD_SHADOW_LAYERS {
              let (r2, r2_rad) = card_shadow_layer(rect, rad, k);
              let alpha = total / CARD_SHADOW_LAYERS as f32;
              unsafe {
                  self.shadow.SetOpacity(alpha);
              }
              self.fill_super_rr(factory, r2, r2_rad, &self.shadow);
          }
          unsafe {
              self.shadow.SetOpacity(1.0);
          }
          let _ = scale;
      }
}

// ---------------------------------------------------------------- 文本格式

/// 最小字号（DIP）：v0.10.0 描述行用 11 DIP（150% 下 16.5 device px），下限取 10 防误设过小。
const MIN_FONT_DIP: f32 = 10.0;

fn wide_str(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// v0.9.0：设置窗字体族跟随「设置 → 外观 → 文字 → 字体族」三档（回退链见 `fonts.rs`）。
///
/// 安装数据时（`settings_content::install`）会先调 [`set_font_family`] 把解析后的 family
/// 存进 PENDING；开窗时优先用它。没有任何注入时（占位数据/自测）回退到默认档 `system`
/// 的实际族名（= v0.8.2 行为：Segoe UI）。
fn choose_font_family() -> &'static str {
    PENDING.with(|p| p.borrow().family).unwrap_or_else(|| {
        crate::fonts::resolved_name(crate::fonts::FontFamily::default())
    })
}

/// 设置窗字体档下标（日志用；来自 fonts 的实际生效档）。
fn family_index(name: &'static str) -> i32 {
    crate::fonts::FontFamily::ALL
        .iter()
        .find(|f| crate::fonts::resolved_name(**f) == name)
        .map(|f| f.index())
        .unwrap_or(crate::fonts::FontFamily::System.index())
}

/// 字号（字面 DIP，v0.10.0 紧凑口径），并压到 >= MIN_FONT_DIP；逐处打日志便于验收核对。
fn font_size_dip(name: &str, dip: f32, family: &str) -> f32 {
    let size = dip.max(MIN_FONT_DIP);
    crate::logline!(
        "settings font size name={} design_px={:.1} dip={:.2} raw_dip={:.2} min_dip={:.1} family=\"{}\"",
        name,
        dip,
        size,
        dip,
        MIN_FONT_DIP,
        family
    );
    size
}

fn make_format(
    f: &IDWriteFactory,
    family: &str,
    name: &str,
    design_px: f32,
    weight: DWRITE_FONT_WEIGHT,
    align: DWRITE_TEXT_ALIGNMENT,
) -> Result<IDWriteTextFormat, String> {
    let size = font_size_dip(name, design_px, family);
    let family_wide = wide_str(family);
    let fmt = unsafe {
        f.CreateTextFormat(
            PCWSTR::from_raw(family_wide.as_ptr()),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            w!("zh-cn"),
        )
    }
    .map_err(|e| format!("CreateTextFormat({size}): hr=0x{:08X}", e.code().0 as u32))?;
    unsafe {
        let _ = fmt.SetTextAlignment(align);
        let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
        let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
    }
    Ok(fmt)
}

fn make_formats(f: &IDWriteFactory, family: &str) -> Result<Formats, String> {
    Ok(Formats {
        title: make_format(f, family, "title", 22.0, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        section: make_format(f, family, "section", 22.0, DWRITE_FONT_WEIGHT_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        nav: make_format(f, family, "nav", 13.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        nav_sel: make_format(f, family, "nav_sel", 13.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        card: make_format(f, family, "card", 13.0, DWRITE_FONT_WEIGHT(600), DWRITE_TEXT_ALIGNMENT_LEADING)?,
        label: make_format(f, family, "label", 13.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        desc: make_format(f, family, "desc", 11.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
        value: make_format(f, family, "value", 13.0, DWRITE_FONT_WEIGHT(600), DWRITE_TEXT_ALIGNMENT_TRAILING)?,
        info_value: make_format(f, family, "info_value", 11.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_TRAILING)?,
        center: make_format(f, family, "center", 11.5, DWRITE_FONT_WEIGHT(600), DWRITE_TEXT_ALIGNMENT_CENTER)?,
        footer: make_format(f, family, "footer", 10.5, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?,
    })
}

/// 量一段文本在用给定格式排出来时的像素宽度（DIP）。
fn measure_width(dwrite: &IDWriteFactory, fmt: &IDWriteTextFormat, text: &str) -> f32 {
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let Ok(layout) = (unsafe { dwrite.CreateTextLayout(&utf16, fmt, 4096.0, 200.0) }) else {
        return 0.0;
    };
    let mut m = DWRITE_TEXT_METRICS::default();
    let _ = unsafe { layout.GetMetrics(&mut m) };
    m.widthIncludingTrailingWhitespace
}

/// 中间省略号截断：放得下就原样；放不下就 `head…tail`（尽量保留末尾，路径/文件名可读）。
fn ellipsis_middle(
    dwrite: &IDWriteFactory,
    fmt: &IDWriteTextFormat,
    text: &str,
    max_w: f32,
) -> String {
    if measure_width(dwrite, fmt, text) <= max_w {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    const ELL: char = '\u{2026}';
    // 先求“省略号 + 末尾 tail 个字符”能放下的最大 tail。
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let mut s = String::new();
        s.push(ELL);
        s.extend(chars[chars.len() - mid..].iter().copied());
        if measure_width(dwrite, fmt, &s) <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let tail = lo;
    // 再用剩余宽度塞头部。
    let tail_str: String = chars[chars.len().saturating_sub(tail)..].iter().collect();
    let mut lo = 0usize;
    let mut hi = chars.len().saturating_sub(tail);
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let mut s: String = chars[..mid].iter().collect();
        s.push(ELL);
        s.push_str(&tail_str);
        if measure_width(dwrite, fmt, &s) <= max_w {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut out: String = chars[..lo].iter().collect();
    out.push(ELL);
    out.push_str(&tail_str);
    out
}

/// 1/255 级噪点（64×64 tile，WRAP 平铺）防大面积纯色色带（task-34：纯色底更需要 dither）。
fn create_noise(rt: &ID2D1DCRenderTarget) -> Option<ID2D1Brush> {
    const N: usize = 64;
    let mut data = vec![0u8; N * N * 4];
    let mut seed: u32 = 0x9E37_79B9;
    for i in 0..N * N {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let a = ((seed >> 24) % 3) as u8; // 0..2 / 255
        let idx = i * 4;
        data[idx] = a;
        data[idx + 1] = a;
        data[idx + 2] = a;
        data[idx + 3] = a;
    }
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
    };
    let size = D2D_SIZE_U { width: N as u32, height: N as u32 };
    let bitmap = unsafe {
        rt.CreateBitmap(size, Some(data.as_ptr() as *const core::ffi::c_void), (N * 4) as u32, &props)
    }
    .ok()?;
    let bprops = D2D1_BITMAP_BRUSH_PROPERTIES {
        extendModeX: D2D1_EXTEND_MODE_WRAP,
        extendModeY: D2D1_EXTEND_MODE_WRAP,
        interpolationMode: D2D1_BITMAP_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
    };
    let brush = unsafe { rt.CreateBitmapBrush(&bitmap, Some(&bprops), None) }.ok()?;
    brush.cast::<ID2D1Brush>().ok()
}
// ---------------------------------------------------------------- 绘制

// ---------------------------------------------------------------- 离屏分层窗口（task-24 B 方案）
//
// 窗口是 WS_EX_LAYERED + WS_POPUP：先把整窗画到 32bpp 预乘 alpha 的 DIB（内存 DC），
// 再用 UpdateLayeredWindow(ULW_ALPHA) 提交。面板外保持 alpha=0 → 完全透明；
// 面板本身是 n=4.6 的 squircle（R=40 CSS），所以边缘有亚像素抗锯齿、不会出现系统圆角。

/// 创建/重建离屏 32bpp 预乘 alpha DIB + 内存 DC。
fn ensure_layered_buffers(u: &mut Ui, dev_w: i32, dev_h: i32) -> bool {
    if u.mem_dc.is_some() && u.layered_size == (dev_w, dev_h) {
        return true;
    }
    // 清理旧缓冲
    unsafe {
        if let Some(hdc) = u.mem_dc.take() {
            let _ = DeleteDC(hdc);
        }
        if let Some(bmp) = u.mem_bitmap.take() {
            let _ = DeleteObject(HGDIOBJ(bmp.0));
        }
    }
    u.mem_bits = 0;
    let screen = unsafe { GetDC(None) };
    let mut bmi: BITMAPINFO = unsafe { std::mem::zeroed() };
    bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = dev_w;
    bmi.bmiHeader.biHeight = -dev_h; // top-down
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB.0;
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let bmp = unsafe {
        CreateDIBSection(Some(screen), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
    };
    let Ok(bmp) = bmp else {
        unsafe {
            let _ = ReleaseDC(None, screen);
        }
        crate::logline!("settings layered CreateDIBSection failed");
        return false;
    };
    let memdc = unsafe { CreateCompatibleDC(Some(screen)) };
    unsafe {
        let _ = SelectObject(memdc, HGDIOBJ(bmp.0));
        let _ = ReleaseDC(None, screen);
    }
    u.mem_dc = Some(memdc);
    u.mem_bitmap = Some(bmp);
    u.mem_bits = bits as usize;
    u.layered_size = (dev_w, dev_h);
    crate::logline!(
        "settings layered buffers device={}x{} bpp=32 premultiplied topdown",
        dev_w,
        dev_h
    );
    true
}

/// ULW_ALPHA 提交：面板外 alpha=0 即透明。
/// 注意：UpdateLayeredWindow 可能派发窗口消息，所以必须在不持有 `&mut Ui` 时调用，
/// 否则会与 WM_PAINT 重入形成别名/崩溃。
/// 任意分层窗口的 ULW_ALPHA 提交（面板窗口 A / 阴影窗口 B 共用）。
/// 注意：UpdateLayeredWindow 可能派发窗口消息，所以必须在不持有 `&mut Ui`/`&mut ShadowWin`
/// 时调用，否则会与 WM_PAINT 重入形成别名/崩溃。
fn present_layered_dib(hwnd: HWND, memdc: HDC, dev_w: i32, dev_h: i32) {
    let mut wr = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut wr);
    }
    let pt_dst = POINT { x: wr.left, y: wr.top };
    let size = SIZE {
        cx: dev_w.max(1),
        cy: dev_h.max(1),
    };
    let pt_src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    unsafe {
        let screen = GetDC(None);
        if let Err(e) = UpdateLayeredWindow(
            hwnd,
            Some(screen),
            Some(&pt_dst),
            Some(&size),
            Some(memdc),
            Some(&pt_src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        ) {
            crate::logline!(
                "settings layered UpdateLayeredWindow failed hr=0x{:08X}",
                e.code().0 as u32
            );
        }
        let _ = ReleaseDC(None, screen);
    }
}

/// ULW_ALPHA 提交（面板窗口 A）：面板外 alpha=0 即透明。
fn present_layered(hwnd: HWND) {
    let Some((Some(memdc), (dev_w, dev_h))) =
        with_ui(|u| (u.mem_dc, u.layered_size))
    else {
        return;
    };
    present_layered_dib(hwnd, memdc, dev_w, dev_h);
}
/// 面板 squircle 遮罩：把四角超椭圆之外的像素清成透明（预乘 alpha），
/// 边缘按 4×4 超采样做抗锯齿；这样不需要 D2D Layer/PushLayer，逐帧成本只有 4×r²。

/// 把 32bpp 预乘 BGRA（top-down）写成 BMP（BI_RGB），供验收脚本逐点比对 alpha。
fn write_bgra_bmp(path: &str, w: usize, h: usize, src: &[u8]) -> std::io::Result<usize> {
    let row = w * 4;
    let img = row * h;
    let mut out: Vec<u8> = Vec::with_capacity(54 + img);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&((54 + img) as u32).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(-(h as i32)).to_le_bytes()); // top-down
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(img as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]); // ppm + palette
    out.extend_from_slice(&src[..img]);
    std::fs::write(path, &out)?;
    Ok(out.len())
}

thread_local! {
    static PANEL_DUMPED: AtomicBool = AtomicBool::new(false);
}

/// task-42 验收用调试开关：把**面板窗口 A** 的 ULW 32bpp 预乘 DIB 导出一次（环境变量
/// `MLAND_PANEL_DUMP_BMP=<path>`），用来证明"窗口截图 = 1632×1008 且面板外 alpha≈0（无阴影）"。
fn maybe_dump_panel_bmp(u: &Ui) {
    let path = match std::env::var("MLAND_PANEL_DUMP_BMP") {
        Ok(p) if !p.is_empty() => p,
        _ => return,
    };
    if PANEL_DUMPED.with(|d| d.swap(true, Ordering::Relaxed)) {
        return;
    }
    let Some(bmp) = u.mem_bitmap else { return };
    let (w, h) = u.layered_size;
    if w <= 0 || h <= 0 {
        return;
    }
    let mut bm: BITMAP = unsafe { std::mem::zeroed() };
    let got = unsafe {
        GetObjectW(
            HGDIOBJ(bmp.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut BITMAP as *mut core::ffi::c_void),
        )
    };
    if got == 0 || bm.bmBits.is_null() {
        crate::logline!("settings panel dump failed: GetObjectW bits null");
        return;
    }
    let img = (w as usize) * 4 * (h as usize);
    let src = unsafe { std::slice::from_raw_parts(bm.bmBits as *const u8, img) };
    match write_bgra_bmp(&path, w as usize, h as usize, src) {
        Ok(bytes) => crate::logline!(
            "settings panel window dump path={} size={}x{} bytes={} format=bgra_topdown",
            path,
            w,
            h,
            bytes
        ),
        Err(e) => crate::logline!("settings panel dump write failed: {e}"),
    }
}

/// task-42 验收用调试开关：把**阴影窗口 B** 的 shadow 场导出一次（环境变量
/// `MLAND_SHADOW_DUMP_BMP=<path>`），用于"屏幕截图仍含阴影"的逐点 alpha 比对。
fn maybe_dump_shadow_bmp(w: usize, h: usize, data: &[u8]) {
    thread_local! {
        static SHADOW_DUMPED: AtomicBool = AtomicBool::new(false);
    }
    let path = match std::env::var("MLAND_SHADOW_DUMP_BMP") {
        Ok(p) if !p.is_empty() => p,
        _ => return,
    };
    if SHADOW_DUMPED.with(|d| d.swap(true, Ordering::Relaxed)) {
        return;
    }
    match write_bgra_bmp(&path, w, h, data) {
        Ok(bytes) => crate::logline!(
            "settings shadow window dump path={} size={}x{} bytes={} format=bgra_topdown",
            path,
            w,
            h,
            bytes
        ),
        Err(e) => crate::logline!("settings shadow window dump write failed: {e}"),
    }
}

// ---------------------------------------------------------------- 阴影窗口 B（task-42）
//
// 拆双窗口对齐 macOS 的可观察行为：
// - 窗口 A（面板）：客户区 = 面板本身 1632×1008；PrintWindow/截图**不含阴影**；有任务栏条目。
// - 窗口 B（阴影）：1800×1176（= 面板 + 2×84 PAD），只画阴影；全区域 HTTRANSPARENT；
//   WS_EX_TOOLWINDOW 不进任务栏；Z 序紧贴 A 下方；移动/最小化/关闭/DPI 与 A 同步。

/// 阴影窗口类名（toolwindow + layered + transparent，不进任务栏、不抢焦点）。
fn shadow_class_name() -> PCWSTR {
    w!("MLandSettingsShadow")
}

struct ShadowWin {
    hwnd: HWND,
    mem_dc: Option<HDC>,
    mem_bitmap: Option<HBITMAP>,
    /// DIB 像素指针（32bpp 预乘 BGRA，top-down）。
    bits: *mut core::ffi::c_void,
    /// 当前缓冲 device 尺寸。
    size: (i32, i32),
    /// 当前数据对应的 scale / dpi。
    scale: f32,
    dpi: u32,
    /// 已生成阴影数据的键：(device 宽, device 高, dpi)。
    data_key: (i32, i32, u32),
    visible: bool,
}

static mut SHADOW: *mut ShadowWin = std::ptr::null_mut();
static SHADOW_CLASS_DONE: AtomicBool = AtomicBool::new(false);

fn shadow_ptr() -> *mut ShadowWin {
    unsafe { SHADOW }
}

fn with_shadow<R>(f: impl FnOnce(&mut ShadowWin) -> R) -> Option<R> {
    let p = shadow_ptr();
    if p.is_null() {
        None
    } else {
        Some(f(unsafe { &mut *p }))
    }
}

unsafe extern "system" fn shadow_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        // 全区域穿透：鼠标/点击/命中都落到下面的窗口（HM 值 -1）。
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            shadow_render_layered();
            unsafe {
                let _ = ValidateRect(Some(hwnd), None);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// 创建阴影窗口 B（A 已存在）。位置 = A.left/op - PAD，Z 序先 TOPMOST、随后由 sync 插到 A 下面。
fn shadow_create(a: HWND, scale: f32) -> Option<HWND> {
    let (sw, sh) = shadow_device_size(scale);
    let pad = pad_device(scale);
    let mut ar = RECT::default();
    unsafe {
        let _ = GetWindowRect(a, &mut ar);
    }
    let hmodule = unsafe { GetModuleHandleW(PCWSTR::null()) }.ok()?;
    let hinstance = HINSTANCE(hmodule.0);
    if !SHADOW_CLASS_DONE.swap(true, Ordering::Relaxed) {
        unsafe {
            let mut wc = std::mem::zeroed::<WNDCLASSEXW>();
            wc.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
            wc.lpfnWndProc = Some(shadow_wndproc);
            wc.hInstance = hinstance;
            wc.hCursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
            wc.lpszClassName = shadow_class_name();
            let _ = RegisterClassExW(&wc);
        }
    }
    // 样式：分层 + 全区域穿透 + 不激活 + 工具窗口（不进任务栏）。
    let ex = WINDOW_EX_STYLE(
        WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0 | WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0,
    );
    let style = WINDOW_STYLE(WS_POPUP.0);
    let hwnd = unsafe {
        CreateWindowExW(
            ex,
            shadow_class_name(),
            PCWSTR::null(),
            style,
            ar.left - pad,
            ar.top - pad,
            sw,
            sh,
            None,
            None,
            Some(hinstance),
            None,
        )
    }
    .ok()?;
    let state = Box::new(ShadowWin {
        hwnd,
        mem_dc: None,
        mem_bitmap: None,
        bits: std::ptr::null_mut(),
        size: (sw, sh),
        scale,
        dpi: (scale * 96.0).round() as u32,
        data_key: (0, 0, 0),
        visible: false,
    });
    unsafe { SHADOW = Box::into_raw(state) };
    unsafe {
        // 顶层：和面板窗口 A 一样保持在游戏/全屏应用上面；具体 Z 序由 sync 插到 A 下方。
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
    crate::logline!(
        "settings shadow window created class=MLandSettingsShadow device={}x{} pos=({},{}) ex=layered|transparent|noactivate|toolwindow taskbar_entry=0",
        sw,
        sh,
        ar.left - pad,
        ar.top - pad
    );
    Some(hwnd)
}

/// 确保阴影窗口 B 的离屏 32bpp 预乘 BGRA DIB 存在（尺寸变化则重建）。
fn shadow_ensure_buffers(sw: &mut ShadowWin, dev_w: i32, dev_h: i32) -> bool {
    if sw.mem_dc.is_some() && sw.size == (dev_w, dev_h) {
        return true;
    }
    unsafe {
        if let Some(hdc) = sw.mem_dc.take() {
            let _ = DeleteDC(hdc);
        }
        if let Some(bmp) = sw.mem_bitmap.take() {
            let _ = DeleteObject(HGDIOBJ(bmp.0));
        }
    }
    let screen = unsafe { GetDC(None) };
    let mut bmi: BITMAPINFO = unsafe { std::mem::zeroed() };
    bmi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bmi.bmiHeader.biWidth = dev_w;
    bmi.bmiHeader.biHeight = -dev_h; // top-down
    bmi.bmiHeader.biPlanes = 1;
    bmi.bmiHeader.biBitCount = 32;
    bmi.bmiHeader.biCompression = BI_RGB.0;
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let bmp = unsafe { CreateDIBSection(Some(screen), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) };
    let Ok(bmp) = bmp else {
        unsafe {
            let _ = ReleaseDC(None, screen);
        }
        crate::logline!("settings shadow window CreateDIBSection failed");
        return false;
    };
    let memdc = unsafe { CreateCompatibleDC(Some(screen)) };
    unsafe {
        let _ = SelectObject(memdc, HGDIOBJ(bmp.0));
        let _ = ReleaseDC(None, screen);
    }
    sw.mem_dc = Some(memdc);
    sw.mem_bitmap = Some(bmp);
    sw.bits = bits;
    sw.size = (dev_w, dev_h);
    sw.data_key = (0, 0, 0);
    true
}

/// 生成/刷新阴影数据并提交（尺寸/DPI 不变则复用已生成的数据）。
fn shadow_render_layered() {
    let Some((hwnd, scale, dpi, need, size)) = with_shadow(|s| {
        let (sw, sh) = shadow_device_size(s.scale);
        (
            s.hwnd,
            s.scale,
            s.dpi,
            s.data_key != (sw, sh, s.dpi),
            (sw, sh),
        )
    }) else {
        return;
    };
    if need {
        let (sw, sh) = size;
        let (panel_w, panel_h) = panel_device_size(scale);
        let dip_w = panel_w as f32 / scale;
        let dip_h = panel_h as f32 / scale;
        let t0 = Instant::now();
        let data = build_shadow_bgra(sw, sh, scale, dip_w, dip_h);
        let copied = with_shadow(|s| {
            if !shadow_ensure_buffers(s, sw, sh) || s.bits.is_null() {
                return false;
            }
            let len = (sw as usize) * (sh as usize) * 4;
            unsafe {
                std::ptr::copy_nonoverlapping(data.as_ptr(), s.bits as *mut u8, len);
            }
            s.data_key = (sw, sh, dpi);
            true
        })
        .unwrap_or(false);
        if !copied {
            return;
        }
        maybe_dump_shadow_bmp(sw as usize, sh as usize, &data);
        crate::logline!(
            "settings shadow window render device={}x{} pad_css={} pad_device={} panel_origin_in_shadow=({},{}) hue=pure_black premultiplied=1 rings=40+40 dither=bayer8_1lsb elapsed_ms={:.1}",
            sw,
            sh,
            PANEL_PAD,
            pad_device(scale),
            pad_device(scale),
            pad_device(scale),
            t0.elapsed().as_secs_f32() * 1000.0
        );
    }
    // 提交（ULW 在借用之外调用，避免重入别名）。
    let info = with_shadow(|s| (s.mem_dc, s.size, s.hwnd)).unwrap_or((None, (0, 0), hwnd));
    if let (Some(memdc), (w, h), shw) = info {
        if w > 0 && h > 0 {
            present_layered_dib(shw, memdc, w, h);
        }
    }
}

/// 同步窗口 B：位置 = A.left/op − PAD、Z 序紧贴 A 下方、最小化隐藏、DPI/尺寸变化重建。
/// 由 A 的 WM_WINDOWPOSCHANGED / WM_SIZE / WM_SHOWWINDOW / WM_ACTIVATE / WM_DPICHANGED 调用。
fn shadow_sync(a: HWND) {
    let Some((scale, dpi)) = with_ui(|u| (u.scale, u.dpi)) else {
        return;
    };
    let Some(ui_visible) = with_ui(|u| {
        let _ = u;
        unsafe { IsWindowVisible(a).as_bool() && !IsIconic(a).as_bool() }
    }) else {
        return;
    };
    let (sw_dev, sh_dev) = shadow_device_size(scale);
    let pad = pad_device(scale);
    // 需要建窗（首次/被销毁后）。
    if with_shadow(|s| unsafe { !IsWindow(Some(s.hwnd)).as_bool() }).unwrap_or(true) {
        if shadow_create(a, scale).is_none() {
            return;
        }
    }
    if !ui_visible {
        // 面板不可见（最小化/隐藏）→ 阴影也隐藏。
        let hwnd = with_shadow(|s| s.hwnd);
        if let Some(b) = hwnd {
            unsafe {
                let _ = ShowWindow(b, SW_HIDE);
            }
            if with_shadow(|s| std::mem::replace(&mut s.visible, false)).unwrap_or(false) {
                crate::logline!("settings shadow window hidden reason=panel_minimized_or_hidden");
            }
        }
        return;
    }
    let mut ar = RECT::default();
    unsafe {
        let _ = GetWindowRect(a, &mut ar);
    }
    // 记录 scale/dpi、必要时 resize 缓冲。
    let resized = with_shadow(|s| {
        s.scale = scale;
        s.dpi = dpi;
        let need_resize = s.size != (sw_dev, sh_dev);
        if need_resize {
            s.size = (sw_dev, sh_dev);
            s.data_key = (0, 0, 0);
        }
        need_resize
    })
    .unwrap_or(false);
    let Some(b) = with_shadow(|s| s.hwnd) else { return };
    unsafe {
        if resized {
            let _ = SetWindowPos(
                b,
                Some(a),
                ar.left - pad,
                ar.top - pad,
                sw_dev,
                sh_dev,
                SWP_NOACTIVATE,
            );
        } else {
            // 位置同步 + Z 序插到 A 下面（hWndInsertAfter = A）。
            let _ = SetWindowPos(
                b,
                Some(a),
                ar.left - pad,
                ar.top - pad,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        let _ = ShowWindow(b, SW_SHOWNOACTIVATE);
    }
    let was_visible = with_shadow(|s| std::mem::replace(&mut s.visible, true)).unwrap_or(false);
    if !was_visible {
        crate::logline!(
            "settings shadow window shown pos=({},{}) under_panel=1 visible=1",
            ar.left - pad,
            ar.top - pad
        );
    }
    // 数据过期（首次 / DPI 变化 / resize）→ 重画；否则复用。
    let stale = with_shadow(|s| s.data_key != (sw_dev, sh_dev, dpi)).unwrap_or(false);
    if stale {
        shadow_render_layered();
    }
}

/// 销毁阴影窗口 B（A 关闭时调用）。
fn shadow_destroy() {
    let p = shadow_ptr();
    if p.is_null() {
        return;
    }
    let s = unsafe { Box::from_raw(p) };
    unsafe { SHADOW = std::ptr::null_mut() };
    unsafe {
        let _ = DestroyWindow(s.hwnd);
        if let Some(hdc) = s.mem_dc {
            let _ = DeleteDC(hdc);
        }
        if let Some(bmp) = s.mem_bitmap {
            let _ = DeleteObject(HGDIOBJ(bmp.0));
        }
    }
    crate::logline!("settings shadow window destroyed reason=panel_destroyed");
}

/// v0.11.3：读取 DIB 中矩形区域（真实像素，RGB；越界坐标钳制到边缘）。
/// 调用方保证 `x0..x0+w`、`y0..y0+h` 在缓冲内；区域外采样由调用方（渲染端）clamp。
fn panel_region_rgb(u: &Ui, x0: i32, y0: i32, w: i32, h: i32) -> Option<Vec<[u8; 4]>> {
    let (bw, bh) = u.layered_size;
    if u.mem_bits == 0 || w <= 0 || h <= 0 || x0 < 0 || y0 < 0 || x0 + w > bw || y0 + h > bh {
        return None;
    }
    let mut out = Vec::with_capacity((w * h) as usize);
    let base = u.mem_bits as *const u8;
    for yy in 0..h {
        for xx in 0..w {
            let i = (((y0 + yy) as usize) * (bw as usize) + ((x0 + xx) as usize)) * 4;
            let p = unsafe { base.add(i) };
            let (b, g, r, a) = unsafe { (*p, *p.add(1), *p.add(2), *p.add(3)) };
            // 预乘 BGRA；面板内 alpha 应=255（不透明）。若 alpha<250 交给上层回退解析背景。
            if a < 250 {
                return None;
            }
            out.push([r, g, b, a]);
        }
    }
    Some(out)
}

/// v0.11.3：把滑块头 BGRA 预乘位图按 src-over（预乘）合成到当前帧 DIB（1:1 设备像素）。
/// 与 D2D `DrawBitmap` 在 1:1 像素下等价（D2D 默认 sRGB 空间混合）；`opacity` 乘在预乘 RGB 与 A 上（置灰行 0.55）。
fn composite_thumb_to_dib(
    u: &Ui,
    origin: (i32, i32),
    w: i32,
    h: i32,
    src: &[u8],
    opacity: f32,
) {
    let (bw, bh) = u.layered_size;
    if u.mem_bits == 0 || w <= 0 || h <= 0 || src.len() < (w as usize) * (h as usize) * 4 {
        return;
    }
    let base = u.mem_bits as *mut u8;
    let op = opacity.clamp(0.0, 1.0);
    for py in 0..h {
        let y = origin.1 + py;
        if y < 0 || y >= bh {
            continue;
        }
        for px in 0..w {
            let x = origin.0 + px;
            if x < 0 || x >= bw {
                continue;
            }
            let si = ((py as usize) * (w as usize) + px as usize) * 4;
            let s_a = ((src[si + 3] as f32) * op).round() as u32;
            let s_b = ((src[si] as f32) * op).round() as u32;
            let s_g = ((src[si + 1] as f32) * op).round() as u32;
            let s_r = ((src[si + 2] as f32) * op).round() as u32;
            let di = ((y as usize) * (bw as usize) + (x as usize)) * 4;
            let p = unsafe { base.add(di) };
            let (d_b, d_g, d_r, d_a) = unsafe { (*p, *p.add(1), *p.add(2), *p.add(3)) };
            let inv = 255 - s_a.min(255);
            let mix = |s: u32, d: u8| -> u8 {
                (s + ((d as u32) * inv + 127) / 255).min(255) as u8
            };
            let o_a = (s_a.min(255) + ((d_a as u32) * inv + 127) / 255).min(255) as u8;
            unsafe {
                *p = mix(s_b, d_b);
                *p.add(1) = mix(s_g, d_g);
                *p.add(2) = mix(s_r, d_r);
                *p.add(3) = o_a;
            }
        }
    }
}

fn draw_layered_frame() {
    with_ui(|u| {
        // v0.23.0：原生可缩放窗口——buffer 用**实际 client** 尺寸（GetClientRect），不再固定 design device。
        let mut cr = RECT::default();
        unsafe {
            let _ = GetClientRect(u.hwnd, &mut cr);
        }
        let dev_w = (cr.right - cr.left).max(0);
        let dev_h = (cr.bottom - cr.top).max(0);
        if dev_w <= 0 || dev_h <= 0 {
            return; // 最小化/尚未布局：不渲染
        }
        if !ensure_layered_buffers(u, dev_w, dev_h) {
            return;
        }
        let Some(memdc) = u.mem_dc else { return };
        if u.dc_rt.is_none() {
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            match unsafe { u.factory.CreateDCRenderTarget(&props) } {
                Ok(rt) => {
                    u.dc_rt = Some(rt);
                    // 位图绑定旧 render target；rt 重建后缓存必须失效（key 含主题/DPI，不含 rt 身份）。
                    u.thumb_cache.clear();
                }
                Err(e) => crate::logline!(
                    "settings layered CreateDCRenderTarget failed hr=0x{:08X}",
                    e.code().0 as u32
                ),
            }
        }
        let Some(rt) = u.dc_rt.clone() else {
            crate::logline!("settings layered dc_rt unavailable");
            return;
        };
        let scale = u.dpi as f32 / 96.0;
        // task-42：面板窗口客户区 = **面板本身**（1632×1008 device），不再有 PAD 留白，
        // 也不再需要 PAD 平移；阴影由独立窗口 B 绘制。
        let dip_w = dev_w as f32 / scale;
        let dip_h = dev_h as f32 / scale;
        let l = layout_for(u, dip_w, dip_h);
        let bind = RECT { left: 0, top: 0, right: dev_w, bottom: dev_h };
        unsafe {
            if let Err(e) = rt.BindDC(memdc, &bind) {
                crate::logline!(
                    "settings layered BindDC failed hr=0x{:08X}",
                    e.code().0 as u32
                );
                return;
            }
            let _ = rt.SetDpi(u.dpi as f32, u.dpi as f32);
            let _ = rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            let _ = rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        }
        let pal = palette(u.dark);
        let Some(c) = make_ctx(&rt, pal) else {
            crate::logline!("settings layered make_ctx failed");
            return;
        };
        let _ = unsafe { rt.BeginDraw() };
        // v0.23.0：原生窗口客户区是不透明整块（不再画 squircle 透明面板 / 阴影窗口）。
        // 先清成窗口底色（不透明），再铺整 client 的 window_top → window_bottom 渐变 + noise。
        unsafe {
            let clear = color(pal.window_top);
            rt.Clear(Some(&clear));
        }
        let f = &u.formats;
        // ---- 原生窗口底：整 client 不透明渐变 + 噪点 dither ----
        if u.noise_brush.is_none()
            || (u.bg_dip.0 - dip_w).abs() > 0.5
            || (u.bg_dip.1 - dip_h).abs() > 0.5
        {
            u.noise_brush = create_noise(&rt);
            u.bg_dip = (dip_w, dip_h);
        }
        let full_client = D2D_RECT_F { left: 0.0, top: 0.0, right: dip_w, bottom: dip_h };
        c.fill_rr_grad(full_client, 0.0, pal.window_top, pal.window_bottom, 1.0);
        // 噪点 dither 保留（大面积浅色更容易出色带）。
        if let Some(b) = u.noise_brush.as_ref() {
            unsafe {
                let _ = rt.FillRectangle(&full_client, b);
            }
        }

        let hair = 1.0 / scale;
        // v0.23.0：标题/最小化/关闭由 Windows 原生标题栏提供——这里不再画自绘标题行/按钮。

        // ---- 左栏容器②（squircle R=40，与面板同曲率）：侧栏色 + 描边 + 轻阴影 ----
        let left_cont = l.left_cont;
        c.card_shadow(&u.factory, left_cont, l.panel_r, scale);
        c.fill_super_rr(&u.factory, left_cont, l.panel_r, &c.sidebar);
        c.stroke_hairline(&u.factory, left_cont, l.panel_r, scale, &c.container_border);
        let n = u.sections.len();
        for i in 0..n {
            let rect = item_rect(&l, i);
            if rect.top > left_cont.bottom - NAV_FOOTER_H {
                break;
            }
            let sel = i == u.selected.min(n.saturating_sub(1));
            if sel {
                // 选中：全局强调色柔底胶囊 + 1 device px 柔底描边（v0.10.1 的选中观感，深浅主题各自配色）。
                c.fill_rr(rect, NAV_R, &c.accent_soft);
                c.stroke_rr(
                    r(
                        rect.left + hair * 0.5,
                        rect.top + hair * 0.5,
                        (rect.right - rect.left) - hair,
                        (rect.bottom - rect.top) - hair,
                    ),
                    NAV_R,
                    &c.accent_soft_border,
                    hair,
                );
            } else {
                // 未选 hover：nav_hover 底按 120ms 淡入（`NavHover` tween）。
                let hv = hover_amt(u, AnimKey::NavHover(i), u.hover_sec == Some(i));
                if hv > 0.001 {
                    c.fill_rr_a(rect, NAV_R, &c.nav_hover, hv);
                }
            }
            // 图标保持 v0.10.1 原样：同一套 `GlyphId` 字形、20 DIP、纯色（未选=主文字色 / 选中=强调色），
            // 不换形状、不加彩色底片/反白/投影（用户最新要求：图标不要改动，依旧用纯色）。
            let icon_cx = rect.left + NAV_ICON_LEFT + NAV_ICON_DIP * 0.5;
            let icon_cy = (rect.top + rect.bottom) * 0.5;
            let icon_b = if sel { &c.accent } else { &c.text };
            if let Some(glyphs) = u.glyphs.as_ref() {
                c.glyph(glyphs, u.sections[i].icon, icon_cx, icon_cy, NAV_ICON_DIP / 18.0, icon_b);
            }
            let text_left = rect.left + NAV_ICON_LEFT + NAV_ICON_DIP + NAV_ICON_GAP;
            if sel {
                c.text(
                    f.nav_sel(),
                    &c.accent_text,
                    u.sections[i].title,
                    D2D_RECT_F {
                        left: text_left,
                        top: rect.top,
                        right: rect.right - 8.0,
                        bottom: rect.bottom,
                    },
                );
            } else {
                c.text(
                    f.nav(),
                    &c.text,
                    u.sections[i].title,
                    D2D_RECT_F {
                        left: text_left,
                        top: rect.top,
                        right: rect.right - 8.0,
                        bottom: rect.bottom,
                    },
                );
            }
        }
        // footer：小字版本信息（三级文字色；版本号取 text::APP_VERSION 单一来源）。
        let footer_text = format!("{} {}", u.project, crate::text::APP_VERSION_TAG);
        c.text(
            f.footer(),
            &c.tertiary,
            &footer_text,
            r(
                left_cont.left + 14.0,
                left_cont.bottom - NAV_FOOTER_H,
                left_cont.right - left_cont.left - 28.0,
                20.0,
            ),
        );

        // ---- 右栏容器③：面板色 + 描边 + 轻阴影 ----
        let right_cont = l.right_cont;
        c.card_shadow(&u.factory, right_cont, l.panel_r, scale);
        c.fill_super_rr(&u.factory, right_cont, l.panel_r, &c.panel);
        c.stroke_hairline(&u.factory, right_cont, l.panel_r, scale, &c.container_border);
        let sel = if n == 0 { 0 } else { u.selected.min(n - 1) };
        let acc_idx = sel % pal.sections.len();
        let acc = section_accent(pal, sel);
        // 分项标题：22 DIP bold + 左侧 4×18 分区色渐变条；参数行整体下移 section_title_h。
        if let Some(sec) = u.sections.get(sel) {
            let band_top = right_cont.top + l.cont_pad;
            let bar = r(
                right_cont.left + l.cont_pad,
                band_top + (l.section_title_h - SECTION_BAR_H) * 0.5,
                SECTION_BAR_W,
                SECTION_BAR_H,
            );
            c.fill_rr_grad(bar, SECTION_BAR_W * 0.5, acc.tile_top, acc.tile_bottom, 1.0);
            c.text(
                f.section(),
                &c.text,
                sec.title,
                D2D_RECT_F {
                    left: right_cont.left + l.cont_pad + SECTION_TITLE_INDENT,
                    top: band_top,
                    right: right_cont.right - l.cont_pad,
                    bottom: band_top + l.section_title_h,
                },
            );
        }

        // ---- v0.10.0：右栏「双栏分组卡片 + 卡片内紧凑行」（数据驱动，整体可滚动）----
        let rows: &[Row] = u.rows.get(sel).map(|v| v.as_slice()).unwrap_or(&[]);
        let title = u.sections.get(sel).map(|s| s.title).unwrap_or("");
        let sec_id = u.sections.get(sel).map(|s| s.id).unwrap_or("");
        let layout_key = (
            sel,
            rows.len(),
            (l.rows.view_h * 10.0).round() as i32,
            (l.rows.scroll_max * 10.0).round() as i32,
        );
        let log_layout = u.layout_log_key != Some(layout_key);
        if log_layout {
            crate::logline!(
                "settings rows section=\"{}\" rows={} cards={} content_h={:.1} view_h={:.1} scrollable={} offset={:.1} max={:.1} row_h={:.1} cols=2 id={}",
                title,
                rows.len(),
                l.cards.len(),
                l.rows.content_h,
                l.rows.view_h,
                l.rows.scroll_max > 0.5,
                l.row_scroll,
                l.rows.scroll_max,
                l.row_h,
                sec_id
            );
        }
          // 卡片/行只在可视窗口内绘制：矩形裁剪用 PushAxisAlignedClip。
          // （不要用 PushLayer：ID2D1DCRenderTarget 的 layer 几何裁剪不可靠 —— 之前的成员踩过坑。）
          let view = l.row_view;
          // v0.25.1：卡片阴影单独一遍，裁剪窗向外扩 CARD_SHADOW_CLIP_PAD（12 DIP）。
          // 旧版阴影在 `view` 内画 → 卡片左/上/下角的外扩阴影被硬裁成直角，视觉上像与卡片错位的「内阴影角」；
          // 外扩窗仍限制在右栏容器内（view 四周到容器边缘正好 12 DIP），不会漏到面板外。
          // 卡片本体/内容仍严格裁剪到 view，滚出视区时不会露到标题区。
          let shadow_clip = r(
              view.left - CARD_SHADOW_CLIP_PAD,
              view.top - CARD_SHADOW_CLIP_PAD,
              (view.right - view.left) + 2.0 * CARD_SHADOW_CLIP_PAD,
              (view.bottom - view.top) + 2.0 * CARD_SHADOW_CLIP_PAD,
          );
          unsafe {
              let _ = rt.PushAxisAlignedClip(&shadow_clip, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
          }
          let shadow_max = CARD_SHADOW_STEP * CARD_SHADOW_LAYERS as f32;
          for card in &l.cards {
              if card.rect.bottom + CARD_SHADOW_DY + shadow_max < shadow_clip.top - 0.5
                  || card.rect.top + CARD_SHADOW_DY - shadow_max > shadow_clip.bottom + 0.5
              {
                  continue;
              }
              c.card_shadow(&u.factory, card.rect, CARD_R, scale);
          }
          unsafe {
              let _ = rt.PopAxisAlignedClip();
          }
          unsafe {
              let _ = rt.PushAxisAlignedClip(&view, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
          }
        // v0.11.3：滑块头任务（EndDraw 后统一回读真实背景 → 合成）
        let mut slider_tasks: Vec<ThumbTask> = Vec::new();
        let mut iterated = 0usize;
        let mut visible_in_view = 0usize;
          // ---- 卡片层：卡片底 + 描边 + 顶部高光 + 卡片标题（色点 + 组名）+ 卡内行分隔线（阴影已在上方单独绘制）----
          for card in &l.cards {
              if card.rect.bottom < view.top - 0.5 || card.rect.top > view.bottom + 0.5 {
                  continue;
              }
              // v0.25.1：卡片本体与面板/容器/阴影统一为 squircle（n=4.6，半径 12 DIP）。
              // 旧版卡片用 D2D 圆弧圆角矩形（fill_rr/stroke_rr），而容器与阴影是 superellipse → 角形不一致。
              c.fill_super_rr(&u.factory, card.rect, CARD_R, &c.card_bg);
              c.stroke_hairline(&u.factory, card.rect, CARD_R, scale, &c.card_border);
            if pal.card_highlight_alpha > 0.001 {
                // 深色卡片：顶部 1 device px 白高光（替代不可见的落影，勾出卡片上沿）。
                let top_line = r(
                    card.rect.left + CARD_R,
                    card.rect.top + hair * 0.5,
                    (card.rect.right - card.rect.left) - 2.0 * CARD_R,
                    hair,
                );
                c.fill_rr_a(top_line, hair * 0.5, &c.white, pal.card_highlight_alpha);
            }
            if let Some(h) = card.header {
                if let Some(header_row) = rows.get(h) {
                    let hr = row_rect(&l, h);
                    let dot_cy = (hr.top + hr.bottom) * 0.5;
                    c.circle(
                        hr.left + CARD_DOT_DIP * 0.5,
                        dot_cy,
                        CARD_DOT_DIP * 0.5,
                        &c.sec_dot[acc_idx],
                    );
                    c.text(
                        f.card(),
                        &c.muted,
                        header_row.label,
                        D2D_RECT_F {
                            left: hr.left + CARD_DOT_DIP + 8.0,
                            top: hr.top,
                            right: hr.right,
                            bottom: hr.bottom,
                        },
                    );
                }
            }
            for k in (card.first + 1)..card.end {
                let rr = row_rect(&l, k);
                c.fill_rect(
                    r(rr.left + 6.0, rr.top - hair * 0.5, (rr.right - rr.left) - 12.0, hair),
                    &c.card_sep,
                );
            }
        }
        // ---- 行层：标签 + 描述 + 控件（v0.11.0：主题色 + 轻量过渡动效）----
        for (i, row) in rows.iter().enumerate() {
            iterated += 1;
            let rect = row_rect(&l, i);
            // 验收用：记录这一行 label/desc/value 的宽度与槽位余量（DIP，只记一次；滚出视区也记）。
            log_row_fit(u, &l, sel, i, row);
            // 整行被滚出可视窗口：跳过绘制（滚动/命中仍按绝对行位置计算）。
            if rect.bottom < view.top - 0.5 || rect.top > view.bottom + 0.5 {
                continue;
            }
            // 卡片标题已在卡片层画完；Header 行不再单独绘制。
            if row.kind == RowKind::Header {
                continue;
            }
            visible_in_view += 1;
            let row_r = 10.0;
            // 行级动效进度（只影响绘制）：
            let row_hover_t = hover_amt(u, AnimKey::RowHover(sel, i), u.hover_row == Some(i));
            let ctrl_hover_t = hover_amt(
                u,
                AnimKey::CtrlHover(sel, i),
                u.hover_ctl.map_or(false, |c| c.row == i),
            );
            let press_t = u.anim.value_or(AnimKey::Press(sel, i), 0.0);
            let hovering_part = u.hover_ctl.filter(|c| c.row == i).map(|c| c.part as usize);
            let pressing_part = u.press_ctl.filter(|c| c.row == i).map(|c| c.part as usize);
            let focused_here = u.focused && i == u.row && !row.disabled;
            // 行底色：动作确认态 > 置灰（不画）> 聚焦（焦点底 + 左侧 accent 竖条 + accent 细环）> hover 淡入。
            if action_armed(u, sel, i) {
                c.fill_rr(rect, row_r, &c.accent_soft);
            } else if row.disabled {
                // 置灰行不画 hover/聚焦高亮（不可操作，不能给出可点的暗示）。
            } else if focused_here {
                c.fill_rr(rect, row_r, &c.row_focus_bg);
                c.fill_rr(focus_bar_rect(rect), FOCUS_BAR_W * 0.5, &c.accent);
                c.stroke_rr_a(
                    r(
                        rect.left + hair * 0.5,
                        rect.top + hair * 0.5,
                        (rect.right - rect.left) - hair,
                        (rect.bottom - rect.top) - hair,
                    ),
                    row_r,
                    &c.accent,
                    hair,
                    0.30,
                );
            } else if row_hover_t > 0.001 {
                c.fill_rr_a(rect, row_r, &c.row_hover, row_hover_t);
            }
            let label_b = if row.disabled {
                &c.disabled
            } else if row.kind == RowKind::Info {
                &c.muted
            } else {
                &c.text
            };
            c.text(f.label(), label_b, row.label, label_rect(&l, i, row));
            if !row.desc.is_empty() {
                let desc_b = if row.disabled {
                    &c.disabled
                } else if row.kind == RowKind::Info {
                    &c.tertiary
                } else {
                    &c.muted
                };
                c.text(f.desc(), desc_b, row.desc, desc_rect(&l, i, row));
            }
            match row.kind {
                RowKind::Slider => {
                    // v0.11.2：滑块（静止纯白胶囊 / 按下玻璃气泡；CPU 解析合成，见 liquid_thumb.rs）
                    let (tx, tw, cy) = track_rects(&l, i);
                    let span = (row.max - row.min).max(1) as f32;
                    let t = ((row.value - row.min) as f32 / span).clamp(0.0, 1.0);
                    // 底部行色（卡底 + hover 混合；焦点行用焦点底）——轨道/玻璃头的「身后背景」同源。
                    let row_bg = if focused_here {
                        rgb01(pal.row_focus_bg)
                    } else {
                        crate::liquid_thumb::mix_rgb(
                            rgb01(pal.card_bg),
                            rgb01(pal.row_hover),
                            row_hover_t,
                        )
                    };
                    let track_alpha = if pal.dark { 0.36 } else { 0.32 };
                    let track_rgb = crate::liquid_thumb::track_color(row_bg, track_alpha);
                    let th = crate::liquid_thumb::TRACK_H;
                    let ty = cy - th * 0.5;
                    // 轨道 6 DIP 胶囊：底色 + 顶部 1px 内高光 + 底部内阴影（feiyu 同款）。
                    c.fill_rr_rgb(r(tx, ty, tw, th), th * 0.5, track_rgb, 1.0);
                    c.fill_rr_a(
                        r(tx + 3.0, ty + 0.9, (tw - 6.0).max(0.0), 1.2),
                        0.6,
                        &c.white,
                        if pal.dark { 0.16 } else { 0.34 },
                    );
                    c.fill_rr_a(
                        r(tx + 3.0, ty + th - 2.1, (tw - 6.0).max(0.0), 1.2),
                        0.6,
                        &c.shadow,
                        if pal.dark { 0.42 } else { 0.18 },
                    );
                    // 填充：终点跟滑块头中心一致（行程内缩 20：t=0 填充 20、t=1 填充 120，与头中心齐）。
                    let kx = crate::liquid_thumb::thumb_center_x(tx, tw, t);
                    let fill_w = if row.disabled { 0.0 } else { (kx - tx).max(0.0) };
                    if fill_w > 0.001 {
                        // v0.11.4：蓝色槽**纯扁平化**——单一 `#0091FF` 圆角矩形（r=th/2，圆头端保留）；
                        // 无三停渐变、无顶/蓝内高光、无描边、无内阴影、无发光；真实背景采样自动带出同一扁平色。
                        c.fill_rr_rgb(
                            r(tx, ty, fill_w.max(th), th),
                            th * 0.5,
                            crate::liquid_thumb::FILL_RGB,
                            1.0,
                        );
                    }
                    // 滑块头：36×22 纯白静止；按下 1.5× 玻璃气泡（OutBack 170ms / 回弹 180ms）。
                    // v0.11.3 探针：row1 固定点（fill 700,225 / track 855,225）在画 thumb 前从 DIB 读真实像素；
                    // EndDraw 后再读一次比对（pre==post 证明 DIB 回读=最终提交帧像素）。
                    let press = u.anim.value_or(AnimKey::Press(sel, i), 0.0).clamp(0.0, 1.1);
                    let hover_amt = if row.disabled { 0.0 } else { ctrl_hover_t.clamp(0.0, 1.0) };
                    // v0.11.3：thumb 延后到本帧 EndDraw 之后合成——届时 DIB 才是「当前帧真实像素」。
                    // 届时从 DIB 回读 thumb 包围盒（卡底/hover/焦点 + 轨道 + 填充端头 + 高光/内阴影 + 值文本若入区）
                    // 作为真实背景，渲染玻璃/磨砂后 CPU 合成回 DIB（见 draw_layered_frame 尾部）。
                    slider_tasks.push(ThumbTask {
                        sel,
                        row: i,
                        params: crate::liquid_thumb::ThumbParams {
                            dark: pal.dark,
                            dpi: scale,
                            center: (kx, cy),
                            press,
                            hover: hover_amt,
                            track: (tx, tw, cy),
                            fill_w,
                            bg: row_bg,
                            bg_hash: 0,
                        },
                        opacity: if row.disabled { 0.55 } else { 1.0 },
                    });
                    c.text(
                        f.value(),
                        if row.disabled { &c.disabled } else { &c.text },
                        &row.text(),
                        value_rect(&l, i),
                    );
                }
                RowKind::Choice => {
                    let opts = row.options;
                    let rects = choice_rects(&l, i, opts.len());
                    // 选中过渡：1.0=静态；<1 时旧选中与现选中交叉淡入，新胶囊 0.94→1.03→1.00 回弹。
                    let ct = u.anim.value_or(AnimKey::Choice(sel, i), 1.0).clamp(0.0, 1.0);
                    let from_idx = u.anim.choice_from.get(&(sel, i)).copied();
                    let transition = from_idx.is_some() && ct < 0.999;
                    let pill_cy = rects.first().map(|q| (q.top + q.bottom) * 0.5).unwrap_or(0.0);
                    for (oi, opt) in opts.iter().enumerate() {
                        let on = oi as i32 == row.value;
                        // v0.8：单个选项置灰（保留显示、不可选、文字降一档灰）。
                        let opt_off = oi < 8 && (row.choices_disabled & (1u8 << oi)) != 0;
                        let is_hovered = !row.disabled
                            && !opt_off
                            && hovering_part == Some(oi)
                            && ctrl_hover_t > 0.001;
                        let is_pressed = pressing_part == Some(oi) && press_t > 0.001;
                        let is_old = transition && from_idx == Some(oi as i32);
                        // 缩放：按下 0.96；选中过渡中的新胶囊按回弹曲线；其余 1.0（静态无变换）。
                        let scale = if is_pressed {
                            1.0 - (1.0 - PRESS_SCALE_PILL) * press_t.clamp(0.0, 1.0)
                        } else if on && transition {
                            choice_pop_scale(ct)
                        } else {
                            1.0
                        };
                        let draw_pill = |c: &Ctx<'_>| {
                            if transition {
                                let w_new = if on { ct } else { 0.0 };
                                let w_old = if is_old { 1.0 - ct } else { 0.0 };
                                // 未选底（hover 用 pill_hover 淡入）。
                                c.fill_rr(rects[oi], PILL_H * 0.5, &c.pill_bg);
                                if is_hovered {
                                    c.fill_rr_a(rects[oi], PILL_H * 0.5, &c.pill_hover, ctrl_hover_t);
                                }
                                // 新选中渐变淡入 / 旧选中渐变淡出。
                                if w_new > 0.001 {
                                    c.fill_rr_grad(
                                        rects[oi],
                                        PILL_H * 0.5,
                                        pal.fill_top,
                                        pal.fill_bottom,
                                        w_new,
                                    );
                                }
                                if w_old > 0.001 {
                                    c.fill_rr_grad(
                                        rects[oi],
                                        PILL_H * 0.5,
                                        pal.fill_top,
                                        pal.fill_bottom,
                                        w_old,
                                    );
                                }
                                // 文字：基础色常驻（hover 时提亮到主文字），白字按选中权重淡入（完成态 t=1 走静态分支）。
                                let base = if opt_off {
                                    &c.disabled
                                } else if is_hovered {
                                    &c.text
                                } else {
                                    &c.muted
                                };
                                c.text(f.center(), base, opt, rects[oi]);
                                let w_txt = w_new.max(w_old);
                                if w_txt > 0.001 {
                                    c.text_a(f.center(), &c.white, opt, rects[oi], w_txt);
                                }
                            } else {
                                // 静态分支：选中 = 白字渐变；未选 = pill_bg + hover 淡入；禁用 = disabled。
                                let is_sel = on && !row.disabled && !opt_off;
                                if is_sel {
                                    c.fill_rr_grad(
                                        rects[oi],
                                        PILL_H * 0.5,
                                        pal.fill_top,
                                        pal.fill_bottom,
                                        1.0,
                                    );
                                } else {
                                    c.fill_rr(rects[oi], PILL_H * 0.5, &c.pill_bg);
                                    if is_hovered {
                                        c.fill_rr_a(rects[oi], PILL_H * 0.5, &c.pill_hover, ctrl_hover_t);
                                    }
                                }
                                let fg = if opt_off {
                                    &c.disabled
                                } else if is_sel {
                                    &c.white
                                } else if is_hovered {
                                    &c.text
                                } else {
                                    &c.muted
                                };
                                c.text(f.center(), fg, opt, rects[oi]);
                            }
                        };
                        if (scale - 1.0).abs() > 1e-4 {
                            let cx0 = (rects[oi].left + rects[oi].right) * 0.5;
                            c.scaled(cx0, pill_cy, scale, |c| draw_pill(c));
                        } else {
                            draw_pill(&c);
                        }
                    }
                }
                RowKind::Toggle => {
                    let tr = toggle_rect(&l, i);
                    // 进度：无 tween 时 = 当前值（静态）；有 tween 按 140ms ease-out 滑动。
                    let tp = u.anim.value_or(AnimKey::Toggle(sel, i), row.value as f32).clamp(0.0, 1.0);
                    let hover_amt = if row.disabled { 0.0 } else { ctrl_hover_t.clamp(0.0, 1.0) };
                    let press_amt = if row.disabled { 0.0 } else { press_t.clamp(0.0, 1.0) };
                    // 轨道底 + 1 device px 内描边（OFF 态）；ON 渐变按 tp 淡入（tp=1 精确覆盖 → 静态）。
                    c.fill_rr(tr, TOGGLE_H * 0.5, &c.track);
                    c.stroke_rr(
                        r(tr.left + hair * 0.5, tr.top + hair * 0.5, (tr.right - tr.left) - hair, (tr.bottom - tr.top) - hair),
                        TOGGLE_H * 0.5 - hair * 0.5,
                        &c.track_border,
                        hair,
                    );
                    if !row.disabled && tp > 0.001 {
                        c.fill_rr_grad(
                            r(tr.left + hair * 0.5, tr.top + hair * 0.5, (tr.right - tr.left) - hair, (tr.bottom - tr.top) - hair),
                            TOGGLE_H * 0.5 - hair * 0.5,
                            pal.toggle_top,
                            pal.toggle_bottom,
                            tp,
                        );
                    }
                    // 手柄：白圆 r=10，阴影常驻；hover 放大 1.06×，按下微缩 0.90×（相乘 → 约 0.954）。
                    let kx = tr.left + TOGGLE_H * 0.5 + (TOGGLE_W - TOGGLE_H) * tp;
                    let ky = (tr.top + tr.bottom) * 0.5;
                    let kscale = (1.0 + TOGGLE_HOVER_SCALE * hover_amt) * (1.0 - TOGGLE_PRESS_SCALE * press_amt);
                    let kr = 10.0 * kscale;
                    c.circle(kx, ky + 1.0, kr + 0.8, &c.knob_shadow);
                    c.circle(kx, ky, kr, &c.knob);
                }
                RowKind::Header => {
                    // 卡片标题已在卡片层画完（这里兜底）。
                }
                RowKind::Info => {
                    let vr = info_value_rect(&l, i);
                    let max_w = (vr.right - vr.left).max(1.0);
                    let shown = ellipsis_middle(&u.dwrite, f.info_value(), row.value_text, max_w);
                    if shown != row.value_text && !INFO_TRUNC_LOGGED.swap(true, Ordering::Relaxed) {
                        crate::logline!(
                            "settings info truncated label={} full_chars={} shown_chars={} max_w={:.1}",
                            row.label,
                            row.value_text.chars().count(),
                            shown.chars().count(),
                            max_w
                        );
                    }
                    c.text(f.info_value(), &c.tertiary, &shown, vr);
                }
                  RowKind::Action => {
                      let armed = action_armed(u, sel, i);
                      let (idle, confirm, _key) = action_texts(row);
                    let br = action_button_rect(&l, i);
                    let hover_amt = ctrl_hover_t.clamp(0.0, 1.0);
                    let scale = 1.0 - (1.0 - PRESS_SCALE_ACTION) * press_t.clamp(0.0, 1.0);
                    let draw_btn = |c: &Ctx<'_>| {
                        let bh = br.bottom - br.top;
                        if armed {
                            // 确认态：外圈 accent 柔光（hover 时）+ 白字渐变按钮。
                            if hover_amt > 0.001 {
                                c.fill_rr_a(
                                    r(br.left - 2.0, br.top - 2.0, (br.right - br.left) + 4.0, bh + 4.0),
                                    (bh + 4.0) * 0.5,
                                    &c.accent,
                                    0.16 * hover_amt,
                                );
                            }
                            c.fill_rr_grad(br, bh * 0.5, pal.fill_top, pal.fill_bottom, 1.0);
                            c.text(f.center(), &c.white, confirm, br);
                        } else {
                            // 待命态：accent_soft 底 + accent_text 字；hover 淡入 accent_soft_hover。
                            c.fill_rr(br, bh * 0.5, &c.accent_soft);
                            if hover_amt > 0.001 {
                                c.fill_rr_a(br, bh * 0.5, &c.accent_soft_hover, hover_amt);
                            }
                            c.text(f.center(), &c.accent_text, idle, br);
                        }
                    };
                    if (scale - 1.0).abs() > 1e-4 {
                        let bcx = (br.left + br.right) * 0.5;
                        let bcy = (br.top + br.bottom) * 0.5;
                        c.scaled(bcx, bcy, scale, |c| draw_btn(c));
                      } else {
                          draw_btn(&c);
                      }
                  }
                  RowKind::ActionPair => {
                      // v0.26.3：两个并排胶囊（上移/下移）；逐按钮 hover/press/置灰。
                      let rects = action_pair_rects(&l, i);
                      let (first, second, _ka, _kb) = action_pair_texts(row);
                      let labels = [first, second];
                      let hover_amt = ctrl_hover_t.clamp(0.0, 1.0);
                      for (bi, rect) in rects.iter().enumerate() {
                          let br = *rect;
                          let bh = br.bottom - br.top;
                          let opt_off = (row.choices_disabled & (1u8 << bi)) != 0;
                          let is_hovered = !row.disabled
                              && !opt_off
                              && hovering_part == Some(bi)
                              && hover_amt > 0.001;
                          let is_pressed = !row.disabled
                              && !opt_off
                              && pressing_part == Some(bi)
                              && press_t > 0.001;
                          let scale = if is_pressed {
                              1.0 - (1.0 - PRESS_SCALE_ACTION) * press_t.clamp(0.0, 1.0)
                          } else {
                              1.0
                          };
                          let draw_btn = |c: &Ctx<'_>| {
                              if opt_off || row.disabled {
                                  // 置灰：保留按钮占位与文字，降一档（与 Choice 置灰胶囊同口径）。
                                  c.fill_rr(br, bh * 0.5, &c.pill_bg);
                                  c.text(f.center(), &c.disabled, labels[bi], br);
                              } else {
                                  // 待命：accent_soft 底 + accent_text 字；hover 淡入 accent_soft_hover。
                                  c.fill_rr(br, bh * 0.5, &c.accent_soft);
                                  if is_hovered {
                                      c.fill_rr_a(br, bh * 0.5, &c.accent_soft_hover, hover_amt);
                                  }
                                  c.text(f.center(), &c.accent_text, labels[bi], br);
                              }
                          };
                          if (scale - 1.0).abs() > 1e-4 {
                              let bcx = (br.left + br.right) * 0.5;
                              let bcy = (br.top + br.bottom) * 0.5;
                              c.scaled(bcx, bcy, scale, |c| draw_btn(c));
                          } else {
                              draw_btn(&c);
                          }
                      }
                  }
              }
        }
        unsafe {
            let _ = rt.PopAxisAlignedClip();
        }
        // ---- 细滚动条（内容超出时显示）：宽 2 DIP、圆角胶囊、距容器右 4、更淡 ----
        if let Some(thumb) = scroll_thumb(&l) {
            let b = if u.scroll_hover { &c.scroll_thumb_hover } else { &c.scroll_thumb };
            c.fill_rr(thumb, (thumb.right - thumb.left) * 0.5, b);
        }
        // ---- 面板外轮廓 1 device px 边框（task-36）：画在最上层；抗锯齿（PER_PRIMITIVE）----
        // 路径中心内缩 0.5 device px → 描边外沿贴面板轮廓，AA 溢出 <0.5 device px（亚像素 alpha，
        // 4K 下圆角平滑无硬阶梯；不会出现实色污染）。
        {
            let (brect, brad, bw) = panel_border_stroke(dip_w, dip_h, scale);
            c.stroke_super_rr(&u.factory, brect, brad, bw, &c.window_border);
        }
        if log_layout {
            crate::logline!(
                "settings rows_drawn section=\"{}\" rows={} iterated={} visible_in_view={} offset={:.1} break_early=0 clip=axis_aligned_scroll=1",
                title,
                rows.len(),
                iterated,
                visible_in_view,
                l.row_scroll
            );
            u.layout_log_key = Some(layout_key);
        }
        match unsafe { rt.EndDraw(None, None) } {
            Ok(()) => {}
            Err(e) => {
                crate::logline!("settings layered EndDraw failed hr=0x{:08X}", e.code().0 as u32);
                u.dc_rt = None;
                u.thumb_cache.clear();
                return;
            }
        }
        // v0.11.3：EndDraw 后 DIB = 当前帧真实像素（D2D 已 flush；行循环中读会拿到上一帧 thumb）。
        // 每个滑块任务：回读 thumb 包围盒真实背景 → 哈希 → 缓存命中/重算 → CPU src-over 合成回 DIB。
        // 真实像素探针：在 miss 日志里记录 BgSample 在包围盒左右边缘（thumb 之外，阴影可忽略）的实际像素 px0/px1，
        // analyze 用它们与最终截图同坐标逐通道核对（真实回读 == 截图）。

        for task in &slider_tasks {
            let mut params = task.params;
            let (bw_i, bh_i, bo_i) = crate::liquid_thumb::thumb_image_size(&params);
            let mut bg_sample: Option<crate::liquid_thumb::BgSample> = None;
            if let Some(px) = panel_region_rgb(u, bo_i.0, bo_i.1, bw_i, bh_i) {
                let rgb: Vec<[u8; 3]> = px.iter().map(|q| [q[0], q[1], q[2]]).collect();
                let s = crate::liquid_thumb::BgSample {
                    origin: bo_i,
                    w: bw_i,
                    h: bh_i,
                    rgb,
                };
                params.bg_hash = crate::liquid_thumb::bg_sample_hash(&s);
                bg_sample = Some(s);
            }
            let bg_real = bg_sample.is_some();
            let key = crate::liquid_thumb::thumb_key(&params);
            let ck = (task.sel, task.row);
            let need = !u.thumb_cache.get(&ck).map_or(false, |tc| tc.key == key);
            if need {
                let t0 = Instant::now();
                let img = crate::liquid_thumb::render_liquid_thumb(&params, bg_sample.as_ref());
                let ms = t0.elapsed().as_secs_f32() * 1000.0;
                let (iw, ih) = (img.w, img.h);
                // 真实像素探针：包围盒左缘 +2 px / 右缘 -3 px（cy 行；thumb 之外，阴影 ≤~1/255）
                let cyd = (params.center.1 * params.dpi).round() as i32;
                let (p0x, p0y, p0r, p0g, p0b, p1x, p1y, p1r, p1g, p1b) =
                    if let Some(s) = bg_sample.as_ref() {
                        let get = |x: i32, y: i32| -> [u8; 3] {
                            let lx = (x - s.origin.0).clamp(0, s.w - 1);
                            let ly = (y - s.origin.1).clamp(0, s.h - 1);
                            s.rgb[(ly * s.w + lx) as usize]
                        };
                        let x0 = s.origin.0 + 2;
                        let x1 = s.origin.0 + s.w - 3;
                        let c0 = get(x0, cyd);
                        let c1 = get(x1, cyd);
                        (x0, cyd, c0[0], c0[1], c0[2], x1, cyd, c1[0], c1[1], c1[2])
                    } else {
                        (0, 0, 0, 0, 0, 0, 0, 0, 0, 0)
                    };
                u.thumb_cache.insert(
                    ck,
                    ThumbCache {
                        key,
                        pixels: img.pixels,
                        w: img.w,
                        h: img.h,
                        origin_dev: img.origin_dev,
                    },
                );
                u.thumb_miss += 1;
                u.thumb_last_hit = false;
                u.thumb_ms_max = u.thumb_ms_max.max(ms);
                u.thumb_ms_sum += ms as f64;
                u.thumb_render_n += 1;
                crate::logline!(
                    "settings slider thumb cache miss row={} dark={} press={:.2} hover={:.2} bg={} hash={:016x} w={} h={} render_ms={:.2} px0=({},{},{},{},{}) px1=({},{},{},{},{})",
                    task.row,
                    if params.dark { 1 } else { 0 },
                    params.press,
                    params.hover,
                    if bg_real { "real" } else { "analytic" },
                    params.bg_hash,
                    iw,
                    ih,
                    ms,
                    p0x, p0y, p0r, p0g, p0b,
                    p1x, p1y, p1r, p1g, p1b,
                );
            } else {
                u.thumb_hit += 1;
                if !u.thumb_last_hit {
                    u.thumb_last_hit = true;
                    crate::logline!(
                        "settings slider thumb cache hit row={} dark={} press={:.2} hover={:.2} hit_total={} miss_total={}",
                        task.row,
                        if params.dark { 1 } else { 0 },
                        params.press,
                        params.hover,
                        u.thumb_hit,
                        u.thumb_miss
                    );
                }
            }
            if let Some(tc) = u.thumb_cache.get(&ck) {
                if tc.key == key {
                    composite_thumb_to_dib(
                        u,
                        tc.origin_dev,
                        tc.w as i32,
                        tc.h as i32,
                        &tc.pixels,
                        task.opacity,
                    );
                }
            }
        }
        // task-42 验收：可选导出面板窗口 A 的 ULW DIB（环境变量 gate，只导一次）。
        maybe_dump_panel_bmp(u);
    });
}

/// 重入保护：`UpdateLayeredWindow` 会派发消息，嵌套 WM_PAINT 必须直接跳过。
/// 用 RAII guard（audit-v3 P4）：即使 `draw_layered_frame`/`present_layered` 在 Rust 侧
/// panic，Drop 也会复位标志；不会留下永久 true 导致设置窗黑屏。
struct RenderGuard;

impl RenderGuard {
    fn acquire() -> Option<Self> {
        if RENDERING.swap(true, Ordering::Relaxed) {
            None
        } else {
            Some(Self)
        }
    }
}

impl Drop for RenderGuard {
    fn drop(&mut self) {
        RENDERING.store(false, Ordering::Relaxed);
    }
}

/// v0.23.0：把离屏 DIB（memdc）BitBlt 到窗口客户区 DC（非 layered 的标准窗口提交）。
fn present_window_dc(hwnd: HWND) {
    let buf = with_ui(|u| (u.mem_dc, u.layered_size));
    let Some((Some(memdc), (w, h))) = buf else { return };
    if w <= 0 || h <= 0 {
        return;
    }
    unsafe {
        let hdc = GetDC(Some(hwnd));
        if !hdc.0.is_null() {
            let _ = BitBlt(hdc, 0, 0, w, h, Some(memdc), 0, 0, SRCCOPY);
            let _ = ReleaseDC(Some(hwnd), hdc);
        }
    }
}

/// 渲染一帧并提交；非 layered：D2D→DIB 后 BitBlt 到窗口 DC。重入保护避免 WM_PAINT 嵌套重入。
fn render_layered(hwnd: HWND) {
    if FIRST_LAYER_FRAME.swap(false, Ordering::Relaxed) {
        crate::logline!("settings native first frame render");
    }
    let Some(_guard) = RenderGuard::acquire() else { return };
    draw_layered_frame();
    present_window_dc(hwnd);
}

// 让格式取用更短：给 Formats 加访问器（避免每个字段都写一遍）
impl Formats {
    fn title(&self) -> &IDWriteTextFormat {
        &self.title
    }
    fn section(&self) -> &IDWriteTextFormat {
        &self.section
    }
    fn nav(&self) -> &IDWriteTextFormat {
        &self.nav
    }
    fn nav_sel(&self) -> &IDWriteTextFormat {
        &self.nav_sel
    }
    fn card(&self) -> &IDWriteTextFormat {
        &self.card
    }
    fn label(&self) -> &IDWriteTextFormat {
        &self.label
    }
    fn desc(&self) -> &IDWriteTextFormat {
        &self.desc
    }
    fn value(&self) -> &IDWriteTextFormat {
        &self.value
    }
    fn info_value(&self) -> &IDWriteTextFormat {
        &self.info_value
    }
    fn center(&self) -> &IDWriteTextFormat {
        &self.center
    }
    fn footer(&self) -> &IDWriteTextFormat {
        &self.footer
    }
}

// ---------------------------------------------------------------- 交互辅助

fn to_dip(u: &Ui, lp: LPARAM) -> (f32, f32) {
    let x = (lp.0 as u32 & 0xFFFF) as i16 as i32;
    let y = ((lp.0 as u32 >> 16) & 0xFFFF) as i16 as i32;
    // task-42：面板窗口客户区 = 面板本身，命中/悬停直接用客户区 DIP（不再减 PAD）。
    (x as f32 / u.scale, y as f32 / u.scale)
}

fn inside(rect: D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom
}

/// 客户区 DIP 尺寸 = 面板 DIP 尺寸（task-42：面板窗口客户区就是面板）。
fn client_dip(u: &Ui) -> (f32, f32) {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(u.hwnd, &mut rc);
    }
    let scale = u.dpi as f32 / 96.0;
    (
        (rc.right - rc.left) as f32 / scale,
        (rc.bottom - rc.top) as f32 / scale,
    )
}

fn log_section(u: &Ui) {
    if let Some(sec) = u.sections.get(u.selected) {
        crate::logline!(
            "settings section=\"{}\" id={} index={} rows={}",
            sec.title,
            sec.id,
            u.selected,
            u.rows.get(u.selected).map(|r| r.len()).unwrap_or(0)
        );
    }
}

// ---------------------------------------------------------------- 右栏滚动（target → current 平滑动画）

/// 按当前分项（选中项）的行数+**当前绘制偏移 current**构造 Layout。
/// 绘制 / 滚动条 / 命中测试必须用同一个 current（不能拿 target，否则画面与点击对不上）。
fn layout_for(u: &Ui, dip_w: f32, dip_h: f32) -> Layout {
    let sel = u.selected.min(u.sections.len().saturating_sub(1));
    let rows = u.rows.get(sel).map(|r| r.as_slice()).unwrap_or(&[]);
    let mut l = layout_rows(dip_w, dip_h, rows, selected_scroll_current(u));
    // 导航项按真实分区数自适应（分区变多时压缩行高，全部落在 footer 之上）。
    adapt_nav_items(&mut l, u.sections.len());
    l
}

fn selected_scroll_target(u: &Ui) -> f32 {
    let sel = u.selected.min(u.sections.len().saturating_sub(1));
    u.scroll_target.get(sel).copied().unwrap_or(0.0)
}

fn selected_scroll_current(u: &Ui) -> f32 {
    let sel = u.selected.min(u.sections.len().saturating_sub(1));
    u.scroll_current.get(sel).copied().unwrap_or(0.0)
}

/// 当前分项行区度量：(滚轮单行步进 = ROW_H, view_h, content_h, scroll_max)。
fn selected_scroll_limits(u: &Ui) -> (f32, f32, f32, f32) {
    let sel = u.selected.min(u.sections.len().saturating_sub(1));
    section_scroll_limits(u, sel)
}

fn section_scroll_limits(u: &Ui, section: usize) -> (f32, f32, f32, f32) {
    let (dw, dh) = client_dip(u);
    let rows = u.rows.get(section).map(|r| r.as_slice()).unwrap_or(&[]);
    let l = layout_rows(dw, dh, rows, 0.0);
    (l.row_h + l.row_gap, l.rows.view_h, l.rows.content_h, l.rows.scroll_max)
}

/// 按新行数/窗口尺寸重新钳制某分项的 target 与 current（B 热更新行数据/DPI 变化时调用）。
fn clamp_section_scroll(u: &mut Ui, section: usize) {
    let (_, _, _, max) = section_scroll_limits(u, section);
    if let Some(slot) = u.scroll_target.get_mut(section) {
        *slot = clamp_scroll(*slot, max);
    }
    if let Some(slot) = u.scroll_current.get_mut(section) {
        *slot = clamp_scroll(*slot, max);
    }
}

/// 缓动一步：指数平滑逼近 target；返回 (新 current, 是否收敛)。
///
/// - 不过冲：`next` 永远不越过 target（指数平滑单调，这里再 clamp 兜底）。
/// - 收敛判定：`|target-next| < SCROLL_SETTLE_EPS`，或动画时长到上限（吃掉指数平滑的长尾，
///   保证 150–300ms 内收尾），或帧数硬上限（异常兜底）。
fn anim_step(current: f32, target: f32, frames: u32, elapsed_ms: f32) -> (f32, bool) {
    let delta = target - current;
    let mut next = current + delta * SCROLL_EASE_K;
    next = if delta >= 0.0 { next.min(target) } else { next.max(target) };
    if (target - next).abs() < SCROLL_SETTLE_EPS
        || elapsed_ms >= SCROLL_ANIM_MAX_MS
        || frames >= 32
    {
        (target, true)
    } else {
        (next, false)
    }
}

/// 输入改动 target 后确保动画定时器在跑（动画中则继续跑，不重置帧数）。
fn ensure_scroll_anim(u: &mut Ui) {
    let target = selected_scroll_target(u);
    let current = selected_scroll_current(u);
    if (target - current).abs() < 0.01 {
        return;
    }
    if u.reduced_motion {
        // v0.11.0：系统「减少动画」→ 滚动直接吸附，不起 16ms 滚动定时器（与控件动效同口径）。
        let sel = u.selected.min(u.sections.len().saturating_sub(1));
        if sel < u.scroll_current.len() {
            u.scroll_current[sel] = target;
        }
        crate::logline!(
            "settings scroll snap reduced_motion=1 from={:.1} to={:.1} timer=off",
            current,
            target
        );
        return;
    }
    if u.scroll_anim {
        return;
    }
    u.scroll_anim = true;
    u.scroll_anim_frames = 0;
    u.scroll_anim_start = Some(Instant::now());
    unsafe {
        let _ = SetTimer(Some(u.hwnd), SCROLL_TIMER_ID, SCROLL_TIMER_MS, None);
    }
    crate::logline!(
        "settings scroll anim from={:.1} to={:.1} timer_ms={} k={:.2} eps={:.1}",
        current,
        target,
        SCROLL_TIMER_MS,
        SCROLL_EASE_K,
        SCROLL_SETTLE_EPS
    );
}

/// 立即把所有分项的 current 吸附到 target 并停掉动画（切分项 / 行数据变化 / DPI 变化用）。
fn scroll_snap_all(u: &mut Ui, reason: &str) {
    let frames = u.scroll_anim_frames;
    let ms = u
        .scroll_anim_start
        .map(|t| t.elapsed().as_secs_f32() * 1000.0)
        .unwrap_or(0.0);
    let at = selected_scroll_current(u);
    let was_anim = u.scroll_anim;
    let n = u.scroll_current.len().min(u.scroll_target.len());
    for i in 0..n {
        u.scroll_current[i] = u.scroll_target[i];
    }
    u.scroll_anim = false;
    u.scroll_anim_frames = 0;
    u.scroll_anim_start = None;
    unsafe {
        let _ = KillTimer(Some(u.hwnd), SCROLL_TIMER_ID);
    }
    if was_anim {
        crate::logline!(
            "settings scroll settled at={:.1} frames={} ms={:.0} reason={} timer=off",
            at,
            frames,
            ms,
            reason
        );
    }
}

/// 输入：把当前分项的 target 钳制后写入（**不改 current**），并启动/续跑动画。
/// 日志里 `offset` 报 target（输入只改 target），`current` 另列便于看动画起点。
fn scroll_set_target(u: &mut Ui, target: f32) {
    let sel = u.selected.min(u.sections.len().saturating_sub(1));
    let (_, view_h, content_h, max) = section_scroll_limits(u, sel);
    let old_target = u.scroll_target.get(sel).copied().unwrap_or(0.0);
    let new_target = clamp_scroll(target, max);
    if sel < u.scroll_target.len() {
        u.scroll_target[sel] = new_target;
    }
    let cur = u.scroll_current.get(sel).copied().unwrap_or(0.0);
    let title = u.sections.get(sel).map(|s| s.title).unwrap_or("");
    crate::logline!(
        "settings scroll dy={} offset={:.1} max={:.1} target={:.1} current={:.1} content_h={:.1} view_h={:.1} section=\"{}\"",
        (new_target - old_target).round() as i32,
        new_target,
        max,
        new_target,
        cur,
        content_h,
        view_h,
        title
    );
    ensure_scroll_anim(u);
}

/// 当前分项相对滚动 delta（滚轮/PageUp/PageDown 共用；只改 target）。
fn scroll_by(u: &mut Ui, delta: f32) {
    let old_target = selected_scroll_target(u);
    scroll_set_target(u, old_target + delta);
}

/// 当前分项滚到绝对位置（Home/End 用；只改 target）。
fn scroll_to(u: &mut Ui, target: f32) {
    scroll_set_target(u, target);
}

/// v0.10.0：Tab 移动焦点后，把焦点行滚进可视窗口（内容不足一屏时是 no-op）。
fn ensure_focused_row_visible(u: &mut Ui) {
    let sel = u.selected.min(u.sections.len().saturating_sub(1));
    let rows = u.rows.get(sel).map(|r| r.as_slice()).unwrap_or(&[]);
    if rows.is_empty() || u.row >= rows.len() {
        return;
    }
    let (dw, dh) = client_dip(u);
    let l = layout_for(u, dw, dh);
    let rect = row_rect(&l, u.row);
    let mut target = selected_scroll_target(u);
    if rect.top < l.row_view.top {
        target -= l.row_view.top - rect.top;
    } else if rect.bottom > l.row_view.bottom {
        target += rect.bottom - l.row_view.bottom;
    }
    target = clamp_scroll(target, l.rows.scroll_max);
    if (target - selected_scroll_target(u)).abs() > 0.01 {
        scroll_to(u, target);
    }
}

/// 定时器每帧：current 逼近 target；收敛后停表（静止绝不空转）。
fn scroll_anim_tick(u: &mut Ui) {
    if !u.scroll_anim {
        unsafe {
            let _ = KillTimer(Some(u.hwnd), SCROLL_TIMER_ID);
        }
        return;
    }
    let frames = u.scroll_anim_frames;
    let elapsed_ms = u
        .scroll_anim_start
        .map(|t| t.elapsed().as_secs_f32() * 1000.0)
        .unwrap_or(0.0);
    let target = selected_scroll_target(u);
    let current = selected_scroll_current(u);
    let (next, settled) = anim_step(current, target, frames, elapsed_ms);
    let sel = u.selected.min(u.sections.len().saturating_sub(1));
    if sel < u.scroll_current.len() {
        u.scroll_current[sel] = next;
    }
    u.scroll_anim_frames = frames + 1;
    if settled {
        // next 已 snap 到 target；日志用实际收敛值。
        let at = u.scroll_current.get(sel).copied().unwrap_or(target);
        crate::logline!(
            "settings scroll settled at={:.1} frames={} ms={:.0} reason=natural timer=off",
            at,
            u.scroll_anim_frames,
            elapsed_ms
        );
        u.scroll_anim = false;
        u.scroll_anim_frames = 0;
        u.scroll_anim_start = None;
        unsafe {
            let _ = KillTimer(Some(u.hwnd), SCROLL_TIMER_ID);
        }
    } else {
        crate::logline!(
            "settings scroll frame={} current={:.1} target={:.1} ms={:.0}",
            u.scroll_anim_frames,
            next,
            target,
            elapsed_ms
        );
    }
    repaint(u.hwnd);
}

// ---------------------------------------------------------------- v0.11.0 控件动效引擎

/// 起一条 tween（显式起点；Choice 选中交叉淡入用）。
///
/// - `reduced_motion` 或 `dur_ms==0` 或 from==to → 不建 tween，直接把显示值落到终值（不启动定时器）；
/// - 否则放入 `tweens` 并确保 16ms 定时器在跑；`log=true` 时记 `settings anim start …`（值过渡证据）。
fn start_tween_explicit(
    u: &mut Ui,
    key: AnimKey,
    from: f32,
    to: f32,
    dur_ms: u32,
    ease: Ease,
    log: bool,
) {
    let dur = if u.reduced_motion { 0 } else { dur_ms };
    if log && dur > 0 {
        crate::logline!(
            "settings anim start key={} from={:.2} to={:.2} dur_ms={} ease={:?} timer=on",
            key.tag(),
            from,
            to,
            dur,
            ease
        );
    }
    u.anim.values.insert(key, from);
    u.anim.tweens.remove(&key);
    if dur == 0 || (from - to).abs() < 1e-6 {
        // 瞬时/减少动画：直接落终态。
        u.anim.values.insert(key, to);
        return;
    }
    u.anim.tweens.insert(key, Tween::new(from, to, dur, ease));
    ensure_anim_timer(u);
}

/// 起一条 tween（从**当前显示值**出发；hover/press/toggle 被中途打断也不跳变）。
fn start_tween(
    u: &mut Ui,
    key: AnimKey,
    from_default: f32,
    to: f32,
    dur_ms: u32,
    ease: Ease,
    log: bool,
) {
    let from = u.anim.value_or(key, from_default);
    start_tween_explicit(u, key, from, to, dur_ms, ease, log);
}

/// 确保 16ms 动效定时器在跑（只在有活动 tween 时调用；静止时不得启动）。
fn ensure_anim_timer(u: &mut Ui) {
    if u.anim_timer_on {
        return;
    }
    u.anim_timer_on = true;
    u.anim_frames = 0;
    u.anim_start = Some(Instant::now());
    unsafe {
        let _ = SetTimer(Some(u.hwnd), ANIM_TIMER_ID, ANIM_TICK_MS, None);
    }
    crate::logline!(
        "settings anim timer on tick_ms={} active={}",
        ANIM_TICK_MS,
        u.anim.tweens.len()
    );
}

/// 动效定时器每帧：推进所有 tween；完成的精确吸附 `to` 并移除；全部收敛后停表（`timer=off`）。
fn anim_tick(u: &mut Ui) {
    if !u.anim_timer_on {
        unsafe {
            let _ = KillTimer(Some(u.hwnd), ANIM_TIMER_ID);
        }
        return;
    }
    let now = Instant::now();
    let keys: Vec<AnimKey> = u.anim.tweens.keys().copied().collect();
    let mut finished: Vec<(AnimKey, f32)> = Vec::new();
    for key in keys {
        let Some(t) = u.anim.tweens.get(&key).copied() else { continue };
        let ms = now.saturating_duration_since(t.start).as_secs_f32() * 1000.0;
        if ms >= t.dur_ms as f32 {
            finished.push((key, t.to));
        } else {
            let v = tween_value(t.from, t.to, ms, t.dur_ms, t.ease);
            if let Some(tt) = u.anim.tweens.get_mut(&key) {
                tt.value = v;
            }
            u.anim.values.insert(key, v);
        }
    }
    for (key, to) in finished {
        u.anim.tweens.remove(&key);
        // 结束态 = 静态：精确吸附到终值（不经浮点误差）。
        u.anim.values.insert(key, to);
        if let AnimKey::Choice(s, r) = key {
            u.anim.choice_from.remove(&(s, r));
        }
        // 按压缩放回弹结束：清掉按下局部（Choice 的按下胶囊据此回到 1.0）。
        if let AnimKey::Press(_s, r) = key {
            if to <= 0.001 && u.press_ctl.map_or(false, |c| c.row == r) {
                u.press_ctl = None;
            }
        }
    }
    u.anim_frames += 1;
    if u.anim.tweens.is_empty() {
        u.anim_timer_on = false;
        let frames = u.anim_frames;
        let ms = u.anim_start.map(|s| s.elapsed().as_secs_f32() * 1000.0).unwrap_or(0.0);
        u.anim_start = None;
        u.anim_frames = 0;
        unsafe {
            let _ = KillTimer(Some(u.hwnd), ANIM_TIMER_ID);
        }
        crate::logline!(
            "settings anim settled frames={} ms={:.0} timer=off",
            frames,
            ms
        );
    }
    repaint(u.hwnd);
}

/// 立即清空控件动效（切分区 / 行数据重铺 / DPI 变化）：停表 + 清 tween/收敛值/Choice 起点。
/// 与 `scroll_snap_all` 同思路：这些时刻旧行的动画不再有意义，必须收尾避免跨分区残留。
fn anim_clear(u: &mut Ui, reason: &str) {
    let was = u.anim_timer_on || !u.anim.tweens.is_empty();
    let frames = u.anim_frames;
    let ms = u.anim_start.map(|s| s.elapsed().as_secs_f32() * 1000.0).unwrap_or(0.0);
    u.anim.clear();
    u.anim_timer_on = false;
    u.anim_frames = 0;
    u.anim_start = None;
    unsafe {
        let _ = KillTimer(Some(u.hwnd), ANIM_TIMER_ID);
    }
    if was {
        crate::logline!(
            "settings anim settled frames={} ms={:.0} timer=off reason={}",
            frames,
            ms,
            reason
        );
    }
}

/// 行数据重铺后的动效「对账」（v0.11.0；`set_rows` 用，取代一刀切 `anim_clear`）：
///
/// 背景：`settings_content::install()` 在语言切换 / 设置导入 / 行置灰刷新时都会重铺全部行数据
/// （由 `request_content_refresh` 延迟触发）。行下标与 kind 在这些刷新里不变，一刀切清空会把
/// 正在进行的 140ms 开关/150ms Choice 过渡截断。这里按新行数据对账：
/// - 值动画 Toggle/Choice：tween 目标与新 `row.value` 一致 → 保留（动画不中断）；否则清掉
///   （导入可能改值）；无 tween 的旧 `values` 条目一律清掉，避免旧值盖住新行值；
/// - hover/press/drag：行仍存在且可用、kind 仍匹配 → 保留；行被置灰/删除 → 清掉；
/// - 指针局部状态指向已失效行 → 清空。
fn anim_reconcile_rows(u: &mut Ui, sel: usize) {
    let rows = u.rows.get(sel).cloned().unwrap_or_default();
    let keys: Vec<AnimKey> = u
        .anim
        .tweens
        .keys()
        .chain(u.anim.values.keys())
        .copied()
        .collect();
    let mut seen: std::collections::HashSet<AnimKey> = std::collections::HashSet::new();
    for key in keys {
        if !seen.insert(key) {
            continue;
        }
        match key {
            AnimKey::Toggle(s, r) | AnimKey::Choice(s, r) if s == sel => {
                let newv = rows.get(r).map(|x| x.value).unwrap_or(0);
                let keep = u
                    .anim
                    .tweens
                    .get(&key)
                    .map(|t| (t.to - newv as f32).abs() < 0.001)
                    .unwrap_or(false);
                if !keep {
                    u.anim.tweens.remove(&key);
                    u.anim.values.remove(&key);
                    if matches!(key, AnimKey::Choice(..)) {
                        u.anim.choice_from.remove(&(s, r));
                    }
                }
            }
            AnimKey::RowHover(s, r)
            | AnimKey::CtrlHover(s, r)
            | AnimKey::Press(s, r)
                if s == sel =>
            {
                let valid = match rows.get(r) {
                    None => false,
                    Some(x) => !x.disabled && x.kind != RowKind::Header,
                };
                if !valid {
                    u.anim.tweens.remove(&key);
                    u.anim.values.remove(&key);
                }
            }
            _ => {}
        }
    }
    // 指针悬停/按压指向已失效行（置灰/删除）→ 清空局部状态。
    if let Some(c) = u.hover_ctl {
        if rows
            .get(c.row)
            .map_or(true, |r| r.disabled || r.kind == RowKind::Header)
        {
            u.hover_ctl = None;
        }
    }
    if let Some(r) = u.hover_row {
        if rows
            .get(r)
            .map_or(true, |x| x.disabled || x.kind == RowKind::Header)
        {
            u.hover_row = None;
        }
    }
    if let Some(c) = u.press_ctl {
        if rows.get(c.row).map_or(true, |r| r.disabled) {
            u.press_ctl = None;
        }
    }
    // 对账后没有活动 tween：直接收尾，避免空转一帧。
    if u.anim.tweens.is_empty() && u.anim_timer_on {
        u.anim_timer_on = false;
        u.anim_frames = 0;
        u.anim_start = None;
        unsafe {
            let _ = KillTimer(Some(u.hwnd), ANIM_TIMER_ID);
        }
        crate::logline!("settings anim settled frames=0 ms=0 timer=off reason=rows_reconciled");
    }
}

/// 鼠标落在某个行控件的哪一部分（纯几何；单测覆盖）。
///
/// - Slider：轨道可视区（轨道左右各放宽 8 DIP，含手柄投影）；
/// - Choice：具体胶囊（置灰选项不 hover；`part` = 选项下标）；
/// - Toggle：开关本体；Action：按钮本体；
/// - Info/Header/置灰行：None。
fn control_hover(l: &Layout, rows: &[Row], i: usize, x: f32, y: f32) -> Option<CtlHover> {
    let row = rows.get(i)?;
    if row.disabled {
        return None;
    }
    match row.kind {
        RowKind::Slider => {
            let (tx, tw, _) = track_rects(l, i);
            if x >= tx - 8.0 && x <= tx + tw + 8.0 {
                Some(CtlHover { row: i, part: 0 })
            } else {
                None
            }
        }
        RowKind::Choice => {
            let rects = choice_rects(l, i, row.options.len());
            for (oi, rc) in rects.iter().enumerate() {
                if oi < 8 && (row.choices_disabled & (1u8 << oi)) != 0 {
                    continue;
                }
                if inside(*rc, x, y) {
                    return Some(CtlHover { row: i, part: oi as u8 });
                }
            }
            None
        }
        RowKind::Toggle => {
            if inside(toggle_rect(l, i), x, y) {
                Some(CtlHover { row: i, part: 0 })
            } else {
                None
            }
        }
          RowKind::Action => {
              if inside(action_button_rect(l, i), x, y) {
                  Some(CtlHover { row: i, part: 0 })
              } else {
                  None
              }
          }
          RowKind::ActionPair => {
              // v0.26.3：两个并排胶囊分别命中（part 0=上移 / 1=下移）；置灰按钮不 hover。
              let rects = action_pair_rects(l, i);
              for (bi, rc) in rects.iter().enumerate() {
                  if (row.choices_disabled & (1u8 << bi)) != 0 {
                      continue;
                  }
                  if inside(*rc, x, y) {
                      return Some(CtlHover { row: i, part: bi as u8 });
                  }
              }
              None
          }
          RowKind::Info | RowKind::Header => None,
    }
}

/// 更新 hover 目标并起 0↔1 淡入 tween（旧目标 → 0，新目标 → 1；同一目标不重启）。
fn animate_hover(
    u: &mut Ui,
    new_sec: Option<usize>,
    new_row: Option<usize>,
    new_ctl: Option<CtlHover>,
) {
    let sel = u.selected;
    let old_sec = u.hover_sec;
    let old_row = u.hover_row;
    let old_ctl = u.hover_ctl;
    if old_sec != new_sec {
        if let Some(i) = old_sec {
            start_tween(u, AnimKey::NavHover(i), 0.0, 0.0, ANIM_HOVER_MS, Ease::OutCubic, false);
        }
        if let Some(i) = new_sec {
            start_tween(u, AnimKey::NavHover(i), 0.0, 1.0, ANIM_HOVER_MS, Ease::OutCubic, false);
        }
    }
    if old_row != new_row {
        if let Some(i) = old_row {
            start_tween(u, AnimKey::RowHover(sel, i), 0.0, 0.0, ANIM_HOVER_MS, Ease::OutCubic, false);
        }
        if let Some(i) = new_row {
            start_tween(u, AnimKey::RowHover(sel, i), 0.0, 1.0, ANIM_HOVER_MS, Ease::OutCubic, false);
        }
    }
    if old_ctl != new_ctl {
        if let Some(c) = old_ctl {
            start_tween(u, AnimKey::CtrlHover(sel, c.row), 0.0, 0.0, ANIM_HOVER_MS, Ease::OutCubic, false);
        }
        if let Some(c) = new_ctl {
            start_tween(u, AnimKey::CtrlHover(sel, c.row), 0.0, 1.0, ANIM_HOVER_MS, Ease::OutCubic, false);
        }
    }
    u.hover_sec = new_sec;
    u.hover_row = new_row;
    u.hover_ctl = new_ctl;
}

/// 按下反馈：记录按下控件局部 + Press 0→1（滑块另起 Drag 0→1）。
fn press_begin(u: &mut Ui, sel: usize, row: usize, part: u8) {
    u.press_ctl = Some(CtlHover { row, part });
    let is_slider = u
        .rows
        .get(sel)
        .and_then(|v| v.get(row))
        .map(|r| r.kind == RowKind::Slider)
        .unwrap_or(false);
    if is_slider {
        // v0.11.0 液态玻璃滑块头：按压缩放 spring（ease-out-back 轻微过冲；1.5× 目标）。
        start_tween(u, AnimKey::Press(sel, row), 0.0, 1.0, SLIDER_PRESS_DOWN_MS, Ease::OutBack, false);
    } else {
        start_tween(u, AnimKey::Press(sel, row), 0.0, 1.0, ANIM_PRESS_DOWN_MS, Ease::OutQuad, false);
    }
}

/// 松开反馈：Press → 0；从当前值回弹，不跳变（滑块用 180ms ease-out-cubic 回弹）。
/// 注：`press_ctl` 保留到 Press tween 收敛（Choice 的按下胶囊要在回弹期间保持 `part`），
/// 由 `anim_tick` 在 Press 归零时清除；减少动画/瞬时路径下这里直接清。
fn press_end(u: &mut Ui, sel: usize, row: usize) {
    let is_slider = u
        .rows
        .get(sel)
        .and_then(|v| v.get(row))
        .map(|r| r.kind == RowKind::Slider)
        .unwrap_or(false);
    if is_slider {
        start_tween(u, AnimKey::Press(sel, row), 0.0, 0.0, SLIDER_PRESS_UP_MS, Ease::OutCubic, false);
    } else {
        start_tween(u, AnimKey::Press(sel, row), 0.0, 0.0, ANIM_PRESS_UP_MS, Ease::OutQuad, false);
    }
    if !u.anim.tweens.contains_key(&AnimKey::Press(sel, row))
        && u.press_ctl.map_or(false, |c| c.row == row)
    {
        u.press_ctl = None;
    }
}

fn emit_change(u: &mut Ui, section_id: &'static str, row_index: usize, value: i32) {
    if let Some(cb) = u.on_change.as_mut() {
        cb(section_id, row_index, value);
    } else {
        crate::logline!(
            "settings row_changed section={} index={} value={}",
            section_id,
            row_index,
            value
        );
    }
}

// ---------------------------------------------------------------- 动作行（v0.4.0「恢复默认位置」）
//
// 交互契约见 `RowKind::Action` 的文档：第一次点击只 arm，第二次点击同一行才 emit_change。
// 所有状态变化都打日志，验收直接 grep：
//   `settings <key> confirm-arm ...`     进入确认态（未执行）
//   `settings <key> confirm-applied ...` 第二次点击 → 真正执行（随后内容层再做动作）
//   `settings <key> confirm-cancel ...`  超时/移出/切分项/点别的行/失焦/关窗 → 取消（未执行）
//   `settings <key> fire-immediate ...`  v0.8.2 单击动作（不 arm，直接执行）

  /// Action 行的 `[待命文字, 确认文字, 动作 key]`（内容层缺字段时的兜底：用 label / "action"）。
  fn action_texts(row: &Row) -> (&'static str, &'static str, &'static str) {
      let idle = row.options.first().copied().unwrap_or(row.label);
      let confirm = row.options.get(1).copied().unwrap_or(idle);
      let key = row.options.get(2).copied().unwrap_or("action");
      (idle, confirm, key)
  }

  /// v0.26.3：ActionPair 行的 `(第一按钮文字, 第二按钮文字, 第一 key, 第二 key)`（缺字段时兜底）。
  fn action_pair_texts(row: &Row) -> (&'static str, &'static str, &'static str, &'static str) {
      let first = row.options.first().copied().unwrap_or(row.label);
      let second = row.options.get(1).copied().unwrap_or(first);
      let key_a = row.options.get(2).copied().unwrap_or("action");
      let key_b = row.options.get(3).copied().unwrap_or("action");
      (first, second, key_a, key_b)
  }

/// v0.8.2：**单击即执行**的动作 key（不需要二次确认）。
///
/// 这类动作点错也不会造成破坏（例如「导出日志」只是弹一个文件夹选择框，可随时取消），
/// 因此不进入 `reset-pos` 的「第一次 arm / 第二次确认」流程——用户需求是「一个按钮」。
/// v0.9.0 追加 `export-settings` / `import-settings`（设置导入导出：同样只弹文件选择框，可取消）。
/// v0.13.0 追加 `push-test`（发送测试通知：只发一条本地消息，无破坏性）。
/// 新增 key 必须同步内容层 `on_row_changed` 的 dispatch 与单测。
pub(crate) fn action_is_immediate(key: &str) -> bool {
    matches!(
        key,
        "export-logs" | "export-settings" | "import-settings" | "push-test" | "update-now"
    ) || key.starts_with("plugin:")
}

/// 当前动作行是否处于确认态。
fn action_armed(u: &Ui, section: usize, row: usize) -> bool {
    u.action_arm
        .map(|a| a.section == section && a.row == row)
        .unwrap_or(false)
}

/// 取动作行元数据（日志用）：(分项标题, 分项 id, 行 label, 动作 key)。
fn action_meta(u: &Ui, section: usize, row: usize) -> (&'static str, &'static str, &'static str, &'static str) {
    let sec = u.sections.get(section);
    let title = sec.map(|s| s.title).unwrap_or("");
    let sid = sec.map(|s| s.id).unwrap_or("");
    let r = u.rows.get(section).and_then(|v| v.get(row));
    let label = r.map(|r| r.label).unwrap_or("");
    let key = r.map(|r| action_texts(r).2).unwrap_or("action");
    (title, sid, label, key)
}

/// 第一次点击：进入确认态 + 3s 超时定时器（**不执行动作**）。
fn arm_action(u: &mut Ui, section: usize, row: usize) {
    let (title, sid, label, key) = action_meta(u, section, row);
    u.action_arm = Some(ActionArm { section, row, armed_at: Instant::now() });
    unsafe {
        let _ = SetTimer(Some(u.hwnd), ACTION_TIMER_ID, ACTION_CONFIRM_MS, None);
    }
    crate::logline!(
        "settings {} confirm-arm section=\"{}\" id={} index={} label=\"{}\" timeout_ms={} (未执行，需再点一次)",
        key,
        title,
        sid,
        row,
        label,
        ACTION_CONFIRM_MS
    );
}

/// 取消确认态（幂等：没有确认态时什么都不做，也不打日志）。
fn cancel_action(u: &mut Ui, reason: &str) {
    let Some(arm) = u.action_arm.take() else { return };
    unsafe {
        let _ = KillTimer(Some(u.hwnd), ACTION_TIMER_ID);
    }
    let (title, sid, label, key) = action_meta(u, arm.section, arm.row);
    crate::logline!(
        "settings {} confirm-cancel section=\"{}\" id={} index={} label=\"{}\" reason={} elapsed_ms={}",
        key,
        title,
        sid,
        arm.row,
        label,
        reason,
        arm.armed_at.elapsed().as_millis()
    );
}

/// 第二次点击同一行：清确认态并 emit 一次 value=1（内容层据 key 执行动作）。
fn confirm_action(u: &mut Ui) -> bool {
    let Some(arm) = u.action_arm.take() else { return false };
    unsafe {
        let _ = KillTimer(Some(u.hwnd), ACTION_TIMER_ID);
    }
    let (title, sid, label, key) = action_meta(u, arm.section, arm.row);
    crate::logline!(
        "settings {} confirm-applied section=\"{}\" id={} index={} label=\"{}\" elapsed_ms={}",
        key,
        title,
        sid,
        arm.row,
        label,
        arm.armed_at.elapsed().as_millis()
    );
    emit_change(u, sid, arm.row, 1);
    true
}

/// Slider：把鼠标 x 映射成数值；Choice：命中下标；Toggle：翻转。
fn value_from_x(l: &Layout, row: &Row, i: usize, x: f32) -> Option<i32> {
    // v0.5.3 置灰行不可操作：点击/拖动/键盘都不产生数值（命中优先级见 WM_LBUTTONDOWN）。
    if row.disabled {
        return None;
    }
    match row.kind {
        RowKind::Slider => {
            let (tx, tw, _) = track_rects(l, i);
            let t = ((x - tx) / tw.max(1.0)).clamp(0.0, 1.0);
            let v = row.min + ((row.max - row.min) as f32 * t).round() as i32;
            Some(v.clamp(row.min.min(row.max), row.max.max(row.min)))
        }
        RowKind::Choice => {
            let n = row.options.len();
            if n == 0 {
                return None;
            }
            let rects = choice_rects(l, i, n);
            let mut idx = (n - 1) as i32;
            for (oi, rc) in rects.iter().enumerate() {
                if x < rc.left {
                    idx = if oi == 0 { 0 } else { oi as i32 - 1 };
                    break;
                }
            }
            idx = idx.clamp(0, n as i32 - 1);
            // v0.8：命中被禁选项（120 在不支持的高刷屏）→ 不产生变更（点击无效，与置灰一致）。
            if idx >= 0 && (idx as usize) < 8 && (row.choices_disabled & (1u8 << (idx as usize))) != 0 {
                return None;
            }
            Some(idx)
        }
        RowKind::Toggle => Some(if row.value != 0 { 0 } else { 1 }),
        // 只读信息行不响应任何输入；动作行走「两次点击确认」流程（见 WM_LBUTTONDOWN），
        // 这里不返回任何数值（避免被当成滑动/切换）。
          RowKind::Info | RowKind::Action | RowKind::ActionPair | RowKind::Header => None,
    }
}

/// Choice 行键盘左右切换的纯逻辑（v0.9.1 抽出，便于单测三选项/置灰/边界）：
///
/// 从 `row.value` 按 `delta`（键盘 ←/→ = ±1）**环形**推进，跳过 `choices_disabled` 置灰项；
/// 所有选项都置灰时停回当前值（不会死循环/越界）。`options` 为空 → `None`。
fn choice_step(row: &Row, delta: i32) -> Option<i32> {
    let n = row.options.len() as i32;
    if n == 0 {
        return None;
    }
    let mut v = row.value;
    for _ in 0..n {
        v = (v + delta).rem_euclid(n);
        let bit = 1u8 << (v.clamp(0, 7) as u8);
        if row.choices_disabled & bit == 0 {
            return Some(v);
        }
    }
    Some(row.value)
}

fn set_row_value(u: &mut Ui, i: usize, value: i32) {
    let sel = u.selected.min(u.sections.len().saturating_sub(1));
    let Some(sid) = u.sections.get(sel).map(|s| s.id) else { return };
    let mut changed = false;
    let mut kind = RowKind::Info;
    let mut old_value = 0i32;
    if let Some(row) = u.rows.get_mut(sel).and_then(|rows| rows.get_mut(i)) {
        // Info 是只读行、Action 是确认流程行、disabled 是置灰行：都不产生普通数值变更事件。
          if !matches!(row.kind, RowKind::Info | RowKind::Action | RowKind::ActionPair)
              && !row.disabled
              && row.value != value
          {
            kind = row.kind;
            old_value = row.value;
            row.value = value;
            row.value_text = "";
            changed = true;
        }
    }
    if changed {
        // v0.11.0：值过渡动效（只改绘制；命中/落盘/emit_change 仍用最终值）。Toggle 从旧值滑到新值；
        // Choice 从旧选中交叉淡入到新选中（`choice_from` 记起点，结束态走静态分支）。
        match kind {
            RowKind::Toggle => {
                start_tween(
                    u,
                    AnimKey::Toggle(sel, i),
                    old_value as f32,
                    value as f32,
                    ANIM_TOGGLE_MS,
                    Ease::OutCubic,
                    true,
                );
            }
            RowKind::Choice => {
                u.anim.tweens.remove(&AnimKey::Choice(sel, i));
                u.anim.values.remove(&AnimKey::Choice(sel, i));
                if u.reduced_motion {
                    u.anim.values.insert(AnimKey::Choice(sel, i), 1.0);
                    u.anim.choice_from.remove(&(sel, i));
                } else {
                    u.anim.choice_from.insert((sel, i), old_value);
                    start_tween_explicit(
                        u,
                        AnimKey::Choice(sel, i),
                        0.0,
                        1.0,
                        ANIM_CHOICE_MS,
                        Ease::OutCubic,
                        true,
                    );
                }
            }
            _ => {}
        }
        emit_change(u, sid, i, value);
    }
}

/// 找到 rows 里第一个可聚焦（非 Info/Header、非置灰）的行；没有则 0。
fn first_focusable(rows: &[Row]) -> usize {
    rows.iter()
        .position(|r| r.kind != RowKind::Info && r.kind != RowKind::Header && !r.disabled)
        .unwrap_or(0)
}

/// 从 start 开始按 dir 方向找下一个可聚焦行（跳过 Info / Header 小标题与置灰行）。
fn next_focusable(rows: &[Row], start: usize, dir: usize) -> usize {
    let n = rows.len();
    if n == 0 {
        return 0;
    }
    let mut i = start % n;
    for _ in 0..n {
        if rows[i].kind != RowKind::Info && rows[i].kind != RowKind::Header && !rows[i].disabled {
            return i;
        }
        i = (i + dir) % n;
    }
    0
}

/// 记录每行文本宽度与槽位余量（DIP），用于验收「最窄行余量 / 是否截断」。
///
/// v0.10.0：槽位 = 卡片内宽 377 − 控件宽 − 8（`label_slot_dip` / `desc_slot_dip`，与绘制同源）；
/// 描述也记录宽度/槽位（11 DIP 灰字）。Info 行值超宽会中间省略，属预期（`truncated=1`）。
fn log_row_fit(u: &Ui, _l: &Layout, sec_index: usize, i: usize, row: &Row) {
    // 小标题行没有 label/value 槽位，跳过宽度统计。
    if row.kind == RowKind::Header {
        return;
    }
    let Some(slot) = ROW_FIT_LOGGED.get(sec_index) else {
        return;
    };
    if i >= 64 {
        return;
    }
    let mask = 1u64 << i;
    if slot.fetch_or(mask, Ordering::Relaxed) & mask != 0 {
        return;
    }
    let n_opt = row.options.len();
    let label_slot = label_slot_dip(row.kind, n_opt);
    let desc_slot = desc_slot_dip(row.kind, n_opt);
    let label_w = measure_width(&u.dwrite, u.formats.label(), row.label);
    let desc_w = measure_width(&u.dwrite, u.formats.desc(), row.desc);
    let mut value_w = 0.0f32;
    let mut value_slot = 0.0f32;
    match row.kind {
        RowKind::Slider => {
            value_slot = VALUE_SLOT_W;
            value_w = measure_width(&u.dwrite, u.formats.value(), &row.text());
        }
        RowKind::Info => {
            value_slot = INFO_VALUE_SLOT_W;
            value_w = measure_width(&u.dwrite, u.formats.info_value(), row.value_text);
        }
        RowKind::Header => {}
          RowKind::Action => {
              // 动作行：右侧胶囊按钮内可用宽度；待命/确认两种文字都要放得下（取较大者）。
              let (idle, confirm, _key) = action_texts(row);
              value_slot = ACTION_TEXT_SLOT_W;
              value_w = measure_width(&u.dwrite, u.formats.center(), idle)
                  .max(measure_width(&u.dwrite, u.formats.center(), confirm));
          }
          RowKind::ActionPair => {
              // v0.26.3：两个并排胶囊；按单个胶囊内可用宽检查较长的按钮文字。
              let (first, second, _ka, _kb) = action_pair_texts(row);
              value_slot = ACTION_PAIR_TEXT_SLOT_W;
              value_w = measure_width(&u.dwrite, u.formats.center(), first)
                  .max(measure_width(&u.dwrite, u.formats.center(), second));
          }
          _ => {}
    }
    let mut margin = label_slot - label_w;
    let mut truncated = false;
    if desc_slot > 0.0 {
        if desc_w > desc_slot {
            // 描述不允许截断（卡片更窄，文案必须写短）；余量记 0 方便 grep。
            margin = margin.min(0.0);
        } else {
            margin = margin.min(desc_slot - desc_w);
        }
    }
    if value_slot > 0.0 {
        if value_w > value_slot {
            // Info 行会中间省略号截断，属预期；其它行才是溢出。
            truncated = row.kind == RowKind::Info;
            margin = margin.min(0.0);
        } else {
            margin = margin.min(value_slot - value_w);
        }
    }
    crate::logline!(
        "settings row_fit section_index={} index={} kind={:?} label=\"{}\" label_w={:.1} label_slot={:.1} desc_w={:.1} desc_slot={:.1} value_w={:.1} value_slot={:.1} margin_dip={:.1} truncated={}",
        sec_index,
        i,
        row.kind,
        row.label,
        label_w,
        label_slot,
        desc_w,
        desc_slot,
        value_w,
        value_slot,
        margin,
        if truncated { 1 } else { 0 }
    );
}
// ---------------------------------------------------------------- 窗口过程

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            render_layered(hwnd);
            unsafe {
                let _ = ValidateRect(Some(hwnd), None);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PRINT => {
            // v0.23.0：标准窗口 PrintWindow/截图——把离屏 DIB 直接 BitBlt 给 PrintWindow 的 DC。
            let hdc = HDC(wp.0 as *mut core::ffi::c_void);
            let buf = with_ui(|u| (u.mem_dc, u.layered_size));
            if let Some((Some(memdc), (w, h))) = buf {
                unsafe {
                    let _ = BitBlt(hdc, 0, 0, w, h, Some(memdc), 0, 0, SRCCOPY);
                }
            }
            LRESULT(0)
        }
        WM_PRINTCLIENT => {
            // PrintWindow(PW_CLIENTONLY) 走这条；与 WM_PRINT 相同只画客户区 DIB。
            let hdc = HDC(wp.0 as *mut core::ffi::c_void);
            let buf = with_ui(|u| (u.mem_dc, u.layered_size));
            if let Some((Some(memdc), (w, h))) = buf {
                unsafe {
                    let _ = BitBlt(hdc, 0, 0, w, h, Some(memdc), 0, 0, SRCCOPY);
                }
            }
            LRESULT(0)
        }
        // v0.23.0：原生外壳——WM_NCHITTEST 交回 DefWindowProc（系统标题栏/缩放边框/菜单命中）。
        WM_WINDOWPOSCHANGED => {
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_GETMINMAXINFO => {
            // 最小客户区 ≈ 900×600 DIP（tracking）；其余（最大化位置/大小）交给系统默认。
            let res = unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
            let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
            // 用当前窗口实际 client/window 差得到 NC 尺寸（AdjustWindowRect 在 150% 下可能多算 1~20px）。
            let mut cr = RECT::default();
            let mut wr = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut cr);
                let _ = GetWindowRect(hwnd, &mut wr);
            }
            let nc_w = ((wr.right - wr.left) - (cr.right - cr.left)).max(0);
            let nc_h = ((wr.bottom - wr.top) - (cr.bottom - cr.top)).max(0);
            let mw = px_from_dip(NATIVE_MIN_CLIENT_DIP.0, dpi) + nc_w;
            let mh = px_from_dip(NATIVE_MIN_CLIENT_DIP.1, dpi) + nc_h;
            unsafe {
                let mmi = &mut *(lp.0 as *mut MINMAXINFO);
                mmi.ptMinTrackSize.x = mw;
                mmi.ptMinTrackSize.y = mh;
            }
            res
        }
        WM_EXITSIZEMOVE => {
            save_window_geometry(hwnd);
            LRESULT(0)
        }
        WM_SIZE => {
            // SIZE_MINIMIZED(1)：不渲染；其它（还原/最大化/用户拖拽 resize）→ 清 hover、clamp 滚动、重排重绘。
            if wp.0 as u32 == 1u32 {
                return LRESULT(0);
            }
            with_ui(|u| {
                u.hover_row = None;
                u.hover_ctl = None;
                u.press_ctl = None;
                for i in 0..u.sections.len() {
                    clamp_section_scroll(u, i);
                }
            });
            repaint(hwnd);
            LRESULT(0)
        }
        WM_SHOWWINDOW => {
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            // 只有光标在右栏容器内才滚动右栏（滚左栏/标题行不误滚）。坐标直接用客户区 DIP。
            let (over_right, delta) = with_ui(|u| {
                // WM_MOUSEWHEEL 的 lParam 是屏幕坐标（有符号 16 位）。
                let sx = (lp.0 as u32 & 0xFFFF) as i16 as i32;
                let sy = ((lp.0 as u32 >> 16) & 0xFFFF) as i16 as i32;
                let mut p = POINT { x: sx, y: sy };
                let _ = ScreenToClient(u.hwnd, &mut p);
                let x = p.x as f32 / u.scale;
                let y = p.y as f32 / u.scale;
                let (dw, dh) = client_dip(u);
                let l = layout_for(u, dw, dh);
                // 滚轮增量在 wParam 高 16 位（有符号），一格 = 120。
                let d = ((wp.0 as u32 >> 16) & 0xFFFF) as i16 as f32;
                (inside(l.right_cont, x, y), d)
            })
            .unwrap_or((false, 0.0));
            if over_right && delta != 0.0 {
                let dir = if delta > 0.0 { -1.0 } else { 1.0 };
                with_ui(|u| {
                    let (step, _, _, _) = selected_scroll_limits(u);
                    // 只改 target；current 由 16ms 定时器做指数平滑逼近（见 scroll_anim_tick）。
                    scroll_by(u, dir * WHEEL_ROWS * step);
                });
                repaint(hwnd);
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_TIMER => {
            if wp.0 == SCROLL_TIMER_ID {
                with_ui(|u| scroll_anim_tick(u));
                return LRESULT(0);
            }
            if wp.0 == ACTION_TIMER_ID {
                // 动作行确认态超时：自动取消（**不执行**动作），日志 reason=timeout。
                with_ui(|u| cancel_action(u, "timeout"));
                repaint(hwnd);
                return LRESULT(0);
            }
            if wp.0 == ANIM_TIMER_ID {
                // v0.11.0：控件动效 tick（只在有活动 tween 时由 start_tween 启动；收敛后自停）。
                with_ui(|u| anim_tick(u));
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_SETTINGS_FONT => {
            // v0.9.0：延迟应用字体族（见 `request_font_family` 的注释：不能从回调里直接改）。
            let family = PENDING.with(|p| p.borrow().family);
            if let Some(family) = family {
                set_font_family(family);
            }
            repaint(hwnd);
            LRESULT(0)
        }
        WM_SETTINGS_REFRESH => {
            // v0.9.0：设置导入成功后延迟重装行数据（含字体族），让窗口立刻显示导入后的值。
            // v0.9.2：语言切换也走这条路径（`request_content_refresh`）——重装文案 + 重设原生标题 + 重绘。
            crate::settings::install_ui_content();
            update_native_title(hwnd);
            repaint(hwnd);
            LRESULT(0)
        }
        WM_SETTINGS_THEME => {
            // v0.11.0：延迟应用界面主题（`uiTheme` 行点击 / 系统主题热切换 / 设置导入）。
            // 只换调色板并重绘：行数据、焦点行、滚动位置、hover 状态全部保留。
            let theme = PENDING.with(|p| p.borrow().theme);
            if let Some(dark) = theme {
                with_ui(|u| apply_ui_theme(u, dark));
                // v0.23.0：原生标题栏深色跟随 u.dark（DWM）；即使 u.dark 未变也确保属性已应用。
                apply_dwm_theme(hwnd, dark);
            }
            repaint(hwnd);
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            // v0.11.0：系统「减少动画」开关变化时刷新（主题热切换由主窗口统一走 on_system_setting_change）。
            let reduced = system_reduced_motion();
            with_ui(|u| {
                if u.reduced_motion != reduced {
                    u.reduced_motion = reduced;
                    crate::logline!(
                        "settings reduced_motion={} (WM_SETTINGCHANGE)",
                        if reduced { 1 } else { 0 }
                    );
                }
            });
            LRESULT(0)
        }
        WM_DPICHANGED => {
            // v0.23.0：标准窗口按系统建议 RECT（lParam）迁移；不再固定成 design device 尺寸。
            let dpi_from_msg = (wp.0 as u32 & 0xFFFF) as u32;
            let new_dpi = if dpi_from_msg >= 48 {
                dpi_from_msg
            } else {
                unsafe { GetDpiForWindow(hwnd).max(96) }
            };
            let new_scale = new_dpi as f32 / 96.0;
            SCALE_MILLI.store((new_scale * 1000.0).round() as u32, Ordering::Relaxed);
            with_ui(|u| {
                u.dpi = new_dpi;
                u.scale = new_scale;
                if let Ok(fmts) = make_formats(&u.dwrite, u.family) {
                    u.formats = fmts;
                }
                // 行区度量随 DPI 变化：立即把动画收尾并重新钳制。
                scroll_snap_all(u, "dpi_changed");
                anim_clear(u, "dpi_changed");
                u.hover_row = None;
                u.hover_ctl = None;
                u.press_ctl = None;
                for i in 0..u.sections.len() {
                    clamp_section_scroll(u, i);
                }
            });
            unsafe {
                let suggested = lp.0 as *const RECT;
                if !suggested.is_null() {
                    let r = *suggested;
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        r.left,
                        r.top,
                        (r.right - r.left).max(1),
                        (r.bottom - r.top).max(1),
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            repaint(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let st = with_ui(|u| {
                let (x, y) = to_dip(u, lp);
                let (dw, dh) = client_dip(u);
                let l = layout_for(u, dw, dh);
                (x, y, l)
            });
            let Some((x, y, l)) = st else { return LRESULT(0) };
            // 自绘窗口按钮（按下标记，松手生效）
            if inside(l.close_btn, x, y) {
                with_ui(|u| u.pressed_btn = 2);
                return LRESULT(0);
            }
            if inside(l.min_btn, x, y) {
                with_ui(|u| u.pressed_btn = 1);
                return LRESULT(0);
            }
            // 标题行空白处：开始拖动窗口
            if y < l.title_h && y >= 0.0 {
                // task-32（Bug A）：拖动增量必须用**屏幕坐标**，不能用客户区坐标
                //（窗口移动会让客户区坐标反向变化，形成追不上的反馈回路 → 抽搐）。
                let mut cur = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut cur);
                }
                let mut wr = RECT::default();
                unsafe {
                    let _ = GetWindowRect(hwnd, &mut wr);
                }
                let repaint_base = repaint_count();
                with_ui(|u| {
                    u.drag_win = Some(DragWin {
                        cursor_start: (cur.x, cur.y),
                        win_start: (wr.left, wr.top),
                        last: (wr.left, wr.top),
                        repaint_base,
                    });
                });
                // 拖动期间任何内容重绘都会被 repaint() 记日志（验收要证明 0 次）。
                DRAG_ACTIVE.store(true, Ordering::Relaxed);
                unsafe {
                    SetCapture(hwnd);
                }
                crate::logline!(
                    "settings drag start cursor_screen=({},{}) window=({},{}) repaint_base={}",
                    cur.x,
                    cur.y,
                    wr.left,
                    wr.top,
                    repaint_base
                );
                return LRESULT(0);
            }
            // 左栏分项（v0.6.3：6 个导航项；命中走同一个 section_at/item_rect）
            let picked = with_ui(|u| {
                let n = u.sections.len();
                section_at(&l, n, x, y).map(|i| {
                    if u.selected != i {
                        // 切分项：先把上一个分项的滚动动画收尾（current=target），避免跨分项错位。
                        scroll_snap_all(u, "section_switch");
                        // 动作行确认态跨分项立即作废（防误触）。
                        cancel_action(u, "section_switch");
                        // v0.11.0：控件动效/hover 跨分项清空（行 index 语义已变，不能残留）。
                        anim_clear(u, "section_switch");
                        u.hover_sec = None;
                        u.hover_row = None;
                        u.hover_ctl = None;
                        u.press_ctl = None;
                        u.selected = i;
                        // v0.6.3：切区后目标分区滚动重置到顶（需求 3）。
                        reset_section_scroll_to_top(u, i);
                        let rows = u.rows.get(i).map(|r| r.as_slice()).unwrap_or(&[]);
                        u.row = first_focusable(rows);
                        log_section(u);
                    }
                    repaint(hwnd);
                })
            });
            if picked.flatten().is_some() {
                return LRESULT(0);
            }
            // 右栏参数行（Info 只读：跳过，不选中、不触发事件；Action 走「两次点击确认」流程）
            // 命中测试用「行矩形已减滚动偏移」的 l；且必须落在可视窗口内，滚出视区的行不可点。
            let hit = with_ui(|u| {
                let sel = u.selected.min(u.sections.len().saturating_sub(1));
                let rows = u.rows.get(sel).cloned().unwrap_or_default();
                let i = hit_row_at(&l, rows.len(), x, y)?;
                let row = rows.get(i).copied()?;
                if row.kind == RowKind::Info || row.kind == RowKind::Header {
                    // 只读行 / 小标题行：不选中/不触发，但**归入「点别的行」**——外层据此取消确认态。
                    // 小标题行不会进入 on_row_changed（内容层显示下标映射里它是 None）。
                    return Some((i, row, false, None));
                }
                if row.disabled {
                    // v0.5.3 置灰行：不可操作（不改值、不进入滑动/切换），点它同样算「点别的行」。
                    crate::logline!(
                        "settings row_click disabled section=\"{}\" id={} index={} label=\"{}\" (ignored)",
                        u.sections.get(sel).map(|s| s.title).unwrap_or(""),
                        u.sections.get(sel).map(|s| s.id).unwrap_or(""),
                        i,
                        row.label
                    );
                    return Some((i, row, false, None));
                }
                u.row = i;
                if row.kind == RowKind::Slider {
                    u.drag_row = Some(i);
                    unsafe {
                        SetCapture(hwnd);
                    }
                }
                crate::logline!(
                    "settings row_click section=\"{}\" id={} index={} kind={:?} label=\"{}\" offset={:.1}",
                    u.sections.get(sel).map(|s| s.title).unwrap_or(""),
                    u.sections.get(sel).map(|s| s.id).unwrap_or(""),
                    i,
                    row.kind,
                    row.label,
                    l.row_scroll
                );
                let ctl = control_hover(&l, &rows, i, x, y);
                Some((i, row, true, ctl))
            })
            .flatten();
            if let Some((i, row, editable, ctl)) = hit {
                let sel = with_ui(|u| u.selected.min(u.sections.len().saturating_sub(1))).unwrap_or(0);
                if !editable {
                    // 点只读行：不改值，但进行中的动作确认态作废（用户要求「点别的行」也取消）。
                    with_ui(|u| cancel_action(u, "other_row"));
                    repaint(hwnd);
                    return LRESULT(0);
                }
                // v0.11.0：按下反馈（Press 0→1；滑块另 Drag 0→1）。只改绘制变换，命中/落盘不变。
                let part = ctl
                    .map(|c| c.part)
                    .or_else(|| {
                        if row.kind == RowKind::Choice {
                            value_from_x(&l, &row, i, x).map(|v| v.clamp(0, 7) as u8)
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                  // ActionPair 只有按在可用胶囊上才有按下反馈（点标签/按钮间隙不缩放任何按钮）。
                  if row.kind != RowKind::ActionPair || ctl.is_some() {
                      with_ui(|u| press_begin(u, sel, i, part));
                  }
                  if row.kind == RowKind::ActionPair {
                      // v0.26.3：并排双按钮单击即触发（不 arm）：第 1 个 → value=1（上移）、第 2 个 → value=2（下移）。
                      let Some(c) = ctl else {
                          return LRESULT(0);
                      };
                      let bi = c.part as usize;
                      if bi >= 2 {
                          return LRESULT(0);
                      }
                      let (_, _, key_a, key_b) = action_pair_texts(&row);
                      let key = if bi == 0 { key_a } else { key_b };
                      with_ui(|u| {
                          cancel_action(u, "other_row");
                          let title = u.sections.get(sel).map(|s| s.title).unwrap_or("");
                          let sid = u.sections.get(sel).map(|s| s.id).unwrap_or("");
                          crate::logline!(
                              "settings {} fire-immediate section=\"{}\" id={} index={} label=\"{}\" pair={}",
                              key,
                              title,
                              sid,
                              i,
                              row.label,
                              bi
                          );
                          emit_change(u, sid, i, (bi as i32) + 1);
                      });
                      repaint(hwnd);
                      return LRESULT(0);
                  }
                  if row.kind == RowKind::Action {
                    let (_, _, key) = action_texts(&row);
                    if action_is_immediate(key) {
                        // v0.8.2 单击动作（「导出日志」）：不 arm，直接 emit 一次 value=1，
                        // 内容层在 on_row_changed 里执行（打开文件夹选择框 → 导出 → 询问打开）。
                        with_ui(|u| {
                            cancel_action(u, "other_row");
                            let title =
                                u.sections.get(sel).map(|s| s.title).unwrap_or("");
                            let sid = u.sections.get(sel).map(|s| s.id).unwrap_or("");
                            crate::logline!(
                                "settings {} fire-immediate section=\"{}\" id={} index={} label=\"{}\"",
                                key,
                                title,
                                sid,
                                i,
                                row.label
                            );
                            emit_change(u, sid, i, 1);
                        });
                        repaint(hwnd);
                        return LRESULT(0);
                    }
                    let was_armed =
                        with_ui(|u| action_armed(u, sel, i)).unwrap_or(false);
                    if was_armed {
                        // 第二次点击同一行：真正执行（emit 一次 value=1）。
                        with_ui(confirm_action);
                    } else {
                        // 第一次点击（或换了一行）：先作废进行中的确认态，再进入本行确认态。
                        with_ui(|u| {
                            cancel_action(u, "other_row");
                            arm_action(u, sel, i);
                        });
                    }
                    repaint(hwnd);
                    return LRESULT(0);
                }
                // 非 Action 行：确认态下点别处 = 取消，然后按原逻辑处理这一行。
                with_ui(|u| cancel_action(u, "other_row"));
                let idx = with_ui(|u| u.row).unwrap_or(0);
                if let Some(v) = value_from_x(&l, &row, i, x) {
                    with_ui(|u| set_row_value(u, idx, v));
                    repaint(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            // 拖动标题行：增量 = 当前屏幕光标 − 起始屏幕光标（task-32 修复反馈回路）。
            // 分层窗口移动时表面跟着窗口走，**内容无需重绘**（去掉这里每次全量 D2D + ULW 的 repaint）。
            let win_drag = with_ui(|u| u.drag_win).flatten();
            if let Some(d) = win_drag {
                let mut cur = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut cur);
                }
                let (nx, ny) = drag_target_pos(d.win_start, d.cursor_start, (cur.x, cur.y));
                if (nx, ny) != d.last {
                    unsafe {
                        let _ = SetWindowPos(
                            hwnd,
                            None,
                            nx,
                            ny,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                        );
                    }
                    with_ui(|u| {
                        if let Some(d) = u.drag_win.as_mut() {
                            d.last = (nx, ny);
                        }
                    });
                }
                // 注意：这里绝不 repaint —— 内容随窗口移动，重绘是纯浪费（拖动卡顿根因）。
                return LRESULT(0);
            }
            // 自绘窗口按钮 hover（最小化/关闭）
            let st = with_ui(|u| {
                let (x, y) = to_dip(u, lp);
                let (dw, dh) = client_dip(u);
                let l = layout_for(u, dw, dh);
                (inside(l.min_btn, x, y), inside(l.close_btn, x, y))
            });
            if let Some((hmin, hclose)) = st {
                let changed = with_ui(|u| {
                    let ch = u.hover_min != hmin || u.hover_close != hclose;
                    u.hover_min = hmin;
                    u.hover_close = hclose;
                    ch
                })
                .unwrap_or(false);
                if changed {
                    repaint(hwnd);
                }
            }
            let dragging = with_ui(|u| u.drag_row).flatten();
            if let Some(i) = dragging {
                let st = with_ui(|u| {
                    let (x, _y) = to_dip(u, lp);
                    let (dw, dh) = client_dip(u);
                    let l = layout_for(u, dw, dh);
                    let sel = u.selected.min(u.sections.len().saturating_sub(1));
                    let row = u.rows.get(sel).and_then(|v| v.get(i)).copied()?;
                    value_from_x(&l, &row, i, x)
                })
                .flatten();
                if let Some(v) = st {
                    with_ui(|u| set_row_value(u, i, v));
                    repaint(hwnd);
                }
                return LRESULT(0);
            }
            // 左栏分项 / 右栏行 / 控件局部 hover + 滚动条滑块 hover（v0.11.0：hover 目标 120ms 淡入）
            let st = with_ui(|u| {
                let (x, y) = to_dip(u, lp);
                let (dw, dh) = client_dip(u);
                let l = layout_for(u, dw, dh);
                let sec = section_at(&l, u.sections.len(), x, y);
                let sel = u.selected.min(u.sections.len().saturating_sub(1));
                // 行 hover 与点击共用 hit_row_at（含滚动偏移 + 视区裁剪）；置灰行不做 hover 高亮。
                let row = u.rows.get(sel).and_then(|rows| {
                    let i = hit_row_at(&l, rows.len(), x, y)?;
                    rows.get(i)
                        .filter(|r| !r.disabled && r.kind != RowKind::Header)
                        .map(|_| i)
                });
                // 控件局部 hover（滑块轨道区/开关本体/Choice 胶囊/动作按钮）：决定手柄放大/光晕/胶囊 hover。
                let ctl = row.and_then(|i| {
                    let rows = u.rows.get(sel)?;
                    control_hover(&l, rows, i, x, y)
                });
                let sb_hover = scroll_thumb(&l).map(|t| inside(t, x, y)).unwrap_or(false);
                (sec, row, ctl, sb_hover)
            });
            if let Some((sec, row, ctl, sb_hover)) = st {
                let changed = with_ui(|u| {
                    let ch = u.hover_sec != sec
                        || u.hover_row != row
                        || u.hover_ctl != ctl
                        || u.scroll_hover != sb_hover;
                    u.scroll_hover = sb_hover;
                    if ch {
                        animate_hover(u, sec, row, ctl);
                    }
                    ch
                })
                .unwrap_or(false);
                if changed {
                    repaint(hwnd);
                }
            }
            // v0.11.0：若按住后鼠标移出该行（未收到 WM_LBUTTONUP 的兜底），立即结束按压态。
            let press_lost = with_ui(|u| {
                let Some(pc) = u.press_ctl else { return false };
                if u.hover_row == Some(pc.row) {
                    return false;
                }
                let sel = u.selected.min(u.sections.len().saturating_sub(1));
                press_end(u, sel, pc.row);
                true
            })
            .unwrap_or(false);
            if press_lost {
                repaint(hwnd);
            }
            // 动作行确认态：鼠标离开该行（移到别的行 / 左栏 / 滚动条 → hover_row 变化）立即取消，
            // 这是除 3s 超时之外的第二个「离开即取消」路径（用户要求确认态可自动收尾）。
            if with_ui(|u| u.action_arm.is_some()).unwrap_or(false) {
                let still_on_arm = with_ui(|u| {
                    let Some(arm) = u.action_arm else { return false };
                    let sel = u.selected.min(u.sections.len().saturating_sub(1));
                    sel == arm.section && u.hover_row == Some(arm.row)
                })
                .unwrap_or(false);
                if !still_on_arm {
                    with_ui(|u| cancel_action(u, "leave"));
                    repaint(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            // 自绘按钮：按下/松开都命中才生效。
            let pressed = with_ui(|u| u.pressed_btn).unwrap_or(0);
            if pressed > 0 {
                with_ui(|u| u.pressed_btn = 0);
                let still = with_ui(|u| {
                    let (x, y) = to_dip(u, lp);
                    let (dw, dh) = client_dip(u);
                    let l = layout_for(u, dw, dh);
                    if pressed == 1 { inside(l.min_btn, x, y) } else { inside(l.close_btn, x, y) }
                })
                .unwrap_or(false);
                if still {
                    if pressed == 1 {
                        crate::logline!("settings minimize clicked");
                        unsafe {
                            let _ = ShowWindow(hwnd, SW_MINIMIZE);
                        }
                    } else {
                        crate::logline!("settings close clicked");
                        let _ = unsafe { DestroyWindow(hwnd) };
                    }
                }
                return LRESULT(0);
            }
            // 标题行拖动结束
            let drag = with_ui(|u| u.drag_win.take()).flatten();
            if let Some(d) = drag {
                unsafe {
                    let _ = ReleaseCapture();
                }
                DRAG_ACTIVE.store(false, Ordering::Relaxed);
                let mut wr = RECT::default();
                unsafe {
                    let _ = GetWindowRect(hwnd, &mut wr);
                }
                let mut cur = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut cur);
                }
                let dx = wr.left - d.win_start.0;
                let dy = wr.top - d.win_start.1;
                let cursor_dx = cur.x - d.cursor_start.0;
                let cursor_dy = cur.y - d.cursor_start.1;
                let repaints_during_drag = repaint_count().saturating_sub(d.repaint_base);
                crate::logline!(
                    "settings drag end window=({},{}) delta=({},{}) cursor_delta=({},{}) repaints_during_drag={} start_window=({},{})",
                    wr.left,
                    wr.top,
                    dx,
                    dy,
                    cursor_dx,
                    cursor_dy,
                    repaints_during_drag,
                    d.win_start.0,
                    d.win_start.1
                );
                // 拖动期间无重绘；松手时补一帧（1 次），刷新可能的 hover/焦点视觉。
                repaint(hwnd);
                return LRESULT(0);
            }
            let had = with_ui(|u| u.drag_row.take()).flatten();
            if had.is_some() {
                unsafe {
                    let _ = ReleaseCapture();
                }
                // 松手时再回调一次最终值（B 可在回调里写盘；拖动中的连续回调用于实时预览）。
                if let Some(i) = had {
                    // v0.11.0：滑块松手回弹（Drag 1→0 + Press 1→0；手柄缩小/光晕淡出）。
                    with_ui(|u| {
                        let sel = u.selected.min(u.sections.len().saturating_sub(1));
                        press_end(u, sel, i);
                    });
                    let v = with_ui(|u| {
                        let sel = u.selected.min(u.sections.len().saturating_sub(1));
                        u.rows.get(sel).and_then(|rows| rows.get(i)).map(|row| row.value)
                    })
                    .flatten();
                    if let Some(v) = v {
                        with_ui(|u| {
                            let sel = u.selected.min(u.sections.len().saturating_sub(1));
                            let sid = u.sections.get(sel).map(|s| s.id).unwrap_or("");
                            emit_change(u, sid, i, v);
                        });
                    }
                }
                repaint(hwnd);
            }
            // v0.11.0：非滑块点击的按压回弹（Toggle/Choice/Action；松开 → Press 1→0）。
            let pressed_row = with_ui(|u| {
                let sel = u.selected.min(u.sections.len().saturating_sub(1));
                u.press_ctl.map(|c| (sel, c.row))
            })
            .flatten();
            if let Some((sel, row)) = pressed_row {
                with_ui(|u| press_end(u, sel, row));
                repaint(hwnd);
            }
            LRESULT(0)
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let key = wp.0 as i32;
            const VK_UP: i32 = 0x26;
            const VK_DOWN: i32 = 0x28;
            const VK_LEFT: i32 = 0x25;
            const VK_RIGHT: i32 = 0x27;
            const VK_TAB: i32 = 0x09;
            const VK_SPACE: i32 = 0x20;
            const VK_PRIOR: i32 = 0x21; // PageUp
            const VK_NEXT: i32 = 0x22; // PageDown
            const VK_END: i32 = 0x23;
            const VK_HOME: i32 = 0x24;
            match key {
                VK_UP | VK_DOWN => {
                    with_ui(|u| {
                        let n = u.sections.len();
                        if n == 0 {
                            return;
                        }
                        let cur = u.selected.min(n - 1);
                        let next = if key == VK_UP {
                            if cur == 0 { n - 1 } else { cur - 1 }
                        } else {
                            (cur + 1) % n
                        };
                        // 切分项：先把上一个分项的滚动动画收尾，避免跨分项错位。
                        scroll_snap_all(u, "section_switch");
                        cancel_action(u, "section_switch");
                        // v0.11.0：控件动效/hover 跨分项清空（行 index 语义已变）。
                        anim_clear(u, "section_switch");
                        u.hover_sec = None;
                        u.hover_row = None;
                        u.hover_ctl = None;
                        u.press_ctl = None;
                        u.selected = next;
                        // v0.6.3：切区后目标分区滚动重置到顶（需求 3）。
                        reset_section_scroll_to_top(u, next);
                        let rows = u.rows.get(next).map(|r| r.as_slice()).unwrap_or(&[]);
                        u.row = first_focusable(rows);
                        log_section(u);
                        repaint(hwnd);
                    });
                }
                VK_PRIOR | VK_NEXT => {
                    // PageUp/PageDown：翻一屏（view_h）；内容不超出时不打印滚动日志。只改 target。
                    let view_h = with_ui(|u| {
                        let (_, view_h, _, max) = selected_scroll_limits(u);
                        if max <= 0.0 { 0.0 } else { view_h }
                    })
                    .unwrap_or(0.0);
                    if view_h > 0.0 {
                        let dy = if key == VK_PRIOR { -view_h } else { view_h };
                        with_ui(|u| scroll_by(u, dy));
                        repaint(hwnd);
                    }
                }
                VK_HOME | VK_END => {
                    // Home/End：到顶 / 到底（只改 target；current 由动画逼近，钳制后恰为 0 或 max）。
                    with_ui(|u| {
                        let (_, _, _, max) = selected_scroll_limits(u);
                        scroll_to(u, if key == VK_HOME { 0.0 } else { max });
                    });
                    repaint(hwnd);
                }
                VK_TAB => {
                    with_ui(|u| {
                        let sel = u.selected.min(u.sections.len().saturating_sub(1));
                        let rows = u.rows.get(sel).cloned().unwrap_or_default();
                        if !rows.is_empty() {
                            // 跳过 Info 只读行（不可聚焦）。
                            u.row = next_focusable(&rows, u.row + 1, 1);
                            // v0.10.0：焦点行若被滚出视区，自动滚回来。
                            ensure_focused_row_visible(u);
                        }
                        repaint(hwnd);
                    });
                }
                VK_LEFT | VK_RIGHT | VK_SPACE => {
                    let delta = if key == VK_LEFT { -1 } else { 1 };
                    let newv = with_ui(|u| {
                        let sel = u.selected.min(u.sections.len().saturating_sub(1));
                        let rows = u.rows.get(sel).cloned().unwrap_or_default();
                        let row = rows.get(u.row).copied()?;
                        if row.kind == RowKind::Info || row.kind == RowKind::Header || row.disabled {
                            return None;
                        }
                        let v = match row.kind {
                              RowKind::Info | RowKind::Header => return None,
                              // 动作行键盘不触发（避免误触）：确认流程只走鼠标两次点击。
                              RowKind::Action => return None,
                              // v0.26.3：并排双按钮（上移/下移）键盘同样不触发，只走鼠标点击。
                              RowKind::ActionPair => return None,
                              RowKind::Slider => {
                                if key == VK_SPACE {
                                    return Some(row.value);
                                }
                                let d = row.step.max(1) * delta;
                                (row.value + d).clamp(row.min.min(row.max), row.max.max(row.min))
                            }
                            // v0.8：键盘左右跳过被禁选项（120 在不支持的高刷屏上置灰）。
                            // v0.9.1：逻辑抽到 `choice_step` 纯函数，单测覆盖（含三选项/置灰跳过）。
                            RowKind::Choice => return choice_step(&row, delta),
                            RowKind::Toggle => {
                                if row.value != 0 { 0 } else { 1 }
                            }
                        };
                        Some(v)
                    })
                    .flatten();
                    if let Some(v) = newv {
                        let i = with_ui(|u| u.row).unwrap_or(0);
                        with_ui(|u| set_row_value(u, i, v));
                        repaint(hwnd);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_SETFOCUS => {
            with_ui(|u| u.focused = true);
            repaint(hwnd);
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            // 失焦（用户点到别的窗口）：动作行确认态立即作废。
            with_ui(|u| {
                u.focused = false;
                cancel_action(u, "focus_lost");
            });
            repaint(hwnd);
            LRESULT(0)
        }
        WM_ACTIVATE => {
            let active = (wp.0 & 0xFFFF) != 0;
            with_ui(|u| {
                u.focused = active;
                if !active {
                    cancel_action(u, "deactivate");
                }
            });
            repaint(hwnd);
            LRESULT(0)
        }
        WM_CLOSE => {
            // v0.23.0：关窗前保存窗口几何（normal rect + maximized；最小化态不保存）。
            save_window_geometry(hwnd);
            // 关窗前作废动作行确认态（日志 reason=close），避免定时器/状态残留。
            with_ui(|u| {
                cancel_action(u, "close");
                anim_clear(u, "close");
            });
            crate::logline!("settings window closing reason=wm_close");
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            // v0.9.0：清窗口句柄副本（回调路径的 window_handle 只读它）。
            LIVE_HWND.store(0, Ordering::Relaxed);
            unsafe {
                if !UI.is_null() {
                    let u = &mut *UI;
                    if let Some(hdc) = u.mem_dc.take() {
                        let _ = DeleteDC(hdc);
                    }
                    if let Some(bmp) = u.mem_bitmap.take() {
                        let _ = DeleteObject(HGDIOBJ(bmp.0));
                    }
                    u.mem_bits = 0;
                    drop(Box::from_raw(UI));
                    UI = std::ptr::null_mut();
                }
            }
            crate::logline!("settings window destroyed hwnd=0x{:X}", hwnd.0 as usize);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

// ---------------------------------------------------------------- 打开 / 尺寸 / 单例

pub fn set_demo(_on: bool) {
    // 角色 A 自测：保证有占位数据可画（等 B 的 set_sections/set_rows 覆盖）。
    ensure_placeholder();
}

fn ensure_placeholder() {
    if PLACEHOLDER_DONE.swap(true, Ordering::Relaxed) {
        return;
    }
    let empty = PENDING.with(|p| p.borrow().sections.is_none());
    if empty {
        set_placeholder_data();
    }
}

/// v0.7.0：面板客户区 **DIP** 尺寸 = 设计稿 1632×1008 device @150% → **1088×672 DIP**。
/// 与 DPI 无关（CSS/DIP 是逻辑尺寸），混合 DPI 下用它乘当前 scale 得到 device 尺寸。
const fn design_dip() -> (f32, f32) {
    (1088.0, 672.0)
}

/// 面板窗口（窗口 A）的客户区 device 尺寸 = design_dip × 当前 DPI scale。
/// @150% = **1632×1008**（与 v0.6.17 完全一致）；其它 DPI 按比例（100% = 1088×672）。
fn panel_device_size(scale: f32) -> (i32, i32) {
    let (dw, dh) = design_dip();
    let s = if scale > 0.05 { scale } else { 1.0 };
    (
        (dw as f64 * s as f64).round() as i32,
        (dh as f64 * s as f64).round() as i32,
    )
}

/// 面板四周留白的 device 值（= round(PAD × dpiScale)）：@1.5x = 84。
fn pad_device(scale: f32) -> i32 {
    (PANEL_PAD * scale).round() as i32
}

/// 阴影窗口（窗口 B）的 device 尺寸 = 面板 + 2×PAD：
/// @1.5x = **1800×1176**（与 v0.6.17 完全一致）；@2.0x = 2400×1568；@1.0x = 1200×784。
fn shadow_device_size(scale: f32) -> (i32, i32) {
    let (pw, ph) = panel_device_size(scale);
    let pad = pad_device(scale);
    (pw + 2 * pad, ph + 2 * pad)
}

/// 面板窗口客户区 device 尺寸（task-42：客户区 = 面板，无 PAD 留白）。
fn device_size(scale: f32) -> (i32, i32) {
    panel_device_size(scale)
}

/// 面板在**阴影窗口**内的 device 原点（= round(PAD × dpiScale)）：@1.5x = (84,84)。
fn panel_origin_device(scale: f32) -> (i32, i32) {
    let pad = pad_device(scale);
    (pad, pad)
}

/// 面板窗口客户区 DIP 尺寸：固定 **1088×672**（v0.7.0：与 DPI 无关，避免混合 DPI 下比例错误）。
fn design_dip_size() -> (f32, f32) {
    design_dip()
}

fn centered_window_rect(scale: f32) -> (i32, i32, i32, i32) {
    // task-24（B 方案）：无边框分层窗口，窗口尺寸 = 客户区 device 尺寸。
    let (cw, ch) = device_size(scale);
    let mut work = RECT::default();
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut work as *mut RECT as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    let x = work.left + ((work.right - work.left) - cw) / 2;
    let y = work.top + ((work.bottom - work.top) - ch) / 2;
    (x, y, cw, ch)
}

/// v0.7.0：创建设置窗前还不知道窗口自己的 DPI——用**主屏** DPI 算 device 尺寸
/// （设置窗固定在主屏工作区居中打开）。GetDpiForMonitor 失败回退 SCALE_MILLI。
fn primary_dpi_scale() -> f32 {
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut dx = 0u32;
        let mut dy = 0u32;
        if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx > 0 {
            return dx as f32 / 96.0;
        }
    }
    dpi_scale()
}

// ---------------------------------------------------------------- v0.23.0 原生窗口：尺寸 / 几何记忆

/// 几何记忆文件：`%APPDATA%\MLand\settings-window.txt`（不是 settings 键；与 settings.json 独立）。
fn geometry_path() -> Option<PathBuf> {
    crate::config::app_dirs().into_iter().next().map(|d| d.join("settings-window.txt"))
}

/// 窗口几何：normal rect（屏幕像素，GetWindowPlacement.rcNormalPosition）+ maximized 标志。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WindowGeometry {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
    pub maximized: bool,
}

pub(crate) fn serialize_geometry(g: &WindowGeometry) -> String {
    format!(
        "left={}\ntop={}\nright={}\nbottom={}\nmaximized={}\n",
        g.left,
        g.top,
        g.right,
        g.bottom,
        if g.maximized { 1 } else { 0 }
    )
}

/// 解析几何文件；缺键/坏值/尺寸过小 → None（open 回退居中默认）。
pub(crate) fn parse_geometry(text: &str) -> Option<WindowGeometry> {
    let (mut left, mut top, mut right, mut bottom) = (None, None, None, None);
    let mut maximized = false;
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let k = k.trim();
        let v = v.trim();
        let iv = || v.parse::<i32>().ok();
        match k {
            "left" => left = iv(),
            "top" => top = iv(),
            "right" => right = iv(),
            "bottom" => bottom = iv(),
            "maximized" => maximized = v == "1" || v.eq_ignore_ascii_case("true"),
            _ => {}
        }
    }
    let g = WindowGeometry {
        left: left?,
        top: top?,
        right: right?,
        bottom: bottom?,
        maximized,
    };
    if g.right - g.left < 200 || g.bottom - g.top < 150 {
        return None;
    }
    Some(g)
}

fn primary_work_area() -> RECT {
    let mut work = RECT::default();
    unsafe {
        let ok = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut work as *mut RECT as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        if ok.is_err() || work.right <= work.left || work.bottom <= work.top {
            work = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        }
    }
    work
}

/// 某窗口矩形所在显示器的工作区（越界/失败 → 主屏工作区）。
fn work_area_for_rect(rect: &RECT) -> RECT {
    unsafe {
        let mon = MonitorFromRect(rect as *const RECT, MONITOR_DEFAULTTONEAREST);
        let mut mi = std::mem::zeroed::<MONITORINFO>();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut mi).as_bool()
            && mi.rcWork.right > mi.rcWork.left
            && mi.rcWork.bottom > mi.rcWork.top
        {
            return mi.rcWork;
        }
    }
    primary_work_area()
}

/// 纯函数：把窗口外框矩形 clamp 到工作区，并保证不小于 min_w×min_h（工作区更小时贴工作区左上）。
pub(crate) fn clamp_window_rect(r: RECT, work: RECT, min_w: i32, min_h: i32) -> RECT {
    let work_w = (work.right - work.left).max(1);
    let work_h = (work.bottom - work.top).max(1);
    let w = (r.right - r.left).max(min_w).min(work_w.max(min_w)).max(1);
    let h = (r.bottom - r.top).max(min_h).min(work_h.max(min_h)).max(1);
    let left = r.left.min(work.right - w).max(work.left);
    let top = r.top.min(work.bottom - h).max(work.top);
    RECT { left, top, right: left + w, bottom: top + h }
}

fn px_from_dip(v: f32, dpi: u32) -> i32 {
    (v * dpi as f32 / 96.0).round() as i32
}

/// 客户区 device px → 含标题栏/边框（NC）的外框尺寸。失败回退原客户区尺寸。
pub(crate) fn window_outer_size(client_w: i32, client_h: i32, dpi: u32) -> (i32, i32) {
    let mut rc = RECT { left: 0, top: 0, right: client_w.max(1), bottom: client_h.max(1) };
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut rc, NATIVE_STYLE, false, NATIVE_EXSTYLE, dpi.max(96));
    }
    ((rc.right - rc.left).max(1), (rc.bottom - rc.top).max(1))
}

/// 最小客户区 900×600 DIP 对应的外框（WM_GETMINMAXINFO.ptMinTrackSize）。
pub(crate) fn min_outer_size(dpi: u32) -> (i32, i32) {
    let dpi = dpi.max(96);
    let cw = px_from_dip(NATIVE_MIN_CLIENT_DIP.0, dpi);
    let ch = px_from_dip(NATIVE_MIN_CLIENT_DIP.1, dpi);
    window_outer_size(cw, ch, dpi)
}

fn load_saved_geometry() -> Option<WindowGeometry> {
    let p = geometry_path()?;
    let text = std::fs::read_to_string(&p).ok()?;
    let g = parse_geometry(&text)?;
    if g.left == i32::MIN || g.top == i32::MIN || g.right == i32::MAX || g.bottom == i32::MAX {
        return None;
    }
    Some(g)
}

/// WM_EXITSIZEMOVE / WM_CLOSE：保存 normal rect + maximized。最小化态不保存（避免把 minimized 写进去）。
fn save_window_geometry(hwnd: HWND) {
    if unsafe { IsIconic(hwnd).as_bool() } {
        return;
    }
    let mut wpl = unsafe { std::mem::zeroed::<WINDOWPLACEMENT>() };
    wpl.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
    if unsafe { GetWindowPlacement(hwnd, &mut wpl) }.is_err() {
        return;
    }
    let maximized = unsafe { IsZoomed(hwnd).as_bool() };
    let r = wpl.rcNormalPosition;
    let g = WindowGeometry { left: r.left, top: r.top, right: r.right, bottom: r.bottom, maximized };
    let Some(p) = geometry_path() else { return };
    if let Some(par) = p.parent() {
        let _ = std::fs::create_dir_all(par);
    }
    match std::fs::write(&p, serialize_geometry(&g)) {
        Ok(()) => crate::logline!(
            "settings geometry saved path='{}' rect=({},{},{},{}) maximized={}",
            p.display(),
            g.left,
            g.top,
            g.right,
            g.bottom,
            g.maximized as i32
        ),
        Err(e) => crate::logline!("settings geometry save failed path='{}' err={}", p.display(), e),
    }
}

/// open() 的初始外框：有合法几何文件 → 恢复并 clamp 到所在显示器工作区；否则默认 1088×672 DIP 客户区居中。
pub(crate) fn initial_window_rect(scale: f32) -> (RECT, bool) {
    let dpi = ((scale * 96.0).round() as u32).max(96);
    let (min_w, min_h) = min_outer_size(dpi);
    let work = primary_work_area();
    if let Some(g) = load_saved_geometry() {
        let r = RECT { left: g.left, top: g.top, right: g.right, bottom: g.bottom };
        let work_at = work_area_for_rect(&r);
        let c = clamp_window_rect(r, work_at, min_w, min_h);
        crate::logline!(
            "settings geometry restored rect=({},{},{},{}) maximized={} work=({},{},{},{}) clamped=({},{},{},{})",
            g.left,
            g.top,
            g.right,
            g.bottom,
            g.maximized as i32,
            work_at.left,
            work_at.top,
            work_at.right,
            work_at.bottom,
            c.left,
            c.top,
            c.right,
            c.bottom
        );
        return (c, g.maximized);
    }
    let cw = px_from_dip(NATIVE_DEFAULT_CLIENT_DIP.0, dpi);
    let ch = px_from_dip(NATIVE_DEFAULT_CLIENT_DIP.1, dpi);
    let (ow, oh) = window_outer_size(cw, ch, dpi);
    let ww = (work.right - work.left).max(1);
    let wh = (work.bottom - work.top).max(1);
    let centered = RECT {
        left: work.left + (ww - ow) / 2,
        top: work.top + (wh - oh) / 2,
        right: work.left + (ww - ow) / 2 + ow,
        bottom: work.top + (wh - oh) / 2 + oh,
    };
    let c = clamp_window_rect(centered, work, min_w, min_h);
    (c, false)
}

/// 打开设置窗；已存在则只前置（单例）。
/// v0.6.13 验收钩子：按 section id 选中并重绘（截图 `--test-settings-section notice` 用）。
pub fn select_section_by_id(id: &str) {
    let target = with_ui(|u| {
        u.sections
            .iter()
            .position(|s| s.id == id)
            .map(|idx| {
                u.selected = idx;
                clamp_section_scroll(u, idx);
                (u.hwnd, idx)
            })
    })
    .flatten();
    if let Some((hwnd, idx)) = target {
        crate::logline!("settings section select id='{id}' idx={idx} (test hook)");
        if !hwnd.0.is_null() {
            repaint(hwnd);
        }
    }
}

/// 当前设置窗句柄（窗口未打开返回 None）。
///
/// v0.8.2「导出日志」用：把文件夹选择框与 MessageBox 挂到设置窗上，保证它们出现在设置窗
/// 前面而不是屏幕角落；内容层不直接摸 `UI` 静态指针。
///
/// v0.9.0：改为读 `LIVE_HWND` 副本（不再 `with_ui`）——设置行回调会在 `emit_change(&mut Ui)`
/// 借用期间调用本函数（动作行导出/导入、字体热切换），不能再借一次 `Ui`（别名可变借用）。
pub(crate) fn window_handle() -> Option<HWND> {
    let raw = LIVE_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        None
    } else {
        Some(HWND(raw as *mut core::ffi::c_void))
    }
}

pub fn open() {
    if let Some(hwnd) = window_handle() {
        if unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            // 已存在（可能被最小化）：SW_RESTORE + 置前；APPWINDOW 下任务栏/托盘/齿轮都能找回。
            let restored = unsafe { ShowWindow(hwnd, SW_RESTORE) };
            let foreground = unsafe { SetForegroundWindow(hwnd) };
            crate::logline!(
                "settings window restore was_minimized={} foreground={}",
                restored.as_bool(),
                foreground.as_bool()
            );
            repaint(hwnd);
            return;
        }
        unsafe {
            if !UI.is_null() {
                drop(Box::from_raw(UI));
                UI = std::ptr::null_mut();
            }
        }
        LIVE_HWND.store(0, Ordering::Relaxed);
    }
    // 角色 B 的 settings_content 装配点（A 阶段是空实现）；B 没装数据就兜底占位数据。
    crate::settings::install_ui_content();
    ensure_placeholder();
    let hmodule: windows::Win32::Foundation::HMODULE =
        unsafe { GetModuleHandleW(PCWSTR::null()) }.unwrap_or_default();
    let hinstance: HINSTANCE = HINSTANCE(hmodule.0);
    unsafe {
        let mut wc = std::mem::zeroed::<WNDCLASSEXW>();
        wc.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
        wc.lpfnWndProc = Some(wndproc);
        wc.hInstance = hinstance;
        wc.hCursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        wc.lpszClassName = w!("MLandSettings");
        // v0.23.0：原生标题栏/任务栏图标用 exe 内嵌资源（app.rc: 1 = app.ico 深色底板）。
        let icon = LoadIconW(Some(hinstance), PCWSTR(1 as *const u16)).unwrap_or_default();
        wc.hIcon = icon;
        wc.hIconSm = icon;
        let _ = RegisterClassExW(&wc);
    }
    // v0.23.0：只换外壳 —— 标准可缩放窗口（系统标题栏/NC）+ APPWINDOW（任务栏）；
    // 去掉 LAYERED / POPUP / TOPMOST；内容仍由 D2D 自绘到离屏 DIB 后 BitBlt。
    let ex = NATIVE_EXSTYLE;
    let style = WINDOW_STYLE(NATIVE_STYLE.0 | WS_VISIBLE.0);
    let (init_rect, start_maximized) = initial_window_rect(primary_dpi_scale());
    let (win_x, win_y, win_w, win_h) =
        (init_rect.left, init_rect.top, init_rect.right - init_rect.left, init_rect.bottom - init_rect.top);
    let hwnd = unsafe {
        CreateWindowExW(
            ex,
            w!("MLandSettings"),
            PCWSTR::from_raw(
                window_title()
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect::<Vec<u16>>()
                    .as_ptr(),
            ),
            style,
            win_x,
            win_y,
            win_w,
            win_h,
            None,
            None,
            Some(hinstance),
            None,
        )
    };
    let Ok(hwnd) = hwnd else {
        crate::logline!("settings window create failed");
        return;
    };
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let scale = dpi as f32 / 96.0;
    SCALE_MILLI.store((scale * 1000.0).round() as u32, Ordering::Relaxed);
    // P3 选项 C：WS_EX_APPWINDOW → 设置窗进任务栏，最小化后可从任务栏恢复。
    let ex_actual = unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32;
    let style_actual = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) } as u32;
    crate::logline!(
        "settings window style style=0x{:08X} ex=0x{:08X} appwindow=1 toolwindow=0 taskbar_entry=1 layered=0 topmost=0 resizable=1 caption=1",
        style_actual,
        ex_actual
    );
    crate::logline!(
        "settings shell=native overlapped caption=1 layered=0 resizable=1 taskbar_entry=1 topmost=0 shadow_window=0 inset={:.0} title_h=0 min_client={:.0}x{:.0} client={}x{}",
        PANEL_INSET,
        NATIVE_MIN_CLIENT_DIP.0,
        NATIVE_MIN_CLIENT_DIP.1,
        win_w,
        win_h
    );
    let dwrite: IDWriteFactory = match unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) } {
        Ok(f) => f,
        Err(e) => {
            crate::logline!("settings DWriteCreateFactory failed: 0x{:08X}", e.code().0 as u32);
            return;
        }
    };
    // v0.9.0：字体族跟随设置（install() 已把实际生效族名写进 PENDING；无数据时回退默认档）。
    let family = choose_font_family();
    let formats = match make_formats(&dwrite, family) {
        Ok(f) => f,
        Err(e) => {
            crate::logline!("settings text formats failed: {e}");
            return;
        }
    };
    // 证明客户区每种文字样式都用同一个实际选中族（不是回退）：逐样式打印族名 + 档位下标。
    crate::logline!(
        "settings font family chosen=\"{}\" index={} available=\"{}\" (from settings 字体族)",
        family,
        family_index(family),
        crate::fonts::availability_summary()
    );
    crate::logline!(
        "settings font styles family=\"{}\" index={} styles=\"h2(window title/section title),item(list item),label,value,info_value,center(choice),small(footer)\" all_client_text=1 titlebar=custom(title_h=34)",
        family,
        family_index(family)
    );
    // task-17 苹果白主题：材质层级（与岛的深浅色调无关，设置窗永远这套）。
    crate::logline!(
        "settings theme=solid-bg bg=#E9EBF0 sidebar=#E9EBF0 hairline=#E9EBF0(->invisible) card=#FFFFFF shadow=y+2/blur8/alpha=0.06 accent=#0A84FF text=#1D1D1F/#6E6E73/#8E8E93 focus_row=#E9EBF0 noise=dither 1/255 tile=64x64 wrap tone_independent=1"
    );
    let factory: ID2D1Factory = match unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) } {
        Ok(f) => f,
        Err(e) => {
            crate::logline!("settings D2D1CreateFactory failed: 0x{:08X}", e.code().0 as u32);
            return;
        }
    };
    let (sections, rows, project, on_change) = PENDING.with(|p| {
        let mut p = p.borrow_mut();
        (p.sections.clone().unwrap_or_default(), p.rows.clone(), p.project, p.cb.take())
    });
    let mut row_vec: Vec<Vec<Row>> = vec![Vec::new(); sections.len()];
    for (id, rs) in rows {
        if let Some(i) = sections.iter().position(|s| s.id == id) {
            row_vec[i] = rs;
        }
    }
    let scroll_offsets: Vec<f32> = vec![0.0; sections.len()];
    let glyphs = crate::text::settings_glyph_set(&factory);
    // v0.11.0：开窗时消费主线程下发的有效主题（启动/热切换已写入 PENDING）与系统「减少动画」。
    let theme_dark = PENDING.with(|p| p.borrow().theme).unwrap_or(false);
    let reduced_motion = system_reduced_motion();
    crate::logline!(
        "settings window theme dark={} palette={} requested=main reduced_motion={} (open)",
        if theme_dark { 1 } else { 0 },
        if theme_dark { "dark" } else { "light" },
        if reduced_motion { 1 } else { 0 }
    );
    let state = Box::new(Ui {
        hwnd,
        dpi,
        scale,
        factory,
        dwrite,
        dc_rt: None,
        formats,
        glyphs,
        bg_dip: (0.0, 0.0),
        noise_brush: None,
        family,
        project,
        sections,
        rows: row_vec,
        on_change,
        focused: false,
        selected: 0,
        row: 0,
        drag_row: None,
        hover_sec: None,
        hover_row: None,
        hover_ctl: None,
        press_ctl: None,
        dark: theme_dark,
        anim: AnimStore::default(),
        reduced_motion,
        anim_timer_on: false,
        anim_frames: 0,
        anim_start: None,
        batch: false,
        thumb_cache: std::collections::HashMap::new(),
        thumb_hit: 0,
        thumb_miss: 0,
        thumb_last_hit: false,
        thumb_ms_max: 0.0,
        thumb_ms_sum: 0.0,
        thumb_render_n: 0,
        scroll_target: scroll_offsets.clone(),
        scroll_current: scroll_offsets,
        scroll_anim: false,
        scroll_anim_frames: 0,
        scroll_anim_start: None,
        scroll_hover: false,
        layout_log_key: None,
        mem_dc: None,
        mem_bitmap: None,
        mem_bits: 0,
        layered_size: (0, 0),
        hover_min: false,
        hover_close: false,
        pressed_btn: 0,
        drag_win: None,
        action_arm: None,
    });
    let state = Box::into_raw(state);
    unsafe { UI = state };
    // v0.9.0：记录窗口句柄副本（回调里 window_handle 用，避免二次借用 Ui）。
    LIVE_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
    // v0.23.0：DWM 圆角 ROUND + 标题栏深色跟随当前主题（旧系统属性失败忽略）。
    apply_dwm_theme(hwnd, theme_dark);
    unsafe {
        let _ = ShowWindow(hwnd, if start_maximized { SW_SHOWMAXIMIZED } else { SW_SHOW });
        let _ = SetForegroundWindow(hwnd);
    }
    repaint(hwnd);
    // v0.23.0：实际 client（恢复/最大化/DPI 后）——buffer 与布局按它动态。
    let mut cr = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut cr);
    }
    let cw = (cr.right - cr.left).max(0);
    let ch = (cr.bottom - cr.top).max(0);
    let (dip_w, dip_h) = (cw as f32 / scale.max(0.01), ch as f32 / scale.max(0.01));
    let (def_w, def_h) = design_dip_size();
    // 反推期望客户区（外框 - NC）；仅作日志对照（最大化时系统可能略不同）。
    let mut wr = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut wr);
    }
    let (ncw, nch) = window_outer_size(0, 0, dpi);
    let exp_w = ((wr.right - wr.left) - ncw).max(0);
    let exp_h = ((wr.bottom - wr.top) - nch).max(0);
    crate::logline!(
        "settings window size device={}x{} dip={:.1}x{:.1} dpiScale={:.2} native=1 dual_window=0 shadow_window=none resizable=1 maximized={}",
        cw,
        ch,
        dip_w,
        dip_h,
        scale,
        unsafe { IsZoomed(hwnd).as_bool() } as i32
    );
    crate::logline!(
        "settings window opened layout design={:.0}x{:.0} compact_scale={:.2} dip={:.1}x{:.1} dpi={} client={}x{} outerR={:.2} padP={:.2} innerR={:.2} deviceR={:.2} deviceP={:.2} deviceInner={:.2} corner=superellipse n={:.1} shell=native_overlapped",
        def_w,
        def_h,
        1.0f32,
        dip_w,
        dip_h,
        dpi,
        cw,
        ch,
        PANEL_R,
        PANEL_INSET,
        concentric_inner(PANEL_R, CONT_PAD),
        PANEL_R * dpi_scale(),
        PANEL_INSET * dpi_scale(),
        concentric_inner(PANEL_R, CONT_PAD) * dpi_scale(),
        SETTINGS_EXPONENT
    );
    // 实测客户区（device px），与反推期望值对照。
    crate::logline!(
        "settings client_rect measured={}x{} expected={}x{}",
        cw,
        ch,
        exp_w,
        exp_h
    );
    // 画第一帧（D2D→DIB→BitBlt 到窗口 DC）。
    render_layered(hwnd);
    repaint(hwnd);
    let n = with_ui(|u| u.sections.len()).unwrap_or(0);
    crate::logline!("settings window opened done sections={}", n);
    crate::logline!(
        "settings window screenshot_contract native=1 panel_window={}x{} shadow_window=0 shadow_in_panel=0 bar_entries=1 resizable=1",
        cw,
        ch
    );
}





#[cfg(test)]
mod ui_tests;
