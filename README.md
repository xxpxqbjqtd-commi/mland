<p align="center">
  <img src="assets/banner.png" alt="MLand — Windows 上的液态玻璃灵动岛" width="100%">
</p>

<p align="center">
  <a href="LICENSE"><img alt="License: GPL-3.0-only" src="https://img.shields.io/badge/license-GPL--3.0--only-blue.svg"></a>
  <img alt="Rust" src="https://img.shields.io/badge/Rust-1.99%2B-orange?logo=rust&amp;logoColor=white">
  <img alt="Windows 10/11 x64" src="https://img.shields.io/badge/Windows-10%20%2F%2011%20x64-0078D6?logo=windows&amp;logoColor=white">
  <a href="https://github.com/xxpxqbjqtd-commi/mland/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/xxpxqbjqtd-commi/mland?label=release"></a>
</p>

<p align="center">
  <b>Windows 桌面顶部的原生液态玻璃灵动岛</b><br>
  Rust · D3D11 · DirectComposition · Direct2D / DirectWrite · 无 WebView2 · 无 Electron
</p>

---

## 这是什么

**MLand** 是屏幕顶部的一条「液态玻璃」胶囊：实时采样并折射背后的桌面，展开后成为消息、媒体、待办、剪贴板和插件面板。它完全使用 Rust + Win32 原生实现，不依赖 WebView2、Electron 或前端框架。

> 当前版本：**v0.27.0**（2026-12-31）· [下载最新 Release](https://github.com/xxpxqbjqtd-commi/mland/releases/latest) · [更新日志](CHANGELOG.md)
>
> MLand 是独立开源项目，与 Apple Inc. 无关；"Dynamic Island" 仅用于描述产品形态。交互与产品设计参考了 GPL-3.0 项目 [fly-island](https://github.com/flyl1u/fly-island)，详见[许可证与致谢](#许可证与致谢)。

<p align="center">
  <img src="assets/screenshot-messages.png" alt="MLand 展开态 — 消息页（演示数据）" width="86%">
</p>

<p align="center"><sub>展开态 · 消息页（截图为演示数据，非真实通知）</sub></p>

<p align="center">
  <img src="assets/screenshot-settings.png" alt="MLand 设置窗 — 系统 / 应用内更新" width="90%">
</p>

<p align="center"><sub>设置窗 · 系统 → 关于：版本、日志、设置导入导出与应用内更新</sub></p>

## 功能亮点

| | 能力 | 说明 |
|---|---|---|
| 🪟 | **液态玻璃外观** | 实时桌面抓取（Desktop Duplication / WGC）、D3D11 HLSL 折射 / 色散 / 超椭圆轮廓、DirectComposition 合成；未使用自绘彩虹边或静态贴图 |
| 🔔 | **消息与通知** | Windows 通知聚合；微信 / QQ 专属通道与通知跳转；消息页支持多种通知来源和可点击操作 |
| 🎵 | **媒体与歌词** | 媒体卡片、专辑封面、音频频谱、播放控制；支持 QQ 音乐、网易云音乐、酷狗 KRC 等歌词来源 |
| 📋 | **剪贴板与文件** | 剪贴板历史、文件条目、拖出到外部应用；剪贴板增强插件可把统计视图并入剪贴板页 |
| ✅ | **待办与本地推送** | 本机待办；本地 HTTP 推送接口仅监听 `127.0.0.1:47891`，供脚本 / Agent / CLI 发送通知 |
| 🧩 | **插件中心** | 导入、启停、命令、下载、更新、移除；**Plugin API v4** 支持富组件、`tiles`、增强插件与视图持久化；插件以独立子进程运行 |
| ⚙️ | **原生设置与主题** | D2D 自绘双栏卡片设置窗；深色 / 通透 / 跟随系统、字体、图标主题、多显示器 DPI、开机自启、动画参数 |
| ⬆️ | **应用内更新** | **v0.27.0 新增**：启动后台检查 + 设置页一键“检查更新”，Ed25519 签名清单 + SHA-256 校验 + helper 原地替换并重启，不再需要手动去 GitHub 下载新包 |

## 应用内更新（v0.27.0）

首次安装只需从 [Releases](https://github.com/xxpxqbjqtd-commi/mland/releases/latest) 下载 `mland-0.27.0.exe` 运行一次。之后新版本发布时：

1. 启动后会在后台静默检查一次更新；发现新版本时，设置窗的 **系统 → 关于 → 更新状态** 会显示 `发现新版本 vX.Y.Z`。
2. 打开 **设置 → 系统 → 关于 → 检查更新**：下载新 exe、校验 Ed25519 更新清单签名和 SHA-256，完成后弹窗确认重启。
3. 确认后启动独立 helper：等待旧进程正常退出 → 旧 exe 改名为 `.old` → 放入新 exe → 启动新版本；失败自动回滚旧版本。
4. 更新只替换主 `mland.exe`；设置、插件数据、待办与剪贴板保存在 `%APPDATA%\MLand` / `%LOCALAPPDATA%\MLand`，不会被覆盖。

**安全设计**：`latest.json` 使用离线保存的 Ed25519 私钥签名，公钥硬编码在 `src/updater.rs`；`latest.json.sig` 随 Release 一起发布。仅接受官方 GitHub Release 资产 URL、stable 通道、更新的语义版本、大小上限与 SHA-256 精确匹配。`CN=MXM` 的自签名 Authenticode 证书**不**被用作更新信任根。

发布资产：

| 资产 | 用途 |
|---|---|
| `mland-0.27.0.exe` | 完整主程序（首次安装 + 后续自动更新） |
| `latest.json` | 最新稳定版清单（版本 / 资产 URL / 大小 / SHA-256 / 发布说明） |
| `latest.json.sig` | 对 `latest.json` 原始字节的 Ed25519 签名（hex） |

诊断命令（用于本地测试或排障）：

```powershell
mland.exe --check-update    # 只检查并写日志
mland.exe --install-update  # 检查→下载→校验→退出并替换；建议先关闭正在运行的实例
```

> 更新下载使用 Windows 自带的 `curl.exe`（Win10 1803+；插件下载同款依赖）。应用以 `%LOCALAPPDATA%\MLand` 为默认安装位置；便携运行时只要 exe 所在目录可写、且没有其他实例占用，也能原地更新。详细设计与发布清单见 [`docs/UPDATE.md`](docs/UPDATE.md)。

## 系统要求

- **Windows 10 / 11 x64**；Windows 11 为本轮验证环境。
- 支持 D3D11 与 DirectComposition 的显卡和驱动。
- 从源码构建还需要：
  - Rust（本项目以 **Rust 1.99.1** 构建；clean-room 测试使用 Rust 1.101 通过）
  - `rustup target add x86_64-pc-windows-gnu`
  - MinGW-w64 工具链：`x86_64-w64-mingw32-gcc` 与 `windres` 在 `PATH` 中（或设置 `WINDRES` 指向 `windres.exe`）

## 从源码构建

```powershell
git clone https://github.com/xxpxqbjqtd-commi/mland.git
cd mland

rustup target add x86_64-pc-windows-gnu

# 先把 MinGW-w64 的 bin 目录加入 PATH（例如 MSYS2 或 WinLibs）
cargo build --release --target x86_64-pc-windows-gnu
```

产物：`target\x86_64-pc-windows-gnu\release\mland.exe`。

```powershell
# 完整单元测试
cargo test --bin mland --target x86_64-pc-windows-gnu

# 编译检查
cargo check --bin mland --target x86_64-pc-windows-gnu
```

v0.27.0：`cargo test` **889 passed / 0 failed / 25 ignored**；clean-room 构建 + 测试通过。

## 运行与命令

```powershell
.\target\x86_64-pc-windows-gnu\release\mland.exe
```

首次启动在屏幕顶部显示收起态胶囊并创建托盘图标；右键托盘可展开、打开设置、切换主题或退出。

```powershell
mland.exe --expanded          # 启动时展开
mland.exe --open-settings     # 启动时打开设置窗
mland.exe --notify "构建完成" "MLand 已发布" --notify-app DSH --notify-url https://example.com/
```

本地推送（仅回环）：

```powershell
Invoke-RestMethod -Method Post -Uri http://127.0.0.1:47891/notify `
  -ContentType 'application/json' -Body '{"title":"构建完成","body":"MLand 已发布","app":"DSH"}'
```

程序数据：`%APPDATA%\MLand`（设置、插件、视图、待办）与 `%LOCALAPPDATA%\MLand`（安装目录、日志、`updates\` 缓存）；日志：`%LOCALAPPDATA%\MLand\mland.log`。

## 架构

```mermaid
flowchart LR
    Desktop[桌面 / 屏幕] -->|DXGI Desktop Duplication / WGC| Capture[Capture<br/>实时背景采样]
    Capture -->|BGRA / HDR 帧| Glass[GLASS<br/>D3D11 + HLSL 透镜/色散]
    Glass -->|DirectComposition Visual| Screen[Windows 合成器]
    UI[Direct2D + DirectWrite<br/>文字 / 图标 / 控件 / 设置窗] --> Screen
    OS[Win32 / Shell / 媒体 SMTC / 通知 / 输入] --> Host[MLand Host<br/>Rust]
    Host --> Glass
    Host --> UI
    Host --> Plugins[插件运行时<br/>子进程 / stdin-stdout JSON]
    Plugins --> Host
    Host --> Update[Updater<br/>GitHub Release + Ed25519 + SHA-256]
    Update -->|helper 替换 + 重启| Host
```

- **单进程宿主**：窗口、D3D11、DirectComposition、DXGI 抓屏、Direct2D/DirectWrite、通知/媒体/剪贴板/待办/插件状态机都在 Rust 中。
- **无 WebView**：全部界面原生绘制；玻璃着色器 `src/shader.hlsl` 编译进二进制，运行时 `D3DCompile`。
- **插件运行时**：每个插件独立子进程（PowerShell / pwsh / exe / cmd / python），通过 JSON 行协议通信。
- **更新器**：`src/updater.rs`，独立 helper 模式（`--apply-update`）+ 设置窗状态机 + 后台检查 + WinHTTP/curl 下载 + 签名/SHA-256 校验 + 回滚。

更详细的设计说明见 [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md)。

## 插件开发

插件是包含 `plugin.json` 的文件夹（或 `.mlplug` / zip 包）。内置示例：

- `hello-notify` — 最小通知 / 命令示例
- `clipboard-stats` — 剪贴板增强插件（`"enhances": "clipboard"`）
- `device-battery` — 外设电量（Logitech HID++ / 蓝牙 BLE；`tiles` 视图示例）
- `rich-demo` — 按钮 / 输入框 / 图表 / 链接与视图持久化示例

开始阅读：[`plugins-sdk/README.md`](plugins-sdk/README.md) · [`docs/plugin-api.md`](docs/plugin-api.md) · [`plugins-sdk/template/`](plugins-sdk/template/)

> **安全提示**：插件以当前用户权限运行，**没有沙箱 / 代码签名校验**。只安装你信任的来源；宿主的清单校验/权限与输入校验不能替代审查插件代码。更新签名只保护主程序，不保护第三方插件。

## 项目结构

```text
src/                    Rust 宿主源码（Win32 / D3D11 / DComp / D2D / DirectWrite）
  updater.rs            应用内更新（Ed25519 / SHA-256 / helper / 回滚）
  shader.hlsl           液态玻璃 HLSL 着色器
  settings_ui/          设置窗 UI 与单元测试
plugins-sdk/            插件模板、示例与开发说明
plugins-catalog/        内置插件源（catalog.json + .mlplug）
docs/                   Plugin API v4、用户手册、架构、更新器设计
assets/                 Logo、README 截图与社交预览图
examples/               Rust 示例
verify/                 仅单元测试依赖的少量夹具
```

## 文档

- [`docs/user-guide.md`](docs/user-guide.md) — 用户手册（安装、交互、设置、插件、FAQ）
- [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) — 原生渲染、模块与数据流
- [`docs/UPDATE.md`](docs/UPDATE.md) — 在线更新协议、签名/清单格式与发版流程
- [`docs/plugin-api.md`](docs/plugin-api.md) — Plugin API v4 规范
- [`plugins-sdk/README.md`](plugins-sdk/README.md) — 插件开发包与示例
- [`CHANGELOG.md`](CHANGELOG.md) — 公开版本变更记录
- [`CONTRIBUTING.md`](CONTRIBUTING.md) · [`SECURITY.md`](SECURITY.md) · [`CODE_OF_CONDUCT.md`](CODE_OF_CONDUCT.md)

## 已知限制与边界

- 仅支持 Windows x64；不提供 macOS / Linux 构建。
- 应用内更新当前只替换主 `mland.exe`，不自动替换文档、插件 SDK 或目录中的内置插件；插件通过插件中心单独升级。
- 首次从 v0.26.22 或更早版本升级到 v0.27.0 需手动下载一次（旧版本不含更新器）；之后的版本可通过应用内更新完成。
- 当前官方 exe 未使用受公开信任的 Authenticode 证书（`CN=MXM` 自签名仅用于本机开发）；更新完整性由 Ed25519 清单签名与 SHA-256 保证。Windows SmartScreen 可能在首次手动下载时提示未知发布者，这是自签名/未签名开源构建的预期行为。
- 更新检查依赖 GitHub 可访问性与系统 `curl.exe`；若网络受限或 exe 所在目录不可写，会保留旧版本并给出错误提示。
- 歌词与媒体元数据来自第三方公开接口，可能随上游变化而失效；媒体/通知能力依赖 Windows 版本与已配置的系统通道。
- 系统/硬件级异常（如 WHEA）不属于应用可修复范围；详见仓库历史验证报告（未纳入公开源码）。

## 参与贡献

欢迎 Issue 与 Pull Request！提交前请阅读 [`CONTRIBUTING.md`](CONTRIBUTING.md)，至少运行：

```powershell
cargo check --bin mland --target x86_64-pc-windows-gnu
cargo test --bin mland --target x86_64-pc-windows-gnu
```

提交日志/截图前请先脱敏（不要包含通知内容、账号、个人路径、未公开配置）。安全漏洞请按 [`SECURITY.md`](SECURITY.md) 私下报告，不要直接公开利用细节。

## 许可证与致谢

本项目以 **GNU General Public License v3.0（GPL-3.0-only）** 发布，完整条款见 [`LICENSE`](LICENSE)。分发修改版本时请遵守 GPL-3.0 的源码提供与版权声明要求。

- [fly-island](https://github.com/flyl1u/fly-island) — GPL-3.0；MLand 的产品交互与部分设计研究参考了该项目。两者是独立项目，无隶属或背书关系。
- liquid-glass / island-v3 设计探索与 C++ 原生原型 — 本项目玻璃外观、参数与渲染基线的来源。
- 源码注释与设计文档中引用的第三方链接、研究与商标归各自作者所有。
- 本项目不包含第三方商业字体；界面文字使用系统字体回落链（Segoe UI / Microsoft YaHei UI 等）。

<p align="center"><sub>如果 MLand 让你觉得 Windows 桌面有意思了一点，欢迎点个 Star ⭐</sub></p>
