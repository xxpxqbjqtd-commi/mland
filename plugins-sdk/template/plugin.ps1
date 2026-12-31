# MLand 插件模板（API v4；v1/v2/v3 插件仍兼容）
# 用法：复制整个 template 文件夹 -> 改名（如 my-plugin）-> 改 plugin.json 的 id/name/commands -> 改本脚本。
# 放进 %APPDATA%\MLand\plugins\<id>\（或在 设置 → 插件中心 里「从文件夹导入…」/ 压成 zip 后「导入插件包…」）。
# 角色（二选一）：plugin.json 写 "slot": true = 独立功能区 tab；写 "enhances": "clipboard" = 剪贴板增强（内容并入剪贴板页，不占 tab；不能再写 slot:true）。
# 协议：stdin 读 JSON 行（start / command / activate / tick / stop）；stdout 写 JSON 行（notify / status / log / view）。
# 详情：docs/plugin-api.md（设置 → 插件中心 → 查看插件接口文档）。

# 让 Windows PowerShell 5.1 以 UTF-8 输出（不要去掉）
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
[Console]::InputEncoding = New-Object System.Text.UTF8Encoding($false)

function Send-Json($obj) {
    [Console]::Out.WriteLine(($obj | ConvertTo-Json -Compress))
    [Console]::Out.Flush()
}

$appName = if ($env:MLAND_PLUGIN_ID) { $env:MLAND_PLUGIN_ID } else { 'Plugin Template' }
$dataDir = $env:MLAND_PLUGIN_DATA

# 启动后：上报一条状态（显示在插件中心对应行）；也可以直接发 notify（需要 "notify" 权限）。
Send-Json @{ type = 'status'; text = '已就绪' }
Send-Json @{ type = 'log'; message = ('template started id=' + $env:MLAND_PLUGIN_ID + ' data=' + $dataDir) }

# 主循环：持续读 stdin，直到 stop / EOF。
while ($true) {
    $line = [Console]::In.ReadLine()
    if ($null -eq $line) { break }
    if ($line.Trim().Length -eq 0) { continue }
    try { $msg = $line | ConvertFrom-Json } catch { continue }

    if ($msg.type -eq 'start') {
        Send-Json @{ type = 'log'; message = ('received start api=' + $msg.api) }
    }
    elseif ($msg.type -eq 'command' -and $msg.id -eq 'ping') {
        # 示例命令：发一条通知（会出现在「消息」页；非 silent 时跟随自动弹出设置）。
        Send-Json @{ type = 'notify'; title = 'Ping'; body = '来自插件模板的示例通知。修改 plugin.ps1 实现你的功能吧！'; app = $appName }
        Send-Json @{ type = 'status'; text = ('刚刚 Ping 了一次 ' + (Get-Date -Format 'HH:mm:ss')) }
    }
    elseif ($msg.type -eq 'tick') {
        # 若 plugin.json 的 intervalSecs > 0，每 N 秒会收到一条 tick；按需处理。
        # Send-Json @{ type = 'log'; message = ('tick seq=' + $msg.seq) }
    }
    elseif ($msg.type -eq 'stop') {
        break
    }
}
