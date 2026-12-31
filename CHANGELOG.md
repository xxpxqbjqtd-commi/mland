# Changelog

## v0.26.22 — 2026-12-25

首次开源发布（源码快照）。

### Fixed

- 修复设置窗快速点击、快速切换分区时卡死并可能以 `0xC0000005` / `0xC000041D` 原生闪退的问题。
  - 根因：`settings_ui::with_ui` 通过 `static mut UI` 创建 `&mut Ui` 且无重入保护；`repaint()` 在借用期间同步 `UpdateWindow` 会立刻重入 `WM_PAINT → draw_layered_frame → with_ui`，构造出第二个 `&mut Ui`，即 Rust 可变引用别名未定义行为。16ms 动画 tick（`anim_tick` / `scroll_anim_tick`）每帧都可能触发。
  - 修复：借用期间只 `InvalidateRect`，将 `UpdateWindow` 延后到借用结束；新增 RAII 借用深度守卫，嵌套借用直接拒绝（记一次日志）；新增 `borrow_guard_defers_repaint_and_rejects_reentry` 与 `borrow_guard_releases_on_panic` 两个单元测试。
  - 验证：修复前 installed release 在 31 / 97 / 230 / 235 次设置分区切换时崩溃；修复后 installed release 连续 2×400 次设置切换与 1×400 次设置窗保持打开时主面板点击均存活。全量回归 PASS=14 / FAIL=0 / WARN=0 / SKIP=2，`cargo test --bin mland` 885 passed / 0 failed / 25 ignored。

### Documentation

- 开源仓库整理：新增 GPL-3.0 许可证、构建说明与公开 README；清理了内部构建脚本与机器专属路径依赖。
