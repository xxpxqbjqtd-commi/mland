//! `settings_ui` 单元测试（v0.10.0：双栏卡片 + 紧凑行高）。
//!
//! 从 `settings_ui.rs` 拆出（原 1000+ 行内联测试），保持 `cfg(test)` 编译、不改生产代码路径。
//! 子模块用 `use super::super::*;` 取父模块（`settings_ui`）的私有常量/函数（子模块可访问祖先私有项），
//! 行工厂集中在 [`testkit`]。
//!
//! 真源几何（1088×672 DIP 面板，150% DPI）：
//! - 左栏容器 (12,46)-(212,660)；右容器 (228,46)-(1076,660)；
//! - 卡片区可视窗口 (240,92)-(1064,648)：宽 824、高 **556**；
//! - 两列各 **405**、列距 14；卡片内宽 **377**；行高 **44**；卡片内边距 14、标题带 22、圆角 16。

// ---------------------------------------------------------------- 行工厂

mod testkit {
    use super::super::*;

    pub(crate) fn header(label: &'static str) -> Row {
        Row {
            kind: RowKind::Header,
            label,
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
        }
    }

    pub(crate) fn slider(label: &'static str, min: i32, max: i32, value: i32, unit: &'static str) -> Row {
        Row {
            kind: RowKind::Slider,
            label,
            desc: "示例描述",
            unit,
            min,
            max,
            step: 1,
            value,
            value_text: "",
            format: RowFormat::Auto,
            options: &[],
            disabled: false,
            choices_disabled: 0,
        }
    }

    pub(crate) fn choice(
        label: &'static str,
        options: &'static [&'static str],
        value: i32,
    ) -> Row {
        Row {
            kind: RowKind::Choice,
            label,
            desc: "示例描述",
            unit: "",
            min: 0,
            max: (options.len() as i32 - 1).max(0),
            step: 1,
            value,
            value_text: "",
            format: RowFormat::Auto,
            options,
            disabled: false,
            choices_disabled: 0,
        }
    }

    pub(crate) fn toggle(label: &'static str, value: i32) -> Row {
        Row {
            kind: RowKind::Toggle,
            label,
            desc: "示例描述",
            unit: "",
            min: 0,
            max: 1,
            step: 1,
            value,
            value_text: "",
            format: RowFormat::Auto,
            options: &[],
            disabled: false,
            choices_disabled: 0,
        }
    }

      pub(crate) fn action(label: &'static str, options: &'static [&'static str], desc: &'static str) -> Row {
          Row {
              kind: RowKind::Action,
            label,
            desc,
            unit: "",
            min: 0,
            max: 0,
            step: 0,
            value: 0,
            value_text: "",
            format: RowFormat::Auto,
            options,
            disabled: false,
              choices_disabled: 0,
          }
      }

      /// v0.26.3：并排双动作按钮行（options 四项；choices_disabled bit0/bit1 逐按钮置灰）。
      pub(crate) fn action_pair(
          label: &'static str,
          options: &'static [&'static str],
          choices_disabled: u8,
      ) -> Row {
          Row {
              kind: RowKind::ActionPair,
              label,
              desc: "功能区顺序 2/5",
              unit: "",
              min: 0,
              max: 0,
              step: 0,
              value: 0,
              value_text: "",
              format: RowFormat::Auto,
              options,
              disabled: false,
              choices_disabled,
          }
      }

    pub(crate) fn info(label: &'static str, value_text: &'static str) -> Row {
        Row {
            kind: RowKind::Info,
            label,
            desc: "示例描述",
            unit: "",
            min: 0,
            max: 0,
            step: 0,
            value: 0,
            value_text,
            format: RowFormat::Auto,
            options: &[],
            disabled: false,
            choices_disabled: 0,
        }
    }

    pub(crate) fn half_sec(value: i32) -> Row {
        Row {
            kind: RowKind::Slider,
            label: "歌词偏移",
            desc: "歌词相对进度偏移",
            unit: " s",
            min: -12,
            max: 12,
            step: 1,
            value,
            value_text: "",
            format: RowFormat::HalfSec,
            options: &[],
            disabled: false,
            choices_disabled: 0,
        }
    }
}

// ---------------------------------------------------------------- 渲染重入保护（原样保留）

mod render_guard_tests {
    use super::super::{RenderGuard, RENDERING};
    use std::sync::atomic::Ordering;
    use std::sync::Mutex;

    /// 两个测试都改全局 RENDERING，串行跑避免互相干扰。
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn render_guard_releases_on_panic() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        RENDERING.store(false, Ordering::Relaxed);
        let prev_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let res = std::panic::catch_unwind(|| {
            let _g = RenderGuard::acquire().expect("guard acquired");
            panic!("simulated D2D panic while rendering");
        });
        std::panic::set_hook(prev_hook);
        assert!(res.is_err(), "panic should be caught");
        assert!(
            !RENDERING.load(Ordering::Relaxed),
            "RAII Drop must reset RENDERING even on panic"
        );
        assert!(
            RenderGuard::acquire().is_some(),
            "next frame must be able to acquire again"
        );
    }

    #[test]
    fn render_guard_blocks_reentry_and_releases_on_drop() {
        let _serial = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        RENDERING.store(false, Ordering::Relaxed);
        {
            let _g = RenderGuard::acquire().expect("first acquire");
            assert!(
                RenderGuard::acquire().is_none(),
                "nested WM_PAINT re-entry must be skipped while rendering"
            );
        }
        assert!(
            !RENDERING.load(Ordering::Relaxed),
            "Drop must reset RENDERING on normal exit"
        );
        assert!(RenderGuard::acquire().is_some(), "later frame can acquire");
    }
}

// ---------------------------------------------------------------- with_ui 重入保护（v0.26.22）

mod ui_borrow_guard_tests {
    use super::super::*;

    #[test]
    fn borrow_guard_defers_repaint_and_rejects_reentry() {
        // 默认/借用外：允许同步 UpdateWindow（repaint 的既有语义）。
        assert_eq!(ui_borrow_depth(), 0);
        assert!(repaint_sync_allowed());

        let outer = with_ui_borrow(|| {
            assert_eq!(ui_borrow_depth(), 1);
            assert!(
                !repaint_sync_allowed(),
                "borrow 内的 repaint 必须延后 UpdateWindow，不能同步派发 WM_PAINT"
            );
            // 嵌套 with_ui 必须在取第二个 &mut Ui 之前被拒绝。
            assert!(
                with_ui_borrow(|| 2).is_none(),
                "nested with_ui must be rejected, not alias &mut Ui"
            );
            assert_eq!(ui_borrow_depth(), 1, "被拒绝的嵌套不能改变外层深度");
            7
        });
        assert_eq!(outer, Some(7));
        assert_eq!(ui_borrow_depth(), 0, "guard 退出后深度必须归零");
        assert!(repaint_sync_allowed());
    }

    #[test]
    fn borrow_guard_releases_on_panic() {
        assert_eq!(ui_borrow_depth(), 0);
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = with_ui_borrow(|| panic!("simulated panic while holding Ui borrow"));
        }));
        assert!(res.is_err());
        assert_eq!(ui_borrow_depth(), 0, "panic 展开也必须通过 Drop 归零");
        assert!(repaint_sync_allowed());
        assert!(with_ui_borrow(|| 1).is_some(), "后续借用必须能重新进入");
        assert_eq!(ui_borrow_depth(), 0);
    }
}

// ---------------------------------------------------------------- 窗口 / 卡片布局

mod card_layout_tests {
    use super::super::*;
    use super::testkit::*;

    pub(crate) const DIP_W: f32 = 1088.0;
    pub(crate) const DIP_H: f32 = 672.0;

    pub(crate) fn layout_of(rows: &[Row], scroll: f32) -> Layout {
        layout(DIP_W, DIP_H, rows, scroll)
    }

    /// 外观分区 20 个显示行（v0.11.0：6 张卡 —— 材质 4 / 尺寸 4 / 位置 1 / 文字 2 / 显示 2 / 界面 1）。
    pub(crate) fn appearance_rows() -> Vec<Row> {
        vec![
            header("材质参数"),
            slider("圆角（随高·>63仅展开）", 0, 120, 55, ""),
            slider("带宽（随高）", 4, 100, 45, ""),
            slider("色散", 0, 24, 7, ""),
            choice("色调（浅色桌面较淡）", &["通透", "深色", "跟随系统"], 0),
            header("尺寸"),
            slider("收起宽", 160, 720, 340, " pt"),
            slider("收起高", 26, 60, 38, " pt"),
            slider("展开宽", 400, 1200, 640, " pt"),
            slider("展开高", 160, 520, 320, " pt"),
            header("位置"),
            action("恢复默认位置", &["恢复", "再点一次确认", "reset-pos"], "移回当前屏幕顶部正中"),
            header("文字"),
            choice("字体族", &["系统默认", "微软雅黑", "思源黑体"], 0),
            slider("字号缩放", 80, 150, 100, " %"),
            header("显示"),
            choice("帧率", &["30", "60", "120", "无上限"], 1),
            info("显示器刷新率", "120 Hz（120 档可用）"),
            header("界面"),
            choice("界面主题", &["跟随系统", "浅色", "深色"], 0),
        ]
    }

    #[test]
    fn window_regions_are_compact_and_fixed() {
        let l = layout_of(&appearance_rows(), 0.0);
        assert_eq!(l.left_cont.left, 12.0);
        // v0.23.0：原生标题栏取代自绘标题行 → 内容顶 = PANEL_INSET 12（旧 34+12=46）。
        assert_eq!(l.left_cont.top, 12.0);
        assert_eq!(l.left_cont.right, 212.0, "左栏宽 200 DIP（原 210）");
        assert_eq!(l.left_cont.bottom, 660.0);
        assert_eq!(l.right_cont.left, 228.0, "左栏 + 间距 16");
        assert_eq!(l.right_cont.right, 1076.0);
        // 卡片区可视窗口：宽 824、高 590（v0.23.0：标题行 0，比旧高 34）。
        assert_eq!(l.row_view.left, 240.0);
        assert_eq!(l.row_view.top, 58.0);
        assert_eq!(l.row_view.right, 1064.0);
        assert_eq!(l.row_view.bottom, 648.0);
        assert!((l.rows.view_h - 590.0).abs() < 1e-3);
        // 卡片尺寸：405 宽、内宽 377。
        assert_eq!(l.cards.len(), 6, "外观 6 个分组 = 6 张卡（v0.11.0 +界面）");
        assert!((l.cards[0].rect.right - l.cards[0].rect.left - 405.0).abs() < 1e-3);
        assert!((l.cards[0].rect.right - l.cards[0].rect.left - 2.0 * CARD_PAD - CARD_INNER_W).abs() < 1e-3);
        assert!((ROW_H - 44.0).abs() < 1e-6);
        assert!((CARD_PAD - 14.0).abs() < 1e-6);
        assert!((CARD_TITLE_H - 22.0).abs() < 1e-6);
        // v0.23.1：卡片圆角由 16 统一为 12 DIP（与面板/容器/导航一致）。
        assert!((CARD_R - 12.0).abs() < 1e-6);
        assert!((CARD_GAP - 14.0).abs() < 1e-6);
        assert!((COL_GAP - 14.0).abs() < 1e-6);
    }

    #[test]
    fn appearance_cards_flow_into_two_balanced_columns() {
        let l = layout_of(&appearance_rows(), 0.0);
        // 列高均衡（最优子集，v0.11.0：6 卡 486 vs 486）：
        // 左列 = 材质(4)+位置(1)+文字(2)；右列 = 尺寸(4)+显示(2)+界面(1)。
        // （6 卡多组合同为 486/486，按「首卡在左列」取最小 mask = {0,2,3}。）
        assert_eq!(l.cards.iter().map(|c| c.col).collect::<Vec<_>>(), vec![0, 1, 0, 0, 1, 1]);
        // 卡片高度 = 14*2 + 22 + 44*n。
        let hs: Vec<f32> = l.cards.iter().map(|c| c.rect.bottom - c.rect.top).collect();
        assert_eq!(hs, vec![226.0, 226.0, 94.0, 138.0, 138.0, 94.0]);
        // 列 x：左列 240 / 右列 659（405 + 14）。
        assert_eq!(l.cards[0].rect.left, 240.0);
        assert_eq!(l.cards[1].rect.left, 659.0);
        assert_eq!(l.cards[2].rect.left, 240.0);
        assert_eq!(l.cards[3].rect.left, 240.0);
        assert_eq!(l.cards[4].rect.left, 659.0);
        assert_eq!(l.cards[5].rect.left, 659.0);
        // 列内 y：卡片高 + 14 间距。
        assert_eq!(l.cards[0].rect.top, 58.0);
        assert_eq!(l.cards[1].rect.top, 58.0);
        assert_eq!(l.cards[2].rect.top, 58.0 + 226.0 + CARD_GAP);
        assert_eq!(
            l.cards[3].rect.top,
            58.0 + 226.0 + CARD_GAP + 94.0 + CARD_GAP,
            "文字卡在左列位置卡之下"
        );
        assert_eq!(l.cards[4].rect.top, 58.0 + 226.0 + CARD_GAP, "显示卡在右列尺寸卡之下");
        assert_eq!(
            l.cards[5].rect.top,
            58.0 + 226.0 + CARD_GAP + 138.0 + CARD_GAP,
            "界面卡在右列显示卡之下"
        );
        // 内容高 = 较高列；一屏放下（这正是改版目标：无滚动条）。
        assert!((l.rows.content_h - 486.0).abs() < 1e-3);
        assert!(
            l.rows.content_h < 226.0 + 226.0 + 94.0 + 138.0 + 138.0 + 94.0,
            "两列均衡：内容高必须小于全部卡片简单相加"
        );
        assert_eq!(l.rows.scroll_max, 0.0, "外观 20 个显示行一屏放下");
        // 两列最后一卡底边都在 58 + 486 = 544，不越出可视区 648。
        assert!((l.cards[3].rect.bottom - 544.0).abs() < 1e-3);
        assert!((l.cards[5].rect.bottom - 544.0).abs() < 1e-3);
        for i in 0..l.cards.len() {
            assert!(l.cards[i].rect.bottom <= l.row_view.bottom + 1e-3, "card {i} 越出视区");
        }
        assert!(scroll_thumb(&l).is_none(), "内容不足一屏时不显示滚动条");
    }

    #[test]
    fn every_section_fits_without_scrolling() {
        // 其余 4 个分区（组/行数与真实数据一致）：全部一屏放下。
        let habits = vec![
            header("展开"),
            choice("展开方式", &["点击展开", "悬停展开"], 1),
            slider("悬停展开延迟", 0, 8, 2, " s"),
            header("收起"),
            slider("展开后自动收起", 0, 15, 3, " s"),
            header("贴边"),
            slider("贴边等待", 2, 10, 5, " s"),
            toggle("永不贴边", 0),
        ];
        let media = vec![
            header("歌词"),
            slider("歌词显示行数", 1, 7, 3, " 行"),
            half_sec(0),
        ];
        let notice = vec![
            header("消息"),
            slider("消息显示条数", 1, 5, 3, " 条"),
            toggle("新消息自动弹出", 1),
            slider("弹出停留", 1, 10, 6, " s"),
            toggle("QQ 独立消息通道", 1),
            toggle("微信通道（实验）", 1),
            toggle("通道轮询兜底", 1),
        ];
        let system = vec![
            header("通用"),
            choice("语言", &["中文", "英文"], 0),
            header("启动"),
            toggle("开机自启", 0),
            header("关于"),
            info("版本", "0.9.2"),
            info("日志文件", "D:\\Documents\\deepseek-harness\\default-workspace\\island-rs\\target\\mland.log"),
            action("导出日志", &["导出…", "请稍候…", "export-logs"], "打包日志与系统信息"),
            action("导出设置", &["导出…", "请稍候…", "export-settings"], "保存当前设置到文件"),
            action("导入设置", &["导入…", "请稍候…", "import-settings"], "从文件恢复设置"),
        ];
        for (name, rows, want_h) in [
            ("habits", habits, 246.0f32),
            ("media", media, 138.0),
            ("notice", notice, 314.0),
            ("system", system, 270.0),
        ] {
            let l = layout_of(&rows, 0.0);
            assert!((l.rows.content_h - want_h).abs() < 1e-3, "{name} content_h={} want={want_h}", l.rows.content_h);
            assert_eq!(l.rows.scroll_max, 0.0, "{name} 必须一屏放下");
            assert!(scroll_thumb(&l).is_none(), "{name} 不应显示滚动条");
            // 所有行完整落在视区内（无截断/溢出）。
            for i in 0..rows.len() {
                let rr = row_rect(&l, i);
                assert!(rr.top >= l.row_view.top - 0.01, "{name} row {i} top 溢出");
                assert!(rr.bottom <= l.row_view.bottom + 0.01, "{name} row {i} bottom 溢出");
            }
        }
    }

    #[test]
    fn rows_live_inside_their_card_and_are_adjacent() {
        let l = layout_of(&appearance_rows(), 0.0);
        for card in &l.cards {
            let inner_left = card.rect.left + CARD_PAD;
            let inner_right = card.rect.right - CARD_PAD;
            // 卡片标题（Header 行）矩形 = 标题带。
            if let Some(h) = card.header {
                let hr = row_rect(&l, h);
                assert!((hr.top - (card.rect.top + CARD_PAD)).abs() < 1e-3);
                assert!((hr.bottom - hr.top - CARD_TITLE_H).abs() < 1e-3);
                assert!((hr.left - inner_left).abs() < 1e-3);
                assert!((hr.right - inner_right).abs() < 1e-3);
            }
            let mut prev_bottom: Option<f32> = None;
            for i in card.first..card.end {
                let rr = row_rect(&l, i);
                assert!((rr.left - inner_left).abs() < 1e-3, "行左边界 = 卡内左缘");
                assert!((rr.right - inner_right).abs() < 1e-3, "行右边界 = 卡内右缘");
                assert!((rr.bottom - rr.top - ROW_H).abs() < 1e-3, "行高 44");
                if let Some(pb) = prev_bottom {
                    assert!((rr.top - pb).abs() < 1e-3, "卡内行相邻（无行距）");
                }
                prev_bottom = Some(rr.bottom);
            }
            // 最后一行底 + 内边距 = 卡片底。
            if card.end > card.first {
                let last = row_rect(&l, card.end - 1);
                assert!((last.bottom + CARD_PAD - card.rect.bottom).abs() < 1e-3);
            }
        }
        // 两列卡片不重叠（x 区间不相交）。
        for a in &l.cards {
            for b in &l.cards {
                if a.col != b.col {
                    assert!(a.rect.right <= b.rect.left || b.rect.right <= a.rect.left);
                }
            }
        }
    }

    #[test]
    fn long_card_scrolls_and_hit_test_translates() {
        // 1 张卡 + 14 行：card_h = 28 + 22 + 14*44 = 666 > 视口 590（v0.23.0 标题行 0）→ scroll_max = 76。
        let mut rows = vec![header("示例分组")];
        rows.extend((0..14).map(|_| slider("示例滑杆", 0, 100, 30, "")));
        let top = layout_of(&rows, 0.0);
        assert!((top.rows.content_h - 666.0).abs() < 1e-3);
        assert!((top.rows.scroll_max - 76.0).abs() < 1e-3);
        assert!(scroll_thumb(&top).is_some(), "内容超出时滚动条必须显示");
        // v0.23.0：视口高 590（旧 556）→ 第 13 行变成部分可见；用最后一行（第 14 行 = 最后一个滑杆）验证滚出/滚回。
        let r13_top = row_rect(&top, 14);
        assert!(r13_top.top > top.row_view.bottom, "offset=0 时最后一行滚出视区");
        let cx = (r13_top.left + r13_top.right) * 0.5;
        assert_eq!(hit_row_at(&top, rows.len(), cx, r13_top.top + 2.0), None, "视区外不可点");
        // 滚到底：最后一行完整落在视区内，同一坐标可命中。
        let bottom = layout_of(&rows, top.rows.scroll_max);
        let r13 = row_rect(&bottom, 14);
        assert!(r13.top >= bottom.row_view.top - 0.01);
        assert!(r13.bottom <= bottom.row_view.bottom + 0.01);
        let cy = (r13.top + r13.bottom) * 0.5;
        assert_eq!(hit_row_at(&bottom, rows.len(), cx, cy), Some(14));
        // 每一行的矩形整体上移 scroll 距离（绘制/命中同源）。
        for i in 0..rows.len() {
            let a = row_rect(&top, i).top;
            let b = row_rect(&bottom, i).top;
            assert!(((a - b) - top.rows.scroll_max).abs() < 1e-3, "row {i} 偏移 = scroll");
        }
    }

    #[test]
    fn hit_test_clips_to_viewport() {
        let mut rows = vec![header("g")];
        rows.extend((0..14).map(|_| slider("x", 0, 100, 0, "")));
        let l = layout_of(&rows, 0.0);
        let x = l.row_view.left + 40.0;
        // 分区标题区域（视区之上）/容器底部内边距（视区之下）：即使有行矩形也不能命中。
        assert_eq!(hit_row_at(&l, rows.len(), x, l.row_view.top - 5.0), None);
        assert_eq!(hit_row_at(&l, rows.len(), x, l.row_view.bottom + 5.0), None);
    }

    // ---- 滚轮/滚动条 ----

    #[test]
    fn wheel_step_is_1_8_rows_about_79dip() {
        let mut rows = vec![header("g")];
        rows.extend((0..14).map(|_| slider("x", 0, 100, 0, "")));
        let l = layout_of(&rows, 0.0);
        let step = WHEEL_ROWS * (l.row_h + l.row_gap); // 1.8 * 44 = 79.2 DIP
        assert!((WHEEL_ROWS - 1.8).abs() < 1e-6);
        assert!((step - 79.2).abs() < 1e-2, "一格滚轮应 ~79 DIP，实际 {step}");
        assert!(step > 60.0 && step < 120.0);
    }

    #[test]
    fn wheel_20_times_never_exceeds_max() {
        let mut rows = vec![header("g")];
        rows.extend((0..14).map(|_| slider("x", 0, 100, 0, "")));
        let l = layout_of(&rows, 0.0);
        let max = l.rows.scroll_max;
        let step = WHEEL_ROWS * (l.row_h + l.row_gap);
        let mut off = 0.0f32;
        for _ in 0..20 {
            off = clamp_scroll(off + step, max);
        }
        assert!((off - max).abs() < 1e-3, "连续滚 20 次停在 max，不越界");
        for _ in 0..20 {
            off = clamp_scroll(off - step, max);
        }
        assert_eq!(off, 0.0, "连续反向滚 20 次停在 0");
        // 内容不足一屏时 offset 恒 0（滚轮不崩）。
        let short = layout_of(&[header("g"), slider("x", 0, 1, 0, "")], 123.0);
        assert_eq!(short.row_scroll, 0.0);
    }

    #[test]
    fn scroll_thumb_length_is_proportional_and_thin() {
        let mut rows = vec![header("g")];
        rows.extend((0..14).map(|_| slider("x", 0, 100, 0, "")));
        let l = layout_of(&rows, 0.0);
        let thumb = scroll_thumb(&l).expect("scrollable");
        let ratio = l.rows.view_h / l.rows.content_h;
        assert!(((thumb.bottom - thumb.top) - l.rows.view_h * ratio).abs() < 1e-3);
        assert!((thumb.right - thumb.left - SCROLLBAR_W).abs() < 1e-3);
        assert!((SCROLLBAR_W - 2.0).abs() < 1e-6, "v0.10.0 滚动条 2 DIP（原 3）");
        assert!((SCROLLBAR_RIGHT_PAD - 4.0).abs() < 1e-6);
        assert!((l.right_cont.right - thumb.right - SCROLLBAR_RIGHT_PAD).abs() < 1e-3);
        // 滑块的上下端都不越出行可视窗口。
        let bottom = layout_of(&rows, l.rows.scroll_max);
        let tb = scroll_thumb(&bottom).expect("scrollable");
        assert!((tb.bottom - l.row_view.bottom).abs() < 1e-3);
    }

    // ---- 平滑动画（目标值 → 当前值 指数平滑；逻辑不变，目标改成 79.2 DIP）----

    fn simulate_anim(from: f32, to: f32) -> (u32, Vec<f32>, f32, u32) {
        let mut current = from;
        let mut frames = 0u32;
        let mut samples: Vec<f32> = Vec::new();
        loop {
            let ms = frames * SCROLL_TIMER_MS;
            let (next, settled) = anim_step(current, to, frames, ms as f32);
            current = next;
            frames += 1;
            assert!(frames < 64, "动画必须收敛（防死循环）");
            if settled {
                return (frames, samples, current, (frames - 1) * SCROLL_TIMER_MS);
            }
            samples.push(current);
        }
    }

    #[test]
    fn easing_smooth_settles_in_150_300ms_with_samples() {
        let target = WHEEL_ROWS * ROW_H;
        let (frames, samples, at, ms) = simulate_anim(0.0, target);
        assert!(frames >= 6, "一次滚动至少 6 帧过渡，实际 {frames}");
        assert!(samples.len() >= 5, "至少 5 个中间 offset 采样，实际 {}", samples.len());
        assert!((150..=300).contains(&ms), "收敛时长应 150–300ms，实际 {ms}ms");
        assert!((at - target).abs() < 1e-3, "最终 current == target");
        let mut prev = 0.0f32;
        for v in &samples {
            assert!(*v > prev, "指数平滑必须单调逼近");
            assert!(*v < target, "不得越过 target（不过冲）");
            prev = *v;
        }
    }

    #[test]
    fn easing_no_overshoot_up_down_and_tiny_delta() {
        for (from, to) in [(0.0f32, 79.2f32), (110.0, 0.0), (79.2, 110.0)] {
            let mut cur = from;
            let mut frames = 0u32;
            loop {
                let (next, settled) = anim_step(cur, to, frames, frames as f32 * 16.0);
                if settled {
                    assert!((next - to).abs() < 1e-3, "收敛值必须等于 target");
                    break;
                }
                let lo = from.min(to) - 1e-3;
                let hi = from.max(to) + 1e-3;
                assert!(next >= lo && next <= hi, "current 必须留在 [from,to] 内，实际 {next}");
                cur = next;
                frames += 1;
                assert!(frames < 64);
            }
        }
        let (next, settled) = anim_step(10.0, 10.2, 0, 0.0);
        assert!(settled);
        assert!((next - 10.2).abs() < 1e-6);
        let (next, settled) = anim_step(50.0, 50.0, 0, 0.0);
        assert!(settled);
        assert_eq!(next, 50.0);
    }

    #[test]
    fn easing_time_cap_prevents_long_tail() {
        let target = WHEEL_ROWS * ROW_H;
        let (frames, _, at, ms) = simulate_anim(0.0, target);
        assert!(frames <= 18, "时长上限应把帧数压在 ≤18，实际 {frames}");
        assert!((at - target).abs() < 1e-3);
        assert!(ms <= 300, "收敛必须 ≤300ms，实际 {ms}ms");
    }

    // ---- task-32：拖动窗口增量（屏幕坐标，无反馈回路；逻辑不变）----

    #[test]
    fn drag_delta_uses_screen_coords() {
        let (nx, ny) = drag_target_pos((500, 300), (900, 400), (1020, 481));
        assert_eq!((nx, ny), (620, 381), "窗口位移必须精确等于屏幕光标位移");
        let (nx, ny) = drag_target_pos((500, 300), (900, 400), (860, 360));
        assert_eq!((nx, ny), (460, 260));
        let (nx, ny) = drag_target_pos((500, 300), (900, 400), (900, 400));
        assert_eq!((nx, ny), (500, 300));
    }

    #[test]
    fn scroll_target_clamped_to_bounds() {
        let mut rows = vec![header("g")];
        rows.extend((0..14).map(|_| slider("x", 0, 100, 0, "")));
        let l = layout_of(&rows, 0.0);
        let max = l.rows.scroll_max;
        assert_eq!(clamp_scroll(-10.0, max), 0.0);
        assert_eq!(clamp_scroll(max + 50.0, max), max);
        assert_eq!(clamp_scroll(100.0, 0.0), 0.0);
    }
}

// ---------------------------------------------------------------- 行内文案/控件几何

mod row_geometry_tests {
    use super::super::*;
    use super::card_layout_tests::{appearance_rows, layout_of};
    use super::contrast;
    use super::testkit::*;

    /// 标签/描述/控件的横向槽位与 `label_slot_dip`/`desc_slot_dip`（文案测试同源）一致，且互不重叠。
    #[test]
    fn label_and_desc_slots_match_shared_budget() {
        let l = layout_of(&appearance_rows(), 0.0);
        // 外观显示行：0 材质标题 / 1..=4 材质行 / 5 尺寸标题 / 6..=9 尺寸行 / 10 位置标题 /
        // 11 动作 / 12 文字标题 / 13 字体族 / 14 字号 / 15 显示标题 / 16 帧率 / 17 刷新率。
        for i in [1usize, 4, 6, 11, 13, 16, 17] {
            let row = &appearance_rows()[i];
            let lr = label_rect(&l, i, row);
            let dr = desc_rect(&l, i, row);
            let n_opt = row.options.len();
            let want_label_slot = if row.kind == RowKind::Info {
                CARD_INNER_W - ROW_INSET - INFO_VALUE_W - LABEL_GAP
            } else {
                label_slot_dip(row.kind, n_opt)
            };
            assert!(
                ((lr.right - lr.left) - want_label_slot).abs() < 1e-3,
                "row {i} label slot {} != {want_label_slot}",
                lr.right - lr.left
            );
            // 标签第一行 / 描述第二行：13 DIP + 11 DIP 两行排版。
            assert!((lr.top - (row_rect(&l, i).top + 5.0)).abs() < 1e-3);
            assert!((lr.bottom - lr.top - 17.0).abs() < 1e-3);
            assert!((dr.top - (row_rect(&l, i).top + 22.0)).abs() < 1e-3);
            assert!((dr.bottom - dr.top - 15.0).abs() < 1e-3);
            // 描述不压控件；Info 行值只占标签行，描述可占满整行。
            if row.kind == RowKind::Info {
                assert!((dr.right - row_rect(&l, i).right).abs() < 1e-3);
            } else {
                assert!((dr.right - lr.right).abs() < 1e-3, "row {i} 描述与标签同宽");
                assert!(lr.right <= control_left(&l, i, row) + 1e-3);
            }
            // 标签槽位与共享预算一致（text_fits_slots 直接用 label_slot_dip/desc_slot_dip）。
            let row_left = row_rect(&l, i).left + ROW_INSET;
            let actual_slot = control_left(&l, i, row) - row_left;
            assert!((label_slot_dip(row.kind, n_opt) - actual_slot).abs() < 1e-3);
            let want_desc_slot = if row.kind == RowKind::Info { CARD_INNER_W - ROW_INSET } else { actual_slot };
            assert!((desc_slot_dip(row.kind, n_opt) - want_desc_slot).abs() < 1e-3);
            // 标签/描述从行左内缩 8 开始（焦点竖条在 +3、宽 2，不压文字）。
            assert!((lr.left - row_left).abs() < 1e-3);
            assert!((dr.left - row_left).abs() < 1e-3);
        }
    }

    #[test]
    fn slider_track_value_toggle_action_rects_are_right_anchored() {
        let l = layout_of(&appearance_rows(), 0.0);
        // Slider（材质行 1）：值槽贴右、轨道在值左侧、间距 4。
        let r = row_rect(&l, 1);
        let (tx, tw, cy) = track_rects(&l, 1);
        assert!((tw - TRACK_W).abs() < 1e-3);
        assert!((tx + tw - (r.right - VALUE_W - VALUE_GAP)).abs() < 1e-3);
        assert!((cy - (r.top + r.bottom) * 0.5).abs() < 1e-3);
        let vr = value_rect(&l, 1);
        assert!((vr.right - r.right).abs() < 1e-3, "数值贴行右缘");
        assert!((vr.left - (r.right - VALUE_W)).abs() < 1e-3);
        // Choice（色调行 4）：3 胶囊总宽 188，右端贴行右缘。
        let rc = row_rect(&l, 4);
        let pills = choice_rects(&l, 4, 3);
        assert!((pills[2].right - rc.right).abs() < 1e-3);
        assert!((pills[0].left - (rc.right - (3.0 * PILL_W + 2.0 * PILL_GAP))).abs() < 1e-3);
        assert!((pills[0].right - pills[0].left - PILL_W).abs() < 1e-3);
        assert!((pills[0].bottom - pills[0].top - PILL_H).abs() < 1e-3);
        // Action（位置行 11）：按钮 120×26 贴右。
        let ra = row_rect(&l, 11);
        let br = action_button_rect(&l, 11);
        assert!((br.right - ra.right).abs() < 1e-3);
        assert!((br.right - br.left - ACTION_W).abs() < 1e-3);
        assert!((br.bottom - br.top - ACTION_H).abs() < 1e-3);
        // Info（刷新率行 17）：值 180 贴右，与标签同一行。
        let ri = row_rect(&l, 17);
        let ir = info_value_rect(&l, 17);
        assert!((ir.right - ri.right).abs() < 1e-3);
        assert!((ir.left - (ri.right - INFO_VALUE_W)).abs() < 1e-3);
        let lr = label_rect(&l, 17, &appearance_rows()[17]);
        assert!((lr.right - (ir.left - LABEL_GAP)).abs() < 1e-3);
        // Toggle（借用操作习惯的分区布局）：44×24 贴右。
        let habits = vec![header("贴边"), toggle("永不贴边", 0)];
        let lh = layout_of(&habits, 0.0);
        let rr = row_rect(&lh, 1);
        let tr = toggle_rect(&lh, 1);
        assert!((tr.right - rr.right).abs() < 1e-3);
        assert!((tr.right - tr.left - TOGGLE_W).abs() < 1e-3);
        assert!((tr.bottom - tr.top - TOGGLE_H).abs() < 1e-3);
    }

    #[test]
    fn focus_visual_is_accent_bar_on_focus_row_both_themes() {
        // v0.11.0：焦点 = 焦点底（浅色白 / 深色 #3A3A42）+ 左侧 2 DIP accent 竖条 + accent 30% 细环。
        // 两套主题下焦点底都必须明显区别于卡底 / hover 底。
        for (dark, want) in [(false, (255, 255, 255)), (true, (58, 58, 66))] {
            let pal = palette(dark);
            let cc = color(pal.row_focus_bg);
            assert_eq!(
                (
                    (cc.r * 255.0).round() as i32,
                    (cc.g * 255.0).round() as i32,
                    (cc.b * 255.0).round() as i32
                ),
                want,
                "焦点底(dark={dark})"
            );
            assert_ne!(
                pal.row_focus_bg & 0xFFFFFF,
                pal.card_bg & 0xFFFFFF,
                "焦点底必须区别于卡底(dark={dark})"
            );
            assert_ne!(
                pal.row_focus_bg & 0xFFFFFF,
                pal.row_hover & 0xFFFFFF,
                "焦点底必须区别于 hover 底(dark={dark})"
            );
            let accent = color(pal.accent);
            assert!(accent.b > accent.r + 0.5, "accent 是蓝色(dark={dark})");
            // accent 竖条对卡底/焦点底都要可辨（图形对比度 ≥ 3:1）。
            assert!(
                contrast(pal.accent, pal.card_bg) >= 3.0,
                "焦点竖条对卡底不足 3:1 (dark={dark}): {:.2}",
                contrast(pal.accent, pal.card_bg)
            );
        }
        assert_eq!(FOCUS_BAR_W, 2.0);
        let row = D2D_RECT_F { left: 254.0, top: 128.0, right: 631.0, bottom: 172.0 };
        let bar = focus_bar_rect(row);
        assert!((bar.left - (row.left + 3.0)).abs() < 1e-6);
        assert!((bar.right - bar.left - 2.0).abs() < 1e-6);
        assert!((bar.top - (row.top + 8.0)).abs() < 1e-6);
        assert!((bar.bottom - bar.top - 28.0).abs() < 1e-6);
    }
}

// ---------------------------------------------------------------- 调色板（浅/深两套）+ 对比度

/// WCAG 2.x 相对亮度 / 对比度（与 verify/v0111-beauty/REPORT.md 的表同口径）。
pub(crate) fn lin(c: f32) -> f32 {
    if c <= 0.03928 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

pub(crate) fn rgb_u8(hex: u32) -> (i32, i32, i32) {
    (
        ((hex >> 16) & 0xFF) as i32,
        ((hex >> 8) & 0xFF) as i32,
        (hex & 0xFF) as i32,
    )
}

pub(crate) fn luminance(hex: u32) -> f32 {
    let (r, g, b) = rgb_u8(hex);
    0.2126 * lin(r as f32 / 255.0)
        + 0.7152 * lin(g as f32 / 255.0)
        + 0.0722 * lin(b as f32 / 255.0)
}

/// 相对亮度对比度（1..21）。
pub(crate) fn contrast(a: u32, b: u32) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

mod palette_tests {
    use super::super::*;
    use super::{contrast, luminance, rgb_u8};

    #[test]
    fn palette_selection_switches_by_dark_flag() {
        assert!(!palette(false).dark, "palette(false) = 浅色");
        assert!(palette(true).dark, "palette(true) = 深色");
        // 取到的内容与常量逐 token 一致（const 会被内联，不能比指针）。
        for (k, a, b) in [
            ("window_top", palette(false).window_top, PALETTE_LIGHT.window_top),
            ("card_bg", palette(false).card_bg, PALETTE_LIGHT.card_bg),
            ("text", palette(false).text, PALETTE_LIGHT.text),
            ("window_top", palette(true).window_top, PALETTE_DARK.window_top),
            ("card_bg", palette(true).card_bg, PALETTE_DARK.card_bg),
            ("text", palette(true).text, PALETTE_DARK.text),
        ] {
            assert_eq!(a, b, "palette() 与常量不一致: {k}");
        }
        // 两套主题确实不同（不是复制粘贴）。
        assert_ne!(PALETTE_LIGHT.card_bg, PALETTE_DARK.card_bg);
        assert_ne!(PALETTE_LIGHT.text, PALETTE_DARK.text);
        assert_ne!(PALETTE_LIGHT.panel_bg, PALETTE_DARK.panel_bg);
    }

    #[test]
    fn light_tokens_match_spec() {
        let p = &PALETTE_LIGHT;
        assert_eq!(rgb_u8(p.window_top), (245, 246, 250), "窗口底顶部 #F5F6FA");
        assert_eq!(rgb_u8(p.window_bottom), (239, 241, 245), "窗口底底部 #EFF1F5");
        assert_eq!(rgb_u8(p.sidebar_bg), (247, 247, 250), "侧栏/左容器 #F7F7FA");
        assert_eq!(rgb_u8(p.panel_bg), (255, 255, 255), "内容容器 #FFFFFF");
        assert_eq!(rgb_u8(p.card_bg), (247, 248, 250), "卡片底 #F7F8FA");
        assert_eq!(rgb_u8(p.card_border), (232, 234, 240), "卡片描边 #E8EAF0");
        assert_eq!(rgb_u8(p.row_hover), (237, 241, 247), "行 hover #EDF1F7");
        assert_eq!(rgb_u8(p.row_focus_bg), (255, 255, 255), "焦点行白底");
        assert_eq!(rgb_u8(p.text), (29, 29, 31), "主文字 #1D1D1F");
        assert_eq!(rgb_u8(p.muted), (99, 99, 102), "次文字 #636366");
        assert_eq!(rgb_u8(p.tertiary), (108, 108, 113), "三级文字 #6C6C71（hover 底上也 ≥4.5）");
        assert_eq!(rgb_u8(p.accent), (10, 132, 255), "强调 #0A84FF");
        assert_eq!(rgb_u8(p.accent_text), (10, 99, 204), "强调文字 #0A63CC");
        assert_eq!(rgb_u8(p.fill_top), (16, 114, 223), "白字渐变端点 #1072DF");
        assert_eq!(rgb_u8(p.fill_bottom), (10, 99, 204), "白字渐变端点 #0A63CC");
        assert_eq!(rgb_u8(p.track), (229, 229, 234), "轨道 #E5E5EA");
        assert_eq!(rgb_u8(p.window_border), (207, 211, 220), "窗口外轮廓 #CFD3DC");
        assert!((p.card_shadow_alpha - 0.07).abs() < 1e-6, "浅色卡片阴影 7%");
        assert!(p.card_highlight_alpha <= 1e-6, "浅色不用顶部高光");
    }

    #[test]
    fn dark_tokens_match_spec() {
        let p = &PALETTE_DARK;
        assert_eq!(rgb_u8(p.window_top), (30, 30, 34), "深色窗口顶 #1E1E22");
        assert_eq!(rgb_u8(p.window_bottom), (25, 25, 28), "深色窗口底 #19191C");
        assert_eq!(rgb_u8(p.sidebar_bg), (31, 31, 35), "深色侧栏 #1F1F23");
        assert_eq!(rgb_u8(p.panel_bg), (38, 38, 42), "深色内容容器 #26262A");
        assert_eq!(rgb_u8(p.card_bg), (46, 46, 51), "深色卡片 #2E2E33");
        assert_eq!(rgb_u8(p.card_border), (58, 58, 64), "深色卡片描边 #3A3A40");
        assert_eq!(rgb_u8(p.row_hover), (53, 53, 59), "深色行 hover #35353B");
        assert_eq!(rgb_u8(p.row_focus_bg), (58, 58, 66), "深色焦点底 #3A3A42");
        assert_eq!(rgb_u8(p.text), (245, 245, 247), "深色主文字 #F5F5F7");
        assert_eq!(rgb_u8(p.muted), (161, 161, 166), "深色次文字 #A1A1A6");
        assert_eq!(rgb_u8(p.tertiary), (158, 158, 163), "深色三级文字 #9E9EA3（hover 底上也 ≥4.5）");
        assert_eq!(rgb_u8(p.accent), (64, 156, 255), "深色强调 #409CFF");
        assert_eq!(rgb_u8(p.accent_text), (127, 191, 255), "深色强调文字 #7FBFFF");
        assert_eq!(rgb_u8(p.fill_top), (31, 111, 224), "深色白字渐变端点 #1F6FE0");
        assert_eq!(rgb_u8(p.fill_bottom), (20, 89, 196), "深色白字渐变端点 #1459C4");
        assert_eq!(rgb_u8(p.track), (58, 58, 64), "深色轨道 #3A3A40");
        assert_eq!(rgb_u8(p.window_border), (66, 66, 74), "深色窗口外轮廓 #42424A");
        assert!((p.card_shadow_alpha - 0.30).abs() < 1e-6, "深色卡片阴影 30%");
        assert!((p.card_highlight_alpha - 0.06).abs() < 1e-6, "深色顶部高光 6%");
    }

    /// 主文字对全部表面 ≥ 7:1（浅/深两套；卡底/面板/侧栏/窗口渐变两端/hover/焦点底）。
    #[test]
    fn primary_text_contrast_at_least_7() {
        for pal in [&PALETTE_LIGHT, &PALETTE_DARK] {
            for (name, bg) in [
                ("card", pal.card_bg),
                ("panel", pal.panel_bg),
                ("sidebar", pal.sidebar_bg),
                ("window_top", pal.window_top),
                ("window_bottom", pal.window_bottom),
                ("row_hover", pal.row_hover),
                ("row_focus", pal.row_focus_bg),
                ("accent_soft", pal.accent_soft),
                ("pill", pal.pill_bg),
            ] {
                let cr = contrast(pal.text, bg);
                assert!(
                    cr >= 7.0,
                    "主文字/{name} 对比度 {cr:.2} < 7:1 (dark={})",
                    pal.dark
                );
            }
        }
    }

    /// 次文字/三级文字对常用表面 ≥ 4.5:1（浅/深两套）。
    #[test]
    fn secondary_and_tertiary_text_contrast_at_least_4_5() {
        for pal in [&PALETTE_LIGHT, &PALETTE_DARK] {
            for (name, bg) in [
                ("card", pal.card_bg),
                ("panel", pal.panel_bg),
                ("sidebar", pal.sidebar_bg),
                ("row_hover", pal.row_hover),
            ] {
                for (kind, fg) in [("muted", pal.muted), ("tertiary", pal.tertiary)] {
                    let cr = contrast(fg, bg);
                    assert!(
                        cr >= 4.5,
                        "{kind}/{name} 对比度 {cr:.2} < 4.5:1 (dark={})",
                        pal.dark
                    );
                }
            }
            // 未选胶囊默认文字（muted）在 pill_bg 上 ≥4.5；hover 时提亮为 text（≥7）。
            let cr = contrast(pal.muted, pal.pill_bg);
            assert!(
                cr >= 4.5,
                "muted/pill_bg 对比度 {cr:.2} < 4.5:1 (dark={})",
                pal.dark
            );
            let cr = contrast(pal.text, pal.pill_hover);
            assert!(
                cr >= 7.0,
                "text/pill_hover 对比度 {cr:.2} < 7:1 (dark={})",
                pal.dark
            );
            // 左栏未选导航文字（主文字）在侧栏与 nav_hover 上 ≥ 7。
            assert!(contrast(pal.text, pal.nav_hover) >= 7.0, "导航 hover 文字 dark={}", pal.dark);
        }
    }

    /// 强调文字（柔底 / hover 柔底 / 选中导航胶囊）与白字（选中渐变两端）≥ 4.5:1。
    #[test]
    fn accent_text_and_white_on_fill_contrast_at_least_4_5() {
        for pal in [&PALETTE_LIGHT, &PALETTE_DARK] {
            for (name, bg) in [
                ("accent_soft", pal.accent_soft),
                ("accent_soft_hover", pal.accent_soft_hover),
            ] {
                let cr = contrast(pal.accent_text, bg);
                assert!(
                    cr >= 4.5,
                    "accent_text/{name} 对比度 {cr:.2} < 4.5:1 (dark={})",
                    pal.dark
                );
            }
            for (name, bg) in [("fill_top", pal.fill_top), ("fill_bottom", pal.fill_bottom)] {
                let cr = contrast(C_WHITE, bg);
                assert!(
                    cr >= 4.5,
                    "白字/{name} 对比度 {cr:.2} < 4.5:1 (dark={})",
                    pal.dark
                );
            }
            // 左侧导航图标（保持 v0.10.1 纯色）：未选=主文字色（对侧栏 ≥7，上面已断言）；
            // 选中=强调色（图形对柔底 ≥3:1；选中文字用 accent_text 已 ≥4.5）。
            let cr = contrast(pal.accent, pal.accent_soft);
            assert!(
                cr >= 3.0,
                "选中图标(accent)/选中柔底 对比度 {cr:.2} < 3:1 (dark={})",
                pal.dark
            );
            // 选中柔底描边必须与柔底可区分（1 device px 圆角描边可辨）。
            assert_ne!(pal.accent_soft_border, pal.accent_soft, "柔底描边必须区别于柔底");
            assert_ne!(pal.accent_soft, pal.sidebar_bg, "选中柔底必须区别于侧栏底 (dark={})", pal.dark);
        }
    }

    /// 分区强调色（**只用于非图标元素**：右栏分区标题色条 + 卡片标题圆点）：5 色互异、两套主题共用。
    #[test]
    fn section_accents_are_distinct_for_non_icon_elements() {
        let l = &PALETTE_LIGHT;
        let d = &PALETTE_DARK;
        for i in 0..5 {
            let li = section_accent(l, i);
            let di = section_accent(d, i);
            assert_eq!(li.tile_top, di.tile_top, "分区 {i} 标题色条上端两套共用");
            assert_eq!(li.tile_bottom, di.tile_bottom, "分区 {i} 标题色条下端两套共用");
            assert_eq!(li.dot, di.dot, "分区 {i} 圆点色两套共用");
            assert_eq!(li.dot, li.tile_top, "分区 {i} 圆点 = 色条上端色（同源）");
            assert_ne!(li.tile_top, li.tile_bottom, "分区 {i} 色条有渐变（两端不同）");
            // 色条/圆点是装饰性元素：在卡片/窗口底上肉眼可辨（≥1.5:1 即可，不按文字门槛）。
            let cr_card = contrast(li.tile_top, l.card_bg);
            assert!(cr_card >= 1.5, "分区 {i} 色条/圆点对卡底 {cr_card:.2} 太弱");
        }
        for a in 0..5 {
            for b in (a + 1)..5 {
                assert_ne!(l.sections[a].tile_top, l.sections[b].tile_top, "分区色 {a}/{b} 重复");
                assert_ne!(l.sections[a].dot, l.sections[b].dot, "分区圆点 {a}/{b} 重复");
            }
        }
        // 越界下标按 5 色循环（占位/未来分区稳定）。
        assert_eq!(section_accent(l, 5).tile_top, l.sections[0].tile_top);
        assert_eq!(section_accent(l, 7).dot, l.sections[2].dot);
    }

    /// 表面层次：卡片 vs 容器、hover vs 卡片、焦点 vs 卡片、胶囊 vs 卡片、外轮廓 vs 窗口底。
    #[test]
    fn surface_layers_are_distinct_in_both_themes() {
        for pal in [&PALETTE_LIGHT, &PALETTE_DARK] {
            let d = pal.dark;
            assert_ne!(pal.card_bg, pal.panel_bg, "卡片必须在容器上可见 (dark={d})");
            assert_ne!(pal.sidebar_bg, pal.window_top, "侧栏容器必须区别于窗口底 (dark={d})");
            assert_ne!(pal.panel_bg, pal.sidebar_bg, "左右容器必须可区分 (dark={d})");
            assert_ne!(pal.row_hover, pal.card_bg, "hover 必须区别于卡底 (dark={d})");
            assert_ne!(pal.row_focus_bg, pal.card_bg, "焦点底必须区别于卡底 (dark={d})");
            assert_ne!(pal.pill_bg, pal.card_bg, "未选胶囊必须区别于卡底 (dark={d})");
            assert_ne!(pal.pill_hover, pal.pill_bg, "胶囊 hover 必须区别于胶囊底 (dark={d})");
            assert_ne!(pal.window_border, pal.window_top, "外轮廓必须区别于窗口底 (dark={d})");
            assert_ne!(pal.card_border, pal.card_bg, "卡片描边必须可辨 (dark={d})");
            assert_ne!(pal.track, pal.card_bg, "轨道必须区别于卡底 (dark={d})");
            assert_ne!(pal.knob, pal.track, "手柄必须区别于轨道 (dark={d})");
            // 卡片层次：浅色靠「底比容器深」；深色靠「底比容器亮」+ 描边/高光。
            let (card, panel) = (luminance(pal.card_bg), luminance(pal.panel_bg));
            if d {
                assert!(card > panel, "深色卡片应比容器亮");
            } else {
                assert!(card < panel, "浅色卡片应比容器深");
            }
        }
    }
}

/// 面板外轮廓 1 device px（任务既有行为，未改）。
mod panel_border_tests {
    use super::super::*;
    use super::contrast;

    #[test]
    fn panel_border_colors_per_theme() {
        // v0.11.0：浅色外轮廓 #CFD3DC / 深色 #42424A；两套都必须与窗口底可辨（≥1.3:1）。
        for (dark, want) in [(false, (207, 211, 220)), (true, (66, 66, 74))] {
            let pal = palette(dark);
            let c = color(pal.window_border);
            let r = (c.r * 255.0).round() as i32;
            let g = (c.g * 255.0).round() as i32;
            let b = (c.b * 255.0).round() as i32;
            assert_eq!((r, g, b), want, "外轮廓色(dark={dark})");
            assert!((c.a - 1.0).abs() < 1e-6, "不透明");
            assert_ne!(pal.window_border, pal.window_top, "必须区别于窗口底");
            let cr = contrast(pal.window_border, pal.window_top);
            assert!(cr >= 1.25, "外轮廓/窗口底 {cr:.2} 太弱 (dark={dark})");
            let cr_bottom = contrast(pal.window_border, pal.window_bottom);
            assert!(cr_bottom >= 1.25, "外轮廓/窗口底(下) {cr_bottom:.2} 太弱 (dark={dark})");
        }
    }

    #[test]
    fn panel_border_is_1_device_px_at_any_scale() {
        for scale in [1.0f32, 1.25, 1.5, 2.0, 2.5, 3.0] {
            let bw = panel_border_width(scale);
            assert!((bw * scale - 1.0).abs() < 1e-4, "scale={scale} 必须 = 1 device px");
            let (w, h) = (1088.0f32, 672.0f32);
            let (rect, rad, bw2) = panel_border_stroke(w, h, scale);
            assert!((bw2 - bw).abs() < 1e-6);
            let inset = bw * 0.5;
            assert!((inset * scale - 0.5).abs() < 1e-4, "路径中心内缩 0.5 device px");
            assert!((rect.left - inset).abs() < 1e-4);
            assert!((rect.top - inset).abs() < 1e-4);
            assert!((rect.right - (w - inset)).abs() < 1e-4);
            assert!((rect.bottom - (h - inset)).abs() < 1e-4);
            assert!((rect.left - bw * 0.5).abs() < 1e-4, "外沿 = 面板轮廓（x=0）");
            assert!((rect.right + bw * 0.5 - w).abs() < 1e-4);
            assert!((rad - (PANEL_R - inset)).abs() < 1e-4);
        }
    }
}

/// 面板外投影（任务既有行为，未改）。
mod shadow_tests {
    use super::super::*;

    #[test]
    fn window_client_is_panel_only_and_shadow_window_is_panel_plus_pad() {
        assert_eq!(device_size(1.5), (1632, 1008));
        assert_eq!(panel_device_size(1.5), (1632, 1008));
        assert_eq!(pad_device(1.5), 84);
        assert_eq!(shadow_device_size(1.5), (1800, 1176));
        assert_eq!(panel_origin_device(1.5), (84, 84));
        assert_eq!(design_dip_size(), (1088.0, 672.0));
        let (dw, dh) = device_size(1.5);
        assert!(((dw as f32 / 1.5) - 1088.0).abs() < 1e-4);
        assert!(((dh as f32 / 1.5) - 672.0).abs() < 1e-4);
        let (sw, sh) = shadow_device_size(1.5);
        assert!(((sw as f32 / 1.5) - 1200.0).abs() < 1e-4);
        assert!(((sh as f32 / 1.5) - 784.0).abs() < 1e-4);
        assert_eq!(device_size(2.0), (2176, 1344));
        assert_eq!(device_size(1.0), (1088, 672));
        assert_eq!(device_size(1.25), (1360, 840));
        assert_eq!(shadow_device_size(2.0), (2400, 1568));
        assert_eq!(panel_origin_device(2.0), (112, 112));
        assert_eq!(shadow_device_size(1.0), (1200, 784));
        assert_eq!(panel_origin_device(1.0), (56, 56));
    }

    #[test]
    fn shadow_params_match_spec() {
        assert_eq!(SHADOW_AMBIENT_DY, 10.0);
        assert_eq!(SHADOW_KEY_DY, 6.0);
        assert_eq!(SHADOW_AMBIENT_EXPAND.len(), SHADOW_RINGS);
        assert_eq!(SHADOW_AMBIENT_ALPHA.len(), SHADOW_RINGS);
        assert_eq!(SHADOW_KEY_EXPAND.len(), SHADOW_RINGS);
        assert_eq!(SHADOW_KEY_ALPHA.len(), SHADOW_RINGS);
        for w in [&SHADOW_AMBIENT_ALPHA, &SHADOW_KEY_ALPHA] {
            for i in 5..w.len() {
                assert!(w[i] <= w[i - 1] + 1e-9, "圈 alpha 从内到外必须单调不增（i={i}）");
            }
        }
        assert!(SHADOW_AMBIENT_EXPAND[SHADOW_RINGS - 1] > PANEL_PAD);
        for w in [&SHADOW_AMBIENT_EXPAND, &SHADOW_KEY_EXPAND] {
            for i in 1..w.len() {
                assert!(w[i] > w[i - 1], "expand 必须单调递增");
            }
        }
        assert!((SHADOW_KEY_ALPHA[0] - 0.027952).abs() < 1e-6);
        assert!((SHADOW_AMBIENT_ALPHA[0] - 0.004694).abs() < 1e-6);
    }

    #[test]
    fn shadow_ring_rects_stay_inside_window() {
        let (dip_w, dip_h) = (1088.0f32, 672.0f32);
        for (e, _a) in SHADOW_AMBIENT_EXPAND.iter().zip(SHADOW_AMBIENT_ALPHA.iter()) {
            let left = PANEL_PAD - e;
            let top = PANEL_PAD + SHADOW_AMBIENT_DY - e;
            let right = PANEL_PAD + dip_w + e;
            let bottom = PANEL_PAD + dip_h + SHADOW_AMBIENT_DY + e;
            let rad = (PANEL_R + e).clamp(0.5, dip_w.min(dip_h) * 0.5);
            assert!(rad > 0.0 && right > left && bottom > top);
            assert!(left < 1200.0 && top < 784.0 && right > 0.0 && bottom > 0.0);
        }
    }

    #[test]
    fn shadow_fills_squircle_corner_cutout() {
        let (w, h) = (1800usize, 1176usize);
        let data = build_shadow_bgra(w as i32, h as i32, 1.5, 1088.0, 672.0);
        let a = |x: usize, y: usize| data[(y * w + x) * 4 + 3] as f32 / 255.0;
        // v0.23.1：PANEL_R=12 DIP → device r=18px；用超椭圆公式自适应取「角部切除区」采样点，
        // 不再硬编码 r=40 DIP（device 60px）时代的 (1700,85)… 坐标。
        let s = 1.5f32;
        let pr = (PANEL_R * s) as usize;
        assert!(pr >= 4, "device radius too small: {pr}");
        let x1 = (PANEL_PAD * s + 1088.0 * s) as usize;
        let y0 = (PANEL_PAD * s) as usize;
        let cx = x1 as f32 - pr as f32;
        let cy = y0 as f32 + pr as f32;
        let inside = |x: usize, y: usize| {
            let dx = (x as f32 - cx).abs() / pr as f32;
            let dy = (y as f32 - cy).abs() / pr as f32;
            dx.powf(SETTINGS_EXPONENT) + dy.powf(SETTINGS_EXPONENT) <= 1.0
        };
        let mut cut: Vec<(usize, usize)> = Vec::new();
        for y in (y0 + 1)..(y0 + pr) {
            for x in (x1 - pr + 1)..x1 {
                if !inside(x, y) {
                    cut.push((x, y));
                }
            }
        }
        assert!(!cut.is_empty(), "squircle corner cutout must be non-empty (r={pr}px)");
        let filled = cut.iter().filter(|&&(x, y)| a(x, y) > 0.004).count();
        assert!(
            filled * 10 >= cut.len() * 8,
            "corner cutout shadow coverage too low: {filled}/{} (r={pr}px)",
            cut.len()
        );
        // 面板右边缘外侧的阴影必须存在，且在角部切除区之外连续（不是硬矩形截断）。
        let ymid = y0 + pr + 80;
        assert!(a(x1 + 2, ymid) > 0.01, "shadow missing outside panel right edge");
        assert!(a(x1 + 1, y0 + 2) > 0.002, "cutout near top-right corner missing shadow");
        // 远离面板后阴影应衰减（不是整块实色）。
        assert!(a(x1 + 2, ymid) > a(x1 + 40, ymid), "shadow must fade away from panel");
    }
  }
  
  /// v0.25.1：设置窗卡片阴影角修复（同心外扩 + 裁剪外扩 + 卡片 squircle）。
  mod card_shadow_tests {
      use super::super::*;
      use super::card_layout_tests::layout_of;
      use super::testkit::{header, slider};
  
      #[test]
      fn card_shadow_layers_are_concentric_with_card_corners() {
          let rect = D2D_RECT_F { left: 240.0, top: 92.0, right: 645.0, bottom: 250.0 };
          let rad = CARD_R;
          for k in 0..CARD_SHADOW_LAYERS {
              let spread = (k as f32 + 1.0) * CARD_SHADOW_STEP;
              let (r, rr) = card_shadow_layer(rect, rad, k);
              // 外扩矩形与半径同步 +spread：四角圆心与卡片的差恒定（仅整体下移 CARD_SHADOW_DY），
              // 不再出现旧版 rad+spread*0.5 那种「角部光晕向外鼓出」的错位。
              assert!((rr - (rad + spread)).abs() < 1e-4, "layer {k}: radius must be rad+spread");
              assert!((r.left - (rect.left - spread)).abs() < 1e-4);
              assert!((r.right - (rect.right + spread)).abs() < 1e-4);
              assert!((r.top - (rect.top + CARD_SHADOW_DY - spread)).abs() < 1e-4);
              assert!((r.bottom - (rect.bottom + CARD_SHADOW_DY + spread)).abs() < 1e-4);
              let tl_cx = r.left + rr;
              let tl_cy = r.top + rr;
              assert!((tl_cx - (rect.left + rad)).abs() < 1e-4, "layer {k}: top-left corner X center drifted");
              assert!((tl_cy - (rect.top + CARD_SHADOW_DY + rad)).abs() < 1e-4, "layer {k}: top-left corner Y center drifted");
              let br_cx = r.right - rr;
              let br_cy = r.bottom - rr;
              assert!((br_cx - (rect.right - rad)).abs() < 1e-4, "layer {k}: bottom-right corner X center drifted");
              assert!((br_cy - (rect.bottom + CARD_SHADOW_DY - rad)).abs() < 1e-4, "layer {k}: bottom-right corner Y center drifted");
          }
      }
  
      #[test]
      fn card_shadow_clip_pad_covers_all_layers_and_stays_inside_containers() {
          let max_extent = CARD_SHADOW_STEP * CARD_SHADOW_LAYERS as f32 + CARD_SHADOW_DY;
          assert!(CARD_SHADOW_CLIP_PAD >= max_extent, "shadow clip pad {CARD_SHADOW_CLIP_PAD} < max extent {max_extent}");
          assert!((CARD_SHADOW_CLIP_PAD - CONT_PAD).abs() < 1e-6);
          let rows = vec![
              header("组"),
              slider("一行", 0, 100, 30, ""),
          ];
          let l = layout_of(&rows, 0.0);
          // 阴影裁剪窗 = 卡片可视区四周外扩 12 DIP，正好到右栏容器边界（不越过容器，也不漏到标题区外）。
          assert!((l.row_view.left - CARD_SHADOW_CLIP_PAD - l.right_cont.left).abs() < 1e-4);
          assert!((l.row_view.right + CARD_SHADOW_CLIP_PAD - l.right_cont.right).abs() < 1e-4);
          assert!(l.row_view.top - CARD_SHADOW_CLIP_PAD >= l.right_cont.top - 1e-3);
          assert!((l.row_view.bottom + CARD_SHADOW_CLIP_PAD - l.right_cont.bottom).abs() < 1e-4);
          assert_eq!(l.cards.len(), 1, "一组卡片");
          assert!((l.cards[0].rect.left - l.row_view.left).abs() < 1e-4, "卡片左缘=可视区左缘（旧版阴影在此被硬裁）");
          // 卡片本体仍必须落在可视窗口内（不因阴影裁剪外扩而越界）。
          for c in &l.cards {
              assert!(c.rect.top >= l.row_view.top - 0.01);
              assert!(c.rect.left >= l.row_view.left - 0.01);
              assert!(c.rect.right <= l.row_view.right + 0.01);
          }
      }
  }
  
  // ---------------------------------------------------------------- 动作行（契约不变）

  mod action_row_tests {
      use super::super::*;
      use super::card_layout_tests::layout_of;
      use super::testkit::*;

      const PAIR_OPTS: &[&str] = &["上移", "下移", "plugin:tab-up:builtin:media", "plugin:tab-down:builtin:media"];

    #[test]
    fn action_texts_contract() {
        let r = action("恢复默认位置", &["恢复", "再点一次确认", "reset-pos"], "移回当前屏幕顶部正中");
        assert_eq!(action_texts(&r), ("恢复", "再点一次确认", "reset-pos"));
        let empty = action("恢复默认位置", &[], "");
        assert_eq!(action_texts(&empty), ("恢复默认位置", "恢复默认位置", "action"));
    }

    #[test]
    fn action_row_is_not_a_slider_or_toggle() {
        let rows = vec![header("位置"), action("恢复默认位置", &["恢复", "再点一次确认", "reset-pos"], "")];
        let l = layout_of(&rows, 0.0);
        let r = &rows[1];
        assert_eq!(value_from_x(&l, r, 1, 500.0), None);
        assert_eq!(value_from_x(&l, r, 1, 0.0), None);
    }

    #[test]
      fn immediate_action_keys_contract() {
        assert!(action_is_immediate("export-logs"), "导出日志必须单击执行");
        assert!(action_is_immediate("export-settings"), "导出设置必须单击执行");
        assert!(action_is_immediate("import-settings"), "导入设置必须单击执行");
        assert!(!action_is_immediate("reset-pos"), "恢复默认位置保持二次确认");
        assert!(!action_is_immediate("action"), "缺 key 兜底值不能变成单击动作");
        assert!(!action_is_immediate(""), "空 key 不能变成单击动作");
        let r = action("导出日志", &["导出…", "请稍候…", "export-logs"], "");
        let (_, _, key) = action_texts(&r);
        assert!(action_is_immediate(key));
        for options in [
            &["导出…", "请稍候…", "export-settings"][..],
            &["导入…", "请稍候…", "import-settings"][..],
        ] {
            let r = action("x", options, "");
            let (_, _, key) = action_texts(&r);
            assert!(action_is_immediate(key), "内容层 key={key} 必须命中白名单");
          }
      }

      /// v0.26.3：ActionPair 文字/key 契约与缺字段兜底（第 1 个=上移，第 2 个=下移）。
      #[test]
      fn action_pair_texts_contract() {
          let r = action_pair("2/5 媒体", PAIR_OPTS, 0);
          assert_eq!(
              action_pair_texts(&r),
              ("上移", "下移", "plugin:tab-up:builtin:media", "plugin:tab-down:builtin:media")
          );
          assert!(action_is_immediate(action_pair_texts(&r).2));
          assert!(action_is_immediate(action_pair_texts(&r).3));
          let empty = action_pair("2/5 媒体", &[], 0);
          assert_eq!(action_pair_texts(&empty), ("2/5 媒体", "2/5 媒体", "action", "action"));
      }

      /// v0.26.3：两个 84×26 胶囊贴行右缘并排、间距 6；标签/描述槽位让出两按钮宽度；整行不可当滑杆/开关。
      #[test]
      fn action_pair_rects_are_side_by_side_and_fit_label_slot() {
          let r = action_pair("2/5 媒体", PAIR_OPTS, 0);
          let rows = vec![header("功能区顺序"), r];
          let l = layout_of(&rows, 0.0);
          let rr = row_rect(&l, 1);
          let [up, down] = action_pair_rects(&l, 1);
          // 尺寸/垂直居中
          for b in [up, down] {
              assert!((b.right - b.left - ACTION_PAIR_W).abs() < 1e-3);
              assert!((b.bottom - b.top - ACTION_H).abs() < 1e-3);
              assert!(((b.top + b.bottom) * 0.5 - (rr.top + rr.bottom) * 0.5).abs() < 1e-3);
          }
          // 右对齐：第二个（下移）贴行右缘；第一个（上移）在左，间隙 6；不重叠
          assert!((down.right - rr.right).abs() < 1e-3, "下移贴右缘");
          assert!((down.left - (up.right + ACTION_PAIR_GAP)).abs() < 1e-3, "两按钮间距 6");
          assert!(up.left > rr.left + ROW_INSET);
          assert!(up.right < down.left);
          // 预留控件总宽 = 2*84+6 = 174；label/desc 槽位与共享预算一致且不压按钮
          assert!((control_width(RowKind::ActionPair, 4) - (2.0 * ACTION_PAIR_W + ACTION_PAIR_GAP)).abs() < 1e-3);
          let want_label = CARD_INNER_W - ROW_INSET - (2.0 * ACTION_PAIR_W + ACTION_PAIR_GAP) - LABEL_GAP;
          assert!((label_slot_dip(RowKind::ActionPair, 4) - want_label).abs() < 1e-3);
          let lr = label_rect(&l, 1, &rows[1]);
          let dr = desc_rect(&l, 1, &rows[1]);
          assert!((lr.right - up.left + LABEL_GAP).abs() < 1e-3, "标签右缘离按钮 8 DIP");
          assert!((dr.right - lr.right).abs() < 1e-3, "描述与标签同宽");
          assert!(want_label >= 180.0, "187 DIP 标签槽：容纳「10/12 八字符名」");
          // 不是滑杆/开关：点击映射不产出数值
          assert_eq!(value_from_x(&l, &rows[1], 1, (up.left + up.right) * 0.5), None);
          assert_eq!(value_from_x(&l, &rows[1], 1, 500.0), None);
          // 普通 Action 槽位保持 120 / 241 不变（未回归）
          assert!((control_width(RowKind::Action, 3) - ACTION_W).abs() < 1e-3);
          assert!((label_slot_dip(RowKind::Action, 3) - 241.0).abs() < 1e-3);
      }

      /// v0.26.3：ActionPair 的 hover 命中按按钮分 part（0=上移 / 1=下移），逐按钮置灰（首项禁上移/末项禁下移），
      /// 间隙/标签区不命中。
      #[test]
      fn control_hover_action_pair_parts_and_disabled_bits() {
          let rows = vec![header("功能区顺序"), action_pair("2/5 媒体", PAIR_OPTS, 0)];
          let l = layout_of(&rows, 0.0);
          let [up, down] = action_pair_rects(&l, 1);
          let cy = (up.top + up.bottom) * 0.5;
          let ux = (up.left + up.right) * 0.5;
          let dx = (down.left + down.right) * 0.5;
          assert_eq!(control_hover(&l, &rows, 1, ux, cy), Some(CtlHover { row: 1, part: 0 }));
          assert_eq!(control_hover(&l, &rows, 1, dx, cy), Some(CtlHover { row: 1, part: 1 }));
          assert_eq!(control_hover(&l, &rows, 1, (up.right + down.left) * 0.5, cy), None, "按钮间隙不命中");
          let lr = label_rect(&l, 1, &rows[1]);
          assert_eq!(control_hover(&l, &rows, 1, lr.left + 20.0, cy), None, "标签区不命中");
          // 首项：上移置灰（bit0）→ 上移不 hover，下移仍可 hover
          let first = vec![header("功能区顺序"), action_pair("1/5 消息", PAIR_OPTS, 0b01)];
          let fl = layout_of(&first, 0.0);
          let [fu, fd] = action_pair_rects(&fl, 1);
          assert_eq!(control_hover(&fl, &first, 1, (fu.left + fu.right) * 0.5, cy), None);
          assert_eq!(control_hover(&fl, &first, 1, (fd.left + fd.right) * 0.5, cy), Some(CtlHover { row: 1, part: 1 }));
          // 末项：下移置灰（bit1）→ 下移不 hover，上移仍可 hover
          let last = vec![header("功能区顺序"), action_pair("5/5 剪贴板", PAIR_OPTS, 0b10)];
          let ll = layout_of(&last, 0.0);
          let [lu, ld] = action_pair_rects(&ll, 1);
          assert_eq!(control_hover(&ll, &last, 1, (ld.left + ld.right) * 0.5, cy), None);
          assert_eq!(control_hover(&ll, &last, 1, (lu.left + lu.right) * 0.5, cy), Some(CtlHover { row: 1, part: 0 }));
          // 整行置灰 → 两个按钮都不 hover
          let mut disabled = action_pair("3/5 待办", PAIR_OPTS, 0);
          disabled.disabled = true;
          let drows = vec![header("功能区顺序"), disabled];
          let dl = layout_of(&drows, 0.0);
          let [du, dd] = action_pair_rects(&dl, 1);
          assert_eq!(control_hover(&dl, &drows, 1, (du.left + du.right) * 0.5, cy), None);
          assert_eq!(control_hover(&dl, &drows, 1, (dd.left + dd.right) * 0.5, cy), None);
      }
  }

// ---------------------------------------------------------------- 数值格式（文案不变）

mod row_format_tests {
    use super::super::*;
    use super::card_layout_tests::layout_of;
    use super::testkit::*;

    fn auto_row(kind: RowKind, value: i32, unit: &'static str, value_text: &'static str) -> Row {
        Row {
            kind,
            label: "x",
            desc: "示例描述",
            unit,
            min: -12,
            max: 120,
            step: 1,
            value,
            value_text,
            format: RowFormat::Auto,
            options: &[],
            disabled: false,
            choices_disabled: 0,
        }
    }

    #[test]
    fn auto_format_keeps_legacy_row_texts() {
        assert_eq!(auto_row(RowKind::Slider, 340, " pt", "").text(), "340 pt");
        assert_eq!(auto_row(RowKind::Slider, 160, " pt", "").text(), "160 pt");
        assert_eq!(auto_row(RowKind::Slider, 100, " %", "").text(), "100 %");
        assert_eq!(auto_row(RowKind::Slider, 5, " s", "").text(), "5 s");
        assert_eq!(auto_row(RowKind::Slider, 1, " 条", "").text(), "1 条");
        assert_eq!(auto_row(RowKind::Slider, 7, " 行", "").text(), "7 行");
        assert_eq!(auto_row(RowKind::Slider, 0, " s", "立即").text(), "立即");
        assert_eq!(auto_row(RowKind::Info, 0, "", "v0.6.0").text(), "v0.6.0");
        let mut r = auto_row(RowKind::Slider, 3, " s", "立即");
        r.value_text = "";
        assert_eq!(r.text(), "3 s");
    }

    #[test]
    fn half_sec_format_texts() {
        assert_eq!(half_sec(0).text(), "0.0 s");
        assert_eq!(half_sec(1).text(), "+0.5 s");
        assert_eq!(half_sec(2).text(), "+1.0 s");
        assert_eq!(half_sec(3).text(), "+1.5 s");
        assert_eq!(half_sec(12).text(), "+6.0 s");
        assert_eq!(half_sec(-1).text(), "-0.5 s");
        assert_eq!(half_sec(-4).text(), "-2.0 s");
        assert_eq!(half_sec(-12).text(), "-6.0 s");
        assert_eq!(half_sec(i32::MIN).text(), "-1073741824.0 s");
        let mut r = half_sec(3);
        r.unit = "";
        assert_eq!(r.text(), "+1.5");
    }

    #[test]
    fn half_sec_slider_click_maps_to_half_second_steps() {
        let rows = vec![header("歌词"), half_sec(0)];
        let l = layout_of(&rows, 0.0);
        let row = &rows[1];
        let (tx, tw, _cy) = track_rects(&l, 1);
        assert_eq!(value_from_x(&l, row, 1, tx - 20.0), Some(-12), "轨道左侧外 → -6.0s");
        assert_eq!(value_from_x(&l, row, 1, tx), Some(-12));
        assert_eq!(value_from_x(&l, row, 1, tx + tw), Some(12));
        assert_eq!(value_from_x(&l, row, 1, tx + tw * 0.5), Some(0));
        let step_x = tw / 24.0;
        assert_eq!(value_from_x(&l, row, 1, tx + tw * 0.5 + step_x * 1.2), Some(1));
        assert_eq!(value_from_x(&l, row, 1, tx + tw * 0.5 - step_x * 1.2), Some(-1));
    }
}

// ---------------------------------------------------------------- 左栏导航（5 项 / 无占位）

mod nav_tests {
    use super::super::*;
    use super::card_layout_tests::{appearance_rows, layout_of};

    fn nav_layout(sections_n: usize) -> Layout {
        let mut l = layout_of(&appearance_rows(), 0.0);
        adapt_nav_items(&mut l, sections_n);
        l
    }

    #[test]
    fn five_sections_are_compact_and_hit() {
        let l = nav_layout(5);
        assert_eq!(l.item_h, 44.0, "v0.10.0 导航项 44 DIP（原 ~78）");
        assert_eq!(l.item_gap, 6.0);
        assert_eq!(l.item_x, 24.0);
        assert_eq!(l.item_w, 176.0);
        // 5 项全部落在 footer（版本小字预留 30）之上。
        let footer_top = l.left_cont.bottom - NAV_FOOTER_H;
        for i in 0..5 {
            let r = item_rect(&l, i);
            // v0.23.0：标题行 0 → 首项 y = 12 + 12 = 24（旧 58 = 46 + 12）。
            assert_eq!(r.top, 24.0 + i as f32 * 50.0, "第 {i} 项 y");
            assert!(r.bottom <= footer_top + 0.01, "第 {i} 项压到 footer");
            let c = ((r.left + r.right) * 0.5, (r.top + r.bottom) * 0.5);
            assert_eq!(section_at(&l, 5, c.0, c.1), Some(i), "第 {i} 项中心必须命中");
        }
        // 第 6 项不存在：其区域不命中任何分区。
        let r6 = item_rect(&l, 5);
        assert_eq!(section_at(&l, 5, r6.left + 10.0, r6.top + 10.0), None);
        // 项间空隙 / 左栏外不命中。
        let gap_y = (item_rect(&l, 0).bottom + item_rect(&l, 1).top) * 0.5;
        assert_eq!(section_at(&l, 5, l.item_x + 10.0, gap_y), None);
        assert_eq!(section_at(&l, 5, 2.0, 2.0), None);
        assert_eq!(section_at(&l, 0, 100.0, 100.0), None);
    }

    #[test]
    fn many_sections_shrink_to_fit_and_still_hit() {
        let base = nav_layout(5).item_h;
        // v0.23.0：标题行 0 后左栏可用高多 34 DIP；12 区现在刚好放得下 44 DIP，改 13 区压测压缩逻辑。
        let l = nav_layout(13);
        assert!(l.item_h < base, "13 区必须压缩行高: {} vs {base}", l.item_h);
        assert!(l.item_h >= 28.0 - 0.01, "行高下限 28 DIP，保证可点");
        let footer_top = l.left_cont.bottom - NAV_FOOTER_H;
        for i in 0..13 {
            let r = item_rect(&l, i);
            assert!(r.bottom <= footer_top + 0.01, "第 {i} 项越过 footer");
            let c = ((r.left + r.right) * 0.5, (r.top + r.bottom) * 0.5);
            assert_eq!(section_at(&l, 13, c.0, c.1), Some(i));
        }
        // 不放大：分区少时保持 44 DIP。
        assert_eq!(nav_layout(1).item_h, 44.0);
    }
}

// ---------------------------------------------------------------- 卡片标题（Header 行语义）

mod card_header_tests {
    use super::super::*;
    use super::card_layout_tests::layout_of;
    use super::testkit::*;

    #[test]
    fn header_rows_are_card_titles_and_hit_correctly() {
        let rows = vec![
            header("group1"),
            slider("a", 0, 100, 10, ""),
            slider("b", 0, 100, 20, ""),
            header("group2"),
            toggle("c", 1),
        ];
        let l = layout_of(&rows, 0.0);
        assert_eq!(l.cards.len(), 2, "两个 Header = 两张卡");
        // 标题带：卡顶 + 14，高 22；两卡并排（第二张在右列）。
        let c0 = &l.cards[0];
        let c1 = &l.cards[1];
        assert_eq!(c0.header, Some(0));
        assert_eq!(c1.header, Some(3));
        assert!(c1.rect.left > c0.rect.left, "第二张卡进右列");
        let hr = row_rect(&l, 0);
        assert!((hr.bottom - hr.top - CARD_TITLE_H).abs() < 1e-3);
        // 点卡片标题 = 点 Header 行（壳据此归入「点别的行」，取消动作确认态）。
        let hc = ((hr.left + hr.right) * 0.5, (hr.top + hr.bottom) * 0.5);
        assert_eq!(hit_row_at(&l, rows.len(), hc.0, hc.1), Some(0));
        assert!(value_from_x(&l, &rows[0], 0, hc.0).is_none(), "卡片标题不可改值");
        // Header 不可聚焦（Tab/键盘跳过）。
        assert_eq!(first_focusable(&rows), 1);
        assert_eq!(next_focusable(&rows, 0, 1), 1);
        // Tab 语义：从「下一个下标」开始找；start=3 是 group2 标题 → 跳到 4。
        assert_eq!(next_focusable(&rows, 3, 1), 4, "跳过 group2 标题到 c");
    }

    #[test]
    fn every_real_row_has_description_laid_out() {
        // 内容层保证真实行都有 desc；壳按 11 DIP 第二行绘制（Header 的 desc 为空）。
        let rows = vec![header("g"), slider("a", 0, 100, 10, ""), toggle("b", 0)];
        let l = layout_of(&rows, 0.0);
        assert!(rows[0].desc.is_empty(), "Header 无描述");
        for i in 1..3 {
            assert!(!rows[i].desc.is_empty());
            let d = desc_rect(&l, i, &rows[i]);
            assert!((d.top - (row_rect(&l, i).top + 22.0)).abs() < 1e-3);
            assert!(d.right > d.left, "描述矩形非空");
        }
    }
}

// ---------------------------------------------------------------- Choice 胶囊（3/4 选项）

mod choice_three_options_tests {
    use super::super::*;
    use super::card_layout_tests::layout_of;
    use super::testkit::*;

    const TONE: &[&str] = &["通透", "深色", "跟随系统"];

    fn tone_row(value: i32, disabled_bits: u8) -> Row {
        let mut r = choice("色调（浅色桌面较淡）", TONE, value);
        r.choices_disabled = disabled_bits;
        r
    }

    fn tone_layout() -> (Layout, Vec<Row>) {
        let rows = vec![header("材质参数"), tone_row(0, 0), slider("圆角（随高·>63仅展开）", 0, 120, 55, "")];
        let l = layout_of(&rows, 0.0);
        (l, rows)
    }

    /// 3 个 60 DIP 胶囊（间距 4）右端锚定行右缘；不压标签/轨道区（卡片更窄也不越界）。
    #[test]
    fn three_option_pills_fit_inside_row() {
        let (l, _rows) = tone_layout();
        let row = row_rect(&l, 1);
        let rects = choice_rects(&l, 1, 3);
        assert_eq!(rects.len(), 3);
        let total = 3.0 * PILL_W + 2.0 * PILL_GAP;
        assert!((rects[2].right - row.right).abs() < 0.01, "右端锚定 row.right");
        assert!((rects[0].left - (row.right - total)).abs() < 0.01, "总宽 = 3×60 + 2×4");
        for (i, r) in rects.iter().enumerate() {
            assert!(r.left >= row.left, "胶囊 {i} 越出行左边界");
            assert!(r.right <= row.right, "胶囊 {i} 越出行右边界");
        }
        // 胶囊间隙 = 4 DIP；高度 = 24 DIP。
        for pair in rects.windows(2) {
            assert!(((pair[1].left - pair[0].right) - PILL_GAP).abs() < 0.01);
        }
        assert!((rects[0].bottom - rects[0].top - PILL_H).abs() < 0.01);
        // 标签区（181 DIP）不与胶囊重叠。
        let lr = label_rect(&l, 1, &tone_row(0, 0));
        assert!(lr.right <= rects[0].left - LABEL_GAP + 0.01, "标签压到胶囊");
        assert!((label_slot_dip(RowKind::Choice, 3) - 173.0).abs() < 1e-6);
    }

    /// 鼠标命中：三胶囊中心分别 → 0/1/2；胶囊外侧落到最近项。
    #[test]
    fn click_hit_test_maps_three_pills() {
        let (l, _rows) = tone_layout();
        let row = tone_row(0, 0);
        let rects = choice_rects(&l, 1, 3);
        for (i, rc) in rects.iter().enumerate() {
            let cx = (rc.left + rc.right) * 0.5;
            assert_eq!(value_from_x(&l, &row, 1, cx), Some(i as i32), "胶囊 {i} 中心");
        }
        assert_eq!(value_from_x(&l, &row, 1, rects[0].left - 20.0), Some(0), "最左外侧 → 0");
        assert_eq!(value_from_x(&l, &row, 1, rects[2].right + 20.0), Some(2), "最右外侧 → 2");
    }

    /// 置灰单选项：点击无效；键盘 ←/→ 环形推进时跳过。
    #[test]
    fn disabled_option_not_clickable_and_keyboard_skips() {
        let (l, _rows) = tone_layout();
        let rects = choice_rects(&l, 1, 3);
        let row = tone_row(0, 0b010);
        let dark_cx = (rects[1].left + rects[1].right) * 0.5;
        assert_eq!(value_from_x(&l, &row, 1, dark_cx), None, "置灰选项点击无效");
        let clear_cx = (rects[0].left + rects[0].right) * 0.5;
        let sys_cx = (rects[2].left + rects[2].right) * 0.5;
        assert_eq!(value_from_x(&l, &row, 1, clear_cx), Some(0));
        assert_eq!(value_from_x(&l, &row, 1, sys_cx), Some(2));
        assert_eq!(choice_step(&row, 1), Some(2), "键盘 → 跳过置灰项");
        assert_eq!(choice_step(&tone_row(2, 0b010), -1), Some(0), "键盘 ← 跳过置灰项");
        let plain = tone_row(0, 0);
        assert_eq!(choice_step(&plain, 1), Some(1));
        assert_eq!(choice_step(&plain, -1), Some(2), "← 环形回绕到末项");
        assert_eq!(choice_step(&tone_row(1, 0b111), 1), Some(1));
        let mut empty = tone_row(0, 0);
        empty.options = &[];
        assert_eq!(choice_step(&empty, 1), None);
    }

    /// 4 选项「帧率」行：252 DIP 宽，仍放得进 377 内宽卡片（标签槽 117 DIP）。
    #[test]
    fn four_option_frame_rate_pills_fit() {
        let rows = vec![header("显示"), choice("帧率", &["30", "60", "120", "无上限"], 1)];
        let l = layout_of(&rows, 0.0);
        let row = row_rect(&l, 1);
        let rects = choice_rects(&l, 1, 4);
        let total = 4.0 * PILL_W + 3.0 * PILL_GAP;
        assert!((rects[0].left - (row.right - total)).abs() < 0.01);
        assert!(rects[0].left > row.left, "4 胶囊仍不越出卡片内缘");
        assert!((label_slot_dip(RowKind::Choice, 4) - 109.0).abs() < 1e-6);
        let lr = label_rect(&l, 1, &rows[1]);
        assert!(lr.right <= rects[0].left - LABEL_GAP + 0.01);
    }
}

// ---------------------------------------------------------------- v0.11.0 左侧导航图标（保持 v0.10.1 原样）

mod nav_icon_tests {
    use super::super::*;
    use super::card_layout_tests::{appearance_rows, layout_of};

    /// 用户最新要求：左侧图标不改动、依旧纯色。几何必须与 v0.10.1 完全一致：
    /// 图标 20 DIP（scale = 20/18）、左内距 12、到文字间距 10、文字槽 126；
    /// 不引入彩色底片/白字形/投影（这些常量已不存在）。
    #[test]
    fn nav_icon_geometry_matches_v0101() {
        assert_eq!(NAV_ICON_DIP, 20.0, "图标显示尺寸 20 DIP（v0.10.1 原值）");
        assert_eq!(NAV_ICON_LEFT, 12.0, "图标左内距 12 DIP（v0.10.1 原值）");
        assert_eq!(NAV_ICON_GAP, 10.0, "图标到文字间距 10 DIP（v0.10.1 原值）");
        assert!((NAV_TEXT_SLOT_W - 126.0).abs() < 1e-6, "导航文字槽 126 DIP（= v0.10.1）");
        let l = layout_of(&appearance_rows(), 0.0);
        let item = item_rect(&l, 0);
        assert!((item.bottom - item.top - 44.0).abs() < 1e-6, "导航项 44 高");
        assert!((item.right - item.left - 176.0).abs() < 1e-6, "导航项 176 宽");
        // 与绘制同源：icon_cx = item.left + 12 + 20/2；text_left = item.left + 12 + 20 + 10。
        let icon_cx = item.left + NAV_ICON_LEFT + NAV_ICON_DIP * 0.5;
        let text_left = item.left + NAV_ICON_LEFT + NAV_ICON_DIP + NAV_ICON_GAP;
        assert!((icon_cx - (item.left + 22.0)).abs() < 1e-6, "图标中心 = item.left + 22");
        assert!((text_left - (item.left + 42.0)).abs() < 1e-6, "文字起点 = item.left + 42");
        let slot = (item.right - 8.0) - text_left;
        assert!((slot - NAV_TEXT_SLOT_W).abs() < 1e-6, "槽位与绘制同源: {slot}");
        // 图标 20 DIP 完整落在 44 DIP 导航项内（上下各留 12）。
        let icon_top = (item.top + item.bottom) * 0.5 - NAV_ICON_DIP * 0.5;
        assert!(icon_top >= item.top && icon_top + NAV_ICON_DIP <= item.bottom);
        // 图标字形缩放 = 20/18（v0.10.1 同一公式；字形 ink 高 18 → 显示 20）。
        assert!((NAV_ICON_DIP / 18.0 - 1.1111112).abs() < 1e-5);
    }
}

// ---------------------------------------------------------------- v0.11.0 动效（纯函数 + 几何）

mod anim_tests {
    use super::super::*;
    use super::card_layout_tests::{appearance_rows, layout_of};
    use super::testkit::*;

    #[test]
    fn easing_endpoints_and_shape() {
        for (e, f) in [
            (Ease::OutCubic, ease_out_cubic as fn(f32) -> f32),
            (Ease::OutQuad, ease_out_quad as fn(f32) -> f32),
        ] {
            assert!((f(0.0) - 0.0).abs() < 1e-6, "{e:?}(0)=0");
            assert!((f(1.0) - 1.0).abs() < 1e-6, "{e:?}(1)=1");
            // 两端夹取：越界输入不越界输出。
            assert_eq!(f(-1.0), 0.0);
            assert_eq!(f(2.0), 1.0);
            // 单调递增 + 无过冲（ease-out：前期快、后期慢）。
            let mut prev = 0.0f32;
            for k in 1..=100 {
                let v = f(k as f32 / 100.0);
                assert!(v >= prev - 1e-6, "{e:?} 必须单调不减");
                assert!(v <= 1.0 + 1e-6, "{e:?} 不得过冲");
                prev = v;
            }
        }
        assert!((ease_out_cubic(0.5) - 0.875).abs() < 1e-6, "1-(1-t)^3");
        assert!((ease_out_quad(0.5) - 0.75).abs() < 1e-6, "1-(1-t)^2");
        assert!((ease_value(Ease::OutCubic, 0.5) - 0.875).abs() < 1e-6);
        assert!((ease_value(Ease::OutQuad, 0.5) - 0.75).abs() < 1e-6);
    }

    /// tween 采样：起点/终点精确、时长外精确吸附 `to`、dur=0 瞬时；中间值在 [from,to] 内。
    #[test]
    fn tween_exact_endpoints_and_snap() {
        for (from, to) in [(0.0f32, 1.0f32), (1.0, 0.0), (0.0, 0.0), (0.3, 0.7), (1.0, 0.0)] {
            for dur in [80u32, 120, 140, 150, 16] {
                assert_eq!(tween_value(from, to, 0.0, dur, Ease::OutCubic), from, "t=0 精确 from");
                assert_eq!(
                    tween_value(from, to, dur as f32, dur, Ease::OutCubic),
                    to,
                    "t=dur 精确 to（结束态=静态）"
                );
                assert_eq!(
                    tween_value(from, to, dur as f32 + 500.0, dur, Ease::OutCubic),
                    to,
                    "t>dur 仍精确 to"
                );
                assert_eq!(tween_value(from, to, 0.0, 0, Ease::OutCubic), to, "dur=0 瞬时落终态");
                assert_eq!(
                    tween_value(from, to, 1e9, 0, Ease::OutCubic),
                    to,
                    "dur=0 减少动画路径落终态"
                );
                let mid = tween_value(from, to, dur as f32 * 0.5, dur, Ease::OutCubic);
                assert!(
                    mid >= from.min(to) - 1e-6 && mid <= from.max(to) + 1e-6,
                    "中途不得越界 from={from} to={to} mid={mid}"
                );
            }
        }
        // 值过渡（Toggle 140ms / Choice 150ms）：首帧未完成、末帧精确。
        assert_eq!(tween_value(1.0, 0.0, 139.0, 140, Ease::OutCubic) > 0.0, true);
        assert_eq!(tween_value(1.0, 0.0, 140.0, 140, Ease::OutCubic), 0.0);
        assert_eq!(tween_value(0.0, 1.0, 150.0, 150, Ease::OutCubic), 1.0);
    }

    /// Choice 选中胶囊回弹：0.94 → 1.03 → 1.00；两端精确、峰值轻微不过度。
    #[test]
    fn choice_pop_scale_endpoints_and_bounce() {
        assert!((choice_pop_scale(0.0) - 0.94).abs() < 1e-6, "起点 0.94");
        assert_eq!(choice_pop_scale(1.0), 1.0, "终点精确 1.0（静态）");
        assert!((choice_pop_scale(0.62) - 1.03).abs() < 1e-6, "峰值 1.03");
        let mut prev = 0.0f32;
        for k in 0..=62 {
            let v = choice_pop_scale(k as f32 / 100.0);
            assert!(v >= prev - 1e-6, "升段单调");
            prev = v;
        }
        let mut prev = 1.03f32;
        for k in 63..=100 {
            let v = choice_pop_scale(k as f32 / 100.0);
            assert!(v <= prev + 1e-6, "回弹段单调回落");
            prev = v;
        }
        for k in 0..=1000 {
            let v = choice_pop_scale(k as f32 / 1000.0);
            assert!((0.94 - 1e-6..=1.03 + 1e-6).contains(&v), "回弹幅度受控: {v}");
        }
    }

    /// Toggle 手柄：静态位置 = 左 +12 / 右 −12（与 r=10 的 2 DIP 边距一致）；
    /// hover 放大 1.06×、按下微缩 0.90×；均收敛回 1.0（静态）且不越出 44×24 轨道。
    #[test]
    fn toggle_knob_position_and_scale_match_static() {
        let rows = vec![header("贴边"), toggle("永不贴边", 0)];
        let l = layout_of(&rows, 0.0);
        let tr = toggle_rect(&l, 1);
        let kx = |tp: f32| tr.left + TOGGLE_H * 0.5 + (TOGGLE_W - TOGGLE_H) * tp;
        assert!((kx(0.0) - (tr.left + 12.0)).abs() < 1e-6, "OFF 手柄中心 = left+12");
        assert!((kx(1.0) - (tr.right - 12.0)).abs() < 1e-6, "ON 手柄中心 = right−12");
        assert!((kx(0.5) - (tr.left + tr.right) * 0.5).abs() < 1e-6, "中点对称");
        let scale = |hover: f32, press: f32| {
            (1.0 + TOGGLE_HOVER_SCALE * hover) * (1.0 - TOGGLE_PRESS_SCALE * press)
        };
        assert_eq!(scale(0.0, 0.0), 1.0, "静态 = 1.0");
        assert!((scale(1.0, 0.0) - 1.06).abs() < 1e-6, "hover 1.06×");
        assert!((scale(0.0, 1.0) - 0.90).abs() < 1e-6, "按下 0.90×");
        assert!((scale(1.0, 1.0) - 1.06 * 0.90).abs() < 1e-6, "hover+按下 相乘");
        // 最大放大半径 10*1.06=10.6 + 1 DIP 阴影/2 → 仍不溢出 24 高轨道（中心在轨道中线）。
        assert!(10.0 * scale(1.0, 0.0) + 0.8 <= TOGGLE_H * 0.5 + 0.8);
        // 进度值域夹取后与静态一致：tp=1 → 渐变全开、tp=0 → 纯轨道。
        assert_eq!(tween_value(0.0, 1.0, 140.0, 140, Ease::OutCubic), 1.0);
        assert_eq!(tween_value(1.0, 0.0, 140.0, 140, Ease::OutCubic), 0.0);
    }

    /// v0.11.0 液态玻璃滑块：轨道 6 DIP；thumb 40×24、行程内缩 22；按压缩放 1.5×（1+0.5*press）；
    /// 填充终点=thumb 中心；不压标签/描述与值槽；结束态 press=0 → 1.0×（静态）。
    #[test]
    fn slider_liquid_thumb_geometry_fill_and_press() {
        use crate::liquid_thumb as lt;
        let rows = appearance_rows();
        let l = layout_of(&rows, 0.0);
        // 轨道仍 140 DIP、高 6 DIP（v0.11.0 4→6）；value_from_x 语义不变。
        // v0.11.2：头 36×22（圆角 11）、行程内缩 20；轨道仍 140 DIP、高 6 DIP。
        assert_eq!(lt::TRACK_H, 6.0);
        assert_eq!(lt::THUMB_W, 36.0);
        assert_eq!(lt::THUMB_H, 22.0);
        assert_eq!(lt::THUMB_R, 11.0);
        assert_eq!(lt::THUMB_INSET, 20.0);
        let (tx, tw, cy) = track_rects(&l, 1);
        assert!((tw - 140.0).abs() < 1e-6, "轨道宽仍 140 DIP");
        // 行程：t=0 中心 tx+20；t=1 中心 tx+tw−20；中点 tx+tw/2。
        let kx = |t: f32| lt::thumb_center_x(tx, tw, t);
        assert!((kx(0.0) - (tx + 20.0)).abs() < 1e-6);
        assert!((kx(1.0) - (tx + tw - 20.0)).abs() < 1e-6);
        assert!((kx(0.5) - (tx + tw * 0.5)).abs() < 1e-6);
        // 填充终点 = thumb 中心：t=0 填充 20 DIP；t=1 填充 120 DIP。
        assert!(((kx(0.0) - tx) - 20.0).abs() < 1e-6);
        assert!(((kx(1.0) - tx) - 120.0).abs() < 1e-6);
        // 按下最大 1.5× 时半宽 27：左端 424（描述最长 154 → x=416，余 8）；右端 578（值槽最宽值
        // 1200 pt 起笔 ≈580，余 2）——不压标签/描述/值槽。
        let left_pressed = kx(0.0) - 27.0;
        let right_pressed = kx(1.0) + 27.0;
        let desc_right = label_rect(&l, 2, &rows[2]).left + 154.0; // 带宽 desc 最宽 154 DIP
        assert!(left_pressed > desc_right, "按下左端 {left_pressed} 不压最长描述 {desc_right}");
        let vr = value_rect(&l, 1);
        assert!(right_pressed < vr.right - 50.0, "按下右端 {right_pressed} 不压值槽（值槽左起 ≈{}）", vr.right - 50.0);
        // 按压缩放：press=1 → 1.5×（36×22 → 54×33）；press=0 → 1.0（36×22）。
        let scale = |p: f32| 1.0 + lt::PRESS_SCALE * p;
        assert_eq!(scale(0.0), 1.0);
        assert!((scale(1.0) - 1.5).abs() < 1e-6);
        assert!((lt::THUMB_W * scale(1.0) - 54.0).abs() < 1e-6);
        assert!((lt::THUMB_H * scale(1.0) - 33.0).abs() < 1e-6);
        // 按压 spring：t=dur 精确 1.0；过冲有界（≤1.56×）；松开回弹到 0（静态）。
        assert_eq!(lt::ease_out_back(1.0), 1.0);
        assert_eq!(tween_value(0.0, 1.0, 170.0, 170, Ease::OutBack), 1.0, "t=dur 精确 1.0");
        assert_eq!(tween_value(0.0, 1.0, 0.0, 0, Ease::OutBack), 1.0, "减少动画(dur=0)直接终态");
        let mut peak = 0.0f32;
        for k in 0..=170 {
            peak = peak.max(lt::ease_out_back(k as f32 / 170.0));
        }
        assert!(peak > 1.02 && peak < 1.10, "spring 过冲有界: {peak}");
        assert!(scale(peak) <= 1.56);
        assert_eq!(tween_value(1.0, 0.0, 180.0, 180, Ease::OutCubic), 0.0, "回弹终点 0");
        // 按下缩放：Action 0.97、Choice 0.96（press=1 时；未变）。
        assert!((1.0 - (1.0 - PRESS_SCALE_ACTION) * 1.0 - 0.97).abs() < 1e-6);
        assert!((1.0 - (1.0 - PRESS_SCALE_PILL) * 1.0 - 0.96).abs() < 1e-6);
        assert_eq!(1.0 - (1.0 - PRESS_SCALE_ACTION) * 0.0, 1.0, "静态 1.0");
        assert_eq!(1.0 - (1.0 - PRESS_SCALE_PILL) * 0.0, 1.0, "静态 1.0");
        // 控件 hover 仍命中轨道区（含滑块头行程：静止 433..569 / 按下 424..578）。
        assert_eq!(
            control_hover(&l, &rows, 1, kx(0.0), cy),
            Some(CtlHover { row: 1, part: 0 }),
            "t=0 头中心命中"
        );
        assert_eq!(
            control_hover(&l, &rows, 1, kx(1.0), cy),
            Some(CtlHover { row: 1, part: 0 }),
            "t=1 头中心命中"
        );
    }

    /// 控件 hover 命中：滑块轨道区 / 开关本体 / Choice 胶囊（跳过置灰）/ Action 按钮；标签区不命中。
    #[test]
    fn control_hover_maps_controls_and_ignores_labels() {
        let rows = appearance_rows();
        let l = layout_of(&rows, 0.0);
        // Slider（row 1）：轨道区命中；标签区不命中。
        let (tx, tw, cy) = track_rects(&l, 1);
        assert_eq!(
            control_hover(&l, &rows, 1, tx + tw * 0.5, cy),
            Some(CtlHover { row: 1, part: 0 }),
            "滑块轨道中心"
        );
        assert_eq!(control_hover(&l, &rows, 1, tx - 7.0, cy), Some(CtlHover { row: 1, part: 0 }), "轨道左侧放宽 8");
        assert_eq!(control_hover(&l, &rows, 1, tx - 12.0, cy), None, "轨道外 12 DIP 不命中");
        let lr = label_rect(&l, 1, &rows[1]);
        assert_eq!(control_hover(&l, &rows, 1, lr.left + 10.0, cy), None, "标签文字区不命中");
        // Choice（row 4）：每个胶囊中心 → 对应下标；胶囊间隙不命中。
        let rects = choice_rects(&l, 4, 3);
        let ccy = (rects[0].top + rects[0].bottom) * 0.5;
        for (oi, rc) in rects.iter().enumerate() {
            let cx = (rc.left + rc.right) * 0.5;
            assert_eq!(
                control_hover(&l, &rows, 4, cx, ccy),
                Some(CtlHover { row: 4, part: oi as u8 }),
                "Choice 胶囊 {oi}"
            );
        }
        assert_eq!(
            control_hover(&l, &rows, 4, rects[0].right + PILL_GAP * 0.5, ccy),
            None,
            "胶囊间隙不命中"
        );
        // Action（row 11）：按钮中心命中；标签区不命中。
        let br = action_button_rect(&l, 11);
        let bcx = (br.left + br.right) * 0.5;
        let bcy = (br.top + br.bottom) * 0.5;
        assert_eq!(control_hover(&l, &rows, 11, bcx, bcy), Some(CtlHover { row: 11, part: 0 }));
        let lr11 = label_rect(&l, 11, &rows[11]);
        assert_eq!(control_hover(&l, &rows, 11, lr11.left + 10.0, bcy), None);
        // Info（row 17）不命中。
        let ir = info_value_rect(&l, 17);
        assert_eq!(control_hover(&l, &rows, 17, (ir.left + ir.right) * 0.5, ccy), None);
        // Toggle：44×24 开关本体命中；同行标签不命中。
        let hrows = vec![header("贴边"), toggle("永不贴边", 0)];
        let hl = layout_of(&hrows, 0.0);
        let tr = toggle_rect(&hl, 1);
        let tcx = (tr.left + tr.right) * 0.5;
        let tcy = (tr.top + tr.bottom) * 0.5;
        assert_eq!(control_hover(&hl, &hrows, 1, tcx, tcy), Some(CtlHover { row: 1, part: 0 }));
        assert_eq!(control_hover(&hl, &hrows, 1, tr.left - 30.0, tcy), None, "开关左侧标签不命中");
        // 置灰选项不命中（色调行 bit1 置灰）；置灰行整行不命中。
        let mut tone = choice("色调", &["通透", "深色", "跟随系统"], 0);
        tone.choices_disabled = 0b010;
        let trows = vec![header("材质参数"), tone, slider("圆角", 0, 120, 55, "")];
        let tl = layout_of(&trows, 0.0);
        let trects = choice_rects(&tl, 1, 3);
        let tcy2 = (trects[0].top + trects[0].bottom) * 0.5;
        assert_eq!(
            control_hover(&tl, &trows, 1, (trects[1].left + trects[1].right) * 0.5, tcy2),
            None,
            "置灰胶囊不 hover"
        );
        assert_eq!(
            control_hover(&tl, &trows, 1, (trects[0].left + trects[0].right) * 0.5, tcy2),
            Some(CtlHover { row: 1, part: 0 })
        );
        let mut dis = toggle("永不贴边", 0);
        dis.disabled = true;
        let drows = vec![header("贴边"), dis];
        let dl = layout_of(&drows, 0.0);
        let dtr = toggle_rect(&dl, 1);
        assert_eq!(
            control_hover(&dl, &drows, 1, (dtr.left + dtr.right) * 0.5, (dtr.top + dtr.bottom) * 0.5),
            None,
            "置灰行不 hover"
        );
    }

    /// 动效存储：未记录 → None/default；收敛值保留；tween 起帧值 = from；clear 全清。
    #[test]
    fn anim_store_values_and_clear() {
        let mut s = AnimStore::default();
        let k = AnimKey::RowHover(0, 1);
        assert_eq!(s.get(k), None);
        assert_eq!(s.value_or(k, 0.0), 0.0);
        s.values.insert(k, 1.0);
        assert_eq!(s.get(k), Some(1.0));
        assert_eq!(s.value_or(k, 0.0), 1.0);
        // tween 起始值 = from；同 key 的 tween 优先于 values。
        let tk = AnimKey::Toggle(0, 2);
        s.tweens.insert(tk, Tween::new(1.0, 0.0, 140, Ease::OutCubic));
        assert_eq!(s.get(tk), Some(1.0), "起帧 = from");
        assert_eq!(s.value_or(tk, 9.0), 1.0);
        // key tag 仅日志用；不 panic。
        assert!(k.tag().contains("row_hover"));
        assert!(tk.tag().contains("toggle"));
        s.choice_from.insert((0, 4), 1);
        s.clear();
        assert_eq!(s.get(k), None);
        assert_eq!(s.get(tk), None);
        assert!(s.choice_from.is_empty());
        assert!(s.tweens.is_empty());
    }

    /// 减少动画映射：SPI 读到 0（关闭）才减少；读到 1 / 读取失败 → 正常动画。
    #[test]
    fn reduced_motion_mapping() {
        assert!(!reduced_from_client_area_animation(None), "读取失败 → 不减少（保持现有观感）");
        assert!(!reduced_from_client_area_animation(Some(true)), "动画开启 → 正常动画");
        assert!(reduced_from_client_area_animation(Some(false)), "动画关闭 → 减少动画");
        // 减少动画语义等价于 dur=0：直接落终态（不建 tween、不起定时器）。
        assert_eq!(tween_value(0.0, 1.0, 1.0, 0, Ease::OutCubic), 1.0);
        assert_eq!(tween_value(1.0, 0.0, 1.0, 0, Ease::OutCubic), 0.0);
    }
}

/// v0.23.0：只换 Windows 原生外壳（保留自绘内容）的纯函数测试。
mod native_shell_tests {
    use super::super::*;
    use super::testkit::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        SW_SHOWMAXIMIZED, WS_CAPTION, WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU,
        WS_THICKFRAME, WS_VISIBLE,
    };

    #[test]
    fn native_style_is_standard_overlapped_window() {
        // 必须带：CAPTION / SYSMENU / THICKFRAME / MINIMIZEBOX / MAXIMIZEBOX。
        for (name, bit) in [
            ("WS_CAPTION", WS_CAPTION.0),
            ("WS_SYSMENU", WS_SYSMENU.0),
            ("WS_THICKFRAME", WS_THICKFRAME.0),
            ("WS_MINIMIZEBOX", WS_MINIMIZEBOX.0),
            ("WS_MAXIMIZEBOX", WS_MAXIMIZEBOX.0),
        ] {
            assert_ne!(NATIVE_STYLE.0 & bit, 0, "NATIVE_STYLE 缺 {name}");
            assert_ne!(WS_OVERLAPPEDWINDOW.0 & bit, 0, "WS_OVERLAPPEDWINDOW 缺 {name}");
        }
        assert_eq!(NATIVE_STYLE.0, WS_OVERLAPPEDWINDOW.0, "style = 标准可缩放窗口（无自绘边框）");
        assert_eq!(NATIVE_STYLE.0 & WS_POPUP.0, 0, "不得含 WS_POPUP");
        // open() 创建时 = NATIVE_STYLE | WS_VISIBLE。
        let open_style = NATIVE_STYLE.0 | WS_VISIBLE.0;
        assert_ne!(open_style & WS_VISIBLE.0, 0);
        assert_eq!(open_style & WS_POPUP.0, 0);
        // ex-style = 仅 APPWINDOW；不得含 LAYERED / NOACTIVATE / TOOLWINDOW / TRANSPARENT。
        assert_ne!(NATIVE_EXSTYLE.0 & WS_EX_APPWINDOW.0, 0, "保留任务栏入口");
        assert_eq!(NATIVE_EXSTYLE.0 & WS_EX_LAYERED.0, 0, "非 layered（BitBlt 提交）");
        assert_eq!(NATIVE_EXSTYLE.0 & WS_EX_TOOLWINDOW.0, 0, "不用 TOOLWINDOW");
        assert_eq!(NATIVE_EXSTYLE.0 & WS_EX_NOACTIVATE.0, 0);
        assert_eq!(NATIVE_EXSTYLE.0 & WS_EX_TRANSPARENT.0, 0, "不再整窗透明穿透");
    }

    #[test]
    fn native_default_and_min_client_sizes() {
        assert_eq!(design_dip_size(), (1088.0, 672.0), "默认客户区 1088×672 DIP");
        assert_eq!(NATIVE_DEFAULT_CLIENT_DIP, (1088.0, 672.0));
        assert_eq!(NATIVE_MIN_CLIENT_DIP, (900.0, 600.0), "最小客户区 900×600 DIP");
        // 1.5x：默认 device = 1632×1008（与旧设计稿一致）。
        assert_eq!(panel_device_size(1.5), (1632, 1008));
        assert_eq!(px_from_dip(1088.0, 144), 1632);
        assert_eq!(px_from_dip(672.0, 144), 1008);
        assert_eq!(px_from_dip(900.0, 144), 1350);
        assert_eq!(px_from_dip(600.0, 144), 900);
        // 外框 ≥ 内客户区（含标题栏/边框）；且 min_outer_size 与 window_outer_size 同源。
        for dpi in [96u32, 120, 144, 192] {
            let cw = px_from_dip(NATIVE_DEFAULT_CLIENT_DIP.0, dpi);
            let ch = px_from_dip(NATIVE_DEFAULT_CLIENT_DIP.1, dpi);
            let (ow, oh) = window_outer_size(cw, ch, dpi);
            assert!(ow > cw && oh > ch, "dpi={dpi}: outer {ow}x{oh} 应含 NC");
            let mw = px_from_dip(NATIVE_MIN_CLIENT_DIP.0, dpi);
            let mh = px_from_dip(NATIVE_MIN_CLIENT_DIP.1, dpi);
            assert_eq!(min_outer_size(dpi), window_outer_size(mw, mh, dpi));
            assert_eq!(min_outer_size(dpi), (mw + (ow - cw), mh + (oh - ch)));
        }
        assert_eq!(SW_SHOWMAXIMIZED.0, 3, "最大化恢复用 SW_SHOWMAXIMIZED");
    }

    #[test]
    fn window_geometry_roundtrip_and_parse_rejects_bad() {
        let g = WindowGeometry { left: 120, top: 80, right: 1500, bottom: 1000, maximized: false };
        let text = serialize_geometry(&g);
        assert_eq!(parse_geometry(&text), Some(g));
        let gm = WindowGeometry { left: -100, top: 20, right: 900, bottom: 700, maximized: true };
        assert_eq!(parse_geometry(&serialize_geometry(&gm)), Some(gm));
        // 缺键 / 坏值 / 尺寸过小 / 空文本 → None（open 回退居中）。
        assert_eq!(parse_geometry(""), None);
        assert_eq!(parse_geometry("garbage"), None);
        assert_eq!(parse_geometry("left=0\ntop=0\nright=100\nbottom=100\n"), None, "过小");
        assert_eq!(parse_geometry("left=x\ntop=0\nright=900\nbottom=700\n"), None);
        assert_eq!(parse_geometry("left=0\ntop=0\nright=900\n"), None);
        // 未知键忽略、顺序无关、maximized 支持 1/true。
        let t = "bottom=700\nmaximized=true\nfoo=bar\nright=900\ntop=0\nleft=0\n";
        assert_eq!(
            parse_geometry(t),
            Some(WindowGeometry { left: 0, top: 0, right: 900, bottom: 700, maximized: true })
        );
    }

    #[test]
    fn geometry_clamps_to_work_area_and_min_size() {
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
        let (min_w, min_h) = (900, 600);
        // 正常在区内：原样。
        let r = RECT { left: 100, top: 80, right: 1300, bottom: 900 };
        assert_eq!(clamp_window_rect(r, work, min_w, min_h), r);
        // 左上越界：贴回工作区左上，尺寸不变（够大）。
        let r = RECT { left: -500, top: -300, right: 700, bottom: 600 };
        let c = clamp_window_rect(r, work, min_w, min_h);
        assert_eq!((c.left, c.top), (0, 0));
        assert_eq!((c.right - c.left, c.bottom - c.top), (1200, 900));
        // 右下越界：贴回工作区右下，尺寸不变。
        let r = RECT { left: 1800, top: 1000, right: 2600, bottom: 1600 };
        let c = clamp_window_rect(r, work, min_w, min_h);
        assert_eq!((c.right, c.bottom), (1920, 1040));
        assert_eq!((c.right - c.left, c.bottom - c.top), (800.max(min_w), 600.max(min_h)));
        // 比最小尺寸还小：放大到 min（再尽量贴工作区）。
        let r = RECT { left: 500, top: 300, right: 900, bottom: 600 };
        let c = clamp_window_rect(r, work, min_w, min_h);
        assert_eq!((c.right - c.left, c.bottom - c.top), (min_w, min_h));
        assert!(c.left >= work.left && c.right <= work.right && c.top >= work.top && c.bottom <= work.bottom);
        // 比工作区还大：缩到工作区大小并贴左上。
        let r = RECT { left: -100, top: -100, right: 5000, bottom: 4000 };
        let c = clamp_window_rect(r, work, min_w, min_h);
        assert_eq!((c.left, c.top, c.right, c.bottom), (0, 0, 1920, 1040));
        // 工作区比 min 还小（极端小屏）：仍保证 min 尺寸，贴工作区左上。
        let tiny = RECT { left: 10, top: 20, right: 600, bottom: 400 };
        let r = RECT { left: 100, top: 100, right: 900, bottom: 700 };
        let c = clamp_window_rect(r, tiny, min_w, min_h);
        assert_eq!((c.left, c.top), (10, 20));
        assert_eq!((c.right - c.left, c.bottom - c.top), (min_w, min_h));
    }

    #[test]
    fn native_layout_has_no_custom_title_and_no_title_buttons() {
        let mut rows = vec![header("组"), slider("滑杆", 0, 100, 30, "")];
        rows.extend((0..20).map(|_| slider("长列表", 0, 100, 30, "")));
        let l = layout(1088.0, 672.0, &rows, 0.0);
        assert_eq!(l.title_h, 0.0, "不再有自绘标题行");
        assert_eq!(l.left_cont.top, 12.0, "内容顶 = PANEL_INSET");
        assert_eq!(l.row_view.top, 58.0);
        // 自绘最小化/关闭按钮的哨兵矩形必须在客户区外（旧路径不命中）。
        for r in [l.min_btn, l.close_btn] {
            assert!(r.left < 0.0 && r.top < 0.0 && r.right < 0.0 && r.bottom < 0.0);
            assert!(!inside(r, 10.0, 10.0));
        }
        // 可缩放：更大 client 能容纳更多可视高度；更小（但仍≥最小 900×600）仍然布局合法。
        let big = layout(1600.0, 1000.0, &rows, 0.0);
        let small = layout(900.0, 600.0, &rows, 0.0);
        assert!(big.rows.view_h > l.rows.view_h);
        assert!(small.rows.view_h > 0.0);
        assert!(small.left_cont.bottom > small.left_cont.top);
        assert!(small.row_view.right > small.row_view.left);
        // 背景不透明：窗口底/顶颜色 alpha=1（不再有 alpha=0 的 squircle 透明角）。
        for dark in [false, true] {
            let pal = palette(dark);
            assert_eq!(color(pal.window_top).a, 1.0, "window_top 不透明");
            assert_eq!(color(pal.window_bottom).a, 1.0, "window_bottom 不透明");
        }
        assert!(rows.len() > 20);
    }
}
