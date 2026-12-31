# MLand 用户手册

## 1. MLand 是什么

MLand 是屏幕顶部的一条「玻璃胶囊」：它实时抓取它背后的桌面并做折射/透镜处理，
看起来像一块真的液态玻璃浮在桌面上。展开后是一块面板，显示时间和电量，
右上角的齿轮按钮可以打开设置窗。

- 快捷方式：桌面 `MLand.lnk`（安装器可选，默认创建；`tools/build-signed.ps1` 也会更新它）；开始菜单 `MLand\MLand.lnk` 与 `MLand\卸载 MLand.lnk`（v0.17.0 安装器）。**v0.19.0 起桌面/开始菜单 MLand 快捷方式的图标跟随「主题图标」设置**（深色 `app-dark.ico` / 浅色 `app-light.ico`），目标路径不变；安装目录随附 `app-dark.ico` 与 `app-light.ico`。
- 单实例：重复双击不会出现第二个岛，第二次启动直接退出，日志记 `second instance, exit`
  （`src/main.rs:1575-1590`）

---

## 2. 安装与启动

**安装（推荐，v0.17.0 起）**

2. 按向导操作：欢迎 → 安装位置（默认 `%LOCALAPPDATA%\MLand`，**当前用户，无需管理员权限**）→ 附加任务（**桌面快捷方式**默认勾；**开机自启**默认不勾；开始菜单快捷方式与卸载程序始终创建）→ 安装 → 完成（可勾「运行 MLand」）。
3. 静默安装：`MLand-Setup-0.17.0.exe /S [/D=<目录>]`（`/D=` 必须是最后一个参数、路径不加引号）；静默卸载：`Uninstall.exe /S`。
4. 入口：桌面 `MLand.lnk`（若勾选）、开始菜单 → MLand → MLand；卸载：设置 → 应用 → MLand（或开始菜单 → MLand → 卸载 MLand）。
5. 升级安装：直接运行新安装包；安装器检测到目标目录已有 `mland.exe` 会先结束运行中的 MLand 再替换 exe；设置/剪贴板历史等数据保留。
6. **也支持便携运行**：把 `mland.exe` 复制到任意普通文件夹双击即可。注意别放在被系统标记为「低完整性」的目录（例如某些受限目录里直接双击），否则托盘图标可能加不上、设置也可能存不下来。

首次启动会在屏幕顶部正中显示收起态胶囊（`src/main.rs:1733`，`work.top` 贴工作区顶部）。
启动后桌面右下角托盘区出现 **MLand** 图标（提示文字 `MLand`，`src/tray.rs:37`）。
   若 Explorer 刚启动导致图标添加失败，程序每 2 秒重试，最多 10 次（`src/main.rs:74-77`）。

程序按「每显示器 DPI 感知（Per-Monitor V2）」运行（`src/main.rs:1562`），
所以设置在 100%/125%/150% 缩放下都按同一套比例显示。
界面上写的尺寸单位是 **逻辑像素（DIP，界面写作 `pt`）**，实际屏幕像素 = 逻辑像素 × 当前显示器缩放
（`src/main.rs:553-554`、`src/main.rs:1732`）。

---

## 3. 三种状态

| 状态 | 外观 | 尺寸 |
|---|---|---|
| 收起胶囊 | 顶部一条玻璃胶囊，左侧时间、右侧电量（`src/text.rs:401-415`） | 默认 **340 × 38** 逻辑像素（`src/settings.rs:36-37`） |
| 展开面板 | 大面板：标题「MLand」、右上 `v0.3.0`、齿轮按钮、「现在 HH:mm」「电源 xx%」（`src/text.rs:325-399`） | 默认 **640 × 320** 逻辑像素（`src/settings.rs:38-39`） |
| 贴边 tuck | 只露出屏幕顶部的一条，宽度不变 | 露出高度 **10 逻辑像素**（`src/main.rs:85`，`src/main.rs:501`） |

展开/收起是弹簧动画，不是硬切（`src/spring.rs`，由 `src/main.rs:775-783` 触发）。 **v0.20.0**：展开动画改为**全向（四面）展开**（内容居中锚定、从中心向四周揭示；按玻璃 squircle 圆角裁剪；stage 预留弹簧过冲边距，四角不再被裁成直角）——见 §11.1.1。
tuck 拉出/缩回的动画时长 160 ms（`src/main.rs:87`、`src/main.rs:588-596`）。

---

## 4. 交互速查

| 操作 | 结果 | 代码 |
|---|---|---|
| 单击岛（收起态） | 展开 | `src/main.rs:729-734` |
| 单击岛（展开态） | 收起 | 同上 |
| 按住拖动（移动超过 4 逻辑像素才生效） | 移动岛的位置，松手后限制在显示器工作区内 | 阈值 `src/main.rs:81`、`src/main.rs:669-670`；夹取 `src/main.rs:481-491` |
| 拖到顶部附近松手（距工作区顶 < 6 逻辑像素） | 进入 tuck，只露 10 像素条 | `src/main.rs:83`、`src/main.rs:700-703` |
| 鼠标移到 tuck 条上 | 立刻拉出成正常收起态 | `src/main.rs:1045-1049` |
| 鼠标离开拉出的岛 | 1.5 秒后缩回 tuck | `src/main.rs:93`、`src/main.rs:1069-1074` |
| **v0.23.2** 从 tuck 拉出并展开后鼠标离开 | 先自动收起，再按「贴边等待」自动缩回 tuck（粘性贴边；拖离顶部才退出 tuck） | `should_sticky_tuck`、`tuck_sticky` |
| **v0.23.2** 新消息自动弹出 | 停留设定秒数后自动收起并恢复原 tab（修复曾卡在展开） | `tick_auto_pop` + `auto_pop_tick_allowed` |
| 单击 tuck 条 | 拉出并展开 | `src/main.rs:717-728` |
| 收起态悬停 400 ms | 自动展开 | `src/main.rs:89`、`src/main.rs:1050-1060` |
| 展开态鼠标离开 1.2 秒 | 自动收起 | `src/main.rs:91`、`src/main.rs:1075-1085` |
| 按 **ESC** | 收起（仅展开态） | `src/main.rs:759-766` |
| 展开态点击岛外 | 收起 | `src/main.rs:767-772` |
| 展开态点右上角**齿轮** | 打开设置窗 | `src/text.rs:339-361`（绘制）、`src/main.rs:684-688`（点击） |
| 展开态点顶部**功能区图标**（消息 / 媒体 / 待办） | 切换界面；两页长度（自适应高度）不同时播放**展开/收拢高度过渡动画**（v0.15.0，见 §11.1）；等高直接切换 | `activate_bar` → `start_tab_resize_anim` |
| 展开态点顶部**功能区第 4 个图标**（📁 剪贴板） | 剪贴板历史 + 文件暂存页（v0.16.0，见 §11.2）；把文件拖到岛上 → 暂存并自动切页/展开 | `activate_bar` → `PanelTab::Clipboard`；`WM_DROPFILES` → `on_drop_hdrop` |
| 展开态按住剪贴板页**文件行/文本行往岛外拖**（v0.16.1） | 拖到资源管理器/桌面 → 复制文件；拖到编辑器 → 粘贴文本（仅复制，不删源文件；Esc/无效位置取消） | `clip_drag_armed` → `start_clip_drag_out` → `DoDragDrop`（`dragout.rs`） |
| 右键单击岛 | **不弹菜单**（已取消；所有菜单都在托盘图标上） | `src/main.rs:1475-1479` |
| **左键**单击托盘图标 | 展开 / 收起（等同单击岛） | `src/main.rs:1496-1502` |
| **右键**单击托盘图标 | 弹出 5 项菜单：展开 / 收起 · 深色玻璃 · 通透玻璃 · 设置… · 退出 | `src/tray.rs:70-92` |

齿轮按钮是 28×28 逻辑像素、距上 14 / 距右 14，命中区放大到 32×32，
鼠标移上去会变成手型光标（`src/text.rs:339-361`、`src/main.rs:1358-1379`、`src/main.rs:1395-1425`）。
tuck 状态下不响应齿轮（`src/main.rs:1366`）。

> 拖拽只在松手后**保存位置**（`src/main.rs:696-698`），没拖过就不会生成位置文件。

---

## 5. 设置窗

**打开方式**（任选其一）：

- 展开面板 → 右上角齿轮按钮（`src/main.rs:684-688`）
- 右键托盘图标 → 「设置…」（`src/tray.rs:79`、`src/main.rs:1437`）

**窗口形态（v0.23.0：Windows 原生窗口外壳 + 自绘内容）**：

- 设置窗现在是**标准 Windows 窗口**：系统标题栏（「MLand 设置」/「MLand Settings」+ 图标 + 最小化/最大化/关闭）、系统边框/拖边缩放、系统阴影与 DWM 圆角；`WS_OVERLAPPEDWINDOW | WS_VISIBLE` + `WS_EX_APPWINDOW`，普通 Z 序（不再置顶、不再自绘标题栏）。
- **保留原有的 D2D 自绘内容**：左栏 6 个分项（图标/选中胶囊）、右栏双栏卡片、全部 30 项设置、插件中心全部功能（导入/文件夹导入/下载/命令/启用/卸载/功能区顺序上移下移/图标主题适配/自动更新/重新扫描），以及**液态玻璃滑块、悬停/焦点/按压动效、动效与主题/字体/滚动**全部保留；只把标题栏/边框/缩放/阴影交给 Windows。
- **v0.23.1 圆角统一 12 DIP**：面板 squircle `PANEL_R` 40→12、左右容器跟随 12、卡片 `CARD_R` 16→12、导航项 12；**全部面板/容器/卡片/导航 12 DIP**（150% → 18 device px）。**原生 DWM 外框仍为系统 8 DIP（150% → 12px）**，这是 Win32 原生圆角上限（`DWMWCP_ROUND`，无法传半径）；日志 `outerR=12.00 padP=12.00 innerR=0.00 deviceR=18.00 deviceP=18.00`（`innerR=0` 是旧派生显示值，容器实际=PANEL_R=12）。
- 默认客户区 **1088×672 DIP**（150% 下 1632×1008 device），主屏工作区居中；可拖边缩放，最小客户区 900×600 DIP；可最大化/还原/最小化；关闭用系统 ✕ 或 Alt+F4。**修改设置仍立即保存并生效**，没有「应用/取消」。
- **记住大小/位置**：保存 normal rect + 最大化标志到 `%APPDATA%\MLand\settings-window.txt`（简单 key=value，**不是** settings 键）；下次打开恢复并 clamp 到工作区；不保存最小化状态。
- 主题：`界面主题`（跟随系统/浅色/深色）继续决定自绘内容与 DWM 标题栏深浅；系统「减少动画」仍生效。
- 内容为 D2D 自绘（不是 Win32 Checkbox/ComboBox 等原生控件）；Windows 只负责标题栏/边框/缩放/阴影。
- 单实例：重复点齿轮/托盘菜单不会开出第二个窗口，只会 `SW_RESTORE` + 前置已有窗口；关闭设置窗只销毁窗口，岛继续运行；`--open-settings`/`--test-settings-section` 等验收钩子保留。

**设置窗的键盘操作**（不想用鼠标时）：

- `↑` / `↓` 切换左侧分项；`Tab` 切到当前分项的下一个参数行（跳过只读行）
- `←` / `→` 按该行的步长微调数值；空格切换「色调」和「开机自启」
- 改动立即生效并自动写入 `settings.json`，界面上没有额外的「保存」步骤
- **`ESC` 不是用来关设置窗的**：按 ESC 收起的是背后那个岛。关设置窗请点系统标题栏右上角的 ✕（或 Alt+F4）。

> 只有「已改过设置」时才会写出 `settings.json`；全新安装第一次启动不会创建它
> （保存点只在设置变更时触发，见 `src/main.rs:813`、`src/main.rs:939`、`src/settings.rs:165-182`）。

---

## 6. 通透 vs 深色

| 色调 | 参数 | 观感 |
|---|---|---|
| 通透（默认） | `uTint = 0`、`uLight = 1` | 真玻璃：只折射背景、几乎不加色。浅色桌面上会**接近隐形** |
| 深色 | `uTint = 1.05`、`uLight = 0` | 从黑到透明的渐变，深色桌面/浅色桌面都能看清轮廓 |

数值来源：`src/params.rs:47-52`；切换逻辑 `src/main.rs:785-814`。
切换入口：托盘菜单「深色玻璃 / 通透玻璃」（`src/tray.rs:76-77`），或设置 → 材质 → 色调（`src/settings_content.rs:135-150`）。
选择会写进 `settings.json` 的 `tone` 字段，下次启动保持（`src/settings.rs:121`、`src/settings.rs:139`）。

---

## 6.1 图标（v0.19.0 黑色底板 · 中空 Liquid Glass 灵动岛轮廓环 + 中心留白；外圈无彩虹、无斜纹/高光斑）

- **设计**：**黑色 iOS 式超椭圆圆角方**（v0.19.0；左上 `#1B1D24` → 右下 `#06070A`；深色细边 + 很淡白色内边高光；外投影参数同白底版）（白/极浅冷白 + 细冷灰边 + 内白边 + 轻冷影；平面干净）；**只有一圈「灵动岛」胶囊轮廓是液态玻璃**：胶囊形**玻璃环**（外 816×380、环厚 58px、r=190 @1024；孔 700×264），**环内中心留白**（透出黑色底板，仅孔边极轻内阴影暗示厚度）。无波形/无镜头/无光球/无星芒。
- **环体玻璃**：冷白→浅蓝灰半透明玻璃环；**仅保留平滑的左上白色高光弧 + 白色内缘线**、环内下缘很轻的白色反射弧（alpha 0.26）；冷灰外缘 + 白内缘 + 环内上左冷色内阴影/孔边轻阴影 → 玻璃管/液态玻璃的厚度与折射感。**不再有斜向反光条、左上椭圆高光斑、左下高光斑**（v0.19.0 去掉：它们在 256/24px 下像脏条纹）。
- **外圈无彩虹（v0.18.7 起）**：环外缘为**中性冷灰玻璃边 + 中性柔和阴影**；无外缘彩色线、无外围色散光晕、无 RGB 分离影。
- **内缘很淡的色散（v0.19.0 更淡）**：仅在内缘（孔边界）保留很细、很淡的一条低透明度光谱边（`fringe_in=5`、70% 光谱 + 30% 白、alpha 0.55，≈1.25px@256）+ 孔边极轻内阴影；整体是**黑色底板 + 清透玻璃环 + 黑色中心**（原中性环阴影在黑底上呈很淡的冷色柔影）。
- **同一 artwork**：`app.ico` = `app-tray.ico`（16/20/24/32/40/48/64/128/256，32bpp PNG；ID 1/2）；exe/资源管理器/桌面/开始菜单/安装器/卸载器 + 托盘统一；仍不按明暗换色。小尺寸 16/20 时玻璃环缩为细环 + 极淡色散（小尺寸母版 thick 76/fringe_in 7/hi 24/中性阴影 ×1.5），中心仍留白；24/32 起完整。
- **灵感来源（仅研究、不分发、不复制素材）**：[Apple Newsroom《Apple 推出灵动活泼、赏心悦目的新软件设计》（2025-06-08）](https://www.apple.com.cn/newsroom/2025/06/apple-introduces-a-delightful-and-elegant-new-software-design/) 的 **Liquid Glass** + 灵动岛轮廓；全部由 `tools/make-ring-glass-icon.py` 原创绘制，**不含 Apple 标志/字样/素材**。
- **托盘加载**：右下角通知区（可能收在溢出面板「^」里）按当前 DPI 的小图标尺寸加载（150% 下 24×24；v0.19.0 重启后实测 250% → 40×40）；日志 `tray icon source=embedded app.ico (resource id=1; dark tile) size=40x40`（浅色 `app-light.ico (resource id=2; light tile)`）、`tray icon added=true err=0`；托盘右键菜单不变；图标启动时加载，换图标需重启 MLand。

---

## 7. 开机自启

- 开关位置：设置 → **系统** → 「开机自启」（`src/settings_content.rs:161-171`）
- 实际做法：写/删注册表 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 下的值名 **`MLand`**
  （`src/settings.rs:8-9`、`src/settings.rs:321-329`），值内容是带引号的 exe 完整路径
- 每次启动会以 `settings.json` 为准校准注册表（`src/main.rs:1640-1651`）
- 从旧版升级时会自动把注册表值 `FlyDark` 迁移成 `MLand`（`src/settings.rs:290-313`）

---

## 8. 退出

右键托盘 **MLand** 图标 → 「退出」（`src/tray.rs:81`、`src/main.rs:1438-1442`），
程序走正常的 `WM_CLOSE` 流程并注销托盘图标（`src/main.rs:1504-1507`、`src/main.rs:1912`）。
  关闭设置窗不会退出程序：点系统标题栏的 ✕ 只销毁设置窗，岛继续在托盘里运行。

---

## 9. 文件与注册表位置

| 内容 | 位置 | 代码 |
|---|---|---|
| 设置 | `%APPDATA%\MLand\settings.json` | `src/config.rs:16-31`、`src/settings.rs:152-182` |
| 位置记忆（v0.7.0 起按显示器分条） | `%APPDATA%\MLand\position.json` | `src/config.rs`、`src/main.rs` |
| 日志 | exe 同目录 `mland.log`（发布副本即 `%LOCALAPPDATA%\MLand\mland.log`） | `src/util.rs:10-15` |
| **崩溃日志**（v0.7.0 起） | `%APPDATA%\MLand\crash.log`（1 MB × 2 轮转，滚动为 `crash.log.1`） | `src/crash.rs` |
| 设备丢失重启防抖标记（v0.7.0 起） | `%APPDATA%\MLand\crash-recovery.json` | `src/main.rs` |
| 微信辅助功能恢复标记（仅在需要写微信内存时才创建） | `%APPDATA%\MLand\wechat-a11y-recovery.json` | `src/wechat_channel.rs` |
| 开机自启 | `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\MLand` | `src/settings.rs:8-9` |
| 单实例锁 | 互斥体 `Local\MLand.Island` | `src/main.rs:1575` |

配置目录有回退链：`%APPDATA%\MLand` → `%LOCALAPPDATA%\MLand` → exe 目录\MLand
（`src/config.rs:16-31`）。日志每次启动**追加**写入，不会清空历史（`src/util.rs:13-14`）。

---

## 10. 本地推送与扩展接入（v0.13.0）

> 让**脚本 / Agent / 第三方工具**把通知直接推到岛上（不经过 Windows 通知中心）。
> 设置窗 → **通知 → 本地推送** 提供开关、地址与「发送测试」按钮。

### 10.1 接口（仅本机回环）

- 地址：`http://127.0.0.1:47891`（默认；可用环境变量 `MLAND_PUSH_PORT` 覆盖，多实例/测试用；设置窗「推送地址」显示实际端口）。
- `GET /health` → `{"ok":true,"app":"mland","version":"0.13.0","port":47891,"pushEnabled":true}`（探活）。
- `POST /notify`，**必须** `Content-Type: application/json` → `{"ok":true,"queued":1}`。

| 字段 | 类型 | 说明 |
|---|---|---|
| `title` | string | 标题；与 `body` 至少一个非空（只给 `body` 时取前 120 字当标题） |
| `body` | string | 正文，可空 |
| `app` | string | 来源显示名（消息行的应用标签；默认「推送」） |
| `url` | string | 可选；点击该行时用默认浏览器打开并收起岛；**仅** `http://` / `https://` |
| `silent` | bool | 默认 `false`；`true` = 只进消息列表，**不**自动弹出 |

**限制与清洗**：`title` ≤120、`body` ≤500、`app` ≤32 字符（超长截断加 `…`；换行/控制字符压成空格）；请求体 ≤64KB；`url` ≤2048 且必须有 host（拒绝 `javascript:`/`file:`/userinfo/反斜杠等）；`silent` 必须布尔。
**响应**：`200` 入队；`400` 载荷/URL/Host 错；`403` Origin 非本机回环；`404` 路径错；`405` 方法错；`413` 过大；`415` 非 JSON；`429` 队列满（64 条）；`503` 停止/并发过多。
**安全**：只绑定 `127.0.0.1`（不监听 `0.0.0.0`）；校验 `Host` 仅允许 `127.0.0.1:47891` / `localhost:47891`（防 DNS rebinding）；带 `Origin` 的浏览器请求必须是 `http://127.0.0.1:47891` 或 `http://localhost:47891`（跨源 `403`）——**本地网页不能静默灌通知**。接口无鉴权：能连本机回环的程序都能推（与桌面通知同级信任）。
**行为**：进「消息」页（与系统 / QQ / 微信通知同一列表，最多 50 条、**仅内存、重启清空**）；带未读圆点与相对时间；非 `silent` 走现有自动弹出（需「新消息自动弹出」开；锁屏/不可见/拖动中不弹）；点击：带 `url` → 打开默认浏览器 + 收起，无 `url` → 仅收起。

### 10.2 发送方式

**PowerShell**（推荐：会等待并显示响应）：
```powershell
$json = '{"title":"构建完成","body":"MLand v0.13.0 已发布","app":"DSH"}'
Invoke-RestMethod -Method Post -Uri http://127.0.0.1:47891/notify -ContentType 'application/json; charset=utf-8' -Body ([Text.Encoding]::UTF8.GetBytes($json))
```

**curl**：
```bat
curl -s -X POST http://127.0.0.1:47891/notify -H "Content-Type: application/json" -d "{\"title\":\"构建完成\",\"body\":\"MLand v0.13.0 已发布\",\"app\":\"DSH\"}"
```

**MLand 自带 CLI**（不建窗、不写日志、不参与单实例；发给正在运行的实例）：
```bat
mland.exe --notify "构建完成" "MLand v0.13.0 已发布" --notify-app DSH --notify-url https://example.com/
mland.exe --notify "静默提醒" --notify-silent
mland.exe --notify --json "{\"title\":\"构建完成\",\"body\":\"...\",\"app\":\"DSH\"}"
```
退出码：`0` 已入队；`1` 连不上（岛未运行 / 本地推送关闭 / 端口被占）；`2` 参数错（非法 URL、title/body 都空、`--json` 与其它字段混用、`--notify-app` 值以 `--` 开头等）。
> 注意：`mland.exe` 是 GUI 子系统程序，在 PowerShell 交互提示符下 `& mland.exe --notify ...` 可能不等待/不回显；脚本里要退出码请用 `Start-Process -Wait -PassThru`，或直接用上面的 `Invoke-RestMethod`。`--json` 只能单独用，不能与 `--notify-app/--notify-url/--notify-silent` 混用。任意能发 HTTP 的工具（Python/Node/Go…）同理。

### 10.3 设置窗「通知 → 本地推送」

| 行 | 作用 |
|---|---|
| 启用本地推送 | 开/关；关 = 释放回环端口（外部连接被拒），开 = 重新绑定；热生效并写盘 |
| 推送地址 | 只读，显示实际绑定地址（默认 `127.0.0.1:47891`） |
| 发送测试通知 | 单击动作：向本机推送服务发一条测试消息（与外部脚本完全同一链路）；失败弹提示并写日志 |

`settings.json` 新增 `pushEnabled`（默认 `true`）：旧配置缺键 = 默认开；**导入 v0.12.x 及更早导出的设置（无该键）时保留当前开关**，不会静默重新打开端口。
**已知限制**：推送不持久化（重启清空）；仅 IPv4 回环（`localhost` 若优先解析 `::1` 请直接写 `127.0.0.1`）；不支持 chunked 上传与 `Expect: 100-continue`（curl 大 body 可加 `-H 'Expect:'`）；不支持图片/附件/多个按钮（仅 `url` 点击跳转）。

---

## 11. 胶囊媒体态：专辑封面 + 音频频谱（v0.14.1）

**看到什么**：媒体正在播放时，收起胶囊切换为**媒体态**——**左侧专辑封面**（圆角方形），**右侧 5 根圆头频谱竖线**（随真实音频跳动，约 30fps；低→高对应左→右 5 个频段）；**时钟与电量不再显示**（被封面/频谱替换，类似 iOS 灵动岛的媒体形态）。

- 封面来自 SMTC 缩略图（与展开态媒体卡片同一套管线；换歌自动更新）；暂无封面/取不到时显示占位封面（圆角底 + 音符）。
- **封面正确性（v0.14.2）**：① 同 app 多会话（如浏览器多个标签/窗口）按 **标题/歌手/专辑** 精确匹配当前播放会话的封面，不再「取第一个同 app 会话」；② 封面缓存键含 `app+标题+歌手+专辑`（同名歌/空专辑不串图）；③ 胶囊**只显示真正的专辑封面**——播放器没提供封面时按 标题/歌手/专辑/时长 从**网易云**匹配专辑封面（`*.music.126.net`，300×300）；都拿不到才显示占位音符（**不会把应用图标当专辑封面**；展开卡片仍保留应用图标兜底）。网易云无版权曲目（如周杰伦）在线匹配会失败 → 胶囊占位、卡片应用图标，不会显示错误封面。
- 频谱只在采集就绪时跳；采集尚未就绪/失败时右侧回退显示电量（左侧仍是封面），不会出现空缺。
- 播放中静音/极轻时保留 5 个小圆点；音频停止后条高 ~0.6s 衰减归零。
- 暂停/停止/无媒体 → 自动回到经典胶囊（**左侧 HH:mm + 右侧电量**）；点击展开 → 显示完整媒体卡片（不画胶囊频谱）。

**何时显示 / 隐藏**：

| 条件 | 行为 |
|---|---|
| SMTC 媒体 `Playing` + 胶囊稳定收起 | **媒体态**：左封面 + 右频谱（替换时钟+电量）；音频驱动条高 |
| 暂停 / 停止 / 无媒体 | 经典胶囊：左时钟 + 右电量（无封面/无条） |
| 展开态 / 展开·收起动画 / 贴边（tuck）/ 拖动中 | 不进入媒体态（展开态是媒体卡片；动画期冻结目标层，收起结束恢复；展开/收起动画零媒体态重绘） |
| 没有媒体会话 | 不启动音频采集（零额外开销）；首次发现媒体会话时才启动环回采集 |

**数据来源（真实音频，不是假动画）**：

- WASAPI **环回采集**（`AUDCLNT_STREAMFLAGS_LOOPBACK`）系统**默认输出端点**的混音 → 2048 点 Hann 窗 FFT（hop 1024，~47 次/秒）→ 5 个对数频段 **50–150 / 150–400 / 400–1100 / 1100–3000 / 3000–9000 Hz** → 全局 AGC（附近最响峰值顶到满格、保留段间差与节拍起伏）+ 绝对噪声门（-60dB）+ 快起慢落平滑。
- 只读采集（不改播放、不需要虚拟声卡）；默认输出设备切换（蓝牙/DAC/耳机）后自动重开；采集失败只把右侧回退为电量，不影响岛/媒体/通知。
- **注意**：环回采的是系统混音——音乐 + 游戏/其他程序声音会一起影响条高；系统静音或音量极低时条会偏低/扁（AGC 会尽量提亮）。

**关闭 / 排查**：

- 临时关闭：启动参数 `--no-spectrum` —— 关闭**整个胶囊媒体态**（不预取封面、不启动采集、不显示封面/频谱；回退经典时钟+电量；A/B 对比与排查用）。
- 诊断日志：`--spectrum-log`（约 4Hz 输出 `spectrum log bars=[…] u8=[…]`）；媒体态切换 → `capsule media show (cover+spectrum; … cover=1 bars=1)` / `capsule media hide reason=…`；条 → `spectrum bars show/hide reason=…`；采集 → `spectrum capture started/stopped`；重绘 → `text cache redraw reason=capsule_media`；封面 → `media card cover decoded …`。
- 本版**没有**在设置窗加开关（设置键/行数不变）；如需「设置 → 音乐与媒体 → 胶囊频谱」开关可后续加。

**性能**：仅媒体播放且胶囊处于媒体态时增加（30fps 渲染 + 采集/FFT；实测单核约 2.5–9.4%，整机 16 线程约 0.3–0.6%）；暂停/无媒体时与 v0.13.0 相同（采集线程仅在发现媒体会话后存在；暂停时仍保留采集待命，实测与空闲基线相当）。


### 11.1 功能区切换界面：高度过渡动画 + 对应方向弹簧（v0.15.0 / v0.15.1）

**看到什么**：展开稳定态点击顶部功能区（消息 / 媒体 / 待办）切换界面时，如果两个界面的**长度（自适应展开高度）不同**，面板不再瞬跳，而是像展开/收起一样用**对应方向的弹簧**平滑变到新高度：

- **变高**（如媒体 261 → 428 CSS）：用**展开弹簧** OPEN_TUNING（0.35 / ζ0.80，**~500ms**）——高度会轻微**过冲**（261→428 实测峰值 430.3 CSS，+2.3）再回弹落定到 428；新页内容按最终布局从顶部向下展开（超出的部分被当前面板裁剪）。
- **变矮**（如消息 428 → 待办 261 CSS）：用**收起弹簧** CLOSE_TUNING（0.28 / ζ0.92，**~420ms**，更阻尼，几乎无过冲）；动画期窗口仍按旧高（stage）兜住，面板自底向上收，内容按目标布局顶部锚定。
- **两页等高**（如媒体 261 ↔ 待办 261）：**不播放动画**，保持直接切换。
- 玻璃圆角 / 带宽 / 强度随高度从旧面板平滑过渡到新面板；动画期间不响应功能区/列表点击（既有 nimating 语义），结束恢复。

**边界**：仅「展开稳定态点击功能区切 tab」触发；启动 --test-tab、自动弹出切 tab、设置热改、内容自然增减、--size 固定尺寸（高度不随 tab 变）仍保持原直接应用；展开/收起动画、tuck、拖动不受影响。

**实现**：src/main.rs — TabResizeAnim { from_h_css, to_h_css, spring, time_scale, target_ms, stage_h_css } + App.resize_anim；start_tab_resize_anim：**变高 OPEN_TUNING（~500ms）/ 变矮 CLOSE_TUNING（~420ms）**，	ime_scale=(sim_settle/target).clamp(0.1,1.0)；	ab_resize_panel_h_css **不夹上界**（只夹下限 0）→ 过冲真实体现为高度越过目标再回弹（变高 261→428：peak_k=1.01391、峰值 430.3 CSS、32 帧 >428；变矮 peak_k=1.00005、minH=261）；spring_peak(tuning) 求峰值，stage_h_css = max(from,to,ceil(from+(to-from)*peak))（变高 431 CSS → **stage 941x647**，容纳过冲；变矮 428 → 941x642），stage_size_dev 用 stage_h_css（动画帧零 SetWindowPos/ResizeBuffers）；progress 恒 1.0（宽度/展开档不变）；pply_layout 高度按 	ab_resize_panel_h_css(from,to,spring.value)；文字层按**目标 tab** 稳定尺寸组装并冻结（	arget_stable_size_dev；整段只重画 1 次 
edraws=1 … reasons=panel_size），quad_params 按当前面板高裁剪；set_expanded_state/设置热改/预览恢复清 
esize_anim；动画结束 	ab resize anim end → 退出 stage、窗口=新 tab 尺寸。


---

### 11.1.1 主界面展开动画：全向（四面）展开 + 圆角裁剪 + 弹簧过冲 + 内容固定不晃动 + 结束不右闪（v0.20.0–v0.20.2）

**看到什么**：悬停/点击收起胶囊展开时，玻璃面板仍**贴屏幕顶部**（`anchor.1` 不动，避免展开到屏幕外），宽度向**左右对称**、高度向**下**生长。**v0.20.1：内部内容固定在最终位置**（目标布局在展开完成时的位置，不随面板中心/弹簧移动 → 标题/封面/歌词/按钮**不晃动**）；只由**当前玻璃圆角窗从中心向四面（上/下/左/右）打开**逐步揭示（不再左上/对角露出；v0.20.0 曾用内容居中随面板移动，会有晃动）。弹簧 `OPEN_TUNING`（0.35/ζ0.80，~772ms 墙面时长）仍轻微过冲（宽/高 max +~1.5% 再回弹），内容保持静止。

**圆角不再超出/被裁**：
- 文字层合成（D3D11 全屏 quad，`TEXT_QUAD_HLSL`）按**当前帧玻璃 squircle 轮廓**裁剪文字位图：`g_shape`(面板 x,y,w,h device px) + `g_shape2`(当前圆角 `u.radius` device px, `glass_shape_n` 超椭圆指数, clip 开关)；PS 用与 `shader.hlsl` 相同的 `sdSquircle` 公式与 `smoothstep(1.8,-0.6,d)` alpha mask。封面/右上按钮/卡片在动画中始终被玻璃圆角裁住（旧版仅按矩形裁剪，右上齿轮等会伸出圆角；实测旧 f28 有 71 个亮度>70 像素在轮廓外，新版 60 帧全部 0）。
- stage（动画期临时窗口）预留过冲边距：`stage_margins_css()` = `(peak(OPEN_TUNING)-1) × 实际尺寸差 + 12 CSS pad`（左右各 `(ew-cw)*f/2+12`，底 `(eh-ch)*f+12`；顶不加，贴屏顶）。`stage_size_dev()` 常带边距（含切 tab、tuck、动画前桌面快照/WGC 快照区域）；`apply_layout` 仍 `panel_x=(win_w-w)/2`、`panel_y=0` → 过冲时面板仍在 stage 内，**四角圆角完整**（旧版 stage=展开目标尺寸，过冲帧填满 stage 被窗口裁成直角）；动画结束退出 stage 时面板位置连续，无跳变。
- 静态/收起同样使用当前玻璃圆角裁剪；收起锚定本来就是 Center（不变）。切 tab 高度过渡（§11.1）仍按目标布局顶部锚定（不在此次改动内）。
- **v0.20.1 内容固定**：`main.rs` 在 `animating && expanded && resize_anim.is_none()` 时把目标层以**固定 stage 偏移** `(win_w-target_w)/2` 合成（`draw(target_w,target_h)`，1:1 不缩放）；`TextContent.glass_clip_rect_dip` = 当前面板矩形，`QuadCb.shape` 直接用它作为圆角裁剪窗 → 只移动“揭示窗口”，内容坐标不变。收起 / 切 tab / 静态仍走原路径。E2E：90 帧中标题 bbox 在 78 个完整可见帧恒为 `x=244,y=102..128`（0px 波动）= 稳定帧+偏移；v0.20.0 对照 GIF 标题顶 y 从 85→104（约 19px 漂移）。





**v0.22.0（多插件槽 / 统一排序 / 「…」菜单 / PNG 图标）**：v0.21.0 的三个限制逐项解决，本轮完成第 1 项：
- **多插件槽**：启用且 `slot: true` 的插件自动占槽；**空槽不显示**（0 个插件 → 只有 4 个内置 tab）；增强插件不写 slot / false 不占槽。
- **统一顺序**：4 内置 + 插件全部可排（内置也可排到插件后）；插件中心顶部「功能区顺序」组，**每项一行、右侧并排「上移」「下移」两个胶囊**（v0.26.3 合并；单击立即生效，首项上移/末项下移置灰）；顺序存 `state.json` 的 `tabOrder`；禁用保位、重启用回位、卸载移除、新装末尾。
- **容量/溢出**：间距恒 10 DIP，按可用宽度约 62% 作为槽位区、留白；**627 DIP → 最多 8 槽**（400→4、700→9、800→10）。放不下 → 末尾「…」占 1 槽，点击弹原生菜单列出全部隐藏项（内置+插件），点击切换；当前页被隐藏时「…」高亮。
- **PNG 图标**：`plugin.json` 可写 `"slotIcon": "icon.png"`（≤256KB、PNG、≥2×2、相对路径）；顶部 24 DIP 显示。原始 / 自动主题适配（按图标亮度烘焙对比色圆角底，可能失准，导入时询问、插件中心可切换；`state.iconAdapt`）。
- 示例 `clipboard-stats` v1.2.0 带 PNG 图标；`plugin-api.md` 已更新；`tabOrder`/`iconAdapt` 在 `plugins/state.json`。真实鼠标 E2E、富组件、view 持久化仍待后续两项。

  **v0.26.2（展开岛动画期「出现即可点」；纯命中/hover 时机与切 tab 重定向，不改动画曲线/最终外观/协议/设置）**：
  - **玻璃轮廓决定可见性**：命中点必须先落在**当前帧**玻璃 squircle 内（`glass_mask_dev()` 与渲染同源：progress/resize 弹簧 → 设置圆角倍率 → 半高夹 → tuck 过渡 → `glass_shape_n` capsule 指数；`sdf_dev` 与着色器 sdSquircle 同公式；容差 `0.75 device px` ≈ 40% 可见）。`WM_NCHITTEST` 用同一遮罩：已露出内容返回 `HTCLIENT`，stage 透明区/玻璃外返回 `HTTRANSPARENT`。
  - **目标布局坐标映射**：`screen_pt_to_panel_dip` = 当前玻璃遮罩裁剪 → `content_layer_origin_dev` 映射：稳定态贴面板原点；展开固定揭示 = `((win_w-target_w)/2, 0)`（v0.20.1 目标布局固定在最终位置）；切 tab 高度过渡 = 面板内居中 `div_euclid(2)`（与 `quad_params` Center 锚定一致）。因此 `panel_layout_dip` 在展开/过渡期直接给出与画面同源的目标布局（`text_content_geometry` + `layout_tabs`）→ 顶栏 `screen_pt_on_bar`、列表 `screen_pt_on_list`、媒体卡片 `card_layout_dip`/`hit`、滚轮、hover 全部即时可用。
  - **点击/悬停**：`on_lbutton_down` 顶栏门控改 `render_content_active()`、媒体卡片改 `render_card_active()`；新增 `pt_on_island` 拦截（未出现/stage 外的按下不进入拖拽或收起状态机）；`on_lbutton_up` 对无对应按下的松手直接返回（合成/被拦截的 up 不会误切页/收起）。`TextContent.bar_hover` 展开期不再冻结（悬停高亮/手型随揭示出现；收起动画仍冻结）；`compute_list_hover`/`on_mouse_wheel` 同步放开。
  - **过渡中切页重定向**：`activate_tab_index` 若处于 `resize_anim`，以当前插值高度 `tab_resize_panel_h_css(from,to,spring).round()` 为起点 `start_tab_resize_anim(cur_h, new_h)`（日志 `panel tab resize retarget …`），不再等动画结束瞬跳；展开动画中切到更高/更矮 tab 则动画内自适应新目标高度（`stage_size_dev`/`apply_layout` 逐帧按新目标）。
  
  **v0.26.1（剪贴板统计改到剪贴板页右上角入口；不直接显示在列表/消息区域）**：用户反馈 v0.26.0 的统计内嵌在列表最前不可接受，要求右上角设入口。
  - **默认视图 = 剪贴板历史**（原行为完全恢复：`messagesRows` 上限、删除 ×、点击复制/打开、清空按钮）。
  - **标题行右上角胶囊入口**：关闭时显示增强标题（「剪贴板统计」；多增强「扩展 N」；≤8 字 + 动态宽 64..150 DIP），打开后显示「返回剪贴板」并高亮描边；hover 高亮/手型；空历史时也画标题+入口（`rows=max(1)`，仅空剪贴板时 227→242 DIP）。
  - **点入口 → 扩展视图**：剪贴板 tab 不变；列表只显示增强区（区段头「剪贴板统计 · 扩展」+ components/rows）；历史与清空按钮隐藏；打开时 `activate_enhancements` 刷新统计（旧版兼容 notify 抑制不变）；高度：legacy 3 行=316（不变）、v1.3.0 2 行=260（316→260，带过渡动画）；关闭回 316。
  - **返回**：再点入口（返回剪贴板）/ 再点剪贴板 tab / 切其它 tab → 回历史；增强被禁用/移除 → 自动退回历史并记 `clipboard ext view open=0 (auto: extensions empty)`；停用仍清 `views.json`；重启用恢复入口。
  - **实现**：`ListPage.title_action`/`title_action_label`/`title_action_active`；`ListHover::TitleAction`、`ListHit::TitleAction`（`list_hit` 优先判入口）；`paint_title_action_if`；`clipboard_ext_open` + `clipboard_ext_action` + `set_clipboard_ext_open`；列表/高度/hover/点击/Remove 全部「历史 vs 扩展」二选一（不再混排偏移）；`--test-title-action <ms>`（可重复）与 `--test-list-hit "<ms>:action"` 验收钩子。
  
  **v0.26.0（插件角色判定 +「剪贴板统计」合并进剪贴板页；Plugin API v4）**：用户指出「剪贴板统计」应是剪贴板的扩展而非独立功能，插件判定（增强/独立）需加强。
  - **角色判定（显式 + 校验 + 精确旧版兼容）**：清单 `"enhances": "clipboard"` = **剪贴板增强**（不占 tab；`view` 内嵌剪贴板页最前；不读 `slotIcon`/不进 `tabOrder`/无图标适配）；`"slot": true`（无 enhances）= **独立 tab**；`slot:false` 且无 enhances = 后台/命令插件。`enhances` 与 `slot:true` **互斥** → 清单拒绝（`"enhances" conflicts with "slot": true …`）；`enhances` 只支持 `clipboard`（空/非字符串/其它 target → 拒绝）。仅内置示例 `clipboard-stats` v1.0.0–1.2.0（旧 `slot:true`）精确映射为剪贴板增强；其它 id 不猜测，`slot:true` 一律独立 tab；`clipboard-stats` ≥1.3.0 必须显式 `enhances`。`K_PLUGIN_API` 3→**4**；插件中心已安装行标「剪贴板增强」（独立标「功能区」），功能区顺序只列 4 内置；`--test-tab plugin:clipboard-stats` 不可选（tabs=4）。
  - **剪贴板页合并**：列表最前 = 每个增强的**区段头**（小圆点 + `view.title` + 右侧「扩展」）+ 其 components/rows；其后是剪贴板历史（删除 ×/点击复制/打开不变）。`clipboard_ext` 每帧随 tabs 轮询；增强行数不计入 `messages_rows` 配额；自适应高度 = 增强区行数 + min(历史条数, messages_rows)（上限 520 DIP；可滚动）。打开/再次点击剪贴板页 → `activate_enhancements("clipboard")`（显式增强 + 旧版兼容示例都刷新；旧版兼容示例的 notify 被抑制并记日志，不弹/不入消息页）。点区段内按钮/输入/链接/旧 command 行与 Plugins 页同一路径（`activate_slot_block`）；禁用/移除 → 内嵌区立即消失；重启用恢复。
  
  **v0.25.1（设置窗卡片阴影角对齐；仅 `src/settings_ui.rs` 绘制，无设置项/数据变更）**：用户截图指出「外观」页卡片**内阴影角与面板/卡片形状不一致、没对齐**（像贴在卡片旁的独立深色圆角块）。根因与修复：
  - `card_shadow_layer` 纯函数：6 层外扩（每层 +1.6 DIP、整体 y+2）的圆角改为 **`rad + spread`**（与卡片同心，角心仅整体下移 2 DIP）；旧 `rad + spread*0.5` 使角部光晕沿 45° 外鼓成「耳朵」。
  - **阴影单独一遍 + 裁剪外扩**：旧阴影画在 `row_view` 裁剪内，卡片左/上/视口底阴影被硬裁成直角暗块；现裁剪窗 = `row_view` 四周外扩 `CARD_SHADOW_CLIP_PAD=12 DIP`（= `CONT_PAD`，恰好到右栏容器边界；最大外扩 9.6+2=11.6 DIP 全容纳）；卡片本体/内容仍严格裁剪 `row_view`（滚动不越界）。
  - **卡片本体 squircle**：`fill_rr`/`stroke_rr`（D2D 圆弧）→ `fill_super_rr`/`stroke_hairline`（n=4.6、CARD_R=12 DIP），与容器/面板/阴影同一形状族；顶部高光/文字/行布局/命中/滚动不变；容器阴影同步受益。
  
  **v0.25.0（第 2 项：插件原生页富组件 + view 持久化；Plugin API v3）**：v0.21.0 遗留的「原生页只有文本行、view 不持久化」两项一起解决；用户选定范围为 **按钮 + 输入 + 图表 + view 持久化**（不做 WebView2/内嵌网页，用「链接」组件交给系统默认浏览器）：
  - **富组件**（`view.components`，≤8 个；显示在旧 `rows` 之前，可混排；旧插件/旧 `rows` 完全兼容）：
    - `button`：`label`（胶囊文字，≤24）、可选 `title`(≤40)/`detail`(≤80)（有则左侧说明+右侧胶囊，都无则整行大按钮）、`command`（须已声明，否则禁用只读）、`style: primary|secondary`、`disabled`。
    - `input`：`label`(≤30)、`value`、`placeholder`(≤40)、`maxLength`(1–120，默认 60)、可选 `command`；行右侧显示字段，点击整行 → 宿主**模态文本输入窗**（复用待办输入窗，支持中文/IME、Enter 确定、Esc 取消；`todo_input::open_prompt`）；确认后写回当前值 + 持久化 +（有 command 时）发 `command`。
    - `chart`：`title`(≤30)、`kind: bar|line`、`labels`(≤12，每个 ≤8)、`values`(≤12 个非负有限数)、`unit`(≤8)；宿主用 D2D 原画（同一行高 44 DIP：左标题+单位、右柱状/折线 + 标签 + 基线；深/浅主题跟随文字色；无第三方图表库/WebView）。
    - `link`：`label`(≤24)、可选 `title`/`detail`、`url`（仅 `http://`/`https://`/`mailto:`）；点击 → `rundll32 url.dll,FileProtocolHandler` 外部打开（日志 `plugin link open`）；非法 scheme 在解析时丢弃。
  - **交互**：按钮/输入提交/带 command 的旧行 → 宿主发 `command`，并附 `values`（该插件当前所有输入框 `{id:value}`；旧插件忽略未知字段）；`activate` 也带 `values`，插件可回填后重发 view。命令白名单、文本截断、id 唯一/字符限制（`[A-Za-z0-9_.-]{1,32}`）在宿主侧强制；非法/未知组件跳过并写日志（不崩、不整页拒绝）。
  - **view 持久化**：`%APPDATA%\MLand\plugins\views.json`（与 `state.json` 分开；含 title/rows/components 与输入框当前值）。每次 `view` / 输入确认后写盘；启动、`refresh`、`rescan` 恢复（按当前 manifest 的 commands 再校验）；禁用/卸载清除该插件条目；缺文件/坏 JSON 自动忽略。`views.json` 只保存原生页显示数据，不执行任何 HTML/JS。
  - **实现**：`plugin.rs`（`ViewComponent`/`ChartData`/`sanitize_page`/`page_to_json`/`read_views`/`write_views`/`set_input_value`/`activate_slot`+`values`）；`media_card.rs`（`ListRowKind::Plugin*` + `ListRow.{chip,value,placeholder,disabled,primary_style,chart}`）；`text.rs`（`paint_plugin_chip_row`/`paint_plugin_input_row`/`paint_plugin_chart_row`；行缓存键 `ListCacheKey` 扩为 `RowKey`，含图表/输入值/样式）；`main.rs`（`active_list_len`/`fill_list_rows`/`compute_list_hover`/`activate_list_hit`/`screen_pt_on_list` 统一按「components + rows」块下标；`--test-plugin-input` 验收钩子）；`todo_input.rs::open_prompt`；示例 `plugins-sdk/examples/rich-demo/`（启动不发 view，专用于持久化演示；含 chart/input/button×2/link/旧 rows）。
  - **不支持/边界**：不做 WebView2/嵌入网页/任意 HTML；不提供任意宿主 API；图表只画数据（无交互/缩放/tooltip）；组件只支持这 4 类；每页最多 8 组件 + 12 行，按 44 DIP 行高滚动（滚轮，无可见滚动条）；`views.json` 无跨版本迁移（字段缺失回落默认值，非法项跳过）。
  
  **v0.21.0（插件原生挂载到展开界面左上角第 5 槽）**：展开界面左上角 5 个功能槽，第 5 个（拼图图标，原预留空位）现在是**插件槽**：
- 插件 `plugin.json` 写 `"slot": true` → 占该槽（同一时间 1 个；多个启用 slot 插件按 id 顺序取第一个；停用/移除后下一个接替）。没挂插件时显示拼图占位 +「未挂载插件（设置 → 插件中心）」。
- 点槽 → 岛内**原生插件页**：不给 `view` 就自动显示「状态行 + 每个命令一行（运行）」；给 `view`（`title` + `rows`：`app/title/detail/command/badge`，≤12 行）则用岛原生列表样式显示；带 `command` 的行可点 → 发插件命令；只读行只显示。点开/再次点槽会发 `activate`，插件可刷新 `view`/`status`。
- 示例：`clipboard-stats` v1.1.0 已改为 slot 插件（点槽读剪贴板 → 原生页显示统计 + 「统计剪贴板」可点行）。插件中心已安装行显示「功能区」标记；`plugin-api.md` 升 **API v2**（向后兼容 v1），新增 §5.4 原生功能区挂载。限制：仅 1 个插件槽、原生页为文本列表行、`view` 不持久化（重启后插件需重发）、多 slot 插件暂无选择/排序 UI。

**v0.20.5（微信读不到内容时的提示文案）**：当微信内容不可读（托盘隐藏 / UIA 空树 / 最小化读不到等，走 `generic_message("微信")`）时，消息正文改为 **「你收到了一条消息。」**（标题仍「微信」，30s 去重、点击唤起微信不变）；能读到会话行时仍显示真实联系人/正文。英文文案 `You have a new message.`；QQ/其它应用通用文案不变。

**v0.20.4（微信：自己从其他设备发消息不再误弹）**：微信通道原先把“当前打开/选中会话的预览内容变化”也算新消息（该会话未读数恒 0）；而 5 秒轮询兜底与真实闪动共用入口 → 你在其他设备给自己发消息、PC 微信同步预览（无未读、通常无新消息闪动）时也会被轮询当成新消息弹出。现改为**只有真实任务栏闪动**才放行“选中会话内容变化”，轮询/恢复补读忽略它；未选中会话未读增加/新 @我仍照常通知；快照照常更新（之后真实闪动的新消息仍识别）。日志 `wechat channel: src=flash|poll`。单测 819/0/25。限制：别人发到当前打开会话但没触发闪动（被系统抑制/丢失）时轮询不再兜底→可能漏这一种；请实机确认手机给自己当前会话发消息不弹、别的会话来消息仍弹。


---

### 11.2 剪贴板与文件（v0.16.0 / 拖出 v0.16.1）

**看到什么**：展开态顶部功能区新增第 4 个图标 **📁「剪贴板」**（文件夹字形；5 个槽位不变）。页面自动记录复制过的内容，也接住拖进岛里的文件：

- **文本**（复制的 `CF_UNICODETEXT`）：`文本 · N 字符` 行——第 1 行小字类型/字数 + 右侧相对时间，第 2 行首行预览，第 3 行第二行预览（多行时）。
- **文件**（资源管理器里复制的文件/文件夹 `CF_HDROP`）：`文件 · N 项` 行——首个文件名 + 所在目录。
- **拖入**（把文件拖到岛上）：`拖入 · N 项` 行；自动切到「剪贴板」页；岛折叠时会自动展开（真实展开弹簧）+ Toast「已暂存文件」。
- **点击行**：文本行 → 写回系统剪贴板 + Toast「已复制到剪贴板」；`文件` 行 → 用 `CF_HDROP` 把文件列表写回剪贴板 + Toast「已复制文件到剪贴板」；`拖入` 行 → 用默认程序打开文件。
- **拖出去（v0.16.1）**：按住 `文件` / `拖入` 行往岛外拖，拖到资源管理器、桌面或其它支持文件拖放的 App → **复制文件**（`DROPEFFECT_COPY`，不移动、不删源文件）；按住 `文本` 行拖到记事本/终端/输入框 → 粘贴该文本。Esc 或拖到不接受的位置 = 取消；拖完松手**不会**再触发一次行点击/复制/收起岛。实现：OLE `DoDragDrop` + 自定义 `IDataObject`（`CF_HDROP` / `CF_UNICODETEXT`）+ `IDropSource`（`src/dragout.rs`）；行按下后移动超过阈值才进入拖出，未超过仍是普通点击。只允许复制（不提供移动）。
- **×**：删掉这一条历史；**底部「清空剪贴板」**：清空历史（**不会动系统剪贴板**）→ 空态「暂无剪贴板记录」+ Toast「已清空剪贴板历史」。
- 自适应高度与消息页同一套（按 `messagesRows` 行数；4 行 → 372 CSS；删到 3 行 → 316；清空 → 261）；与其它 tab 互切沿用 v0.15.x 的方向弹簧高度过渡。
- 持久化：`%APPDATA%\MLand\clipboard.json`（回退链同其它配置）；最多 30 条（最旧淘汰）；文本 ≤4000 字符（超出截断加 `…`）；单条 ≤20 个路径；同内容去重置顶；坏 JSON → 空历史不崩。首次启动**不**回溯捕获启动前的剪贴板内容。
- 隐私：本地存储、无网络；日志只记类型/长度/条数，不打印正文或路径；带 `ExcludeClipboardContentFromMonitorProcessing`（非 0）或 `CanIncludeInClipboardHistory`（=0）标记的内容（密码管理器/云剪贴板排除）**跳过不记录**；只记录文本与文件列表，不记录图片/富文本/HTML。
- 边界：**无新增设置开关**（历史默认开启）；真实鼠标从资源管理器拖入需手动验证一次（`DragAcceptFiles` + `WM_DROPFILES` 已实现；HDROP 解析用进程内 HDROP 自动化验证）；**拖出**已用真实鼠标 + WinForms 拖放目标自动化验证（文件→`CF_HDROP`、文本→`CF_UNICODETEXT`，均 `effect=1`）；拖放源进程为 Low 完整性时 Windows 会阻止跨进程 OLE 拖放（安装版位于 `%LOCALAPPDATA%\MLand`，正常完整性；验收用 `%LOCALAPPDATA%\MLandTest` Medium 副本，测完已删除）；跨完整性级别（如管理员资源管理器）系统会阻止；暂存行点击 = 打开，未做「打开所在文件夹」二级操作；极端窄宽（~300px）功能区会隐藏放不下的末尾 tab。

**实现**：`src/clipboard.rs`（数据层+JSON 持久化+7 单测）、`src/dragout.rs`（v0.16.1 OLE 拖出：`IDataObject` 提供 `CF_HDROP`/`CF_UNICODETEXT`、`IEnumFORMATETC`、`IDropSource`、`DoDragDrop`；3 单测）、`src/main.rs`（`clipboard_poll/capture_once`、`clipboard_set_text/set_files`、`open_clip_paths`、`on_drop_hdrop/accept_dropped_files`、`rebuild_clip_view`、`activate_clip_row/remove_clip_row`、`after_clip_list_changed`、`clip_drag_armed`/`start_clip_drag_out`/`clip_drag_skip_click`、`OleInitialize`、`DragAcceptFiles`+`WM_DROPFILES`；`required_expanded_h`/`fill_list_rows`/`compute_list_hover` 等接入 Clipboard）、`src/media_card.rs`（`PanelTab::Clipboard`、`ListRowKind::Clip*`、`ListPage.add_label`、窄栏隐藏末尾 tab）、`src/text.rs`（`paint_clip_row`、Folder 字形接线）、`src/i18n.rs`（13 条 zh/en）。


---

## 12. 常见问题（FAQ）

**Q1：双击时 Windows 弹「已保护你的电脑」（SmartScreen）？**
换一台没装该证书的电脑会照常弹窗。可以点「更多信息 → 仍要运行」，

**Q2：为什么玻璃在浅色桌面上几乎看不见？**
这是「通透」档的正常表现。通透档只折射背景、不加色（`uTint=0`，`src/params.rs:48`），
浅色背景折射出来还是浅色。想看清轮廓就切「深色玻璃」（托盘菜单或 设置 → 材质 → 色调）。

**Q3：截图 / 录屏里没有岛？**
程序对岛窗口启用了系统级捕获排除（`WDA_EXCLUDEFROMCAPTURE`，`src/capture.rs:134-137`），
这是为了让岛不把自己抓进玻璃背景、避免白化反馈。任何普通截图/录屏工具都会拍不到它。
若确实需要截图，用命令行参数 `--no-exclude` 临时启动一次（`src/main.rs:206`）。

**Q4：岛跑到屏幕外/找不到岛了？**
拖到工作区外会被夹回（`src/main.rs:481-491`）；若位置文件记录的位置已不在任何显示器上，
启动时会回落到「顶部正中」（`src/main.rs:1733-1761`、`src/main.rs:1519-1535`）。

**Q5：tuck 之后怎么弄回来？**
把鼠标移到屏幕顶部那一条上就会拉出（`src/main.rs:1045-1049`），点它可展开（`src/main.rs:717-728`）；
拖离顶部松手即可退出 tuck（`src/main.rs:700-706`）。
**v0.23.2 起（粘性贴边）**：从 tuck 拉出/展开后，鼠标离开会先自动收起，再按「贴边等待」自动缩回顶部细线；要彻底退出贴边，把岛拖离顶部松手即可（或不想要贴边就打开「永不贴边」）。

**Q6：改了设置没保存 / 想手动改？**
设置只在变更时写盘；直接编辑 `%APPDATA%\MLand\settings.json` 后重启也生效。
文件损坏（缺字段/解析失败）会**整体回退默认值**并写日志（`src/settings.rs:156-159`、`src/main.rs:1628-1641`），
日志里可搜 `settings invalid` / `settings missing -> defaults` / `settings saved path=`。

**Q7：同时出现两个岛？**
只有进程级单实例锁（`Local\MLand.Island`，`src/main.rs:1575`）。
如果还留着改名前的旧版 `flydark-rs.exe`，它的锁名不同，可能同时出现两个岛——删掉旧 exe 即可。

**Q8：点了设置窗的最小化，去哪找回来？**
**已验证**：再点展开态齿轮、或右键托盘「设置…」——`open()` 会对已存在的窗口执行 `SW_RESTORE`
并置前（`src/settings_ui.rs:2230-2242`，日志 `settings window restore was_minimized=…`）。
**已确认**：设置窗样式为 `WS_EX_APPWINDOW`（`src/settings_ui.rs:2266`，日志 `taskbar_entry=1`），
实测任务栏出现图标、点击可恢复（用户肉眼确认；审计自动取证因锁屏与 Win11 XAML 限制未能完成）。
锁屏下 `TB_BUTTONCOUNT`/任务栏 UIA/`Shell_TrayWnd` 都无法作为证据，解锁后补测

**Q9：设置窗的边角透明区域点不到、会点到后面的窗口？**
这是设计行为：面板轮廓是超椭圆（R=40、n=4.6），轮廓外的像素是透明的，
`WM_NCHITTEST` 返回 `HTTRANSPARENT`，鼠标会穿透到下面的窗口
（`src/settings_ui.rs:1767-1786`）。想移动窗口请拖「MLand 设置」那一行空白处（`src/settings_ui.rs:1819-1838`）。

**Q10：程序崩溃了，怎么查原因？**
v0.7.0 起会自动写 `%APPDATA%\MLand\crash.log`（含时间、pid、版本、线程、panic 位置、消息和调用栈），
同一条也会写进 `mland.log`（搜 `crash panic`）。文件超过 1 MB 会轮转成 `crash.log.1`，只保留最近两份。
把 `crash.log` 发给开发者即可定位。

**Q11：为什么 QQ 消息能显示群名和预览，微信消息有时只显示「有新消息」？**
v0.6.13 起的「独立消息通道」不依赖 Windows 系统通知：
- **QQ**：任务栏闪动触发 + UI Automation 读会话列表。QQ 收到托盘后仍可读（已验证 34 行），所以能显示群名/预览；
  若 QQ 处于**窄版/迷你窗口**，会话行被 QQ 自己的弹层（`q-dialog`）遮挡，程序无法点开具体群聊——请按
  `Ctrl+Alt+E` 切回标准主面板后再点。
- **微信**：窗口可见/正常时能显示联系人与预览；**缩到托盘或最小化时 Qt 不暴露会话列表**（实测 0 行），
  此时只显示「微信 · 有新消息」的通用提示，点击会把微信窗口唤出。
- 两个通道可在 **设置 → 通知** 里分别关闭；与系统通知重复的消息会去重合并。

**Q12：换了显示器 / 改了缩放比例，岛的位置会乱吗？**
v0.7.0 起位置**按显示器分别记忆**（`position.json` v2），旧版单条位置会自动迁移为主屏位置；
拖动跨屏、贴边、DPI 变化后会按新显示器的比例重新换算，岛不会跑到屏幕外。显示器被拔掉时会自动迁回主屏。

**Q13：全屏游戏 / 锁屏后回来，岛的背景发黑或卡住？**
v0.7.0 起有抓屏恢复机制：`ACCESS_LOST`、设备丢失、显示器热插拔、WGC 停摆都会触发重建（保留最后一帧，
不会黑屏），日志搜 `capture recovery` 可看到重开结果。显卡驱动重置（device removed）会触发一次
**受控自我重启**（10 分钟内最多一次），岛会在约 1 秒内重新出现。

---

## 13. 版本信息

**当前发布 v0.26.4（2026-12-22 12:00）**：`Cargo.toml` / VersionInfo / 启动日志 `app version=0.26.4` / 设置与岛上版本号同源（`APP_VERSION`）。
- 安装包 `dist\MLand-Setup-0.26.4.exe`（携带 v0.26.4 + 最终文档 + `plugins-catalog`/`plugins-sdk`）：大小/sha256 见 `dist\SHA256SUMS.txt` 与 `verify\v0264-device-tiles\REPORT.md`；签名 Valid；安装目录含 `plugins-catalog\device-battery.mlplug` v1.1.0（5 文件、无 icon.png）与对应 SDK 示例。
- 回滚：`dist\rollback\mland-0.26.3.exe` / `MLand-Setup-0.26.3.exe`（及更早版本见 `dist\SHA256SUMS.txt`）；v0.24.0 为撤回版（`WITHDRAWN-*`），不要恢复。
- `cargo test --bin mland`：**871 passed / 0 failed / 25 ignored**；`verify\v0264-device-tiles\test_tiles.ps1` **18/0**；旧 `test_lib.ps1` **33/0**；`probe_tiles.py` **28/0**（debug + 安装版；真实点击/空位负例/旧宿主回退/catalog 下载）；`run-regression -Full` 见 REPORT。
- 升级保留：`%APPDATA%\MLand` 的设置/剪贴板/插件目录/`tabOrder`/`views.json` 原样保留；`device-battery` 更新为 v1.1.0（`views.json` 旧 rows 被新 tiles 覆盖；旧宿主仍用 rows）；无设置/schema 变更；**API v4 可选扩展 `view.tiles`**（不升 API 号）。
- **图标（v0.26.4）**：`device-battery` 无 `slotIcon` → 宿主内置单色平面拼图/插件字形（`GlyphId::PluginTile`）；未选中白/灰、选中 accent；插件中心不再显示它的「图标主题适配」行（`state.iconAdapt` 无该 id）。
- **系统事故**：2026-12-22 **11:12:55 BSOD 0xA**（IRQL_NOT_LESS_OR_EQUAL；minidump `C:\Windows\Minidump\122226-22812-01.dmp`）；WHEA corrected 累计 **14 次**（11:33:12 / 11:35:17 / 11:53:14×2 / 11:53:16 / 11:53:18 新增 Internal parity error / APIC 0、9；此前 10:04–10:07 3 次；无新蓝屏）；构建期 rustc 0xC0000005 / pwsh 0xc0000409 偶发（与 WHEA 时间接近），已重试完成；**建议检查 CPU/内存/供电/BIOS/散热**。
- **上一版 v0.26.3（2026-12-22 07:54）**：`Cargo.toml` / VersionInfo / 启动日志 `app version=0.26.3` / 设置与岛上版本号同源（`APP_VERSION`）。
- 安装包 `dist\MLand-Setup-0.26.3.exe`（重建以携带 v0.26.3 + 最终文档 + `plugins-catalog\`/`plugins-sdk\`）：大小/sha256 见 `dist\SHA256SUMS.txt` 与 `verify\v0263-tab-order-merge\REPORT.md`；签名 Valid；安装目录含 `plugins-catalog\device-battery.mlplug`（sha `45E8266A…FFDD`）与 SDK 示例。
- 回滚：`dist\rollback\mland-0.26.2.exe` / `MLand-Setup-0.26.2.exe`，及更早版本见 `dist\SHA256SUMS.txt`；v0.24.0 为撤回版（`WITHDRAWN-*`），不要恢复。
- 构建 0 warning；`cargo test` **868 passed / 0 failed / 25 ignored**；`verify\v0263-tab-order-merge\probe_merge.py` **23/0**（debug + 安装版；真实点击、置灰负例、媒体下移/上移、外设电量插件上移/下移）；`run-regression -Full` **14/0/0/2**（详见 REPORT）。
- `%APPDATA%\MLand` 的设置/剪贴板/插件目录（device-battery、clipboard-stats）/`tabOrder`/`views.json` 在升级后原样保留；无协议/设置/schema 变更。
- 历史 `verify\v0263-device-battery\` 与 `verify\v0262-early-click\` 证据保留；当前验证入口 `verify\v0263-tab-order-merge\REPORT.md`。

> 以下 0.19.0 段落为历史版本信息快照（保留作对照；当前以上方 v0.26.4 为准）。

- 设置 → 系统 → 版本：**0.19.0**（`src/settings_content.rs`、唯一来源 `text::APP_VERSION` = `env!("CARGO_PKG_VERSION")`）
- 岛上展开态右上角：**`v0.19.0`**，与设置页同一来源：唯一来源是 `text::APP_VERSION`
  （`src/text.rs:40`，取 `env!("CARGO_PKG_VERSION")`），岛显示带 `v` 前缀的 `APP_VERSION_TAG`（`src/text.rs:43`、`:334-338`）；
  设置页引用同一常量（`src/settings_content.rs:34`，守护单测 `:373-379`）
- 启动日志：`app version=0.19.0 source=CARGO_PKG_VERSION`；
  首次展开日志 `island expanded version_tag=v0.19.0 version=0.19.0 source=CARGO_PKG_VERSION`
- exe 版本信息：`ProductName=MLand`、`FileDescription=MLand 灵动岛`、`OriginalFilename=mland.exe`、`FileVersion=0.19.0`
  （`Cargo.toml:2-3`；构建时写入，实测 `(Get-Item mland.exe).VersionInfo`）
  - 回滚二进制 `dist\rollback\mland-0.16.1.exe`（上一版 0.17.0 亦保留为 `dist\rollback\mland-0.17.0.exe`）：sha256/大小见 `dist\SHA256SUMS.txt`
- 构建 0 warning / `cargo test` 812 passed（25 ignored；`cargo test --release` 812 passed）；发布后回归 14/0/0/2
- 玻璃资产自 v0.6.0 冻结以来未变：`glass.rs` `EE91BC30…A582`、`shader.hlsl` `60632D17…6466`、`params.rs` `9CFF2F7F…5A23`
- 发布流程见 `docs/RELEASE-PLAN.md`（新 SOP：不跑玻璃像素门禁，只做资产哈希校验）

---

## 14. 安装 / 升级 / 卸载 / 回滚（v0.17.0）

| 操作 | 做法 | 说明 |
|---|---|---|
| 安装 | 双击 `MLand-Setup-0.19.0.exe`；或 `MLand-Setup-0.19.0.exe /S [/D=<目录>]` | 当前用户安装（`RequestExecutionLevel user`，无需管理员），默认 `%LOCALAPPDATA%\MLand`；开始菜单快捷方式 + 卸载入口始终创建；桌面快捷方式默认开；开机自启默认关 |
| 升级 | 运行新安装包（可 `/S` 静默覆盖） | 安装器发现目标目录已有 `mland.exe` 会先结束运行中的 `mland.exe` 再替换；保留 `%APPDATA%\MLand` 数据 |
| 卸载 | 设置 → 应用 → MLand → 卸载；开始菜单「卸载 MLand」；或 `Uninstall.exe /S` | 删除安装目录、开始菜单 `MLand` 目录、桌面 `MLand.lnk`、HKCU 卸载入口；默认目录卸载会先 `--disable-autostart` 并结束 MLand；**默认保留 `%APPDATA%\MLand`**（设置/剪贴板历史/位置/歌词缓存）；彻底清除请手动删该目录 |
| 开机自启 | 安装向导「附加任务」勾选；或设置 → 系统 → 开机自启 | 两者都写同一份 `settings.autostart` + `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\MLand`；安装器勾选时执行 `mland.exe --enable-autostart`；卸载/关闭执行 `--disable-autostart` |
| 回滚 | 退出 MLand → 卸载/结束进程 → 运行旧版安装包，或把 `dist\rollback\mland-0.17.0.exe` / `mland-0.16.1.exe` 复制为 `%LOCALAPPDATA%\MLand\mland.exe` 并重建快捷方式 → 启动 | 数据格式兼容（v0.17.0/v0.18.0 不改数据 schema；v0.18.0 新增 plugins 目录不影响旧版）；回滚后启动日志应为 `app version=0.17.0` / `0.16.1` |
| CLI 自启辅助 | `mland.exe --enable-autostart` / `--disable-autostart` | 改 `settings.autostart` + 写/删 HKCU Run 后立即退出（不建窗、不参与单实例）；安装器/卸载器内部使用 |


---

## 15. 插件中心与插件接口（v0.18.0）

**入口**：展开岛 → 右上角齿轮 → 左栏第 6 项 **插件中心**（拼图图标）。左栏现在共 6 项：外观 / 操作习惯 / 音乐与媒体 / 通知 / 系统 / **插件中心**。

### 15.1 插件中心能做什么

| 区块 | 行 / 操作 | 说明 |
|---|---|---|
| 已安装插件 | 开关（Toggle） | 每个插件一行：`名称 v版本`；描述显示 **运行中 · 已就绪 / 已停用 / 已退出 / 启动失败 / 未运行** + 简介/作者。开=启动，关=停止（`state.json` 持久化，重启保持）。 |
| | 运行：<命令>（动作） | 插件 `plugin.json` 里声明的 `commands`；点一次即发 `{"type":"command","id":…}`（插件停用时置灰）。 |
| | 移除「名称」（动作） | 弹确认 → 停止 + 删除插件目录（含 data）；不可恢复。 |
| 可下载插件 | 下载 <名称> v版本（动作） | 从插件源下载 `.mlplug` → 校验 size/sha256 → 安装 → 启用启动。已装同版本不列出；新版本覆盖升级。 |
| 插件开发 | 导入插件包…（文件框） | 选 `.mlplug` / `.zip`（含 `plugin.json`，在根或唯一一级子目录）→ 安装并启用。 |
| | 从文件夹导入…（文件夹框） | 选自己写好的插件文件夹（含 `plugin.json` 或它的上一层）→ 复制到 `%APPDATA%\MLand\plugins\<id>` 并启用。 |
| | 查看插件接口文档 / 打开插件开发模板 / 导出插件开发模板… | 打开 `plugin-api.md` / `plugins-sdk` 文件夹 / 把 `template` 复制到你选的文件夹。 |
| | 信息行 | 插件目录路径、插件接口版本（当前 **API v4** · stdin/stdout JSON；v1/v2/v3 兼容）、当前插件源摘要。 |
| 管理 | 重新扫描插件 / 打开插件目录 | 手动放进目录的插件：重新扫描会启动新插件、停止已删插件；或直接打开插件目录。 |

操作后行数据会自动刷新（运行状态/可下载列表/已装列表）；一切动作都写日志（`plugin …` / `plugin center action …`）。

### 15.2 自己写插件（30 秒版）

1. 插件中心 →「打开插件目录」→ 打开 `%APPDATA%\MLand\plugins`；或在插件中心「导出插件开发模板…」把 `template` 导到任意文件夹。
2. 复制 `plugins-sdk\template`（或导出的模板）为你的插件文件夹，改 `plugin.json` 的 `id`（小写字母/数字/`._-`，2–40 字符）、`name`、`commands`；改 `plugin.ps1`。
3. 把它放进 `%APPDATA%\MLand\plugins\<id>\`（或「从文件夹导入…」/压成 zip 后「导入插件包…」）。
4. 插件中心「重新扫描插件」→ 打开开关 → 点「运行：<你的命令>」。

**最小示例**（`plugin.ps1`，Windows 自带 PowerShell 5.1；文件请存为 **UTF-8 带 BOM**）：

```powershell
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
function Send-Json($o) { [Console]::Out.WriteLine(($o | ConvertTo-Json -Compress)); [Console]::Out.Flush() }
Send-Json @{ type='notify'; title='你好'; body='来自我的插件'; app='我的插件' }
while (($line = [Console]::In.ReadLine()) -ne $null) {
    $m = $line | ConvertFrom-Json
    if ($m.type -eq 'command' -and $m.id -eq 'ping') { Send-Json @{ type='notify'; title='Pong'; body='命令收到' } }
    elseif ($m.type -eq 'stop') { break }
}
```

`plugin.json`：`{"id":"my-plugin","name":"我的插件","version":"1.0.0","entry":"plugin.ps1","runtime":"powershell","permissions":["notify"],"commands":[{"id":"ping","name":"Ping","desc":"发一条通知"}]}`。

**接口速查**：宿主经 stdin 发 `start` / `command` / `activate` / `tick` / `stop`；v0.25.0 起 `command` / `activate` 附 `values`（当前输入框 `{id:value}`）。插件经 stdout 回 `notify` / `status` / `log` / `view`（每行一个 UTF-8 JSON）。环境变量 `MLAND_PLUGIN_ID` / `MLAND_PLUGIN_DIR` / `MLAND_PLUGIN_DATA` / `MLAND_PUSH_URL` / `MLAND_PLUGIN_API=3`。`notify` 会进「消息」页并跟随自动弹出设置（`silent:true` 只进列表不弹）；`status` 显示在插件行上；`log` 写 `mland.log`。**原生页富组件**（`view.components`：按钮/输入/图表/链接）与 **view 持久化**（`plugins\views.json`）见 `plugin-api.md` §5.5 与 `plugins-sdk\examples\rich-demo`；完整规范（字段限制、runtime、导入包规则、插件源 catalog、调试、安全）见 **`docs/plugin-api.md`**（插件中心「查看插件接口文档」直接打开）。

### 15.3 下载插件 / 自建插件源

- **内置源**：`<安装目录>\plugins-catalog\catalog.json` + 两个示例包 `hello-notify.mlplug`（启动即问候、命令：打个招呼 / 静默通知）、`clipboard-stats.mlplug`（命令：统计剪贴板 → 通知字符/行/词）。安装后在「可下载插件」点「下载」即装即用。
- **自定义源**：`%APPDATA%\MLand\plugins\sources.json`：`{"sources":["https://example.com/mland/catalog.json"]}`（也支持本地路径/数组形式）。自定义源优先（同 id 覆盖内置）；`catalog.json` 字段（`id/name/version/description/author/url/sha256/size`）与下载校验规则见 `plugin-api.md` §8.2；http(s) 下载用系统 `curl.exe`。下载失败（size/sha256 不符、非 zip、清单坏）不会安装，错误弹窗 + 日志。
- **存放位置**：插件在 `%APPDATA%\MLand\plugins\<id>\`；开关状态 `state.json`；插件自己的数据放 `data\`（`MLAND_PLUGIN_DATA`，升级保留、移除删除）。MLand 卸载**默认保留**这些插件目录（与设置一致）；彻底清除需手动删 `%APPDATA%\MLand`。

### 15.4 安全与限制

- **插件以你的用户权限运行**（等同普通脚本/程序，无沙箱/无签名校验）；请只导入/下载你信任的插件。下载包会校验 `sha256`/`size`，`notify` 文本与 URL 有清洗/白名单。
- 脚本改完需关开开关或「重新扫描插件」/重启 MLand（无热重载）；插件异常退出不自动重启（防崩溃循环）。
- `powershell` runtime 用 Windows PowerShell 5.1（`.ps1` 必须 UTF-8 BOM）；`pwsh` 用 PowerShell 7；`exe`/`cmd`/`python` 也可（`python` 需 PATH 有 python.exe）。
  - 插件只能通过该协议发通知/状态/日志/原生页（`view` 的 rows + components）与响应命令（无直接操作岛设置/任意 UI 的宿主 API）；`view` 不渲染 HTML/不执行脚本，链接仅允许 http/https/mailto 并交系统默认浏览器；输入框值/命令/长文本都有上限与清洗。要读剪贴板/网络/文件等请用系统能力（见 `clipboard-stats` / `rich-demo` 示例）。
  - 自定义插件源暂无图形化编辑（改 `sources.json`）；无自动更新（重新下载同 id 覆盖 / 重新导入）。

### 15.5 插件角色：增强 vs 独立（v0.26.0 / API v4）

- **判定**：`plugin.json` 写 `"enhances": "clipboard"` → **剪贴板增强**（不占独立 tab；`view` 合并进剪贴板页最前）；写 `"slot": true`（且无 enhances）→ **独立功能区 tab**（v0.22.0 行为）；两者都无 → 后台/命令插件。`enhances` 与 `slot:true` **互斥**（清单校验拒绝）；`enhances` 目前只支持 `clipboard`；非法/空/非字符串/其它目标 → 清单无效（`plugin invalid: …`）。
- **旧版兼容**：`clipboard-stats` v1.0.0–1.2.0 的旧清单（`slot:true` + `slotIcon`）自动归为剪贴板增强（不占 tab；打开剪贴板页仍发 `activate` 刷新 view；其重复统计 `notify` 被抑制，不弹/不入消息页）；其它插件不做模糊猜测。`clipboard-stats` v1.3.0 起必须显式 `enhances`。
- **显示（v0.26.1 起）**：剪贴板页**默认只显示历史**（`messages_rows` 上限不变）；标题行**右上角入口**（「剪贴板统计」/打开后「返回剪贴板」）→ 点开显示增强区（区段头 `view.title` +「扩展」+ components/rows），隐藏历史与清空按钮，并发 `activate` 刷新；再点入口/再点剪贴板 tab/切其它 tab 回历史；增强禁用/移除自动回历史。打开后高度按增强行数（legacy 3 行=316、v1.3.0 2 行=260；≤520 DIP，超出滚轮滚动）；点统计行/按钮/输入/链接与插件页同逻辑；输入值仍持久化 `views.json`。
- **刷新**：切到或再次点击剪贴板页 → 宿主动态给增强插件发 `activate`（`plugin enhancement activated id=… target=clipboard`）；插件回新 `view`/`status`。不会再有独立「剪贴板统计」tab/图标；插件中心仍显示该插件（标「剪贴板增强」），可开关/运行命令/移除；禁用/移除 → 内嵌区立即消失。
- **示例**：`clipboard-stats` v1.3.0（1 行统计 + 点行刷新；不再 notify；旧版 v1.2.0 由兼容映射）；`rich-demo`（slot:true）仍为独立 tab。完整规范见 `docs/plugin-api.md` §5.6。

## 16. 应用内更新（v0.27.0）

MLand v0.27.0 起可以在应用内直接安装新版本，不再需要手动去 GitHub 下载：

1. 启动后应用会在后台静默检查一次最新稳定版本；不会自动下载或自动安装。
2. 打开 **设置 → 系统 → 关于**：
   - **更新状态** 显示当前进度或结果（如“发现新版本 v0.27.1，点击「检查更新」安装”“已是最新版本”）。
   - 点击 **检查更新**：应用会读取并验证签名清单，发现新版本后下载 exe、校验大小与 SHA-256，并弹出确认框。
3. 确认“立即重启并完成更新”后，应用会通过独立更新助手替换当前 mland.exe 并自动启动新版本；失败会自动回滚旧版本。
4. 更新只替换主程序，不会删除 %APPDATA% 中的设置、插件、待办与剪贴板数据。

说明与边界：

- 如果更新下载/验签/校验失败，会保留当前版本并在更新状态中给出错误原因，不会替换正在运行的程序。
- 从 v0.26.22 或更早版本升级到 v0.27.0 需要手动下载一次；从 v0.27.0 起才内置更新器。
- 下载使用系统自带 curl.exe（Windows 10 1803+）；需要能访问 GitHub Releases。若网络受限，可隔一段时间重试。
- 便携运行时也可更新，但需要 exe 所在目录可写、且不要有另一个 MLand 实例正在运行。
- 更新签名使用 Ed25519 清单签名 + SHA-256；当前自签名 Authenticode 证书不作为更新信任根。
