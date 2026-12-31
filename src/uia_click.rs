//! v0.6.12 通用 UIA 定位 + 真实点击（QQ 会话跳转专用；参考 fly-island `win32/uia_list.rs`）。
//!
//! v0.6.12 关键修正（真机诊断）：QQ 是 Chromium/Electron，`ElementFromPoint` 返回整窗
//! `View/ClientView` 祖先，**上溯永远到不了会话行**。因此：
//! - **rect 命中是必要条件**：点击点必须落在会话行容器 `bounding_rect` 内；
//! - `ElementFromPoint` 命中 row/target 只作为**优先**（`verify=uia`），否则 `verify=rect`；
//! - 仍保留安全闸门：目标前台、无键鼠/修饰键、`WindowFromPoint` 根祖先 == 目标窗口；
//! - 点击点优先取 row 容器 rect 的 50%/35%/65%/25%/75%，再标题 Text 9 点；
//! - 单次 `ElementFromHandle` + 单次 descendants 快照完成「消息页判断 + 找行」，仅滚动时重拍；
//! - 成功验证取 ≥2 个信号（标题/聊天输入区/行选中）。
//!
//! 纯逻辑（候选点、rect 命中、名称匹配、验证模式、成功信号、托盘 icon id）都有单测。

use std::time::{Duration, Instant};

use windows::core::Interface;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationElement,
    IUIAutomationElementArray, IUIAutomationInvokePattern, IUIAutomationLegacyIAccessiblePattern,
    IUIAutomationScrollItemPattern, IUIAutomationSelectionItemPattern, IUIAutomationTreeWalker,
    TreeScope_Children, TreeScope_Descendants, UIA_InvokePatternId,
    UIA_ScrollItemPatternId, UIA_SelectionItemPatternId, UIA_TextControlTypeId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetDoubleClickTime, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEINPUT, VIRTUAL_KEY, VK_CONTROL, VK_ESCAPE, VK_F,
    VK_LBUTTON, VK_LWIN, VK_MENU, VK_RBUTTON, VK_RWIN, VK_RETURN, VK_SHIFT,
};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetThreadDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetAncestor, GetWindowLongPtrW, GWL_EXSTYLE, GWL_STYLE, GetCursorPos, GetForegroundWindow, GetWindowTextW,
    GetSystemMetrics, GetWindowThreadProcessId, SetCursorPos, SetForegroundWindow,
    SwitchToThisWindow, WindowFromPoint, GA_ROOT, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

/// UIA 连接/事务超时（ms，与 fly-island 一致）。
pub const K_UIA_TIMEOUT_MS: u32 = 1_000;
/// 单次 UIA 元素枚举上限（防异常树爆炸）。
const K_MAX_ELEMENTS: i32 = 400;
/// 会话行标题 Text 的 9 点候选。
pub const K_ROW_CLICK_POINTS: usize = 9;

// ------------------------------------------------------------------ COM / UIA session

struct ComInit;
impl Drop for ComInit {
    fn drop(&mut self) {
        // 不 CoUninitialize：worker 线程本就 CoInitializeEx(MTA)，由线程退出回收。
    }
}

/// UIA 会话（每个跳转线程创建一次；所有元素/pattern 只在该线程使用）。
pub struct UiaSession {
    pub(crate) client: IUIAutomation,
    _init: ComInit,
}

impl UiaSession {
    pub fn new() -> Result<Self, String> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let client: IUIAutomation =
            unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| format!("CoCreateInstance(CUIAutomation8) hr={:?}", e.code()))?;
        if let Ok(c2) = client.cast::<IUIAutomation2>() {
            unsafe {
                let _ = c2.SetConnectionTimeout(K_UIA_TIMEOUT_MS);
                let _ = c2.SetTransactionTimeout(K_UIA_TIMEOUT_MS);
            }
        }
        Ok(Self {
            client,
            _init: ComInit,
        })
    }

    pub fn root(&self, hwnd: HWND) -> Result<IUIAutomationElement, String> {
        unsafe { self.client.ElementFromHandle(hwnd) }
            .map_err(|e| format!("ElementFromHandle hr={:?}", e.code()))
    }

    /// 枚举 root 全部 descendants（上限 [`K_MAX_ELEMENTS`]）。
    pub fn descendants(
        &self,
        root: &IUIAutomationElement,
    ) -> Result<Vec<IUIAutomationElement>, String> {
        let cond = unsafe { self.client.CreateTrueCondition() }
            .map_err(|e| format!("CreateTrueCondition hr={:?}", e.code()))?;
        let arr: IUIAutomationElementArray = unsafe {
            root.FindAll(TreeScope_Descendants, &cond)
                .map_err(|e| format!("FindAll hr={:?}", e.code()))?
        };
        let n = unsafe { arr.Length() }.unwrap_or(0).clamp(0, K_MAX_ELEMENTS);
        let mut out = Vec::with_capacity(n as usize);
        for i in 0..n {
            if let Ok(el) = unsafe { arr.GetElement(i) } {
                out.push(el);
            }
        }
        Ok(out)
    }

    pub fn element_from_point(&self, pt: POINT) -> Option<IUIAutomationElement> {
        unsafe { self.client.ElementFromPoint(pt) }.ok()
    }

    pub fn same_element(&self, a: &IUIAutomationElement, b: &IUIAutomationElement) -> bool {
        unsafe { self.client.CompareElements(a, b) }
            .map(|v| v.as_bool())
            .unwrap_or(false)
    }

    pub fn parent(&self, el: &IUIAutomationElement) -> Option<IUIAutomationElement> {
        let walker: IUIAutomationTreeWalker = unsafe { self.client.RawViewWalker() }.ok()?;
        unsafe { walker.GetParentElement(el) }.ok()
    }
}

// ------------------------------------------------------------------ element helpers

pub fn element_name(el: &IUIAutomationElement) -> String {
    unsafe { el.CurrentName() }
        .map(|b| b.to_string())
        .unwrap_or_default()
}

pub fn element_class(el: &IUIAutomationElement) -> String {
    unsafe { el.CurrentClassName() }
        .map(|b| b.to_string())
        .unwrap_or_default()
}

pub fn element_rect(el: &IUIAutomationElement) -> Option<RECT> {
    unsafe { el.CurrentBoundingRectangle() }.ok()
}

pub fn element_offscreen(el: &IUIAutomationElement) -> bool {
    unsafe { el.CurrentIsOffscreen() }
        .map(|v| v.as_bool())
        .unwrap_or(true)
}

pub fn element_control_type_id(el: &IUIAutomationElement) -> i32 {
    unsafe { el.CurrentControlType() }.map(|t| t.0).unwrap_or(0)
}

/// 行是否已被选中（避免把已打开的会话再点一下关掉）。
pub fn element_selected(el: &IUIAutomationElement) -> bool {
    let pat: windows::core::Result<IUIAutomationSelectionItemPattern> =
        unsafe { el.GetCurrentPatternAs(UIA_SelectionItemPatternId) };
    pat.and_then(|p| unsafe { p.CurrentIsSelected() })
        .map(|v| v.as_bool())
        .unwrap_or(false)
}

fn element_invoke(el: &IUIAutomationElement) -> bool {
    let pat: windows::core::Result<IUIAutomationInvokePattern> =
        unsafe { el.GetCurrentPatternAs(UIA_InvokePatternId) };
    match pat {
        Ok(p) => unsafe { p.Invoke() }.is_ok(),
        Err(_) => false,
    }
}

fn element_focus(el: &IUIAutomationElement) -> bool {
    unsafe { el.SetFocus() }.is_ok()
}

fn element_scroll_into_view(el: &IUIAutomationElement) -> bool {
    let pat: windows::core::Result<IUIAutomationScrollItemPattern> =
        unsafe { el.GetCurrentPatternAs(UIA_ScrollItemPatternId) };
    match pat {
        Ok(p) => unsafe { p.ScrollIntoView() }.is_ok(),
        Err(_) => false,
    }
}

/// 从元素向上找「会话行容器」（class 含 `recent-contact-item`），≤8 层。
pub fn climb_to_row(
    session: &UiaSession,
    el: &IUIAutomationElement,
) -> Option<IUIAutomationElement> {
    let mut cur = el.clone();
    for _ in 0..8 {
        if element_class(&cur).contains("recent-contact-item") {
            return Some(cur);
        }
        cur = session.parent(&cur)?;
    }
    None
}

pub fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if n <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..n as usize])
    }
}

// ------------------------------------------------------------------ 纯函数（单测）

/// 行标题矩形内的 9 个候选点（15/50/85% × 15/50/85%）。
pub fn row_click_points(rect: RECT) -> Vec<POINT> {
    let w = rect.right.saturating_sub(rect.left);
    let h = rect.bottom.saturating_sub(rect.top);
    let mut out = Vec::with_capacity(K_ROW_CLICK_POINTS);
    for fy in [15i32, 50, 85] {
        for fx in [15i32, 50, 85] {
            out.push(POINT {
                x: rect.left + (w.saturating_sub(1)) * fx / 100,
                y: rect.top + (h.saturating_sub(1)) * fy / 100,
            });
        }
    }
    out
}

/// v0.6.12：会话**行容器**候选点（优先），顺序：50%,50% → 35%,50% → 65%,50% → 50%,25% → 50%,75%。
pub fn row_container_click_points(rect: RECT) -> Vec<POINT> {
    let w = rect.right.saturating_sub(rect.left).max(1);
    let h = rect.bottom.saturating_sub(rect.top).max(1);
    [50i32, 35, 65]
        .into_iter()
        .map(|fx| POINT {
            x: rect.left + w * fx / 100,
            y: rect.top + h * 50 / 100,
        })
        .chain([
            POINT {
                x: rect.left + w * 50 / 100,
                y: rect.top + h * 25 / 100,
            },
            POINT {
                x: rect.left + w * 50 / 100,
                y: rect.top + h * 75 / 100,
            },
        ])
        .collect()
}

/// 点是否落在矩形内（含 left/top，不含 right/bottom；与 Win32 命中习惯一致）。
pub fn rect_contains_point(rect: RECT, pt: POINT) -> bool {
    pt.x >= rect.left && pt.x < rect.right && pt.y >= rect.top && pt.y < rect.bottom
}

/// 窗口当前矩形（物理像素）。
fn window_rect(hwnd: HWND) -> Option<RECT> {
    unsafe {
        let mut r = RECT::default();
        if windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut r).is_ok() {
            Some(r)
        } else {
            None
        }
    }
}

/// 两个矩形的交集（空 → None）。
pub fn rect_intersection(a: RECT, b: RECT) -> Option<RECT> {
    let left = a.left.max(b.left);
    let top = a.top.max(b.top);
    let right = a.right.min(b.right);
    let bottom = a.bottom.min(b.bottom);
    if right > left && bottom > top {
        Some(RECT { left, top, right, bottom })
    } else {
        None
    }
}

/// rect 是否完全落在 outer 内。
pub fn rect_inside(rect: RECT, outer: RECT) -> bool {
    rect.left >= outer.left
        && rect.top >= outer.top
        && rect.right <= outer.right
        && rect.bottom <= outer.bottom
}

/// 点击校验模式：rect 命中为必要条件；`ElementFromPoint` 命中仅为优先。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerifyMode {
    Uia,
    Rect,
}

impl VerifyMode {
    pub fn as_str(self) -> &'static str {
        match self {
            VerifyMode::Uia => "uia",
            VerifyMode::Rect => "rect",
        }
    }
}

pub fn verify_mode(uia_hit: bool, in_rect: bool) -> Option<VerifyMode> {
    if !in_rect {
        None
    } else if uia_hit {
        Some(VerifyMode::Uia)
    } else {
        Some(VerifyMode::Rect)
    }
}

/// 打开成功信号：≥2 个即认为已打开（标题=群名 / 聊天输入区 / 行选中）。
pub fn opened_by_signals(
    title_match: bool,
    chat_ui: bool,
    row_selected: bool,
) -> (bool, &'static str) {
    let n = title_match as i32 + chat_ui as i32 + row_selected as i32;
    match (n, title_match, chat_ui, row_selected) {
        (2.., true, true, _) => (true, "title+chat-ui"),
        (2.., true, false, true) => (true, "title+row-selected"),
        (2.., false, true, true) => (true, "chat-ui+row-selected"),
        _ => (false, "none"),
    }
}

/// 名称匹配结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameMatch {
    Exact,
    UniqueSubstring,
    Ambiguous,
    None,
}

impl NameMatch {
    pub fn as_str(self) -> &'static str {
        match self {
            NameMatch::Exact => "exact",
            NameMatch::UniqueSubstring => "substring",
            NameMatch::Ambiguous => "ambiguous",
            NameMatch::None => "none",
        }
    }
}

/// 在候选名称里给目标名找匹配（exact 优先；exact 无则唯一 substring；多个 substring → 歧义）。
pub fn match_names(candidates: &[String], target: &str) -> NameMatch {
    let target = target.trim();
    if target.is_empty() {
        return NameMatch::None;
    }
    if candidates.iter().any(|c| c.trim() == target) {
        return NameMatch::Exact;
    }
    let hits = candidates
        .iter()
        .filter(|c| c.trim().contains(target))
        .count();
    match hits {
        0 => NameMatch::None,
        1 => NameMatch::UniqueSubstring,
        _ => NameMatch::Ambiguous,
    }
}

/// QQ 会话行文本解析：第 1 条 = 标题（trim；去掉单独 "99+" / 时间噪声）。
pub fn parse_row_title(texts: &[String]) -> Option<String> {
    texts
        .iter()
        .map(|s| s.trim())
        .find(|s| !s.is_empty() && *s != "99+" && !is_time_like(s))
        .map(|s| s.to_string())
}

fn is_time_like(s: &str) -> bool {
    let b = s.as_bytes();
    let time1 = b.len() == 5
        && b[2] == b':'
        && b[..2].iter().all(|c| c.is_ascii_digit())
        && b[3..].iter().all(|c| c.is_ascii_digit());
    let date = s.contains('/') && s.chars().all(|c| c.is_ascii_digit() || c == '/');
    time1 || date
}

/// v0.7.1：QQ 会话窗标题会被截断（如 `耳机音响hifi…`），用前缀/包含双向前缀匹配。
pub fn group_title_matches(title: &str, group: &str) -> bool {
    let g = group.trim();
    if g.is_empty() {
        return false;
    }
    let t = title
        .trim()
        .trim_end_matches('…')
        .trim_end_matches("...")
        .trim();
    if t.is_empty() {
        return false;
    }
    title.contains(g) || (t.chars().count() >= 4 && (g.starts_with(t) || t.starts_with(g)))
}

/// 窗口标题是否已经变成目标会话（QQ 打开会话时常把标题设为会话名）。
pub fn title_has_group(window_title: &str, group: &str) -> bool {
    group_title_matches(window_title, group)
}

/// 点击安全判定：目标必须前台、无鼠标按键/修饰键按住。
pub fn safe_to_click(foreground_ok: bool, any_mouse_down: bool, modifier_down: bool) -> bool {
    foreground_ok && !any_mouse_down && !modifier_down
}

/// 托盘 icon id 选择：必须恰好 1 个（0 或多个都无法确认主入口）。
pub fn tray_icon_choice(ids: &[u32]) -> Result<u32, String> {
    match ids.len() {
        1 => Ok(ids[0]),
        0 => Err("tray icon id not found".to_string()),
        _ => Err(format!("ambiguous tray icon ids {ids:?}")),
    }
}

// ------------------------------------------------------------------ 内容健康度（空白检测）

/// QQ 窗口内容健康度（判定 webview 是否空白/骨架）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ContentReport {
    pub descendants: usize,
    pub has_list: bool,
    pub has_message_nav: bool,
    pub has_search: bool,
    pub has_chat: bool,
}

impl ContentReport {
    /// 空白/骨架判定：元素极少，或连会话列表/消息导航/搜索框都不存在。
    pub fn looks_blank(&self) -> bool {
        self.descendants < 40 || (!self.has_list && !self.has_message_nav && !self.has_search)
    }
}

/// 读取 QQ 主窗 UIA 内容健康度（只读；不点击）。空白窗口不要在上面做行点击。
pub fn content_report(window: HWND) -> Result<ContentReport, String> {
    let session = UiaSession::new()?;
    let root = session.root(window)?;
    let elems = session.descendants(&root)?;
    Ok(content_report_from(&elems))
}

pub(crate) fn content_report_from(elems: &[IUIAutomationElement]) -> ContentReport {
    let mut r = ContentReport {
        descendants: elems.len(),
        ..Default::default()
    };
    for e in elems {
        let cls = element_class(e);
        let n = element_name(e);
        if cls.contains("recent-contact-list") || cls.contains("recent-contact-item") {
            r.has_list = true;
        }
        if n.starts_with("消息") || cls.contains("nav-item") {
            r.has_message_nav = true;
        }
        if n == "搜索" || cls.contains("q-search") {
            r.has_search = true;
        }
        if cls.contains("chat-input") || cls.contains("message-input") || cls.contains("q-textarea") {
            r.has_chat = true;
        }
    }
    r
}

// ------------------------------------------------------------------ 点击实现

pub struct ClickEvidence {
    pub point: POINT,
    pub used_clickable: bool,
    pub candidates: usize,
    pub verify: &'static str,
}

/// 目标窗口不在前台时再拉一次前台（UIA 定位/滚动期间可能被其它窗口抢前台）。
/// 只 SetForegroundWindow/BringWindowToTop，**不** ShowWindow（避免 Electron 空白）。
pub fn force_foreground(window: HWND) -> bool {
    unsafe {
        if GetForegroundWindow() == window {
            return true;
        }
        let fg = GetForegroundWindow();
        let fg_thread = GetWindowThreadProcessId(fg, None);
        let own = GetCurrentThreadId();
        let attached =
            fg_thread != 0 && fg_thread != own && AttachThreadInput(own, fg_thread, true).as_bool();
        let _ = BringWindowToTop(window);
        let _ = SetForegroundWindow(window);
        if attached {
            let _ = AttachThreadInput(own, fg_thread, false);
        }
        if GetForegroundWindow() != window {
            // 前台锁被其它应用占着时再试一次（只激活已有可见窗口，不 ShowWindow）。
            let _ = SwitchToThisWindow(window, true);
        }
        GetForegroundWindow() == window
    }
}

fn foreground_is(hwnd: HWND) -> bool {
    unsafe { GetForegroundWindow() == hwnd }
}

fn any_mouse_down() -> bool {
    let lb = unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) };
    let rb = unsafe { GetAsyncKeyState(VK_RBUTTON.0 as i32) };
    (lb as u16 & 0x8000) != 0 || (rb as u16 & 0x8000) != 0
}

fn modifier_down() -> bool {
    [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN]
        .into_iter()
        .any(|vk| {
            let s = unsafe { GetAsyncKeyState(vk.0 as i32) };
            (s as u16 & 0x8000) != 0
        })
}

fn root_window_of_point(pt: POINT) -> HWND {
    unsafe { GetAncestor(WindowFromPoint(pt), GA_ROOT) }
}

fn point_hits_element(
    session: &UiaSession,
    pt: POINT,
    target: &IUIAutomationElement,
    row: &IUIAutomationElement,
) -> bool {
    let Some(mut cur) = session.element_from_point(pt) else {
        return false;
    };
    for _ in 0..8 {
        if session.same_element(&cur, row) || session.same_element(&cur, target) {
            return true;
        }
        match session.parent(&cur) {
            Some(p) => cur = p,
            None => return false,
        }
    }
    false
}

/// v0.6.12 诊断：打印 `ElementFromPoint` 返回谁 + 向上 5 层（证明 Chromium 返回整窗 View）。
fn describe_from_point(session: &UiaSession, pt: POINT) -> String {
    let Some(mut cur) = session.element_from_point(pt) else {
        return "from_point=<null>".to_string();
    };
    let mut s = format!(
        "from_point name='{}' class='{}' type={}",
        element_name(&cur),
        element_class(&cur),
        element_control_type_id(&cur)
    );
    for i in 1..=5 {
        let Some(p) = session.parent(&cur) else { break };
        cur = p;
        s.push_str(&format!(
            "; up{i} name='{}' class='{}'",
            element_name(&cur),
            element_class(&cur)
        ));
    }
    s
}

/// 用 SendInput **绝对坐标**（MOVE|ABSOLUTE|VIRTUALDESK + down/up 同批）发送点击：
/// 不依赖 `SetCursorPos` 后的光标稳定（全屏游戏/其它程序可能挪光标 → 旧实现会误判失败）。
fn send_mouse_click(pt: POINT) -> bool {
    unsafe {
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        let nx = ((pt.x - vx) as i64 * 65_535 / (vw as i64 - 1).max(1)).clamp(0, 65_535) as i32;
        let ny = ((pt.y - vy) as i64 * 65_535 / (vh as i64 - 1).max(1)).clamp(0, 65_535) as i32;
        let mv = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: nx,
                    dy: ny,
                    dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    ..Default::default()
                },
            },
        };
        let down = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: MOUSEEVENTF_LEFTDOWN,
                    ..Default::default()
                },
            },
        };
        let up = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: MOUSEEVENTF_LEFTUP,
                    ..Default::default()
                },
            },
        };
        // v0.6.14：move/down/up 分开发送并留帧间隔（Chromium/QQ 对同批 down+up 可能不识别为点击）。
        let sent_mv = SendInput(&[mv], std::mem::size_of::<INPUT>() as i32);
        std::thread::sleep(Duration::from_millis(20));
        let sent_dn = SendInput(&[down], std::mem::size_of::<INPUT>() as i32);
        std::thread::sleep(Duration::from_millis(40));
        let sent_up = SendInput(&[up], std::mem::size_of::<INPUT>() as i32);
        let sent = sent_mv + sent_dn + sent_up;
        std::thread::sleep(Duration::from_millis(35));
        if sent != 3 {
            crate::logline!(
                "uia sendinput fail: sent={sent} (want 3) err={:?}",
                std::io::Error::last_os_error()
            );
        }
        sent == 3
    }
}
/// 真双击的间隔计划：`clamp(GetDoubleClickTime()/8, 40, 80)`。
pub fn double_click_gap_ms(double_click_time_ms: u64) -> u64 {
    (double_click_time_ms / 8).clamp(40, 80)
}

/// 真双击的间隔是否合法：≥30ms（避免同批事件）且 ≤ 阈值一半（远小于系统双击时间）。
pub fn double_click_gap_ok(gap_ms: u64, double_click_time_ms: u64) -> bool {
    gap_ms >= 30 && gap_ms <= (double_click_time_ms / 2).max(30)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DoubleClickSent {
    pub gap_ms: u64,
    pub threshold_ms: u64,
}

/// v0.7.1：**真双击**——Move→Down→Up，sleep gap（40–80ms），Down→Up；两次点击间零 UIA/零日志。
fn send_mouse_double_click(pt: POINT) -> Result<DoubleClickSent, String> {
    unsafe {
        let threshold = GetDoubleClickTime() as u64;
        let plan = double_click_gap_ms(threshold);
        let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(1);
        let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(1);
        let nx = ((pt.x - vx) as i64 * 65_535 / (vw as i64 - 1).max(1)).clamp(0, 65_535) as i32;
        let ny = ((pt.y - vy) as i64 * 65_535 / (vh as i64 - 1).max(1)).clamp(0, 65_535) as i32;
        let mv = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: nx,
                    dy: ny,
                    dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    ..Default::default()
                },
            },
        };
        let dn = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: MOUSEEVENTF_LEFTDOWN,
                    ..Default::default()
                },
            },
        };
        let up = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: MOUSEEVENTF_LEFTUP,
                    ..Default::default()
                },
            },
        };        // 第一次点击
        let a = SendInput(&[mv, dn, up], std::mem::size_of::<INPUT>() as i32);
        let t1 = Instant::now();
        // 间隔（两次按下之间不做任何 UIA/日志）
        std::thread::sleep(Duration::from_millis(plan));
        // 第二次点击（同点）
        let b = SendInput(&[dn, up], std::mem::size_of::<INPUT>() as i32);
        let gap_ms = t1.elapsed().as_millis() as u64;
        if a + b != 5 {
            return Err(format!(
                "double SendInput failed sent={} (want 5)",
                a + b
            ));
        }
        if !double_click_gap_ok(gap_ms, threshold) {
            return Err(format!(
                "double gap {gap_ms}ms invalid (threshold {threshold}ms)"
            ));
        }
        Ok(DoubleClickSent {
            gap_ms,
            threshold_ms: threshold,
        })
    }
}

/// 安全闸门 + 真双击（点必须在行∩窗口内、前台=QQ、无键鼠/修饰键、根祖先=QQ）。
fn double_click_checked(
    window: HWND,
    row_rect: RECT,
    visible: RECT,
    pt: POINT,
) -> Result<DoubleClickSent, String> {
    if !foreground_is(window) && !force_foreground(window) {
        return Err("foreground is not target window".to_string());
    }
    if !safe_to_click(true, any_mouse_down(), modifier_down()) {
        return Err("user input active".to_string());
    }
    if !rect_contains_point(row_rect, pt) || !rect_contains_point(visible, pt) {
        return Err("point outside row/window".to_string());
    }
    if root_window_of_point(pt) != window {
        return Err("point covered by another window".to_string());
    }
    let mut old = POINT::default();
    let had_old = unsafe { GetCursorPos(&mut old) }.is_ok();
    let sent = send_mouse_double_click(pt)?;
    if had_old {
        unsafe {
            let _ = SetCursorPos(old.x, old.y);
        }
    }
    crate::logline!(
        "uia double_true sent=1 gap={}ms plan={}ms double_click_time={}ms point=({},{})",
        sent.gap_ms,
        double_click_gap_ms(sent.threshold_ms),
        sent.threshold_ms,
        pt.x,
        pt.y
    );
    Ok(sent)
}

/// 点击会话行（`target` 通常是行标题 Text；`row` 是 `recent-contact-item` 容器）。
///
/// v0.6.12：**rect 命中为必要条件**（点 ∈ row.bounding_rect）；`ElementFromPoint` 命中仅优先。
/// 安全：前台=目标窗口、无键鼠/修饰键、`WindowFromPoint` 根祖先=目标窗口。点后恢复光标。
pub fn click_element(
    session: &UiaSession,
    window: HWND,
    target: &IUIAutomationElement,
    row: &IUIAutomationElement,
) -> Result<ClickEvidence, String> {
    if !foreground_is(window) && !force_foreground(window) {
        return Err("foreground is not target window".to_string());
    }
    if !safe_to_click(true, any_mouse_down(), modifier_down()) {
        return Err("user input active (mouse/modifier held)".to_string());
    }
    let row_rect = element_rect(row).ok_or("row has no bounding rect")?;
    if row_rect.right - row_rect.left <= 0 || row_rect.bottom - row_rect.top <= 0 {
        return Err("row has empty bounding rect".to_string());
    }
    // v0.6.14：行可能被窗口边界裁掉一部分（窄窗/列表底部），只在“行∩窗口”可见区域取点。
    let window_r = window_rect(window).ok_or("window has no rect")?;
    let visible_rect = rect_intersection(row_rect, window_r)
        .ok_or("row is outside window rect")?;
    let title_rect = element_rect(target).unwrap_or_default();
    let mut points = row_container_click_points(visible_rect);
    if title_rect.right > title_rect.left && title_rect.bottom > title_rect.top {
        points.extend(
            row_click_points(title_rect)
                .into_iter()
                .filter(|p| rect_contains_point(visible_rect, *p)),
        );
    }
    let mut used_clickable = false;
    unsafe {
        let mut cp = POINT::default();
        if target
            .GetClickablePoint(&mut cp)
            .map(|ok| ok.as_bool())
            .unwrap_or(false)
            && rect_contains_point(visible_rect, cp)
        {
            points.insert(0, cp);
            used_clickable = true;
        }
    }
    let mut saved = POINT::default();
    let have_saved = unsafe { GetCursorPos(&mut saved) }.is_ok();
    let mut reason = "no candidate point inside row rect".to_string();
    let mut logged_probe = false;
    for (i, pt) in points.iter().enumerate() {
        if !foreground_is(window) {
            reason = "foreground changed before click".to_string();
            break;
        }
        if any_mouse_down() || modifier_down() {
            reason = "user input started during click".to_string();
            break;
        }
        let in_rect = rect_contains_point(visible_rect, *pt);
        if root_window_of_point(*pt) != window {
            reason = "point covered by another window".to_string();
            if !logged_probe {
                logged_probe = true;
                crate::logline!(
                    "uia hit-test point=({},{}) in_row_rect={} covered=1",
                    pt.x,
                    pt.y,
                    in_rect as i32
                );
            }
            continue;
        }
        let uia_hit = point_hits_element(session, *pt, target, row);
        let Some(mode) = verify_mode(uia_hit, in_rect) else {
            reason = "point outside row rect".to_string();
            continue;
        };
        if !logged_probe {
            logged_probe = true;
            crate::logline!(
                "uia hit-test point=({},{}) {} in_row_rect=1 verify={}",
                pt.x,
                pt.y,
                describe_from_point(session, *pt),
                mode.as_str()
            );
        }
        if send_mouse_click(*pt) {
            if have_saved {
                unsafe {
                    let _ = SetCursorPos(saved.x, saved.y);
                }
            }
            crate::logline!(
                "uia click-element ok=1 point=({},{}) verify={} candidates={} row_rect=({},{},{},{}) row_visible=({},{},{},{})",
                pt.x,
                pt.y,
                mode.as_str(),
                i + 1,
                row_rect.left,
                row_rect.top,
                row_rect.right,
                row_rect.bottom,
                visible_rect.left,
                visible_rect.top,
                visible_rect.right,
                visible_rect.bottom
            );
            return Ok(ClickEvidence {
                point: *pt,
                used_clickable: used_clickable && i == 0,
                candidates: i + 1,
                verify: mode.as_str(),
            });
        }
        reason = "SendInput failed".to_string();
    }
    crate::logline!(
        "uia click-element failed target='{}' row='{}' reason='{reason}' candidates={} row_rect=({},{},{},{}) row_visible=({},{},{},{})",
        element_name(target),
        element_name(row),
        points.len(),
        row_rect.left,
        row_rect.top,
        row_rect.right,
        row_rect.bottom,
        visible_rect.left,
        visible_rect.top,
        visible_rect.right,
        visible_rect.bottom
    );
    Err(reason)
}

/// 在元素矩形中心点一下（搜索框/消息导航这类非会话行元素）。
/// v0.6.12：同样 rect 命中为必要条件，`ElementFromPoint` 命中仅优先。
pub fn click_rect_safe(
    session: &UiaSession,
    window: HWND,
    el: &IUIAutomationElement,
) -> Result<POINT, String> {
    let rect = element_rect(el).ok_or("element has no bounding rect")?;
    let pt = POINT {
        x: rect.left + (rect.right - rect.left) / 2,
        y: rect.top + (rect.bottom - rect.top) / 2,
    };
    if !foreground_is(window) && !force_foreground(window) {
        return Err("foreground is not target window".to_string());
    }
    if !safe_to_click(true, any_mouse_down(), modifier_down()) {
        return Err("user input active".to_string());
    }
    if root_window_of_point(pt) != window {
        return Err("point covered by another window".to_string());
    }
    let in_rect = rect_contains_point(rect, pt);
    let uia_hit = point_hits_element(session, pt, el, el);
    let Some(mode) = verify_mode(uia_hit, in_rect) else {
        return Err("point outside element rect".to_string());
    };
    crate::logline!(
        "uia click-rect point=({},{}) name='{}' {} verify={}",
        pt.x,
        pt.y,
        truncate_log(&element_name(el)),
        describe_from_point(session, pt),
        mode.as_str()
    );
    if !send_mouse_click(pt) {
        return Err("SendInput failed".to_string());
    }
    Ok(pt)
}

/// 鼠标滚轮滚动（用于把目标会话行滚进视野）；返回是否发送。
pub fn wheel_scroll(_session: &UiaSession, window: HWND, pt: POINT, down: bool) -> bool {
    if !foreground_is(window) || !safe_to_click(true, any_mouse_down(), modifier_down()) {
        return false;
    }
    if root_window_of_point(pt) != window {
        return false;
    }
    unsafe {
        let _ = SetCursorPos(pt.x, pt.y);
        std::thread::sleep(Duration::from_millis(25));
        let delta = if down { -120i32 } else { 120i32 } as u32;
        let inp = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dwFlags: MOUSEEVENTF_WHEEL,
                    mouseData: delta,
                    ..Default::default()
                },
            },
        };
        SendInput(&[inp], std::mem::size_of::<INPUT>() as i32) == 1
    }
}

/// 用 SendInput Unicode 往当前焦点输入文本（QQ 搜索框兜底用）。
pub fn type_unicode(text: &str) -> bool {
    let mut inputs: Vec<INPUT> = Vec::with_capacity(text.encode_utf16().count() * 2);
    for ch in text.encode_utf16() {
        for flags in [KEYEVENTF_UNICODE, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP] {
            inputs.push(INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: VIRTUAL_KEY(0),
                        wScan: ch,
                        dwFlags: flags,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
        }
    }
    if inputs.is_empty() {
        return false;
    }
    unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) == inputs.len() as u32 }
}

// ------------------------------------------------------------------ QQ 会话打开流程

/// 一次会话打开的完整证据（日志用；v0.6.12 增加各阶段耗时）。
pub struct OpenEvidence {
    pub row_name: String,
    pub match_kind: &'static str,
    pub click: ClickEvidence,
    pub window_title: String,
    pub verified_by: &'static str,
    pub used_search: bool,
    pub page_ms: u64,
    pub row_ms: u64,
    pub click_ms: u64,
    pub verify_ms: u64,
}

struct RowHit {
    row: IUIAutomationElement,
    title: IUIAutomationElement,
    title_rect: RECT,
    selected: bool,
    match_kind: NameMatch,
}

fn snapshot(
    session: &UiaSession,
    window: HWND,
) -> Result<(IUIAutomationElement, Vec<IUIAutomationElement>), String> {
    let root = session.root(window)?;
    let elems = session.descendants(&root)?;
    Ok((root, elems))
}

/// 在一批已枚举元素里找会话行（exact → 唯一 substring，同批完成）。
fn find_row_in(
    session: &UiaSession,
    elems: &[IUIAutomationElement],
    group: &str,
) -> Result<Option<RowHit>, String> {
    let group = group.trim();
    if group.is_empty() {
        return Ok(None);
    }
    let names: Vec<String> = elems.iter().map(element_name).collect();
    let kind = match_names(&names, group);
    match kind {
        NameMatch::None => return Ok(None),
        NameMatch::Ambiguous => return Err("row ambiguous (multiple name matches)".to_string()),
        NameMatch::Exact | NameMatch::UniqueSubstring => {}
    }
    let mut exact_rows: Vec<IUIAutomationElement> = Vec::new();
    let mut sub_rows: Vec<IUIAutomationElement> = Vec::new();
    for el in elems {
        let name = element_name(el);
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        if name == group || name.contains(group) {
            if let Some(row) = climb_to_row(session, el) {
                let list = if name == group {
                    &mut exact_rows
                } else {
                    &mut sub_rows
                };
                if !list.iter().any(|r| session.same_element(r, &row)) {
                    list.push(row);
                }
            }
        }
    }
    let chosen = if exact_rows.len() == 1 {
        exact_rows.pop().unwrap()
    } else if exact_rows.len() > 1 {
        return Err(format!("row ambiguous (exact hits={})", exact_rows.len()));
    } else {
        match sub_rows.len() {
            0 => return Ok(None),
            1 => sub_rows.pop().unwrap(),
            n => return Err(format!("row ambiguous (substring hits={n})")),
        }
    };
    Ok(Some(finalize_row(session, chosen, group, kind)))
}

fn finalize_row(
    session: &UiaSession,
    row: IUIAutomationElement,
    group: &str,
    match_kind: NameMatch,
) -> RowHit {
    // 行内找标题 Text（优先 exact group；否则第一条非噪声文本）
    let texts = text_elements(&row, session);
    let mut title_el = texts
        .iter()
        .find(|e| element_name(e).trim() == group)
        .cloned();
    if title_el.is_none() {
        let names: Vec<String> = texts.iter().map(element_name).collect();
        if let Some(t) = parse_row_title(&names) {
            title_el = texts.iter().find(|e| element_name(e).trim() == t).cloned();
        }
    }
    let title_el = title_el
        .or_else(|| texts.first().cloned())
        .unwrap_or_else(|| row.clone());
    let title_rect = element_rect(&title_el)
        .or_else(|| element_rect(&row))
        .unwrap_or_default();
    RowHit {
        row: row.clone(),
        title: title_el,
        title_rect,
        selected: element_selected(&row),
        match_kind,
    }
}

fn text_elements(el: &IUIAutomationElement, session: &UiaSession) -> Vec<IUIAutomationElement> {
    let Ok(cond) = (unsafe { session.client.CreateTrueCondition() }) else {
        return Vec::new();
    };
    let Ok(arr) = (unsafe { el.FindAll(TreeScope_Descendants, &cond) }) else {
        return Vec::new();
    };
    let n = unsafe { arr.Length() }.unwrap_or(0).clamp(0, 64);
    let want = UIA_TextControlTypeId.0;
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..n {
        if let Ok(e) = unsafe { arr.GetElement(i) } {
            if element_control_type_id(&e) == want {
                out.push(e);
            }
        }
    }
    out
}

fn scroll_list_elems(
    session: &UiaSession,
    window: HWND,
    elems: &[IUIAutomationElement],
    attempt: usize,
) {
    let list = elems
        .iter()
        .find(|e| element_class(e).contains("recent-contact-list"));
    if let Some(list) = list {
        if let Some(r) = element_rect(list) {
            let pt = POINT {
                x: r.left + (r.right - r.left) / 2,
                y: r.top + (r.bottom - r.top) / 2,
            };
            let _ = wheel_scroll(session, window, pt, true);
            if attempt > 4 {
                let _ = wheel_scroll(session, window, pt, false);
            }
        }
    }
}

/// 验证会话已打开：≥2 个信号（标题=群名 / 聊天输入区 / 行选中）。
#[derive(Clone, Copy, Debug)]
struct VerifySignals {
    title: bool,
    chat: bool,
    selected: bool,
    opened: bool,
    by: &'static str,
}

fn verify_signals(
    session: &UiaSession,
    window: HWND,
    group: &str,
    hit: &RowHit,
    deadline: Instant,
) -> VerifySignals {
    let t0 = Instant::now();
    let mut budget_hit = false;
    let mut title = title_has_group(&window_title(window), group);
    // v0.6.15：会话可能开在**另一个顶层窗口**（标题=群名），必须扫描全部 QQ 窗口。
    let chat_window = find_qq_chat_window(group, window);
    if let Some(chat) = chat_window {
        title = true;
        crate::logline!(
            "uia verify chat-window found hwnd=0x{:X} title='{}'",
            chat.0 as usize,
            truncate_log(&window_title(chat))
        );
    }
    let selected = hit.selected || element_selected(&hit.row);
    // v0.7.1：找到“标题=群名”的会话顶层窗本身就是强信号（QQ 常隐藏主窗、另开会话窗）
    let mut chat = chat_window.is_some();
    if Instant::now() >= deadline {
        budget_hit = true;
    } else if let Ok(root) = session.root(window) {
        if let Ok(elems) = session.descendants(&root) {
            for e in &elems {
                if Instant::now() >= deadline {
                    budget_hit = true;
                    break;
                }
                let cls = element_class(e);
                let n = element_name(e);
                if cls.contains("chat-input")
                    || cls.contains("message-input")
                    || cls.contains("q-textarea")
                {
                    chat = true;
                    break;
                }
                if cls.contains("chat-header") || n == "发送" || n == "发送(S)" {
                    chat = true;
                    break;
                }
                if n.trim() == group && climb_to_row(session, e).is_none() {
                    chat = true;
                    break;
                }
            }
        }
    }
    let (opened, by) = opened_by_signals(title, chat, selected);
    crate::logline!(
        "uia verify budget_hit={} elapsed_ms={} opened={} title={} chat={} selected={}",
        budget_hit as i32,
        t0.elapsed().as_millis() as u64,
        opened as i32,
        title as i32,
        chat as i32,
        selected as i32
    );
    VerifySignals {
        title,
        chat,
        selected,
        opened,
        by,
    }
}

/// 搜索等待阶段纯逻辑：有结果 → Enter；无结果但未满 800ms → Wait；超时仍无 → Fail。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchStep {
    Wait,
    Enter,
    Fail,
}

pub fn search_wait_decision(results_found: bool, waited_ms: u64) -> SearchStep {
    if results_found {
        SearchStep::Enter
    } else if waited_ms >= 800 {
        SearchStep::Fail
    } else {
        SearchStep::Wait
    }
}

/// Enter 后仍未打开时，是否允许点结果行（仅当结果 rect 与屏幕有交集）。
pub fn can_click_search_result(opened: bool, result_onscreen: bool) -> bool {
    !opened && result_onscreen
}

fn rect_intersects_screen_ui(rect: RECT) -> bool {
    let vx = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    let vy = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
    let vw = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) }.max(1);
    let vh = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) }.max(1);
    let (x, y) = (rect.left, rect.top);
    let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
    w > 0 && h > 0 && x < vx + vw && x + w > vx && y < vy + vh && y + h > vy
}

fn press_key(vk: VIRTUAL_KEY) -> bool {
    let down = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: KEYBD_EVENT_FLAGS(0),
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let up = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: KEYEVENTF_KEYUP,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    unsafe { SendInput(&[down, up], std::mem::size_of::<INPUT>() as i32) == 2 }
}

fn press_enter() -> bool {
    press_key(VK_RETURN)
}

fn press_escape_clear() {
    let _ = press_key(VK_ESCAPE);
}

/// 在搜索结果里找目标群名元素 + 最近的可点祖先行。
fn find_search_hit(
    session: &UiaSession,
    window: HWND,
    group: &str,
) -> Option<RowHit> {
    let root = session.root(window).ok()?;
    let elems = session.descendants(&root).ok()?;
    let cand = elems.iter().find(|e| {
        element_name(e).trim() == group
            && !element_offscreen(e)
            && element_rect(e)
                .map(|r| r.right > r.left && r.bottom > r.top)
                .unwrap_or(false)
    })?;
    let mut row = cand.clone();
    for _ in 0..4 {
        let cls = element_class(&row);
        if cls.contains("item") || cls.contains("row") || cls.contains("search") {
            break;
        }
        match session.parent(&row) {
            Some(p) => row = p,
            None => break,
        }
    }
    Some(RowHit {
        title: cand.clone(),
        title_rect: element_rect(cand).unwrap_or_default(),
        row,
        selected: false,
        match_kind: NameMatch::Exact,
    })
}

/// 搜索框兜底：focus → 输入群名 → 等结果 → **键盘 Enter**（不依赖坐标）；
/// Enter 后 800ms 未打开且结果 rect 在屏内 → 点结果行作为次选；否则失败。
fn search_and_open(
    session: &UiaSession,
    window: HWND,
    group: &str,
    deadline: Instant,
) -> Result<(ClickEvidence, &'static str, u64, u64), String> {
    let root = session.root(window)?;
    let elems = session.descendants(&root)?;
    let edit = elems.into_iter().find(|e| {
        let n = element_name(e);
        n == "搜索" || n.contains("搜索")
    });
    let Some(edit) = edit else {
        crate::logline!("uia qq search-box not found");
        return Err("search box not found".to_string());
    };
    crate::logline!(
        "uia qq search-fallback start group='{}'",
        truncate_log(group)
    );
    let focused = element_focus(&edit);
    crate::logline!("uia qq search-box focus={}", focused as i32);
    if !focused {
        click_rect_safe(session, window, &edit)?;
        crate::logline!("uia qq search-box clicked");
    }
    std::thread::sleep(Duration::from_millis(150));
    if Instant::now() >= deadline {
        press_escape_clear();
        return Err("deadline exceeded before typing".to_string());
    }
    if !type_unicode(group) {
        press_escape_clear();
        return Err("SendInput(type) failed".to_string());
    }
    // 等结果（≤800ms）
    let t_search = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(100));
        let results_found = session
            .root(window)
            .ok()
            .and_then(|r| session.descendants(&r).ok())
            .map(|es| es.iter().any(|e| element_name(e).contains(group)))
            .unwrap_or(false);
        let waited = t_search.elapsed().as_millis() as u64;
        let step = search_wait_decision(results_found, waited);
        crate::logline!(
            "uia qq search-wait found={} waited_ms={waited} step={step:?}",
            results_found as i32
        );
        match step {
            SearchStep::Wait => continue,
            SearchStep::Enter => break,
            SearchStep::Fail => {
                crate::logline!("uia qq search-results not found -> fail");
                press_escape_clear();
                return Err("search results not found".to_string());
            }
        }
    }
    // 键盘 Enter（QQ 自己打开第一个结果）
    let t_enter = Instant::now();
    let sent = press_enter();
    crate::logline!("uia qq search-enter sent={}", sent as i32);
    let enter_click = ClickEvidence {
        point: POINT::default(),
        used_clickable: false,
        candidates: 0,
        verify: "enter",
    };
    let hit = find_search_hit(session, window, group);
    let t_verify = Instant::now();
    let mut opened_by: Option<&'static str> = None;
    while t_verify.elapsed() < Duration::from_millis(800) {
        if let Some(hit) = hit.as_ref() {
            let s = verify_signals(session, window, group, hit, Instant::now() + Duration::from_millis(150));
            if s.opened {
                opened_by = Some(s.by);
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let click_ms = t_enter.elapsed().as_millis() as u64;
    let verify_ms = t_verify.elapsed().as_millis() as u64;
    if let Some(by) = opened_by {
        crate::logline!(
            "uia qq search-enter opened=1 by={by} click_ms={click_ms} verify_ms={verify_ms}"
        );
        press_escape_clear();
        return Ok((enter_click, by, click_ms, verify_ms));
    }
    // Enter 未打开：仅当结果 rect 与屏幕有交集时点结果行
    let result_onscreen = hit
        .as_ref()
        .and_then(|h| element_rect(&h.row))
        .map(rect_intersects_screen_ui)
        .unwrap_or(false);
    let allow_click = can_click_search_result(false, result_onscreen);
    crate::logline!(
        "uia qq search-enter opened=0 result_onscreen={} allow_click={}",
        result_onscreen as i32,
        allow_click as i32
    );
    if allow_click {
        if let Some(hit) = hit.as_ref() {
            if let Ok(click) = click_element(session, window, &hit.title, &hit.row) {
                let t2 = Instant::now();
                let mut by2 = None;
                while t2.elapsed() < Duration::from_millis(400) {
                    let s = verify_signals(session, window, group, hit, Instant::now() + Duration::from_millis(150));
                    if s.opened {
                        by2 = Some(s.by);
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(60));
                }
                if let Some(by2) = by2 {
                    press_escape_clear();
                    return Ok((
                        click,
                        by2,
                        click_ms + t2.elapsed().as_millis() as u64,
                        verify_ms + t2.elapsed().as_millis() as u64,
                    ));
                }
            }
        }
    }
    press_escape_clear();
    Err("search enter/result did not open conversation".to_string())
}
// ------------------------------------------------------------------ v0.6.15 诊断 + 多策略

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum CoordSpace {
    Physical,
    Logical,
    Mixed,
}

impl CoordSpace {
    pub fn as_str(self) -> &'static str {
        match self {
            CoordSpace::Physical => "physical",
            CoordSpace::Logical => "logical",
            CoordSpace::Mixed => "mixed",
        }
    }
}

/// 由 UIA root rect 与 GetWindowRect 推断坐标体系（纯函数）。
pub fn infer_coord_space(root_rect: RECT, win_rect: RECT) -> (CoordSpace, f64, f64) {
    let rw = (root_rect.right - root_rect.left).max(1) as f64;
    let rh = (root_rect.bottom - root_rect.top).max(1) as f64;
    let ww = (win_rect.right - win_rect.left).max(1) as f64;
    let wh = (win_rect.bottom - win_rect.top).max(1) as f64;
    let sx = rw / ww;
    let sy = rh / wh;
    if (sx - 1.0).abs() <= 0.02 && (sy - 1.0).abs() <= 0.02 {
        (CoordSpace::Physical, sx, sy)
    } else if rw < ww * 0.75 && rh < wh * 0.75 {
        // UIA 给的是逻辑坐标（常见 1/scale），点击需换算
        (CoordSpace::Logical, sx, sy)
    } else {
        (CoordSpace::Mixed, sx, sy)
    }
}

/// 按比例换算点（Logical → physical 时传 1/sx）。
pub fn scale_point_ratio(pt: POINT, sx: f64, sy: f64) -> POINT {
    POINT {
        x: (pt.x as f64 * sx).round() as i32,
        y: (pt.y as f64 * sy).round() as i32,
    }
}

#[allow(dead_code)]
pub struct WindowDiag {
    pub winrect: RECT,
    pub root_rect: RECT,
    pub coord: CoordSpace,
    pub sx: f64,
    pub sy: f64,
    pub dpi: u32,
    pub style: isize,
    pub exstyle: isize,
    pub visible: bool,
    pub iconic: bool,
    pub narrow: bool,
    pub top_children: Vec<String>,
    pub rect_changed: bool,
}

fn root_children(session: &UiaSession, root: &IUIAutomationElement) -> Vec<IUIAutomationElement> {
    let Ok(cond) = (unsafe { session.client.CreateTrueCondition() }) else {
        return Vec::new();
    };
    let Ok(arr) = (unsafe { root.FindAll(TreeScope_Children, &cond) }) else {
        return Vec::new();
    };
    let n = unsafe { arr.Length() }.unwrap_or(0).clamp(0, 32);
    (0..n)
        .filter_map(|i| unsafe { arr.GetElement(i) }.ok())
        .collect()
}

/// D0/D1：窗口模式 + DPI/坐标体系诊断（只读）。
pub fn diagnose_window(session: &UiaSession, window: HWND) -> Option<WindowDiag> {
    let root = session.root(window).ok()?;
    let wr0 = window_rect(window)?;
    std::thread::sleep(Duration::from_millis(100));
    let wr1 = window_rect(window).unwrap_or(wr0);
    let root_rect = element_rect(&root).unwrap_or_default();
    let (coord, sx, sy) = infer_coord_space(root_rect, wr1);
    let dpi = unsafe { GetDpiForWindow(window) };
    let style = unsafe { GetWindowLongPtrW(window, GWL_STYLE) };
    let exstyle = unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) };
    let class = element_class(&root);
    let title = window_title(window);
    let visible = unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(window) }.as_bool();
    let iconic = unsafe { windows::Win32::UI::WindowsAndMessaging::IsIconic(window) }.as_bool();
    let top: Vec<String> = root_children(session, &root)
        .iter()
        .map(|e| {
            format!(
                "{}|{}|{}",
                element_control_type_id(e),
                truncate_log(&element_class(e)),
                truncate_log(&element_name(e))
            )
        })
        .collect();
    let narrow = (wr1.right - wr1.left) <= 700;
    let changed = wr0 != wr1;
    let diag = WindowDiag {
        winrect: wr1,
        root_rect,
        coord,
        sx,
        sy,
        dpi,
        style,
        exstyle,
        visible,
        iconic,
        narrow,
        top_children: top,
        rect_changed: changed,
    };
    let thread_ctx = unsafe { GetThreadDpiAwarenessContext() }.0 as isize;
    crate::logline!(
        "uia diag window hwnd=0x{:X} class='{}' title='{}' winrect=({},{},{},{}) root_rect=({},{},{},{}) coord_space={} scale=({:.3},{:.3}) dpi={} style=0x{:X} exstyle=0x{:X} visible={} iconic={} rect_changed={} narrow={} thread_ctx=0x{:X}",
        window.0 as usize,
        truncate_log(&class),
        truncate_log(&title),
        wr1.left,
        wr1.top,
        wr1.right - wr1.left,
        wr1.bottom - wr1.top,
        root_rect.left,
        root_rect.top,
        root_rect.right - root_rect.left,
        root_rect.bottom - root_rect.top,
        diag.coord.as_str(),
        sx,
        sy,
        dpi,
        style as usize,
        exstyle as usize,
        visible as i32,
        iconic as i32,
        changed as i32,
        narrow as i32,
        thread_ctx
    );
    if changed {
        crate::logline!(
            "uia diag winrect timeline t0=({},{},{},{}) t1=({},{},{},{})",
            wr0.left,
            wr0.top,
            wr0.right - wr0.left,
            wr0.bottom - wr0.top,
            wr1.left,
            wr1.top,
            wr1.right - wr1.left,
            wr1.bottom - wr1.top
        );
    }
    for (i, c) in diag.top_children.iter().take(16).enumerate() {
        crate::logline!("uia diag top_child[{i}]={c}");
    }
    Some(diag)
}

/// v0.6.15：在当前操作窗口之外，找“标题包含群名”的可见 QQ 顶层窗口。
/// 实测 QQ 窄版/主面板点会话行会**打开另一个顶层窗口**（标题=群名），原窗口保持不变。
fn find_qq_chat_window(group: &str, exclude: HWND) -> Option<HWND> {
    struct Ctx<'a> {
        exclude: HWND,
        group: &'a str,
        out: Option<HWND>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, l: LPARAM) -> windows::core::BOOL {
        let ctx = &mut *(l.0 as *mut Ctx);
        unsafe {
            if hwnd == ctx.exclude {
                return true.into();
            }
            let mut cls = [0u16; 128];
            let n = windows::Win32::UI::WindowsAndMessaging::GetClassNameW(hwnd, &mut cls);
            let cls = String::from_utf16_lossy(&cls[..n.max(0) as usize]);
            if cls != "Chrome_WidgetWin_1" && cls != "TXGuiFoundation" {
                return true.into();
            }
            let mut title = [0u16; 512];
            let tn = windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(hwnd, &mut title);
            let title = String::from_utf16_lossy(&title[..tn.max(0) as usize]);
            if title.trim().is_empty() {
                return true.into();
            }
            if group_title_matches(&title, ctx.group)
                && windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd).as_bool()
            {
                ctx.out = Some(hwnd);
            }
            true.into()
        }
    }
    let mut ctx = Ctx {
        exclude,
        group,
        out: None,
    };
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::EnumWindows(
            Some(cb),
            LPARAM(&mut ctx as *mut _ as isize),
        );
    }
    ctx.out
}

/// D2/D3：点击后光标落点/// 找任意可见的“会话窗口”（标题非 QQ、非空），用于诊断是否打开了错误会话。
fn other_qq_chat_window(group: &str, exclude: HWND) -> Option<HWND> {
    struct Ctx<'a> {
        exclude: HWND,
        group: &'a str,
        out: Option<HWND>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, l: LPARAM) -> windows::core::BOOL {
        let ctx = &mut *(l.0 as *mut Ctx);
        unsafe {
            if hwnd == ctx.exclude {
                return true.into();
            }
            let mut cls = [0u16; 128];
            let n = windows::Win32::UI::WindowsAndMessaging::GetClassNameW(hwnd, &mut cls);
            let cls = String::from_utf16_lossy(&cls[..n.max(0) as usize]);
            if cls != "Chrome_WidgetWin_1" {
                return true.into();
            }
            let mut title = [0u16; 512];
            let tn = windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(hwnd, &mut title);
            let title = String::from_utf16_lossy(&title[..tn.max(0) as usize]);
            let title = title.trim();
            if !title.is_empty()
                && title != "QQ"
                && !group_title_matches(title, ctx.group)
                && windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd).as_bool()
            {
                ctx.out = Some(hwnd);
            }
            true.into()
        }
    }
    let mut ctx = Ctx { exclude, group, out: None };
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::EnumWindows(Some(cb), LPARAM(&mut ctx as *mut _ as i32 as isize));
    }
    ctx.out
}

/// D2/D3：点击后光标落点 + ElementFromPoint 上溯 5 层 + 是否落在目标行。
/// 返回 (hit_chain, 是否有 QQ 自己的 dialog 覆盖层 q-dialog)。
fn log_post_click_cursor(
    session: &UiaSession,
    window: HWND,
    row: &IUIAutomationElement,
) -> (String, bool) {
    let mut cp = POINT::default();
    if unsafe { GetCursorPos(&mut cp) }.is_err() {
        crate::logline!("uia postclick cursor=<unknown>");
        return (String::new(), false);
    }
    let wp = unsafe { WindowFromPoint(cp) };
    let root_of = unsafe { GetAncestor(wp, GA_ROOT) };
    let mut chain = String::new();
    let mut hit_row = false;
    let mut overlay = false;
    if let Some(mut cur) = session.element_from_point(cp) {
        for i in 0..5 {
            let cls = element_class(&cur);
            if cls.contains("recent-contact-item") {
                hit_row = true;
            }
            if cls.contains("q-dialog") || cls.contains("dialog") {
                overlay = true;
            }
            chain.push_str(&format!(
                "{}[{i}]{}|{}; ",
                if i == 0 { "" } else { "" },
                element_control_type_id(&cur),
                truncate_log(&cls)
            ));
            match session.parent(&cur) {
                Some(p) => cur = p,
                None => break,
            }
        }
    }
    let _ = row;
    crate::logline!(
        "uia postclick cursor=({},{}) wfp_class='{}' wfp_root=0x{:X} qq_root_match={} hit_row={} hit_chain=[{chain}]",
        cp.x,
        cp.y,
        truncate_log(&element_class_from_hwnd(wp)),
        root_of.0 as usize,
        (root_of == window) as i32,
        hit_row as i32
    );
    (chain, overlay)
}

fn element_class_from_hwnd(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { windows::Win32::UI::WindowsAndMessaging::GetClassNameW(hwnd, &mut buf) };
    if n <= 0 {
        String::new()
    } else {
        String::from_utf16_lossy(&buf[..n as usize])
    }
}

/// 策略候选点（头像/标题中心/预览中心/行中心），全部限制在 visible 内。
pub fn strategy_points(
    visible: RECT,
    title_rect: RECT,
    preview_rect: RECT,
) -> Vec<(&'static str, POINT)> {
    let cx = visible.left + (visible.right - visible.left) / 2;
    let cy = visible.top + (visible.bottom - visible.top) / 2;
    let mut out: Vec<(&'static str, POINT)> = vec![("center", POINT { x: cx, y: cy })];
    // 头像区（行左侧 20..40px）
    out.push((
        "avatar",
        POINT {
            x: (visible.left + 30).min(visible.right - 1),
            y: cy,
        },
    ));
    if title_rect.right > title_rect.left && rect_contains_point(visible, POINT { x: title_rect.left + (title_rect.right - title_rect.left) / 2, y: title_rect.top + (title_rect.bottom - title_rect.top) / 2 }) {
        out.push((
            "title",
            POINT {
                x: title_rect.left + (title_rect.right - title_rect.left) / 2,
                y: title_rect.top + (title_rect.bottom - title_rect.top) / 2,
            },
        ));
    }
    if preview_rect.right > preview_rect.left && rect_contains_point(visible, POINT { x: preview_rect.left + (preview_rect.right - preview_rect.left) / 2, y: preview_rect.top + (preview_rect.bottom - preview_rect.top) / 2 }) {
        out.push((
            "preview",
            POINT {
                x: preview_rect.left + (preview_rect.right - preview_rect.left) / 2,
                y: preview_rect.top + (preview_rect.bottom - preview_rect.top) / 2,
            },
        ));
    }
    out
}

fn click_point_checked(
    session: &UiaSession,
    window: HWND,
    row_rect: RECT,
    visible: RECT,
    pt: POINT,
) -> Result<(), String> {
    if !foreground_is(window) && !force_foreground(window) {
        return Err("foreground is not target window".to_string());
    }
    if !safe_to_click(true, any_mouse_down(), modifier_down()) {
        return Err("user input active".to_string());
    }
    if !rect_contains_point(row_rect, pt) || !rect_contains_point(visible, pt) {
        return Err("point outside row/window".to_string());
    }
    if root_window_of_point(pt) != window {
        return Err("point covered by another window".to_string());
    }
    let _ = session;
    if !send_mouse_click(pt) {
        return Err("SendInput failed".to_string());
    }
    Ok(())
}

fn attempt_check(
    session: &UiaSession,
    window: HWND,
    group: &str,
    hit: &RowHit,
    attempt: &str,
    point: POINT,
) -> Option<(ClickEvidence, &'static str)> {
    attempt_check_budget(session, window, group, hit, attempt, point, 300)
}

/// v0.7.1：带预算的验证；真双击后 QQ 会隐藏主窗并新建会话窗，需要稍长轮询。
fn attempt_check_budget(
    session: &UiaSession,
    window: HWND,
    group: &str,
    hit: &RowHit,
    attempt: &str,
    point: POINT,
    budget_ms: u64,
) -> Option<(ClickEvidence, &'static str)> {
    let t0 = Instant::now();
    let budget = Duration::from_millis(budget_ms);
    // 轮询最多 600ms；每次 verify 都带 deadline，预算到点立即结束。
    let mut sig = verify_signals(session, window, group, hit, t0 + budget);
    while !sig.opened && t0.elapsed() < budget {
        std::thread::sleep(Duration::from_millis(100));
        let remain = budget.saturating_sub(t0.elapsed());
        sig = verify_signals(
            session,
            window,
            group,
            hit,
            Instant::now() + remain.min(Duration::from_millis(150)),
        );
    }
    let budget_hit = t0.elapsed() >= budget;
    let waited = t0.elapsed().as_millis() as u64;
    // 先打印 attempt（保证诊断在预算内必出），再按剩余预算做 other 窗口扫描。
    crate::logline!(
        "uia attempt={attempt} point=({},{}) opened={} waited_ms={waited} budget_hit={} title_match={} chat={} selected={} by={}",
        point.x,
        point.y,
        sig.opened as i32,
        budget_hit as i32,
        sig.title as i32,
        sig.chat as i32,
        sig.selected as i32,
        sig.by
    );
    if !sig.opened && !budget_hit {
        if let Some(o) = other_qq_chat_window(group, window) {
            crate::logline!(
                "uia attempt={attempt} other_chat=0x{:X} title='{}'",
                o.0 as usize,
                truncate_log(&window_title(o))
            );
        }
    }
    if sig.opened {
        if let Some(chat) = find_qq_chat_window(group, window) {
            let _ = force_foreground(chat);
            crate::logline!(
                "uia attempt={attempt} opened_window=0x{:X} title='{}' foregrounded=1",
                chat.0 as usize,
                truncate_log(&window_title(chat))
            );
        }
        Some((
            ClickEvidence {
                point,
                used_clickable: false,
                candidates: 1,
                verify: match attempt {
                    "double" => "double-click",
                    "double-true" | "double-true-title" => "double-true",
                    "uia-select" => "uia-select",
                    "uia-invoke" => "uia-invoke",
                    "uia-legacy" => "uia-legacy",
                    "ctrl-f-enter" => "ctrl-f-enter",
                    "down-enter" => "down-enter",
                    _ => "single",
                },
            },
            sig.by,
        ))
    } else {
        None
    }
}

/// v0.6.15 多策略尝试（成功即停）：单击 → 双击 → 行内部件 → UIA patterns → 键盘。
fn try_open_strategies(
    session: &UiaSession,
    window: HWND,
    group: &str,
    hit: &RowHit,
    deadline: Instant,
    diag: Option<&WindowDiag>,
) -> Result<(ClickEvidence, &'static str), String> {
    let row_rect = element_rect(&hit.row).ok_or("row rect missing")?;
    let Some(win_r) = window_rect(window) else {
        return Err("window rect missing".to_string());
    };
    let Some(visible) = rect_intersection(row_rect, win_r) else {
        return Err("row outside window".to_string());
    };
    let title_rect = element_rect(&hit.title).unwrap_or_default();
    // 预览 rect：行内非标题/非时间文本（第二条）
    let texts = text_elements(&hit.row, session);
    let preview_rect = texts
        .iter()
        .filter(|e| {
            let n = element_name(e);
            n.trim() != element_name(&hit.title).trim() && !is_time_text_local(&n)
        })
        .filter_map(element_rect)
        .nth(1)
        .or_else(|| texts.iter().filter_map(element_rect).nth(1))
        .unwrap_or_default();
    let mut points = strategy_points(visible, title_rect, preview_rect);
    if let Some(d) = diag {
        if d.coord == CoordSpace::Logical && d.sx > 0.0 && d.sy > 0.0 {
            for (_, pt) in points.iter_mut() {
                *pt = scale_point_ratio(*pt, 1.0 / d.sx, 1.0 / d.sy);
            }
            crate::logline!("uia diag logical->physical converted scale=({:.3},{:.3})", d.sx, d.sy);
        }
    }
    // v0.6.16：jump 总预算 3s（到点立即返回，释放 busy 标记）
    let jump_deadline = Instant::now() + Duration::from_millis(3000);
    let expired = |d: Instant| Instant::now() >= d;
    // v0.7.1：1) 真双击优先（行中心 → 标题中心）；2) 单击中心；3) 行内子元素
    let center_pt = points[0].1;
    let mut doubles: Vec<(&'static str, POINT)> = vec![("double-true", center_pt)];
    if let Some(&(_, tp)) = points.iter().find(|(l, _)| *l == "title") {
        if tp != center_pt {
            doubles.push(("double-true-title", tp));
        }
    }
    for (label, pt) in doubles {
        if expired(deadline) || expired(jump_deadline) {
            break;
        }
        match double_click_checked(window, row_rect, visible, pt) {
            Ok(_sent) => {
                let (_chain, overlay) = log_post_click_cursor(session, window, &hit.row);
                // 真双击后 QQ 可能先隐藏主窗、再异步创建会话窗 → 给 1800ms 轮询
                if let Some(ok) = attempt_check_budget(
                    session, window, group, hit, label, pt, 1800,
                ) {
                    return Ok(ok);
                }
                // v0.7.1：QQ 双击后常先隐藏主窗、数秒后才创建会话窗 → 主窗已隐藏则继续等（有界）
                if !foreground_is(window) || !window_title(window).contains("QQ") {
                    crate::logline!("uia double-true action=main-hidden -> wait chat window");
                    let tw = Instant::now();
                    let mut found = None;
                    while tw.elapsed() < Duration::from_millis(4500) {
                        std::thread::sleep(Duration::from_millis(150));
                        if let Some(chat) = find_qq_chat_window(group, window) {
                            found = Some(chat);
                            break;
                        }
                    }
                    crate::logline!(
                        "uia double-true wait_chat found={} wait_ms={}",
                        found.is_some() as i32,
                        tw.elapsed().as_millis() as u64
                    );
                    if let Some(chat) = found {
                        let _ = force_foreground(chat);
                        crate::logline!(
                            "uia attempt={label} opened_window=0x{:X} title='{}' foregrounded=1",
                            chat.0 as usize,
                            truncate_log(&window_title(chat))
                        );
                        return Ok((
                            ClickEvidence {
                                point: pt,
                                used_clickable: false,
                                candidates: 1,
                                verify: "double-true",
                            },
                            "chat-window",
                        ));
                    }
                }
                // 若出现 QQ 自己的 q-dialog 覆盖层：Esc 后重试一次真双击
                if overlay && foreground_is(window) && !expired(jump_deadline) {
                    crate::logline!("uia overlay q-dialog -> esc+double-retry");
                    press_escape_clear();
                    std::thread::sleep(Duration::from_millis(150));
                    if double_click_checked(window, row_rect, visible, pt).is_ok() {
                        let _ = log_post_click_cursor(session, window, &hit.row);
                        if let Some(ok) = attempt_check_budget(
                            session, window, group, hit, label, pt, 1800,
                        ) {
                            return Ok(ok);
                        }
                    }
                }
            }
            Err(e) => crate::logline!("uia attempt={label} skipped reason='{e}'"),
        }
    }
    // 2) 单击中心（含 q-dialog Esc 重试）；3) 行内子元素
    for (label, pt) in &points {
        if expired(deadline) || expired(jump_deadline) {
            break;
        }
        match click_point_checked(session, window, row_rect, visible, *pt) {
            Ok(()) => {
                let (_chain, overlay) = log_post_click_cursor(session, window, &hit.row);
                if label == &"center" && overlay && foreground_is(window) {
                    crate::logline!("uia overlay q-dialog -> esc+retry");
                    press_escape_clear();
                    std::thread::sleep(Duration::from_millis(150));
                    let _ = click_point_checked(session, window, row_rect, visible, *pt);
                    let _ = log_post_click_cursor(session, window, &hit.row);
                }
                let attempt = if label == &"center" { "single" } else { label };
                if let Some(ok) = attempt_check(session, window, group, hit, attempt, *pt) {
                    return Ok(ok);
                }
            }
            Err(e) => crate::logline!("uia attempt={label} skipped reason='{e}'"),
        }
    }    if expired(jump_deadline) {
        crate::logline!("uia jump budget hit at=mouse elapsed_ms={}", jump_deadline.elapsed().as_millis() as u64);
        return Err("jump budget hit".to_string());
    }
    if expired(jump_deadline) {
        crate::logline!("uia jump budget hit at=uia-patterns elapsed_ms={}", jump_deadline.elapsed().as_millis() as u64);
        return Err("jump budget hit".to_string());
    }
    // 4) UIA patterns
    {
        use windows::Win32::UI::Accessibility::{
            UIA_LegacyIAccessiblePatternId, UIA_SelectionItemPatternId,
        };
        let sel: windows::core::Result<IUIAutomationSelectionItemPattern> =
            unsafe { hit.row.GetCurrentPatternAs(UIA_SelectionItemPatternId) };
        if let Ok(p) = sel {
            let ok = unsafe { p.Select() }.is_ok();
            crate::logline!("uia attempt=uia-select available=1 ok={}", ok as i32);
            if let Some(r) = attempt_check(session, window, group, hit, "uia-select", POINT::default()) {
                return Ok(r);
            }
        } else {
            crate::logline!("uia attempt=uia-select available=0");
        }
        let inv: windows::core::Result<IUIAutomationInvokePattern> =
            unsafe { hit.title.GetCurrentPatternAs(UIA_InvokePatternId) };
        if let Ok(p) = inv {
            let ok = unsafe { p.Invoke() }.is_ok();
            crate::logline!("uia attempt=uia-invoke target=title available=1 ok={}", ok as i32);
            if let Some(r) = attempt_check(session, window, group, hit, "uia-invoke", POINT::default()) {
                return Ok(r);
            }
        } else {
            crate::logline!("uia attempt=uia-invoke target=title available=0");
        }
        let legacy: windows::core::Result<IUIAutomationLegacyIAccessiblePattern> =
            unsafe { hit.row.GetCurrentPatternAs(UIA_LegacyIAccessiblePatternId) };
        if let Ok(p) = legacy {
            let ok = unsafe { p.DoDefaultAction() }.is_ok();
            crate::logline!("uia attempt=uia-legacy target=row available=1 ok={}", ok as i32);
            if let Some(r) = attempt_check(session, window, group, hit, "uia-legacy", POINT::default()) {
                return Ok(r);
            }
        } else {
            crate::logline!("uia attempt=uia-legacy target=row available=0");
        }
    }
    if expired(jump_deadline) {
        crate::logline!("uia jump budget hit at=keyboard elapsed_ms={}", jump_deadline.elapsed().as_millis() as u64);
        return Err("jump budget hit".to_string());
    }
    // 5) 键盘路径
    if foreground_is(window) {
        // Ctrl+F → 输入群名 → Enter
        let ok: bool;
        unsafe {
            let ctrl = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_CONTROL, wScan: 0, dwFlags: KEYBD_EVENT_FLAGS(0), time: 0, dwExtraInfo: 0 } },
            };
            let ctrl_up = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_CONTROL, wScan: 0, dwFlags: KEYEVENTF_KEYUP, time: 0, dwExtraInfo: 0 } },
            };
            let f = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_F, wScan: 0, dwFlags: KEYBD_EVENT_FLAGS(0), time: 0, dwExtraInfo: 0 } },
            };
            let f_up = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: VK_F, wScan: 0, dwFlags: KEYEVENTF_KEYUP, time: 0, dwExtraInfo: 0 } },
            };
            ok = SendInput(&[ctrl, f, f_up, ctrl_up], std::mem::size_of::<INPUT>() as i32) == 4;
        }
        crate::logline!("uia attempt=ctrl-f sent={}", ok as i32);
        if ok {
            std::thread::sleep(Duration::from_millis(200));
            let _ = type_unicode(group);
            std::thread::sleep(Duration::from_millis(400));
            let _ = press_enter();
            if let Some(r) = attempt_check(session, window, group, hit, "ctrl-f-enter", POINT::default()) {
                return Ok(r);
            }
        }
        // v0.6.15 诊断结论：方向键+Enter 会打开“当前高亮行”的会话（实测打开了错误群），不采用。\n        crate::logline!("uia attempt=down-enter skipped reason=opens-wrong-conversation");\n
    } else {
        crate::logline!("uia keyboard attempts skipped reason=not-foreground");
    }
    crate::logline!("uia all-strategies failed elapsed_ms={}", jump_deadline.elapsed().as_millis() as u64);
    Err("all click strategies failed".to_string())
}

fn is_time_text_local(s: &str) -> bool {
    let t = s.trim();
    t == "昨天"
        || t.starts_with("星期")
        || (t.len() == 5 && t.as_bytes()[2] == b':')
        || (t.contains('/') && t.chars().all(|c| c.is_ascii_digit() || c == '/'))
}
/// 打开 QQ 里名为 `group` 的会话（调用者已确保 QQ 主窗在前台）。
pub fn open_qq_conversation(
    window: HWND,
    group: &str,
    deadline: Instant,
) -> Result<OpenEvidence, String> {
    let group = group.trim();
    if group.is_empty() {
        return Err("empty group name".to_string());
    }
    let t_start = Instant::now();
    let session = UiaSession::new()?;
    let _ = force_foreground(window);
    // v0.6.15：如果当前窗口标题已经是目标群名（会话窗口已开着），直接算成功。
    let wt = window_title(window);
    if title_has_group(&wt, group) {
        crate::logline!(
            "uia qq already-open title='{}' group='{}'",
            truncate_log(&wt),
            truncate_log(group)
        );
        return Ok(OpenEvidence {
            row_name: group.to_string(),
            match_kind: "already-open",
            click: ClickEvidence {
                point: POINT::default(),
                used_clickable: false,
                candidates: 0,
                verify: "chat-window",
            },
            window_title: wt,
            verified_by: "chat-window",
            used_search: false,
            page_ms: 0,
            row_ms: 0,
            click_ms: 0,
            verify_ms: 0,
        });
    }
    // v0.6.15 D0/D1：窗口模式 + DPI/坐标体系诊断（只读）
    let diag = diagnose_window(&session, window);

    // ---- 阶段 page：一次快照完成「消息页判断」；仅未在消息页时才动导航并重拍
    let (_root, mut elems) = snapshot(&session, window)?;
    let has_list = elems
        .iter()
        .any(|e| element_class(e).contains("recent-contact-list"));
    if !has_list {
        let tab = elems.iter().find(|e| {
            let cls = element_class(e);
            let n = element_name(e);
            (cls.contains("nav-item") || cls.contains("Button")) && n.trim_start().starts_with("消息")
        });
        if let Some(tab) = tab.cloned() {
            if !element_selected(&tab) {
                let invoked = element_invoke(&tab);
                crate::logline!("uia qq page-invoke ok={}", invoked as i32);
                if !invoked {
                    let _ = click_rect_safe(&session, window, &tab);
                }
                std::thread::sleep(Duration::from_millis(150));
            }
            let (_r2, e2) = snapshot(&session, window)?;
            elems = e2;
        }
    }
    let page_ms = t_start.elapsed().as_millis() as u64;
    crate::logline!(
        "uia qq message-page ready ms={page_ms} window_title='{}'",
        truncate_log(&window_title(window))
    );

    // ---- 阶段 row：同批元素里 exact→substring；仅行不可见/未找到时滚动并重拍（≤3 次）
    let t_row = Instant::now();
    let mut hit = find_row_in(&session, &elems, group)?;
    let mut attempts = 0;
    // v0.7.1：窄版从托盘唤回后列表可能仍在渲染（rows=0），多给几次等待/重拍
    while attempts < 6 {
        let need_scroll = match &hit {
            Some(h) => element_offscreen(&h.title) || element_offscreen(&h.row),
            None => true,
        };
        if !need_scroll {
            break;
        }
        let scrolled = match &hit {
            Some(h) => element_scroll_into_view(&h.title) || element_scroll_into_view(&h.row),
            None => false,
        };
        if !scrolled {
            scroll_list_elems(&session, window, &elems, attempts);
        }
        std::thread::sleep(Duration::from_millis(if hit.is_none() { 200 } else { 120 }));
        let (_r2, e2) = snapshot(&session, window)?;
        elems = e2;
        hit = find_row_in(&session, &elems, group)?;
        attempts += 1;
    }
    let row_ms = t_row.elapsed().as_millis() as u64;
    crate::logline!(
        "uia qq row-lookup group='{}' found={} name='{}' row_ms={row_ms}",
        group,
        hit.is_some() as i32,
        truncate_log(
            hit.as_ref()
                .map(|h| element_name(&h.title))
                .unwrap_or_default()
                .as_str()
        )
    );
    let Some(mut hit) = hit else {
        // 行找不到 → 搜索兜底
        let (click, by, click_ms, verify_ms) = search_and_open(&session, window, group, deadline)?;
        return Ok(OpenEvidence {
            row_name: group.to_string(),
            match_kind: "search",
            click,
            window_title: window_title(window),
            verified_by: by,
            used_search: true,
            page_ms,
            row_ms: t_row.elapsed().as_millis() as u64 + row_ms,
            click_ms,
            verify_ms,
        });
    };
    if hit.selected {
        // 已经打开：不重复点击（避免关掉），按成功处理
        let rect = hit.title_rect;
        return Ok(OpenEvidence {
            row_name: element_name(&hit.title),
            match_kind: hit.match_kind.as_str(),
            click: ClickEvidence {
                point: POINT {
                    x: rect.left + (rect.right - rect.left) / 2,
                    y: rect.top + (rect.bottom - rect.top) / 2,
                },
                used_clickable: false,
                candidates: 0,
                verify: "already-selected",
            },
            window_title: window_title(window),
            verified_by: "already-selected",
            used_search: false,
            page_ms,
            row_ms,
            click_ms: 0,
            verify_ms: 0,
        });
    }
    // v0.6.14：行被窗口边界裁掉一部分（窄窗列表底部）→ 先 ScrollIntoView 再重拍快照。
    if let (Some(wr), Some(rr)) = (window_rect(window), element_rect(&hit.row)) {
        if !rect_inside(rr, wr) {
            crate::logline!(
                "uia qq row-clipped row_rect=({},{},{},{}) window_rect=({},{},{},{}) -> scroll-into-view",
                rr.left,
                rr.top,
                rr.right,
                rr.bottom,
                wr.left,
                wr.top,
                wr.right,
                wr.bottom
            );
            let scrolled = element_scroll_into_view(&hit.title) || element_scroll_into_view(&hit.row);
            std::thread::sleep(Duration::from_millis(150));
            let (_r2, e2) = snapshot(&session, window)?;
            if let Some(h2) = find_row_in(&session, &e2, group)? {
                hit = h2;
            }
            let after = element_rect(&hit.row).unwrap_or_default();
            crate::logline!(
                "uia qq row-clipped scroll={} row_rect_after=({},{},{},{})",
                scrolled as i32,
                after.left,
                after.top,
                after.right,
                after.bottom
            );
        }
    }

    // ---- 阶段 click + verify：v0.6.15 多策略（单击/双击/子元素/UIA patterns/键盘）
    // v0.6.16 诊断：记录点击前行数/主窗 rect，失败后对比（窄版窗口是否响应点击）
    let rows_before = elems
        .iter()
        .filter(|e| element_class(e).contains("recent-contact-item"))
        .count();
    let main_rect_before = window_rect(window);
    let t_click = Instant::now();
    match try_open_strategies(&session, window, group, &hit, deadline, diag.as_ref()) {
        Ok((click, by)) => {
            let click_ms = t_click.elapsed().as_millis() as u64;
            crate::logline!(
                "uia strategies success by={by} click_ms={click_ms} verify_mode={}",
                click.verify
            );
            return Ok(OpenEvidence {
                row_name: element_name(&hit.title),
                match_kind: hit.match_kind.as_str(),
                click,
                window_title: window_title(window),
                verified_by: by,
                used_search: false,
                page_ms,
                row_ms,
                click_ms,
                verify_ms: 0,
            });
        }
        Err(e) => {
            // v0.6.16 诊断：点击后 UIA 差异（行数/选中/主窗 rect/标题），必须打印；
            // 预算已用完时跳过重扫描，避免诊断本身再次卡住。
            let budget_hit = t_click.elapsed() >= Duration::from_millis(3000);
            let (rows_after, selected_any) = if budget_hit {
                (usize::MAX, false)
            } else {
                let scan_deadline = Instant::now() + Duration::from_millis(200);
                let mut rows = 0usize;
                let mut sel = false;
                if let Ok(r) = session.root(window) {
                    if let Ok(es) = session.descendants(&r) {
                        for x in &es {
                            if Instant::now() >= scan_deadline {
                                break;
                            }
                            if element_class(x).contains("recent-contact-item") {
                                rows += 1;
                                if element_selected(x) {
                                    sel = true;
                                }
                            }
                        }
                    }
                }
                (rows, sel)
            };
            let cur_rect = window_rect(window).unwrap_or_default();
            let rows_after_txt = if budget_hit {
                "budget-skip".to_string()
            } else {
                rows_after.to_string()
            };
            crate::logline!(
                "uia after-click main_rect=({},{},{},{}) title='{}' rows_before={} rows_after={} selected_any={} opened_window=none budget_hit={} elapsed_ms={} reason='{e}'",
                cur_rect.left,
                cur_rect.top,
                cur_rect.right - cur_rect.left,
                cur_rect.bottom - cur_rect.top,
                truncate_log(&window_title(window)),
                rows_before,
                rows_after_txt,
                selected_any as i32,
                budget_hit as i32,
                t_click.elapsed().as_millis() as u64
            );
            if let Some(before) = main_rect_before {
                if before != cur_rect {
                    crate::logline!(
                        "uia after-click main_rect_changed before=({},{},{},{}) after=({},{},{},{})",
                        before.left,
                        before.top,
                        before.right - before.left,
                        before.bottom - before.top,
                        cur_rect.left,
                        cur_rect.top,
                        cur_rect.right - cur_rect.left,
                        cur_rect.bottom - cur_rect.top
                    );
                }
            }
            if budget_hit {
                crate::logline!("uia jump budget hit -> abort (release busy)");
                return Err("jump budget hit".to_string());
            }
            crate::logline!("uia all-strategies failed reason='{e}' -> search-fallback");
        }
    }
    let click_ms = t_click.elapsed().as_millis() as u64;
    // 搜索兜底也受总预算约束（最多再用 800ms）
    let search_deadline = deadline.min(Instant::now() + Duration::from_millis(800));
    let (click2, by2, c2, v2) = search_and_open(&session, window, group, search_deadline)?;
    Ok(OpenEvidence {
        row_name: group.to_string(),
        match_kind: "search",
        click: click2,
        window_title: window_title(window),
        verified_by: by2,
        used_search: true,
        page_ms,
        row_ms,
        click_ms: click_ms + c2,
        verify_ms: v2,
    })
}
fn truncate_log(s: &str) -> String {
    if s.chars().count() <= 80 {
        s.to_string()
    } else {
        s.chars().take(80).collect::<String>() + "…"
    }
}

// ------------------------------------------------------------------ 单测

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_points_stay_inside_rect() {
        for rect in [
            RECT {
                left: 10,
                top: 20,
                right: 110,
                bottom: 80,
            },
            RECT {
                left: 0,
                top: 0,
                right: 1,
                bottom: 1,
            },
            RECT {
                left: -5,
                top: -2,
                right: -4,
                bottom: -1,
            },
        ] {
            let pts = row_click_points(rect);
            assert_eq!(pts.len(), K_ROW_CLICK_POINTS);
            assert!(pts.iter().all(|p| rect_contains_point(rect, *p)));
            let row_pts = row_container_click_points(rect);
            assert_eq!(row_pts.len(), 5);
            assert!(row_pts.iter().all(|p| rect_contains_point(rect, *p)));
        }
    }

    #[test]
    fn row_container_points_order_and_rect() {
        let rect = RECT {
            left: 52,
            top: 149,
            right: 340,
            bottom: 214,
        };
        let pts = row_container_click_points(rect);
        assert_eq!(pts.len(), 5);
        // 第 1 个 = 行中心（50%,50%）
        assert_eq!(pts[0].x, 52 + 288 * 50 / 100);
        assert_eq!(pts[0].y, 149 + 65 * 50 / 100);
        // 第 2/3 个 = 35%/65% 横向
        assert_eq!(pts[1].x, 52 + 288 * 35 / 100);
        assert_eq!(pts[2].x, 52 + 288 * 65 / 100);
        assert!(pts.iter().all(|p| rect_contains_point(rect, *p)));
    }

    #[test]
    fn rect_contains_point_boundaries() {
        let rect = RECT {
            left: 10,
            top: 20,
            right: 110,
            bottom: 80,
        };
        assert!(rect_contains_point(rect, POINT { x: 10, y: 20 }));
        assert!(rect_contains_point(rect, POINT { x: 109, y: 79 }));
        assert!(!rect_contains_point(rect, POINT { x: 110, y: 79 }));
        assert!(!rect_contains_point(rect, POINT { x: 109, y: 80 }));
        assert!(!rect_contains_point(rect, POINT { x: 9, y: 20 }));
        let neg = RECT {
            left: -5,
            top: -2,
            right: -4,
            bottom: -1,
        };
        assert!(rect_contains_point(neg, POINT { x: -5, y: -2 }));
        assert!(!rect_contains_point(neg, POINT { x: -4, y: -2 }));
    }

    #[test]
    fn verify_mode_requires_rect() {
        assert_eq!(verify_mode(true, true), Some(VerifyMode::Uia));
        assert_eq!(verify_mode(false, true), Some(VerifyMode::Rect));
        assert_eq!(verify_mode(true, false), None, "rect 不命中一律不点");
        assert_eq!(verify_mode(false, false), None);
        assert_eq!(VerifyMode::Uia.as_str(), "uia");
        assert_eq!(VerifyMode::Rect.as_str(), "rect");
    }

    #[test]
    fn opened_requires_two_signals() {
        assert!(opened_by_signals(true, true, false).0);
        assert!(opened_by_signals(true, false, true).0);
        assert!(opened_by_signals(false, true, true).0);
        assert!(opened_by_signals(true, true, true).0);
        assert!(!opened_by_signals(true, false, false).0, "单信号不算打开");
        assert!(!opened_by_signals(false, true, false).0);
        assert!(!opened_by_signals(false, false, false).0);
    }

    #[test]
    fn name_match_prefers_exact_and_detects_ambiguity() {
        let names = vec!["单机足球1群".to_string(), "单机足球2群".to_string()];
        assert_eq!(match_names(&names, "单机足球1群"), NameMatch::Exact);
        assert_eq!(match_names(&names, "足球"), NameMatch::Ambiguous);
        assert_eq!(match_names(&names, "不存在的群"), NameMatch::None);
        let one = vec![
            "Deepseek聊天群（设定剧情等之类）".to_string(),
            "QQ".to_string(),
        ];
        assert_eq!(match_names(&one, "Deepseek"), NameMatch::UniqueSubstring);
        assert_eq!(match_names(&one, "  "), NameMatch::None);
    }

    #[test]
    fn parse_row_title_skips_time_and_unread_noise() {
        let texts = vec![
            "99+".to_string(),
            "22:04".to_string(),
            "单机足球1群".to_string(),
            "[图片]".to_string(),
        ];
        assert_eq!(parse_row_title(&texts).as_deref(), Some("单机足球1群"));
        let texts = vec!["12/02".to_string(), "群名".to_string()];
        assert_eq!(parse_row_title(&texts).as_deref(), Some("群名"));
        assert_eq!(parse_row_title(&[]), None);
    }

    #[test]
    fn title_and_click_safety() {
        assert!(title_has_group("单机足球1群 - QQ", "单机足球1群"));
        assert!(!title_has_group("QQ", "单机足球1群"));
        assert!(safe_to_click(true, false, false));
        assert!(!safe_to_click(false, false, false), "目标不在前台不点");
        assert!(!safe_to_click(true, true, false), "鼠标按下不点");
        assert!(!safe_to_click(true, false, true), "修饰键按下不点");
    }

    #[test]
    fn truncated_group_title_matches() {
        assert!(group_title_matches("耳机音响hifi…", "耳机音响hifi交流群"));
        assert!(group_title_matches("耳机音响hifi交流群", "耳机音响hifi交流群"));
        assert!(group_title_matches("耳机音响hifi", "耳机音响hifi交流群"));
        assert!(!group_title_matches("QQ", "耳机音响hifi交流群"));
        assert!(!group_title_matches("", "群"));
    }

    #[test]
    fn double_click_gap_plan_and_ok() {
        // 默认 500ms → 62ms；小阈值(240/200) → 40ms
        assert_eq!(double_click_gap_ms(500), 62);
        assert_eq!(double_click_gap_ms(240), 40);
        assert_eq!(double_click_gap_ms(200), 40);
        assert_eq!(double_click_gap_ms(1000), 80);
        assert!(double_click_gap_ok(50, 500));
        assert!(double_click_gap_ok(40, 240));
        assert!(!double_click_gap_ok(300, 500));
        assert!(!double_click_gap_ok(10, 500));
    }

    #[test]
    fn coord_space_inference() {
        let win = RECT { left: 0, top: 0, right: 600, bottom: 1200 };
        let same = RECT { left: 0, top: 0, right: 600, bottom: 1200 };
        assert_eq!(infer_coord_space(same, win).0, CoordSpace::Physical);
        // UIA 逻辑坐标 = 窗口的 2/3（scale 0.666）
        let logical = RECT { left: 0, top: 0, right: 400, bottom: 800 };
        let (cs, sx, sy) = infer_coord_space(logical, win);
        assert_eq!(cs, CoordSpace::Logical);
        assert!((sx - 400.0 / 600.0).abs() < 0.01);
        assert!((sy - 800.0 / 1200.0).abs() < 0.01);
        // 部分相等 → mixed
        let mixed = RECT { left: 0, top: 0, right: 600, bottom: 800 };
        assert_eq!(infer_coord_space(mixed, win).0, CoordSpace::Mixed);
        let scaled = scale_point_ratio(POINT { x: 100, y: 200 }, 1.5, 1.5);
        assert_eq!((scaled.x, scaled.y), (150, 300));
    }

    #[test]
    fn strategy_points_inside_visible_rect() {
        let visible = RECT { left: 78, top: 1100, right: 594, bottom: 1197 };
        let title = RECT { left: 174, top: 1118, right: 390, bottom: 1145 };
        let preview = RECT { left: 174, top: 1152, right: 560, bottom: 1179 };
        let pts = strategy_points(visible, title, preview);
        let labels: Vec<&str> = pts.iter().map(|(l, _)| *l).collect();
        assert_eq!(labels, vec!["center", "avatar", "title", "preview"]);
        assert!(pts.iter().all(|(_, p)| rect_contains_point(visible, *p)));
    }

    #[test]
    fn rect_clip_and_intersection() {
        let row = RECT { left: 52, top: -837, right: 344, bottom: -772 };
        let win = RECT { left: 0, top: -1440, right: 344, bottom: 0 };
        let inter = rect_intersection(row, win).expect("should intersect");
        assert_eq!((inter.left, inter.top, inter.right, inter.bottom), (52, -837, 344, -772));
        assert!(rect_inside(inter, win));
        assert!(!rect_inside(row, RECT { left: 0, top: -1440, right: 344, bottom: -800 }), "部分裁掉不算 fully inside");
        // 完全不相交 → None
        let off = RECT { left: -500, top: -100, right: -100, bottom: 100 };
        assert!(rect_intersection(off, win).is_none());
    }

    #[test]
    fn search_wait_and_click_decision() {
        assert_eq!(search_wait_decision(true, 0), SearchStep::Enter);
        assert_eq!(search_wait_decision(false, 100), SearchStep::Wait);
        assert_eq!(search_wait_decision(false, 799), SearchStep::Wait);
        assert_eq!(search_wait_decision(false, 800), SearchStep::Fail);
        assert!(!can_click_search_result(true, true), "已打开不再点");
        assert!(!can_click_search_result(false, false), "结果不在屏内不点");
        assert!(can_click_search_result(false, true));
    }

    #[test]
    fn tray_icon_choice_requires_unique_id() {
        assert_eq!(tray_icon_choice(&[3]).unwrap(), 3);
        assert!(tray_icon_choice(&[]).is_err());
        assert!(tray_icon_choice(&[2, 3]).is_err());
    }

    #[test]
    fn content_blank_detection() {
        let blank = ContentReport {
            descendants: 12,
            has_list: false,
            has_message_nav: false,
            has_search: false,
            has_chat: false,
        };
        assert!(blank.looks_blank(), "元素极少 → 空白");
        let skeleton = ContentReport {
            descendants: 120,
            has_list: false,
            has_message_nav: false,
            has_search: false,
            has_chat: false,
        };
        assert!(skeleton.looks_blank(), "没有列表/导航/搜索 → 骨架");
        let ok = ContentReport {
            descendants: 285,
            has_list: true,
            has_message_nav: true,
            has_search: true,
            has_chat: false,
        };
        assert!(!ok.looks_blank());
    }
}
