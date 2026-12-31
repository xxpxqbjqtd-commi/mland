# 贡献指南

欢迎改进 MLand！提交前请先阅读本指南。

## 开发环境

- Windows 10 / 11 x64
- Rust（项目以 1.99.1 验证；stable 也可构建）
- `rustup target add x86_64-pc-windows-gnu`
- MinGW-w64：`x86_64-w64-mingw32-gcc` 与 `windres` 在 `PATH` 中（或设置 `WINDRES`）

```powershell
cargo check --bin mland --target x86_64-pc-windows-gnu
cargo test --bin mland --target x86_64-pc-windows-gnu
```

## 提交内容

- 保持改动聚焦；一个 PR 只解决一个明确问题。
- UI/行为变更请附上：系统版本、DPI/缩放、复现步骤、前后截图或日志（已脱敏）。
- 不要提交 `target/`、验证日志、崩溃 dump、个人配置/账号、真实通知内容或未脱敏截图。
- 修改 `settings_content` 行数/i18n 时，请同步更新相关单元测试与 `docs/user-guide.md`。
- 修改更新器/清单格式时，请同步更新 `docs/UPDATE.md`、README 与签名校验测试。

## 代码约定

- 代码注释以中文为主，保留原有“为什么这么写”的说明；避免只复述实现。
- 不引入 WebView/Electron/前端运行时；保持原生 Rust + Win32 + D3D11/D2D 架构。
- 新依赖需说明用途；安全相关改动必须覆盖失败/回滚路径。

## 提交信息

建议格式：

```text
feat(updater): ...
fix(settings): ...
docs: ...
```

提交即表示你同意以 GPL-3.0-only 许可发布你的贡献。
