//! 待办列表（v0.5）：本地 JSON 持久化 + 增删改查（纯数据层，UI 在 main.rs / text.rs）。
//!
//! 设计要点（任务书）：持久化 `%APPDATA%\MLand\todo.json`（回退链复用 `config::app_dirs()`），
//! 不引入数据库/额外 crate；单文件手写 JSON（简单数组），文件损坏/写盘失败只记日志、绝不 panic。
//! 条目上限 [`K_MAX_ITEMS`] = 50；文本 trim 后为空拒绝。
//!
//! 数据流：`load()` 启动读一次 → main 持有 [`TodoList`] → 每次 `add/toggle/remove` 后 main 调
//! [`TodoList::save`] 落盘（增删改只改内存，IO 失败只影响持久化、不影响界面）。

use std::path::PathBuf;

/// 条目上限（含已完成）。
pub const K_MAX_ITEMS: usize = 50;

/// 文件名（放在 `config::app_dirs()` 的每个目录下）。
const K_FILE_NAME: &str = "todo.json";

/// 一条待办。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TodoItem {
    pub id: u64,
    pub text: String,
    pub done: bool,
    /// 创建时间（unix ms），仅用于排序/显示。
    pub created_ms: u64,
}

/// 待办列表（内存 + 磁盘持久化）。
#[derive(Debug, Clone)]
pub struct TodoList {
    items: Vec<TodoItem>,
    /// 下一个可用 id（单调递增；load 时取 max(id)+1）。
    next_id: u64,
}

impl Default for TodoList {
    fn default() -> Self {
        TodoList { items: Vec::new(), next_id: 1 }
    }
}

impl TodoList {
    pub fn new() -> Self {
        Self::default()
    }

    /// 全部条目（新加的在最前）。
    pub fn items(&self) -> &[TodoItem] {
        &self.items
    }

    /// 是否为空（当前 UI 用 `items().len()`；保留给后续调用方/单测）。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// 新增一条（trim 后空文本 / 已达上限 → `None`）。成功返回新 id。
    ///
    /// 只改内存；调用方负责 `save()`。
    pub fn add(&mut self, text: &str) -> Option<u64> {
        let text = text.trim();
        if text.is_empty() || self.items.len() >= K_MAX_ITEMS {
            return None;
        }
        // id 单调递增且不与已有条目冲突（防御手动构造/旧文件）。
        let max_seen = self.items.iter().map(|it| it.id).max().unwrap_or(0);
        let id = max_seen.max(self.next_id.saturating_sub(1)).saturating_add(1);
        self.next_id = id.saturating_add(1);
        self.items.insert(
            0,
            TodoItem { id, text: text.to_string(), done: false, created_ms: now_ms() },
        );
        Some(id)
    }

    /// 切换完成态；id 不存在返回 false。
    pub fn toggle(&mut self, id: u64) -> bool {
        match self.items.iter_mut().find(|it| it.id == id) {
            Some(it) => {
                it.done = !it.done;
                true
            }
            None => false,
        }
    }

    /// 删除；id 不存在返回 false。
    pub fn remove(&mut self, id: u64) -> bool {
        let before = self.items.len();
        self.items.retain(|it| it.id != id);
        self.items.len() != before
    }

    /// 从磁盘加载（回退链第一个可读文件；不存在 = 空表；坏 JSON = 记日志后空表）。
    pub fn load() -> TodoList {
        load_from(&paths())
    }

    /// 落盘（回退链依次尝试；失败只记日志，返回 false，不崩）。
    pub fn save(&self) -> bool {
        match save_to(&paths(), &self.items) {
            Some(path) => {
                crate::logline!("todo saved n={} path={}", self.items.len(), path.display());
                true
            }
            None => {
                crate::logline!("todo save failed n={} (全部回退目录不可写)", self.items.len());
                false
            }
        }
    }
}

/// 持久化文件候选路径（与 settings/position 同一回退链）。
fn paths() -> Vec<PathBuf> {
    crate::config::app_dirs().into_iter().map(|dir| dir.join(K_FILE_NAME)).collect()
}

fn load_from(paths: &[PathBuf]) -> TodoList {
    for path in paths {
        let Ok(text) = std::fs::read_to_string(path) else { continue };
        return match parse(&text) {
            Some(items) => {
                let list = from_items(items);
                crate::logline!(
                    "todo loaded n={} path={}",
                    list.items.len(),
                    path.display()
                );
                list
            }
            None => {
                crate::logline!("todo invalid (bad json) path={} -> empty list", path.display());
                TodoList::new()
            }
        };
    }
    crate::logline!("todo missing (no todo.json in fallback dirs) -> empty list");
    TodoList::new()
}

fn save_to(paths: &[PathBuf], items: &[TodoItem]) -> Option<PathBuf> {
    let text = render(items);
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
        crate::logline!("todo save io error: {e}");
    }
    None
}

fn from_items(mut items: Vec<TodoItem>) -> TodoList {
    items.truncate(K_MAX_ITEMS);
    let next_id = items.iter().map(|it| it.id).max().unwrap_or(0).saturating_add(1).max(1);
    TodoList { items, next_id }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------- JSON 手写读写（无 crate）

/// 序列化成简单 JSON 数组（每行一条，便于人工查看/验收）。
fn render(items: &[TodoItem]) -> String {
    let mut out = String::from("[\n");
    for (i, it) in items.iter().enumerate() {
        out.push_str("  {\"id\": ");
        out.push_str(&it.id.to_string());
        out.push_str(", \"text\": \"");
        out.push_str(&escape(&it.text));
        out.push_str("\", \"done\": ");
        out.push_str(if it.done { "true" } else { "false" });
        out.push_str(", \"created_ms\": ");
        out.push_str(&it.created_ms.to_string());
        out.push('}');
        if i + 1 < items.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("]\n");
    out
}

/// 解析 JSON 数组；格式不对/缺必需字段返回 `None`（调用方记日志后当空表）。
fn parse(text: &str) -> Option<Vec<TodoItem>> {
    let bytes = text.as_bytes();
    let mut items: Vec<TodoItem> = Vec::new();
    let mut i = 0usize;
    let mut saw_array = false;
    while i < bytes.len() {
        match bytes[i] {
            b'[' if !saw_array => {
                saw_array = true;
                i += 1;
            }
            b'[' | b']' | b',' | b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b'{' => {
                let end = find_object_end(bytes, i)?;
                let obj = &text[i..=end];
                let id = json_uint(obj, "id")?;
                let text_value = json_string(obj, "text")?;
                let done = json_bool(obj, "done").unwrap_or(false);
                let created_ms = json_uint(obj, "created_ms").unwrap_or(0);
                items.push(TodoItem { id, text: text_value, done, created_ms });
                if items.len() >= K_MAX_ITEMS {
                    break;
                }
                i = end + 1;
            }
            _ => return None,
        }
    }
    if !saw_array {
        return None;
    }
    Some(items)
}

/// 从 `start`（必须是 `{`）找配对的 `}`（跳过字符串字面量与转义）。
fn find_object_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_str = false;
    let mut esc = false;
    for (offset, &b) in bytes.iter().enumerate().skip(start) {
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' => depth += 1,
            b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(offset);
                }
            }
            _ => {}
        }
    }
    None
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

fn unescape(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next()? {
            '"' => out.push('"'),
            '\\' => out.push('\\'),
            '/' => out.push('/'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'b' => out.push('\u{0008}'),
            'f' => out.push('\u{000c}'),
            'u' => {
                let hex: String = (0..4).filter_map(|_| chars.next()).collect();
                if hex.len() != 4 {
                    return None;
                }
                let v = u32::from_str_radix(&hex, 16).ok()?;
                out.push(char::from_u32(v)?);
            }
            _ => return None,
        }
    }
    Some(out)
}

fn json_uint(text: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{key}\"");
    let idx = text.find(&needle)? + needle.len();
    let rest = text[idx..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
    rest[..end].parse::<u64>().ok()
}

fn json_bool(text: &str, key: &str) -> Option<bool> {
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

fn json_string(text: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let idx = text.find(&needle)? + needle.len();
    let rest = text[idx..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    // 找收尾引号（跳过转义）。
    let bytes = rest.as_bytes();
    let mut esc = false;
    for (i, &b) in bytes.iter().enumerate() {
        if esc {
            esc = false;
        } else if b == b'\\' {
            esc = true;
        } else if b == b'"' {
            return unescape(&rest[..i]);
        }
    }
    None
}

// ---------------------------------------------------------------- 单测

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let mut dir = std::env::temp_dir();
        dir.push(format!("mland-todo-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        dir
    }

    #[test]
    fn add_rejects_empty_and_whitespace() {
        let mut list = TodoList::new();
        assert_eq!(list.add(""), None);
        assert_eq!(list.add("   "), None);
        assert_eq!(list.add("\t\n"), None);
        assert!(list.is_empty(), "空文本不能进列表");
        let id = list.add("  买牛奶  ").expect("合法文本");
        assert_eq!(list.items().len(), 1);
        assert_eq!(list.items()[0].text, "买牛奶", "存储前 trim");
        assert_eq!(list.items()[0].id, id);
        assert!(!list.items()[0].done);
        assert!(list.items()[0].created_ms > 0);
    }

    #[test]
    fn add_limit_is_50() {
        let mut list = TodoList::new();
        for i in 0..K_MAX_ITEMS {
            let id = list.add(&format!("item {i}")).expect("未到上限");
            assert_eq!(id, i as u64 + 1, "id 从 1 单调递增");
        }
        assert_eq!(list.items().len(), K_MAX_ITEMS);
        assert_eq!(list.add("第 51 条"), None, "上限 50 条");
        assert_eq!(list.items().len(), K_MAX_ITEMS);
        // 删一条后又能加。
        let last = list.items()[0].id;
        assert!(list.remove(last));
        assert!(list.add("补位").is_some());
        assert_eq!(list.items().len(), K_MAX_ITEMS);
    }

    #[test]
    fn toggle_and_remove() {
        let mut list = TodoList::new();
        let a = list.add("A").unwrap();
        let b = list.add("B").unwrap();
        assert_eq!(list.items().len(), 2);
        // 新增插最前：B 在前。
        assert_eq!(list.items()[0].id, b);
        assert!(list.toggle(a));
        assert!(list.items().iter().find(|it| it.id == a).unwrap().done);
        assert!(list.toggle(a), "再次 toggle 取消完成");
        assert!(!list.items().iter().find(|it| it.id == a).unwrap().done);
        assert!(!list.toggle(9999), "不存在的 id");
        assert!(list.remove(b));
        assert!(!list.remove(b), "重复删除返回 false");
        assert_eq!(list.items().len(), 1);
        assert_eq!(list.items()[0].id, a);
    }

    #[test]
    fn removed_ids_are_not_reused() {
        let mut list = TodoList::new();
        let a = list.add("A").unwrap();
        assert!(list.remove(a));
        let b = list.add("B").unwrap();
        assert!(b > a, "id 不复用（b={b} a={a}）");
    }

    #[test]
    fn render_parse_roundtrip_with_special_chars() {
        let mut list = TodoList::new();
        list.add("普通中文：买牛奶");
        list.add("引号\" 反斜杠\\ 换行\n 制表\t 回车\r");
        list.add("emoji 🥛 和 <>&/{}");
        let text = render(list.items());
        let back = parse(&text).expect("往返必须能解析");
        assert_eq!(back, list.items(), "往返序列化必须逐字段一致");
        // 渲染后的格式是简单数组（验收可读）。
        assert!(text.starts_with("[\n"));
        assert!(text.contains("\"done\": false"));
        assert!(text.contains("\"created_ms\":"));
    }

    #[test]
    fn parse_empty_array_and_whitespace_ok() {
        assert_eq!(parse("[]"), Some(Vec::new()));
        assert_eq!(parse("[\n\n]  \n"), Some(Vec::new()));
    }

    #[test]
    fn parse_bad_json_returns_none() {
        for bad in [
            "",
            "not json",
            "{\"id\": 1, \"text\": \"x\"}",        // 不是数组
            "[{\"id\": 1}]",                      // 缺 text
            "[{\"text\": \"x\"}]",                // 缺 id
            "[{\"id\": 1, \"text\": \"x\"",       // 未闭合对象
            "[[1,2]]",                            // 嵌套数组
            "[{\"id\": \"one\", \"text\": \"x\"}]", // id 非数字
        ] {
            assert_eq!(parse(bad), None, "坏 JSON 必须返回 None: {bad:?}");
        }
    }

    #[test]
    fn parse_tolerates_missing_optional_fields_and_unknown_keys() {
        let text = r#"[{"id": 7, "text": "旧格式", "extra": {"a": 1}}]"#;
        let items = parse(text).expect("缺 done/created_ms 可回退默认");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, 7);
        assert!(!items[0].done, "缺 done → false");
        assert_eq!(items[0].created_ms, 0);
    }

    #[test]
    fn parse_ignores_braces_and_quotes_inside_text() {
        let text = r#"[{"id": 3, "text": "含 {} 和 \"引号\" 的文本", "done": true, "created_ms": 99}]"#;
        let items = parse(text).expect("字符串里的花括号/引号不能干扰对象切分");
        assert_eq!(items[0].text, "含 {} 和 \"引号\" 的文本");
        assert!(items[0].done);
        assert_eq!(items[0].created_ms, 99);
    }

    #[test]
    fn load_from_missing_and_corrupt_paths() {
        let dir = temp_dir("load-bad");
        // 不存在的文件 → 空表，不 panic。
        let missing = dir.join("nope").join("todo.json");
        assert!(load_from(&[missing]).is_empty());
        // 坏 JSON → 空表，不 panic。
        let bad = dir.join("todo.json");
        std::fs::write(&bad, "{ this is not a todo list").unwrap();
        assert!(load_from(&[bad.clone()]).is_empty());
        // 空数组 → 空表。
        std::fs::write(&bad, "[]\n").unwrap();
        assert!(load_from(&[bad]).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_to_then_load_roundtrip() {
        let dir = temp_dir("save-load");
        let path = dir.join("MLand").join("todo.json");
        let mut list = TodoList::new();
        list.add("第一条");
        let id = list.add("第二条").unwrap();
        list.toggle(id);
        assert_eq!(save_to(std::slice::from_ref(&path), list.items()).as_deref(), Some(path.as_path()));
        assert!(path.exists(), "save_to 必须建目录并写文件");
        let loaded = load_from(std::slice::from_ref(&path));
        assert_eq!(loaded.items(), list.items(), "落盘再读回必须一致");
        assert_eq!(loaded.next_id, list.next_id, "next_id 不能回退导致 id 复用");
        // 再 add：id 不冲突（max+1）。
        let mut loaded = loaded;
        let new_id = loaded.add("第三条").unwrap();
        assert!(new_id > id);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn from_items_truncates_and_fixes_next_id() {
        let items: Vec<TodoItem> = (0..80)
            .map(|i| TodoItem { id: i + 100, text: format!("t{i}"), done: false, created_ms: 0 })
            .collect();
        let list = from_items(items);
        assert_eq!(list.items().len(), K_MAX_ITEMS, "超过 50 条截断");
        // 截断保留前 50 条（id 100..=149）→ next_id = 150。
        assert_eq!(list.next_id, 150, "next_id = 保留条目的 max(id)+1");
        // 满 50 条时 add 被拒（上限）；删一条后新 id = 150，不与保留条目冲突。
        let mut list = list;
        assert_eq!(list.add("满员被拒"), None);
        let first = list.items()[0].id;
        assert!(list.remove(first));
        let id = list.add("新条目").unwrap();
        assert_eq!(id, 150, "新 id 不能与截断后保留的 id 冲突");
    }
}
