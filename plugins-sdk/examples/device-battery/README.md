# device-battery · 外设电量

> **v1.5.0（）**：按用户要求**充电状态不再用文字**——`tiles[].charging`（`Get-BatteryTileCharging`：`charging`/`slow`/`almost_full` → true）交给宿主把**电量槽填充画成绿色**；≤5% 红、≤20% 黄、其余白（一般）；`full`（已充满）→ charging=false（满电白色）；`discharging`/`unknown`/BLE 无 state → false。`app` 恢复纯连接方式（2.4G / USB / 蓝牙）；不新增行/图标/文字/布局变化。旧宿主忽略 `charging`（无颜色）；旧插件不发 → 白/阈值色仍按 badge 生效。
> **v1.3.1（）**：Windows 设备类型上下文改为**按设备集合缓存**（`Get-WindowsDeviceKindContextCached`；key = `Kind|Name|Address`）：同一批设备在 30s tick 中复用（实测 WMI 构建 ~0.75s → 命中 ~3ms；`Build-BatteryView` 首次 ~0.65s → tick ~1ms）；设备变化（新增/断开）自动重建；`start`/`activate`/`command:refresh` 传 `-RefreshKinds` 强制重建；tick 每 10 分钟最多重建一次。设备种类判定结果不变。
> **v0.26.7 / v1.3.0 增补（ 00:41）**：顶部功能区图标改为**简约黑白苹果电池图标**——清单新增 `"slotGlyph": "battery"` → 直接复用**之前提供的苹果电池图标对应的已有内置字形 `GlyphId::Battery`**（实心胶囊 + 右侧正极，18.3×8.6 DIP；不是新造的三格线条电池）；未选中灰白 66%、选中浅蓝 accent，与左侧铃铛/音符/清单/文件夹同套单色平面字形/随主题黑白反转；旧蓝底 `icon.png` 仍保留 `slotIcon` 作旧宿主回退（新宿主 `slotGlyph` 优先）。
MLand 独立功能区插件（`"slot": true`、v1.3.0）：在岛上直接查看**已连接外部设备的电量**。

> **v1.3.0（已发布）**：
> - **大号电量数显**：每张卡右上角电量用 **14pt 粗体、95% 高对比**（原 8pt/45%）——「42%」「约100%」「未知」一眼可见；
> - **横向电量槽**：每张卡第 3 行 5 DIP 圆角电量条（按 `badge` 解析 0~100 填充；未知显示空槽）；
> - **设备种类图**：设备名前画 15×15 DIP 抽象图——鼠标 / 键盘 / 耳机 / 手机（`tiles[].kind` = `mouse`/`keyboard`/`headset`/`phone`/`other`，未知用通用方块）；
> - **从 Windows 读取设备类型**：WMI `Win32_PnPEntity`（约 0.7s）+ 蓝牙服务/PNP 类；罗技 HID++ 名称按型号判定（Windows 只把接收器报为 USB Receiver）；详见下文「设备种类如何读取」；
> - 保留上一轮：2 行信息（去掉 detail 小字）、之前绘制的电池图标（`slotIcon: icon.png`）、点开面板/展开即刷新 + 后台每 30 秒（每个 tick 都扫）。
> - **当前状态**：运行版已同步（同版本 MLand 0.26.4 本地构建 + APPDATA 插件 v1.3.0 + 安装目录 catalog v1.3.0）；**repo catalog 仍 v1.1.0**，dist 仍旧 v0.26.4 产物；正式发行时统一升版本重打包。

> v1.1.0（MLand v0.26.4+）：面板改为 **2 列圆角设备卡片**（一行最多 2 台设备，每台一个圆角方框）；顶部功能区不再用蓝底电池 PNG，改用宿主内置的**单色平面「插件（拼图）」字形**（随主题/选中态变色，与其他 tab 一致）。旧宿主（无 `MLAND_PLUGIN_CAPS=tiles`）自动回退旧版单列文本行。

## 能看到什么

| 连接方式 | 设备 | 电量来源 | 说明 |
|---|---|---|---|
| **2.4G**（Logitech LIGHTSPEED / Unifying / Bolt 接收器） | 罗技无线鼠标 / 键盘（如 G703、G517 等支持 HID++ 2.0 的设备） | HID++ 2.0 只读查询：`UNIFIED_BATTERY (0x1004)` → `BATTERY_STATUS (0x1000)` → `BATTERY_VOLTAGE (0x1001)` → `ADC_MEASUREMENT (0x1F20)` | 优先用设备直接上报的百分比；只有电压特征的设备按电压曲线估算（显示「约 xx%」）。带充电状态位。 |
| **USB 直连** | 罗技 G 系列有线鼠标/键盘（如插线充电中的 G703） | 同上（HID++ 直连 `0xFF`） | 插线充电时同样能看电量和「充电中」。 |
| **蓝牙 BLE** | 支持标准 **GATT Battery Service `0x180F` / Battery Level `0x2A19`** 的已连接设备（不少蓝牙鼠标、键盘、耳机、手写笔） | 读取标准电量特征（只读一个字节 `0..100`） | 需要设备已经连接并开放标准电量服务。 |
| **蓝牙经典 / 手机** | 已连接的经典蓝牙设备、手机等 | Windows 没有通用电量 API | 仍会列出设备并标明「已连接」，电量显示「未知」；这是系统/协议限制，不是插件故障。 |

> **不支持的**：其它品牌（Razer / VGN / Keychron / 雷柏…）的私有 2.4G 协议没有统一标准，本插件不猜协议；如它们同时以 BLE 标准电量服务暴露给 Windows，会走蓝牙 BLE 路径显示。Logitech 设备若走蓝牙经典连接且不提供 BLE 电量服务，同样显示「未知」（插 2.4G 接收器或 USB 线即可读到）。

## 使用

1. 插件中心 →「可下载插件」→ **外设电量** → 下载（或从文件夹导入本目录）。
2. 启用后，顶部功能区会多一个**电池图标** tab（恢复之前绘制的 128×128 蓝底白色三格电池 `icon.png`）；点开即显示 **2 列圆角设备卡片**（MLand 下一版 / 当前版本）：

   ```
   外设电量
   ┌──────────────────────┐  ┌──────────────────────┐
   │ 2.4G           42%   │  │ USB          约100%  │
   │ ⌨ G517               │  │ 🖱 G703 LIGHTSPEED    │
   │ ▓▓▓▓▓▓▓░░░░░░░░░░░░  │  │ ▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓▓  │
   └──────────────────────┘  └──────────────────────┘
   ┌──────────────────────┐
   │ 蓝牙           未知  │
   │ ▯ 大满哥のHUAWEI … RS│
   │ ░░░░░░░░░░░░░░░░░░░░  │
   └──────────────────────┘
   ```
   （实际界面为自绘抽象图：鼠标/键盘/耳机/手机；空格/未知显示空电量槽。）

   - 每行最多 2 台设备，每台设备一个 **12 DIP 圆角方框**（描边 + 轻微底色；hover 高亮）。卡片 3 行：① 左上**连接方式**（`2.4G` / `USB` / `蓝牙`）+ 右上**大号电量数显**；② **设备种类图 + 设备名**；③ **横向电量槽**。**设备名下方的小字说明（如「使用中 · 2.4G 接收器」「已充满 · 4214 mV 估算」）已去掉**（不显示、不发 `detail`）。
   - **每张卡片可单独点击**（`command: refresh`；按卡片自己的 command 触发）——点一下立即重新扫描。卡片之间的 8 DIP 间隙与最后一行空位不响应。
   - 有电量的设备按电量**从低到高**排在前面，低电量最先看到；未知电量的蓝牙设备排在后面。
   - 设备 ≤2 台时末尾带「刷新电量」整行（第 2 行）；设备 >2 台时该行省略（点任意卡片、顶部本插件 tab 或插件中心「运行：刷新电量」即可刷新；多于 6 台时可滚轮滚动）。
   - **旧宿主兼容**：v0.26.3 及更早（没有 `MLAND_PLUGIN_CAPS=tiles`）→ 插件自动只发旧 `rows`（单列文本行 + 完整详情，每台一行）；新宿主 v0.26.4+ 发 `tiles`（2 列卡片）+ 操作 `rows`；旧宿主即便收到 `tiles` 仍会多画一行空白 detail（不影响数据）。
3. **刷新策略（v1.2.0 起）**：
   - **点开灵动岛该面板时立即刷新**：展开岛时若停在外设电量 tab、点/切到该 tab、再点一次该 tab，宿主都会发 `activate` → 插件立刻重新扫描（`activate` 强制重试蓝牙 BLE；HID++ 始终重新读取）。
   - **后台每半分钟刷新**：`intervalSecs = 30`，宿主每 30 秒发 `tick` → 插件**每个 tick 都扫描**（`Invoke-BatteryScan $false 'tick'`；HID++ 新读；蓝牙 BLE 成功读数缓存 2 分钟、失败缓存 5 分钟，避免每 30 秒都超时打扰设备；手动刷新/打开面板会强制重读 BLE）。
   - 点任意设备卡片 / 点「刷新电量」/ 插件中心「运行：刷新电量」仍会立即强制刷新（`command:refresh`）。
   - **唤醒后出现**：后台刷新从 ≤60 秒缩短为 **≤30 秒**；休眠的键鼠用一下唤醒后，最多等下一个 30 秒 tick（或点开面板立即刷新）。
4. **低电量提醒**：未在充电且电量 ≤ **20%** 时发一条 MLand 通知「外设电量低」（每台设备只提醒一次；充上电或回到 25% 以上后自动复位，下次低电量会再提醒）。插件中心「运行：重置低电量提醒」可手动清除已提醒记录。
5. **自定义低电量阈值**（可选）：在插件目录放 `config.json`（`%APPDATA%\MLand\plugins\device-battery\config.json`）：
   ```json
   { "lowPercent": 20 }
   ```
   允许 5–95；不写默认 20。改完重启插件/MLand 生效。

## 提示与限制

- **无线键鼠休眠**：罗技 LIGHTSPEED/Unifying 设备空闲休眠后不会回应 HID++ 查询（键盘尤其明显）。此时扫描不会显示它；**用一下键鼠唤醒后**，下一次后台刷新（≤30 秒）或点开本插件面板/点「刷新电量」即可出现。休眠设备的扫描等待约 2 秒，属正常现象。
- **电压估算**：G703 等只上报电压的鼠标显示「约 xx%」；数值由 3.5V–4.186V 典型锂电曲线线性插值，和 G HUB 的显示可能差 1~3%。优先信任设备直接上报的百分比（G517 的 `UNIFIED_BATTERY` 等）。
- **手机电量**：Windows 不提供读取手机电量的通用接口（手机一般也不开放 GATT 0x180F），所以手机只会显示「已连接 · 未知」。
- **只读、纯本地**：只读名称/电量/状态特征；不写设备配置、不改按键/灯效/DPI、不联网、不需要管理员权限；不读系统内置电池（本插件只针对外部设备）。
- 需要 Windows 10 1809+（WinRT 蓝牙 BLE API）；Win11 已实测。

## 设备种类如何读取（v1.3.0）

`tiles[].kind` 值：`mouse` / `keyboard` / `headset` / `phone` / `other`（宿主画抽象图；旧插件缺省用通用方块）。

- **Windows PnP/WMI**（`Get-WindowsDeviceKindContext`，WMI `Win32_PnPEntity` 优先约 0.7s；失败回退 PnPDevice/CIM）：收集 `Mouse`/`Keyboard` 类，以及 `BTHENUM`/`BTHLE` 蓝牙设备与其服务条目（按地址 + 友好名聚合）。
- **蓝牙设备**：Windows 暴露 **PBAP/PSE 电话簿服务（0000112F / 0000112E）→ phone**；**A2DP / AVRCP / Hands-Free / Headset / MEDIA → headset**；`Mouse`/`Keyboard` 类 → 对应。手机 `DEVPKEY_Bluetooth_ClassOfDevice` 可能为 0，因此以 Windows 服务/类为准。
- **HID 设备**：Windows PnP 精确同名 `Mouse`/`Keyboard` 优先；**罗技 HID++ 设备**的接收器在 Windows 只显示 `USB Receiver` / USB 类，无法从 PnP 区分鼠标/键盘——用 **Windows HID 读到的 HID++ 设备名**按型号/关键词判定（G703/G502/MX Master…→mouse；G517/G913/MX Keys…→keyboard；WH-/耳机…→headset；HUAWEI/Mate…→phone）；识别不了 → `other`。
- **本机实测**：G703 LIGHTSPEED→mouse、G517→keyboard、HUAWEI Mate 90 RS→phone（Windows 经典/BLE 两个地址的电话簿服务）；WH-1000XM5→headset（名称+音频服务测试）。Windows 查询失败时仍按名称关键词兜底。

## 实现 / 文件

| 文件 | 作用 |
|---|---|
| `plugin.json` | 清单：`version:1.3.0`、`slot:true`、`slotIcon:icon.png`（之前绘制的电池图标）、`permissions:["notify"]`、`intervalSecs:30`、命令 `refresh` / `clear-low` |
| `plugin.ps1` | 插件入口（Windows PowerShell 5.1）：初始扫描→stdin 循环（`start/activate/command/tick/stop`）→发 `view/status/notify/log` |
| `HidBattery.cs` | 内嵌 C#（`Add-Type` 即时编译，无需安装）：SetupAPI 枚举 Logitech vendor HID（`0xFF00` usage 2）、SetupDi/HID overlapped I/O、HID++ 2.0 ping / `DEVICE_NAME` / 四类电量特征；每个接收器/直连设备一个线程并行扫描；不写任何设备寄存器（唯一“写”是 HID++ 1.0 `notify_devices` 触发接收器报告已配对槽位，Solaar 同款只读发现手段） |
| `battery-lib.ps1` | 蓝牙 WinRT BLE/经典枚举与 GATT 电量读取、排序/状态文本、`Format-BatteryDetail`（旧 rows 完整详情）、`Build-BatteryView -Tiles`（`tiles`: app/title/badge/command/kind，无 detail / 旧 `rows`）、**设备种类**：`Get-WindowsDeviceKindContext`（WMI PnP/蓝牙服务）+ `Get-BatteryKindFromSignals`（纯函数）+ `Resolve-BatteryDeviceKind`、`Get-LowBatteryAlerts` |
| `icon.png` | **之前绘制的电池图标**（128×128 RGBA，蓝底白色三格电池，4600 B，sha `A4569C31…E81373`）；`plugin.json` 的 `slotIcon` 引用（恢复 v1.0.0 样式） |

