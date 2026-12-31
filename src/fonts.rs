//! v0.9.0 设置个性化（第一批 A）：**字体族三档** + 系统字体安装检测 + 缺字体回退链。
//!
//! 语义（用户/lead 确认口径）：
//! - [`FontFamily::System`]（`system`，**默认档**）= 系统默认 `Segoe UI`。这是 v0.8.2 及以前
//!   岛/设置窗文字的真实行为（`text.rs` 一直用 `Segoe UI`，中文由 DirectWrite 按 `zh-cn`
//!   回退到微软雅黑字形）→ **升级后默认外观逐像素不变**；
//! - [`FontFamily::Yahei`]（`yahei`）= 显式 `Microsoft YaHei`：Latin/数字也走雅黑字形，
//!   中文视觉不变；
//! - [`FontFamily::SourceHan`]（`source_han`）= 思源黑体，**仅当系统已安装才可选**
//!   （未安装 → 设置窗选项置灰，`Row.choices_disabled` bit2）。
//!
//! 回退链（要求）：`source_han → yahei → system`；`yahei` 缺 → `system`；检测整体失败时
//! 保守回退 [`Availability::FALLBACK`]（system/yahei 可用、思源不可选）以保持现行为。
//!
//! 检测走 DirectWrite：`DWriteCreateFactory → GetSystemFontCollection → FindFamilyName`
//! 按 family 名匹配（OLE 字体集合只看已安装且可用的族），结果用 [`OnceLock`] 缓存一次。
//! 纯映射/回退逻辑全部可在单测里注入 [`Availability`] 覆盖，不依赖本机装了什么字体。

use std::sync::OnceLock;

use windows::core::{BOOL, PCWSTR};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteFontCollection, DWRITE_FACTORY_TYPE_SHARED,
};

/// 设置里的字体族档位（顺序 = 设置窗 Choice 下标顺序）。
///
/// `System` 在前且是默认值：旧配置缺 `fontFamily` 键 → 保住 v0.8.2 的 Segoe UI 外观。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum FontFamily {
    /// 系统默认：`Segoe UI`（默认档，= v0.8.2 行为，中文回退雅黑）。
    #[default]
    System,
    /// 微软雅黑（显式族名 `Microsoft YaHei`）。
    Yahei,
    /// 思源黑体（未安装则置灰不可选）。
    SourceHan,
}

impl FontFamily {
    /// 全部档位（顺序 = 设置窗选项顺序 = Choice 下标）。
    pub const ALL: [FontFamily; 3] = [FontFamily::System, FontFamily::Yahei, FontFamily::SourceHan];

    /// Choice 下标（0=系统默认 / 1=微软雅黑 / 2=思源黑体）。
    pub fn index(self) -> i32 {
        match self {
            FontFamily::System => 0,
            FontFamily::Yahei => 1,
            FontFamily::SourceHan => 2,
        }
    }

    /// Choice 下标 → 档位；越界值回退默认档（防御壳/手改文件）。
    pub fn from_index(index: i32) -> FontFamily {
        match index {
            1 => FontFamily::Yahei,
            2 => FontFamily::SourceHan,
            _ => FontFamily::System,
        }
    }

    /// `settings.json` / 导出文件里的稳定字符串值。
    pub fn as_str(self) -> &'static str {
        match self {
            FontFamily::System => "system",
            FontFamily::Yahei => "yahei",
            FontFamily::SourceHan => "source_han",
        }
    }

    /// 从 JSON 字符串解析；缺键/未知值 → 默认档 `system`（旧配置升级不变外观）。
    pub fn from_json(value: Option<&str>) -> FontFamily {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("yahei") => FontFamily::Yahei,
            Some("source_han") => FontFamily::SourceHan,
            Some("system") => FontFamily::System,
            _ => FontFamily::System,
        }
    }

    /// 设置窗选项文案（4 个汉字，放进 62 设计 px 的 Choice 胶囊：`text_fits_slots` 单测守护）。
    pub fn label(self) -> &'static str {
        match self {
            FontFamily::System => "系统默认",
            FontFamily::Yahei => "微软雅黑",
            FontFamily::SourceHan => "思源黑体",
        }
    }

    /// DirectWrite family 名候选（按优先级；命中第一个即采用）。
    pub fn family_names(self) -> &'static [&'static str] {
        match self {
            FontFamily::System => &["Segoe UI"],
            FontFamily::Yahei => &["Microsoft YaHei", "Microsoft YaHei UI"],
            // 思源黑体（Adobe）与开源发行版的多种族名；含中文族名，便于中文系统匹配。
            FontFamily::SourceHan => &[
                "Source Han Sans SC",
                "Source Han Sans CN",
                "Source Han Sans",
                "思源黑体",
                "思源黑體",
            ],
        }
    }
}

/// 本机字体可用性快照（启动后探测一次，进程内缓存；可单测注入）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Availability {
    system: bool,
    yahei: bool,
    source_han: bool,
    /// 实际匹配到的 DWrite family 名（未装时保留候选首位，仅作日志/兜底）。
    system_name: &'static str,
    yahei_name: &'static str,
    source_han_name: &'static str,
}

impl Availability {
    /// 探测失败时的保守值：默认档 system/yahei 视为可用，思源不可选（保持现行为）。
    pub const FALLBACK: Availability = Availability {
        system: true,
        yahei: true,
        source_han: false,
        system_name: "Segoe UI",
        yahei_name: "Microsoft YaHei",
        source_han_name: "Source Han Sans SC",
    };

    /// 构造一个显式可用性快照（**单测注入用**；名字用候选首位）。
    #[cfg(test)]
    pub fn with_flags(system: bool, yahei: bool, source_han: bool) -> Availability {
        Availability {
            system,
            yahei,
            source_han,
            system_name: "Segoe UI",
            yahei_name: "Microsoft YaHei",
            source_han_name: "Source Han Sans SC",
        }
    }

    /// 该档位是否可直接选。
    pub fn supports(self, family: FontFamily) -> bool {
        match family {
            FontFamily::System => self.system,
            FontFamily::Yahei => self.yahei,
            FontFamily::SourceHan => self.source_han,
        }
    }

    /// 回退链解析（纯函数）：返回**实际使用**的档位。
    ///
    /// `source_han → yahei → system`；`yahei → system`；`system → yahei`（Segoe UI 异常缺失时）。
    /// 任何输入都返回一个档位（最终兜底 System，CreateTextFormat 仍会做系统级回退）。
    pub fn resolve(self, want: FontFamily) -> FontFamily {
        match want {
            FontFamily::SourceHan => {
                if self.source_han {
                    FontFamily::SourceHan
                } else if self.yahei {
                    FontFamily::Yahei
                } else {
                    FontFamily::System
                }
            }
            FontFamily::Yahei => {
                if self.yahei {
                    FontFamily::Yahei
                } else {
                    FontFamily::System
                }
            }
            FontFamily::System => {
                if self.system {
                    FontFamily::System
                } else if self.yahei {
                    FontFamily::Yahei
                } else {
                    FontFamily::System
                }
            }
        }
    }

    /// 档位 → DWrite family 名（用于 `CreateTextFormat`）。
    pub fn family_name(self, family: FontFamily) -> &'static str {
        match family {
            FontFamily::System => self.system_name,
            FontFamily::Yahei => self.yahei_name,
            FontFamily::SourceHan => self.source_han_name,
        }
    }

    /// 回退后实际使用的 DWrite family 名。
    pub fn resolved_name(self, want: FontFamily) -> &'static str {
        self.family_name(self.resolve(want))
    }

    /// 设置窗 Choice 的**单选项置灰掩码**：bit i = 第 i 个选项不可选（见 `Row.choices_disabled`）。
    pub fn disabled_mask(self) -> u8 {
        let mut mask = 0u8;
        for family in FontFamily::ALL {
            if !self.supports(family) {
                mask |= 1u8 << family.index();
            }
        }
        mask
    }

    /// 设置窗**显示用的选中下标**：存储档位不可用时回退到实际生效档位（同 v0.8 帧率 120 的做法，
    /// 避免「显示思源黑体、实际回退雅黑」的错位）。
    pub fn display_index(self, stored: FontFamily) -> i32 {
        let resolved = self.resolve(stored);
        // 回退后的档位自身必须可选；若仍不可选（探测不可信的极端情况）用默认档下标。
        if self.supports(resolved) {
            resolved.index()
        } else {
            FontFamily::System.index()
        }
    }

    /// 是否发生了回退（存储档位 ≠ 实际档位；日志用）。
    pub fn fallback(self, want: FontFamily) -> bool {
        self.resolve(want) != want
    }
}

/// 进程内缓存的可用性探测结果（首次调用时做 DWrite 查询，之后零开销）。
static AVAILABILITY: OnceLock<Availability> = OnceLock::new();

/// 本机字体可用性（进程内只探测一次）。
pub fn availability() -> Availability {
    *AVAILABILITY.get_or_init(detect_availability)
}

/// 实际生效的档位（存储档位 → 回退链解析）。
pub fn resolved(want: FontFamily) -> FontFamily {
    availability().resolve(want)
}

/// 实际生效的 DWrite family 名（创建文本格式用）。
pub fn resolved_name(want: FontFamily) -> &'static str {
    availability().resolved_name(want)
}

/// 设置窗字体行置灰掩码（bit2 = 思源黑体未安装）。
pub fn disabled_mask() -> u8 {
    availability().disabled_mask()
}

/// 设置窗字体行显示下标（存储档位不可用时回退）。
pub fn display_index(stored: FontFamily) -> i32 {
    availability().display_index(stored)
}

/// 探测本机字体可用性：工厂/字体集合创建失败 → [`Availability::FALLBACK`]（不 panic）。
fn detect_availability() -> Availability {
    let Ok(factory) = (unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }) else {
        return Availability::FALLBACK;
    };
    detect_with_factory(&factory)
}

/// [`detect_availability`] 的可测主体：给定 DWrite 工厂，逐档按候选名查系统字体集合。
fn detect_with_factory(factory: &IDWriteFactory) -> Availability {
    let mut collection: Option<IDWriteFontCollection> = None;
    if unsafe { factory.GetSystemFontCollection(&mut collection, false) }.is_err() {
        return Availability::FALLBACK;
    }
    let Some(collection) = collection else {
        return Availability::FALLBACK;
    };
    // 先按候选顺序找实际命中的族名；找不到则该项不可用。
    let system_name = find_first(&collection, FontFamily::System);
    let yahei_name = find_first(&collection, FontFamily::Yahei);
    let source_han_name = find_first(&collection, FontFamily::SourceHan);
    let mut avail = Availability::FALLBACK;
    avail.system = system_name.is_some();
    avail.yahei = yahei_name.is_some();
    avail.source_han = source_han_name.is_some();
    if let Some(name) = system_name {
        avail.system_name = name;
    }
    if let Some(name) = yahei_name {
        avail.yahei_name = name;
    }
    if let Some(name) = source_han_name {
        avail.source_han_name = name;
    }
    avail
}

/// 在系统字体集合里按 [`FontFamily::family_names`] 顺序找第一个存在的族名。
fn find_first(collection: &IDWriteFontCollection, family: FontFamily) -> Option<&'static str> {
    for candidate in family.family_names() {
        let name = wide_str(candidate);
        let mut index = 0u32;
        let mut exists = BOOL(0);
        let ok = unsafe {
            collection.FindFamilyName(PCWSTR::from_raw(name.as_ptr()), &mut index, &mut exists)
        }
        .is_ok();
        if ok && exists.as_bool() {
            return Some(*candidate);
        }
    }
    None
}

/// UTF-16 + NUL（FindFamilyName 需要 PCWSTR）。
fn wide_str(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ---------------------------------------------------------------- 日志用摘要（纯函数）

/// 可用性摘要（启动日志/设置窗日志用）：`system=1 yahei=1 source_han=0`。
pub fn availability_summary() -> String {
    let a = availability();
    format!(
        "system={} yahei={} source_han={}",
        a.supports(FontFamily::System) as i32,
        a.supports(FontFamily::Yahei) as i32,
        a.supports(FontFamily::SourceHan) as i32
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_system_and_index_mapping() {
        assert_eq!(FontFamily::default(), FontFamily::System, "默认必须是 system（升级不改外观）");
        assert_eq!(FontFamily::from_index(0), FontFamily::System);
        assert_eq!(FontFamily::from_index(1), FontFamily::Yahei);
        assert_eq!(FontFamily::from_index(2), FontFamily::SourceHan);
        // 越界/负数 → 默认档（不 panic、不改变现行为）。
        assert_eq!(FontFamily::from_index(-1), FontFamily::System);
        assert_eq!(FontFamily::from_index(99), FontFamily::System);
        for family in FontFamily::ALL {
            assert_eq!(FontFamily::from_index(family.index()), family, "下标往返");
        }
    }

    #[test]
    fn json_mapping_and_unknown_falls_back_to_system() {
        assert_eq!(FontFamily::System.as_str(), "system");
        assert_eq!(FontFamily::Yahei.as_str(), "yahei");
        assert_eq!(FontFamily::SourceHan.as_str(), "source_han");
        assert_eq!(FontFamily::from_json(Some("system")), FontFamily::System);
        assert_eq!(FontFamily::from_json(Some("yahei")), FontFamily::Yahei);
        assert_eq!(FontFamily::from_json(Some("source_han")), FontFamily::SourceHan);
        // 大小写/空格容错。
        assert_eq!(FontFamily::from_json(Some(" YaHei ")), FontFamily::Yahei);
        // 缺键 / 未知值 → 默认 system（旧配置升级外观不变）。
        assert_eq!(FontFamily::from_json(None), FontFamily::System);
        assert_eq!(FontFamily::from_json(Some("banana")), FontFamily::System);
        assert_eq!(FontFamily::from_json(Some("")), FontFamily::System);
    }

    #[test]
    fn labels_are_short_enough_for_choice_capsule() {
        // Choice 胶囊可用文本宽 = 56 设计 px（settings_content::text_fits_slots）；汉字按 13.5 估。
        for family in FontFamily::ALL {
            let est = family.label().chars().count() as f32 * 13.5;
            assert!(est < 56.0, "字体档文案超宽: {} ({est})", family.label());
        }
        assert_eq!(FontFamily::System.label(), "系统默认");
        assert_eq!(FontFamily::Yahei.label(), "微软雅黑");
        assert_eq!(FontFamily::SourceHan.label(), "思源黑体");
    }

    /// 要求回退链：source_han → yahei → system；yahei → system。
    #[test]
    fn resolve_fallback_chain() {
        let all = Availability::with_flags(true, true, true);
        assert_eq!(all.resolve(FontFamily::SourceHan), FontFamily::SourceHan);
        assert_eq!(all.resolve(FontFamily::Yahei), FontFamily::Yahei);
        assert_eq!(all.resolve(FontFamily::System), FontFamily::System);

        let no_source = Availability::with_flags(true, true, false);
        assert_eq!(no_source.resolve(FontFamily::SourceHan), FontFamily::Yahei, "思源缺 → 雅黑");
        assert_eq!(no_source.resolved_name(FontFamily::SourceHan), "Microsoft YaHei");
        assert!(no_source.fallback(FontFamily::SourceHan));
        assert!(!no_source.fallback(FontFamily::Yahei));

        let only_system = Availability::with_flags(true, false, false);
        assert_eq!(only_system.resolve(FontFamily::SourceHan), FontFamily::System, "思源缺+雅黑缺 → 系统默认");
        assert_eq!(only_system.resolve(FontFamily::Yahei), FontFamily::System);
        assert_eq!(only_system.resolved_name(FontFamily::SourceHan), "Segoe UI");

        // 极端：连 Segoe UI 都探测不到 → 仍回 System 兜底（CreateTextFormat 会系统级回退）。
        let nothing = Availability::with_flags(false, false, false);
        assert_eq!(nothing.resolve(FontFamily::System), FontFamily::System);
        assert_eq!(nothing.resolve(FontFamily::Yahei), FontFamily::System);
    }

    /// 置灰掩码：bit i = 第 i 档不可选；本机（无思源）→ bit2。
    #[test]
    fn disabled_mask_bits() {
        assert_eq!(Availability::with_flags(true, true, true).disabled_mask(), 0);
        assert_eq!(Availability::with_flags(true, true, false).disabled_mask(), 1 << 2, "思源未装 → bit2");
        assert_eq!(Availability::with_flags(true, false, false).disabled_mask(), (1 << 1) | (1 << 2));
        assert_eq!(Availability::FALLBACK.disabled_mask(), 1 << 2, "探测失败保守值：思源不可选");
    }

    /// 显示下标：存储档位不可用时回退到实际生效档（同 v0.8 帧率 120 的显示回落）。
    #[test]
    fn display_index_falls_back_when_stored_unavailable() {
        let no_source = Availability::with_flags(true, true, false);
        assert_eq!(no_source.display_index(FontFamily::System), 0);
        assert_eq!(no_source.display_index(FontFamily::Yahei), 1);
        assert_eq!(no_source.display_index(FontFamily::SourceHan), 1, "思源不可用 → 显示雅黑（回退档）");
        let all = Availability::with_flags(true, true, true);
        assert_eq!(all.display_index(FontFamily::SourceHan), 2, "已安装 → 显示思源");
    }

    /// 可用性探测不 panic，且默认档 system 在真实机器上应可用（本机一定有 Segoe UI）。
    /// 注：不断言思源/雅黑，因为不同机器可能没有；只要求返回自洽的快照。
    #[test]
    fn real_detection_is_consistent() {
        let a = availability();
        // 探测失败时的保守值 → system=true；真实探测本机也应有 Segoe UI。
        assert!(a.supports(FontFamily::System), "system 档必须可用（本机有 Segoe UI）");
        // 掩码与 supports 自洽：置灰位 == 不可用档位。
        let mask = a.disabled_mask();
        for family in FontFamily::ALL {
            let bit = 1u8 << family.index();
            assert_eq!(mask & bit != 0, !a.supports(family), "掩码与可用性不一致: {family:?}");
        }
        // 摘要文本可被日志 grep。
        let summary = availability_summary();
        assert!(summary.contains("system="));
        assert!(summary.contains("source_han="));
    }

    /// 缓存：多次调用返回同一快照（OnceLock 只探测一次）。
    #[test]
    fn availability_is_cached() {
        assert_eq!(availability(), availability());
    }
}
