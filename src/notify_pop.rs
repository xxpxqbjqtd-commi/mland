//! v0.6.8 新消息自动弹出：**状态机 + 轮询档位决策**（纯逻辑，不碰 Win32 / App，便于单测）。
//!
//! # 行为约定（用户需求）
//! - 设置开关开 + 岛处于**收起稳定态**（非展开 / 非 tuck / 非动画 / 无预览/输入窗/拖动/按压/菜单）
//!   + 收到新通知 → 弹一次：main.rs 切「消息」tab 并走**现有 `set_expanded_state` 展开动画路径**
//!   （动画期实时抓屏，不冻结背景），停留 `Settings::auto_pop_secs`（1–10s，默认 6s，v0.6.9）后自动收起，
//!   并在**收起动画结束后**恢复弹出前的 tab。
//! - 用户操作（光标移入 / 点击按住 / 拖动 / 输入窗 / 进度或音量拖动 / 托盘菜单）→ **取消自动收起**，
//!   不强制改 tab/展开状态，交给正常交互逻辑（不抢用户控制）。
//! - 弹出期间又来新通知 → **不重复弹**（合并展示，6s deadline 不重置）。
//! - 检测到新通知时岛已展开 / tuck 细线 / 不可见 → 不弹（只刷新列表）。
//!
//! # 轮询档位（后台检测）
//! 通知 worker 的轮询间隔由 main.rs 每帧决策：
//! - 「消息」tab 可见（面板展开）→ 前台 [`K_FOREGROUND_POLL_MS`]（v0.6.7 原行为）；
//! - 自动弹出开 + 岛收起稳定且可见 → 后台 [`K_AUTO_POP_POLL_MS`]（2s；CPU 预算见 verify 报告）；
//! - 其余（关开关 / 已展开 / tuck / 动画 / 隐藏·最小化·锁屏）→ 暂停（CPU≈0）。

use crate::media_card::PanelTab;

/// 自动弹出后停留时长**默认值**（ms，v0.6.9 起由设置 `autoPopSecs`（1–10s）覆盖）。
pub const K_AUTO_POP_STAY_DEFAULT_MS: u64 = 6_000;
/// 后台检测轮询间隔（ms）：等待新通知自动弹出的轮询档位（CPU 实测见 verify/v068-notifypop）。
pub const K_AUTO_POP_POLL_MS: u64 = 2_000;
/// 「消息」tab 可见时的前台轮询间隔（ms，v0.6.7 原行为）。
pub const K_FOREGROUND_POLL_MS: u64 = 500;
/// 自动弹出开启时，UI 侧取增量的节拍（ms）：纯 channel/cache 读，不在 UI 线程做 WinRT。
pub const K_NOTICE_POLL_ACTIVE_MS: u64 = 250;
/// 自动弹出关闭时，UI 侧取增量的节拍（ms，沿用 v0.5 的 1s 门控）。
pub const K_NOTICE_POLL_IDLE_MS: u64 = 1_000;

// ---------------------------------------------------------------- 轮询档位

/// 轮询间隔决策（纯函数）：`None` = 暂停。
///
/// - `foreground`：「消息」tab 正在显示（面板展开稳定态）→ 500ms；
/// - `auto_pop_enabled && background_ok`：开关开 + 岛收起稳定且可见 → 2s（后台检测自动弹出）；
/// - 否则 `None`（CPU≈0）。
pub fn poll_interval_ms(
    foreground: bool,
    auto_pop_enabled: bool,
    background_ok: bool,
    background_interval_ms: u64,
) -> Option<u64> {
    if foreground {
        Some(K_FOREGROUND_POLL_MS)
    } else if auto_pop_enabled && background_ok {
        Some(background_interval_ms.max(100))
    } else {
        None
    }
}

// ---------------------------------------------------------------- 状态机

/// 触发/推进自动弹出时看到的 App 事实（由 main.rs 组装；纯数据便于单测）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// 设置开关 `auto_pop_notifications`。
    pub enabled: bool,
    /// 岛可见（窗口 visible + 非最小化 + 非锁屏启发式）。
    pub visible: bool,
    pub expanded: bool,
    pub animating: bool,
    /// 任意 tuck 态（细线或拉出过渡）。
    pub tucked: bool,
    /// tuck 细线态（`tucked && !tuck_out`）。
    pub tucked_line: bool,
    /// 设置窗预览（展开外观参数实时预览中）。
    pub preview: bool,
    /// 待办输入窗模态。
    pub input_open: bool,
    /// 拖动岛。
    pub dragging: bool,
    /// 左键按住。
    pub pressing: bool,
    /// 托盘菜单打开。
    pub menu_open: bool,
}

/// 本次「检测到新通知」不弹出的原因（日志用；`disabled` 是验收要求的固定字符串）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    Disabled,
    NotVisible,
    AlreadyExpanded,
    Animating,
    TuckLine,
    Tucked,
    Preview,
    InputOpen,
    Dragging,
    Pressing,
    MenuOpen,
}

impl Skip {
    /// 日志/验收用固定字符串（`auto-pop skip reason=...`）。
    pub fn reason(self) -> &'static str {
        match self {
            Skip::Disabled => "disabled",
            Skip::NotVisible => "not-visible",
            Skip::AlreadyExpanded => "expanded",
            Skip::Animating => "animating",
            Skip::TuckLine => "tuck-line",
            Skip::Tucked => "tucked",
            Skip::Preview => "preview",
            Skip::InputOpen => "input-open",
            Skip::Dragging => "dragging",
            Skip::Pressing => "pressing",
            Skip::MenuOpen => "menu-open",
        }
    }
}

/// `try_start` 的结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start {
    /// 开始弹出（`prev_tab` = 弹出前的 tab，自动收起后恢复）。
    Popped { prev_tab: PanelTab },
    /// 本次不弹（原因）。
    Skipped(Skip),
    /// 已经在弹出/收起中：不重复弹（合并展示）。
    AlreadyPopping,
}

/// `tick` 的结果（main.rs 据此做收起/恢复 tab/日志）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tick {
    Nothing,
    /// 停留 6s 到点 → 调 `set_expanded_state(false)`（进 Closing）。
    AutoCollapse,
    /// 收起动画结束 → 恢复 `tab`（只发一次）。
    RestoreTab { tab: PanelTab },
    /// 用户接管 → 取消自动收起，不改 tab/展开（交给正常交互）。
    Cancelled,
    /// 弹出期间用户自己把岛收起来了 → 取消（不强制恢复 tab）。
    UserCollapsed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    Popping { until_ms: u64, prev_tab: PanelTab },
    Closing { prev_tab: PanelTab },
}

/// 自动弹出状态机（纯逻辑；main.rs 持有唯一实例）。
pub struct AutoPop {
    state: State,
}

impl Default for AutoPop {
    fn default() -> Self {
        Self::new()
    }
}

impl AutoPop {
    pub fn new() -> Self {
        AutoPop { state: State::Idle }
    }

    /// 正在弹出 / 正在收起（含「关闭开关时让本轮收完」的 Closing）。
    pub fn is_popping(&self) -> bool {
        !matches!(self.state, State::Idle)
    }

    /// 检测到新通知时调用（默认 6s 停留的便捷入口；main 用 [`Self::try_start_with_stay`]）。
    ///
    /// `prev_tab` 是**当前** tab（弹出会被切到 Messages，收完后恢复它）。
    #[allow(dead_code)]
    pub fn try_start(&mut self, now_ms: u64, facts: &Facts, prev_tab: PanelTab) -> Start {
        self.try_start_with_stay(now_ms, facts, prev_tab, K_AUTO_POP_STAY_DEFAULT_MS)
    }

    /// v0.6.9：带**自定义停留时长**（ms）的启动；`stay_ms` 由 `Settings::auto_pop_secs × 1000` 传入
    /// （1–10s）。改设置只影响下一次弹出——正在 Popping 的 deadline 不重置。
    pub fn try_start_with_stay(
        &mut self,
        now_ms: u64,
        facts: &Facts,
        prev_tab: PanelTab,
        stay_ms: u64,
    ) -> Start {
        // 已在弹出/收起的这一轮里 → 合并展示，不重复弹、不重置 deadline。
        if !matches!(self.state, State::Idle) {
            return Start::AlreadyPopping;
        }
        if !facts.enabled {
            return Start::Skipped(Skip::Disabled);
        }
        if !facts.visible {
            return Start::Skipped(Skip::NotVisible);
        }
        if facts.expanded {
            return Start::Skipped(Skip::AlreadyExpanded);
        }
        if facts.animating {
            return Start::Skipped(Skip::Animating);
        }
        if facts.tucked_line {
            return Start::Skipped(Skip::TuckLine);
        }
        if facts.tucked {
            return Start::Skipped(Skip::Tucked);
        }
        if facts.preview {
            return Start::Skipped(Skip::Preview);
        }
        if facts.input_open {
            return Start::Skipped(Skip::InputOpen);
        }
        if facts.dragging {
            return Start::Skipped(Skip::Dragging);
        }
        if facts.pressing {
            return Start::Skipped(Skip::Pressing);
        }
        if facts.menu_open {
            return Start::Skipped(Skip::MenuOpen);
        }
        self.state = State::Popping {
            until_ms: now_ms.saturating_add(stay_ms.max(1)),
            prev_tab,
        };
        Start::Popped { prev_tab }
    }

    /// 每帧推进（`takeover` = 用户正在操作岛；`expanded`/`animating` = 当前展开动画状态）。
    pub fn tick(&mut self, now_ms: u64, takeover: bool, expanded: bool, animating: bool) -> Tick {
        match self.state {
            State::Idle => Tick::Nothing,
            State::Popping { until_ms, prev_tab } => {
                if takeover {
                    self.state = State::Idle;
                    return Tick::Cancelled;
                }
                // 用户自己把岛收起来了（不是我们到点收的）→ 取消，不强制恢复 tab。
                if !expanded && !animating {
                    self.state = State::Idle;
                    return Tick::UserCollapsed;
                }
                if now_ms >= until_ms {
                    self.state = State::Closing { prev_tab };
                    return Tick::AutoCollapse;
                }
                Tick::Nothing
            }
            State::Closing { prev_tab } => {
                if takeover {
                    self.state = State::Idle;
                    return Tick::Cancelled;
                }
                // 收起动画结束才恢复 tab（避免关动画过程中 tab 跳变）。
                if !expanded && !animating {
                    self.state = State::Idle;
                    return Tick::RestoreTab { tab: prev_tab };
                }
                Tick::Nothing
            }
        }
    }
}

// ---------------------------------------------------------------- 单测

#[cfg(test)]
mod tests {
    use super::*;

    fn facts_collapsed() -> Facts {
        Facts {
            enabled: true,
            visible: true,
            ..Facts::default()
        }
    }

    #[test]
    fn disabled_skips_with_reason() {
        let mut m = AutoPop::new();
        let mut f = facts_collapsed();
        f.enabled = false;
        assert_eq!(
            m.try_start(0, &f, PanelTab::Media),
            Start::Skipped(Skip::Disabled)
        );
        assert!(!m.is_popping());
        assert_eq!(Skip::Disabled.reason(), "disabled", "验收日志固定字符串");
    }

    #[test]
    fn not_visible_skips() {
        let mut m = AutoPop::new();
        let mut f = facts_collapsed();
        f.visible = false;
        assert_eq!(m.try_start(0, &f, PanelTab::Media), Start::Skipped(Skip::NotVisible));
    }

    #[test]
    fn already_expanded_skips() {
        let mut m = AutoPop::new();
        let mut f = facts_collapsed();
        f.expanded = true;
        assert_eq!(
            m.try_start(0, &f, PanelTab::Media),
            Start::Skipped(Skip::AlreadyExpanded)
        );
        assert_eq!(Skip::AlreadyExpanded.reason(), "expanded");
    }

    #[test]
    fn animating_preview_input_drag_press_menu_skip() {
        let cases: [(fn(&mut Facts), Skip); 6] = [
            (|f| f.animating = true, Skip::Animating),
            (|f| f.preview = true, Skip::Preview),
            (|f| f.input_open = true, Skip::InputOpen),
            (|f| f.dragging = true, Skip::Dragging),
            (|f| f.pressing = true, Skip::Pressing),
            (|f| f.menu_open = true, Skip::MenuOpen),
        ];
        for (mutate, want) in cases {
            let mut m = AutoPop::new();
            let mut f = facts_collapsed();
            mutate(&mut f);
            assert_eq!(m.try_start(0, &f, PanelTab::Media), Start::Skipped(want), "{want:?}");
        }
    }

    #[test]
    fn tuck_line_and_tucked_skip() {
        let mut m = AutoPop::new();
        let mut f = facts_collapsed();
        f.tucked = true;
        f.tucked_line = true;
        assert_eq!(m.try_start(0, &f, PanelTab::Media), Start::Skipped(Skip::TuckLine));
        assert_eq!(Skip::TuckLine.reason(), "tuck-line");
        f.tucked_line = false;
        assert_eq!(m.try_start(0, &f, PanelTab::Media), Start::Skipped(Skip::Tucked));
    }

    #[test]
    fn pops_when_collapsed_and_idle() {
        let mut m = AutoPop::new();
        assert_eq!(
            m.try_start(1_000, &facts_collapsed(), PanelTab::Media),
            Start::Popped { prev_tab: PanelTab::Media }
        );
        assert!(m.is_popping());
    }

    #[test]
    fn stays_until_six_seconds_then_collapses() {
        let mut m = AutoPop::new();
        m.try_start(0, &facts_collapsed(), PanelTab::Media);
        assert_eq!(m.tick(5_999, false, true, false), Tick::Nothing, "6s 前不动");
        assert_eq!(m.tick(6_000, false, true, false), Tick::AutoCollapse, "到点收");
        // 收起动画中（expanded=false 但 animating=true）→ 还不能恢复 tab。
        assert_eq!(m.tick(6_100, false, false, true), Tick::Nothing);
        assert_eq!(
            m.tick(6_800, false, false, false),
            Tick::RestoreTab { tab: PanelTab::Media },
            "动画结束才恢复 tab"
        );
        assert!(!m.is_popping());
    }

    #[test]
    fn takeover_cancels_without_restore() {
        let mut m = AutoPop::new();
        m.try_start(0, &facts_collapsed(), PanelTab::Todo);
        assert_eq!(m.tick(2_000, true, true, false), Tick::Cancelled);
        assert_eq!(m.tick(7_000, false, true, false), Tick::Nothing, "取消后不再自动收");
        assert!(!m.is_popping());
    }

    #[test]
    fn user_collapse_during_pop_cancels() {
        let mut m = AutoPop::new();
        m.try_start(0, &facts_collapsed(), PanelTab::Media);
        // 用户手动收起（不是我们到点收）：取消，不强制恢复 tab。
        assert_eq!(m.tick(1_000, false, false, true), Tick::Nothing, "动画中先不判");
        assert_eq!(m.tick(1_200, false, false, false), Tick::UserCollapsed);
        assert!(!m.is_popping());
    }

    #[test]
    fn second_notice_does_not_reopen_or_extend() {
        let mut m = AutoPop::new();
        m.try_start(0, &facts_collapsed(), PanelTab::Media);
        // 弹出期间又来新通知：合并，不重开、不重置 deadline。
        assert_eq!(
            m.try_start(3_000, &facts_collapsed(), PanelTab::Media),
            Start::AlreadyPopping
        );
        assert_eq!(m.tick(6_000, false, true, false), Tick::AutoCollapse, "deadline 仍是首条 +6s");
    }

    #[test]
    fn takeover_during_closing_cancels_restore() {
        let mut m = AutoPop::new();
        m.try_start(0, &facts_collapsed(), PanelTab::Media);
        assert_eq!(m.tick(6_000, false, true, false), Tick::AutoCollapse);
        assert_eq!(m.tick(6_100, true, false, true), Tick::Cancelled);
        assert_eq!(m.tick(7_000, false, false, false), Tick::Nothing);
    }

    #[test]
    fn stay_ms_from_settings_controls_deadline() {
        // v0.6.9：停留时长由设置（1..=10s）决定；到点才 AutoCollapse。
        for stay in [1_000u64, 3_000, 6_000, 10_000] {
            let mut m = AutoPop::new();
            assert_eq!(
                m.try_start_with_stay(0, &facts_collapsed(), PanelTab::Media, stay),
                Start::Popped { prev_tab: PanelTab::Media }
            );
            assert_eq!(m.tick(stay - 1, false, true, false), Tick::Nothing, "stay={stay} 未到点");
            assert_eq!(m.tick(stay, false, true, false), Tick::AutoCollapse, "stay={stay} 到点");
        }
    }

    #[test]
    fn poll_interval_decision_table() {
        assert_eq!(poll_interval_ms(true, false, false, 2_000), Some(500), "消息页前台优先");
        assert_eq!(poll_interval_ms(true, true, true, 2_000), Some(500), "前台压过后台");
        assert_eq!(poll_interval_ms(false, true, true, 2_000), Some(2_000), "自动弹出后台检测");
        assert_eq!(poll_interval_ms(false, false, true, 2_000), None, "开关关 → 暂停");
        assert_eq!(poll_interval_ms(false, true, false, 2_000), None, "岛不可见/不收起 → 暂停");
        assert_eq!(poll_interval_ms(false, true, true, 0), Some(100), "非法间隔下限保护");
        assert_eq!(poll_interval_ms(false, true, true, 3_000), Some(3_000), "可调 3s");
    }
}
