//! 剪贴板历史 + 文件暂存（v0.16.0，「剪贴板与文件」新功能批次的最后一项）。
//!
//! 数据层（纯数据 + 本地 JSON 持久化；Win32 剪贴板读写与 UI 在 main.rs）：
//! - [`ClipKind::Text`]：复制的文本（CF_UNICODETEXT）；
//! - [`ClipKind::Files`]：在资源管理器复制的文件/文件夹（CF_HDROP）；
//! - [`ClipKind::Dropped`]：拖进岛里的文件/文件夹（文件暂存架；同样保存完整路径）。
//!
//! 设计：
//! - 持久化 `%APPDATA%\MLand\clipboard.json`（回退链复用 `config::app_dirs()`）；坏 JSON / 写盘失败只记日志、不 panic；
//! - 上限 [`K_MAX_ENTRIES`] = 30 条（最旧的淘汰）；文本最多 [`K_MAX_TEXT_CHARS`] 字符（超出截断并加 `…`），
//!   单条文件最多 [`K_MAX_FILES`] 个路径；
//! - 去重：同 kind + 同内容（文本逐字符相等 / 路径列表相同）→ 旧条目删除，新记录置顶（最新时间）；
//! - 隐私：敏感格式过滤（`ExcludeClipboardContentFromMonitorProcessing` / `CanIncludeInClipboardHistory=0`）
//!   在 main.rs 的 Win32 读取层完成；本模块只存已经通过过滤的文本/路径。日志不打印剪贴板正文。

use std::path::PathBuf;

/// 最多保留的条目数（文本 + 文件 + 拖入合计）。
pub const K_MAX_ENTRIES: usize = 30;
/// 单条文本最多保存的字符数（超出截断；char 边界安全）。
pub const K_MAX_TEXT_CHARS: usize = 4000;
/// 单条文件记录最多保存的路径数。
pub const K_MAX_FILES: usize = 20;

const K_FILE_NAME: &str = "clipboard.json";

/// 条目种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipKind {
    /// 复制的文本。
    Text,
    /// 资源管理器复制的文件 / 文件夹（CF_HDROP）。
    Files,
    /// 拖进岛里的文件 / 文件夹（文件暂存）。
    Dropped,
}

impl ClipKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ClipKind::Text => "text",
            ClipKind::Files => "files",
            ClipKind::Dropped => "drop",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "text" => Some(ClipKind::Text),
            "files" => Some(ClipKind::Files),
            "drop" => Some(ClipKind::Dropped),
            _ => None,
        }
    }
}

/// 一条剪贴板 / 文件记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipEntry {
    pub id: u64,
    pub kind: ClipKind,
    /// 文本（仅 Text；其余为空）。
    pub text: String,
    /// 文件路径列表（仅 Files / Dropped；Text 为空）。
    pub paths: Vec<String>,
    /// 记录时间（unix ms；显示相对时间 + 排序）。
    pub created_ms: u64,
}

impl ClipEntry {
    /// 作为「同内容」去重的键（不含 id / 时间）。
    fn content_key(&self) -> (ClipKind, String) {
        match self.kind {
            ClipKind::Text => (self.kind, self.text.clone()),
            ClipKind::Files | ClipKind::Dropped => (self.kind, self.paths.join("\u{1f}")),
        }
    }
}

/// 剪贴板 / 文件历史（内存 + 磁盘持久化）。
#[derive(Debug, Clone, Default)]
pub struct ClipboardStore {
    entries: Vec<ClipEntry>,
    next_id: u64,
}

impl ClipboardStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// 全部条目（新→旧）。
    pub fn entries(&self) -> &[ClipEntry] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 记一条文本（trim 后为空 → None；超长截断）。同内容旧条目删除并置顶（新 id）。
    /// 只改内存；调用方负责 `save()`。
    pub fn add_text(&mut self, text: &str, now_ms: u64) -> Option<u64> {
        let text = text.trim();
        if text.is_empty() {
            return None;
        }
        let stored = truncate_chars(text, K_MAX_TEXT_CHARS);
        let entry = ClipEntry {
            id: 0,
            kind: ClipKind::Text,
            text: stored,
            paths: Vec::new(),
            created_ms: now_ms,
        };
        self.push_dedup(entry)
    }

    /// 记一条文件列表（只接受 [`ClipKind::Files`] / [`ClipKind::Dropped`]；空列表 → None；最多 K_MAX_FILES 个）。
    /// 同 kind + 同路径列表的旧条目删除并置顶（新 id）。
    pub fn add_files(&mut self, paths: &[String], kind: ClipKind, now_ms: u64) -> Option<u64> {
        if kind == ClipKind::Text {
            return None;
        }
        let mut cleaned: Vec<String> = Vec::new();
        for p in paths {
            let p = p.trim();
            if p.is_empty() {
                continue;
            }
            if !cleaned.iter().any(|q| q == p) {
                cleaned.push(p.to_string());
            }
            if cleaned.len() >= K_MAX_FILES {
                break;
            }
        }
        if cleaned.is_empty() {
            return None;
        }
        let entry = ClipEntry {
            id: 0,
            kind,
            text: String::new(),
            paths: cleaned,
            created_ms: now_ms,
        };
        self.push_dedup(entry)
    }

    fn push_dedup(&mut self, mut entry: ClipEntry) -> Option<u64> {
        let key = entry.content_key();
        self.entries.retain(|e| e.content_key() != key);
        let max_seen = self.entries.iter().map(|e| e.id).max().unwrap_or(0);
        let id = max_seen.max(self.next_id.saturating_sub(1)).saturating_add(1);
        self.next_id = id.saturating_add(1);
        entry.id = id;
        self.entries.insert(0, entry);
        if self.entries.len() > K_MAX_ENTRIES {
            self.entries.truncate(K_MAX_ENTRIES);
        }
        Some(id)
    }

    /// 按 id 删除；不存在 → false。
    pub fn remove(&mut self, id: u64) -> bool {
        let before = self.entries.len();
        self.entries.retain(|e| e.id != id);
        self.entries.len() != before
    }

    /// 清空全部历史；返回清掉的条数（只清历史记录，不动系统剪贴板）。
    pub fn clear(&mut self) -> usize {
        let n = self.entries.len();
        self.entries.clear();
        n
    }

    /// 按 id 取条目（main.rs 行点击用）。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn get(&self, id: u64) -> Option<&ClipEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// 从磁盘加载（回退链第一个可读文件；不存在 = 空表；坏 JSON = 记日志后空表）。
    pub fn load() -> ClipboardStore {
        load_from(&paths())
    }

    /// 落盘（回退链依次尝试；失败只记日志，返回 false，不崩）。
    pub fn save(&self) -> bool {
        match save_to(&paths(), &self.entries) {
            Some(path) => {
                crate::logline!(
                    "clipboard saved n={} path={}",
                    self.entries.len(),
                    path.display()
                );
                true
            }
            None => {
                crate::logline!(
                    "clipboard save failed n={} (全部回退目录不可写)",
                    self.entries.len()
                );
                false
            }
        }
    }
}

/// 持久化文件候选路径（与 settings/todo/position 同一回退链）。
fn paths() -> Vec<PathBuf> {
    crate::config::app_dirs()
        .into_iter()
        .map(|dir| dir.join(K_FILE_NAME))
        .collect()
}

fn load_from(paths: &[PathBuf]) -> ClipboardStore {
    for path in paths {
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        return match parse(&text) {
            Some(entries) => {
                let store = from_entries(entries);
                crate::logline!(
                    "clipboard loaded n={} path={}",
                    store.entries.len(),
                    path.display()
                );
                store
            }
            None => {
                crate::logline!(
                    "clipboard invalid (bad json) path={} -> empty store",
                    path.display()
                );
                ClipboardStore::new()
            }
        };
    }
    crate::logline!("clipboard missing (no clipboard.json in fallback dirs) -> empty store");
    ClipboardStore::new()
}

fn save_to(paths: &[PathBuf], entries: &[ClipEntry]) -> Option<PathBuf> {
    let text = render(entries);
    let mut last_err: Option<std::io::Error> = None;
    for path in paths {
        let attempt = (|| -> std::io::Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(path, &text)
        })();
        match attempt {
            Ok(()) => return Some(path.clone()),
            Err(e) => last_err = Some(e),
        }
    }
    if let Some(e) = last_err {
        crate::logline!("clipboard save io error: {e}");
    }
    None
}

fn from_entries(mut entries: Vec<ClipEntry>) -> ClipboardStore {
    entries.truncate(K_MAX_ENTRIES);
    let next_id = entries
        .iter()
        .map(|e| e.id)
        .max()
        .unwrap_or(0)
        .saturating_add(1)
        .max(1);
    ClipboardStore { entries, next_id }
}

/// 截断到最多 `max` 个字符（按 char 边界；超出加省略号）。
fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

// ---------------------------------------------------------------- JSON 手写读写（无 crate）

fn render(entries: &[ClipEntry]) -> String {
    let mut out = String::from("[\n");
    for (i, e) in entries.iter().enumerate() {
        out.push_str("  {\"id\": ");
        out.push_str(&e.id.to_string());
        out.push_str(", \"kind\": \"");
        out.push_str(e.kind.as_str());
        out.push_str("\", \"created_ms\": ");
        out.push_str(&e.created_ms.to_string());
        match e.kind {
            ClipKind::Text => {
                out.push_str(", \"text\": \"");
                out.push_str(&escape(&e.text));
                out.push('"');
            }
            ClipKind::Files | ClipKind::Dropped => {
                out.push_str(", \"paths\": [");
                for (j, p) in e.paths.iter().enumerate() {
                    if j > 0 {
                        out.push_str(", ");
                    }
                    out.push('"');
                    out.push_str(&escape(p));
                    out.push('"');
                }
                out.push(']');
            }
        }
        out.push('}');
        if i + 1 < entries.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("]\n");
    out
}

/// 解析 JSON 数组；格式不对/缺必需字段 → None（调用方记日志后当空表）。
fn parse(text: &str) -> Option<Vec<ClipEntry>> {
    use crate::lyrics::{parse_json_text, Json};
    let json = parse_json_text(text).ok()?;
    let Json::Arr(items) = json else {
        return None;
    };
    let mut out: Vec<ClipEntry> = Vec::new();
    for it in &items {
        let id = it.get("id").and_then(Json::as_f64).unwrap_or(0.0);
        if !(id >= 0.0) {
            return None;
        }
        let kind = ClipKind::parse(it.get("kind").and_then(Json::as_str)?)?;
        let created_ms = it.get("created_ms").and_then(Json::as_f64).unwrap_or(0.0);
        let created_ms = if created_ms >= 0.0 { created_ms as u64 } else { 0 };
        let entry = match kind {
            ClipKind::Text => {
                let text = it.get("text").and_then(Json::as_str)?.trim().to_string();
                if text.is_empty() {
                    return None;
                }
                ClipEntry {
                    id: id as u64,
                    kind,
                    text: truncate_chars(&text, K_MAX_TEXT_CHARS),
                    paths: Vec::new(),
                    created_ms,
                }
            }
            ClipKind::Files | ClipKind::Dropped => {
                let Some(Json::Arr(paths)) = it.get("paths") else {
                    return None;
                };
                let mut clean: Vec<String> = Vec::new();
                for p in paths {
                    let Some(s) = p.as_str() else { continue };
                    let s = s.trim();
                    if s.is_empty() || clean.iter().any(|q| q == s) {
                        continue;
                    }
                    clean.push(s.to_string());
                    if clean.len() >= K_MAX_FILES {
                        break;
                    }
                }
                if clean.is_empty() {
                    return None;
                }
                ClipEntry { id: id as u64, kind, text: String::new(), paths: clean, created_ms }
            }
        };
        out.push(entry);
        if out.len() >= K_MAX_ENTRIES {
            break;
        }
    }
    Some(out)
}

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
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

#[cfg(test)]
mod tests {
    use super::*;

    fn files(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn add_text_trims_truncates_and_dedupes_to_top() {
        let mut s = ClipboardStore::new();
        assert_eq!(s.add_text("   ", 1), None);
        let a = s.add_text("  hello  ", 100).unwrap();
        let b = s.add_text("world", 200).unwrap();
        assert_ne!(a, b);
        // 同内容 → 旧条目删除并置顶（新 id、新时间）。
        let a2 = s.add_text("hello", 300).unwrap();
        assert_eq!(s.len(), 2);
        assert_eq!(s.entries()[0].id, a2);
        assert_eq!(s.entries()[0].text, "hello");
        assert_eq!(s.entries()[0].created_ms, 300);
        assert_eq!(s.entries()[1].id, b);
        // 超长按 char 截断（中文不切坏）。
        let long = "字".repeat(K_MAX_TEXT_CHARS + 50);
        s.add_text(&long, 400).unwrap();
        let top = &s.entries()[0];
        assert_eq!(top.text.chars().count(), K_MAX_TEXT_CHARS);
        assert!(top.text.ends_with('…'));
    }

    #[test]
    fn add_files_cleans_dedupes_and_caps_paths() {
        let mut s = ClipboardStore::new();
        assert_eq!(s.add_files(&[], ClipKind::Files, 1), None);
        assert_eq!(s.add_files(&files(&["a"]), ClipKind::Text, 1), None);
        assert_eq!(s.add_files(&files(&["  ", ""]), ClipKind::Dropped, 1), None);
        let id = s.add_files(&files(&["C:\\a.txt", "C:\\a.txt", " C:\\b.txt "]), ClipKind::Files, 10).unwrap();
        let e = s.get(id).unwrap();
        assert_eq!(e.paths, files(&["C:\\a.txt", "C:\\b.txt"]));
        assert_eq!(e.kind, ClipKind::Files);
        // 同列表去重（Files 与 Dropped 是不同 kind → 各留一条）。
        let _ = s.add_files(&files(&["C:\\a.txt", "C:\\b.txt"]), ClipKind::Dropped, 20).unwrap();
        assert_eq!(s.len(), 2);
        let again = s.add_files(&files(&["C:\\a.txt", "C:\\b.txt"]), ClipKind::Files, 30).unwrap();
        assert_eq!(s.len(), 2);
        assert_eq!(s.entries()[0].id, again);
        assert_eq!(s.entries()[0].kind, ClipKind::Files);
        assert_eq!(s.entries()[0].created_ms, 30);
        // 路径数上限。
        let many: Vec<String> = (0..K_MAX_FILES + 5).map(|i| format!("C:\\f{i}.txt")).collect();
        let id2 = s.add_files(&many, ClipKind::Dropped, 40).unwrap();
        assert_eq!(s.get(id2).unwrap().paths.len(), K_MAX_FILES);
    }

    #[test]
    fn cap_evicts_oldest_and_remove_clear() {
        let mut s = ClipboardStore::new();
        for i in 0..K_MAX_ENTRIES + 5 {
            s.add_text(&format!("item-{i}"), i as u64).unwrap();
        }
        assert_eq!(s.len(), K_MAX_ENTRIES);
        assert_eq!(s.entries()[0].text, format!("item-{}", K_MAX_ENTRIES + 4));
        assert!(s.entries().iter().all(|e| e.text != "item-0"));
        let id = s.entries()[3].id;
        assert!(s.remove(id));
        assert!(!s.remove(id));
        let before_clear = s.len();
        assert_eq!(s.clear(), before_clear);
        assert!(s.is_empty());
    }

    #[test]
    fn render_parse_roundtrip_text_and_files() {
        let mut s = ClipboardStore::new();
        s.add_text("line1\n\"quoted\" \\ 中文 \u{1}", 111).unwrap();
        s.add_files(&files(&["C:\\音乐\\a.mp3", "D:\\b c.txt"]), ClipKind::Files, 222).unwrap();
        s.add_files(&files(&["\\\\server\\share\\x"]), ClipKind::Dropped, 333).unwrap();
        let text = render(s.entries());
        let back = from_entries(parse(&text).expect("parse"));
        assert_eq!(back.entries(), s.entries());
    }

    #[test]
    fn parse_rejects_bad_json_and_skips_unknown_kinds() {
        assert!(parse("not json").is_none());
        assert!(parse("{}").is_none());
        assert!(parse("[{\"id\":1,\"kind\":\"nope\"}]").is_none());
        assert!(parse("[{\"id\":1,\"kind\":\"text\",\"text\":\"\"}]").is_none());
        assert!(parse("[{\"id\":1,\"kind\":\"files\"}]").is_none());
        // 合法条目中的空路径被剔除；未知 kind 整表拒绝（保守）。
        let ok = parse("[{\"id\":1,\"kind\":\"files\",\"paths\":[\"\",\"C:\\\\x\"]}]").unwrap();
        assert_eq!(ok[0].paths, files(&["C:\\x"]));
        // 上限。
        let many = format!(
            "[{}]",
            (0..K_MAX_ENTRIES + 3)
                .map(|i| format!("{{\"id\":{i},\"kind\":\"text\",\"text\":\"t{i}\"}}"))
                .collect::<Vec<_>>()
                .join(",")
        );
        assert_eq!(parse(&many).unwrap().len(), K_MAX_ENTRIES);
    }

    #[test]
    fn load_save_roundtrip_uses_first_writable_path() {
        let dir = std::env::temp_dir().join(format!("mland-clip-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("clipboard.json");
        let mut s = ClipboardStore::new();
        s.add_text("持久化测试", 1).unwrap();
        s.add_files(&files(&["C:\\a"]), ClipKind::Dropped, 2).unwrap();
        assert!(save_to(&[p.clone()], s.entries()).is_some());
        let back = load_from(&[p.clone()]);
        assert_eq!(back.entries(), s.entries());
        // 坏 JSON → 空表（不 panic）。
        std::fs::write(&p, "{broken").unwrap();
        let bad = load_from(&[p.clone()]);
        assert!(bad.is_empty());
        // 缺文件 → 空表。
        let missing = dir.join("missing.json");
        assert!(load_from(&[missing]).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn store_get_missing_returns_none() {
        let s = ClipboardStore::new();
        assert!(s.get(12345).is_none());
        assert!(s.is_empty());
    }
}
