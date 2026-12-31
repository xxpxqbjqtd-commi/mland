# device-battery —— MLand 插件「外设电量」（独立功能区 tab）
# 查看已连接外部设备的电量：
#   · Logitech 2.4G LIGHTSPEED / Unifying / Bolt 接收器背后的鼠标/键盘（HID++ 2.0，只读）
#   · USB 直连的 Logitech G 系列（HID++ 2.0，只读）
#   · 已连接的蓝牙设备；支持蓝牙 BLE 标准电量服务（GATT 0x180F / 0x2A19）的设备显示百分比
# 低电量（默认 ≤20%，未在充电）通知一次；充到阈值+5 以上后自动复位提醒。
# 仅读取电量/名称/状态，不写设备配置、不改按键或灯效；不联网。
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
[Console]::InputEncoding = New-Object System.Text.UTF8Encoding($false)
$ErrorActionPreference = 'Continue'

function Send-Json($obj) {
    [Console]::Out.WriteLine(($obj | ConvertTo-Json -Compress -Depth 8))
    [Console]::Out.Flush()
}
function Send-Raw([string]$json) {
    [Console]::Out.WriteLine($json)
    [Console]::Out.Flush()
}
function Send-Log([string]$message) {
    if ($message.Length -gt 220) { $message = $message.Substring(0, 219) + '…' }
    Send-Json ([ordered]@{ type = 'log'; message = $message })
}

$script:LowPercent = 20
$script:Warned = @{}
$script:LastScan = $null
$script:LastViewJson = ''
$script:LastStatusText = ''
$script:HidReady = $false
# v0.26.4：宿主通过 MLAND_PLUGIN_CAPS 声明支持 view.tiles（2 列圆角卡片）；旧宿主无该变量 → 回退旧 rows。
$script:TilesSupported = (([string]$env:MLAND_PLUGIN_CAPS) -split ',' | ForEach-Object { $_.Trim() }) -contains 'tiles'

# 可选配置：%APPDATA%\MLand\plugins\device-battery\config.json → {"lowPercent": 20}
$cfgPath = Join-Path $PSScriptRoot 'config.json'
if (Test-Path -LiteralPath $cfgPath) {
    try {
        $cfg = Get-Content -LiteralPath $cfgPath -Raw -Encoding UTF8 | ConvertFrom-Json
        if ($null -ne $cfg.lowPercent) {
            $v = [int]$cfg.lowPercent
            if ($v -ge 5 -and $v -le 95) { $script:LowPercent = $v }
        }
    } catch { }
}

try {
    $csPath = Join-Path $PSScriptRoot 'HidBattery.cs'
    $cs = Get-Content -LiteralPath $csPath -Raw -Encoding UTF8
    Add-Type -TypeDefinition $cs -Language CSharp -ErrorAction Stop
    $script:HidReady = $true
} catch {
    Send-Log ('device-battery: HID++ helper unavailable: ' + $_.Exception.Message)
}
try {
    . (Join-Path $PSScriptRoot 'battery-lib.ps1')
} catch {
    Send-Log ('device-battery: battery-lib load failed: ' + $_.Exception.Message)
}

function Send-StatusText([string]$text) {
    if ($text.Length -gt 60) { $text = $text.Substring(0, 59) + '…' }
    if ($text -eq $script:LastStatusText) { return }
    $script:LastStatusText = $text
    Send-Json ([ordered]@{ type = 'status'; text = $text })
}

function Invoke-BatteryScan([bool]$ForceBle, [string]$Reason) {
    $t0 = Get-Date
    $devices = @()
    $logiCount = 0
    $btCount = 0
    if ($script:HidReady) {
        try {
            $raw = [MLandBattery.HidBattery]::Scan(1500, 400)
            if ($null -ne $raw) {
                $logi = @(Convert-LogitechBatteryDevices $raw)
                $devices += $logi
                $logiCount = $logi.Count
            }
        } catch {
            Send-Log ('device-battery: HID++ scan error: ' + $_.Exception.Message)
        }
    }
    try {
        $bt = @(Get-BluetoothBatteryDevices -ForceBle:$ForceBle)
        $devices += $bt
        $btCount = $bt.Count
    } catch {
        Send-Log ('device-battery: Bluetooth scan error: ' + $_.Exception.Message)
    }
    # 低电量提醒（每台设备一次；充电/回血后自动复位）
    try {
        $alerts = @(Get-LowBatteryAlerts $devices $script:Warned $script:LowPercent)
        foreach ($a in $alerts) {
            $body = '{0} 电量仅 {1}%，请及时充电。' -f $a.ShortName, $a.Percent
            Send-Json ([ordered]@{ type = 'notify'; title = '外设电量低'; body = $body; app = '外设电量' })
            Send-Log ('low battery alert: ' + $a.ShortName + ' ' + $a.Percent + '%')
        }
    } catch { }
    # 视图（内容变化才重发；host 会持久化到 views.json）
    try {
        # v0.26.10：start/activate/command:refresh（ForceBle=$true）强制重建 Windows 类型上下文；tick 复用缓存。
        $view = Build-BatteryView $devices -Tiles:$script:TilesSupported -RefreshKinds:$ForceBle
        $json = $view | ConvertTo-Json -Compress -Depth 8
        if ($json -ne $script:LastViewJson) {
            $script:LastViewJson = $json
            Send-Raw $json
        }
    } catch {
        Send-Log ('device-battery: view build failed: ' + $_.Exception.Message)
    }
    try { Send-StatusText (Build-BatteryStatus $devices) } catch { }
    $script:LastScan = Get-Date
    $ms = [int]((Get-Date) - $t0).TotalMilliseconds
    $btDiag = ''
    if (Get-Variable -Name LastBleDiag -Scope Script -ErrorAction SilentlyContinue) { $btDiag = [string]$script:LastBleDiag }
    Send-Log ("scan reason={0} logitech={1} bluetooth={2} ms={3} lowPercent={4} btDiag={5}" -f $Reason, $logiCount, $btCount, $ms, $script:LowPercent, $btDiag)
}

Send-Log ('device-battery starting (ps=' + $PSVersionTable.PSVersion.ToString() + ', hid=' + $script:HidReady + ', lowPercent=' + $script:LowPercent + ', tiles=' + [int]$script:TilesSupported + ')')
Send-StatusText '正在读取外设电量…'
Invoke-BatteryScan $true 'start'

while ($true) {
    $line = [Console]::In.ReadLine()
    if ($null -eq $line) { break }
    if ($line.Trim().Length -eq 0) { continue }
    try { $msg = $line | ConvertFrom-Json } catch { continue }
    if ($null -eq $msg -or $null -eq $msg.type) { continue }
    $type = [string]$msg.type
    if ($type -eq 'stop') { break }
    elseif ($type -eq 'activate') {
        # v1.2.0：点开/切到「外设电量」面板（含展开岛时该 tab 已激活）→ 立即刷新；强制重试蓝牙 BLE。
        Send-StatusText '正在刷新外设电量…'
        Invoke-BatteryScan $true 'activate'
    } elseif ($type -eq 'command') {
        $id = [string]$msg.id
        if ($id -eq 'refresh') {
            Send-StatusText '正在刷新外设电量…'
            Invoke-BatteryScan $true 'command:refresh'
        } elseif ($id -eq 'clear-low') {
            $script:Warned.Clear()
            $script:LastStatusText = '低电量提醒已重置'
            Send-Json ([ordered]@{ type = 'status'; text = '低电量提醒已重置' })
            Send-Log 'low battery warnings reset by user command'
        } else {
            Send-Log ('device-battery: unknown command id=' + $id)
        }
    } elseif ($type -eq 'tick') {
        # v1.2.0：宿主按 manifest intervalSecs=30s 发 tick → 每个 tick 都刷新（后台每半分钟）。
        # 不再用 LastScan 阈值跳拍：否则「刚点开面板 activate 扫描完」到下一个 tick 只隔 ~15s 时会被跳过，
        # 导致后台刷新变 60s 一次。单线程主循环保证上一次扫描已完成，直接扫即可。
        Invoke-BatteryScan $false 'tick'
    }
    # start 等其它消息忽略
}
