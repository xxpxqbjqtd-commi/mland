# MLand 架构说明

MLand 是一个单进程、无 WebView 的 Windows 桌面应用：

```text
Win32 消息循环
  ├─ 窗口 / 托盘 / 快捷键 / 输入状态机
  ├─ 桌面抓取 (DXGI Desktop Duplication / Windows.Graphics.Capture)
  ├─ D3D11 液态玻璃渲染 → DirectComposition
  ├─ Direct2D / DirectWrite 内容与设置窗
  ├─ 通知 / 微信 / QQ / 媒体 SMTC / 歌词 / 剪贴板 / 待办
  ├─ 本地推送 HTTP (127.0.0.1:47891)
  ├─ 插件运行时（每个插件独立子进程，JSON 行协议）
  └─ Updater（GitHub Release + Ed25519 + SHA-256 + helper 替换）
```

## 主要模块

| 模块 | 职责 |
|---|---|
| `src/glass.rs` | D3D11 设备、HLSL 编译、swap chain、DirectComposition visual |
| `src/shader.hlsl` | 液态玻璃片元/顶点着色器：背景折射、边缘透镜、超椭圆遮罩、计算色散 |
| `src/capture.rs`, `wgc_capture.rs` | 桌面帧采样、自身窗口排除、HDR/SDR 帧归一化 |
| `src/text.rs` | DirectWrite / Direct2D 文字层、字形、图标绘制 |
| `src/media_card.rs` | 展开面板（功能栏、消息/媒体/待办/剪贴板、插件视图、富组件） |
| `src/main.rs` | 窗口、消息循环、输入、状态机、通知/媒体/剪贴板/待办集成 |
| `src/settings.rs`, `settings_ui.rs`, `settings_content.rs` | 设置模型、设置窗窗口与自绘 UI、分区/行定义与动作 |
| `src/plugin.rs` | 插件清单、进程生命周期、JSON 协议、原生页解析、下载/目录 |
| `src/push.rs` | 本地回环 HTTP 通知接口与 CLI 通知发送 |
| `src/lyrics*.rs`, `media.rs` | 媒体控制、歌词来源与时间轴 |
| `src/updater.rs` | v0.27.0 在线更新：清单读取、Ed25519 验证、下载与 hash 校验、helper 替换/回滚 |
| `src/i18n.rs` | 中英双语文本与 Action/Choice 选项组 |

## 渲染路径

1. 抓屏模块获取显示器桌面帧；不抓取 MLand 自己的窗口（DDA/WGC 排除 + 自捕获保护）。
2. 帧作为 shader 输入，玻璃 shader 在 D3D11 中完成背景采样、折射与边缘色散。
3. Direct2D / DirectWrite 在同一 D3D11 设备上绘制文字、图标、卡片与控件。
4. 最终 visual 通过 DirectComposition 提交给 Windows 合成器；窗口本身是透明/层叠或原生混合外壳。
5. 动画由 waitable timer / 16ms 定时器推进，按展开/收起状态改变窗口与布局。

## 设置窗

- 原生 Win32 窗口外壳 + Direct2D 自绘内容（双栏卡片、可滚动行区、动画）。
- 行由 `settings_content::SECTIONS` 的 `RowDef` 描述；`RowKind` 包含 Slider/Choice/Toggle/Info/Action/ActionPair/Header。
- 动作行通过 `RowOptions` 的 action key 回调到 `settings_content::on_row_changed`；例如 `export-logs`、`export-settings`、`import-settings`、`push-test`、`update-now`。
- `settings_ui::with_ui` 使用 `static mut UI` 指针；v0.26.22 起用 RAII 借用深度守卫防止重入，借用内 `repaint()` 只 `InvalidateRect`，`UpdateWindow` 延后到借用结束后。

## 插件运行时

- 插件目录：`%APPDATA%\MLand\plugins\<id>\plugin.json` + 入口脚本/程序。
- 宿主以子进程启动插件，通过 stdin/stdout 的 JSON 行交换 `start/command/activate/tick/stop` 与 `notify/status/log/view`。
- `plugin.json` 可声明 `slot`、`enhances`、`commands`、`permissions`、`intervalSecs`；`view` 支持 `rows`、`tiles`、`components`。
- 插件以当前用户权限运行，无沙箱；宿主做协议/长度/命令白名单校验，不构成安全隔离。
- 插件源：内置 `plugins-catalog/catalog.json` + 用户自定义 `sources.json`；包为 zip / `.mlplug`，下载后校验 size/sha256。

## 本地推送

- 默认监听 `127.0.0.1:47891`（可用 `MLAND_PUSH_PORT` 覆盖）。
- `POST /notify` 接收 JSON `{title, body, app, url, silent}`；`GET /health` 返回基本状态。
- 仅回环地址；有 Host / Origin / Content-Type 校验，防 DNS rebinding。无认证，不应暴露到公网。

## 应用内更新（v0.27.0）

发布侧：

```text
GitHub Release vX.Y.Z
  ├─ mland-X.Y.Z.exe
  ├─ latest.json
  └─ latest.json.sig   (Ed25519 over exact latest.json bytes, hex)
```

应用侧：

1. `fetch_manifest()` 从 `releases/latest/download/latest.json` 读取清单与 `latest.json.sig`；先验签再解析 JSON。
2. 比较 `version` 与 `CARGO_PKG_VERSION`；只接受 stable 通道、严格更高版本。
3. `download_and_verify()` 将资产下载到 `%LOCALAPPDATA%\MLand\updates\vX.Y.Z\mland-new.exe`，核对 size 与 SHA-256。
4. 用户确认后 `launch_helper()` 把当前 exe 复制为 `updates\mland-updater-<pid>.exe`，以 `--apply-update <new> <target> <parent_pid> <sha>` 启动；当前进程走 `WM_CLOSE` 正常退出。
5. helper 等父进程结束，验证新文件 hash，重命名旧 exe 为 `mland.exe.old`，复制新 exe 到原路径并启动；启动失败则回滚旧 exe。
6. 新版本启动时清理 `.old` 与旧 helper；设置窗通过 `request_content_refresh()` 刷新更新状态。

关键约束：

- 只有官方资产 URL（`https://github.com/xxpxqbjqtd-commi/mland/releases/download/...`）被接受；测试时可通过 `MLAND_UPDATE_MANIFEST_URL` 指向本机服务。
- 资产名禁止路径分隔符/穿越；大小上限 128MB；清单 tag 必须与 `v{version}` 一致。
- Windows Authenticode 自签名 `CN=MXM` 不参与更新信任判断；信任根是内置 Ed25519 公钥。
- 更新只替换主 exe；不修改 `%APPDATA%` 用户数据。插件/文档更新不在本链路内。

更详细协议与发版步骤见 [`UPDATE.md`](UPDATE.md)。
