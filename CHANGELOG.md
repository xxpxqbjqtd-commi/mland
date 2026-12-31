# Changelog

## v0.27.0 — 2026-12-31

### Added

- **应用内在线更新**
  - 启动后后台静默检查一次 GitHub Release；设置窗 **系统 → 关于** 新增“更新状态”与“检查更新”行。
  - 下载更新前先验证 Ed25519 签名的 `latest.json`（`latest.json.sig`），再校验 exe 大小与 SHA-256；仅接受官方 Release 资产、stable 通道与更高版本。
  - 独立 updater helper：旧进程正常退出后替换 `mland.exe`，失败自动回滚；不覆盖 `%APPDATA%\MLand` 用户数据。
  - 发布资产包含 `mland-0.27.0.exe`、`latest.json`、`latest.json.sig`；清单协议见 `docs/UPDATE.md`。
  - 诊断入口：`--check-update`（只检查）与 `--install-update`（检查→下载→校验→替换）。
  - 新增 `src/updater.rs` 及 4 个单元测试（版本比较、Ed25519 向量与篡改拒绝、清单解析拒绝、资产 URL 白名单）。
- **仓库与文档**
  - 新版 README（banner、徽章、应用截图、功能亮点、架构图、更新与插件说明）。
  - 新增 `docs/ARCHITECTURE.md`、`docs/UPDATE.md`、公开版 `docs/user-guide.md`。
  - 新增 Issue/PR 模板、`CONTRIBUTING.md`、`SECURITY.md`、`CODE_OF_CONDUCT.md`。
  - 新增 Logo、README 截图与社交预览图；demo 通知文案改为通用演示数据。

### Fixed

- 沿用 v0.26.22 的设置窗重入修复；本版不改变色散/玻璃/主面板布局/插件协议。

### Verification

- `cargo test --bin mland --target x86_64-pc-windows-gnu`: **889 passed / 0 failed / 25 ignored**。
- 本地签名更新端到端：隔离副本 `0.27.0` + 本地签名清单 `0.27.1` → 下载/验签/校验 → helper 替换 → 新进程启动成功（`updater.log: apply ok`）。
- 发布构建：Rust 1.101 / MinGW-w64 x86_64-pc-windows-gnu，release 可执行文件 5,322,752 B。

## v0.26.22 — 2026-12-25

首次开源发布（源码快照）。

### Fixed

- 修复设置窗快速点击、快速切换分区时卡死并可能以 `0xC0000005` / `0xC000041D` 原生闪退的问题。
  - 根因：`settings_ui::with_ui` 通过 `static mut UI` 创建 `&mut Ui` 且无重入保护；`repaint()` 在借用期间同步 `UpdateWindow` 会立刻重入 `WM_PAINT → draw_layered_frame → with_ui`，构造出第二个 `&mut Ui`，即 Rust 可变引用别名未定义行为。16ms 动画 tick（`anim_tick` / `scroll_anim_tick`）每帧都可能触发。
  - 修复：借用期间只 `InvalidateRect`，将 `UpdateWindow` 延后到借用结束；新增 RAII 借用深度守卫，嵌套借用直接拒绝（记一次日志）；新增 `borrow_guard_defers_repaint_and_rejects_reentry` 与 `borrow_guard_releases_on_panic` 两个单元测试。
  - 验证：修复前 installed release 在 31 / 97 / 230 / 235 次设置分区切换时崩溃；修复后 installed release 连续 2×400 次设置切换与 1×400 次设置窗保持打开时主面板点击均存活。全量回归 PASS=14 / FAIL=0 / WARN=0 / SKIP=2，`cargo test --bin mland` 885 passed / 0 failed / 25 ignored。

### Documentation

- 开源仓库整理：新增 GPL-3.0 许可证、构建说明与公开 README；清理了内部构建脚本与机器专属路径依赖。
