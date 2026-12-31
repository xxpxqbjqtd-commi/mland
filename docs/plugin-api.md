# MLand 插件接口（Plugin API v4）

> 适用于 MLand **0.26.22+**（**Plugin API v4**；v1/v2/v3 插件继续可用；`view.rows` 协议兼容）。插件中心：展开岛 → 右上角齿轮 → 左栏 **插件中心**。

## 1. 一分钟上手

1. 打开 **设置 → 插件中心 → 打开插件目录**（`%APPDATA%\MLand\plugins`）。
2. 在 `plugins-sdk\template` 里复制一份，改个名字放进 `%APPDATA%\MLand\plugins\<你的id>\`（或直接用 `template` 的文件夹导入 / 把文件夹压成 zip 后「导入插件包…」）。
3. 打开 `plugin.json` 改 `id` / `name` / `commands`，改 `plugin.ps1` 做你想做的事。
4. 回到插件中心 → **重新扫描插件**（或重启 MLand）。插件行开关打开即运行；点插件命令即可触发。
5. 调试：看 `%LOCALAPPDATA%\MLand\mland.log`，搜 `plugin ` / `plugin[<id>]`；插件 `log`/`status` 消息也会写进日志。

> 插件 = 一个文件夹 + 一个 `plugin.json` + 一个入口脚本/程序；**不需要编译、不需要管理员权限**。  
> 你可以用 **PowerShell（Windows 自带 5.1 / PowerShell 7）、任意 exe、.cmd/.bat、Python** 写插件；只要能读 stdin、写 UTF-8 stdout 即可。

## 2. 目录结构

```
%APPDATA%\MLand\plugins\
├─ state.json               enabled/disabled 记录（由插件中心维护，一般不用手改）
├─ sources.json             （可选）自定义插件源列表
├─ <plugin-id>\             ← 你写的插件（一个文件夹）
│  ├─ plugin.json           ← 清单（必需）
│  ├─ plugin.ps1            ← 入口（entry 指定）
│  ├─ ...                   任意辅助文件
│  └─ data\                 （可选）插件自己的数据目录；MLand 会创建并传 MLAND_PLUGIN_DATA
├─ hello-notify\            示例：启动/命令时发通知（内置示例插件安装后）
└─ clipboard-stats\         示例：统计剪贴板字符/行数
```

- 插件 `id` 只能用小写字母/数字/`.`/`_`/`-`（2–40 字符，首字符字母或数字），**同时用作文件夹名**。
- 同 `id` 重新导入 = 覆盖升级（先停旧进程）。
- 插件中心「移除」会**删除整个插件目录**（含 `data\`）；请自行备份。

## 3. `plugin.json` 清单

```json
{
  "id": "com.example.hello",
  "name": "Hello 插件",
  "version": "1.0.0",
  "description": "一个会打招呼的示例插件",
  "author": "你的名字",
  "entry": "plugin.ps1",
  "runtime": "powershell",
  "permissions": ["notify"],
  "commands": [
    { "id": "greet", "name": "打个招呼", "desc": "发送一条问候通知" }
  ],
  "intervalSecs": 0
}
```

| 字段 | 必填 | 说明 |
|---|---|---|
| `id` | ✅ | 2–40 字符 `a-z0-9._-`；插件唯一标识 + 目录名。 |
| `name` | ✅ | 显示名（≤40 字符）；也会作为通知的默认应用名。 |
| `version` | 建议 | 版本号（≤16 字符）；插件中心/下载目录显示。 |
| `description` | 建议 | 一句话说明（≤160 字符）。 |
| `author` | 建议 | 作者（≤40 字符）。 |
| `entry` | ✅ | 相对插件目录的入口文件（不能是绝对路径或含 `..`）。 |
| `runtime` | 可省 | `powershell`（Windows PowerShell 5.1）· `pwsh`（PowerShell 7）· `exe` · `cmd` · `python`。省略时按扩展名推断：`.ps1→powershell`、`.exe→exe`、`.cmd/.bat→cmd`、`.py→python`。 |
| `permissions` | 可省 | 当前只支持 `"notify"`（允许用 `notify` 消息进消息列表/自动弹出）。不写 = 不能发通知（其它 stdout 消息仍可 log/status）。 |
| `commands` | 可省 | 0–12 个命令：`{"id":"命令id(字母数字._-，≤40)","name":"按钮名(≤30)","desc":"说明(≤60)"}`。每个命令在插件中心显示为「运行：命令名」动作行。 |
| `intervalSecs` | 可省 | >0 时宿主每 N 秒发一条 `tick` 事件（1–3600）；0/省略 = 不发。 |
| `slot` | 可省 | **v0.21.0 / v0.22.0**：`true` = 占用展开界面左上角功能区插件槽（默认 `false`）。**所有启用且 slot=true 的插件都会上栏**（按统一顺序，可多个）；0 个时只有 4 个内置 tab、不显示空位。增强插件（只做通知/后台）不要写 slot。 |
| `slotIcon` | 可省 | **v0.22.0**：相对插件目录的 PNG 图标路径（≤160 字节、无 `..`/NUL、`.png`、≤256KB、PNG、宽高均 ≥2）；顶部 24 DIP 居中显示；缺省/文件非法 → 回退拼图图标（不拒插件）。是否自动主题适配由用户在导入/插件中心选择（`state.iconAdapt`，默认原图）；自动适配按图标亮度烘焙对比色圆角底，可能失准。 |
| `slotGlyph` | 可省 | **v0.26.7 已发布**：内置单色字形名，当前仅 `"battery"` → `GlyphId::Battery`（已有苹果电池字形）（已有苹果电池字形：实心胶囊+右侧正极，18.3×8.6 DIP）；用于顶部功能区 tab，**优先于 `slotIcon` PNG**；未知名/非字符串忽略，不拒插件；增强插件不读。与左侧功能图标同套 `FillGeometry`/主题色（未选中 66% 灰白、选中 accent 浅蓝）。 |

限制：每个插件目录必须有 `plugin.json`；同名 `id` 只取一个；单项清单校验失败会在日志打 `plugin invalid: …` 并在插件中心忽略该插件。

## 4. 生命周期

1. MLand 启动（或插件开关打开 / 「重新扫描」）时，对每个**启用**的插件启动一个子进程（`CREATE_NO_WINDOW`，不弹黑框），工作目录 = 插件目录。
2. 启动后宿主马上在 **stdin** 写一行 `start`（见下）。
3. 插件可随时往 **stdout** 写 JSON 行（见 §5）；stderr / 非 JSON 行会以 `plugin[<id>]` 前缀写进 `mland.log`（stderr 有节流）。
4. 插件运行到被停用/移除/MLand 退出；宿主会先发 `stop`，随即结束进程（不保证插件能处理完 `stop`，重要清理请在命令里即时完成）。
5. 插件进程提前退出 → 插件中心状态显示「已退出」；需要重新开启开关或「重新扫描」。**不会**自动无限重启（避免崩溃循环）。

> 一个插件 = 一个长期运行的子进程，可以自己起定时器/线程/网络；`intervalSecs` 只是可选的宿主定时器，不是必须。
>
> **v0.21.0 功能区插件**：声明 `"slot": true` 后，点开顶部拼图槽位 → 宿主发 `activate`；插件可回 `view` 刷新原生页（或什么都不发，自动页显示状态 + 命令）。点原生页里带 `command` 的行 → 宿主发 `command`；点只读行无动作。

## 5. 协议：stdin / stdout 的 JSON 行

每行一个 JSON 对象（UTF-8，`\n` 结尾）；不要在行内换行。PowerShell 5.1 请在脚本开头设置（读 stdin 要设 `InputEncoding`，否则中文 `values`/命令会按系统代码页乱码）：

```powershell
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
[Console]::InputEncoding = New-Object System.Text.UTF8Encoding($false)
```

### 5.1 宿主 → 插件（stdin）

| `type` | 示例 | 何时 |
|---|---|---|
| `start` | `{"type":"start","api":4,"id":"com.example.hello","name":"Hello 插件","version":"1.0.0"}` | 进程启动后立即；插件可回 `notify`/`status` |
| `command` | `{"type":"command","id":"greet","values":{}}` | 用户在插件中心点命令行、点原生页按钮/旧式 command 行、或输入框确认（有 `command` 时）。**v0.25.0**：`values` = 当前所有输入框 `{输入id: 当前值}`（旧插件可忽略） |
| `activate` | `{"type":"activate","values":{}}` | **v0.21.0**：用户点开/再次点击功能区插件槽（可回 `view` 刷新；自动页下可只更新 `status`）。**v0.25.0**：同样带 `values`，重启后可回填上次输入 |
| `tick` | `{"type":"tick","seq":3,"timeMs":1797447764721}` | `intervalSecs>0` 时每 N 秒 |
| `stop` | `{"type":"stop"}` | 停用/移除/退出前（随后进程被结束） |

**插件必须持续读 stdin**（直到 EOF/`stop`）；不读的话命令/停止只会堆积在管道里。

### 5.2 插件 → 宿主（stdout）

| `type` | 字段 | 效果 |
|---|---|---|
| `notify` | `title`（必填，≤80 字符）· `body`（≤400）· `app`（可选，默认插件名）· `url`（可选，http/https；点击消息打开）· `silent`（可选 true=不自动弹出，只进消息列表） | 需要 `permissions` 含 `"notify"`。等效一条「本地推送」：进「消息」页，非 silent 走自动弹出/停留逻辑；`aumid` 与推送相同，点击按 URL 打开。 |
| `status` | `text`（≤60） | 插件中心对应插件行的状态附加文字（如「已就绪」）；同时写日志。 |
| `log` | `message`（≤240） | 写 `mland.log`：`plugin[<id>] ...`。 |
| `view` | **v0.21.0**：`title`（≤40）· `rows`（≤12）：`[{app(≤20), title(≤60,必填), detail(≤120), command(可省,须是 manifest 已声明命令 id), badge(≤8)}]`<br>**v0.25.0**：`components`（≤8）：`button` / `input` / `chart` / `link`，详见 **§5.5** | 覆盖功能区原生页内容（标题 + 富组件 + 旧式行）。`components` 显示在 `rows` 之前；`command` 行/按钮/输入提交可点（宿主发 `command`，附 `values`）；只读行只显示；未声明命令会被忽略并写日志。**v0.25.0 起 view 持久化**（`plugins/views.json`）；标题空回落插件名。 |

示例（插件输出）：

```json
{"type":"notify","title":"Hello from plugin","body":"这是一条来自外部插件的通知","app":"Hello 插件","url":"https://example.com","silent":false}
{"type":"status","text":"已就绪"}
{"type":"log","message":"started, pid unknown"}
```

示例（`view` 原生页）：
```json
{"type":"view","title":"剪贴板统计","rows":[
  {"app":"最近统计","title":"字符 23 · 行 2 · 词 4","detail":"19:00 读取 · 点行可重新统计"},
  {"app":"命令","title":"统计剪贴板","detail":"读取当前剪贴板文本并刷新本页","command":"stats","badge":"运行"}
]}
```
**v0.26.4+：`view.tiles`（可选，2 列圆角设备卡片）**：`tiles` 与 `rows` 同为数组（≤8 张），每项 `{app(≤20), title(≤60,必填), detail(≤120，可省/不渲染), command(须为 manifest 已声明 id), badge(≤8), kind(可选：mouse/keyboard/headset/phone/other)}`；宿主按 **2 列、一行最多 2 张、12 DIP 圆角框**渲染。**v0.26.6 已发布：每张卡 3 行**——连接方式 + **大号数显**（14pt 粗体）/ **种类图 + 设备名** / **横向电量槽**（5 DIP，按 badge 解析；未知空槽）；`detail` 不显示；卡高 52 DIP。卡片可单独点击，触发它自己的 `command`。旧插件不带 `kind`/带 `detail` 仍兼容（画通用图标、忽略 detail）。`tiles` 显示在 `components`/`rows` 之前；**增强插件（enhances）忽略 tiles**；`tiles` 为空时完全按旧布局；旧宿主忽略未知的 `tiles` 字段。详见 §5.7。

> PowerShell 5.1 发 `view` 时用 `ConvertTo-Json -Compress -Depth 8`（默认 Depth=2 会截断嵌套的 `rows` / `components`）。

未识别的 `type` / 非 JSON 行：当作日志（`plugin[<id>] …`）忽略，不会崩。

### 5.3 环境变量（宿主注入）

| 变量 | 含义 |
|---|---|
| `MLAND_PLUGIN_ID` | 插件 id |
| `MLAND_PLUGIN_DIR` | 插件目录（绝对路径） |
| `MLAND_PLUGIN_DATA` | 插件数据目录（`<插件目录>\data`，已创建） |
| `MLAND_PUSH_URL` | 本地推送 HTTP 地址，如 `http://127.0.0.1:47891/push`（可用 `POST` 发 JSON，见 `--notify` 文档；与 `notify` 等价，但需要 `pushEnabled` 开） |
| `MLAND_PLUGIN_API` | 接口版本 `4`（v0.26.0 起；v0.25.0 为 3） |
| `MLAND_PLUGIN_CAPS` | **v0.26.4 新增**：宿主可选能力（逗号分隔）；当前为 `tiles` = 宿主支持 `view.tiles` 两列圆角卡片。**旧宿主不设该变量** → 插件应回退旧 `rows`。示例：`$tilesOk = (($env:MLAND_PLUGIN_CAPS -split ',') -contains 'tiles')` |

> 说明：插件可以直接用系统能力（读文件、网络、剪贴板、调用程序…）。请只安装/运行你信任的插件——它以你的用户权限运行。

## 5.4 原生功能区挂载（v0.21.0 起；v0.22.0 多槽/排序/「…」/PNG 图标）

展开界面左上角功能区：**4 个内置 tab（消息 / 媒体 / 待办 / 剪贴板）+ 所有启用且 `"slot": true` 的插件**。插件不用改主程序即可上栏；**空插件槽不显示**（0 个 slot 插件时只有 4 个内置 tab）。

- **数量与容量（v0.22.0）**：槽间距恒 10 DIP；可用槽区 ≈ 功能区可用宽度的 62%（左右只占约 62%，右侧留白）；容量按面板宽/高/圆角自动计算。实测（radius 40、高约 260 DIP）：**627 DIP → 8 个总槽**、700→9、800→10、400→4。插件数量超过容量时不自动禁用，显示的项 + 末尾「…」占 1 槽；点「…」弹**原生菜单**列出所有被隐藏的 tab（内置 + 插件），点击切换；当前页被隐藏时「…」高亮。变宽/变窄会自动增减可见槽。
- **统一顺序（v0.22.0）**：4 个内置 + 插件共用一条顺序（内置也可排到插件后）。**插件中心顶部「功能区顺序」组**：**每项一行、右侧并排「上移 / 下移」两个胶囊**（v0.26.3 合并；`i/N 名称`，名称最多 8 字；单击立即生效；首项上移、末项下移置灰；点标签/间隙不触发）。顺序存 `%APPDATA%\MLand\plugins\state.json` 的 `tabOrder`（全量 token：`builtin:messages|media|todo|clipboard`、`plugin:<id>`）；缺省 = 4 内置在前 + 启用 slot 插件按实际扫描序（manifest.name 小写）；**禁用保留位置、重新启用回原位；卸载移除；新装 append 末尾**；隐藏（disabled）的 token 保留在 state 中。内置不可移除，只可排序。
- **点开/切页**：点插件槽 → 切到该插件原生页并发送 `{"type":"activate"}`；再次点击已选中插件槽 = 再发一次 `activate`（可用于刷新）。插件被禁用/卸载/当前页失效：剩余插件自动补位（后续前移）；当前插件被移除时优先接替其位置，没有插件则回退到附近内置 tab。
- **页面两种形态**：
  1. **自动页**（插件不发 `view`）：标题 = 插件名；第 1 行 = 状态行（状态 / 最近 `status.text` + 描述；小字 `v版本 · 作者`）；其后每个 `commands` 一行（`命令` / 命令名 / 描述 / `运行`）→ 点行发 `command`。
    3. **增强插件页**（v0.26.0；**v0.26.1 起入口式**）：`enhances: "clipboard"` 的插件不占 tab；剪贴板页默认只显示历史，**标题行右上角入口**（增强标题 / 打开后「返回剪贴板」）→ 点开才显示增强区（区段头 `view.title` +「扩展」，再 components + rows）；再点入口/再点剪贴板 tab 回历史。详见 **§5.6**。
    2. **自定义原生页**（发 `view`）：标题 = `view.title`（空则插件名）；内容 = **v0.25.0 富组件 `components`（在前） + 旧式文本行 `rows`（在后）**。`rows` 每行 `app`(≤20) / `title`(≤60,必填) / `detail`(≤120) / `badge`(≤8) / `command`（须已声明，否则只读），沿用消息/待办/剪贴板同一套原生列表绘制；`components` 见 **§5.5**（按钮/输入框/图表/链接，独立 D2D 绘制，同一 44 DIP 行高滚动）。 **v0.26.4**：可另发 `tiles`（≤8；2 列圆角卡片；渲染在 components/rows 之前，逐卡点击；见 §5.7）。
  - **限制与持久化**：`view` ≤12 行 + ≤8 富组件；`command` 必须等于 manifest.commands 里声明的 id，否则该行/按钮强制只读（按钮禁用）并写日志。**v0.25.0 起 `view` 持久化**到 `%APPDATA%\MLand\plugins\views.json`（含输入框值）：重启、重新扫描、刷新后恢复最后一次 view；禁用/卸载时清除该插件条目；启动时重新按 commands 白名单校验。详见 §5.5。
- **PNG 图标（v0.22.0）**：`"slotIcon": "icon.png"`；只支持 PNG（不支持 SVG/ICO），≤256KB、宽高均 ≥2、中心裁方/圆角（WIC）；显示 24×24 DIP 居中。**两种主题模式**：
  - 原始（默认）：直接显示原图（作者自行保证深浅底可读）；
  - 自动主题适配（`state.iconAdapt` 含该 id）：宿主按图标平均亮度烘焙一层对比色圆角底（亮图标→深色底，暗图标→亮色底）再叠图标，深/浅顶部栏都可见；**可能失准**（尤其多色/渐变图标）。
  - 用户导入/文件夹导入/下载插件成功后，若 `slot && slotIcon` 会弹确认询问是否开启自动适配（提示可能失准）；插件中心已安装行有「图标主题适配：自动/原图」开关可随时切换。
  - 缺省/非法路径/解码失败/超限 → 回退拼图图标并写日志（`plugin icon fallback ...`）。
  - **日志**：`plugin tabs updated mounted='…' tabs=N plugins=M …`、`plugin icon loaded id=… px=WxH adapt=0|1 luma=…`、`plugin icon fallback ...`、`plugin tab move token='…' dir=… ok`、`plugin activate sent id=…`、`plugin slot row click id=… cmd=… idx=…`、`plugin slot button click id=… cmd=… idx=…`、`plugin input open/set/confirm/submit …`、`plugin link open id=…`、`plugin view id=… rows=… components=… custom=1`、`plugin views loaded n=…`、`bar more menu items=… picked=…`。
  - **安全**：PNG 仅按图片解码（魔数/尺寸/大小校验），不执行插件代码；`view` 文本截断、`command` 白名单、不渲染 HTML/CSS/JS；富组件只支持白名单 4 类（见 §5.5）。

**自动页最小清单**：
```json
{
  "id": "my-slot", "name": "我的插件", "version": "1.0.0", "description": "一句话说明",
  "author": "你", "entry": "plugin.ps1", "runtime": "powershell",
  "slot": true,
  "commands": [{ "id": "run", "name": "执行", "desc": "点一下" }]
}
```
脚本只要处理 `command`（以及可选 `activate` / `view`）即可；不发 `view` 就用自动页。完整 `view` 示例见 `examples/clipboard-stats/plugin.ps1`。

## 5.5 原生页富组件 + view 持久化（v0.25.0 / Plugin API v3）

`view.components` 是可选数组（≤8 项），显示在旧 `rows` **之前**；`rows`（≤12）完全兼容、可混排。宿主全部用现有 D2D 直接绘制（无 WebView2/图表库/HTML/CSS/JS），沿用深/浅主题文字色、卡片与圆角风格；行高统一 44 DIP，滚轮滚动（无可见滚动条）。

### 5.5.1 组件字段

| `type` | 字段（上限） | 交互 |
|---|---|---|
| `button` | `id`(必填) · `label` 胶囊文字（≤24；缺省回退 `text`/`title`） · 可选 `title`(≤40) / `detail`(≤80)：有则左侧说明 + 右侧胶囊；两者都无 = 整行大按钮 · `command`（须在 manifest.commands 声明；缺省/未声明 → 自动禁用只读） · `style`: `primary`（实心高对比胶囊）\|`secondary`（默认描边胶囊） · `disabled`: bool | 点击整行 → 宿主发 `command`（带 `values`）；禁用态/hover 不高亮 |
| `input` | `id`(必填) · `label`(≤30，缺省「输入」) · `value`(当前值；按 `maxLength` 截断) · `placeholder`(≤40) · `maxLength`(1–120，默认 60；也接受 `max_length`) · 可选 `command`（未声明则仅保存、不发送） | 点击整行 → 宿主**模态文本输入窗**（标题=插件页标题，提示=`label`，初值=`value`；Enter=确定、Esc=取消；支持中文/IME；值 trim）；确认后保存输入值、写 `views.json`；有合法 `command` 时再发 `command`（含最新 `values`）；`value` 可为空（清空） |
| `chart` | `id`(必填) · `title`(≤30；或 `label`) · `kind`: `bar`（默认）\|`line` · `labels`: 字符串数组 ≤12 个、每个 ≤8 字符 · `values`: 数字数组 ≤12 个（非负有限数；负数/NaN 丢弃，超大夹到 1e9） · `unit`(≤8) | 只读。左侧标题+单位，右侧柱状/折线 + 标签 + 基线；`labels` 比 `values` 短则无标签，长则截断；`values` 为空 → 组件忽略 |
| `link` | `id`(必填) · `label`(≤24；缺省「打开链接」) · 可选 `title`(≤40)/`detail`(≤80) · `url`（必填；仅 `http://` / `https://` / `mailto:`，≤300） | 点击整行 → 系统默认浏览器/邮件打开（`rundll32 url.dll,FileProtocolHandler`，日志 `plugin link open id=… url=…`）；非法 scheme → 解析时丢弃并写日志；**不内嵌页面** |

**通用限制/清洗**：
- `id` 必填，`[A-Za-z0-9_.-]{1,32}`，同一 `view` 内组件 id 不可重复；非法/重复 → 该项跳过并写日志（`plugin[<id>] view component … -> ignored`），不影响整页。
- 未知 `type` → 跳过；文本按上限截断（`chars_take`）；`title` 为空回落插件名。
- **命令白名单**：`button.command` / `input.command` / `rows[].command` 必须在 `plugin.json` 的 `commands[].id` 中；未声明的 button → `disabled=true` 且 `command=null`；未声明的 input → 丢弃 command（仍可保存值）；未声明的 row → 只读（清 badge）。全部写日志，不崩溃。
- 最多 8 个组件（第 9 个起忽略）；行数/字段上限同上。

**示例 `view`（`plugins-sdk/examples/rich-demo/plugin.ps1` 的简化版）**：

```json
{"type":"view","title":"富组件演示","components":[
  {"type":"chart","id":"week","title":"近 7 天","kind":"bar","unit":"次",
   "labels":["一","二","三","四","五","六","日"],"values":[3,5,2,6,4,7,5]},
  {"type":"input","id":"note","label":"备注","value":"","placeholder":"写点什么",
   "maxLength":40,"command":"apply"},
  {"type":"button","id":"refresh","label":"刷新图表（+1）","command":"refresh","style":"primary"},
  {"type":"button","id":"apply","label":"保存备注","title":"应用备注",
   "detail":"把输入内容随 command 交给插件（values.note）","command":"apply","style":"secondary"},
  {"type":"link","id":"docs","label":"打开示例链接","title":"链接组件",
   "detail":"点击用系统默认浏览器打开（代替内嵌网页）","url":"https://example.com/"}
],"rows":[
  {"app":"旧式行","title":"旧式 rows 仍兼容","detail":"与富组件混排；点行发 command=refresh",
   "command":"refresh","badge":"运行"}
]}
```

宿主随后发给插件的消息（点按钮 / 输入确认 / `activate` 都带 `values`；`values` 始终包含**所有** input 的当前值，即使该 input 没有 command）：

```json
{"type":"command","id":"apply","values":{"note":"测试备注"}}
{"type":"activate","values":{"note":"测试备注"}}
```

插件读取（PowerShell；已设 `InputEncoding`/`OutputEncoding` 为 UTF-8）：

```powershell
if ($msg.type -eq 'command' -and $msg.id -eq 'apply') {
    $note = ''
    if ($null -ne $msg.values -and $null -ne $msg.values.note) { $note = [string]$msg.values.note }
    # 处理 $note；再 Send-Json @{ type='view'; components=@( ... value=$note ... ) }
}
```

> 旧插件（只认 `type`/`id`）会忽略 `values`；旧 `view.rows` 行不传 `values` 也能工作。`view` 的 `components` 与 `rows` 可任选其一或混排；只有 `rows` = 旧行为。

### 5.5.2 view 持久化（`plugins/views.json`）

- **写盘**：宿主每次接受合法 `view`（`plugin view …` 日志）和每次输入框确认后，把**已清洗**的页面（`title` + `tiles` + `rows` + `components` + input 当前 `value`；`tiles` 为空时不写该键）写入 `%APPDATA%\MLand\plugins\views.json`（UTF-8 JSON；结构 `{"version":1,"views":{"<plugin id>":{...}}}`）。
- **恢复**：启动 `plugin init`、重新扫描、插件刷新时读取；只恢复**已安装且未禁用**的插件；恢复时再次按当前 manifest `commands` 做白名单/长度/URL 校验（插件升级后旧 command 失效 → 自动只读/禁用）。日志：`plugin views loaded n=…`。
- **清除**：插件禁用 → 移除该 id 的页面并写盘；卸载 → 同样移除；`views.json` 保留其余插件。发送空 `view`（`rows:[]` 且无 components）会保存为空自定义页（不会自动回自动页）。
- **容错**：文件缺失/坏 JSON/未知插件 id/禁用插件 → 忽略对应项，不崩；不会因缓存而启动已禁用插件。
- **重启后的输入值**：宿主恢复 input 的 `value`；用户再点开槽位时 `activate` 会带上恢复的 `values`，插件据此回填并重发 view 即可保留；`command` 同样带最新 `values`。若插件在 `activate` 时无脑重发一个 `value:""` 的 view，则以插件最新 view 为准（宿主不擅自覆盖插件明确给出的值）。

> 兼容性：v0.23.2 及更早没有 `views.json`；升级后第一次启动为空（`plugin views loaded n=0`），旧插件照常回自动页或等插件发 `view`。

## 5.6 插件角色判定：增强 vs 独立（v0.26.0 / API v4）

**角色由清单显式判定**（不再只看 `slot` 一个布尔）：

| 清单写法 | 角色 | 面板表现 |
|---|---|---|
| `"enhances": "clipboard"` | **剪贴板增强**（enhancement） | 不占功能区 tab；`view` 合并进「剪贴板」页最前（区段头「`view.title` · 扩展」+ 插件块）；`slot` 不生效、`slotIcon` 不读取 |
| `"slot": true`（且无 `enhances`） | **独立**（standalone tab） | 占功能区一个 tab（v0.22.0 规则不变：可排序/溢出「…」/slotIcon/图标适配） |
| 无 `enhances`、非 slot | 后台 / 命令插件（独立但不上栏） | 只在插件中心；命令、通知照常 |

**判定与校验（加强）**：
- `enhances` 必须是字符串、且当前仅支持 `"clipboard"`；空值 / 非字符串 / 不支持的 target → **清单无效**（`plugin invalid: ...`，不加载）。
- `enhances` 与 `slot: true` **互斥** → 清单无效（`"enhances" conflicts with "slot": true ...`），杜绝「既想独立又想增强」的歧义；切换角色必须删掉另一个字段。
- 增强插件不读取 `slotIcon`、不出现在 `tabOrder`/「功能区顺序」/图标适配/「…」菜单；`state.json` 里遗留的 `plugin:<id>` token 自动忽略。
- **旧版内置示例兼容（仅精确匹配）**：`clipboard-stats` v1.0.0–1.2.0 的旧清单只有 `"slot": true` → 宿主按已知示例自动归为剪贴板增强（`enhances_legacy`）；不占 tab、不读 `slotIcon`；打开剪贴板页仍发 `activate` 刷新 view，但它在**此场景**发的 `notify` 会被抑制（统计结果已内联显示，避免每次打开剪贴板弹通知）。其它 id 不做名称/描述/命令猜测：`slot:true` 一律独立 tab；`clipboard-stats` ≥1.3.0 必须显式写 `enhances`。
- 插件中心：已安装行标注「**剪贴板增强**」（独立 tab 标「功能区」）；仍可开关 / 运行命令 / 移除；增强插件不出现在「功能区顺序」；禁用/移除 → 内嵌区立即消失（`plugin extensions updated target=clipboard views=0`）。

**打开 / 刷新 / 交互**：
- 每次切到「剪贴板」页、再次点击剪贴板 tab、或**点击右上角入口打开扩展视图**：宿主发给该目标的增强插件 `activate`（显式增强日志 `plugin enhancement activated id=… target=clipboard`；旧版兼容映射同样发送、notify 被抑制），插件可回最新 `view`/`status`。
- `rows`/`components` 字段与限制完全同 §5.2 / §5.5。**v0.26.1 起为入口式**：剪贴板页默认只显示历史；标题行（非紧凑档）右上角胶囊入口：关闭时显示增强标题（`clipboard_ext[0].title`，如「剪贴板统计」；多增强「扩展 N」；≤8 字、宽 64..150 DIP），打开后显示「返回剪贴板」并高亮描边；hover 高亮/手型。点击入口 → **扩展视图**：列表只显示增强区 = 每个增强一个区段头（`view.title`，空则插件名；右侧「扩展」）+ 其 components（在前）+ rows（在后）；剪贴板历史与「清空剪贴板」隐藏；再点入口（返回剪贴板）/ 再点剪贴板 tab / 切其它 tab → 回历史。历史为空但有入口时仍显示标题+入口（布局按至少 1 行，不进入紧凑档）。
- 点击/输入（扩展视图内）：区段头只读；插件块按 §5.5（button/input/link 可点，chart 只读；旧 `rows[].command` 可点）；输入确认仍写 `views.json`、`command`/`activate` 带 `values`；日志 `clipboard ext click id=… target=clipboard idx=…`（idx=扩展视图内含区段头的块下标），随后是 `plugin slot button/row click …`（插件内局部下标）。入口点击日志：`clipboard ext view open=1 rows=…` / `open=0`；真实命中 `list press tab=剪贴板 hit=action`。
- 布局：**历史视图**最多显示 `messages_rows` 条历史记录（原规则不变）；**扩展视图**行数 = 增强区行数（区段头+块；legacy 2 行视图=3 行、v1.3.0 1 行视图=2 行）；自适应高度按当前视图所需行（上限 520 DIP；超出滚轮滚动）；切换有高度过渡。打开入口/切页/回历史时 `list_scroll=0`。
- 不再有独立「剪贴板统计」tab/图标；`--test-tab plugin:clipboard-stats` 不可选（selector not found）；插件中心的「运行：重新统计剪贴板」仍可用。
- 安全/限制不变：增强同样受 command 白名单、文本上限、`views.json` 校验；`notify` 权限照常（旧版兼容示例的重复 notify 被抑制除外）。

**新示例 `clipboard-stats` v1.3.0**（`plugins-sdk/examples/clipboard-stats/`；内置 catalog 包已更新为 v1.3.0，sha256/size 见 `plugins-catalog/catalog.json`）：
- 清单：`{"id":"clipboard-stats","version":"1.3.0","enhances":"clipboard","commands":[{"id":"stats","name":"重新统计剪贴板",...}]}`（无 `slot`/`slotIcon`；目录里的 `icon.png` 不再使用）。
- `activate` 或命令 `stats` → 读剪贴板文本 → 回 `view`（**1 行可点统计行**：`最近统计` / `字符 … · 行 … · 词 …` / `HH:mm:ss 更新 · 点本行重新统计` / badge `刷新`）；**不发 notify**。
- 打开剪贴板页即自动统计；点统计行或插件中心命令重新统计。旧版 v1.2.0（2 行：最近统计 + 命令 统计剪贴板）仍被兼容映射；可在插件中心下载 v1.3.0 升级（覆盖后走显式 `enhances`）。

### 5.7 两列圆角设备卡片：`view.tiles`（v0.26.4 / v0.26.6 已发布视觉增强 / v0.26.12 电量槽颜色状态 / v0.26.13 充电闪电图标；API v4 可选扩展）

> 适用：独立 `slot:true` 插件页；**不升 API 版本**（`MLAND_PLUGIN_API` 仍为 4），通过 `MLAND_PLUGIN_CAPS=tiles` 能力位协商；旧宿主/旧插件完全兼容。

- **何时发**：插件先读 `$env:MLAND_PLUGIN_CAPS` 是否含 `tiles`；含 → 发 `tiles`（+ 操作 `rows`）；不含 → 只发旧 `rows`（单列完整详情）。旧宿主会忽略 `tiles` 字段。
- **字段**：`tiles` ≤ **8** 张（超过忽略）；每项与 `rows` 相同字段与上限：`app`≤20、`title`≤60（必填）、`detail`≤120（**v0.26.5 已发布起不渲染，可省略**）、`command` 必须为 manifest 已声明 id（否则强制只读并清 badge）、`badge`≤8、**`kind`（v0.26.6 已发布，可选）**：`mouse` / `keyboard` / `headset` / `phone` / `other`（别名 `mice/kb/headphones/earphone/audio/mobile/smartphone` 归一；其他/缺省 → 空 → 通用设备方块图标）。**`charging`（v0.26.12 已发布，可选 bool）**：仅 `true` 表示「正在充电」→ 电量槽绿；缺省/`false`/非布尔 → false。宿主解析后仅在 `true` 时写入 `views.json`（false 不写，旧视图字节兼容）。旧宿主忽略该字段；旧插件不发 → 无绿但红/黄/白阈值色仍按 `badge` 生效。`tiles` 为空数组/缺省 → 旧布局。
- **布局（v0.26.6 已发布）**：`ListRowKind::PluginTiles`；一行 **2 列等宽** 圆角框（间距 **8 DIP**、上下各缩 **2 DIP**、圆角 **12 DIP**；标准行 56 → 卡片 **52** 高；行间距 4 DIP）；底色 8% / 描边 14%，hover 底色 16% + 描边 40%。卡片内 **3 行**：① 左上连接方式（9pt、70%）+ 右上**大号电量数显**（14pt bold、95%，直接显示 `badge`）② **15×15 DIP 设备种类图**（`mouse` 圆角鼠标+滚轮+按键线 / `keyboard` 圆角键盘+键点 / `headset` 头梁+耳罩+咪杆 / `phone` 手机轮廓 / 空与 `other` 通用方块）+ 设备名（11.5pt bold 95%，左移 20 DIP）③ **横向电量槽**（5 DIP 圆角；轨道 40% 灰、填充色见下条；按 `badge` 解析 `42%`/`约100%`→42/100，`未知`/非数字→空槽，0% 不填，>0 最小 5 DIP 圆头；**v0.26.9 起槽整体上移 2 屏幕像素（1.5× → 1.333 DIP）**，离盒底更远）。**v0.26.13 起**右端固定预留 **10.5 DIP** 闪电槽位（不充电也预留 → 所有卡片电量槽等宽）；`charging=true` 时在槽右侧画绿色 `#32D74B` 粗体闪电图标（6 点填充多边形、**10×6.5 DIP**、与槽同中心、右缘对齐内容右边、与槽间距 4 DIP），非充电不画。**不画 `detail`**。奇数张时最后一行只占左列（不补空框）。
- **电量槽颜色状态（v0.26.12 已发布）**：填充色由 `tile_bar_tone(charging, pct)` 决定，优先级 **充电绿 > 红 > 黄 > 白**：`charging=true` → 绿 `#32D74B`（充电中，含 `slow`/`almost_full`）；否则 `pct ≤ 5` → 红 `#FF453A`（超低电量）；`pct ≤ 20` → 黄 `#FFD60A`（低电量）；其余 → 白（`c_list_title()`：深底白 95% / 浅底黑 95%，一般）。`full`（已充满）→ `charging=false`（满电 100% → 白）；`discharging`/`unknown`/空/BLE 无 state → false；`未知` 无百分比 → 空槽不填充。仅槽内填充染色（alpha 1.0）；轨道、数显（14pt 粗体）、图标、卡高、其他文字均不染色。`tiles[].app` 始终是连接方式（`2.4G`/`USB`/`蓝牙`），不带充电状态文字（v1.4.0 文字提示已撤回）。**v0.26.13 起** `charging=true` 时同时在电量槽右端旁画绿色闪电（同一 `tile_bar_charging` 画笔 `#32D74B` alpha 1.0；10×6.5 DIP 粗体 6 点填充多边形；纯宿主绘制、不改协议）；`full`/discharging/unknown → `charging=false` → 无闪电（`未知` 电量但 `charging=true` → 槽为空仍画闪电）。
- **点击/悬停**：每张卡按自己的 `command` 触发（`ListHit::Tile(row,col)`；`ListHover::Tile(row,col)` 手型；hover code 6001..=8000）。**间隙、空位、只读卡不命中**；日志 `plugin tile click id=… cmd=… row=… col=… tile=… title='…'`（`row` 为可见行、`col` 0/1、`tile` 为 tiles 下标）；`views.json` 持久化 `tiles`（旧 `rows` 逻辑不变）。
- **高度/滚动**：块顺序 = 卡片行（`ceil(tiles/2)`）→ `components` → `rows`；`required_expanded_h` / `active_list_len` 用总块数（例：2 张卡 + 1 操作行 → 2 行 = 260 DIP；旧 3 行 316 DIP）；仍受 `messages_rows` 上限/滚动。操作 `rows` 的旧索引由宿主减掉卡片行偏移（`idx=0`）。
- **增强插件**：即使 `view` 带 `tiles` 也强制忽略（`compose_slot_view` 清空），避免打乱剪贴板内嵌块下标。
- **限制/安全**：不渲染 HTML/CSS/JS；文本截断/command 白名单/views.json 校验与 rows 相同；只读卡不命中、不 hover 手型（badge 清空）。

## 6. 示例 1：`hello-notify`（打招呼）

`plugin.json`：

```json
{
  "id": "hello-notify",
  "name": "Hello 插件",
  "version": "1.0.0",
  "description": "会打招呼的示例插件：启动与命令时发通知",
  "author": "MLand",
  "entry": "plugin.ps1",
  "runtime": "powershell",
  "permissions": ["notify"],
  "commands": [{ "id": "greet", "name": "打个招呼", "desc": "发送一条来自插件的问候通知" }]
}
```

`plugin.ps1` 核心：

```powershell
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
function Send-Json($obj) {
    [Console]::Out.WriteLine(($obj | ConvertTo-Json -Compress))
    [Console]::Out.Flush()
}
Send-Json @{ type='notify'; title='Hello 插件已启动'; body='来自外部插件的问候：现在我也是岛的一部分了。'; app='Hello 插件' }
while (($line = [Console]::In.ReadLine()) -ne $null) {
    $msg = $line | ConvertFrom-Json
    if ($msg.type -eq 'command' -and $msg.id -eq 'greet') {
        Send-Json @{ type='notify'; title='你好，来自插件！'; body='这条通知由 hello-notify 插件通过 stdout JSON 发出。'; app='Hello 插件' }
    } elseif ($msg.type -eq 'stop') { break }
}
```

完整源码：`plugins-sdk/examples/hello-notify/`（内置示例目录 `plugins-catalog/hello-notify.mlplug`）。

## 7. 示例 2：`clipboard-stats` v1.3.0（剪贴板增强插件：enhances=clipboard；并入剪贴板页）

`plugins-sdk/examples/clipboard-stats/`（v1.3.0；内置 catalog 包 `plugins-catalog/clipboard-stats.mlplug` 已更新；旧 v1.2.0 仍可被兼容映射）：

- 清单：`"enhances": "clipboard"`（不再写 `"slot"` / `"slotIcon"`；按 §5.6 判定为剪贴板增强，**不占独立 tab**）。
- 启动 / `activate`（打开或再次点击剪贴板页）/ 命令 `stats` → 读当前剪贴板文本 → 回 `view`：**1 行可点统计行**（`app=最近统计`，`title=字符 … · 行 … · 词 …`，`detail=HH:mm:ss 更新 · 点本行重新统计`，`command=stats`，`badge=刷新`）；不发送 notify。
- 剪贴板页标题行右上角入口「剪贴板统计」→ 打开扩展视图：区段头「剪贴板统计 · 扩展」+ 1 行统计（关闭时显示历史；入口变「返回剪贴板」）；点统计行/插件中心「运行：重新统计剪贴板」→ 重新统计并刷新 view；打开入口/切到剪贴板页自动 activate 刷新。
- 历史：v1.2.0 及更早的旧清单（`slot:true` + `slotIcon`）被宿主自动归为剪贴板增强（`enhances_legacy`）：不占 tab；仍发 activate，但其 notify 被抑制（统计已内联）；插件中心可下载 v1.3.0 升级。
- 插件中心已安装行：`剪贴板统计 v1.3.0` 描述前缀标「**剪贴板增强**」；「功能区顺序」只列 4 个内置 tab（不再有它）；开关/命令/移除照常。


  ## 7.1 示例 3：`rich-demo`（v0.25.0 原生页富组件 + 持久化）
  
  `plugins-sdk/examples/rich-demo/`（v1.0.0，**不在 catalog 内置下载里**；复制到 `%APPDATA%\MLand\plugins\rich-demo\` 或插件中心「从文件夹导入…」后启用）：
  
  - `plugin.json`：`"slot": true`；commands = `refresh`（刷新图表）/ `apply`（保存备注）；`permissions: ["notify"]`。
  - 启动时**故意不发 view**（只发 `status`）；点开槽位 `activate` 后才发含 **chart（7 柱）/ input（note）/ 主按钮 refresh / 次按钮 apply / link（example.com）/ 旧式 row** 的 view —— 方便验证：重启/重扫后即使插件没重发，宿主也恢复最后一次 view 与输入值。
  - `refresh`：7 个柱值各 +1（mod 9）→ 发新 view；`apply`：从 `$msg.values.note` 取输入 → `status` + 新 view（input.value 回显）+（非空时）notify；`activate`：从 `$msg.values.note` 回填（重启后保留输入）→ 发 view。
  - 关键点：脚本开头必须同时设 `[Console]::OutputEncoding` 与 `[Console]::InputEncoding` 为 UTF-8；发 view 用 `ConvertTo-Json -Compress -Depth 8`（本示例用 `-Depth 8`）。
  
  ## 8. 导入 / 打包 / 下载

### 8.1 三种安装方式

1. **放入目录**：把插件文件夹复制到 `%APPDATA%\MLand\plugins\<id>\`（含 `plugin.json`）→ 插件中心「重新扫描插件」。
2. **导入文件夹**：插件中心「从文件夹导入…」→ 选包含 `plugin.json` 的文件夹（或它的上一层）→ 自动复制到插件目录并启用。
3. **导入插件包**：把插件文件夹压成 `.zip`（或改后缀 `.mlplug`），要求 `plugin.json` 在 zip 根，或唯一一级子目录里 → 插件中心「导入插件包…」。

包限制：≤400 个文件、解压总大小 ≤24 MB；zip 内不得含 `..`/绝对路径（不安全路径会被拒绝）；`.git` / `data` / `node_modules` 在「从文件夹导入」时跳过。
升级：同 `id` 再导入/下载会先停旧进程再覆盖（`data\` **不会**被复制/覆盖，保留插件数据）。

> v0.22.0：导入/文件夹导入/下载**成功后**，若插件声明 `slot: true` 且有 `slotIcon`，会弹出确认询问是否开启「图标主题适配」（提示自动适配可能失准）；选否=保持原图。之后可在插件中心已安装行随时切换。1.2.0 示例见 §7。

### 8.2 插件源与下载

插件中心「可下载插件」来自**插件源目录**（catalog）：

- **内置**：`<安装目录>\plugins-catalog\catalog.json`（相对 `url` 指向同目录 `.mlplug`）——默认有 `hello-notify`、`clipboard-stats`、`device-battery` 三个示例。
- **自定义**：`%APPDATA%\MLand\plugins\sources.json`：

```json
{ "sources": [ "https://example.com/mland/catalog.json", "D:\\my-plugins\\catalog.json" ] }
```

  也支持数组形式 `[ "...", "..." ]`。本地路径与 `http://`/`https://` 都可以；`http(s)` 用系统 `curl.exe` 下载（Win10 1803+ 自带），带 8s 连接/30s 总超时。相对 `url` 按目录解析。

`catalog.json` 格式：

```json
{
  "schema": 1,
  "name": "MLand 官方示例",
  "plugins": [
    {
      "id": "hello-notify",
      "name": "Hello 插件",
      "version": "1.0.0",
      "description": "会打招呼的示例插件",
      "author": "MLand",
      "url": "hello-notify.mlplug",
      "sha256": "…64位小写…",
      "size": 12345
    }
  ]
}
```

下载流程：取目录 → 下载到临时文件 → **校验 `size`（若 >0）与 `sha256`（若提供）** → 按 zip 导入 → 启用并启动。任一校验失败会报错并清理临时文件；不会安装损坏的包。建议所有插件源都填 `sha256`。
同名 `id`：已安装同版本 → 列表不再显示；版本不同 → 显示「下载 … v新版」可覆盖升级；`catalog` 内重复 id 只取第一个源。

### 8.3 内置示例 3：`device-battery`（外设电量，**v1.5.0** 已发布 / 运行版已同步）


- **角色 / 顶部图标**：`"slot": true`、**`"slotGlyph": "battery"`**（v0.26.7 已发布：顶部功能区画**已有的苹果电池字形 `GlyphId::Battery`**——实心胶囊 + 右侧正极，18.3×8.6 DIP，来自用户先前提供的苹果电池图标；未选中 66% 灰白、选中 accent 浅蓝，与左侧功能图标同套字形；旧宿主忽略 slotGlyph 时回退 `slotIcon: "icon.png"` 蓝底白电池 PNG，sha `A4569C31…E81373`）、`permissions: ["notify"]`、**`intervalSecs: 30`**；命令 `refresh` / `clear-low`。
- **v1.5.0（已发布，电量槽颜色状态；撤回 v1.4.0 文字提示）**：`tiles[].app` 恢复纯连接方式（`2.4G`/`USB`/`蓝牙`；删除 `Get-BatteryTileApp`；旧式 rows 的 `app` 仍是连接方式、detail 保留完整状态）。新增可选 `tiles[].charging`（bool，`Get-BatteryTileCharging`：`State ∈ {charging, slow, almost_full}` → true；`full`/`discharging`/`unknown`/空/BLE 无 state → false）。宿主 `tile_bar_tone` 给电量槽填充上色：**绿 `#32D74B`=充电中（charging=true）；红 `#FF453A` ≤5%；黄 `#FFD60A` ≤20%；白=一般**；优先级 **充电绿 > 红 > 黄 > 白**；`full`（满电 100%）→ 白；`未知` 无百分比 → 空槽。仅槽内填充染色（alpha 1.0）；轨道/14pt 数显/图标/卡高/布局不变；不新增行/文字。旧宿主忽略 charging；旧插件不发 charging → 红/黄/白阈值色仍生效。宿主 v0.26.13 起充电中在槽右侧加绿色闪电图标（纯宿主渲染，不改协议/插件；`full` 不显示闪电）。
- **v1.3.1（已发布，性能优化）**：设备种类上下文 `Get-WindowsDeviceKindContextCached` 按设备集合（`Kind|Name|Address`）缓存——tick 复用（WMI ~0.75s → 命中 ~3ms；Build-BatteryView 首次 ~0.65s → tick ~1ms）；设备变化自动重建；`start`/`activate`/`command:refresh` 传 `-RefreshKinds` 强制重建；tick 600s TTL。判定结果/协议不变。
- **视图（v1.5.0，新宿主 `MLAND_PLUGIN_CAPS=tiles`）**：`view.tiles` 每设备一张：`app`=`2.4G`/`USB`/`蓝牙`（纯连接方式，无状态文字），`title`=短名，`badge`=`42%`/`约100%`/`未知`，`command:"refresh"`，**`kind`=`mouse`/`keyboard`/`headset`/`phone`/`other`**，**`charging`=bool（v1.5.0；宿主 `views.json` 仅 true 写出）**；**不发 `detail`**。宿主的 3 行卡片：连接方式 + **大号电量数显（14pt 粗体）** / **设备种类图（15×15 DIP）+ 设备名** / **横向电量槽（5 DIP，按 badge 填充；未知为空槽）**；卡高 52 DIP、间距 8 DIP。`view.rows` 只剩操作/提示行（≤2 台追加「刷新电量」；>2 台仅 tiles，点任意卡刷新；0 台仍提示行 + 刷新行）。
- **设备种类如何从 Windows 读取（v1.3.0）**：
  - `Get-WindowsDeviceKindContext` 读 **WMI `Win32_PnPEntity`**（约 0.7s；失败回退 PnPDevice/CIM）→ 收集 `Mouse`/`Keyboard` 类、`BTHENUM/BTHLE` 条目（按蓝牙地址 + 名称聚合）。
  - **蓝牙设备**：Windows 暴露 **PBAP/PSE 电话簿服务（0000112F/0000112E）→ `phone`**；**A2DP / AVRCP / Hands-Free / Headset / MEDIA → `headset`**；`Mouse`/`Keyboard` 类 → 对应；Windows `DEVPKEY_Bluetooth_ClassOfDevice` 在手机上可能为 0，故以 Windows 服务/类为准。本机 HUAWEI Mate 90 RS 的经典/BLE 两个地址条目（含「电话簿访问 PSE 服务」）→ **phone**。
  - **HID 设备**：Windows PnP 精确同名 `Mouse`/`Keyboard` 类优先；**罗技 HID++ 设备**在 Windows 只显示 USB Receiver/USB 类（无法从 PnP 区分鼠标/键盘），用 **Windows HID 读到的 HID++ 设备名**按型号/关键词判定（G703/G502/MX Master…→mouse；G517/G913/MX Keys…→keyboard；WH-/耳机…→headset；HUAWEI/Mate…→phone）；识别不了 → `other`。
  - 本机真实结果：**G703 LIGHTSPEED→mouse、G517→keyboard、HUAWEI Mate 90 RS→phone**；合成/名称测试 WH-1000XM5→headset。
- **旧宿主回退**：无 `MLAND_PLUGIN_CAPS` → `Build-BatteryView` 不输出 `tiles`，仅旧 `rows`（每设备一行 + 完整详情 + ≤2 台刷新行）；v0.26.3 及更早完全兼容。**旧插件**仍发 `detail`/无 `kind` 时新宿主画通用图标、只按 3 行布局（忽略 detail）。旧的 `rows` 协议字段与渲染不变。
- **刷新策略（v1.2.0 起，v1.3.0 沿用）**：
  - **点开灵动岛该面板立即刷新**：宿主在「展开岛且当前 tab 是插件面板」时发 `activate`（新宿主，日志 `plugin slot opened by expand id=…`）；点/切到该 tab、再次点该 tab 也会 `activate`；插件 `activate` 为 `Invoke-BatteryScan $true 'activate'`（强制重试 BLE）。
  - **后台每 30 秒**：`intervalSecs: 30` → 宿主每 30s 发 `tick`；插件**每个 tick 都 `Invoke-BatteryScan $false 'tick'`**（无 45s/LastScan 跳拍阈值；BLE 成功缓存 2min、失败 5min，HID++ 每 tick 新读）。
  - 点任意卡片 / 「刷新电量」/ 插件中心 `refresh` 仍立即强制刷新（`command:refresh`）。
- **校验/刷新**：`app`/`title`/`badge`/`kind` 在宿主上限内；未充电且 ≤20% 通知一次（`config.json lowPercent` 5–95，`clear-low` 重置）。

## 9. 调试与排错

- **看日志**：`%LOCALAPPDATA%\MLand\mland.log`，搜 `plugin `：
  - `plugin init root=… installed=… running=… disabled=…`
  - `plugin start id=… pid=… runtime=…`
  - `plugin install id=… tag=archive|folder|…`
  - `plugin download ok id=… bytes=… sha256=…`
  - `plugin[<id>] …`（插件 log / stderr / 非 JSON stdout）
    - `plugin notify id=… title=…`、`notices updated new=… (plugin)`
    - v0.26.0：`plugin enhancement activated id=… target=clipboard`、`plugin extensions updated target=clipboard views=… rows=… -> …`、`clipboard ext click id=… target=clipboard idx=…`、`plugin[clipboard-stats] notify suppressed (legacy clipboard enhancement shown inline) …`；清单判定失败：`plugin invalid: "enhances" conflicts with "slot": true …` / `unsupported "enhances" target …`
    - `plugin stop/exit id=…`
    - `plugin view id=… title='…' rows=… components=… custom=1`（每次接受 view；**v0.26.4** tiles 非空时追加 ` tiles=N`；旧前缀保持）、`plugin tile click id=… cmd=… row=… col=… tile=… title='…'`（v0.26.4 卡片点击）、`plugin slot opened by expand id=…`（**v0.26.5 已发布**：展开岛且当前为插件面板 → 发 activate 立即刷新）、`plugin views loaded n=…`（启动/刷新恢复）、`plugin views save failed …`
    - `plugin slot button click id=… cmd=… idx=… label='…'`、`plugin slot row click id=… cmd=… idx=…`、`plugin slot chart read-only …`
    - `plugin input open id=… field=…` → `plugin input set …` → `plugin input confirm …` → `plugin input submit …`（或 `plugin input cancel …`）
    - `plugin link open id=… label='…' url='…'` / `plugin link open failed …`
    - `plugin[<id>] view row/button/input command '…' not declared -> …`、`view component … -> ignored`（非法 id/URL/空图表/未知类型/重复 id）
- **插件没有出现在插件中心**：`plugin.json` 是否在 `<plugins>\<id>\` 根？日志搜 `plugin invalid:`；点「重新扫描插件」。
- **状态「启动失败」**：看日志 `plugin start failed`；常见：`entry` 文件不存在、runtime 名称不支持、`powershell.exe` 被策略拦、入口脚本语法错（stderr 会写进日志）。
- **发通知没反应**：`permissions` 是否含 `"notify"`？stdout 是否每行一个合法 JSON（不要 `Write-Host` 混进 stdout；`Write-Host` 在 PS5 写主机，可能被当普通日志）？看 `plugin[<id>] notify ignored` / `unknown type`。
- **编码**：脚本开头设 UTF-8 输出（见 §5）；文件保存 UTF-8（带不带 BOM 均可）。
  - **插件数据**：`%APPDATA%\MLand\plugins\<id>\data\`（升级保留；移除插件会一并删除）。
  - **原生页重启后没了/值没恢复**：先看日志 `plugin views loaded n=…` 与 `%APPDATA%\MLand\plugins\views.json` 是否有该 id；禁用/卸载会清除缓存（设计如此）。恢复时命令会按当前 manifest 再校验；若插件升级删了旧 command，旧按钮会变禁用。
  - **按钮点不动/显示禁用**：`view` 里的 `command` 必须与 `plugin.json` 的 `commands[].id` 完全一致；看日志 `not declared -> disabled`。链接必须 `http://`/`https://`/`mailto:`，否则被丢弃。
  - **输入框中文变乱码**：PowerShell 5.1 只设 `OutputEncoding` 不够，必须同时设 `[Console]::InputEncoding = New-Object System.Text.UTF8Encoding($false)`（见 §5 开头与 `rich-demo`）；命令/`activate` 的 `values` 是 UTF-8 JSON。
  - **临时停用**：插件中心开关关掉即可（`state.json` 记 `disabled`；重启后仍停用）。

## 10. 安全与边界

- 插件以当前用户权限运行，能力等同于普通脚本/程序；**只安装/运行信任来源的插件**。MLand 不做沙箱/签名校验（只校验下载包 sha256 与清单格式）。
- `notify` 标题/正文经 `sanitize_text` 清洗与限长；`url` 点击沿用本地推送的 `allowed_url` 白名单（http/https 等），不安全的 URL 不会打开。
  - `view` 行文本/富组件文本按上限截断/清洗；`command` 只允许 manifest 已声明命令；组件只支持白名单 4 类（button/input/chart/link）；`chart` 只接收有限数值（夹到 0..1e9）；`link` 只允许 http/https/mailto 并交系统默认浏览器；宿主只做原生 D2D 绘制与事件，不渲染 HTML/CSS/JS、不执行插件提供的任意代码、不内嵌网页。
  - **角色判定**：`enhances` 只接受白名单目标 `clipboard`；与 `slot:true` 冲突的清单直接拒绝；旧版兼容映射只精确匹配内置示例 id+版本（不做模糊名称判定）；增强插件不读 `slotIcon`、不占 tab；`plugin[clipboard-stats] notify suppressed` 仅用于旧版兼容映射的重复统计通知。
  - `views.json` 是宿主缓存（可被用户/插件改写）：每次读取都重新限长/白名单校验（command 需当前 manifest 声明；URL 白名单；组件/行数上限）；未知插件、禁用插件、坏 JSON 一律忽略；输入值确认时按 `maxLength` 截断。
- 插件子进程隐藏控制台窗口；其 stdout 中非协议行只写日志、不执行。
  - 当前 API v4 的能力：通知（消息页/自动弹出/URL）、命令（v0.25.0 起带 `values`）、定时 tick、状态/日志、环境变量、**功能区原生页（slot + view + activate）**、**v0.25.0 富组件（button/input/chart/link）+ view 持久化**、**v0.26.0 插件角色判定（`enhances` 增强 vs 独立 tab；当前增强目标仅 `clipboard`，view 内嵌剪贴板页）**。仍没有任意操作岛设置/文件系统的宿主 API（插件用系统能力自行实现）；原生页不能嵌入网页/任意 UI，链接仅外部浏览器打开。
- 崩溃的插件不会让 MLand 崩溃（独立进程；管道 EOF 只标记「已退出」）。
- 插件是**按用户安装**的：跟随 `%APPDATA%\MLand`；卸载 MLand 默认保留插件与设置（可手动删除 `%APPDATA%\MLand`）。
- 未做自动更新：插件升级 = 重新导入/下载同 id 新版本。
