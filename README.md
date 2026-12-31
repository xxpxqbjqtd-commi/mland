# MLand

> **Windows 桌面灵动岛 · Rust + D3D11 + DirectComposition 原生实现**

MLand 是屏幕顶部的一条「液态玻璃」胶囊：它实时采样并折射背后的桌面，展开后成为消息、媒体、待办和剪贴板面板。项目使用 Rust + Win32 原生实现，**不依赖 WebView2、Electron 或前端框架**。

当前源码版本：**v0.26.22**（2026-12-25）。这是本项目的首次开源发布，仓库包含可构建的最新源码与文档；不包含预编译安装包。

> MLand 是独立实现，与 Apple Inc. 无关；"Dynamic Island" 仅用于描述产品形态。产品交互参考了 GPL-3.0 项目 [fly-island](https://github.com/flyl1u/fly-island)，详见[许可证与致谢](#许可证与致谢)。

## 功能

- **液态玻璃灵动岛**：D3D11 + DirectComposition 合成、DXGI Desktop Duplication / WGC 背景采样、实时 HLSL 折射/色散；Direct2D + DirectWrite 原生文字层。
- **消息与通知**：聚合 Windows 通知，并对微信 / QQ 等提供跳转与操作入口（取决于系统通知 / UI Automation 通道是否可用）。
- **媒体控制与歌词**：媒体卡片、专辑封面、音频频谱、播放控制；支持 QQ 音乐、网易云音乐、酷狗 KRC 等歌词来源（第三方接口可能变动）。
- **剪贴板与文件**：剪贴板历史、文件条目、拖出到外部应用。
- **待办与本地推送**：本地 HTTP 接口（仅监听 `127.0.0.1:47891`）供脚本/CLI 发送通知。
- **插件中心**：可安装/启停/命令/更新/卸载插件；**Plugin API v4** 支持原生页、富组件、`tiles`、增强插件和持久化。内置示例与 SDK 见 [`plugins-sdk/`](plugins-sdk/) 与 [`docs/plugin-api.md`](docs/plugin-api.md)。
- **原生设置与外观**：深色/通透主题、图标主题、字体、多显示器 DPI、动画、开机自启；设置窗使用自绘 D2D 内容。

## 系统要求

- Windows 10 / 11（x64）；Windows 11 为本轮验证环境。
- 需要支持 D3D11 与 DirectComposition 的显卡/驱动。
- 从源码构建需要：
  - Rust（本项目以 **Rust 1.99.1** 验证）
  - `x86_64-pc-windows-gnu` 目标：`rustup target add x86_64-pc-windows-gnu`
  - MinGW-w64 工具链（`x86_64-w64-mingw32-gcc` 与 `windres` 在 `PATH` 中，或用 `WINDRES` 环境变量指定 `windres.exe`）

## 从源码构建

```powershell
git clone https://github.com/xxpxqbjqtd-commi/mland.git
cd mland

# 首次需要一次
rustup target add x86_64-pc-windows-gnu

# 在 PATH 中提供 MinGW-w64 的 gcc/windres 后：
cargo build --release --target x86_64-pc-windows-gnu
```

产物：`target\x86_64-pc-windows-gnu\release\mland.exe`。

运行单元测试：

```powershell
cargo test --bin mland --target x86_64-pc-windows-gnu
```

测试源码是仓库的一部分，包含 `verify/` 下少量无法省略的测试夹具（歌词/封面小样本）；不需要完整的内部验证目录即可构建。

> 本机验证记录（v0.26.22）：`cargo test --bin mland` **885 passed / 0 failed / 25 ignored**；`cargo check` 0 warning。Windows/build 依赖若缺省 `windres`，请先安装 MSYS2 MinGW-w64 或 WinLibs，并把其 `bin` 目录加入 `PATH`。

## 运行

```powershell
.\target\x86_64-pc-windows-gnu\release\mland.exe
```

首次启动会在屏幕顶部显示收起态胶囊，并在托盘创建图标；右键托盘图标可展开、打开设置或退出。常用参数：

```powershell
mland.exe --expanded          # 启动时展开
mland.exe --open-settings     # 启动时打开设置窗
mland.exe --notify "构建完成" "MLand 已发布" --notify-app DSH --notify-url https://example.com/
```

本地推送接口示例：

```powershell
Invoke-RestMethod -Method Post -Uri http://127.0.0.1:47891/notify `
  -ContentType 'application/json' -Body '{"title":"构建完成","body":"MLand 已发布","app":"DSH"}'
```

程序数据位于 `%APPDATA%\MLand` 与 `%LOCALAPPDATA%\MLand`；日志为 `%LOCALAPPDATA%\MLand\mland.log`。本仓库不自动注册开机启动，除非传入 `--enable-autostart` 或在设置中开启。

## 插件

插件是包含 `plugin.json` 的文件夹（或 `.mlplug` / zip 包），入口可以是 PowerShell / pwsh / exe / cmd / python。可以从插件中心导入、扫描、启停，或从 `plugins-catalog/catalog.json` 内置源安装示例：

- `hello-notify`：最小通知示例
- `clipboard-stats`：剪贴板增强插件（`"enhances": "clipboard"`）
- `device-battery`：外设电量（Logitech HID++ / 蓝牙 BLE 电量，`tiles` 视图示例）

开发文档：[`plugins-sdk/README.md`](plugins-sdk/README.md) · [`docs/plugin-api.md`](docs/plugin-api.md) · [`plugins-sdk/template/`](plugins-sdk/template/)

> **安全提示**：插件以当前用户权限运行，没有沙箱/代码签名校验。只安装你信任的来源；插件权限/命令白名单与输入校验由宿主做基础约束，但不能替代对插件代码的审查。

## 项目结构

```text
src/                 Rust 宿主源码（Win32 / D3D11 / DComp / D2D / DirectWrite）
src/shader.hlsl      玻璃 HLSL 着色器（运行时 D3DCompile）
src/settings_ui/     设置窗 UI 与其单元测试
plugins-sdk/         插件模板、示例与开发说明
plugins-catalog/     内置插件源（catalog.json + .mlplug）
docs/plugin-api.md   Plugin API v4 规范
examples/            Rust 示例（形状预览）
verify/              仅单元测试依赖的少量夹具
```

实现特点：单进程、无 GUI 框架；玻璃 pass 用 D3D11/DirectComposition，文字/控件用 Direct2D/DirectWrite 绘制；设置窗使用原生窗口外壳 + D2D 自绘内容；插件由独立子进程运行。源码注释以中文为主。

## 近期版本

### v0.26.22 — 2026-12-25

- **修复设置窗快速点击/切换分区导致卡死或原生闪退**：`with_ui` 借用期间 `repaint()` 同步 `UpdateWindow` 会重入 `WM_PAINT`，通过裸 `static mut UI` 指针制造第二个 `&mut Ui`（别名 UB）。现在借用内只 `InvalidateRect`、把绘制延后到借用结束，并用 RAII 深度守卫拒绝嵌套借用；新增 2 个单测。
- 验证：快速切换设置分区压力下，修复前 installed release 在 31–235 次点击内以 `0xC000041D`/`0xC0000005` 退出；修复后 installed release 连续 2×400 次设置切换 + 1×400 次主面板点击（设置窗保持打开）存活；全量回归 PASS=14 / FAIL=0 / WARN=0 / SKIP=2。

### 历史

此仓库是 **v0.26.22** 的首次开源源码快照。此前版本（v0.26.21 及更早）的开发记录未随仓库公开；后续变更将记录在 [`CHANGELOG.md`](CHANGELOG.md)。

## 许可证与致谢

本项目以 **GNU General Public License v3.0（GPL-3.0-only）** 发布，完整条款见 [`LICENSE`](LICENSE)。你可以按照 GPL-3.0 使用、修改和再分发；分发修改版本时需提供对应源码并保留许可证与版权声明。

- **fly-island**（<https://github.com/flyl1u/fly-island>）：GPL-3.0。MLand 的产品交互与部分设计研究参考了这一项目；`fly-island` 是独立项目，与 MLand 无隶属关系，也不为其背书。
- **liquid-glass / island-v3** 研究与本项目早期原型：玻璃外观、参数与 C++/D3D11 基线来自本项目的设计探索。
- 源码和设计中引用的第三方链接、研究与商标归各自所有者；详见源码注释与 `docs/`。
- 本项目不包含任何第三方商业字体；界面文字使用系统字体（如 Segoe UI / Microsoft YaHei UI）回落链。

## 参与

欢迎提交 Issue 与 Pull Request。提交前请运行 `cargo check --bin mland` 与 `cargo test --bin mland --target x86_64-pc-windows-gnu`；涉及 UI 的改动请附上 Windows 上的实际验证说明。请勿在 Issue 中粘贴个人日志、账号、聊天内容或未脱敏的系统截图。
