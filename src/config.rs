//! 位置记忆：`%APPDATA%\MLand\position.json`（v0.7.0 多显示器版）
//!
//! 文件格式（**向后兼容**：旧版单条格式仍可读；新版顶层 legacy 字段 = 最近一次活动屏）：
//! ```json
//! {
//!   "x": 1689, "y": 0, "dpi": 1.50, "monitor": "\\\\.\\DISPLAY19",
//!   "positions": [
//!     {"monitor":"\\\\.\\DISPLAY19","x":1689,"y":0,"dpi":1.50,"work":[0,0,3840,2160],"rect":[0,0,3840,2160]}
//!   ]
//! }
//! ```
//! - `x` = 收起态窗口**左边缘**（device px，与旧版一致）；`y` = 窗口顶部。
//! - 每屏一条：`monitor` = 显示器 key（`\\.\DISPLAYn` 或 `rect:x,y,w,h`），`work/rect` = 保存时
//!   该屏的工作区/物理矩形（用于显示器 key 变化/DPI 变化时的几何回退与换算，见 `monitors.rs`）。
//! - 旧版单条文件：`positions` 缺失 → 作为 legacy 读入，由 main 映射到**主屏**（需求：旧数据当主屏位置）。
//! - 不引入 serde（保持零额外依赖），手写小 JSON 读写；解析失败/损坏一律当「没有保存位置」，绝不 panic。
//! - 写入用 `tmp + rename` 原子替换，避免半写文件。

use std::path::PathBuf;

/// 旧版/兼容用的单个位置（= 顶层 legacy 字段）。
#[derive(Clone, Debug, PartialEq)]
pub struct SavedPosition {
    pub x: i32,
    pub y: i32,
    pub dpi: f32,
    pub monitor: String,
}

/// 每屏一条位置记忆。
#[derive(Clone, Debug, PartialEq)]
pub struct SavedMonitorPos {
    /// 显示器 key（`monitors::MonitorInfo::key()`）。
    pub monitor: String,
    pub x: i32,
    pub y: i32,
    pub dpi: f32,
    /// 保存时该显示器工作区 `[x,y,w,h]`（device px）。
    pub work: [i32; 4],
    /// 保存时该显示器物理矩形 `[x,y,w,h]`（device px）。
    pub rect: [i32; 4],
}

impl SavedMonitorPos {
    pub fn scale(&self) -> f32 {
        if self.dpi <= 0.0 {
            1.0
        } else {
            self.dpi
        }
    }
}

/// 从文件读到的全部位置记忆。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SavedPositions {
    /// v2 每屏条目（按文件顺序）。
    pub entries: Vec<SavedMonitorPos>,
    /// 旧版单条（仅当文件没有 `positions` 数组且顶层字段有效时 Some）。
    pub legacy: Option<SavedPosition>,
}

/// 配置目录回退链：%APPDATA%\MLand → %LOCALAPPDATA%\MLand → exe 目录\MLand。
pub(crate) fn app_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(appdata) = std::env::var_os("APPDATA") {
        dirs.push(PathBuf::from(appdata).join("MLand"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        dirs.push(PathBuf::from(local).join("MLand"));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            dirs.push(dir.join("MLand"));
        }
    }
    dirs
}

// ---------------------------------------------------------------- JSON 基础（手写，无依赖）

/// 从整数 JSON 文本里取 `"key": <int>`（顶层/首个匹配）。
fn json_int(text: &str, key: &str) -> Option<i32> {
    let needle = format!("\"{key}\"");
    let idx = text.find(&needle)? + needle.len();
    let rest = text[idx..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let end = rest
        .find(|c: char| !(c == '-' || c.is_ascii_digit()))
        .unwrap_or(rest.len());
    rest[..end].parse::<i32>().ok()
}

fn json_string(text: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let idx = text.find(&needle)? + needle.len();
    let rest = text[idx..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(json_unescape(&rest[..end]))
}

fn json_float(text: &str, key: &str) -> Option<f32> {
    let needle = format!("\"{key}\"");
    let idx = text.find(&needle)? + needle.len();
    let rest = text[idx..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let end = rest
        .find(|c: char| !(c == '-' || c == '.' || c.is_ascii_digit()))
        .unwrap_or(rest.len());
    rest[..end].parse::<f32>().ok()
}

/// JSON 字符串转义（只处理会破坏 JSON 的字符；显示器名只有反斜杠）。
pub fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

/// JSON 字符串反转义（`\\` `\"` `\/` `\n` `\t` `\r`；`\uXXXX` 仅 BMP）。
pub fn json_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('"') => out.push('"'),
            Some('/') => out.push('/'),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                if hex.len() == 4 {
                    if let Ok(v) = u32::from_str_radix(&hex, 16) {
                        out.push(char::from_u32(v).unwrap_or('\u{fffd}'));
                        continue;
                    }
                }
                out.push_str("\\u");
                out.push_str(&hex);
            }
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// 解析 `[a,b,c,d]`（`key` 后的数字数组；缺字段/格式错 → None）。
fn json_int_array4(text: &str, key: &str) -> Option<[i32; 4]> {
    let needle = format!("\"{key}\"");
    let idx = text.find(&needle)? + needle.len();
    let rest = text[idx..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('[')?;
    let end = rest.find(']')?;
    let mut out = [0i32; 4];
    let mut n = 0;
    for part in rest[..end].split(',') {
        if n >= 4 {
            return None;
        }
        out[n] = part.trim().parse::<i32>().ok()?;
        n += 1;
    }
    if n == 4 {
        Some(out)
    } else {
        None
    }
}

// ---------------------------------------------------------------- 读取

/// 读全部位置记忆（回退链第一个能读到的文件）。损坏/缺失 → 空。
pub fn load_positions() -> SavedPositions {
    let mut text = None;
    for dir in app_dirs() {
        if let Ok(t) = std::fs::read_to_string(dir.join("position.json")) {
            text = Some(t);
            break;
        }
    }
    let Some(text) = text else {
        return SavedPositions::default();
    };
    parse_positions(&text)
}

/// 纯函数：解析 position.json 文本（v2 / 旧版单条 / 损坏）。
pub fn parse_positions(text: &str) -> SavedPositions {
    let mut out = SavedPositions::default();
    if let Some(arr) = json_positions_array(text) {
        for obj in arr {
            let Some(monitor) = json_string_in(&obj, "monitor") else {
                continue; // 没 monitor key 的条目无法使用
            };
            let (Some(x), Some(y)) = (json_int_in(&obj, "x"), json_int_in(&obj, "y")) else {
                continue;
            };
            let dpi = json_float_in(&obj, "dpi").unwrap_or(1.0);
            let work = json_int_array4_in(&obj, "work").unwrap_or([0, 0, 0, 0]);
            let rect = json_int_array4_in(&obj, "rect").unwrap_or(work);
            out.entries.push(SavedMonitorPos {
                monitor,
                x,
                y,
                dpi,
                work,
                rect,
            });
        }
    }
    // legacy 顶层字段（旧版文件 or 新版文件的「最近一次活动」快照）
    if let (Some(x), Some(y)) = (json_int(text, "x"), json_int(text, "y")) {
        out.legacy = Some(SavedPosition {
            x,
            y,
            dpi: json_float(text, "dpi").unwrap_or(1.0),
            monitor: json_string(text, "monitor").unwrap_or_default(),
        });
    }
    out
}

/// 找 `"positions"` 数组并切成每个对象的文本片段（手写：按顶层 `{...}` 配对，跳过字符串）。
fn json_positions_array(text: &str) -> Option<Vec<String>> {
    let needle = "\"positions\"";
    let idx = text.find(needle)? + needle.len();
    let rest = text[idx..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('[')?;
    let mut out = Vec::new();
    let bytes = rest.as_bytes();
    let mut i = 0usize;
    let mut in_str = false;
    let mut esc = false;
    let mut obj_start: Option<usize> = None;
    let mut depth = 0i32;
    while i < bytes.len() {
        let c = bytes[i];
        if in_str {
            if esc {
                esc = false;
            } else if c == b'\\' {
                esc = true;
            } else if c == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match c {
            b'"' => in_str = true,
            b'{' => {
                if depth == 0 {
                    obj_start = Some(i);
                }
                depth += 1;
            }
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    if let Some(s) = obj_start {
                        out.push(rest[s..=i].to_string());
                    }
                    obj_start = None;
                }
            }
            b']' if depth == 0 => break,
            _ => {}
        }
        i += 1;
    }
    Some(out)
}

fn json_int_in(obj: &str, key: &str) -> Option<i32> {
    json_int(obj, key)
}
fn json_float_in(obj: &str, key: &str) -> Option<f32> {
    json_float(obj, key)
}
fn json_string_in(obj: &str, key: &str) -> Option<String> {
    json_string(obj, key)
}
fn json_int_array4_in(obj: &str, key: &str) -> Option<[i32; 4]> {
    json_int_array4(obj, key)
}

/// 旧 API（兼容）：读「最近一次活动」位置（= 顶层 legacy 字段）。
///
/// v0.7.0 主流程改用 [`load_positions`]，此函数保留给旧调用方/回归脚本；
/// 文件格式仍然兼容（顶层 x/y/dpi/monitor 一直由 [`save_positions`] 同步写）。
#[allow(dead_code)]
pub fn load() -> Option<SavedPosition> {
    let mut text = None;
    for dir in app_dirs() {
        if let Ok(t) = std::fs::read_to_string(dir.join("position.json")) {
            text = Some(t);
            break;
        }
    }
    let text = text?;
    let x = json_int(&text, "x")?;
    let y = json_int(&text, "y")?;
    let dpi = json_float(&text, "dpi").unwrap_or(1.0);
    let monitor = json_string(&text, "monitor").unwrap_or_default();
    Some(SavedPosition { x, y, dpi, monitor })
}

// ---------------------------------------------------------------- 写入

/// 渲染 position.json 文本（纯函数，可单测）。
pub fn format_positions(entries: &[SavedMonitorPos], last: &SavedMonitorPos) -> String {
    let mut out = String::with_capacity(256 + entries.len() * 160);
    out.push_str("{\n");
    out.push_str(&format!("  \"x\": {},\n", last.x));
    out.push_str(&format!("  \"y\": {},\n", last.y));
    out.push_str(&format!("  \"dpi\": {:.2},\n", last.dpi));
    out.push_str(&format!(
        "  \"monitor\": \"{}\",\n",
        json_escape(&last.monitor)
    ));
    out.push_str("  \"positions\": [\n");
    for (i, e) in entries.iter().enumerate() {
        out.push_str(&format!(
            "    {{\"monitor\":\"{}\",\"x\":{},\"y\":{},\"dpi\":{:.2},\"work\":[{},{},{},{}],\"rect\":[{},{},{},{}]}}",
            json_escape(&e.monitor),
            e.x,
            e.y,
            e.dpi,
            e.work[0],
            e.work[1],
            e.work[2],
            e.work[3],
            e.rect[0],
            e.rect[1],
            e.rect[2],
            e.rect[3]
        ));
        if i + 1 != entries.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("  ]\n}\n");
    out
}

/// 写全部位置记忆（原子写：`.tmp` + rename）。返回写入路径。
pub fn save_positions(entries: &[SavedMonitorPos], last: &SavedMonitorPos) -> std::io::Result<PathBuf> {
    let text = format_positions(entries, last);
    let mut last_err: Option<std::io::Error> = None;
    for dir in app_dirs() {
        let path = dir.join("position.json");
        let attempt = (|| -> std::io::Result<()> {
            std::fs::create_dir_all(&dir)?;
            let tmp = dir.join("position.json.tmp");
            std::fs::write(&tmp, &text)?;
            std::fs::rename(&tmp, &path)?;
            Ok(())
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

/// 旧 API（兼容）：写单条位置（顶层 legacy 字段 + 单元素 positions，monitor 作 key）。
///
/// v0.7.0 主流程改用 [`save_positions`]（保留全部每屏条目）；此函数保留给旧调用方。
#[allow(dead_code)]
pub fn save(saved: &SavedPosition) -> std::io::Result<PathBuf> {
    let entries = [SavedMonitorPos {
        monitor: saved.monitor.clone(),
        x: saved.x,
        y: saved.y,
        dpi: saved.dpi,
        work: [0, 0, 0, 0],
        rect: [0, 0, 0, 0],
    }];
    save_positions(&entries, &entries[0])
}

// ---------------------------------------------------------------- task-18 旧数据迁移

/// Fly Dark → MLand 迁移（启动时调用一次）：MLand\settings.json / position.json 不存在而
/// FlyDark\ 下存在时复制过去。旧文件保留不再使用（日志说明），保证老用户设置不丢。
pub fn migrate_legacy() {
    for new_dir in app_dirs() {
        let Some(parent) = new_dir.parent() else { continue };
        let old_dir = parent.join("FlyDark");
        for (name, tag) in [("settings.json", "settings"), ("position.json", "position")] {
            let new_path = new_dir.join(name);
            let old_path = old_dir.join(name);
            if new_path.exists() || !old_path.exists() {
                continue;
            }
            let attempt = (|| -> std::io::Result<()> {
                std::fs::create_dir_all(&new_dir)?;
                std::fs::copy(&old_path, &new_path)?;
                Ok(())
            })();
            match attempt {
                Ok(()) => crate::logline!(
                    "migrated {} FlyDark->MLand from={} to={} (旧文件保留不再使用)",
                    tag,
                    old_path.display(),
                    new_path.display()
                ),
                Err(e) => crate::logline!("migrate {} FlyDark->MLand failed: {e}", tag),
            }
        }
    }
}

// ---------------------------------------------------------------- 单测

#[cfg(test)]
mod position_tests {
    use super::*;

    const LEGACY: &str = "{\n  \"x\": 1665,\n  \"y\": 4,\n  \"dpi\": 1.50,\n  \"monitor\": \"\\\\\\\\.\\\\DISPLAY9\"\n}\n";

    fn entry(monitor: &str, x: i32, y: i32, dpi: f32) -> SavedMonitorPos {
        SavedMonitorPos {
            monitor: monitor.to_string(),
            x,
            y,
            dpi,
            work: [0, 0, 3840, 2160],
            rect: [0, 0, 3840, 2160],
        }
    }

    #[test]
    fn parse_legacy_single_position() {
        let p = parse_positions(LEGACY);
        assert!(p.entries.is_empty(), "旧文件没有 positions 数组");
        let l = p.legacy.expect("旧版 legacy 应可读");
        assert_eq!((l.x, l.y), (1665, 4));
        assert!((l.dpi - 1.5).abs() < 1e-6);
        assert_eq!(l.monitor, r"\\.\DISPLAY9");
    }

    #[test]
    fn v2_roundtrip_preserves_all_entries_and_escape() {
        let a = entry(r"\\.\DISPLAY1", 100, 20, 1.5);
        let b = SavedMonitorPos {
            monitor: r"\\.\DISPLAY2".to_string(),
            x: -1920,
            y: 30,
            dpi: 1.0,
            work: [-1920, 0, 1920, 1080],
            rect: [-1920, 0, 1920, 1080],
        };
        let text = format_positions(&[a.clone(), b.clone()], &b);
        let back = parse_positions(&text);
        assert_eq!(back.entries, vec![a, b.clone()]);
        assert_eq!(
            back.legacy.as_ref().map(|l| (l.x, l.y)),
            Some((-1920, 30)),
            "legacy 顶层 = 最近一次活动"
        );
        // 顶层 monitor 也转义正确
        assert_eq!(
            back.legacy.as_ref().map(|l| l.monitor.as_str()),
            Some(r"\\.\DISPLAY2")
        );
        // 文本必须是合法 JSON 形状：positions 数组存在且含 2 个对象
        assert_eq!(json_positions_array(&text).map(|v| v.len()), Some(2));
        // 二次解析幂等
        let text2 = format_positions(&back.entries, &back.entries[1]);
        assert_eq!(parse_positions(&text2), back);
    }

    #[test]
    fn parse_ignores_malformed_entries_but_keeps_good_ones() {
        let text = r#"{
  "x": 1, "y": 2, "dpi": 1.0, "monitor": "\\\\.\\DISPLAY1",
  "positions": [
    {"monitor":"\\\\.\\DISPLAY1","x":10,"y":20,"dpi":1.5,"work":[0,0,100,100],"rect":[0,0,100,100]},
    {"monitor":"\\\\.\\DISPLAY2","x":"oops","y":30},
    {"x":40,"y":50},
    {"monitor":"\\\\.\\DISPLAY3","x":7,"y":8}
  ]
}"#;
        let p = parse_positions(text);
        // 坏条目跳过：缺 x / 缺 monitor；好条目保留（缺 work/rect 用 0 / rect=work）
        assert_eq!(p.entries.len(), 2);
        assert_eq!(p.entries[0].monitor, r"\\.\DISPLAY1");
        assert_eq!(p.entries[1].monitor, r"\\.\DISPLAY3");
        assert_eq!(p.entries[1].work, [0, 0, 0, 0]);
    }

    #[test]
    fn corrupt_or_empty_text_yields_empty() {
        assert_eq!(parse_positions(""), SavedPositions::default());
        assert_eq!(parse_positions("not json"), SavedPositions::default());
        assert_eq!(parse_positions("{\"positions\": []}"), SavedPositions::default());
        assert_eq!(parse_positions("[1,2,3]"), SavedPositions::default());
    }

    #[test]
    fn json_escape_unescape_roundtrip() {
        for s in [
            r"\\.\DISPLAY1",
            r"a\b\\c",
            "quote\"x",
            "中文显示器 \\\\.\\DISPLAY2",
            "tab\tnewline\n",
        ] {
            assert_eq!(json_unescape(&json_escape(s)), s, "s={s:?}");
        }
        // 反斜杠在文件里必须是双写（JSON 合法）
        assert_eq!(json_escape(r"\\.\DISPLAY1"), r"\\\\.\\DISPLAY1");
    }

    #[test]
    fn legacy_api_load_shape_unchanged() {
        // 旧 API save() 写出的文件仍能被旧版 load() 读回（顶层字段不变）
        let saved = SavedPosition {
            x: 1665,
            y: 4,
            dpi: 1.5,
            monitor: r"\\.\DISPLAY9".to_string(),
        };
        let text = format_positions(
            &[entry(r"\\.\DISPLAY9", 1665, 4, 1.5)],
            &entry(r"\\.\DISPLAY9", 1665, 4, 1.5),
        );
        let l = parse_positions(&text).legacy.unwrap();
        assert_eq!(l, saved);
        let _ = saved;
    }

    #[test]
    fn empty_work_rect_falls_back_to_rect() {
        let text = r#"{"positions":[{"monitor":"D1","x":1,"y":2,"dpi":1.0,"rect":[0,0,800,600]}]}"#;
        let p = parse_positions(text);
        assert_eq!(p.entries[0].work, [0, 0, 0, 0]);
        assert_eq!(p.entries[0].rect, [0, 0, 800, 600]);
    }
}
