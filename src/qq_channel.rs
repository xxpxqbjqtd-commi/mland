// v0.7.2：QQ 改由 Windows 通知驱动（channels.rs 不再调用本模块）；代码保留供回退，全模块允许 dead_code。
#![allow(dead_code)]

//! v0.6.13 QQ 独立消息通道：UIA 读 QQ 会话列表快照 → diff → `ChannelMessage`。
//!
//! - 只读：不点、不唤醒 QQ；QQ 隐藏到托盘时也先直接对隐藏窗口做 UIA 快照（Chromium 的 UIA 树
//!   在隐藏时通常仍可读），读不到就 `skip reason=hidden-unreadable`，绝不托盘唤回。
//! - 一次 `ElementFromHandle` + 一次 descendants；行 = class 含 `recent-contact-item` 的 Group，
//!   文本按「中心点落在行 rect 内」归属（避免逐行 parent 遍历）。
//! - diff：新行 / 未读增加 / preview 变化（且未读未增加）→ 新消息；首次只建基线不推送。

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::Accessibility::UIA_TextControlTypeId;

use crate::uia_click::{
    element_class, element_control_type_id, element_name, element_rect, UiaSession,
};

/// 首次/恢复基线后，同一条消息的二次提醒最小间隔。
pub const K_CHANNEL_REPEAT_MS: u64 = 10_000;
/// 每次闪动/轮询最多推送条数。
pub const K_QQ_MAX_PER_FLASH: usize = 2;
/// body 截断长度（字符）。
pub const K_CHANNEL_BODY_MAX: usize = 120;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RowInfo {
    pub title: String,
    pub preview: String,
    pub time: String,
    pub unread: Option<u32>,
    pub row_key: String,
    /// v0.7.2：会话行带“消息免打扰”标记（QQ UIA：q-svg-icon no-disturb-icon / name=免打扰）。
    pub muted: bool,
}

#[derive(Clone, Debug, Default)]
pub struct QqSnapshot {
    pub rows: Vec<RowInfo>,
    pub readable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeReason {
    New,
    UnreadUp,
    PreviewChanged,
}

impl ChangeReason {
    pub fn as_str(self) -> &'static str {
        match self {
            ChangeReason::New => "new",
            ChangeReason::UnreadUp => "unread-up",
            ChangeReason::PreviewChanged => "preview",
        }
    }
}

#[derive(Clone, Debug)]
pub struct RowChange {
    pub row: RowInfo,
    pub reason: ChangeReason,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelMessage {
    pub app: &'static str,
    pub title: String,
    pub body: String,
    pub row_key: String,
    pub aumid: String,
}

/// 时间文本判定：`HH:MM` / `昨天` / `星期X` / `MM/DD` / `YYYY/MM/DD`。
pub fn is_time_text(s: &str) -> bool {
    let s = s.trim();
    if s.is_empty() {
        return false;
    }
    if s == "昨天" || s.starts_with("星期") || s.starts_with("周") {
        return true;
    }
    let b = s.as_bytes();
    if b.len() == 5 && b[2] == b':' && b[..2].iter().all(u8::is_ascii_digit) && b[3..].iter().all(u8::is_ascii_digit) {
        return true;
    }
    if s.contains('/') && s.chars().all(|c| c.is_ascii_digit() || c == '/') {
        return true;
    }
    false
}

/// 未读徽标判定：`99+` / `N条未读` / 右侧纯数字。
pub fn parse_unread_text(s: &str) -> Option<u32> {
    let t = s.trim();
    if let Some(num) = t.strip_suffix('+') {
        if num.chars().all(|c| c.is_ascii_digit()) {
            return num.parse::<u32>().ok().map(|n| n.max(99));
        }
    }
    if let Some(num) = t.strip_suffix("条未读") {
        return num.trim().parse::<u32>().ok();
    }
    None
}

/// 解析一行文本（按视觉顺序）→ `RowInfo`。纯函数，单测覆盖。
pub fn parse_row_texts(texts: &[(String, i32 /*x 中心*/)], row_right: i32) -> Option<RowInfo> {
    let mut title: Option<String> = None;
    let mut time = String::new();
    let mut preview_parts: Vec<String> = Vec::new();
    let mut unread: Option<u32> = None;
    for (text, x) in texts {
        let t = text.trim();
        if t.is_empty() {
            continue;
        }
        if unread.is_none() {
            if let Some(n) = parse_unread_text(t) {
                unread = Some(n);
                continue;
            }
            // 右侧纯数字（未读角标）
            if *x > row_right.saturating_sub(80)
                && t.len() <= 3
                && t.chars().all(|c| c.is_ascii_digit())
            {
                unread = t.parse::<u32>().ok();
                continue;
            }
        }
        if time.is_empty() && is_time_text(t) {
            time = t.to_string();
            continue;
        }
        if title.is_none() {
            title = Some(t.to_string());
        } else {
            preview_parts.push(t.to_string());
        }
    }
    let title = title?;
    let preview = preview_parts.join(" ");
    Some(RowInfo {
        row_key: title.clone(),
        title,
        preview: truncate_chars(&preview, K_CHANNEL_BODY_MAX),
        time,
        unread,
        muted: false,
    })
}

/// v0.7.2：QQ 行内“消息免打扰”标记（保守：明确文本或 no-disturb-icon 类）。
pub fn is_mute_marker(class: &str, name: &str) -> bool {
    let c = class.to_ascii_lowercase();
    let n = name.trim();
    let name_hit = matches!(
        n,
        "免打扰" | "消息免打扰" | "静音" | "Muted" | "Do Not Disturb"
    );
    // 保守：优先 class 明确特征；仅名字命中时也要求是图标类元素（避免把正文“免打扰”误判成静音行）
    c.contains("no-disturb-icon")
        || c.contains("mute-icon")
        || c.contains("quiet-icon")
        || (name_hit && (c.is_empty() || c.contains("icon") || c.contains("svg")))
}

/// 静音跳过日志限频（同标题 60s 一次，避免闪动刷屏）。
fn log_muted_skip(title: &str) {
    use std::sync::{Mutex, OnceLock};
    static LAST: OnceLock<Mutex<Option<(String, std::time::Instant)>>> = OnceLock::new();
    let slot = LAST.get_or_init(|| Mutex::new(None));
    let mut guard = slot.lock().unwrap_or_else(|p| p.into_inner());
    let now = std::time::Instant::now();
    let due = match guard.as_ref() {
        Some((t, at)) => t != title || at.elapsed() >= std::time::Duration::from_secs(60),
        None => true,
    };
    if due {
        *guard = Some((title.to_string(), now));
        crate::logline!(
            "qq channel skip muted title='{}' reason=row-muted",
            truncate_chars(title, 40)
        );
    }
}

pub fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        s.chars().take(max).collect::<String>()
    }
}

/// 快照 diff：新行 / 未读增加 / preview 变化（未读未增加时）。
pub fn diff_rows(prev: &[RowInfo], cur: &[RowInfo]) -> Vec<RowChange> {
    let mut out: Vec<RowChange> = Vec::new();
    for row in cur {
        match prev.iter().find(|p| p.row_key == row.row_key) {
            None => out.push(RowChange {
                row: row.clone(),
                reason: ChangeReason::New,
            }),
            Some(old) => {
                let unread_up = match (old.unread, row.unread) {
                    (None, Some(n)) if n > 0 => true,
                    (Some(a), Some(b)) => b > a,
                    _ => false,
                };
                if unread_up {
                    out.push(RowChange {
                        row: row.clone(),
                        reason: ChangeReason::UnreadUp,
                    });
                } else if old.preview != row.preview && !row.preview.is_empty() {
                    out.push(RowChange {
                        row: row.clone(),
                        reason: ChangeReason::PreviewChanged,
                    });
                }
            }
        }
    }
    // 未读降序，保持列表顶部优先。
    out.sort_by_key(|c| std::cmp::Reverse(c.row.unread.unwrap_or(0)));
    out
}

/// 匹配 QQ 主窗（exe=QQ.exe、class 为 Chromium 顶层窗）；隐藏/离屏也算（只读快照用）。
/// 枚举 QQ 所有候选顶层主窗（隐藏/离屏也算；只读快照用）。
/// 不在此处决定“哪个可读”——交给 `poll_ex` 逐个尝试 UIA 快照（v0.6.18）。
pub fn qq_candidate_hwnds() -> Vec<HWND> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindow, GetWindowRect, GetWindowThreadProcessId, GW_OWNER,
    };
    struct Ctx {
        out: Vec<HWND>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, l: LPARAM) -> windows::core::BOOL {
        let ctx = &mut *(l.0 as *mut Ctx);
        unsafe {
            let mut class = [0u16; 256];
            let n = GetClassNameW(hwnd, &mut class);
            let class = String::from_utf16_lossy(&class[..n.max(0) as usize]);
            let is_qq_class = class == "Chrome_WidgetWin_1" || class == "TXGuiFoundation";
            let has_owner = !GetWindow(hwnd, GW_OWNER).unwrap_or_default().0.is_null();
            if is_qq_class && !has_owner {
                let mut pid = 0u32;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if pid != 0 {
                    if let Ok(proc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                        let mut buf = [0u16; 512];
                        let mut len = buf.len() as u32;
                        let ok = QueryFullProcessImageNameW(
                            proc,
                            PROCESS_NAME_WIN32,
                            windows::core::PWSTR(buf.as_mut_ptr()),
                            &mut len,
                        );
                        let _ = CloseHandle(proc);
                        if ok.is_ok() {
                            let path = String::from_utf16_lossy(&buf[..len as usize]);
                            let name = path.rsplit(['\\', '/']).next().unwrap_or("");
                            if name.eq_ignore_ascii_case("QQ.exe") {
                                let mut r = windows::Win32::Foundation::RECT::default();
                                let _ = GetWindowRect(hwnd, &mut r);
                                let area = (r.right - r.left).max(0) as i64
                                    * (r.bottom - r.top).max(0) as i64;
                                // 跳过托盘小窗/占位窗
                                if area >= 100_000 && !ctx.out.contains(&hwnd) {
                                    ctx.out.push(hwnd);
                                }
                            }
                        }
                    }
                }
            }
        }
        true.into()
    }
    let mut ctx = Ctx { out: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut _ as isize));
    }
    ctx.out
}

/// 兼容入口：取面积最大的候选窗（仅在没有可读窗时兜底）。
#[allow(dead_code)]
pub fn find_qq_main_hwnd() -> Option<HWND> {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    qq_candidate_hwnds().into_iter().max_by_key(|h| {
        let mut r = windows::Win32::Foundation::RECT::default();
        unsafe {
            let _ = GetWindowRect(*h, &mut r);
        }
        ((r.right - r.left).max(0) as i64) * ((r.bottom - r.top).max(0) as i64)
    })
}
/// 读一次 QQ 会话列表快照（只读；不唤醒、不点击）。
pub fn read_snapshot(hwnd: HWND) -> Result<QqSnapshot, String> {
    let session = UiaSession::new()?;
    let root = session.root(hwnd)?;
    let elems = session.descendants(&root)?;
    if elems.len() < 40 {
        return Ok(QqSnapshot {
            rows: Vec::new(),
            readable: false,
        });
    }
    read_snapshot_from(&session, &elems)
}

fn read_snapshot_from(
    session: &UiaSession,
    elems: &[windows::Win32::UI::Accessibility::IUIAutomationElement],
) -> Result<QqSnapshot, String> {
    let want_text = UIA_TextControlTypeId.0;
    // 行 rect + 文本（按行归属）。
    struct RowAcc {
        rect: windows::Win32::Foundation::RECT,
        texts: Vec<(String, i32, i32)>, // name, x_center, top
        muted: bool,
    }
    let mut rows: Vec<RowAcc> = Vec::new();
    let mut texts: Vec<(String, i32, i32)> = Vec::new();
    for e in elems {
        let class = element_class(e);
        let name = element_name(e);
        if class.contains("recent-contact-item") {
            if let Some(rect) = element_rect(e) {
                rows.push(RowAcc {
                    rect,
                    texts: Vec::new(),
                    muted: false,
                });
            }
        } else if element_control_type_id(e) == want_text && !name.trim().is_empty() {
            if let Some(rect) = element_rect(e) {
                texts.push((
                    name,
                    rect.left + (rect.right - rect.left) / 2,
                    rect.top,
                ));
            }
        }
    }
    if rows.is_empty() {
        return Ok(QqSnapshot {
            rows: Vec::new(),
            readable: true,
        });
    }
    for (name, cx, top) in texts {
        // 找包含该文本中心的最高 overlap 行
        let mut best: Option<(usize, i64)> = None;
        for (i, row) in rows.iter().enumerate() {
            let r = row.rect;
            if cx >= r.left && cx < r.right && top >= r.top && top < r.bottom {
                let overlap = (r.bottom - top).max(0) as i64;
                if best.is_none() || overlap > best.unwrap().1 {
                    best = Some((i, overlap));
                }
            }
        }
        if let Some((i, _)) = best {
            rows[i].texts.push((name, cx, top));
        }
    }
    // v0.7.2：静音标记（q-svg-icon q-icon no-disturb-icon / name=免打扰）归属到包含其中心的会话行。
    for e in elems {
        let class = element_class(e);
        let name = element_name(e);
        if class.contains("recent-contact-item") || !is_mute_marker(&class, &name) {
            continue;
        }
        if let Some(rect) = element_rect(e) {
            let cx = rect.left + (rect.right - rect.left) / 2;
            let cy = rect.top + (rect.bottom - rect.top) / 2;
            for row in rows.iter_mut() {
                let r = row.rect;
                if cx >= r.left && cx < r.right && cy >= r.top && cy < r.bottom {
                    row.muted = true;
                    break;
                }
            }
        }
    }
    let mut out: Vec<RowInfo> = Vec::new();
    for mut row in rows {
        if row.texts.is_empty() {
            continue;
        }
        row.texts.sort_by_key(|(_, _, top)| *top);
        let simple: Vec<(String, i32)> = row
            .texts
            .into_iter()
            .map(|(name, cx, _)| (name, cx))
            .collect();
        let muted = row.muted;
        if let Some(mut info) = parse_row_texts(&simple, row.rect.right) {
            info.muted = muted;
            // 去重（同 title 只保留第一条：QQ 可能出现重复行/引用文本）
            if !out.iter().any(|r| r.row_key == info.row_key) {
                out.push(info);
            }
        }
    }
    let _ = session;
    Ok(QqSnapshot {
        rows: out,
        readable: true,
    })
}

/// 通道状态机：基线 → 闪动/轮询快照 → diff。
pub struct QqChannel {
    baseline: Option<Vec<RowInfo>>,
    last_emit: Option<Instant>,
}

impl QqChannel {
    pub fn new() -> Self {
        Self {
            baseline: None,
            last_emit: None,
        }
    }

    pub fn reset_baseline(&mut self) {
        self.baseline = None;
    }

    /// 读一次并 diff；返回需要上岛的消息（≤ `K_QQ_MAX_PER_FLASH`）。
    /// 首次调用只建基线，返回空。
    /// v0.6.18：返回可读性/是否找到应用，供通道层决定是否发“通用提示”。
    pub fn poll_ex(&mut self) -> QqPollOutcome {
        let t0 = Instant::now();
        let candidates = qq_candidate_hwnds();
        if candidates.is_empty() {
            return QqPollOutcome {
                messages: Vec::new(),
                readable: true,
                found: false,
                ms: t0.elapsed().as_millis() as u64,
            };
        }
        let mut last_err = String::new();
        let candidate_count = candidates.len();
        for hwnd in &candidates {
            let hwnd = *hwnd;
            let snap = match read_snapshot(hwnd) {
                Ok(s) => s,
                Err(e) => {
                    last_err = e;
                    continue;
                }
            };
            if !snap.readable || snap.rows.is_empty() {
                continue;
            }
            let rows = snap.rows;
            let Some(prev) = self.baseline.as_ref() else {
                let muted_n = rows.iter().filter(|r| r.muted).count();
                crate::logline!(
                    "qq channel baseline rows={} muted={} hwnd=0x{:X}",
                    rows.len(),
                    muted_n,
                    hwnd.0 as usize
                );
                for r in rows.iter().filter(|r| r.muted).take(10) {
                    crate::logline!(
                        "qq channel muted-row title='{}'",
                        truncate_chars(&r.title, 40)
                    );
                }
                self.baseline = Some(rows);
                return QqPollOutcome {
                    messages: Vec::new(),
                    readable: true,
                    found: true,
                    ms: t0.elapsed().as_millis() as u64,
                };
            };
            let changes = diff_rows(prev, &rows);
            self.baseline = Some(rows);
            if changes.is_empty() {
                return QqPollOutcome {
                    messages: Vec::new(),
                    readable: true,
                    found: true,
                    ms: t0.elapsed().as_millis() as u64,
                };
            }
            // 同一条消息 10s 内不重复推
            if let Some(last) = self.last_emit {
                if last.elapsed() < Duration::from_millis(K_CHANNEL_REPEAT_MS) {
                    crate::logline!(
                        "qq channel dedupe repeat skip changes={} since_last_ms={}",
                        changes.len(),
                        last.elapsed().as_millis()
                    );
                    return QqPollOutcome {
                        messages: Vec::new(),
                        readable: true,
                        found: true,
                        ms: t0.elapsed().as_millis() as u64,
                    };
                }
            }
            self.last_emit = Some(Instant::now());
            let msgs: Vec<ChannelMessage> = changes
                .into_iter()
                .filter(|c| {
                    if c.row.muted {
                        log_muted_skip(&c.row.title);
                        false
                    } else {
                        true
                    }
                })
                .take(K_QQ_MAX_PER_FLASH)
                .map(|c| {
                    crate::logline!(
                        "qq channel change title='{}' reason={} unread={:?} preview='{}'",
                        c.row.title,
                        c.reason.as_str(),
                        c.row.unread,
                        truncate_chars(&c.row.preview, 40)
                    );
                    ChannelMessage {
                        app: "QQ",
                        title: c.row.title,
                        body: truncate_chars(&c.row.preview, K_CHANNEL_BODY_MAX),
                        row_key: c.row.row_key,
                        aumid: "QQ".to_string(),
                    }
                })
                .collect();
            return QqPollOutcome {
                messages: msgs,
                readable: true,
                found: true,
                ms: t0.elapsed().as_millis() as u64,
            };
        }
        crate::logline!(
            "qq channel skip reason=uia-unreadable candidates={} last_err='{}'",
            candidate_count,
            truncate_chars(&last_err, 60)
        );
        QqPollOutcome {
            messages: Vec::new(),
            readable: false,
            found: true,
            ms: t0.elapsed().as_millis() as u64,
        }
    }
}

/// v0.6.18：QQ 通道一次轮询结果（含可读性，供通用降级判断）。
pub struct QqPollOutcome {
    pub messages: Vec<ChannelMessage>,
    pub readable: bool,
    pub found: bool,
    pub ms: u64,
}
impl Default for QqChannel {
    fn default() -> Self {
        Self::new()
    }
}

// ------------------------------------------------------------------ 单测

#[cfg(test)]
mod tests {
    use super::*;

    fn row(title: &str, preview: &str, unread: Option<u32>) -> RowInfo {
        RowInfo {
            title: title.to_string(),
            preview: preview.to_string(),
            time: "12:00".to_string(),
            unread,
            row_key: title.to_string(),
            muted: false,
        }
    }

    #[test]
    fn mute_marker_is_conservative() {
        assert!(is_mute_marker("q-svg-icon q-icon no-disturb-icon", "免打扰"));
        assert!(is_mute_marker("q-svg-icon q-icon no-disturb-icon", ""));
        assert!(is_mute_marker("q-icon", "消息免打扰"));
        assert!(is_mute_marker("q-svg-icon", "Muted"));
        // 保守：普通文本/图标不误判
        assert!(!is_mute_marker("q-icon", ""));
        assert!(!is_mute_marker("q-badge q-badge__red", "99+"));
        assert!(!is_mute_marker("Recent", "免打扰交流群"));
        // 正文文本恰好“免打扰”不应误判（非图标类）
        assert!(!is_mute_marker("item__content Text", "免打扰"));
        assert!(!is_mute_marker("q-icon bell", "通知"));
    }

    #[test]
    fn muted_row_diff_is_skipped() {
        let before = vec![row("免打扰群", "旧消息", Some(1))];
        let mut after = vec![row("免打扰群", "新消息", Some(2))];
        after[0].muted = true;
        let changes = diff_rows(&before, &after);
        assert!(!changes.is_empty());
        // 过滤逻辑与 poll 一致：muted 行不产出
        let emitted: Vec<_> = changes
            .into_iter()
            .filter(|c| !c.row.muted)
            .collect();
        assert!(emitted.is_empty());
        // 非 muted 行正常产出
        let after2 = vec![row("正常群", "新消息", Some(2))];
        let changes2 = diff_rows(&before, &after2);
        assert!(changes2.iter().any(|c| c.row.title == "正常群" && !c.row.muted));
    }

    #[test]
    fn parse_row_texts_orders_title_time_preview_unread() {
        let texts = vec![
            ("99+".to_string(), 330),
            ("12:34".to_string(), 300),
            ("单机足球1群".to_string(), 100),
            ("张三：今晚开黑".to_string(), 120),
        ];
        let info = parse_row_texts(&texts, 340).unwrap();
        assert_eq!(info.title, "单机足球1群");
        assert_eq!(info.time, "12:34");
        assert_eq!(info.preview, "张三：今晚开黑");
        assert_eq!(info.unread, Some(99));
        assert_eq!(info.row_key, "单机足球1群");
    }

    #[test]
    fn parse_row_texts_number_badge_only_when_right_side() {
        let texts = vec![
            ("原神萌新交流群".to_string(), 100),
            ("2".to_string(), 330),
            ("新消息".to_string(), 120),
        ];
        let info = parse_row_texts(&texts, 340).unwrap();
        assert_eq!(info.unread, Some(2));
        let texts2 = vec![
            ("原神萌新交流群".to_string(), 100),
            ("2".to_string(), 120),
        ];
        // 左侧纯数字不应当未读（可能是预览里的数字）
        let info2 = parse_row_texts(&texts2, 340).unwrap();
        assert_eq!(info2.unread, None);
    }

    #[test]
    fn unread_parse_variants() {
        assert_eq!(parse_unread_text("99+"), Some(99));
        assert_eq!(parse_unread_text("3条未读"), Some(3));
        assert_eq!(parse_unread_text("12:34"), None);
        assert_eq!(parse_unread_text("hello"), None);
    }

    #[test]
    fn diff_new_unread_and_preview() {
        let prev = vec![
            row("A", "old", None),
            row("B", "b", Some(2)),
            row("C", "c", Some(1)),
        ];
        let cur = vec![
            row("A", "new", None),
            row("B", "b2", Some(5)),
            row("C", "c", Some(1)),
            row("D", "d", None),
        ];
        let changes = diff_rows(&prev, &cur);
        assert_eq!(changes.len(), 3);
        assert_eq!(changes[0].reason, ChangeReason::UnreadUp); // 未读 5 排最前
        assert!(changes.iter().any(|c| c.reason == ChangeReason::New && c.row.title == "D"));
        assert!(changes.iter().any(|c| c.reason == ChangeReason::PreviewChanged && c.row.title == "A"));
        // C 无变化不推
        assert!(!changes.iter().any(|c| c.row.title == "C"));
    }

    #[test]
    fn diff_does_not_push_on_empty_preview_only() {
        let prev = vec![row("A", "old", Some(1))];
        let cur = vec![row("A", "", Some(1))];
        assert!(diff_rows(&prev, &cur).is_empty());
    }

    #[test]
    fn body_truncation() {
        let long: String = "群".repeat(200);
        assert_eq!(truncate_chars(&long, K_CHANNEL_BODY_MAX).chars().count(), 120);
        assert_eq!(truncate_chars("短", 120), "短");
    }

    #[test]
    fn time_texts() {
        assert!(is_time_text("23:59"));
        assert!(is_time_text("昨天"));
        assert!(is_time_text("星期五"));
        assert!(is_time_text("12/02"));
        assert!(!is_time_text("单机足球1群"));
    }
}
