# device-battery · 共用函数库（蓝牙 BLE 电量 / 设备行格式化 / 视图与低电量提醒）
# 由 plugin.ps1 点源加载；也可单独点源后调用 Build-BatteryView 等做自测（不启动扫描循环）。

$script:BleBatteryCache = @{}
$script:BleRuntimeReady = $false
$script:LastBleDiag = ''
$script:AsTaskGeneric = $null

function Initialize-BleRuntime {
    if ($script:BleRuntimeReady) { return $true }
    try {
        [Windows.Devices.Bluetooth.BluetoothDevice, Windows.Devices.Bluetooth, ContentType = WindowsRuntime] | Out-Null
        [Windows.Devices.Bluetooth.BluetoothLEDevice, Windows.Devices.Bluetooth, ContentType = WindowsRuntime] | Out-Null
        [Windows.Devices.Bluetooth.BluetoothCacheMode, Windows.Devices.Bluetooth, ContentType = WindowsRuntime] | Out-Null
        [Windows.Devices.Bluetooth.GenericAttributeProfile.GattDeviceService, Windows.Devices.Bluetooth, ContentType = WindowsRuntime] | Out-Null
        [Windows.Devices.Bluetooth.GenericAttributeProfile.GattCharacteristic, Windows.Devices.Bluetooth, ContentType = WindowsRuntime] | Out-Null
        [Windows.Devices.Enumeration.DeviceInformation, Windows.Devices.Enumeration, ContentType = WindowsRuntime] | Out-Null
        [Windows.Devices.Enumeration.DeviceInformationCollection, Windows.Devices.Enumeration, ContentType = WindowsRuntime] | Out-Null
        Add-Type -AssemblyName System.Runtime.WindowsRuntime -ErrorAction Stop
        $script:AsTaskGeneric = ([System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
            $_.Name -eq 'AsTask' -and $_.IsGenericMethod -and $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.Name -eq 'IAsyncOperation`1'
        })[0]
        if ($null -eq $script:AsTaskGeneric) { return $false }
        $script:BleRuntimeReady = $true
        return $true
    } catch {
        return $false
    }
}

# WinRT IAsyncOperation -> Task；超时返回 $null（不抛异常；任务在后台自行结束）
function Await-WinRt($op, [Type]$type, [int]$timeoutMs) {
    if ($null -eq $op) { return $null }
    try {
        $m = $script:AsTaskGeneric.MakeGenericMethod($type)
        $task = $m.Invoke($null, @($op))
        if (-not $task.Wait($timeoutMs)) {
            # 取消挂起的 WinRT 操作（例如对不开放 GATT 的蓝牙设备），避免堆积后台请求占住 BLE 栈
            try { $op.Cancel() } catch { }
            return $null
        }
        return $task.Result
    } catch {
        return $null
    }
}

# 蓝牙 BLE 标准电量服务：GATT Battery Service 0x180F / Battery Level 0x2A19（只读一个字节 0..100）
function Get-BleBattery([string]$addressHex, [int]$timeoutMs = 1100) {
    if (-not (Initialize-BleRuntime)) { return @{ Ok = $false; Value = -1; Status = 'unavailable' } }
    try {
        $addr = [uint64]::Parse($addressHex, [System.Globalization.NumberStyles]::HexNumber)
        $ble = Await-WinRt ([Windows.Devices.Bluetooth.BluetoothLEDevice]::FromBluetoothAddressAsync($addr)) ([Windows.Devices.Bluetooth.BluetoothLEDevice]) ([Math]::Min(1200, $timeoutMs))
        if ($null -eq $ble) { return @{ Ok = $false; Value = -1; Status = 'timeout' } }
        $battSvc = [guid]'0000180f-0000-1000-8000-00805f9b34fb'
        $battChr = [guid]'00002a19-0000-1000-8000-00805f9b34fb'
        $mode = [Windows.Devices.Bluetooth.BluetoothCacheMode]::Uncached
        $svcRes = Await-WinRt ($ble.GetGattServicesForUuidAsync($battSvc, $mode)) ([Windows.Devices.Bluetooth.GenericAttributeProfile.GattDeviceServicesResult]) $timeoutMs
        if ($null -eq $svcRes) { return @{ Ok = $false; Value = -1; Status = 'timeout' } }
        if ($svcRes.Status -ne [Windows.Devices.Bluetooth.GenericAttributeProfile.GattCommunicationStatus]::Success) { return @{ Ok = $false; Value = -1; Status = 'unavailable' } }
        if ($null -eq $svcRes.Services -or $svcRes.Services.Count -le 0) { return @{ Ok = $false; Value = -1; Status = 'unavailable' } }
        $svc = $svcRes.Services[0]
        $chrRes = Await-WinRt ($svc.GetCharacteristicsForUuidAsync($battChr, $mode)) ([Windows.Devices.Bluetooth.GenericAttributeProfile.GattCharacteristicsResult]) ([Math]::Max(800, $timeoutMs - 200))
        if ($null -eq $chrRes) { return @{ Ok = $false; Value = -1; Status = 'timeout' } }
        if ($chrRes.Status -ne [Windows.Devices.Bluetooth.GenericAttributeProfile.GattCommunicationStatus]::Success) { return @{ Ok = $false; Value = -1; Status = 'unavailable' } }
        if ($null -eq $chrRes.Characteristics -or $chrRes.Characteristics.Count -le 0) { return @{ Ok = $false; Value = -1; Status = 'unavailable' } }
        $chr = $chrRes.Characteristics[0]
        $valRes = Await-WinRt ($chr.ReadValueAsync($mode)) ([Windows.Devices.Bluetooth.GenericAttributeProfile.GattReadResult]) ([Math]::Max(800, $timeoutMs - 200))
        if ($null -eq $valRes) { return @{ Ok = $false; Value = -1; Status = 'timeout' } }
        if ($valRes.Status -ne [Windows.Devices.Bluetooth.GenericAttributeProfile.GattCommunicationStatus]::Success) { return @{ Ok = $false; Value = -1; Status = 'unavailable' } }
        if ($null -eq $valRes.Value) { return @{ Ok = $false; Value = -1; Status = 'unavailable' } }
        $reader = [Windows.Storage.Streams.DataReader]::FromBuffer($valRes.Value)
        if ($null -eq $reader) { return @{ Ok = $false; Value = -1; Status = 'unavailable' } }
        $v = [int]$reader.ReadByte()
        if ($v -lt 0 -or $v -gt 100) { return @{ Ok = $false; Value = -1; Status = 'unavailable' } }
        return @{ Ok = $true; Value = $v; Status = 'ok' }
    } catch {
        return @{ Ok = $false; Value = -1; Status = 'unavailable' }
    }
}

function Get-BluetoothKey([string]$name, [string]$addr) {
    if ($name -and $name.Trim().Length -gt 0) { return 'n:' + $name.Trim().ToLowerInvariant() }
    return 'a:' + $addr
}

function Add-ConnectedBleDevices([hashtable]$entries) {
    $count = 0
    $connType = [Windows.Devices.Bluetooth.BluetoothConnectionStatus]
    try {
        $sel = [Windows.Devices.Bluetooth.BluetoothLEDevice]::GetDeviceSelector()
        $infos = Await-WinRt ([Windows.Devices.Enumeration.DeviceInformation]::FindAllAsync($sel)) ([Windows.Devices.Enumeration.DeviceInformationCollection]) 2500
        if ($null -eq $infos) { $script:LastBleDiag = 'ble-enum-timeout' }
        if ($null -ne $infos) {
            foreach ($info in $infos) {
                try {
                    $dev = Await-WinRt ([Windows.Devices.Bluetooth.BluetoothLEDevice]::FromIdAsync($info.Id)) ([Windows.Devices.Bluetooth.BluetoothLEDevice]) 1200
                    if ($null -eq $dev) { continue }
                    if ($dev.ConnectionStatus -ne $connType::Connected) { continue }
                    $addr = '{0:X12}' -f ([uint64]$dev.BluetoothAddress)
                    $name = if ($dev.Name) { $dev.Name } else { $info.Name }
                    if (-not $name) { $name = '蓝牙设备' }
                    $key = Get-BluetoothKey $name $addr
                    $entries[$key] = [pscustomobject]@{ Name = [string]$name; Address = $addr; HasLe = $true; HasClassic = $false }
                    $count++
                } catch { }
            }
        }
    } catch { }
    return $count
}

function Add-ConnectedClassicDevices([hashtable]$entries) {
    $count = 0
    $connType = [Windows.Devices.Bluetooth.BluetoothConnectionStatus]
    try {
        $sel2 = [Windows.Devices.Bluetooth.BluetoothDevice]::GetDeviceSelector()
        $infos2 = Await-WinRt ([Windows.Devices.Enumeration.DeviceInformation]::FindAllAsync($sel2)) ([Windows.Devices.Enumeration.DeviceInformationCollection]) 2500
        if ($null -eq $infos2) { $script:LastBleDiag = 'classic-enum-timeout' }
        if ($null -ne $infos2) {
            foreach ($info in $infos2) {
                try {
                    $bd = Await-WinRt ([Windows.Devices.Bluetooth.BluetoothDevice]::FromIdAsync($info.Id)) ([Windows.Devices.Bluetooth.BluetoothDevice]) 1200
                    if ($null -eq $bd) { continue }
                    if ($bd.ConnectionStatus -ne $connType::Connected) { continue }
                    $addr = '{0:X12}' -f ([uint64]$bd.BluetoothAddress)
                    $name = if ($bd.Name) { $bd.Name } else { $info.Name }
                    if (-not $name) { $name = '蓝牙设备' }
                    $key = Get-BluetoothKey $name $addr
                    if ($entries.ContainsKey($key)) { $entries[$key].HasClassic = $true }
                    else { $entries[$key] = [pscustomobject]@{ Name = [string]$name; Address = $addr; HasLe = $false; HasClassic = $true } }
                    $count++
                } catch { }
            }
        }
    } catch { }
    return $count
}

# 枚举已连接的蓝牙设备（BLE + 经典），并对提供标准 GATT 电量服务的 BLE 设备读取百分比。
# 手机等经典/非标准设备没有通用电量接口 → 仍列出设备，电量显示「未知」。
function Get-BluetoothBatteryDevices([switch]$ForceBle) {
    $out = @()
    if (-not (Initialize-BleRuntime)) { return $out }
    $entries = @{}
    $script:LastBleDiag = ''
    # WinRT / 蓝牙栈刚启动时首次枚举偶尔返回空 → 最多重试 3 次（间隔 250ms）
    for ($attempt = 0; $attempt -lt 3 -and $entries.Count -eq 0; $attempt++) {
        [void](Add-ConnectedBleDevices $entries)
        [void](Add-ConnectedClassicDevices $entries)
        if ($entries.Count -eq 0 -and $attempt -lt 2) { Start-Sleep -Milliseconds 250 }
    }
    if ($entries.Count -eq 0 -and -not $script:LastBleDiag) { $script:LastBleDiag = 'no-connected-bt-devices' }
    foreach ($e in $entries.Values) {
        $pct = -1
        $bleStatus = 'classic'
        if ($e.HasLe) {
            $cached = $script:BleBatteryCache[$e.Address]
            $need = $ForceBle -or ($null -eq $cached) -or ((Get-Date) -gt $cached.Until)
            if ($need) {
                $res = Get-BleBattery $e.Address 1100
                $until = if ($res.Ok) { (Get-Date).AddSeconds(120) } else { (Get-Date).AddSeconds(300) }
                $cached = @{ Ok = [bool]$res.Ok; Value = [int]$res.Value; Status = [string]$res.Status; Until = $until }
                $script:BleBatteryCache[$e.Address] = $cached
            }
            $bleStatus = [string]$cached.Status
            if ($cached.Ok) { $pct = [int]$cached.Value }
        }
        $short = [string]$e.Name
        if ($short.Length -gt 34) { $short = $short.Substring(0, 33) + '…' }
        $out += [pscustomobject]@{
            Kind = 'bluetooth'; Name = [string]$e.Name; ShortName = $short; Connection = '蓝牙'; Address = [string]$e.Address
            Transport = $(if ($e.HasLe) { '蓝牙 BLE' } else { '蓝牙经典' })
            Percent = $pct; Approx = $false; State = 'unknown'; VoltageMv = 0
            Source = $(if ($pct -ge 0) { 'ble' } else { 'none' })
            BleStatus = $bleStatus; HasLe = [bool]$e.HasLe; HasClassic = [bool]$e.HasClassic
        }
    }
    return $out
}

# C# 结果 → PowerShell 设备对象（统一字段）
function Convert-LogitechBatteryDevices($raw) {
    $out = @()
    if ($null -eq $raw) { return $out }
    foreach ($d in $raw) {
        $out += [pscustomobject]@{
            Kind = 'logitech'; Name = [string]$d.Name; ShortName = [string]$d.ShortName; Connection = [string]$d.Connection
            Transport = [string]$d.Transport; Percent = [int]$d.Percent; Approx = [bool]$d.Approx
            State = [string]$d.State; VoltageMv = [int]$d.VoltageMv; Source = [string]$d.Source
            BleStatus = ''; HasLe = $false; HasClassic = $false
        }
    }
    return $out
}

function Get-BatteryStateText([string]$state) {
    switch ($state) {
        'charging' { return '充电中' }
        'slow' { return '慢速充电' }
        'full' { return '已充满' }
        'almost_full' { return '即将充满' }
        'discharging' { return '使用中' }
        'critical' { return '电量极低' }
        'error' { return '电池状态异常' }
        default { return '使用中' }
    }
}

# v1.5.0（待发布，新功能）：充电状态改为「电量槽颜色」——不再拼接文字提示（用户 14:20 要求）。
#   - tiles[].charging = true → 宿主把电量槽填充画成绿色（仅 HID++ 明确报告 charging/slow/almost_full）。
#   - full（已充满）/discharging/unknown/BLE 无 state → charging=false（满电 100% 属一般情况，白色；≤20 黄/≤5 红由宿主按 badge 判定）。
#   - app 恢复为纯连接方式（2.4G / USB / 蓝牙）；旧式 rows 不变。不改布局/图标。
function Get-BatteryTileCharging($d) {
    if ($null -eq $d) { return $false }
    if (-not (@($d.PSObject.Properties.Name) -contains 'State')) { return $false }
    $state = ([string]$d.State).ToLowerInvariant()
    return (@('charging', 'slow', 'almost_full') -contains $state)
}

function Format-BatteryDetail($d) {
    if ($d.Kind -eq 'bluetooth') {
        if ($d.Percent -ge 0) { return "已连接 · 电量来自蓝牙 BLE 标准电量服务（GATT 0x2A19）" }
        if ($d.BleStatus -eq 'timeout') { return '已连接 · 未提供标准蓝牙电量服务（GATT 0x180F 读取超时）' }
        if ($d.HasLe) { return '已连接 · 未提供标准蓝牙电量服务（GATT 0x180F）' }
        return '已连接 · 蓝牙经典设备（系统无通用电量接口）'
    }
    $stateTxt = Get-BatteryStateText $d.State
    if ($d.Percent -lt 0) {
        return ("已连接 · 未提供 HID++ 电量特征 · " + $d.Transport)
    }
    if ($d.Approx) {
        if ($d.VoltageMv -gt 0) {
            return ("{0} · 约 {1}%（{2} mV 电压估算）· {3}" -f $stateTxt, $d.Percent, $d.VoltageMv, $d.Transport)
        }
        return ("{0} · 约 {1}% · {2}" -f $stateTxt, $d.Percent, $d.Transport)
    }
    return ("{0} · {1}% · {2}" -f $stateTxt, $d.Percent, $d.Transport)
}

function Get-SortedBatteryDevices($devices) {
    $arr = @($devices)
    if ($arr.Count -le 1) { return $arr }
    $known = @($arr | Where-Object { $_.Percent -ge 0 } | Sort-Object Percent, ShortName)
    $unknown = @($arr | Where-Object { $_.Percent -lt 0 } | Sort-Object Connection, ShortName)
    return @($known + $unknown)
}

# -----------------------------------------------------------------------------
# v1.3.0（待发布）：设备种类（鼠标/键盘/耳机/手机）——从 Windows 读取设备类型
#   1) Windows PnP（Get-PnpDevice；失败回退 Win32_PnPEntity）：Mouse/Keyboard 类、蓝牙服务实例；
#   2) 蓝牙设备：按地址/名称聚合 BTHENUM/BTHLE 条目（PBAP PSE→手机；A2DP/AVRCP/HFP/音频→耳机；
#      Mouse/Keyboard 类→鼠标/键盘）；Windows 的 DEVPKEY_Bluetooth_ClassOfDevice 在手机上可能为 0，
#      因此结合 Windows 暴露的服务/类判断；
#   3) 罗技 HID++ 设备：接收器在 Windows 只报 "USB Receiver"/USB 类，无法从 PnP 区分鼠标/键盘；
#      用 Windows HID 读到的 HID++ 设备名（$d.Name）按型号/关键词判定；Windows PnP 精确同名类优先。
#   4) 识别不出 → other（宿主画通用图标）。
# 纯分类函数 Get-BatteryKindFromSignals 可单测；Get-WindowsDeviceKindContext 读真实 Windows。
# -----------------------------------------------------------------------------
function Get-WindowsDeviceKindContext {
    $ctx = @{ Available = $false; PnpNames = @{}; Bt = @{}; BtNameAddrs = @{} }
    $devs = @()
    # 实测本机：Get-WmiObject Win32_PnPEntity ≈0.7s，Get-PnpDevice/Get-CimInstance ≈6–7s → WMI 优先。
    try {
        $devs = @(Get-WmiObject Win32_PnPEntity -ErrorAction Stop | ForEach-Object {
            [pscustomobject]@{ Class = [string]$_.PNPClass; FriendlyName = [string]$_.Name; InstanceId = [string]$_.DeviceID }
        })
    } catch {
        try {
            $devs = @(Get-PnpDevice -PresentOnly -ErrorAction Stop)
        } catch {
            try {
                $devs = @(Get-CimInstance Win32_PnPEntity -ErrorAction Stop | ForEach-Object {
                    [pscustomobject]@{ Class = [string]$_.PNPClass; FriendlyName = [string]$_.Name; InstanceId = [string]$_.DeviceID }
                })
            } catch { return $ctx }
        }
    }
    $ctx.Available = $true
    foreach ($e in $devs) {
        $cls = [string]$e.Class
        $fn = [string]$e.FriendlyName
        $id = [string]$e.InstanceId
        if (-not $fn -and -not $id) { continue }
        if ($cls -eq 'Mouse' -or $cls -eq 'Keyboard') {
            if ($fn) {
                $key = $fn.ToLowerInvariant()
                if (-not $ctx.PnpNames.ContainsKey($key)) {
                    $ctx.PnpNames[$key] = $(if ($cls -eq 'Mouse') { 'mouse' } else { 'keyboard' })
                }
            }
        }
        $addr = ''
        if ($id -match '^(?:BTHENUM|BTHLE)\\DEV_([0-9A-Fa-f]{12})') {
            $addr = $Matches[1].ToUpperInvariant()
        } elseif ($id -match 'BTH(?:ENUM|LE)\\.*_([0-9A-Fa-f]{12})(?:_|\\|$)') {
            $addr = $Matches[1].ToUpperInvariant()
        }
        if ($addr) {
            if (-not $ctx.Bt.ContainsKey($addr)) { $ctx.Bt[$addr] = '' }
            $ctx.Bt[$addr] = $ctx.Bt[$addr] + ' | ' + $id + ' ' + $fn
            if ($fn -and $id -match '^(?:BTHENUM|BTHLE)\\DEV_') {
                $nkey = $fn.ToLowerInvariant()
                if (-not $ctx.BtNameAddrs.ContainsKey($nkey)) { $ctx.BtNameAddrs[$nkey] = @() }
                if (@($ctx.BtNameAddrs[$nkey]) -notcontains $addr) { $ctx.BtNameAddrs[$nkey] += $addr }
            }
        }
    }
    return $ctx
}

# v1.3.1 / v0.26.10（待发布）：Windows 设备类型上下文缓存（性能优化）
#   - Get-WindowsDeviceKindContext 的 WMI 查询在本机约 0.7s；此前每个 30s tick 都重查一次。
#   - 按「设备集合 key（Kind|Name|Address）」缓存：同一批设备复用；设备变化（新设备/断开）→ key 变 → 重建；
#     tick 每 10 分钟（MaxAgeSecs=600）最多重建一次；start/activate/command:refresh 传 -RefreshKinds 强制重建。
#   - 不改变设备种类判定结果（Windows 信号仍优先；名称兜底不变）；仅减少重复 WMI 查询/CPU。
$script:KindCtxCache = $null
$script:KindCtxKey = ''
$script:KindCtxAt = [datetime]::MinValue
$script:KindCtxBuilds = 0

function Reset-WindowsDeviceKindCache {
    $script:KindCtxCache = $null
    $script:KindCtxKey = ''
    $script:KindCtxAt = [datetime]::MinValue
    $script:KindCtxBuilds = 0
}

function Get-WindowsDeviceKindContextCached([string]$Key, [int]$MaxAgeSecs = 600, [switch]$Force) {
    $now = Get-Date
    if (-not $Force -and $null -ne $script:KindCtxCache -and $script:KindCtxKey -eq $Key -and ((($now - $script:KindCtxAt).TotalSeconds) -lt $MaxAgeSecs)) {
        return $script:KindCtxCache
    }
    $ctx = Get-WindowsDeviceKindContext
    $script:KindCtxCache = $ctx
    $script:KindCtxKey = $Key
    $script:KindCtxAt = $now
    $script:KindCtxBuilds = $script:KindCtxBuilds + 1
    return $ctx
}

# 纯分类：Windows 观测到的信号（蓝牙服务文本 / PnP 类 / HID++ 名称）→ mouse|keyboard|headset|phone|other
function Get-BatteryKindFromSignals([string]$name, [string]$addr, $ctx) {
    $low = ([string]$name).Trim().ToLowerInvariant()
    $text = ''
    if ($null -ne $ctx -and $ctx.Bt) {
        if ($addr) {
            $a = $addr.ToUpperInvariant()
            if ($ctx.Bt.ContainsKey($a)) { $text += ' | ' + [string]$ctx.Bt[$a] }
        }
        if ($low -and $ctx.BtNameAddrs -and $ctx.BtNameAddrs.ContainsKey($low)) {
            foreach ($a in @($ctx.BtNameAddrs[$low])) {
                if ($ctx.Bt.ContainsKey($a)) { $text += ' | ' + [string]$ctx.Bt[$a] }
            }
        }
    }
    if ($text) {
        # 手机：Windows 暴露 PBAP/PSE 电话簿服务（HUAWEI 等手机）；或名称是手机
        if ($text -match '0000112F|0000112E|PBAP|Phonebook|电话簿|PSE|Phone') { return 'phone' }
        # 耳机：A2DP / AVRCP / Hands-Free / Headset / 音频端点（WH-1000XM5 等）
        if ($text -match '0000110A|0000110B|0000110C|0000110E|00001108|0000111E|0000111F|A2DP|AVRCP|Hands-Free|Headset|AudioEndpoint|\bMEDIA\b') { return 'headset' }
        if ($text -match 'HID-compliant mouse|Class=Mouse|\\Mouse\\') { return 'mouse' }
        if ($text -match 'HID Keyboard Device|Class=Keyboard|\\Keyboard\\') { return 'keyboard' }
    }
    if ($null -ne $ctx -and $ctx.PnpNames -and $low -and $ctx.PnpNames.ContainsKey($low)) {
        return [string]$ctx.PnpNames[$low]
    }
    if ($low -match 'mouse|鼠标|g703|g502|g403|g304|g305|g309|g402|g300|g303|g900|g903|g604|g405|g pro x superlight|g pro wireless|g pro 2|mx master|mx anywhere|mx vertical|mx ergo|mx creative|m[0-9]{3}|lift') { return 'mouse' }
    if ($low -match 'keyboard|键盘|g517|g515|g413|g512|g513|g610|g613|g615|g713|g715|g815|g913|g915|g916|g917|g pro x tkl|g pro x 60|mx keys|mx mechanical|craft|k[0-9]{3}|pop keys|signature k') { return 'keyboard' }
    if ($low -match 'headset|headphone|earbud|earphone|耳机|耳麦|wh-|wf-|airpods|buds|g435|g733|g535|g735|g332|g432|g335|zone') { return 'headset' }
    if ($low -match 'phone|手机|huawei|mate|iphone|galaxy|xiaomi|redmi|oppo|vivo|honor|pixel|oneplus|realme') { return 'phone' }
    return 'other'
}

function Resolve-BatteryDeviceKind($d, $ctx) {
    if ($null -ne $d) {
        if (@($d.PSObject.Properties.Name) -contains 'DeviceKind' -and [string]$d.DeviceKind) { return [string]$d.DeviceKind }
        $addr = ''
        if (@($d.PSObject.Properties.Name) -contains 'Address') { $addr = [string]$d.Address }
        $nm = if ($d.Name) { [string]$d.Name } else { [string]$d.ShortName }
        return (Get-BatteryKindFromSignals $nm $addr $ctx)
    }
    return 'other'
}

# 生成原生页视图（纯函数，可单测）。
# - 旧宿主（无 -Tiles / 不支持 view.tiles）：设备行 + 刷新行（rows；≤2 台追加刷新行；完整详情）
# - 新宿主（v0.26.4+，MLAND_PLUGIN_CAPS=tiles）：设备 → tiles（宿主按 2 列圆角卡片渲染）；
#   卡片：连接方式（app）+ 大号电量 badge + 设备名 title + 设备种类 kind（mouse/keyboard/headset/phone/other）+ 电量槽由宿主按 badge 画；不发 detail；
#   rows 只保留操作/提示行；设备 ≤2 时含「刷新电量」、>2 时省略（点任意卡片即可刷新）。
function Build-BatteryView($devices, [switch]$Tiles, [switch]$RefreshKinds) {
    $rows = New-Object System.Collections.ArrayList
    $tileList = New-Object System.Collections.ArrayList
    $sorted = @(Get-SortedBatteryDevices $devices)
    $kindCtx = $null
    $needKinds = @($sorted | Where-Object { -not (@($_.PSObject.Properties.Name) -contains 'DeviceKind' -and [string]$_.DeviceKind) })
    if ($Tiles -and $needKinds.Count -gt 0) {
        # v0.26.10：按设备集合缓存 Windows 类型上下文（tick 复用；设备变化自动重建；-RefreshKinds 强制重建）
        $kindKey = (@($sorted | ForEach-Object {
            $n = if ($_.Name) { [string]$_.Name } else { [string]$_.ShortName }
            $a = ''
            if (@($_.PSObject.Properties.Name) -contains 'Address') { $a = [string]$_.Address }
            "$([string]$_.Kind)|$n|$a"
        }) -join ';')
        try { $kindCtx = Get-WindowsDeviceKindContextCached -Key $kindKey -Force:$RefreshKinds } catch { $kindCtx = $null }
    }
    foreach ($d in $sorted) {
        $badge = if ($d.Percent -ge 0) { if ($d.Approx) { "约$($d.Percent)%" } else { "$($d.Percent)%" } } else { '未知' }
        $name = $(if ($d.ShortName) { [string]$d.ShortName } else { '未知设备' })
        if ($Tiles) {
            [void]$tileList.Add([ordered]@{
                # v1.5.0：app 保持纯连接方式；充电状态改由 charging→电量槽绿色表达（不再文字提示）
                app = [string]$d.Connection
                title = $name
                badge = $badge
                command = 'refresh'
                kind = (Resolve-BatteryDeviceKind $d $kindCtx)
                charging = (Get-BatteryTileCharging $d)
            })
        } else {
            [void]$rows.Add([ordered]@{
                app = [string]$d.Connection
                title = $name
                detail = Format-BatteryDetail $d
                badge = $badge
                command = 'refresh'
            })
        }
    }
    if ($sorted.Count -eq 0) {
        [void]$rows.Add([ordered]@{
            app = '提示'; title = '未发现可读取电量的外设'
            detail = '请确认 Logitech 接收器/设备或蓝牙设备已连接；点本行或「刷新电量」重试'
            command = 'refresh'; badge = '重试'
        })
    }
    if ($sorted.Count -le 2) {
        [void]$rows.Add([ordered]@{
            app = '操作'; title = '刷新电量'
            detail = '重新扫描 2.4G / USB / 蓝牙设备（点顶部本插件槽也可刷新）'
            command = 'refresh'; badge = '刷新'
        })
    }
    if ($Tiles) {
        return [ordered]@{
            type = 'view'; title = '外设电量'
            tiles = @($tileList.ToArray()); rows = @($rows.ToArray())
        }
    }
    return [ordered]@{ type = 'view'; title = '外设电量'; rows = @($rows.ToArray()) }
}

# 插件中心状态行（≤60 字符）
function Build-BatteryStatus($devices) {
    $arr = @($devices)
    if ($arr.Count -eq 0) { return '未发现已连接的外设' }
    $parts = @()
    foreach ($d in (Get-SortedBatteryDevices $arr)) {
        if ($d.Percent -ge 0) {
            $charging = @('charging', 'slow', 'almost_full', 'full') -contains $d.State
            if ($charging) { $parts += ("{0} {1}%（充电）" -f $d.ShortName, $d.Percent) }
            else { $parts += ("{0} {1}%" -f $d.ShortName, $d.Percent) }
        } else {
            $parts += ("{0} 电量未知" -f $d.Connection)
        }
    }
    $text = $parts -join ' · '
    if ($text.Length -gt 60) { $text = $text.Substring(0, 59) + '…' }
    return $text
}

# 低电量提醒状态机（纯函数，可单测）：$Warned 为 hashtable（按设备键记录已提醒）；
# 返回本次新触发提醒的设备数组。充电/满电/回到阈值+5 以上 → 清除记录（下次低电量会再提醒）。
function Get-LowBatteryAlerts($devices, [hashtable]$Warned, [int]$LowPercent) {
    $alerts = @()
    foreach ($d in @($devices)) {
        if ($d.Percent -lt 0) { continue }
        $key = [string]$d.Kind + '|' + [string]$d.Name
        $charging = @('charging', 'slow', 'almost_full', 'full') -contains $d.State
        if ($charging -or $d.Percent -gt ($LowPercent + 5)) {
            if ($Warned.ContainsKey($key)) { $Warned.Remove($key) }
        } elseif ($d.Percent -le $LowPercent -and -not $Warned.ContainsKey($key)) {
            $Warned[$key] = $true
            $alerts += $d
        }
    }
    return $alerts
}
