# MLand 插件开发包（plugins-sdk）

> **v0.26.7**：`device-battery` v1.3.0 增补 `"slotGlyph": "battery"` —— 顶部功能区复用**之前提供的苹果电池图标**对应的已有内置字形 `GlyphId::Battery`（实心胶囊+正极，非自创线条电池）；宿主新增 manifest `slotGlyph`（优先于 `slotIcon`；旧宿主回退蓝底 PNG）；`cargo test` 875 passed、`probe_icon` 7/0、回归 14/0/0/2。
> 接口规范全文：`../docs/plugin-api.md`（安装目录里同名文件；插件中心「查看插件接口文档」可直接打开）。
> 插件中心：**展开岛 → 右上角齿轮 → 左栏「插件中心」**：导入 / 开关 / 下载 / 命令 / 移除。

## 这里有什么

| 路径 | 说明 |
|---|---|
| `template\` | **插件模板**：复制就能改。`plugin.json` + `plugin.ps1`（带注释：读 stdin 的 start/command/activate/tick/stop，写 stdout 的 notify/status/log/view）。角色：`"slot": true` = 独立功能区 tab；`"enhances": "clipboard"` = 并入剪贴板页的增强插件（互斥）。插件中心「导出插件开发模板…」可把它复制到你选的文件夹。 |
| `examples\hello-notify\` | 示例 1：启动时问好；命令「打个招呼」「静默通知」。演示 `notify`（含 `silent`）与 `status`。 |
  | `examples\clipboard-stats\` | 示例 2（**v1.3.0 剪贴板增强插件**）：`"enhances": "clipboard"` → 不占 tab，`view`（1 行可点统计行）并入剪贴板页最前；剪贴板页右上角入口「剪贴板统计」→ 打开扩展视图（1 行统计）；打开/再点剪贴板页/入口 → `activate` → 读剪贴板 → 刷新统计；点统计行/命令 `stats` 重新统计；不再 notify。旧 v1.3.0（slot:true）由宿主兼容映射。 |
  | `examples\device-battery\` | 示例 4（**v1.3.0 外设电量 · 已发布**）：独立 slot（**恢复之前绘制的电池图标 `slotIcon:icon.png`**；2 列圆角设备卡片只显示连接方式+电量 badge+设备名，**去掉 detail 小字**；`view.tiles` + `MLAND_PLUGIN_CAPS=tiles`；`intervalSecs:30` + `activate` 强制刷新；旧宿主回退 rows）。**repo catalog 包仍 v1.1.0，待正式发行统一重打包（安装目录 catalog 已随运行版同步 v1.3.0）**（安装目录 catalog 已随运行版同步 v1.3.0）+ `notify` + 60s `tick`；只读查看已连接外设电量——Logitech 2.4G LIGHTSPEED / Unifying / Bolt 接收器与 USB 直连 G 系列（内嵌 `HidBattery.cs` HID++ 2.0）、蓝牙 BLE 标准电量 `GATT 0x180F/0x2A19`（`battery-lib.ps1` WinRT）；经典蓝牙/手机列出「未知」；低电量 ≤20% 通知一次；设备行/刷新行可点刷新。**不支持**其它品牌 2.4G 私有协议。详见目录内 `README.md`。 |
    | `examples\rich-demo\` | 示例 3（**v0.25.0 / API v3 富组件 + view 持久化**）：`view.components` = **图表 / 输入框 / 按钮×2 / 链接** + 旧式 `rows` 行；启动不发 view（演示重启/重扫后恢复缓存与输入值）；`activate`/`command` 带 `values`；输入确认 → `command apply` 回显。复制到插件目录或「从文件夹导入」即可（不在内置 catalog）。 |
| `../plugins-catalog\` | 内置插件源：`catalog.json` + `hello-notify.mlplug` / `clipboard-stats.mlplug` / `device-battery.mlplug`（插件中心「可下载插件」即来自这里）。 |

## 5 分钟写一个插件（PowerShell）

1. **复制** `template\` → 改名为你的插件 id（如 `my-clock`），放到 `%APPDATA%\MLand\plugins\my-clock\`；或在插件中心「从文件夹导入…」选它。
2. **改** `plugin.json`：`id`（小写字母/数字/`._-`，2–40 字符）、`name`、`description`、`commands`（命令 id + 名称）。`entry` 默认 `plugin.ps1`，`runtime` `powershell`（Windows 自带）；也支持 `pwsh` / `exe` / `cmd` / `python`。
3. **改** `plugin.ps1`：在 `$msg.type -eq 'command' -and $msg.id -eq 'ping'` 分支里写你的逻辑；用 `Send-Json @{ type='notify'; title='…'; body='…'; app='…' }` 发通知（`plugin.json` 的 `permissions` 要含 `"notify"`）。
4. **回插件中心** → 「重新扫描插件」（或重启 MLand）→ 打开插件开关 → 点「运行：Ping」。
5. **看日志**：`%LOCALAPPDATA%\MLand\mland.log` 搜 `plugin`。

直接试内置示例：

- 插件中心 →「可下载插件」→ **下载 hello-notify** → 会立即启动并弹出「Hello 插件已启动」；再点「运行：打个招呼」。  
- **下载 clipboard-stats** → 复制一段文字 → 点「运行：统计剪贴板」→ 弹出「剪贴板统计」通知。  
- 关掉开关 → 进程停止（状态「已停用」）；再打开 → 重新启动（hello 会再问候一次）。

## 原生功能区挂载（v0.22.0 / API v2；v0.25.0 / API v3 富组件 + 持久化；v0.26.0 / API v4 增强 vs 独立）

展开界面左上角功能区 = **4 个内置（消息/媒体/待办/剪贴板）+ 所有启用且 `"slot": true` 的插件**；**空槽不显示**（0 个 slot 插件时只有 4 内置）；增强插件（只做通知/后台）不要写 slot。

1. `plugin.json` 写 `"slot": true`；可选 `"slotIcon": "icon.png"`（PNG ≤256KB、≥2×2、相对路径）→ 顶部 24 DIP 图标（不写则拼图图标）。
2. 回到插件中心 → 重新扫描/重启：插件自动上栏；**「功能区顺序」**组可对 4 内置 + 全部插件上移/下移（v0.26.3 起每项一行、右侧并排「上移」「下移」两个胶囊，单击立即生效；内置也可排到插件后）；顺序存 `plugins\state.json` 的 `tabOrder`。禁用保留位置、重启用回位；卸载移除；新装末尾。
3. 容量：间距 10 DIP、槽位区约可用宽度 62%；**627 DIP 最多 8 槽**（400→4、700→9、800→10）；放不下 → 末尾「…」占 1 槽，点击弹菜单列出全部隐藏项切换。
4. 两种页面：**自动页**（不发 view）= 状态行 + 每个 commands 一条「运行」行；**自定义原生页** = 发 `view`（`title` + `components`（≤8：button/input/chart/link）+ `rows`（≤12 行）；components 在前、rows 在后，可混排；带 `command` 的行可点）。点开/再点槽位会发 `activate`（v0.25.0 起带输入值 `values`），可回最新 view。
5. **图标主题适配**：导入带 `slotIcon` 的插件成功后会询问是否自动适配（可能失准）；插件中心已安装行可随时切「自动/原图」；自动=按亮度加对比色圆角底烘焙（`state.iconAdapt`）。
6. limits：view ≤12 行 + ≤8 富组件；rows 的 title 60 / detail 120 / app 20 / badge 8；富组件字段上限见 `../docs/plugin-api.md` §5.5；command 须已声明否则只读/禁用；PS 5.1 发 view 用 `ConvertTo-Json -Compress -Depth 8`，并同时设 `[Console]::InputEncoding` 为 UTF-8（否则中文 `values` 乱码）。
7. **v0.25.0 富组件**：`button`（label/可选 title+detail/style primary|secondary/command/disabled）、`input`（label/value/placeholder/maxLength/可选 command；点击弹宿主输入窗 → 保存值 + 发 command+values）、`chart`（bar|line、labels/values ≤12、unit；D2D 原生绘制）、`link`（http/https/mailto → 系统默认浏览器；不做 WebView2）。**view 持久化**：`%APPDATA%\MLand\plugins\views.json`（含输入值；重启/重扫恢复；禁用/卸载清除）。按 `..\plugin-api.md` §5.5 为准；可跑 `examples\rich-demo\`。

最小示例（自动页）：
```json
{ "id": "my-slot", "name": "我的插件", "entry": "plugin.ps1", "runtime": "powershell", "slot": true,
  "slotIcon": "icon.png",
  "commands": [{ "id": "run", "name": "执行", "desc": "点一下" }] }
```

## 内置示例 4：外设电量（device-battery v1.3.0 · 已发布）

- 插件中心 →「可下载插件」→ **外设电量** → 下载（**待正式发行重打包 v1.3.0；当前 catalog 仍 v1.1.0**）：顶部功能区出现**之前绘制的电池图标**（蓝底白色三格电池 `icon.png`）；点开即显示 **2 列圆角设备卡片**（一行最多 2 台，每台一个 12 DIP 圆角框；卡片只有连接方式 + 电量 badge + 设备名；**无 detail 小字**；低电量在前；每卡可单独点击刷新）。
- **能看到**：Logitech 2.4G LIGHTSPEED / Unifying / Bolt 接收器背后的鼠标/键盘、USB 直连 Logitech G 系列（HID++ 2.0，只读）；蓝牙 BLE 且开放标准电量服务（`GATT 0x180F/0x2A19`）的设备。**看不到**：手机/经典蓝牙（系统无通用电量接口，只列「已连接 · 未知」）与其它品牌 2.4G 私有协议；无线键鼠休眠时不回应，唤醒后 ≤60s 或点设备行/插件 tab 刷新即出现。
- 卡片只有：左上连接方式 `2.4G`/`USB`/`蓝牙`、右上 badge（精确 `42%`、电压估算 `约100%`、未知 `未知`）、设备名；**不再显示 detail 小字**；设备 ≤2 台时第 2 行带「刷新电量」，>2 台时点任意卡/顶部 tab 立即刷新；**刷新策略 v1.3.0**：点开灵动岛该面板（含展开时该 tab 已激活）立即刷新、后台每 30s（`intervalSecs:30`，每个 tick 都扫）；未充电且 ≤20% 通知一次（`config.json` `lowPercent` 可调 5–95，`clear-low` 命令重置）。
- 文件（示例 v1.3.0）：`plugin.json`（v1.3.0、`slotIcon:icon.png`、`intervalSecs:30`）、`plugin.ps1`、`battery-lib.ps1`、`HidBattery.cs`、`icon.png`、`README.md`（**6 文件**）；**catalog 仍 v1.1.0**（20,890 B / 5 文件）；正式发行时重打包 v1.3.0 并更新 catalog。**旧宿主兼容**：没有 `MLAND_PLUGIN_CAPS=tiles` 时自动只发旧 `rows`；`view.tiles` 协议见 `../docs/plugin-api.md` §5.7。

## 插件角色：增强 vs 独立（v0.26.0 / API v4）

`plugin.json` 二选一（**互斥**，同时写会被清单校验拒绝）：

| 写法 | 角色 | 表现 |
|---|---|---|
| `"enhances": "clipboard"` | **剪贴板增强** | 不占功能区 tab；`view` 合并进「剪贴板」页最前（区段头 + 组件/行）；不读 `slotIcon`；不进功能区顺序。打开/再点剪贴板页 → `activate` 刷新。当前仅支持 `clipboard` |
| `"slot": true` | **独立 tab** | 占功能区 tab（可排序/「…」/slotIcon/图标适配）；`activate`/`view`/`rows`/`components` 同 v0.22–v0.25 |
| 两者都不写 | 后台/命令插件 | 只在插件中心；通知/命令照常 |

- `enhances` 只接受字符串 `"clipboard"`；空/非字符串/其它目标/与 `slot:true` 冲突 → 清单无效（`plugin invalid: …`）。
- 旧内置示例 `clipboard-stats` ≤v1.3.0（旧 `slot:true`）自动兼容为剪贴板增强；其它 id 不做模糊判定，`slot:true` 一律独立 tab。`clipboard-stats` v1.3.0 起显式 `enhances`，可下载升级。
- 剪贴板增强的 `view` 行/组件与插件页完全同规则（`button/input/chart/link`、`values`、`views.json` 持久化）；区段头只读。**v0.26.1 起入口式**：剪贴板页默认只显示历史；标题行右上角入口「剪贴板统计」→ 打开扩展视图（隐藏历史与清空按钮；入口变「返回剪贴板」）；再点入口/再点剪贴板 tab/切其它 tab 回历史；打开入口/切到剪贴板页会 activate 刷新；禁用/移除自动退回历史。历史仍受 `messagesRows` 上限；扩展视图按增强行数（≤520 DIP，超出滚动）。

## 分享 / 导入

- **文件夹**：整个插件文件夹压成 zip（`plugin.json` 在 zip 根或唯一一级子目录里），改名 `.mlplug` 或保留 `.zip` → 插件中心「导入插件包…」。
- **自己做插件源**：放一个 `catalog.json` + `.mlplug` 文件到任意本地目录或 HTTP 服务器，把目录 URL 写进 `%APPDATA%\MLand\plugins\sources.json`：`{ "sources": ["https://…/catalog.json"] }`。catalog 字段见 `plugin-api.md` §8.2（请填 `sha256` 与 `size`；下载会校验，失败不安装）。
- 包限制：≤400 文件 / 解压 ≤24 MB；不得含 `..`/绝对路径；`.git`、`data`、`node_modules` 不随文件夹导入复制。

## 接口速查

```
宿主 → 插件（stdin，一行一个 JSON）：
    {"type":"start","api":4,"id":"…","name":"…","version":"…"}
    {"type":"command","id":"<命令id>","values":{"输入id":"当前值"}}
    {"type":"activate","values":{"输入id":"当前值"}}
  {"type":"tick","seq":N,"timeMs":…}          （manifest.intervalSecs > 0 时每 N 秒）
  {"type":"stop"}

插件 → 宿主（stdout，一行一个 JSON，UTF-8）：
  {"type":"notify","title":"必填","body":"可选","app":"可选","url":"可选 https://…","silent":false}
  {"type":"status","text":"显示在插件行状态"}
    {"type":"log","message":"写入 mland.log"}
    {"type":"view","title":"…","components":[{"type":"button","id":"…","label":"…","command":"…"}],"rows":[]}

  环境变量：MLAND_PLUGIN_ID / MLAND_PLUGIN_DIR / MLAND_PLUGIN_DATA / MLAND_PUSH_URL / MLAND_PLUGIN_API=4
```

> **安全提醒**：插件以你的用户权限运行，能力等同于普通脚本/程序；请只安装你信任的插件。MLand 只校验下载包的大小与 `sha256`、清单格式；不做沙箱。
>
> 也支持用别的语言写：入口是 `.exe`（runtime `exe`）或 `.cmd` / `.bat`（runtime `cmd`）或 `.py`（runtime `python`，需要系统 PATH 里有 `python.exe`）；只要按上面读写 UTF-8 JSON 行即可。
