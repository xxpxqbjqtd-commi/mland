# hello-notify —— MLand 示例插件（API v1）
# 启动时发一条通知；插件中心「运行：打个招呼」发另一条；「运行：静默通知」演示 silent=true。

[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)

function Send-Json($obj) {
    [Console]::Out.WriteLine(($obj | ConvertTo-Json -Compress))
    [Console]::Out.Flush()
}

$appName = 'Hello 插件'

# 进程一启动就主动打招呼（notify 需要 plugin.json 里有 "permissions": ["notify"]）。
Send-Json @{ type = 'notify'; title = 'Hello 插件已启动'; body = '来自外部插件的问候：现在我也是岛的一部分了。'; app = $appName }
Send-Json @{ type = 'status'; text = '已就绪' }

while ($true) {
    $line = [Console]::In.ReadLine()
    if ($null -eq $line) { break }
    if ($line.Trim().Length -eq 0) { continue }
    try { $msg = $line | ConvertFrom-Json } catch { continue }

    if ($msg.type -eq 'command' -and $msg.id -eq 'greet') {
        Send-Json @{ type = 'notify'; title = '你好，来自插件！'; body = '这条通知由 hello-notify 插件通过 stdout JSON 发出。'; app = $appName }
        Send-Json @{ type = 'status'; text = ('刚刚打了招呼 ' + (Get-Date -Format 'HH:mm:ss')) }
    }
    elseif ($msg.type -eq 'command' -and $msg.id -eq 'quiet') {
        Send-Json @{ type = 'notify'; title = '静默通知'; body = 'silent=true：只进消息列表，不自动弹出。'; app = $appName; silent = $true }
    }
    elseif ($msg.type -eq 'stop') {
        break
    }
}
